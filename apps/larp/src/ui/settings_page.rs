// Ported from Ignition's MainForm.Graphics.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The Settings overlay (`BuildSettingsCard` of `MainForm.cs`, `MainForm.Graphics.cs`,
//! `MainForm.Features.cs`, `MainForm.Hardware.cs` and the UI parts of `LarpSettings.cs`): one long card
//! of groups (Game, Graphics, Quality, PC and launcher, Launcher, About), each a column of small
//! sections with a row per option, its line on what it does and, where the rules have a value for this
//! PC, "Recommended for this PC" with a Use button. The values are read and written by
//! `ui_logic::larp_settings` (settings.ini, options.ini); Ignition's own (language, design, colors,
//! Play page layout) go to launcher.ini. Based on Ignition by zro (MIT).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::pcscan::Scan;
use crate::play::launcher::items::Rec;
use crate::ui_logic::{Package, hardware, larp_settings};

use super::controls::Canvas;
use super::design;
use super::doc::{Btn, Card, Doc, Event, Kind, Row, Tone, Widget};
use super::gdi::Tf;
use super::gdip::{Pen, Rect, RectF};
use super::lang;
use super::page::{Cursor, PageEvent, PageView};
use super::package;
use super::theme::{rounded_exact, th};

pub struct SettingsPage {
    doc: Doc,
    pub pkg: Package,
    built: bool,
    recs_ready: bool,
    recs: Vec<Rec>,
    scan: Option<Scan>,
    /// An option row's id (`item:<id>`) with the options' values it offers, in order.
    choices: HashMap<String, Vec<String>>,
    opts: HashMap<String, larp_settings::LarpOption>,
    status: Option<(String, Tone, Instant)>,
    /// The body's place in the window (from the last paint): the inputs come in window pixels.
    at: Rect,
    folded: HashSet<String>,
    restart_needed: bool,
    pending_scroll: Option<String>,
    /// The reset button was pressed once: the next press resets (`resetgfx`).
    confirm_reset: bool,
    k: f32,
}

fn launcher_ini() -> std::path::PathBuf {
    package::launcher_ini()
}

fn write_launcher(pairs: &[(&str, String)]) -> Result<(), String> {
    package::write_ini(&launcher_ini(), pairs).map_err(|e| format!("launcher.ini: {e}"))
}

const SHORT: usize = 14;

/// The rows of the Settings page, by section, in order: what a player sets, each safe to change.
/// The title's quality levels one by one and the layer's expert switches stay out (set wrong, they
/// broke the picture or the game); F10 in the game edits every one, and RESET GRAPHICS TO
/// DEFAULTS puts them all back.
pub(crate) const SIMPLE: &[(&str, &[&str])] = &[
    ("Display", &["s:frame_rate", "s:reflex", "s:frame_warp"]),
    ("Upscaling and frame generation", &["s:upscaler", "s:upscaler_mode", "s:frame_generation"]),
    ("Look", &["w:LARP_LOW_LOOK", "s:motion_blur", "s:depth_of_field", "s:heat_haze", "s:gamma", "s:first_person_fov"]),
    ("Start", &["o:console", "o:survey", "s:test_fixes"]),
];

impl SettingsPage {
    pub fn new() -> SettingsPage {
        SettingsPage::with_package(Package::new(&package::root()))
    }

    pub fn with_package(pkg: Package) -> SettingsPage {
        SettingsPage {
            doc: Doc::new(),
            pkg,
            built: false,
            recs_ready: false,
            recs: Vec::new(),
            scan: None,
            choices: HashMap::new(),
            opts: HashMap::new(),
            status: None,
            at: Rect::default(),
            folded: package::read_ini(&launcher_ini()).get("settings_collapsed").map(|v| v.split('|').filter(|x| !x.is_empty()).map(str::to_owned).collect()).unwrap_or_default(),
            restart_needed: false,
            pending_scroll: None,
            confirm_reset: false,
            k: 1.0,
        }
    }

    /// Scrolls to a group by its title (the screenshot's way to the Launcher group).
    /// To a group by its title (`Launcher`), or to a row by an id with a `:` in it (`sec:MANGROVE BUILD`).
    pub fn scroll_to(&mut self, group: &str) {
        self.pending_scroll = Some(if group.contains(':') { group.to_owned() } else { format!("group:{group}") });
    }

    fn series_s(&self) -> bool {
        larp_settings::read(&self.pkg, "o:console").is_some_and(|v| v == "s")
    }

    fn ensure_recs(&mut self) {
        if self.recs_ready {
            return;
        }
        self.recs_ready = true;
        let scan = crate::pcscan::scan();
        self.recs = larp_settings::detect(&scan, self.series_s());
        self.scan = Some(scan);
    }

    fn say(&mut self, text: &str, tone: Tone) {
        self.status = Some((text.to_owned(), tone, Instant::now()));
    }

    // ---------------------------------------------------------------------------------------------
    // Building the rows
    // ---------------------------------------------------------------------------------------------

    fn ensure_built(&mut self) {
        if !self.built {
            self.ensure_recs();
            self.rebuild();
        }
    }

    /// Makes the rows again from the files (after a change: the recommendations and values follow).
    pub fn rebuild(&mut self) {
        self.built = true;
        let scroll = self.doc.scroll;
        self.doc.clear();
        self.choices.clear();
        self.opts.clear();
        let t = th();
        let _ = t;
        let doc_first = |d: &mut Doc, id: &str, text: &str, first: bool| {
            d.add(Row::new(&format!("group:{id}"), Kind::Group { text: lang::t(text), first }));
        };

        // ---- Game
        doc_first(&mut self.doc, "Game", "Game", true);
        self.build_rows();
        self.section("GAME FOLDER");
        let dir = self.pkg.game_dir.as_ref().map(|d| d.display().to_string()).unwrap_or_default();
        self.doc.add(Row::new("gamedir", Kind::Field { value: dir.clone(), browse: Some(lang::t("BROWSE…")) }));
        let ok = self.pkg.game_folder_ok();
        let (msg, tone) = if ok {
            (lang::t("The game is in this folder."), Tone::Good)
        } else if dir.trim().is_empty() {
            (lang::t("No folder is set. Browse to the folder with the game in it."), Tone::Bad)
        } else {
            (lang::f("{0} isn't in this folder.", &[&crate::ui_logic::GAME_EXE_NAME]), Tone::Bad)
        };
        self.doc.add(Row::new("gamedir-status", Kind::Note { text: msg, tone, small: false }));
        self.section("CONTROLS");
        self.doc.add(Row::new("controls", Kind::Buttons(vec![Btn { text: lang::t("EDIT CONTROLS"), id: "controls".into(), primary: false }])));
        self.note(&lang::t("Keyboard and mouse keys, mouse sensitivity and controller options (button prompts). The game reads them when it starts."));

        // ---- the few options a player sets here (SIMPLE); F10 in the game has every one
        let all = larp_settings::options();
        let named: HashMap<&str, &str> = larp_settings::NAMED.iter().map(|n| (n.id, n.description)).collect();
        doc_first(&mut self.doc, "Graphics", "Graphics", false);
        self.pc_sections();
        self.note(&lang::t("Saved at once; the game takes each as its line says. Every other option is in the game's F10 menu."));
        let menyoo_on = self.pkg.run_dir().as_deref().is_some_and(crate::ui_logic::menyoo::installed)
            && crate::ui_logic::menyoo::enabled(&self.pkg);
        for (section, ids) in SIMPLE {
            let mut mine: Vec<&larp_settings::LarpOption> = ids.iter().filter_map(|id| all.iter().find(|o| o.id == *id)).collect();
            if *section == "Display" && menyoo_on {
                if let Some(o) = all.iter().find(|o| o.id == "s:perf_overlay_key") {
                    mine.push(o);
                }
            }
            if mine.is_empty() {
                continue;
            }
            self.section(&lang::t(section).to_uppercase());
            for o in mine {
                self.option_rows(o, named.get(o.id.as_str()).copied());
            }
        }

        // ---- Launcher
        doc_first(&mut self.doc, "Launcher", "Launcher", false);
        self.launcher_rows();

        // ---- About
        doc_first(&mut self.doc, "About", "About", false);
        self.section("BUILD");
        self.note(&crate::summary::build_stamp());
        self.note(&lang::t("Mangrove's window is a Rust port of Ignition by zro (MIT, (c) 2026 zro). Its logic runs on Mangrove's own files: options.ini, settings.ini and bindings.ini."));
        self.note(&lang::t("Window design ported from Launcher do Rafa by RParagon (MIT)."));
        self.section("MOD CREDITS");
        self.note(&lang::t("Menyoo DX12 is a mod menu by joeplenty: the Mods page downloads its closed-source core from its GitHub release on this PC, for personal use. Mangrove's Story characters plugin is built with its plugin SDK (MIT). The character swap engine and its roster are the Protagonist Swap mod by Sweet-Victory (GPL-3.0-or-later), built in from its source."));
        self.section("FONT");
        self.note(&format!("{}. {}", th().d.style.font.map_or("Helvetica Now if installed, else Arial", |f| f), lang::t("The design picks its own fonts.")));

        self.doc.link_sections();
        for r in self.doc.rows.iter_mut() {
            if let Kind::Section { text } = &r.kind {
                r.collapsed = self.folded.contains(text);
            }
        }
        self.doc.relayout();
        self.doc.scroll = scroll;
    }

    fn section(&mut self, text: &str) {
        let shown = lang::t(text);
        self.doc.add(Row::new(&format!("sec:{text}"), Kind::Section { text: shown }));
    }

    fn note(&mut self, text: &str) {
        self.doc.add(Row::new("", Kind::Note { text: text.to_owned(), tone: Tone::Normal, small: false }));
    }

    fn hint(&mut self, text: &str) {
        self.doc.add(Row::new("", Kind::Note { text: text.to_owned(), tone: Tone::Normal, small: true }));
    }

    /// The graphics card, what the layer can use on it, and the PC's recommendation in one go.
    fn pc_sections(&mut self) {
        self.section("THIS PC");
        let scan = self.scan.clone();
        if let Some(scan) = &scan {
            let hw = crate::play::launcher::Hardware::from_scan(scan);
            self.doc.add(Row::new("", Kind::Values(vec![(lang::t("GRAPHICS CARD"), format!("{} ({})", hw.card, hw.vram), Tone::Normal), (lang::t("PROCESSOR"), hw.cpu, Tone::Normal), (lang::t("MEMORY"), hw.ram, Tone::Normal), (lang::t("SCREEN"), hw.screen, Tone::Normal)])));
            let cards = hardware::cards(scan);
            let card = hardware::main_card(&cards);
            let feats = hardware::larp_features(card, &self.pkg.bin_dir());
            let text = feats.iter().map(|f| format!("{}: {}", lang::t(f.name), lang::t(&f.answer))).collect::<Vec<_>>().join("\n");
            self.section("WHAT MANGROVE CAN USE HERE");
            self.note(&(text + &card.map_or(String::new(), |c| format!("\n{}", lang::f("Judged for {0}.", &[&c.shown()])))));
        }
        let n = self.recs.len();
        self.doc.add(Row::new(
            "userecs",
            Kind::Buttons(vec![
                Btn { text: lang::t("USE RECOMMENDED FOR THIS PC"), id: "userecs".into(), primary: false },
                Btn { text: lang::t("RESET GRAPHICS TO DEFAULTS"), id: "resetgfx".into(), primary: false },
            ]),
        ));
        self.note(&if n == 0 { lang::t("The rules have no setting to suggest for this PC.") } else { lang::f("Mangrove looks at this PC (card, video memory, screen) and has {0} settings to suggest, each with its reason under the row. They replace only the settings you press Use on, or all of them here.", &[&n]) });
    }

    fn short_values(o: &larp_settings::LarpOption) -> bool {
        o.choices.len() <= 5 && o.choices.iter().all(|(_, t)| t.chars().count() <= SHORT)
    }

    fn cards_for(&self, o: &larp_settings::LarpOption) -> Vec<Card> {
        let (feats, ok) = match &self.scan {
            Some(s) => {
                let cards = hardware::cards(s);
                (hardware::larp_features(hardware::main_card(&cards), &self.pkg.bin_dir()), true)
            }
            None => (Vec::new(), false),
        };
        o.choices
            .iter()
            .map(|(v, text)| {
                let (maker, about) = match (o.key.as_str(), v.as_str()) {
                    ("upscaler", "default") => ("Mangrove's pick", "DLSS if the card supports it, and FSR otherwise."),
                    ("upscaler", "off") => ("The game's own", "The game's own upscaler, from two thirds of the screen's size."),
                    ("upscaler", "dlss") => ("NVIDIA", "AI upscaling, the sharpest picture. NVIDIA RTX cards."),
                    ("upscaler", "dlss rr") => ("NVIDIA", "DLSS that also denoises the traced reflections and light. RTX cards."),
                    ("upscaler", "fsr") => ("AMD", "FSR 4 on the AMD cards that have it, else FSR 3.1. Runs on any card."),
                    ("frame_generator", "default") => ("Mangrove's pick", "DLSS if the card supports it, and FSR otherwise."),
                    ("frame_generator", "dlss") => ("NVIDIA", "Up to 4x on RTX 50 cards, 2x on RTX 40."),
                    ("frame_generator", "fsr") => ("AMD", "2x, on any card."),
                    _ => ("", ""),
                };
                let can = if ok { hardware::larp_can(&feats, &o.key, v) } else { None };
                // informative only: every choice can be picked (files that are not downloaded yet are
                // offered at the next start and on Best settings for this PC)
                let missing_files = can == Some(false) && hardware::larp_why(&feats, &o.key, v).is_some_and(|w| w.contains("downloaded"));
                Card {
                    title: if v == "default" { lang::t("Default") } else { lang::t(&card_title(text)) },
                    maker: lang::t(maker),
                    about: lang::t(about),
                    status: can.map(|y| {
                        lang::t(if y {
                            "Ready on this PC"
                        } else if missing_files {
                            "Its files download at the next start"
                        } else {
                            "This card may not run it; you can still pick it"
                        })
                    }),
                    good: can.unwrap_or(true) || missing_files,
                }
            })
            .collect()
    }

    /// One option: its row, the line on what it does, and the PC's recommendation under it.
    fn option_rows(&mut self, o: &larp_settings::LarpOption, named_desc: Option<&str>) {
        let cur = larp_settings::read(&self.pkg, &o.id).unwrap_or_default();
        let mut values: Vec<String> = o.choices.iter().map(|(v, _)| v.clone()).collect();
        let mut texts: Vec<String> = o.choices.iter().map(|(_, t)| lang::t(&cap(t))).collect();
        let mut idx = values.iter().position(|v| v.eq_ignore_ascii_case(&cur));
        if idx.is_none() && o.id != "o:build_library" {
            values.push(cur.clone());
            texts.push(cur.clone());
            idx = Some(values.len() - 1);
        }
        let idx = idx.unwrap_or(0);
        let id = format!("item:{}", o.id);
        let label = lang::t(&o.label);
        if o.id == "o:build_library" {
            self.doc.add(Row::new("", Kind::Note { text: lang::sentence(&label), tone: Tone::Normal, small: false }));
            self.doc.add(Row::new(&id, Kind::Field { value: cur.clone(), browse: Some(lang::t("BROWSE…")) }));
        } else if o.id == "s:frame_rate" {
            let labels = o.choices.iter().map(|(v, t)| if v == "default" { lang::t("Default") } else { format!("{t} fps") }).chain((idx >= o.choices.len()).then(|| cur.clone())).collect();
            self.doc.add(Row::new(&id, Kind::Option { label, w: Widget::Slider(labels) }).index(idx));
        } else if (o.key == "upscaler" || o.key == "frame_generator") && o.choices.len() <= 6 && matches!(o.id.as_str(), "s:upscaler" | "s:frame_generator") {
            let cards = self.cards_for(o);
            self.doc.add(Row::new(&id, Kind::Option { label, w: Widget::Cards(cards) }).index(idx));
        } else if Self::short_values(o) {
            self.doc.add(Row::new(&id, Kind::Option { label, w: Widget::Segments(texts) }).index(idx));
        } else {
            self.doc.add(Row::new(&id, Kind::Option { label, w: Widget::Picker(texts) }).index(idx));
        }
        self.choices.insert(id, values);
        self.opts.insert(o.id.clone(), o.clone());
        let about = named_desc.map_or_else(|| o.about.clone(), str::to_owned);
        if !about.is_empty() {
            self.hint(&lang::t(&about));
        }
        if let Some(r) = larp_settings::recommendation(&self.recs, &o.id) {
            if !r.value.eq_ignore_ascii_case(&cur) {
                let shown = larp_settings::describe(&o.id, &r.value);
                let text = lang::f("Recommended for this PC: {0}. {1}", &[&shown, &r.why]);
                self.doc.add(Row::new(&format!("rec:{}", o.id), Kind::Advice { text, button: lang::t("USE") }));
            }
        }
    }

    fn launcher_rows(&mut self) {
        let ini = package::read_ini(&launcher_ini());
        let langs: Vec<String> = lang::LANGUAGES.iter().map(|(_, n)| (*n).to_owned()).collect();
        let li = lang::LANGUAGES.iter().position(|(c, _)| *c == lang::code()).unwrap_or(0);
        self.doc.add(Row::new("lang", Kind::Option { label: lang::sentence(&lang::t("LANGUAGE")), w: Widget::Picker(langs) }).index(li));
        self.note(&lang::t("Mangrove starts again in the new language. The translations are new, so tell us if something reads wrong."));
        let d = th().d;
        let styles: Vec<String> = design::STYLES.iter().map(|s| lang::t(s.name)).collect();
        let si = design::STYLES.iter().position(|s| s.code == d.style.code).unwrap_or(0);
        self.doc.add(Row::new("design", Kind::Option { label: lang::sentence(&lang::t("DESIGN")), w: Widget::Segments(styles) }).index(si));
        self.note(&lang::t("How the window is laid out, with its own fonts and corners. Rafa is Launcher do Rafa's window: a sidebar, the game's card with PLAY and three cards under it. Classic has the sidebar, the picture and labels in capitals. Showcase has a top bar and a play card. Dashboard frames the picture beside a status column. Library has an icon rail, a banner and posters."));
        let colors: Vec<String> = design::PALETTES.iter().map(|p| lang::t(p.name)).collect();
        let ci = design::PALETTES.iter().position(|p| p.code == d.p.code).unwrap_or(0);
        self.doc.add(Row::new("colors", Kind::Option { label: lang::sentence(&lang::t("COLORS")), w: Widget::Picker(colors) }).index(ci));
        self.note(&lang::t("Any colors work with any design. Mangrove starts again with them."));
        self.section("PLAY PAGE LAYOUT");
        let layouts = ["classic", "minimal", "centered"];
        let li = ini.get("layout").and_then(|l| layouts.iter().position(|x| x.eq_ignore_ascii_case(l))).unwrap_or(0);
        let r = Row::new("layout", Kind::Wide(Widget::Pills(layouts.iter().map(|l| lang::t(&l.to_uppercase())).collect()))).index(li);
        let mut r = r;
        r.enabled = !d.shelled();
        self.doc.add(r);
        self.note(&if d.shelled() { lang::f("{0} lays out the window its own way. These layouts are for the Classic design.", &[&lang::t(d.style.name)]) } else { lang::t("Classic puts Play on the left with shortcut tiles beside it. Minimal shows only the left column. Centered puts everything in the middle, over the picture.") });
        self.section("VERSION");
        let on = ini.get("show_version").is_some_and(|v| v == "1");
        self.doc.add(Row::new("showver", Kind::Check { text: lang::t("Show Mangrove's version under the logo"), on }));
        let mut restart = Row::new("restart", Kind::Buttons(vec![Btn { text: lang::t("RESTART MANGROVE"), id: "restart".into(), primary: true }]));
        restart.visible = self.restart_needed;
        self.doc.add(restart);
        // Ignition's UPDATES (CHECK NOW), onto Skyfrye/mangrove's builds
        self.section("UPDATES");
        self.doc.add(Row::new("checknow", Kind::Buttons(vec![Btn { text: lang::t("CHECK NOW"), id: "checknow".into(), primary: false }])));
        self.note(&lang::t("Mangrove looks at the release page of Skyfrye/mangrove on GitHub only when you click. It asks you before it downloads anything, and replaces nothing by itself."));
    }

    /// Where Ignition has its TRANSLATION LAYER section (Settings > Game, first; its Custom pill opens the fork
    /// chooser): the build PLAY starts, and the chooser of the builds on this PC and Skyfrye/mangrove's releases.
    fn build_rows(&mut self) {
        self.section("MANGROVE BUILD");
        self.doc.add(Row::new("builds", Kind::Buttons(vec![Btn { text: lang::t("CHOOSE BUILD"), id: "builds".into(), primary: false }])));
        let chosen = crate::builds::chosen(&self.pkg.options_ini());
        self.note(&match chosen {
            Some(exe) => lang::f("PLAY starts the build you chose: {0}", &[&exe.display().to_string()]),
            None => lang::f("PLAY starts this build ({0}). The builds on this PC and Skyfrye/mangrove's releases are in the chooser.", &[&crate::summary::build_stamp()]),
        });
    }

    // ---------------------------------------------------------------------------------------------
    // What a change does
    // ---------------------------------------------------------------------------------------------

    fn saved(&mut self) {
        self.say(&lang::t("Saved. The game uses it the next time it starts."), Tone::Good);
    }

    /// Applies one event of the document to the files; the sentence says what happened.
    pub fn apply(&mut self, ev: &Event) -> Result<(), String> {
        let id = ev.id.as_str();
        // the reset asks for a second press: any other event first takes that back
        let confirmed = std::mem::take(&mut self.confirm_reset);
        if ev.text == "fold" {
            let Some(Kind::Section { text }) = self.doc.row(id).map(|r| r.kind.clone()) else { return Ok(()) };
            if ev.index == 1 {
                self.folded.insert(text);
            } else {
                self.folded.remove(&text);
            }
            let mut v: Vec<&String> = self.folded.iter().collect();
            v.sort();
            return write_launcher(&[("settings_collapsed", v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("|"))]);
        }
        if let Some(rest) = id.strip_prefix("item:") {
            let opt = self.opts.get(rest).cloned();
            if let Some(opt) = opt {
                let Some(values) = self.choices.get(id) else { return Ok(()) };
                let Some(v) = values.get(ev.index).cloned() else { return Ok(()) };
                larp_settings::write(&self.pkg, &opt.id, &v)?;
                self.saved();
                self.rebuild();
            }
            return Ok(());
        }
        if let Some(rest) = id.strip_prefix("rec:") {
            let rec = larp_settings::recommendation(&self.recs, rest).ok_or("no recommendation")?;
            larp_settings::write(&self.pkg, rest, &rec.value)?;
            self.saved();
            self.rebuild();
            return Ok(());
        }
        match id {
            "userecs" => {
                let mut n = 0;
                let ids: Vec<String> = self.opts.keys().cloned().collect();
                for oid in ids {
                    if let Some(r) = larp_settings::recommendation(&self.recs, &oid) {
                        if larp_settings::write(&self.pkg, &oid, &r.value).is_ok() {
                            n += 1;
                        }
                    }
                }
                self.say(&lang::f("Picked {0} settings for this PC.", &[&n]), Tone::Good);
                self.rebuild();
            }
            "resetgfx" if !confirmed => {
                self.confirm_reset = true;
                self.say(&lang::t("Press RESET GRAPHICS TO DEFAULTS again: every Graphics and Quality option goes back to its default (the console's own values). The console, folders, controls and mods stay."), Tone::Normal);
            }
            "resetgfx" => {
                let n = larp_settings::reset_graphics(&self.pkg)?;
                if n == 0 {
                    self.say(&lang::t("Every Graphics and Quality option was already at its default."), Tone::Good);
                } else {
                    self.say(&lang::f("{0} options set back to default. The game uses them the next time it starts.", &[&n]), Tone::Good);
                }
                self.rebuild();
            }
            "controls" => super::mods_kit::open(Box::new(super::controls_window::ControlsWindow::with_package(self.pkg.clone()))),
            "restart" => super::mods_kit::signal("restart"),
            // windows of their own: the launcher window opens them once this click is through
            "checknow" => super::mods_kit::signal("checknow"),
            "builds" => super::mods_kit::signal("builds"),
            "gamedir" | "item:o:build_library" => {}
            "gamedir#browse" => {
                if let Some(d) = browse_folder(&lang::t("Choose the folder with the game in it")) {
                    return self.set_game_dir(&d);
                }
            }
            "item:o:build_library#browse" => {
                if let Some(d) = browse_folder(&lang::t("Choose where builds are kept")) {
                    larp_settings::write(&self.pkg, "o:build_library", &d)?;
                    self.saved();
                    self.rebuild();
                }
            }
            "lang" => {
                let code = lang::LANGUAGES.get(ev.index).map_or("en", |l| l.0);
                if code != lang::code() {
                    write_launcher(&[("language", code.to_owned())])?;
                    self.need_restart();
                }
            }
            "design" => {
                let code = design::STYLES.get(ev.index).map_or("classic", |s| s.code);
                self.set_look(code, th().d.p.code)?;
            }
            "colors" => {
                let code = design::PALETTES.get(ev.index).map_or("mangrove", |p| p.code);
                self.set_look(th().d.style.code, code)?;
            }
            "layout" => {
                let l = ["classic", "minimal", "centered"].get(ev.index).copied().unwrap_or("classic");
                write_launcher(&[("layout", l.to_owned())])?;
                self.need_restart();
            }
            "showver" => {
                write_launcher(&[("show_version", if ev.index == 1 { "1" } else { "0" }.to_owned())])?;
                self.say(&lang::t("Saved."), Tone::Good);
            }
            _ => {}
        }
        Ok(())
    }

    pub fn set_game_dir(&mut self, dir: &str) -> Result<(), String> {
        let mut ini = crate::play::launcher::ini::Ini::load(&self.pkg.options_ini());
        ini.set(None, "game_dir", dir.trim());
        ini.save()?;
        self.pkg.game_dir = self.pkg.read_game_dir();
        self.say(&lang::t("Saved."), Tone::Good);
        self.rebuild();
        Ok(())
    }

    fn set_look(&mut self, d: &str, c: &str) -> Result<(), String> {
        if d == th().d.style.code && c == th().d.p.code {
            return Ok(());
        }
        write_launcher(&[("design", d.to_owned()), ("colors", c.to_owned())])?;
        self.need_restart();
        Ok(())
    }

    fn need_restart(&mut self) {
        self.restart_needed = true;
        if let Some(r) = self.doc.row_mut("restart") {
            r.visible = true;
        }
        self.say(&lang::t("Saved. Mangrove uses it the next time it starts."), Tone::Good);
    }

    fn pump(&mut self) {
        for ev in self.doc.take_events() {
            if let Err(e) = self.apply(&ev) {
                self.say(&e, Tone::Bad);
                self.rebuild();
            }
        }
    }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// A choice card's title: the makers' names as they write them (DLSS, not "Dlss").
fn card_title(s: &str) -> String {
    let words: Vec<String> = s
        .split(' ')
        .map(|w| match w.to_ascii_lowercase().as_str() {
            "dlss" | "fsr" | "rr" | "fg" => w.to_ascii_uppercase(),
            "xess" => "XeSS".to_owned(),
            _ => w.to_owned(),
        })
        .collect();
    cap(&words.join(" "))
}

/// The folder picker (`FolderBrowserDialog`).
pub(crate) fn browse_folder(title: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListW};
    unsafe {
        let t: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let bi = BROWSEINFOW { lpszTitle: windows::core::PCWSTR(t.as_ptr()), ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE, ..Default::default() };
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return None;
        }
        let mut buf = [0u16; 260];
        if SHGetPathFromIDListW(pidl, &mut buf).as_bool() {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..n]))
        } else {
            None
        }
    }
}

impl SettingsPage {
    /// The body and the strip to its right where the scroll bar is (Ignition's card padding).
    fn wide(&self) -> Rect {
        let a = self.at;
        Rect::new(a.x, a.y, a.w + (60.0 * self.doc_k()).round() as i32, a.h)
    }

    fn doc_k(&self) -> f32 {
        self.k
    }

    fn local(&self, x: i32, y: i32) -> (i32, i32) {
        (x - self.at.x, y - self.at.y)
    }
}

impl PageView for SettingsPage {
    fn paint(&mut self, c: &Canvas, body: Rect) {
        self.k = c.k;
        self.at = Rect::new(c.ox + body.x, c.oy + body.y, body.w, body.h);
        self.ensure_built();
        if let Some(id) = self.pending_scroll.take() {
            self.doc.prepare(c, body);
            self.doc.scroll_to_row(&id);
        }
        self.doc.paint(c, body);
        if let Some((text, tone, at)) = &self.status {
            if at.elapsed().as_secs() < 6 {
                let t = th();
                let ink = match tone {
                    Tone::Good => t.good,
                    Tone::Bad => t.bad,
                    _ => t.p().heading,
                };
                let k = c.k;
                let f = t.body();
                let tw = c.measure(text, &f, 0, Tf(Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0)).0;
                let r = RectF::new(body.x as f32, (body.y + body.h) as f32 - 34.0 * k, tw as f32 + 36.0 * k, 30.0 * k);
                c.g.smooth(true);
                let path = rounded_exact(r, r.h / 2.0);
                c.g.fill_path(&path, t.p().control);
                c.g.draw_path(&path, Pen::new(t.p().control_line, 1.0));
                c.text(text, &f, Rect::new((r.x + 18.0 * k) as i32, r.y as i32, tw + 4, r.h as i32), ink, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0));
            }
        }
    }

    fn event(&mut self, e: &PageEvent) -> bool {
        let wide = self.wide();
        let used = match *e {
            PageEvent::Move(x, y) => {
                if wide.contains(x, y) {
                    let (lx, ly) = self.local(x, y);
                    self.doc.mouse_move(lx, ly)
                } else {
                    self.doc.leave();
                    false
                }
            }
            PageEvent::Leave => self.doc.leave(),
            PageEvent::Down(x, y) => wide.contains(x, y) && {
                let (lx, ly) = self.local(x, y);
                self.doc.mouse_down(lx, ly)
            },
            // a drag (the scroll bar, a slider) ends wherever the button goes up
            PageEvent::Up(x, y) => {
                if wide.contains(x, y) {
                    let (lx, ly) = self.local(x, y);
                    self.doc.mouse_up(lx, ly)
                } else {
                    self.doc.mouse_up(-1, -1);
                    false
                }
            }
            PageEvent::Wheel(x, y, d) => wide.contains(x, y) && self.doc.wheel(d),
            PageEvent::Key(vk, ..) => self.doc.key(vk),
            PageEvent::Char(u) => char::from_u32(u32::from(u)).is_some_and(|ch| self.doc.char_in(ch)),
            PageEvent::RightUp(..) | PageEvent::KeyUp(_) | PageEvent::Button(_) => false,
        };
        self.pump();
        used
    }

    fn opened(&mut self) {
        // the values may have changed meanwhile (the Controls window, another tool): the rows follow
        if self.built {
            self.rebuild();
        }
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        if self.wide().contains(x, y) {
            let (lx, ly) = self.local(x, y);
            if self.doc.hot_at(lx, ly) {
                return Cursor::Hand;
            }
        }
        Cursor::Arrow
    }

    fn blinking(&self) -> bool {
        self.doc.editing.is_some()
    }

    /// `scroll:<group>`: opened at a group (the Rafa design's language pill opens Launcher).
    fn script(&mut self, cmd: &str) {
        if let Some(g) = cmd.strip_prefix("scroll:") {
            self.scroll_to(g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    fn page(name: &str) -> (SettingsPage, std::path::PathBuf) {
        let root = temp(name);
        let data = root.join("data");
        let pkg = Package::with(&root, None, &data);
        std::fs::create_dir_all(pkg.title_data()).unwrap();
        std::fs::write(pkg.settings_ini(), "; mine\r\n[picture]\r\nframe_rate = default\r\nfuture_key = 7\r\n").unwrap();
        std::fs::write(pkg.options_ini(), "; options\r\nconsole = ask\r\nswitches = LARP_SECTION_MB=2\r\n").unwrap();
        let mut p = SettingsPage::with_package(pkg);
        p.recs_ready = true;
        p.rebuild();
        (p, root)
    }

    fn ev(p: &SettingsPage, id: &str, value: &str) -> Event {
        let row = format!("item:{id}");
        let idx = p.choices.get(&row).unwrap_or_else(|| panic!("no row {row}")).iter().position(|v| v.eq_ignore_ascii_case(value)).unwrap_or_else(|| panic!("no value {value}"));
        Event { id: row, index: idx, text: String::new() }
    }

    #[test]
    fn card_titles_write_the_makers_names_their_way() {
        assert_eq!(card_title("dlss rr"), "DLSS RR");
        assert_eq!(card_title("fsr"), "FSR");
        assert_eq!(card_title("xess"), "XeSS");
        assert_eq!(card_title("off"), "Off");
    }

    #[test]
    fn the_page_shows_the_simple_rows_only() {
        let (p, root) = page("set-simple");
        let simple: Vec<&str> = SIMPLE.iter().flat_map(|(_, ids)| ids.iter().copied()).collect();
        for id in &simple {
            assert!(p.choices.contains_key(&format!("item:{id}")), "{id} has no row");
        }
        // nothing else: no quality level one by one, no expert switch
        for row in p.choices.keys().filter_map(|k| k.strip_prefix("item:")) {
            assert!(simple.contains(&row), "{row} is shown but not in SIMPLE");
        }
        for hidden in ["s:graphics_preset", "s:light_mode", "w:LARP_FG_GATE", "w:LARP_X_LOOK", "s:volumetrics_quality", "o:stream_budget", "o:licenses"] {
            assert!(!p.choices.contains_key(&format!("item:{hidden}")), "{hidden} is shown");
        }
        // the named options' lines are still there for the rows that show
        for n in larp_settings::NAMED.iter().filter(|n| simple.contains(&n.id)) {
            assert!(!n.description.is_empty(), "{}", n.name);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_choice_is_written_to_the_file_the_option_lives_in_and_the_rest_stays() {
        let (mut p, root) = page("set-write");
        // settings.ini
        let e = ev(&p, "s:frame_rate", "60");
        p.apply(&e).unwrap();
        let text = std::fs::read_to_string(p.pkg.settings_ini()).unwrap();
        assert!(text.contains("; mine") && text.contains("future_key = 7") && text.contains("frame_rate = 60"), "{text}");
        // options.ini (a launcher key) and a switch in its switches list
        let e = ev(&p, "o:console", "s");
        p.apply(&e).unwrap();
        let e = ev(&p, "w:LARP_LOW_LOOK", "1");
        p.apply(&e).unwrap();
        let opts = std::fs::read_to_string(p.pkg.options_ini()).unwrap();
        assert!(opts.contains("console = s") && opts.contains("LARP_LOW_LOOK=1") && opts.contains("LARP_SECTION_MB=2") && opts.starts_with("; options"), "{opts}");
        // the rows follow what the files say
        assert_eq!(larp_settings::read(&p.pkg, "s:frame_rate").as_deref(), Some("60"));
        let row = p.doc.row("item:s:frame_rate").unwrap();
        assert_eq!(p.choices["item:s:frame_rate"][row.index], "60");
        // the game folder goes to options.ini's game_dir
        let game = root.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join(crate::ui_logic::GAME_EXE_NAME), b"x").unwrap();
        p.set_game_dir(&game.display().to_string()).unwrap();
        assert!(p.pkg.game_folder_ok());
        assert!(std::fs::read_to_string(p.pkg.options_ini()).unwrap().contains("game_dir = "));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reset_graphics_takes_two_presses_and_keeps_the_launcher_keys() {
        let (mut p, root) = page("set-reset");
        for (id, v) in [("s:frame_rate", "60"), ("o:console", "s")] {
            let e = ev(&p, id, v);
            p.apply(&e).unwrap();
        }
        // set elsewhere (F10, an older launcher): not on the page, and reset all the same
        for (id, v) in [("s:graphics_preset", "ultra"), ("w:LARP_FG_GATE", "30")] {
            larp_settings::write(&p.pkg, id, v).unwrap();
        }
        let press = Event { id: "resetgfx".into(), index: 0, text: String::new() };
        p.apply(&press).unwrap();
        assert_eq!(larp_settings::read(&p.pkg, "s:graphics_preset").as_deref(), Some("ultra"), "one press only asks");
        // another event in between takes the first press back
        let e = ev(&p, "s:frame_rate", "60");
        p.apply(&e).unwrap();
        p.apply(&press).unwrap();
        assert_eq!(larp_settings::read(&p.pkg, "s:graphics_preset").as_deref(), Some("ultra"));
        p.apply(&press).unwrap();
        for id in ["s:frame_rate", "s:graphics_preset"] {
            assert_eq!(larp_settings::read(&p.pkg, id).as_deref(), Some("default"), "{id}");
        }
        assert_eq!(larp_settings::read(&p.pkg, "w:LARP_FG_GATE").as_deref(), Some(""));
        assert_eq!(larp_settings::read(&p.pkg, "o:console").as_deref(), Some("s"));
        let text = std::fs::read_to_string(p.pkg.settings_ini()).unwrap();
        assert!(text.contains("; mine") && text.contains("future_key = 7"), "{text}");
        let opts = std::fs::read_to_string(p.pkg.options_ini()).unwrap();
        assert!(opts.contains("LARP_SECTION_MB=2") && !opts.contains("LARP_FG_GATE"), "{opts}");
        assert_eq!(larp_settings::reset_graphics(&p.pkg).unwrap(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_recommendation_row_appears_while_the_value_differs_and_use_writes_it() {
        let (mut p, root) = page("set-rec");
        p.recs = vec![Rec { name: "frame_rate".into(), value: "60".into(), why: "a 60 Hz screen.".into() }];
        p.rebuild();
        assert!(p.doc.row("rec:s:frame_rate").is_some());
        p.apply(&Event { id: "rec:s:frame_rate".into(), index: 0, text: String::new() }).unwrap();
        assert_eq!(larp_settings::read(&p.pkg, "s:frame_rate").as_deref(), Some("60"));
        assert!(p.doc.row("rec:s:frame_rate").is_none());
        // a recommendation for an option the page does not show is not offered here
        p.recs = vec![Rec { name: "light_mode".into(), value: "on".into(), why: "a small card.".into() }];
        p.rebuild();
        assert!(p.doc.row("rec:s:light_mode").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn perf_overlay_key_shows_in_display_only_when_menyoo_is_on() {
        let (mut p, root) = page("set-perf-key");
        let game = root.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join(crate::ui_logic::GAME_EXE_NAME), b"x").unwrap();
        p.set_game_dir(&game.display().to_string()).unwrap();
        assert!(p.doc.row("item:s:perf_overlay_key").is_none(), "hidden without Menyoo");
        let run = p.pkg.run_dir().unwrap();
        let dll = crate::ui_logic::menyoo::dll_path(&run);
        std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
        std::fs::write(&dll, b"mz").unwrap();
        p.rebuild();
        assert!(p.doc.row("item:s:perf_overlay_key").is_some(), "shown when Menyoo is installed and on");
        let e = ev(&p, "s:perf_overlay_key", "f11");
        p.apply(&e).unwrap();
        assert_eq!(larp_settings::read(&p.pkg, "s:perf_overlay_key").as_deref(), Some("f11"));
        crate::ui_logic::menyoo::set_enabled(&p.pkg, false).unwrap();
        p.rebuild();
        assert!(p.doc.row("item:s:perf_overlay_key").is_none(), "hidden when Menyoo is switched off");
        let _ = std::fs::remove_dir_all(root);
    }
}
