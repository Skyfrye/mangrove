// Ported from Ignition's MainForm.ReShade.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! Mods > ReShade: sets up a ReShade (reshade.me) next to the game's runtime: a look (a preset Mangrove
//! writes), the keys it answers to in the game, its frame-rate counter, performance mode, where screenshots
//! go, and the effect packages it has. Mangrove doesn't download or load DLLs (`rs::NO_DLLS`): it doesn't
//! install ReShade, turn it on or download its effects, as Ignition did; a ReShade the player put in
//! `mangrove-run` is set up, turned off or uninstalled here. Built like a Settings section, from
//! the same pieces (`Flow`). UNTESTED with Mangrove's Direct3D 12 layer, and the page says so. The page is a
//! [`CardPage`] the Mods page shows under its "ReShade" pill (`ReShadePage`); `larp launcher-shot reshade`
//! draws it in a Mods card. Based on Ignition by zro (MIT).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;

use super::dialog::{Dialog, choose_from};
use super::gdip::Rect;
use super::kit::*;
use super::pages::{Content, Ctx, Flow, ScrollPage};
use super::theme::th;
use crate::ui::lang::{f as lf, t as tr};
use crate::ui_logic::reshade::{self as rs, EffectPackage};
use crate::ui_logic::Package;

pub type ReShadePage = ScrollPage<ReShadeContent>;

pub fn reshade_page() -> ReShadePage {
    ScrollPage::new(ReShadeContent::new(super::mods_kit::package()))
}

/// For the screenshots: the page as if ReShade were installed (a made-up folder, a few packages).
pub fn reshade_page_preview() -> ReShadePage {
    let pkg = Package::new(&std::env::temp_dir().join("mangrove-shot"));
    let mk = |name: &str, d: &str, req: bool| EffectPackage { name: name.into(), description: d.into(), repository_url: "https://github.com/crosire/reshade-shaders".into(), required: req, ..Default::default() };
    let pk = vec![mk("Standard effects", "Effects that ReShade ships with.", true), mk("SweetFX by CeeJay.dk", "Collection of effects: sharpening, vibrance, curves and more.", false)];
    let mut c = ReShadeContent::with_dir(pkg, Some(std::env::temp_dir().join("mangrove-shot-run")), pk);
    c.preview = true;
    ScrollPage::new(c)
}

// the keys offered (others set in ReShade's own menu show as "Set in the game")
const MENU_KEYS: [(u32, &str); 4] = [(36, "Home"), (35, "End"), (33, "Page Up"), (34, "Page Down")];
const EFFECTS_KEYS: [(u32, &str); 4] = [(145, "Scroll Lock"), (19, "Pause"), (120, "F9"), (0, "")];
const SHOT_KEYS: [(u32, &str); 3] = [(44, "Print Screen"), (123, "F12"), (0, "")];

const LOOK_NAMES: [&str; 5] = ["None", "Sharper", "Vivid", "Cinematic", "My own"];
const LOOK_NOTES: [&str; 5] = [
    "No effects: ReShade is there, but the picture is the game's own.",
    "Contrast Adaptive Sharpening: crisper edges and textures, most of all with an upscaler.",
    "Richer colours (Vibrance), a little more contrast (Curves) and light sharpening.",
    "Filmic colours (Tonemap and Curves), a soft vignette and fine film grain.",
    "ReShade's own preset (ReShadePreset.ini): the effects you switch on in its menu in the game.",
];

const S_RESHADE: Wid = 1;
const UNTESTED: &str = "ReShade hasn't been tested with Mangrove's graphics. It stays off unless you add it yourself, and uninstalling it puts the game back as it was.";
/// Why ReShade is not installed, turned on or given packages from here.
const NO_INSTALL: &str = "Mangrove doesn't download ReShade, turn it on or download its effects.";

const N_UNTESTED: Wid = 2;
const N_STATE: Wid = 3;
const B_INSTALL: Wid = 4;
const B_TOGGLE: Wid = 5;
const B_FOLDER: Wid = 6;
const B_REMOVE: Wid = 7;
const N_STATUS: Wid = 8;
const S_LOOK: Wid = 10;
const LOOK0: Wid = 11;
const N_LOOK: Wid = 16;
const S_GAME: Wid = 17;
const OPT_L: [Wid; 3] = [18, 20, 22];
const OPT_P: [Wid; 3] = [19, 21, 23];
const C_FPS: Wid = 24;
const C_PERF: Wid = 25;
const N_GAME: Wid = 26;
const S_SHOTS: Wid = 27;
const N_SHOTS: Wid = 28;
const B_SHOT_OPEN: Wid = 29;
const B_SHOT_CHANGE: Wid = 30;
const S_PKG: Wid = 31;
const N_PKG: Wid = 32;
const B_EFFECTS: Wid = 33;
const N_EFFECTS: Wid = 34;
const S_ABOUT: Wid = 35;
const N_ABOUT: Wid = 36;
const L_SITE: Wid = 37;
const PKG0: Wid = 200;

enum Msg {
    Latest(Result<Option<(String, String)>, String>),
    Packages(Result<Vec<EffectPackage>, String>),
    Progress(String),
    Done(Result<String, String>),
}

pub struct ReShadeContent {
    pkg: Package,
    dir: Option<PathBuf>,
    latest: Option<(String, String)>,
    packages: Vec<EffectPackage>,
    busy: bool,
    status: Option<(String, Tone)>,
    rx: Option<Receiver<Msg>>,
    looked: bool,
    preview: bool,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Plain,
    Good,
    Bad,
}

fn version_tuple(v: &str) -> Vec<u32> {
    v.split('.').filter_map(|x| x.parse().ok()).collect()
}

impl ReShadeContent {
    pub fn new(pkg: Package) -> ReShadeContent {
        let dir = rs::folder(&pkg);
        let packages = if rs::has_package_cache() { rs::packages(false).unwrap_or_default() } else { Vec::new() };
        ReShadeContent { pkg, dir, latest: None, packages, busy: false, status: None, rx: None, looked: false, preview: false, cancel: Arc::new(AtomicBool::new(false)) }
    }

    /// For tests and screenshots: a page over a chosen folder, nothing fetched.
    pub fn with_dir(pkg: Package, dir: Option<PathBuf>, packages: Vec<EffectPackage>) -> ReShadeContent {
        let mut c = ReShadeContent::new(pkg);
        c.dir = dir;
        c.packages = packages;
        c.looked = true;
        c
    }

    fn have(&self) -> bool {
        self.preview || self.dir.as_ref().is_some_and(|d| rs::installed(d))
    }

    fn say(&mut self, text: &str, tone: Tone) {
        self.status = Some((text.to_owned(), tone)).filter(|(t, _)| !t.is_empty());
    }

    fn game_waits(&mut self) -> bool {
        if crate::play::launcher::sys::running(crate::play::TITLE_EXE) {
            self.say(&tr("Stop the game first, because ReShade reads its settings when the game starts."), Tone::Bad);
            return true;
        }
        false
    }

    fn shots(&self) -> String {
        let Some(d) = &self.dir else { return rs::default_screenshots().display().to_string() };
        match rs::get(&rs::ini_path(d), "SCREENSHOT", "SavePath") {
            Some(p) if !p.is_empty() => {
                let pb = PathBuf::from(&p);
                if pb.is_absolute() { p } else { d.join(p).display().to_string() }
            }
            _ => rs::default_screenshots().display().to_string(),
        }
    }

    fn folder_name(&self) -> String {
        self.dir.as_ref().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| crate::play::RUN_FOLDER.to_owned())
    }

    /// The package list kept here (nothing is looked up on reshade.me or GitHub: `rs::NO_DLLS`).
    fn look_around(&mut self) {
        if self.looked {
            return;
        }
        self.looked = true;
        if self.packages.is_empty() {
            self.packages = rs::packages(false).unwrap_or_default();
        }
    }

    fn set_value(&mut self, section: &str, key: &str, value: &str) {
        if self.game_waits() {
            return;
        }
        let Some(d) = self.dir.clone() else { return };
        match rs::set(&rs::ini_path(&d), section, key, value) {
            Ok(()) => self.say(&tr("Saved. ReShade uses it the next time the game starts."), Tone::Good),
            Err(e) => self.say(&e, Tone::Bad),
        }
    }

    fn pick_look(&mut self, i: usize) {
        let Some(d) = self.dir.clone() else { return };
        let id = rs::LOOK_IDS[i];
        if rs::current_look(&d) == id || self.game_waits() {
            return;
        }
        let done = lf("The {0} look is set. The game uses it the next time it starts.", &[&tr(LOOK_NAMES[i])]);
        if rs::look_needs_sweetfx(id) && !rs::has_package(&d, rs::SWEETFX) {
            // its effects would be downloaded: Mangrove doesn't (`rs::NO_DLLS`)
            self.say(&format!("{} {}", tr("This look needs SweetFX's effects, which ReShade doesn't have here."), tr(NO_INSTALL)), Tone::Bad);
        } else {
            match rs::set_look(&d, id) {
                Ok(()) => self.say(&done, Tone::Good),
                Err(e) => self.say(&e, Tone::Bad),
            }
        }
    }

    /// Ignition's INSTALL: Mangrove doesn't download or load DLLs, so it only says so.
    fn install(&mut self, ctx: &Ctx) {
        let _ = ctx;
        self.say(&tr(NO_INSTALL), Tone::Bad);
    }

    fn toggle(&mut self) {
        let Some(d) = self.dir.clone() else { return };
        if self.busy || self.game_waits() {
            return;
        }
        let on = !rs::enabled(&d);
        if on {
            self.say(&tr(NO_INSTALL), Tone::Bad);
            return;
        }
        match rs::set_enabled(&d, on) {
            Ok(()) => {
                rs::forget_pause();
                self.say(&tr(if on { "ReShade is on. The game uses it the next time it starts." } else { "ReShade is off: the game starts without it." }), Tone::Good);
            }
            Err(e) => self.say(&e, Tone::Bad),
        }
    }

    fn uninstall(&mut self, ctx: &Ctx) {
        let Some(d) = self.dir.clone() else { return };
        if self.busy || self.game_waits() {
            return;
        }
        let body = lf("Mangrove moves ReShade, its settings, effects and looks out of {0} to the Recycle Bin. The game starts without it.", &[&self.folder_name()]);
        if Dialog::show(Some(ctx.hwnd), &tr("Uninstall ReShade?"), &body, &[&tr("Cancel"), &tr("Uninstall")], None, 0, 0) != 1 {
            return;
        }
        match rs::uninstall(&d) {
            Ok(()) => {
                rs::forget_pause();
                self.say(&tr("ReShade is uninstalled."), Tone::Good);
            }
            Err(e) => self.say(&e, Tone::Bad),
        }
    }

    fn toggle_package(&mut self, i: usize, on: bool) {
        let Some(d) = self.dir.clone() else { return };
        let Some(p) = self.packages.get(i).cloned() else { return };
        if self.busy || self.game_waits() {
            return;
        }
        if on {
            self.say(&tr(NO_INSTALL), Tone::Bad);
        } else {
            match rs::remove_package(&d, &p.name) {
                Ok(()) => {
                    // the looks are made of SweetFX's effects: without it, the look in use would show nothing
                    let gone = p.name == rs::SWEETFX && rs::look_needs_sweetfx(rs::current_look(&d));
                    if gone {
                        let _ = rs::set_look(&d, "none");
                    }
                    let mut s = lf("{0} is taken out.", &[&p.name]);
                    if gone {
                        s = format!("{s} {}", tr("The look is now None, because the other looks need its effects."));
                    }
                    self.say(&s, Tone::Good);
                }
                Err(e) => self.say(&e, Tone::Bad),
            }
        }
    }

    fn key_items(keys: &[(u32, &str)]) -> Vec<String> {
        let mut v: Vec<String> = keys.iter().map(|(_, n)| if n.is_empty() { tr("No key") } else { (*n).to_owned() }).collect();
        v.push(tr("Set in the game"));
        v
    }

    fn key_index(&self, keys: &[(u32, &str)], name: &str, fallback: u32) -> usize {
        let Some(d) = &self.dir else { return keys.len() };
        let key = rs::key_of(d, name, fallback);
        keys.iter().position(|(k, _)| *k == key).unwrap_or(keys.len())
    }
}

fn progress_text(what: &str, done: u64, total: u64) -> String {
    let p = if total > 0 { (done * 100 / total).min(100) } else { 0 };
    lf("Downloading {0}... {1}%", &[&what, &p])
}

impl Content for ReShadeContent {
    fn opened(&mut self, _ctx: &Ctx) {
        // the screenshots' made-up folder stays (the made-up package has no game folder to find one in)
        if !self.preview {
            self.dir = rs::folder(&self.pkg);
        }
        self.look_around();
    }

    fn tick(&mut self, _scene: &mut Scene) -> bool {
        let mut any = false;
        let mut msgs = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok(m) = rx.try_recv() {
                msgs.push(m);
            }
        }
        for m in msgs {
            any = true;
            match m {
                Msg::Latest(r) => {
                    if let Ok(Some(l)) = r {
                        self.latest = Some(l);
                    }
                }
                Msg::Packages(r) => {
                    if let Ok(p) = r {
                        if !p.is_empty() {
                            self.packages = p;
                        }
                    }
                }
                Msg::Progress(s) => self.say(&s, Tone::Plain),
                Msg::Done(r) => {
                    self.busy = false;
                    match r {
                        Ok(s) => self.say(&s, Tone::Good),
                        Err(e) => self.say(&format!("{} {e}", tr("Couldn't set up ReShade:")), Tone::Bad),
                    }
                    self.rx = None;
                }
            }
        }
        any
    }

    fn layout(&mut self, f: &mut Flow) {
        let t = th();
        let p = t.p();
        let have = self.have();
        let dir = self.dir.clone();
        let on = have && dir.as_ref().is_some_and(|d| rs::enabled(d));
        let foreign = dir.as_ref().is_some_and(|d| rs::foreign(d));
        let mine = if have { dir.as_ref().and_then(|d| rs::installed_version(d)) } else { None };
        let newer = match (&self.latest, &mine) {
            (Some((l, _)), Some(m)) => version_tuple(l) > version_tuple(m),
            (Some(_), None) => true,
            _ => false,
        };
        let latest_v = self.latest.as_ref().map(|l| l.0.clone()).unwrap_or_default();
        let busy = self.busy;

        f.section(S_RESHADE, "RESHADE");
        f.paragraph(N_UNTESTED, &tr(UNTESTED), t.body_bold(), t.picture_warn, 660.0, 1.0, 0.0, 4.0);
        let mut state = if dir.is_none() {
            tr("Choose the game's folder in Settings first. ReShade is set up there.")
        } else if foreign {
            tr("Another tool's graphics add-on (dxgi.dll) is already in the game's folder. Mangrove leaves it alone, so ReShade can't go next to it.")
        } else if !have {
            tr("ReShade isn't set up. It draws effects over the game's picture to make it sharper, more colorful or more like a film. Mangrove doesn't install it for you: add ReShade (from reshade.me) to the game's folder yourself and it shows up here.")
        } else if on {
            lf("ReShade {0} is installed and on. Press Home, or the key below, in the game to open its menu.", &[&mine.clone().unwrap_or_default()])
        } else if rs::paused() {
            lf("ReShade {0} is off because the other mods are off. It comes back when you turn them on.", &[&mine.clone().unwrap_or_default()])
        } else {
            lf("ReShade {0} is installed but off, so the game starts without it.", &[&mine.clone().unwrap_or_default()])
        };
        if newer && !latest_v.is_empty() {
            state = format!("{state} {}", lf("ReShade {0} is out.", &[&latest_v]));
        }
        f.note(N_STATE, &state);
        // no install or update button: Mangrove doesn't install ReShade (`NO_INSTALL`), so there is nothing to press
        if have {
            f.pills(&[
                (B_TOGGLE, tr(if on { "TURN OFF" } else { "TURN ON" }), false, true),
                (B_FOLDER, tr("OPEN ITS FOLDER"), false, true),
                (B_REMOVE, tr("UNINSTALL"), false, true),
            ]);
        }
        f.scene.set_enabled(B_TOGGLE, !busy && on);
        f.scene.set_enabled(B_REMOVE, !busy);
        // the status line
        let (stext, tone) = self.status.clone().unwrap_or_default_tone();
        let color = match tone {
            Tone::Good => t.good,
            Tone::Bad => t.bad,
            Tone::Plain => p.body,
        };
        f.paragraph(N_STATUS, &stext, t.body(), color, 660.0, 1.0, 0.0, 4.0);

        if let (true, Some(d)) = (have, dir.clone()) {
            f.section(S_LOOK, &tr("LOOK"));
            let cur = rs::LOOK_IDS.iter().position(|id| *id == rs::current_look(&d)).unwrap_or(0);
            let looks: Vec<(Wid, String, bool)> = LOOK_NAMES.iter().enumerate().map(|(i, n)| (LOOK0 + i as Wid, tr(n), i == cur)).collect();
            f.segment(5, &looks);
            for i in 0..5 {
                f.scene.set_enabled(LOOK0 + i, !busy);
            }
            f.note(N_LOOK, &tr(LOOK_NOTES[cur]));

            f.section(S_GAME, &tr("IN THE GAME"));
            let sets: [(&str, &[(u32, &str)], &str, u32); 3] = [("Open ReShade's menu", &MENU_KEYS, "KeyOverlay", 36), ("Effects on or off", &EFFECTS_KEYS, "KeyEffects", 0), ("Screenshot", &SHOT_KEYS, "KeyScreenshot", 44)];
            for (i, (label, keys, name, fb)) in sets.iter().enumerate() {
                let idx = self.key_index(keys, name, *fb);
                f.option_row(OPT_L[i], &tr(label), OPT_P[i], &Self::key_items(keys), idx);
                f.scene.set_enabled(OPT_P[i], !busy);
            }
            f.check(C_FPS, &tr("Show the frame rate in a corner (ReShade's own counter)"), 0.0);
            f.check(C_PERF, &tr("Performance mode (the effects run faster, but you can't change them in the game)"), 0.0);
            let ini = rs::ini_path(&d);
            f.scene.set_checked(C_FPS, rs::get(&ini, "OVERLAY", "ShowFPS").as_deref() == Some("1"), true);
            f.scene.set_checked(C_PERF, rs::get(&ini, "GENERAL", "PerformanceMode").as_deref() == Some("1"), true);
            f.scene.set_enabled(C_FPS, !busy);
            f.scene.set_enabled(C_PERF, !busy);
            f.note(N_GAME, &tr("ReShade's menu in the game sets every effect and its values, and saves your changes into the look you're using. You control it with the mouse and keyboard, and the controller keeps controlling the game."));

            f.section(S_SHOTS, &tr("SCREENSHOTS"));
            f.note(N_SHOTS, &lf("ReShade saves screenshots (PNG) into {0}", &[&self.shots()]));
            f.pills(&[(B_SHOT_OPEN, tr("OPEN FOLDER"), false, true), (B_SHOT_CHANGE, tr("CHANGE..."), false, true)]);
            f.scene.set_enabled(B_SHOT_CHANGE, !busy);

            f.section(S_PKG, &tr("EFFECT PACKAGES"));
            f.note(N_PKG, &tr("The packages ReShade's own setup offers. Mangrove doesn't download them; if you untick one that is there, Mangrove removes it. The looks above use SweetFX's effects."));
            let list = self.packages.clone();
            for (i, pk) in list.iter().enumerate() {
                let id = PKG0 + 3 * i as Wid;
                let r = f.check(id, &pk.name, 0.0);
                f.scene.set_checked(id, rs::has_package(&d, &pk.name), true);
                // a package can be taken out, never downloaded (`rs::NO_DLLS`)
                f.scene.set_enabled(id, !busy && !pk.required && rs::has_package(&d, &pk.name));
                let _ = r;
                f.paragraph(id + 1, &pk.description, t.small(), p.label, 640.0, 30.0, 2.0, 0.0);
                if pk.repository_url.starts_with("https://") {
                    f.link(id + 2, &pk.repository_url.replace("https://", ""), LinkLook::Blue, false, 9.75, 30.0, 2.0, 4.0);
                } else {
                    f.scene.get(id + 2).map(|w| w.visible = false);
                }
            }
            f.pills(&[(B_EFFECTS, tr("OPEN EFFECTS FOLDER"), false, true)]);
            f.note(N_EFFECTS, &tr("Put your own effects (.fx files, with their .fxh files) in this folder. ReShade's menu lists them the next time the game starts."));
        }

        f.section(S_ABOUT, &tr("ABOUT RESHADE"));
        f.note(N_ABOUT, &tr("ReShade is made by crosire and isn't part of Mangrove. Mangrove doesn't download it or turn it on. A ReShade you added to the game's folder yourself is set up, turned off or uninstalled here. If the game doesn't start or its picture looks wrong with ReShade, turn it off here."));
        f.link(L_SITE, "reshade.me", LinkLook::Blue, false, 9.75, 1.0, 0.0, 8.0);
        f.end();
    }

    fn event(&mut self, ev: Ev, ctx: &Ctx, scene: &mut Scene) {
        let Some(d) = self.dir.clone() else { return };
        match (ev.id, ev.what) {
            (B_INSTALL, What::Click) => self.install(ctx),
            (B_TOGGLE, What::Click) => self.toggle(),
            (B_FOLDER, What::Click) => crate::play::launcher::sys::open_folder(&d),
            (B_REMOVE, What::Click) => self.uninstall(ctx),
            (id, What::Click) if (LOOK0..LOOK0 + 5).contains(&id) => self.pick_look((id - LOOK0) as usize),
            (B_SHOT_OPEN, What::Click) => {
                let s = PathBuf::from(self.shots());
                let _ = std::fs::create_dir_all(&s);
                crate::play::launcher::sys::open_folder(&s);
            }
            (B_SHOT_CHANGE, What::Click) => {
                if self.game_waits() {
                    return;
                }
                if let Some(p) = super::dialog::pick_folder(&tr("Where ReShade saves its screenshots")) {
                    self.set_value("SCREENSHOT", "SavePath", &p.display().to_string());
                }
            }
            (B_EFFECTS, What::Click) => {
                let e = rs::effects_folder(&d);
                let _ = std::fs::create_dir_all(&e);
                crate::play::launcher::sys::open_folder(&e);
            }
            (L_SITE, What::Click) => crate::play::launcher::sys::open_text(rs::SITE),
            (C_FPS, What::Changed) => {
                let on = scene.checked(C_FPS);
                self.set_value("OVERLAY", "ShowFPS", if on { "1" } else { "0" });
            }
            (C_PERF, What::Changed) => {
                let on = scene.checked(C_PERF);
                self.set_value("GENERAL", "PerformanceMode", if on { "1" } else { "0" });
            }
            (id, What::OpenPicker) => {
                let Some(i) = OPT_P.iter().position(|&p| p == id) else { return };
                let (keys, name): (&[(u32, &str)], &str) = [(&MENU_KEYS[..], "KeyOverlay"), (&EFFECTS_KEYS[..], "KeyEffects"), (&SHOT_KEYS[..], "KeyScreenshot")][i];
                let Some(w) = scene.ws.iter().find(|w| w.id == id) else { return };
                let anchor = Rect::new(ctx.origin.0 + w.r.x, ctx.origin.1 + w.r.y, w.r.w, w.r.h);
                let items = Self::key_items(keys);
                let cur = scene.index(id) as i32;
                scene.set_open(id, true);
                let got = choose_from(ctx.hwnd, anchor, &items, cur, ctx.k);
                scene.set_open(id, false);
                if let Some(n) = got.filter(|&n| n < keys.len()) {
                    if !self.game_waits() {
                        match rs::set_key(&d, name, keys[n].0) {
                            Ok(()) => self.say(&tr("Saved. ReShade uses it the next time the game starts."), Tone::Good),
                            Err(e) => self.say(&e, Tone::Bad),
                        }
                    }
                }
            }
            (id, What::Changed) if id >= PKG0 && (id - PKG0) % 3 == 0 => {
                let i = ((id - PKG0) / 3) as usize;
                let on = scene.checked(id);
                self.toggle_package(i, on);
            }
            (id, What::Click) if id >= PKG0 && (id - PKG0) % 3 == 2 => {
                let i = ((id - PKG0) / 3) as usize;
                if let Some(u) = self.packages.get(i).map(|p| p.repository_url.clone()).filter(|u| u.starts_with("https://")) {
                    crate::play::launcher::sys::open_text(&u);
                }
            }
            _ => {}
        }
    }
}

trait ToneOr {
    fn unwrap_or_default_tone(self) -> (String, Tone);
}

impl ToneOr for Option<(String, Tone)> {
    fn unwrap_or_default_tone(self) -> (String, Tone) {
        self.unwrap_or((String::new(), Tone::Plain))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert!(version_tuple("6.10.0") > version_tuple("6.8.0"));
        assert_eq!(progress_text("ReShade", 50, 200), "Downloading ReShade... 25%");
    }

    #[test]
    fn key_lists_end_with_set_in_the_game() {
        let v = ReShadeContent::key_items(&SHOT_KEYS);
        assert_eq!(v.len(), 4);
        assert_eq!(v[2], "No key");
        assert_eq!(v[3], "Set in the game");
    }
}
