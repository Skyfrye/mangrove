// Ported from Ignition's MainForm.Shells.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `HeroPanel` from `Controls.cs`: the big picture behind the Play page, darkened where text sits on it, and
//! the plates (panels) the designs with their own arrangement draw on it. The picture is scaled to the
//! panel's height and placed by its left edge, so opening the sidebar moves it with the page. A slideshow
//! slides the next picture in from the right. Based on Ignition by zro (MIT).

use std::path::PathBuf;
use std::rc::Rc;

use super::anim;
use super::gdi::GdiBitmap;
use super::gdip::{Color, Fill, Image, Path, Pen, Rect, RectF};
use super::theme::rounded_exact;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShadeKind {
    Left,
    Middle,
    Showcase,
    None,
}

/// A panel drawn on the picture under the controls: a see-through card, a bar, or (`outside`) the
/// window's own colour everywhere but a rounded rectangle, so the picture shows as a card.
#[derive(Clone, Debug, PartialEq)]
pub struct Plate {
    pub r: RectF,
    pub radius: f32,
    pub fill: Color,
    pub line: Color,
    pub outside: bool,
    /// Darkening inside `r`, from its left edge and its bottom (0 to 255).
    pub shade_left: i32,
    pub shade_bottom: i32,
}

impl Default for Plate {
    fn default() -> Plate {
        Plate { r: RectF::default(), radius: 0.0, fill: Color::argb(0, 0, 0, 0), line: Color::argb(0, 0, 0, 0), outside: false, shade_left: 0, shade_bottom: 0 }
    }
}

pub struct Hero {
    pub picture: Option<Rc<Image>>,
    next_picture: Option<Rc<Image>>,
    cache: Option<GdiBitmap>,
    next: Option<GdiBitmap>,
    shade: Option<GdiBitmap>,
    shade_for: i32,
    shade_made: Option<ShadeKind>,
    plates_bmp: Option<GdiBitmap>,
    plates_sig: String,
    frame: Option<GdiBitmap>,
    frame_key: String,
    pub plates: Vec<Plate>,
    pub shade_kind: ShadeKind,
    span_open: i32,
    span_shut: i32,
    pub slide: f32,
    slide_start: f64,
    pub files: Vec<PathBuf>,
    bag: Vec<PathBuf>,
    pub current: Option<PathBuf>,
    pub last_slide: f64,
    pub game_running: bool,
    seed: u32,
}

const SLIDE_MS: f64 = 1100.0;
pub const SLIDE_EVERY_MS: f64 = 15000.0;

impl Hero {
    pub fn new() -> Hero {
        Hero {
            picture: None,
            next_picture: None,
            cache: None,
            next: None,
            shade: None,
            shade_for: 0,
            shade_made: None,
            plates_bmp: None,
            plates_sig: String::new(),
            frame: None,
            frame_key: String::new(),
            plates: Vec::new(),
            shade_kind: ShadeKind::Left,
            span_open: 0,
            span_shut: 0,
            slide: -1.0,
            slide_start: 0.0,
            files: Vec::new(),
            bag: Vec::new(),
            current: None,
            last_slide: anim::now(),
            game_running: false,
            seed: 0x9e3779b9 ^ (std::process::id()),
        }
    }

    fn random(&mut self, n: usize) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        self.seed as usize % n.max(1)
    }

    /// A random picture, each one once before any repeats, and never the one just shown.
    pub fn take_random(&mut self) -> Option<PathBuf> {
        if self.bag.is_empty() {
            self.bag = self.files.clone();
            if self.bag.len() > 1 {
                let cur = self.current.clone();
                self.bag.retain(|f| Some(f) != cur.as_ref());
            }
        }
        if self.bag.is_empty() {
            return None;
        }
        let i = self.random(self.bag.len());
        Some(self.bag.remove(i))
    }

    pub fn set_picture(&mut self, img: Option<Rc<Image>>, file: Option<PathBuf>) {
        self.finish_slide();
        self.picture = img;
        self.current = file;
        self.cache = None;
        self.frame_key.clear();
    }

    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    /// The widths this panel has with the sidebar open and closed.
    pub fn set_picture_span(&mut self, open: i32, shut: i32) {
        if open == self.span_open && shut == self.span_shut {
            return;
        }
        self.finish_slide();
        self.span_open = open;
        self.span_shut = shut;
    }

    pub fn set_shade(&mut self, k: ShadeKind) {
        if self.shade_kind != k {
            self.shade_kind = k;
            self.frame_key.clear();
        }
    }

    pub fn set_plates(&mut self, plates: Vec<Plate>, w: i32, h: i32) {
        let sig = format!("{plates:?}@{w}x{h}");
        if sig == self.plates_sig {
            return;
        }
        self.plates_sig = sig;
        self.plates = plates;
        self.plates_bmp = None;
        self.frame_key.clear();
    }

    pub fn start_slide(&mut self, img: Rc<Image>, file: PathBuf, w: i32, h: i32) {
        if self.slide >= 0.0 {
            return;
        }
        let lw = self.layer_width(Some(&img), w, h);
        self.next = Some(self.render_picture(Some(&img), lw, h));
        self.next_picture = Some(img);
        self.current = Some(file);
        self.slide = 0.0;
        self.slide_start = anim::now();
    }

    /// One frame of the slide; true while it moves.
    pub fn step(&mut self) -> bool {
        if self.slide < 0.0 {
            return false;
        }
        let t = (((anim::now() - self.slide_start) / SLIDE_MS) as f32).min(1.0);
        self.slide = anim::ease_in_out(t);
        if t >= 1.0 {
            self.finish_slide();
        }
        true
    }

    pub fn finish_slide(&mut self) {
        if self.slide < 0.0 {
            return;
        }
        self.slide = -1.0;
        self.picture = self.next_picture.take();
        self.cache = self.next.take();
        self.frame_key.clear();
    }

    fn layer_width(&self, p: Option<&Rc<Image>>, w: i32, h: i32) -> i32 {
        let mut need = w;
        if self.span_open > 0 && self.span_shut >= self.span_open {
            need = need.max(self.span_shut + ((self.span_shut - self.span_open) as f32 * 1.5).ceil() as i32);
        }
        match p {
            None => need,
            Some(p) => need.max((p.w as f32 * (h as f32 / p.h as f32)).ceil() as i32),
        }
    }

    fn layer_x(&self, w: i32, layer: &GdiBitmap) -> i32 {
        (((if self.span_open > 0 { self.span_open } else { w }) - layer.width) as f32 * 0.6) as i32
    }

    fn render_picture(&self, p: Option<&Rc<Image>>, lw: i32, h: i32) -> GdiBitmap {
        let bmp = GdiBitmap::new(lw, h);
        {
            let (g, _keep) = bmp.graphics();
            g.smooth(true);
            g.high_quality_images(true);
            match p {
                Some(img) => draw_cover(&g, img, Rect::new(0, 0, lw, h), 0.6),
                None => draw_sunset(&g, lw as f32, h as f32),
            }
        }
        bmp
    }

    fn render_shade(&self, size: (i32, i32), for_width: i32, kind: ShadeKind) -> GdiBitmap {
        let bmp = GdiBitmap::new(size.0, size.1);
        bmp.bits().fill(0);
        if kind == ShadeKind::None {
            return bmp;
        }
        let (g, _k) = bmp.graphics();
        let blk = |a: u8| Color::argb(a, 0, 0, 0);
        let (w, h) = (size.0 as f32, size.1 as f32);
        if kind == ShadeKind::Showcase {
            let left = RectF::new(0.0, 0.0, (for_width as f32 * 0.55).floor() + 1.0, h);
            g.fill_rect(left, Fill::Linear(left, blk(160), blk(0), 0.0));
            let deep = ((h * 0.45) as i32).max(1) as f32;
            let r = RectF::new(0.0, h - deep, w, deep);
            g.fill_rect(r, Fill::Linear(r, blk(0), blk(215), 90.0));
            return bmp;
        }
        if kind == ShadeKind::Middle {
            let oval = RectF::new(for_width as f32 * 0.08, h * 0.02, for_width as f32 * 0.84, h * 1.0);
            let mut p = Path::new();
            p.ellipse(oval);
            g.fill_path_radial(&p, blk(150), blk(0));
        } else {
            let left = RectF::new(0.0, 0.0, (for_width as f32 * 0.62).floor() + 1.0, h);
            g.fill_rect(left, Fill::Linear(left, blk(120), blk(0), 0.0));
        }
        let top_h = ((size.1 / 6).max(1)) as f32;
        let r = RectF::new(0.0, 0.0, w, top_h);
        g.fill_rect(r, Fill::Linear(r, blk(150), blk(0), 90.0));
        let bot_h = ((size.1 / 4).max(1)) as f32;
        let r = RectF::new(0.0, h - bot_h, w, bot_h);
        g.fill_rect(r, Fill::Linear(r, blk(0), blk(170), 90.0));
        bmp
    }

    fn render_plates(&self, w: i32, h: i32) -> GdiBitmap {
        let bmp = GdiBitmap::new(w, h);
        bmp.bits().fill(0);
        let (g, _k) = bmp.graphics();
        g.smooth(true);
        for p in &self.plates {
            let path = rounded_exact(p.r, p.radius);
            if p.outside {
                let mut around = Path::alternate();
                around.rect(RectF::new(-2.0, -2.0, w as f32 + 4.0, h as f32 + 4.0));
                if p.r.w > 0.0 && p.r.h > 0.0 {
                    around.path(&path);
                }
                g.fill_path(&around, p.fill);
            } else if p.fill.a > 0 {
                g.fill_path(&path, p.fill);
            }
            if p.shade_left > 0 || p.shade_bottom > 0 {
                let st = g.save();
                g.clip_path(&path);
                if p.shade_left > 0 {
                    let r = RectF::new(p.r.x, p.r.y, p.r.w * 0.7, p.r.h);
                    g.fill_rect(r, Fill::Linear(RectF::new(r.x - 1.0, r.y, r.w + 2.0, r.h), Color::argb(p.shade_left as u8, 0, 0, 0), Color::argb(0, 0, 0, 0), 0.0));
                }
                if p.shade_bottom > 0 {
                    let r = RectF::new(p.r.x, p.r.bottom() - p.r.h * 0.55, p.r.w, p.r.h * 0.55);
                    g.fill_rect(r, Fill::Linear(RectF::new(r.x, r.y - 1.0, r.w, r.h + 2.0), Color::argb(0, 0, 0, 0), Color::argb(p.shade_bottom as u8, 0, 0, 0), 90.0));
                }
                g.restore(st);
            }
            if p.line.a > 0 {
                g.draw_path(&path, Pen::new(p.line, 1.0).inset());
            }
        }
        bmp
    }

    /// The finished background frame for a panel `w` x `h`: the picture, the shading, the plates.
    pub fn frame(&mut self, w: i32, h: i32) -> &GdiBitmap {
        let (w, h) = (w.max(1), h.max(1));
        let lw = self.layer_width(self.picture.as_ref(), w, h);
        if self.cache.as_ref().is_none_or(|c| c.height != h || c.width != lw) {
            self.cache = Some(self.render_picture(self.picture.as_ref(), lw, h));
        }
        let for_width = if self.span_open > 0 { self.span_open } else { w };
        let shade_w = w.max(self.span_shut);
        if self.shade.as_ref().is_none_or(|s| s.height != h || s.width < w) || self.shade_for != for_width || self.shade_made != Some(self.shade_kind) {
            self.shade = Some(self.render_shade((shade_w, h), for_width, self.shade_kind));
            self.shade_for = for_width;
            self.shade_made = Some(self.shade_kind);
        }
        if !self.plates.is_empty() && self.plates_bmp.as_ref().is_none_or(|p| p.width != w || p.height != h) {
            self.plates_bmp = Some(self.render_plates(w, h));
        }
        let dx = if self.slide >= 0.0 && self.next.is_some() { (w as f32 * self.slide).round() as i32 } else { -1 };
        let key = format!("{w}x{h} {lw} {dx} {} {:?} {}", self.shade_for, self.shade_kind, self.plates_sig);
        if self.frame.as_ref().is_none_or(|f| f.width != w || f.height != h) || key != self.frame_key {
            let frame = match self.frame.take() {
                Some(f) if f.width == w && f.height == h => f,
                _ => GdiBitmap::new(w, h),
            };
            let cache = self.cache.as_ref().unwrap();
            let fdc = frame.hdc();
            if dx >= 0 {
                let split = w - dx;
                let nx = self.next.as_ref().unwrap();
                let lx = self.layer_x(w, cache) - dx;
                cache.blit(fdc, 0, 0, -lx, 0, split, h);
                let lx2 = self.layer_x(w, nx) + split;
                nx.blit(fdc, split, 0, split - lx2, 0, w - split, h);
            } else {
                let lx = self.layer_x(w, cache);
                cache.blit(fdc, 0, 0, -lx, 0, w, h);
            }
            self.shade.as_ref().unwrap().blend(fdc, 0, 0, 0, 0, w, h, 255);
            if let Some(p) = &self.plates_bmp {
                if !self.plates.is_empty() {
                    p.blend(fdc, 0, 0, 0, 0, w, h, 255);
                }
            }
            self.frame_key = key;
            self.frame = Some(frame);
        }
        self.frame.as_ref().unwrap()
    }
}

/// `Theme.DrawCover`: fills `dest`, cropping what overflows (CSS's object-fit: cover).
pub fn draw_cover(g: &super::gdip::Graphics, img: &Image, dest: Rect, focus_x: f32) {
    let scale = (dest.w as f32 / img.w as f32).max(dest.h as f32 / img.h as f32);
    let (w, h) = (dest.w as f32 / scale, dest.h as f32 / scale);
    let (x, y) = ((img.w as f32 - w) * focus_x, (img.h as f32 - h) / 2.0);
    g.draw_image(img, dest.f(), RectF::new(x, y, w, h), 1.0);
}

/// The picture when there is no background file: a dusk skyline with a pylon.
fn draw_sunset(g: &super::gdip::Graphics, w: f32, h: f32) {
    g.fill_rect(RectF::new(0.0, 0.0, w, h), Fill::Linear(RectF::new(0.0, 0.0, w, h), Color::rgb(242, 150, 60), Color::rgb(200, 86, 38), 90.0));
    g.fill_ellipse(RectF::new(w * 0.70, h * 0.18, h * 0.32, h * 0.32), Color::argb(150, 255, 200, 110));
    let dark = Color::rgb(120, 52, 20);
    let darker = Color::rgb(74, 32, 12);
    // a small fixed pseudo-random sequence for the skyline
    let mut s: u32 = 7;
    let mut rnd = || {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        (s >> 8) as f32 / 16777216.0
    };
    let mut x = 0.0;
    while x < w {
        let bw = 30.0 + rnd() * 70.0;
        let bh = h * (0.12 + rnd() * 0.28);
        if x > w * 0.45 {
            g.fill_rect(RectF::new(x, h * 0.78 - bh, bw + 1.0, bh + 1.0), dark);
        }
        x += bw;
    }
    g.fill_rect(RectF::new(0.0, h * 0.78, w, h * 0.22), dark);
    g.fill_rect(RectF::new(0.0, h * 0.86, w, h * 0.14), darker);
    let pen = Pen::new(darker, (w / 220.0).max(3.0));
    let (px, top, bot, half) = (w * 0.12, h * 0.12, h * 0.95, w * 0.06);
    g.draw_line(pen, px, top, px - half, bot);
    g.draw_line(pen, px, top, px + half, bot);
    for i in 1..=4 {
        let y = top + (bot - top) * i as f32 / 5.0;
        let hw = half * i as f32 / 5.0;
        g.draw_line(pen, px - hw - w * 0.03, y, px + hw + w * 0.03, y);
    }
}
