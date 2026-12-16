//! Mods > Menyoo DX12: installs, updates, turns on or off and removes Menyoo DX12, joeplenty's mod
//! menu, in the game's run folder (`ui_logic::menyoo`), and says what Mangrove's Story characters
//! plugin in it does. Its closed-source core is downloaded from the repository's GitHub release on
//! the player's PC when the player presses INSTALL or UPDATE, never shipped with Mangrove. Built
//! like the ReShade page (`reshade_page.rs`), from the same pieces (`Flow`); the Mods page shows
//! it under its "Menyoo DX12" pill and its catalog card opens it.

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
use crate::ui_logic::Package;
use crate::ui_logic::menyoo as my;

pub type MenyooPage = ScrollPage<MenyooContent>;

pub fn menyoo_page() -> MenyooPage {
    ScrollPage::new(MenyooContent::new(super::mods_kit::package()))
}

const S_MENYOO: Wid = 1;
const N_STATE: Wid = 2;
const B_INSTALL: Wid = 3;
const B_TOGGLE: Wid = 4;
const B_FOLDER: Wid = 5;
const B_REMOVE: Wid = 6;
const N_STATUS: Wid = 7;
const S_STORY: Wid = 8;
const N_STORY: Wid = 9;
const S_GAME: Wid = 10;
const N_GAME: Wid = 11;
const S_ABOUT: Wid = 12;
const N_ABOUT: Wid = 13;
const L_SITE: Wid = 14;
const L_PERF_KEY: Wid = 15;
const P_PERF_KEY: Wid = 16;
const N_PERF_KEY: Wid = 17;

/// Choices for Mangrove's performance monitoring overlay key (`settings.ini`:
/// `perf_overlay_key`), shown here while Menyoo DX12 is on so the player can
/// move the overlay off F9.
const PERF_KEYS: [(&str, &str); 9] = [
    ("f9", "F9 (default)"),
    ("f8", "F8"),
    ("f11", "F11"),
    ("f12", "F12"),
    ("insert", "Insert"),
    ("end", "End"),
    ("pause", "Pause"),
    ("scroll lock", "Scroll Lock"),
    ("off", "Off"),
];

enum Msg {
    Latest(Result<my::Latest, String>),
    Progress(String),
    Done(Result<String, String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Plain,
    Good,
    Bad,
}

pub struct MenyooContent {
    pkg: Package,
    latest: Option<my::Latest>,
    looked: bool,
    busy: bool,
    status: Option<(String, Tone)>,
    rx: Option<Receiver<Msg>>,
    cancel: Arc<AtomicBool>,
}

impl MenyooContent {
    pub fn new(pkg: Package) -> MenyooContent {
        MenyooContent { pkg, latest: None, looked: false, busy: false, status: None, rx: None, cancel: Arc::new(AtomicBool::new(false)) }
    }

    fn run_dir(&self) -> Option<PathBuf> {
        self.pkg.run_dir()
    }

    fn perf_key_index(&self) -> usize {
        let cur = crate::ui_logic::larp_settings::read(&self.pkg, "s:perf_overlay_key").unwrap_or_default();
        let trimmed = cur.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            return 0;
        }
        PERF_KEYS.iter().position(|(k, _)| k.eq_ignore_ascii_case(trimmed)).unwrap_or(0)
    }

    fn set_perf_key(&mut self, idx: usize) {
        let Some(&(val, label)) = PERF_KEYS.get(idx) else { return };
        match crate::ui_logic::larp_settings::write(&self.pkg, "s:perf_overlay_key", val) {
            Ok(()) => self.say(&lf("Monitoring overlay key set to {0}.", &[&tr(label)]), Tone::Good),
            Err(e) => self.say(&e, Tone::Bad),
        }
    }

    fn say(&mut self, text: &str, tone: Tone) {
        self.status = Some((text.to_owned(), tone)).filter(|(t, _)| !t.is_empty());
    }

    fn game_waits(&mut self) -> bool {
        if super::mods_kit::game_running() {
            self.say(&tr("Stop the game first: Menyoo DX12 is loaded when the game starts."), Tone::Bad);
            return true;
        }
        false
    }

    /// Once a page's life, when it is installed: is a newer release out? (one call to GitHub)
    fn look_for_update(&mut self) {
        if self.looked || self.rx.is_some() || !self.run_dir().is_some_and(|r| my::installed(&r)) {
            return;
        }
        self.looked = true;
        let (tx, rx) = std::sync::mpsc::channel();
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Latest(my::latest()));
        });
    }

    fn install(&mut self, ctx: &Ctx) {
        let Some(run) = self.run_dir() else {
            self.say(&tr("Pick the game's folder first (Settings): Menyoo DX12 goes into its mangrove-run folder."), Tone::Bad);
            return;
        };
        if self.busy || self.game_waits() {
            return;
        }
        let update = my::installed(&run);
        let body = lf(
            "Mangrove downloads the latest release of Menyoo DX12 (about 21 MB) from github.com/{0} on this PC and puts it in {1}, in trainer mode. Its core is closed-source, made by joeplenty, for your personal use. It loads the next time the game starts; F7 opens it.",
            &[&my::REPO, &crate::play::RUN_FOLDER],
        );
        let title = tr(if update { "Update Menyoo DX12?" } else { "Install Menyoo DX12?" });
        if Dialog::show(Some(ctx.hwnd), &title, &body, &[&tr("Cancel"), &tr(if update { "Update" } else { "Install" })], None, 0, 0) != 1 {
            return;
        }
        self.busy = true;
        self.cancel.store(false, std::sync::atomic::Ordering::SeqCst);
        self.say(&tr("Asking GitHub for the latest release..."), Tone::Plain);
        let (tx, rx) = std::sync::mpsc::channel();
        self.rx = Some(rx);
        let cancel = self.cancel.clone();
        let root = self.pkg.root.clone();
        std::thread::spawn(move || {
            let _work = crate::ui_logic::Running::start();
            let r = (|| -> Result<String, String> {
                let l = my::latest()?;
                let what = format!("{} {}", my::NAME, l.tag);
                let mut last = 101;
                let zip = my::download(
                    &l,
                    &mut |done, total| {
                        let p = if total > 0 { (done * 100 / total).min(100) } else { 0 };
                        if p != last {
                            last = p;
                            let _ = tx.send(Msg::Progress(lf("Downloading {0}... {1}%", &[&what, &p])));
                        }
                    },
                    &cancel,
                )?;
                let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)).unwrap_or_default();
                let plugin = my::plugin_in_package(&root, &exe_dir);
                let done = my::install_zip(&zip, &run, &l.tag, plugin.as_deref());
                // the download is kept only while it is needed
                let _ = std::fs::remove_file(&zip);
                let done = done?;
                let mut s = lf("Menyoo DX12 {0} is installed. It loads the next time the game starts: press F7 there.", &[&done.version]);
                if plugin.is_none() {
                    s = format!("{s} {}", tr("This package has no Story characters plugin, so that menu isn't there."));
                }
                Ok(s)
            })();
            let _ = tx.send(Msg::Done(r));
        });
    }

    fn toggle(&mut self) {
        if self.busy || self.game_waits() {
            return;
        }
        let on = !my::enabled(&self.pkg);
        match my::set_enabled(&self.pkg, on) {
            Ok(()) => {
                super::mods_kit::signal("mods");
                self.say(&tr(if on { "Menyoo DX12 is on. It loads the next time the game starts." } else { "Menyoo DX12 is off: it stays installed, and the game starts without it." }), Tone::Good);
            }
            Err(e) => self.say(&e, Tone::Bad),
        }
    }

    fn remove(&mut self, ctx: &Ctx) {
        let Some(run) = self.run_dir() else { return };
        if self.busy || self.game_waits() {
            return;
        }
        let body = lf(
            "Mangrove deletes the files its install put in {0}: Menyoo DX12, its data and the Story characters plugin. What Menyoo saved itself (outfits, vehicles, its logs) stays.",
            &[&crate::play::RUN_FOLDER],
        );
        if Dialog::show(Some(ctx.hwnd), &tr("Remove Menyoo DX12?"), &body, &[&tr("Cancel"), &tr("Remove")], None, 0, 0) != 1 {
            return;
        }
        match my::remove(&run) {
            Ok(r) => {
                super::mods_kit::signal("mods");
                let mut s = lf("Menyoo DX12 is removed ({0} files).", &[&r.files]);
                if r.left > 0 {
                    s = format!("{s} {}", lf("{0} files Menyoo saved itself are kept in menyooStuff.", &[&r.left]));
                }
                self.say(&s, Tone::Good);
            }
            Err(e) => self.say(&e, Tone::Bad),
        }
    }
}

impl Content for MenyooContent {
    fn opened(&mut self, _ctx: &Ctx) {
        self.look_for_update();
    }

    fn tick(&mut self, _scene: &mut Scene) -> bool {
        let mut msgs = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok(m) = rx.try_recv() {
                msgs.push(m);
            }
        }
        let any = !msgs.is_empty();
        for m in msgs {
            match m {
                Msg::Latest(r) => {
                    if let Ok(l) = r {
                        self.latest = Some(l);
                    }
                    if !self.busy {
                        self.rx = None;
                    }
                }
                Msg::Progress(s) => self.say(&s, Tone::Plain),
                Msg::Done(r) => {
                    self.busy = false;
                    self.rx = None;
                    super::mods_kit::signal("mods");
                    match r {
                        Ok(s) => self.say(&s, Tone::Good),
                        Err(e) => self.say(&format!("{} {e}", tr("Couldn't install Menyoo DX12:")), Tone::Bad),
                    }
                }
            }
        }
        any
    }

    fn layout(&mut self, f: &mut Flow) {
        let t = th();
        let p = t.p();
        let run = self.run_dir();
        let have = run.as_ref().is_some_and(|r| my::installed(r));
        let ours = run.as_ref().is_some_and(|r| my::ours(r));
        let on = have && my::enabled(&self.pkg);
        let mine = run.as_ref().and_then(|r| my::version(r)).unwrap_or_default();
        let newer = self.latest.as_ref().filter(|l| have && !mine.is_empty() && my::newer(&l.tag, &mine)).map(|l| l.tag.clone());
        let busy = self.busy;
        let folder = crate::play::RUN_FOLDER;

        f.section(S_MENYOO, "MENYOO DX12");
        let mut state = if run.is_none() {
            tr("Pick the game's folder first (Settings): Menyoo DX12 goes into its mangrove-run folder.")
        } else if !have {
            lf("Menyoo DX12 isn't installed. It's a mod menu for the game (spawning, world and weather, outfits and more), and Mangrove's Story characters plugin in it lets Lucia or Jason play as any story character. INSTALL downloads it into {0}.", &[&folder])
        } else if !ours {
            lf("A Menyoo DX12 that Mangrove didn't install is in {0}. Mangrove leaves it alone: it loads when the game starts, but the Story characters plugin isn't copied in.", &[&folder])
        } else if on {
            lf("Menyoo DX12 {0} is installed and on. Press F7 in the game (RB + D-pad Down on a controller) to open it.", &[&mine])
        } else {
            lf("Menyoo DX12 {0} is installed but off, so the game starts without it.", &[&mine])
        };
        if let Some(v) = &newer {
            state = format!("{state} {}", lf("Menyoo DX12 {0} is out.", &[v]));
        }
        f.note(N_STATE, &state);
        let install_text = if !have {
            tr("INSTALL MENYOO DX12")
        } else if let Some(v) = &newer {
            lf("UPDATE TO {0}", &[v])
        } else {
            tr("REINSTALL")
        };
        f.pills(&[
            (B_INSTALL, install_text, false, true),
            (B_TOGGLE, tr(if on { "TURN OFF" } else { "TURN ON" }), false, have),
            (B_FOLDER, tr("OPEN ITS FOLDER"), false, have),
            (B_REMOVE, tr("REMOVE"), false, have),
        ]);
        f.scene.set_enabled(B_INSTALL, !busy && run.is_some() && (!have || ours));
        f.scene.set_enabled(B_TOGGLE, !busy && have);
        f.scene.set_enabled(B_REMOVE, !busy && ours);
        let (stext, tone) = self.status.clone().unwrap_or((String::new(), Tone::Plain));
        let color = match tone {
            Tone::Good => t.good,
            Tone::Bad => t.bad,
            Tone::Plain => p.body,
        };
        f.paragraph(N_STATUS, &stext, t.body(), color, 660.0, 1.0, 0.0, 4.0);

        f.section(S_STORY, &tr("STORY CHARACTERS"));
        f.note(
            N_STORY,
            &tr("Mangrove's plugin in Menyoo, in place of the Protagonist Swap mod's F5 menu: Plugins, Story characters, then Lucia plays as... or Jason plays as.... Every story character of the Protagonist Swap mod (by Sweet-Victory) is there, in the same groups, and Back to themselves puts both back. A choice changes the character everywhere in the game and is kept for the next start."),
        );

        f.section(S_GAME, &tr("IN THE GAME"));
        f.note(
            N_GAME,
            &tr("F7 opens Menyoo DX12, or RB + D-pad Down on a controller. Its other keys and settings are in menyooStuff\\keybinds.ini and menyooConfig.ini in the run folder; an update keeps them."),
        );
        if on {
            let items: Vec<String> = PERF_KEYS.iter().map(|(_, label)| tr(label)).collect();
            let idx = self.perf_key_index();
            f.option_row(L_PERF_KEY, &tr("Monitoring overlay key"), P_PERF_KEY, &items, idx);
            f.scene.set_enabled(P_PERF_KEY, !busy);
            f.note(
                N_PERF_KEY,
                &tr("Mangrove's monitoring overlay defaults to F9, which Menyoo also uses. Pick another key (or Off) here so Menyoo keeps F9. You can also change it live in F10."),
            );
        }

        f.section(S_ABOUT, &tr("ABOUT MENYOO DX12"));
        f.note(
            N_ABOUT,
            &lf("Menyoo DX12 is a mod menu by joeplenty and isn't part of Mangrove. Its core is closed-source: INSTALL downloads the official release from its GitHub page on this PC, for your personal use, and Mangrove never ships it. It goes into {0} in trainer mode (no co-op, no firewall rule), loaded by the game at its start. REMOVE deletes exactly the files the install put there. Its plugin SDK, which the Story characters plugin is built with, is MIT.", &[&folder]),
        );
        f.link(L_SITE, "github.com/joeplenty/menyoo-dx12", LinkLook::Blue, false, 9.75, 1.0, 0.0, 8.0);
        f.end();
    }

    fn event(&mut self, ev: Ev, ctx: &Ctx, scene: &mut Scene) {
        match (ev.id, ev.what) {
            (B_INSTALL, What::Click) => self.install(ctx),
            (B_TOGGLE, What::Click) => self.toggle(),
            (B_FOLDER, What::Click) => {
                if let Some(r) = self.run_dir() {
                    crate::play::launcher::sys::open_folder(&r.join("menyooStuff"));
                }
            }
            (B_REMOVE, What::Click) => self.remove(ctx),
            (L_SITE, What::Click) => crate::play::launcher::sys::open_text(my::PAGE),
            (P_PERF_KEY, What::OpenPicker) => {
                let Some(w) = scene.ws.iter().find(|w| w.id == P_PERF_KEY) else { return };
                let anchor = Rect::new(ctx.origin.0 + w.r.x, ctx.origin.1 + w.r.y, w.r.w, w.r.h);
                let items: Vec<String> = PERF_KEYS.iter().map(|(_, label)| tr(label)).collect();
                let cur = scene.index(P_PERF_KEY) as i32;
                scene.set_open(P_PERF_KEY, true);
                let got = choose_from(ctx.hwnd, anchor, &items, cur, ctx.k);
                scene.set_open(P_PERF_KEY, false);
                if let Some(n) = got.filter(|&n| n < PERF_KEYS.len()) {
                    self.set_perf_key(n);
                }
            }
            _ => {}
        }
    }
}
