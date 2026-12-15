// Ported from Ignition's ChangelogWindow.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The changelog window: the release notes of the last ten releases of Skyfrye/mangrove in one scrolling view
//! (title and date, section heads, points), the build you run marked. Close, and "Open on GitHub".

use windows::Win32::Foundation::HWND;

use super::controls::Canvas;
use super::dialog::{Host, Modal, render, run_modal, scale_for, measure};
use super::gdip::Rect;
use super::kit::*;
use super::lang::t as tr;
use super::theme::th;
use crate::ui_logic::github::{self, Release};

const CLOSE: Wid = 1;
const OPEN: Wid = 10;
const DONE: Wid = 11;
pub const RELEASES_URL: &str = "https://github.com/Skyfrye/mangrove/releases";

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Title(String),
    Date(String),
    Marker(String),
    Section(String),
    Point(String),
    Gap,
}

/// Markdown out of a line: `**bold**`, `` `code` `` marks go, `[text](url)` keeps the text.
pub fn plain(line: &str) -> String {
    let mut out = String::new();
    let cs: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '*' | '`' | '_' if cs.get(i + 1) == Some(&cs[i]) || cs[i] != '_' => {
                i += if cs.get(i + 1) == Some(&cs[i]) { 2 } else { 1 };
            }
            '[' => {
                if let Some(close) = cs[i..].iter().position(|&c| c == ']') {
                    if cs.get(i + close + 1) == Some(&'(') {
                        if let Some(end) = cs[i + close..].iter().position(|&c| c == ')') {
                            out.extend(&cs[i + 1..i + close]);
                            i += close + end + 1;
                            continue;
                        }
                    }
                }
                out.push('[');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.trim().to_owned()
}

/// A release's notes as blocks: the "Install" and "Notes" sections are for the release page, not here.
pub fn blocks_of(releases: &[Release], current: u32) -> Vec<Block> {
    let mut v = Vec::new();
    for r in releases.iter().filter(|r| !r.prerelease).take(10) {
        if !v.is_empty() {
            v.push(Block::Gap);
        }
        v.push(Block::Title(if r.name.trim().is_empty() { r.tag.clone() } else { r.name.clone() }));
        v.push(Block::Date(r.published.split('T').next().unwrap_or("").to_owned()));
        let number: String = r.tag.chars().filter(|c| c.is_ascii_digit()).collect();
        if current > 0 && number == current.to_string() {
            v.push(Block::Marker(tr("The version you have")));
        }
        let mut skip = false;
        for line in r.body.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            if let Some(h) = l.strip_prefix('#') {
                let h = plain(h.trim_start_matches('#').trim());
                skip = h.eq_ignore_ascii_case("install") || h.eq_ignore_ascii_case("notes");
                if !skip {
                    v.push(Block::Section(h));
                }
            } else if skip {
                continue;
            } else if let Some(p) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
                v.push(Block::Point(plain(p)));
            } else {
                v.push(Block::Point(plain(l)));
            }
        }
    }
    v
}

pub struct Changelog {
    scene: Scene,
    blocks: Vec<Block>,
    w: i32,
    h: i32,
    k: f32,
    view: Rect,
    scroll: i32,
    total: i32,
    status: String,
    rx: Option<std::sync::mpsc::Receiver<Result<Vec<Release>, String>>>,
}

impl Changelog {
    pub fn new(k: f32, blocks: Vec<Block>, screen_h: i32) -> Changelog {
        let t = th();
        let s = |v: f32| sc(k, v);
        let w = s(820.0);
        let (left, right) = (header_text_left(k), s(44.0));
        let hh = header_height(k);
        let h = (screen_h - s(80.0)).clamp(s(420.0), s(760.0));
        let bh = s(54.0);
        let view = Rect::new(left, hh + s(12.0), w - left - right, h - hh - s(12.0) - bh - s(48.0));
        let mut scene = Scene::new(k, t.p().surface);
        let by = h - bh - s(30.0);
        let bw = s(190.0);
        scene.pill(DONE, &tr("Close"), true, 11.0, Rect::new(w - right - bw, by, bw, bh));
        scene.pill_jump(DONE, true);
        scene.pill(OPEN, &tr("Open on GitHub"), false, 11.0, Rect::new(w - right - 2 * bw - s(16.0), by, bw, bh));
        scene.put(CLOSE, || Kind::Close, close_rect(w, k));
        let mut c = Changelog { scene, blocks, w, h, k, view, scroll: 0, total: 0, status: String::new(), rx: None };
        c.total = c.layout(None);
        c
    }

    fn fonts() -> [super::gdi::FontSpec; 5] {
        let t = th();
        [t.pick("Display Bold", 14.0), t.pick("Text Regular", 9.0), t.pick("Display Bold", 9.0), t.pick("Text Regular", 10.5), t.pick("Text Medium", 9.5)]
    }

    /// Lays the blocks out; paints them when `c` is given. The total height.
    fn layout(&self, c: Option<&Canvas>) -> i32 {
        let t = th();
        let p = t.p();
        let k = self.k;
        let s = |v: f32| sc(k, v);
        let [title_f, date_f, sec_f, pt_f, mark_f] = Self::fonts();
        let mut y = 0;
        let w = self.view.w;
        for b in &self.blocks {
            let (text, font, color, indent, before, after) = match b {
                Block::Title(x) => (x.as_str(), &title_f, p.heading, 0, 0, 2),
                Block::Date(x) => (x.as_str(), &date_f, p.muted, 0, 0, 8),
                Block::Marker(x) => (x.as_str(), &mark_f, p.accent, 0, 0, 8),
                Block::Section(x) => (x.as_str(), &sec_f, p.label, 0, 8, 4),
                Block::Point(x) => (x.as_str(), &pt_f, p.body, 18, 0, 5),
                Block::Gap => {
                    y += s(26.0);
                    continue;
                }
            };
            y += s(before as f32);
            let tw = w - s(indent as f32);
            let (_, h) = measure(k, font, text, tw, WRAP);
            if let Some(c) = c {
                let ry = self.view.y + y - self.scroll;
                if ry + h > self.view.y && ry < self.view.bottom() {
                    if matches!(b, Block::Point(_)) {
                        c.g.fill_path(&t.rounded(super::gdip::RectF::new((self.view.x + s(4.0)) as f32, (ry + h.min(s(20.0)) / 2 - s(2.0)) as f32, s(4.0) as f32, s(4.0) as f32), 2.0 * k), p.muted);
                    }
                    c.text(text, font, Rect::new(self.view.x + s(indent as f32), ry, tw, h), color, WRAP);
                }
            }
            y += h + s(after as f32);
        }
        y
    }

    fn max_scroll(&self) -> i32 {
        (self.total - self.view.h).max(0)
    }
}

impl Modal for Changelog {
    fn scene(&mut self) -> &mut Scene {
        &mut self.scene
    }
    fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }
    fn paint(&mut self, c: &Canvas) {
        paint_frame(c, self.w, self.h);
        paint_header(c, self.w, &tr("Changelog"), true, self.k);
        let g = c.g;
        let st = g.save();
        g.clip_rect(self.view);
        self.layout(Some(c));
        g.restore(st);
        if self.blocks.is_empty() {
            let msg = if self.status.is_empty() { tr("Loading the release notes...") } else { self.status.clone() };
            c.text(&msg, &th().pick("Text Regular", 10.5), self.view, th().p().muted, WRAP);
        }
        if self.max_scroll() > 0 {
            let k = self.k;
            let track = Rect::new(self.view.right() + sc(k, 12.0), self.view.y, sc(k, 4.0), self.view.h);
            let th_ = (track.h * self.view.h / self.total.max(1)).max(sc(k, 30.0));
            let ty = track.y + (track.h - th_) * self.scroll / self.max_scroll().max(1);
            c.g.smooth(true);
            c.g.fill_path(&th().rounded(Rect::new(track.x, ty, track.w, th_).f(), 2.0 * k), th().p().muted);
        }
    }
    fn event(&mut self, ev: Ev, host: &mut Host) {
        if ev.what != What::Click {
            return;
        }
        match ev.id {
            CLOSE | DONE => host.close(),
            OPEN => crate::play::launcher::sys::open_text(RELEASES_URL),
            _ => {}
        }
    }
    fn tick(&mut self, host: &mut Host) {
        let got = self.rx.as_ref().and_then(|r| r.try_recv().ok());
        if let Some(r) = got {
            self.rx = None;
            match r {
                Ok(list) => {
                    self.blocks = blocks_of(&list, crate::ui_logic::updater::running_build());
                    self.total = self.layout(None);
                    if self.blocks.is_empty() {
                        self.status = tr("No release notes were found.");
                    }
                }
                Err(e) => self.status = e,
            }
            host.repaint();
        }
    }
    fn wheel(&mut self, delta: i32, _x: i32, _y: i32) -> bool {
        let step = sc(self.k, 60.0) * (delta.abs() / 120).max(1);
        self.scroll = (self.scroll + if delta > 0 { -step } else { step }).clamp(0, self.max_scroll());
        true
    }
    fn key(&mut self, vk: u16, _host: &mut Host) -> bool {
        let page = self.view.h - sc(self.k, 40.0);
        let d = match vk {
            0x21 => -page,
            0x22 => page,
            0x26 => -sc(self.k, 40.0),
            0x28 => sc(self.k, 40.0),
            0x24 => -self.total,
            0x23 => self.total,
            _ => return false,
        };
        self.scroll = (self.scroll + d).clamp(0, self.max_scroll());
        true
    }
}

pub fn show(owner: Option<HWND>) {
    let k = scale_for(owner);
    let mut c = Changelog::new(k, Vec::new(), 1000);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(github::releases(false));
    });
    c.rx = Some(rx);
    run_modal(owner, &mut c);
}

pub fn picture(releases: &[Release], current: u32) -> super::gdi::GdiBitmap {
    let mut c = Changelog::new(scale_for(None), blocks_of(releases, current), 1000);
    render(&mut c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_marks_go_and_links_keep_their_text() {
        assert_eq!(plain("**Fixed** the [log](https://x.y/z) tab"), "Fixed the log tab");
        assert_eq!(plain("`options.ini` is read"), "options.ini is read");
    }

    #[test]
    fn install_and_notes_sections_are_skipped() {
        let r = Release { tag: "build22".into(), name: "Build 22".into(), body: "## Fixed\n- one\n## Install\n- unzip\n## More\n- two".into(), published: "2026-12-09T10:00:00Z".into(), prerelease: false, html_url: String::new(), assets: Vec::new() };
        let b = blocks_of(&[r], 22);
        assert!(b.contains(&Block::Point("one".into())) && b.contains(&Block::Point("two".into())));
        assert!(!b.contains(&Block::Point("unzip".into())));
        assert!(b.iter().any(|x| matches!(x, Block::Marker(_))));
    }
}
