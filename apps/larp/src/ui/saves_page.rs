// Ported from Ignition's SavesPage.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The Saves tab, the save manager: the game's saves as cards (the picture a save keeps, when it has one; its
//! name, when it was saved and its size), with Back up now, Restore (the saves from a backup), Import (an
//! exported save), Open folder, Transfer saves (copies them in from another launcher), Add (the save browser)
//! and Refresh. A card opens the save's own window (`save_window.rs`): rename, play from it, export, delete.
//! Nothing changes a save while the game runs, and every change that replaces or removes one backs every save
//! up first (`saves::safety_backup`; if that fails nothing is changed). Based on Ignition by zro (MIT).

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use super::controls::Canvas;
use super::gdi::Tf;
use super::gdip::{Color, Image, Pen, Rect, RectF};
use super::lang;
use super::mods_kit::*;
use super::page::{Cursor, PageEvent};
use super::save_window::{Outcome, SaveWindow};
use super::theme::th;
use crate::ui_logic::extras;
use crate::ui_logic::saves::{self, Place, SaveInfo};

const BACKUP: usize = 6;
const RESTORE: usize = 5;
const IMPORT: usize = 4;
const ADD: usize = 3;
const TRANSFER: usize = 2;
const OPEN: usize = 1;
const REFRESH: usize = 0;

enum Msg {
    Restore(PathBuf),
    Import(PathBuf),
    Transfer(usize),
    Replace(usize),
    Window(Outcome),
}

struct Bring {
    plan: Vec<(SaveInfo, PathBuf)>,
    clash: Vec<usize>,
    nowhere: usize,
    from: Vec<String>,
}

#[derive(Default, Clone, Copy)]
struct Lay {
    summary: Rect,
    host: Rect,
    empty: Rect,
    gw: i32,
}

pub struct SavesPage {
    list: Vec<SaveInfo>,
    pics: HashMap<String, Option<Rc<Image>>>,
    pic_wait: Vec<(String, Vec<u8>)>,
    pic_job: Option<Job<Vec<(String, Option<Vec<u8>>)>>>,
    load: Option<Job<Vec<SaveInfo>>>,
    load_note: Option<String>,
    backup_job: Option<Job<Result<Option<PathBuf>, String>>>,
    places_job: Option<Job<Vec<Place>>>,
    places: Vec<Place>,
    bring: Option<Bring>,
    buttons: Vec<Pill>,
    summary: String,
    empty: String,
    scroll: Scroll,
    hot: Option<usize>,
    tip: Option<usize>,
    inbox: Inbox<Msg>,
    lay: Lay,
    k: f32,
    pub origin: (i32, i32),
    loaded_once: bool,
}

/// The title a card shows: without a leading "(Autosave)".
pub fn clean_title(s: &SaveInfo) -> String {
    let t = s.title();
    let rest = t.strip_prefix("(Autosave)").or_else(|| t.get(..10).filter(|p| p.eq_ignore_ascii_case("(Autosave)")).map(|_| &t[10..])).map(str::trim);
    match rest {
        Some(r) if !r.is_empty() => r.to_owned(),
        _ => t,
    }
}

/// Where a card goes: columns of at least 240 wide (the original's `SaveCards`).
pub fn card_grid(k: f32, w: i32) -> (i32, i32, i32, i32) {
    let gap = (16.0 * k) as i32;
    let cols = ((w + gap) / ((240.0 * k) as i32 + gap)).max(1);
    let cw = (w - (cols - 1) * gap) / cols;
    (cols, cw, cw * 9 / 16 + (70.0 * k) as i32, gap)
}

pub fn cards_height(k: f32, w: i32, n: usize) -> i32 {
    if n == 0 {
        return 0;
    }
    let (cols, _, ch, gap) = card_grid(k, w);
    (n as i32 + cols - 1) / cols * (ch + gap) - gap
}

impl SavesPage {
    pub fn new() -> SavesPage {
        let mk = |t: &str, p: bool| Pill::new(&lang::t(t), p, 9.75);
        let mut p = SavesPage {
            list: Vec::new(),
            pics: HashMap::new(),
            pic_wait: Vec::new(),
            pic_job: None,
            load: None,
            load_note: None,
            backup_job: None,
            places_job: None,
            places: Vec::new(),
            bring: None,
            buttons: vec![mk("Refresh", false), mk("Open folder", false), mk("Other launcher…", false), mk("Get saves…", false), mk("Import a save…", false), mk("Restore backup…", false), mk("Back up now", true)],
            summary: String::new(),
            empty: lang::t("Looking for saves…"),
            scroll: Scroll::default(),
            hot: None,
            tip: None,
            inbox: inbox(),
            lay: Lay::default(),
            k: 1.0,
            origin: (0, 0),
            loaded_once: false,
        };
        p.reload(None);
        p
    }

    pub fn opened(&mut self) {
        self.reload(None);
    }

    /// What a toolbar button does, shown in the summary's place while the pointer is on it (the buttons
    /// that bring saves in differ by where the saves come from).
    fn button_tip(i: usize) -> String {
        lang::t(match i {
            BACKUP => "Saves all your saves into one zip in the backups folder.",
            RESTORE => "Puts back every save from a backup zip that Back up now made.",
            IMPORT => "Adds a save you were sent as a zip file.",
            ADD => "Download ready-made saves from the catalogue.",
            TRANSFER => "Copies your saves from another launcher on this PC. The originals stay where they are.",
            OPEN => "Shows the saves folder in Explorer.",
            _ => "Looks for saves again.",
        })
    }

    /// The summary line, or the tip of the button under the pointer.
    fn shown(&self) -> String {
        match self.tip {
            Some(i) => Self::button_tip(i),
            None => self.summary.clone(),
        }
    }

    fn say(&mut self, text: &str) {
        self.summary = text.to_owned();
    }

    fn refused(&mut self) -> bool {
        if !game_running() {
            return false;
        }
        self.say(&lang::t("Close the game first, because it may write the save while it runs."));
        true
    }

    // ------------------------------------------------------------------------------ work

    /// The saves as they are now (read off the window's thread).
    pub fn reload(&mut self, note: Option<String>) {
        if self.load.is_some() {
            return;
        }
        self.buttons[REFRESH].enabled = false;
        self.load_note = note;
        let pkg = package();
        self.load = Some(Job::spawn(move || saves::find(&pkg)));
    }

    fn loaded(&mut self, list: Vec<SaveInfo>) {
        self.buttons[REFRESH].enabled = true;
        self.loaded_once = true;
        let n = list.len();
        let count = if n == 1 { lang::t("1 save") } else { lang::f("{0} saves", &[&n]) };
        let top = list.first().filter(|s| s.percent >= 0).map(|s| format!("  ·  {} ({}%)", s.title(), s.percent)).unwrap_or_default();
        let total: u64 = list.iter().map(|s| s.save.size).sum();
        self.summary = self.load_note.take().unwrap_or_else(|| if n == 0 { String::new() } else { format!("{count}  ·  {}{top}", extras::size(total)) });
        self.empty = if n > 0 { String::new() } else { lang::t("No saves yet. They show here once the game has saved. Have saves from another launcher? Use Other launcher.") };
        // the pictures the saves keep, read off the thread, decoded one by one in `step`
        let todo: Vec<SaveInfo> = list.iter().filter(|s| !self.pics.contains_key(&key(s))).cloned().collect();
        self.list = list;
        self.scroll.offset = self.scroll.offset.min(self.scroll.max());
        if !todo.is_empty() && self.pic_job.is_none() {
            for s in &todo {
                self.pics.insert(key(s), None);
            }
            let thumbs = super::art::dir().join("thumbs");
            self.pic_job = Some(Job::spawn(move || todo.iter().map(|s| (key(s), picture_bytes(s, &thumbs))).collect()));
        }
    }

    fn back_up(&mut self) {
        if self.backup_job.is_some() {
            return;
        }
        self.buttons[BACKUP].enabled = false;
        let pkg = package();
        self.backup_job = Some(Job::spawn(move || extras::backup_saves(&pkg)));
    }

    fn restore(&mut self) {
        if self.refused() {
            return;
        }
        let Some(file) = pick_zip_open(&lang::t("Restore saves from a backup")) else { return };
        let Some(text) = self.replace_text(&file, true) else { return };
        let inb = self.inbox.clone();
        confirm(
            &lang::t("Restore saves"),
            &text,
            &[&lang::t("Cancel"), &lang::t("Restore")],
            1,
            0,
            move |i| {
                if i == 1 {
                    inb.borrow_mut().push(Msg::Restore(file));
                }
            },
        );
    }

    fn do_restore(&mut self, file: PathBuf) {
        if self.refused() {
            return;
        }
        let pkg = package();
        let r = saves::safety_backup(&pkg.saves_dir(), &pkg.backups_dir(), "restore").and_then(|_| saves::restore(&file, &pkg.saves_dir()));
        match r {
            Ok(n) => self.say(&lang::f("Restored {0} saves.", &[&n])),
            Err(e) => self.say(&format!("{} {e}", lang::t("Couldn't restore the saves:"))),
        }
        self.reload(self.summary_note());
    }

    fn import(&mut self) {
        if self.refused() {
            return;
        }
        let Some(file) = pick_zip_open(&lang::t("Import a save")) else { return };
        let Some(text) = self.replace_text(&file, false) else { return };
        let inb = self.inbox.clone();
        confirm(
            &lang::t("Replace saves?"),
            &text,
            &[&lang::t("Cancel"), &lang::t("Import")],
            1,
            0,
            move |i| {
                if i == 1 {
                    inb.borrow_mut().push(Msg::Import(file));
                }
            },
        );
    }

    /// The confirmation of a restore or an import, naming the saves of this PC it replaces (read from the
    /// zip, nothing written); `None` when the zip would be refused (the page says why).
    fn replace_text(&mut self, file: &std::path::Path, restore: bool) -> Option<String> {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (n, names) = match saves::would_replace(file, &package().saves_dir(), restore) {
            Ok(r) => r,
            Err(e) => {
                self.say(&format!("{} {e}", lang::t(if restore { "Couldn't restore the saves:" } else { "Couldn't import:" })));
                return None;
            }
        };
        Some(replace_text(&name, n, &names, restore))
    }

    fn do_import(&mut self, file: PathBuf) {
        if self.refused() {
            return;
        }
        let pkg = package();
        let r = saves::safety_backup(&pkg.saves_dir(), &pkg.backups_dir(), "import").and_then(|_| saves::import(&file, &pkg.saves_dir()));
        match r {
            Ok(1) => self.say(&lang::t("Imported 1 save.")),
            Ok(n) => self.say(&lang::f("Imported {0} saves.", &[&n])),
            Err(e) => self.say(&format!("{} {e}", lang::t("Couldn't import:"))),
        }
        self.reload(self.summary_note());
    }

    /// What the summary said after an action, kept through the reload that follows it.
    fn summary_note(&self) -> Option<String> {
        (!self.summary.is_empty()).then(|| self.summary.clone())
    }

    fn transfer(&mut self) {
        if self.refused() || self.places_job.is_some() {
            return;
        }
        self.buttons[TRANSFER].enabled = false;
        self.say(&lang::t("Looking for saves from other launchers…"));
        let pkg = package();
        self.places_job = Some(Job::spawn(move || saves::other_places(&pkg)));
    }

    fn places_found(&mut self, found: Vec<Place>) {
        self.buttons[TRANSFER].enabled = true;
        if found.is_empty() {
            self.pick_place(true);
            return;
        }
        let list = found.iter().map(|p| format!("•  {}: {}", p.name, if p.saves.len() == 1 { lang::t("1 save") } else { lang::f("{0} saves", &[&p.saves.len()]) })).collect::<Vec<_>>().join("\n");
        self.places = found;
        let inb = self.inbox.clone();
        confirm(
            &lang::t("Transfer saves"),
            &lang::f("Saves from another launcher:\n{0}\n\nTransfer copies them here and leaves the originals where they are. If your other launcher keeps them somewhere else, pick its folder.", &[&list]),
            &[&lang::t("Cancel"), &lang::t("Pick a folder…"), &lang::t("Transfer")],
            2,
            0,
            move |i| inb.borrow_mut().push(Msg::Transfer(i)),
        );
    }

    fn pick_place(&mut self, none_found: bool) {
        let t = if none_found {
            lang::t("Mangrove found no saves from other launchers in the usual places. Pick the other launcher's folder, or the folder its saves are in.")
        } else {
            lang::t("The other launcher's folder, or the folder its saves are in")
        };
        let Some(folder) = pick_folder(&t) else {
            self.reload(None);
            return;
        };
        let pkg = package();
        if saves::same(&folder, &pkg.data) || saves::same(&folder, &pkg.root) {
            self.say(&lang::t("Those are the saves this launcher already has."));
            return;
        }
        match saves::place_in(&folder) {
            None => self.say(&lang::t("No saves in that folder.")),
            Some(place) if saves::same(&place.dir, &pkg.data) => {
                let _ = place;
                self.say(&lang::t("Those are the saves this launcher already has."));
            }
            Some(place) => self.bring_in(vec![place]),
        }
    }

    fn bring_in(&mut self, places: Vec<Place>) {
        if self.refused() {
            return;
        }
        let pkg = package();
        // where each one goes; when two places hold the same save, the newer one
        let mut plan: Vec<(SaveInfo, PathBuf)> = Vec::new();
        let mut nowhere = 0;
        for s in places.iter().flat_map(|p| p.saves.iter()) {
            let Some(dest) = saves::destination(&pkg, s) else {
                nowhere += 1;
                continue;
            };
            let target = dest.join(s.folder_name());
            match plan.iter().position(|(o, d)| d.join(o.folder_name()).to_string_lossy().eq_ignore_ascii_case(&target.to_string_lossy())) {
                Some(i) if plan[i].0.modified() < s.modified() => plan[i] = (s.clone(), dest),
                Some(_) => {}
                None => plan.push((s.clone(), dest)),
            }
        }
        if plan.is_empty() {
            self.say(&lang::t("The game keeps saves in more than one place, so Mangrove can't tell where to put it. Use Open folder to copy it in."));
            return;
        }
        let clash: Vec<usize> = (0..plan.len()).filter(|&i| plan[i].1.join(plan[i].0.folder_name()).exists()).collect();
        let from = places.iter().map(|p| p.dir.display().to_string()).collect();
        if clash.is_empty() {
            self.finish_bring(Bring { plan, clash, nowhere, from });
            return;
        }
        let names = clash.iter().map(|&i| plan[i].0.title()).collect::<Vec<_>>().join(", ");
        let n = clash.len();
        self.bring = Some(Bring { plan, clash, nowhere, from });
        let inb = self.inbox.clone();
        confirm(
            &lang::t("Replace saves?"),
            &lang::f("You already have {0} of these saves here: {1}. Replace them with the other launcher's copies? Mangrove backs up every save first.", &[&n, &names]),
            &[&lang::t("Cancel"), &lang::t("Keep mine"), &lang::t("Replace")],
            2,
            0,
            move |i| inb.borrow_mut().push(Msg::Replace(i)),
        );
    }

    fn finish_bring(&mut self, mut b: Bring) {
        let pkg = package();
        if b.plan.iter().any(|(s, d)| d.join(s.folder_name()).exists()) {
            if let Err(e) = saves::safety_backup(&pkg.saves_dir(), &pkg.backups_dir(), "transfer") {
                self.say(&format!("{} {e}", lang::t("Couldn't back up:")));
                return;
            }
        }
        let (mut done, mut failed) = (0, 0);
        for (s, dest) in b.plan.drain(..) {
            match saves::copy_in(&s, &dest) {
                Ok(()) => done += 1,
                Err(_) => failed += 1,
            }
        }
        let mut note = if done == 1 { lang::t("Transferred 1 save.") } else { lang::f("Transferred {0} saves.", &[&done]) };
        if failed + b.nowhere > 0 {
            note.push_str("  ");
            note.push_str(&lang::f("Mangrove couldn't copy {0}.", &[&(failed + b.nowhere)]));
        }
        let _ = b.from;
        self.reload(Some(note));
    }

    fn manage(&mut self, i: usize) {
        let Some(s) = self.list.get(i).cloned() else { return };
        let pic = self.pics.get(&key(&s)).cloned().flatten();
        let inb = self.inbox.clone();
        open(Box::new(SaveWindow::new(s, pic, Box::new(move |o| inb.borrow_mut().push(Msg::Window(o))))));
    }

    // ------------------------------------------------------------------------------ layout and paint

    fn arrange(&mut self, c: &Canvas, w: i32, h: i32) {
        let k = c.k;
        self.k = k;
        let sv = |v: f32| (v * k).round() as i32;
        let t = th();
        for b in &mut self.buttons {
            small_button(c, b);
        }
        let bh = self.buttons[BACKUP].r.h;
        let gap = sv(10.0);
        let total: i32 = self.buttons.iter().map(|b| b.r.w).sum::<i32>() + gap * (self.buttons.len() as i32 - 1);
        let two = total > w;
        let (mut x, mut y) = (w, if two { bh + gap } else { 0 });
        for i in 0..self.buttons.len() {
            if two && i == 3 {
                x = w;
                y = 0;
            }
            x -= self.buttons[i].r.w;
            self.buttons[i].r.x = x;
            self.buttons[i].r.y = y;
            x -= gap;
        }
        let buttons_bottom = if two { 2 * bh + gap } else { bh };
        let bf = t.body_bold();
        let shown = self.shown();
        let (sw, sh) = measure(c, &shown, &bf);
        let top;
        if sw <= x - gap {
            self.lay.summary = Rect::new(0, (bh - sh) / 2, sw + 4, sh + 2);
            top = buttons_bottom + sv(16.0);
        } else {
            let hh = measure_wrap(c, &shown, &bf, w);
            self.lay.summary = Rect::new(0, buttons_bottom + sv(12.0), w, hh + 2);
            top = if shown.is_empty() { buttons_bottom + sv(16.0) } else { self.lay.summary.bottom() + sv(14.0) };
        }
        let host = Rect::new(0, top, w, (h - top).max(sv(60.0)));
        let needed = cards_height(k, host.w, self.list.len());
        let gw = host.w - if needed > host.h { Scroll::width(k) } else { 0 };
        self.lay.gw = gw.max(sv(200.0));
        self.lay.host = host;
        self.scroll.set(cards_height(k, self.lay.gw, self.list.len()), host.h);
        self.lay.empty = Rect::new(0, top + sv(4.0), w, sv(60.0));
    }

    pub fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        self.arrange(c, w, h);
        let t = th();
        let p = t.p();
        let l = self.lay;
        c.text(&self.shown(), &t.body_bold(), l.summary, p.body, if l.summary.w >= w { WRAP_FREE } else { NOPAD | Tf::SINGLE_LINE });
        for b in &self.buttons {
            b.paint(c);
        }
        let cl = clip(c, l.host);
        at(c, l.host.x, l.host.y - self.scroll.offset, |c| self.paint_cards(c, l.gw));
        unclip(c, cl);
        if self.scroll.needed() {
            self.scroll.paint(c, Rect::new(l.host.right() - Scroll::width(c.k), l.host.y, Scroll::width(c.k), l.host.h));
        }
        if !self.empty.is_empty() {
            c.text(&self.empty, &t.body(), l.empty, p.body, WRAP_FREE);
        }
    }

    fn card_rect(&self, k: f32, w: i32, i: usize) -> Rect {
        let (cols, cw, ch, gap) = card_grid(k, w);
        Rect::new(i as i32 % cols * (cw + gap), i as i32 / cols * (ch + gap), cw, ch)
    }

    fn paint_cards(&self, c: &Canvas, w: i32) {
        let t = th();
        let p = t.p();
        let k = c.k;
        let (title, small) = (t.body_bold(), t.small());
        let bf = t.pick("Text Bold", 7.5);
        let (view_top, view_h) = (self.scroll.offset, self.lay.host.h);
        c.g.smooth(true);
        for (i, s) in self.list.iter().enumerate() {
            let r = self.card_rect(k, w, i);
            if r.y > view_top + view_h || r.bottom() < view_top {
                continue;
            }
            let hot = self.hot == Some(i);
            let fill = if hot { p.control_hover } else { p.control };
            let cardf = RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0);
            rrect(c, cardf, 8.0 * k, Some(fill), None);
            let pic = Rect::new((r.x as f32 + 8.0 * k) as i32, (r.y as f32 + 8.0 * k) as i32, (r.w as f32 - 16.0 * k) as i32, ((r.w as f32 - 16.0 * k) * 9.0 / 16.0) as i32);
            match self.pics.get(&key(s)).and_then(|x| x.as_ref()) {
                Some(img) => draw_art(c, Some(img), pic.f(), 6.0 * k, fill, false),
                None => {
                    rrect(c, pic.f(), 6.0 * k, Some(p.surface), None);
                    c.text("\u{E74E}", &t.mdl2(30.0), pic, p.label, CENTER);
                }
            }
            let (tx, ty, tw) = ((r.x as f32 + 10.0 * k) as i32, (pic.bottom() as f32 + 9.0 * k) as i32, (r.w as f32 - 20.0 * k) as i32);
            let th_ = measure(c, "Xg", &title).1;
            let mut title_w = tw;
            if s.percent >= 0 {
                let pct = format!("{}%", s.percent);
                let ps = measure(c, &pct, &bf);
                let pw = ps.0 as f32 + 12.0 * k;
                let ph = (ps.1 as f32 + 5.0 * k).max(th_ as f32 - 2.0 * k);
                let pr = RectF::new(r.right() as f32 - 10.0 * k - pw, ty as f32 + (th_ as f32 - ph) / 2.0, pw, ph);
                badge(c, &pct, &bf, pr, Color::argb(42, p.accent.r, p.accent.g, p.accent.b), Some(Color::argb(140, p.accent.r, p.accent.g, p.accent.b)), p.accent, 5.0 * k);
                title_w = ((pr.x - tx as f32 - 6.0 * k) as i32).max(40);
            }
            let ct = clean_title(s);
            c.text(&ct, &title, Rect::new(tx, ty, title_w, th_ + 2), p.heading, LINE);
            let sh = measure(c, "Xg", &small).1;
            let ry = ty + th_ + (5.0 * k) as i32;
            let mut sub_x = tx;
            if s.mission.as_ref().is_some_and(|m| !m.trim().is_empty()) {
                let kind = th().case(&if s.is_autosave { lang::t("Autosave") } else { lang::t("Manual") });
                let ks = measure(c, &kind, &bf);
                let kw = ks.0 as f32 + 11.0 * k;
                let kh = (ks.1 as f32 + 4.0 * k).max(sh as f32);
                let kr = RectF::new(tx as f32, ry as f32 + (sh as f32 - kh) / 2.0, kw, kh);
                if s.is_autosave {
                    badge(c, &kind, &bf, kr, Color::argb(42, p.accent.r, p.accent.g, p.accent.b), Some(Color::argb(140, p.accent.r, p.accent.g, p.accent.b)), p.accent, 4.0 * k);
                } else {
                    badge(c, &kind, &bf, kr, p.surface, Some(p.control_line), p.label, 4.0 * k);
                }
                sub_x = (kr.x + kr.w + 6.0 * k) as i32;
            }
            let slot = if !s.save.name.is_empty() && !ct.eq_ignore_ascii_case(&s.save.name) { format!("{} · ", s.save.name) } else { String::new() };
            let sub = format!("{slot}{} · {}", date_text(s.modified()), extras::size(s.save.size));
            let sw = ((r.right() as f32 - 10.0 * k) as i32 - sub_x).max(20);
            c.text(&sub, &small, Rect::new(sub_x, ry, sw, sh + 2), p.label, LINE);
            c.g.smooth(true);
            let path = super::gdip::Path::rounded_exact(cardf, 8.0 * k);
            c.g.draw_path(&path, Pen::new(if hot { p.accent } else { p.surface_line }, 1.0));
        }
    }

    // ------------------------------------------------------------------------------ input

    pub fn step(&mut self) -> bool {
        let mut any = false;
        for b in &mut self.buttons {
            any |= b.step();
        }
        if let Some(r) = self.load.as_ref().and_then(Job::take) {
            self.load = None;
            self.loaded(r);
        }
        if let Some(r) = self.backup_job.as_ref().and_then(Job::take) {
            self.backup_job = None;
            self.buttons[BACKUP].enabled = true;
            match r {
                Err(e) => self.say(&format!("{} {e}", lang::t("Couldn't back up:"))),
                Ok(None) => self.say(&lang::t("Nothing to back up yet.")),
                Ok(Some(z)) => self.say(&lang::f("Backed up to {0}", &[&format!("backups\\{}", z.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())])),
            }
        }
        if let Some(r) = self.places_job.as_ref().and_then(Job::take) {
            self.places_job = None;
            self.places_found(r);
        }
        if let Some(r) = self.pic_job.as_ref().and_then(Job::take) {
            self.pic_job = None;
            self.pic_wait = r.into_iter().filter_map(|(k, b)| b.map(|b| (k, b))).collect();
        }
        // a couple of pictures a frame
        for _ in 0..2 {
            let Some((k, bytes)) = self.pic_wait.pop() else { break };
            self.pics.insert(k, decode_bytes(&bytes, 640).map(Rc::new));
            any = true;
        }
        let msgs: Vec<Msg> = std::mem::take(&mut *self.inbox.borrow_mut());
        for m in msgs {
            match m {
                Msg::Restore(f) => self.do_restore(f),
                Msg::Import(f) => self.do_import(f),
                Msg::Transfer(1) => self.pick_place(false),
                Msg::Transfer(2) => {
                    let p = std::mem::take(&mut self.places);
                    self.bring_in(p);
                }
                Msg::Transfer(_) => self.reload(None),
                Msg::Replace(0) => {
                    self.bring = None;
                    self.reload(None);
                }
                Msg::Replace(pick) => {
                    if let Some(mut b) = self.bring.take() {
                        if pick == 1 {
                            let drop: Vec<usize> = b.clash.clone();
                            let mut i = 0;
                            b.plan.retain(|_| {
                                i += 1;
                                !drop.contains(&(i - 1))
                            });
                        }
                        self.finish_bring(b);
                    }
                }
                Msg::Window(o) => {
                    if o != Outcome::None {
                        self.reload(None);
                        if o == Outcome::Play {
                            signal("play");
                        }
                    }
                }
            }
        }
        if take_signal("saves") {
            self.reload(None);
        }
        any || self.load.is_some() || self.backup_job.is_some() || self.places_job.is_some() || self.pic_job.is_some() || !self.pic_wait.is_empty()
    }

    pub fn cursor(&self, x: i32, y: i32) -> Cursor {
        let (lx, ly) = (x - self.origin.0, y - self.origin.1);
        if self.hot.is_some() || self.buttons.iter().any(|b| b.contains(lx, ly) && b.enabled) { Cursor::Hand } else { Cursor::Arrow }
    }

    pub fn event(&mut self, e: &PageEvent) -> bool {
        let (ox, oy) = self.origin;
        let l = self.lay;
        let k = self.k;
        match *e {
            PageEvent::Move(x, y) => {
                let (lx, ly) = (x - ox, y - oy);
                if self.scroll.dragging() {
                    self.scroll.drag_to(ly - l.host.y, l.host.h);
                    return true;
                }
                self.hover(lx, ly);
                false
            }
            PageEvent::Leave => {
                self.hover(-1000, -1000);
                false
            }
            PageEvent::Down(x, y) => {
                let (lx, ly) = (x - ox, y - oy);
                if self.scroll.needed() && l.host.contains(lx, ly) && lx >= l.host.right() - Scroll::width(k) {
                    self.scroll.press(ly - l.host.y, l.host.h);
                    return true;
                }
                false
            }
            PageEvent::Up(x, y) => {
                let (lx, ly) = (x - ox, y - oy);
                if self.scroll.release() {
                    return true;
                }
                if let Some(i) = (0..self.buttons.len()).find(|&i| self.buttons[i].contains(lx, ly) && self.buttons[i].enabled) {
                    self.press(i);
                    return true;
                }
                if let Some(i) = self.hot {
                    if l.host.contains(lx, ly) {
                        self.manage(i);
                        return true;
                    }
                }
                false
            }
            PageEvent::Wheel(x, y, d) => {
                let (lx, ly) = (x - ox, y - oy);
                if !l.host.contains(lx, ly) {
                    return false;
                }
                self.scroll.wheel(d, k);
                self.hover(lx, ly);
                true
            }
            _ => false,
        }
    }

    fn press(&mut self, i: usize) {
        match i {
            BACKUP => self.back_up(),
            RESTORE => self.restore(),
            IMPORT => self.import(),
            TRANSFER => self.transfer(),
            ADD => open(Box::new(super::save_browser::SaveBrowser::new())),
            OPEN => {
                let pkg = package();
                let d = if pkg.data.is_dir() { pkg.data.clone() } else { pkg.root.clone() };
                crate::play::launcher::sys::open_folder(&d);
            }
            _ => self.reload(None),
        }
    }

    fn hover(&mut self, lx: i32, ly: i32) {
        self.tip = None;
        for (i, b) in self.buttons.iter_mut().enumerate() {
            let on = b.contains(lx, ly) && b.enabled;
            b.set_hover(on);
            if on {
                self.tip = Some(i);
            }
        }
        let l = self.lay;
        self.hot = None;
        if l.host.contains(lx, ly) && lx < l.host.x + l.gw {
            let (cx, cy) = (lx - l.host.x, ly - l.host.y + self.scroll.offset);
            self.hot = (0..self.list.len()).find(|&i| self.card_rect(self.k, l.gw, i).contains(cx, cy));
        }
    }
}

fn key(s: &SaveInfo) -> String {
    s.save.version.to_string_lossy().into_owned()
}

/// The picture of a save: the mission's picture in the art folder when there is one, else the one the
/// save keeps inside itself.
fn picture_bytes(s: &SaveInfo, thumbs: &std::path::Path) -> Option<Vec<u8>> {
    if let Some(f) = saves::mission_thumb_file(s) {
        if let Ok(b) = std::fs::read(thumbs.join(f)) {
            return Some(b);
        }
    }
    saves::picture(s)
}

/// A small label in a rounded box (`DrawBadgePill`).
pub fn badge(c: &Canvas, text: &str, font: &super::gdi::FontSpec, r: RectF, back: Color, border: Option<Color>, fore: Color, radius: f32) {
    rrect(c, r, radius, Some(back), border.map(|b| Pen::new(b, 1.0)));
    c.text(text, font, Rect::new(r.x.round() as i32, r.y.round() as i32, r.w.round() as i32, r.h.round() as i32), fore, Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::END_ELLIPSIS.0 | Tf::SINGLE_LINE.0));
}

impl SavesPage {
    /// Test and screenshot commands: `wait` (until the saves and their pictures are in), `window` (the first
    /// save's window), `browser`.
    pub fn script(&mut self, cmd: &str) {
        match cmd {
            "wait" => {
                for _ in 0..300 {
                    self.step();
                    if self.load.is_none() && self.pic_job.is_none() && self.pic_wait.is_empty() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            // the page as it is with no saves at all
            "empty" => {
                self.script("wait");
                self.loaded(Vec::new());
            }
            "window" => self.manage(0),
            "browser" => open(Box::new(super::save_browser::SaveBrowser::new())),
            "restore" => {
                let inb = self.inbox.clone();
                confirm(
                    &lang::t("Restore saves"),
                    &replace_text("saves-20261211-140000.zip", 2, &["Mission 3: The bank".to_owned(), "Free roam".to_owned()], true),
                    &[&lang::t("Cancel"), &lang::t("Restore")],
                    1,
                    0,
                    move |_| inb.borrow_mut().clear(),
                );
            }
            _ => {}
        }
    }
}

/// "Put back the 2 saves from x.zip? They replace these saves of yours: A, B. ..." (the first eight
/// names, then how many more).
fn replace_text(zip: &str, n: usize, names: &[String], restore: bool) -> String {
    let ask = if restore { lang::f("Put back the {0} saves from {1}?", &[&n, &zip]) } else { lang::f("Put in the {0} saves from {1}?", &[&n, &zip]) };
    let what = if names.is_empty() {
        lang::t("None of your saves has the same name, so none is replaced.")
    } else {
        let mut list = names.iter().take(8).map(|s| format!("\u{201c}{s}\u{201d}")).collect::<Vec<_>>().join(", ");
        if names.len() > 8 {
            list = lang::f("{0} and {1} more", &[&list, &(names.len() - 8)]);
        }
        lang::f("They replace these saves of yours: {0}.", &[&list])
    };
    let rest = if restore { lang::t("Saves made since then stay. Mangrove backs up every save first.") } else { lang::t("Mangrove backs up every save first.") };
    format!("{ask} {what} {rest}")
}

/// The Saves tab as the window sees it.
pub struct SavesView(pub SavesPage);

impl SavesView {
    pub fn new() -> SavesView {
        SavesView(SavesPage::new())
    }
}

impl super::page::PageView for SavesView {
    fn script(&mut self, cmd: &str) {
        self.0.script(cmd);
    }
    fn paint(&mut self, c: &Canvas, body: Rect) {
        self.0.origin = (c.ox + body.x, c.oy + body.y);
        at(c, body.x, body.y, |c| self.0.paint(c, body.w, body.h));
    }
    fn event(&mut self, e: &PageEvent) -> bool {
        self.0.event(e)
    }
    fn step(&mut self) -> bool {
        self.0.step()
    }
    fn opened(&mut self) {
        self.0.opened();
    }
    fn cursor(&self, x: i32, y: i32) -> Cursor {
        self.0.cursor(x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::{Package, temp};

    fn fixture(tag: &str, names: &[(&str, &str)]) -> (PathBuf, Package) {
        let d = temp(&format!("savespage-{tag}"));
        let pkg = Package::with(&d, None, &d.join("data"));
        for (name, display) in names {
            let folder = pkg.saves_dir().join(saves::folder_name_of(name));
            let v = folder.join("v1");
            std::fs::create_dir_all(&v).unwrap();
            std::fs::write(v.join("0"), vec![1u8; 1024]).unwrap();
            std::fs::write(v.join("manifest"), crate::play::launcher::saves::manifest(name, display, &["0".to_owned()])).unwrap();
        }
        (d, pkg)
    }

    #[test]
    fn the_autosave_prefix_leaves_the_card_title() {
        let (d, pkg) = fixture("title", &[("slot1", "(Autosave) The bank"), ("slot2", "Free roam"), ("slot3", "(Autosave)")]);
        let list = saves::find(&pkg);
        let title = |n: &str| clean_title(list.iter().find(|s| s.save.name == n).unwrap());
        assert_eq!(title("slot1"), "The bank");
        assert_eq!(title("slot2"), "Free roam");
        assert_eq!(title("slot3"), "(Autosave)");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn cards_fill_columns_of_at_least_240() {
        assert_eq!(card_grid(1.0, 1000).0, 3);
        assert_eq!(card_grid(1.0, 239).0, 1);
        let (cols, cw, ch, gap) = card_grid(1.0, 1000);
        assert_eq!(cols * cw + (cols - 1) * gap, 1000 - (1000 - (cols * cw + (cols - 1) * gap)));
        assert_eq!(ch, cw * 9 / 16 + 70);
        assert_eq!(cards_height(1.0, 1000, 0), 0);
        assert_eq!(cards_height(1.0, 1000, 4), 2 * (ch + gap) - gap);
    }

    #[test]
    fn restore_puts_back_after_a_safety_backup_and_import_refuses_a_bad_zip() {
        let (d, pkg) = fixture("restore", &[("slot1", "One")]);
        let z = d.join("b.zip");
        saves::backup(&pkg, &z).unwrap();
        std::fs::remove_dir_all(pkg.saves_dir().join(saves::folder_name_of("slot1"))).unwrap();
        set_package(Some(pkg.clone()));
        set_game_running(Some(false));
        let mut p = SavesPage::new();
        p.do_restore(z);
        assert!(p.summary.contains("Restored 1"), "{}", p.summary);
        assert_eq!(saves::find(&pkg).len(), 1);
        let bad = d.join("bad.zip");
        std::fs::write(&bad, b"not a zip").unwrap();
        p.do_import(bad);
        assert!(p.summary.contains("Couldn't import"), "{}", p.summary);
        set_game_running(Some(true));
        p.do_restore(d.join("b.zip"));
        assert!(p.summary.contains("Close the game first"));
        set_game_running(None);
        set_package(None);
        let _ = std::fs::remove_dir_all(d);
    }
}
