//! Light mode (`larp_game::light`): fewer people and cars, a shorter detail distance and a
//! larger render size, for low-end PCs. On by `light_mode = on` (settings.ini, F10's Picture
//! page) or `LARP_LIGHT=1` (which wins), which the launcher's choice sets.
//!
//! - People and cars: every game frame, on the script thread, the population multipliers for
//!   the frame are called with the preset's values (`tick`, from the tick the bench uses: the
//!   entry of `PLAYER_PED_ID`, which the title's scripts call every frame, `crate::bench`). A
//!   change in F10 takes effect at once while the tick is in; the tick is put in at the start
//!   only when Light mode is on then.
//! - The fields of the title's settings block (`lod_scale`, `small_cull_threshold`,
//!   `vehicle_lod_bias`): their values go into the block at the title's applies
//!   (`crate::settings` `applying`) where settings.ini and the environment leave them at
//!   default, as fixed at the start ([`fix_at_start`]).
//! - The world LOD scale the apply makes of `lod_scale` is held every frame ([`hold_lod_scale`],
//!   from the settings manager's update condition): the title's LOD start-up stores 1.0 over it
//!   after the first apply.
//! - The render size: `render_scale_floor`'s default while Light mode was on at the start
//!   ([`render_floor`]).
//!
//! - The standalone switches (`LARP_PED_DENSITY`, `LARP_VEH_DENSITY`, `LARP_LOD_SCALE`,
//!   `larp_game::light`): each sets its part with or without Light mode and wins over Light's
//!   value for it. Menyoo DX12 wins over both: a part its `menyooConfig.ini` sets is left to it
//!   ([`menyoo_sets`]), and its LOD scale is the title's this-frame override
//!   (`OVERRIDE_LODSCALE_THIS_FRAME`, title+0x3e57bb0), which the per-frame LOD setup blends to
//!   in place of the scale held here.
//!
//! Log lines (target `larp_hle::light`): the start line `light mode: on (...)` or
//! `light mode: off`, the first density call, the hold's corrections (at most 16).

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

use larp_game::light::PRESET;

/// Light mode now (people and cars follow it).
static ON: AtomicBool = AtomicBool::new(false);
/// Light mode at the start (the fields, the LOD hold and the render size follow it).
static AT_START: AtomicBool = AtomicBool::new(false);
/// The start was seen ([`fix_at_start`]).
static FIXED: AtomicBool = AtomicBool::new(false);
/// The density natives are called each frame (the tick is in).
static TICKING: AtomicBool = AtomicBool::new(false);
/// The world LOD scale to hold, f32 bits; 0 = nothing (the title's own).
static LOD_WANT: AtomicU32 = AtomicU32::new(0);
/// Where the title keeps its world LOD scale (0 until known).
static LOD_AT: AtomicUsize = AtomicUsize::new(0);
/// Corrections said so far (16 lines a run at most).
static LOD_SAID: AtomicU8 = AtomicU8::new(0);
/// Corrections made so far.
static LOD_PUT: AtomicU32 = AtomicU32::new(0);
/// Menyoo DX12 sets people / cars itself ([`menyoo_sets`]).
static MENYOO_PEDS: AtomicBool = AtomicBool::new(false);
static MENYOO_CARS: AtomicBool = AtomicBool::new(false);

/// The standalone switches as read at the first ask.
struct Switches {
    peds: Option<f32>,
    cars: Option<f32>,
    lod: Option<f32>,
}

fn switches() -> &'static Switches {
    static S: std::sync::OnceLock<Switches> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        use larp_game::light::{LOD_SWITCH, PED_SWITCH, VEH_SWITCH, density_switch, lod_switch};
        let var = |k: &str| std::env::var(k).ok();
        Switches {
            peds: density_switch(var(PED_SWITCH).as_deref()),
            cars: density_switch(var(VEH_SWITCH).as_deref()),
            lod: lod_switch(var(LOD_SWITCH).as_deref()),
        }
    })
}

/// `LARP_LOD_SCALE`'s value: the settings block's `lod_scale` this run, before settings.ini.
pub fn lod_switch() -> Option<f64> {
    switches().lod.map(f64::from)
}

/// A density switch is set: the tick goes in for it even with Light mode off.
pub fn density_switched() -> bool {
    switches().peds.is_some() || switches().cars.is_some()
}

/// Menyoo DX12 was loaded and its settings file sets people (`peds`) or cars (`cars`) itself:
/// those parts are left to it (`apps/larp` `menyoo`, at its load). `said`: with which lines.
pub fn menyoo_sets(peds: bool, cars: bool, said: &str) {
    MENYOO_PEDS.store(peds, Ordering::Relaxed);
    MENYOO_CARS.store(cars, Ordering::Relaxed);
    if peds || cars {
        tracing::info!(
            "light: Menyoo DX12's settings set {} ({said}); ours leave {} to it",
            match (peds, cars) {
                (true, true) => "people and cars",
                (true, false) => "people",
                _ => "cars",
            },
            if peds && cars { "both" } else { "that" }
        );
    }
}

/// Light mode on or off from now on (the option's value at the start and each change in F10).
pub fn set(on: bool) {
    let was = ON.swap(on, Ordering::Relaxed);
    if FIXED.load(Ordering::Relaxed) && was != on {
        tracing::info!(
            "light mode: {} from now on for people and cars{}; the distances and the render size {} until the next start",
            if on { "on" } else { "off" },
            if TICKING.load(Ordering::Relaxed) { "" } else { " (not this run: the tick is put in only when Light mode is on at the start)" },
            if AT_START.load(Ordering::Relaxed) { "stay Light's" } else { "stay the title's" }
        );
    }
}

/// Light mode is on now.
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Light mode was on at the start: what it sets beyond people and cars applies this run.
pub fn at_start() -> bool {
    AT_START.load(Ordering::Relaxed)
}

/// The start's value is the one the run keeps for the fields and the render size.
pub fn fix_at_start() {
    if !FIXED.swap(true, Ordering::Relaxed) {
        AT_START.store(ON.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}

/// The value Light mode puts into the field of option `key` this run, if any.
pub fn field(key: &str) -> Option<f64> {
    if at_start() { larp_game::light::field(key) } else { None }
}

/// `render_scale_floor`'s default: Light mode's floor while it was on at the start, else none.
pub fn render_floor() -> f64 {
    if at_start() { PRESET.render_floor } else { 0.0 }
}

/// The start line. `fields`: each Light field's option and its value from settings.ini or the
/// environment (which wins over Light's); `floor`: `render_scale_floor`'s.
pub fn said_at_start(fields: &[(&str, Option<f64>)], floor: Option<f64>) {
    let sw = switches();
    if sw.peds.is_some() || sw.cars.is_some() || sw.lod.is_some() {
        let show = |v: Option<f32>| v.map_or("-".to_owned(), |v| format!("{v}"));
        tracing::info!(
            "light switches: people x{}, cars x{}, object detail distance {} (LARP_PED_DENSITY, LARP_VEH_DENSITY, LARP_LOD_SCALE; - is unset)",
            show(sw.peds),
            show(sw.cars),
            show(sw.lod)
        );
    }
    if !at_start() {
        tracing::info!("light mode: off");
        return;
    }
    let render = match floor {
        Some(f) => format!("at least {f:.3} (render_scale_floor set; Light's {:.3} not taken)", PRESET.render_floor),
        None if PRESET.render_floor > 0.0 => format!("at least {:.3} each side while the upscaler mode is console", PRESET.render_floor),
        None => "the console's".to_owned(),
    };
    let kept: Vec<String> = fields
        .iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k} {v} (settings.ini or the environment wins)")))
        .collect();
    tracing::info!(
        "light mode: on ({}){}",
        larp_game::light::describe(&render),
        if kept.is_empty() { String::new() } else { format!("; kept: {}", kept.join(", ")) }
    );
}

/// What F10 says beside the option.
pub fn status() -> String {
    match (on(), at_start(), TICKING.load(Ordering::Relaxed)) {
        (true, true, _) => "on".to_owned(),
        (true, false, _) => "people and cars from the next start; distances and render size from the next start".to_owned(),
        (false, true, true) => "people and cars as the title's; distances and render size Light's until the next start".to_owned(),
        (false, true, false) => "distances and render size Light's until the next start".to_owned(),
        (false, false, _) => String::new(),
    }
}

/// The tick is put in: people and cars follow [`on`] each frame.
pub fn ticking() {
    TICKING.store(true, Ordering::Relaxed);
}

/// The population multipliers for this frame as (native, value); `None` for a part nobody
/// lowers. People: `LARP_PED_DENSITY`, else Light's while it is on; cars: `LARP_VEH_DENSITY`
/// (parked cars too), else Light's. A part Menyoo DX12 sets is left to it. The ped, scenario ped
/// and ambient ped multipliers take the people's value, the vehicle and random vehicle ones the
/// cars', the parked one the parked cars'.
pub fn densities() -> [Option<(u64, f32)>; 6] {
    use crate::bench::natives::id;
    let sw = switches();
    let light = on();
    let pick = |own: Option<f32>, preset: f32, menyoo: &AtomicBool| {
        if menyoo.load(Ordering::Relaxed) { None } else { own.or(light.then_some(preset)) }
    };
    let peds = pick(sw.peds, PRESET.peds, &MENYOO_PEDS);
    let cars = pick(sw.cars, PRESET.vehicles, &MENYOO_CARS);
    let parked = pick(sw.cars, PRESET.parked, &MENYOO_CARS);
    [
        peds.map(|v| (id::SET_PED_DENSITY_MULTIPLIER_THIS_FRAME, v)),
        peds.map(|v| (id::SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME, v)),
        peds.map(|v| (id::SET_AMBIENT_PED_DENSITY_MULTIPLIER_THIS_FRAME, v)),
        cars.map(|v| (id::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, v)),
        cars.map(|v| (id::SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, v)),
        parked.map(|v| (id::SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, v)),
    ]
}

/// The natives Light mode calls.
pub const NATIVES: &[u64] = &[
    crate::bench::natives::id::PLAYER_PED_ID,
    crate::bench::natives::id::SET_PED_DENSITY_MULTIPLIER_THIS_FRAME,
    crate::bench::natives::id::SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME,
    crate::bench::natives::id::SET_AMBIENT_PED_DENSITY_MULTIPLIER_THIS_FRAME,
    crate::bench::natives::id::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME,
    crate::bench::natives::id::SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME,
    crate::bench::natives::id::SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME,
];

/// Where the title keeps its world LOD scale (`larp_game::hooks::LodScale`, the image's base
/// added).
pub fn lod_scale_at(at: usize) {
    LOD_AT.store(at, Ordering::Relaxed);
}

/// The value the settings block's `lod_scale` gets at the title's apply (`None`: the title's
/// own, nothing held).
pub fn lod_want(v: Option<f64>) {
    LOD_WANT.store(v.map_or(0, |v| (v as f32).to_bits()), Ordering::Relaxed);
}

/// One look at the world LOD scale at `at`: `want` written where it differs; the value found,
/// when it wrote.
fn hold(want: u32, at: usize) -> Option<u32> {
    if want == 0 || at == 0 {
        return None;
    }
    // SAFETY: `at` is the title's f32 global the hooks table names (image base added before
    // the title ran), or a test's cell; read and written whole, as the title's own stores do.
    let was = unsafe { (at as *const u32).read_volatile() };
    if was == want {
        return None;
    }
    // SAFETY: as above.
    unsafe { (at as *mut u32).write_volatile(want) };
    Some(was)
}

/// Puts the asked world LOD scale back where the title has replaced it (its LOD start-up
/// stores 1.0, title+0x1df504d). From the settings manager's update condition, every frame.
pub fn hold_lod_scale() {
    let want = LOD_WANT.load(Ordering::Relaxed);
    let Some(was) = hold(want, LOD_AT.load(Ordering::Relaxed)) else { return };
    let n = LOD_PUT.fetch_add(1, Ordering::Relaxed) + 1;
    if LOD_SAID.load(Ordering::Relaxed) < 16 {
        LOD_SAID.fetch_add(1, Ordering::Relaxed);
        tracing::info!(
            "light: object detail distance put back to {} (the title had {}; {n} so far)",
            f32::from_bits(want),
            f32::from_bits(was)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hold_writes_only_a_differing_value() {
        let mut cell = 1.0f32.to_bits();
        let at = std::ptr::addr_of_mut!(cell) as usize;
        assert_eq!(hold(0.75f32.to_bits(), at), Some(1.0f32.to_bits()));
        // SAFETY: the test's own cell.
        assert_eq!(f32::from_bits(unsafe { (at as *const u32).read_volatile() }), 0.75);
        assert_eq!(hold(0.75f32.to_bits(), at), None);
        assert_eq!(hold(0, at), None, "nothing asked: the title's own stays");
        assert_eq!(hold(0.75f32.to_bits(), 0), None, "no global known");
    }

    #[test]
    fn densities_follow_the_switch_and_the_preset() {
        set(true);
        let d = densities().map(|n| n.expect("on"));
        assert_eq!(d[0].1, PRESET.peds);
        assert_eq!(d[3].1, PRESET.vehicles);
        assert_eq!(d[5].1, PRESET.parked);
        assert!(d.iter().all(|n| NATIVES.contains(&n.0)));
        menyoo_sets(true, false, "ped_density 0.40");
        let d = densities();
        assert!(d[..3].iter().all(Option::is_none) && d[3..].iter().all(Option::is_some), "Menyoo's people win");
        menyoo_sets(false, false, "");
        set(false);
        assert!(densities().iter().all(Option::is_none));
    }
}
