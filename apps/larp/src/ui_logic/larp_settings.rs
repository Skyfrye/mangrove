// Ported from Ignition's LarpSettings.cs, (c) 2026 zro, MIT License
//! LarpSettings.cs: the settings the pages show, onto Mangrove's files. Ignition's `Option` table
//! (key, section, group, choices, default, one-line `About`, `OldKeys`, `Lowest`, `Detect`) is
//! `launcher::items` here (the same rows the launcher's Settings page is made from); this module
//! gives them Ignition's API: read and write one option, read them all, describe an option, the
//! per-PC recommendation (`autoset.rs`, the rules `Detect` was), and the options the user asked
//! to have by name, each with a one-line description.
//!
//! Where the values live: `%LOCALAPPDATA%\mangrove\data\<title id>\settings.ini` (the title's and
//! the layer's options, as F10 edits them), options.ini (the launcher's keys and `switches`) and
//! bindings.ini (keys, see `dilih_keymap.rs`).

use crate::autoset;
use crate::pcscan::Scan;
use crate::play::launcher::items::{self, Files, Item, Rec, Store, Tab};

use super::Package;

/// One option, as Ignition's `LarpSettings.Option`.
#[derive(Clone, Debug)]
pub struct LarpOption {
    /// The item's id: `s:key` (settings.ini), `o:key` (options.ini) or `w:NAME` (a switch).
    pub id: String,
    /// The key (a settings.ini key, an options.ini key or a `LARP_` name).
    pub key: String,
    /// settings.ini's section (`picture` or `untested`); empty for the others.
    pub section: &'static str,
    pub group: &'static str,
    pub tab: Tab,
    pub label: String,
    /// The one line on what it does (Ignition's `About`).
    pub about: String,
    /// (stored value, shown text).
    pub choices: Vec<(String, String)>,
}

impl LarpOption {
    fn of(item: &Item) -> LarpOption {
        let (key, section) = match &item.store {
            Store::Settings { key, section } => ((*key).to_owned(), *section),
            Store::Option(key) => ((*key).to_owned(), ""),
            Store::Switch(name) => ((*name).to_owned(), ""),
        };
        LarpOption { id: item.id.clone(), key, section, group: item.group, tab: item.tab, label: item.label.clone(), about: item.about.clone(), choices: item.choices.clone() }
    }
}

/// Every option, in the order the pages show them (Ignition's `LarpSettings.Options`).
pub fn options() -> Vec<LarpOption> {
    let mut v: Vec<LarpOption> = items::all().iter().map(LarpOption::of).collect();
    // The built-in mods' switches live in items::mods (the folder only matters to the native-mods row).
    for m in items::mods(std::path::Path::new("")) {
        let o = LarpOption::of(&m.item);
        if !v.iter().any(|x| x.id == o.id) {
            v.push(o);
        }
    }
    v
}

/// The groups of a tab (Ignition's `Groups`).
pub fn groups(tab: Tab) -> &'static [&'static str] {
    items::groups(tab)
}

fn item_of(id: &str) -> Option<Item> {
    items::all().into_iter().chain(items::mods(std::path::Path::new("")).into_iter().map(|m| m.item)).find(|i| i.id == id)
}

/// The option by its id or its key.
pub fn find(id_or_key: &str) -> Option<LarpOption> {
    options().into_iter().find(|o| o.id == id_or_key || o.key.eq_ignore_ascii_case(id_or_key))
}

/// The two files the options live in, read now.
pub fn load(pkg: &Package) -> Files {
    Files::load(&pkg.settings_ini(), &pkg.options_ini())
}

/// The value now, as stored (`default` for a settings.ini key that is not set).
pub fn read(pkg: &Package, id_or_key: &str) -> Option<String> {
    let item = item_of(&find(id_or_key)?.id)?;
    Some(item.current(&load(pkg)))
}

/// Every option's value now, keyed by id.
pub fn read_all(pkg: &Package) -> Vec<(String, String)> {
    let f = load(pkg);
    items::all().iter().map(|i| (i.id.clone(), i.current(&f))).collect()
}

/// Writes one option through its file at once (comments and unknown keys stay, the write is
/// atomic); `value` must be one of the option's choices.
pub fn write(pkg: &Package, id_or_key: &str, value: &str) -> Result<(), String> {
    let o = find(id_or_key).ok_or_else(|| format!("no option {id_or_key}"))?;
    let item = item_of(&o.id).ok_or("no such option")?;
    if !item.choices.iter().any(|(v, _)| v.eq_ignore_ascii_case(value)) && o.id != "o:build_library" {
        return Err(format!("{value} is not a value of {}", o.label));
    }
    if o.id == "o:build_library" && !value.is_empty() {
        super::setup::library_problem(pkg, std::path::Path::new(value))?;
    }
    let mut f = load(pkg);
    item.set(&mut f, value)
}

/// Every option of the Graphics and Quality tabs back to its default, in one write per file:
/// settings.ini's keys to `default` (the console's own value, as F10's "Reset all to defaults"),
/// those tabs' switches out of options.ini's `switches`. The launcher's own keys (console, game
/// folder, builds), the other switches and bindings.ini stay, and so do comments and unknown keys.
/// The number of options that were not at their default.
pub fn reset_graphics(pkg: &Package) -> Result<usize, String> {
    reset_where(pkg, |i| matches!(i.tab, Tab::Picture | Tab::Quality))
}

/// [`reset_graphics`] for the options `which` picks (settings.ini keys and switches; options.ini's own
/// keys are left to the caller). The number of options that were not at their default.
pub fn reset_where(pkg: &Package, which: impl Fn(&Item) -> bool) -> Result<usize, String> {
    let mut f = load(pkg);
    let (mut settings, mut switches) = (0, 0);
    for item in items::all().into_iter().filter(|i| which(i)) {
        match &item.store {
            Store::Settings { key, section } if item.current(&f) != "default" => {
                f.settings.set(Some(section), key, "default");
                settings += 1;
            }
            Store::Switch(name) if !item.current(&f).is_empty() => {
                let mut s = crate::play::launcher::ini::Switches::parse(&f.options.get("switches").unwrap_or_default());
                s.set(name, None);
                f.options.set(None, "switches", &s.text());
                switches += 1;
            }
            _ => {}
        }
    }
    if settings > 0 {
        f.settings.save()?;
    }
    if switches > 0 {
        f.options.save()?;
    }
    Ok(settings + switches)
}

/// The options.ini keys a graphics mode puts back with the rest ([`reset_for_preset`]): the start
/// and memory rows (console, Light mode at start, cap, output size, ultrawide, streaming budget,
/// texture detail). The add-ons owned, the keys, downloads, checks, builds and mods stay.
const PRESET_OPTIONS: &[&str] = &["console", "light", "frame_rate", "resolution", "ultrawide", "stream_budget", "texture_detail"];

/// Where the title keeps its own system settings (graphics, advanced graphics, video): the values
/// its Graphics tab writes and its next start reads.
pub fn title_settings_xml(pkg: &Package) -> std::path::PathBuf {
    pkg.title_data().join("storage").join("settings").join("settings.xml")
}

/// What every graphics mode and BEST PERFORMANCE does first (owner 12-18: "first reset all setting
/// both ours and in game then set them based on the preset"): every settings.ini option back to
/// `default`, every switch of the Picture and Quality tabs out, the start and memory rows of
/// options.ini back to their defaults ([`PRESET_OPTIONS`]), and the title's own settings file moved
/// aside (to `settings.xml.before-preset`, the one before it replaced), so the title starts from
/// its console values and none of its own choices (an ultra level set in its Graphics tab) stays
/// under the mode. Keys, mods, the game folder, builds and the player's profile save stay. The
/// number of options (and files) put back.
pub fn reset_for_preset(pkg: &Package) -> Result<usize, String> {
    let mut n = reset_where(pkg, |i| matches!(i.store, Store::Settings { .. }) || (matches!(i.store, Store::Switch(_)) && i.tab != Tab::Pc))?;
    let mut f = load(pkg);
    let mut options = 0;
    for item in items::all() {
        if let Store::Option(key) = item.store {
            let default = items::option_default(key);
            if PRESET_OPTIONS.contains(&key) && item.current(&f) != default {
                item.set(&mut f, &default)?;
                options += 1;
            }
        }
    }
    n += options;
    let xml = title_settings_xml(pkg);
    if xml.is_file() {
        let aside = xml.with_extension("xml.before-preset");
        let _ = std::fs::remove_file(&aside);
        std::fs::rename(&xml, &aside).map_err(|e| format!("{}: {e}", xml.display()))?;
        n += 1;
    }
    Ok(n)
}

/// The text shown for a stored value of an option.
pub fn describe(id_or_key: &str, value: &str) -> String {
    find(id_or_key).and_then(|o| item_of(&o.id)).map_or_else(|| value.to_owned(), |i| i.shown(value))
}

/// Ignition's `Lowest`: the value of an option that costs the least (low, off, the smallest
/// choice); None where there is no such value.
pub fn lowest(o: &LarpOption) -> Option<String> {
    let rank = |v: &str| match v {
        "low" | "off" => Some(0),
        "performance" | "ultra performance" => Some(1),
        _ => None,
    };
    o.choices.iter().filter(|(v, _)| v != "default").filter_map(|(v, _)| rank(v).map(|r| (r, v))).min().map(|(_, v)| v.clone())
}

/// The per-PC recommendation (Ignition's `Detect`): what the rule table gives for this PC and the
/// console, as the items' own `Rec`s, each with the reason.
pub fn detect(scan: &Scan, series_s: bool) -> Vec<Rec> {
    autoset::recommendations(scan, series_s).into_iter().map(|(name, value, why)| Rec { name, value, why }).collect()
}

/// The recommendation for one option, when the rules give one that is a choice of it.
pub fn recommendation(recs: &[Rec], id_or_key: &str) -> Option<Rec> {
    let item = item_of(&find(id_or_key)?.id)?;
    items::rec_of(&item, recs).cloned()
}

/// What the user asked to have by name: the option, a one-line description (Ignition's style) and
/// the choice the PC's recommendation gives is looked up with [`recommendation`].
#[derive(Clone, Debug)]
pub struct Named {
    pub name: &'static str,
    pub id: &'static str,
    pub description: &'static str,
}

/// The options asked for by name, with Ignition-style one-line descriptions.
pub const NAMED: &[Named] = &[
    Named { name: "Light mode", id: "s:light_mode", description: "Fewer people and cars, and less detail far away. Helps weaker PCs run smoother." },
    Named { name: "Frame generation", id: "s:frame_generation", description: "Adds extra, computer-made frames between the real ones so motion looks smoother: off, 2x or 3x (4x on RTX 50 cards)." },
    Named { name: "Frame generation gate", id: "w:LARP_FG_GATE", description: "Turns frame generation down when the game runs slowly, so shadows do not smear." },
    Named { name: "Upscaler", id: "s:upscaler", description: "How the game scales its picture up to your screen: the game's own, DLSS or FSR (both give more fps), or DLSS Ray Reconstruction for cleaner lighting." },
    Named { name: "Upscaler mode", id: "s:upscaler_mode", description: "How sharp or how fast the upscaler is. Quality looks best; Performance gives the most fps." },
    Named { name: "Render scale", id: "s:render_scale_floor", description: "The lowest picture size the game may draw at before scaling it up, as a share of your screen. Only used with the Console mode." },
    Named { name: "DLSS Ray Reconstruction", id: "s:upscaler", description: "Uses NVIDIA's DLSS and also cleans up the ray-traced light and reflections. For GeForce RTX cards." },
    Named { name: "Series X look", id: "w:LARP_X_LOOK", description: "Makes fog, light beams and water reflections look like they do on the Xbox Series X." },
    Named { name: "Water reflection size", id: "s:water_reflection_res_x", description: "How detailed the reflections in water are. Bigger looks better and costs more fps." },
    Named { name: "Volumetrics quality", id: "s:volumetrics_quality", description: "How good fog and light beams look. Higher looks better and costs more fps." },
    Named { name: "NVIDIA profile", id: "o:nvprofile", description: "A one-time NVIDIA driver setting for this game that can help it run better. Windows asks you to allow it once." },
    Named { name: "PC key icons", id: "o:pc_icons", description: "Shows keyboard and mouse keys on screen instead of Xbox controller buttons." },
    Named { name: "First person", id: "w:LARP_FIRST_PERSON", description: "Press V to switch between third person and first person." },
    Named { name: "Frame-rate cap", id: "o:frame_rate", description: "The most frames per second the game tries to reach: 30, 40, 60, 90 or 120." },
    Named { name: "NVIDIA Reflex", id: "s:reflex", description: "Makes the game answer your mouse and pad sooner. Boost also keeps the card at full speed. NVIDIA cards." },
    Named { name: "NVIDIA Reflex 2 Frame Warp", id: "s:frame_warp", description: "Turns the picture to your newest mouse or stick move just before it shows, so aiming feels quicker. Needs an RTX card and NVIDIA's Frame Warp file in the game's folder." },
    Named { name: "Low settings, more fps", id: "w:LARP_LOW_LOOK", description: "For slower PCs such as 8 GB laptops: a smaller picture and cheaper effects for more frames. Normal keeps the usual look." },
    Named { name: "Motion blur", id: "s:motion_blur", description: "Blur on fast camera and car movement." },
    Named { name: "Depth of field", id: "s:depth_of_field", description: "Blurs what is out of focus, as in cut-scenes and when aiming." },
    Named { name: "Heat haze", id: "s:heat_haze", description: "The shimmer over hot roads and engines." },
    Named { name: "Indoor light", id: "s:indoor_light", description: "For GTX cards, or with ray tracing off: rooms are lit instead of black. Costs a little speed." },
    Named { name: "Gamma", id: "s:gamma", description: "How bright the picture is. Default is the game's own." },
    Named { name: "First-person field of view", id: "s:first_person_fov", description: "How wide you see in first person. A bigger number shows more around you." },
    Named { name: "Console", id: "o:console", description: "Which Xbox's picture the game uses: Series X is fuller, Series S is lighter and faster. Suggested picks the one for this PC." },
    Named { name: "Tester fixes", id: "s:test_fixes", description: "Newer fixes that wait for testers' reports. Off plays like the last public build." },
    Named { name: "Money menu", id: "w:LARP_MONEY_MENU", description: "Press F6 to open a menu for your money in story mode." },
    Named { name: "Questionnaire after a run", id: "o:survey", description: "After you play, asks a few quick questions about how the game ran and looked." },
    Named { name: "Build library folder", id: "o:build_library", description: "Where your Mangrove builds are stored, outside the game's folder." },
];

/// The named options that exist in the table (the others would be a bug: the tests check it).
pub fn named() -> Vec<(&'static Named, LarpOption)> {
    NAMED.iter().filter_map(|n| find(n.id).map(|o| (n, o))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn every_named_option_is_in_the_table_and_described() {
        for n in NAMED {
            let o = find(n.id).unwrap_or_else(|| panic!("{} is not an option", n.id));
            assert!(!n.description.is_empty() && !n.description.contains('\n'), "{}", n.name);
            assert!(!o.choices.is_empty(), "{}", n.name);
        }
        assert!(find("s:upscaler").unwrap().choices.iter().any(|(v, _)| v == "dlss rr"));
    }

    #[test]
    fn a_write_round_trips_and_keeps_the_rest_of_the_file() {
        let root = temp("larp-settings");
        let data = root.join("data");
        let pkg = Package::with(&root, None, &data);
        std::fs::create_dir_all(pkg.title_data()).unwrap();
        std::fs::write(pkg.settings_ini(), "; mine\r\n\r\n[picture]\r\nframe_rate = default\r\nfuture_key = 7\r\n").unwrap();
        write(&pkg, "frame_rate", "90").unwrap();
        assert_eq!(read(&pkg, "frame_rate").as_deref(), Some("90"));
        let text = std::fs::read_to_string(pkg.settings_ini()).unwrap();
        assert!(text.contains("; mine") && text.contains("future_key = 7") && text.contains("\r\n"));
        assert!(write(&pkg, "frame_rate", "77").is_err());
        write(&pkg, "LARP_FG_GATE", "30").unwrap();
        assert_eq!(read(&pkg, "w:LARP_FG_GATE").as_deref(), Some("30"));
        write(&pkg, "LARP_FG_GATE", "").unwrap();
        assert_eq!(read(&pkg, "w:LARP_FG_GATE").as_deref(), Some(""));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lowest_picks_the_cheap_value() {
        let o = find("s:upscaler_mode").unwrap();
        assert_eq!(lowest(&o).as_deref(), Some("performance"));
    }
}
