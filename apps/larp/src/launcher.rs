//! The launcher window: what `mangrove.exe` shows at the start (a double-click) in place of the
//! console question's dialogs. A Rust window in the manner of Ignition (a C# launcher by zro, MIT:
//! the design only, no code or art): a black sidebar, tabs (PLAY, CONTROLS, MODS, SAVES, BUILDS,
//! SETTINGS, HELP), an optional background picture and folding, explained settings.
//!
//! Drawing: the shapes with tiny-skia into a pixmap, the text with GDI (Segoe UI) over the same
//! pixels in a memory device context (`gfx.rs`). The one [`render`] serves the window and the preview
//! PNGs (`larp launcher-preview`), so the picture checked is the one shown. The pages are in
//! `pages/`, what a click does in `app.rs`, the Win32 loop in `window.rs`.
//!
//! Where things are kept, no new file: options.ini (the launcher's keys and `switches`), settings.ini
//! (the title's and the layer's options, as F10 edits them), bindings.ini (keys). `items.rs` is the
//! table every setting row is made from; `ini.rs` writes the files line by line, so comments and
//! unknown keys stay. Art (`art\` beside the program) is optional and never part of the package.
//!
//! The Play page's choices (console, Light mode, frame generation, upscaler mode) are applied at PLAY
//! by [`Choices::plan`]: with "Remember my choice" they are written, without they hold for this
//! start alone. The Settings page writes at once. The window is shown at every double-click; a
//! remembered console only picks its choice (`play --series-x|--series-s` starts the game at once).
//! `LARP_LAUNCHER_WINDOW=0` keeps the dialogs; a window that cannot be made falls back to them too.

use std::path::{Path, PathBuf};

use crate::autoset;
use crate::pcscan::{NVIDIA, Scan};

/// Pictures decoded with WIC (used by ui_logic::accounts).
#[path = "launcher/art.rs"]
pub mod art;
#[path = "launcher/ini.rs"]
pub mod ini;
/// The settings catalog and store (used by ui_logic::larp_settings and mods).
#[path = "launcher/items.rs"]
pub mod items;
#[path = "launcher/saves.rs"]
pub mod saves;
#[path = "launcher/survey.rs"]
pub mod survey;
#[path = "launcher/sys.rs"]
pub mod sys;
#[path = "launcher/zip.rs"]
pub mod zip;

// ---------------------------------------------------------------------------------------------
// The choices and where they go
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameGen {
    Off,
    X2,
    X3,
}

impl FrameGen {
    pub const ALL: [FrameGen; 3] = [FrameGen::Off, FrameGen::X2, FrameGen::X3];

    /// settings.ini's `frame_generation` value, also `LARP_FRAME_GENERATION`'s.
    pub fn setting(self) -> &'static str {
        match self {
            FrameGen::Off => "off",
            FrameGen::X2 => "2x",
            FrameGen::X3 => "3x",
        }
    }

    pub fn from_setting(s: &str) -> Option<FrameGen> {
        FrameGen::ALL.into_iter().find(|f| f.setting().eq_ignore_ascii_case(s.trim()))
    }

    pub fn label(self) -> &'static str {
        match self {
            FrameGen::Off => "Off",
            FrameGen::X2 => "2x",
            FrameGen::X3 => "3x",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quality {
    Console,
    Native,
    Quality,
    Balanced,
    Performance,
    /// A third of each side: without it a settings.ini `ultra performance` (F10's choice)
    /// read as unset, and the start's `LARP_UPSCALER_SCALE=console` overrode it (an RTX 5050
    /// laptop tester's build 37 log, 12-12: 1120x624 rendered instead of the choice's size).
    UltraPerformance,
}

impl Quality {
    pub const ALL: [Quality; 6] =
        [Quality::Console, Quality::Native, Quality::Quality, Quality::Balanced, Quality::Performance, Quality::UltraPerformance];

    /// settings.ini's `upscaler_mode` value.
    pub fn setting(self) -> &'static str {
        match self {
            Quality::Console => "console",
            Quality::Native => "native",
            Quality::Quality => "quality",
            Quality::Balanced => "balanced",
            Quality::Performance => "performance",
            Quality::UltraPerformance => "ultra performance",
        }
    }

    /// `LARP_UPSCALER_SCALE`'s value: `console`, or each side's part of the output's (the same
    /// numbers the setting's choices stand for).
    pub fn env(self) -> &'static str {
        match self {
            Quality::Console => "console",
            Quality::Native => "1",
            Quality::Quality => "0.667",
            Quality::Balanced => "0.58",
            Quality::Performance => "0.5",
            Quality::UltraPerformance => "0.333",
        }
    }

    pub fn from_setting(s: &str) -> Option<Quality> {
        Quality::ALL.into_iter().find(|q| q.setting().eq_ignore_ascii_case(s.trim()))
    }

    pub fn label(self) -> &'static str {
        match self {
            Quality::Console => "Console",
            Quality::Native => "Native",
            Quality::Quality => "Quality",
            Quality::Balanced => "Balanced",
            Quality::Performance => "Performance",
            Quality::UltraPerformance => "Ultra performance",
        }
    }
}

/// What the player set in the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choices {
    pub series_s: bool,
    pub light: bool,
    pub frame_gen: FrameGen,
    pub quality: Quality,
    pub remember: bool,
}

/// Where a start's choices go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// options.ini, kept.
    pub options: Vec<(&'static str, String)>,
    /// options.ini's values for this start only (not written).
    pub this_start: Vec<(&'static str, String)>,
    /// settings.ini, kept (the same lines F10's Picture page edits).
    pub settings: Vec<(&'static str, String)>,
    /// The game's `LARP_` switches for this start only.
    pub env: Vec<(&'static str, String)>,
}

impl Choices {
    pub fn plan(&self) -> Plan {
        let on = |b: bool| if b { "on" } else { "off" }.to_owned();
        if self.remember {
            Plan {
                options: vec![("console", if self.series_s { "s" } else { "x" }.to_owned()), ("light", on(self.light))],
                this_start: Vec::new(),
                settings: vec![
                    ("frame_generation", self.frame_gen.setting().to_owned()),
                    ("upscaler_mode", self.quality.setting().to_owned()),
                ],
                env: Vec::new(),
            }
        } else {
            Plan {
                // The console is asked again next time, as the dialog did without its box ticked.
                options: vec![("console", "ask".to_owned())],
                this_start: vec![("light", on(self.light))],
                settings: Vec::new(),
                env: vec![
                    ("LARP_FRAME_GENERATION", self.frame_gen.setting().to_owned()),
                    ("LARP_UPSCALER_SCALE", self.quality.env().to_owned()),
                ],
            }
        }
    }
}

/// What the files already say, for the window's first state (`None`: not set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    pub series_s: Option<bool>,
    pub light: Option<bool>,
    pub frame_gen: Option<FrameGen>,
    pub quality: Option<Quality>,
}

impl Saved {
    /// From options.ini's `console` and `light` and settings.ini's text.
    pub fn read(console: &str, light: &str, settings: Option<&str>) -> Saved {
        let remembered = matches!(console.trim().to_ascii_lowercase().as_str(), "x" | "series-x" | "seriesx" | "s" | "series-s" | "seriess");
        let mut s = Saved {
            series_s: match console.trim().to_ascii_lowercase().as_str() {
                "x" | "series-x" | "seriesx" => Some(false),
                "s" | "series-s" | "seriess" => Some(true),
                _ => None,
            },
            // options.ini's default is off, so an off counts as chosen only beside a remembered console.
            light: match light.trim().to_ascii_lowercase().as_str() {
                "on" => Some(true),
                "off" if remembered => Some(false),
                _ => None,
            },
            ..Saved::default()
        };
        for line in settings.unwrap_or("").lines() {
            let t = line.trim().trim_start_matches('\u{feff}');
            if t.starts_with([';', '#', '[']) {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else { continue };
            let v = v.split([';', '#']).next().unwrap_or("").trim();
            match k.trim() {
                "frame_generation" => s.frame_gen = FrameGen::from_setting(v),
                "upscaler_mode" => s.quality = Quality::from_setting(v),
                // settings.ini's own light_mode is the one F10 sets; options.ini's wins here.
                "light_mode" if s.light.is_none() => s.light = Some(v.eq_ignore_ascii_case("on")).filter(|_| !v.eq_ignore_ascii_case("default")),
                _ => {}
            }
        }
        s
    }
}

impl Choices {
    /// The window's first state: what is saved, else the recommendation.
    pub fn initial(rec: &Choices, saved: &Saved) -> Choices {
        Choices {
            series_s: saved.series_s.unwrap_or(rec.series_s),
            light: saved.light.unwrap_or(rec.light),
            frame_gen: saved.frame_gen.unwrap_or(rec.frame_gen),
            quality: saved.quality.unwrap_or(rec.quality),
            // Remembered when a console is: the window was opened with Shift to change it.
            remember: saved.series_s.is_some(),
        }
    }
}

/// `key=value, ...` for a log line.
pub fn keys(values: &[(&str, String)]) -> String {
    values.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ")
}

/// `text` (settings.ini, any encoding the game reads) with `key = value` in place of the key's line;
/// when there is none, at the start of `[picture]` (made at the end if missing). Every other line
/// stays, the file's line ends too.
pub fn set_ini_value(text: &str, key: &str, value: &str) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let is_key = |l: &str| {
        let t = l.trim().trim_start_matches('\u{feff}');
        !t.starts_with([';', '#', '[']) && t.split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
    };
    let new = format!("{key} = {value}");
    if let Some(i) = lines.iter().rposition(|l| is_key(l)) {
        lines[i] = new;
    } else if let Some(i) = lines.iter().position(|l| l.trim().eq_ignore_ascii_case("[picture]")) {
        lines.insert(i + 1, new);
    } else {
        lines.push("[picture]".to_owned());
        lines.push(new);
    }
    lines.join(eol) + eol
}

/// `bytes` as text: UTF-16 by its byte order mark, else UTF-8.
fn decode(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], le: bool| {
        String::from_utf16_lossy(
            &rest.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect::<Vec<_>>(),
        )
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, true),
        [0xfe, 0xff, rest @ ..] => utf16(rest, false),
        _ => String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_owned(),
    }
}

/// settings.ini's text now, for the first state.
pub fn read_settings(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|b| decode(&b))
}

/// Writes `values` into settings.ini (made when there is none; the game's own full file is written
/// by it when its start finds none, and a file with these lines alone leaves the rest at default).
pub fn write_settings(path: &Path, values: &[(&'static str, String)]) -> std::io::Result<()> {
    let mut text = match std::fs::read(path) {
        Ok(b) => decode(&b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            "; The launcher window's choices. The menu over the game (F10) edits the same lines.\n[picture]\n".to_owned()
        }
        Err(e) => return Err(e),
    };
    for (k, v) in values {
        text = set_ini_value(&text, k, v);
    }
    ini::write_atomic(path, text.as_bytes())
}

// ---------------------------------------------------------------------------------------------
// The PC and the recommendation
// ---------------------------------------------------------------------------------------------

/// The scan, as the window says it.
#[derive(Clone, Debug, PartialEq)]
pub struct Hardware {
    pub card: String,
    pub vram: String,
    pub cpu: String,
    pub ram: String,
    pub screen: String,
}

fn gb(mb: u64) -> String {
    format!("{:.1} GB", mb as f64 / 1024.0)
}

/// A processor's name without the trademark signs and the words after the model.
pub fn short_cpu(name: &str) -> String {
    let mut s = name.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
    if let Some(i) = s.find(" @ ") {
        s.truncate(i);
    }
    for tail in [" Processor", " CPU", " with Radeon Graphics"] {
        s = s.replace(tail, "");
    }
    s.split_whitespace().filter(|w| !w.ends_with("-Core")).collect::<Vec<_>>().join(" ")
}

impl Hardware {
    pub fn from_scan(scan: &Scan) -> Hardware {
        let none = "Not detected".to_owned();
        let (card, vram) = match &scan.card {
            Some(c) => (c.name.clone(), format!("{} of its own", gb(c.own_mb))),
            None => (none.clone(), none.clone()),
        };
        let cpu = match (&scan.cpu, &scan.topology) {
            (Some(n), Some(_)) => short_cpu(n),
            (Some(n), None) => short_cpu(n),
            _ => none.clone(),
        };
        let ram = if scan.ram_mb > 0 { gb(scan.ram_mb) } else { none.clone() };
        let screen = match &scan.display {
            Some(d) => format!("{} x {}, {} Hz", d.width, d.height, d.hz),
            None => none,
        };
        Hardware { card, vram, cpu, ram, screen }
    }
}

/// The setup the rule table suggests for this PC, with its reason in a sentence.
#[derive(Clone, Debug, PartialEq)]
pub struct Recommendation {
    pub choices: Choices,
    pub reason: String,
}

pub fn recommend(scan: &Scan) -> Recommendation {
    // The console: the rule table's own suggestion (`autoset::suggest`).
    recommend_for(scan, autoset::suggest(scan).0)
}

/// [`recommend`] with the console given: frame generation and the render size depend on it.
pub fn recommend_for(scan: &Scan, series_s: bool) -> Recommendation {
    let mb = scan.card_mb();
    let integrated = scan.card.as_ref().is_some_and(|c| c.integrated);
    let low_ram = scan.ram_mb > 0 && scan.ram_mb < 16 * 1024;
    // Light mode: the PCs the game is hardest on. 8 GB laptop cards since 12-17: the RTX 5050 laptop's
    // card is 98 % busy with its memory full (tester logs, builds 37 to 54), and Light frees both
    // (1.2 ms and 157 MB, light1). Its larger render size is taken back on them (`light-console-size`).
    let small_laptop = (1..=8704).contains(&mb) && scan.laptop().is_some();
    let light = integrated || (mb > 0 && mb <= 6656) || low_ram || small_laptop;
    let rtx = scan.card.as_ref().filter(|c| c.vendor == NVIDIA).and_then(|c| c.rtx_series()).unwrap_or(0);
    let hz = scan.display.as_ref().map_or(0, |d| d.hz);
    // A Series X's frame fills a card of 12.5 GB or less by itself: an RTX 4070 Ti tester went over
    // its budget 10 minutes in, and the layer switched their frame generation off (build 53, 12-16).
    let x_fills_card = !series_s && mb > 0 && mb <= 12_800;
    // Frame generation: 2x on an RTX 40 or 50 card with the memory for it and a screen of 100 Hz
    // or more (never under 10 GB: `frame-generation-small-card`).
    let fg = if mb >= 10240 && !x_fills_card && rtx >= 40 && hz >= 100 { FrameGen::X2 } else { FrameGen::Off };
    // The render size: the console's own, except a Series X on such a card (over 8.5 GB) with
    // DLSS and a screen of 1440 lines or fewer, where the console's size is the whole screen:
    // two thirds of each side, a softer picture for less card time and smaller render targets.
    let lines = scan.display.as_ref().map_or(0, |d| d.height);
    let quality = if x_fills_card && mb > 8704 && rtx > 0 && (1..=1440).contains(&lines) { Quality::Quality } else { Quality::Console };
    let card = scan.card.as_ref().map_or("your card".to_owned(), |c| c.name.clone());
    let mut reason = if series_s {
        format!("{card} has {} of its own: the Series S draws less and keeps the game closer to it.", gb(mb))
    } else if mb == 0 {
        "The card's memory could not be read, so the full Series X setup is suggested.".to_owned()
    } else {
        format!("{card} ({}) runs the Series X picture.", gb(mb))
    };
    reason.push_str(if fg == FrameGen::X2 {
        " Frame generation 2x: the card has the memory for it and the screen the refresh."
    } else if x_fills_card && mb >= 10240 {
        " Frame generation off: the Series X alone fills this card's memory."
    } else if mb > 0 && mb < 10240 {
        " Frame generation off: it takes card memory of its own that this card lacks."
    } else {
        " Frame generation off."
    });
    if quality == Quality::Quality {
        reason.push_str(" Render size two thirds of each side (softer than native, faster, less card memory).");
    }
    if light {
        reason.push_str(if (1..=8704).contains(&mb) {
            " Light mode on: fewer people and cars and a shorter detail distance, at the console's render size."
        } else {
            " Light mode on: fewer people and cars and a shorter detail distance."
        });
    }
    Recommendation { choices: Choices { series_s, light, frame_gen: fg, quality, remember: true }, reason }
}

// ---------------------------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Neutral,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub text: String,
    pub tone: Tone,
}

impl Row {
    fn new(text: impl Into<String>, tone: Tone) -> Row {
        Row { text: text.into(), tone }
    }
}

/// The folders the window opens and looks into.
#[derive(Clone, Debug)]
pub struct Paths {
    pub bin: PathBuf,
    pub cache: PathBuf,
    pub logs: PathBuf,
    pub saves: PathBuf,
    pub game_dir: PathBuf,
    /// The package folder (options.ini, bindings.ini, `art\` and `mods\` are in or beside it).
    pub root: PathBuf,
    pub options_ini: PathBuf,
    pub bindings_ini: PathBuf,
    /// The title's settings.ini in the user's data.
    pub settings_ini: PathBuf,
    /// Where saves backups are kept.
    pub backups: PathBuf,
}

impl Paths {
    /// The paths for the package at `root` with the user's `data` folder (the one with `<title id>`).
    pub fn new(root: &Path, data: &Path, logs: &Path, game_dir: &Path) -> Paths {
        let title = data.join(super::TITLE_ID);
        Paths {
            bin: root.join("bin"),
            cache: root.join("cache"),
            logs: logs.to_owned(),
            saves: title.join("saves"),
            game_dir: game_dir.to_owned(),
            root: root.to_owned(),
            options_ini: root.join("options.ini"),
            bindings_ini: root.join("bindings.ini"),
            settings_ini: title.join("settings.ini"),
            backups: data.parent().unwrap_or(data).join("backups"),
        }
    }
}

/// What the status rows say that does not change while the window is open.
#[derive(Clone, Debug)]
pub struct Status {
    /// The upscaler sets whose files are missing now.
    pub missing: Vec<&'static str>,
    pub nv: Row,
    pub cache: Row,
}

/// The shader cache's state from the size of `cache\pipelines` (the layer's translations and
/// pipeline blobs, `carry_cache`): the driver's own compiled shaders are in the driver's cache,
/// which is not read here.
pub fn cache_row(cache: &Path) -> Row {
    fn size(dir: &Path, budget: &mut u32) -> u64 {
        let mut total = 0;
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if *budget == 0 {
                return total;
            }
            *budget -= 1;
            match e.file_type() {
                Ok(t) if t.is_dir() => total += size(&e.path(), budget),
                Ok(t) if t.is_file() => total += e.metadata().map_or(0, |m| m.len()),
                _ => {}
            }
        }
        total
    }
    let bytes = size(&cache.join("pipelines"), &mut 200_000);
    // `LARP_CACHE_STALE_NOTICE=1`: the last start's translator is not this build's (an update changed the
    // translation), so the translations in the cache are not served and the next start makes them again.
    if bytes >= 1 << 20
        && larp_gpu::shader_cache::stale_notice_on()
        && larp_gpu::shader_cache::stale_since_last_start(&cache.join("shaders")) == Some(true)
    {
        return Row::new(
            format!("Built ({}), but this update changed the shaders: the next start translates them again, some minutes", gb_or_mb(bytes)),
            Tone::Warn,
        );
    }
    row_for_cache(bytes)
}

fn row_for_cache(bytes: u64) -> Row {
    if bytes >= 1 << 20 {
        Row::new(format!("Built ({}); later starts are quick", gb_or_mb(bytes)), Tone::Ok)
    } else {
        Row::new("Not built: the first start compiles shaders, 5-20 min", Tone::Warn)
    }
}

fn gb_or_mb(bytes: u64) -> String {
    if bytes >= 1 << 30 { format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64) } else { format!("{} MB", bytes >> 20) }
}

/// The NVIDIA driver profile's row, from what `larp nvprofile` said of the game's program (the text
/// `nv_lookup` gives) or why none is wanted.
pub fn nv_row(wanted: bool, said: Option<&str>) -> Row {
    if !wanted {
        return Row::new("Not needed for this card", Tone::Neutral);
    }
    match said.map(str::to_ascii_lowercase) {
        None => Row::new("Set at the first start (one Windows prompt)", Tone::Warn),
        Some(s) if s.contains("not set") => Row::new("Not set yet (one Windows prompt at the start)", Tone::Warn),
        Some(s) if s.contains("is set") || s.contains("were written") => Row::new("Set: shader heap 1 GiB", Tone::Ok),
        Some(_) => Row::new("Checked at the start", Tone::Neutral),
    }
}

impl Status {
    /// The state for `paths`; `nv_wanted` is `profile_wanted`'s answer.
    pub fn read(paths: &Paths, nv_wanted: bool) -> Status {
        let said = nv_wanted
            .then(|| paths.game_dir.join(super::RUN_FOLDER).join(super::RUN_EXE))
            .filter(|p| p.is_file())
            .map(|p| super::nv_lookup(&p));
        Status { missing: super::missing_upscalers(&paths.bin), nv: nv_row(nv_wanted, said.as_deref()), cache: cache_row(&paths.cache) }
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

/// Everything the window shows.
#[derive(Clone, Debug)]
pub struct Model {
    pub hw: Hardware,
    pub rec: Recommendation,
    pub status: Status,
    pub build: String,
    pub game_dir: String,
    /// The card has under 10 GB: frame generation is a risk there (`autoset`'s rule).
    pub small_card: bool,
    pub downloading: bool,
    /// What the rules recommend for this PC per console (0: Series X, 1: Series S).
    pub recs: [Vec<Rec>; 2],
}

impl Model {
    pub fn new(scan: &Scan, status: Status, game_dir: &Path) -> Model {
        Model {
            hw: Hardware::from_scan(scan),
            rec: recommend(scan),
            status,
            build: crate::summary::build_stamp(),
            game_dir: game_dir.display().to_string(),
            small_card: scan.card_mb() > 0 && scan.card_mb() < 10240,
            downloading: false,
            recs: [recs_for(scan, false), recs_for(scan, true)],
        }
    }

    pub(crate) fn upscaler_row(&self) -> (Row, bool) {
        if self.downloading {
            return (Row::new("Downloading: a window shows the progress", Tone::Warn), false);
        }
        if self.status.missing.is_empty() {
            return (Row::new("Ready (DLSS, frame generation, FSR)", Tone::Ok), false);
        }
        let names: Vec<&str> = self.status.missing.iter().map(|m| if *m == "streamline" { "frame generation" } else { *m }).collect();
        (Row::new(format!("Missing: {}", names.join(", ")), Tone::Warn), true)
    }
}

/// A rule's value for a settings.ini key as the row stores it: the choice's text (`texture_detail`
/// `2` is "2 levels down"); any other name or value as it is.
fn setting_value_text(name: &str, value: &str) -> String {
    let Some(s) = larp_game::settings::SETTINGS.iter().find(|s| s.key == name) else { return value.to_owned() };
    if s.choices.iter().any(|c| c.text.eq_ignore_ascii_case(value)) {
        return value.to_owned();
    }
    match value.parse::<f64>() {
        Ok(n) => s.choices.iter().find(|c| (c.value - n).abs() < 1e-4).map_or_else(|| value.to_owned(), |c| c.text.to_ascii_lowercase()),
        Err(_) => value.to_owned(),
    }
}

/// The recommendations for one console: the rule table's, and the Play page's recommendation
/// (console, Light mode, frame generation, upscaler mode) for the rows that have no rule.
fn recs_for(scan: &Scan, series_s: bool) -> Vec<Rec> {
    let mut out: Vec<Rec> =
        autoset::recommendations(scan, series_s).into_iter().map(|(name, value, why)| Rec { value: setting_value_text(&name, &value), name, why }).collect();
    let r = recommend_for(scan, series_s);
    let mut add = |name: &str, value: &str| {
        if !out.iter().any(|x| x.name == name) {
            out.push(Rec { name: name.to_owned(), value: value.to_owned(), why: r.reason.clone() });
        }
    };
    add("options.console", if r.choices.series_s { "s" } else { "x" });
    add("light_mode", if r.choices.light { "on" } else { "off" });
    add("frame_generation", r.choices.frame_gen.setting());
    add("upscaler_mode", r.choices.quality.setting());
    out
}


// ---------------------------------------------------------------------------------------------
// The pages and the window
// ---------------------------------------------------------------------------------------------

/// The pages, in the order of the tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Play,
    Controls,
    Mods,
    Saves,
    Builds,
    Settings,
    Help,
}

impl Page {
    pub const ALL: [Page; 7] = [Page::Play, Page::Controls, Page::Mods, Page::Saves, Page::Builds, Page::Settings, Page::Help];

    pub fn label(self) -> &'static str {
        match self {
            Page::Play => "Play",
            Page::Controls => "Controls",
            Page::Mods => "Mods",
            Page::Saves => "Saves",
            Page::Builds => "Builds",
            Page::Settings => "Settings",
            Page::Help => "Help",
        }
    }

    /// The name a preview file carries.
    pub fn slug(self) -> &'static str {
        match self {
            Page::Play => "play",
            Page::Controls => "controls",
            Page::Mods => "mods",
            Page::Saves => "saves",
            Page::Builds => "builds",
            Page::Settings => "settings",
            Page::Help => "help",
        }
    }
}

/// A folder the sidebar opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Folder {
    Saves,
    Logs,
    Game,
    Package,
    Library,
}

/// Whether a window is wanted: `LARP_LAUNCHER_WINDOW=0` (or off, no, false) keeps the dialogs.
pub fn enabled() -> bool {
    !std::env::var("LARP_LAUNCHER_WINDOW").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "no" | "false"))
}

/// The questionnaire after a run: the dialog of `ui::survey_dialog`; `None` when skipped, and when the
/// dialog fails (a panic in it is a skip: the run is over, nothing waits on the answers).
pub fn ask_survey(_scan: &Scan, root: &Path, data: &Path, _logs: &Path, game_dir: &Path, crashed: bool) -> Option<crate::history::Survey> {
    let pkg = crate::ui_logic::Package::with(root, Some(game_dir), data);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::ui::survey_dialog::ask(None, &pkg, crashed))).ok().flatten()
}

/// The answers in one line for the log.
pub fn survey_line(a: &crate::history::Survey) -> String {
    format!("rating {}, problems {}, froze {}", a.rating.map_or("-".to_owned(), |r| r.to_string()), if a.problems.is_empty() { "none".to_owned() } else { a.problems.join("|") }, a.froze.map_or("-", |b| if b { "yes" } else { "no" }))
}

/// The `game_dir` options.ini names.
fn builds_game_dir(ini: &Path) -> Option<PathBuf> {
    crate::builds::ini_get(ini, "game_dir").filter(|s| !s.is_empty()).map(PathBuf::from).filter(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcscan::{Display, Gpu};

    fn pc(name: &str, mb: u64) -> Scan {
        Scan {
            card: Some(Gpu { name: name.into(), vendor: NVIDIA, own_mb: mb, ..Gpu::default() }),
            ram_mb: 32 * 1024,
            display: Some(Display { width: 2560, height: 1440, hz: 170, ..Display::default() }),
            ..Scan::default()
        }
    }

    fn choices() -> Choices {
        Choices { series_s: true, light: true, frame_gen: FrameGen::X2, quality: Quality::Balanced, remember: true }
    }

    #[test]
    fn remembered_choices_go_to_options_and_settings() {
        let plan = choices().plan();
        assert_eq!(plan.options, vec![("console", "s".to_owned()), ("light", "on".to_owned())]);
        assert_eq!(plan.settings, vec![("frame_generation", "2x".to_owned()), ("upscaler_mode", "balanced".to_owned())]);
        assert!(plan.env.is_empty() && plan.this_start.is_empty());
        let x = Choices { series_s: false, light: false, frame_gen: FrameGen::Off, quality: Quality::Console, remember: true }.plan();
        assert_eq!(x.options, vec![("console", "x".to_owned()), ("light", "off".to_owned())]);
        assert_eq!(x.settings[0].1, "off");
        assert_eq!(x.settings[1].1, "console");
    }

    #[test]
    fn unremembered_choices_hold_for_this_start_only() {
        let plan = Choices { remember: false, ..choices() }.plan();
        // The console is asked again; nothing else is written.
        assert_eq!(plan.options, vec![("console", "ask".to_owned())]);
        assert!(plan.settings.is_empty());
        assert_eq!(plan.this_start, vec![("light", "on".to_owned())]);
        assert_eq!(plan.env, vec![("LARP_FRAME_GENERATION", "2x".to_owned()), ("LARP_UPSCALER_SCALE", "0.58".to_owned())]);
    }

    #[test]
    fn every_value_is_one_the_settings_table_has() {
        let find = |key: &str| larp_game::settings::SETTINGS.iter().find(|s| s.key == key).unwrap();
        for f in FrameGen::ALL {
            assert!(find("frame_generation").choices.iter().any(|c| c.text == f.setting()), "{f:?}");
        }
        for q in Quality::ALL {
            let s = find("upscaler_mode");
            let c = s.choices.iter().find(|c| c.text == q.setting()).unwrap_or_else(|| panic!("{q:?}"));
            // The environment's number is the choice's own (to its printed digits).
            let env = q.env().parse::<f64>().unwrap_or(0.0);
            assert!((env - c.value).abs() < 0.002, "{q:?}: {env} against {}", c.value);
        }
        assert_eq!(find("frame_generation").env, Some("LARP_FRAME_GENERATION"));
        assert_eq!(find("upscaler_mode").env, Some("LARP_UPSCALER_SCALE"));
        assert_eq!(find("light_mode").env, Some("LARP_LIGHT"));
    }

    #[test]
    fn ini_lines_are_replaced_or_added_in_the_picture_section() {
        let text = "; c\r\n[picture]\r\n; Frame generation.\r\nframe_generation = default\r\nreflex = on\r\n[untested]\r\nx = 1\r\n";
        let a = set_ini_value(text, "frame_generation", "3x");
        assert!(a.contains("\r\nframe_generation = 3x\r\n") && !a.contains("default"), "{a}");
        assert!(a.contains("reflex = on") && a.contains("; Frame generation."));
        let b = set_ini_value(text, "upscaler_mode", "quality");
        assert!(b.contains("[picture]\r\nupscaler_mode = quality\r\n"), "{b}");
        let c = set_ini_value("; only a comment\n", "upscaler_mode", "native");
        assert_eq!(c, "; only a comment\n[picture]\nupscaler_mode = native\n");
        // A comment that mentions the key is not the key's line.
        let d = set_ini_value("[picture]\n; frame_generation = 2x\n", "frame_generation", "off");
        assert_eq!(d, "[picture]\nframe_generation = off\n; frame_generation = 2x\n");
    }

    #[test]
    fn settings_are_written_to_a_file_the_game_reads_back() {
        let dir = std::env::temp_dir().join(format!("mangrove-launcher-test-{}", std::process::id()));
        let path = dir.join("settings.ini");
        write_settings(&path, &choices().plan().settings).unwrap();
        let text = read_settings(&path).unwrap();
        let saved = Saved::read("s", "on", Some(&text));
        assert_eq!(saved, Saved { series_s: Some(true), light: Some(true), frame_gen: Some(FrameGen::X2), quality: Some(Quality::Balanced) });
        // A UTF-16 file (as an editor may save it) is kept readable.
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("[picture]\r\nframe_generation = 3x\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        std::fs::write(&path, utf16).unwrap();
        write_settings(&path, &[("upscaler_mode", "native".to_owned())]).unwrap();
        let saved = Saved::read("ask", "", read_settings(&path).as_deref());
        assert_eq!((saved.frame_gen, saved.quality, saved.series_s), (Some(FrameGen::X3), Some(Quality::Native), None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_ultra_performance_choice_is_kept_not_overridden() {
        let saved = Saved::read("ask", "", Some("[picture]\nupscaler = off\nupscaler_mode = ultra performance\n"));
        assert_eq!(saved.quality, Some(Quality::UltraPerformance));
        let rec = recommend(&pc("NVIDIA GeForce RTX 5050 Laptop GPU", 7910)).choices;
        let plan = Choices::initial(&rec, &saved).plan();
        assert!(plan.env.contains(&("LARP_UPSCALER_SCALE", "0.333".to_owned())), "{:?}", plan.env);
    }

    #[test]
    fn first_state_is_what_is_saved_else_the_recommendation() {
        let rec = recommend(&pc("NVIDIA GeForce RTX 5050 Laptop GPU", 7910)).choices;
        assert!(rec.series_s && rec.frame_gen == FrameGen::Off);
        let fresh = Choices::initial(&rec, &Saved::default());
        assert_eq!((fresh.series_s, fresh.frame_gen, fresh.remember), (true, FrameGen::Off, false));
        let saved = Saved { series_s: Some(false), frame_gen: Some(FrameGen::X3), ..Saved::default() };
        let c = Choices::initial(&rec, &saved);
        assert_eq!((c.series_s, c.frame_gen, c.quality, c.remember), (false, FrameGen::X3, Quality::Console, true));
    }

    #[test]
    fn recommendation_follows_the_rule_table() {
        // A small card: Series S (the rule table's), no frame generation, the reason says why.
        let small = recommend(&pc("NVIDIA GeForce RTX 3070 Laptop GPU", 8192));
        assert!(small.choices.series_s && small.choices.frame_gen == FrameGen::Off, "{small:?}");
        assert!(small.reason.contains("8.0 GB"), "{}", small.reason);
        // A big card on a fast screen: Series X with 2x.
        let big = recommend(&pc("NVIDIA GeForce RTX 5080", 16303));
        assert!(!big.choices.series_s && big.choices.frame_gen == FrameGen::X2 && !big.choices.light, "{big:?}");
        // 12 GB, no RTX 40: no frame generation.
        assert_eq!(recommend(&pc("NVIDIA GeForce GTX 1080 Ti", 11264)).choices.frame_gen, FrameGen::Off);
        // Nothing read: Series X, nothing invented.
        let none = recommend(&Scan::default());
        assert!(!none.choices.series_s && !none.choices.light && none.choices.frame_gen == FrameGen::Off);
    }

    /// 8 GB laptops get Light mode; a Series X on 12 GB or less gets no frame generation, and two
    /// thirds of each side where the screen is 1440 lines or fewer.
    #[test]
    fn light_frame_generation_and_render_size_by_pc() {
        let laptop = recommend(&pc("NVIDIA GeForce RTX 5050 Laptop GPU", 7910)).choices;
        assert!(laptop.light && laptop.series_s && laptop.quality == Quality::Console);
        assert!(!recommend(&pc("NVIDIA GeForce RTX 4060", 8188)).choices.light);
        let ti = pc("NVIDIA GeForce RTX 4070 Ti", 12_282);
        let x = recommend_for(&ti, false).choices;
        assert_eq!((x.frame_gen, x.quality, x.light), (FrameGen::Off, Quality::Quality, false));
        let s = recommend_for(&ti, true).choices;
        assert_eq!((s.frame_gen, s.quality), (FrameGen::X2, Quality::Console));
        let big = recommend(&pc("NVIDIA GeForce RTX 5080", 16_303)).choices;
        assert_eq!((big.frame_gen, big.quality), (FrameGen::X2, Quality::Console));
    }

    #[test]
    fn cpu_names_are_shortened() {
        assert_eq!(short_cpu("AMD Ryzen 7 9800X3D 8-Core Processor"), "AMD Ryzen 7 9800X3D");
        assert_eq!(short_cpu("Intel(R) Core(TM) i7-12700K CPU @ 3.60GHz"), "Intel Core i7-12700K");
    }

    #[test]
    fn status_rows_say_what_the_player_needs() {
        assert_eq!(row_for_cache(0).tone, Tone::Warn);
        assert!(row_for_cache(0).text.contains("5-20 min"));
        assert_eq!(row_for_cache(3 << 30).tone, Tone::Ok);
        assert_eq!(nv_row(false, None).tone, Tone::Neutral);
        assert_eq!(nv_row(true, None).tone, Tone::Warn);
        assert_eq!(nv_row(true, Some("mangrove-game.exe: the shader heap setting is set, the shader disk cache's size is as large")).tone, Tone::Ok);
        assert_eq!(nv_row(true, Some("x: the shader heap setting or the shader disk cache's size is not set")).tone, Tone::Warn);
    }
}
