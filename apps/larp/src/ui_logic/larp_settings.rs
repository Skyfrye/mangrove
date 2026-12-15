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
    let mut f = load(pkg);
    let (mut settings, mut switches) = (0, 0);
    for item in items::all().into_iter().filter(|i| matches!(i.tab, Tab::Picture | Tab::Quality)) {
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
    Named { name: "Light mode", id: "s:light_mode", description: "Fewer people and cars and a shorter detail distance, for low-end PCs." },
    Named { name: "Frame generation", id: "s:frame_generation", description: "Generated pictures between the game's frames: off, 2x or 3x (4x on RTX 50 cards)." },
    Named { name: "Frame generation gate", id: "w:LARP_FG_GATE", description: "Steps frame generation down while the game's own frame rate is low, so shadows do not smear." },
    Named { name: "Upscaler", id: "s:upscaler", description: "What upscales the picture: the title's own, DLSS, FSR or DLSS Ray Reconstruction." },
    Named { name: "Upscaler mode", id: "s:upscaler_mode", description: "The render size under DLSS or FSR: console, native, quality, balanced, performance." },
    Named { name: "Render scale", id: "s:render_scale_floor", description: "The least part of the output each side renders at while the mode is console." },
    Named { name: "DLSS Ray Reconstruction", id: "s:upscaler", description: "Choose DLSS RR as the upscaler: DLSS also denoises the traced light and reflections (RTX cards)." },
    Named { name: "Series X look", id: "w:LARP_X_LOOK", description: "Fog lighting, fog ray-march and water reflections at the console's levels." },
    Named { name: "Water reflection size", id: "s:water_reflection_res_x", description: "The size of the water reflections (the Series X look uses 2048x1024)." },
    Named { name: "Volumetrics quality", id: "s:volumetrics_quality", description: "The quality of fog and light shafts; the Series X look keeps them near the console's." },
    Named { name: "NVIDIA profile", id: "o:nvprofile", description: "NVIDIA's shader heap setting for the game's program, asked once with Windows' prompt." },
    Named { name: "PC key icons", id: "o:pc_icons", description: "Keyboard and mouse pictures in place of the Xbox buttons." },
    Named { name: "First person", id: "w:LARP_FIRST_PERSON", description: "V switches between third and first person." },
    Named { name: "Frame-rate cap", id: "s:frame_rate", description: "Frames a second the game aims for: 30, 40, 60, 90 or 120." },
    Named { name: "Money menu", id: "w:LARP_MONEY_MENU", description: "F6 opens a menu for the story mode's cash." },
    Named { name: "Questionnaire after a run", id: "o:survey", description: "A short questionnaire after each run: how it played and any picture problems." },
    Named { name: "Build library folder", id: "o:build_library", description: "The folder builds are kept in, outside the game's folder." },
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
