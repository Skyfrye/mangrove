//! The launcher's graphics modes: LOW, BALANCED and HIGH. One press sets the options that decide
//! speed and picture, worked out for this PC from its scan (`pcscan`) and from what our runs and the
//! testers' logs showed (the evidence behind `autoset::RULES` and `best::picks`):
//!
//! - LOW: the most frames. A Series S picture with the low look (`LARP_LOW_LOOK`), Light mode, frame
//!   generation where the card has the memory for it, and the cap as high as the screen shows.
//! - BALANCED: the best trade. The picks of BEST PERFORMANCE (`best::picks`), unchanged.
//! - HIGH: the best picture that still plays well. A Series X at the console's own render size where the
//!   card has the memory, Ray Reconstruction on RTX 40 and 50 cards of 15 GB or more, frame generation
//!   where it fits.
//!
//! ULTRA is gone (owner 12-18: "maybe the issue is the ultra preset remove it"): the title's ultra levels
//! with full textures ran a 16 GB RTX 5080 0.7 to 1.1 GB over its card memory target for a whole run
//! (tester log, build 59). A saved `ultra` reads as HIGH.
//!
//! A mode first puts every option back, ours and the title's own ([`larp_settings::reset_for_preset`]:
//! settings.ini, the Picture and Quality switches, the start and memory rows of options.ini, the title's
//! settings.xml moved aside), and then writes its plan; keys, mods, the game folder and builds stay. Every option stays the player's to change one by one afterwards (CONFIGURE, Settings, F10);
//! the mode then shows as Custom ([`current`]).

use crate::pcscan::{NVIDIA, Scan};

use super::Package;
use super::best::{self, Pick, same};
use super::larp_settings;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Mode {
    Low,
    Balanced,
    High,
}

pub const ALL: [Mode; 3] = [Mode::Low, Mode::Balanced, Mode::High];

/// The options.ini key the chosen mode is kept in.
pub const KEY: &str = "graphics_mode";

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Low => "Low",
            Mode::Balanced => "Balanced",
            Mode::High => "High",
        }
    }

    /// As options.ini keeps it.
    pub fn key(self) -> &'static str {
        match self {
            Mode::Low => "low",
            Mode::Balanced => "balanced",
            Mode::High => "high",
        }
    }

    pub fn from_key(k: &str) -> Option<Mode> {
        if k.trim().eq_ignore_ascii_case("ultra") {
            return Some(Mode::High);
        }
        ALL.into_iter().find(|m| m.key().eq_ignore_ascii_case(k.trim()))
    }

    /// What the mode is for, in a few words.
    pub fn aim(self) -> &'static str {
        match self {
            Mode::Low => "The most frames",
            Mode::Balanced => "Frames and picture",
            Mode::High => "The best picture that plays well",
        }
    }
}

/// The options a mode's plan may write ([`current`] and the pages read them as the mode's own). Before
/// a plan is written every option goes back, not only these ([`apply`]).
pub const OWNED: &[&str] = &[
    "o:console",
    "o:frame_rate",
    "s:frame_rate",
    "s:upscaler",
    "s:upscaler_mode",
    "s:frame_generation",
    "s:light_mode",
    "w:LARP_LOW_LOOK",
    "w:LARP_X_LOOK",
    "s:graphics_preset",
    "s:rt_quality",
    "s:texture_detail",
    "s:dlss_model",
    "s:render_scale_floor",
    "s:upscaler_sharpening",
    "s:volumetrics_quality",
    "s:water_reflection_res_x",
];

/// A mode's plan for one PC: the options it writes and a line on what the player gets.
#[derive(Clone, Debug)]
pub struct Plan {
    pub mode: Mode,
    pub steps: Vec<Pick>,
    /// A warning for this PC, if any.
    pub warn: Option<String>,
}

impl Plan {
    fn value(&self, id: &str) -> Option<&str> {
        self.steps.iter().find(|p| p.id == id).map(|p| p.value.as_str())
    }

    /// The plan in one short line: console, render size, upscaler, frame generation, cap.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        parts.push(if self.value("o:console") == Some("s") { "Series S".into() } else { "Series X".into() });
        if self.value("w:LARP_LOW_LOOK") == Some("1") {
            parts.push("low look".into());
        }
        if self.value("s:light_mode") == Some("on") {
            parts.push("Light".into());
        }
        match self.value("s:upscaler_mode") {
            Some("native") => parts.push("full size".into()),
            Some("quality") => parts.push("2/3 size".into()),
            Some("balanced") => parts.push("0.58 size".into()),
            Some("performance") => parts.push("half size".into()),
            _ => {}
        }
        if self.value("s:upscaler") == Some("dlss rr") {
            parts.push("DLSS RR".into());
        }
        if self.value("s:graphics_preset") == Some("high") {
            parts.push("high detail".into());
        }
        match self.value("s:frame_generation") {
            Some(fg) if fg != "off" && fg != "default" => parts.push(format!("{fg} frames")),
            _ => {}
        }
        if let Some(cap) = self.value("o:frame_rate") {
            parts.push(format!("cap {cap}"));
        }
        parts.join(" · ")
    }
}

struct Facts {
    mb: u64,
    rtx: u32,
    nvidia: bool,
    integrated: bool,
    laptop: bool,
    hz: u32,
    lines: u32,
    low_ram: bool,
}

impl Facts {
    fn of(scan: &Scan) -> Facts {
        let card = scan.card.as_ref();
        Facts {
            mb: scan.card_mb(),
            rtx: card.and_then(|c| c.rtx_series()).unwrap_or(0),
            nvidia: card.is_some_and(|c| c.vendor == NVIDIA),
            integrated: card.is_some_and(|c| c.integrated),
            laptop: scan.laptop().is_some(),
            hz: scan.display.as_ref().map_or(0, |d| d.hz),
            lines: scan.display.as_ref().map_or(0, |d| d.height),
            low_ram: scan.ram_mb > 0 && scan.ram_mb < 16 * 1024,
        }
    }

    /// 8.5 GB of its own or less (or a processor's GPU): a Series X does not fit (`console-small-card`).
    fn small(&self) -> bool {
        self.integrated || (1..=8704).contains(&self.mb)
    }

    /// The PCs Light mode is for (`launcher::recommend_for`).
    fn needs_light(&self) -> bool {
        self.integrated || (1..=6656).contains(&self.mb) || self.low_ram || ((1..=8704).contains(&self.mb) && self.laptop)
    }

    /// Frame generation has the card's memory (never under 10 GB: `frame-generation-small-card`; a
    /// Series X fills a card of 12.5 GB or less by itself: `frame-generation-12gb`), an RTX 40 or 50
    /// card and a screen of 100 Hz or more to show the frames.
    fn frame_gen(&self, series_s: bool) -> bool {
        self.rtx >= 40 && self.hz >= 100 && self.mb >= 10_240 && (series_s || self.mb > 12_800)
    }

    /// The cap the screen can show: the game's own frames, frame generation's come on top.
    fn screen_cap(&self) -> &'static str {
        match self.hz {
            h if h >= 120 => "120",
            h if h >= 90 => "90",
            _ => "60",
        }
    }

    /// Ray Reconstruction: RTX 40 or later with 15 GB or more (`best::picks`, user 12-16 "dlss rr fix it").
    fn rr(&self) -> bool {
        self.nvidia && self.rtx >= 40 && self.mb >= 15_360
    }
}

fn pick(id: &'static str, label: &'static str, value: &str, why: &str) -> Pick {
    Pick { id, label, value: value.into(), shown: value.into(), why: why.into(), automatic: false, settable: true, also: &[] }
}

/// The plan of `mode` for the PC of `scan`.
/// Every mode's sharpening after DLSS or FSR (owner 12-19: "far away blurryness"): 0.3 gave back
/// 8-14 % of the distant detail lost while the camera moves and 12-20 % still, no halo on wires
/// against the sky, no frame time (pan-day A/B fp1/fp4, RTX 5080 1440p RR).
fn sharpening() -> Pick {
    pick("s:upscaler_sharpening", "Sharpening", "0.3", "Light sharpening after the upscaler: crisper distance, most of all while the camera moves.")
}

pub fn plan(mode: Mode, scan: &Scan) -> Plan {
    let f = Facts::of(scan);
    let mut steps = Vec::new();
    let warn = None; // only ULTRA warned (8 GB cards); no mode warns since it went
    match mode {
        Mode::Low => {
            let fg = f.frame_gen(true);
            steps.push(pick("o:console", "Console", "s", "The Series S picture: about three quarters of a Series X's card time (RTX 5080 at 1440p: 14.9 against 20.3 ms)."));
            steps.push(pick("w:LARP_LOW_LOOK", "Low settings, more fps", "1", "The console's own half render size, the lighter DLSS model and eight cheaper title settings."));
            steps.push(pick("s:light_mode", "Light mode", "on", "Fewer people and cars and a shorter detail distance."));
            steps.push(pick("s:frame_generation", "Frame generation", if fg { "2x" } else { "off" }, if fg { "2x: the card has the memory for it and the screen the refresh." } else { "Off: this card lacks the memory or the screen the refresh for it." }));
            steps.push(pick("o:frame_rate", "Frame-rate cap", f.screen_cap(), "As high as the screen shows."));
        }
        Mode::Balanced => {
            // the low settings stay LOW's: BALANCED never turns them on (the owner 12-12: "keep the normal option")
            steps = best::picks(scan, None).into_iter().filter(|p| p.settable && p.id != "w:LARP_LOW_LOOK").collect();
        }
        Mode::High => {
            let series_s = f.small();
            let fg = f.frame_gen(series_s);
            steps.push(pick("o:console", "Console", if series_s { "s" } else { "x" }, if series_s { "A Series X does not fit a card of 8.5 GB or less." } else { "The Series X picture." }));
            if f.needs_light() {
                steps.push(pick("s:light_mode", "Light mode", "on", "This PC needs it to keep the game in its memory."));
            }
            // The console's own size where the card has the memory: all of a 1440p or smaller screen on a
            // Series X; two thirds on a 10 to 12 GB card, where the Series X alone fills the memory.
            // (on a Series X the console's own size is all of a 1440p or smaller screen: written as native, so
            // the line says "full size")
            let mode_value = if !series_s && (8705..=12_800).contains(&f.mb) {
                "quality"
            } else if !series_s && (1..=1440).contains(&f.lines) {
                "native"
            } else {
                "console"
            };
            steps.push(pick("s:upscaler_mode", "Render size", mode_value, match mode_value {
                "quality" => "Two thirds of each side: the Series X alone fills a card of 12.5 GB or less.",
                "native" => "The full screen size, the Series X's own at 1440p or less.",
                _ => "The console's own render size.",
            }));
            if f.rr() && !series_s {
                steps.push(pick("s:upscaler", "Upscaler", "dlss rr", "Ray Reconstruction steadies the traced light at night (about 2.5 ms on an RTX 5080)."));
            }
            steps.push(pick("s:frame_generation", "Frame generation", if fg { "2x" } else { "off" }, if fg { "2x keeps the full picture smooth." } else { "Off: this card lacks the memory or the screen the refresh for it." }));
            steps.push(pick("o:frame_rate", "Frame-rate cap", if fg { f.screen_cap() } else { "60" }, "The game's own frames; frame generation's come on top."));
        }
    }
    if !steps.iter().any(|p| p.id == "s:upscaler_sharpening") {
        steps.push(sharpening());
    }
    Plan { mode, steps, warn }
}

/// The plans for this PC, in [`ALL`]'s order.
pub fn plans(scan: &Scan) -> Vec<Plan> {
    ALL.into_iter().map(|m| plan(m, scan)).collect()
}

/// The mode the files hold now: the one options.ini names, while every option of its plan for this PC
/// still has the plan's value (`None`: Custom, or never chosen).
pub fn current(pkg: &Package, scan: &Scan) -> Option<Mode> {
    let ini = crate::play::launcher::ini::Ini::load(&pkg.options_ini());
    let mode = Mode::from_key(&ini.get(KEY)?)?;
    let p = plan(mode, scan);
    p.steps.iter().all(|s| same(&larp_settings::read(pkg, s.id).unwrap_or_default(), s)).then_some(mode)
}

/// Writes `mode` for this PC: every option back to its default, ours and the title's own
/// ([`larp_settings::reset_for_preset`]), then the plan, then options.ini's `graphics_mode`. The
/// number of options whose value changed.
pub fn apply(pkg: &Package, mode: Mode, scan: &Scan) -> Result<usize, String> {
    let before = larp_settings::read_all(pkg);
    larp_settings::reset_for_preset(pkg)?;
    for s in plan(mode, scan).steps {
        let now = larp_settings::read(pkg, s.id).unwrap_or_default();
        if !now.eq_ignore_ascii_case(&s.value) {
            larp_settings::write(pkg, s.id, &s.value)?;
        }
    }
    let mut ini = crate::play::launcher::ini::Ini::load(&pkg.options_ini());
    ini.set(None, KEY, mode.key());
    ini.save()?;
    let after = larp_settings::read_all(pkg);
    Ok(after.iter().filter(|(id, v)| before.iter().find(|(b, _)| b == id).is_none_or(|(_, bv)| bv != v)).count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcscan::{Display, Gpu};
    use crate::play::launcher::items;

    /// A package wholly in a temporary folder: settings.ini too (`Package::new` would be the player's own).
    fn package(name: &str) -> (Package, std::path::PathBuf) {
        let root = crate::ui_logic::temp(&format!("modes-{name}"));
        let pkg = Package::with(&root, None, &root.join("data"));
        std::fs::create_dir_all(pkg.title_data()).unwrap();
        assert!(pkg.settings_ini().starts_with(&root) && pkg.options_ini().starts_with(&root));
        (pkg, root)
    }

    fn pc(name: &str, mb: u64, w: u32, h: u32, hz: u32) -> Scan {
        Scan {
            card: Some(Gpu { name: name.into(), vendor: NVIDIA, own_mb: mb, ..Gpu::default() }),
            ram_mb: 32 * 1024,
            display: Some(Display { width: w, height: h, hz, ..Display::default() }),
            ..Scan::default()
        }
    }

    fn val<'a>(p: &'a Plan, id: &str) -> Option<&'a str> {
        p.value(id)
    }

    #[test]
    fn every_step_is_an_option_with_that_value() {
        let all = larp_settings::options();
        for scan in [pc("NVIDIA GeForce RTX 5080", 16_303, 2560, 1440, 170), pc("NVIDIA GeForce RTX 5050 Laptop GPU", 8_151, 1920, 1080, 144), pc("NVIDIA GeForce RTX 4070", 12_282, 1920, 1080, 60), Scan::default()] {
            for p in plans(&scan) {
                for s in &p.steps {
                    let o = all.iter().find(|o| o.id == s.id).unwrap_or_else(|| panic!("{:?}: no option {}", p.mode, s.id));
                    assert!(o.choices.iter().any(|(v, _)| v.eq_ignore_ascii_case(&s.value)), "{:?}: {} has no value {}", p.mode, s.id, s.value);
                }
            }
        }
    }

    #[test]
    fn owned_ids_are_options() {
        let all = larp_settings::options();
        for id in OWNED {
            assert!(all.iter().any(|o| o.id == *id), "{id}");
        }
    }

    #[test]
    fn every_mode_sharpens_lightly() {
        let scan = pc("NVIDIA GeForce RTX 5080", 16_303, 2560, 1440, 170);
        for m in ALL {
            assert_eq!(val(&plan(m, &scan), "s:upscaler_sharpening"), Some("0.3"), "{m:?}");
        }
    }

    #[test]
    fn the_modes_climb_from_frames_to_picture_on_a_16_gb_rtx_50() {
        let scan = pc("NVIDIA GeForce RTX 5080", 16_303, 2560, 1440, 170);
        let [low, bal, high] = [0, 1, 2].map(|i| plan(ALL[i], &scan));
        assert_eq!(val(&low, "o:console"), Some("s"));
        assert_eq!(val(&low, "w:LARP_LOW_LOOK"), Some("1"));
        assert_eq!(val(&low, "s:frame_generation"), Some("2x"));
        assert_eq!(val(&low, "o:frame_rate"), Some("120"));
        assert_eq!(val(&bal, "o:console"), Some("x"));
        assert_eq!(val(&bal, "s:upscaler_mode"), Some("quality"));
        assert_eq!(val(&high, "o:console"), Some("x"));
        assert_eq!(val(&high, "s:upscaler_mode"), Some("native"), "the Series X's own size at 1440p");
        assert_eq!(val(&high, "s:upscaler"), Some("dlss rr"));
        assert_eq!(val(&high, "s:frame_generation"), Some("2x"));
        assert!(ALL.iter().all(|m| plan(*m, &scan).value("s:graphics_preset") != Some("ultra")), "no mode writes the title's ultra levels");
        let lines: Vec<String> = [&low, &bal, &high].iter().map(|p| p.summary()).collect();
        for (i, a) in lines.iter().enumerate() {
            for b in &lines[i + 1..] {
                assert_ne!(a, b, "two modes the same on this PC");
            }
        }
    }

    #[test]
    fn an_8_gb_laptop_stays_a_series_s_without_frame_generation() {
        let scan = pc("NVIDIA GeForce RTX 5050 Laptop GPU", 8_151, 1920, 1080, 144);
        for m in [Mode::Low, Mode::Balanced, Mode::High] {
            let p = plan(m, &scan);
            assert_eq!(val(&p, "o:console"), Some("s"), "{m:?}");
            assert_ne!(val(&p, "s:frame_generation"), Some("2x"), "{m:?}");
        }
        assert_eq!(val(&plan(Mode::High, &scan), "s:light_mode"), Some("on"), "an 8 GB laptop needs Light");
    }

    #[test]
    fn a_12_gb_card_keeps_the_series_x_at_two_thirds_and_no_frame_generation() {
        let scan = pc("NVIDIA GeForce RTX 4070", 12_282, 2560, 1440, 144);
        let high = plan(Mode::High, &scan);
        assert_eq!(val(&high, "o:console"), Some("x"));
        assert_eq!(val(&high, "s:upscaler_mode"), Some("quality"));
        assert_eq!(val(&high, "s:frame_generation"), Some("off"));
        assert_eq!(val(&plan(Mode::Low, &scan), "s:frame_generation"), Some("2x"), "a Series S leaves the room");
    }

    #[test]
    fn a_mode_is_written_recognised_and_custom_after_a_change() {
        let (pkg, root) = package("apply");
        let scan = pc("NVIDIA GeForce RTX 5080", 16_303, 2560, 1440, 170);
        assert_eq!(current(&pkg, &scan), None);
        larp_settings::write(&pkg, "s:graphics_preset", "high").unwrap();
        for m in ALL {
            apply(&pkg, m, &scan).unwrap();
            assert_eq!(current(&pkg, &scan), Some(m), "{m:?}");
            assert_eq!(apply(&pkg, m, &scan).unwrap(), 0, "{m:?}: a second press changes nothing");
        }
        apply(&pkg, Mode::Low, &scan).unwrap();
        assert_eq!(larp_settings::read(&pkg, "s:graphics_preset").as_deref(), Some("default"), "no level of an earlier pick stays behind");
        larp_settings::write(&pkg, "s:frame_generation", "off").unwrap();
        assert_eq!(current(&pkg, &scan), None, "a change by hand makes it Custom");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_saved_ultra_reads_as_high() {
        assert_eq!(Mode::from_key("ultra"), Some(Mode::High));
        assert_eq!(Mode::from_key(" Ultra "), Some(Mode::High));
        assert_eq!(ALL.len(), 3);
    }

    #[test]
    fn a_mode_puts_every_option_back_first_ours_and_the_titles() {
        let (pkg, root) = package("all");
        let scan = pc("NVIDIA GeForce RTX 5080", 16_303, 2560, 1440, 170);
        // the player's look, a switch of the Quality tab, a start row and the title's own file
        let look: Vec<(String, String)> = items::all()
            .iter()
            .filter(|i| i.group == "Look" && !OWNED.contains(&i.id.as_str()) && matches!(i.store, items::Store::Settings { .. }))
            .filter_map(|i| i.choices.iter().map(|(v, _)| v.clone()).find(|v| !v.is_empty() && v != "default").map(|v| (i.id.clone(), v)))
            .collect();
        assert!(!look.is_empty());
        for (id, v) in &look {
            larp_settings::write(&pkg, id, v).unwrap();
        }
        larp_settings::write(&pkg, "s:graphics_preset", "high").unwrap();
        larp_settings::write(&pkg, "o:resolution", "1280x720").unwrap();
        larp_settings::write(&pkg, "o:pc_icons", "off").unwrap();
        let xml = larp_settings::title_settings_xml(&pkg);
        std::fs::create_dir_all(xml.parent().unwrap()).unwrap();
        std::fs::write(&xml, "<graphicsQualityPreset value=\"2.000000\" />").unwrap();
        apply(&pkg, Mode::Low, &scan).unwrap();
        for (id, _) in &look {
            assert_eq!(larp_settings::read(&pkg, id).as_deref(), Some("default"), "{id}");
        }
        assert_eq!(larp_settings::read(&pkg, "s:graphics_preset").as_deref(), Some("default"));
        assert_ne!(larp_settings::read(&pkg, "o:resolution").as_deref(), Some("1280x720"), "the start rows go back too");
        assert_eq!(larp_settings::read(&pkg, "o:pc_icons").as_deref(), Some("off"), "the keys' rows stay");
        assert!(!xml.exists(), "the title's own settings are moved aside");
        assert!(xml.with_extension("xml.before-preset").is_file());
        let _ = std::fs::remove_dir_all(root);
    }
}
