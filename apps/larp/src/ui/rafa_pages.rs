// Window design ported from Launcher do Rafa by RParagon (https://github.com/RParagon/Launcher-do-rafa, commit
// 1ec9ac0: the "Pastas" and "Relatórios"/history screens of LauncherDoRafa/MainWindow.axaml), MIT License
// (licenses/LAUNCHER-DO-RAFA-MIT.txt). Their content is Mangrove's: its folders and its own play history.
//! The Rafa design's two pages of its own:
//! - Folders (the original's Pastas, painted as its rows): the game folder (CHANGE), the saves, the logs,
//!   Mangrove's own folder, the builds library and the option files, each with OPEN;
//! - Reports (the original's Relatórios, here the play history, in `doc.rs` rows): play time, sessions, the median frame
//!   rate and the crashes from `history.tsv`, the sessions newest first, COPY BUG REPORT and the builds'
//!   numbers (the build chooser). Nothing is sent anywhere.

use super::controls::Canvas;
use super::doc::{Btn, Doc, Event, Kind, Row, Tone};
use super::gdip::Rect;
use super::lang;
use super::page::{Cursor, PageEvent, PageView};
use super::package;
use crate::ui_logic::Package;

/// The event plumbing the Settings page has, for a page that is one `Doc`.
struct DocView {
    doc: Doc,
    at: Rect,
    k: f32,
}

impl DocView {
    fn new() -> DocView {
        DocView { doc: Doc::new(), at: Rect::default(), k: 1.0 }
    }

    fn paint(&mut self, c: &Canvas, body: Rect) {
        self.k = c.k;
        self.at = Rect::new(c.ox + body.x, c.oy + body.y, body.w, body.h);
        self.doc.paint(c, body);
    }

    /// The body and the strip right of it with the scroll bar.
    fn wide(&self) -> Rect {
        Rect::new(self.at.x, self.at.y, self.at.w + (60.0 * self.k).round() as i32, self.at.h)
    }

    fn event(&mut self, e: &PageEvent) -> bool {
        let wide = self.wide();
        let (ax, ay) = (self.at.x, self.at.y);
        match *e {
            PageEvent::Move(x, y) => {
                if wide.contains(x, y) {
                    self.doc.mouse_move(x - ax, y - ay)
                } else {
                    self.doc.leave();
                    false
                }
            }
            PageEvent::Leave => self.doc.leave(),
            PageEvent::Down(x, y) => wide.contains(x, y) && self.doc.mouse_down(x - ax, y - ay),
            PageEvent::Up(x, y) => {
                if wide.contains(x, y) {
                    self.doc.mouse_up(x - ax, y - ay)
                } else {
                    self.doc.mouse_up(-1, -1);
                    false
                }
            }
            PageEvent::Wheel(x, y, d) => wide.contains(x, y) && self.doc.wheel(d),
            PageEvent::Key(vk, ..) => self.doc.key(vk),
            _ => false,
        }
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        if self.wide().contains(x, y) && self.doc.hot_at(x - self.at.x, y - self.at.y) { Cursor::Hand } else { Cursor::Arrow }
    }

    fn section(&mut self, text: &str) {
        self.doc.add(Row::new(&format!("sec:{text}"), Kind::Section { text: lang::t(text) }));
    }

    fn note(&mut self, text: &str, tone: Tone, small: bool) {
        self.doc.add(Row::new("", Kind::Note { text: text.to_owned(), tone, small }));
    }

    fn buttons(&mut self, id: &str, list: &[(&str, &str, bool)]) {
        self.doc.add(Row::new(id, Kind::Buttons(list.iter().map(|(text, id, primary)| Btn { text: lang::t(text), id: (*id).to_owned(), primary: *primary }).collect())));
    }
}

fn package_now() -> Package {
    super::mods_kit::package()
}

// ---------------------------------------------------------------------------------------------------------
// Folders
// ---------------------------------------------------------------------------------------------------------

/// What a Folders button does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Do {
    Open(Folder),
    ChangeGame,
    Backups,
    Builds,
    File(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Folder {
    Game,
    Saves,
    Logs,
    Mangrove,
    Library,
}

/// The original's Pastas: one box of rows (an icon, the spaced caption, the folder, its buttons), as its
/// save folders box on saves.png, then the option files.
pub struct FoldersPage {
    hits: Vec<(Rect, Do)>,
    hot: Option<Do>,
    press: Option<Do>,
    status: Option<(String, Tone)>,
}

impl FoldersPage {
    pub fn new() -> FoldersPage {
        FoldersPage { hits: Vec::new(), hot: None, press: None, status: None }
    }

    fn path_of(pkg: &Package, f: Folder) -> Option<std::path::PathBuf> {
        match f {
            Folder::Game => pkg.game_dir.clone(),
            Folder::Saves => Some(pkg.saves_dir()),
            Folder::Logs => pkg.logs_dir(),
            Folder::Mangrove => Some(package::root()),
            Folder::Library => Some(crate::builds::library(&pkg.options_ini())),
        }
    }

    fn act(&mut self, d: Do) {
        use crate::play::launcher::sys;
        let pkg = package_now();
        self.status = None;
        match d {
            Do::Open(f) => match Self::path_of(&pkg, f) {
                Some(p) if p.exists() => sys::open_folder(&p),
                Some(p) => self.status = Some((lang::f("{0} isn't there yet.", &[&p.display().to_string()]), Tone::Bad)),
                None => self.status = Some((lang::t("No folder is set. Browse to the folder with the game in it."), Tone::Bad)),
            },
            Do::ChangeGame => {
                if let Some(dir) = super::settings_page::browse_folder(&lang::t("Choose the folder with the game in it")) {
                    let mut ini = crate::play::launcher::ini::Ini::load(&pkg.options_ini());
                    ini.set(None, "game_dir", dir.trim());
                    match ini.save() {
                        Ok(()) => {
                            super::mods_kit::signal("game-folder");
                            self.status = Some((lang::t("Saved."), Tone::Good));
                        }
                        Err(e) => self.status = Some((e, Tone::Bad)),
                    }
                }
            }
            Do::Backups => super::mods_kit::signal("page-saves"),
            Do::Builds => super::mods_kit::signal("builds"),
            Do::File(which) => {
                let path = match which {
                    "options" => pkg.options_ini(),
                    "settings" => pkg.settings_ini(),
                    _ => pkg.bindings_ini(),
                };
                sys::open_text(&path.to_string_lossy());
            }
        }
    }

    fn hit_at(&self, x: i32, y: i32) -> Option<Do> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, d)| *d)
    }
}

impl Default for FoldersPage {
    fn default() -> FoldersPage {
        FoldersPage::new()
    }
}

impl PageView for FoldersPage {
    fn paint(&mut self, c: &Canvas, body: Rect) {
        use super::gdip::{Pen, RectF};
        use super::mods_kit::{LINE_V, WRAP_FREE};
        use super::rafa::{self, ghost_button};
        let t = super::theme::th();
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let g = c.g;
        self.hits.clear();
        let pkg = package_now();
        let (ox, oy) = (c.ox, c.oy);
        let mut y = body.y;
        let intro = lang::t("Where Mangrove keeps the game's things on this PC. OPEN shows a folder in Explorer; nothing here moves or deletes files.");
        let bf = t.pick("Text Regular", 9.75);
        let ih = c.measure(&intro, &bf, body.w, WRAP_FREE).1;
        c.text(&intro, &bf, Rect::new(body.x, y, body.w, ih), super::gdip::Color::rgb(0xC9, 0xC1, 0xD6), WRAP_FREE);
        y += ih + s(16.0);
        let game_text = match &pkg.game_dir {
            Some(d) if pkg.game_folder_ok() => (d.display().to_string(), false),
            Some(d) => (lang::f("{0} isn't in {1}.", &[&crate::ui_logic::GAME_EXE_NAME, &d.display().to_string()]), true),
            None => (lang::t("Not chosen yet: CHANGE, then the folder with the game in it"), true),
        };
        let shown = |p: Option<std::path::PathBuf>, none: &str| p.map_or_else(|| (lang::t(none), true), |p| (p.display().to_string(), false));
        let rows: Vec<(&str, &str, (String, bool), Vec<(&str, Do)>)> = vec![
            ("\u{E8B7}", "GAME FOLDER", game_text, vec![("OPEN", Do::Open(Folder::Game)), ("CHANGE", Do::ChangeGame)]),
            ("\u{E74E}", "SAVES", shown(Self::path_of(&pkg, Folder::Saves), ""), vec![("OPEN", Do::Open(Folder::Saves)), ("BACKUPS", Do::Backups)]),
            ("\u{E8A5}", "LOGS", shown(Self::path_of(&pkg, Folder::Logs), "Set when the game folder is chosen."), vec![("OPEN", Do::Open(Folder::Logs))]),
            ("\u{E80F}", "MANGROVE", shown(Self::path_of(&pkg, Folder::Mangrove), ""), vec![("OPEN", Do::Open(Folder::Mangrove))]),
            ("\u{E898}", "BUILDS", shown(Self::path_of(&pkg, Folder::Library), ""), vec![("OPEN", Do::Open(Folder::Library)), ("CHOOSE", Do::Builds)]),
        ];
        // the box (the original's `#0FFFFFFF` ground, a hairline, radius 14)
        let rh = s(58.0);
        let boxr = Rect::new(body.x, y, body.w, rh * rows.len() as i32 + s(8.0));
        let path = super::theme::rounded_exact(boxr.f(), 14.0 * k);
        g.fill_path(&path, super::gdip::Color::argb(0x0C, 255, 255, 255));
        g.draw_path(&path, Pen::new(super::gdip::Color::argb(0x1C, 255, 255, 255), 1.0));
        let (bx, bw) = (boxr.x + s(16.0), boxr.w - s(32.0));
        for (i, (glyph, caption, (value, warn), buttons)) in rows.iter().enumerate() {
            let ry = boxr.y + s(4.0) + i as i32 * rh;
            if i > 0 {
                g.fill_rect(RectF::new(bx as f32, ry as f32, bw as f32, 1.0), super::gdip::Color::argb(0x10, 255, 255, 255));
            }
            c.text(glyph, &t.mdl2(12.0), Rect::new(bx, ry, s(22.0), rh), rafa::KICKER, super::mods_kit::CENTER);
            let mut right = bx + bw;
            for (label, d) in buttons.iter().rev() {
                let text = lang::t(label).to_uppercase();
                let w = c.measure(&text, &t.pick("Text Black", 9.0), 0, super::mods_kit::LINE).0 + s(34.0);
                let br = Rect::new(right - w, ry + (rh - s(30.0)) / 2, w, s(30.0));
                ghost_button(c, br, &text, self.hot == Some(*d));
                self.hits.push((Rect::new(br.x + ox, br.y + oy, br.w, br.h), *d));
                right = br.x - s(8.0);
            }
            let tx = bx + s(36.0);
            let tw = right - tx - s(10.0);
            let cap = lang::t(caption).to_uppercase();
            let cf = t.pick("Text Bold", 7.5);
            let cw = c.spaced_width(&cap, &cf, 1.8 * k).min(tw);
            c.draw_spaced(&cap, &cf, Rect::new(tx, ry + rh / 2 - s(19.0), cw, s(14.0)), super::gdip::Color::rgb(0x9A, 0x93, 0xAB), 1.8 * k);
            let ink = if *warn { rafa::WARN } else { super::gdip::Color::WHITE };
            c.text(value, &t.pick("Text Regular", 10.5), Rect::new(tx, ry + rh / 2 - s(3.0), tw, s(20.0)), ink, LINE_V);
        }
        y = boxr.bottom() + s(26.0);
        // the option files
        rafa::kicker(c, &lang::t("ADVANCED FILES").to_uppercase(), body.x, y, body.w);
        y += s(24.0);
        let note = lang::t("For experts: these text files hold the launcher's options, the graphics and the keys. Settings changes all of them for you; edit a file by hand only if you know what a line does, because a wrong line can stop the game from starting.");
        let nf = t.pick("Text Regular", 9.75);
        let pad = s(16.0);
        let nh = c.measure(&note, &nf, body.w - 2 * pad - s(8.0), WRAP_FREE).1;
        // one card: the warning, then the three files
        let cardr = Rect::new(body.x, y, body.w, pad + nh + s(14.0) + s(32.0) + pad);
        let cp = super::theme::rounded_exact(cardr.f(), 14.0 * k);
        g.fill_path(&cp, super::gdip::Color::argb(0x0C, 255, 255, 255));
        g.draw_path(&cp, Pen::new(super::gdip::Color::argb(0x1C, 255, 255, 255), 1.0));
        g.fill_rect(RectF::new((cardr.x + pad) as f32, (cardr.y + pad) as f32, 3.0 * k.max(1.0), nh as f32), rafa::WARN);
        c.text(&note, &nf, Rect::new(cardr.x + pad + s(14.0), cardr.y + pad, cardr.w - 2 * pad - s(14.0), nh), super::gdip::Color::rgb(0xC9, 0xC1, 0xD6), WRAP_FREE);
        y = cardr.y + pad + nh + s(14.0);
        let mut x = body.x + pad;
        for (label, which) in [("LAUNCHER OPTIONS", "options"), ("GRAPHICS FILE", "settings"), ("KEYS FILE", "bindings")] {
            let label = lang::t(label).to_uppercase();
            let w = c.measure(&label, &t.pick("Text Black", 9.0), 0, super::mods_kit::LINE).0 + s(34.0);
            let br = Rect::new(x, y, w, s(32.0));
            ghost_button(c, br, &label, self.hot == Some(Do::File(which)));
            self.hits.push((Rect::new(br.x + ox, br.y + oy, br.w, br.h), Do::File(which)));
            x = br.right() + s(10.0);
        }
        y = cardr.bottom() + s(16.0) - s(48.0);
        y += s(48.0);
        if let Some((text, tone)) = &self.status {
            let ink = match tone {
                Tone::Good => rafa::GOOD,
                Tone::Bad => rafa::BAD,
                _ => super::gdip::Color::WHITE,
            };
            c.text(text, &t.pick("Text Regular", 9.75), Rect::new(body.x, y, body.w, s(40.0)), ink, super::mods_kit::WRAP);
        }
    }

    fn event(&mut self, e: &PageEvent) -> bool {
        match *e {
            PageEvent::Move(x, y) => {
                self.hot = self.hit_at(x, y);
                self.hot.is_some()
            }
            PageEvent::Leave => {
                self.hot = None;
                false
            }
            PageEvent::Down(x, y) => {
                self.press = self.hit_at(x, y);
                self.press.is_some()
            }
            PageEvent::Up(x, y) => {
                let p = self.press.take();
                match (p, self.hit_at(x, y)) {
                    (Some(a), Some(b)) if a == b => {
                        self.act(a);
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn opened(&mut self) {
        self.status = None;
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        if self.hit_at(x, y).is_some() { Cursor::Hand } else { Cursor::Arrow }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Reports: the play history
// ---------------------------------------------------------------------------------------------------------

pub struct ReportsPage {
    view: DocView,
    built: bool,
    status: Option<(String, Tone)>,
}

/// One session as a line: when, the build, how long, the frame rate and how it ended.
pub(crate) fn session_line(r: &crate::history::Record) -> (String, Tone) {
    use crate::history::End;
    let when = crate::sessions::parse_utc(&r.time).map_or_else(|| r.time.clone(), |secs| super::mods_kit::date_text(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)));
    let mut parts = vec![when];
    // ("?": a log without its build line)
    if r.build.is_empty() {
        parts.push(lang::t("an unnumbered build"));
    } else if r.build != "?" {
        parts.push(format!("build {}", r.build));
    }
    if r.world_s >= 1.0 {
        parts.push(super::logic::duration(r.world_s as u64));
    }
    if r.fps > 0.0 {
        parts.push(format!("{:.0} fps", r.fps));
    }
    let (end, tone) = match r.end {
        End::Exit => (lang::t("closed normally"), Tone::Normal),
        End::Crash => (lang::t("crashed"), Tone::Bad),
        End::Removed => (lang::t("the graphics card stopped answering"), Tone::Bad),
        End::Killed => (lang::t("closed from outside"), Tone::Normal),
        End::Unknown => (lang::t("the log doesn't say how it ended"), Tone::Normal),
    };
    parts.push(end);
    (parts.join("  ·  "), tone)
}

/// The sessions newest first, each once (the same game read from two logs, one of them without its
/// build line, ends within a minute: the one with the build is kept).
fn sessions_list(mut records: Vec<crate::history::Record>) -> Vec<crate::history::Record> {
    let at = |r: &crate::history::Record| crate::sessions::parse_utc(&r.time).unwrap_or(0);
    let known = |r: &crate::history::Record| !r.build.is_empty() && r.build != "?";
    records.sort_by(|a, b| at(b).cmp(&at(a)).then(known(b).cmp(&known(a))));
    let mut out: Vec<crate::history::Record> = Vec::new();
    for r in records {
        if !out.iter().any(|o| at(o).abs_diff(at(&r)) <= 60) {
            out.push(r);
        }
    }
    out
}

impl ReportsPage {
    pub fn new() -> ReportsPage {
        ReportsPage { view: DocView::new(), built: false, status: None }
    }

    pub fn rebuild(&mut self) {
        self.built = true;
        let records = crate::history::load();
        let v = &mut self.view;
        let scroll = v.doc.scroll;
        v.doc.clear();
        v.note(&lang::t("Your games on this PC. This stays on this PC: nothing is sent anywhere."), Tone::Normal, false);
        v.section("SUMMARY");
        // the same numbers as the Play page (the launcher's ledger and the games started some other way)
        let (secs, _, count) = crate::sessions::totals_all();
        let records = sessions_list(records);
        let mut fps: Vec<f64> = records.iter().filter(|r| r.fps > 0.0).map(|r| r.fps).collect();
        fps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median = fps.get(fps.len() / 2).map_or_else(|| "–".to_owned(), |f| format!("{f:.0} fps"));
        let crashes = records.iter().filter(|r| matches!(r.end, crate::history::End::Crash | crate::history::End::Removed)).count();
        v.doc.add(Row::new(
            "",
            Kind::Values(vec![
                (lang::t("PLAY TIME"), if secs < 60 { lang::t("Not played yet") } else { super::logic::duration(secs) }, Tone::Normal),
                (lang::t("SESSIONS"), count.to_string(), Tone::Normal),
                (lang::t("MEDIAN FRAME RATE"), median, Tone::Normal),
                (lang::t("CRASHES"), crashes.to_string(), if crashes > 0 { Tone::Bad } else { Tone::Good }),
            ]),
        ));
        v.buttons("report-buttons", &[("COPY BUG REPORT", "copy", true), ("NUMBERS PER BUILD", "builds", false), ("CRASH HELP", "page:crash", false), ("LOG", "page:log", false)]);
        if let Some((text, tone)) = self.status.clone() {
            v.note(&text, tone, true);
        }
        v.section("SESSIONS");
        if records.is_empty() {
            v.note(&lang::t("No sessions yet: each game you play from this launcher is added when it closes."), Tone::Normal, true);
        }
        for r in records.iter().take(60) {
            let (line, tone) = session_line(r);
            v.note(&line, tone, true);
        }
        v.doc.link_sections();
        v.doc.relayout();
        v.doc.scroll = scroll;
    }

    pub fn apply(&mut self, ev: &Event) {
        match ev.id.as_str() {
            "copy" => {
                let pkg = package_now();
                let exit = crate::ui_logic::crash_help::last_cause(&pkg).exit_code;
                let console = if crate::ui_logic::larp_settings::read(&pkg, "o:console").is_some_and(|c| c == "s") { "Series S" } else { "Series X" };
                let report = crate::ui_logic::extras::bug_report(&pkg, None, console, "", "", false, exit);
                super::mods_kit::clipboard_set(&report);
                self.status = Some((lang::t("The bug report is copied. Paste it into your report."), Tone::Good));
                self.rebuild();
            }
            "builds" => super::mods_kit::signal("builds"),
            "page:crash" => super::mods_kit::signal("page-crash"),
            "page:log" => super::mods_kit::signal("page-log"),
            _ => {}
        }
    }
}

impl Default for ReportsPage {
    fn default() -> ReportsPage {
        ReportsPage::new()
    }
}

impl PageView for ReportsPage {
    fn paint(&mut self, c: &Canvas, body: Rect) {
        if !self.built {
            self.rebuild();
        }
        self.view.paint(c, body);
    }

    fn event(&mut self, e: &PageEvent) -> bool {
        let used = self.view.event(e);
        for ev in self.view.doc.take_events() {
            self.apply(&ev);
        }
        used
    }

    fn opened(&mut self) {
        self.status = None;
        self.rebuild();
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        self.view.cursor(x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_reads_as_one_line() {
        let r = crate::history::Record { time: "2026-12-11T02:19:20Z".into(), build: "40".into(), world_s: 3120.0, fps: 47.4, end: crate::history::End::Crash, ..Default::default() };
        let (line, tone) = session_line(&r);
        assert!(line.contains("build 40") && line.contains("52 min") && line.contains("47 fps") && line.contains("crashed") && line.contains("2026"), "{line}");
        assert_eq!(tone, Tone::Bad);
        let r = crate::history::Record { time: "x".into(), end: crate::history::End::Exit, ..Default::default() };
        let (line, tone) = session_line(&r);
        assert!(line.starts_with('x') && line.contains("closed normally") && !line.contains("fps"), "{line}");
        assert_eq!(tone, Tone::Normal);
    }
}
