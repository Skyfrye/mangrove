// Window design ported from Launcher do Rafa by RParagon (https://github.com/RParagon/Launcher-do-rafa, commit
// 1ec9ac0: the port settings dialog of LauncherDoRafa/MainWindow.axaml, docs/telas/configuracoes.png), MIT
// License (licenses/LAUNCHER-DO-RAFA-MIT.txt). Redrawn with Mangrove's own kit; its options are Mangrove's.
//! The Rafa design's CONFIGURE dialog: three quick presets over the short list of options the Settings page
//! has (`settings_page::SIMPLE`: frame-rate cap, Reflex, upscaler and its mode, frame generation, low
//! settings, motion blur, depth of field, gamma, first-person FOV, console, questionnaire), each a row with
//! its line and a list on the right; MANGROVE DEFAULTS (Settings' reset graphics, two presses), KEYS AND
//! MOUSE (the Controls window) and DONE. Every value goes through `larp_settings`, as on the Settings page:
//! nothing here is an option the page does not offer.

use std::collections::HashMap;

use super::controls::Canvas;
use super::doc::{Doc, Event, Kind, Row, Tone, Widget};
use super::gdip::{Color, Pen, Rect, RectF};
use super::lang;
use super::mods_kit::{self, CENTER, Overlay, WRAP_FREE};
use super::page::{Cursor, PageEvent};
use super::rafa::{self, KICKER, PINK};
use super::theme::{rounded_exact, th};
use crate::ui_logic::{Package, larp_settings};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Close,
    Preset(usize),
    Defaults,
    Keys,
    Done,
}

/// A preset: its name, its line and the values it writes (`None` for a switch: the option's own "on" or
/// "off" value is looked up).
pub struct Preset {
    pub name: &'static str,
    pub about: &'static str,
    pub values: &'static [(&'static str, &'static str)],
}

/// The brief's three, on Mangrove's options: Quality (Series X, DLSS or FSR at quality), Balanced (Series X,
/// balanced, frame generation 2x) and Performance (the "Low settings, more fps" switch, performance, 2x;
/// the console stays as the player set it, Series S only if they chose it).
pub const PRESETS: [Preset; 3] = [
    Preset { name: "Quality", about: "Series X · DLSS/FSR Quality", values: &[("o:console", "x"), ("s:upscaler", "default"), ("s:upscaler_mode", "quality"), ("s:frame_generation", "off"), ("w:LARP_LOW_LOOK", "off")] },
    Preset { name: "Balanced", about: "Series X · Balanced · 2x", values: &[("o:console", "x"), ("s:upscaler", "default"), ("s:upscaler_mode", "balanced"), ("s:frame_generation", "2x"), ("w:LARP_LOW_LOOK", "off")] },
    Preset { name: "Performance", about: "Low settings · Performance · 2x", values: &[("s:upscaler", "default"), ("s:upscaler_mode", "performance"), ("s:frame_generation", "2x"), ("w:LARP_LOW_LOOK", "on")] },
];

/// The stored value a preset means for an option: a switch's "on" and "off" are its own two values.
fn stored(o: &larp_settings::LarpOption, v: &str) -> Option<String> {
    if let Some((val, _)) = o.choices.iter().find(|(val, text)| val.eq_ignore_ascii_case(v) || text.eq_ignore_ascii_case(v)) {
        return Some(val.clone());
    }
    if o.id.starts_with("w:") {
        let on = v == "on";
        // a switch's choices: an "off" value ("0" or empty) and the on value
        let off = |val: &str| val.is_empty() || val == "0" || val.eq_ignore_ascii_case("off");
        return o.choices.iter().find(|(val, _)| off(val) != on).map(|(val, _)| val.clone()).or_else(|| Some(if on { "1".into() } else { "0".into() }));
    }
    None
}

/// Writes a preset; the number of options it changed.
pub fn apply_preset(pkg: &Package, p: &Preset) -> Result<usize, String> {
    let all = larp_settings::options();
    let mut n = 0;
    for (id, v) in p.values {
        let Some(o) = all.iter().find(|o| o.id == *id) else { continue };
        let Some(value) = stored(o, v) else { continue };
        if larp_settings::read(pkg, id).is_none_or(|cur| !cur.eq_ignore_ascii_case(&value)) {
            larp_settings::write(pkg, id, &value)?;
            n += 1;
        }
    }
    Ok(n)
}

/// The preset the files match now, if any.
pub fn current_preset(pkg: &Package) -> Option<usize> {
    let all = larp_settings::options();
    PRESETS.iter().position(|p| {
        p.values.iter().all(|(id, v)| {
            let Some(o) = all.iter().find(|o| o.id == *id) else { return true };
            let Some(value) = stored(o, v) else { return true };
            let cur = larp_settings::read(pkg, id).unwrap_or_default();
            let off = |s: &str| s.is_empty() || s == "0";
            cur.eq_ignore_ascii_case(&value) || (off(&cur) && off(&value))
        })
    })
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
}

impl Configure {
    pub fn new(pkg: Package) -> Configure {
        let mut c = Configure { pkg, doc: Doc::new(), choices: HashMap::new(), r: Rect::default(), view: Rect::default(), hits: Vec::new(), hot: None, press: None, done: false, confirm_reset: false, status: None, k: 1.0 };
        c.rebuild();
        c
    }

    /// The rows again from the files.
    pub fn rebuild(&mut self) {
        let scroll = self.doc.scroll;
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
            Hit::Preset(i) => match apply_preset(&self.pkg, &PRESETS[i]) {
                Ok(0) => self.say(&lang::f("{0} is already set.", &[&lang::t(PRESETS[i].name)]), Tone::Good),
                Ok(n) => {
                    self.say(&lang::f("{0}: {1} options changed. The game uses them the next time it starts.", &[&lang::t(PRESETS[i].name), &n]), Tone::Good);
                    self.rebuild();
                }
                Err(e) => self.say(&e, Tone::Bad),
            },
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
        let intro = lang::t("The same options as the Settings page. Each change is saved at once and counts the next time you press PLAY. In the game, F10 opens every option.");
        let bf = t.pick("Text Regular", 9.75);
        let ih = c.measure(&intro, &bf, iw, WRAP_FREE).1;
        c.text(&intro, &bf, Rect::new(ix, y, iw, ih), Color::rgb(0xDC, 0xD6, 0xE4), WRAP_FREE);
        y += ih + s(16.0);
        rafa::kicker(c, &lang::t("QUICK PRESET").to_uppercase(), ix, y, iw);
        y += s(26.0);
        // the presets (`Qualidade`, `Equilíbrio`, `Desempenho`)
        let chosen = current_preset(&self.pkg);
        let gap = s(10.0);
        let pw = (iw - gap * 2) / 3;
        let ph = s(66.0);
        for (i, p) in PRESETS.iter().enumerate() {
            let pr = Rect::new(ix + i as i32 * (pw + gap), y, pw, ph);
            let hot = self.hot == Some(Hit::Preset(i));
            let path = rounded_exact(pr.f(), 10.0 * k);
            if chosen == Some(i) {
                g.fill_path(&path, Color::argb(0x4D, 0xFF, 0x2A, 0x6D));
                g.draw_path(&path, Pen::new(PINK, 1.5 * k));
            } else {
                g.fill_path(&path, if hot { Color::argb(0x26, 255, 255, 255) } else { Color::argb(0x14, 255, 255, 255) });
                g.draw_path(&path, Pen::new(if hot { PINK } else { Color::argb(0x33, 255, 255, 255) }, 1.0));
            }
            c.text(&lang::t(p.name), &t.pick("Text Bold", 11.0), Rect::new(pr.x, pr.y + s(12.0), pr.w, s(22.0)), Color::WHITE, CENTER);
            let sub = lang::t(p.about);
            c.text(&sub, &t.pick("Text Regular", 7.75), Rect::new(pr.x + s(8.0), pr.y + s(36.0), pr.w - s(16.0), s(16.0)), Color::rgb(0xD0, 0xC8, 0xDC), CENTER);
            self.hits.push((pr, Hit::Preset(i)));
        }
        y += ph + s(8.0);
        let note = lang::t("A preset changes several options at once. Then each can be set one by one below.");
        let nf = t.pick("Text Regular", 8.75);
        c.text(&note, &nf, Rect::new(ix, y, iw, s(18.0)), Color::rgb(0xB0, 0xA8, 0xBE), mods_kit::LINE);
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
        let keys = label("KEYS AND MOUSE");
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
    fn the_presets_write_only_options_the_settings_page_offers() {
        let simple: Vec<&str> = super::super::settings_page::SIMPLE.iter().flat_map(|(_, ids)| ids.iter().copied()).collect();
        for p in &PRESETS {
            for (id, _) in p.values {
                assert!(simple.contains(id), "{} sets {id}, which is not on the Settings page", p.name);
            }
        }
    }

    #[test]
    fn a_preset_is_written_and_then_recognised_and_performance_keeps_the_console() {
        let (pkg, root) = package("rafa-presets");
        assert_eq!(current_preset(&pkg), None);
        let n = apply_preset(&pkg, &PRESETS[2]).unwrap();
        assert!(n >= 3, "{n}");
        assert_eq!(current_preset(&pkg), Some(2));
        let opts = std::fs::read_to_string(pkg.options_ini()).unwrap();
        assert!(opts.contains("LARP_LOW_LOOK=1") && opts.contains("LARP_SECTION_MB=2") && opts.contains("console = s"), "{opts}");
        assert_eq!(larp_settings::read(&pkg, "s:frame_generation").as_deref(), Some("2x"));
        assert_eq!(larp_settings::read(&pkg, "s:upscaler_mode").as_deref(), Some("performance"));
        // Balanced: Series X, the low settings off again, the rest of the files kept
        apply_preset(&pkg, &PRESETS[1]).unwrap();
        assert_eq!(current_preset(&pkg), Some(1));
        assert_eq!(larp_settings::read(&pkg, "o:console").as_deref(), Some("x"));
        let opts = std::fs::read_to_string(pkg.options_ini()).unwrap();
        assert!(!opts.contains("LARP_LOW_LOOK=1") && opts.contains("LARP_SECTION_MB=2") && opts.starts_with("; options"), "{opts}");
        assert!(std::fs::read_to_string(pkg.settings_ini()).unwrap().contains("; mine"));
        assert_eq!(apply_preset(&pkg, &PRESETS[1]).unwrap(), 0, "already set");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_dialog_lists_the_simple_rows_and_a_choice_is_saved() {
        let (pkg, root) = package("rafa-configure");
        let mut d = Configure::new(pkg.clone());
        let simple: Vec<&str> = super::super::settings_page::SIMPLE.iter().flat_map(|(_, ids)| ids.iter().copied()).collect();
        for id in &simple {
            assert!(d.choices.contains_key(&format!("item:{id}")), "{id} has no row");
        }
        assert_eq!(d.choices.len(), simple.len());
        let row = "item:s:frame_rate".to_owned();
        let idx = d.choices[&row].iter().position(|v| v == "60").unwrap();
        d.apply(&Event { id: row, index: idx, text: String::new() }).unwrap();
        assert_eq!(larp_settings::read(&pkg, "s:frame_rate").as_deref(), Some("60"));
        // MANGROVE DEFAULTS asks twice
        d.act(Hit::Defaults);
        assert_eq!(larp_settings::read(&pkg, "s:frame_rate").as_deref(), Some("60"));
        d.act(Hit::Defaults);
        assert_eq!(larp_settings::read(&pkg, "s:frame_rate").as_deref(), Some("default"));
        assert_eq!(larp_settings::read(&pkg, "o:console").as_deref(), Some("s"), "the console stays");
        let _ = std::fs::remove_dir_all(root);
    }
}
