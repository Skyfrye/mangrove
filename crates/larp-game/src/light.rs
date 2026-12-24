//! Light mode (`light_mode` in settings.ini and F10's Picture page, `LARP_LIGHT=1`, the
//! launcher's choice): one preset for low-end PCs, fewer people and cars and a shorter detail
//! distance, with the card time it frees spent on a larger render size
//! (`larp_hle::light`, `larp_hle::settings`).
//!
//! What it changes, and why each is in or out (read in the 1.0.2.1 executable, 2026-12-11):
//!
//! - People and cars: the title's population multipliers for this frame, through its own script
//!   natives (`SET_PED_DENSITY_MULTIPLIER_THIS_FRAME` and the scenario, ambient, vehicle, random
//!   vehicle and parked vehicle ones), called every frame on the script thread. Each handler
//!   takes the smaller of what it is given and what was asked before in the same frame (a
//!   `vminss` into the frame's multiplier), so a mission that asks for fewer still gets fewer,
//!   and the multipliers only scale the ambient population: a script's own peds and vehicles
//!   (`CREATE_PED`, `CREATE_VEHICLE`, cutscenes) are not made through them.
//! - `lod_scale` (+0x524): the settings apply stores it into the world LOD scale global
//!   (title+0xa15e200) and makes the LOD distance in metres from it (title+0x6b520b0); the
//!   per-frame LOD setup divides by the scale. The title's LOD start-up (title+0x1df5040)
//!   stores 1.0 over the scale again later, so the value is held every frame
//!   (`larp_hle::light::hold_lod_scale`).
//! - `small_cull_threshold` (+0x55c): the apply stores it into a global (title+0x684984c) that
//!   six culling setups copy into their state when they are made (title+0x1da430 and others).
//!   Only the apply writes it.
//! - `vehicle_lod_bias` (+0x5d4): the apply stores it (title+0x8fe0850); the vehicle LOD
//!   distance is `(bias + 1) x` the model's own distance (title+0x5518790), so -0.25 is three
//!   quarters of it. Only the apply writes it.
//!
//! Left out ([`LEFT_OUT`]): the fields the title's apply does not read or whose effect is not
//! card time.
//!
//! The render size ([`Preset::render_floor`]) is the `render_scale_floor` option's default
//! while Light mode is on: the least part of the output each side renders at while the
//! upscaler mode is `console`; a larger console render size is kept.

/// The standalone switches, each off by default: people (`LARP_PED_DENSITY`, 0 to 1: the ped,
/// scenario ped and ambient ped multipliers), cars (`LARP_VEH_DENSITY`, 0 to 1: the vehicle,
/// random vehicle and parked vehicle multipliers) and the object detail distance
/// (`LARP_LOD_SCALE`, 0.1 to 1: the settings block's `lod_scale`, held every frame). Each wins
/// over Light mode's value for its part, and works without Light mode. Ported in our own form
/// from Menyoo DX12 v4.3.1 (MIT, joeplenty), whose World menu sets the same three every frame
/// (its population globals and `OVERRIDE_LODSCALE_THIS_FRAME`).
pub const PED_SWITCH: &str = "LARP_PED_DENSITY";
pub const VEH_SWITCH: &str = "LARP_VEH_DENSITY";
pub const LOD_SWITCH: &str = "LARP_LOD_SCALE";

/// A switch's number within `lo..=1` (clamped); `None` while unset, empty or not a number.
fn fraction(text: Option<&str>, lo: f32) -> Option<f32> {
    let v: f32 = text?.trim().parse().ok()?;
    v.is_finite().then(|| v.clamp(lo, 1.0))
}

/// `LARP_PED_DENSITY` or `LARP_VEH_DENSITY`'s value: 0 to 1.
pub fn density_switch(text: Option<&str>) -> Option<f32> {
    fraction(text, 0.0)
}

/// `LARP_LOD_SCALE`'s value: 0.1 to 1.
pub fn lod_switch(text: Option<&str>) -> Option<f32> {
    fraction(text, 0.1)
}

/// What Menyoo DX12's `menyooConfig.ini` sets of the population.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MenyooPopulation {
    /// It sets people, and cars, to anything but the title's own: there Menyoo wins and ours step
    /// aside.
    pub peds: bool,
    pub cars: bool,
    /// The lines that do, for the log: "ped_density 0.40, disable_all_traffic true".
    pub said: String,
}

/// Menyoo DX12's own population settings in its `menyooConfig.ini` (`ped_density`,
/// `veh_density`, `disable_all_traffic`, in any of the sections its reader takes).
pub fn menyoo_population(ini: &str) -> MenyooPopulation {
    let mut out = MenyooPopulation::default();
    let mut section = String::new();
    for line in ini.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        if !matches!(section.as_str(), "" | "world" | "population" | "settings") {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        let set = |v: &str| v.parse::<f32>().is_ok_and(|x| x.is_finite() && (x - 1.0).abs() > 1e-4);
        let sets = match k.as_str() {
            "ped_density" if set(v) => &mut out.peds,
            "veh_density" if set(v) => &mut out.cars,
            "disable_all_traffic" if matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "on" | "yes") => &mut out.cars,
            _ => continue,
        };
        *sets = true;
        if !out.said.is_empty() {
            out.said.push_str(", ");
        }
        out.said.push_str(&format!("{k} {v}"));
    }
    out
}

/// The values Light mode runs with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    /// People: the ped, scenario ped and ambient ped multipliers.
    pub peds: f32,
    /// Cars: the vehicle and random vehicle multipliers.
    pub vehicles: f32,
    /// Parked cars.
    pub parked: f32,
    /// Fields of the title's settings block (by their option's key) and the value Light mode
    /// puts in where settings.ini and the environment leave the option at default.
    pub fields: &'static [(&'static str, f64)],
    /// The least render part each side while the upscaler mode is `console`
    /// (`render_scale_floor`); 0 leaves the console's own.
    pub render_floor: f64,
}

/// Light mode's values.
pub const PRESET: Preset = Preset {
    // 12-11: the first values (0.45 / 0.5 / 0.5) emptied the streets too much, so three quarters
    // until build 57. 12-17: half again, with half the object detail distance: the owner asked for
    // the three levers on (people, cars, detail distance). Against three quarters on two RTX 5080
    // PCs (Series S): street 14.31 to 12.93 ms at night (8 threads) and 12.92 to 12.73 by day;
    // drives 0.3 to 1.6 ms less at the car and the bike. Stills at the street and in four drive
    // pairs: traffic and far buildings there, nothing missing. Too empty: raise peds and cars first.
    peds: 0.5,
    vehicles: 0.5,
    parked: 0.5,
    fields: &[("lod_scale", 0.5), ("small_cull_threshold", 2.0), ("vehicle_lod_bias", -0.25)],
    // light1 (12-11, Series X native, walk5): Light saved 1.2 ms of 24.0 ms card time a frame
    // (card 97 % busy) and 157 MB of card memory. Render pixels cost ~1.06 ms per million on
    // that card (2560x1440 vs 1920x1088 render, 12-08). On a Series S 1080p output, balanced
    // (1120x624) adds ~0.18 M pixels to half's 960x544, about a third of what Light frees;
    // quality (1280x720) would spend about all of it and put an 8 GB laptop card over its
    // budget before (12-10). A Series X at 1440p or below already renders every line.
    render_floor: 0.58,
};

/// Fields looked at for Light mode and left out, with the reason.
pub const LEFT_OUT: &[(&str, &str)] = &[
    ("grass_lod", "the title's settings apply never reads it and no reader was found; the 12-08 sweep saw no change"),
    ("vehicle_hd_count", "the title's settings apply never reads it and no reader was found; the 12-08 sweep saw no change"),
    (
        "tex_lod_scale_*",
        "read (one texture-request function scales by them), but they trade texture sharpness for card memory, not card time; texture_detail is the memory option",
    ),
    ("shadow distance", "the settings block has no shadow distance field"),
];

/// The value Light mode puts into the field of option `key`, if it sets that one.
pub fn field(key: &str) -> Option<f64> {
    PRESET.fields.iter().find(|f| f.0 == key).map(|f| f.1)
}

/// The start line's text: what Light mode runs with.
pub fn describe(render: &str) -> String {
    let fields: Vec<String> = PRESET
        .fields
        .iter()
        .map(|(k, v)| {
            let t = format!("{v:.3}");
            format!("{k} {}", t.trim_end_matches('0').trim_end_matches('.'))
        })
        .collect();
    format!(
        "peds x{}, vehicles x{}, parked x{}, {}, render scale {render}",
        PRESET.peds,
        PRESET.vehicles,
        PRESET.parked,
        fields.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{SETTINGS, Target};

    /// Every field Light mode sets is a field option of the table, not on the title's restart
    /// list, and its value lies inside the option's range of choices.
    #[test]
    fn the_preset_sets_live_fields_within_their_range() {
        for (key, v) in PRESET.fields {
            let s = SETTINGS.iter().find(|s| s.key == *key).unwrap_or_else(|| panic!("{key} is an option"));
            let Target::Field { at, .. } = s.target else { panic!("{key} is a field") };
            assert!(!crate::settings::on_restart_list(at), "{key} takes no frame reset");
            let lo = s.choices.iter().map(|c| c.value).fold(f64::MAX, f64::min);
            let hi = s.choices.iter().map(|c| c.value).fold(f64::MIN, f64::max);
            assert!((lo..=hi).contains(v), "{key} {v} within {lo}..{hi}");
        }
        assert_eq!(field("lod_scale"), Some(0.5));
        assert_eq!(field("grass_lod"), None);
        assert!(PRESET.peds > 0.0 && PRESET.peds < 1.0 && PRESET.vehicles > 0.0 && PRESET.vehicles < 1.0);
    }

    #[test]
    fn the_switches_take_fractions_and_menyoo_its_own() {
        assert_eq!(density_switch(Some(" 0.5 ")), Some(0.5));
        assert_eq!(density_switch(Some("2")), Some(1.0));
        assert_eq!(density_switch(Some("-1")), Some(0.0));
        assert_eq!(density_switch(Some("x")), None);
        assert_eq!(density_switch(None), None);
        assert_eq!(lod_switch(Some("0.01")), Some(0.1));
        assert_eq!(lod_switch(Some("nan")), None);
        let read = |ini: &str| {
            let m = menyoo_population(ini);
            (m.peds, m.cars, m.said)
        };
        let is = |peds, cars, said: &str| (peds, cars, said.to_owned());
        assert_eq!(read("[settings]\r\nped_density = 1.00\r\nveh_density = 1.00\r\n"), is(false, false, ""));
        assert_eq!(read("[world]\nped_density = 0.40\n"), is(true, false, "ped_density 0.40"));
        assert_eq!(read("[population]\nveh_density = 2\ndisable_all_traffic = true\n"), is(false, true, "veh_density 2, disable_all_traffic true"));
        assert_eq!(read("[keys]\nped_density = 0.2\n"), is(false, false, ""));
    }

    #[test]
    fn the_start_line_names_every_value() {
        let d = describe("at least 0.667");
        assert!(d.starts_with("peds x0.5, vehicles x0.5, parked x0.5, lod_scale 0.5, small_cull_threshold 2, vehicle_lod_bias -0.25"), "{d}");
        assert!(d.ends_with("render scale at least 0.667"), "{d}");
    }
}
