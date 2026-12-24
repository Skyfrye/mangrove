// Ported from Ignition's MainForm.Shells.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The Log and Crash cards (`BuildLogCard` and `BuildCrashCard` of `MainForm.cs` / `MainForm.Features.cs`,
//! which the shells arrange: the links over the log in a row, or in a column beside it in the dashboard).
//! The Log tab shows the end of `<game>\mangrove-logs\play.log` (or the run before, or the launcher's own)
//! in the dark mono box with its links; the Crash tab looks up an exit code or a `+0x...` offset, shows what
//! stopped the last run (from `crashes.log`, `launcher.log` and `play.log`) and the common problems.
//! Based on Ignition by zro (MIT).

use std::time::Instant;

use super::controls::Canvas;
use super::dialog::Pointer;
use super::gdip::{Pen, Rect, RectF};
use super::kit::*;
use super::pages::{CardPage, Content, Ctx, Cursor, Flow, ScrollPage};
use super::theme::th;
use crate::ui_logic::{Package, crash_help, extras, shell};

/// The package the window works on (the screenshots' made-up one while they are taken).
fn package() -> Package {
    super::mods_kit::package()
}

fn open_url(url: &str) {
    if url.starts_with("https://") {
        crate::play::launcher::sys::open_text(url);
    }
}

pub const ISSUES_URL: &str = "https://github.com/Skyfrye/mangrove/issues";

// -------------------------------------------------------------------------------------------------
// Log
// -------------------------------------------------------------------------------------------------

const L_BUG: Wid = 1;
const L_OPEN: Wid = 2;
const L_SAVES: Wid = 3;
const L_PKG: Wid = 4;
const L_OPTIONS: Wid = 5;
const L_LOGS: Wid = 6;
const L_WHICH: Wid = 10;

/// How many lines of the log are kept in the box (`MaxLogChars`).
const KEEP_LINES: usize = 4000;

pub struct LogPage {
    pkg: Package,
    scene: Scene,
    which: shell::Log,
    pub lines: Vec<String>,
    /// The first visible line, and whether the view follows the end.
    top: usize,
    follow: bool,
    seen: Option<(u64, std::time::SystemTime)>,
    polled: Instant,
    copied_at: Option<Instant>,
    log_rect: Rect,
    visible_lines: usize,
    line_h: i32,
    drag: Option<(i32, usize)>,
    k: f32,
}

pub fn log_page() -> LogPage {
    LogPage::new(package())
}

impl LogPage {
    pub fn new(pkg: Package) -> LogPage {
        let mut p = LogPage {
            pkg,
            scene: Scene::new(1.0, th().p().surface),
            which: shell::Log::Play,
            lines: Vec::new(),
            top: 0,
            follow: true,
            seen: None,
            polled: Instant::now(),
            copied_at: None,
            log_rect: Rect::default(),
            visible_lines: 1,
            line_h: 14,
            drag: None,
            k: 1.0,
        };
        p.reload();
        p
    }

    pub fn select(&mut self, log: shell::Log) {
        self.which = log;
        self.seen = None;
        self.follow = true;
        self.reload();
    }

    fn stamp(&self) -> Option<(u64, std::time::SystemTime)> {
        let f = shell::log_path(&self.pkg, self.which)?;
        let m = std::fs::metadata(f).ok()?;
        Some((m.len(), m.modified().ok()?))
    }

    fn reload(&mut self) {
        self.seen = self.stamp();
        self.lines = shell::tail(&self.pkg, self.which, KEEP_LINES);
        if self.lines.is_empty() {
            self.lines.push(crate::ui::lang::t(if self.pkg.logs_dir().is_none() { "No game folder is set yet, so there is no log." } else { "No log yet: it is written when the game runs." }));
        }
        if self.follow {
            self.top = self.max_top();
        }
    }

    fn max_top(&self) -> usize {
        self.lines.len().saturating_sub(self.visible_lines)
    }

    fn links(&self) -> Vec<(Wid, String)> {
        let t = crate::ui::lang::t;
        let mut v = vec![
            (L_BUG, if self.copied_at.is_some() { t("Copied to the clipboard") } else { t("Copy bug report") }),
            (L_OPEN, t("Open play.log")),
            (L_SAVES, t("Saves (data)")),
            (L_PKG, t("Package folder")),
            (L_OPTIONS, t("options.ini")),
            (L_LOGS, t("Logs folder")),
        ];
        for (i, l) in shell::Log::ALL.iter().enumerate() {
            v.push((L_WHICH + i as Wid, t(l.label())));
        }
        v
    }

    fn do_link(&mut self, id: Wid, ctx: &Ctx) {
        use crate::play::launcher::sys;
        match id {
            L_BUG => {
                let exit = crash_help::last_cause(&self.pkg).exit_code;
                let ini = super::package::read_ini(&super::package::root().join("options.ini"));
                let console = if ini.get("console").is_some_and(|c| c.eq_ignore_ascii_case("s")) { "Series S" } else { "Series X" };
                let report = extras::bug_report(&self.pkg, None, console, "", "", false, exit);
                if sys::copy_text(ctx.hwnd.0 as isize, &report) {
                    self.copied_at = Some(Instant::now());
                }
            }
            L_OPEN => {
                shell::open(&self.pkg, shell::Log::Play);
            }
            L_SAVES => sys::open_folder(&self.pkg.saves_dir()),
            L_PKG => sys::open_folder(&super::package::root()),
            L_OPTIONS => sys::open_text(&self.pkg.options_ini().to_string_lossy()),
            L_LOGS => {
                if let Some(d) = self.pkg.logs_dir() {
                    sys::open_folder(&d);
                }
            }
            id if id >= L_WHICH => {
                if let Some(l) = shell::Log::ALL.get((id - L_WHICH) as usize) {
                    self.select(*l);
                }
            }
            _ => {}
        }
    }

    /// Where the links and the log go for this design: (links area, log area) in body coordinates.
    fn areas(&mut self, c: &Canvas, w: i32, h: i32) -> (Rect, Rect, bool) {
        let k = c.k;
        let s = |v: f32| sc(k, v);
        let top = s(12.0);
        let link_spec = th().small();
        let lh = c.measure("Ag", &link_spec, 0, ONE).1;
        let items = self.links();
        let shell_kind = th().d.shell();
        // the links, in a row that wraps
        let gap = s(16.0);
        let place = |scene: &mut Scene, x0: i32, y0: i32, width: i32, column: bool| -> i32 {
            let (mut x, mut y) = (x0, y0);
            for (id, text) in &items {
                let selected = *id >= L_WHICH && shell::Log::ALL.get((*id - L_WHICH) as usize) == Some(&self.which);
                let tw = c.measure(text, &link_spec, 0, ONE).0 + s(2.0);
                if column {
                    // the three logs under the links, set apart a little
                    if *id == L_WHICH {
                        y += s(6.0);
                    }
                } else if x > x0 && x + tw > x0 + width {
                    x = x0;
                    y += lh + s(8.0);
                }
                // links in the link colour (they read as clickable; they underline under the mouse), the shown log in the accent
                let look = if selected { LinkLook::Accent } else { LinkLook::Blue };
                let wd = scene.put(*id, || Kind::Link { text: String::new(), look, bold: selected, pt: 8.25 }, Rect::new(x, y, tw, lh));
                wd.kind = Kind::Link { text: text.clone(), look, bold: selected, pt: 8.25 };
                if column {
                    y += lh + s(12.0);
                } else {
                    x += tw + gap;
                }
            }
            if column { y - y0 } else { y + lh - y0 }
        };
        self.scene.k = k;
        self.scene.hide_all();
        match shell_kind {
            "dashboard" => {
                let colw = items.iter().map(|(_, t)| c.measure(t, &link_spec, 0, ONE).0).max().unwrap_or(0) + s(28.0) + s(2.0);
                place(&mut self.scene, 0, top + s(2.0), colw, true);
                (Rect::new(0, top, colw, h - top), Rect::new(colw, top, w - colw, h - top), true)
            }
            "classic" => {
                // a row under the log: padding (0, 14, 0, 4)
                let rows = {
                    // measure first, then place at the bottom
                    let mut probe = Scene::new(k, th().p().surface);
                    place_probe(&mut probe, c, &items, &link_spec, w, gap, s(8.0))
                };
                let fy = h - rows - s(4.0);
                place(&mut self.scene, 0, fy, w, false);
                (Rect::new(0, fy, w, rows), Rect::new(0, top, w, (fy - s(14.0) - top).max(s(40.0))), false)
            }
            _ => {
                let rows = place(&mut self.scene, 0, top + s(2.0), w, false);
                let log_top = top + s(2.0) + rows + s(16.0);
                (Rect::new(0, top, w, rows), Rect::new(0, log_top, w, (h - log_top).max(s(40.0))), false)
            }
        }
    }
}

/// The height the links need in a wrapping row (so the classic card can put them at its foot).
fn place_probe(_s: &mut Scene, c: &Canvas, items: &[(Wid, String)], spec: &crate::ui::gdi::FontSpec, w: i32, gap: i32, row_gap: i32) -> i32 {
    let lh = c.measure("Ag", spec, 0, ONE).1;
    let (mut x, mut rows) = (0, 1);
    for (_, t) in items {
        let tw = c.measure(t, spec, 0, ONE).0 + (2.0 * c.k) as i32;
        if x > 0 && x + tw > w {
            x = 0;
            rows += 1;
        }
        x += tw + gap;
    }
    rows * lh + (rows - 1) * row_gap
}

impl CardPage for LogPage {
    fn opened(&mut self, _ctx: &Ctx) {
        self.follow = true;
        self.reload();
    }

    fn paint(&mut self, c: &Canvas, w: i32, h: i32, _ctx: &Ctx) {
        let t = th();
        let p = t.p();
        self.k = c.k;
        let (_links, log, _col) = self.areas(c, w, h);
        self.log_rect = log;
        let g = c.g;
        // the box
        g.fill_rect(log.f(), p.log_back);
        let mono = t.system("Consolas", 9.0);
        self.line_h = c.measure("Ag", &mono, 0, ONE).1;
        let pad = sc(c.k, 6.0);
        self.visible_lines = (((log.h - 2 * pad) / self.line_h.max(1)).max(1)) as usize;
        if self.follow {
            self.top = self.max_top();
        }
        self.top = self.top.min(self.max_top());
        let state = g.save();
        g.clip_rect(Rect::new(log.x, log.y, log.w, log.h));
        for (i, line) in self.lines.iter().skip(self.top).take(self.visible_lines + 1).enumerate() {
            c.text(line, &mono, Rect::new(log.x + pad, log.y + pad + i as i32 * self.line_h, log.w - 2 * pad - sc(c.k, 12.0), self.line_h), p.log_text, ONE);
        }
        g.restore(state);
        // the scroll bar
        if self.lines.len() > self.visible_lines {
            let (track, thumb) = self.bar();
            g.smooth(true);
            g.fill_path(&t.rounded(track.f(), 2.0 * c.k), p.control.with_alpha(150));
            g.fill_path(&t.rounded(thumb.f(), 2.0 * c.k), if self.drag.is_some() { p.heading } else { p.muted });
        }
        let _ = Pen::new(p.surface_line, 1.0);
        self.scene.paint(c);
    }

    fn pointer(&mut self, e: Pointer, x: i32, y: i32, ctx: &Ctx) -> bool {
        match e {
            Pointer::Move => {
                if let Some((from, start)) = self.drag {
                    let (track, thumb) = self.bar();
                    let room = (track.h - thumb.h).max(1);
                    let span = self.max_top() as i32;
                    let n = start as i32 + (y - from) * span / room;
                    self.top = n.clamp(0, span) as usize;
                    self.follow = self.top >= self.max_top();
                    return true;
                }
                self.scene.mouse_move(x, y);
                true
            }
            Pointer::Down => {
                if self.lines.len() > self.visible_lines {
                    let (track, thumb) = self.bar();
                    if Rect::new(track.x - sc(self.k, 8.0), track.y, track.w + sc(self.k, 10.0), track.h).contains(x, y) {
                        if thumb.contains(x, y) {
                            self.drag = Some((y, self.top));
                        } else {
                            let page = self.visible_lines.saturating_sub(1).max(1);
                            self.top = if y < thumb.y { self.top.saturating_sub(page) } else { (self.top + page).min(self.max_top()) };
                            self.follow = self.top >= self.max_top();
                        }
                        return true;
                    }
                }
                self.scene.mouse_down(x, y)
            }
            Pointer::Up => {
                if self.drag.take().is_some() {
                    return true;
                }
                let evs = self.scene.mouse_up(x, y);
                let any = !evs.is_empty();
                for ev in evs {
                    self.do_link(ev.id, ctx);
                }
                any
            }
        }
    }

    fn wheel(&mut self, delta: i32, x: i32, y: i32) -> bool {
        if !self.log_rect.contains(x, y) {
            return false;
        }
        let step = 3 * (delta.abs() / 120).max(1) as usize;
        self.top = if delta > 0 { self.top.saturating_sub(step) } else { (self.top + step).min(self.max_top()) };
        self.follow = self.top >= self.max_top();
        true
    }

    fn key(&mut self, vk: u16, _ctrl: bool, _shift: bool, _ctx: &Ctx) -> bool {
        let page = self.visible_lines.saturating_sub(1).max(1);
        match vk {
            0x21 => self.top = self.top.saturating_sub(page),
            0x22 => self.top = (self.top + page).min(self.max_top()),
            0x26 => self.top = self.top.saturating_sub(1),
            0x28 => self.top = (self.top + 1).min(self.max_top()),
            0x24 => self.top = 0,
            0x23 => self.top = self.max_top(),
            _ => return false,
        }
        self.follow = self.top >= self.max_top();
        true
    }

    fn tick(&mut self) -> bool {
        let mut any = self.scene.step();
        if self.polled.elapsed().as_millis() > 1000 {
            self.polled = Instant::now();
            if self.stamp() != self.seen {
                self.reload();
                any = true;
            }
            if self.copied_at.is_some_and(|t| t.elapsed().as_secs() >= 3) {
                self.copied_at = None;
                any = true;
            }
        }
        // asks for frames only while something moves; the poll runs on the window's slow timer
        any
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        if self.scene.hand_at(x, y) {
            Cursor::Hand
        } else {
            Cursor::Arrow
        }
    }
}

impl LogPage {
    fn bar(&self) -> (Rect, Rect) {
        let k = self.k;
        let r = self.log_rect;
        let track = Rect::new(r.right() - sc(k, 8.0), r.y + sc(k, 2.0), sc(k, 4.0), r.h - sc(k, 4.0));
        let total = self.lines.len().max(1);
        let th_ = ((track.h as f32 * self.visible_lines as f32 / total as f32) as i32).max(sc(k, 30.0)).min(track.h);
        let span = self.max_top().max(1);
        let ty = track.y + ((track.h - th_) as f32 * self.top as f32 / span as f32) as i32;
        (track, Rect::new(track.x, ty, track.w, th_))
    }
}

// -------------------------------------------------------------------------------------------------
// Crash
// -------------------------------------------------------------------------------------------------

const C_LAST_G: Wid = 1;
const C_LAST_LINE: Wid = 2;
const C_LAST_NAME: Wid = 3;
const C_LAST_FIX: Wid = 4;
const C_LOOK_G: Wid = 5;
const C_LOOK_NOTE: Wid = 6;
const C_CODE_S: Wid = 7;
const C_EDIT: Wid = 8;
const C_LOOK: Wid = 9;
const C_NAME: Wid = 10;
const C_FIX: Wid = 11;
const C_LINK: Wid = 12;
const C_UNKNOWN: Wid = 13;
const C_UNKLINK: Wid = 14;
const C_COMMON_G: Wid = 15;
const C_COMMON_NOTE: Wid = 16;
const C_MORE: Wid = 17;
const C_PROBLEM: Wid = 100;

pub struct CrashContent {
    pkg: Package,
    cause: crash_help::Cause,
    /// What the last look-up found: the name, the fix, and whether the table knew the code.
    pub found: Option<(String, Option<(&'static str, &'static str)>)>,
}

pub type CrashPage = ScrollPage<CrashContent>;

pub fn crash_page() -> CrashPage {
    let pkg = package();
    let mut p = ScrollPage::new(CrashContent { cause: crash_help::last_cause(&pkg), pkg, found: None });
    // the code the last run ended with is looked up already
    if let Some(code) = super::pages::take_crash_code() {
        p.content.look_up(&code, &mut p.scene);
    }
    p
}

impl CrashContent {
    /// `LookUpCrash`.
    pub fn look_up(&mut self, text: &str, scene: &mut Scene) {
        scene.set_text(C_EDIT, text);
        self.found = None;
        if text.trim().is_empty() {
            return;
        }
        self.found = Some(match crash_help::try_look_up(text) {
            Some((code, Some(e))) => (code, Some((e.name, e.fix))),
            Some((code, None)) => (code, None),
            None => (String::new(), None),
        });
    }

    fn lookup_from_box(&mut self, scene: &mut Scene) {
        let text = scene.text_of(C_EDIT);
        self.look_up(&text, scene);
    }
}

impl Content for CrashContent {
    fn opened(&mut self, _ctx: &Ctx) {
        self.cause = crash_help::last_cause(&self.pkg);
    }

    fn layout(&mut self, f: &mut Flow) {
        let t = th();
        let tr = crate::ui::lang::t;
        let p = t.p();
        // what stopped the last run (Mangrove's own: the logs say it)
        f.group(C_LAST_G, &tr("The last run"), true);
        if self.cause.is_empty() {
            f.note(C_LAST_LINE, &tr("No crash is recorded for the last run."));
            f.scene.get(C_LAST_NAME).map(|w| w.visible = false);
            f.scene.get(C_LAST_FIX).map(|w| w.visible = false);
        } else {
            let mut line = self.cause.line();
            if let Some(e) = &self.cause.error {
                line = format!("{line}\n{e}");
            }
            f.note(C_LAST_LINE, &line);
            match self.cause.entry() {
                Some(e) => {
                    f.paragraph(C_LAST_NAME, &tr(e.name), t.body_bold(), p.text, 660.0, 1.0, 6.0, 0.0);
                    f.note(C_LAST_FIX, &tr(e.fix));
                }
                None => {
                    f.scene.get(C_LAST_NAME).map(|w| w.visible = false);
                    f.scene.get(C_LAST_FIX).map(|w| w.visible = false);
                }
            }
        }
        f.group(C_LOOK_G, &tr("Look up a crash code"), false);
        f.note(C_LOOK_NOTE, &tr("Type the code the game ended with. The Library page and the Log tab show it as \"exit ...\". A number like +0x3e42541 from crashes.log works too."));
        f.section(C_CODE_S, &tr("EXIT OR ERROR CODE"));
        let look_w = pill_text_width(f.c, &tr("LOOK UP"), 9.75) + f.s(52.0);
        let gap = f.s(12.0);
        let er = f.edit(C_EDIT, 0, f.w - look_w - gap, 44.0, "", true);
        f.scene.pill(C_LOOK, &tr("LOOK UP"), true, 9.75, Rect::new(f.w - look_w, er.y, look_w, er.h));
        f.y += er.h;
        // the result
        match self.found.clone() {
            None => {
                for id in [C_NAME, C_FIX, C_LINK, C_UNKNOWN, C_UNKLINK] {
                    f.scene.get(id).map(|w| w.visible = false);
                }
            }
            Some((code, Some((name, fix)))) => {
                f.paragraph(C_NAME, &format!("{code}:  {}", tr(name)), t.body_bold(), p.text, 660.0, 1.0, 14.0, 0.0);
                f.note(C_FIX, &tr(fix));
                for id in [C_LINK, C_UNKNOWN, C_UNKLINK] {
                    f.scene.get(id).map(|w| w.visible = false);
                }
            }
            Some((_, None)) => {
                let place = tr("Mangrove issues page");
                let msg = crate::ui::lang::f("Mangrove doesn't know this error code, or it's uncommon. Please ask for help on the {0}.", &[&place]);
                f.paragraph(C_UNKNOWN, &msg, t.body(), p.body, 660.0, 1.0, 14.0, 0.0);
                f.link(C_UNKLINK, &place, LinkLook::Accent, false, 9.75, 1.0, 2.0, 8.0);
                for id in [C_NAME, C_FIX, C_LINK] {
                    f.scene.get(id).map(|w| w.visible = false);
                }
            }
        }
        f.group(C_COMMON_G, &tr("Common issues"), false);
        f.note(C_COMMON_NOTE, &tr("Problems people often run into, and what helps."));
        for (i, (problem, solution)) in crash_help::COMMON.iter().enumerate() {
            let id = C_PROBLEM + 2 * i as Wid;
            f.paragraph(id, &tr(problem), t.body_bold(), p.text, 660.0, 1.0, 16.0, 0.0);
            f.paragraph(id + 1, &tr(solution), t.body(), p.body, 660.0, 1.0, 4.0, 4.0);
        }
        f.link(C_MORE, &tr("Ask on Mangrove's GitHub issues page"), LinkLook::Accent, false, 9.75, 1.0, 20.0, 8.0);
        f.end();
    }

    fn event(&mut self, ev: Ev, _ctx: &Ctx, scene: &mut Scene) {
        match (ev.id, ev.what) {
            (C_LOOK, What::Click) | (C_EDIT, What::Enter) => self.lookup_from_box(scene),
            (C_MORE | C_UNKLINK, What::Click) => open_url(ISSUES_URL),
            (C_EDIT, What::Changed) => {}
            _ => {}
        }
    }
}

pub fn unused(_: RectF) {}
