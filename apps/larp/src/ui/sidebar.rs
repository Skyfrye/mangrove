// Ported from Ignition's Shell.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `Sidebar` from `Controls.cs`: the black column on the left: the mark, "My library" with the game and
//! quick links, and the collapse button. Based on Ignition by zro (MIT).

use std::rc::Rc;

use super::anim::{Fader, mix};
use super::controls::Canvas;
use super::gdi::Tf;
use super::gdip::{Color, Image, Pen, Rect, RectF};
use super::lang;
use super::theme::th;

const ROW_ICONS: [&str; 6] = ["", "\u{E74E}", "\u{E8A5}", "\u{E7FC}", "\u{E838}", "\u{E81C}"];

pub struct Sidebar {
    pub width: i32,
    pub height: i32,
    pub collapsed: bool,
    pub arrow_right: bool,
    pub visible: bool,
    pub logo: Option<Rc<Image>>,
    pub thumb: Option<Rc<Image>>,
    pub show_version: bool,
    pub hide_mark: bool,
    pub row_f: Vec<Fader>,
    pub toggle_f: Fader,
    pub hover_row: Option<usize>,
    pub toggle_hover: bool,
}

impl Sidebar {
    pub fn new() -> Sidebar {
        Sidebar {
            width: 278,
            height: 0,
            collapsed: false,
            arrow_right: false,
            visible: true,
            logo: None,
            thumb: None,
            show_version: false,
            hide_mark: false,
            row_f: (0..6).map(|_| Fader::new(150.0)).collect(),
            toggle_f: Fader::new(150.0),
            hover_row: None,
            toggle_hover: false,
        }
    }

    pub fn texts() -> [String; 6] {
        ["Grand Theft Auto VI".to_owned(), lang::t("Saves folder"), lang::t("Open log"), lang::t("Game folder"), lang::t("Package folder"), lang::t("Changelog")]
    }

    pub fn mark_bounds(k: f32) -> RectF {
        RectF::new(36.0 * k, 43.0 * k, 40.0 * k, 40.0 * k)
    }

    fn toggle_rect(&self, k: f32) -> Rect {
        Rect::new((36.0 * k) as i32, self.height - (62.0 * k) as i32, (30.0 * k) as i32, (30.0 * k) as i32)
    }

    fn row_rect(&self, i: usize, k: f32) -> Rect {
        let y = if i == 0 { 186.0 * k } else { 278.0 * k + (i - 1) as f32 * 50.0 * k };
        Rect::new(0, y as i32, self.width, (50.0 * k) as i32)
    }

    pub fn row_at(&self, x: i32, y: i32, k: f32) -> Option<usize> {
        (0..6).find(|&i| self.row_rect(i, k).contains(x, y))
    }

    pub fn over_toggle(&self, x: i32, y: i32, k: f32) -> bool {
        self.toggle_rect(k).contains(x, y)
    }

    pub fn set_hover(&mut self, row: Option<usize>, toggle: bool) {
        for (i, f) in self.row_f.iter_mut().enumerate() {
            f.to(Some(i) == row);
        }
        self.toggle_f.to(toggle);
        self.toggle_hover = toggle;
        self.hover_row = row;
    }

    pub fn step(&mut self) -> bool {
        let mut any = self.toggle_f.step();
        for f in &mut self.row_f {
            any |= f.step();
        }
        any
    }

    pub fn paint(&self, c: &Canvas) {
        let t = th();
        let p = t.p();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| v * k;
        g.smooth(true);
        g.high_quality_images(true);
        g.fill_rect(RectF::new(0.0, 0.0, self.width as f32, self.height as f32), p.sidebar);
        if !self.hide_mark {
            super::mark::draw(g, Sidebar::mark_bounds(k), 1.0);
            if self.show_version {
                let mb = Sidebar::mark_bounds(k);
                let font = t.small();
                let text = format!("v{}", env!("CARGO_PKG_VERSION"));
                let sz = c.measure(&text, &font, 0, Tf::NO_PADDING);
                c.text(&text, &font, Rect::new((mb.x + (mb.w - sz.0 as f32) / 2.0).round() as i32, (mb.bottom() + s(7.0)).round() as i32, sz.0 + 4, sz.1 + 2), p.muted, Tf::NO_PADDING);
            }
        }
        let header = t.pick("Display Bold", 11.0);
        if !self.collapsed {
            c.text(&lang::t("My library"), &header, Rect::new(s(36.0) as i32, s(158.0) as i32, 400, 40), p.text, Tf::NONE);
            c.text(&lang::t("Shortcuts"), &header, Rect::new(s(36.0) as i32, s(250.0) as i32, 400, 40), p.text, Tf::NONE);
        }
        let line = self.row_rect(5, k).bottom() as f32 + s(10.0);
        g.draw_line(Pen::new(p.sidebar_line, s(1.0)), s(14.0), line, self.width as f32 - s(14.0), line);
        let texts = Sidebar::texts();
        for i in 0..6 {
            let row = self.row_rect(i, k);
            let icon = Rect::new(s(36.0) as i32, row.y + s(9.0) as i32, s(32.0) as i32, s(32.0) as i32);
            let game = i == 0;
            if game {
                g.fill_rect(RectF::new(0.0, row.y as f32 + s(8.0), s(3.0), row.h as f32 - s(16.0)), p.accent);
                if let Some(logo) = &self.logo {
                    let sc = (icon.w as f32 / logo.w as f32).min(icon.h as f32 / logo.h as f32);
                    let (lw, lh) = (logo.w as f32 * sc, logo.h as f32 * sc);
                    g.draw_image(logo, RectF::new(icon.x as f32 + (icon.w as f32 - lw) / 2.0, icon.y as f32 + (icon.h as f32 - lh) / 2.0, lw, lh), RectF::new(0.0, 0.0, logo.w as f32, logo.h as f32), 1.0);
                } else {
                    let clip = t.rounded(icon.f(), s(4.0));
                    let state = g.save();
                    g.clip_path(&clip);
                    if let Some(th_) = &self.thumb {
                        // DrawCover, focus 0.6
                        let sc = (icon.w as f32 / th_.w as f32).max(icon.h as f32 / th_.h as f32);
                        let (w, h) = (icon.w as f32 / sc, icon.h as f32 / sc);
                        g.draw_image(th_, icon.f(), RectF::new((th_.w as f32 - w) * 0.6, (th_.h as f32 - h) / 2.0, w, h), 1.0);
                    } else {
                        g.fill_rect(icon.f(), Color::rgb(232, 121, 43));
                    }
                    g.restore(state);
                    g.draw_path(&clip, Pen::new(p.text, s(1.3)));
                }
            } else {
                let ic = mix(mix(p.sidebar_idle, p.text, 0.7), p.text, self.row_f[i].value);
                c.text(ROW_ICONS[i], &t.mdl2(15.0), icon, ic, Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0));
            }
            if !self.collapsed {
                let tc = if game { p.text } else { mix(p.sidebar_idle, p.text, self.row_f[i].value) };
                c.text(&texts[i], &t.pick("Text Regular", 10.5), Rect::new(s(86.0) as i32, row.y, self.width - s(96.0) as i32, row.h), tc, Tf(Tf::V_CENTER.0 | Tf::SINGLE_LINE.0));
            }
        }
        let tr = self.toggle_rect(k);
        let col = mix(p.muted, p.text, self.toggle_f.value);
        let pen = Pen::new(col, s(1.5));
        let (tx, ty, tw, th_) = (tr.x as f32, tr.y as f32, tr.w as f32, tr.h as f32);
        g.draw_rect(RectF::new(tx, ty, tw, th_), pen);
        let bar = tx + tw * 0.30;
        g.draw_line(pen, bar, ty, bar, ty + th_);
        let (mx, my, a) = (tx + tw * 0.66, ty + th_ / 2.0, tw * 0.14);
        if self.arrow_right {
            g.draw_line(pen, mx - a / 2.0, my - a, mx + a / 2.0, my);
            g.draw_line(pen, mx + a / 2.0, my, mx - a / 2.0, my + a);
        } else {
            g.draw_line(pen, mx + a / 2.0, my - a, mx - a / 2.0, my);
            g.draw_line(pen, mx - a / 2.0, my, mx + a / 2.0, my + a);
        }
    }
}
