// Ported from Ignition's Dialog.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The small controls `Dialog.cs` defines and the other pages reuse: `PillButton`, `PillRadio`, `BoxCheck`,
//! `DialogHeader` (its close mark), the text field (`Field`), links and the `Picker`, as widgets of a
//! [`Scene`]: a list of widgets with their own hover fades, focus and keyboard handling, painted on a
//! [`Canvas`]. The popup windows (`dialog.rs`) and the card pages (`pages.rs`) both hold a scene. Based on
//! Ignition by zro (MIT).
#![allow(unsafe_code)]

use super::anim::{Fader, mix};
use super::controls::Canvas;
use super::gdi::{self, FontSpec, Tf};
use super::gdip::{Color, Pen, Rect, RectF};
use super::theme::{rounded_exact, th};

pub type Wid = u32;

/// Single line, no padding: the flags of most of the labels.
pub const ONE: Tf = Tf(Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0);
pub const MIDDLE: Tf = Tf(Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::V_CENTER.0);
pub const CENTER: Tf = Tf(Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::V_CENTER.0 | Tf::H_CENTER.0);
pub const WRAP: Tf = Tf(Tf::NO_PADDING.0 | Tf::WORD_BREAK.0);

/// `v` device-independent pixels at scale `k` (`S()`).
pub fn sc(k: f32, v: f32) -> i32 {
    (v * k).round() as i32
}

/// How a link looks: the dialogs' blue, or the Log footer's grey that turns to the accent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LinkLook {
    Blue,
    Muted,
    Accent,
}

pub enum Kind {
    /// The close mark at the header's right.
    Close,
    /// A round-ended button; `primary` fades (the chosen pill is white).
    Pill { text: String, pt: f32, primary: Fader },
    /// A square check box.
    Check { text: String, checked: bool, fade: Fader },
    /// A text field.
    Edit(Edit),
    Link { text: String, look: LinkLook, bold: bool, pt: f32 },
    Picker { items: Vec<String>, index: usize, open: bool },
    /// A paragraph (not interactive).
    Text { text: String, font: FontSpec, color: Color, wrap: bool },
    /// A small bold label in the label colour (`SectionHead`).
    Section { text: String },
    /// A horizontal line across the widget's rectangle.
    Rule,
    /// A group's title on a card (`GroupTitle`): Game, Performance ...; a line above all but the first.
    Group { text: String, first: bool },
    /// Painted by the owner: only hover and click are kept here.
    Area,
}

#[derive(Clone, Default)]
pub struct Edit {
    pub text: String,
    /// Caret and selection anchor, in characters.
    pub caret: usize,
    pub anchor: usize,
    pub hint: String,
    /// The rounded field of the pages (else the dialogs' rectangle).
    pub pill: bool,
    pub pt: f32,
    pub scroll: i32,
}

pub struct Widget {
    pub id: Wid,
    pub kind: Kind,
    pub r: Rect,
    pub enabled: bool,
    pub visible: bool,
    pub hover: Fader,
    pub tab: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    Click,
    Changed,
    /// Enter in a text field.
    Enter,
    /// A picker asks for its list: the owner opens it and calls `Scene::set_index`.
    OpenPicker,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ev {
    pub id: Wid,
    pub what: What,
}

pub struct Scene {
    pub ws: Vec<Widget>,
    pub k: f32,
    pub hot: Option<usize>,
    pub down: Option<usize>,
    pub focus: Option<usize>,
    /// The background the check boxes clear to.
    pub bg: Color,
}

impl Scene {
    pub fn new(k: f32, bg: Color) -> Scene {
        Scene { ws: Vec::new(), k, hot: None, down: None, focus: None, bg }
    }

    pub fn s(&self, v: f32) -> i32 {
        sc(self.k, v)
    }

    pub fn index_of(&self, id: Wid) -> Option<usize> {
        self.ws.iter().position(|w| w.id == id)
    }

    /// The widget with this id; made with `kind` when there is none yet. Its rectangle is set.
    pub fn put(&mut self, id: Wid, kind: impl FnOnce() -> Kind, r: Rect) -> &mut Widget {
        let i = match self.index_of(id) {
            Some(i) => i,
            None => {
                self.ws.push(Widget { id, kind: kind(), r, enabled: true, visible: true, hover: Fader::new(120.0), tab: true });
                let w = self.ws.last_mut().unwrap();
                w.tab = matches!(w.kind, Kind::Pill { .. } | Kind::Check { .. } | Kind::Edit(_) | Kind::Link { .. } | Kind::Picker { .. });
                self.ws.len() - 1
            }
        };
        let w = &mut self.ws[i];
        w.r = r;
        w.visible = true;
        w
    }

    pub fn get(&mut self, id: Wid) -> Option<&mut Widget> {
        self.ws.iter_mut().find(|w| w.id == id)
    }

    pub fn hide_all(&mut self) {
        for w in &mut self.ws {
            w.visible = false;
        }
    }

    pub fn pill(&mut self, id: Wid, text: &str, primary: bool, pt: f32, r: Rect) {
        let t = th().case(text);
        let fresh = self.index_of(id).is_none();
        let w = self.put(id, || Kind::Pill { text: String::new(), pt, primary: Fader::new(180.0) }, r);
        if let Kind::Pill { text: tx, primary: p, pt: size } = &mut w.kind {
            if fresh {
                p.set(primary);
            }
            if *tx != t {
                *tx = t;
            }
            *size = pt;
            p.to(primary);
        }
    }

    /// A pill whose chosen state shows at once (a row brought in line with a setting: `PillRadio.Jump`).
    pub fn pill_jump(&mut self, id: Wid, primary: bool) {
        if let Some(Widget { kind: Kind::Pill { primary: p, .. }, .. }) = self.get(id) {
            p.set(primary);
        }
    }

    pub fn set_text(&mut self, id: Wid, text: &str) {
        if let Some(w) = self.get(id) {
            match &mut w.kind {
                Kind::Pill { text: t, .. } => *t = th().case(text),
                Kind::Check { text: t, .. } | Kind::Link { text: t, .. } | Kind::Text { text: t, .. } | Kind::Section { text: t } => *t = text.to_owned(),
                Kind::Edit(e) => {
                    e.text = text.to_owned();
                    e.caret = text.chars().count();
                    e.anchor = e.caret;
                }
                _ => {}
            }
        }
    }

    pub fn text_of(&self, id: Wid) -> String {
        match self.ws.iter().find(|w| w.id == id).map(|w| &w.kind) {
            Some(Kind::Edit(e)) => e.text.clone(),
            Some(Kind::Pill { text, .. } | Kind::Check { text, .. } | Kind::Link { text, .. } | Kind::Text { text, .. }) => text.clone(),
            _ => String::new(),
        }
    }

    pub fn checked(&self, id: Wid) -> bool {
        matches!(self.ws.iter().find(|w| w.id == id).map(|w| &w.kind), Some(Kind::Check { checked: true, .. }))
    }

    pub fn set_checked(&mut self, id: Wid, on: bool, animate: bool) {
        if let Some(Widget { kind: Kind::Check { checked, fade, .. }, .. }) = self.get(id) {
            *checked = on;
            if animate {
                fade.to(on);
            } else {
                fade.set(on);
            }
        }
    }

    pub fn set_index(&mut self, id: Wid, i: usize) {
        if let Some(Widget { kind: Kind::Picker { index, .. }, .. }) = self.get(id) {
            *index = i;
        }
    }

    pub fn index(&self, id: Wid) -> usize {
        match self.ws.iter().find(|w| w.id == id).map(|w| &w.kind) {
            Some(Kind::Picker { index, .. }) => *index,
            _ => 0,
        }
    }

    pub fn set_open(&mut self, id: Wid, on: bool) {
        if let Some(Widget { kind: Kind::Picker { open, .. }, .. }) = self.get(id) {
            *open = on;
        }
    }

    pub fn set_enabled(&mut self, id: Wid, on: bool) {
        if let Some(w) = self.get(id) {
            w.enabled = on;
        }
    }

    pub fn focus_id(&mut self, id: Wid) {
        self.focus = self.index_of(id);
    }

    /// One animation frame; true while anything moves.
    pub fn step(&mut self) -> bool {
        let mut any = false;
        for w in &mut self.ws {
            any |= w.hover.step();
            match &mut w.kind {
                Kind::Pill { primary, .. } => any |= primary.step(),
                Kind::Check { fade, .. } => any |= fade.step(),
                _ => {}
            }
        }
        any
    }

    pub fn animating(&self) -> bool {
        self.ws.iter().any(|w| {
            w.hover.active()
                || match &w.kind {
                    Kind::Pill { primary, .. } => primary.active(),
                    Kind::Check { fade, .. } => fade.active(),
                    _ => false,
                }
        })
    }

    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.ws.iter().rposition(|w| {
            w.visible && w.r.contains(x, y) && !matches!(w.kind, Kind::Text { .. } | Kind::Section { .. } | Kind::Rule | Kind::Group { .. })
        })
    }

    pub fn over_widget(&self, x: i32, y: i32) -> bool {
        self.hit(x, y).is_some()
    }

    pub fn hand_at(&self, x: i32, y: i32) -> bool {
        self.hit(x, y).is_some_and(|i| self.ws[i].enabled && !matches!(self.ws[i].kind, Kind::Edit(_)))
    }

    pub fn text_cursor_at(&self, x: i32, y: i32) -> bool {
        self.hit(x, y).is_some_and(|i| matches!(self.ws[i].kind, Kind::Edit(_)))
    }

    /// True when the hover changed (a repaint is wanted).
    pub fn mouse_move(&mut self, x: i32, y: i32) -> bool {
        let h = self.hit(x, y).filter(|&i| self.ws[i].enabled);
        let mut changed = false;
        if h != self.hot {
            if let Some(o) = self.hot {
                if o < self.ws.len() {
                    self.ws[o].hover.to(false);
                }
            }
            if let Some(n) = h {
                self.ws[n].hover.to(true);
            }
            self.hot = h;
            changed = true;
        }
        if let (Some(d), Some(Widget { kind: Kind::Edit(_), .. })) = (self.down, self.down.and_then(|d| self.ws.get(d))) {
            self.edit_drag(d, x);
            changed = true;
        }
        changed
    }

    pub fn mouse_leave(&mut self) {
        if let Some(o) = self.hot.take() {
            if o < self.ws.len() {
                self.ws[o].hover.to(false);
            }
        }
    }

    pub fn mouse_down(&mut self, x: i32, y: i32) -> bool {
        let h = self.hit(x, y).filter(|&i| self.ws[i].enabled);
        self.down = h;
        if let Some(i) = h {
            if self.ws[i].tab {
                self.focus = Some(i);
            }
            if matches!(self.ws[i].kind, Kind::Edit(_)) {
                let c = self.edit_pos(i, x);
                if let Kind::Edit(e) = &mut self.ws[i].kind {
                    e.caret = c;
                    e.anchor = c;
                }
            }
        }
        h.is_some()
    }

    pub fn mouse_up(&mut self, x: i32, y: i32) -> Vec<Ev> {
        let mut out = Vec::new();
        let d = self.down.take();
        let h = self.hit(x, y).filter(|&i| self.ws[i].enabled);
        if let (Some(d), Some(h)) = (d, h) {
            if d == h {
                self.activate(h, &mut out);
            }
        }
        out
    }

    fn activate(&mut self, i: usize, out: &mut Vec<Ev>) {
        let id = self.ws[i].id;
        match &mut self.ws[i].kind {
            Kind::Check { checked, fade, .. } => {
                *checked = !*checked;
                fade.to(*checked);
                out.push(Ev { id, what: What::Changed });
            }
            Kind::Picker { .. } => out.push(Ev { id, what: What::OpenPicker }),
            Kind::Edit(_) => {}
            _ => out.push(Ev { id, what: What::Click }),
        }
    }

    fn font_of(&self, e: &Edit) -> std::rc::Rc<gdi::Font> {
        gdi::font(&th().pick("Text Regular", e.pt), 96.0 * self.k)
    }

    fn text_width(&self, e: &Edit, from: usize, to: usize) -> i32 {
        let f = self.font_of(e);
        let s: String = e.text.chars().skip(from).take(to.saturating_sub(from)).collect();
        if s.is_empty() { 0 } else { gdi::measure_text(&s.replace(' ', "\u{a0}"), &f, 0, ONE).0 }
    }

    fn edit_inset(&self, e: &Edit) -> i32 {
        sc(self.k, if e.pill { 18.0 } else { 16.0 })
    }

    fn edit_pos(&self, i: usize, x: i32) -> usize {
        let Kind::Edit(e) = &self.ws[i].kind else { return 0 };
        let rel = x - self.ws[i].r.x - self.edit_inset(e) + e.scroll;
        let n = e.text.chars().count();
        let mut best = 0;
        for c in 0..=n {
            if self.text_width(e, 0, c) <= rel {
                best = c;
            } else {
                break;
            }
        }
        // the nearer side of the letter
        if best < n && rel - self.text_width(e, 0, best) > (self.text_width(e, 0, best + 1) - self.text_width(e, 0, best)) / 2 {
            best += 1;
        }
        best
    }

    fn edit_drag(&mut self, i: usize, x: i32) {
        let c = self.edit_pos(i, x);
        if let Kind::Edit(e) = &mut self.ws[i].kind {
            e.caret = c;
        }
    }

    /// Keeps the caret in view.
    fn edit_scroll(&mut self, i: usize) {
        let Kind::Edit(e) = &self.ws[i].kind else { return };
        let inner = self.ws[i].r.w - 2 * self.edit_inset(e);
        let cx = self.text_width(e, 0, e.caret);
        let mut sc = e.scroll;
        if cx - sc > inner {
            sc = cx - inner;
        }
        if cx - sc < 0 {
            sc = cx;
        }
        if let Kind::Edit(e) = &mut self.ws[i].kind {
            e.scroll = sc.max(0);
        }
    }

    pub fn focused_edit(&self) -> bool {
        self.focus.is_some_and(|i| matches!(self.ws.get(i).map(|w| &w.kind), Some(Kind::Edit(_))))
    }

    /// Typed text for the focused field.
    pub fn char(&mut self, ch: char) -> Vec<Ev> {
        let Some(i) = self.focus else { return Vec::new() };
        let id = self.ws[i].id;
        if let Kind::Edit(e) = &mut self.ws[i].kind {
            if ch.is_control() {
                return Vec::new();
            }
            edit_insert(e, &ch.to_string());
            self.edit_scroll(i);
            return vec![Ev { id, what: What::Changed }];
        }
        Vec::new()
    }

    pub fn paste(&mut self, text: &str) -> Vec<Ev> {
        let Some(i) = self.focus else { return Vec::new() };
        let id = self.ws[i].id;
        if let Kind::Edit(e) = &mut self.ws[i].kind {
            let one: String = text.chars().filter(|c| !c.is_control()).collect();
            edit_insert(e, &one);
            self.edit_scroll(i);
            return vec![Ev { id, what: What::Changed }];
        }
        Vec::new()
    }

    pub fn selected_text(&self) -> Option<String> {
        let i = self.focus?;
        let Kind::Edit(e) = &self.ws.get(i)?.kind else { return None };
        let (a, b) = (e.caret.min(e.anchor), e.caret.max(e.anchor));
        (a != b).then(|| e.text.chars().skip(a).take(b - a).collect())
    }

    /// Cursor keys, Tab, Enter and Space. `vk` is the virtual-key code.
    pub fn key_down(&mut self, vk: u16, ctrl: bool, shift: bool) -> Vec<Ev> {
        let mut out = Vec::new();
        const TAB: u16 = 0x09;
        const ENTER: u16 = 0x0d;
        const SPACE: u16 = 0x20;
        const END: u16 = 0x23;
        const HOME: u16 = 0x24;
        const LEFT: u16 = 0x25;
        const RIGHT: u16 = 0x27;
        const DELETE: u16 = 0x2e;
        const BACK: u16 = 0x08;
        if vk == TAB {
            let tabs: Vec<usize> = (0..self.ws.len()).filter(|&i| self.ws[i].tab && self.ws[i].visible && self.ws[i].enabled).collect();
            if !tabs.is_empty() {
                let at = self.focus.and_then(|f| tabs.iter().position(|&t| t == f));
                let n = match (at, shift) {
                    (None, false) => 0,
                    (None, true) => tabs.len() - 1,
                    (Some(a), false) => (a + 1) % tabs.len(),
                    (Some(a), true) => (a + tabs.len() - 1) % tabs.len(),
                };
                self.focus = Some(tabs[n]);
            }
            return out;
        }
        let Some(i) = self.focus.filter(|&i| i < self.ws.len() && self.ws[i].visible) else { return out };
        let id = self.ws[i].id;
        if let Kind::Edit(e) = &mut self.ws[i].kind {
            let n = e.text.chars().count();
            let mut changed = false;
            match vk {
                ENTER => out.push(Ev { id, what: What::Enter }),
                LEFT => {
                    e.caret = if ctrl { word_left(&e.text, e.caret) } else { e.caret.saturating_sub(1) };
                    if !shift {
                        e.anchor = e.caret;
                    }
                }
                RIGHT => {
                    e.caret = if ctrl { word_right(&e.text, e.caret) } else { (e.caret + 1).min(n) };
                    if !shift {
                        e.anchor = e.caret;
                    }
                }
                HOME => {
                    e.caret = 0;
                    if !shift {
                        e.anchor = 0;
                    }
                }
                END => {
                    e.caret = n;
                    if !shift {
                        e.anchor = n;
                    }
                }
                BACK => {
                    if e.caret == e.anchor && e.caret > 0 {
                        e.caret -= 1;
                    }
                    edit_insert(e, "");
                    changed = true;
                }
                DELETE => {
                    if e.caret == e.anchor && e.caret < n {
                        e.caret += 1;
                    }
                    edit_insert(e, "");
                    changed = true;
                }
                0x41 if ctrl => {
                    e.anchor = 0;
                    e.caret = n;
                }
                _ => {}
            }
            if changed {
                out.push(Ev { id, what: What::Changed });
            }
            self.edit_scroll(i);
            return out;
        }
        if vk == ENTER || vk == SPACE {
            self.activate(i, &mut out);
        }
        out
    }

    // ----------------------------------------------------------------------------------- painting

    pub fn paint(&self, c: &Canvas) {
        for (i, w) in self.ws.iter().enumerate() {
            if !w.visible {
                continue;
            }
            let focused = self.focus == Some(i) && w.tab;
            paint_widget(c, w, focused, self.bg, self.k);
        }
    }
}

fn word_left(t: &str, at: usize) -> usize {
    let ch: Vec<char> = t.chars().collect();
    let mut i = at.min(ch.len());
    while i > 0 && ch[i - 1] == ' ' {
        i -= 1;
    }
    while i > 0 && ch[i - 1] != ' ' {
        i -= 1;
    }
    i
}

fn word_right(t: &str, at: usize) -> usize {
    let ch: Vec<char> = t.chars().collect();
    let mut i = at.min(ch.len());
    while i < ch.len() && ch[i] != ' ' {
        i += 1;
    }
    while i < ch.len() && ch[i] == ' ' {
        i += 1;
    }
    i
}

/// Replaces the selection (or inserts at the caret) with `s`.
pub fn edit_insert(e: &mut Edit, s: &str) {
    let (a, b) = (e.caret.min(e.anchor), e.caret.max(e.anchor));
    let mut chars: Vec<char> = e.text.chars().collect();
    let b = b.min(chars.len());
    let a = a.min(b);
    chars.splice(a..b, s.chars());
    e.text = chars.into_iter().collect();
    e.caret = a + s.chars().count();
    e.anchor = e.caret;
}

pub fn paint_widget(c: &Canvas, w: &Widget, focused: bool, bg: Color, k: f32) {
    let t = th();
    let p = t.p();
    let g = c.g;
    let r = w.r;
    let h = if w.enabled { w.hover.value } else { 0.0 };
    match &w.kind {
        Kind::Close => {
            let (cx, cy, a) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0, 6.0 * k);
            let pen = Pen::new(mix(p.muted, p.heading, w.hover.value), 1.3 * k);
            g.smooth(true);
            g.draw_line(pen, cx - a, cy - a, cx + a, cy + a);
            g.draw_line(pen, cx - a, cy + a, cx + a, cy - a);
        }
        Kind::Pill { text, pt, primary } => {
            g.smooth(true);
            let rr = RectF::new(r.x as f32 + 1.0, r.y as f32 + 1.0, r.w as f32 - 3.0, r.h as f32 - 3.0);
            let pv = primary.value;
            let path = t.rounded(rr, rr.h / 2.0);
            let dark = mix(p.control, p.control_hover, h);
            let light = if !w.enabled { p.disabled } else { mix(p.primary, p.primary_hover, h) };
            g.fill_path(&path, mix(dark, light, pv));
            if pv < 0.99 {
                let line = if focused { p.control_line_focus } else { mix(p.control_line, p.control_line_focus, h) };
                g.draw_path(&path, Pen::new(line.with_alpha((255.0 * (1.0 - pv)) as u8), 1.2 * k));
            }
            let ink = mix(if w.enabled { p.control_text } else { p.disabled }, p.on_primary, pv);
            let spec = t.pick(if pv > 0.5 { "Display Bold" } else { "Display Regular" }, *pt);
            c.text(text, &spec, Rect::new(rr.x.round() as i32 + 0, rr.y.round() as i32, rr.w.round() as i32, rr.h.round() as i32), ink, CENTER);
        }
        Kind::Check { text, fade, .. } => {
            g.smooth(true);
            let d = 19.0 * k;
            let bx = RectF::new(r.x as f32 + 1.0, r.y as f32 + (r.h as f32 - d) / 2.0, d, d);
            let cv = fade.value;
            g.draw_rect(bx, Pen::new(mix(p.muted, p.control_text, if w.enabled { w.hover.value } else { 0.0 }), 1.2 * k));
            if cv > 0.01 {
                let fill = if w.enabled { p.primary } else { p.disabled };
                g.fill_rect(bx, fill.with_alpha((255.0 * cv) as u8));
                let tick = Pen::new(p.on_primary.with_alpha((255.0 * cv) as u8), 2.0 * k).round();
                g.draw_lines(tick, &[(bx.x + d * 0.24, bx.y + d * 0.52), (bx.x + d * 0.42, bx.y + d * 0.70), (bx.x + d * 0.77, bx.y + d * 0.32)]);
            }
            let _ = bg;
            let tr = Rect::new(r.x + (32.0 * k) as i32, r.y, r.w - (32.0 * k) as i32, r.h);
            c.text(text, &t.body(), tr, if w.enabled { p.control_text } else { p.disabled }, MIDDLE);
            if focused {
                g.draw_rect(RectF::new(r.x as f32, r.y as f32 + 1.0, r.w as f32 - 1.0, r.h as f32 - 2.0), Pen::new(p.control_line_focus.with_alpha(90), 1.0));
            }
        }
        Kind::Edit(e) => {
            g.smooth(true);
            let inset = if e.pill { 18.0 * k } else { 16.0 * k } as i32;
            if e.pill {
                let rr = RectF::new(r.x as f32 + 1.0, r.y as f32 + 1.0, r.w as f32 - 3.0, r.h as f32 - 3.0);
                let path = t.rounded(rr, rr.h / 2.0);
                g.fill_path(&path, p.control);
                g.draw_path(&path, Pen::new(if focused { p.control_line_focus } else { p.surface_line }, 1.2));
            } else {
                g.fill_rect(r.f(), p.control);
                g.draw_rect(RectF::new(r.x as f32, r.y as f32, r.w as f32 - 1.0, r.h as f32 - 1.0), Pen::new(if focused { p.control_line_focus } else { p.control_line }, 1.0));
            }
            let spec = t.pick("Text Regular", e.pt);
            let font = gdi::font(&spec, 96.0 * k);
            let (_, th_) = gdi::measure_text("Ag", &font, 0, ONE);
            let ty = r.y + (r.h - th_) / 2;
            let clip = Rect::new(r.x + inset, r.y + 2, r.w - 2 * inset, r.h - 4);
            let state = g.save();
            g.clip_rect(clip);
            let width = |a: usize, b: usize| -> i32 {
                let s: String = e.text.chars().skip(a).take(b.saturating_sub(a)).collect();
                if s.is_empty() { 0 } else { gdi::measure_text(&s.replace(' ', "\u{a0}"), &font, 0, ONE).0 }
            };
            let x0 = clip.x - e.scroll;
            if focused && e.caret != e.anchor {
                let (a, b) = (e.caret.min(e.anchor), e.caret.max(e.anchor));
                g.fill_rect(RectF::new((x0 + width(0, a)) as f32, ty as f32, (width(a, b)) as f32, th_ as f32), p.accent.with_alpha(110));
            }
            if e.text.is_empty() {
                c.text(&e.hint, &spec, Rect::new(clip.x, ty, clip.w, th_), p.muted, ONE);
            } else {
                c.text(&e.text, &spec, Rect::new(x0, ty, width(0, e.text.chars().count()) + 8, th_), p.control_text, ONE);
            }
            if focused && ((super::anim::now() / 530.0) as i64) % 2 == 0 {
                let cx = (x0 + width(0, e.caret)) as f32;
                g.draw_line(Pen::new(p.control_text, 1.0), cx, ty as f32, cx, (ty + th_) as f32);
            }
            g.restore(state);
        }
        Kind::Link { text, look, bold, pt } => {
            let (idle, hot) = match look {
                LinkLook::Blue => (t.link, t.link_hover),
                LinkLook::Muted => (p.muted, p.accent),
                LinkLook::Accent => (p.accent, p.accent_hover),
            };
            let ink = if w.enabled { mix(idle, hot, w.hover.value) } else { p.disabled };
            let mut spec = t.pick(if *bold { "Text Bold" } else { "Text Regular" }, *pt);
            if h > 0.5 || focused {
                spec = spec.underlined();
            }
            c.text(text, &spec, r, ink, ONE);
        }
        Kind::Picker { items, index, open } => {
            g.smooth(true);
            let rr = RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0);
            let path = rounded_exact(rr, rr.h / 2.0);
            g.fill_path(&path, if w.hover.value > 0.5 || *open { p.control_hover } else { p.control });
            g.draw_path(&path, Pen::new(if *open || focused { p.accent } else { p.surface_line }, 1.0));
            let ink = if w.enabled { p.heading } else { p.muted };
            let txt = items.get(*index).cloned().unwrap_or_default();
            c.text(&txt, &t.pick("Text Medium", 9.25), Rect::new(r.x + (16.0 * k) as i32, r.y, r.w - (48.0 * k) as i32, r.h), ink, Tf(MIDDLE.0 | Tf::END_ELLIPSIS.0));
            let (ax, ay, a) = (r.x as f32 + r.w as f32 - 22.0 * k, r.y as f32 + r.h as f32 / 2.0, 4.0 * k);
            g.draw_lines(Pen::new(if w.enabled { p.text } else { p.muted }, 1.6 * k).round(), &[(ax - a, ay - a / 2.0), (ax, ay + a / 2.0), (ax + a, ay - a / 2.0)]);
        }
        Kind::Text { text, font, color, wrap } => {
            c.text(text, font, r, *color, if *wrap { WRAP } else { ONE });
        }
        Kind::Section { text } => {
            c.text(&t.case(text), &t.section(), r, p.label, ONE);
        }
        Kind::Group { text, first } => {
            let spec_classic = t.pick("Display Medium", 15.0);
            if t.d.shell() == "classic" {
                if !*first {
                    g.draw_line(Pen::new(p.surface_line, k.max(1.0)), r.x as f32, r.y as f32 + k * 14.0, r.right() as f32, r.y as f32 + k * 14.0);
                }
                let (_, th_) = c.measure(text, &spec_classic, 0, ONE);
                c.text(text, &spec_classic, Rect::new(r.x, r.bottom() - th_ - (k * 2.0) as i32, r.w, th_), p.heading, ONE);
            } else {
                let shell = t.d.shell();
                let f = if shell == "showcase" { t.pick("Display Bold", 16.0) } else { t.display(if shell == "library" { 21.0 } else { 19.0 }) };
                let (tw, th_) = c.measure(text, &f, 0, ONE);
                let mut y = r.bottom() - th_ - (k * 6.0) as i32;
                g.smooth(true);
                match shell {
                    "showcase" => {
                        let d = 8.0 * k;
                        g.fill_ellipse(RectF::new(r.x as f32, y as f32 + th_ as f32 / 2.0 - d / 2.0, d, d), p.accent);
                        c.text(text, &f, Rect::new(r.x + (16.0 * k) as i32, y, r.w, th_), p.heading, ONE);
                    }
                    "dashboard" => {
                        c.text(text, &f, Rect::new(r.x, y, r.w, th_), p.heading, ONE);
                        let ly = y as f32 + th_ as f32 / 2.0 + k;
                        g.draw_line(Pen::new(p.surface_line, k.max(1.0)), r.x as f32 + tw as f32 + 14.0 * k, ly, r.right() as f32, ly);
                    }
                    _ => {
                        y -= (6.0 * k) as i32;
                        c.text(text, &f, Rect::new(r.x, y, r.w, th_), p.heading, ONE);
                        g.fill_rect(RectF::new(r.x as f32, y as f32 + th_ as f32 + 3.0 * k, 24.0 * k, 3.0 * k), p.accent);
                    }
                }
            }
        }
        Kind::Rule => {
            g.draw_line(Pen::new(p.surface_line, (k).max(1.0)), r.x as f32, r.y as f32, r.right() as f32, r.y as f32);
        }
        Kind::Area => {}
    }
}

// ---------------------------------------------------------------------------------------------
// DialogHeader
// ---------------------------------------------------------------------------------------------

/// Where the caption, the title and the text under a header start (`DialogHeader.TextLeft`).
pub fn header_text_left(k: f32) -> i32 {
    sc(k, if th().d.shell() == "classic" { 120.0 } else { 36.0 })
}

/// The header's height (`PreferredHeight`).
pub fn header_height(k: f32) -> i32 {
    sc(k, match th().d.shell() {
        "classic" => 136.0,
        "library" => 100.0,
        _ => 86.0,
    })
}

/// The close mark's rectangle in a header `w` wide.
pub fn close_rect(w: i32, k: f32) -> Rect {
    Rect::new(w - sc(k, 46.0), sc(k, 12.0), sc(k, 34.0), sc(k, 30.0))
}

/// `DialogHeader.OnPaint`, without its close mark (a [`Kind::Close`] widget).
pub fn paint_header(c: &Canvas, w: i32, title: &str, show_title: bool, k: f32) {
    let t = th();
    let p = t.p();
    let g = c.g;
    let s = |v: f32| sc(k, v);
    g.smooth(true);
    let left = header_text_left(k);
    let shell = if show_title { t.d.shell() } else { "none" };
    match shell {
        "showcase" => {
            super::mark::draw(g, RectF::new(s(34.0) as f32, s(26.0) as f32, s(32.0) as f32, s(32.0) as f32), 1.0);
            let f = t.pick("Display Black", 20.0);
            c.text(title, &f, Rect::new(s(80.0), s(26.0), w, s(32.0)), p.heading, MIDDLE);
            g.draw_line(Pen::new(p.surface_line, k.max(1.0)), s(34.0) as f32, s(78.0) as f32, (w - s(34.0)) as f32, s(78.0) as f32);
        }
        "dashboard" => {
            let f = t.display(23.0);
            let (_, th_) = c.measure(title, &f, 0, ONE);
            let y = s(42.0) - th_ / 2;
            g.fill_rect(RectF::new(s(36.0) as f32, (s(42.0) - s(13.0)) as f32, s(4.0) as f32, s(26.0) as f32), p.accent);
            c.text(title, &f, Rect::new(s(50.0), y, w, th_), p.heading, ONE);
            g.draw_line(Pen::new(p.surface_line, k.max(1.0)), 0.0, s(80.0) as f32, w as f32, s(80.0) as f32);
        }
        "library" => {
            let f = t.display(27.0);
            let (_, th_) = c.measure(title, &f, 0, ONE);
            c.text(title, &f, Rect::new(left - s(1.0), s(30.0), w, th_), p.heading, ONE);
            let path = rounded_exact(RectF::new(left as f32, (s(34.0) + th_) as f32, s(36.0) as f32, s(4.0) as f32), s(2.0) as f32);
            g.fill_path(&path, p.accent);
        }
        "none" => {}
        // the Rafa design's popups (its own settings popup's look): the title alone, pink, over a line
        "rafa" => {
            let f = t.pick("Text Black", 15.0);
            c.text(&title.to_uppercase(), &f, Rect::new(left, s(28.0), w - left - s(60.0), s(36.0)), p.accent, MIDDLE);
            g.draw_line(Pen::new(p.surface_line, k.max(1.0)), left as f32, s(78.0) as f32, (w - s(36.0)) as f32, s(78.0) as f32);
        }
        _ => {
            super::mark::draw(g, RectF::new(s(40.0) as f32, s(44.0) as f32, s(58.0) as f32, s(58.0) as f32), 1.0);
            c.text("Mangrove", &t.pick("Text Bold", 8.25), Rect::new(left + s(2.0), s(40.0), w, s(20.0)), p.heading, ONE);
            c.text(title, &t.pick("Display Regular", 28.0), Rect::new(left - s(3.0), s(56.0), w, s(56.0)), p.heading, ONE);
            g.draw_line(Pen::new(p.surface_line, k.max(1.0)), left as f32, s(126.0) as f32, (w - s(44.0)) as f32, s(126.0) as f32);
        }
    }
}

/// The popup's frame: the dialog colour and a one-pixel line.
pub fn paint_frame(c: &Canvas, w: i32, h: i32) {
    let p = th().p();
    c.g.fill_rect(RectF::new(0.0, 0.0, w as f32, h as f32), p.surface);
    c.g.draw_rect(RectF::new(0.0, 0.0, w as f32 - 1.0, h as f32 - 1.0), Pen::new(p.surface_line, 1.0));
}

/// The widest of a pill's label in its bolder weight, for sizing (`PillButton.TextWidth`).
pub fn pill_text_width(c: &Canvas, text: &str, pt: f32) -> i32 {
    c.measure(&th().case(text), &th().pick("Display Bold", pt), 0, ONE).0
}

pub fn unused() {}
