// Ported from Ignition's MainForm.Graphics.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The scrolling card body of Settings and of the Controls window: a column of rows laid out like the
//! original's `TableLayoutPanel` (group titles, small section labels, notes, option rows with their
//! choices on the right) and the controls Ignition draws there: `Segments`, `Picker` (with its
//! `ChoiceList`), `PillRadio` rows, `StopSlider`, `OptionCards`, `BoxCheck`, `PillButton` and the
//! rounded text field. Heights, margins and fonts are the C#'s. Based on Ignition by zro (MIT).

use super::anim::mix;
use super::controls::Canvas;
use super::gdi::{FontSpec, Tf};
use super::gdip::{Color, Pen, Rect, RectF};
use super::lang;
use super::theme::{rounded_exact, th};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Normal,
    Accent,
    Good,
    Bad,
}

#[derive(Clone, Debug, Default)]
pub struct Card {
    pub title: String,
    pub maker: String,
    pub about: String,
    pub status: Option<String>,
    pub good: bool,
}

#[derive(Clone, Debug)]
pub enum Widget {
    Segments(Vec<String>),
    Picker(Vec<String>),
    Pills(Vec<String>),
    Slider(Vec<String>),
    Cards(Vec<Card>),
    /// A number with minus and plus (`NumericUpDown`).
    Stepper(String),
}

#[derive(Clone, Debug)]
pub struct Btn {
    pub text: String,
    pub id: String,
    pub primary: bool,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Group { text: String, first: bool },
    Section { text: String },
    Note { text: String, tone: Tone, small: bool },
    Option { label: String, w: Widget },
    Wide(Widget),
    Check { text: String, on: bool },
    Buttons(Vec<Btn>),
    Field { value: String, browse: Option<String> },
    Values(Vec<(String, String, Tone)>),
    /// A line of a key list: the action, its key slots (a key or a combo each, an empty one to
    /// fill) and a button that puts its default keys back (`reset`). `waiting`: the slot that
    /// waits for a key press.
    Keys { label: String, slots: Vec<String>, waiting: Option<usize>, reset: bool },
    /// A line of small text with a button at its right (a recommendation and its Use).
    Advice { text: String, button: String },
    Gap(i32),
}

#[derive(Clone, Debug)]
pub struct Row {
    pub id: String,
    pub kind: Kind,
    pub index: usize,
    pub enabled: bool,
    pub visible: bool,
    /// The section label this row folds under (an index into `rows`).
    pub under: Option<usize>,
    pub collapsed: bool,
    /// Grey words a text field shows while it is empty.
    pub hint: String,
    y: i32,
    h: i32,
    shown: bool,
}

impl Row {
    pub fn new(id: &str, kind: Kind) -> Row {
        Row { id: id.to_owned(), kind, index: 0, enabled: true, visible: true, under: None, collapsed: false, hint: String::new(), y: 0, h: 0, shown: true }
    }
    pub fn hint(mut self, h: &str) -> Row {
        self.hint = h.to_owned();
        self
    }
    pub fn index(mut self, i: usize) -> Row {
        self.index = i;
        self
    }
}

/// What a click or a key changed: the row's id, the choice or check, the text of a field.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub id: String,
    pub index: usize,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    None,
    Widget(usize, usize),
    Title(usize),
    Browse(usize),
    Advice(usize),
    Minus(usize),
    Plus(usize),
}

pub struct Doc {
    pub rows: Vec<Row>,
    pub scroll: i32,
    pub content_h: i32,
    pub view_h: i32,
    width: i32,
    k: f32,
    dirty: bool,
    hot: Hit,
    open: Option<usize>,
    open_hot: Option<usize>,
    /// How far the open list is scrolled (px), when it is capped shorter than its items.
    open_scroll: i32,
    drag: Option<usize>,
    pub editing: Option<usize>,
    edit: String,
    caret: usize,
    /// The other end of the selection in the field being edited (a char index; equal to `caret` when nothing is selected).
    anchor: usize,
    text_drag: bool,
    /// What undo puts back: the text and caret before each change.
    undo: Vec<(String, usize)>,
    last_click: Option<(std::time::Instant, usize, i32)>,
    /// Where each character of a field's text starts (px from the text's left edge), by row, measured at the last paint.
    field_xs: std::cell::RefCell<Vec<(usize, String, Vec<i32>)>>,
    events: Vec<Event>,
    /// Where the body sits in the window's coordinates the events came in (set at each paint).
    pub origin: (i32, i32),
}

/// A key row's slots per line, the hit codes of its slot pills (`n`), their x (`KEYS_CLEAR + n`)
/// and its reset button.
pub const KEYS_PER_LINE: usize = 3;
const KEYS_CLEAR: usize = 100;
const KEYS_RESET: usize = 1000;

/// Where the pieces of a key row sit, relative to the row's top left.
struct KeysGeometry {
    label_w: i32,
    slot_w: i32,
    gap: i32,
    row_h: i32,
    first_x: i32,
    reset: Rect,
}

impl KeysGeometry {
    fn slot(&self, n: usize) -> Rect {
        let (line, col) = ((n / KEYS_PER_LINE) as i32, (n % KEYS_PER_LINE) as i32);
        Rect::new(self.first_x + col * (self.slot_w + self.gap), line * self.row_h + (self.row_h * 4) / 46, self.slot_w, self.row_h - (self.row_h * 8) / 46)
    }
}

/// The x of a slot's cross, drawn as two strokes.
fn g_lines(c: &Canvas, pen: Pen, cx: f32, cy: f32, a: f32) {
    c.g.draw_lines(pen, &[(cx - a, cy - a), (cx + a, cy + a)]);
    c.g.draw_lines(pen, &[(cx + a, cy - a), (cx - a, cy + a)]);
}

const FLAGS1: Tf = Tf(Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0);
const CENTER: Tf = Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0);

/// (Ctrl, Shift) held right now.
fn mods() -> (bool, bool) {
    #[cfg(test)]
    {
        (false, false)
    }
    #[cfg(not(test))]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
        // SAFETY: GetKeyState only reads the calling thread's keyboard state.
        unsafe { (GetKeyState(0x11) < 0, GetKeyState(0x10) < 0) }
    }
}

#[cfg(test)]
thread_local! {
    /// The clipboard of the tests (they never touch the real one).
    static TEST_CLIP: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Puts text on the Windows clipboard (CF_UNICODETEXT).
fn clip_set(t: &str) {
    #[cfg(test)]
    TEST_CLIP.with(|c| *c.borrow_mut() = Some(t.to_owned()));
    #[cfg(not(test))]
    super::mods_kit::clipboard_set(t);
}

/// The text on the Windows clipboard, if any.
fn clip_get() -> Option<String> {
    #[cfg(test)]
    {
        TEST_CLIP.with(|c| c.borrow().clone())
    }
    #[cfg(not(test))]
    {
        super::mods_kit::clipboard_get()
    }
}

impl Default for Doc {
    fn default() -> Doc {
        Doc::new()
    }
}

impl Doc {
    pub fn new() -> Doc {
        Doc { rows: Vec::new(), scroll: 0, content_h: 0, view_h: 0, width: 0, k: 1.0, dirty: true, hot: Hit::None, open: None, open_hot: None, open_scroll: 0, drag: None, editing: None, edit: String::new(), caret: 0, anchor: 0, text_drag: false, undo: Vec::new(), last_click: None, field_xs: std::cell::RefCell::new(Vec::new()), events: Vec::new(), origin: (0, 0) }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.dirty = true;
        self.open = None;
        self.editing = None;
    }

    pub fn add(&mut self, r: Row) -> usize {
        self.rows.push(r);
        self.dirty = true;
        self.rows.len() - 1
    }

    pub fn row(&self, id: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.id == id)
    }

    pub fn row_mut(&mut self, id: &str) -> Option<&mut Row> {
        self.dirty = true;
        self.rows.iter_mut().find(|r| r.id == id)
    }

    pub fn relayout(&mut self) {
        self.dirty = true;
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Wires each row to the section label before it (for folding), after all rows are added.
    pub fn link_sections(&mut self) {
        let mut cur: Option<usize> = None;
        for i in 0..self.rows.len() {
            match self.rows[i].kind {
                Kind::Section { .. } => cur = Some(i),
                Kind::Group { .. } => cur = None,
                _ => self.rows[i].under = cur,
            }
        }
        self.dirty = true;
    }

    /// Whether the point (relative to the body) is over something to click.
    pub fn hot_at(&self, x: i32, y: i32) -> bool {
        self.hit(x, y) != Hit::None
    }

    fn keys_geometry(&self, _r: &Row) -> KeysGeometry {
        let (slot_w, gap, row_h) = (self.s(132.0), self.s(6.0), self.s(46.0));
        let reset_w = self.s(62.0);
        let first_x = self.width - reset_w - gap - KEYS_PER_LINE as i32 * slot_w - (KEYS_PER_LINE as i32 - 1) * gap;
        KeysGeometry { label_w: (first_x - self.s(12.0)).max(self.s(80.0)), slot_w, gap, row_h, first_x, reset: Rect::new(self.width - reset_w, self.s(4.0), reset_w, row_h - self.s(8.0)) }
    }

    pub fn needs_frames(&self) -> bool {
        false
    }

    fn s(&self, v: f32) -> i32 {
        (v * self.k).round() as i32
    }

    // ---------------------------------------------------------------------------------------------
    // Layout
    // ---------------------------------------------------------------------------------------------

    fn note_font(small: bool) -> FontSpec {
        if small { th().small() } else { th().body() }
    }

    fn max_text(&self) -> i32 {
        self.s(660.0).min(self.width)
    }

    fn pill_w(c: &Canvas, text: &str) -> i32 {
        c.measure(&th().case(text), &th().pick("Display Bold", 9.75), 0, FLAGS1).0 + (52.0 * c.k) as i32
    }

    fn layout(&mut self, c: &Canvas, width: i32) {
        self.width = width;
        self.k = c.k;
        let k = c.k;
        let t = th();
        let shelled = t.d.shelled();
        let mut y = 0;
        let hidden: Vec<bool> = (0..self.rows.len()).map(|i| self.rows[i].visible && self.rows[i].under.is_some_and(|u| matches!(self.rows[u].kind, Kind::Section { .. }) && self.rows[u].collapsed)).collect();
        for i in 0..self.rows.len() {
            let h = {
                let r = &self.rows[i];
                if !r.visible || hidden[i] {
                    0
                } else {
                    self.row_height(c, r, width)
                }
            };
            let r = &mut self.rows[i];
            r.shown = r.visible && !hidden[i];
            r.y = y;
            r.h = h;
            y += h;
        }
        let _ = shelled;
        self.content_h = y + (26.0 * k) as i32;
        self.dirty = false;
        let max = (self.content_h - self.view_h).max(0);
        self.scroll = self.scroll.clamp(0, max);
    }

    fn row_height(&self, c: &Canvas, r: &Row, w: i32) -> i32 {
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let t = th();
        match &r.kind {
            Kind::Group { first, .. } => {
                let sh = t.d.shelled();
                (if *first { if sh { 40.0 } else { 34.0 } } else if sh { 74.0 } else { 64.0 } * k).round() as i32 + s(2.0)
            }
            Kind::Section { text } => c.measure(&t.case(text), &t.section(), 0, FLAGS1).1 + s(22.0),
            Kind::Note { text, small, .. } => {
                let hh = c.measure(text, &Self::note_font(*small), self.max_text() - s(1.0), Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0)).1;
                hh + if *small { s(12.0) } else { s(16.0) } + if *small { 0 } else { 0 }
            }
            Kind::Option { w: wd, .. } => match wd {
                Widget::Cards(cards) => self.cards_height(c, cards, w) + s(12.0),
                _ => s(44.0) + s(6.0),
            },
            Kind::Wide(wd) => match wd {
                Widget::Cards(cards) => self.cards_height(c, cards, w) + s(12.0),
                Widget::Pills(items) => {
                    let (_, rows) = pill_grid(c, items, w);
                    rows as i32 * s(46.0) + (rows as i32 - 1).max(0) * s(6.0) + s(6.0)
                }
                _ => s(44.0) + s(6.0),
            },
            Kind::Check { text, .. } => {
                let tw = c.measure(text, &t.body(), 0, FLAGS1);
                s(6.0) + (s(28.0)).max(tw.1 + s(6.0)) + s(4.0)
            }
            Kind::Buttons(_) => s(44.0) + s(2.0),
            Kind::Field { .. } => s(44.0) + s(2.0),
            Kind::Values(v) => {
                let mut h = 0;
                for (_, val, _) in v {
                    h += c.measure(val, &t.body_bold(), s(470.0).min(w - s(190.0)), Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0)).1.max(c.measure("X", &t.body(), 0, FLAGS1).1) + s(12.0);
                }
                h + s(4.0)
            }
            Kind::Keys { slots, .. } => s(46.0) * slots.len().max(1).div_ceil(KEYS_PER_LINE) as i32,
            Kind::Advice { text, .. } => {
                let hh = c.measure(text, &t.small(), (w - s(130.0)).max(s(100.0)), Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0)).1;
                hh.max(s(30.0)) + s(10.0)
            }
            Kind::Gap(g) => s(*g as f32),
        }
    }

    fn cards_height(&self, c: &Canvas, cards: &[Card], w: i32) -> i32 {
        let k = c.k;
        let (gap, pad) = (8.0 * k, 12.0 * k);
        let n = cards.len().max(1) as f32;
        let cell = (w as f32 - gap * (n - 1.0)) / n;
        let text_w = ((cell - pad * 2.0) as i32).max(10);
        let af = th().pick("Text Regular", 8.25);
        let about = cards.iter().map(|d| c.measure(&d.about, &af, text_w, Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0)).1).max().unwrap_or(0);
        let status = cards.iter().map(|d| d.status.as_ref().map_or(0, |s| c.measure(s, &af, text_w - (12.0 * k) as i32, Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0)).1)).max().unwrap_or(0);
        let tf = th().pick("Text Bold", 11.0);
        let mf = th().pick("Text Bold", 8.0);
        let th_ = c.measure("Xg", &tf, 0, FLAGS1).1 as f32;
        let mh = c.measure("Xg", &mf, 0, FLAGS1).1 as f32;
        (pad * 2.0 + th_ * 1.15 + mh * 1.1 + 8.0 * k + about as f32 + 10.0 * k + status as f32) as i32
    }

    // ---------------------------------------------------------------------------------------------
    // Geometry of the widgets (document coordinates: x from the body's left, y from its top)
    // ---------------------------------------------------------------------------------------------

    fn widget_rect(&self, r: &Row) -> Rect {
        let s = |v: f32| self.s(v);
        match &r.kind {
            Kind::Option { w, .. } => match w {
                Widget::Cards(_) => Rect::new(0, r.y, self.width, r.h - s(12.0)),
                _ => Rect::new(s(190.0), r.y + s(3.0), (self.width - s(190.0)).max(10), s(38.0)),
            },
            Kind::Wide(w) => match w {
                Widget::Cards(_) => Rect::new(0, r.y, self.width, r.h - s(12.0)),
                _ => Rect::new(0, r.y, self.width, r.h - s(6.0)),
            },
            _ => Rect::new(0, r.y, self.width, r.h),
        }
    }

    fn cell_at(&self, r: &Row, rect: Rect, x: i32) -> usize {
        let n = match &r.kind {
            Kind::Option { w, .. } | Kind::Wide(w) => match w {
                Widget::Segments(v) | Widget::Picker(v) | Widget::Pills(v) | Widget::Slider(v) => v.len(),
                Widget::Cards(v) => v.len(),
                Widget::Stepper(_) => 1,
            },
            _ => 1,
        };
        let n = n.max(1) as i32;
        let (gap, inset) = match &r.kind {
            Kind::Option { w: Widget::Cards(_), .. } | Kind::Wide(Widget::Cards(_)) => (self.s(8.0), 0),
            Kind::Wide(Widget::Pills(_)) => (self.s(12.0), 0),
            _ => (0, self.s(4.0)),
        };
        let cell = ((rect.w - inset * 2 - gap * (n - 1)) as f32 / n as f32).max(1.0);
        (((x - rect.x - inset) as f32 / (cell + gap as f32)).floor() as i32).clamp(0, n - 1) as usize
    }

    fn slider_track(&self, rect: Rect) -> (f32, f32) {
        let k = self.k;
        (rect.x as f32 + 10.0 * k, rect.x as f32 + rect.w as f32 - 96.0 * k - 14.0 * k)
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        let doc_y = y + self.scroll;
        for (i, r) in self.rows.iter().enumerate() {
            if !r.shown || doc_y < r.y || doc_y >= r.y + r.h {
                continue;
            }
            let rect = self.widget_rect(r);
            match &r.kind {
                Kind::Section { .. } => return Hit::Title(i),
                Kind::Option { w, .. } | Kind::Wide(w) => {
                    if !r.enabled {
                        return Hit::None;
                    }
                    if rect.contains(x, doc_y) {
                        if let Widget::Pills(p) = w {
                            let (per, _) = pill_grid_raw(self.k, p, rect.w);
                            let _ = per;
                            if let Some(i2) = self.pill_at(p, rect, x, doc_y) {
                                return Hit::Widget(i, i2);
                            }
                            return Hit::None;
                        }
                        if let Widget::Stepper(_) = w {
                            let (m, p) = self.stepper_rects(rect);
                            if m.contains(x, doc_y) {
                                return Hit::Minus(i);
                            }
                            if p.contains(x, doc_y) {
                                return Hit::Plus(i);
                            }
                            return Hit::None;
                        }
                        return Hit::Widget(i, self.cell_at(r, rect, x));
                    }
                }
                Kind::Check { text, .. } => {
                    if r.enabled && x < self.s(32.0) + self.text_w_guess(text) {
                        return Hit::Widget(i, 0);
                    }
                }
                Kind::Buttons(b) => {
                    let mut bx = 0;
                    for (j, btn) in b.iter().enumerate() {
                        let w = self.btn_w(&btn.text);
                        if x >= bx && x < bx + w && doc_y < r.y + self.s(44.0) {
                            return Hit::Widget(i, j);
                        }
                        bx += w + self.s(12.0);
                    }
                }
                Kind::Field { browse, .. } => {
                    if let Some(b) = browse {
                        let bw = self.btn_w(b);
                        if x >= self.width - bw && doc_y < r.y + self.s(44.0) {
                            return Hit::Browse(i);
                        }
                    }
                    if doc_y < r.y + self.s(44.0) {
                        return Hit::Widget(i, 0);
                    }
                }
                Kind::Keys { slots, reset, .. } => {
                    let g = self.keys_geometry(r);
                    let ry = doc_y - r.y;
                    if *reset && g.reset.contains(x, ry) {
                        return Hit::Widget(i, KEYS_RESET);
                    }
                    for n in 0..slots.len() {
                        let sr = g.slot(n);
                        if sr.contains(x, ry) {
                            let filled = !slots[n].is_empty();
                            let clear = filled && x >= sr.x + sr.w - self.s(28.0);
                            return Hit::Widget(i, if clear { KEYS_CLEAR + n } else { n });
                        }
                    }
                }
                Kind::Advice { button, .. } => {
                    let _ = button;
                    if x >= self.width - self.s(96.0) {
                        return Hit::Advice(i);
                    }
                }
                _ => {}
            }
        }
        Hit::None
    }

    // text widths need a Canvas; these use the widths measured at the last paint
    fn text_w_guess(&self, text: &str) -> i32 {
        (text.chars().count() as f32 * 7.2 * self.k) as i32
    }

    fn btn_w(&self, text: &str) -> i32 {
        ((text.chars().count() as f32 * 8.6 + 52.0) * self.k) as i32
    }

    fn stepper_rects(&self, rect: Rect) -> (Rect, Rect) {
        let b = self.s(38.0);
        (Rect::new(rect.x + self.s(110.0), rect.y, b, rect.h), Rect::new(rect.x + self.s(110.0) + b + self.s(100.0), rect.y, b, rect.h))
    }

    fn pill_at(&self, items: &[String], rect: Rect, x: i32, y: i32) -> Option<usize> {
        let (per, _) = pill_grid_raw(self.k, items, rect.w);
        let gap = self.s(12.0);
        let rh = self.s(46.0);
        let n = items.len();
        for i in 0..n {
            let (col, row) = (i % per, i / per);
            let in_row = per.min(n - row * per);
            let bw = (rect.w - (in_row as i32 - 1) * gap) / in_row as i32;
            let b = Rect::new(rect.x + col as i32 * (bw + gap), rect.y + row as i32 * (rh + gap / 2), bw, rh);
            if b.contains(x, y) {
                return Some(i);
            }
        }
        None
    }

    // ---------------------------------------------------------------------------------------------
    // Input (coordinates relative to the body, not scrolled)
    // ---------------------------------------------------------------------------------------------

    pub fn mouse_move(&mut self, x: i32, y: i32) -> bool {
        if self.text_drag {
            if let Some(i) = self.editing {
                let at = self.field_index_at(i, x);
                let moved = at != self.caret;
                self.caret = at;
                return moved;
            }
        }
        if let Some(i) = self.drag {
            self.slide_to(i, x);
            return true;
        }
        if let Some(o) = self.open {
            let h = self.popup_row(o, x, y);
            let changed = h != self.open_hot;
            self.open_hot = h;
            return changed;
        }
        let h = self.hit(x, y);
        let changed = h != self.hot;
        self.hot = h;
        changed
    }

    pub fn leave(&mut self) -> bool {
        let c = self.hot != Hit::None;
        self.hot = Hit::None;
        c
    }

    fn slide_to(&mut self, i: usize, x: i32) {
        let r = &self.rows[i];
        let Kind::Option { w: Widget::Slider(l), .. } = &r.kind else { return };
        let rect = self.widget_rect(r);
        let (a, b) = self.slider_track(rect);
        let n = l.len();
        let idx = (((x as f32 - a) / (b - a).max(1.0)) * (n as f32 - 1.0)).round().clamp(0.0, n as f32 - 1.0) as usize;
        if idx != self.rows[i].index {
            self.rows[i].index = idx;
            let id = self.rows[i].id.clone();
            self.events.push(Event { id, index: idx, text: String::new() });
        }
    }

    pub fn mouse_down(&mut self, x: i32, y: i32) -> bool {
        // an open list takes the click on it; a click outside closes it and goes on to what is there
        if let Some(o) = self.open {
            if let Some(i) = self.popup_row(o, x, y) {
                self.open = None;
                if i != self.rows[o].index {
                    self.rows[o].index = i;
                    self.events.push(Event { id: self.rows[o].id.clone(), index: i, text: String::new() });
                }
                return true;
            }
            if self.popup_geom(o).is_some_and(|(p, _, _)| p.contains(x, y + self.scroll)) {
                return true;
            }
            self.open = None;
            if matches!(self.hit(x, y), Hit::Widget(i, _) if i == o) {
                return true;
            }
        }
        if let Some(e) = self.editing {
            let h = self.hit(x, y);
            if !matches!(h, Hit::Widget(i, _) if i == e) {
                self.commit_edit();
            }
        }
        if let Hit::Widget(i, 0) = self.hit(x, y) {
            if matches!(self.rows[i].kind, Kind::Field { .. }) {
                self.field_press(i, x, mods().1);
                return true;
            }
        }
        match self.hit(x, y) {
            Hit::Widget(i, sub) => {
                let (kind_slider, kind_picker) = match &self.rows[i].kind {
                    Kind::Option { w: Widget::Slider(_), .. } => (true, false),
                    Kind::Option { w: Widget::Picker(_), .. } => (false, true),
                    _ => (false, false),
                };
                if kind_slider {
                    self.drag = Some(i);
                    self.slide_to(i, x);
                } else if kind_picker {
                    self.open = Some(i);
                    self.open_hot = None;
                    self.open_scroll = 0;
                    self.list_to_highlight();
                    return true;
                }
                let _ = sub;
                true
            }
            Hit::None => false,
            _ => true,
        }
    }

    pub fn mouse_up(&mut self, x: i32, y: i32) -> bool {
        self.drag = None;
        self.text_drag = false;
        let hit = self.hit(x, y);
        let id_of = |d: &Doc, i: usize| d.rows[i].id.clone();
        match hit {
            Hit::Title(i) => {
                let c = self.rows[i].collapsed;
                self.rows[i].collapsed = !c;
                self.dirty = true;
                self.events.push(Event { id: id_of(self, i), index: usize::from(!c), text: "fold".into() });
                true
            }
            Hit::Widget(i, sub) => {
                match self.rows[i].kind.clone() {
                    Kind::Option { w: Widget::Segments(_) | Widget::Pills(_) | Widget::Cards(_), .. } | Kind::Wide(Widget::Segments(_) | Widget::Pills(_) | Widget::Cards(_)) => {
                        if sub != self.rows[i].index {
                            self.rows[i].index = sub;
                            self.events.push(Event { id: id_of(self, i), index: sub, text: String::new() });
                        }
                    }
                    Kind::Check { on, .. } => {
                        if let Kind::Check { on: o, .. } = &mut self.rows[i].kind {
                            *o = !on;
                        }
                        self.events.push(Event { id: id_of(self, i), index: usize::from(!on), text: String::new() });
                    }
                    Kind::Buttons(b) => {
                        if let Some(btn) = b.get(sub) {
                            self.events.push(Event { id: btn.id.clone(), index: sub, text: String::new() });
                        }
                    }
                    Kind::Field { value, .. } => {
                        if self.editing != Some(i) {
                            self.start_edit(i, &value);
                        }
                    }
                    Kind::Keys { .. } => {
                        let (text, index) = match sub {
                            KEYS_RESET => ("reset", 0),
                            n if n >= KEYS_CLEAR => ("clear", n - KEYS_CLEAR),
                            n => ("pick", n),
                        };
                        self.events.push(Event { id: id_of(self, i), index, text: text.into() });
                    }
                    _ => {}
                }
                true
            }
            Hit::Browse(i) => {
                self.events.push(Event { id: format!("{}#browse", id_of(self, i)), index: 0, text: String::new() });
                true
            }
            Hit::Advice(i) => {
                self.events.push(Event { id: id_of(self, i), index: 0, text: String::new() });
                true
            }
            Hit::Minus(i) | Hit::Plus(i) => {
                let plus = matches!(hit, Hit::Plus(_));
                self.events.push(Event { id: id_of(self, i), index: usize::from(plus), text: "step".into() });
                true
            }
            Hit::None => false,
        }
    }

    pub fn right_click(&mut self, x: i32, y: i32) -> bool {
        // a right click on a key slot empties it
        if let Hit::Widget(i, sub) = self.hit(x, y) {
            if matches!(self.rows[i].kind, Kind::Keys { .. }) && sub != KEYS_RESET {
                let index = if sub >= KEYS_CLEAR { sub - KEYS_CLEAR } else { sub };
                self.events.push(Event { id: self.rows[i].id.clone(), index, text: "clear".into() });
                return true;
            }
        }
        false
    }

    pub fn wheel(&mut self, delta: i32) -> bool {
        if let Some(o) = self.open {
            // a list taller than the room scrolls under the wheel; a short one closes, as before
            if let Some((p, rh, pad)) = self.popup_geom(o) {
                let total = self.popup_total(o);
                let max = (total - p.h).max(0);
                if max > 0 {
                    let step = (rh as f32 * 1.5) as i32 * (-delta / 120).clamp(-6, 6) + if delta.abs() < 120 { -delta / 2 } else { 0 };
                    self.open_scroll = (self.open_scroll + step).clamp(0, max);
                    let _ = pad;
                    return true;
                }
            }
        }
        let step = self.s(60.0) * (-delta / 120).max(-6).min(6) + if delta.abs() < 120 { -delta / 2 } else { 0 };
        let max = (self.content_h - self.view_h).max(0);
        let old = self.scroll;
        self.scroll = (self.scroll + step).clamp(0, max);
        self.open = None;
        old != self.scroll
    }

    pub fn scroll_to_row(&mut self, id: &str) {
        if let Some(r) = self.rows.iter().find(|r| r.id == id) {
            self.scroll = (r.y - self.s(10.0)).clamp(0, (self.content_h - self.view_h).max(0));
        }
    }

    pub fn key(&mut self, vk: u32) -> bool {
        let (ctrl, shift) = mods();
        self.key_mod(vk, ctrl, shift)
    }

    /// A key with the Ctrl and Shift state given (so tests need no keyboard).
    pub fn key_mod(&mut self, vk: u32, ctrl: bool, shift: bool) -> bool {
        if self.editing.is_some() {
            return self.edit_key(vk, ctrl, shift);
        }
        if let Some(o) = self.open {
            let n = match &self.rows[o].kind {
                Kind::Option { w: Widget::Picker(v), .. } => v.len(),
                _ => 0,
            };
            let cur = self.open_hot.unwrap_or(self.rows[o].index).min(n.saturating_sub(1));
            let to = match vk {
                0x1B => {
                    self.open = None;
                    return true;
                }
                0x26 => cur.saturating_sub(1),
                0x28 => (cur + 1).min(n.saturating_sub(1)),
                0x24 => 0,
                0x23 => n.saturating_sub(1),
                0x21 => cur.saturating_sub(5),
                0x22 => (cur + 5).min(n.saturating_sub(1)),
                0x0D | 0x20 => {
                    self.open = None;
                    if n > 0 && cur != self.rows[o].index {
                        self.rows[o].index = cur;
                        self.events.push(Event { id: self.rows[o].id.clone(), index: cur, text: String::new() });
                    }
                    return true;
                }
                _ => return false,
            };
            self.open_hot = Some(to);
            self.keep_highlight_in_view();
            return true;
        }
        false
    }

    /// Puts the open list's scroll where the current value shows.
    fn list_to_highlight(&mut self) {
        if let Some(o) = self.open {
            self.open_hot = Some(self.rows[o].index);
            self.keep_highlight_in_view();
        }
    }

    fn keep_highlight_in_view(&mut self) {
        let (Some(o), Some(j)) = (self.open, self.open_hot) else { return };
        let Some((p, rh, pad)) = self.popup_geom(o) else { return };
        let max = (self.popup_total(o) - p.h).max(0);
        let top = pad + j as i32 * rh;
        if top < self.open_scroll {
            self.open_scroll = top - pad;
        } else if top + rh + pad > self.open_scroll + p.h {
            self.open_scroll = top + rh + pad - p.h;
        }
        self.open_scroll = self.open_scroll.clamp(0, max);
    }

    pub fn char_in(&mut self, ch: char) -> bool {
        if self.editing.is_none() || ch.is_control() {
            return false;
        }
        self.insert_text(&ch.to_string());
        true
    }

    // ---- text editing: a selection (`anchor` to `caret`), the clipboard, undo

    fn start_edit(&mut self, i: usize, value: &str) {
        self.editing = Some(i);
        self.edit = value.to_owned();
        self.caret = self.edit.chars().count();
        self.anchor = self.caret;
        self.undo.clear();
        self.text_drag = false;
    }

    /// The selection as char indices (start, end); equal when nothing is selected.
    fn sel(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }

    pub fn selected(&self) -> String {
        let (a, b) = self.sel();
        self.edit.chars().skip(a).take(b - a).collect()
    }

    pub fn edit_text(&self) -> &str {
        &self.edit
    }

    fn push_undo(&mut self) {
        if self.undo.len() >= 200 {
            self.undo.remove(0);
        }
        self.undo.push((self.edit.clone(), self.caret));
    }

    /// Removes the selection; false when there was none.
    fn delete_sel(&mut self) -> bool {
        let (a, b) = self.sel();
        if a == b {
            return false;
        }
        self.push_undo();
        let (ba, bb) = (self.byte_at(a), self.byte_at(b));
        self.edit.replace_range(ba..bb, "");
        self.caret = a;
        self.anchor = a;
        true
    }

    /// Types `s` over the selection (control characters and anything after a line break are dropped).
    fn insert_text(&mut self, s: &str) {
        let clean: String = s.lines().next().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return;
        }
        self.push_undo();
        let (a, b) = self.sel();
        let (ba, bb) = (self.byte_at(a), self.byte_at(b));
        self.edit.replace_range(ba..bb, &clean);
        self.caret = a + clean.chars().count();
        self.anchor = self.caret;
    }

    fn move_to(&mut self, to: usize, shift: bool) {
        self.caret = to;
        if !shift {
            self.anchor = to;
        }
    }

    /// The char class a word is made of: letters and digits, spaces, anything else.
    fn class(c: char) -> u8 {
        if c.is_alphanumeric() || c == '_' { 0 } else if c.is_whitespace() { 1 } else { 2 }
    }

    /// The word around char index `ci` (a run of one class), as char indices.
    fn word_at(&self, ci: usize) -> (usize, usize) {
        let cs: Vec<char> = self.edit.chars().collect();
        if cs.is_empty() {
            return (0, 0);
        }
        let i = ci.min(cs.len() - 1);
        let cl = Self::class(cs[i]);
        let mut a = i;
        while a > 0 && Self::class(cs[a - 1]) == cl {
            a -= 1;
        }
        let mut b = i + 1;
        while b < cs.len() && Self::class(cs[b]) == cl {
            b += 1;
        }
        (a, b)
    }

    fn word_left(&self, from: usize) -> usize {
        let cs: Vec<char> = self.edit.chars().collect();
        let mut i = from.min(cs.len());
        while i > 0 && Self::class(cs[i - 1]) == 1 {
            i -= 1;
        }
        if i > 0 {
            let cl = Self::class(cs[i - 1]);
            while i > 0 && Self::class(cs[i - 1]) == cl {
                i -= 1;
            }
        }
        i
    }

    fn word_right(&self, from: usize) -> usize {
        let cs: Vec<char> = self.edit.chars().collect();
        let mut i = from.min(cs.len());
        if i < cs.len() {
            let cl = Self::class(cs[i]);
            while i < cs.len() && Self::class(cs[i]) == cl {
                i += 1;
            }
        }
        while i < cs.len() && Self::class(cs[i]) == 1 {
            i += 1;
        }
        i
    }

    fn edit_key(&mut self, vk: u32, ctrl: bool, shift: bool) -> bool {
        let n = self.edit.chars().count();
        match vk {
            0x0D => self.commit_edit(),
            0x1B => {
                self.editing = None;
            }
            0x08 => {
                if !self.delete_sel() && self.caret > 0 {
                    let from = if ctrl { self.word_left(self.caret) } else { self.caret - 1 };
                    self.anchor = from;
                    self.delete_sel();
                }
            }
            0x2E => {
                if shift && !ctrl {
                    // Shift+Delete cuts, as in Windows' own boxes
                    return self.edit_key(0x58, true, false);
                }
                if !self.delete_sel() && self.caret < n {
                    let to = if ctrl { self.word_right(self.caret) } else { self.caret + 1 };
                    self.anchor = to;
                    self.delete_sel();
                }
            }
            0x25 => {
                let (a, b) = self.sel();
                let to = if ctrl { self.word_left(self.caret) } else if a != b && !shift { a } else { self.caret.saturating_sub(1) };
                self.move_to(to, shift);
            }
            0x27 => {
                let (a, b) = self.sel();
                let to = if ctrl { self.word_right(self.caret) } else if a != b && !shift { b } else { (self.caret + 1).min(n) };
                self.move_to(to, shift);
            }
            0x24 => self.move_to(0, shift),
            0x23 => self.move_to(n, shift),
            0x41 if ctrl => {
                self.anchor = 0;
                self.caret = n;
            }
            0x43 | 0x58 if ctrl => {
                // copy / cut
                let t = self.selected();
                if !t.is_empty() {
                    clip_set(&t);
                    if vk == 0x58 {
                        self.delete_sel();
                    }
                }
            }
            0x2D if ctrl => return self.edit_key(0x43, true, false),
            0x56 if ctrl => {
                if let Some(t) = clip_get() {
                    self.insert_text(&t);
                }
            }
            0x2D if shift => return self.edit_key(0x56, true, false),
            0x5A if ctrl => {
                if let Some((t, c)) = self.undo.pop() {
                    self.edit = t;
                    self.caret = c.min(self.edit.chars().count());
                    self.anchor = self.caret;
                }
            }
            _ => return false,
        }
        true
    }

    /// The char index nearest to body x `x` in field row `i` (from what its last paint measured).
    fn field_index_at(&self, i: usize, x: i32) -> usize {
        let rel = x - self.s(18.0);
        let cache = self.field_xs.borrow();
        let Some((_, _, xs)) = cache.iter().find(|e| e.0 == i) else { return self.edit.chars().count() };
        let mut best = 0;
        for (j, &px) in xs.iter().enumerate() {
            if (px - rel).abs() < (xs[best] - rel).abs() {
                best = j;
            }
        }
        best
    }

    /// A press in a text field: starts editing it, puts the caret where it was pressed (Shift extends the
    /// selection) and starts a drag; a second press close to the first selects the word.
    fn field_press(&mut self, i: usize, x: i32, shift: bool) {
        if self.editing != Some(i) {
            let Kind::Field { value, .. } = &self.rows[i].kind else { return };
            let v = value.clone();
            self.start_edit(i, &v);
        }
        let at = self.field_index_at(i, x);
        let now = std::time::Instant::now();
        let dbl = self.last_click.is_some_and(|(t, row, lx)| row == i && (lx - x).abs() <= self.s(4.0) && now.duration_since(t).as_millis() < 500);
        if dbl {
            let (a, b) = self.word_at(at);
            self.anchor = a;
            self.caret = b;
            self.last_click = None;
            self.text_drag = false;
        } else {
            self.caret = at;
            if !shift {
                self.anchor = at;
            }
            self.text_drag = true;
            self.last_click = Some((now, i, x));
        }
    }

    /// The x of every char boundary of `shown` in row `i` (px from the text's left edge), measured once per text.
    fn text_xs(&self, c: &Canvas, i: usize, shown: &str) -> Vec<i32> {
        let mut cache = self.field_xs.borrow_mut();
        if let Some(e) = cache.iter().find(|e| e.0 == i && e.1 == shown) {
            return e.2.clone();
        }
        let f = th().body();
        let mut xs = vec![0];
        let mut prefix = String::new();
        for ch in shown.chars() {
            prefix.push(ch);
            xs.push(c.measure(&prefix, &f, 0, FLAGS1).0);
        }
        cache.retain(|e| e.0 != i);
        cache.push((i, shown.to_owned(), xs.clone()));
        xs
    }

    fn byte_at(&self, ci: usize) -> usize {
        self.edit.char_indices().nth(ci).map_or(self.edit.len(), |(b, _)| b)
    }

    pub fn commit_edit(&mut self) {
        if let Some(i) = self.editing.take() {
            let text = std::mem::take(&mut self.edit);
            if let Kind::Field { value, .. } = &mut self.rows[i].kind {
                if *value != text {
                    *value = text.clone();
                    self.events.push(Event { id: self.rows[i].id.clone(), index: 0, text });
                }
            }
        }
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// The height all the list's items need.
    fn popup_total(&self, i: usize) -> i32 {
        let Kind::Option { w: Widget::Picker(items), .. } = &self.rows[i].kind else { return 0 };
        items.len() as i32 * self.s(44.0) + 2 * self.s(5.0)
    }

    /// Where the open list sits (document coordinates): below the box when it fits in the visible view, else
    /// above it, else on the roomier side with its height capped (it then scrolls).
    fn popup_geom(&self, i: usize) -> Option<(Rect, i32, i32)> {
        let r = &self.rows[i];
        let Kind::Option { w: Widget::Picker(_), .. } = &r.kind else { return None };
        let rect = self.widget_rect(r);
        let row_h = self.s(44.0);
        let pad = self.s(5.0);
        let full = self.popup_total(i);
        let gap = self.s(4.0);
        let edge = self.s(6.0);
        let below_y = rect.y + rect.h + gap;
        let room_below = self.scroll + self.view_h - below_y - edge;
        let room_above = rect.y - gap - self.scroll - edge;
        let min_h = (row_h * 3 + 2 * pad).min(full);
        let r = if self.view_h <= 0 || full <= room_below {
            Rect::new(rect.x, below_y, rect.w, full)
        } else if full <= room_above {
            Rect::new(rect.x, rect.y - gap - full, rect.w, full)
        } else if room_below >= room_above {
            Rect::new(rect.x, below_y, rect.w, room_below.max(min_h).min(full))
        } else {
            let h = room_above.max(min_h).min(full);
            Rect::new(rect.x, rect.y - gap - h, rect.w, h)
        };
        Some((r, row_h, pad))
    }

    fn popup_row(&self, i: usize, x: i32, y: i32) -> Option<usize> {
        let (p, rh, pad) = self.popup_geom(i)?;
        let doc_y = y + self.scroll;
        if !p.contains(x, doc_y) {
            return None;
        }
        let rel = doc_y - p.y - pad + self.open_scroll;
        if rel < 0 {
            return None;
        }
        let n = (rel / rh.max(1)) as usize;
        let Kind::Option { w: Widget::Picker(items), .. } = &self.rows[i].kind else { return None };
        (n < items.len()).then_some(n)
    }

    // ---------------------------------------------------------------------------------------------
    // Painting
    // ---------------------------------------------------------------------------------------------

    /// Lays the rows out for `view` without painting (to scroll to a row before the first paint).
    pub fn prepare(&mut self, c: &Canvas, view: Rect) {
        self.view_h = view.h;
        self.layout(c, view.w);
    }

    /// Paints the rows that show in `view` (card coordinates); lays them out first when needed.
    pub fn paint(&mut self, c: &Canvas, view: Rect) {
        self.view_h = view.h;
        self.origin = (view.x, view.y);
        if self.dirty || self.width != view.w || (self.k - c.k).abs() > 0.001 {
            self.layout(c, view.w);
        }
        self.shot_open_picker(view);
        let g = c.g;
        // GDI's text ignores GDI+'s clip: both are cut to the body, or a row scrolled half out writes its
        // words over the card's header
        let saved = c.clip(view);
        let (ox, oy) = (view.x, view.y - self.scroll);
        for i in 0..self.rows.len() {
            let r = &self.rows[i];
            if !r.shown || r.h == 0 {
                continue;
            }
            let top = oy + r.y;
            if top + r.h < view.y - 4 || top > view.y + view.h + 4 {
                continue;
            }
            self.paint_row(c, i, ox, oy);
        }
        // the open list over everything
        if let Some(o) = self.open {
            self.paint_popup(c, o, ox, oy);
        }
        c.unclip(saved);
        // the scrollbar thumb at the card's right edge
        if self.content_h > view.h {
            let k = c.k;
            let track_h = view.h as f32;
            let th_ = (track_h * view.h as f32 / self.content_h as f32).max(24.0 * k);
            let ty = view.y as f32 + (track_h - th_) * self.scroll as f32 / (self.content_h - view.h).max(1) as f32;
            g.smooth(true);
            let r = RectF::new((view.x + view.w) as f32 + 30.0 * k, ty, 5.0 * k, th_);
            g.fill_path(&rounded_exact(r, 2.5 * k), th().p().control_line);
        }
    }

    /// Screenshots only: `LARP_SHOT_PICKER=<row id>|first|last` opens that dropdown at the first paint
    /// (`last` = the last one that shows in the view), so the list can be looked at in a PNG.
    fn shot_open_picker(&mut self, view: Rect) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static DONE: AtomicBool = AtomicBool::new(false);
        let Ok(want) = std::env::var("LARP_SHOT_PICKER") else { return };
        if DONE.load(Ordering::Relaxed) || self.open.is_some() {
            return;
        }
        let shows = |d: &Doc, i: usize| {
            let r = &d.rows[i];
            r.shown && matches!(r.kind, Kind::Option { w: Widget::Picker(_), .. }) && r.y >= d.scroll && r.y + r.h <= d.scroll + view.h
        };
        let pick = match want.as_str() {
            "first" => (0..self.rows.len()).find(|&i| shows(self, i)),
            "last" => (0..self.rows.len()).rev().find(|&i| shows(self, i)),
            id => self.rows.iter().position(|r| r.id == id),
        };
        if let Some(i) = pick {
            DONE.store(true, Ordering::Relaxed);
            self.open = Some(i);
            self.open_scroll = 0;
            self.list_to_highlight();
        }
    }

    fn paint_row(&self, c: &Canvas, i: usize, ox: i32, oy: i32) {
        let r = &self.rows[i];
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let t = th();
        let p = t.p();
        let g = c.g;
        let (x, y) = (ox, oy + r.y);
        g.smooth(true);
        match &r.kind {
            Kind::Group { text, first } => self.paint_group(c, text, *first, Rect::new(x, y, self.width, r.h - s(2.0))),
            Kind::Section { text } => {
                let hot = matches!(self.hot, Hit::Title(h) if h == i);
                let col = if hot { p.heading } else { p.label };
                let f = t.section();
                let shown = t.case(text);
                c.text(&shown, &f, Rect::new(x + s(1.0), y + s(14.0), self.width, r.h), col, Tf::NO_PADDING);
                // the fold arrow after the words
                if self.has_members(i) {
                    let tw = c.measure(&shown, &f, 0, FLAGS1).0;
                    let (cx, cy, a) = ((x + tw) as f32 + 12.0 * k, (y + s(14.0)) as f32 + c.measure(&shown, &f, 0, FLAGS1).1 as f32 / 2.0, 3.2 * k);
                    let pen = Pen::new(col, 1.4 * k);
                    if r.collapsed {
                        g.draw_lines(pen, &[(cx - a / 2.0, cy - a), (cx + a / 2.0, cy), (cx - a / 2.0, cy + a)]);
                    } else {
                        g.draw_lines(pen, &[(cx - a, cy - a / 2.0), (cx, cy + a / 2.0), (cx + a, cy - a / 2.0)]);
                    }
                }
            }
            Kind::Note { text, tone, small } => {
                let col = match tone {
                    Tone::Normal => p.body,
                    Tone::Accent => p.accent,
                    Tone::Good => t.good,
                    Tone::Bad => t.bad,
                };
                let top = if *small { 0 } else { s(8.0) };
                c.text(text, &Self::note_font(*small), Rect::new(x + s(1.0), y + top, self.max_text(), r.h - top), col, Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0));
            }
            Kind::Option { label, w } => {
                let lab = lang::sentence(label);
                if !matches!(w, Widget::Cards(_)) {
                    c.text(&lab, &t.body(), Rect::new(x + s(1.0), y, s(190.0) - s(9.0), s(44.0)), if r.enabled { p.text } else { p.muted }, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0));
                } else {
                    c.text(&lab, &t.body(), Rect::new(x + s(1.0), y, self.width, r.h), p.text, Tf::NO_PADDING);
                }
                let rect = self.widget_rect(r);
                self.paint_widget(c, i, w, Rect::new(x + rect.x, y + (rect.y - r.y), rect.w, rect.h));
            }
            Kind::Wide(w) => {
                let rect = self.widget_rect(r);
                self.paint_widget(c, i, w, Rect::new(x + rect.x, y + (rect.y - r.y), rect.w, rect.h));
            }
            Kind::Check { text, on } => {
                let d = 19.0 * k;
                let top = s(6.0);
                let hh = r.h - top - s(4.0);
                let boxr = RectF::new(x as f32 + 1.0, (y + top) as f32 + (hh as f32 - d) / 2.0, d, d);
                let hot = matches!(self.hot, Hit::Widget(h, _) if h == i) && r.enabled;
                let line = mix(p.muted, p.control_text, if hot { 1.0 } else { 0.0 });
                g.draw_rect(boxr, Pen::new(line, 1.2 * k));
                if *on {
                    g.fill_rect(boxr, if r.enabled { p.primary } else { p.disabled });
                    let pen = Pen::new(p.on_primary, 2.0 * k).round();
                    g.draw_lines(pen, &[(boxr.x + d * 0.24, boxr.y + d * 0.52), (boxr.x + d * 0.42, boxr.y + d * 0.70), (boxr.x + d * 0.77, boxr.y + d * 0.32)]);
                }
                c.text(text, &t.body(), Rect::new(x + s(32.0), y + top, self.width, hh), if r.enabled { p.control_text } else { p.disabled }, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0));
            }
            Kind::Buttons(list) => {
                let mut bx = x;
                for (j, b) in list.iter().enumerate() {
                    let w = Self::pill_w(c, &b.text);
                    let hot = matches!(self.hot, Hit::Widget(h, hj) if h == i && hj == j) && r.enabled;
                    self.paint_pill(c, Rect::new(bx, y, w, s(44.0)), &b.text, b.primary, hot, r.enabled, 9.75);
                    bx += w + s(12.0);
                }
            }
            Kind::Field { value, browse } => {
                let bw = browse.as_ref().map_or(0, |b| Self::pill_w(c, b));
                let fw = self.width - if bw > 0 { bw + s(12.0) } else { 0 };
                let fr = RectF::new(x as f32 + 1.0, y as f32 + 1.0, fw as f32 - 3.0, s(44.0) as f32 - 3.0);
                let path = t.rounded(fr, fr.h / 2.0);
                g.fill_path(&path, p.control);
                let focus = self.editing == Some(i);
                g.draw_path(&path, Pen::new(if focus { p.control_line_focus } else { p.surface_line }, 1.2 * k));
                let shown = if focus { self.edit.as_str() } else { value.as_str() };
                let tr = Rect::new(x + s(18.0), y, fw - s(36.0), s(44.0));
                let xs = self.text_xs(c, i, shown);
                let line_h = c.measure("Xg", &t.body(), 0, FLAGS1).1;
                let (top, bot) = (y as f32 + (s(44.0) - line_h) as f32 / 2.0, y as f32 + (s(44.0) + line_h) as f32 / 2.0);
                if focus && self.anchor != self.caret {
                    // the selection: a band behind the text, kept inside the box
                    let (a, b) = self.sel();
                    let (xa, xb) = (xs[a.min(xs.len() - 1)], xs[b.min(xs.len() - 1)]);
                    let right = (tr.w).max(0);
                    let (xa, xb) = (xa.min(right), xb.min(right));
                    g.fill_path(&rounded_exact(RectF::new((tr.x + xa) as f32, top, (xb - xa).max(1) as f32, bot - top), 2.0 * k), Color::argb(120, p.accent.r, p.accent.g, p.accent.b));
                }
                if shown.is_empty() && !r.hint.is_empty() {
                    c.text(&r.hint, &t.body(), tr, p.muted, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0));
                }
                c.text(shown, &t.body(), tr, p.control_text, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0));
                if focus {
                    let cx = (tr.x + xs[self.caret.min(xs.len() - 1)]) as f32;
                    g.draw_line(Pen::new(p.control_text, 1.0), cx, top, cx, bot);
                }
                if let Some(b) = browse {
                    let hot = matches!(self.hot, Hit::Browse(h) if h == i);
                    self.paint_pill(c, Rect::new(x + self.width - bw, y, bw, s(44.0)), b, false, hot, true, 9.75);
                }
            }
            Kind::Values(v) => {
                let mut yy = y;
                for (cap, val, tone) in v {
                    let col = match tone {
                        Tone::Bad => t.bad,
                        _ => p.heading,
                    };
                    let vw = s(470.0).min(self.width - s(190.0));
                    let hv = c.measure(val, &t.body_bold(), vw, Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0)).1.max(c.measure("X", &t.body(), 0, FLAGS1).1);
                    c.text(&lang::sentence(cap), &t.body(), Rect::new(x + s(1.0), yy + s(6.0), s(180.0), hv), p.text, Tf::NO_PADDING);
                    c.text(val, &t.body_bold(), Rect::new(x + s(190.0), yy + s(6.0), vw, hv), col, Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0));
                    yy += hv + s(12.0);
                }
            }
            Kind::Keys { label, slots, waiting, reset } => {
                let g = self.keys_geometry(r);
                c.text(label, &t.body(), Rect::new(x, y, g.label_w, s(46.0)), p.text, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0));
                for (n, text) in slots.iter().enumerate() {
                    let sr = g.slot(n);
                    let rect = Rect::new(x + sr.x, y + sr.y, sr.w, sr.h);
                    let is_waiting = *waiting == Some(n);
                    let hot = matches!(self.hot, Hit::Widget(h, sub) if h == i && (sub == n || sub == KEYS_CLEAR + n));
                    let clear_hot = matches!(self.hot, Hit::Widget(h, sub) if h == i && sub == KEYS_CLEAR + n);
                    let filled = !text.is_empty() && !is_waiting;
                    self.paint_pill(c, rect, "", is_waiting, hot, true, 8.5);
                    // the words inside the pill, clear of the x that empties the slot
                    let shown = if text.is_empty() && !is_waiting { "+".to_owned() } else { text.to_uppercase() };
                    let (left, right) = if filled { (s(12.0), s(34.0)) } else { (s(10.0), s(10.0)) };
                    let ink = if is_waiting { p.on_primary } else { p.control_text };
                    c.text(&shown, &t.pick("Display Regular", 8.5), Rect::new(rect.x + left, rect.y, rect.w - left - right, rect.h), ink, Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0));
                    if filled {
                        // the x that empties the slot
                        let cx = (rect.x + rect.w - s(20.0)) as f32;
                        let cy = (rect.y + rect.h / 2) as f32;
                        let pen = Pen::new(if clear_hot { p.heading } else { p.muted }, 1.4 * k);
                        g_lines(c, pen, cx, cy, 3.2 * k);
                    }
                }
                if *reset {
                    let hot = matches!(self.hot, Hit::Widget(h, sub) if h == i && sub == KEYS_RESET);
                    self.paint_pill(c, Rect::new(x + g.reset.x, y + g.reset.y, g.reset.w, g.reset.h), &lang::t("Reset"), false, hot, true, 8.0);
                }
            }
            Kind::Advice { text, button } => {
                let bw = s(84.0);
                c.text(text, &t.small(), Rect::new(x + s(1.0), y + s(2.0), self.width - s(130.0), r.h), p.body, Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0));
                let hot = matches!(self.hot, Hit::Advice(h) if h == i);
                self.paint_pill(c, Rect::new(x + self.width - bw, y, bw, s(30.0)), button, false, hot, true, 8.5);
            }
            Kind::Gap(_) => {}
        }
    }

    fn has_members(&self, i: usize) -> bool {
        self.rows.iter().any(|r| r.under == Some(i) && r.visible)
    }

    fn paint_group(&self, c: &Canvas, text: &str, first: bool, r: Rect) {
        let t = th();
        let p = t.p();
        let k = c.k;
        let g = c.g;
        let line = Pen::new(p.surface_line, k.max(1.0));
        let shell = t.d.shell();
        if shell == "classic" {
            if !first {
                g.draw_line(line, r.x as f32, r.y as f32 + k * 14.0, (r.x + r.w) as f32, r.y as f32 + k * 14.0);
            }
            let f = t.pick("Display Medium", 15.0);
            let hh = c.measure(text, &f, 0, FLAGS1).1;
            c.text(text, &f, Rect::new(r.x, r.y + r.h - hh - (k * 2.0) as i32, r.w, hh + 4), p.heading, Tf::NO_PADDING);
            return;
        }
        let f = match shell {
            "showcase" => t.pick("Display Bold", 16.0),
            "library" => t.display(21.0),
            _ => t.display(19.0),
        };
        let ts = c.measure(text, &f, 0, FLAGS1);
        let mut y = r.y + r.h - ts.1 - (k * 6.0) as i32;
        match shell {
            "showcase" => {
                let d = 8.0 * k;
                g.fill_ellipse(RectF::new(r.x as f32, y as f32 + ts.1 as f32 / 2.0 - d / 2.0, d, d), p.accent);
                c.text(text, &f, Rect::new(r.x + (16.0 * k) as i32, y, r.w, ts.1), p.heading, Tf::NO_PADDING);
            }
            "dashboard" => {
                c.text(text, &f, Rect::new(r.x, y, r.w, ts.1), p.heading, Tf::NO_PADDING);
                let ly = y as f32 + ts.1 as f32 / 2.0 + k;
                g.draw_line(line, (r.x + ts.0) as f32 + 14.0 * k, ly, (r.x + r.w) as f32, ly);
            }
            _ => {
                y -= (6.0 * k) as i32;
                c.text(text, &f, Rect::new(r.x, y, r.w, ts.1), p.heading, Tf::NO_PADDING);
                g.fill_rect(RectF::new(r.x as f32, (y + ts.1) as f32 + 3.0 * k, 24.0 * k, 3.0 * k), p.accent);
            }
        }
    }

    /// `PillButton`: round-ended; white with dark text when primary.
    fn paint_pill(&self, c: &Canvas, r: Rect, text: &str, primary: bool, hover: bool, enabled: bool, pt: f32) {
        let t = th();
        let p = t.p();
        let k = c.k;
        let g = c.g;
        let h = if hover && enabled { 1.0 } else { 0.0 };
        if t.d.shell() == "rafa" {
            // the Rafa design's buttons, as `mods_kit::Pill` draws them there
            let label = t.case(text);
            if !enabled {
                let path = super::theme::rounded_exact(r.f(), 8.0 * k);
                g.fill_path(&path, super::gdip::Color::argb(0x10, 255, 255, 255));
                c.text(&label, &t.pick("Display Bold", pt * 0.95), r, super::gdip::Color::argb(0x70, 255, 255, 255), CENTER);
            } else if primary {
                super::rafa::cta_button(c, r, &label, h > 0.5);
            } else {
                super::rafa::ghost_button(c, r, &label, h > 0.5);
            }
            return;
        }
        let rr = RectF::new(r.x as f32 + 1.0, r.y as f32 + 1.0, r.w as f32 - 3.0, r.h as f32 - 3.0);
        let path = t.rounded(rr, rr.h / 2.0);
        let dark = mix(p.control, p.control_hover, h);
        let light = if enabled { mix(p.primary, p.primary_hover, h) } else { p.disabled };
        g.fill_path(&path, if primary { light } else { dark });
        if !primary {
            g.draw_path(&path, Pen::new(mix(p.control_line, p.control_line_focus, h), 1.2 * k));
        }
        let ink = if primary { p.on_primary } else if enabled { p.control_text } else { p.disabled };
        let f = if primary { t.pick("Display Bold", pt) } else { t.pick("Display Regular", pt) };
        c.text(&t.case(text), &f, Rect::new(r.x + 1, r.y + 1, r.w - 3, r.h - 3), ink, CENTER);
    }

    fn paint_widget(&self, c: &Canvas, i: usize, w: &Widget, r: Rect) {
        let t = th();
        let p = t.p();
        let k = c.k;
        let g = c.g;
        let row = &self.rows[i];
        let enabled = row.enabled;
        let accent = if enabled { p.accent } else { p.muted };
        let hot_sub = match self.hot {
            Hit::Widget(h, s) if h == i => Some(s),
            _ => None,
        };
        match w {
            Widget::Segments(items) => {
                let rr = RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0);
                let path = rounded_exact(rr, rr.h / 2.0);
                g.fill_path(&path, p.control);
                g.draw_path(&path, Pen::new(p.surface_line, 1.0));
                let cell = (r.w as f32 - 8.0 * k) / items.len().max(1) as f32;
                let (top, hh) = (r.y as f32 + 4.0 * k, r.h as f32 - 8.0 * k);
                if let Some(h) = hot_sub.filter(|&h| h != row.index && enabled) {
                    g.fill_path(&rounded_exact(RectF::new(r.x as f32 + 4.0 * k + h as f32 * cell, top, cell, hh), hh / 2.0), Color::argb(22, p.heading.r, p.heading.g, p.heading.b));
                }
                g.fill_path(&rounded_exact(RectF::new(r.x as f32 + 4.0 * k + row.index as f32 * cell, top, cell, hh), hh / 2.0), accent);
                for (j, s) in items.iter().enumerate() {
                    let on = j == row.index;
                    let ink = if on { p.on_accent } else if !enabled { p.muted } else if hot_sub == Some(j) { p.heading } else { p.body };
                    let f = t.pick(if on { "Text Bold" } else { "Text Medium" }, 8.75);
                    let cr = Rect::new((r.x as f32 + 4.0 * k + j as f32 * cell).round() as i32, top.round() as i32, cell.round() as i32, hh.round() as i32);
                    c.text(s, &f, cr, ink, Tf(CENTER.0 | Tf::END_ELLIPSIS.0));
                }
            }
            Widget::Picker(items) => {
                let open = self.open == Some(i);
                let hot = hot_sub.is_some() && enabled;
                let rr = RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0);
                let path = rounded_exact(rr, rr.h / 2.0);
                g.fill_path(&path, if hot || open { p.control_hover } else { p.control });
                g.draw_path(&path, Pen::new(if open { p.accent } else { p.surface_line }, 1.0));
                let ink = if enabled { p.heading } else { p.muted };
                let txt = items.get(row.index).map_or("", String::as_str);
                c.text(txt, &t.pick("Text Medium", 9.25), Rect::new(r.x + (16.0 * k) as i32, r.y, r.w - (48.0 * k) as i32, r.h), ink, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0));
                let (ax, ay, a) = (r.x as f32 + r.w as f32 - 22.0 * k, r.y as f32 + r.h as f32 / 2.0, 4.0 * k);
                g.draw_lines(Pen::new(if enabled { p.text } else { p.muted }, 1.6 * k).round(), &[(ax - a, ay - a / 2.0), (ax, ay + a / 2.0), (ax + a, ay - a / 2.0)]);
            }
            Widget::Pills(items) => {
                let (per, _) = pill_grid_raw(k, items, r.w);
                let gap = (12.0 * k).round() as i32;
                let rh = (46.0 * k).round() as i32;
                let n = items.len();
                for (j, s) in items.iter().enumerate() {
                    let (col, rw) = (j % per, j / per);
                    let in_row = per.min(n - rw * per) as i32;
                    let bw = (r.w - (in_row - 1) * gap) / in_row;
                    let b = Rect::new(r.x + col as i32 * (bw + gap), r.y + rw as i32 * (rh + gap / 2), bw, rh);
                    self.paint_pill(c, b, s, j == row.index, hot_sub == Some(j) && enabled, enabled, 10.0);
                }
            }
            Widget::Slider(labels) => {
                let (a, b) = self.slider_track(r);
                let cy = r.y as f32 + r.h as f32 / 2.0;
                let th_ = 4.0 * k;
                let x_of = |j: usize| a + (b - a) * j as f32 / (labels.len().max(2) - 1) as f32;
                g.fill_path(&rounded_exact(RectF::new(a, cy - th_ / 2.0, b - a, th_), th_ / 2.0), p.control);
                let x = x_of(row.index);
                g.fill_path(&rounded_exact(RectF::new(a, cy - th_ / 2.0, (x - a).max(th_), th_), th_ / 2.0), accent);
                for j in 0..labels.len() {
                    g.fill_ellipse(RectF::new(x_of(j) - 2.0 * k, cy - 2.0 * k, 4.0 * k, 4.0 * k), if j <= row.index { accent } else { p.surface_line });
                }
                let rad = if hot_sub.is_some() || self.drag == Some(i) { 10.0 } else { 9.0 } * k;
                g.fill_ellipse(RectF::new(x - rad, cy - rad, rad * 2.0, rad * 2.0), accent);
                g.fill_ellipse(RectF::new(x - rad / 2.6, cy - rad / 2.6, rad / 1.3, rad / 1.3), p.surface);
                c.text(labels.get(row.index).map_or("", String::as_str), &t.pick("Text Bold", 9.25), Rect::new(r.x + r.w - (96.0 * k) as i32, r.y, (96.0 * k) as i32, r.h), if enabled { p.heading } else { p.muted }, Tf(Tf::V_CENTER.0 | Tf::RIGHT.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0));
            }
            Widget::Cards(cards) => self.paint_cards(c, i, cards, r, hot_sub),
            Widget::Stepper(text) => {
                let (m, pl) = self.stepper_rects(Rect::new(0, 0, r.w, r.h));
                let (m, pl) = (Rect::new(r.x + m.x, r.y + m.y, m.w, m.h), Rect::new(r.x + pl.x, r.y + pl.y, pl.w, pl.h));
                let vr = Rect::new(m.x + m.w, r.y, pl.x - m.x - m.w, r.h);
                let hm = matches!(self.hot, Hit::Minus(h) if h == i);
                let hp = matches!(self.hot, Hit::Plus(h) if h == i);
                self.paint_pill(c, m, "-", false, hm, enabled, 11.0);
                self.paint_pill(c, pl, "+", false, hp, enabled, 11.0);
                c.text(text, &t.body_bold(), vr, p.heading, CENTER);
            }
        }
    }

    fn paint_cards(&self, c: &Canvas, i: usize, cards: &[Card], r: Rect, hot: Option<usize>) {
        let t = th();
        let p = t.p();
        let k = c.k;
        let g = c.g;
        let row = &self.rows[i];
        let enabled = row.enabled;
        let (gap, pad) = (8.0 * k, 12.0 * k);
        let n = cards.len().max(1) as f32;
        let cell = (r.w as f32 - gap * (n - 1.0)) / n;
        for (j, cd) in cards.iter().enumerate() {
            let rr = RectF::new(r.x as f32 + j as f32 * (cell + gap) + 1.0, r.y as f32 + 1.0, cell - 2.0, r.h as f32 - 2.0);
            let on = j == row.index;
            let over = hot == Some(j) && enabled && !on;
            let accent = if enabled { p.accent } else { p.muted };
            let path = rounded_exact(rr, 10.0 * k);
            let fill = if on { mix(p.control, accent, 0.12) } else if over { p.control_hover } else { p.control };
            g.fill_path(&path, fill);
            g.draw_path(&path, Pen::new(if on { accent } else { p.surface_line }, if on { 2.0 * k } else { 1.0 }));
            if on {
                let d = 18.0 * k;
                let (x, y) = (rr.x + rr.w - pad - d + 4.0 * k, rr.y + pad - 2.0 * k);
                g.fill_ellipse(RectF::new(x, y, d, d), accent);
                g.draw_lines(Pen::new(p.on_accent, 1.8 * k).round(), &[(x + d * 0.28, y + d * 0.52), (x + d * 0.44, y + d * 0.68), (x + d * 0.73, y + d * 0.35)]);
            }
            let (left, width) = ((rr.x + pad) as i32, (rr.w - pad * 2.0) as i32);
            let mut top = (rr.y + pad) as i32;
            let tf = t.pick("Text Bold", 11.0);
            let th_ = (c.measure("Xg", &tf, 0, FLAGS1).1 as f32 * 1.15) as i32;
            c.text(&cd.title, &tf, Rect::new(left, top, width - (22.0 * k) as i32, th_), if !enabled { p.muted } else if on { p.heading } else { p.text }, Tf(FLAGS1.0 | Tf::END_ELLIPSIS.0));
            top += th_;
            let mf = t.pick("Text Bold", 8.0);
            let mh = (c.measure("Xg", &mf, 0, FLAGS1).1 as f32 * 1.1) as i32;
            c.text(&t.case(&cd.maker), &mf, Rect::new(left, top, width, mh), if enabled && on { accent } else { p.label }, Tf(FLAGS1.0 | Tf::END_ELLIPSIS.0));
            top += mh + (8.0 * k) as i32;
            let af = t.pick("Text Regular", 8.25);
            let wb = Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0);
            let status_h = cd.status.as_ref().map_or(0, |s| c.measure(s, &af, width - (12.0 * k) as i32, wb).1);
            let bottom = (rr.y + rr.h - pad) as i32;
            c.text(&cd.about, &af, Rect::new(left, top, width, bottom - status_h - (10.0 * k) as i32 - top), if enabled { p.body } else { p.muted }, Tf(wb.0 | Tf::END_ELLIPSIS.0));
            if let Some(st) = &cd.status {
                let ink = if !enabled { p.muted } else if cd.good { t.good } else { t.bad };
                let sy = bottom - status_h;
                let dot = 6.0 * k;
                g.fill_ellipse(RectF::new(left as f32, sy as f32 + c.measure("Xg", &af, 0, FLAGS1).1 as f32 / 2.0 - dot / 2.0, dot, dot), ink);
                c.text(st, &af, Rect::new(left + (12.0 * k) as i32, sy, width - (12.0 * k) as i32, status_h), ink, wb);
            }
        }
    }

    fn paint_popup(&self, c: &Canvas, i: usize, ox: i32, oy: i32) {
        let Some((p, rh, pad)) = self.popup_geom(i) else { return };
        let Kind::Option { w: Widget::Picker(items), .. } = &self.rows[i].kind else { return };
        let t = th();
        let pal = t.p();
        let k = c.k;
        let g = c.g;
        let r = RectF::new((ox + p.x) as f32, (oy + p.y) as f32, p.w as f32, p.h as f32);
        g.smooth(true);
        let path = t.rounded(r, 4.0 * k);
        g.fill_path(&path, pal.control);
        g.draw_path(&path, Pen::new(pal.surface_line, 1.0));
        let inner = Rect::new(p.x + ox + 1, p.y + oy + 1, p.w - 2, p.h - 2);
        let saved = c.clip(inner);
        let sc = self.open_scroll as f32;
        let cur = self.rows[i].index;
        for (j, s) in items.iter().enumerate() {
            let rr = RectF::new(r.x + pad as f32, r.y + pad as f32 + (j as i32 * rh) as f32 - sc, r.w - 2.0 * pad as f32, rh as f32);
            if rr.y + rr.h < r.y || rr.y > r.y + r.h {
                continue;
            }
            let hot = self.open_hot == Some(j);
            if hot {
                g.fill_path(&t.rounded(rr, 3.0 * k), pal.control_hover);
            }
            if j == cur {
                // the current value: an accent bar at the row's left edge
                g.fill_path(&t.rounded(RectF::new(rr.x + 4.0 * k, rr.y + rr.h * 0.22, 3.0 * k, rr.h * 0.56), 1.5 * k), pal.accent);
            }
            let ink = if j == cur || hot { pal.heading } else { pal.text };
            c.text(s, &t.pick("Text Medium", 9.25), Rect::new(rr.x as i32 + (16.0 * k) as i32, rr.y as i32, rr.w as i32 - (16.0 * k) as i32 - (8.0 * k) as i32, rr.h as i32), ink, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0));
        }
        c.unclip(saved);
        // a capped list shows where it is scrolled to
        let total = self.popup_total(i);
        if total > p.h {
            let th_ = (r.h * p.h as f32 / total as f32).max(18.0 * k);
            let ty = r.y + (r.h - th_) * sc / (total - p.h).max(1) as f32;
            g.fill_path(&t.rounded(RectF::new(r.x + r.w - 7.0 * k, ty + 2.0 * k, 3.0 * k, th_ - 4.0 * k), 1.5 * k), pal.control_line);
        }
    }
}

/// How many pills go in a row, and how many rows (`SegmentRow`: pills go on more rows when their words
/// don't fit side by side).
fn pill_grid(c: &Canvas, items: &[String], w: i32) -> (usize, usize) {
    let (per, _) = pill_grid_raw(c.k, items, w);
    (per, items.len().div_ceil(per.max(1)))
}

fn pill_grid_raw(k: f32, items: &[String], w: i32) -> (usize, usize) {
    // a width estimate per word (the C# measures the text; 8.4 px a letter at 10 pt, plus the round ends)
    let need = items.iter().map(|s| (s.chars().count() as f32 * 8.6 * k) as i32).max().unwrap_or(0) + (46.0 * k) as i32 + (12.0 * k) as i32;
    let mut per = items.len().max(1);
    let gap = (12.0 * k) as i32;
    while per > 1 && (w - (per as i32 - 1) * gap) / per as i32 > 0 && (w - (per as i32 - 1) * gap) / (per as i32) < need {
        per -= 1;
    }
    (per, items.len().div_ceil(per.max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A document with one text field being edited, its characters 10 px wide (as a paint would have measured them).
    fn field(text: &str) -> Doc {
        let mut d = Doc::new();
        let i = d.add(Row::new("f", Kind::Field { value: text.to_owned(), browse: None }));
        d.start_edit(i, text);
        let xs: Vec<i32> = (0..=text.chars().count() as i32).map(|j| j * 10).collect();
        d.field_xs.borrow_mut().push((i, text.to_owned(), xs));
        d
    }

    fn type_in(d: &mut Doc, s: &str) {
        for ch in s.chars() {
            d.char_in(ch);
        }
    }

    #[test]
    fn shift_arrows_select_and_typing_replaces() {
        let mut d = field("hello world");
        d.key_mod(0x24, false, false); // Home
        for _ in 0..5 {
            d.key_mod(0x27, false, true);
        }
        assert_eq!(d.selected(), "hello");
        type_in(&mut d, "J");
        assert_eq!(d.edit_text(), "J world");
        assert_eq!(d.sel(), (1, 1));
        d.key_mod(0x24, false, true);
        assert_eq!(d.selected(), "J");
        // a plain arrow ends the selection at its edge
        d.key_mod(0x27, false, false);
        assert_eq!(d.sel(), (1, 1));
    }

    #[test]
    fn backspace_and_delete_remove_the_selection_first() {
        let mut d = field("abcdef");
        d.key_mod(0x24, false, false);
        d.key_mod(0x27, false, false);
        d.key_mod(0x27, false, true);
        d.key_mod(0x27, false, true);
        assert_eq!(d.selected(), "bc");
        d.key_mod(0x08, false, false);
        assert_eq!(d.edit_text(), "adef");
        d.key_mod(0x2E, false, false);
        assert_eq!(d.edit_text(), "aef");
    }

    #[test]
    fn select_all_copy_cut_paste_use_the_clipboard() {
        let mut d = field("C:\\Games\\GTA6");
        d.key_mod(0x41, true, false);
        assert_eq!(d.selected(), "C:\\Games\\GTA6");
        d.key_mod(0x43, true, false);
        assert_eq!(clip_get().as_deref(), Some("C:\\Games\\GTA6"));
        d.key_mod(0x58, true, false);
        assert_eq!(d.edit_text(), "");
        d.key_mod(0x56, true, false);
        assert_eq!(d.edit_text(), "C:\\Games\\GTA6");
        // pasting over a selection replaces it; only the first line and no control characters go in
        clip_set("X\r\nsecond line");
        d.key_mod(0x41, true, false);
        d.key_mod(0x56, true, false);
        assert_eq!(d.edit_text(), "X");
        // nothing selected: copy leaves the clipboard alone
        d.key_mod(0x43, true, false);
        assert_eq!(clip_get().as_deref(), Some("X\r\nsecond line"));
    }

    #[test]
    fn unicode_text_is_cut_on_char_boundaries() {
        let mut d = field("héllo wörld");
        d.key_mod(0x24, false, false);
        d.key_mod(0x27, false, false);
        d.key_mod(0x27, false, true);
        assert_eq!(d.selected(), "é");
        type_in(&mut d, "ü");
        assert_eq!(d.edit_text(), "hüllo wörld");
        d.key_mod(0x2E, false, false);
        assert_eq!(d.edit_text(), "hülo wörld");
    }

    #[test]
    fn a_press_places_the_caret_and_a_drag_selects() {
        let mut d = field("hello world");
        let i = 0;
        let left = d.s(18.0);
        d.field_press(i, left + 24, false); // nearest boundary to 24 px: after 2 chars
        assert_eq!(d.sel(), (2, 2));
        assert!(d.text_drag);
        d.mouse_move(left + 78, 0);
        assert_eq!(d.selected(), "llo wo");
        d.mouse_up(-1, -1);
        assert!(!d.text_drag);
        // Shift+click extends from the anchor
        d.field_press(i, left + 110, true);
        assert_eq!(d.sel(), (2, 11));
    }

    #[test]
    fn a_double_click_selects_the_word() {
        let mut d = field("one two  three");
        let left = d.s(18.0);
        d.field_press(0, left + 45, false);
        d.mouse_up(-1, -1);
        d.field_press(0, left + 45, false);
        assert_eq!(d.selected(), "two");
        // a click far away is not a double click
        d.mouse_up(-1, -1);
        d.field_press(0, left + 130, false);
        assert_eq!(d.selected(), "");
    }

    #[test]
    fn ctrl_arrows_jump_words_and_undo_restores() {
        let mut d = field("one two three");
        d.key_mod(0x24, false, false);
        d.key_mod(0x27, true, false);
        assert_eq!(d.sel(), (4, 4));
        d.key_mod(0x23, false, false);
        d.key_mod(0x25, true, true);
        assert_eq!(d.selected(), "three");
        d.key_mod(0x08, false, false);
        assert_eq!(d.edit_text(), "one two ");
        d.key_mod(0x08, true, false);
        assert_eq!(d.edit_text(), "one ");
        d.key_mod(0x5A, true, false);
        assert_eq!(d.edit_text(), "one two ");
        d.key_mod(0x5A, true, false);
        assert_eq!(d.edit_text(), "one two three");
    }

    #[test]
    fn enter_commits_the_text_and_escape_drops_it() {
        let mut d = field("abc");
        d.key_mod(0x41, true, false);
        type_in(&mut d, "xyz");
        d.key_mod(0x0D, false, false);
        let ev = d.take_events();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].text, "xyz");
        let mut d = field("abc");
        type_in(&mut d, "!");
        d.key_mod(0x1B, false, false);
        assert!(d.take_events().is_empty());
    }
}
