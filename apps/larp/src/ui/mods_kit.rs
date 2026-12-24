// Ported from Ignition's Dialog.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The pieces the Mods and Saves pages and their windows are made of: `PillButton`, `PillRadio`, `BoxCheck`
//! and `DialogHeader` (Dialog.cs), a text box, a scroll bar, the popup windows (`Dialog.Show`, drawn
//! over the window as a stack of overlays: a popup answers with a callback instead of blocking), Windows'
//! file pickers, the clipboard and the picture decoder. Based on Ignition by zro (MIT).
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::path::PathBuf;


use super::anim::{Fader, mix};
use super::controls::Canvas;
use super::gdi::{FontSpec, Tf};
use super::gdip::{Color, Fill, Image, Pen, Rect, RectF};
use super::lang;
use super::page::{Cursor, PageEvent};
use super::theme::{rounded_exact, th};

pub const LINE: Tf = Tf(Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0);
pub const LINE_V: Tf = Tf(Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0 | Tf::V_CENTER.0);
pub const WRAP: Tf = Tf(Tf::NO_PADDING.0 | Tf::WORD_BREAK.0 | Tf::END_ELLIPSIS.0);
pub const WRAP_FREE: Tf = Tf(Tf::NO_PADDING.0 | Tf::WORD_BREAK.0);
pub const CENTER: Tf = Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0);
pub const NOPAD: Tf = Tf::NO_PADDING;

/// `kit::sc` at the canvas's scale.
pub fn s(c: &Canvas, v: f32) -> i32 {
    super::kit::sc(c.k, v)
}

/// Draws in a child's coordinates: the origin moves to (x, y) for the closure.
pub fn at<R>(c: &Canvas, x: i32, y: i32, f: impl FnOnce(&Canvas) -> R) -> R {
    c.g.translate(x as f32, y as f32);
    let c2 = Canvas { g: c.g, hdc: c.hdc, ox: c.ox + x, oy: c.oy + y, k: c.k };
    let r = f(&c2);
    c.g.translate(-(x as f32), -(y as f32));
    r
}

pub use super::controls::Clip;

/// A clip over both the GDI+ drawing and the GDI text ([`Canvas::clip`]).
pub fn clip(c: &Canvas, r: Rect) -> Clip {
    c.clip(r)
}

pub fn unclip(c: &Canvas, cl: Clip) {
    c.unclip(cl);
}

pub fn measure(c: &Canvas, text: &str, spec: &FontSpec) -> (i32, i32) {
    c.measure(text, spec, 0, NOPAD | Tf::SINGLE_LINE)
}

/// Height of wrapped text in a width.
pub fn measure_wrap(c: &Canvas, text: &str, spec: &FontSpec, w: i32) -> i32 {
    c.measure(text, spec, w.max(1), WRAP_FREE).1
}

pub fn rrect(c: &Canvas, r: RectF, radius: f32, fill: Option<Color>, line: Option<Pen>) {
    let p = rounded_exact(r, radius);
    if let Some(f) = fill {
        c.g.fill_path(&p, f);
    }
    if let Some(l) = line {
        c.g.draw_path(&p, l);
    }
}

// ---------------------------------------------------------------------------------------------
// Signals and the package
// ---------------------------------------------------------------------------------------------

thread_local! {
    static SIGNALS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    static PKG: RefCell<Option<crate::ui_logic::Package>> = const { RefCell::new(None) };
    static RUNNING: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Tells the pages something changed ("saves", "mods", "account"); they look at it in their next step.
pub fn signal(name: &'static str) {
    SIGNALS.with(|s| s.borrow_mut().push(name));
}

pub fn take_signal(name: &'static str) -> bool {
    SIGNALS.with(|s| {
        let mut s = s.borrow_mut();
        let had = s.contains(&name);
        s.retain(|n| *n != name);
        had
    })
}

/// The package the pages work on (the screenshot command and the tests set their own).
pub fn package() -> crate::ui_logic::Package {
    PKG.with(|p| p.borrow().clone()).unwrap_or_else(|| crate::ui_logic::Package::new(&super::package::root()))
}

pub fn set_package(p: Option<crate::ui_logic::Package>) {
    PKG.with(|k| *k.borrow_mut() = p);
}

pub fn account_name() -> String {
    crate::ui_logic::accounts::current().name
}

/// Whether the game runs now (`gameRunning`); tests and the screenshots say it does not.
pub fn game_running() -> bool {
    if let Some(v) = RUNNING.with(Cell::get) {
        return v;
    }
    crate::play::launcher::sys::running(crate::ui_logic::GAME_EXE_NAME)
}

pub fn set_game_running(v: Option<bool>) {
    RUNNING.with(|r| r.set(v));
}

// ---------------------------------------------------------------------------------------------
// Pill buttons (PillButton, PillRadio)
// ---------------------------------------------------------------------------------------------

/// A round-ended button: white with black bold text when primary, dark with a grey outline and white text
/// otherwise. `r` is where the page put it.
pub struct Pill {
    pub text: String,
    pub primary: bool,
    pub enabled: bool,
    pub visible: bool,
    pub size: f32,
    pub r: Rect,
    pub hover: Fader,
    pub prim: Fader,
}

impl Pill {
    pub fn new(text: &str, primary: bool, size: f32) -> Pill {
        let mut p = Pill { text: th().case(text), primary, enabled: true, visible: true, size, r: Rect::default(), hover: Fader::new(150.0), prim: Fader::new(180.0) };
        p.prim.set(primary);
        p
    }

    pub fn set_text(&mut self, text: &str) {
        self.text = th().case(text);
    }

    pub fn set_primary(&mut self, on: bool, animate: bool) {
        if self.primary == on {
            return;
        }
        self.primary = on;
        if animate { self.prim.to(on) } else { self.prim.set(on) }
    }

    /// Its fades where they end (a screenshot is one frame).
    pub fn settle(&mut self) {
        self.prim.finish();
        self.hover.finish();
    }

    /// Width of the label in the bolder of the two weights.
    pub fn text_width(&self, c: &Canvas) -> i32 {
        measure(c, &self.text, &th().pick("Display Bold", self.size)).0
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.visible && self.r.contains(x, y)
    }

    pub fn set_hover(&mut self, on: bool) {
        self.hover.to(on && self.enabled);
    }

    pub fn step(&mut self) -> bool {
        let a = self.hover.step();
        let b = self.prim.step();
        a || b
    }

    /// Paints into the container's coordinates (the canvas is the container's).
    pub fn paint(&self, c: &Canvas) {
        if !self.visible {
            return;
        }
        let t = th();
        let p = t.p();
        let k = c.k;
        if t.d.shell() == "rafa" {
            return self.paint_rafa(c);
        }
        at(c, self.r.x, self.r.y, |c| {
            c.g.smooth(true);
            let r = RectF::new(1.0, 1.0, self.r.w as f32 - 3.0, self.r.h as f32 - 3.0);
            let h = if self.enabled { self.hover.value } else { 0.0 };
            let pv = self.prim.value;
            let path = rounded_exact(r, r.h / 2.0);
            let dark = mix(p.control, p.control_hover, h);
            let light = if !self.enabled { p.disabled } else { mix(p.primary, p.primary_hover, h) };
            c.g.fill_path(&path, mix(dark, light, pv));
            if pv < 0.99 {
                let line = mix(p.control_line, p.control_line_focus, h);
                c.g.draw_path(&path, Pen::new(Color::argb((255.0 * (1.0 - pv)) as u8, line.r, line.g, line.b), 1.2 * k));
            }
            let text = mix(if self.enabled { p.control_text } else { p.disabled }, p.on_primary, pv);
            let spec = if self.primary { t.pick("Display Bold", self.size) } else { t.pick("Display Regular", self.size) };
            c.text(&self.text, &spec, Rect::new(r.x.round() as i32, r.y.round() as i32, r.w.round() as i32, r.h.round() as i32), text, CENTER);
        });
    }
}

impl Pill {
    /// The Rafa design's buttons (Launcher do Rafa's `Button.cta` and `Button.ghost`, MIT): corners of 8, the
    /// main one in the PLAY gradient, the others see-through white with a hairline that turns pink under the
    /// mouse, the labels white and bold.
    fn paint_rafa(&self, c: &Canvas) {
        let t = th();
        let k = c.k;
        at(c, self.r.x, self.r.y, |c| {
            c.g.smooth(true);
            let r = RectF::new(1.0, 1.0, self.r.w as f32 - 3.0, self.r.h as f32 - 3.0);
            let h = if self.enabled { self.hover.value } else { 0.0 };
            let path = rounded_exact(r, 8.0 * k);
            let pink = mix(Color::rgb(0xFF, 0x2A, 0x6D), Color::rgb(0xFF, 0x4F, 0x88), h);
            let orange = mix(Color::rgb(0xFF, 0x8F, 0x3D), Color::rgb(0xFF, 0xAA, 0x5C), h);
            if !self.enabled {
                c.g.fill_path(&path, Color::argb(0x10, 255, 255, 255));
            } else if self.primary {
                c.g.fill_path(&path, super::gdip::Fill::Linear(r, pink, orange, 20.0));
            } else {
                c.g.fill_path(&path, Color::argb((0x14 as f32 + 0x12 as f32 * h) as u8, 255, 255, 255));
                c.g.draw_path(&path, Pen::new(mix(Color::argb(0x33, 255, 255, 255), pink, h), 1.0));
            }
            let ink = if self.enabled { Color::WHITE } else { Color::argb(0x70, 255, 255, 255) };
            c.text(&self.text, &t.pick("Display Bold", self.size * 0.95), Rect::new(r.x.round() as i32, r.y.round() as i32, r.w.round() as i32, r.h.round() as i32), ink, CENTER);
        });
    }
}

/// The standard size of a page's small buttons (`TextWidth + S(48)` by `S(38)`).
pub fn small_button(c: &Canvas, p: &mut Pill) {
    p.r.w = p.text_width(c) + s(c, 48.0);
    p.r.h = s(c, 38.0);
}

// ---------------------------------------------------------------------------------------------
// Check box (BoxCheck)
// ---------------------------------------------------------------------------------------------

pub struct BoxCheck {
    pub text: String,
    pub checked: bool,
    pub enabled: bool,
    pub visible: bool,
    pub r: Rect,
    pub spec: FontSpec,
    pub hover: Fader,
    pub tick: Fader,
}

impl BoxCheck {
    pub fn new(text: &str, spec: FontSpec) -> BoxCheck {
        BoxCheck { text: text.to_owned(), checked: false, enabled: true, visible: true, r: Rect::default(), spec, hover: Fader::new(150.0), tick: Fader::new(140.0) }
    }
    pub fn preferred(&self, c: &Canvas) -> (i32, i32) {
        let t = measure(c, &self.text, &self.spec);
        (s(c, 32.0) + t.0, s(c, 28.0).max(t.1 + s(c, 6.0)))
    }
    pub fn set_checked(&mut self, on: bool, animate: bool) {
        self.checked = on;
        if animate { self.tick.to(on) } else { self.tick.set(on) }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.visible && self.r.contains(x, y)
    }
    pub fn step(&mut self) -> bool {
        let a = self.hover.step();
        let b = self.tick.step();
        a || b
    }
    pub fn paint(&self, c: &Canvas) {
        if !self.visible {
            return;
        }
        let p = th().p();
        at(c, self.r.x, self.r.y, |c| {
            let k = c.k;
            c.g.smooth(true);
            let d = 19.0 * k;
            let bx = RectF::new(1.0, (self.r.h as f32 - d) / 2.0, d, d);
            let cv = self.tick.value;
            c.g.draw_rect(bx, Pen::new(mix(p.muted, p.control_text, if self.enabled { self.hover.value } else { 0.0 }), 1.2 * k));
            if cv > 0.01 {
                let f = if self.enabled { p.primary } else { p.disabled };
                c.g.fill_rect(bx, Color::argb((255.0 * cv) as u8, f.r, f.g, f.b));
                let pen = Pen::new(Color::argb((255.0 * cv) as u8, p.on_primary.r, p.on_primary.g, p.on_primary.b), 2.0 * k).round();
                c.g.draw_lines(pen, &[(bx.x + d * 0.24, bx.y + d * 0.52), (bx.x + d * 0.42, bx.y + d * 0.70), (bx.x + d * 0.77, bx.y + d * 0.32)]);
            }
            let x = s(c, 32.0);
            c.text(&self.text, &self.spec, Rect::new(x, 0, self.r.w - x, self.r.h), if self.enabled { p.control_text } else { p.disabled }, LINE_V);
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Scroll bar (the dark Explorer scroll bar of an AutoScroll panel)
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct Scroll {
    pub offset: i32,
    pub content: i32,
    pub view: i32,
    drag: Option<(i32, i32)>,
    pub hot: bool,
}

impl Scroll {
    pub fn max(&self) -> i32 {
        (self.content - self.view).max(0)
    }
    pub fn needed(&self) -> bool {
        self.content > self.view
    }
    pub fn set(&mut self, content: i32, view: i32) {
        self.content = content;
        self.view = view;
        self.offset = self.offset.clamp(0, self.max());
    }
    pub fn to(&mut self, off: i32) {
        self.offset = off.clamp(0, self.max());
    }
    pub fn wheel(&mut self, delta: i32, k: f32) {
        self.to(self.offset - (delta as f32 / 120.0 * 60.0 * k) as i32);
    }
    pub fn width(k: f32) -> i32 {
        (17.0 * k).round() as i32
    }
    /// The thumb inside the bar of height `h` (the track starts at 0).
    pub fn thumb(&self, h: i32) -> (i32, i32) {
        if !self.needed() {
            return (0, 0);
        }
        let len = ((h as f32 * self.view as f32 / self.content as f32) as i32).max(30).min(h);
        let pos = if self.max() == 0 { 0 } else { ((h - len) as f32 * self.offset as f32 / self.max() as f32) as i32 };
        (pos, len)
    }
    /// A press on the bar at y (relative to the bar's top); starts a drag or pages.
    pub fn press(&mut self, y: i32, h: i32) {
        let (pos, len) = self.thumb(h);
        if y >= pos && y < pos + len {
            self.drag = Some((y, self.offset));
        } else {
            let page = self.view - 40;
            self.to(self.offset + if y < pos { -page } else { page });
        }
    }
    pub fn drag_to(&mut self, y: i32, h: i32) -> bool {
        let Some((y0, off0)) = self.drag else { return false };
        let (_, len) = self.thumb(h);
        let span = (h - len).max(1);
        self.to(off0 + ((y - y0) as f32 * self.max() as f32 / span as f32) as i32);
        true
    }
    pub fn release(&mut self) -> bool {
        self.drag.take().is_some()
    }
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }
    /// Paints the bar in a rectangle of the canvas.
    pub fn paint(&self, c: &Canvas, r: Rect) {
        if !self.needed() {
            return;
        }
        let p = th().p();
        let k = c.k;
        c.g.smooth(true);
        c.g.fill_rect(r.f(), mix(p.surface, Color::BLACK, 0.22));
        let (pos, len) = self.thumb(r.h);
        let t = RectF::new(r.x as f32 + 4.0 * k, (r.y + pos) as f32, r.w as f32 - 8.0 * k, len as f32);
        let col = if self.hot || self.drag.is_some() { Color::rgb(166, 166, 166) } else { Color::rgb(122, 122, 122) };
        c.g.fill_path(&rounded_exact(t, t.w / 2.0), col);
    }
}

// ---------------------------------------------------------------------------------------------
// Text box
// ---------------------------------------------------------------------------------------------

/// A one-line text box with a caret, a selection and the clipboard (the Win32 EDIT of the original).
pub struct TextField {
    pub text: Vec<char>,
    pub caret: usize,
    anchor: usize,
    pub focused: bool,
    pub max_len: usize,
    pub r: Rect,
    pub spec: FontSpec,
    /// Pixels the text is scrolled left.
    scroll: i32,
    dragging: bool,
    pub changed: bool,
    /// The scale of the last paint (text is measured at it).
    k: f32,
}

impl TextField {
    pub fn new(spec: FontSpec) -> TextField {
        TextField { text: Vec::new(), caret: 0, anchor: 0, focused: false, max_len: 200, r: Rect::default(), spec, scroll: 0, dragging: false, changed: false, k: 1.0 }
    }
    pub fn value(&self) -> String {
        self.text.iter().collect()
    }
    pub fn set(&mut self, v: &str) {
        self.text = v.chars().take(self.max_len).collect();
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.scroll = 0;
    }
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }
    fn sel(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }
    fn delete_selection(&mut self) -> bool {
        let (a, b) = self.sel();
        if a == b {
            return false;
        }
        self.text.drain(a..b);
        self.caret = a;
        self.anchor = a;
        self.changed = true;
        true
    }
    fn insert(&mut self, s: &str) {
        self.delete_selection();
        for ch in s.chars().filter(|c| !c.is_control()) {
            if self.text.len() >= self.max_len {
                break;
            }
            self.text.insert(self.caret, ch);
            self.caret += 1;
        }
        self.anchor = self.caret;
        self.changed = true;
    }
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// A key; true when used.
    pub fn key(&mut self, vk: u32, ctrl: bool, shift: bool) -> bool {
        if !self.focused {
            return false;
        }
        match vk {
            0x25 => self.caret = if ctrl { 0 } else { self.caret.saturating_sub(1) },
            0x27 => self.caret = if ctrl { self.text.len() } else { (self.caret + 1).min(self.text.len()) },
            0x24 => self.caret = 0,
            0x23 => self.caret = self.text.len(),
            0x08 => {
                if !self.delete_selection() && self.caret > 0 {
                    self.caret -= 1;
                    self.text.remove(self.caret);
                    self.anchor = self.caret;
                    self.changed = true;
                }
                return true;
            }
            0x2E => {
                if !self.delete_selection() && self.caret < self.text.len() {
                    self.text.remove(self.caret);
                    self.changed = true;
                }
                return true;
            }
            0x41 if ctrl => {
                self.select_all();
                return true;
            }
            0x43 | 0x58 if ctrl => {
                let (a, b) = self.sel();
                if a != b {
                    let t: String = self.text[a..b].iter().collect();
                    clipboard_set(&t);
                    if vk == 0x58 {
                        self.delete_selection();
                    }
                }
                return true;
            }
            0x56 if ctrl => {
                if let Some(t) = clipboard_get() {
                    self.insert(t.lines().next().unwrap_or(""));
                }
                return true;
            }
            _ => return false,
        }
        if !shift {
            self.anchor = self.caret;
        }
        true
    }

    pub fn ch(&mut self, u: u16) -> bool {
        if !self.focused {
            return false;
        }
        match char::from_u32(u32::from(u)) {
            Some(c) if !c.is_control() => {
                self.insert(&c.to_string());
                true
            }
            _ => false,
        }
    }

    fn x_of(&self, idx: usize) -> i32 {
        let pre: String = self.text[..idx.min(self.text.len())].iter().collect();
        if pre.is_empty() { 0 } else { super::gdi::measure_text(&pre, &super::gdi::font(&self.spec, 96.0 * self.k), 0, NOPAD | Tf::SINGLE_LINE).0 }
    }

    fn index_at(&self, x: i32) -> usize {
        let mut best = 0;
        for i in 0..=self.text.len() {
            if self.x_of(i) - self.scroll <= x {
                best = i;
            } else {
                break;
            }
        }
        if best < self.text.len() {
            let (a, b) = (self.x_of(best) - self.scroll, self.x_of(best + 1) - self.scroll);
            if x - a > (b - a) / 2 {
                best += 1;
            }
        }
        best
    }

    /// A press at x (relative to the text's left edge).
    pub fn press(&mut self, x: i32, shift: bool) {
        self.focused = true;
        self.caret = self.index_at(x);
        if !shift {
            self.anchor = self.caret;
        }
        self.dragging = true;
    }
    pub fn drag(&mut self, x: i32) {
        if self.dragging {
            self.caret = self.index_at(x);
        }
    }
    pub fn release(&mut self) {
        self.dragging = false;
    }

    /// Paints the text, selection and caret in the rectangle (the canvas's coordinates), which has no border.
    pub fn paint(&mut self, c: &Canvas, r: Rect, ink: Color, hint: &str) {
        let p = th().p();
        let w = r.w;
        self.k = c.k;
        let cx = self.x_of(self.caret);
        if cx - self.scroll > w - 2 {
            self.scroll = cx - w + 2;
        }
        if cx - self.scroll < 0 {
            self.scroll = cx;
        }
        let total = self.x_of(self.text.len());
        if total - self.scroll < w {
            self.scroll = (total - w + 2).max(0);
        }
        let cl = clip(c, r);
        let (a, b) = self.sel();
        let fh = measure(c, "Xg", &self.spec).1;
        let ty = r.y + (r.h - fh) / 2;
        if self.focused && a != b {
            let (xa, xb) = (self.x_of(a) - self.scroll, self.x_of(b) - self.scroll);
            c.g.fill_rect(RectF::new((r.x + xa) as f32, ty as f32, (xb - xa) as f32, fh as f32), Color::argb(110, p.accent.r, p.accent.g, p.accent.b));
        }
        if self.text.is_empty() {
            c.text(hint, &self.spec, Rect::new(r.x, ty, w, fh + 2), p.muted, LINE);
        } else {
            c.text(&self.value(), &self.spec, Rect::new(r.x - self.scroll, ty, total + 8, fh + 2), ink, NOPAD | Tf::SINGLE_LINE);
        }
        if self.focused && ((super::anim::now() / 530.0) as i64) % 2 == 0 {
            c.g.fill_rect(RectF::new((r.x + cx - self.scroll) as f32, ty as f32, c.k.max(1.0), fh as f32), ink);
        }
        unclip(c, cl);
    }
}

// ---------------------------------------------------------------------------------------------
// The clipboard, file pickers, pictures
// ---------------------------------------------------------------------------------------------

pub fn clipboard_set(text: &str) {
    crate::play::launcher::sys::copy_text(0, text);
}

pub fn clipboard_get() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: the clipboard is opened and closed here; the block is locked while it is read and its text is copied.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 || OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let mut out = None;
        let h = GetClipboardData(CF_UNICODETEXT);
        if !h.is_null() {
            let p = GlobalLock(h).cast::<u16>();
            if !p.is_null() {
                let mut n = 0;
                while n < (1 << 20) && *p.add(n) != 0 {
                    n += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}

/// Windows' file or folder picker.
fn pick(title: &str, filters: &[(&str, &str)], save_name: Option<&str>, folder: bool, save: bool) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FILEOPENDIALOGOPTIONS, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog, SIGDN_FILESYSPATH};
    use windows::core::{HSTRING, PCWSTR};
    // SAFETY: COM on this thread, the dialog's own calls; the path is freed after it is copied.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileDialog = if save { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()? } else { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()? };
        let mut opts = dialog.GetOptions().ok()?.0 | FOS_FORCEFILESYSTEM.0;
        if folder {
            opts |= FOS_PICKFOLDERS.0;
        }
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(opts)).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        let names: Vec<HSTRING> = filters.iter().map(|f| HSTRING::from(f.0)).collect();
        let specs: Vec<HSTRING> = filters.iter().map(|f| HSTRING::from(f.1)).collect();
        let spec: Vec<COMDLG_FILTERSPEC> = names.iter().zip(&specs).map(|(n, p)| COMDLG_FILTERSPEC { pszName: PCWSTR(n.as_ptr()), pszSpec: PCWSTR(p.as_ptr()) }).collect();
        if !spec.is_empty() {
            dialog.SetFileTypes(&spec).ok()?;
        }
        if let Some(n) = save_name {
            dialog.SetFileName(&HSTRING::from(n)).ok()?;
            dialog.SetDefaultExtension(&HSTRING::from("zip")).ok()?;
        }
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

pub fn pick_zip_open(title: &str) -> Option<PathBuf> {
    pick(title, &[("Zip files", "*.zip")], None, false, false)
}
pub fn pick_zip_save(title: &str, name: &str) -> Option<PathBuf> {
    pick(title, &[("Zip files", "*.zip")], Some(name), false, true)
}
pub fn pick_folder(title: &str) -> Option<PathBuf> {
    pick(title, &[], None, true, false)
}
pub fn pick_picture(title: &str) -> Option<PathBuf> {
    pick(title, &[("Pictures", "*.png;*.jpg;*.jpeg;*.bmp;*.gif")], None, false, false)
}

/// Decodes a picture held in memory (JPEG, PNG ...) with WIC, scaled down to `max_w` wide.
pub fn decode_bytes(bytes: &[u8], max_w: u32) -> Option<Image> {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic, WICBitmapPaletteTypeCustom,
        WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    // SAFETY: WIC's own calls on this thread; the stream reads `bytes`, which outlive the decode below.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (mut ow, mut oh) = (w, h);
        let src: IWICBitmapSource = if max_w > 0 && w > max_w {
            ow = max_w;
            oh = ((h as f64 * max_w as f64 / w as f64).round() as u32).max(1);
            let sc = factory.CreateBitmapScaler().ok()?;
            sc.Initialize(&conv, ow, oh, WICBitmapInterpolationModeHighQualityCubic).ok()?;
            sc.into()
        } else {
            conv.into()
        };
        let mut pixels = vec![0u8; (ow * oh * 4) as usize];
        src.CopyPixels(std::ptr::null(), ow * 4, &mut pixels).ok()?;
        Some(Image::from_pbgra(ow as i32, oh as i32, pixels))
    }
}

// ---------------------------------------------------------------------------------------------
// The header of a popup or card (DialogHeader)
// ---------------------------------------------------------------------------------------------

/// Where the caption, the title and the text under the header start (`DialogHeader.TextLeft`).
pub fn header_text_left(c: &Canvas) -> i32 {
    super::kit::header_text_left(c.k)
}

/// `DialogHeader.PreferredHeight` (one table for the overlays and the dialog windows: `kit`).
pub fn header_height(c: &Canvas) -> i32 {
    super::kit::header_height(c.k)
}

/// The close button's rectangle in a header of width `w`.
pub fn header_close(c: &Canvas, w: i32) -> Rect {
    super::kit::close_rect(w, c.k)
}

/// Paints a popup's header (the mark, the title in the design's way, the line, the cross).
pub fn paint_header(c: &Canvas, w: i32, title: &str, close_hover: f32) {
    let t = th();
    let p = t.p();
    let k = c.k;
    let g = c.g;
    g.smooth(true);
    let sv = |v: f32| (v * k).round() as i32;
    let text_left = header_text_left(c);
    match t.d.shell() {
        "showcase" => {
            super::mark::draw(g, RectF::new(sv(34.0) as f32, sv(26.0) as f32, sv(32.0) as f32, sv(32.0) as f32), 1.0);
            c.text(title, &t.pick("Display Black", 20.0), Rect::new(sv(80.0), sv(26.0), w, sv(32.0)), p.heading, Tf(NOPAD.0 | Tf::V_CENTER.0));
            g.draw_line(Pen::new(p.surface_line, 1.0), sv(34.0) as f32, sv(78.0) as f32, (w - sv(34.0)) as f32, sv(78.0) as f32);
        }
        "dashboard" => {
            g.fill_rect(RectF::new(sv(36.0) as f32, (sv(42.0) - sv(13.0)) as f32, sv(4.0) as f32, sv(26.0) as f32), p.accent);
            c.text(title, &t.display(23.0), Rect::new(sv(50.0), sv(24.0), w, sv(36.0)), p.heading, NOPAD);
            g.draw_line(Pen::new(p.surface_line, 1.0), 0.0, sv(80.0) as f32, w as f32, sv(80.0) as f32);
        }
        "library" => {
            let f = t.display(27.0);
            c.text(title, &f, Rect::new(text_left - sv(1.0), sv(30.0), w, sv(48.0)), p.heading, NOPAD);
            let th_ = measure(c, title, &f).1;
            rrect(c, RectF::new(text_left as f32, (sv(34.0) + th_) as f32, sv(36.0) as f32, sv(4.0) as f32), sv(2.0) as f32, Some(p.accent), None);
        }
        // the Rafa design's popups: the title alone, pink, over a line (as `kit::paint_header`)
        "rafa" => {
            let f = t.pick("Text Black", 15.0);
            c.text(&title.to_uppercase(), &f, Rect::new(text_left, sv(28.0), w - text_left - sv(60.0), sv(36.0)), p.accent, Tf(NOPAD.0 | Tf::V_CENTER.0));
            g.draw_line(Pen::new(p.surface_line, k.max(1.0)), text_left as f32, sv(78.0) as f32, (w - sv(36.0)) as f32, sv(78.0) as f32);
        }
        _ => {
            super::mark::draw(g, RectF::new(sv(40.0) as f32, sv(44.0) as f32, sv(58.0) as f32, sv(58.0) as f32), 1.0);
            c.text("Mangrove", &t.pick("Text Bold", 8.25), Rect::new(text_left + sv(2.0), sv(40.0), w, sv(20.0)), p.heading, NOPAD);
            c.text(title, &t.pick("Display Regular", 28.0), Rect::new(text_left - sv(3.0), sv(56.0), w, sv(56.0)), p.heading, NOPAD);
            g.draw_line(Pen::new(p.surface_line, 1.0), text_left as f32, sv(126.0) as f32, (w - sv(44.0)) as f32, sv(126.0) as f32);
        }
    }
    let r = header_close(c, w);
    let (cx, cy, a) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0, 6.0 * k);
    let pen = Pen::new(mix(p.muted, p.heading, close_hover), 1.3 * k);
    g.draw_line(pen, cx - a, cy - a, cx + a, cy + a);
    g.draw_line(pen, cx - a, cy + a, cx + a, cy - a);
}

pub fn body_font() -> FontSpec {
    th().pick("Text Regular", 11.25)
}

// ---------------------------------------------------------------------------------------------
// Overlays: the popup windows, drawn over the main window, one on top of another
// ---------------------------------------------------------------------------------------------

/// A popup window of the original (`Dialog`, `SaveWindow`, ...): modal, so while one is open it gets every
/// input message of the window.
pub trait Overlay {
    fn paint(&mut self, c: &Canvas, w: i32, h: i32);
    fn event(&mut self, e: &PageEvent);
    fn step(&mut self) -> bool {
        false
    }
    fn done(&self) -> bool;
    fn cursor(&self, _x: i32, _y: i32) -> Cursor {
        Cursor::Arrow
    }
}

thread_local! {
    static STACK: RefCell<Vec<Box<dyn Overlay>>> = const { RefCell::new(Vec::new()) };
    static PENDING: RefCell<Vec<Box<dyn Overlay>>> = const { RefCell::new(Vec::new()) };
}

pub fn open(o: Box<dyn Overlay>) {
    PENDING.with(|p| p.borrow_mut().push(o));
}

fn flush() {
    let new: Vec<Box<dyn Overlay>> = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    STACK.with(|s| s.borrow_mut().extend(new));
}

/// Whether a popup is open.
pub fn active() -> bool {
    flush();
    STACK.with(|s| !s.borrow().is_empty())
}

/// Paints the popups, bottom first, over the whole window (`c` at the window's origin).
pub fn paint(c: &Canvas, w: i32, h: i32) {
    flush();
    STACK.with(|s| {
        let mut s = s.borrow_mut();
        for o in s.iter_mut() {
            c.g.reset_transform();
            c.g.reset_clip();
            o.paint(c, w, h);
        }
    });
}

/// Gives an input message to the top popup; true when there is one (it takes everything).
pub fn event(e: &PageEvent) -> bool {
    flush();
    let Some(mut top) = STACK.with(|s| s.borrow_mut().pop()) else { return false };
    top.event(e);
    if !top.done() {
        STACK.with(|s| s.borrow_mut().push(top));
    }
    flush();
    true
}

/// One frame of the popups' animation; true while something moves.
pub fn step() -> bool {
    flush();
    STACK.with(|s| {
        let mut any = false;
        for o in s.borrow_mut().iter_mut() {
            any |= o.step();
        }
        any
    })
}

pub fn cursor(x: i32, y: i32) -> Option<Cursor> {
    flush();
    STACK.with(|s| s.borrow().last().map(|o| o.cursor(x, y)))
}

/// Closes every popup (the window is going or the page changed under them).
pub fn clear() {
    STACK.with(|s| s.borrow_mut().clear());
    PENDING.with(|p| p.borrow_mut().clear());
}

/// A soft drop shadow round a popup (CS_DROPSHADOW).
pub fn shadow(c: &Canvas, r: Rect) {
    let k = c.k;
    c.g.smooth(true);
    for i in (1..=6).rev() {
        let d = i as f32 * 2.0 * k;
        let rr = RectF::new(r.x as f32 - d + 2.0 * k, r.y as f32 - d + 6.0 * k, r.w as f32 + 2.0 * d, r.h as f32 + 2.0 * d);
        rrect(c, rr, 8.0 * k + d, Some(Color::argb(10, 0, 0, 0)), None);
    }
}

/// `Dialog.Show`: a popup with a title, a text and buttons; `then` gets the index of the button pressed
/// (the cancel index when closed by the cross or Esc).
pub struct Dialog {
    title: String,
    body: String,
    buttons: Vec<Pill>,
    primary: usize,
    cancel: usize,
    then: Option<Box<dyn FnOnce(usize)>>,
    wait_until: Option<f64>,
    waiting_text: String,
    r: Rect,
    close: Rect,
    close_f: Fader,
    drag: Option<(i32, i32)>,
    off: (i32, i32),
    result: Option<usize>,
    body_h: i32,
}

pub fn confirm(title: &str, body: &str, buttons: &[&str], primary: usize, cancel: usize, then: impl FnOnce(usize) + 'static) {
    open(Box::new(Dialog::new(title, body, buttons, primary, cancel, 0, Box::new(then))));
}

pub fn message(title: &str, body: &str) {
    open(Box::new(Dialog::new(title, body, &[&lang::t("OK")], 0, 0, 0, Box::new(|_| {}))));
}

impl Dialog {
    pub fn new(title: &str, body: &str, buttons: &[&str], primary: usize, cancel: usize, wait_secs: u32, then: Box<dyn FnOnce(usize)>) -> Dialog {
        let pills: Vec<Pill> = buttons.iter().enumerate().map(|(i, t)| Pill::new(t, i == primary, 11.0)).collect();
        Dialog {
            title: title.to_owned(),
            body: body.to_owned(),
            buttons: pills,
            primary,
            cancel,
            then: Some(then),
            wait_until: (wait_secs > 0).then(|| super::anim::now() + f64::from(wait_secs) * 1000.0),
            waiting_text: String::new(),
            r: Rect::default(),
            close: Rect::default(),
            close_f: Fader::new(150.0),
            drag: None,
            off: (0, 0),
            result: None,
            body_h: 0,
        }
    }

    fn finish(&mut self, i: usize) {
        if self.result.is_none() {
            self.result = Some(i);
            if let Some(f) = self.then.take() {
                f(i);
            }
        }
    }

    fn waiting(&self) -> bool {
        self.wait_until.is_some_and(|t| super::anim::now() < t)
    }

    /// The popup's size and its parts for the canvas's scale.
    fn layout(&mut self, c: &Canvas, w: i32, h: i32) {
        let left = header_text_left(c);
        let right = s(c, 44.0);
        let (bh, gap) = (s(c, 54.0), s(c, 16.0));
        let widths: Vec<i32> = self.buttons.iter().map(|b| s(c, 170.0).max(b.text_width(c) + s(c, 64.0))).collect();
        let row: i32 = widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1);
        let ww = s(c, 780.0).max(row + left + right).min(w - s(c, 20.0));
        let hh = header_height(c);
        self.body_h = measure_wrap(c, &self.body, &body_font(), ww - left - right);
        let y = (hh + s(c, 110.0)).max(hh + s(c, 18.0) + self.body_h + s(c, 56.0));
        let total = y + bh + s(c, 36.0);
        let x0 = (w - ww) / 2 + self.off.0;
        let y0 = ((h - total) / 2 + self.off.1).max(0);
        self.r = Rect::new(x0, y0, ww, total);
        let mut x = ww - right;
        for i in (0..self.buttons.len()).rev() {
            x -= widths[i];
            self.buttons[i].r = Rect::new(x, y, widths[i], bh);
            x -= gap;
        }
        self.close = header_close(c, ww);
    }
}

impl Overlay for Dialog {
    fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        if let Some(t) = self.wait_until {
            let left = ((t - super::anim::now()) / 1000.0).ceil().max(0.0) as i32;
            let main = &mut self.buttons[self.primary];
            if self.waiting_text.is_empty() {
                self.waiting_text = main.text.clone();
            }
            main.enabled = left == 0;
            main.text = if left > 0 { format!("{}  ({left})", self.waiting_text) } else { self.waiting_text.clone() };
        }
        self.layout(c, w, h);
        let p = th().p();
        let k = c.k;
        let r = self.r;
        shadow(c, r);
        rrect(c, r.f(), 8.0 * k, Some(p.surface), None);
        let left = header_text_left(c);
        at(c, r.x, r.y, |c| {
            paint_header(c, r.w, &self.title, self.close_f.value);
            let hh = header_height(c);
            c.text(&self.body, &body_font(), Rect::new(left, hh + s(c, 18.0), r.w - left - s(c, 44.0), self.body_h + 4), p.body, WRAP_FREE);
            for b in &self.buttons {
                b.paint(c);
            }
        });
        c.g.smooth(true);
        c.g.draw_path(&rounded_exact(RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0), 8.0 * k), Pen::new(p.surface_line, 1.0));
    }

    fn event(&mut self, e: &PageEvent) {
        let (ox, oy) = (self.r.x, self.r.y);
        match *e {
            PageEvent::Move(x, y) => {
                if let Some((dx, dy)) = self.drag {
                    self.off = (self.off.0 + x - dx, self.off.1 + y - dy);
                    self.drag = Some((x, y));
                }
                let (lx, ly) = (x - ox, y - oy);
                for b in &mut self.buttons {
                    let on = b.contains(lx, ly);
                    b.set_hover(on);
                }
                self.close_f.to(self.close.contains(lx, ly));
            }
            PageEvent::Down(x, y) => {
                let (lx, ly) = (x - ox, y - oy);
                if self.r.contains(x, y) && !self.close.contains(lx, ly) && !self.buttons.iter().any(|b| b.contains(lx, ly)) {
                    self.drag = Some((x, y));
                }
            }
            PageEvent::Up(x, y) => {
                self.drag = None;
                let (lx, ly) = (x - ox, y - oy);
                if self.close.contains(lx, ly) {
                    let c = self.cancel;
                    self.finish(c);
                    return;
                }
                if let Some(i) = self.buttons.iter().position(|b| b.contains(lx, ly) && b.enabled) {
                    self.finish(i);
                }
            }
            PageEvent::Key(0x1B, ..) => {
                let c = self.cancel;
                self.finish(c);
            }
            PageEvent::Key(0x0D, ..) => {
                if self.buttons[self.primary].enabled {
                    let i = self.primary;
                    self.finish(i);
                }
            }
            _ => {}
        }
    }

    fn step(&mut self) -> bool {
        let mut any = self.close_f.step();
        for b in &mut self.buttons {
            any |= b.step();
        }
        any || self.waiting()
    }

    fn done(&self) -> bool {
        self.result.is_some()
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        let (lx, ly) = (x - self.r.x, y - self.r.y);
        if self.close.contains(lx, ly) || self.buttons.iter().any(|b| b.contains(lx, ly) && b.enabled) { Cursor::Hand } else { Cursor::Arrow }
    }
}

// ---------------------------------------------------------------------------------------------
// The cover of a card (ModArt)
// ---------------------------------------------------------------------------------------------

/// `ModArt.Draw`: a picture in a box with rounded corners. A wide logo or banner is shown whole on a dark
/// ground; anything else fills the box, cut to fit, unless `whole` asks for all of it.
pub fn draw_art(c: &Canvas, img: Option<&Image>, r: RectF, radius: f32, back: Color, whole: bool) {
    if r.w < 2.0 || r.h < 2.0 {
        return;
    }
    let g = c.g;
    let st = g.save();
    // within the clip around it (a page's scrolled grid, the Rafa design's card), not in place of it
    g.clip_rect_within(Rect::new(r.x.floor() as i32, r.y.floor() as i32, r.w.ceil() as i32, r.h.ceil() as i32));
    let wide = img.is_some_and(|i| i.w as f32 > i.h as f32 * 2.2);
    let ra = r.w / r.h;
    let ia = img.map_or(ra, |i| i.w as f32 / i.h as f32);
    let fill = img.is_some() && !wide && (!whole || (ia / ra - 1.0).abs() < 0.08);
    if !fill {
        g.fill_rect(r, Fill::Linear(r, Color::rgb(24, 24, 28), Color::rgb(10, 10, 12), 90.0));
    }
    if let Some(i) = img {
        g.high_quality_images(true);
        let sc = if fill {
            (r.w / i.w as f32).max(r.h / i.h as f32)
        } else if wide {
            (r.w * 0.84 / i.w as f32).min(r.h * 0.7 / i.h as f32)
        } else {
            (r.w / i.w as f32).min(r.h / i.h as f32)
        };
        let (w, h) = (i.w as f32 * sc, i.h as f32 * sc);
        g.draw_image(i, RectF::new(r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w, h), RectF::new(0.0, 0.0, i.w as f32, i.h as f32), 1.0);
    }
    g.restore(st);
    corners(c, r, radius, back);
}

/// `ModArt.Corners`: paints what lies outside the rounded corners with the colour behind the box.
pub fn corners(c: &Canvas, r: RectF, radius: f32, back: Color) {
    let g = c.g;
    g.smooth(true);
    let mut outside = super::gdip::Path::alternate();
    outside.rect(r.inflate(1.0, 1.0));
    outside.path(&rounded_exact(r, radius));
    g.fill_path(&outside, back);
}


// ---------------------------------------------------------------------------------------------
// The frame of a popup window (the form with `DialogHeader`, shadow, a line round it, dragged by its header)
// ---------------------------------------------------------------------------------------------

pub struct Frame {
    pub title: String,
    pub r: Rect,
    pub close_f: Fader,
    off: (i32, i32),
    drag: Option<(i32, i32)>,
    pub header_h: i32,
}

/// What a message did to a frame.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum FrameHit {
    None,
    Close,
    /// Inside the frame (the message is for its content).
    Inside,
    /// Outside it (a modal swallows it).
    Outside,
}

impl Frame {
    pub fn new(title: &str) -> Frame {
        Frame { title: title.to_owned(), r: Rect::default(), close_f: Fader::new(150.0), off: (0, 0), drag: None, header_h: 0 }
    }

    /// Sizes and centres the frame in the window `w` x `h`.
    pub fn place(&mut self, c: &Canvas, w: i32, h: i32, fw: i32, fh: i32) {
        let fw = fw.min(w - s(c, 20.0));
        let fh = fh.min(h - s(c, 20.0));
        self.header_h = header_height(c);
        self.r = Rect::new((w - fw) / 2 + self.off.0, ((h - fh) / 2 + self.off.1).max(0), fw, fh);
    }

    /// The shadow, the ground and the header; the content then paints inside `at(c, r.x, r.y, ..)`.
    pub fn paint_under(&self, c: &Canvas) {
        let p = th().p();
        shadow(c, self.r);
        rrect(c, self.r.f(), 8.0 * c.k, Some(p.surface), None);
        at(c, self.r.x, self.r.y, |c| paint_header(c, self.r.w, &self.title, self.close_f.value));
    }

    pub fn paint_over(&self, c: &Canvas) {
        let r = self.r;
        c.g.smooth(true);
        c.g.draw_path(&rounded_exact(RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0), 8.0 * c.k), Pen::new(th().p().surface_line, 1.0));
    }

    /// Moves, hovers and closes; the position of a message inside is `local`.
    pub fn event(&mut self, e: &PageEvent, k: f32) -> FrameHit {
        let close = Rect::new(self.r.w - (46.0 * k).round() as i32, (12.0 * k).round() as i32, (34.0 * k).round() as i32, (30.0 * k).round() as i32);
        match *e {
            PageEvent::Move(x, y) => {
                if let Some((dx, dy)) = self.drag {
                    self.off = (self.off.0 + x - dx, self.off.1 + y - dy);
                    self.drag = Some((x, y));
                }
                self.close_f.to(close.contains(x - self.r.x, y - self.r.y));
                FrameHit::Inside
            }
            PageEvent::Down(x, y) => {
                if self.r.contains(x, y) && y - self.r.y < self.header_h && !close.contains(x - self.r.x, y - self.r.y) {
                    self.drag = Some((x, y));
                }
                if self.r.contains(x, y) { FrameHit::Inside } else { FrameHit::Outside }
            }
            PageEvent::Up(x, y) => {
                self.drag = None;
                if close.contains(x - self.r.x, y - self.r.y) {
                    FrameHit::Close
                } else if self.r.contains(x, y) {
                    FrameHit::Inside
                } else {
                    FrameHit::Outside
                }
            }
            _ => FrameHit::Inside,
        }
    }

    pub fn local(&self, e: &PageEvent) -> PageEvent {
        let (ox, oy) = (self.r.x, self.r.y);
        match *e {
            PageEvent::Move(x, y) => PageEvent::Move(x - ox, y - oy),
            PageEvent::Down(x, y) => PageEvent::Down(x - ox, y - oy),
            PageEvent::Up(x, y) => PageEvent::Up(x - ox, y - oy),
            PageEvent::RightUp(x, y) => PageEvent::RightUp(x - ox, y - oy),
            PageEvent::Wheel(x, y, d) => PageEvent::Wheel(x - ox, y - oy, d),
            o => o,
        }
    }

    pub fn step(&mut self) -> bool {
        self.close_f.step()
    }
}

/// Work on another thread whose result the page picks up in its next step.
pub struct Job<T>(std::sync::Arc<std::sync::Mutex<Option<T>>>);

impl<T: Send + 'static> Job<T> {
    pub fn spawn(f: impl FnOnce() -> T + Send + 'static) -> Job<T> {
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let s2 = slot.clone();
        // PLAY waits for it (`ui_logic::busy`)
        let running = crate::ui_logic::Running::start();
        std::thread::spawn(move || {
            let _running = running;
            let r = f();
            if let Ok(mut g) = s2.lock() {
                *g = Some(r);
            }
        });
        Job(slot)
    }
    pub fn take(&self) -> Option<T> {
        self.0.lock().ok().and_then(|mut g| g.take())
    }
}

/// What a popup's buttons tell the page that opened it (the popups answer with callbacks, which cannot
/// reach the page itself).
pub type Inbox<T> = std::rc::Rc<RefCell<Vec<T>>>;

pub fn inbox<T>() -> Inbox<T> {
    std::rc::Rc::new(RefCell::new(Vec::new()))
}

/// "11 Dec 2026, 14:15" in the PC's local time (the offset of now: close enough for a list).
pub fn date_text(t: std::time::SystemTime) -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let utc_now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: one out structure.
    unsafe { GetLocalTime(&mut st) };
    let local_now = days_from_civil(i64::from(st.wYear), i64::from(st.wMonth), i64::from(st.wDay)) * 86400 + i64::from(st.wHour) * 3600 + i64::from(st.wMinute) * 60 + i64::from(st.wSecond);
    let off = local_now - utc_now;
    let secs = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) + off;
    civil_text(secs)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `d MMM yyyy, HH:mm` for seconds since 1970 (taken as the wall clock).
pub fn civil_text(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{d} {} {y}, {:02}:{:02}", MON[(m - 1) as usize], rem / 3600, rem % 3600 / 60)
}


/// A circle with a picture in it, or the first letter of the name on the accent colour (`AccountPicture.Draw`).
pub fn draw_avatar(c: &Canvas, r: Rect, img: Option<&Image>, name: &str) {
    let g = c.g;
    g.smooth(true);
    let circle = RectF::new(r.x as f32, r.y as f32, r.w as f32 - 1.0, r.h as f32 - 1.0);
    let st = g.save();
    let mut path = super::gdip::Path::alternate();
    path.ellipse(circle);
    if let Some(i) = img {
        g.clip_path(&path);
        g.high_quality_images(true);
        let sc = (circle.w / i.w as f32).max(circle.h / i.h as f32);
        let (w, h) = (i.w as f32 * sc, i.h as f32 * sc);
        g.draw_image(i, RectF::new(circle.x + (circle.w - w) / 2.0, circle.y + (circle.h - h) / 2.0, w, h), RectF::new(0.0, 0.0, i.w as f32, i.h as f32), 1.0);
        g.restore(st);
        return;
    }
    g.restore(st);
    let p = th().p();
    g.fill_path(&path, p.accent);
    let letter = name.trim().chars().next().map_or("?".to_owned(), |c| c.to_uppercase().to_string());
    let pt = r.h as f32 * 0.42 * 72.0 / (96.0 * c.k);
    c.text(&letter, &th().pick("Text Bold", pt), r, p.on_accent, CENTER);
}

/// A file as a picture, scaled down to `max_w`.
pub fn load_picture(path: &std::path::Path, max_w: u32) -> Option<Image> {
    super::art::decode(path, max_w)
}

/// A name for a file with what a file name can't hold taken out (`SaveWindow.FileNameOf`).
pub fn file_name_of(name: &str) -> String {
    let n: String = name.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let n = n.trim().trim_end_matches('.').to_owned();
    if n.is_empty() { "save".to_owned() } else { n.chars().take(80).collect() }
}

/// A line of text with a link look (`LinkLabel`): accent, underlined under the mouse. Returns the width.
pub fn link_text(c: &Canvas, text: &str, spec: &FontSpec, x: i32, y: i32, hot: bool) -> Rect {
    let (w, h) = measure(c, text, spec);
    let col = if hot { th().link_hover } else { th().link };
    let f = if hot { spec.underlined() } else { spec.clone() };
    c.text(text, &f, Rect::new(x, y, w + 2, h + 2), col, NOPAD | Tf::SINGLE_LINE);
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_field_edits_and_selects() {
        let mut f = TextField::new(FontSpec::new("Arial", 10.0, false));
        f.focused = true;
        for ch in "hello".encode_utf16() {
            f.ch(ch);
        }
        assert_eq!(f.value(), "hello");
        f.key(0x25, false, false);
        f.key(0x08, false, false);
        assert_eq!(f.value(), "helo");
        f.key(0x41, true, false);
        f.ch(u16::from(b'x'));
        assert_eq!(f.value(), "x");
        f.key(0x24, false, false);
        f.key(0x2E, false, false);
        assert_eq!(f.value(), "");
        f.max_len = 3;
        for ch in "abcdef".encode_utf16() {
            f.ch(ch);
        }
        assert_eq!(f.value(), "abc");
        assert!(f.take_changed());
    }

    #[test]
    fn unfocused_field_ignores_keys() {
        let mut f = TextField::new(FontSpec::new("Arial", 10.0, false));
        assert!(!f.ch(u16::from(b'a')));
        assert!(!f.key(0x08, false, false));
    }

    #[test]
    fn scroll_clamps_and_the_thumb_moves() {
        let mut sc = Scroll::default();
        sc.set(1000, 400);
        assert_eq!(sc.max(), 600);
        sc.wheel(-120, 1.0);
        assert_eq!(sc.offset, 60);
        sc.wheel(120 * 50, 1.0);
        assert_eq!(sc.offset, 0);
        sc.to(10_000);
        assert_eq!(sc.offset, 600);
        let (pos, len) = sc.thumb(400);
        assert_eq!(pos + len, 400);
        sc.set(100, 400);
        assert_eq!(sc.offset, 0);
        assert!(!sc.needed());
    }

    #[test]
    fn scroll_drag_follows_the_thumb() {
        let mut sc = Scroll::default();
        sc.set(1000, 500);
        sc.press(10, 500);
        assert!(sc.dragging());
        sc.drag_to(260, 500);
        assert!(sc.offset > 0 && sc.offset <= sc.max());
        assert!(sc.release());
    }

    #[test]
    fn dates_read_like_the_original() {
        assert_eq!(civil_text(0), "1 Jan 1970, 00:00");
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(civil_text(11_017 * 86_400 + 13 * 3600 + 5 * 60), "1 Mar 2000, 13:05");
    }

    #[test]
    fn file_names_lose_what_a_file_cannot_hold() {
        assert_eq!(file_name_of("a/b:c?"), "a_b_c_");
        assert_eq!(file_name_of("  ... "), "save");
        assert_eq!(file_name_of(&"x".repeat(200)).len(), 80);
    }

    #[test]
    fn signals_are_taken_once() {
        signal("x-test");
        assert!(take_signal("x-test"));
        assert!(!take_signal("x-test"));
    }

    #[test]
    fn a_dialog_answers_once_with_its_button() {
        use std::rc::Rc;
        let got = Rc::new(Cell::new(usize::MAX));
        let g2 = got.clone();
        let mut d = Dialog::new("T", "B", &["Cancel", "OK"], 1, 0, 0, Box::new(move |i| g2.set(i)));
        d.buttons[1].r = Rect::new(10, 10, 50, 20);
        d.event(&PageEvent::Up(15, 15));
        assert_eq!(got.get(), 1);
        assert!(d.done());
        d.event(&PageEvent::Key(0x1B, false, false));
        assert_eq!(got.get(), 1, "answers once");
    }
}
