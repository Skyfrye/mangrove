// Ported from Ignition's MainForm.Shells.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The pages built from `kit.rs` (Log, Crash, the Mods page's ReShade): a [`CardPage`] paints into the body
//! of the window's card (below the header), gets the pointer, wheel and keys while it is shown, and keeps
//! its own [`Scene`] of widgets. The window sees each through a [`CardView`], the shared page trait
//! (`page.rs`): ONE input path for every page (`window.rs`, `Win::route`). [`ScrollPage`] is the usual
//! body: a column of controls in a scrolling panel (`DarkCard` with its `AutoScroll` body), laid out by a
//! [`Flow`] with `SectionLabel`, `Note`, `Pill`, `OptionRow`, `SegmentRow` and the other helpers
//! `MainForm.cs` builds its cards from. Based on Ignition by zro (MIT).

use std::cell::RefCell;

use windows::Win32::Foundation::HWND;

use super::controls::Canvas;
use super::dialog::Pointer;
use super::gdi::FontSpec;
use super::gdip::{Color, Graphics, Pen, Rect, RectF};
use super::kit::*;
use super::theme::th;
use windows::Win32::Graphics::Gdi::HDC;

/// What a page may ask of the window it is in.
#[derive(Clone, Copy)]
pub struct Ctx {
    pub hwnd: HWND,
    pub k: f32,
    /// The body's top left in the window's client pixels (a page opens lists and dialogs under its widgets).
    pub origin: (i32, i32),
}

pub trait CardPage {
    /// The page was just opened.
    fn opened(&mut self, _ctx: &Ctx) {}
    /// Paints the body; `c` has its origin at the body's top left, `w` x `h` is the body.
    fn paint(&mut self, c: &Canvas, w: i32, h: i32, ctx: &Ctx);
    /// The pointer, in body coordinates. True when taken (a repaint follows).
    fn pointer(&mut self, e: Pointer, x: i32, y: i32, ctx: &Ctx) -> bool;
    fn wheel(&mut self, _delta: i32, _x: i32, _y: i32) -> bool {
        false
    }
    fn char(&mut self, _c: char, _ctx: &Ctx) -> bool {
        false
    }
    fn key(&mut self, _vk: u16, _ctrl: bool, _shift: bool, _ctx: &Ctx) -> bool {
        false
    }
    /// One frame; true while it needs more.
    fn tick(&mut self) -> bool {
        false
    }
    fn cursor(&self, _x: i32, _y: i32) -> Cursor {
        Cursor::Arrow
    }
    /// A text caret blinks: the window repaints on its slow timer.
    fn blinking(&self) -> bool {
        false
    }
}

pub use super::page::Cursor;

thread_local! {
    static CRASH_CODE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// A [`CardPage`] as the window's page view: the body's place in the window is kept from the paint, so
/// the window's messages (window pixels) reach the page in body pixels.
pub struct CardView {
    page: Box<dyn CardPage>,
    ctx: Ctx,
}

impl CardView {
    pub fn new(page: impl CardPage + 'static) -> CardView {
        CardView { page: Box::new(page), ctx: Ctx { hwnd: super::window::main_hwnd(), k: 1.0, origin: (0, 0) } }
    }

    fn local(&self, x: i32, y: i32) -> (i32, i32) {
        (x - self.ctx.origin.0, y - self.ctx.origin.1)
    }
}

impl super::page::PageView for CardView {
    fn paint(&mut self, c: &Canvas, body: Rect) {
        self.ctx = Ctx { hwnd: super::window::main_hwnd(), k: c.k, origin: (c.ox + body.x, c.oy + body.y) };
        let ctx = self.ctx;
        at_body(c, body, |c| self.page.paint(c, body.w, body.h, &ctx));
    }

    fn event(&mut self, e: &super::page::PageEvent) -> bool {
        use super::page::PageEvent as E;
        let ctx = self.ctx;
        match *e {
            E::Move(x, y) => {
                let (lx, ly) = self.local(x, y);
                self.page.pointer(Pointer::Move, lx, ly, &ctx)
            }
            // out of the window: a hover nothing is under
            E::Leave => self.page.pointer(Pointer::Move, -10_000, -10_000, &ctx),
            E::Down(x, y) => {
                let (lx, ly) = self.local(x, y);
                self.page.pointer(Pointer::Down, lx, ly, &ctx)
            }
            E::Up(x, y) => {
                let (lx, ly) = self.local(x, y);
                self.page.pointer(Pointer::Up, lx, ly, &ctx)
            }
            E::Wheel(x, y, d) => {
                let (lx, ly) = self.local(x, y);
                self.page.wheel(d, lx, ly)
            }
            // Esc is the window's (back to Play), as it was for these pages
            E::Key(vk, ctrl, shift) => vk != 0x1B && self.page.key(vk as u16, ctrl, shift, &ctx),
            E::Char(u) => char::from_u32(u32::from(u)).is_some_and(|ch| self.page.char(ch, &ctx)),
            E::RightUp(..) | E::KeyUp(_) | E::Button(_) => false,
        }
    }

    fn step(&mut self) -> bool {
        self.page.tick()
    }

    fn opened(&mut self) {
        let ctx = Ctx { hwnd: super::window::main_hwnd(), ..self.ctx };
        self.page.opened(&ctx);
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        let (lx, ly) = self.local(x, y);
        self.page.cursor(lx, ly)
    }

    fn blinking(&self) -> bool {
        self.page.blinking()
    }
}

/// Runs `f` with a canvas whose origin is the body's top left (`c` is at the card's), clipped to it.
fn at_body(c: &Canvas, body: Rect, f: impl FnOnce(&Canvas)) {
    let st = c.g.save();
    c.g.translate(body.x as f32, body.y as f32);
    let inner = Canvas { g: c.g, hdc: c.hdc, ox: c.ox + body.x, oy: c.oy + body.y, k: c.k };
    let cut = inner.clip(Rect::new(0, 0, body.w, body.h));
    f(&inner);
    inner.unclip(cut);
    c.g.restore(st);
}

/// Paints one page at (ox, oy) in the surface `g` draws into (the screenshots of the popups).
pub fn paint_page(p: &mut dyn CardPage, g: &Graphics, hdc: HDC, ox: i32, oy: i32, w: i32, h: i32, ctx: &Ctx) {
    let st = g.save();
    g.reset_transform();
    g.translate(ox as f32, oy as f32);
    let c = Canvas { g, hdc, ox, oy, k: ctx.k };
    let cut = c.clip(Rect::new(0, 0, w, h));
    p.paint(&c, w, h, ctx);
    c.unclip(cut);
    g.restore(st);
}

/// After a crash: the code goes into the Crash page's box and is looked up, ready when it is opened
/// (`ShowCrashCode`).
pub fn show_crash_code(code: i64) {
    CRASH_CODE.with(|c| *c.borrow_mut() = Some(code.to_string()));
}

pub(crate) fn take_crash_code() -> Option<String> {
    CRASH_CODE.with(|c| c.borrow_mut().take())
}

// -------------------------------------------------------------------------------------------------
// The scrolling body
// -------------------------------------------------------------------------------------------------

/// What a [`ScrollPage`] shows: it lays its widgets out for a width and answers them.
pub trait Content {
    /// Puts the widgets in place (`Flow`), returns nothing; the height is the flow's `y`.
    fn layout(&mut self, f: &mut Flow);
    /// A widget was used.
    fn event(&mut self, ev: Ev, ctx: &Ctx, scene: &mut Scene);
    /// Painted before the widgets, in content coordinates (the log's text, the result lines).
    fn paint_under(&mut self, _c: &Canvas, _w: i32, _scroll: i32, _view_h: i32) {}
    fn opened(&mut self, _ctx: &Ctx) {}
    /// Polled each frame; true while it has more to show.
    fn tick(&mut self, _scene: &mut Scene) -> bool {
        false
    }
    /// The content scrolls (false: it has its own, like the log, and fills the body).
    fn scrolls(&self) -> bool {
        true
    }
}

pub struct ScrollPage<C: Content> {
    pub scene: Scene,
    pub content: C,
    pub scroll: i32,
    pub height: i32,
    view: (i32, i32),
    k: f32,
    thumb_drag: Option<(i32, i32)>,
    laid_for: Option<(i32, i32, u64)>,
    pub dirty: u64,
}

impl<C: Content> ScrollPage<C> {
    pub fn new(content: C) -> ScrollPage<C> {
        ScrollPage { scene: Scene::new(1.0, th().p().surface), content, scroll: 0, height: 0, view: (0, 0), k: 1.0, thumb_drag: None, laid_for: None, dirty: 1 }
    }

    /// The content changed shape: lay it out again at the next paint.
    pub fn relayout(&mut self) {
        self.dirty += 1;
    }

    fn do_layout(&mut self, c: &Canvas, w: i32, h: i32) {
        self.scene.k = c.k;
        self.k = c.k;
        let key = (w, h, self.dirty);
        if self.laid_for == Some(key) {
            return;
        }
        self.laid_for = Some(key);
        self.scene.hide_all();
        let right = sc(c.k, 20.0);
        let mut f = Flow::new(&mut self.scene, c, (w - right).max(sc(c.k, 200.0)), h);
        self.content.layout(&mut f);
        self.height = f.y;
        self.view = (w, h);
        let max = (self.height - h).max(0);
        self.scroll = self.scroll.clamp(0, max);
    }

    fn track(&self) -> Option<(Rect, Rect)> {
        let (w, h) = self.view;
        if !self.content.scrolls() || self.height <= h || h <= 0 {
            return None;
        }
        let k = self.k;
        let track = Rect::new(w - sc(k, 8.0), 0, sc(k, 4.0), h);
        let th_ = ((h as f32 * h as f32 / self.height as f32) as i32).max(sc(k, 30.0));
        let max = (self.height - h).max(1);
        let ty = ((h - th_) as f32 * self.scroll as f32 / max as f32) as i32;
        Some((track, Rect::new(track.x, ty, track.w, th_)))
    }

    fn scroll_by(&mut self, d: i32) -> bool {
        let max = (self.height - self.view.1).max(0);
        let n = (self.scroll + d).clamp(0, max);
        let moved = n != self.scroll;
        self.scroll = n;
        moved
    }

    fn handle(&mut self, evs: Vec<Ev>, ctx: &Ctx) {
        let shifted = Ctx { origin: (ctx.origin.0, ctx.origin.1 - self.scroll), ..*ctx };
        for e in evs {
            self.content.event(e, &shifted, &mut self.scene);
        }
    }
}

impl<C: Content> CardPage for ScrollPage<C> {
    fn opened(&mut self, ctx: &Ctx) {
        self.content.opened(ctx);
        self.relayout();
    }

    fn paint(&mut self, c: &Canvas, w: i32, h: i32, _ctx: &Ctx) {
        self.do_layout(c, w, h);
        let g = c.g;
        // the content, shifted by the scroll
        g.save();
        g.translate(0.0, -(self.scroll as f32));
        let cc = Canvas { g, hdc: c.hdc, ox: c.ox, oy: c.oy - self.scroll, k: c.k };
        self.content.paint_under(&cc, w, self.scroll, h);
        self.scene.paint(&cc);
        g.translate(0.0, self.scroll as f32);
        // the scroll bar
        if let Some((track, thumb)) = self.track() {
            let p = th().p();
            g.smooth(true);
            g.fill_path(&th().rounded(track.f(), 2.0 * c.k), p.control.with_alpha(160));
            g.fill_path(&th().rounded(thumb.f(), 2.0 * c.k), if self.thumb_drag.is_some() { p.heading } else { p.muted });
        }
    }

    fn pointer(&mut self, e: Pointer, x: i32, y: i32, ctx: &Ctx) -> bool {
        let sy = y + self.scroll;
        match e {
            Pointer::Move => {
                if let Some((from, start)) = self.thumb_drag {
                    let (_, h) = self.view;
                    let max = (self.height - h).max(1);
                    if let Some((_, th_)) = self.track() {
                        let room = (h - th_.h).max(1);
                        self.scroll = (start + (y - from) * max / room).clamp(0, max);
                    }
                    return true;
                }
                self.scene.mouse_move(x, sy);
                true
            }
            Pointer::Down => {
                if let Some((track, thumb)) = self.track() {
                    if Rect::new(track.x - sc(self.k, 6.0), 0, track.w + sc(self.k, 12.0), track.h).contains(x, y) {
                        if thumb.contains(x, y) {
                            self.thumb_drag = Some((y, self.scroll));
                        } else {
                            let page = self.view.1 - sc(self.k, 40.0);
                            self.scroll_by(if y < thumb.y { -page } else { page });
                        }
                        return true;
                    }
                }
                self.scene.mouse_down(x, sy)
            }
            Pointer::Up => {
                if self.thumb_drag.take().is_some() {
                    return true;
                }
                let evs = self.scene.mouse_up(x, sy);
                let any = !evs.is_empty();
                self.handle(evs, ctx);
                self.relayout_if_needed();
                any
            }
        }
    }

    fn wheel(&mut self, delta: i32, _x: i32, _y: i32) -> bool {
        self.scroll_by(-delta * sc(self.k, 60.0) / 120)
    }

    fn char(&mut self, c: char, ctx: &Ctx) -> bool {
        if !self.scene.focused_edit() {
            return false;
        }
        let evs = self.scene.char(c);
        self.handle(evs, ctx);
        true
    }

    fn key(&mut self, vk: u16, ctrl: bool, shift: bool, ctx: &Ctx) -> bool {
        if ctrl && self.scene.focused_edit() && (vk == 0x56 || vk == 0x43) {
            let hwnd = ctx.hwnd;
            if vk == 0x56 {
                if let Some(t) = super::dialog::paste_text(hwnd) {
                    let evs = self.scene.paste(&t);
                    self.handle(evs, ctx);
                }
            } else if let Some(t) = self.scene.selected_text() {
                crate::play::launcher::sys::copy_text(hwnd.0 as isize, &t);
            }
            return true;
        }
        let edit = self.scene.focused_edit();
        let nav = matches!(vk, 0x09 | 0x0d | 0x20);
        // page up and down, home and end scroll the page when no field is being typed in
        if !edit {
            let page = self.view.1 - sc(self.k, 60.0);
            match vk {
                0x21 => return self.scroll_by(-page),
                0x22 => return self.scroll_by(page),
                0x26 => return self.scroll_by(-sc(self.k, 50.0)),
                0x28 => return self.scroll_by(sc(self.k, 50.0)),
                0x24 => return self.scroll_by(-self.height),
                0x23 => return self.scroll_by(self.height),
                _ => {}
            }
        }
        if edit || (nav && self.scene.focus.is_some()) || vk == 0x09 {
            let evs = self.scene.key_down(vk, ctrl, shift);
            self.handle(evs, ctx);
            // a focused widget moved into view
            if let Some(i) = self.scene.focus {
                let r = self.scene.ws[i].r;
                if r.y < self.scroll {
                    self.scroll = r.y;
                } else if r.bottom() > self.scroll + self.view.1 {
                    self.scroll = r.bottom() - self.view.1;
                }
            }
            return true;
        }
        false
    }

    fn tick(&mut self) -> bool {
        let a = self.scene.step();
        let b = self.content.tick(&mut self.scene);
        if b {
            self.relayout();
        }
        a || b || self.scene.animating()
    }

    fn blinking(&self) -> bool {
        self.scene.focused_edit()
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        let sy = y + self.scroll;
        if self.scene.text_cursor_at(x, sy) {
            Cursor::IBeam
        } else if self.scene.hand_at(x, sy) {
            Cursor::Hand
        } else {
            Cursor::Arrow
        }
    }
}

impl<C: Content> ScrollPage<C> {
    fn relayout_if_needed(&mut self) {
        // widgets may have changed text or visibility in `event`: lay out again
        self.dirty += 1;
    }
}

// -------------------------------------------------------------------------------------------------
// Flow: the helpers `MainForm.cs` builds a card's column from
// -------------------------------------------------------------------------------------------------

pub struct Flow<'a> {
    pub scene: &'a mut Scene,
    pub c: &'a Canvas<'a>,
    pub w: i32,
    pub view_h: i32,
    pub y: i32,
    pub k: f32,
}

impl<'a> Flow<'a> {
    pub fn new(scene: &'a mut Scene, c: &'a Canvas<'a>, w: i32, view_h: i32) -> Flow<'a> {
        Flow { k: c.k, scene, c, w, view_h, y: 0 }
    }

    pub fn s(&self, v: f32) -> i32 {
        sc(self.k, v)
    }

    pub fn gap(&mut self, v: f32) {
        self.y += self.s(v);
    }

    fn text_h(&self, text: &str, font: &FontSpec, w: i32) -> i32 {
        self.c.measure(text, font, w, WRAP).1
    }

    /// `SectionLabel`: margin (1, 14, 0, 8).
    pub fn section(&mut self, id: Wid, text: &str) {
        let t = th();
        let shown = t.case(text);
        self.y += self.s(14.0);
        let h = self.c.measure(&shown, &t.section(), 0, ONE).1;
        let r = Rect::new(self.s(1.0), self.y, self.w, h);
        let wd = self.scene.put(id, || Kind::Section { text: String::new() }, r);
        wd.kind = Kind::Section { text: shown };
        self.y += h + self.s(8.0);
    }

    /// `GroupHeading`.
    pub fn group(&mut self, id: Wid, text: &str, first: bool) {
        let shell = th().d.shell();
        let shelled = shell != "classic";
        let h = self.s(if first { if shelled { 40.0 } else { 34.0 } } else if shelled { 74.0 } else { 64.0 });
        let r = Rect::new(0, self.y, self.w, h);
        let wd = self.scene.put(id, || Kind::Group { text: String::new(), first }, r);
        wd.kind = Kind::Group { text: text.to_owned(), first };
        self.y += h + self.s(2.0);
    }

    /// A paragraph in `font` and `color`, wrapped at `max` dip, with the given top and bottom margins.
    pub fn paragraph(&mut self, id: Wid, text: &str, font: FontSpec, color: Color, max: f32, left: f32, before: f32, after: f32) -> Rect {
        let w = self.s(max).min(self.w - self.s(left));
        self.y += self.s(before);
        let h = if text.is_empty() { 0 } else { self.text_h(text, &font, w) };
        let r = Rect::new(self.s(left), self.y, w, h);
        let wd = self.scene.put(id, || Kind::Text { text: String::new(), font: font.clone(), color, wrap: true }, r);
        wd.kind = Kind::Text { text: text.to_owned(), font, color, wrap: true };
        wd.visible = !text.is_empty();
        self.y += h + self.s(after);
        r
    }

    /// `Note`: body text under a heading, margin (1, 8, 0, 8), 660 dip wide.
    pub fn note(&mut self, id: Wid, text: &str) -> Rect {
        self.paragraph(id, text, th().body(), th().p().body, 660.0, 1.0, 8.0, 8.0)
    }

    pub fn note_in(&mut self, id: Wid, text: &str, color: Color) -> Rect {
        self.paragraph(id, text, th().body(), color, 660.0, 1.0, 0.0, 4.0)
    }

    /// A row of `Pill`s that wraps, each `text width + 52` by 44 with 12 between and 8 under.
    pub fn pills(&mut self, items: &[(Wid, String, bool, bool)]) {
        let mut x = 0;
        let mut y = self.y;
        let (bh, gap) = (self.s(44.0), self.s(12.0));
        for (id, text, primary, shown) in items {
            let wpx = pill_text_width(self.c, text, 9.75) + self.s(52.0);
            if !*shown {
                let _ = self.scene.put(*id, || Kind::Pill { text: String::new(), pt: 9.75, primary: super::anim::Fader::new(180.0) }, Rect::new(0, 0, 0, 0)).visible = false;
                continue;
            }
            if x > 0 && x + wpx > self.w {
                x = 0;
                y += bh + self.s(8.0);
            }
            self.scene.pill(*id, text, *primary, 9.75, Rect::new(x, y, wpx, bh));
            x += wpx + gap;
        }
        self.y = y + bh + self.s(8.0) + self.s(4.0);
    }

    /// `SegmentRowOf`: `columns` equal places, the pills in the first of them, 46 high.
    pub fn segment(&mut self, columns: usize, items: &[(Wid, String, bool)]) {
        let gap = self.s(12.0);
        let cw = (self.w - gap * (columns as i32 - 1)) / columns as i32;
        let h = self.s(46.0);
        for (i, (id, text, on)) in items.iter().enumerate() {
            self.scene.pill(*id, text, *on, 9.75, Rect::new(i as i32 * (cw + gap), self.y, cw, h));
        }
        self.y += h + self.s(6.0);
    }

    /// `OptionRow`: a name, then a picker, 44 high; the name's column is 190 wide.
    pub fn option_row(&mut self, label_id: Wid, label: &str, picker_id: Wid, items: &[String], index: usize) {
        let t = th();
        let col = self.s(190.0);
        let h = self.s(44.0);
        let lr = Rect::new(self.s(1.0), self.y, col - self.s(9.0), h);
        let wd = self.scene.put(label_id, || Kind::Text { text: String::new(), font: t.body(), color: t.p().text, wrap: false }, lr);
        wd.kind = Kind::Text { text: label.to_owned(), font: t.body(), color: t.p().text, wrap: false };
        let pr = Rect::new(col, self.y + self.s(3.0), self.w - col, h - self.s(6.0));
        let wd = self.scene.put(picker_id, || Kind::Picker { items: Vec::new(), index: 0, open: false }, pr);
        if let Kind::Picker { items: it, index: ix, .. } = &mut wd.kind {
            *it = items.to_vec();
            *ix = index;
        }
        self.y += h + self.s(6.0);
    }

    /// `BoxCheck` with margin (0, 6, 0, 4).
    pub fn check(&mut self, id: Wid, text: &str, indent: f32) -> Rect {
        let t = th();
        self.y += self.s(6.0);
        let tw = self.c.measure(text, &t.body(), 0, ONE).0;
        let th_ = self.c.measure(text, &t.body(), 0, ONE).1;
        let w = (self.s(32.0) + tw).min(self.w - self.s(indent));
        let h = self.s(28.0).max(th_ + self.s(6.0));
        let r = Rect::new(self.s(indent), self.y, w, h);
        let wd = self.scene.put(id, || Kind::Check { text: String::new(), checked: false, fade: super::anim::Fader::new(140.0) }, r);
        if let Kind::Check { text: tx, .. } = &mut wd.kind {
            *tx = text.to_owned();
        }
        self.y += h + self.s(4.0);
        r
    }

    /// A link, `Small` text, `after` dip under.
    pub fn link(&mut self, id: Wid, text: &str, look: LinkLook, bold: bool, pt: f32, left: f32, before: f32, after: f32) -> Rect {
        let t = th();
        self.y += self.s(before);
        let spec = t.pick(if bold { "Text Bold" } else { "Text Regular" }, pt);
        let (w, h) = self.c.measure(text, &spec, 0, ONE);
        let r = Rect::new(self.s(left), self.y, w + self.s(2.0), h);
        let wd = self.scene.put(id, || Kind::Link { text: String::new(), look, bold, pt }, r);
        wd.kind = Kind::Link { text: text.to_owned(), look, bold, pt };
        self.y += h + self.s(after);
        r
    }

    /// A text field `h` dip high across `w` px from x.
    pub fn edit(&mut self, id: Wid, x: i32, w: i32, h: f32, hint: &str, pill: bool) -> Rect {
        let r = Rect::new(x, self.y, w, self.s(h));
        let wd = self.scene.put(id, || Kind::Edit(Edit { pt: 9.75, ..Edit::default() }), r);
        if let Kind::Edit(e) = &mut wd.kind {
            e.hint = hint.to_owned();
            e.pill = pill;
        }
        r
    }

    /// Pill buttons, then bottom padding (the card's `Padding`).
    pub fn end(&mut self) {
        self.y += self.s(10.0);
    }
}

pub fn draw_rect_line(g: &Graphics, r: Rect, c: Color) {
    g.draw_rect(RectF::new(r.x as f32, r.y as f32, r.w as f32 - 1.0, r.h as f32 - 1.0), Pen::new(c, 1.0));
}
