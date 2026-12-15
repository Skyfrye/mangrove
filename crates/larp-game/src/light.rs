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
    // User 12-11: the first values (0.45 / 0.5 / 0.5) emptied the streets too much; three
    // quarters keeps them lived in.
    peds: 0.75,
    vehicles: 0.75,
    parked: 0.75,
    fields: &[("lod_scale", 0.75), ("small_cull_threshold", 2.0), ("vehicle_lod_bias", -0.25)],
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
        assert_eq!(field("lod_scale"), Some(0.75));
        assert_eq!(field("grass_lod"), None);
        assert!(PRESET.peds > 0.0 && PRESET.peds < 1.0 && PRESET.vehicles > 0.0 && PRESET.vehicles < 1.0);
    }

    #[test]
    fn the_start_line_names_every_value() {
        let d = describe("at least 0.667");
        assert!(d.starts_with("peds x0.75, vehicles x0.75, parked x0.75, lod_scale 0.75, small_cull_threshold 2, vehicle_lod_bias -0.25"), "{d}");
        assert!(d.ends_with("render scale at least 0.667"), "{d}");
    }
}
