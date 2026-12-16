//! The launcher's choices for this PC: a table of rules ([`RULES`]) from the PC scan's facts
//! (`pcscan.rs`) and the console the player picked to the switches the game starts with, each rule
//! with its reason and the evidence it rests on (our A/B runs and testers' logs). A rule is only
//! here with evidence; what the scan reads but no evidence decides yet is said in the log and left
//! at its default ([`NO_RULE`]).
//!
//! The player always wins. A rule gives:
//! - a setting of the game's (`texture_detail`): as an automatic default
//!   (`LARP_AUTO_SETTINGS`, `larp_hle::settings`), which settings.ini's value wins over and F10
//!   still changes; not given at all when settings.ini, options.ini or a switch of the player's
//!   sets it;
//! - a switch (`LARP_NAME=value`): not given when options.ini's `switches` or the environment the
//!   launcher was started with names it;
//! - a warning: a line in the logs, nothing changed (what the player chose stays);
//! - the console the question suggests (its default, and the choice when nobody can be asked).
//!
//! Every choice is said in the logs as `auto: X=Y because Z [evidence]`, and every one the player's
//! value won over too.
//!
//! The idea of a launcher that sets a PC up from its hardware: Ignition's "Detect" (github.com/
//! zro-zro-zro-zro/Ignition ed653a5, MIT, `LarpSettings.cs` `Detect`); its values are not taken
//! (they are not backed by runs of ours), only the shape: the card's facts in, the values with a
//! line on why out.

use crate::pcscan::{NVIDIA, Scan};

/// A fact a rule asks for; all of a rule's must hold. An empty list: every PC.
#[derive(Clone, Copy, Debug)]
pub enum If {
    /// The console the player picked.
    SeriesS,
    SeriesX,
    /// The game's card has this many MB of its own or fewer (and is known).
    CardMbAtMost(u64),
    /// The game's card has fewer MB of its own than this (and is known).
    CardMbBelow(u64),
    /// The game's card has more MB of its own than this (and is known).
    CardMbAbove(u64),
    /// The game's card is not an NVIDIA RTX of this series or later (a known series below it, or
    /// another vendor's card).
    NotRtxAtLeast(u32),
    /// The PC runs on its battery now.
    OnBattery,
    /// A laptop (`Scan::laptop`: the card's name, or a battery beside an integrated GPU).
    Laptop,
    /// The PC has less memory than this, MB (and it was read).
    RamMbBelow(u64),
    /// The player's settings.ini sets this key to one of these values.
    PlayerSets(&'static str, &'static [&'static str]),
    /// Nothing of the player's (settings.ini, options.ini, a switch) sets this key, or the
    /// setting's variable, to one of these values.
    PlayerLeaves(&'static str, &'static [&'static str]),
    /// Something of the player's (settings.ini, options.ini, a switch) sets this key, or the
    /// setting's variable, to one of these values.
    PlayerChose(&'static str, &'static [&'static str]),
}

/// What a rule does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Then {
    /// The console question suggests the Series S.
    SuggestSeriesS,
    /// A setting of the game's (settings.ini's key and value), given as an automatic default.
    Setting(&'static str, &'static str),
    /// A switch of the layer's.
    Switch(&'static str, &'static str),
    /// A line in the logs, nothing changed.
    Warn(&'static str),
}

pub struct Rule {
    pub id: &'static str,
    pub when: &'static [If],
    pub then: Then,
    /// Why, in one line.
    pub why: &'static str,
    /// Where the evidence is.
    pub source: &'static str,
}

/// The rules, in order: the first rule that gives a setting or a switch decides it.
pub static RULES: &[Rule] = &[
    Rule {
        id: "console-small-card",
        when: &[If::CardMbAtMost(8704)],
        then: Then::SuggestSeriesS,
        why: "a card with 8.5 GB or less of its own: the testers' 8 GB cards (RTX 5050 and RTX 3070 laptops) \
              filled their memory even as a Series S",
        source: "tester logs 12-08 to 12-10 (t5050-1210b, 1210-z1); fps-loop NOTES 12-10 03:15",
    },
    Rule {
        id: "dred-faults",
        when: &[],
        then: Then::Switch("LARP_D3D12_DRED", "faults"),
        why: "a driver reset names the faulting page at no measurable cost; full breadcrumbs (1) make every \
              command about 10x dearer on the card",
        source: "RTX 5080 bench 12-06 (dred-modes 55eb3b0)",
    },
    Rule {
        id: "sections-2mb",
        when: &[],
        then: Then::Switch("LARP_SECTION_MB", "2"),
        why: "physical pages in 2 MiB sections: one large section let Windows' large-page worker stall the \
              open world for 0.5-1 s",
        source: "runs sm1-sm4 11-28 (0-2 frames over 150 ms against 20-116)",
    },
    Rule {
        id: "long-frame-stacks",
        when: &[],
        then: Then::Switch("LARP_STALL_MS", "70"),
        why: "every thread's stack in the log when an in-world frame runs 70 ms (16 at most a run): a tester's               once-a-second 80 ms hitch since build 22 does not happen here, so the log has to say what it is",
        source: "tester log build 29 12-10 (9950X3D, 240 Hz, DLSS frame generation); fps-loop NOTES 12-10 16:40",
    },
    Rule {
        id: "textures-s-6gb",
        when: &[If::SeriesS, If::CardMbAtMost(6656)],
        then: Then::Setting("texture_detail", "2"),
        why: "a Series S title assumes about 8 GB for its graphics; this card has 6.5 GB or less",
        source: "the launcher's card table (builds 10-27); 8 GB testers at 1 level down still reached their budget",
    },
    Rule {
        id: "textures-s-8gb",
        when: &[If::SeriesS, If::CardMbAtMost(8704)],
        then: Then::Setting("texture_detail", "1"),
        why: "a Series S title assumes about 8 GB for its graphics; this card has 8.5 GB or less and the \
              system's budget is under that",
        source: "the launcher's card table (builds 10-27); RTX 5050 laptop tester (budget 7142 MB, 1210-z1)",
    },
    Rule {
        id: "textures-x-8gb",
        when: &[If::SeriesX, If::CardMbAtMost(8704)],
        then: Then::Setting("texture_detail", "2"),
        why: "a Series X title assumes about 13 GB for its graphics; this card has 8.5 GB or less",
        source: "the launcher's card table (builds 10-27)",
    },
    Rule {
        id: "textures-x-12gb",
        when: &[If::SeriesX, If::CardMbAtMost(12800)],
        then: Then::Setting("texture_detail", "1"),
        why: "a Series X title assumes about 13 GB for its graphics; this card has 12.5 GB or less",
        source: "the launcher's card table (builds 10-27); RTX 4070 Ti tester at 11.5 of 12.3 GB (12-09)",
    },
    // Crispness on cards under the 11.5 GiB where two thirds and Ray Reconstruction are the default
    // (`larp_gpu::dlss::roomy_card`, 0ccd0e8). Memory costs: crisp1 (12-11, RTX 5080, Series S, 1440p
    // output, card memory peak: half 7807 MB; two thirds +400 MB; with Ray Reconstruction +620 MB)
    // for the render scale; the rest are ESTIMATES from the targets' sizes (not measured).
    // 8 GB class (6.5-8.5 GB card): ~+6 MB water.
    // 10 GB class (8.5-11.5 GB card): the same ~+6 MB and two thirds +400 MB = ~+406 MB.
    // (Until 12-15 these cards also had the mip fix, +0 MB, and, in the Series S mode, sharpening
    // 0.2, ~+30 MB: both departed from the console's picture and are gone; see `console-mip-bias`
    // and NO_RULE's sharpening.)
    Rule {
        id: "console-mip-bias",
        // Every PC. Until 12-15 cards under 11.5 GB got LARP_MIP_SECOND_FIX=1 (crisp-mip-small-card).
        when: &[],
        then: Then::Switch("LARP_MIP_SECOND_FIX", "0"),
        why: "the textures are sampled with the title's own upscaler bias, log2(render / output) - 1 (-2 at \
              half, -1.58 at two thirds), as the console's samplers take it; the +1 correction once given to \
              cards under 11.5 GB saved no card memory (the streamer picks levels from the render size, not \
              the samplers' bias) and made textures one level softer than the console's",
        source: "visual review 12-15 U1; sampler.rs level_bias and corrected_second; dlss.rs set_stream_scale",
    },
    Rule {
        id: "crisp-water-s-small-card",
        // Every Series S card up to 15 GB: above that the Series X look's 2048x1024 is given
        // (`x-look-s-16gb`). Until 12-12 only cards under 11.5 GB had it, and the 12 GB class kept
        // the console's 512x256.
        when: &[If::SeriesS, If::CardMbAtMost(15360)],
        then: Then::Switch("LARP_S_WATER", "1024x512"),
        why: "a Series S's planar water reflection is 512x256, the softest part of the picture in crisp1's \
              half-size arm (\"water still look like smudged\", the user 12-11); 1024x512 costs about 6 MB of \
              card memory (estimated: 8 B colour + 4 B depth a pixel, mips included, 4x the pixels). The \
              Series X look's 2048x1024 with its fog cost 0.3-0.9 ms on an RTX 5080 (wat1 vs ltoA2 12-12)",
        source: "crisp1 12-11 (water 512x256 in all four arms); wat1 12-12 (sharper dock reflections and ripples \
                 with the Series X look on a Series S); the Series X look, 2048x1024, was played 48 min",
    },
    Rule {
        id: "crisp-scale-s-10gb",
        // (Not with Light mode on: its render size is its own, balanced, for the card time it frees.)
        when: &[If::SeriesS, If::CardMbAbove(8704), If::CardMbBelow(11776), If::PlayerLeaves("light_mode", &["on", "1"])],
        then: Then::Setting("upscaler_mode", "0.6667"),
        why: "two thirds of each side (DLSS quality) was clearly sharper than half in crisp1 for +400 MB of card \
              memory at a 1440p output (measured on a 16 GB card); a card of 8.5 to 11.5 GB has about 2 GB more \
              budget than the 8 GB tester cards that went over theirs at this size (12-08). No Ray \
              Reconstruction here (+220 MB more)",
        source: "crisp1 12-11 (a1 vs a0, peak 8207 vs 7807 MB); fps-loop NOTES 12-10 04:25 (8 GB over budget)",
    },
    Rule {
        id: "x-look-s-16gb",
        // (Not with Light mode on: it frees card time, and the Series X look is never used with it.)
        when: &[If::SeriesS, If::CardMbAbove(15360), If::PlayerLeaves("light_mode", &["on", "1"])],
        then: Then::Switch("LARP_X_LOOK", "all"),
        why: "a Series S keeps the console's 512x256 water reflection and its lowest fog (\"water still look like \
              smudged\" on a Series S, the user 12-11); a 16 GB card has room for the Series X look's 2048x1024 \
              water and fuller fog: vis1 vs vis2 (12-12, RTX 5080, Series S, 1440p, same walk on the user's save, \
              with 16x texture filtering too) 19.6 vs 20.1 ms a frame, within the walk's run-to-run spread",
        source: "fps-loop NOTES 12-12 vis2; the Series X look played 48 min on build 34 (12-11)",
    },
    // Low settings, more fps (12-12): the player's choice (Settings, Picture, Look, or Best settings
    // for this PC), never automatic: "keep the normal option what we've been playing up to until now"
    // (the user). Normal stays the default. With it on, the console's own half size and DLSS K come
    // with the low look's eight title settings (LARP_LOW_LOOK=1, written by the game). For the RTX
    // 5050 laptop: card 36.8 ms a frame at the median (98% busy), 1120x624 from Light's 0.58 floor.
    // Savings are ESTIMATES (fps-loop lowend-1212.md), not A/B runs.
    Rule {
        id: "low-settings-console-size",
        when: &[If::PlayerChose("LARP_LOW_LOOK", &["1"])],
        then: Then::Setting("render_scale_floor", "0"), // none
        why: "Low settings, more fps: Light mode's render floor (0.58 each side) renders 35% more pixels than the \
              console's own half size (the RTX 5050 laptop: 1120x624 instead of 960x544 at 1080p); the console's \
              own size: est. 2-5 ms and 26% less render-target memory",
        source: "fps-loop lowend-1212.md item 0 (5050 build 37 log); light.rs PRESET.render_floor",
    },
    Rule {
        id: "low-settings-dlss-k",
        when: &[If::PlayerChose("LARP_LOW_LOOK", &["1"])],
        then: Then::Setting("dlss_model", "11"), // K
        why: "Low settings, more fps: at the console's half size the automatic model is the heavier M; K is the \
              lighter transformer model: est. 0.3-0.8 ms on a laptop card, slightly less crisp",
        source: "fps-loop lowend-1212.md item 1; DLSS evaluation 0.556 ms with M on the 5080 at S 1080p",
    },
    Rule {
        id: "low-settings-suggested-laptop-8gb",
        when: &[If::CardMbAtMost(8704), If::Laptop, If::PlayerLeaves("LARP_LOW_LOOK", &["1"])],
        then: Then::Warn(
            "a laptop card of 8 GB runs the game at about 30 fps with the card fully busy: Low settings, more fps \
             (Settings, Picture, Look) trades some picture for an estimated 4-11 ms a frame; Normal keeps today's settings",
        ),
        why: "the RTX 5050 laptop: 28-32 fps, card 98% busy, 36.8 ms median (build 37 log); the low settings are \
              the player's choice",
        source: "fps-loop lowend-1212.md",
    },
    Rule {
        id: "series-x-small-card",
        when: &[If::SeriesX, If::CardMbAtMost(8704)],
        then: Then::Warn(
            "Xbox Series X on a card of 8.5 GB or less: the game is likely to run out of card memory and slow \
             down; Series S is suggested for it (choose it on the Play page)",
        ),
        why: "the testers' 8 GB cards filled their memory even as a Series S",
        source: "tester logs 12-08 to 12-10 (t5050-1210b, 1210-z1)",
    },
    Rule {
        id: "frame-generation-small-card",
        when: &[If::CardMbBelow(10240), If::PlayerSets("frame_generation", &["2x", "3x", "4x", "1", "2", "3"])],
        // A warning only since 12-12 (the user: "let people do what they want"): until then it
        // turned frame generation off on a small card although settings.ini had it on.
        then: Then::Warn(
            "frame generation on a card under 10 GB: it takes 0.3-0.7 GB of card memory of its own and the testers' \
             8 GB cards slowed down with it; kept on as you chose (F10, Picture, Frame generation turns it off)",
        ),
        why: "frame generation takes 0.3-0.7 GB of card memory of its own (1.8 GB outside the layer's pools at 4x \
              against 0.8-1.2 GB without) and the testers' 8 GB cards collapsed with it on: RTX 5050 laptop 50.1 ms \
              a frame and 548 long frames a minute at 2x against 33.4 ms without, Streamline out of card memory; \
              RTX 3070 laptop with FSR's: 46 ms",
        source: "fps-loop NOTES 12-09 (01:25, t20, 19:35 tester logs); rework STUTTER.md fix 2 (b28, b29)",
    },
    Rule {
        id: "multi-frame-generation",
        when: &[If::NotRtxAtLeast(50), If::PlayerSets("frame_generation", &["3x", "4x", "2", "3"])],
        then: Then::Warn(
            "frame generation 3x or 4x (settings.ini) needs an RTX 50 card; on this card set 2x or off \
             (F10, Picture, Frame generation)",
        ),
        why: "a tester's RTX 4070 SUPER with 4x in its settings flickered until the setting was reset",
        source: "fps-loop NOTES 12-09 (tester issues)",
    },
    Rule {
        id: "on-battery",
        when: &[If::OnBattery],
        then: Then::Warn("on battery power: plug the laptop in for the game; on battery the card and the processor run slower"),
        why: "the testers' laptop cards already ran power-bound on mains (31-50 W at 99 % busy); on battery \
              Windows and the driver lower that further",
        source: "tester logs 12-10 (1210-b, t5050-1210)",
    },
    Rule {
        id: "ram-under-20gb",
        when: &[If::RamMbBelow(20 * 1024)],
        then: Then::Warn(
            "less than 20 GB of RAM: the game's own memory reached 23-27 GB on 32 GB PCs, so Windows will page \
             it to disk; keep the pagefile System managed and close other programs",
        ),
        why: "private memory of 22.9 GB (RTX 5050 laptop tester) and 27 GB (our PC) in play",
        source: "fps-loop NOTES 12-09 user session, 12-10 03:15",
    },
];

/// What the scan reads but no rule decides yet, and the defaults no rule changes on purpose (the
/// console's own), said in the log with why the default stays.
pub static NO_RULE: &[(&str, &str)] = &[
    (
        "the processor's cores (count, hybrid, X3D)",
        "the game binds its threads to the better cores and sizes its pipeline workers from the logical \
         processors itself (LARP_CORES, LARP_PIPELINE_BACKGROUND_WORKERS); no A/B shows a better value per CPU",
    ),
    (
        "the display's refresh and variable refresh",
        "the fix for uneven frames is variable refresh in the driver (G-Sync or FreeSync), the player's setting; \
         a refresh-locked pace held 28 fps in our runs and is not a default",
    ),
    ("an AMD or Intel card", "no runs of ours or testers' on them yet; the layer picks its vendor paths itself"),
    ("two GPUs", "the game runs on the high-performance one itself (LARP_ADAPTER)"),
    (
        "sharpening after the upscaler (upscaler_sharpening)",
        "off on every card, as on the console: the title's FidelityFX dispatch asks for sharpness 0 and its own \
         sharpening never runs with an upscaler (larp-gpu sharpen.rs). Until 12-15 the Series S mode on cards under \
         11.5 GB got 0.2 (crisp-sharpening-s-small-card), which sharpened the denoisers' leftover speckle too (not captured); \
         off saves those cards about 30 MB and a short output-sized pass",
    ),
];

/// What the player set: settings.ini's options (not `default`), options.ini's choices that stand
/// for a setting, and the switches of options.ini and of the environment.
#[derive(Clone, Debug, Default)]
pub struct Player {
    /// (setting key or `LARP_` name, value, where it was set).
    pub given: Vec<(String, String, String)>,
}

impl Player {
    fn find(&self, name: &str) -> Option<&(String, String, String)> {
        self.given.iter().rev().find(|(n, _, _)| n.eq_ignore_ascii_case(name))
    }

    pub fn add(&mut self, name: &str, value: &str, from: &str) {
        self.given.push((name.to_owned(), value.to_owned(), from.to_owned()));
    }

    /// settings.ini's options with a value other than `default`, from its text (UTF-8; a UTF-16
    /// file is decoded by its byte order mark).
    pub fn read_settings(&mut self, bytes: &[u8]) {
        let text = match bytes {
            [0xff, 0xfe, rest @ ..] => {
                String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
            }
            [0xfe, 0xff, rest @ ..] => {
                String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>())
            }
            _ => String::from_utf8_lossy(bytes).into_owned(),
        };
        for line in text.lines() {
            let t = line.trim().trim_start_matches('\u{feff}');
            if t.is_empty() || t.starts_with([';', '#', '[']) {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else { continue };
            let v = v.split([';', '#']).next().unwrap_or("").trim();
            if !v.is_empty() && !v.eq_ignore_ascii_case("default") {
                self.add(k.trim(), v, "settings.ini");
            }
        }
    }
}

/// The launcher's choices for this start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decision {
    /// settings.ini's keys and values for `LARP_AUTO_SETTINGS`.
    pub settings: Vec<(&'static str, &'static str)>,
    /// `LARP_` switches.
    pub switches: Vec<(&'static str, &'static str)>,
    /// The `auto:` lines for the logs.
    pub lines: Vec<String>,
}

impl Decision {
    /// `LARP_AUTO_SETTINGS`'s value: `key=value` separated by commas; `None` when there is none.
    pub fn auto_settings(&self) -> Option<String> {
        (!self.settings.is_empty()).then(|| self.settings.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(","))
    }
}

/// Whether `cond` holds on this PC for this console (`None`: not chosen yet, no console fact holds).
fn holds(cond: If, scan: &Scan, series_s: Option<bool>, player: &Player) -> bool {
    let card = scan.card_mb();
    match cond {
        If::SeriesS => series_s == Some(true),
        If::SeriesX => series_s == Some(false),
        If::CardMbAtMost(mb) => card > 0 && card <= mb,
        If::CardMbBelow(mb) => card > 0 && card < mb,
        If::CardMbAbove(mb) => card > 0 && card > mb,
        If::NotRtxAtLeast(series) => match &scan.card {
            Some(c) if c.vendor == NVIDIA => c.rtx_series().is_some_and(|s| s < series) || !c.name.to_ascii_uppercase().contains("RTX"),
            Some(_) => true,
            None => false,
        },
        If::OnBattery => scan.on_battery(),
        If::Laptop => scan.laptop().is_some(),
        If::RamMbBelow(mb) => scan.ram_mb > 0 && scan.ram_mb < mb,
        If::PlayerSets(key, values) => {
            player.find(key).is_some_and(|(_, v, from)| from == "settings.ini" && values.iter().any(|w| w.eq_ignore_ascii_case(v)))
        }
        If::PlayerLeaves(key, values) => !player
            .find(key)
            .or_else(|| setting_env(key).and_then(|e| player.find(e)))
            .is_some_and(|(_, v, _)| values.iter().any(|w| w.eq_ignore_ascii_case(v))),
        If::PlayerChose(key, values) => player
            .find(key)
            .or_else(|| setting_env(key).and_then(|e| player.find(e)))
            .is_some_and(|(_, v, _)| values.iter().any(|w| w.eq_ignore_ascii_case(v))),
    }
}

fn applies(rule: &Rule, scan: &Scan, series_s: Option<bool>, player: &Player) -> bool {
    rule.when.iter().all(|&c| holds(c, scan, series_s, player))
}

/// The console the question suggests: the Series S when a [`Then::SuggestSeriesS`] rule holds,
/// and the line that says why.
pub fn suggest(scan: &Scan) -> (bool, Option<String>) {
    let player = Player::default();
    match RULES.iter().find(|r| r.then == Then::SuggestSeriesS && applies(r, scan, None, &player)) {
        Some(r) => (true, Some(format!("auto: console suggested: Xbox Series S because {} [{}] ({})", r.why, r.source, r.id))),
        None => (false, None),
    }
}

/// A setting's environment variable and a value's text, from the game's settings table.
fn setting_env(key: &str) -> Option<&'static str> {
    larp_game::settings::SETTINGS.iter().find(|s| s.key == key).and_then(|s| s.env)
}

fn setting_text(key: &str, value: &str) -> String {
    let n = value.parse::<f64>().ok();
    larp_game::settings::SETTINGS
        .iter()
        .find(|s| s.key == key)
        .and_then(|s| s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(value) || n.is_some_and(|n| (c.value - n).abs() < 1e-4)))
        .map_or_else(|| value.to_owned(), |c| c.text.to_owned())
}

/// The settings, switches and warnings for this PC as this console, the player's values kept.
pub fn decide(scan: &Scan, series_s: bool, player: &Player) -> Decision {
    let mut d = Decision::default();
    let mut decided: Vec<&'static str> = Vec::new();
    for rule in RULES.iter().filter(|r| applies(r, scan, Some(series_s), player)) {
        let because = format!("because {} [{}] ({})", rule.why, rule.source, rule.id);
        match rule.then {
            Then::SuggestSeriesS => {}
            Then::Warn(text) => d.lines.push(format!("auto: warning: {text}; {because}")),
            Then::Setting(key, value) => {
                if decided.contains(&key) {
                    continue;
                }
                decided.push(key);
                let shown = setting_text(key, value);
                let player_value = player.find(key).or_else(|| setting_env(key).and_then(|e| player.find(e)));
                match player_value {
                    Some((name, v, from)) => d.lines.push(format!(
                        "auto: {key} left to the player: {from} has {name}={v} (the scan's choice was {shown}, {because})"
                    )),
                    None => {
                        d.settings.push((key, value));
                        d.lines.push(format!("auto: {key}={shown} (a default for this PC; F10 changes it) {because}"));
                    }
                }
            }
            Then::Switch(name, value) => {
                if decided.contains(&name) {
                    continue;
                }
                decided.push(name);
                match player.find(name) {
                    Some((_, v, from)) => {
                        d.lines.push(format!("auto: {name} left to the player: {from} has {name}={v} (the scan's choice was {value}, {because})"))
                    }
                    None => {
                        d.switches.push((name, value));
                        d.lines.push(format!("auto: {name}={value} {because}"));
                    }
                }
            }
        }
    }
    for (fact, why) in NO_RULE {
        d.lines.push(format!("auto: no rule for {fact}: {why}; the default stays"));
    }
    d
}

/// What the rules give for this PC and console, for a settings page: `(name, value, why)` with the
/// name a settings key or a `LARP_` switch, the first rule per name deciding (as [`decide`]).
pub fn recommendations(scan: &Scan, series_s: bool) -> Vec<(String, String, String)> {
    let player = Player::default();
    let mut out: Vec<(String, String, String)> = Vec::new();
    for rule in RULES.iter().filter(|r| applies(r, scan, Some(series_s), &player)) {
        let (name, value) = match rule.then {
            Then::Setting(k, v) | Then::Switch(k, v) => (k, v),
            _ => continue,
        };
        if out.iter().any(|(n, _, _)| n == name) {
            continue;
        }
        out.push((name.to_owned(), value.to_owned(), format!("{}.", rule.why.trim_end_matches('.'))));
    }
    out
}

/// The rules' warnings for this PC and console (`Then::Warn`), for a settings page.
pub fn warnings(scan: &Scan, series_s: bool) -> Vec<&'static str> {
    let player = Player::default();
    RULES
        .iter()
        .filter(|r| applies(r, scan, Some(series_s), &player))
        .filter_map(|r| match r.then {
            Then::Warn(text) => Some(text),
            _ => None,
        })
        .collect()
}

/// The `LARP_` names a rule can give (switches and the settings' variables): the ones of the
/// launcher's own environment it passes on, as the player's.
pub fn rule_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = RULES
        .iter()
        .filter_map(|r| match r.then {
            Then::Switch(name, _) => Some(name),
            Then::Setting(key, _) => setting_env(key),
            _ => None,
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcscan::{AMD, Gpu, Power};

    fn pc(name: &str, vendor: u32, mb: u64) -> Scan {
        Scan {
            card: Some(Gpu { name: name.into(), vendor, own_mb: mb, ..Gpu::default() }),
            ram_mb: 32 * 1024,
            ..Scan::default()
        }
    }

    fn laptop_5050() -> Scan {
        pc("NVIDIA GeForce RTX 5050 Laptop GPU", NVIDIA, 7910)
    }

    fn has(d: &Decision, needle: &str) -> bool {
        d.lines.iter().any(|l| l.contains(needle))
    }

    #[test]
    fn every_rule_has_a_reason_and_a_source() {
        for r in RULES {
            assert!(!r.why.trim().is_empty() && !r.source.trim().is_empty(), "{}", r.id);
            assert!(RULES.iter().filter(|o| o.id == r.id).count() == 1, "{} twice", r.id);
            // The suggestion is made before the console is known.
            if r.then == Then::SuggestSeriesS {
                assert!(!r.when.iter().any(|c| matches!(c, If::SeriesS | If::SeriesX)), "{}", r.id);
            }
            // A setting a rule gives is one of the game's, with a value it takes.
            if let Then::Setting(key, value) = r.then {
                let s = larp_game::settings::SETTINGS.iter().find(|s| s.key == key).expect(key);
                let n: f64 = value.parse().expect(value);
                assert!(s.choices.iter().any(|c| (c.value - n).abs() < 1e-4), "{key}={value}");
                assert!(!s.target.in_block(), "{key}: LARP_AUTO_SETTINGS takes the layer's own options only");
            }
        }
    }

    /// NVIDIA Reflex 2 Frame Warp is the player's own choice: no rule turns it on (it needs
    /// NVIDIA's library, which Mangrove never ships).
    #[test]
    fn no_rule_gives_frame_warp() {
        for r in RULES {
            assert!(!matches!(r.then, Then::Setting("frame_warp", _) | Then::Switch("LARP_FRAME_WARP", _)), "{}", r.id);
        }
        assert!(!rule_names().contains(&"LARP_FRAME_WARP"));
    }

    #[test]
    fn small_cards_are_suggested_series_s() {
        assert!(suggest(&laptop_5050()).0);
        assert!(suggest(&pc("NVIDIA GeForce RTX 3070 Laptop GPU", NVIDIA, 8192)).0);
        assert!(!suggest(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282)).0);
        assert!(!suggest(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303)).0);
        // A card not read: no suggestion.
        assert!(!suggest(&Scan::default()).0);
    }

    #[test]
    fn texture_detail_follows_the_card_and_the_console() {
        let player = Player::default();
        let at = |scan: &Scan, s: bool| {
            let mut v = decide(scan, s, &player).settings;
            v.retain(|(k, _)| *k == "texture_detail");
            v
        };
        assert_eq!(at(&laptop_5050(), true), vec![("texture_detail", "1")]);
        assert_eq!(at(&laptop_5050(), false), vec![("texture_detail", "2")]);
        assert_eq!(at(&pc("small", NVIDIA, 6144), true), vec![("texture_detail", "2")]);
        assert_eq!(at(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282), false), vec![("texture_detail", "1")]);
        assert!(at(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282), true).is_empty());
        assert!(at(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false).is_empty());
        let d = decide(&laptop_5050(), true, &player);
        assert_eq!(d.auto_settings().as_deref(), Some("texture_detail=1"));
        assert!(has(&d, "auto: texture_detail=1 level down"));
        assert!(decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &player).auto_settings().is_none());
    }

    #[test]
    fn crisp_rules_follow_the_card_class_and_console() {
        let player = Player::default();
        let has_set = |d: &Decision, k: &str, v: &str| d.settings.contains(&(k, v)) || d.switches.iter().any(|s| *s == (k, v));
        // 8 GB (5050 laptop): the free levers only; no render scale step.
        let d8 = decide(&laptop_5050(), true, &player);
        assert!(has_set(&d8, "LARP_S_WATER", "1024x512"));
        // No sharpening on any card (12-15, U5): the console sharpens nothing.
        assert!(!d8.settings.iter().any(|s| s.0 == "upscaler_sharpening"));
        assert!(has(&d8, "auto: no rule for sharpening after the upscaler (upscaler_sharpening): off on every card"));
        assert!(!d8.settings.iter().any(|s| s.0 == "upscaler_mode"));
        // 10 GB (an RTX 3080): two thirds as well.
        let d10 = decide(&pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), true, &player);
        assert!(has_set(&d10, "upscaler_mode", "0.6667"));
        // Series X on 10 GB: no water or scale rule for it.
        let x10 = decide(&pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), false, &player);
        assert!(!has_set(&x10, "LARP_S_WATER", "1024x512") && !x10.settings.iter().any(|s| s.0 == "upscaler_mode"));
        // 12 GB and up keep the title's values (their two thirds and RR are the layer's default),
        // but for the water: 1024x512 on 12 GB, the Series X look's on 16 GB (below).
        for mb in [12_282, 16_303] {
            let big = decide(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, mb), true, &player);
            assert!(!big.settings.iter().any(|s| s.0 == "upscaler_mode" || s.0 == "upscaler_sharpening"), "{mb}");
            assert_eq!(has_set(&big, "LARP_S_WATER", "1024x512"), mb == 12_282, "{mb}");
        }
        // The Series X look on a Series S: 16 GB cards only.
        let s16 = decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), true, &player);
        assert!(has_set(&s16, "LARP_X_LOOK", "all"));
        assert!(!has_set(&decide(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282), true, &player), "LARP_X_LOOK", "all"));
        assert!(!has_set(&decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &player), "LARP_X_LOOK", "all"));
        // The player's own render size or sharpening wins.
        let mut mine = Player::default();
        mine.add("upscaler_mode", "performance", "settings.ini");
        mine.add("LARP_SHARPENING", "0", "options.ini switches");
        let d = decide(&pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), true, &mine);
        assert!(!d.settings.iter().any(|s| s.0 == "upscaler_mode" || s.0 == "upscaler_sharpening"));
        assert!(has(&d, "auto: upscaler_mode left to the player"));
        // Light mode on (settings.ini, or the launcher's question): its own render size stays.
        for (name, from) in [("light_mode", "settings.ini"), ("LARP_LIGHT", "options.ini switches")] {
            let mut light = Player::default();
            light.add(name, if name == "light_mode" { "on" } else { "1" }, from);
            let d = decide(&pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), true, &light);
            assert!(!d.settings.iter().any(|s| s.0 == "upscaler_mode"), "{name}");
            assert!(!d.settings.iter().any(|s| s.0 == "upscaler_sharpening"), "{name}");
        }
        // The title's own texture bias, as the console samples it, on every card (12-15, U1): the
        // +1 correction is no card's default, and the reason is in the log.
        for (scan, s) in [(laptop_5050(), true), (pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), false), (pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), true), (Scan::default(), true)] {
            let d = decide(&scan, s, &player);
            assert!(has_set(&d, "LARP_MIP_SECOND_FIX", "0") && !has_set(&d, "LARP_MIP_SECOND_FIX", "1"), "{:?}", d.switches);
            assert!(has(&d, "auto: LARP_MIP_SECOND_FIX=0 because the textures are sampled with the title's own upscaler bias"));
        }
        // The player's own correction still wins.
        let mut fix = Player::default();
        fix.add("LARP_MIP_SECOND_FIX", "1", "options.ini switches");
        assert!(!has_set(&decide(&laptop_5050(), true, &fix), "LARP_MIP_SECOND_FIX", "0"));
    }

    #[test]
    fn every_pc_gets_the_standing_switches() {
        let d = decide(&Scan::default(), false, &Player::default());
        assert_eq!(
            d.switches,
            vec![("LARP_D3D12_DRED", "faults"), ("LARP_SECTION_MB", "2"), ("LARP_STALL_MS", "70"), ("LARP_MIP_SECOND_FIX", "0")]
        );
        assert!(has(&d, "auto: LARP_D3D12_DRED=faults because"));
    }

    #[test]
    fn the_player_wins() {
        // settings.ini's texture_detail, options.ini's `full`, a switch of the player's.
        for (name, value, from) in [
            ("texture_detail", "full", "settings.ini"),
            ("texture_detail", "full", "options.ini"),
            ("LARP_TEXTURE_DETAIL", "0", "options.ini switches"),
        ] {
            let mut player = Player::default();
            player.add(name, value, from);
            let d = decide(&laptop_5050(), true, &player);
            assert!(!d.settings.iter().any(|s| s.0 == "texture_detail"), "{from}");
            assert!(has(&d, &format!("auto: texture_detail left to the player: {from} has {name}={value}")), "{:?}", d.lines);
        }
        let mut player = Player::default();
        player.add("LARP_D3D12_DRED", "1", "the environment");
        let d = decide(&Scan::default(), false, &player);
        assert_eq!(d.switches, vec![("LARP_SECTION_MB", "2"), ("LARP_STALL_MS", "70"), ("LARP_MIP_SECOND_FIX", "0")]);
        assert!(has(&d, "auto: LARP_D3D12_DRED left to the player: the environment has LARP_D3D12_DRED=1"));
    }

    #[test]
    fn settings_ini_is_read() {
        let mut p = Player::default();
        p.read_settings(b"; comment\n[picture]\nframe_generation = 2x ; on\ntexture_detail = default\nreflex=on\n");
        assert_eq!(p.given.len(), 2);
        assert_eq!(p.find("frame_generation").map(|g| g.1.as_str()), Some("2x"));
        assert!(p.find("texture_detail").is_none());
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("frame_generation = 4x\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let mut q = Player::default();
        q.read_settings(&utf16);
        assert_eq!(q.find("frame_generation").map(|g| g.1.as_str()), Some("4x"));
    }

    #[test]
    fn low_settings_are_the_players_choice_and_normal_stays_the_default() {
        // Normal (nothing chosen): today's settings on the 5050 laptop, with a suggestion only.
        let d = decide(&laptop_5050(), true, &Player::default());
        assert!(!d.switches.iter().any(|s| s.0 == "LARP_LOW_LOOK"), "{:?}", d.switches);
        assert!(!d.settings.iter().any(|s| s.0 == "render_scale_floor" || s.0 == "dlss_model"), "{:?}", d.settings);
        assert!(has(&d, "auto: warning: a laptop card of 8 GB"));
        // Low settings chosen in the launcher (an options.ini switch): the half size and DLSS K come with it.
        let mut low = Player::default();
        low.add("LARP_LOW_LOOK", "1", "options.ini switches");
        let l = decide(&laptop_5050(), true, &low);
        assert!(l.settings.iter().any(|s| s.0 == "render_scale_floor" && s.1 == "0"), "{:?}", l.settings);
        assert!(l.settings.iter().any(|s| s.0 == "dlss_model" && s.1 == "11"));
        assert!(!has(&l, "auto: warning: a laptop card of 8 GB"));
        // A desktop card is not told; a player who chose it there still gets it.
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 4060", NVIDIA, 8_188), true, &Player::default()), "laptop card of 8 GB"));
        assert!(decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &low).settings.iter().any(|s| s.0 == "dlss_model"));
        // The player's own floor wins over the low settings' one.
        let mut own = low;
        own.read_settings(b"render_scale_floor = balanced\n");
        assert!(!decide(&laptop_5050(), true, &own).settings.iter().any(|s| s.0 == "render_scale_floor"));
    }

    #[test]
    fn frame_generation_warnings() {
        let mut fg2 = Player::default();
        fg2.read_settings(b"frame_generation = 2x\n");
        let mut fg4 = Player::default();
        fg4.read_settings(b"frame_generation = 4x\n");
        // An 8 GB card with frame generation in settings.ini: a warning, the player's choice kept
        // (12-12); a 16 GB card says nothing.
        let d = decide(&laptop_5050(), true, &fg2);
        assert!(!d.switches.iter().any(|s| s.0 == "LARP_FRAME_GENERATION"), "{:?}", d.switches);
        assert!(has(&d, "auto: warning: frame generation on a card under 10 GB"));
        assert!(!d.settings.iter().any(|s| s.0 == "frame_generation"));
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &fg2), "card under 10 GB"));
        let big = decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &fg2);
        assert!(!big.switches.iter().any(|s| s.0 == "LARP_FRAME_GENERATION"));
        // 4x: an RTX 50 may, an RTX 40 and another vendor's card may not; an unknown name says nothing.
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &fg4), "needs an RTX 50"));
        assert!(has(&decide(&pc("NVIDIA GeForce RTX 4070 SUPER", NVIDIA, 12_282), false, &fg4), "needs an RTX 50"));
        assert!(has(&decide(&pc("AMD Radeon RX 7800 XT", AMD, 16_368), false, &fg4), "needs an RTX 50"));
        assert!(has(&decide(&pc("NVIDIA GeForce GTX 1080 Ti", NVIDIA, 11_264), false, &fg4), "needs an RTX 50"));
        assert!(!has(&decide(&pc("NVIDIA RTX A4000", NVIDIA, 16_376), false, &fg4), "needs an RTX 50"));
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 4070 SUPER", NVIDIA, 12_282), false, &fg2), "needs an RTX 50"));
        // From another place than settings.ini (a switch), the rule does not read it.
        let mut sw = Player::default();
        sw.add("frame_generation", "4x", "options.ini switches");
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 4070 SUPER", NVIDIA, 12_282), false, &sw), "needs an RTX 50"));
    }

    #[test]
    fn console_battery_and_memory_warnings() {
        let none = Player::default();
        assert!(has(&decide(&laptop_5050(), false, &none), "auto: warning: Xbox Series X on a card of 8.5 GB"));
        assert!(!has(&decide(&laptop_5050(), true, &none), "Xbox Series X on a card"));
        let mut s = laptop_5050();
        assert!(!has(&decide(&s, true, &none), "on battery"));
        s.power = Some(Power { battery: true, on_mains: Some(false), percent: Some(40) });
        assert!(has(&decide(&s, true, &none), "auto: warning: on battery power"));
        s.power = Some(Power { battery: true, on_mains: Some(true), percent: Some(40) });
        assert!(!has(&decide(&s, true, &none), "on battery"));
        s.ram_mb = 16 * 1024 - 300;
        assert!(has(&decide(&s, true, &none), "less than 20 GB of RAM"));
        s.ram_mb = 0;
        assert!(!has(&decide(&s, true, &none), "of RAM"));
    }

    #[test]
    fn unknown_facts_are_said_and_left() {
        let d = decide(&Scan::default(), false, &Player::default());
        assert_eq!(d.lines.iter().filter(|l| l.starts_with("auto: no rule for ")).count(), NO_RULE.len());
        assert!(d.lines.iter().all(|l| l.starts_with("auto: ")));
    }

    #[test]
    fn rule_names_are_the_switches_and_the_settings_variables() {
        assert_eq!(rule_names(), vec![
                "LARP_D3D12_DRED",
                "LARP_DLSS_PRESET",
                "LARP_MIP_SECOND_FIX",
                "LARP_RENDER_FLOOR",
                "LARP_SECTION_MB",
                "LARP_STALL_MS",
                "LARP_S_WATER",
                "LARP_TEXTURE_DETAIL",
                "LARP_UPSCALER_SCALE",
                "LARP_X_LOOK"
            ]);
    }
}
