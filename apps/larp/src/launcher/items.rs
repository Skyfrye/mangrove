//! Every setting the Settings page shows, as data: where it is stored, the values it takes, a line
//! on what it does, the tab and section it sits in. Three kinds of storage, all in the files the game
//! and the launcher already read (nothing new is invented):
//! - the title's options and the layer's, from `larp_game::settings::SETTINGS` (the table the F10
//!   menu and settings.ini are made from), in `%LOCALAPPDATA%\mangrove\data\<title id>\settings.ini`;
//! - the launcher's own, options.ini's keys (`play.rs` `OPTIONS`, with the line each carries there);
//! - the layer's `LARP_` switches, in options.ini's `switches` list (the game's last word).

use larp_game::settings::{Page, SETTINGS, Setting, Target};

use super::ini::{Ini, Switches};

/// The tabs of the Settings page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    Picture,
    Quality,
    Pc,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Picture, Tab::Quality, Tab::Pc];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Picture => "Picture",
            Tab::Quality => "Quality",
            Tab::Pc => "PC and launcher",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Tab::Picture => "Resolution, upscaling, frame generation and the look. Changes are saved at once; the game takes them as each row says.",
            Tab::Quality => "The title's own quality levels, one by one. Default leaves the title's value (the console's). The layer reads them from settings.ini; F10 in the game edits the same lines.",
            Tab::Pc => "How the launcher starts the game on this PC: options.ini, one line each.",
        }
    }
}

/// Where an item's value is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Store {
    /// settings.ini, in this section.
    Settings { key: &'static str, section: &'static str },
    /// options.ini's key.
    Option(&'static str),
    /// A `LARP_` switch in options.ini's `switches`; the empty value stands for "not set".
    Switch(&'static str),
}

#[derive(Clone, Debug)]
pub struct Item {
    /// `s:key`, `o:key` or `w:NAME`.
    pub id: String,
    pub label: String,
    pub about: String,
    /// When a change reaches the game, and what default means.
    pub note: String,
    pub store: Store,
    /// (stored value, shown text).
    pub choices: Vec<(String, String)>,
    pub tab: Tab,
    pub group: &'static str,
}

/// The two files the items live in.
#[derive(Clone, Debug, Default)]
pub struct Files {
    pub settings: Ini,
    pub options: Ini,
}

impl Files {
    pub fn load(settings: &std::path::Path, options: &std::path::Path) -> Files {
        Files { settings: Ini::load(settings), options: Ini::load(options) }
    }
}

/// A built-in mod of the Mods page.
#[derive(Clone, Debug)]
pub struct ModEntry {
    pub name: &'static str,
    /// The key that opens it in the game (empty: none).
    pub key: &'static str,
    pub item: Item,
}

/// The mods built into the program, each a switch of the layer (or options.ini's key), on by default.
pub fn mods(root: &std::path::Path) -> Vec<ModEntry> {
    let sw = |name: &'static str, label: &str, about: &str, choices: &[(&str, &str)]| {
        let mut i = switch(name, label, about, Tab::Pc, "Mods", choices);
        i.note = format!("Kept in options.ini's switches as {name}; read at the next start.");
        i
    };
    let mut v = vec![
        // Not built in: downloaded from its GitHub release on the Mods page (`ui_logic::menyoo`);
        // the switch only matters once it is installed. The Protagonist Swap mod's F5 menu is
        // retired: its characters are Menyoo's Story characters plugin (Mangrove's), and
        // LARP_PROTAGONIST_SWAP=0 (options.ini's switches) still turns that engine off.
        ModEntry {
            name: "Menyoo DX12",
            key: "F7",
            item: sw(
                "LARP_MENYOO",
                "Menyoo DX12",
                "Menyoo DX12, joeplenty's mod menu (F7, or RB + D-pad Down), installed from the Mods page: open source (MIT), its official release is downloaded from GitHub on this PC. Mangrove's Story characters plugin in it: Lucia or Jason plays as any story character (the Protagonist Swap engine). Off keeps it installed but not loaded.",
                &[("", "On"), ("0", "Off")],
            ),
        },
        ModEntry {
            name: "Money menu",
            key: "F6",
            item: sw(
                "LARP_MONEY_MENU",
                "Money menu",
                "A menu for the story mode's wallet, bank and stash cash, using the game's own inventory functions (ported from Kerosene's wallet code, MIT). Nothing runs until a row is pressed; it checks the game's bytes first and stays off on a build it does not know.",
                &[("", "On"), ("0", "Off")],
            ),
        },
        ModEntry {
            name: "First person",
            key: "V",
            item: sw(
                "LARP_FIRST_PERSON",
                "First person",
                "V (or the key bound on the Controls page) switches the game's camera between third and first person, on foot and in vehicles where the title allows it. Cut-scenes and mission cameras stay the title's. Start in first person begins there.",
                &[("", "On"), ("start", "On, start in first person"), ("0", "Off")],
            ),
        },
    ];
    v.push(ModEntry {
        name: "Protagonist Swap engine",
        key: "",
        item: sw(
            "LARP_PROTAGONIST_SWAP",
            "Protagonist Swap engine",
            "The engine behind Menyoo DX12's Story characters (Sweet-Victory's Protagonist Swap mod): Lucia or Jason plays as any story character. Off leaves its hooks out of the game, both leads as the game has them; turned off in Menyoo it also gives both leads back at once.",
            &[("", "On"), ("0", "Off")],
        ),
    });
    let mut icons = opt("pc_icons", "PC key icons", "Mods", &[("auto", "Auto"), ("on", "On"), ("off", "Off")]);
    icons.note = "Kept in options.ini (pc_icons); read at the next start. Auto: icons unless a controller is connected.".to_owned();
    v.push(ModEntry { name: "PC key icons", key: "", item: icons });
    // No "Native mods (.dll, .asi)" row here: the Mangrove folder's mods\ (`ui_logic::mods`) is
    // listed with its own switches on the Mods page and in Menyoo's Mods submenu.
    let _ = root;
    v
}

/// The defaults of options.ini's keys.
pub(crate) fn option_default(key: &str) -> String {
    crate::play::OPTIONS.iter().find(|(k, _, _)| *k == key).map_or(String::new(), |(_, d, _)| (*d).to_owned())
}

impl Item {
    /// The value now, as stored (`default` for a settings.ini key that is not set; the empty text
    /// for a switch that is not set).
    pub fn current(&self, f: &Files) -> String {
        match &self.store {
            Store::Settings { key, .. } => f.settings.get(key).map_or_else(|| "default".to_owned(), |v| if v.is_empty() { "default".into() } else { v.to_ascii_lowercase() }),
            Store::Option(key) if *key == "build_library" => f.options.get_with(key, true).unwrap_or_default(),
            Store::Option(key) => f.options.get(key).map_or_else(|| option_default(key), |v| v.to_ascii_lowercase()),
            Store::Switch(name) => Switches::parse(&f.options.get("switches").unwrap_or_default()).get(name).unwrap_or("").to_owned(),
        }
    }

    /// Writes `value` (through the file, at once).
    pub fn set(&self, f: &mut Files, value: &str) -> Result<(), String> {
        match &self.store {
            Store::Settings { key, section } => {
                f.settings.set(Some(section), key, value);
                f.settings.save()
            }
            Store::Option(key) => {
                f.options.set(None, key, value);
                f.options.save()
            }
            Store::Switch(name) => {
                let mut s = Switches::parse(&f.options.get("switches").unwrap_or_default());
                s.set(name, (!value.is_empty()).then_some(value));
                f.options.set(None, "switches", &s.text());
                f.options.save()
            }
        }
    }

    /// The text shown for a stored value.
    pub fn shown(&self, value: &str) -> String {
        self.choices.iter().find(|(v, _)| v.eq_ignore_ascii_case(value)).map_or_else(|| value.to_owned(), |(_, t)| t.clone())
    }
}

fn upper_first(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// The tab and section of a table option.
fn place(s: &Setting) -> (Tab, &'static str) {
    let k = s.key;
    match k {
        "frame_rate" | "refresh_rate" | "sync_interval" | "perf_overlay_key" => (Tab::Picture, "Display"),
        "upscaler" | "upscaler_mode" | "render_scale_floor" | "dlss_model" | "upscaler_sharpening" => (Tab::Picture, "Upscaling"),
        "frame_generation" | "frame_generator" | "reflex" | "frame_warp" => (Tab::Picture, "Frame generation and latency"),
        "water_reflection_res_x"
        | "water_reflection_res_y"
        | "volumetrics_quality"
        | "volumetrics_lighting_quality"
        | "volumetrics_raymarch_quality"
        | "volumetrics_raymarch_resolution_unclamped" => (Tab::Picture, "Series X look: water and fog"),
        _ if s.page == Page::Picture => (Tab::Picture, "Look"),
        _ if k.contains("shadow") => (Tab::Quality, "Shadows"),
        _ if k.starts_with("water") => (Tab::Quality, "Water"),
        _ if k.starts_with("volumetrics")
            || k.contains("lighting")
            || k.contains("illumination")
            || k == "alpha_transmission"
            || k == "ambient_lighting_quality"
            || k == "timecycle_quality" =>
        {
            (Tab::Quality, "Light and fog")
        }
        _ if k.starts_with("tex_lod")
            || k.contains("texture")
            || k.contains("lod")
            || k.starts_with("grass")
            || k == "small_cull_threshold"
            || k == "max_tex_upgrades_per_frame"
            || k == "manual_mip_bias"
            || k.starts_with("decoration")
            || k.starts_with("imposter")
            || k == "decal_quality" =>
        {
            (Tab::Quality, "Textures and detail distance")
        }
        _ if k.contains("reflection") || k.starts_with("mirror") || k.starts_with("rt_") || k == "bvh_quality" => (Tab::Quality, "Reflections and ray tracing"),
        _ if k.starts_with("vehicle") || k.starts_with("ped") || k.starts_with("hair") || k.starts_with("fur") || k.starts_with("weapon") => (Tab::Quality, "People, vehicles and hair"),
        _ => (Tab::Quality, "Other"),
    }
}

/// The settings table's options as items (the ones given at launch alone are options.ini's).
fn table_items() -> Vec<Item> {
    SETTINGS
        .iter()
        .filter(|s| !s.at_launch())
        .map(|s| {
            let section = match s.page {
                Page::Picture => "picture",
                Page::Untested => "untested",
            };
            let (tab, group) = place(s);
            let mut choices = vec![("default".to_owned(), "Default".to_owned())];
            choices.extend(s.choices.iter().map(|c| (c.text.to_ascii_lowercase(), upper_first(c.text))));
            let mut note = match s.when_running() {
                larp_game::settings::When::Now => "Takes effect at once in the game.".to_owned(),
                larp_game::settings::When::Reset => "Takes effect in the game at once (the renderer makes its resources again).".to_owned(),
                larp_game::settings::When::Start(_) => "Takes effect at the next start.".to_owned(),
            };
            match s.target.layer_default() {
                Some(d) => note.push_str(&format!(" Default: {d}.")),
                None if !matches!(s.target, Target::Field { .. }) => {}
                None => note.push_str(" Default: the title's own value."),
            }
            if let Some(var) = s.env {
                note.push_str(&format!(" {var} wins over this."));
            }
            let mut about = s.about.to_owned();
            if s.target == Target::FrameWarp && latewarp_found().is_none() {
                about = format!("{about} {}", larp_gpu::framewarp::MISSING_NOTE);
            }
            Item { id: format!("s:{}", s.key), label: s.label.to_owned(), about, note, store: Store::Settings { key: s.key, section }, choices, tab, group }
        })
        .collect()
}

/// NVIDIA's `nvngx_latewarp.dll` for Reflex 2 Frame Warp, where the game looks for it
/// (`larp_gpu::framewarp::candidates`): `LARP_LATEWARP_DLL`, the game's folder (options.ini's
/// `game_dir`), Mangrove's folder, its `bin` and the game's `mangrove-run`. Never shipped with
/// Mangrove: the row stays, and says what it needs while none is found.
fn latewarp_found() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    let root = if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin")) { dir.parent().map_or(dir.clone(), std::path::Path::to_path_buf) } else { dir };
    let game = Ini::load(&root.join("options.ini")).get_with("game_dir", true).map(|d| std::path::PathBuf::from(d.trim().trim_matches('"'))).filter(|d| !d.as_os_str().is_empty());
    let env = std::env::var("LARP_LATEWARP_DLL").ok();
    larp_gpu::framewarp::first_found(&larp_gpu::framewarp::candidates(env.as_deref(), game.as_deref(), Some(&root))).map(|(p, _)| p)
}

fn opt(key: &'static str, label: &str, group: &'static str, choices: &[(&str, &str)]) -> Item {
    let about = crate::play::OPTIONS.iter().find(|(k, _, _)| *k == key).map_or("", |(_, _, w)| *w);
    Item {
        id: format!("o:{key}"),
        label: label.to_owned(),
        about: about.to_owned(),
        note: format!("Saved in options.ini; read at the next start. Default: {}.", option_default(key)),
        store: Store::Option(key),
        choices: choices.iter().map(|(v, t)| ((*v).to_owned(), (*t).to_owned())).collect(),
        tab: Tab::Pc,
        group,
    }
}

fn switch(name: &'static str, label: &str, about: &str, tab: Tab, group: &'static str, choices: &[(&str, &str)]) -> Item {
    Item {
        id: format!("w:{name}"),
        label: label.to_owned(),
        about: about.to_owned(),
        note: format!("A switch of the layer ({name}), kept in options.ini's switches; read at the next start."),
        store: Store::Switch(name),
        choices: choices.iter().map(|(v, t)| ((*v).to_owned(), (*t).to_owned())).collect(),
        tab,
        group,
    }
}

/// The launcher's and the layer's own: options.ini's keys and the switches.
fn own_items() -> Vec<Item> {
    let sizes = [("default", "Default"), ("3840x2160", "3840x2160"), ("2560x1440", "2560x1440"), ("1920x1080", "1920x1080"), ("1664x936", "1664x936"), ("1280x720", "1280x720")];
    let mut v = vec![
        opt("console", "Console", "Start", &[("ask", "Suggested for this PC"), ("x", "Xbox Series X"), ("s", "Xbox Series S")]),
        opt("light", "Light mode at start", "Start", &[("off", "Off"), ("on", "On")]),
        opt("frame_rate", "Frame-rate cap", "Start", &[("30", "30"), ("40", "40"), ("60", "60"), ("90", "90"), ("120", "120")]),
        opt("resolution", "Output size at start", "Start", &sizes),
        opt("ultrawide", "Ultrawide at start", "Start", &[("default", "Default (settings.ini's)"), ("auto", "Auto"), ("on", "On"), ("off", "Off")]),
        opt("stream_budget", "Texture streaming budget", "Memory", &[("default", "Default"), ("2000", "2000 MB"), ("2500", "2500 MB"), ("3000", "3000 MB"), ("4000", "4000 MB"), ("6000", "6000 MB")]),
        opt("texture_detail", "Texture detail at start", "Memory", &[("auto", "Auto"), ("full", "Full")]),
        opt("licenses", "Add-ons you own", "Memory", &[("all", "All"), ("none", "None"), ("ultimate,vcp", "Ultimate and VCP"), ("ultimate", "Ultimate"), ("vcp", "VCP")]),
        opt("pc_icons", "PC key icons", "Keys", &[("auto", "Auto"), ("on", "On"), ("off", "Off")]),
        opt("upscalers", "Upscaler libraries", "Downloads and driver", &[("ask", "Ask once"), ("skip", "Skip")]),
        opt("nvprofile", "NVIDIA driver profile", "Downloads and driver", &[("ask", "Ask once"), ("skip", "Skip")]),
        opt("gpu_watch", "GPU events in the log", "Downloads and driver", &[("on", "On"), ("off", "Off")]),
        opt("pc_checks", "Windows checks", "Checks", &[("ask", "Offer fixes"), ("skip", "Skip")]),
        opt("rebar_notice", "Resizable BAR notice", "Checks", &[("ask", "Show once"), ("shown", "Shown")]),
        opt("link_notice", "Graphics card slot notice", "Checks", &[("ask", "Show once"), ("shown", "Shown")]),
        opt("survey", "Questionnaire after each run", "Builds and feedback", &[("ask", "Ask"), ("off", "Don't ask")]),
        opt("build_library", "Folder builds are kept in", "Builds and feedback", &[("", "Default (AppData)")]),
    ];
    v.push(switch(
        "LARP_X_LOOK",
        "Series X look",
        "Fog lighting at medium, fog ray-marched at full size and water reflections at 2048x1024 where settings.ini does not set them (never lowers a value the title or you set). On for Series X; for Series S on cards of 16 GB, or with \"Series S too\". Not used with Light mode.",
        Tab::Picture,
        "Series X look: water and fog",
        &[("", "On (default)"), ("all", "On, Series S too"), ("0", "Off")],
    ));
    v.push(switch(
        "LARP_LOW_LOOK",
        "Low settings, more fps",
        "For slower cards such as an 8 GB laptop (an RTX 5050 laptop runs about 30 fps): the console's own half render size even with Light mode, the lighter DLSS model K, and eight cheaper settings of the game's (screen-space samples, water reflections and lighting, fog, soft shadows, motion blur, particles, parallax), an estimated 4-11 ms a frame there. Normal keeps the settings as they have been. Any of them still changes in the game (F10), and a value you set yourself is kept.",
        Tab::Picture,
        "Look",
        &[("", "Normal (default)"), ("1", "Low settings, more fps")],
    ));
    v.push(switch(
        "LARP_FG_GATE",
        "Frame generation gate",
        "Steps frame generation down (4x, 3x, 2x, off) while the title's own frame rate stays under a threshold, and back up when it recovers: generated frames smear the shadows when the base rate is low. Off by default.",
        Tab::Picture,
        "Frame generation and latency",
        &[("", "Off (default)"), ("1", "On, under 40 fps"), ("30", "Under 30 fps"), ("50", "Under 50 fps"), ("60", "Under 60 fps")],
    ));
    v
}

/// Every item, in the order the page shows them.
pub fn all() -> Vec<Item> {
    let mut v = table_items();
    v.extend(own_items());
    v
}

/// The sections of a tab, in order.
pub fn groups(tab: Tab) -> &'static [&'static str] {
    match tab {
        Tab::Picture => &["Display", "Upscaling", "Frame generation and latency", "Look", "Series X look: water and fog"],
        Tab::Quality => &["Shadows", "Light and fog", "Water", "Textures and detail distance", "Reflections and ray tracing", "People, vehicles and hair", "Other"],
        Tab::Pc => &["Start", "Memory", "Keys", "Downloads and driver", "Checks", "Builds and feedback"],
    }
}

/// A recommendation for this PC: the value to store and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rec {
    /// A settings key, a `LARP_` name or an options.ini key.
    pub name: String,
    pub value: String,
    pub why: String,
}

impl Rec {
    pub fn is_for(&self, item: &Item) -> bool {
        match &item.store {
            Store::Settings { key, .. } => self.name == *key,
            Store::Option(key) => self.name == format!("options.{key}"),
            Store::Switch(name) => self.name.eq_ignore_ascii_case(name),
        }
    }
}

/// What is recommended for `item` in `recs`, with its value as the item stores it.
pub fn rec_of<'a>(item: &Item, recs: &'a [Rec]) -> Option<&'a Rec> {
    recs.iter().find(|r| r.is_for(item)).filter(|r| item.choices.iter().any(|(v, _)| v.eq_ignore_ascii_case(&r.value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mangrove-items-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_table_option_has_a_place_and_ids_are_unique() {
        let items = all();
        let mut ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n, "duplicate ids");
        for i in &items {
            assert!(groups(i.tab).contains(&i.group), "{} is in a group the tab does not list: {}", i.id, i.group);
            assert!(!i.about.is_empty() || matches!(i.store, Store::Option(_)), "{} has no line on what it does", i.id);
            assert!(i.choices.len() >= 2 || i.id == "o:build_library", "{} has no choices", i.id);
        }
        // The options the user named are all there.
        for want in [
            "s:light_mode", "s:frame_generation", "s:upscaler_mode", "s:upscaler", "s:water_reflection_res_x", "s:volumetrics_quality", "w:LARP_X_LOOK",
            "w:LARP_FG_GATE", "o:nvprofile", "o:pc_icons", "s:frame_rate", "s:render_scale_floor",
        ] {
            assert!(items.iter().any(|i| i.id == want), "{want} missing");
        }
        // Light mode and the upscaler modes are in the Picture tab.
        assert_eq!(items.iter().find(|i| i.id == "s:upscaler_mode").unwrap().tab, Tab::Picture);
    }

    #[test]
    fn every_option_of_options_ini_but_two_is_an_item() {
        let items = all();
        for (k, _, _) in crate::play::OPTIONS.iter() {
            // mods_off is the Mods page's and Menyoo's switches of the mods folder, not a row; nvprofile_removal and
            // build_chosen_by are the launcher's own records
            if matches!(*k, "game_dir" | "switches" | "build" | "build_folders" | "mods_off" | "nvprofile_removal" | "build_chosen_by") {
                continue;
            }
            assert!(items.iter().any(|i| i.store == Store::Option(k)), "options.ini's {k} has no row");
        }
    }

    #[test]
    fn values_round_trip_through_the_files_and_unknown_lines_stay() {
        let d = temp("rt");
        let mut f = Files {
            settings: Ini::parse("; mine\r\n[picture]\r\nfuture = 1\r\nframe_rate = default\r\n"),
            options: Ini::parse("; options\r\nconsole = ask\r\nswitches = LARP_SECTION_MB=2, odd\r\n"),
        };
        f.settings.path = Some(d.join("settings.ini"));
        f.options.path = Some(d.join("options.ini"));
        let items = all();
        let get = |id: &str| items.iter().find(|i| i.id == id).unwrap().clone();
        let rate = get("s:frame_rate");
        assert_eq!(rate.current(&f), "default");
        rate.set(&mut f, "60").unwrap();
        assert_eq!(rate.current(&f), "60");
        let console = get("o:console");
        assert_eq!(console.current(&f), "ask");
        console.set(&mut f, "s").unwrap();
        let xlook = get("w:LARP_X_LOOK");
        assert_eq!(xlook.current(&f), "");
        xlook.set(&mut f, "0").unwrap();
        assert_eq!(xlook.current(&f), "0");
        xlook.set(&mut f, "").unwrap();
        assert_eq!(xlook.current(&f), "");
        // Read back from disk: the new values, the comments, the unknown key and the other switches.
        let again = Files { settings: Ini::load(&d.join("settings.ini")), options: Ini::load(&d.join("options.ini")) };
        assert_eq!(rate.current(&again), "60");
        assert_eq!(console.current(&again), "s");
        assert!(again.settings.text().contains("; mine") && again.settings.text().contains("future = 1"));
        assert_eq!(again.options.get("switches").as_deref(), Some("LARP_SECTION_MB=2, odd"));
        assert!(again.options.text().starts_with("; options\r\n"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_recommendation_is_only_offered_for_a_value_the_row_has() {
        let items = all();
        let tex = items.iter().find(|i| i.id == "s:light_mode").unwrap();
        let recs = vec![Rec { name: "light_mode".into(), value: "on".into(), why: "x".into() }, Rec { name: "frame_rate".into(), value: "999".into(), why: "y".into() }];
        assert!(rec_of(tex, &recs).is_some());
        assert!(rec_of(items.iter().find(|i| i.id == "o:frame_rate").unwrap(), &recs).is_none());
    }
}
