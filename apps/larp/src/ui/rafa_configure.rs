// Window design ported from Launcher do Rafa by RParagon (https://github.com/RParagon/Launcher-do-rafa, commit
// 1ec9ac0: the port settings dialog of LauncherDoRafa/MainWindow.axaml, docs/telas/configuracoes.png), MIT
// License (licenses/LAUNCHER-DO-RAFA-MIT.txt). Redrawn with Mangrove's own kit; its options are Mangrove's.
//! The Rafa design's CONFIGURE dialog: the graphics modes for this PC (`ui_logic::modes`: LOW,
//! BALANCED, HIGH) over the short list of options the Settings page
//! has (`settings_page::SIMPLE`: frame-rate cap, Reflex, upscaler and its mode, frame generation, low
//! settings, motion blur, depth of field, gamma, first-person FOV, console, questionnaire), each a row with
//! its line and a list on the right; MANGROVE DEFAULTS (Settings' reset graphics, two presses), KEYS AND
//! MOUSE (the Controls window) and DONE. Every value goes through `larp_settings`, as on the Settings page:
//! nothing here is an option the page does not offer.

use std::collections::HashMap;

use super::controls::Canvas;
use super::doc::{Doc, Event, Kind, Row, Tone, Widget};
use super::gdi::Tf;
use super::gdip::{Color, Pen, Rect, RectF};
use super::lang;
use super::mods_kit::{self, CENTER, Overlay, WRAP_FREE};
use super::page::{Cursor, PageEvent};
use super::rafa::{self, KICKER, PINK};
use super::theme::{rounded_exact, th};
use crate::ui_logic::modes::{self, Mode, Plan};
use crate::ui_logic::{Package, larp_settings};

/// Centred lines that wrap, cut with an ellipsis at the box's foot.
const WRAP_CENTER: Tf = Tf(Tf::H_CENTER.0 | Tf::WORD_BREAK.0 | Tf::NO_PADDING.0 | Tf::END_ELLIPSIS.0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Close,
    Mode(usize),
    Defaults,
    Keys,
    Done,
}

pub struct Configure {
    pkg: Package,
    doc: Doc,
    choices: HashMap<String, Vec<String>>,
    /// The dialog and the rows' view, in window pixels (from the last paint).
    r: Rect,
    view: Rect,
    hits: Vec<(Rect, Hit)>,
    hot: Option<Hit>,
    press: Option<Hit>,
    done: bool,
    confirm_reset: bool,
    status: Option<(String, Tone)>,
    k: f32,
    /// The PC the modes are worked out for, their plans, and the mode the files hold (`None`: Custom).
    scan: crate::pcscan::Scan,
    plans: Vec<Plan>,
    mode_now: Option<Mode>,
}

impl Configure {
    pub fn new(pkg: Package) -> Configure {
        Configure::for_pc(pkg, crate::pcscan::scan())
    }

    /// The dialog for the PC of `scan` (the tests' sample PCs).
    pub fn for_pc(pkg: Package, scan: crate::pcscan::Scan) -> Configure {
        let plans = modes::plans(&scan);
        let mut c = Configure { scan, plans, mode_now: None, pkg, doc: Doc::new(), choices: HashMap::new(), r: Rect::default(), view: Rect::default(), hits: Vec::new(), hot: None, press: None, done: false, confirm_reset: false, status: None, k: 1.0 };
        c.rebuild();
        c
    }

    /// The rows again from the files.
    pub fn rebuild(&mut self) {
        let scroll = self.doc.scroll;
        self.mode_now = modes::current(&self.pkg, &self.scan);
        self.doc.clear();
        self.choices.clear();
        let all = larp_settings::options();
        let named: HashMap<&str, &str> = larp_settings::NAMED.iter().map(|n| (n.id, n.description)).collect();
        for (_, ids) in super::settings_page::SIMPLE {
            for id in *ids {
                let Some(o) = all.iter().find(|o| o.id == *id) else { continue };
                let cur = larp_settings::read(&self.pkg, &o.id).unwrap_or_default();
                let mut values: Vec<String> = o.choices.iter().map(|(v, _)| v.clone()).collect();
                let mut texts: Vec<String> = o.choices.iter().map(|(v, t)| shown(o, v, t)).collect();
                let idx = match values.iter().position(|v| v.eq_ignore_ascii_case(&cur)) {
                    Some(i) => i,
                    None => {
                        values.push(cur.clone());
                        texts.push(cur.clone());
                        values.len() - 1
                    }
                };
                let row = format!("item:{}", o.id);
                self.doc.add(Row::new(&row, Kind::Option { label: lang::t(&o.label), w: Widget::Picker(texts) }).index(idx));
                let about = named.get(o.id.as_str()).map_or_else(|| o.about.clone(), |d| (*d).to_owned());
                if !about.is_empty() {
                    self.doc.add(Row::new("", Kind::Note { text: lang::t(&about), tone: Tone::Normal, small: true }));
                }
                self.choices.insert(row, values);
            }
        }
        self.doc.relayout();
        self.doc.scroll = scroll;
    }

    pub fn apply(&mut self, ev: &Event) -> Result<(), String> {
        self.confirm_reset = false;
        let Some(rest) = ev.id.strip_prefix("item:") else { return Ok(()) };
        let Some(v) = self.choices.get(&ev.id).and_then(|v| v.get(ev.index)).cloned() else { return Ok(()) };
        larp_settings::write(&self.pkg, rest, &v)?;
        self.say(&lang::t("Saved. The game uses it the next time it starts."), Tone::Good);
        self.rebuild();
        Ok(())
    }

    fn say(&mut self, text: &str, tone: Tone) {
        self.status = Some((text.to_owned(), tone));
    }

    fn act(&mut self, h: Hit) {
        if h != Hit::Defaults {
            self.confirm_reset = false;
        }
        match h {
            Hit::Close | Hit::Done => self.done = true,
            Hit::Mode(i) => {
                let m = modes::ALL[i];
                match modes::apply(&self.pkg, m, &self.scan) {
                    Ok(0) => self.say(&lang::f("{0} is already set for this PC.", &[&lang::t(m.name())]), Tone::Good),
                    Ok(n) => {
                        mods_kit::signal(if larp_settings::read(&self.pkg, "o:console").as_deref() == Some("s") { "console-s" } else { "console-x" });
                        self.say(&lang::f("{0}: {1} options changed for this PC. The game uses them the next time it starts.", &[&lang::t(m.name()), &n]), Tone::Good);
                    }
                    Err(e) => self.say(&e, Tone::Bad),
                }
                self.rebuild();
            }
            Hit::Defaults if !self.confirm_reset => {
                self.confirm_reset = true;
                self.say(&lang::t("Press MANGROVE DEFAULTS again: every graphics option goes back to its default. The console, folders, controls and mods stay."), Tone::Normal);
            }
            Hit::Defaults => {
                self.confirm_reset = false;
                match larp_settings::reset_graphics(&self.pkg) {
                    Ok(0) => self.say(&lang::t("Every Graphics and Quality option was already at its default."), Tone::Good),
                    Ok(n) => self.say(&lang::f("{0} options set back to default. The game uses them the next time it starts.", &[&n]), Tone::Good),
                    Err(e) => self.say(&e, Tone::Bad),
                }
                self.rebuild();
            }
            Hit::Keys => mods_kit::open(Box::new(super::controls_window::ControlsWindow::with_package(self.pkg.clone()))),
        }
    }

    fn hit_at(&self, x: i32, y: i32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    fn pump(&mut self) {
        for ev in self.doc.take_events() {
            if let Err(e) = self.apply(&ev) {
                self.say(&e, Tone::Bad);
                self.rebuild();
            }
        }
    }

    fn wide(&self) -> Rect {
        Rect::new(self.view.x, self.view.y, self.view.w + (24.0 * self.k) as i32, self.view.h)
    }
}

/// A choice as the list shows it: "60 fps", "Default", the makers' names in capitals.
fn shown(o: &larp_settings::LarpOption, v: &str, t: &str) -> String {
    if v == "default" {
        return lang::t("Default");
    }
    if o.id == "s:frame_rate" && t.chars().all(|c| c.is_ascii_digit()) {
        return format!("{t} fps");
    }
    let words: Vec<String> = t
        .split(' ')
        .map(|w| match w.to_ascii_lowercase().as_str() {
            "dlss" | "fsr" | "rr" | "fg" => w.to_ascii_uppercase(),
            _ => w.to_owned(),
        })
        .collect();
    let s = words.join(" ");
    let mut c = s.chars();
    lang::t(&c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str()))
}

impl Overlay for Configure {
    fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        let t = th();
        let g = c.g;
        let k = c.k;
        self.k = k;
        let s = |v: f32| (v * k).round() as i32;
        self.hits.clear();
        // the window under it, dimmed (`#A605010C`)
        g.fill_rect(RectF::new(0.0, 0.0, w as f32, h as f32), Color::argb(0xA6, 5, 1, 12));
        let dw = s(640.0).min(w - s(40.0));
        let dh = s(720.0).min(h - s(40.0));
        let r = Rect::new((w - dw) / 2, (h - dh) / 2, dw, dh);
        self.r = r;
        mods_kit::shadow(c, r);
        let path = rounded_exact(r.f(), 22.0 * k);
        g.smooth(true);
        g.fill_path(&path, Color::rgb(0x12, 0x0D, 0x19));
        g.draw_path(&path, Pen::new(Color::argb(0x90, 0xFF, 0x2A, 0x6D), 1.2 * k));
        let pad = s(30.0);
        let (ix, iw) = (r.x + pad, r.w - pad * 2);
        let mut y = r.y + s(30.0);
        // the title and the cross
        let title = lang::t("MANGROVE SETTINGS").to_uppercase();
        let tf = t.pick("Text Black", 13.0);
        let tw = c.spaced_width(&title, &tf, 2.6 * k).min(iw - s(40.0));
        c.draw_spaced(&title, &tf, Rect::new(ix, y, tw, s(26.0)), KICKER, 2.6 * k);
        let cr = Rect::new(r.right() - s(50.0), r.y + s(24.0), s(32.0), s(32.0));
        if self.hot == Some(Hit::Close) {
            g.fill_path(&rounded_exact(cr.f(), s(8.0) as f32), Color::argb(0x22, 255, 255, 255));
        }
        let (cx, cy, a) = ((cr.x + cr.w / 2) as f32, (cr.y + cr.h / 2) as f32, s(6.0) as f32);
        let pen = Pen::new(Color::WHITE, 1.5 * k);
        g.draw_line(pen, cx - a, cy - a, cx + a, cy + a);
        g.draw_line(pen, cx - a, cy + a, cx + a, cy - a);
        self.hits.push((cr, Hit::Close));
        y += s(38.0);
        let intro = lang::t("Pick a mode worked out for this PC, or set each option below. Changes are saved at once and count the next time you press PLAY; in the game, F10 opens every option.");
        let bf = t.pick("Text Regular", 9.75);
        let ih = c.measure(&intro, &bf, iw, WRAP_FREE).1;
        c.text(&intro, &bf, Rect::new(ix, y, iw, ih), Color::rgb(0xDC, 0xD6, 0xE4), WRAP_FREE);
        y += ih + s(16.0);
        rafa::kicker(c, &lang::t("GRAPHICS MODE FOR THIS PC").to_uppercase(), ix, y, iw);
        y += s(26.0);
        // the modes, each worked out for this PC (`ui_logic::modes`)
        let gap = s(10.0);
        let pw = (iw - gap * 3) / 4;
        let ph = s(76.0);
        let mut warn: Option<String> = None;
        for (i, m) in modes::ALL.iter().enumerate() {
            let pr = Rect::new(ix + i as i32 * (pw + gap), y, pw, ph);
            let hot = self.hot == Some(Hit::Mode(i));
            let path = rounded_exact(pr.f(), 10.0 * k);
            if self.mode_now == Some(*m) {
                g.fill_path(&path, Color::argb(0x4D, 0xFF, 0x2A, 0x6D));
                g.draw_path(&path, Pen::new(PINK, 1.5 * k));
            } else {
                g.fill_path(&path, if hot { Color::argb(0x26, 255, 255, 255) } else { Color::argb(0x14, 255, 255, 255) });
                g.draw_path(&path, Pen::new(if hot { PINK } else { Color::argb(0x33, 255, 255, 255) }, 1.0));
            }
            c.text(&lang::t(m.name()), &t.pick("Text Bold", 11.0), Rect::new(pr.x, pr.y + s(10.0), pr.w, s(22.0)), Color::WHITE, CENTER);
            if let Some(p) = self.plans.get(i) {
                let sub = p.summary();
                let sf = t.pick("Text Regular", 7.75);
                c.text(&sub, &sf, Rect::new(pr.x + s(8.0), pr.y + s(34.0), pr.w - s(16.0), ph - s(40.0)), Color::rgb(0xD0, 0xC8, 0xDC), WRAP_CENTER);
                if hot {
                    warn = p.warn.clone();
                }
            }
            self.hits.push((pr, Hit::Mode(i)));
        }
        y += ph + s(8.0);
        let nf = t.pick("Text Regular", 8.75);
        match warn {
            Some(w) => c.text(&lang::t(&w), &nf, Rect::new(ix, y, iw, s(18.0)), rafa::WARN, mods_kit::LINE),
            None => {
                let note = match self.mode_now {
                    Some(m) => lang::f("{0}: {1}. Each option can still be set one by one below.", &[&lang::t(m.name()), &lang::t(m.aim())]),
                    None => lang::t("Custom: your own settings. A mode sets several options at once; then each can be set below."),
                };
                c.text(&note, &nf, Rect::new(ix, y, iw, s(18.0)), Color::rgb(0xB0, 0xA8, 0xBE), mods_kit::LINE);
            }
        }
        y += s(28.0);
        // the buttons at the foot
        let bh = s(36.0);
        let by = r.bottom() - s(24.0) - bh;
        let bf2 = t.pick("Text Black", 9.0);
        let label = |s_: &str| lang::t(s_).to_uppercase();
        let defaults = if self.confirm_reset { label("PRESS AGAIN TO RESET") } else { label("MANGROVE DEFAULTS") };
        let dwid = c.measure(&defaults, &bf2, 0, mods_kit::LINE).0 + s(36.0);
        let dr = Rect::new(ix, by, dwid, bh);
        rafa::ghost_button(c, dr, &defaults, self.hot == Some(Hit::Defaults));
        self.hits.push((dr, Hit::Defaults));
        let done = label("DONE");
        let done_w = c.measure(&done, &bf2, 0, mods_kit::LINE).0 + s(36.0);
        let done_r = Rect::new(r.right() - pad - done_w, by, done_w, bh);
        {
            let hot = self.hot == Some(Hit::Done);
            let path = rounded_exact(done_r.f(), 8.0 * k);
            g.fill_path(&path, if hot { Color::argb(0x80, 0xFF, 0x2A, 0x6D) } else { Color::argb(0x4D, 0xFF, 0x2A, 0x6D) });
            g.draw_path(&path, Pen::new(PINK, 1.2 * k));
            c.text(&done, &bf2, done_r, Color::WHITE, CENTER);
        }
        self.hits.push((done_r, Hit::Done));
        let keys = label("EDIT CONTROLS");
        let kw = c.measure(&keys, &bf2, 0, mods_kit::LINE).0 + s(36.0);
        let kr = Rect::new(done_r.x - s(10.0) - kw, by, kw, bh);
        rafa::ghost_button(c, kr, &keys, self.hot == Some(Hit::Keys));
        self.hits.push((kr, Hit::Keys));
        // what the last change did, over the buttons
        let foot_top = by - s(10.0);
        if let Some((text, tone)) = &self.status {
            let ink = match tone {
                Tone::Good => rafa::GOOD,
                Tone::Bad => rafa::BAD,
                _ => Color::rgb(0xE6, 0xE0, 0xEE),
            };
            let sf = t.pick("Text Regular", 8.75);
            let sh = c.measure(text, &sf, iw, WRAP_FREE).1.min(s(36.0));
            c.text(text, &sf, Rect::new(ix, foot_top - sh, iw, sh), ink, mods_kit::WRAP);
        }
        // the rows, scrolling between the presets and the foot
        let status_h = if self.status.is_some() { s(40.0) } else { 0 };
        let view_local = Rect::new(pad, y - r.y, iw, (foot_top - status_h - y).max(s(60.0)));
        self.view = Rect::new(r.x + view_local.x, r.y + view_local.y, view_local.w, view_local.h);
        mods_kit::at(c, r.x, r.y, |c| {
            let cut = c.clip(Rect::new(view_local.x, view_local.y, view_local.w + s(24.0), view_local.h));
            self.doc.paint(c, view_local);
            c.unclip(cut);
        });
    }

    fn event(&mut self, e: &PageEvent) {
        let wide = self.wide();
        let (vx, vy) = (self.view.x, self.view.y);
        let local = move |x: i32, y: i32| (x - vx, y - vy);
        match *e {
            PageEvent::Move(x, y) => {
                self.hot = self.hit_at(x, y);
                if wide.contains(x, y) {
                    let (lx, ly) = local(x, y);
                    self.doc.mouse_move(lx, ly);
                } else {
                    self.doc.leave();
                }
            }
            PageEvent::Leave => {
                self.hot = None;
                self.doc.leave();
            }
            PageEvent::Down(x, y) => {
                self.press = self.hit_at(x, y);
                if self.press.is_none() && wide.contains(x, y) {
                    let (lx, ly) = local(x, y);
                    self.doc.mouse_down(lx, ly);
                }
            }
            PageEvent::Up(x, y) => {
                let pressed = self.press.take();
                match (pressed, self.hit_at(x, y)) {
                    (Some(p), Some(h)) if p == h => self.act(h),
                    (Some(_), _) => {}
                    _ => {
                        if wide.contains(x, y) {
                            let (lx, ly) = local(x, y);
                            self.doc.mouse_up(lx, ly);
                        } else {
                            self.doc.mouse_up(-1, -1);
                        }
                    }
                }
            }
            PageEvent::Wheel(x, y, d) => {
                if wide.contains(x, y) {
                    self.doc.wheel(d);
                }
            }
            PageEvent::Key(vk, ..) => {
                if !self.doc.key(vk) && vk == 0x1B {
                    self.done = true;
                }
            }
            _ => {}
        }
        self.pump();
    }

    fn done(&self) -> bool {
        self.done
    }

    fn cursor(&self, x: i32, y: i32) -> Cursor {
        if self.hit_at(x, y).is_some() {
            return Cursor::Hand;
        }
        if self.wide().contains(x, y) && self.doc.hot_at(x - self.view.x, y - self.view.y) {
            return Cursor::Hand;
        }
        Cursor::Arrow
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    fn package(name: &str) -> (Package, std::path::PathBuf) {
        let root = temp(name);
        let data = root.join("data");
        let pkg = Package::with(&root, None, &data);
        std::fs::create_dir_all(pkg.title_data()).unwrap();
        std::fs::write(pkg.settings_ini(), "; mine\r\n[picture]\r\nframe_rate = default\r\n").unwrap();
        std::fs::write(pkg.options_ini(), "; options\r\nconsole = s\r\nswitches = LARP_SECTION_MB=2\r\n").unwrap();
        (pkg, root)
    }

    #[test]
    fn a_mode_is_pressed_written_and_shown_as_chosen() {
        let (pkg, root) = package("rafa-modes");
        let mut d = Configure::for_pc(pkg.clone(), crate::ui_logic::best::sample_scan(16_384));
        assert_eq!(d.mode_now, None);
        d.act(Hit::Mode(0));
        assert_eq!(d.mode_now, Some(Mode::Low));
        let opts = std::fs::read_to_string(pkg.options_ini()).unwrap();
        assert!(opts.contains("LARP_LOW_LOOK=1") && opts.contains("LARP_SECTION_MB=2") && opts.starts_with("; options"), "{opts}");
        d.act(Hit::Mode(2));
        assert_eq!(d.mode_now, Some(Mode::High));
        assert_eq!(larp_settings::read(&pkg, "o:console").as_deref(), Some("x"));
        assert!(!std::fs::read_to_string(pkg.options_ini()).unwrap().contains("LARP_LOW_LOOK=1"));
        assert!(std::fs::read_to_string(pkg.settings_ini()).unwrap().contains("; mine"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_dialog_lists_the_simple_rows_and_a_choice_is_saved() {
        let (pkg, root) = package("rafa-configure");
        let mut d = Configure::for_pc(pkg.clone(), crate::ui_logic::best::sample_scan(16_384));
        let simple: Vec<&str> = super::super::settings_page::SIMPLE.iter().flat_map(|(_, ids)| ids.iter().copied()).collect();
        for id in &simple {
            assert!(d.choices.contains_key(&format!("item:{id}")), "{id} has no row");
        }
        assert_eq!(d.choices.len(), simple.len());
        let row = "item:s:upscaler_mode".to_owned();
        let idx = d.choices[&row].iter().position(|v| v == "quality").unwrap();
        d.apply(&Event { id: row, index: idx, text: String::new() }).unwrap();
        assert_eq!(larp_settings::read(&pkg, "s:upscaler_mode").as_deref(), Some("quality"));
        let row = "item:o:frame_rate".to_owned();
        let idx = d.choices[&row].iter().position(|v| v == "90").unwrap();
        d.apply(&Event { id: row, index: idx, text: String::new() }).unwrap();
        assert_eq!(larp_settings::read(&pkg, "o:frame_rate").as_deref(), Some("90"), "the cap the game is started with");
        // MANGROVE DEFAULTS asks twice
        d.act(Hit::Defaults);
        assert_eq!(larp_settings::read(&pkg, "s:upscaler_mode").as_deref(), Some("quality"));
        d.act(Hit::Defaults);
        assert_eq!(larp_settings::read(&pkg, "s:upscaler_mode").as_deref(), Some("default"));
        assert_eq!(larp_settings::read(&pkg, "o:console").as_deref(), Some("s"), "the console stays");
        let _ = std::fs::remove_dir_all(root);
    }
}
