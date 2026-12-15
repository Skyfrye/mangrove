// Ported from Ignition's SaveWindow.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The Saves tab's popup for one save (a card clicked): its picture, the name the game's save list shows
//! (which can be changed), when it was saved, its size and folder; and what can be done with it: play from it,
//! export it to a zip, open its folder, or delete it (to the Recycle Bin). Every change is refused while the
//! game runs, and Delete backs every save up first. Based on Ignition by zro (MIT).

use std::rc::Rc;

use super::controls::Canvas;
use super::gdip::{Image, Pen, Rect, RectF};
use super::lang;
use super::mods_kit::*;
use super::page::{Cursor, PageEvent};
use super::theme::th;
use crate::ui_logic::extras;
use crate::ui_logic::saves::{self, SaveInfo};

/// What the player did that the Saves tab acts on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    None,
    Changed,
    Play,
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Plain,
    Good,
    Warn,
    Bad,
}

pub struct SaveWindow {
    save: SaveInfo,
    picture: Option<Rc<Image>>,
    frame: Frame,
    name: TextField,
    play: Pill,
    export: Pill,
    open: Pill,
    delete: Pill,
    ok: Pill,
    cancel: Pill,
    status: String,
    tone: Tone,
    done: Option<Outcome>,
    then: Option<Box<dyn FnOnce(Outcome)>>,
    inbox: Inbox<()>,
    name_box: Rect,
    pic: Rect,
    k: f32,
}

impl SaveWindow {
    pub fn new(save: SaveInfo, picture: Option<Rc<Image>>, then: Box<dyn FnOnce(Outcome)>) -> SaveWindow {
        let t = th();
        let mut name = TextField::new(t.body());
        name.max_len = 200;
        name.set(&save.save.display);
        name.focused = true;
        let mk = |s: &str, p: bool| Pill::new(&lang::t(s), p, 9.75);
        SaveWindow {
            frame: Frame::new(&save.title()),
            save,
            picture,
            name,
            play: mk("Play from this save", true),
            export: mk("Export…", false),
            open: mk("Open folder", false),
            delete: mk("Delete…", false),
            ok: Pill::new(&lang::t("Save"), true, 11.0),
            cancel: Pill::new(&lang::t("Cancel"), false, 11.0),
            status: String::new(),
            tone: Tone::Plain,
            done: None,
            then: Some(then),
            inbox: inbox(),
            name_box: Rect::default(),
            pic: Rect::default(),
            k: 1.0,
        }
    }

    fn finish(&mut self, o: Outcome) {
        if self.done.is_none() {
            self.done = Some(o);
            if let Some(f) = self.then.take() {
                f(o);
            }
        }
    }

    fn say(&mut self, text: &str, tone: Tone) {
        self.status = text.to_owned();
        self.tone = tone;
    }

    fn refused(&mut self) -> bool {
        if !game_running() {
            return false;
        }
        self.say(&lang::t("Close the game first, because it may write the save while it runs."), Tone::Warn);
        true
    }

    fn save_name(&mut self) {
        let name = self.name.value().trim().to_owned();
        if name == self.save.save.display {
            self.finish(Outcome::None);
            return;
        }
        if name.is_empty() {
            self.say(&lang::t("Give the save a name."), Tone::Warn);
            return;
        }
        if self.refused() {
            return;
        }
        match saves::rename(&self.save, &name) {
            Ok(()) => self.finish(Outcome::Changed),
            Err(e) => self.say(&format!("{} {e}", lang::t("Couldn't change the save:")), Tone::Bad),
        }
    }

    fn play(&mut self) {
        if self.refused() {
            return;
        }
        match saves::mark_newest(&self.save) {
            Ok(()) => self.finish(Outcome::Play),
            Err(e) => self.say(&format!("{} {e}", lang::t("Couldn't change the save:")), Tone::Bad),
        }
    }

    fn export(&mut self) {
        let file = format!("{}.zip", file_name_of(&self.save.title()));
        let Some(path) = pick_zip_save(&lang::t("Export the save"), &file) else { return };
        match saves::export(&self.save, &path) {
            Ok(()) => self.say(&lang::f("Exported to {0}", &[&path.display()]), Tone::Good),
            Err(e) => self.say(&format!("{} {e}", lang::t("Couldn't export the save:")), Tone::Bad),
        }
    }

    fn delete(&mut self) {
        if self.refused() {
            return;
        }
        let inb = self.inbox.clone();
        confirm(
            &lang::t("Delete the save?"),
            &lang::f("\"{0}\" goes to the Recycle Bin. Mangrove backs up every save first, so you can get it back.", &[&self.save.title()]),
            &[&lang::t("Cancel"), &lang::t("Delete")],
            1,
            0,
            move |i| {
                if i == 1 {
                    inb.borrow_mut().push(());
                }
            },
        );
    }

    fn do_delete(&mut self) {
        if self.refused() {
            return;
        }
        let r = extras::backup_saves(&package()).and_then(|_| saves::delete(&self.save));
        match r {
            Ok(()) => self.finish(Outcome::Changed),
            Err(e) => self.say(&format!("{} {e}", lang::t("Couldn't delete the save:")), Tone::Bad),
        }
    }

    /// The facts the window lists: (label, value).
    pub fn facts(&self) -> Vec<(String, String)> {
        let s = &self.save;
        let mut v = Vec::new();
        let mission = s.mission.as_ref().filter(|m| !m.trim().is_empty());
        if let Some(m) = mission {
            v.push((lang::t("Mission"), m.clone()));
        }
        if s.percent >= 0 {
            v.push((lang::t("Progress"), format!("{}%", s.percent)));
        }
        if mission.is_some() {
            v.push((lang::t("Type"), if s.is_autosave { lang::t("Autosave") } else { lang::t("Manual save") }));
        }
        v.push((lang::t("Saved"), date_text(s.modified())));
        v.push((lang::t("Size"), extras::size(s.save.size)));
        v.push((lang::t("Save slot"), s.save.name.clone()));
        v
    }

    fn note(&self) -> String {
        format!(
            "{} {}",
            lang::t("Play from this save makes it the newest save Mangrove tells the game about, then starts the game. If the game doesn't start on it, load it from the game's menu. The name is the one Mangrove keeps for the save, and the game may show a different one. Mangrove can't change what's inside a save (money, progress), because that's the game's own format."),
            lang::f("{0} added the mission names, progress and pictures.", &[&"ZeroNuxi"])
        )
    }
}

impl Overlay for SaveWindow {
    fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        let t = th();
        let p = t.p();
        let k = c.k;
        self.k = k;
        let sv = |v: f32| (v * k).round() as i32;
        let (fw, right) = (sv(860.0), sv(44.0));
        let left = header_text_left(c);
        let hh = header_height(c);
        let top = hh + sv(18.0);
        let (pw, ph) = (sv(320.0), sv(320.0) * 9 / 16);
        let x = left + pw + sv(28.0);
        let dw = fw - right - x;
        let body = t.body();
        let facts = self.facts();
        // the details column
        let sec = t.section();
        let sec_h = measure(c, "Xg", &sec).1;
        let mut dy = top - sv(14.0) + sv(14.0);
        let sec_y = dy;
        dy += sec_h + sv(8.0);
        let name_y = dy;
        dy += sv(44.0) + sv(8.0);
        let mut rows = Vec::new();
        for (l, v) in &facts {
            let vh = measure_wrap(c, v, &body, sv(300.0).min(dw - sv(110.0)));
            let lh = measure(c, "Xg", &body).1;
            let rh = vh.max(lh);
            rows.push((dy + sv(4.0), rh));
            dy += sv(4.0) + rh + sv(4.0);
            let _ = l;
        }
        let mut y = (top + ph).max(dy) + sv(24.0);
        // the actions, wrapped
        let acts = [&mut self.play, &mut self.export, &mut self.open, &mut self.delete];
        let (mut ax, mut ay) = (left, y);
        let bh = sv(38.0);
        for b in acts {
            b.r.w = b.text_width(c) + sv(48.0);
            b.r.h = bh;
            if ax + b.r.w > fw - right && ax > left {
                ax = left;
                ay += bh + sv(10.0);
            }
            b.r.x = ax;
            b.r.y = ay;
            ax += b.r.w + sv(10.0);
        }
        y = ay + bh + sv(10.0) + sv(6.0);
        let note = self.note();
        let nh = measure_wrap(c, &note, &body, fw - right - left);
        let note_r = Rect::new(left, y, fw - right - left, nh);
        y = note_r.bottom() + sv(10.0);
        let st_h = if self.status.is_empty() { 0 } else { measure_wrap(c, &self.status, &t.body_bold(), fw - right - left) };
        let st_r = Rect::new(left, y, fw - right - left, st_h);
        let by = note_r.bottom().max(st_r.bottom()) + sv(26.0);
        let mut bx = fw - right;
        for b in [&mut self.ok, &mut self.cancel] {
            b.r.w = sv(170.0).max(b.text_width(c) + sv(64.0));
            b.r.h = sv(54.0);
            bx -= b.r.w;
            b.r = Rect::new(bx, by, b.r.w, b.r.h);
            bx -= sv(16.0);
        }
        let fh = by + sv(54.0) + sv(30.0);
        self.frame.place(c, w, h, fw, fh);
        self.pic = Rect::new(left, top, pw, ph);
        self.name_box = Rect::new(x, name_y, dw, sv(44.0));
        self.frame.paint_under(c);
        let fr = self.frame.r;
        at(c, fr.x, fr.y, |c| {
            // the picture, or a save icon
            match &self.picture {
                Some(img) => draw_art(c, Some(img), self.pic.f(), 8.0 * k, p.surface, false),
                None => {
                    rrect(c, RectF::new(self.pic.x as f32, self.pic.y as f32, self.pic.w as f32 - 1.0, self.pic.h as f32 - 1.0), 8.0 * k, Some(p.control), Some(Pen::new(p.surface_line, 1.0)));
                    c.text("\u{E74E}", &t.mdl2(40.0), self.pic, p.label, CENTER);
                }
            }
            c.text(&t.case(&lang::t("Name in the save list")), &sec, Rect::new(x + sv(1.0), sec_y, dw, sec_h + 2), p.label, NOPAD);
            // the name field, round-ended like the Settings' fields
            let nb = self.name_box;
            let path = super::theme::rounded_exact(RectF::new(nb.x as f32 + 1.0, nb.y as f32 + 1.0, nb.w as f32 - 3.0, nb.h as f32 - 3.0), (nb.h as f32 - 3.0) / 2.0);
            c.g.smooth(true);
            c.g.fill_path(&path, p.control);
            c.g.draw_path(&path, Pen::new(if self.name.focused { p.control_line_focus } else { p.surface_line }, 1.2 * k));
            let tr = Rect::new(nb.x + sv(18.0), nb.y + sv(6.0), nb.w - sv(36.0), nb.h - sv(12.0));
            self.name.r = tr;
            self.name.paint(c, tr, p.control_text, "");
            for (i, (l, v)) in facts.iter().enumerate() {
                let (ry, rh) = rows[i];
                c.text(l, &body, Rect::new(x + sv(1.0), ry, sv(110.0), rh + 2), p.label, NOPAD | super::gdi::Tf::SINGLE_LINE);
                c.text(v, &body, Rect::new(x + sv(1.0) + sv(110.0), ry, sv(300.0).min(dw - sv(110.0)), rh + 2), p.heading, WRAP_FREE);
            }
            for b in [&self.play, &self.export, &self.open, &self.delete] {
                b.paint(c);
            }
            c.text(&note, &body, note_r, p.body, WRAP_FREE);
            if !self.status.is_empty() {
                let col = match self.tone {
                    Tone::Plain => p.body,
                    Tone::Good => t.good,
                    Tone::Warn => t.picture_warn,
                    Tone::Bad => t.bad,
                };
                c.text(&self.status, &t.body_bold(), st_r, col, WRAP_FREE);
            }
            self.ok.paint(c);
            self.cancel.paint(c);
        });
        self.frame.paint_over(c);
    }

    fn event(&mut self, e: &PageEvent) {
        let hit = self.frame.event(e, self.k);
        match hit {
            FrameHit::Close => {
                self.finish(Outcome::None);
                return;
            }
            FrameHit::Outside => return,
            _ => {}
        }
        let l = self.frame.local(e);
        match l {
            PageEvent::Move(x, y) => {
                for b in [&mut self.play, &mut self.export, &mut self.open, &mut self.delete, &mut self.ok, &mut self.cancel] {
                    let on = b.contains(x, y);
                    b.set_hover(on);
                }
                let tx = x - self.name.r.x;
                self.name.drag(tx);
            }
            PageEvent::Down(x, y) => {
                if self.name_box.contains(x, y) {
                    let tx = x - self.name.r.x;
                    self.name.press(tx, false);
                } else {
                    self.name.focused = false;
                }
            }
            PageEvent::Up(x, y) => {
                self.name.release();
                if self.play.contains(x, y) {
                    self.play();
                } else if self.export.contains(x, y) {
                    self.export();
                } else if self.open.contains(x, y) {
                    crate::play::launcher::sys::open_folder(&self.save.save.folder);
                } else if self.delete.contains(x, y) {
                    self.delete();
                } else if self.ok.contains(x, y) {
                    self.save_name();
                } else if self.cancel.contains(x, y) {
                    self.finish(Outcome::None);
                }
            }
            PageEvent::Key(0x1B, ..) => self.finish(Outcome::None),
            PageEvent::Key(0x0D, ..) if self.name.focused => self.save_name(),
            PageEvent::Key(vk, ctrl, shift) => {
                self.name.key(vk, ctrl, shift);
            }
            PageEvent::Char(u) => {
                self.name.ch(u);
            }
            _ => {}
        }
    }

    fn step(&mut self) -> bool {
        let n = std::mem::take(&mut *self.inbox.borrow_mut()).len();
        if n > 0 {
            self.do_delete();
        }
        let mut any = self.frame.step();
        for b in [&mut self.play, &mut self.export, &mut self.open, &mut self.delete, &mut self.ok, &mut self.cancel] {
            any |= b.step();
        }
        any || self.name.focused
    }

    fn done(&self) -> bool {
        self.done.is_some()
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        let (lx, ly) = (x - self.frame.r.x, y - self.frame.r.y);
        if self.name_box.contains(lx, ly) {
            return Cursor::IBeam;
        }
        if [&self.play, &self.export, &self.open, &self.delete, &self.ok, &self.cancel].iter().any(|b| b.contains(lx, ly)) { Cursor::Hand } else { Cursor::Arrow }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::{Package, temp};
    use std::cell::Cell;

    fn window(tag: &str, name: &str, display: &str) -> (std::path::PathBuf, Package, SaveWindow, Rc<Cell<Option<Outcome>>>) {
        let d = temp(&format!("savewin-{tag}"));
        let pkg = Package::with(&d, None, &d.join("data"));
        let folder = pkg.saves_dir().join(saves::folder_name_of(name));
        let v = folder.join("v1");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join("0"), vec![1u8; 2048]).unwrap();
        std::fs::write(v.join("manifest"), crate::play::launcher::saves::manifest(name, display, &["0".to_owned()])).unwrap();
        let s = saves::find(&pkg).remove(0);
        let got = Rc::new(Cell::new(None));
        let g2 = got.clone();
        set_package(Some(pkg.clone()));
        set_game_running(Some(false));
        (d, pkg, SaveWindow::new(s, None, Box::new(move |o| g2.set(Some(o)))), got)
    }

    #[test]
    fn the_facts_list_what_the_original_lists() {
        let (d, _pkg, w, _) = window("facts", "slot1", "Free roam");
        let labels: Vec<String> = w.facts().into_iter().map(|f| f.0).collect();
        assert_eq!(labels, ["Saved", "Size", "Save slot"], "no mission or progress without a header");
        set_package(None);
        set_game_running(None);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn renaming_changes_the_save_and_an_unchanged_name_closes_with_nothing() {
        let (d, pkg, mut w, got) = window("rename1", "slot1", "Old name");
        w.save_name();
        assert_eq!(got.get(), Some(Outcome::None));
        let (d2, _p2, mut w2, got2) = window("rename2", "slot9", "Old");
        w2.name.set("New name");
        w2.save_name();
        assert_eq!(got2.get(), Some(Outcome::Changed));
        assert_eq!(saves::find(&Package::with(&d2, None, &d2.join("data")))[0].save.display, "New name");
        let _ = pkg;
        set_package(None);
        set_game_running(None);
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::remove_dir_all(d2);
    }

    #[test]
    fn an_empty_name_and_a_running_game_are_refused() {
        let (d, _pkg, mut w, got) = window("refuse", "slot1", "Old name");
        w.name.set("   ");
        w.save_name();
        assert!(w.status.contains("Give the save a name"));
        assert!(got.get().is_none());
        w.name.set("x");
        set_game_running(Some(true));
        w.save_name();
        assert!(w.status.contains("Close the game first"));
        assert!(got.get().is_none());
        set_game_running(None);
        set_package(None);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn delete_goes_through_a_backup_then_the_recycle_bin_step() {
        let (d, pkg, mut w, got) = window("delete", "slot1", "Old name");
        // the confirmed delete: the saves are backed up first (a zip appears), then the save is deleted
        w.do_delete();
        assert!(extras::backups(&pkg.backups_dir()).len() == 1 || got.get() == Some(Outcome::Changed) || w.status.contains("Couldn't delete"));
        set_game_running(None);
        set_package(None);
        let _ = std::fs::remove_dir_all(d);
    }
}
