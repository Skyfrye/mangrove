// Ported from Ignition's ForkChooser.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! Mangrove's build chooser (Ignition's fork chooser): the builds on this PC (the library, the folders added,
//! the game folder's) and the releases of Skyfrye/mangrove, each with what the play history says about it
//! (sessions, hours, median fps, long frames, crashes, the players' rating and problems). Use a build, download
//! a release into the library, add a zip or a folder, move a build into the library, compare two builds.
//! The logic is `ui_logic::{fork_launch, setup, github, build_metrics}`. Based on Ignition by zro (MIT).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use windows::Win32::Foundation::HWND;

use super::controls::Canvas;
use super::dialog::{Dialog, Host, Modal, Pointer, choose_from, pick_folder, pick_zip, render, run_modal, scale_for};
use super::gdi::Tf;
use super::gdip::Rect;
use super::kit::*;
use super::lang::{f as lf, t as tr};
use super::theme::th;
use crate::builds::Build;
use crate::history::{Agg, BuildStats};
use crate::ui_logic::{Package, build_metrics, fork_launch, github, setup};

const CLOSE: Wid = 1;
const USE: Wid = 10;
const DOWNLOAD: Wid = 11;
const MOVE: Wid = 12;
const COMPARE: Wid = 13;
const ADD: Wid = 14;
const DONE: Wid = 15;

#[derive(Clone)]
pub enum Entry {
    Local(Build),
    Release(github::Release),
}

enum Msg {
    Releases(Result<Vec<github::Release>, String>),
    Progress(String),
    Done(Result<String, String>),
}

pub struct Chooser {
    scene: Scene,
    pkg: Package,
    pub entries: Vec<Entry>,
    stats: Vec<BuildStats>,
    releases: Vec<github::Release>,
    selected: usize,
    top: usize,
    status: String,
    busy: bool,
    rx: Option<Receiver<Msg>>,
    w: i32,
    h: i32,
    k: f32,
    list: Rect,
    row_h: i32,
    rows: usize,
    own_exe: PathBuf,
    owner: HWND,
}

fn release_number(r: &github::Release) -> String {
    r.tag.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// A name and a second name after it, unless the second says nothing new ("Mangrove build35" and "build35").
fn both_names(name: &str, other: &str) -> String {
    let flat = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let (n, o) = (flat(name), flat(other));
    if o.is_empty() || n.contains(&o) { name.to_owned() } else { format!("{name}   {other}") }
}

fn describe(a: &Agg) -> String {
    if a.sessions == 0 {
        return tr("No runs recorded yet.");
    }
    // short and plain: how much it was played, how fast, how often it crashed, what players think
    let hours = format!("{:.1}", a.hours);
    let mut parts = vec![if a.sessions == 1 { lf("{0} session, {1} h", &[&a.sessions, &hours]) } else { lf("{0} sessions, {1} h", &[&a.sessions, &hours]) }];
    if let Some(fps) = a.median_fps {
        parts.push(lf("about {0} fps", &[&format!("{fps:.0}")]));
    }
    if a.crashes == 1 {
        parts.push(tr("1 crash"));
    } else if a.crashes > 1 {
        parts.push(lf("{0} crashes", &[&a.crashes]));
    }
    if let Some(r) = a.rating {
        parts.push(lf("rated {0} of 5", &[&format!("{r:.1}")]));
    }
    if a.small() {
        parts.push(tr("few runs so far"));
    }
    parts.join(", ")
}

impl Chooser {
    pub fn new(k: f32, pkg: Package, owner: HWND, own_exe: PathBuf, builds: Vec<Build>, stats: Vec<BuildStats>) -> Chooser {
        let t = th();
        let s = |v: f32| sc(k, v);
        let w = s(900.0);
        let (left, right) = (header_text_left(k), s(44.0));
        let rows = 6;
        let row_h = s(66.0);
        let top = header_height(k) + s(16.0);
        let list = Rect::new(left, top, w - left - right, rows as i32 * row_h);
        let y = list.bottom() + s(40.0);
        let mut scene = Scene::new(k, t.p().surface);
        let bh = s(54.0);
        let specs = [(USE, "Use this build", true), (DOWNLOAD, "Download", false), (MOVE, "Move to library", false), (COMPARE, "Compare", false), (ADD, "Add a zip or folder", false), (DONE, "Close", false)];
        // two rows of buttons
        let gap = s(12.0);
        let mut x = left;
        let mut yy = y;
        for (id, text, primary) in specs {
            let tw = super::dialog::measure(k, &t.pick("Display Bold", 10.0), &t.case(&tr(text)), 0, ONE).0 + s(52.0);
            if x + tw > w - right {
                x = left;
                yy += bh + gap;
            }
            scene.pill(id, &tr(text), primary, 10.0, Rect::new(x, yy, tw, bh));
            scene.pill_jump(id, primary);
            x += tw + gap;
        }
        scene.put(CLOSE, || Kind::Close, close_rect(w, k));
        let h = yy + bh + s(36.0);
        let mut c = Chooser { scene, pkg, entries: Vec::new(), stats, releases: Vec::new(), selected: 0, top: 0, status: String::new(), busy: false, rx: None, w, h, k, list, row_h, rows, own_exe, owner };
        c.set_builds(builds);
        c.refresh_buttons();
        c
    }

    fn set_builds(&mut self, builds: Vec<Build>) {
        let mut v: Vec<Entry> = builds.into_iter().map(Entry::Local).collect();
        for r in &self.releases {
            let n = release_number(r);
            let have = v.iter().any(|e| matches!(e, Entry::Local(b) if !n.is_empty() && b.build == n));
            if !have && !r.prerelease {
                v.push(Entry::Release(r.clone()));
            }
        }
        self.entries = v;
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
    }

    fn reload(&mut self) {
        let builds = fork_launch::list(&self.pkg, &self.own_exe);
        self.stats = build_metrics::stats(&build_metrics::records());
        self.set_builds(builds);
        self.refresh_buttons();
    }

    fn selected_build(&self) -> Option<&Build> {
        match self.entries.get(self.selected) {
            Some(Entry::Local(b)) => Some(b),
            _ => None,
        }
    }

    fn in_library(&self, b: &Build) -> bool {
        let lib = crate::builds::library(&self.pkg.options_ini());
        b.dir.starts_with(&lib)
    }

    fn refresh_buttons(&mut self) {
        let local = self.selected_build().cloned();
        let remote = matches!(self.entries.get(self.selected), Some(Entry::Release(_)));
        let can_use = local.as_ref().is_some_and(|b| !b.chosen) && !self.busy;
        let can_move = local.as_ref().is_some_and(|b| !self.in_library(b) && !fork_launch::running(b)) && !self.busy;
        self.scene.set_enabled(USE, can_use);
        self.scene.set_enabled(DOWNLOAD, remote && !self.busy);
        self.scene.set_enabled(MOVE, can_move);
        self.scene.set_enabled(COMPARE, local.is_some() && self.stats.len() > 1);
        self.scene.set_enabled(ADD, !self.busy);
    }

    pub fn fetch(&mut self) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Releases(github::releases(false)));
        });
        self.rx = Some(rx);
    }

    fn stats_of(&self, b: &Build) -> Option<&BuildStats> {
        build_metrics::of(&self.stats, &b.label())
    }

    fn compare(&mut self, me: HWND) {
        let Some(b) = self.selected_build().cloned() else { return };
        let labels: Vec<String> = build_metrics::labels(&self.stats).into_iter().filter(|l| *l != b.label()).collect();
        if labels.is_empty() {
            return;
        }
        let at = self.scene.ws.iter().find(|w| w.id == COMPARE).map(|w| w.r).unwrap_or(self.list);
        let Some(i) = choose_from(me, at, &labels, -1, self.k) else { return };
        let mine = b.label();
        match build_metrics::compare(&self.stats, &mine, &labels[i]) {
            Some(c) => {
                let mut text = format!("{}\n\n", lf("Settings compared: {0}", &[&c.settings]));
                for r in &c.rows {
                    let mark = match r.b_better {
                        Some(true) => "  (better)",
                        Some(false) => "  (worse)",
                        None => "",
                    };
                    text += &format!("{}:  {}  ->  {}   {}{mark}\n", r.metric, r.a, r.b, r.delta);
                }
                for n in &c.notes {
                    text += &format!("\n{n}");
                }
                Dialog::show(Some(me), &format!("{} - {}", c.a, c.b), &text, &[&tr("OK")], None, 0, 0);
            }
            None => Dialog::info(Some(me), &tr("Compare"), &tr("One of the two builds has no recorded runs yet.")),
        }
    }

    fn add(&mut self, me: HWND) {
        let text = tr("Mangrove reads a build from a folder that holds mangrove.exe, or from a zip with that folder in it (a release's mangrove-buildNN.zip). A zip is unpacked into the library. A folder stays where it is and is added to the list; use \"Move to library\" to copy it into the library.");
        let r = Dialog::show(Some(me), &tr("Add a build"), &text, &[&tr("Cancel"), &tr("Choose folder..."), &tr("Choose zip...")], Some(2), 0, 0);
        let res = match r {
            1 => pick_folder(&tr("A folder with a Mangrove build")).map(|d| fork_launch::add_folder(&self.pkg, &d).map(|()| tr("The folder is added."))),
            2 => pick_zip(&tr("A Mangrove build (zip)")).map(|z| setup::install_zip(&self.pkg, &z).map(|p| lf("Unpacked into {0}", &[&p.display().to_string()]))),
            _ => None,
        };
        match res {
            Some(Ok(s)) => {
                self.status = s;
                self.reload();
            }
            Some(Err(e)) => self.status = e,
            None => {}
        }
    }

    fn move_to_library(&mut self, me: HWND) {
        let Some(b) = self.selected_build().cloned() else { return };
        let body = lf("Mangrove copies {0} into the library. The original folder stays where it is.", &[&b.dir.display().to_string()]);
        if Dialog::show(Some(me), &tr("Move to the library?"), &body, &[&tr("Cancel"), &tr("Copy")], None, 0, 0) != 1 {
            return;
        }
        match fork_launch::add_to_library(&self.pkg, &b.dir) {
            Ok(p) => {
                self.status = lf("Copied to {0}", &[&p.display().to_string()]);
                self.reload();
            }
            Err(e) => self.status = e,
        }
    }

    fn download(&mut self) {
        let Some(Entry::Release(r)) = self.entries.get(self.selected).cloned() else { return };
        self.busy = true;
        self.status = tr("Downloading...");
        self.refresh_buttons();
        let pkg = Package::new(&super::package::root());
        let pkg = Package::with(&pkg.root, pkg.game_dir.as_deref(), &pkg.data);
        let (tx, rx) = channel();
        self.rx = Some(rx);
        // PLAY waits for it (`ui_logic::busy`)
        let running = crate::ui_logic::Running::start();
        std::thread::spawn(move || {
            let _running = running;
            let cancel = AtomicBool::new(false);
            let t2 = tx.clone();
            let res = setup::install_release(
                &pkg,
                &r,
                &mut |d, t| {
                    let p = if t > 0 { d * 100 / t } else { 0 };
                    let _ = t2.send(Msg::Progress(lf("Downloading {0}... {1}%", &[&r.name, &p])));
                },
                &cancel,
            );
            let _ = tx.send(Msg::Done(res.map(|p| lf("Downloaded to {0}", &[&p.display().to_string()]))));
        });
    }
}

impl Modal for Chooser {
    fn scene(&mut self) -> &mut Scene {
        &mut self.scene
    }
    fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }
    fn paint(&mut self, c: &Canvas) {
        let t = th();
        let p = t.p();
        let k = self.k;
        paint_frame(c, self.w, self.h);
        paint_header(c, self.w, &tr("Builds"), true, k);
        let g = c.g;
        g.smooth(true);
        let name_f = t.pick("Text Medium", 10.5);
        let sub_f = t.pick("Text Regular", 8.75);
        let pad = sc(k, 14.0);
        for i in 0..self.rows {
            let Some(e) = self.entries.get(self.top + i) else { break };
            let r = Rect::new(self.list.x, self.list.y + i as i32 * self.row_h, self.list.w, self.row_h - sc(k, 6.0));
            let sel = self.top + i == self.selected;
            g.fill_path(&t.rounded(r.f(), 6.0 * k), if sel { p.control_hover } else { p.control });
            if sel {
                g.draw_path(&t.rounded(r.f(), 6.0 * k), super::gdip::Pen::new(p.control_line_focus, 1.2 * k));
            }
            let (title, sub, tag) = match e {
                Entry::Local(b) => {
                    let sub = self.stats_of(b).map(|s| describe(&s.all)).unwrap_or_else(|| tr("No runs recorded yet."));
                    let mut tag = Vec::new();
                    if b.running {
                        tag.push(tr("running"));
                    }
                    if b.chosen {
                        tag.push(tr("chosen"));
                    }
                    if self.in_library(b) {
                        tag.push(tr("library"));
                    }
                    (both_names(&b.label(), &b.folder()), sub, tag.join(", "))
                }
                Entry::Release(rl) => (both_names(&rl.name, &rl.tag), format!("{}  {}", tr("On GitHub, not downloaded."), rl.published.split('T').next().unwrap_or("")), tr("download")),
            };
            c.text(&title, &name_f, Rect::new(r.x + pad, r.y + sc(k, 8.0), r.w - 2 * pad - sc(k, 150.0), sc(k, 22.0)), p.heading, ONE);
            c.text(&sub, &sub_f, Rect::new(r.x + pad, r.y + sc(k, 32.0), r.w - 2 * pad, sc(k, 20.0)), p.muted, ONE);
            if !tag.is_empty() {
                c.text(&tag, &sub_f, Rect::new(r.right() - sc(k, 160.0) - pad, r.y + sc(k, 10.0), sc(k, 160.0), sc(k, 20.0)), p.accent, Tf(ONE.0 | Tf::RIGHT.0));
            }
        }
        if self.entries.is_empty() {
            c.text(&tr("No builds found yet. Add a zip or a folder, or download a release."), &name_f, self.list, p.muted, WRAP);
        }
        let status = if self.status.is_empty() { String::new() } else { self.status.clone() };
        c.text(&status, &sub_f, Rect::new(self.list.x, self.list.bottom() + sc(k, 8.0), self.list.w, sc(k, 24.0)), p.body, ONE);
    }
    fn event(&mut self, ev: Ev, host: &mut Host) {
        if ev.what != What::Click {
            return;
        }
        match ev.id {
            CLOSE | DONE => host.close(),
            USE => {
                if let Some(b) = self.selected_build().cloned() {
                    match fork_launch::choose(&self.pkg, Some(&b.exe)) {
                        Ok(()) => {
                            self.status = lf("{0} is chosen: PLAY starts it.", &[&b.label()]);
                            self.reload();
                        }
                        Err(e) => self.status = e,
                    }
                }
            }
            DOWNLOAD => self.download(),
            MOVE => self.move_to_library(host.hwnd),
            COMPARE => self.compare(host.hwnd),
            ADD => self.add(host.hwnd),
            _ => {}
        }
        host.repaint();
    }
    fn tick(&mut self, host: &mut Host) {
        let mut msgs = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok(m) = rx.try_recv() {
                msgs.push(m);
            }
        }
        for m in msgs {
            host.repaint();
            match m {
                Msg::Releases(Ok(r)) => {
                    self.releases = r;
                    let b = fork_launch::list(&self.pkg, &self.own_exe);
                    self.set_builds(b);
                    self.refresh_buttons();
                }
                Msg::Releases(Err(e)) => self.status = e,
                Msg::Progress(s) => self.status = s,
                Msg::Done(r) => {
                    self.busy = false;
                    match r {
                        Ok(s) => {
                            self.status = s;
                            self.reload();
                        }
                        Err(e) => self.status = e,
                    }
                    self.refresh_buttons();
                }
            }
        }
    }
    fn wheel(&mut self, delta: i32, x: i32, y: i32) -> bool {
        if !self.list.contains(x, y) {
            return false;
        }
        let max = self.entries.len().saturating_sub(self.rows);
        self.top = if delta > 0 { self.top.saturating_sub(1) } else { (self.top + 1).min(max) };
        true
    }
    fn pointer(&mut self, e: Pointer, x: i32, y: i32, _host: &mut Host) -> bool {
        if e == Pointer::Down && self.list.contains(x, y) {
            let i = self.top + ((y - self.list.y) / self.row_h.max(1)) as usize;
            if i < self.entries.len() {
                self.selected = i;
                self.refresh_buttons();
            }
            return true;
        }
        false
    }
    fn draggable(&self, _x: i32, y: i32) -> bool {
        !self.list.contains(self.list.x + 1, y)
    }
}

/// Opens the chooser over `owner`.
pub fn show(owner: HWND) {
    let pkg = Package::new(&super::package::root());
    let own = std::env::current_exe().unwrap_or_default();
    let builds = fork_launch::list(&pkg, &own);
    let stats = build_metrics::stats(&build_metrics::records());
    let mut c = Chooser::new(scale_for(Some(owner)), pkg, owner, own, builds, stats);
    c.fetch();
    run_modal(Some(owner), &mut c);
}

/// For the screenshots: the chooser with a few made-up builds and releases (nothing read from this PC).
pub fn picture(builds: Vec<Build>, stats: Vec<BuildStats>, releases: Vec<github::Release>) -> super::gdi::GdiBitmap {
    let pkg = Package::new(&std::env::temp_dir().join("mangrove-shot"));
    let mut c = Chooser::new(scale_for(None), pkg, HWND::default(), PathBuf::new(), builds, stats);
    c.releases = releases;
    let b: Vec<Build> = c.entries.iter().filter_map(|e| if let Entry::Local(b) = e { Some(b.clone()) } else { None }).collect();
    c.set_builds(b);
    render(&mut c)
}

pub fn unused(_: Arc<AtomicBool>) -> bool {
    AtomicBool::new(false).load(Ordering::Relaxed)
}
