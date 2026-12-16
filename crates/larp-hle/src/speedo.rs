//! The speedometer's reading: what the player sits in (its kind and name from the vehicle roster,
//! [`kinds`], its top speed from the title) and what it does (speed, gear and revs, height above
//! the ground, climb, heading), for `larp_gpu::overlay::gauge` to draw a gauge of that kind.
//!
//! Twenty times a second on the title's script thread, on the same tick as the money menu
//! ([`crate::bench::on_tick`]); it only reads. Hidden on foot, in menus, on the map and in
//! cutscenes. Where a place it reads is not as expected (another build), it stays hidden.
//!
//! Ported from the Evail pack for vodka (evaildev/vodka-evail, GPL-3.0-or-later: `zrox-rt`'s
//! `engine.rs` and the speedometer example), which has the vehicle roster from CptnTrainer
//! (CptnMathh/CptnTrainer, GPL-3.0-or-later); the player's vehicle is found as
//! [`crate::mouselook::vehicle`] finds it. The row `speedometer` of the settings (F10), or
//! `LARP_SPEEDOMETER=off`, `km/h` or `mph`.

mod kinds;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use larp_gpu::overlay::{self, gauge};

use crate::bench::natives::{Args, id};
use crate::mouselook::vehicle;

/// What the speedometer shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Unit {
    Off = 0,
    Kmh = 1,
    Mph = 2,
}

impl Unit {
    /// `off` or `0`, `mph` or `2`; anything else km/h.
    pub fn parse(text: &str) -> Unit {
        match text.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" => Unit::Off,
            "mph" | "2" => Unit::Mph,
            _ => Unit::Kmh,
        }
    }

    fn now() -> Unit {
        match UNIT.load(Ordering::Relaxed) {
            0 => Unit::Off,
            2 => Unit::Mph,
            _ => Unit::Kmh,
        }
    }
}

static UNIT: AtomicU8 = AtomicU8::new(Unit::Kmh as u8);

/// The settings row's value (`None`: its default, km/h).
pub fn set(value: Option<f64>) {
    let unit = match value {
        Some(0.0) => Unit::Off,
        Some(2.0) => Unit::Mph,
        _ => Unit::Kmh,
    };
    UNIT.store(unit as u8, Ordering::Relaxed);
    if unit == Unit::Off {
        overlay::hide_gauge();
    }
}

/// The row's line in the settings.
pub fn status() -> String {
    match Unit::now() {
        Unit::Off => "off".into(),
        _ => "shown while you sit in a vehicle".into(),
    }
}

/// Asks for the tick and registers the reading. Call before [`crate::bench::install`].
pub fn install() {
    crate::bench::want_tick();
    crate::bench::on_tick(tick);
    tracing::info!(unit = ?Unit::now(), "speedometer: on the game's tick");
}

/// Between two readings.
const EVERY: Duration = Duration::from_millis(50);

/// Helicopters by model name (the roster files them under aircraft, emergency or military).
const HELICOPTERS: [&str; 22] = [
    "buzzard", "maverick", "policemaverick", "supervolito", "swift", "volatus", "seasparrow", "valkyrie", "cargobob",
    "300h", "015a", "020", "akula", "annihilator", "savage", "hunter", "frogger", "havok", "sparrow", "skylift",
    "conada", "polmav",
];
/// Planes the roster files elsewhere.
const PLANES: [&str; 6] = ["lazer", "titan", "volatol", "hydra", "besra", "jet"];
const JET_SKIS: [&str; 1] = ["seashark"];

/// The gauge's kinds (`gauge::style`).
const CAR: u32 = 0;
const JET_SKI: u32 = 14;
const HELICOPTER: u32 = 15;
const PLANE: u32 = 16;

/// The vehicle model's type (`vehicle::model_of`): planes, helicopters and blimps.
const TYPE_PLANE: u32 = 1;
const TYPE_HELICOPTER: u32 = 5;
const TYPE_BLIMP: u32 = 6;

/// What is kept between readings.
struct State {
    last: Option<Instant>,
    /// The model of the last reading, its kind, name and top speed (m/s, 0 unknown).
    model: u64,
    kind: u32,
    name: String,
    top: f32,
    cutscene: bool,
}

static STATE: Mutex<State> =
    Mutex::new(State { last: None, model: 0, kind: CAR, name: String::new(), top: 0.0, cutscene: false });

fn kind_of(model: u64, vehicle_type: u32) -> u32 {
    let one_of = |names: &[&str]| names.iter().any(|n| kinds::model_key(n) == model);
    match vehicle_type {
        TYPE_HELICOPTER => return HELICOPTER,
        TYPE_PLANE | TYPE_BLIMP => return PLANE,
        _ if one_of(&HELICOPTERS) => return HELICOPTER,
        _ if one_of(&PLANES) => return PLANE,
        _ if one_of(&JET_SKIS) => return JET_SKI,
        _ => {}
    }
    match kinds::category_of(model) {
        "Super cars" => 2,
        "Race cars" => 3,
        "Muscle cars" => 4,
        "SUVs" => 5,
        "Off-road" => 6,
        "City cars" => 7,
        "Trucks, vans & utility" => 8,
        "Emergency" => 9,
        "Military" => 10,
        "Motorcycles" => 11,
        "Bicycles" => 12,
        "Boats" => 13,
        "Aircraft" => PLANE,
        _ => CAR,
    }
}

/// The title's physics component of an entity id, and its velocity (m/s, world axes), with the
/// bytes each starts with in this build.
const PHYSICS_COMPONENT: (usize, [u8; 16]) =
    (0x050B_B780, [0xB8, 0x11, 0x05, 0, 0, 0x48, 0x8D, 0x15, 0x24, 0x3C, 0xB0, 0x05, 0xC4, 0xE2, 0x78, 0xF7]);
const PHYSICS_GET_VELOCITY: (usize, [u8; 16]) =
    (0x04E4_0A00, [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xF8]);

#[repr(C, align(16))]
struct Float4([f32; 4]);

/// The velocity of the entity with id `entity`.
///
/// # Safety
/// `base` is the mapped image of `mouselook::BUILD`, `entity` a live entity's id, on the script
/// thread.
unsafe fn velocity(base: usize, entity: u32) -> Option<[f32; 3]> {
    // SAFETY: inside the mapped image.
    let same = |f: (usize, [u8; 16])| unsafe { ((base + f.0) as *const [u8; 16]).read_unaligned() } == f.1;
    if !same(PHYSICS_COMPONENT) || !same(PHYSICS_GET_VELOCITY) {
        return None;
    }
    let mut v = Float4([0.0; 4]);
    // SAFETY: this build's functions (compared above), called as the title's velocity commands do.
    unsafe {
        let component: extern "win64" fn(u32) -> usize = std::mem::transmute(base + PHYSICS_COMPONENT.0);
        let get: extern "win64" fn(usize, *mut Float4) = std::mem::transmute(base + PHYSICS_GET_VELOCITY.0);
        let physics = component(entity);
        if physics == 0 {
            return None;
        }
        get(physics, &raw mut v);
    }
    let [x, y, z, _] = v.0;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some([x, y, z])
}

/// The engaged gear (0 reverse, 1 and up forward), the engine's speed and its redline (rpm), from
/// the transmission component (slot 0x10: gear `+0xE0`, redline `+0xC8`) and the engine component
/// (slot 0x12: rad/s at `+0x12C`). `None` for a vehicle without them, or values out of reason.
///
/// # Safety
/// As [`velocity`], `entity` a vehicle's id.
unsafe fn drivetrain(base: usize, entity: u32) -> Option<(i32, f32, f32)> {
    // SAFETY: the caller's; the components are pointer-checked.
    let (gear, redline, rpm) = unsafe {
        let gearbox = vehicle::vehicle_comp(base, entity, 0x10)?;
        let engine = vehicle::vehicle_comp(base, entity, 0x12)?;
        (
            ((gearbox + 0xE0) as *const i32).read_unaligned(),
            ((gearbox + 0xC8) as *const f32).read_unaligned(),
            ((engine + 0x12C) as *const f32).read_unaligned() * (60.0 / std::f32::consts::TAU),
        )
    };
    let sane = (0..=12).contains(&gear) && (1000.0..=20_000.0).contains(&redline) && (0.0..=30_000.0).contains(&rpm);
    sane.then_some((gear, rpm, redline))
}

/// A speedometer native that answers a number for the entity `reference`.
fn number(native: u64, reference: [u64; 2], flag: Option<bool>) -> Option<f32> {
    let mut args = Args(reference.to_vec());
    if let Some(flag) = flag {
        args = args.bool(flag);
    }
    let v = f32::from_bits(crate::bench::speedo_native(native, &args)?[0] as u32);
    v.is_finite().then_some(v)
}

/// Once a game frame on the title's script thread.
fn tick() {
    let unit = Unit::now();
    if unit == Unit::Off {
        return;
    }
    let Ok(mut s) = STATE.try_lock() else { return };
    if s.last.is_some_and(|t| t.elapsed() < EVERY) {
        return;
    }
    s.last = Some(Instant::now());
    match read(&mut s, unit) {
        Some(g) => overlay::show_gauge(g),
        None => overlay::hide_gauge(),
    }
}

fn read(s: &mut State, unit: Unit) -> Option<gauge::Gauge> {
    let (base, veh) = vehicle::player_vehicle()?;
    let cutscene = crate::bench::speedo_native(id::IS_CUTSCENE_PLAYING, &Args::new()).is_some_and(|r| r[0] as u32 != 0);
    if cutscene != s.cutscene {
        s.cutscene = cutscene;
        tracing::info!(cutscene, "speedometer: a cutscene {}", if cutscene { "plays, hidden" } else { "is over" });
    }
    if cutscene {
        return None;
    }
    // SAFETY: a live vehicle of this build's image, checked by `player_vehicle`.
    let (model, vehicle_type) = unsafe { vehicle::model_of(veh) }?;
    // SAFETY: as above: its id, its forward axis, its position's height.
    let (entity, forward, z) = unsafe {
        let f = |at: u64| ((veh + at) as *const f32).read_unaligned();
        (((veh + 0x9C) as *const u32).read_unaligned(), [f(0x50), f(0x54), f(0x58)], f(0x78))
    };
    // SAFETY: as above, on the script thread.
    let v = unsafe { velocity(base, entity) }?;
    if model != s.model {
        s.model = model;
        s.kind = kind_of(model, vehicle_type);
        s.name = kinds::name_of(model).unwrap_or_default().to_owned();
        s.top = crate::bench::script_reference(veh as usize)
            .and_then(|r| number(id::GET_VEHICLE_ESTIMATED_MAX_SPEED, r, None))
            .filter(|v| (1.0..400.0).contains(v))
            .unwrap_or(0.0);
        tracing::info!(
            model = format_args!("{model:#018x}"),
            vehicle_type,
            kind = s.kind,
            name = s.name,
            top_kmh = (s.top * 3.6).round(),
            "speedometer: a vehicle"
        );
    }
    let height = matches!(s.kind, HELICOPTER | PLANE)
        .then(|| crate::bench::script_reference(veh as usize))
        .flatten()
        .and_then(|r| number(id::GET_ENTITY_HEIGHT_ABOVE_GROUND, r, Some(true)));
    // SAFETY: as above.
    let drive = unsafe { drivetrain(base, entity) };
    Some(reading(s, unit, v, forward, z, height, drive))
}

/// The gauge of one reading.
fn reading(
    s: &State,
    unit: Unit,
    v: [f32; 3],
    forward: [f32; 3],
    z: f32,
    height: Option<f32>,
    drive: Option<(i32, f32, f32)>,
) -> gauge::Gauge {
    let speed = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let along = v[0] * forward[0] + v[1] * forward[1] + v[2] * forward[2];
    let mut flags = 0;
    // Without an engine to read, one that runs.
    if drive.is_none_or(|(_, rpm, _)| rpm > 100.0) {
        flags |= gauge::ENGINE_ON;
    }
    if along < -0.5 {
        flags |= gauge::REVERSING;
    }
    if unit == Unit::Mph {
        flags |= gauge::MPH;
    }
    // Clockwise from north (+y).
    let heading = forward[0].atan2(forward[1]).to_degrees().rem_euclid(360.0);
    // Only what the kind's gauge shows, so that the others' changes draw nothing new.
    let aircraft = matches!(s.kind, HELICOPTER | PLANE);
    let boat = matches!(s.kind, 13 | JET_SKI);
    gauge::Gauge {
        kind: s.kind,
        kmh: (speed * 3.6).round().min(9999.0) as u32,
        top_kmh: (s.top * 3.6).round() as u32,
        height_m: height.map(|h| h.round() as i32),
        altitude_m: if aircraft { z.round() as i32 } else { 0 },
        climb_dm: if aircraft { (v[2] * 10.0).round() as i32 } else { 0 },
        heading: if aircraft || boat { heading.round() as u16 % 360 } else { 0 },
        // The title's gear 0 is reverse, the gauge's -1.
        gear: drive.map(|(gear, _, _)| if gear == 0 { -1 } else { gear }),
        // To the 50: finer is not seen on the strip.
        rpm: drive.map(|(_, rpm, _)| (rpm / 50.0).round() as u32 * 50),
        redline: drive.map_or(0, |(_, _, redline)| redline.round() as u32),
        flags,
        name: s.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(kind: u32) -> State {
        State { last: None, model: 1, kind, name: "Test".into(), top: 50.0, cutscene: false }
    }

    #[test]
    fn the_units_read_back() {
        assert_eq!(Unit::parse("off"), Unit::Off);
        assert_eq!(Unit::parse("0"), Unit::Off);
        assert_eq!(Unit::parse("MPH"), Unit::Mph);
        assert_eq!(Unit::parse("km/h"), Unit::Kmh);
        assert_eq!(Unit::parse("1"), Unit::Kmh);
    }

    #[test]
    fn a_car_forward_and_back() {
        let g = reading(&state(3), Unit::Kmh, [0.0, 10.0, 0.0], [0.0, 1.0, 0.0], 5.0, None, Some((2, 3010.0, 6000.0)));
        assert_eq!((g.kmh, g.top_kmh, g.gear, g.rpm, g.redline), (36, 180, Some(2), Some(3000), 6000));
        assert_eq!(g.flags, gauge::ENGINE_ON);
        let g = reading(&state(3), Unit::Mph, [0.0, -3.0, 0.0], [0.0, 1.0, 0.0], 5.0, None, Some((0, 900.0, 6000.0)));
        assert_eq!(g.gear, Some(-1));
        assert_eq!(g.flags, gauge::ENGINE_ON | gauge::REVERSING | gauge::MPH);
    }

    #[test]
    fn east_is_90_degrees() {
        let g = reading(&state(13), Unit::Kmh, [0.0; 3], [1.0, 0.0, 0.0], 0.0, None, None);
        assert_eq!(g.heading, 90);
    }

    #[test]
    fn the_roster_gives_kinds_and_names() {
        let key = kinds::model_key("buccaneer");
        assert_eq!(kind_of(key, 0), 4);
        assert!(kinds::name_of(key).is_some_and(|n| n.contains("Buccaneer")));
        assert_eq!(kind_of(kinds::model_key("maverick"), 0), HELICOPTER);
        assert_eq!(kind_of(kinds::model_key("no such model"), TYPE_PLANE), PLANE);
        assert_eq!(kind_of(kinds::model_key("no such model"), 0), CAR);
    }
}
