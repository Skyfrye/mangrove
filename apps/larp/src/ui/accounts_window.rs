// Ported from Ignition's AccountsWindow.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The accounts in a list (picture, name, which one plays now), with Use, Edit and Delete beside each; Add
//! account and Edit open the second window, a name and a picture. Both look like the popups (`SmallWindow`: 720
//! wide, buttons at least 150). The accounts themselves are in `ui_logic::accounts`: each has its own saves and
//! settings folder under `%LOCALAPPDATA%\mangrove\accounts`. Based on Ignition by zro (MIT).

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use super::controls::Canvas;
use super::gdi::Tf;
use super::gdip::{Image, Pen, Rect, RectF};
use super::lang;
use super::mods_kit::*;
use super::page::{Cursor, PageEvent};
use super::theme::th;
use crate::ui_logic::accounts::{self, Account};

fn small_window_layout(c: &Canvas) -> (i32, i32, i32, i32) {
    let sv = |v: f32| (v * c.k).round() as i32;
    let (w, right) = (sv(720.0), sv(44.0));
    let left = header_text_left(c);
    (w, left, right, w - left - right)
}

fn buttons_row(c: &Canvas, w: i32, right: i32, y: i32, bs: &mut [&mut Pill]) {
    let sv = |v: f32| (v * c.k).round() as i32;
    let mut x = w - right;
    for b in bs.iter_mut().rev() {
        let bw = sv(150.0).max(b.text_width(c) + sv(64.0));
        x -= bw;
        b.r = Rect::new(x, y, bw, sv(54.0));
        x -= sv(16.0);
    }
}

enum Msg {
    Delete(usize),
    Refill,
}

struct Row {
    a: Account,
    pic: Option<Image>,
    use_r: Rect,
    edit_r: Rect,
    del_r: Rect,
    r: Rect,
}

pub struct AccountsWindow {
    frame: Frame,
    rows: Vec<Row>,
    now: String,
    error: String,
    add: Pill,
    done_b: Pill,
    hot: Option<(usize, u8)>,
    done: bool,
    inbox: Inbox<Msg>,
    k: f32,
}

impl AccountsWindow {
    pub fn new() -> AccountsWindow {
        let mut w = AccountsWindow {
            frame: Frame::new(&lang::t("Accounts")),
            rows: Vec::new(),
            now: String::new(),
            error: String::new(),
            add: Pill::new(&lang::t("Add account"), false, 11.0),
            done_b: Pill::new(&lang::t("Done"), true, 11.0),
            hot: None,
            done: false,
            inbox: inbox(),
            k: 1.0,
        };
        w.fill();
        w
    }

    fn fill(&mut self) {
        self.now = accounts::current_id();
        self.rows = accounts::all().into_iter().map(|a| Row { pic: load_picture(&a.picture(), 128), a, use_r: Rect::default(), edit_r: Rect::default(), del_r: Rect::default(), r: Rect::default() }).collect();
    }

    fn use_it(&mut self, i: usize) {
        if game_running() {
            self.error = lang::t("Stop the game first, then switch accounts.");
            return;
        }
        match accounts::use_account(&self.rows[i].a.id) {
            Ok(()) => {
                self.error.clear();
                signal("account");
                signal("saves");
            }
            Err(e) => {
                self.error = e;
                return;
            }
        }
        self.fill();
    }

    fn edit(&mut self, a: Option<Account>) {
        let inb = self.inbox.clone();
        open(Box::new(AccountEdit::new(a, Box::new(move || inb.borrow_mut().push(Msg::Refill)))));
    }

    fn delete(&mut self, i: usize) {
        let a = self.rows[i].a.clone();
        if a.id == self.now && game_running() {
            self.error = lang::t("Stop the game first, then delete the account you play with.");
            return;
        }
        let inb = self.inbox.clone();
        confirm(
            &lang::t("Delete account"),
            &lang::f("Delete {0}? Mangrove moves its saves and game settings into the backups folder, so you can still get them back.", &[&a.name]),
            &[&lang::t("Cancel"), &lang::t("Delete")],
            1,
            0,
            move |p| {
                if p == 1 {
                    inb.borrow_mut().push(Msg::Delete(i));
                }
            },
        );
    }

    fn do_delete(&mut self, i: usize) {
        let Some(row) = self.rows.get(i) else { return };
        match accounts::delete(&super::mods_kit::package(), &row.a) {
            Ok(_) => {
                self.error.clear();
                signal("account");
                signal("saves");
            }
            Err(e) => {
                self.error = e;
                return;
            }
        }
        self.fill();
    }
}

impl Overlay for AccountsWindow {
    fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        let t = th();
        let p = t.p();
        let k = c.k;
        self.k = k;
        let sv = |v: f32| (v * k).round() as i32;
        let (fw, left, right, text_w) = small_window_layout(c);
        let body = t.body();
        let mut y = header_height(c) + sv(18.0);
        let intro = lang::t("Each account has its own saves and game settings. The game starts with the account you use here.");
        let ih = measure_wrap(c, &intro, &body, text_w);
        let intro_y = y;
        y += ih + sv(14.0);
        let list_top = y;
        let row_h = sv(64.0);
        let small = t.pick("Text Regular", 9.0);
        let link = body.clone();
        for (i, row) in self.rows.iter_mut().enumerate() {
            let top = list_top + i as i32 * (row_h + sv(6.0));
            row.r = Rect::new(left, top, text_w, row_h);
            let mut x = left + text_w;
            let lh = measure(c, "Xg", &link).1;
            let ly = top + (row_h - lh) / 2;
            let mut place = |text: &str, shown: bool| -> Rect {
                let lw = measure(c, text, &link).0;
                if !shown {
                    return Rect::default();
                }
                x -= lw;
                let r = Rect::new(x, ly, lw, lh);
                x -= sv(18.0);
                r
            };
            row.del_r = place(&lang::t("Delete"), !row.a.is_default());
            row.edit_r = place(&lang::t("Edit"), true);
            row.use_r = place(&lang::t("Use"), row.a.id != self.now);
        }
        y = list_top + self.rows.len() as i32 * (row_h + sv(6.0)) + sv(8.0) - sv(6.0) + sv(6.0);
        let err_r = Rect::new(left, y, text_w, sv(50.0));
        y = err_r.bottom() + sv(10.0);
        let (add, done) = (&mut self.add, &mut self.done_b);
        buttons_row(c, fw, right, y, &mut [add, done]);
        let fh = y + sv(54.0) + sv(36.0);
        self.frame.place(c, w, h, fw, fh);
        self.frame.paint_under(c);
        let fr = self.frame.r;
        at(c, fr.x, fr.y, |c| {
            c.text(&intro, &body, Rect::new(left, intro_y, text_w, ih + 2), p.body, WRAP_FREE);
            for (i, row) in self.rows.iter().enumerate() {
                let pic = Rect::new(left, row.r.y + (row_h - sv(44.0)) / 2, sv(44.0), sv(44.0));
                draw_avatar(c, pic, row.pic.as_ref(), &row.a.name);
                let tl = pic.right() + sv(14.0);
                let left_edge = [row.use_r, row.edit_r, row.del_r].iter().filter(|r| r.w > 0).map(|r| r.x).min().unwrap_or(left + text_w);
                let tw = (left_edge - sv(18.0) - tl).max(sv(60.0));
                let nh = measure(c, "Xg", &body).1;
                if row.a.id == self.now {
                    let ph = measure(c, "Xg", &small).1;
                    let both = nh + ph;
                    c.text(&row.a.name, &body, Rect::new(tl, row.r.y + (row_h - both) / 2, tw, nh + 2), p.body, LINE);
                    c.text(&lang::t("Playing now"), &small, Rect::new(tl, row.r.y + (row_h - both) / 2 + nh, tw, ph + 2), t.good, LINE);
                } else {
                    c.text(&row.a.name, &body, Rect::new(tl, row.r.y + (row_h - nh) / 2, tw, nh + 2), p.body, LINE);
                }
                for (n, (r, text)) in [(row.use_r, lang::t("Use")), (row.edit_r, lang::t("Edit")), (row.del_r, lang::t("Delete"))].into_iter().enumerate() {
                    if r.w > 0 {
                        link_text(c, &text, &body, r.x, r.y, self.hot == Some((i, n as u8)));
                    }
                }
            }
            c.text(&self.error, &body, err_r, t.bad, WRAP_FREE);
            self.add.paint(c);
            self.done_b.paint(c);
        });
        self.frame.paint_over(c);
    }

    fn event(&mut self, e: &PageEvent) {
        match self.frame.event(e, self.k) {
            FrameHit::Close => {
                self.done = true;
                return;
            }
            FrameHit::Outside => return,
            _ => {}
        }
        match self.frame.local(e) {
            PageEvent::Move(x, y) => {
                self.hot = None;
                for (i, row) in self.rows.iter().enumerate() {
                    for (n, r) in [row.use_r, row.edit_r, row.del_r].into_iter().enumerate() {
                        if r.w > 0 && r.contains(x, y) {
                            self.hot = Some((i, n as u8));
                        }
                    }
                }
                for b in [&mut self.add, &mut self.done_b] {
                    let on = b.contains(x, y);
                    b.set_hover(on);
                }
            }
            PageEvent::Up(x, y) => {
                if let Some((i, n)) = self.hot.filter(|_| true) {
                    let r = [self.rows[i].use_r, self.rows[i].edit_r, self.rows[i].del_r][n as usize];
                    if r.contains(x, y) {
                        match n {
                            0 => self.use_it(i),
                            1 => {
                                let a = self.rows[i].a.clone();
                                self.edit(Some(a));
                            }
                            _ => self.delete(i),
                        }
                        return;
                    }
                }
                if self.add.contains(x, y) {
                    self.edit(None);
                } else if self.done_b.contains(x, y) {
                    self.done = true;
                }
            }
            PageEvent::Key(0x1B, ..) => self.done = true,
            _ => {}
        }
    }

    fn step(&mut self) -> bool {
        let msgs: Vec<Msg> = std::mem::take(&mut *self.inbox.borrow_mut());
        for m in msgs {
            match m {
                Msg::Delete(i) => self.do_delete(i),
                Msg::Refill => {
                    self.error.clear();
                    self.fill();
                }
            }
        }
        let a = self.frame.step();
        let b = self.add.step();
        let c = self.done_b.step();
        a | b | c
    }

    fn done(&self) -> bool {
        self.done
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        let (lx, ly) = (x - self.frame.r.x, y - self.frame.r.y);
        if self.hot.is_some() || self.add.contains(lx, ly) || self.done_b.contains(lx, ly) { Cursor::Hand } else { Cursor::Arrow }
    }
}

/// A new account, or one to change: its name and its picture.
pub struct AccountEdit {
    frame: Frame,
    account: Option<Account>,
    name: TextField,
    existing: Option<Image>,
    chosen: Option<(PathBuf, Image)>,
    removed: bool,
    error: String,
    cancel: Pill,
    save: Pill,
    choose_r: Rect,
    remove_r: Rect,
    hot: u8,
    field: Rect,
    done: bool,
    saved: Rc<Cell<bool>>,
    then: Option<Box<dyn FnOnce()>>,
    k: f32,
}

impl AccountEdit {
    pub fn new(account: Option<Account>, then: Box<dyn FnOnce()>) -> AccountEdit {
        let t = th();
        let mut name = TextField::new(t.body());
        name.max_len = accounts::MAX_NAME;
        name.set(account.as_ref().map_or("", |a| a.name.as_str()));
        name.select_all();
        name.focused = true;
        let existing = account.as_ref().and_then(|a| load_picture(&a.picture(), 256));
        AccountEdit {
            frame: Frame::new(&if account.is_none() { lang::t("Add account") } else { lang::t("Edit account") }),
            account,
            name,
            existing,
            chosen: None,
            removed: false,
            error: String::new(),
            cancel: Pill::new(&lang::t("Cancel"), false, 11.0),
            save: Pill::new(&lang::t("Save"), true, 11.0),
            choose_r: Rect::default(),
            remove_r: Rect::default(),
            hot: 0,
            field: Rect::default(),
            done: false,
            saved: Rc::new(Cell::new(false)),
            then: Some(then),
            k: 1.0,
        }
    }

    fn choose(&mut self) {
        let Some(file) = pick_picture(&lang::t("The account's picture")) else { return };
        match load_picture(&file, 256) {
            Some(img) => {
                self.chosen = Some((file, img));
                self.removed = false;
                self.error.clear();
            }
            None => self.error = lang::t("Mangrove can't read that picture. Choose a PNG, JPG, BMP or GIF file."),
        }
    }

    fn do_save(&mut self) {
        let name = self.name.value().trim().to_owned();
        if name.is_empty() {
            self.error = lang::t("Type a name for the account first.");
            self.name.focused = true;
            return;
        }
        let own = self.account.as_ref().map(|a| a.id.clone());
        if accounts::all().iter().any(|a| Some(&a.id) != own.as_ref() && a.name.to_lowercase() == name.to_lowercase()) {
            self.error = lang::t("Another account already has that name.");
            self.name.focused = true;
            return;
        }
        let r = (|| -> Result<(), String> {
            let a = match self.account.clone() {
                Some(mut a) => {
                    accounts::rename(&mut a, &name)?;
                    a
                }
                None => accounts::add(&name)?,
            };
            if let Some((f, _)) = &self.chosen {
                accounts::set_picture(&a, f)?;
            } else if self.removed {
                accounts::remove_picture(&a);
            }
            Ok(())
        })();
        match r {
            Ok(()) => {
                self.saved.set(true);
                signal("account");
                self.done = true;
                if let Some(f) = self.then.take() {
                    f();
                }
            }
            Err(e) => self.error = e,
        }
    }
}

impl Overlay for AccountEdit {
    fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        let t = th();
        let p = t.p();
        let k = c.k;
        self.k = k;
        let sv = |v: f32| (v * k).round() as i32;
        let (fw, left, right, text_w) = small_window_layout(c);
        let body = t.body();
        let label = t.pick("Text Bold", 8.25);
        let mut y = header_height(c) + sv(18.0);
        let intro = lang::t("The name and picture show in Mangrove. A new account starts with no saves.");
        let ih = measure_wrap(c, &intro, &body, text_w);
        let intro_y = y;
        y += ih + sv(14.0);
        let name_label_y = y;
        y += measure(c, "X", &label).1 + sv(8.0);
        self.field = Rect::new(left, y, text_w, sv(48.0));
        y = self.field.bottom() + sv(18.0);
        let pic_label_y = y;
        y += measure(c, "X", &label).1 + sv(8.0);
        let pic = Rect::new(left, y, sv(96.0), sv(96.0));
        let lx = pic.right() + sv(20.0);
        let lh = measure(c, "Xg", &body).1;
        let (cw, rw) = (measure(c, &lang::t("Choose a picture…"), &body).0, measure(c, &lang::t("Remove the picture"), &body).0);
        self.choose_r = Rect::new(lx, pic.y + sv(18.0), cw, lh);
        self.remove_r = Rect::new(lx, self.choose_r.bottom() + sv(10.0), rw, lh);
        y = pic.bottom() + sv(12.0);
        let err_r = Rect::new(left, y, text_w, sv(50.0));
        y = err_r.bottom() + sv(10.0);
        let (a, b) = (&mut self.cancel, &mut self.save);
        buttons_row(c, fw, right, y, &mut [a, b]);
        let fh = y + sv(54.0) + sv(36.0);
        self.frame.place(c, w, h, fw, fh);
        self.frame.paint_under(c);
        let fr = self.frame.r;
        at(c, fr.x, fr.y, |c| {
            c.text(&intro, &body, Rect::new(left, intro_y, text_w, ih + 2), p.body, WRAP_FREE);
            c.text(&lang::t("NAME"), &label, Rect::new(left, name_label_y, text_w, sv(20.0)), p.label, NOPAD);
            let f = self.field;
            c.g.smooth(false);
            c.g.fill_rect(f.f(), p.control);
            c.g.draw_rect(RectF::new(f.x as f32, f.y as f32, f.w as f32 - 1.0, f.h as f32 - 1.0), Pen::new(if self.name.focused { p.control_line_focus } else { p.control_line }, 1.0));
            c.g.smooth(true);
            let fh_ = measure(c, "Xg", &body).1;
            let tr = Rect::new(f.x + sv(16.0), f.y + (f.h - fh_) / 2, f.w - sv(32.0), fh_);
            self.name.r = tr;
            self.name.paint(c, tr, p.control_text, "");
            c.text(&lang::t("PICTURE"), &label, Rect::new(left, pic_label_y, text_w, sv(20.0)), p.label, NOPAD);
            let img = match &self.chosen {
                Some((_, i)) => Some(i),
                None if self.removed => None,
                None => self.existing.as_ref(),
            };
            draw_avatar(c, pic, img, &self.name.value());
            link_text(c, &lang::t("Choose a picture…"), &body, self.choose_r.x, self.choose_r.y, self.hot == 1);
            link_text(c, &lang::t("Remove the picture"), &body, self.remove_r.x, self.remove_r.y, self.hot == 2);
            c.text(&self.error, &body, err_r, t.bad, WRAP_FREE);
            self.cancel.paint(c);
            self.save.paint(c);
        });
        self.frame.paint_over(c);
    }

    fn event(&mut self, e: &PageEvent) {
        match self.frame.event(e, self.k) {
            FrameHit::Close => {
                self.done = true;
                return;
            }
            FrameHit::Outside => return,
            _ => {}
        }
        match self.frame.local(e) {
            PageEvent::Move(x, y) => {
                self.hot = if self.choose_r.contains(x, y) {
                    1
                } else if self.remove_r.contains(x, y) {
                    2
                } else {
                    0
                };
                for b in [&mut self.cancel, &mut self.save] {
                    let on = b.contains(x, y);
                    b.set_hover(on);
                }
                self.name.drag(x - self.name.r.x);
            }
            PageEvent::Down(x, y) => {
                if self.field.contains(x, y) {
                    self.name.press(x - self.name.r.x, false);
                } else {
                    self.name.focused = false;
                }
            }
            PageEvent::Up(x, y) => {
                self.name.release();
                if self.choose_r.contains(x, y) {
                    self.choose();
                } else if self.remove_r.contains(x, y) {
                    self.chosen = None;
                    self.removed = true;
                } else if self.save.contains(x, y) {
                    self.do_save();
                } else if self.cancel.contains(x, y) {
                    self.done = true;
                }
            }
            PageEvent::Key(0x1B, ..) => self.done = true,
            PageEvent::Key(0x0D, ..) => self.do_save(),
            PageEvent::Key(vk, ctrl, shift) => {
                self.name.key(vk, ctrl, shift);
                if self.name.take_changed() {
                    self.error.clear();
                }
            }
            PageEvent::Char(u) => {
                self.name.ch(u);
                if self.name.take_changed() {
                    self.error.clear();
                }
            }
            _ => {}
        }
    }

    fn step(&mut self) -> bool {
        let a = self.frame.step();
        let b = self.cancel.step();
        let c = self.save.step();
        a | b | c | self.name.focused
    }

    fn done(&self) -> bool {
        self.done
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        let (lx, ly) = (x - self.frame.r.x, y - self.frame.r.y);
        if self.field.contains(lx, ly) {
            return Cursor::IBeam;
        }
        if self.choose_r.contains(lx, ly) || self.remove_r.contains(lx, ly) || self.cancel.contains(lx, ly) || self.save.contains(lx, ly) { Cursor::Hand } else { Cursor::Arrow }
    }
}

#[allow(dead_code)]
const _: Tf = Tf::NO_PADDING;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_needed_and_the_edit_window_closes_on_escape() {
        let mut w = AccountEdit::new(None, Box::new(|| {}));
        assert!(w.name.focused);
        w.name.set("   ");
        w.do_save();
        assert!(w.error.contains("Type a name"));
        assert!(!w.done());
        w.event(&PageEvent::Key(0x1B, false, false));
        assert!(w.done());
    }

    #[test]
    fn the_account_names_are_limited() {
        let mut w = AccountEdit::new(None, Box::new(|| {}));
        w.name.set(&"x".repeat(100));
        assert_eq!(w.name.value().chars().count(), accounts::MAX_NAME);
    }
}
