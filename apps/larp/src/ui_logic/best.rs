//! "Best settings for this PC": what the rules (`autoset::RULES`, each backed by our runs and
//! testers' logs) and the launcher's recommendation (`launcher::recommend`) give this PC, and the
//! same for every class of card memory, with what we measured on cards of that class. The classes'
//! rows are worked out by the very rules the game starts with, on a PC of that class, so the table
//! never says something the game would not do.

use std::path::Path;

use crate::autoset;
use crate::pcscan::{Display, Gpu, NVIDIA, Scan};
use crate::play::launcher::items::Rec;
use crate::play::launcher::{FrameGen, recommend_for};

/// A class of cards by their own memory.
pub struct Class {
    pub label: &'static str,
    /// The class holds cards with this many MB or fewer (and more than the class before).
    pub up_to_mb: u64,
    /// The card memory the class's row is worked out for.
    pub sample_mb: u64,
    /// Cards of the class, as examples.
    pub cards: &'static str,
    /// What we measured on cards of the class (our runs, testers' logs), or that we have not.
    pub seen: &'static str,
}

pub static CLASSES: &[Class] = &[
    Class {
        label: "6 GB or less",
        up_to_mb: 6656,
        sample_mb: 6144,
        cards: "RTX 2060, RTX 3050 6 GB, RTX 4050 laptop",
        seen: "No tester's logs from a card this size yet. The rules keep it a Series S with textures two levels down and \
               Light mode, to stay inside 6 GB.",
    },
    Class {
        label: "8 GB",
        up_to_mb: 8704,
        sample_mb: 8192,
        cards: "RTX 3060 Ti, 3070, 4060, 5050, 5060 (desktop or laptop), RX 7600",
        seen: "RTX 5050 laptop at 1080p as a Series S: 28-32 fps (32 with Light mode) with the card 98 % busy and its memory full (7.6 GB \
               against a 7.1 GB budget). Frame generation 2x made it worse: 50 ms a frame and 548 long frames a \
               minute. RTX 3070 laptop with FSR frame generation: 46 ms a frame.",
    },
    Class {
        label: "10 to 11 GB",
        up_to_mb: 11776,
        sample_mb: 10240,
        cards: "RTX 3080 10 GB, RTX 2080 Ti",
        seen: "No tester's logs from a card this size yet. The two-thirds render size costs about 400 MB more than half \
               (measured on a 16 GB card), which these cards have room for.",
    },
    Class {
        label: "12 GB",
        up_to_mb: 12800,
        sample_mb: 12288,
        cards: "RTX 3060 12 GB, 4070, 4070 SUPER, 4070 Ti, 5070, RX 7700 XT",
        seen: "RTX 4070 Ti tester as a Series X at 1080p with 2x: over the card's budget 10 minutes in, frame generation \
               switched off by the game, 39 fps. RTX 4070 \
               SUPER tester: frame generation 4x flickered until it was reset (3x and 4x need an RTX 50 card).",
    },
    Class {
        label: "16 GB",
        up_to_mb: 17408,
        sample_mb: 16384,
        cards: "RTX 4060 Ti 16 GB, 4070 Ti SUPER, 4080, 5060 Ti 16 GB, 5070 Ti, 5080, RX 7800 XT, RX 9070 XT",
        seen: "RTX 5080 at 1440p, night street: 20.3 ms a frame (49 fps) as a Series X, 14.9 ms (67 fps) as a Series S.",
    },
    Class {
        label: "20 GB or more",
        up_to_mb: u64::MAX,
        sample_mb: 24576,
        cards: "RTX 3090, 4090, 5090, RX 7900 XTX",
        seen: "No runs of ours on these cards yet: the 16 GB setup, with room to spare.",
    },
];

/// The class of a card with `mb` of its own (`None`: not known).
pub fn class_of(mb: u64) -> Option<usize> {
    (mb > 0).then(|| CLASSES.iter().position(|c| mb <= c.up_to_mb).unwrap_or(CLASSES.len() - 1))
}

/// One recommended setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    /// The option's id in `larp_settings` (`o:console`, `s:light_mode`, `w:LARP_X_LOOK`).
    pub id: &'static str,
    pub label: &'static str,
    /// The value as the option stores it.
    pub value: String,
    /// The value as the page shows it.
    pub shown: String,
    pub why: String,
    /// The game applies it by itself at every start unless the player set the option otherwise.
    pub automatic: bool,
    /// An option of the Settings page the page can write (the water size is a switch of the rules'
    /// alone, shown only).
    pub settable: bool,
    /// Other values that count as the pick (3x and 4x frame generation on an RTX 50 card).
    pub also: &'static [&'static str],
}

/// Whether the option's value `now` (as `larp_settings::read` gives it) already is the pick: the
/// same value, or `default` (or unset) where the default means it.
pub fn same(now: &str, p: &Pick) -> bool {
    let now = now.trim();
    if now.eq_ignore_ascii_case(&p.value) || p.also.iter().any(|a| now.eq_ignore_ascii_case(a)) {
        return true;
    }
    let unset = now.is_empty() || now.eq_ignore_ascii_case("default");
    // the rules' own picks are given at every start while the option is left at default
    let default_is = match p.id {
        "s:light_mode" | "s:frame_generation" => "off",
        "s:upscaler_mode" => "console",
        _ => "",
    };
    unset && (p.automatic || !p.settable || p.value.eq_ignore_ascii_case(default_is))
}

/// A settings.ini value as the option stores it: the choice's text (`texture_detail` 1 is "1 level
/// down"), else as it is.
fn stored(key: &str, value: &str) -> String {
    let Some(s) = larp_game::settings::SETTINGS.iter().find(|s| s.key == key) else { return value.to_owned() };
    if let Some(c) = s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(value)) {
        return c.text.to_owned();
    }
    match value.parse::<f64>() {
        Ok(n) => s.choices.iter().find(|c| (c.value - n).abs() < 1e-4).map_or_else(|| value.to_owned(), |c| c.text.to_owned()),
        Err(_) => value.to_owned(),
    }
}

fn rtx50(scan: &Scan) -> bool {
    scan.card.as_ref().is_some_and(|c| c.vendor == NVIDIA && c.rtx_series().is_some_and(|s| s >= 50))
}

/// A PC of a class: an NVIDIA RTX 40 card with `mb` of its own, a 1440p 144 Hz screen, 32 GB of RAM.
pub fn sample_scan(mb: u64) -> Scan {
    Scan {
        card: Some(Gpu { name: "NVIDIA GeForce RTX 4070".into(), vendor: NVIDIA, own_mb: mb, ..Gpu::default() }),
        ram_mb: 32 * 1024,
        display: Some(Display { width: 2560, height: 1440, hz: 144, ..Display::default() }),
        ..Scan::default()
    }
}

fn texture_text(v: &str) -> String {
    match v {
        "0" => "full".into(),
        "1" => "one level down".into(),
        "2" => "two levels down".into(),
        v => v.to_owned(),
    }
}

/// The render size `upscaler_mode=console` gives on this console (a Series S's half on every card
/// since 12-17: nothing above the console).
fn console_size(series_s: bool) -> &'static str {
    if series_s { "console: half of each side" } else { "console: 1440 lines (all of a 1440p screen)" }
}

/// What the rules and the launcher recommend for `scan`, in the page's order. `series_s`: the
/// console to work them out for (`None`: the one the rules suggest).
pub fn picks(scan: &Scan, series_s: Option<bool>) -> Vec<Pick> {
    let series_s = series_s.unwrap_or(autoset::suggest(scan).0);
    let rec = recommend_for(scan, series_s);
    let rules = autoset::recommendations(scan, series_s);
    let rule = |name: &str| rules.iter().find(|(n, _, _)| n == name).map(|(_, v, why)| (v.clone(), why.clone()));
    let mut out = Vec::new();
    let (cwhy, _) = autoset::suggest(scan);
    out.push(Pick {
        id: "o:console",
        label: "Console",
        value: if series_s { "s" } else { "x" }.into(),
        shown: if series_s { "Xbox Series S" } else { "Xbox Series X" }.into(),
        why: if cwhy {
            "A card with 8.5 GB or less of its own: the testers' 8 GB cards filled their memory even as a Series S.".into()
        } else {
            "The card has room for the Series X's picture.".into()
        },
        automatic: false,
        settable: true, also: &[],
    });
    out.push(Pick {
        id: "s:light_mode",
        label: "Light mode",
        value: if rec.choices.light { "on" } else { "off" }.into(),
        shown: if rec.choices.light { "on" } else { "off" }.into(),
        why: if rec.choices.light {
            "Fewer people and cars and a shorter detail distance: for 8 GB laptop cards, cards of 6.5 GB or less, \
             integrated graphics or under 16 GB of RAM."
                .into()
        } else {
            "The full city: this PC does not need it.".into()
        },
        automatic: false,
        settable: true, also: &[],
    });
    let fg = rec.choices.frame_gen;
    out.push(Pick {
        id: "s:frame_generation",
        label: "Frame generation",
        value: fg.setting().into(),
        shown: if fg == FrameGen::Off { "off".into() } else { fg.setting().to_owned() },
        why: if fg == FrameGen::Off {
            if scan.card_mb() > 0 && scan.card_mb() < 10_240 {
                "It takes 0.3-0.7 GB of card memory of its own, and the testers' 8 GB cards collapsed with it on.".into()
            } else if !series_s && (1..=12_800).contains(&scan.card_mb()) {
                "The Series X alone fills this card's memory: a tester's RTX 4070 Ti lost its frame generation to it 10 minutes in.".into()
            } else {
                "It needs an RTX 40 or 50 card (DLSS) and a screen of 100 Hz or more to help.".into()
            }
        } else {
            "The card has the memory for it and the screen the refresh; 3x and 4x on RTX 50 cards are yours to try.".into()
        },
        automatic: false,
        settable: true,
        also: if fg != FrameGen::Off && rtx50(scan) { &["3x", "4x"] } else { &[] },
    });
    let (mode, mode_shown, mode_why, mode_auto) = match rule("upscaler_mode") {
        Some((v, why)) => {
            let text = if v.starts_with("0.66") { "quality".to_owned() } else { v.clone() };
            let shown = format!("{text} (two thirds of each side)");
            (text, shown, why, true)
        }
        // A Series X's own size is the whole of a 1440p or smaller screen: native, DLSS only as
        // anti-aliasing. That is not best performance (user 12-16: "best performance shoudl laod the
        // best performance to vissual possibler"): two thirds of each side, upscaled.
        None if !series_s && scan.display.as_ref().map_or(true, |d| d.height <= 1440) => (
            "quality".to_owned(),
            "quality (two thirds of each side)".to_owned(),
            "On a Series X the console's own render size is the whole of a 1440p or smaller screen (native). Two \
             thirds of each side, upscaled by DLSS or FSR, keeps the picture and frees about a fifth of the card's \
             frame: 23.1 against 18.8 ms at the night street on an RTX 5080 at 1440p."
                .to_owned(),
            false,
        ),
        None => (
            "console".to_owned(),
            console_size(series_s).to_owned(),
            "The console's own render size for this console and card.".to_owned(),
            false,
        ),
    };
    // Ray Reconstruction where the render size is two thirds on a Series X: the title's denoisers
    // at that size leave the traced light grainy at night (user 12-16, RTX 5080: "dlss rr fix it").
    // It cost about 2.5 ms at native (12-14); two thirds frees about 4. RTX 40 or later, 15 GB or more.
    let rr = !series_s
        && mode == "quality"
        && scan.card_mb() >= 15_360
        && scan.card.as_ref().filter(|c| c.vendor == NVIDIA).and_then(|c| c.rtx_series()).is_some_and(|s| s >= 40);
    out.push(Pick { id: "s:upscaler_mode", label: "Render size", value: mode, shown: mode_shown, why: mode_why, automatic: mode_auto, settable: true, also: &[] });
    if rr {
        out.push(Pick {
            id: "s:upscaler",
            label: "Upscaler",
            value: "dlss rr".into(),
            shown: "DLSS Ray Reconstruction".into(),
            why: "At two thirds of each side the game's own denoisers leave the traced light grainy at night; Ray \
                  Reconstruction steadies it, for about 2.5 ms of the 4 the smaller render size frees (RTX 5080)."
                .into(),
            automatic: false,
            settable: true,
            also: &[],
        });
    }
    // The cap counts the game's own frames (frame generation's come on top). With frame generation
    // on a fast screen it is left high, so a PC with the frames to spare is not held at 60.
    let hz = scan.display.as_ref().map_or(0, |d| d.hz);
    let cap = match (fg != FrameGen::Off, hz) {
        (true, h) if h >= 120 => "120",
        (true, h) if h >= 90 => "90",
        _ => "60",
    };
    out.push(Pick {
        id: "o:frame_rate",
        label: "Frame-rate cap",
        value: cap.into(),
        shown: cap.into(),
        why: if fg != FrameGen::Off {
            format!("The cap counts the game's own frames, and 2x frame generation shows twice as many on your {hz} Hz screen.")
        } else {
            "60, twice the console's 30.".into()
        },
        automatic: false,
        settable: true,
        also: &[],
    });
    if let Some((v, why)) = rule("texture_detail") {
        out.push(Pick { id: "s:texture_detail", label: "Textures", shown: texture_text(&v), value: stored("texture_detail", &v), why, automatic: true, settable: true, also: &[] });
    }
    if let Some((v, why)) = rule("LARP_X_LOOK") {
        out.push(Pick { id: "w:LARP_X_LOOK", label: "Series X look", shown: "on (2048x1024 water, fuller fog)".into(), value: v, why, automatic: true, settable: true, also: &[] });
    } else if let Some((v, why)) = rule("LARP_S_WATER") {
        out.push(Pick { id: "w:LARP_S_WATER", label: "Water reflections", shown: v.clone(), value: v, why, automatic: true, settable: false, also: &[] });
    }
    if let Some((v, why)) = rule("upscaler_sharpening") {
        out.push(Pick { id: "s:upscaler_sharpening", label: "Sharpening", shown: v.clone(), value: stored("upscaler_sharpening", &v), why, automatic: true, settable: true, also: &[] });
    }
    // The player's choice, never automatic: suggested where the game runs near 30 fps (Normal keeps
    // today's settings).
    if (1..=8704).contains(&scan.card_mb()) && scan.laptop().is_some() {
        out.push(Pick {
            id: "w:LARP_LOW_LOOK",
            label: "Low settings, more fps",
            shown: "on (Normal keeps today's settings)".into(),
            value: "1".into(),
            why: "an 8 GB laptop card runs about 30 fps fully busy: the console's half size, DLSS K and eight cheaper settings, an estimated 4-11 ms".into(),
            automatic: false,
            settable: true,
            also: &[],
        });
    }
    out
}

/// The upscaler the game's default picks on this PC, and what is missing for it (`missing`: the
/// upscaler sets whose files are not in `bin`, `play::missing_upscalers`).
pub fn upscaler(scan: &Scan, missing: &[&str]) -> (String, Option<String>) {
    let rtx = scan.card.as_ref().is_some_and(|c| c.vendor == NVIDIA && c.rtx_series().is_some());
    let fsr = !missing.contains(&"fsr");
    if rtx {
        if missing.contains(&"dlss") {
            return (
                "DLSS (after NVIDIA's files are downloaded)".into(),
                Some("The card has DLSS; NVIDIA's DLSS files aren't downloaded yet, so the game falls back to FSR or its own upscaler.".into()),
            );
        }
        // `larp_gpu::rr::by_default`: an RTX 40 card or later with room, in the Series S mode only.
        let rr = scan.card_mb() >= 11_776 && scan.card.as_ref().and_then(|c| c.rtx_series()).is_some_and(|s| s >= 40);
        return (if rr { "DLSS (Ray Reconstruction as a Series S)".into() } else { "DLSS".into() }, None);
    }
    if fsr {
        ("FSR".into(), None)
    } else {
        ("the game's own upscaler (FSR after AMD's files are downloaded)".into(), Some("AMD's FSR files aren't downloaded yet.".into()))
    }
}

/// The class rows: per class, (label, cards, its picks for the console the rules suggest, seen).
pub fn class_rows() -> Vec<(&'static Class, Vec<Pick>)> {
    CLASSES.iter().map(|c| (c, picks(&sample_scan(c.sample_mb), None))).collect()
}

/// Lines that are not a setting: the rules' warnings for this PC and the screen's variable refresh.
pub fn tips(scan: &Scan, series_s: bool) -> Vec<String> {
    let mut out: Vec<String> = autoset::warnings(scan, series_s).into_iter().map(str::to_owned).collect();
    if let Some(d) = &scan.display {
        // a FreeSync block, or range limits as wide as a variable refresh screen's (48-170 Hz); a
        // fixed-refresh screen's limits are narrow (56-76 Hz)
        let vrr = d.edid.as_ref().and_then(|e| e.range.filter(|&(lo, hi)| e.freesync || (hi >= 100 && lo * 2 <= hi)));
        if let Some((lo, hi)) = vrr {
            out.push(format!(
                "The screen looks able to do variable refresh ({lo}-{hi} Hz): turn on G-SYNC or FreeSync in the NVIDIA or AMD \
                 control panel. Without it frames land on a fixed {} Hz grid and look uneven at any frame rate.",
                d.hz
            ));
        }
    }
    out
}

/// The picks as recommendations for `larp_settings::recommendation`.
pub fn as_recs(picks: &[Pick]) -> Vec<Rec> {
    picks
        .iter()
        .map(|p| {
            let name = match p.id.split_once(':') {
                Some(("o", k)) => format!("options.{k}"),
                Some((_, k)) => k.to_owned(),
                None => p.id.to_owned(),
            };
            Rec { name, value: p.value.clone(), why: p.why.clone() }
        })
        .collect()
}

/// Whether the package's `bin` has every upscaler set.
pub fn upscalers_missing(bin: &Path) -> Vec<&'static str> {
    crate::play::missing_upscalers(bin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(p: &'a [Pick], id: &str) -> Option<&'a Pick> {
        p.iter().find(|x| x.id == id)
    }

    #[test]
    fn classes_cover_every_card_size_in_order() {
        assert_eq!(class_of(0), None);
        assert_eq!(CLASSES[class_of(6144).unwrap()].label, "6 GB or less");
        assert_eq!(CLASSES[class_of(7910).unwrap()].label, "8 GB");
        assert_eq!(CLASSES[class_of(10240).unwrap()].label, "10 to 11 GB");
        assert_eq!(CLASSES[class_of(12282).unwrap()].label, "12 GB");
        assert_eq!(CLASSES[class_of(16303).unwrap()].label, "16 GB");
        assert_eq!(CLASSES[class_of(32607).unwrap()].label, "20 GB or more");
        for w in CLASSES.windows(2) {
            assert!(w[0].up_to_mb < w[1].up_to_mb && w[0].sample_mb <= w[0].up_to_mb);
        }
    }

    #[test]
    fn rows_follow_the_rules_the_game_starts_with() {
        let rows = class_rows();
        let eight = &rows[1].1;
        assert_eq!(find(eight, "o:console").unwrap().value, "s");
        assert_eq!(find(eight, "s:frame_generation").unwrap().value, "off");
        assert_eq!(find(eight, "s:texture_detail").unwrap().value, "1 level down");
        let sixteen = &rows[4].1;
        assert_eq!(find(sixteen, "o:console").unwrap().value, "x");
        assert_eq!(find(sixteen, "s:frame_generation").unwrap().value, "2x");
        assert!(find(sixteen, "s:texture_detail").is_none());
        let twelve = &rows[3].1;
        assert_eq!(find(twelve, "s:texture_detail").unwrap().value, "1 level down");
        // every pick the page can write is a value its option takes
        for (_, picks) in &rows {
            for p in picks.iter().filter(|p| p.settable) {
                let o = crate::ui_logic::larp_settings::find(p.id).unwrap_or_else(|| panic!("no option {}", p.id));
                assert!(
                    crate::ui_logic::larp_settings::recommendation(&as_recs(picks), &o.id).is_some(),
                    "{} = {} is not a choice of it",
                    p.id,
                    p.value
                );
            }
        }
    }

    /// Reflex 2 Frame Warp is opt-in: no class's row, and no PC's picks, turn it on.
    #[test]
    fn frame_warp_is_never_a_pick() {
        for (_, picks) in class_rows() {
            assert!(find(&picks, "s:frame_warp").is_none());
        }
        for mb in [6144, 8192, 12_282, 16_303] {
            for s in [Some(true), Some(false), None] {
                assert!(find(&picks(&sample_scan(mb), s), "s:frame_warp").is_none());
            }
        }
    }

    #[test]
    fn default_counts_as_the_pick_where_default_means_it() {
        let p = |id: &'static str, value: &str, automatic: bool| Pick { id, label: "", value: value.into(), shown: String::new(), why: String::new(), automatic, settable: true, also: &[] };
        assert!(same("default", &p("s:light_mode", "off", false)));
        assert!(!same("default", &p("s:light_mode", "on", false)));
        assert!(same("", &p("s:texture_detail", "1 level down", true)));
        assert!(!same("full", &p("s:texture_detail", "1 level down", true)));
        assert!(same("Console", &p("s:upscaler_mode", "console", false)));
        assert!(!same("ask", &p("o:console", "s", false)));
    }

    #[test]
    fn a_series_s_on_a_16_gb_card_stays_at_the_console_and_dlss_needs_its_files() {
        let scan = sample_scan(16303);
        let s = picks(&scan, Some(true));
        assert!(find(&s, "w:LARP_X_LOOK").is_none() && find(&s, "w:LARP_S_WATER").is_none());
        let (name, missing) = upscaler(&scan, &["dlss", "streamline"]);
        assert!(name.contains("after") && missing.is_some(), "{name}");
        assert_eq!(upscaler(&scan, &[]).1, None);
    }

    /// A Series X on a 1440p screen is not left at native (the user 12-16), and the cap follows
    /// frame generation and the screen.
    #[test]
    fn best_performance_upscales_a_series_x_at_1440p_and_caps_for_the_screen() {
        let mut scan = sample_scan(16303);
        scan.display = Some(Display { width: 2560, height: 1440, hz: 170, ..Display::default() });
        let x = picks(&scan, Some(false));
        assert_eq!(find(&x, "s:upscaler_mode").unwrap().value, "quality");
        assert_eq!(find(&x, "o:frame_rate").unwrap().value, "120");
        assert_eq!(find(&x, "s:upscaler").unwrap().value, "dlss rr", "a 16 GB RTX 40 at two thirds gets Ray Reconstruction");
        assert!(find(&picks(&sample_scan(12288), Some(false)), "s:upscaler").is_none(), "not on a 12 GB card");
        assert!(!same("default", find(&x, "s:upscaler_mode").unwrap()), "default (console, native) is not the pick");
        // a 4K screen: the console's own size is already two thirds
        scan.display = Some(Display { width: 3840, height: 2160, hz: 60, ..Display::default() });
        let k = picks(&scan, Some(false));
        assert_eq!(find(&k, "s:upscaler_mode").unwrap().value, "console");
        assert_eq!(find(&k, "o:frame_rate").unwrap().value, "60");
        // an 8 GB card: no frame generation, the game's own 60
        let eight = picks(&sample_scan(8192), None);
        assert_eq!(find(&eight, "o:frame_rate").unwrap().value, "60");
    }
}

/// BEST PERFORMANCE (the launcher's one press, user 12-14: "a simple button for best performance, no
/// complex panel"): every option back to its default, ours and the title's own
/// ([`super::larp_settings::reset_for_preset`]: no ultra left behind, no Ray Reconstruction where it
/// costs), then every pick of [`picks`] for this PC written, the low settings too where they are
/// offered. The number of options changed.
pub fn best_performance(pkg: &super::Package, scan: &Scan) -> Result<usize, String> {
    // Counted as the options whose value differs from before the press (a value put back and then
    // set again as it was is no change), as modes::apply counts: a second press changes nothing.
    let before = super::larp_settings::read_all(pkg);
    super::larp_settings::reset_for_preset(pkg)?;
    for p in picks(scan, None) {
        if !p.settable {
            continue;
        }
        let now = super::larp_settings::read(pkg, p.id).unwrap_or_default();
        if !same(&now, &p) {
            super::larp_settings::write(pkg, p.id, &p.value)?;
        }
    }
    let after = super::larp_settings::read_all(pkg);
    Ok(after.iter().filter(|(id, v)| before.iter().find(|(b, _)| b == id).is_none_or(|(_, bv)| bv != v)).count())
}
