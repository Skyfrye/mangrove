// Ported from Ignition's SaveBrowserWindow.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The save browser, opened with Add on the Saves tab: the save files of the mod list (people's saves, as 100%
//! or a save at a certain mission), as the mod browser shows mods (`ModsPage` with `save_only`). Mangrove's
//! catalog holds no save files yet, so the browser shows its empty state. Based on Ignition by zro (MIT).

use super::controls::Canvas;
use super::gdip::Rect;
use super::lang;
use super::mods_kit::*;
use super::mods_page::ModsPage;
use super::page::{Cursor, PageEvent};
use super::theme::th;

pub struct SaveBrowser {
    frame: Frame,
    browser: ModsPage,
    close: Pill,
    note: String,
    done: bool,
    k: f32,
}

impl SaveBrowser {
    pub fn new() -> SaveBrowser {
        let mut browser = ModsPage::new(true);
        browser.opened();
        SaveBrowser {
            frame: Frame::new(&lang::t("Add a save")),
            browser,
            close: Pill::new(&lang::t("Close"), true, 11.0),
            note: lang::t("Each save goes into the game's save slots it uses. Mangrove backs up every save first, and Remove puts your own saves back."),
            done: false,
            k: 1.0,
        }
    }
}

impl Overlay for SaveBrowser {
    fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        let t = th();
        let p = t.p();
        let k = c.k;
        self.k = k;
        let sv = |v: f32| (v * k).round() as i32;
        let (fw, fh) = (sv(1040.0).min(w - sv(40.0)), sv(780.0).min(h - sv(40.0)));
        self.frame.place(c, w, h, fw, fh);
        let (left, right, hh) = (header_text_left(c), sv(44.0), header_height(c));
        self.close.r.w = sv(170.0).max(self.close.text_width(c) + sv(64.0));
        self.close.r.h = sv(54.0);
        let by = fh - self.close.r.h - sv(30.0);
        self.close.r.x = fw - right - self.close.r.w;
        self.close.r.y = by;
        let note_w = self.close.r.x - left - sv(24.0);
        let nh = measure_wrap(c, &self.note, &t.body(), note_w);
        let top = hh + sv(8.0);
        self.frame.paint_under(c);
        let fr = self.frame.r;
        at(c, fr.x, fr.y, |c| {
            c.text(&self.note, &t.body(), Rect::new(left, by + (self.close.r.h - nh) / 2, note_w, nh + 2), p.body, WRAP_FREE);
            self.close.paint(c);
            let body = Rect::new(left, top, fw - left - right, by - sv(18.0) - top);
            self.browser.origin = (c.ox + body.x, c.oy + body.y);
            at(c, body.x, body.y, |c| self.browser.paint(c, body.w, body.h));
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
        if self.browser.event(e) {
            return;
        }
        match self.frame.local(e) {
            PageEvent::Move(x, y) => {
                let on = self.close.contains(x, y);
                self.close.set_hover(on);
            }
            PageEvent::Up(x, y) if self.close.contains(x, y) => self.done = true,
            PageEvent::Key(0x1B, ..) => self.done = true,
            _ => {}
        }
    }

    fn step(&mut self) -> bool {
        let a = self.browser.step();
        let b = self.frame.step();
        let c = self.close.step();
        a | b | c
    }

    fn done(&self) -> bool {
        self.done
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        let c = self.browser.cursor(x, y);
        if c != Cursor::Arrow {
            return c;
        }
        if self.close.contains(x - self.frame.r.x, y - self.frame.r.y) { Cursor::Hand } else { Cursor::Arrow }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_lists_no_saves_and_closes_with_escape() {
        set_game_running(Some(false));
        let mut b = SaveBrowser::new();
        assert!(b.browser.save_only);
        assert!(!b.done());
        b.event(&PageEvent::Key(0x1B, false, false));
        assert!(b.done());
        set_game_running(None);
    }
}
