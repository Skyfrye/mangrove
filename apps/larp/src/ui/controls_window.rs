// Ported from Ignition's ControlsWindow.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The Controls window: a dialog over the launcher (one of the window's popups, a `mods_kit::Overlay`) with
//! two pill tabs (keyboard and mouse, controller), a scrolling page, and Save / Cancel / Reset to defaults
//! at the bottom right. Keys are read from and written to bindings.ini through `ui_logic::dilih_keymap`.
//!
//! Mangrove's keys page: every action of `larp_pc_icons::bindings::ACTIONS`, grouped by situation (on foot,
//! aiming, in a vehicle, flying, menus), each with two key slots at least (a key or a combo such as
//! Shift+X). Click a slot and press a key, or hold Ctrl, Shift or Alt and press one, or click a mouse
//! button or turn the wheel ("PRESS A KEY..."; Esc cancels; Mouse1 and Mouse2 only after a confirm, so a
//! click on the window is not taken as a key). A key another action of the situation has asks before it
//! is taken. The x or a right click empties a slot, Reset puts an action's default keys back, and Save
//! writes only the lines that changed (the old file kept once as bindings.ini.bak). The pending edits
//! live in `ui_logic::key_edits`. Based on Ignition by zro (MIT).

use std::collections::{HashMap, HashSet};

use crate::ui_logic::key_edits::{Capture, KeyEdits, Step};
use crate::ui_logic::{Package, dilih_keymap};
use larp_pc_icons::bindings::{self, Context, SettingInfo};

use super::controls::Canvas;
use super::doc::{Btn, Doc, Event, Kind, Row, Tone, Widget};
use super::gdi::Tf;
use super::gdip::{Pen, Rect, RectF};
use super::lang;
use super::mods_kit::Overlay;
use super::page::{Cursor, PageEvent};
use super::package;
use super::theme::{rounded_exact, th};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Keyboard,
    Controller,
}

/// A slot waiting for a key.
struct Cap {
    id: String,
    slot: usize,
    capture: Capture,
    /// The modifiers pressed so far, as the slot says them (`CTRL+`).
    preview: String,
}

/// A question that waits for a click before a key is taken.
enum Prompt {
    /// Mouse1 or Mouse2 for the slot: a click on the window is no binding until this is said.
    Mouse { id: String, slot: usize, vk: u8, entry: String },
    /// A key (`slot`: the one to set; none: the defaults to put back) other actions of the situation have.
    Conflict { id: String, slot: Option<usize>, entries: Vec<String>, others: Vec<(String, String)> },
}

pub struct ControlsWindow {
    pkg: Package,
    doc: Doc,
    tab: Tab,
    edits: KeyEdits,
    settings: Vec<SettingInfo>,
    /// Setting edits not saved yet: name to its value (the keys' are in `edits`).
    set_edits: HashMap<String, String>,
    cap: Option<Cap>,
    prompt: Option<Prompt>,
    /// The situations folded away (ids `fold:<section>`).
    folded: HashSet<String>,
    /// The modifiers a script says are held (`launcher-shot`; the real ones come from the keyboard).
    script_mods: Option<Vec<u8>>,
    error: Option<String>,
    closed: bool,
    rect: Rect,
    hot: Option<usize>,
    built: bool,
    k: f32,
}

const TABS: [&str; 2] = ["KEYBOARD & MOUSE", "CONTROLLER"];

impl ControlsWindow {
    pub fn new() -> ControlsWindow {
        ControlsWindow::with_package(Package::new(&package::root()))
    }

    pub fn with_package(pkg: Package) -> ControlsWindow {
        let folded = Context::ALL.iter().filter(|c| **c != Context::OnFoot).map(|c| format!("fold:{}", c.section())).collect();
        let mut w = ControlsWindow { pkg, doc: Doc::new(), tab: Tab::Keyboard, edits: KeyEdits::default(), settings: Vec::new(), set_edits: HashMap::new(), cap: None, prompt: None, folded, script_mods: None, error: None, closed: false, rect: Rect::default(), hot: None, built: false, k: 1.0 };
        w.load();
        w
    }

    pub fn show_tab(&mut self, controller: bool) {
        self.tab = if controller { Tab::Controller } else { Tab::Keyboard };
        self.built = false;
    }

    fn load(&mut self) {
        let path = self.pkg.bindings_ini();
        match dilih_keymap::actions(&path).and_then(|a| dilih_keymap::settings(&path).map(|s| (a, s))) {
            Ok((a, s)) => {
                self.edits = KeyEdits::new(a);
                self.settings = s;
                self.error = None;
            }
            Err(_) => {
                // no file yet: the engine's defaults show
                self.edits = KeyEdits::new(bindings::actions_in(bindings::DEFAULTS).unwrap_or_default());
                self.settings = bindings::settings_in(bindings::DEFAULTS).unwrap_or_default();
            }
        }
        self.built = false;
    }

    fn setting(&self, name: &str) -> Option<&SettingInfo> {
        self.settings.iter().find(|s| s.name == name)
    }

    fn value_of(&self, s: &SettingInfo) -> String {
        self.set_edits.get(s.name).cloned().unwrap_or_else(|| if s.value.is_empty() { s.default.clone() } else { s.value.clone() })
    }

    fn section(&mut self, text: &str) {
        self.doc.add(Row::new("", Kind::Section { text: lang::t(text) }));
    }

    fn rebuild(&mut self) {
        self.built = true;
        let scroll = self.doc.scroll;
        self.doc.clear();
        let names: &[(&str, &[&str])] = match self.tab {
            Tab::Keyboard => &[("MOUSE", &["Sensitivity", "AimSensitivity", "InvertY"]), ("MOUSE CAMERA", &["NativeAim", "MenuMouse", "VehicleCamera"]), ("DRIVING", &["SprintMode", "EntryMouse"])],
            Tab::Controller => &[("BUTTON PROMPTS", &["ButtonPrompts"]), ("GAMEPADS", &["StickDragRange"])],
        };
        if self.tab == Tab::Keyboard {
            self.keys_rows();
        }
        for (title, list) in names {
            let rows: Vec<SettingInfo> = list.iter().filter_map(|n| self.setting(n).cloned()).collect();
            if rows.is_empty() {
                continue;
            }
            self.section(title);
            for s in rows {
                let cur = self.value_of(&s);
                let id = format!("set:{}", s.name);
                if !s.choices.is_empty() {
                    let labels: Vec<String> = s.choices.iter().map(|(_, t)| lang::t(t)).collect();
                    let i = s.choices.iter().position(|(v, _)| v.eq_ignore_ascii_case(&cur)).unwrap_or(0);
                    let w = if s.choices.len() <= 3 { Widget::Segments(labels) } else { Widget::Picker(labels) };
                    self.doc.add(Row::new(&id, Kind::Option { label: lang::t(s.label), w }).index(i));
                } else if let Some((lo, hi, step)) = s.range {
                    let n = (((hi - lo) / step).round() as usize).min(40);
                    let v: f64 = cur.parse().unwrap_or(s.default.parse().unwrap_or(lo));
                    let i = (((v - lo) / step).round().max(0.0) as usize).min(n);
                    let labels = (0..=n).map(|j| if step < 0.01 { format!("{:.4}", lo + step * j as f64) } else { format!("{:.2}", lo + step * j as f64) }).collect();
                    self.doc.add(Row::new(&id, Kind::Option { label: lang::t(s.label), w: Widget::Slider(labels) }).index(i));
                }
                self.doc.add(Row::new("", Kind::Note { text: lang::t(s.about), tone: Tone::Normal, small: true }));
            }
        }
        if self.tab == Tab::Controller {
            self.section("INPUT");
            self.doc.add(Row::new("", Kind::Note { text: lang::t("The game picks up a controller on its own and the prompts follow the last device used."), tone: Tone::Normal, small: false }));
        }
        if let Some(e) = &self.error {
            self.doc.add(Row::new("", Kind::Note { text: e.clone(), tone: Tone::Bad, small: false }));
        }
        self.doc.link_sections();
        for r in &mut self.doc.rows {
            if self.folded.contains(&r.id) {
                r.collapsed = true;
            }
        }
        self.doc.relayout();
        self.doc.scroll = scroll;
        let _ = Btn { text: String::new(), id: String::new(), primary: false };
    }

    /// The key rows: each situation a foldable section, each action of it a row of slots.
    fn keys_rows(&mut self) {
        let mut last = None;
        for a in self.edits.actions().to_vec() {
            if last != Some(a.context) {
                self.doc.add(Row::new(&format!("fold:{}", a.context.section()), Kind::Section { text: lang::t(&context_title(a.context)) }));
                last = Some(a.context);
            }
            let mut slots = self.edits.slots(&a.id);
            let mut waiting = None;
            if let Some(c) = self.cap.as_ref().filter(|c| c.id == a.id) {
                waiting = Some(c.slot);
                let at = c.slot.min(slots.len() - 1);
                slots[at] = if c.preview.is_empty() { lang::t("Press a key…") } else { format!("{}…", c.preview) };
                waiting = waiting.map(|_| at);
            }
            let reset = !self.edits.is_default(&a.id);
            self.doc.add(Row::new(&format!("keys:{}", a.id), Kind::Keys { label: lang::t(a.label), slots, waiting, reset }));
        }
    }

    fn save(&mut self) {
        let keys: Vec<(String, String)> = self.edits.changes().into_iter().map(|(id, v)| (id, v.join(", "))).collect();
        let sets: Vec<(String, String)> = self.set_edits.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        if !self.pkg.bindings_ini().is_file() {
            if let Some(d) = self.pkg.bindings_ini().parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(self.pkg.bindings_ini(), bindings::DEFAULTS);
        }
        match dilih_keymap::write(&self.pkg.bindings_ini(), &keys, &sets) {
            Ok(()) => self.closed = true,
            Err(e) => {
                self.error = Some(e);
                self.built = false;
            }
        }
    }

    /// Every action's default keys back (not written until Save; the mouse settings stay).
    fn reset(&mut self) {
        self.cap = None;
        self.prompt = None;
        self.edits.reset_all();
        self.built = false;
    }

    fn pump(&mut self) {
        for ev in self.doc.take_events() {
            self.apply(&ev);
        }
    }

    fn apply(&mut self, ev: &Event) {
        if let Some(name) = ev.id.strip_prefix("set:") {
            let Some(s) = self.setting(name).cloned() else { return };
            let v = if !s.choices.is_empty() {
                s.choices.get(ev.index).map(|c| c.0.to_owned())
            } else {
                s.range.map(|(lo, _, step)| format!("{}", ((lo + step * ev.index as f64) * 1000.0).round() / 1000.0))
            };
            if let Some(v) = v {
                self.set_edits.insert(name.to_owned(), v);
            }
        } else if ev.id.starts_with("fold:") {
            if ev.index == 1 {
                self.folded.insert(ev.id.clone());
            } else {
                self.folded.remove(&ev.id);
            }
        } else if let Some(id) = ev.id.strip_prefix("keys:") {
            self.prompt = None;
            match ev.text.as_str() {
                "pick" => self.cap = Some(Cap { id: id.to_owned(), slot: ev.index, capture: Capture::new(), preview: String::new() }),
                "clear" => {
                    self.cap = None;
                    self.edits.clear_slot(id, ev.index);
                }
                "reset" => {
                    self.cap = None;
                    let conflicts = self.edits.reset_conflicts(id);
                    if conflicts.is_empty() {
                        self.edits.reset(id);
                    } else {
                        let entries = conflicts.iter().map(|(e, _)| e.clone()).collect();
                        let mut others: Vec<(String, String)> = Vec::new();
                        for (_, o) in conflicts {
                            for x in o {
                                if !others.contains(&x) {
                                    others.push(x);
                                }
                            }
                        }
                        self.prompt = Some(Prompt::Conflict { id: id.to_owned(), slot: None, entries, others });
                    }
                }
                _ => {}
            }
            self.built = false;
        }
    }

    /// A key or combo came out of the capture for slot `slot` of `id`: set, or ask about the clash.
    fn got(&mut self, id: &str, slot: usize, entry: String) {
        self.cap = None;
        let others = self.edits.conflicts(id, &entry);
        if others.is_empty() {
            self.edits.set_slot(id, slot, &entry);
        } else {
            self.prompt = Some(Prompt::Conflict { id: id.to_owned(), slot: Some(slot), entries: vec![entry], others });
        }
        self.built = false;
    }

    /// Takes what a capture step says.
    fn step(&mut self, step: Step) {
        let Some(c) = self.cap.as_mut() else { return };
        match step {
            Step::Waiting(p) => c.preview = p,
            Step::Cancelled => self.cap = None,
            Step::Got(e) => {
                let (id, slot) = (c.id.clone(), c.slot);
                self.got(&id, slot, e);
            }
            Step::Confirm(vk, entry) => {
                let (id, slot) = (c.id.clone(), c.slot);
                self.cap = None;
                self.prompt = Some(Prompt::Mouse { id, slot, vk, entry });
            }
        }
        self.built = false;
    }

    /// The prompt's answer: yes takes the key, no leaves everything as it was.
    fn answer(&mut self, yes: bool) {
        let Some(p) = self.prompt.take() else { return };
        self.built = false;
        if !yes {
            return;
        }
        match p {
            Prompt::Mouse { id, slot, entry, .. } => self.got(&id, slot, entry),
            Prompt::Conflict { id, slot, entries, .. } => {
                for e in &entries {
                    self.edits.take_from_others(&id, e);
                }
                match slot {
                    Some(n) => self.edits.set_slot(&id, n, &entries[0]),
                    None => self.edits.reset(&id),
                }
            }
        }
    }

    /// The modifiers held now (Shift 0x10, Ctrl 0x11, Alt 0x12).
    fn held_mods(&self) -> Vec<u8> {
        if let Some(m) = &self.script_mods {
            return m.clone();
        }
        held_modifiers()
    }

    /// A key went down while a slot waits (`mods` the modifiers held).
    fn cap_key_down(&mut self, vk: u8, mods: &[u8]) {
        let Some(c) = self.cap.as_mut() else { return };
        let step = c.capture.key_down(vk, mods, false);
        self.step(step);
    }

    fn cap_key_up(&mut self, vk: u8) {
        let Some(c) = self.cap.as_mut() else { return };
        let step = c.capture.key_up(vk);
        self.step(step);
    }

    fn cap_button(&mut self, vk: u8) {
        let mods = self.held_mods();
        let Some(c) = self.cap.as_mut() else { return };
        let step = c.capture.button(vk, &mods);
        self.step(step);
    }

    /// The hint, the waiting slot or the question, in the strip under the keys.
    fn banner_text(&self) -> (String, bool) {
        if let Some(p) = &self.prompt {
            return match p {
                Prompt::Mouse { id, vk, entry, .. } => {
                    let button = if *vk == 1 { "left" } else { "right" };
                    (lang::f("Use the {0} mouse button ({1}) for \"{2}\"? A click on this window is not taken as a key until you say so.", &[&lang::t(button), entry, &self.edits.label(id)]), true)
                }
                Prompt::Conflict { id, entries, others, .. } => {
                    let names: Vec<String> = others.iter().map(|(_, l)| format!("\"{}\"", lang::t(l))).collect();
                    let ctx = bindings::action(id).map_or("", |a| a.context.label());
                    let what = entries.iter().map(|e| e.to_uppercase()).collect::<Vec<_>>().join(", ");
                    (lang::f("{0} is already used for {1} ({2}). Take it for \"{3}\"? {1} will be left without it.", &[&what, &names.join(" and "), &lang::t(ctx), &self.edits.label(id)]), true)
                }
            };
        }
        if let Some(c) = &self.cap {
            return (lang::f("Press a key for \"{0}\", or hold Ctrl, Shift or Alt and press one for a combination. A mouse button or the wheel works too. Esc cancels.", &[&self.edits.label(&c.id)]), true);
        }
        (lang::t("Click a slot, then press a key or a combination such as Shift+X. The x or a right click empties a slot; Reset puts an action's keys back. A combination wins over its last key alone while its modifiers are held. Save writes the file."), false)
    }

    fn banner_rect(&self, k: f32) -> Rect {
        let s = |v: f32| (v * k).round() as i32;
        let b = self.body(k);
        Rect::new(b.x, b.y + b.h + s(8.0), b.w, s(70.0))
    }

    /// The strip's buttons: (rect, text, yes).
    fn banner_buttons(&self, k: f32) -> Vec<(Rect, &'static str, bool)> {
        let s = |v: f32| (v * k).round() as i32;
        let r = self.banner_rect(k);
        let (h, w) = (s(38.0), s(130.0));
        let y = r.y + (r.h - h) / 2;
        let mut x = r.x + r.w - s(12.0);
        let mut out = Vec::new();
        let labels: &[(&'static str, bool)] = match &self.prompt {
            Some(Prompt::Mouse { vk, .. }) => &[(if *vk == 1 { "USE MOUSE1" } else { "USE MOUSE2" }, true), ("CANCEL", false)],
            Some(Prompt::Conflict { .. }) => &[("TAKE IT", true), ("CANCEL", false)],
            None if self.cap.is_some() => &[("CANCEL", false)],
            None => &[],
        };
        for (text, yes) in labels.iter().rev() {
            x -= w;
            out.push((Rect::new(x, y, w, h), *text, *yes));
            x -= s(8.0);
        }
        out.reverse();
        out
    }

    fn buttons(&self, k: f32) -> [(Rect, &'static str, bool); 3] {
        let s = |v: f32| (v * k).round() as i32;
        let r = self.rect;
        let (h, y) = (s(54.0), r.y + r.h - s(54.0) - s(24.0));
        let w = |t: &str| s(170.0).max(t.chars().count() as i32 * s(9.0) + s(60.0));
        let (wr, wc, ws) = (w("RESET TO DEFAULTS"), w("CANCEL"), w("SAVE"));
        let mut x = r.x + r.w - s(36.0);
        x -= ws;
        let save = Rect::new(x, y, ws, h);
        x -= s(12.0) + wc;
        let cancel = Rect::new(x, y, wc, h);
        x -= s(12.0) + wr;
        [(save, "SAVE", true), (cancel, "CANCEL", false), (Rect::new(x, y, wr, h), "RESET TO DEFAULTS", false)]
    }

    fn tab_rects(&self, k: f32) -> [Rect; 2] {
        let s = |v: f32| (v * k).round() as i32;
        let r = self.rect;
        let w = (r.w - s(72.0) - s(12.0)) / 2;
        let y = r.y + s(96.0);
        [Rect::new(r.x + s(36.0), y, w, s(46.0)), Rect::new(r.x + s(36.0) + w + s(12.0), y, w, s(46.0))]
    }

    fn body(&self, k: f32) -> Rect {
        let s = |v: f32| (v * k).round() as i32;
        let r = self.rect;
        let top = r.y + s(160.0);
        let strip = if self.tab == Tab::Keyboard { s(86.0) } else { 0 };
        Rect::new(r.x + s(36.0), top, r.w - s(72.0) - s(14.0), r.y + r.h - s(100.0) - top - strip)
    }
}

/// What a situation is called over its keys.
fn context_title(c: Context) -> String {
    match c {
        Context::OnFoot => "ON FOOT".into(),
        Context::Aiming => "AIMING (ON FOOT, AIM HELD)".into(),
        Context::Vehicle => "IN A VEHICLE".into(),
        Context::Aircraft => "FLYING".into(),
        Context::Menu => "MENUS AND MAP".into(),
    }
}

/// The modifiers held now, from the keyboard: 0x10 Shift, 0x11 Ctrl, 0x12 Alt.
fn held_modifiers() -> Vec<u8> {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
    // SAFETY: a plain query of the keyboard state.
    let down = |vk: i32| unsafe { GetKeyState(vk) } < 0;
    [(0x10, 0x10), (0x11, 0x11), (0x12, 0x12)].iter().filter(|(v, _)| down(*v)).map(|(_, m)| *m as u8).collect()
}

impl ControlsWindow {
    fn paint_in(&mut self, c: &Canvas, win: Rect) {
        let k = c.k;
        self.k = k;
        let s = |v: f32| (v * k).round() as i32;
        let t = th();
        let p = t.p();
        let (w, h) = (s(1000.0).min(win.w - s(40.0)), s(820.0).min(win.h - s(40.0)));
        self.rect = Rect::new(win.x + (win.w - w) / 2, win.y + (win.h - h) / 2, w, h);
        let r = self.rect;
        let g = c.g;
        g.smooth(true);
        let rr = RectF::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32);
        let path = t.rounded(rr, 14.0 * k);
        g.fill_path(&path, p.surface);
        g.draw_path(&path, Pen::new(p.surface_line, 1.2 * k));
        // header
        c.text(&t.case(&lang::t("Controls")), &t.pick("Display Bold", 13.0), Rect::new(r.x + s(36.0), r.y + s(38.0), r.w, s(30.0)), p.accent, Tf::NO_PADDING);
        for (i, tr) in self.tab_rects(k).iter().enumerate() {
            let on = (i == 0) == (self.tab == Tab::Keyboard);
            let hot = self.hot == Some(i);
            let rect = RectF::new(tr.x as f32 + 1.0, tr.y as f32 + 1.0, tr.w as f32 - 3.0, tr.h as f32 - 3.0);
            let path = rounded_exact(rect, rect.h / 2.0);
            g.fill_path(&path, if on { p.primary } else if hot { p.control_hover } else { p.control });
            if !on {
                g.draw_path(&path, Pen::new(p.control_line, 1.2 * k));
            }
            c.text(&t.case(TABS[i]), &t.pick(if on { "Display Bold" } else { "Display Regular" }, 10.0), *tr, if on { p.on_primary } else { p.control_text }, Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0));
        }
        if !self.built {
            self.rebuild();
        }
        let b = self.body(k);
        self.doc.paint(c, b);
        // a row cut by the strip under the list fades out instead of ending in a hard edge
        let fade = s(26.0);
        g.fill_rect(RectF::new(b.x as f32, (b.y + b.h - fade) as f32, b.w as f32 + s(14.0) as f32, fade as f32), super::gdip::Fill::Linear(RectF::new(b.x as f32, (b.y + b.h - fade) as f32, b.w as f32, fade as f32), p.surface.with_alpha(0), p.surface, 90.0));
        if self.tab == Tab::Keyboard {
            self.paint_banner(c);
        }
        for (i, (br, text, primary)) in self.buttons(k).iter().enumerate() {
            let hot = self.hot == Some(10 + i);
            let rect = RectF::new(br.x as f32 + 1.0, br.y as f32 + 1.0, br.w as f32 - 3.0, br.h as f32 - 3.0);
            let path = rounded_exact(rect, rect.h / 2.0);
            g.fill_path(&path, if *primary { p.primary } else if hot { p.control_hover } else { p.control });
            if !*primary {
                g.draw_path(&path, Pen::new(p.control_line, 1.2 * k));
            }
            c.text(&t.case(&lang::t(text)), &t.pick(if *primary { "Display Bold" } else { "Display Regular" }, 9.75), *br, if *primary { p.on_primary } else { p.control_text }, Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0));
        }
    }

    /// The strip under the keys: a hint, or what the waiting slot or the question says, with its buttons.
    fn paint_banner(&self, c: &Canvas) {
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let t = th();
        let p = t.p();
        let g = c.g;
        let r = self.banner_rect(k);
        let (text, active) = self.banner_text();
        let rect = RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0);
        let path = t.rounded(rect, 10.0 * k);
        g.fill_path(&path, p.control);
        g.draw_path(&path, Pen::new(if active { p.accent } else { p.surface_line }, if active { 1.6 * k } else { 1.0 * k }));
        let buttons = self.banner_buttons(k);
        let right = buttons.first().map_or(r.x + r.w - s(14.0), |(b, _, _)| b.x - s(12.0));
        let width = right - r.x - s(32.0);
        let words = Tf(Tf::WORD_BREAK.0 | Tf::NO_PADDING.0);
        let font = t.pick("Text Regular", 9.5);
        let th_ = c.measure(&text, &font, width, words).1;
        c.text(&text, &font, Rect::new(r.x + s(16.0), r.y + (r.h - th_) / 2, width, th_ + s(4.0)), if active { p.heading } else { p.text }, words);
        for (i, (br, label, yes)) in buttons.iter().enumerate() {
            let hot = self.hot == Some(20 + i);
            let rect = RectF::new(br.x as f32 + 1.0, br.y as f32 + 1.0, br.w as f32 - 3.0, br.h as f32 - 3.0);
            let path = rounded_exact(rect, rect.h / 2.0);
            g.fill_path(&path, if *yes { p.primary } else if hot { p.control_hover } else { p.surface });
            if !*yes {
                g.draw_path(&path, Pen::new(p.control_line, 1.2 * k));
            }
            c.text(&t.case(&lang::t(label)), &t.pick(if *yes { "Display Bold" } else { "Display Regular" }, 9.0), *br, if *yes { p.on_primary } else { p.control_text }, Tf(Tf::H_CENTER.0 | Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0));
        }
    }

    fn mouse_move(&mut self, x: i32, y: i32) -> bool {
        let k = self.doc_k();
        let mut hot = None;
        for (i, r) in self.tab_rects(k).iter().enumerate() {
            if r.contains(x, y) {
                hot = Some(i);
            }
        }
        for (i, (r, _, _)) in self.buttons(k).iter().enumerate() {
            if r.contains(x, y) {
                hot = Some(10 + i);
            }
        }
        for (i, (r, _, _)) in self.banner_buttons(k).iter().enumerate() {
            if r.contains(x, y) {
                hot = Some(20 + i);
            }
        }
        let b = self.body(k);
        let ch = self.doc.mouse_move(x - b.x, y - b.y);
        let changed = hot != self.hot || ch;
        self.hot = hot;
        changed
    }

    fn mouse_down(&mut self, x: i32, y: i32) -> bool {
        let b = self.body(self.doc_k());
        if b.contains(x, y) {
            self.doc.mouse_down(x - b.x, y - b.y);
        }
        true
    }

    /// Whether a click at the point does something of its own (a tab, a button, the strip's buttons, a
    /// slot or a section title): any other click is for the capture, if one waits.
    fn interactive(&self, x: i32, y: i32) -> bool {
        let k = self.doc_k();
        let b = self.body(k);
        self.tab_rects(k).iter().any(|r| r.contains(x, y))
            || self.buttons(k).iter().any(|(r, _, _)| r.contains(x, y))
            || self.banner_buttons(k).iter().any(|(r, _, _)| r.contains(x, y))
            || (b.contains(x, y) && self.doc.hot_at(x - b.x, y - b.y))
    }

    fn mouse_up(&mut self, x: i32, y: i32) -> bool {
        let k = self.doc_k();
        for (r, text, yes) in self.banner_buttons(k) {
            if r.contains(x, y) {
                if self.prompt.is_some() {
                    self.answer(yes);
                } else {
                    let _ = text;
                    self.cap = None;
                    self.built = false;
                }
                return true;
            }
        }
        // A click on nothing while a slot waits is a mouse button for it, once the player confirms.
        if self.cap.is_some() && !self.interactive(x, y) {
            self.cap_button(1);
            return true;
        }
        for (i, r) in self.tab_rects(k).iter().enumerate() {
            if r.contains(x, y) {
                self.cap = None;
                self.prompt = None;
                self.show_tab(i == 1);
                self.doc.scroll = 0;
                return true;
            }
        }
        for (r, text, _) in self.buttons(k) {
            if r.contains(x, y) {
                match text {
                    "SAVE" => self.save(),
                    "CANCEL" => self.closed = true,
                    _ => self.reset(),
                }
                return true;
            }
        }
        let b = self.body(k);
        let r = self.doc.mouse_up(x - b.x, y - b.y);
        self.pump();
        r
    }

    fn right_click(&mut self, x: i32, y: i32) -> bool {
        let k = self.doc_k();
        if self.cap.is_some() && !self.interactive(x, y) {
            self.cap_button(2);
            return true;
        }
        let b = self.body(k);
        let r = self.doc.right_click(x - b.x, y - b.y);
        self.pump();
        r
    }

    fn wheel(&mut self, d: i32) -> bool {
        if self.cap.is_some() {
            self.cap_button(if d > 0 { 0x0E } else { 0x0F });
            return true;
        }
        self.doc.wheel(d)
    }

    fn key(&mut self, vk: u32) -> bool {
        let mods = self.held_mods();
        self.key_with(vk, &mods)
    }

    /// A key went down (`mods`: the modifiers held with it).
    fn key_with(&mut self, vk: u32, mods: &[u8]) -> bool {
        if self.prompt.is_some() {
            if vk == 0x1B {
                self.answer(false);
            } else if vk == 0x0D {
                self.answer(true);
            }
            return true;
        }
        if self.cap.is_some() {
            self.cap_key_down(vk as u8, mods);
            return true;
        }
        if vk == 0x1B {
            self.closed = true;
        }
        true
    }

    fn key_up(&mut self, vk: u32) -> bool {
        if self.cap.is_some() {
            self.cap_key_up(vk as u8);
        }
        true
    }

    fn leave(&mut self) -> bool {
        self.hot = None;
        self.doc.leave()
    }

    fn hand(&self, x: i32, y: i32) -> bool {
        let k = self.doc_k();
        self.tab_rects(k).iter().any(|r| r.contains(x, y)) || self.buttons(k).iter().any(|(r, _, _)| r.contains(x, y)) || self.banner_buttons(k).iter().any(|(r, _, _)| r.contains(x, y)) || self.hot.is_some()
    }

    /// `launcher-shot` steps and tests: `unfold`, `scroll:<px>`, `pick:<action id>[:<slot>]`,
    /// `mods:<ctrl|shift|alt joined by +>` (the modifiers the next keys are pressed with),
    /// `down:<key>` / `up:<key>`, `button:<Mouse1..Mouse5|WheelUp|WheelDown>`, `confirm`, `cancel`,
    /// `set:<action id>:<slot>:<keys>`.
    pub fn script(&mut self, cmd: &str) {
        let mut parts = cmd.splitn(2, ':');
        let (name, arg) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let key = |n: &str| bindings::vk(n).map(u32::from);
        match name {
            "unfold" => {
                self.folded.clear();
                self.built = false;
            }
            "scroll" => {
                self.doc.scroll = arg.parse().unwrap_or(0);
            }
            "pick" => {
                let mut a = arg.rsplitn(2, ':');
                let last = a.next().unwrap_or("");
                let (id, slot) = match (a.next(), last.parse::<usize>()) {
                    (Some(id), Ok(n)) => (id, n),
                    _ => (arg, 0),
                };
                self.prompt = None;
                self.cap = Some(Cap { id: id.to_owned(), slot, capture: Capture::new(), preview: String::new() });
                self.built = false;
            }
            "mods" => {
                self.script_mods = Some(arg.split('+').filter_map(|m| match m.trim().to_ascii_lowercase().as_str() {
                    "shift" => Some(0x10),
                    "ctrl" => Some(0x11),
                    "alt" => Some(0x12),
                    _ => None,
                }).collect());
            }
            "down" => {
                if let Some(v) = key(arg) {
                    let mods = self.held_mods();
                    self.key_with(v, &mods);
                }
            }
            "up" => {
                if let Some(v) = key(arg) {
                    self.key_up(v);
                }
            }
            "button" => {
                if let Some(v) = key(arg) {
                    self.cap_button(v as u8);
                }
            }
            "confirm" => self.answer(true),
            "cancel" => self.answer(false),
            "set" => {
                let mut a = arg.splitn(3, ':');
                if let (Some(id), Some(slot), Some(keys)) = (a.next(), a.next().and_then(|s| s.parse().ok()), a.next()) {
                    self.edits.set_slot(id, slot, keys);
                    self.built = false;
                }
            }
            _ => {}
        }
    }
}

impl Overlay for ControlsWindow {
    fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        // the launcher dims under the window while it is open
        c.g.fill_rect(RectF::new(0.0, 0.0, w as f32, h as f32), super::gdip::Color::argb(185, 0, 0, 0));
        self.paint_in(c, Rect::new(0, 0, w, h));
    }

    fn event(&mut self, e: &PageEvent) {
        match *e {
            PageEvent::Move(x, y) => {
                self.mouse_move(x, y);
            }
            PageEvent::Leave => {
                self.leave();
            }
            PageEvent::Down(x, y) => {
                self.mouse_down(x, y);
            }
            PageEvent::Up(x, y) => {
                self.mouse_up(x, y);
            }
            PageEvent::RightUp(x, y) => {
                self.right_click(x, y);
            }
            PageEvent::Wheel(.., d) => {
                self.wheel(d);
            }
            PageEvent::Key(vk, ..) => {
                self.key(vk);
            }
            PageEvent::KeyUp(vk) => {
                self.key_up(vk);
            }
            PageEvent::Button(vk) => {
                if self.cap.is_some() {
                    self.cap_button(vk);
                }
            }
            PageEvent::Char(_) => {}
        }
    }

    fn done(&self) -> bool {
        self.closed
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        if self.hand(x, y) { Cursor::Hand } else { Cursor::Arrow }
    }
}

impl ControlsWindow {
    /// The window's scale as of the last paint (the layout of the buttons follows it).
    fn doc_k(&self) -> f32 {
        self.k
    }
}
