//! "Best settings for this PC" (the Play page's button of that name): the settings the rules give
//! this PC with their reasons and a Use for each (`ui_logic::best`), the DLSS and FSR files with a
//! Download, and the table by card memory with what we measured on each class. Mangrove's own page,
//! in the Settings page's look (`doc.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::pcscan::Scan;
use crate::play::launcher::recommend_for;
use crate::ui_logic::{Package, best, larp_settings};

use super::controls::Canvas;
use super::doc::{Btn, Doc, Event, Kind, Row, Tone};
use super::gdip::Rect;
use super::lang;
use super::package;
use super::page::{Cursor, PageEvent, PageView};

/// The download's state: idle, running, done, failed.
const IDLE: u8 = 0;
const RUNNING: u8 = 1;
const DONE: u8 = 2;
const FAILED: u8 = 3;

pub struct BestPage {
    doc: Doc,
    pkg: Package,
    scan: Option<Scan>,
    picks: Vec<best::Pick>,
    status: Option<(String, Tone)>,
    download: Arc<AtomicU8>,
    built: bool,
    /// A row to scroll to at the next paint (`launcher-shot best:classes`).
    pending_scroll: Option<String>,
    at: Rect,
    k: f32,
}

impl BestPage {
    pub fn new() -> BestPage {
        BestPage::with_package(Package::new(&package::root()))
    }

    pub fn with_package(pkg: Package) -> BestPage {
        BestPage { doc: Doc::new(), pkg, scan: None, picks: Vec::new(), status: None, download: Arc::new(AtomicU8::new(IDLE)), built: false, pending_scroll: None, at: Rect::default(), k: 1.0 }
    }

    fn scan(&mut self) -> &Scan {
        self.scan.get_or_insert_with(crate::pcscan::scan)
    }

    fn section(&mut self, text: &str) {
        self.doc.add(Row::new(&format!("sec:{text}"), Kind::Section { text: lang::t(text) }));
    }

    fn note(&mut self, text: &str, tone: Tone, small: bool) {
        self.doc.add(Row::new("", Kind::Note { text: text.to_owned(), tone, small }));
    }

    /// The rows again, from the scan and the files as they are now.
    pub fn rebuild(&mut self) {
        self.built = true;
        let scroll = self.doc.scroll;
        self.doc.clear();
        let scan = self.scan().clone();
        // the console the player chose (options.ini), else the one the rules suggest
        let chosen = larp_settings::read(&self.pkg, "o:console");
        let series_s = match chosen.as_deref() {
            Some("s") => Some(true),
            Some("x") => Some(false),
            _ => None,
        };
        self.picks = best::picks(&scan, None);
        let mine = class_label(&scan);

        self.doc.add(Row::new("group:best", Kind::Group { text: lang::t("For this PC"), first: true }));
        self.section("THIS PC");
        let hw = crate::play::launcher::Hardware::from_scan(&scan);
        self.doc.add(Row::new(
            "",
            Kind::Values(vec![
                (lang::t("GRAPHICS CARD"), format!("{} ({})", hw.card, hw.vram), Tone::Normal),
                (lang::t("PROCESSOR"), hw.cpu, Tone::Normal),
                (lang::t("MEMORY"), hw.ram, Tone::Normal),
                (lang::t("SCREEN"), hw.screen, Tone::Normal),
            ]),
        ));
        self.note(
            &match &mine {
                Some(l) => lang::f("Card class: {0}. The settings below come from the same rules the game starts with, each from our runs or testers' logs; the table by card memory is further down.", &[l]),
                None => lang::t("The card's memory could not be read: the settings below are the full Series X setup."),
            },
            Tone::Normal,
            true,
        );

        // the graphics modes, worked out for this PC (`ui_logic::modes`)
        self.section("GRAPHICS MODES");
        let now = crate::ui_logic::modes::current(&self.pkg, &scan);
        for p in crate::ui_logic::modes::plans(&scan) {
            let mark = if now == Some(p.mode) { "\u{2713} " } else { "" };
            let mut text = format!("{mark}{}: {}. {}.", lang::t(p.mode.name()).to_uppercase(), lang::t(p.mode.aim()), p.summary());
            if let Some(w) = &p.warn {
                text.push(' ');
                text.push_str(&lang::t(w));
            }
            self.doc.add(Row::new(&format!("mode:{}", p.mode.key()), Kind::Advice { text, button: lang::t("USE") }));
        }
        self.note(&lang::t("A mode sets several options at once, worked out for this PC from our runs and testers' logs. BALANCED is the list below."), Tone::Normal, true);

        self.section("RECOMMENDED");
        self.doc.add(Row::new("useall", Kind::Buttons(vec![Btn { text: lang::t("USE ALL OF THESE"), id: "useall".into(), primary: true }])));
        let picks = self.picks.clone();
        let p_console = picks.first().is_some_and(|p| p.value == "s");
        for p in &picks {
            let now = larp_settings::read(&self.pkg, p.id).unwrap_or_default();
            let same = best::same(&now, p);
            // Until a console is remembered, PLAY starts with the launcher's own recommendation.
            let first = recommend_for(&scan, p_console).choices;
            let at_play = series_s.is_none()
                && (now.is_empty() || now.eq_ignore_ascii_case("default"))
                && match p.id {
                    "s:light_mode" => first.light,
                    "s:frame_generation" => first.frame_gen.setting() == p.value,
                    "s:upscaler_mode" => first.quality.setting() == p.value,
                    _ => false,
                };
            let how = if p.automatic {
                lang::t("the game sets it by itself at every start")
            } else if at_play {
                lang::t("PLAY uses it until you choose otherwise")
            } else {
                String::new()
            };
            let head = if how.is_empty() { format!("{}: {}", lang::t(p.label), p.shown) } else { format!("{}: {} ({how})", lang::t(p.label), p.shown) };
            let text = format!("{head}. {}", lang::t(&p.why));
            if same || !p.settable {
                self.doc.add(Row::new("", Kind::Note { text: format!("\u{2713} {text}"), tone: Tone::Good, small: true }));
            } else {
                // "Default" says what it gives (the same as `best::same` reads it)
                let mut was = larp_settings::describe(p.id, &now);
                if was.eq_ignore_ascii_case("default") {
                    was = match p.id {
                        "s:light_mode" | "s:frame_generation" => lang::t("Default (off)"),
                        "s:upscaler_mode" => lang::t("Default (the console's own size)"),
                        _ => lang::t("Default (Mangrove's pick)"),
                    };
                }
                let text = format!("{text} {}", lang::f("Now: {0}.", &[&was]));
                self.doc.add(Row::new(&format!("pick:{}", p.id), Kind::Advice { text, button: lang::t("USE") }));
            }
        }
        if let (Some(s), Some(suggested)) = (series_s, self.picks.first().map(|p| p.value == "s")) {
            if s != suggested {
                self.note(
                    &lang::f("You play as the {0}; the rows above are for the console the rules suggest. Pressing USE on the console row changes it.", &[&if s { "Series S" } else { "Series X" }]),
                    Tone::Normal,
                    true,
                );
            }
        }

        self.section("UPSCALER");
        let missing = best::upscalers_missing(&self.pkg.bin_dir());
        let (name, lack) = best::upscaler(&scan, &missing);
        self.note(&lang::f("Upscaler: {0}. The game picks it by itself (Settings, Upscaler: default).", &[&name]), Tone::Normal, false);
        match self.download.load(Ordering::SeqCst) {
            RUNNING => self.note(&lang::t("Downloading: a window shows the progress."), Tone::Normal, true),
            DONE if missing.is_empty() => self.note(&lang::t("Downloaded: DLSS, DLSS frame generation and FSR are ready."), Tone::Good, true),
            FAILED => self.note(&lang::t("The download did not finish. Press DOWNLOAD to try again."), Tone::Bad, true),
            _ => {}
        }
        if !missing.is_empty() {
            if let Some(l) = lack {
                self.note(&lang::t(&l), Tone::Bad, true);
            }
            let names: Vec<&str> = missing.iter().map(|m| if *m == "streamline" { "frame generation" } else { *m }).collect();
            self.note(&lang::f("Missing: {0}. About 200 MB from NVIDIA's and AMD's own GitHub pages, each file checked.", &[&names.join(", ")]), Tone::Normal, true);
            if self.download.load(Ordering::SeqCst) != RUNNING {
                self.doc.add(Row::new("download", Kind::Buttons(vec![Btn { text: lang::t("DOWNLOAD DLSS AND FSR"), id: "download".into(), primary: false }])));
            }
        } else {
            self.note(&lang::t("DLSS, DLSS frame generation and FSR files are here."), Tone::Good, true);
        }

        let tips = best::tips(&scan, series_s.unwrap_or_else(|| self.picks.first().is_some_and(|p| p.value == "s")));
        if !tips.is_empty() {
            self.section("ALSO FOR THIS PC");
            for t in tips {
                self.note(&lang::t(&t), Tone::Normal, true);
            }
        }

        self.doc.add(Row::new("group:classes", Kind::Group { text: lang::t("By card memory"), first: false }));
        self.note(&lang::t("What the same rules give each class of card, and what we measured on cards of that class. Everything here is set for you on such a card; F10 in the game still changes any of it."), Tone::Normal, true);
        for (c, picks) in best::class_rows() {
            let here = mine.as_deref() == Some(c.label);
            let title = if here { format!("{}  \u{2190} {}", lang::t(c.label).to_uppercase(), lang::t("THIS PC")) } else { lang::t(c.label).to_uppercase() };
            self.doc.add(Row::new(&format!("sec:class:{}", c.label), Kind::Section { text: title }));
            self.note(&lang::f("For example {0}.", &[&c.cards]), Tone::Normal, true);
            let get = |id: &str| picks.iter().find(|p| p.id == id).map(|p| p.shown.clone());
            let mut values = vec![
                (lang::t("CONSOLE"), get("o:console").unwrap_or_default(), Tone::Normal),
                (lang::t("RENDER SIZE"), get("s:upscaler_mode").unwrap_or_default(), Tone::Normal),
                (lang::t("FRAME GENERATION"), get("s:frame_generation").unwrap_or_default(), Tone::Normal),
                (lang::t("TEXTURES"), get("s:texture_detail").unwrap_or_else(|| "full".into()), Tone::Normal),
            ];
            if get("s:light_mode").as_deref() == Some("on") {
                values.push((lang::t("LIGHT MODE"), "on".into(), Tone::Normal));
            }
            self.doc.add(Row::new("", Kind::Values(values)));
            self.note(&lang::f("Measured: {0}", &[&c.seen]), Tone::Normal, true);
        }
        self.doc.link_sections();
        self.doc.relayout();
        self.doc.scroll = scroll;
    }

    fn say(&mut self, text: &str, tone: Tone) {
        self.status = Some((text.to_owned(), tone));
    }

    fn use_pick(&mut self, p: &best::Pick) -> Result<(), String> {
        larp_settings::write(&self.pkg, p.id, &p.value)?;
        if p.id == "o:console" {
            // the Play page's console switch follows
            super::mods_kit::signal(if p.value == "s" { "console-s" } else { "console-x" });
        }
        Ok(())
    }

    pub fn apply(&mut self, ev: &Event) -> Result<(), String> {
        if let Some(m) = ev.id.strip_prefix("mode:").and_then(crate::ui_logic::modes::Mode::from_key) {
            let scan = self.scan().clone();
            let n = crate::ui_logic::modes::apply(&self.pkg, m, &scan)?;
            super::mods_kit::signal(if larp_settings::read(&self.pkg, "o:console").as_deref() == Some("s") { "console-s" } else { "console-x" });
            self.say(&if n == 0 { lang::f("{0} is already set for this PC.", &[&lang::t(m.name())]) } else { lang::f("{0}: {1} settings changed for this PC. The game uses them the next time it starts.", &[&lang::t(m.name()), &n]) }, Tone::Good);
            self.rebuild();
            return Ok(());
        }
        if let Some(id) = ev.id.strip_prefix("pick:") {
            let p = self.picks.iter().find(|p| p.id == id).cloned().ok_or("no such setting")?;
            self.use_pick(&p)?;
            self.say(&lang::t("Saved. The game uses it the next time it starts."), Tone::Good);
            self.rebuild();
            return Ok(());
        }
        match ev.id.as_str() {
            "useall" => {
                let mut n = 0;
                for p in self.picks.clone() {
                    let now = larp_settings::read(&self.pkg, p.id).unwrap_or_default();
                    // an automatic one the player left at default is set already; the low settings are
                    // only ever turned on by their own USE (Normal stays until the player picks them)
                    if p.settable && p.id != "w:LARP_LOW_LOOK" && !best::same(&now, &p) {
                        self.use_pick(&p)?;
                        n += 1;
                    }
                }
                self.say(&if n == 0 { lang::t("Everything was already set this way.") } else { lang::f("Set {0} settings for this PC. The game uses them the next time it starts.", &[&n]) }, Tone::Good);
                self.rebuild();
            }
            "download" => {
                if self.download.load(Ordering::SeqCst) == RUNNING {
                    return Ok(());
                }
                self.download.store(RUNNING, Ordering::SeqCst);
                let state = self.download.clone();
                let bin = self.pkg.bin_dir();
                std::thread::spawn(move || {
                    let _running = crate::ui_logic::Running::start();
                    let ok = crate::play::download_upscalers(&bin).is_ok() && crate::play::missing_upscalers(&bin).is_empty();
                    state.store(if ok { DONE } else { FAILED }, Ordering::SeqCst);
                });
                self.rebuild();
            }
            _ => {}
        }
        Ok(())
    }

    fn pump(&mut self) {
        for ev in self.doc.take_events() {
            if let Err(e) = self.apply(&ev) {
                self.say(&e, Tone::Bad);
                self.rebuild();
            }
        }
    }

    fn wide(&self) -> Rect {
        let a = self.at;
        Rect::new(a.x, a.y, a.w + (60.0 * self.k).round() as i32, a.h)
    }

    fn local(&self, x: i32, y: i32) -> (i32, i32) {
        (x - self.at.x, y - self.at.y)
    }
}

/// The class of this PC's card, by its label.
fn class_label(scan: &Scan) -> Option<String> {
    best::class_of(scan.card_mb()).map(|i| best::CLASSES[i].label.to_owned())
}

impl PageView for BestPage {
    fn paint(&mut self, c: &Canvas, body: Rect) {
        self.k = c.k;
        self.at = Rect::new(c.ox + body.x, c.oy + body.y, body.w, body.h);
        if !self.built {
            self.rebuild();
        }
        if let Some(id) = self.pending_scroll.take() {
            self.doc.prepare(c, body);
            self.doc.scroll_to_row(&id);
        }
        self.doc.paint(c, body);
        if let Some((text, tone)) = &self.status {
            let t = super::theme::th();
            let ink = match tone {
                Tone::Good => t.good,
                Tone::Bad => t.bad,
                _ => t.p().heading,
            };
            let f = t.body();
            let k = c.k;
            c.text(text, &f, Rect::new(body.x, body.y + body.h - (28.0 * k) as i32, body.w, (26.0 * k) as i32), ink, super::gdi::Tf(super::gdi::Tf::V_CENTER.0 | super::gdi::Tf::NO_PADDING.0 | super::gdi::Tf::SINGLE_LINE.0));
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
            _ => false,
        };
        self.pump();
        used
    }

    fn script(&mut self, cmd: &str) {
        if cmd == "classes" {
            self.pending_scroll = Some("group:classes".into());
        }
    }

    fn step(&mut self) -> bool {
        // the download's end: the rows follow
        match self.download.load(Ordering::SeqCst) {
            RUNNING => true,
            s @ (DONE | FAILED) => {
                self.download.store(s + 10, Ordering::SeqCst);
                self.status = None;
                self.rebuild();
                true
            }
            _ => false,
        }
    }

    fn opened(&mut self) {
        self.status = None;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn best_performance_puts_the_preset_back_and_takes_this_pcs_picks() {
        let root = temp("best-perf");
        let data = root.join("data");
        let pkg = Package::with(&root, None, &data);
        std::fs::create_dir_all(pkg.title_data()).unwrap();
        std::fs::write(pkg.settings_ini(), "[picture]\r\nframe_generation = 3x\r\n").unwrap();
        std::fs::write(pkg.options_ini(), "console = ask\r\n").unwrap();
        larp_settings::write(&pkg, "s:graphics_preset", "high").unwrap();
        let n = best::best_performance(&pkg, &best::sample_scan(8192)).unwrap();
        let options = std::fs::read_to_string(pkg.options_ini()).unwrap();
        assert!(n >= 2, "{n}");
        assert_eq!(larp_settings::read(&pkg, "s:graphics_preset").as_deref(), Some("default"));
        // 3x is gone: back to the default, which is off on an 8 GB card
        let fg = larp_settings::read(&pkg, "s:frame_generation").unwrap_or_default();
        assert!(fg == "default" || fg == "off", "{fg}");
        assert!(options.contains("console = s"), "{options}");
        assert_eq!(best::best_performance(&pkg, &best::sample_scan(8192)).unwrap(), 0, "a second press changes nothing");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn use_all_writes_the_players_choices_and_leaves_the_automatic_ones() {
        let root = temp("best-useall");
        let data = root.join("data");
        let pkg = Package::with(&root, None, &data);
        std::fs::create_dir_all(pkg.title_data()).unwrap();
        std::fs::write(pkg.settings_ini(), "[picture]\r\nframe_generation = 3x\r\n").unwrap();
        std::fs::write(pkg.options_ini(), "console = ask\r\n").unwrap();
        let mut p = BestPage::with_package(pkg.clone());
        p.scan = Some(best::sample_scan(8192));
        p.rebuild();
        assert!(p.doc.row("pick:s:frame_generation").is_some(), "frame generation 3x on an 8 GB card has a USE");
        p.apply(&Event { id: "useall".into(), index: 0, text: String::new() }).unwrap();
        let settings = std::fs::read_to_string(pkg.settings_ini()).unwrap();
        let options = std::fs::read_to_string(pkg.options_ini()).unwrap();
        assert!(settings.contains("frame_generation = off"), "{settings}");
        assert!(options.contains("console = s"), "{options}");
        // texture_detail is the rules' own at every start: not written while the player leaves it
        assert!(!settings.contains("texture_detail"), "{settings}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_8_gb_laptop_is_offered_the_low_settings_but_use_all_keeps_normal() {
        let root = temp("best-low");
        let data = root.join("data");
        let pkg = Package::with(&root, None, &data);
        std::fs::create_dir_all(pkg.title_data()).unwrap();
        std::fs::write(pkg.options_ini(), "console = ask\r\n").unwrap();
        let mut p = BestPage::with_package(pkg.clone());
        let mut scan = best::sample_scan(8192);
        scan.card.as_mut().unwrap().name = "NVIDIA GeForce RTX 5050 Laptop GPU".into();
        p.scan = Some(scan);
        p.rebuild();
        assert!(p.doc.row("pick:w:LARP_LOW_LOOK").is_some(), "the low settings have their own USE");
        p.apply(&Event { id: "useall".into(), index: 0, text: String::new() }).unwrap();
        let options = std::fs::read_to_string(pkg.options_ini()).unwrap();
        assert!(!options.contains("LARP_LOW_LOOK"), "{options}");
        // A desktop card of 8 GB is not offered them.
        let mut d = BestPage::with_package(pkg);
        d.scan = Some(best::sample_scan(8192));
        d.rebuild();
        assert!(d.doc.row("pick:w:LARP_LOW_LOOK").is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
