// Ported from Ignition's Controls.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `Controls.cs` and `Shell.cs`: every custom control, as one `Control` with a `Kind`. The window draws them
//! all itself, one after the other, on one surface (the see-through ones simply draw over what is there).
//! A control has its bounds, hover/press/selection faders and a `Kind` with what is its own.
//! Based on Ignition by zro (MIT).

use std::rc::Rc;

use windows::Win32::Graphics::Gdi::HDC;

use super::anim::{self, Fader, Slide, mix};
use super::gdi::{self, Font, FontSpec, Tf};
use super::gdip::{Color, Fill, Graphics, Image, Path, Pen, Rect, RectF};
use super::lang;
use super::theme::{rounded_exact, th};

pub type Id = usize;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TabLook {
    Classic,
    Pill,
    Underline,
    Rail,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TileLook {
    Classic,
    Card,
    Poster,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptionRole {
    Minimize,
    Maximize,
    Close,
}

pub enum Kind {
    Label { link: bool },
    Tab { label: String, glyph: String, selected: bool, glow: bool },
    Play { running: bool, needs_folder: bool },
    Dots,
    /// An outlined pill button (the secondary button of the dialogs), here over the picture.
    Button { text: String },
    Dropdown { caption: String, choices: Vec<String>, index: usize, open: bool },
    Tile(Box<TileData>),
    Arrow { left: bool },
    Caption { role: CaptionRole, maximized: bool },
    Chip(Box<ChipData>),
    Segment { choices: Vec<String>, index: usize, hot: Option<usize> },
    Brand { mark_only: bool, ink: Color, hide_mark: bool },
    /// The account in use: its name (the letter) and its picture, if it has one.
    Account { name: String, picture: Option<Rc<Image>> },
}

pub struct TileData {
    pub glyph: String,
    pub title: String,
    pub is_icon: bool,
    pub overline: Option<String>,
    pub look: TileLook,
    pub on_surface: bool,
    pub kicker: String,
    pub sub: String,
    pub focus: f32,
    pub selected: bool,
    pub source: Option<Rc<Image>>,
    pub zoom: f32,
}

pub struct ChipData {
    pub badge: String,
    pub dot: Option<Color>,
    pub fill: Color,
    pub line: Color,
    pub ink: Color,
    pub badge_fill: Color,
    pub badge_ink: Color,
    pub caps: bool,
    pub clickable: bool,
}

pub struct Control {
    pub id: Id,
    pub kind: Kind,
    /// In the picture panel's coordinates (the sidebar's own in the window's).
    pub b: Rect,
    pub visible: bool,
    pub enabled: bool,
    pub text: String,
    pub font: FontSpec,
    pub color: Color,
    pub picture: Option<Rc<Image>>,
    pub hover: Fader,
    pub press: Fader,
    pub sel: Fader,
    pub is_hover: bool,
    pub slide: Option<Slide>,
    pub hand: bool,
}

/// What a paint needs of the window.
pub struct Canvas<'a> {
    pub g: &'a Graphics,
    pub hdc: HDC,
    pub ox: i32,
    pub oy: i32,
    pub k: f32,
}

/// A clip over both the GDI+ drawing and the GDI text (GDI's `DrawTextW` ignores GDI+'s clip), from
/// [`Canvas::clip`] until [`Canvas::unclip`].
pub struct Clip {
    g: u32,
    dc: i32,
}

impl Canvas<'_> {
    /// Cuts the drawing and the text to `r` (the canvas's coordinates) until `unclip`.
    pub fn clip(&self, r: Rect) -> Clip {
        let g = self.g.save();
        self.g.clip_rect(r);
        // SAFETY: the buffer's device context; `unclip` restores this saved state.
        let dc = unsafe {
            let dc = windows::Win32::Graphics::Gdi::SaveDC(self.hdc);
            let _ = windows::Win32::Graphics::Gdi::IntersectClipRect(self.hdc, self.ox + r.x, self.oy + r.y, self.ox + r.right(), self.oy + r.bottom());
            dc
        };
        Clip { g, dc }
    }

    pub fn unclip(&self, cl: Clip) {
        // SAFETY: `cl.dc` came from `SaveDC` on this device context.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::RestoreDC(self.hdc, cl.dc);
        }
        self.g.restore(cl.g);
    }

    pub fn font(&self, spec: &FontSpec) -> Rc<Font> {
        gdi::font(spec, 96.0 * self.k)
    }
    /// `TextRenderer.DrawText` in the control's own coordinates.
    pub fn text(&self, s: &str, spec: &FontSpec, r: Rect, c: Color, f: Tf) {
        let font = self.font(spec);
        gdi::draw_text(self.hdc, s, &font, Rect::new(r.x + self.ox, r.y + self.oy, r.w, r.h), c, f);
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::GdiFlush();
        }
    }
    pub fn measure(&self, s: &str, spec: &FontSpec, max_w: i32, f: Tf) -> (i32, i32) {
        gdi::measure_text(s, &self.font(spec), max_w, f)
    }
    /// Width of text drawn one letter at a time with extra space (`TabButton.SpacedWidth`).
    pub fn spaced_width(&self, s: &str, spec: &FontSpec, tracking: f32) -> i32 {
        let font = self.font(spec);
        let n = s.chars().count() as f32;
        let w: i32 = s.chars().map(|c| gdi::measure_text(&c.to_string(), &font, 0, Tf::NO_PADDING | Tf::SINGLE_LINE).0).sum();
        w + (tracking * (n - 1.0)).round() as i32
    }
    pub fn draw_spaced(&self, s: &str, spec: &FontSpec, r: Rect, c: Color, tracking: f32) {
        let font = self.font(spec);
        let w = self.spaced_width(s, spec, tracking);
        let h = gdi::measure_text(s, &font, 0, Tf::NO_PADDING | Tf::SINGLE_LINE).1;
        let mut x = r.x as f32 + (r.w - w) as f32 / 2.0;
        let y = r.y + (r.h - h) / 2;
        for ch in s.chars() {
            let cs = ch.to_string();
            gdi::draw_text(self.hdc, &cs, &font, Rect::new(x.round() as i32 + self.ox, y + self.oy, 4096, h), c, Tf::NO_PADDING | Tf::SINGLE_LINE);
            x += gdi::measure_text(&cs, &font, 0, Tf::NO_PADDING | Tf::SINGLE_LINE).0 as f32 + tracking;
        }
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::GdiFlush();
        }
    }
    /// The GDI+ text of `TabButton.DrawAlpha`: see-through text, a letter at a time.
    pub fn alpha_width(&self, s: &str, spec: &FontSpec, tracking: f32) -> f32 {
        let font = self.font(spec);
        let n = s.chars().count() as f32;
        s.chars().map(|c| self.g.measure_string(&c.to_string(), font.gp)).sum::<f32>() + tracking * (n - 1.0)
    }
    pub fn draw_alpha(&self, s: &str, spec: &FontSpec, r: RectF, c: Color, tracking: f32) {
        let font = self.font(spec);
        let mut x = r.x + (r.w - self.alpha_width(s, spec, tracking)) / 2.0;
        let y = r.y + (r.h - self.g.font_height(font.gp)) / 2.0;
        for ch in s.chars() {
            let cs = ch.to_string();
            self.g.draw_string(&cs, font.gp, x, y, c);
            x += self.g.measure_string(&cs, font.gp) + tracking;
        }
    }
}

const FLAGS1: Tf = Tf(Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0);
const CENTER: Tf = Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0);

pub const GLOW_BLUE: Color = Color::rgb(64, 140, 255);

impl Control {
    pub fn new(id: Id, kind: Kind) -> Control {
        let t = th();
        let hand = !matches!(kind, Kind::Label { .. } | Kind::Brand { .. });
        Control {
            id,
            kind,
            b: Rect::default(),
            visible: true,
            enabled: true,
            text: String::new(),
            font: t.body(),
            color: Color::WHITE,
            picture: None,
            hover: Fader::new(150.0),
            press: Fader::new(90.0),
            sel: Fader::new(200.0),
            is_hover: false,
            slide: None,
            hand,
        }
    }

    pub fn needs_frames(&self) -> bool {
        self.hover.active() || self.press.active() || self.sel.active() || self.slide.is_some() || matches!(self.kind, Kind::Tab { glow: true, .. })
    }

    /// One animation frame; true while something still moves.
    pub fn step(&mut self) -> bool {
        let mut any = self.hover.step();
        any |= self.press.step();
        any |= self.sel.step();
        if let Some(s) = self.slide {
            let (_, more) = s.offset();
            if !more {
                self.slide = None;
            }
            any = true;
        }
        any || matches!(self.kind, Kind::Tab { glow: true, .. })
    }

    pub fn offset(&self) -> (i32, i32) {
        self.slide.map_or((0, 0), |s| s.offset().0)
    }

    pub fn set_hover(&mut self, on: bool) {
        self.is_hover = on;
        self.hover.to(on);
    }

    pub fn tab_selected(&self) -> bool {
        matches!(self.kind, Kind::Tab { selected: true, .. })
    }

    pub fn set_selected(&mut self, on: bool, animate: bool) {
        match &mut self.kind {
            Kind::Tab { selected, .. } => {
                if *selected == on {
                    return;
                }
                *selected = on;
            }
            Kind::Tile(t) => {
                if t.selected == on {
                    return;
                }
                t.selected = on;
            }
            _ => return,
        }
        if animate { self.sel.to(on) } else { self.sel.set(on) }
    }

    /// The control's size for its text/content, where the original has a `Preferred` or `Measure`.
    pub fn measure_label(&self, c: &Canvas, max_w: i32) -> (i32, i32) {
        c.measure(&self.text, &self.font, max_w, Tf::WORD_BREAK)
    }

    pub fn picture_size(&self, height: i32) -> (i32, i32) {
        match &self.picture {
            Some(p) => (((p.w as f32 * height as f32 / p.h as f32).round()) as i32, height),
            None => (0, 0),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Preferred sizes
    // -----------------------------------------------------------------------------------------

    pub fn preferred(&self, c: &Canvas, look: TabLook) -> (i32, i32) {
        let t = th();
        let k = c.k;
        match &self.kind {
            Kind::Tab { label, .. } => match look {
                TabLook::Pill => (c.measure(label, &t.pick("Text Medium", 9.75), 0, FLAGS1).0 + (30.0 * k) as i32, (34.0 * k) as i32),
                TabLook::Underline => (c.measure(label, &t.pick("Text Bold", 9.75), 0, FLAGS1).0 + (8.0 * k) as i32, (34.0 * k) as i32),
                TabLook::Rail => ((44.0 * k) as i32, (44.0 * k) as i32),
                TabLook::Classic => {
                    let f = t.pick("Display Bold", 13.0);
                    let text = label.to_uppercase();
                    let w = c.alpha_width(&text, &f, 0.8 * k).ceil() as i32 + 8;
                    let h = c.g.font_height(c.font(&f).gp).ceil() as i32 + 10;
                    (w, h)
                }
            },
            Kind::Chip(d) => {
                let mut w = (12.0 * k) as i32;
                if d.dot.is_some() {
                    w += (14.0 * k) as i32;
                }
                if !d.badge.is_empty() {
                    w += c.measure(&d.badge, &t.pick("Text Bold", 7.0), 0, FLAGS1).0 + (20.0 * k) as i32;
                }
                let shown = if d.caps { self.text.to_uppercase() } else { self.text.clone() };
                let face = if d.caps { t.pick("Text Bold", 7.0) } else { t.pick("Text Medium", 8.25) };
                w += if d.caps { c.spaced_width(&shown, &face, 0.8 * k) } else { c.measure(&shown, &face, 0, FLAGS1).0 };
                if d.clickable {
                    w += (18.0 * k) as i32;
                }
                w += (12.0 * k) as i32;
                (w, (28.0 * k) as i32)
            }
            _ => (self.b.w, self.b.h),
        }
    }

    /// `BrandMark.PreferredWidth`.
    pub fn brand_width(&self, c: &Canvas) -> i32 {
        let Kind::Brand { mark_only, .. } = &self.kind else { return self.b.w };
        if *mark_only {
            return self.b.h;
        }
        self.b.h + (10.0 * c.k) as i32 + c.measure("Mangrove", &th().pick("Display Black", 13.0), 0, Tf::NO_PADDING).0 + 2
    }

    // -----------------------------------------------------------------------------------------
    // Painting
    // -----------------------------------------------------------------------------------------

    pub fn paint(&self, c: &Canvas, ctx: &PaintCtx) {
        match &self.kind {
            Kind::Label { link } => self.paint_label(c, *link),
            Kind::Tab { .. } => self.paint_tab(c, ctx),
            Kind::Play { running, needs_folder } => self.paint_play(c, *running, *needs_folder),
            Kind::Dots => self.paint_dots(c),
            Kind::Button { text } => self.paint_button(c, text),
            Kind::Dropdown { caption, choices, index, open } => self.paint_dropdown(c, caption, &choices[*index], *open),
            Kind::Tile(t) => super::tile::paint(self, t, c),
            Kind::Arrow { left } => self.paint_arrow(c, *left),
            Kind::Caption { role, maximized } => self.paint_caption(c, *role, *maximized, ctx),
            Kind::Chip(d) => self.paint_chip(c, d),
            Kind::Segment { choices, index, hot } => self.paint_segment(c, choices, *index, *hot),
            Kind::Brand { mark_only, ink, hide_mark } => self.paint_brand(c, *mark_only, *ink, *hide_mark),
            Kind::Account { name, picture } => self.paint_account(c, name, picture.as_deref()),
        }
    }

    fn paint_label(&self, c: &Canvas, link: bool) {
        let (w, h) = (self.b.w, self.b.h);
        if let Some(p) = &self.picture {
            c.g.high_quality_images(true);
            let sc = (w as f32 / p.w as f32).min(h as f32 / p.h as f32);
            c.g.draw_image(p, RectF::new(0.0, 0.0, p.w as f32 * sc, p.h as f32 * sc), RectF::new(0.0, 0.0, p.w as f32, p.h as f32), 1.0);
            return;
        }
        let font = if link && self.is_hover { self.font.underlined() } else { self.font.clone() };
        c.text(&self.text, &font, Rect::new(0, 0, w, h), self.color, Tf::WORD_BREAK | Tf::NO_PADDING);
    }

    // ---- TabButton

    fn paint_tab(&self, c: &Canvas, ctx: &PaintCtx) {
        let Kind::Tab { label, glyph, selected, glow } = &self.kind else { return };
        let t = th();
        let k = c.k;
        let g = c.g;
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        if *glow {
            let pulse = (0.5 - 0.5 * (((anim::now() - 0.0) / 1800.0) * 2.0 * std::f64::consts::PI).cos()) as f32;
            g.smooth(true);
            let r = RectF::new(0.5, 0.5, w - 1.0, h - 1.0);
            if pulse > 0.01 {
                let rad = if ctx.tab_look == TabLook::Rail { 10.0 * k } else { (r.h / 2.0).min(8.0 * k) };
                g.fill_path(&rounded_exact(r, rad), Color::argb((90.0 * pulse) as u8, GLOW_BLUE.r, GLOW_BLUE.g, GLOW_BLUE.b));
            }
            let d = 6.0 * k;
            g.fill_ellipse(RectF::new(w - d - 2.0 * k, 2.0 * k, d, d), GLOW_BLUE);
        }
        let sv = self.sel.value;
        let hv = self.hover.value;
        if ctx.tab_look == TabLook::Classic {
            g.text_antialias();
            let spec = if *selected { t.pick("Display Bold", 13.0) } else { t.pick("Display Medium", 13.0) };
            let text = label.to_uppercase();
            let tracking = 0.8 * k;
            let r = RectF::new(0.0, 0.0, w, h);
            c.draw_alpha(&text, &spec, RectF::new(r.x + k, r.y + k, r.w, r.h), Color::argb((45.0 + 45.0 * sv) as u8, 0, 0, 0), tracking);
            let col = mix(mix(Color::argb(175, 255, 255, 255), Color::argb(235, 255, 255, 255), hv), Color::WHITE, sv);
            c.draw_alpha(&text, &spec, r, col, tracking);
            return;
        }
        g.smooth(true);
        let r = RectF::new(0.5, 0.5, w - 1.0, h - 1.0);
        match ctx.tab_look {
            TabLook::Pill => {
                let a = (26.0 * hv * (1.0 - sv) + 40.0 * sv) as i32;
                if a > 0 {
                    g.fill_path(&rounded_exact(r, r.h / 2.0), Color::argb(a as u8, 255, 255, 255));
                }
                let col = mix(mix(Color::rgb(178, 178, 182), Color::rgb(232, 232, 236), hv), Color::WHITE, sv);
                c.text(label, &t.pick("Text Medium", 9.75), Rect::new(0, 0, self.b.w, self.b.h), col, CENTER);
            }
            TabLook::Underline => {
                let m = &t.p().muted;
                let col = mix(mix(*m, mix(*m, t.p().heading, 0.6), hv), t.p().heading, sv);
                c.text(label, &t.pick("Text Bold", 9.75), Rect::new(0, 0, self.b.w, self.b.h), col, CENTER);
                if sv > 0.01 {
                    let ww = (w - 6.0 * k) * sv;
                    g.fill_rect(RectF::new((w - ww) / 2.0, h - 3.0 * k, ww, 2.0 * k), t.p().accent);
                }
            }
            TabLook::Rail => {
                let bx = r.inflate(-k, -k);
                let fill = mix(Color::argb((34.0 * hv) as u8, 255, 255, 255), t.p().accent, sv);
                if fill.a > 0 {
                    g.fill_path(&rounded_exact(bx, 10.0 * k), fill);
                }
                let col = mix(mix(Color::rgb(150, 150, 150), Color::WHITE, hv), t.p().on_accent, sv);
                c.text(glyph, &t.mdl2(15.0), Rect::new(0, 0, self.b.w, self.b.h), col, CENTER);
            }
            TabLook::Classic => {}
        }
    }

    // ---- PlayButton

    fn paint_play(&self, c: &Canvas, running: bool, needs_folder: bool) {
        let t = th();
        let g = c.g;
        let k = c.k;
        g.smooth(true);
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        let (rad, sh) = (4.0 * k, 3.0 * k);
        let face = RectF::new(1.5 * k, 1.0 + 1.5 * k * self.press.value, w - 3.0 * k, h - sh - 2.0);
        for i in (1..=3).rev() {
            let i = i as f32;
            let r = RectF::new(face.x, face.y + sh, face.w, face.h).inflate(i * 0.6 * k, i * 0.4 * k);
            g.fill_path(&t.rounded(r, rad + i * k), Color::argb(34, 0, 0, 0));
        }
        let hv = self.hover.value;
        let p = t.p();
        let (top, bottom, text, border) = if running {
            (mix(Color::rgb(220, 66, 66), Color::rgb(236, 88, 88), hv), Color::rgb(158, 30, 30), Color::WHITE, Color::rgb(110, 20, 20))
        } else {
            (p.play_top, mix(p.play_bottom, p.play_bottom_hover, hv), p.play_text, p.play_border)
        };
        let path = t.rounded(face, rad);
        g.fill_path(&path, Fill::Linear(face, top, bottom, 90.0));
        g.draw_path(&path, Pen::new(border, k).inset());
        let rim = face.inflate(-1.5 * k, -1.5 * k);
        let rp = t.rounded(rim, (rad - 1.5 * k).max(0.5));
        if running || p.play_rim > 0 {
            g.draw_path(&rp, Pen::new(Color::argb(if running { 90 } else { p.play_rim as u8 }, 255, 255, 255), k));
        }
        let label = t.case(&lang::t(if running { "STOP" } else if needs_folder { "CHOOSE A FOLDER" } else { "PLAY" }));
        let mut spec = t.pick("Display Bold", 14.0);
        let tracking = 0.8 * k;
        let fr = Rect::new(face.x.round() as i32, face.y.round() as i32, face.w.round() as i32, face.h.round() as i32);
        if c.spaced_width(&label, &spec, tracking) as f32 > face.w - 20.0 * k {
            let mut size = spec.pt;
            while size > 6.0 {
                size -= 0.5;
                spec.pt = size;
                if c.spaced_width(&label, &spec, tracking) as f32 <= face.w - 20.0 * k {
                    break;
                }
            }
        }
        c.draw_spaced(&label, &spec, fr, text, tracking);
    }

    fn paint_dots(&self, c: &Canvas) {
        let t = th();
        let g = c.g;
        let k = c.k;
        g.smooth(true);
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        let r = RectF::new(1.5 * k, 1.0, w - 3.0 * k, h - 3.0 * k - 2.0);
        let path = t.rounded(r, 4.0 * k);
        g.fill_path(&path, mix(Color::rgb(8, 8, 8), Color::rgb(36, 36, 36), self.hover.value));
        g.draw_path(&path, Pen::new(Color::rgb(235, 235, 235), 1.5 * k).inset());
        let d = 3.2 * k;
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        for i in -1..=1 {
            g.fill_ellipse(RectF::new(cx - d / 2.0, cy + i as f32 * d * 2.1 - d / 2.0, d, d), Color::WHITE);
        }
    }

    fn paint_button(&self, c: &Canvas, text: &str) {
        let t = th();
        let g = c.g;
        let k = c.k;
        g.smooth(true);
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        let r = RectF::new(1.0, 1.0, w - 3.0, h - 3.0);
        let path = t.rounded(r, r.h / 2.0);
        let hv = self.hover.value;
        g.fill_path(&path, mix(Color::argb(185, 8, 8, 8), Color::argb(215, 34, 34, 34), hv));
        g.draw_path(&path, Pen::new(mix(Color::argb(110, 255, 255, 255), Color::argb(210, 255, 255, 255), hv), 1.2 * k));
        c.text(&t.case(text), &t.pick("Display Regular", 9.0), Rect::new(r.x as i32, r.y as i32, r.w as i32, r.h as i32), Color::WHITE, CENTER);
    }

    fn paint_dropdown(&self, c: &Canvas, caption: &str, value: &str, open: bool) {
        let t = th();
        let g = c.g;
        let k = c.k;
        g.smooth(true);
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        let r = RectF::new(0.75 * k, 0.75 * k, w - 1.5 * k - 1.0, h - 1.5 * k - 1.0);
        let hv = self.hover.value.max(if open { 1.0 } else { 0.0 });
        let path = t.rounded(r, 4.0 * k);
        g.fill_path(&path, mix(Color::argb(185, 8, 8, 8), Color::argb(215, 30, 30, 30), hv));
        g.draw_path(&path, Pen::new(mix(Color::argb(70, 255, 255, 255), Color::argb(150, 255, 255, 255), hv), k));
        let x = (16.0 * k) as i32;
        let muted = if self.enabled { Color::rgb(150, 150, 154) } else { Color::rgb(100, 100, 104) };
        let cf = t.pick("Text Bold", 6.75);
        let vf = t.pick("Text Medium", 9.75);
        let ch = c.measure(caption, &cf, 0, Tf::NO_PADDING).1;
        let vh = c.measure("Xg", &vf, 0, Tf::NO_PADDING).1;
        let y = (self.b.h - ch - vh - (3.0 * k) as i32) / 2;
        c.text(caption, &cf, Rect::new(x, y, self.b.w, ch + 4), muted, Tf::NO_PADDING);
        c.text(value, &vf, Rect::new(x, y + ch + (3.0 * k) as i32, self.b.w, vh + 4), if self.enabled { Color::WHITE } else { Color::rgb(150, 150, 154) }, Tf::NO_PADDING);
        let cx = w - 22.0 * k;
        let cy = h / 2.0 + if open { -1.5 } else { 1.5 } * k;
        let a = 4.5 * k;
        let pen = Pen::new(if self.enabled { Color::WHITE } else { muted }, 1.6 * k).round();
        if open {
            g.draw_lines(pen, &[(cx - a, cy + a / 2.0), (cx, cy - a / 2.0), (cx + a, cy + a / 2.0)]);
        } else {
            g.draw_lines(pen, &[(cx - a, cy - a / 2.0), (cx, cy + a / 2.0), (cx + a, cy - a / 2.0)]);
        }
    }

    fn paint_arrow(&self, c: &Canvas, left: bool) {
        let t = th();
        let g = c.g;
        let k = c.k;
        g.smooth(true);
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        let (cx, cy, a) = (w / 2.0, h / 2.0, w * 0.13);
        g.fill_path(&t.rounded(RectF::new(0.0, 0.0, w - 1.0, h - 1.0), 3.0 * k), mix(Color::argb(165, 20, 20, 20), Color::argb(220, 20, 20, 20), self.hover.value));
        let pen = Pen::new(Color::WHITE, 2.0 * k).round();
        if left {
            g.draw_lines(pen, &[(cx + a / 2.0, cy - a), (cx - a / 2.0, cy), (cx + a / 2.0, cy + a)]);
        } else {
            g.draw_lines(pen, &[(cx - a / 2.0, cy - a), (cx + a / 2.0, cy), (cx - a / 2.0, cy + a)]);
        }
    }

    fn paint_caption(&self, c: &Canvas, role: CaptionRole, maximized: bool, ctx: &PaintCtx) {
        let g = c.g;
        let k = c.k;
        let hv = self.hover.value;
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        if hv > 0.01 {
            let fill = if role == CaptionRole::Close {
                Color::argb((255.0 * hv) as u8, 220, 40, 40)
            } else if ctx.caption_ink.brightness() < 0.5 {
                Color::argb((28.0 * hv) as u8, 0, 0, 0)
            } else {
                Color::argb((70.0 * hv) as u8, 255, 255, 255)
            };
            g.fill_rect(RectF::new(0.0, 0.0, w, h), fill);
        }
        let s = 3.8 * k;
        let (cx, cy) = (w / 2.0, h / 2.0);
        let pen = Pen::new(if role == CaptionRole::Close && hv > 0.5 { Color::WHITE } else { ctx.caption_ink }, 1.2 * k);
        match role {
            CaptionRole::Minimize => g.draw_line(pen, cx - s, cy, cx + s, cy),
            CaptionRole::Maximize => {
                if maximized {
                    g.draw_rect(RectF::new(cx - s, cy - s + 3.0 * k, 2.0 * s - 3.0 * k, 2.0 * s - 3.0 * k), pen);
                    g.draw_lines(
                        pen,
                        &[(cx - s + 3.0 * k, cy - s + 3.0 * k), (cx - s + 3.0 * k, cy - s), (cx + s, cy - s), (cx + s, cy + s - 3.0 * k), (cx + s - 3.0 * k, cy + s - 3.0 * k)],
                    );
                } else {
                    g.draw_rect(RectF::new(cx - s, cy - s, 2.0 * s, 2.0 * s), pen);
                }
            }
            CaptionRole::Close => {
                g.smooth(true);
                g.draw_line(pen, cx - s, cy - s, cx + s, cy + s);
                g.draw_line(pen, cx + s, cy - s, cx - s, cy + s);
            }
        }
    }

    // ---- Chip, SegmentSwitch, BrandMark

    fn paint_chip(&self, c: &Canvas, d: &ChipData) {
        let t = th();
        let g = c.g;
        let k = c.k;
        g.smooth(true);
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        let hv = if d.clickable { self.hover.value } else { 0.0 };
        let r = RectF::new(0.5, 0.5, w - 1.0, h - 1.0);
        let path = rounded_exact(r, r.h / 2.0);
        if d.fill.a > 0 {
            let up = Color::argb(d.fill.a.saturating_add(40), mix(d.fill, Color::WHITE, 0.12).r, mix(d.fill, Color::WHITE, 0.12).g, mix(d.fill, Color::WHITE, 0.12).b);
            g.fill_path(&path, mix(d.fill, up, hv));
        }
        if d.line.a > 0 {
            g.draw_path(&path, Pen::new(mix(d.line, Color::argb(d.line.a.saturating_add(70), d.line.r, d.line.g, d.line.b), hv), 1.0));
        }
        let mut x = 12.0 * k;
        if !d.badge.is_empty() {
            let bf = t.pick("Text Bold", 7.0);
            let bs = c.measure(&d.badge, &bf, 0, FLAGS1);
            let br = RectF::new(4.0 * k, 4.0 * k, bs.0 as f32 + 14.0 * k, h - 8.0 * k);
            g.fill_path(&rounded_exact(br, br.h / 2.0), d.badge_fill);
            c.text(&d.badge, &bf, Rect::new(br.x.round() as i32, br.y.round() as i32, br.w.round() as i32, br.h.round() as i32), d.badge_ink, CENTER);
            x = br.right() + 8.0 * k;
        }
        if let Some(dot) = d.dot {
            let dd = 7.0 * k;
            g.fill_ellipse(RectF::new(x, h / 2.0 - dd / 2.0, dd, dd), dot);
            x += dd + 7.0 * k;
        }
        let shown = if d.caps { self.text.to_uppercase() } else { self.text.clone() };
        let face = if d.caps { t.pick("Text Bold", 7.0) } else { t.pick("Text Medium", 8.25) };
        if d.caps {
            let sw = c.spaced_width(&shown, &face, 0.8 * k);
            c.draw_spaced(&shown, &face, Rect::new(x as i32, 0, sw, self.b.h), d.ink, 0.8 * k);
        } else {
            c.text(&shown, &face, Rect::new(x as i32, 0, self.b.w - x as i32, self.b.h), d.ink, Tf(FLAGS1.0 | Tf::V_CENTER.0));
        }
        if d.clickable {
            let (ax, ay, a) = (w - 16.0 * k + 2.0 * k * hv, h / 2.0, 3.5 * k);
            let pen = Pen::new(d.ink, 1.4 * k).round();
            g.draw_line(pen, ax - a * 1.6, ay, ax + a * 0.4, ay);
            g.draw_lines(pen, &[(ax - a * 0.6, ay - a), (ax + a * 0.4, ay), (ax - a * 0.6, ay + a)]);
        }
    }

    fn paint_segment(&self, c: &Canvas, choices: &[String], index: usize, hot: Option<usize>) {
        let t = th();
        let g = c.g;
        let k = c.k;
        g.smooth(true);
        let (w, h) = (self.b.w as f32, self.b.h as f32);
        let r = RectF::new(0.5, 0.5, w - 1.0, h - 1.0);
        let path = rounded_exact(r, 10.0 * k);
        g.fill_path(&path, Color::argb(120, 0, 0, 0));
        g.draw_path(&path, Pen::new(Color::argb(30, 255, 255, 255), 1.0));
        let sw = (r.w - 8.0 * k) / choices.len() as f32;
        for (i, ch) in choices.iter().enumerate() {
            let seg = RectF::new(r.x + 4.0 * k + i as f32 * sw, r.y + 4.0 * k, sw, r.h - 8.0 * k);
            let on = i == index;
            if on || (hot == Some(i) && self.enabled) {
                let fill = if on { if self.enabled { Color::WHITE } else { Color::rgb(150, 150, 150) } } else { Color::argb(24, 255, 255, 255) };
                g.fill_path(&rounded_exact(seg, 7.0 * k), fill);
            }
            let col = if on { Color::rgb(17, 17, 17) } else if self.enabled { Color::rgb(205, 205, 210) } else { Color::rgb(120, 120, 120) };
            c.text(ch, &t.pick("Text Bold", 9.0), Rect::new(seg.x.round() as i32, seg.y.round() as i32, seg.w.round() as i32, seg.h.round() as i32), col, CENTER);
        }
    }

    fn paint_brand(&self, c: &Canvas, mark_only: bool, ink: Color, hide_mark: bool) {
        let g = c.g;
        g.smooth(true);
        if !hide_mark {
            // the window's logo in these designs: the splash's M lands here
            super::mark::draw_at(g, RectF::new(0.0, 0.0, self.b.h as f32, self.b.h as f32), 1.0, (c.ox as f32, c.oy as f32));
        }
        if mark_only {
            return;
        }
        let k = c.k;
        c.text("Mangrove", &th().pick("Display Black", 13.0), Rect::new(self.b.h + (10.0 * k) as i32, 0, self.b.w, self.b.h), ink, Tf(Tf::NO_PADDING.0 | Tf::V_CENTER.0 | Tf::SINGLE_LINE.0));
    }

    /// `AccountButton`: `AccountPicture.Draw` in the ring's inset: the picture in a circle, or the name's first
    /// letter on the accent colour.
    fn paint_account(&self, c: &Canvas, name: &str, picture: Option<&Image>) {
        let t = th();
        let g = c.g;
        let k = c.k;
        g.smooth(true);
        let ring = (2.0 * k).round().max(2.0);
        let inset = ring + (ring / 2.0).floor().max(1.0);
        let (inset_px, size) = (inset as i32, self.b.w - 2 * inset as i32);
        super::mods_kit::draw_avatar(c, Rect::new(inset_px, inset_px, size, self.b.h - 2 * inset as i32), picture, name);
        let h = self.hover.value;
        if h > 0.0 {
            g.draw_ellipse(RectF::new(ring / 2.0, ring / 2.0, self.b.w as f32 - ring - 1.0, self.b.h as f32 - ring - 1.0), Pen::new(Color::argb((255.0 * h) as u8, t.p().accent.r, t.p().accent.g, t.p().accent.b), ring));
        }
    }
}

/// Window-wide things a control's paint reads.
pub struct PaintCtx {
    pub tab_look: TabLook,
    pub caption_ink: Color,
}

pub fn path_unused(_: &Path) {}
