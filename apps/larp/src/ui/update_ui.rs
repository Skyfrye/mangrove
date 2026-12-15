// Ported from Ignition's Updater.cs and Setup.cs (the windows), (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The update offer and the first-start setup, in Dialog's look. Mangrove only offers a newer build of
//! Skyfrye/mangrove when the player asks or on the page, and replaces nothing by itself: "Download" unpacks the
//! build into the library next to the others, and the player then chooses it. The logic is `ui_logic::{updater,
//! setup, github}`. Based on Ignition by zro (MIT).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use windows::Win32::Foundation::HWND;

use super::controls::Canvas;
use super::dialog::{Dialog, Host, Modal, pick_zip, run_modal, scale_for, measure};
use super::gdip::Rect;
use super::kit::*;
use super::lang::{f as lf, t as tr};
use super::theme::th;
use crate::ui_logic::{Package, extras, fork_launch, github, setup, updater};

const CLOSE: Wid = 1;
const CANCEL: Wid = 10;

enum Msg {
    Say(String),
    Done(Result<PathBuf, String>),
}

/// A popup that runs `work` on a thread and shows what it says; Cancel stops it.
struct Progress {
    scene: Scene,
    title: String,
    line: String,
    w: i32,
    h: i32,
    k: f32,
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    result: Option<Result<PathBuf, String>>,
}

impl Progress {
    fn new(k: f32, title: &str, work: impl FnOnce(&mut dyn FnMut(&str), &AtomicBool) -> Result<PathBuf, String> + Send + 'static) -> Progress {
        let t = th();
        let s = |v: f32| sc(k, v);
        let w = s(780.0);
        let right = s(44.0);
        let hh = header_height(k);
        let (bw, bh) = (s(170.0), s(54.0));
        let y = hh + s(110.0);
        let mut scene = Scene::new(k, t.p().surface);
        scene.pill(CANCEL, &tr("Cancel"), false, 11.0, Rect::new(w - right - bw, y, bw, bh));
        scene.put(CLOSE, || Kind::Close, close_rect(w, k));
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        // PLAY waits for it (`ui_logic::busy`)
        let running = crate::ui_logic::Running::start();
        std::thread::spawn(move || {
            let _running = running;
            let t2 = tx.clone();
            let mut say = move |s: &str| {
                let _ = t2.send(Msg::Say(s.to_owned()));
            };
            let r = work(&mut say, &c2);
            let _ = tx.send(Msg::Done(r));
        });
        Progress { scene, title: title.to_owned(), line: tr("Starting..."), w, h: y + bh + s(36.0), k, rx, cancel, result: None }
    }
}

impl Modal for Progress {
    fn scene(&mut self) -> &mut Scene {
        &mut self.scene
    }
    fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }
    fn paint(&mut self, c: &Canvas) {
        paint_frame(c, self.w, self.h);
        paint_header(c, self.w, &self.title, true, self.k);
        let left = header_text_left(self.k);
        c.text(&self.line, &th().pick("Text Regular", 11.25), Rect::new(left, header_height(self.k) + sc(self.k, 18.0), self.w - left - sc(self.k, 44.0), sc(self.k, 60.0)), th().p().body, WRAP);
    }
    fn event(&mut self, ev: Ev, host: &mut Host) {
        if ev.what == What::Click && (ev.id == CANCEL || ev.id == CLOSE) {
            self.cancel.store(true, Ordering::Relaxed);
            self.line = tr("Stopping...");
            host.repaint();
        }
    }
    fn cancel(&mut self, host: &mut Host) {
        self.cancel.store(true, Ordering::Relaxed);
        host.repaint();
    }
    fn tick(&mut self, host: &mut Host) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Say(s) => self.line = s,
                Msg::Done(r) => {
                    self.result = Some(r);
                    host.close();
                }
            }
            host.repaint();
        }
    }
}

fn run_progress(owner: Option<HWND>, title: &str, work: impl FnOnce(&mut dyn FnMut(&str), &AtomicBool) -> Result<PathBuf, String> + Send + 'static) -> Option<Result<PathBuf, String>> {
    let mut p = Progress::new(scale_for(owner), title, work);
    run_modal(owner, &mut p);
    p.result
}

fn pct(what: &str, d: u64, t: u64) -> String {
    lf("Downloading {0}... {1}%", &[&what, &if t > 0 { (d * 100 / t).min(100) } else { 0 }])
}

/// Offers to choose the build in `folder` (the library's new folder) for PLAY.
fn offer_to_choose(owner: Option<HWND>, pkg: &Package, folder: &std::path::Path) {
    let own = std::env::current_exe().unwrap_or_default();
    let Some(b) = fork_launch::list(pkg, &own).into_iter().find(|b| crate::builds::same_path(&b.dir, folder)) else {
        Dialog::info(owner, &tr("Build ready"), &lf("The build is in {0}. Choose it in the Builds list.", &[&folder.display().to_string()]));
        return;
    };
    let body = lf("{0} is in the library. Make it the build PLAY starts?", &[&b.label()]);
    if Dialog::show(owner, &tr("Build ready"), &body, &[&tr("Not now"), &tr("Use it")], None, 0, 0) == 1 {
        if let Err(e) = fork_launch::choose(pkg, Some(&b.exe)) {
            Dialog::info(owner, &tr("Couldn't choose it"), &e);
        }
    }
}

/// The update offer: "Mangrove build N is out", its notes and size, and a download only on the click. Skip stores
/// nothing: the offer comes again next time the player asks.
pub fn offer_update(owner: Option<HWND>, pkg: &Package, u: &updater::Update) {
    let mut body = lf("Mangrove build {0} is out ({1}). You run build {2}.", &[&u.build, &extras::size(u.size), &updater::running_build()]);
    if let Some(n) = &u.notes {
        body = format!("{body}\n\n{n}");
    }
    body += &format!("\n\n{}", tr("Mangrove doesn't replace anything by itself: the download goes into your library and you choose when to use it."));
    let title = lf("Build {0} is out", &[&u.build]);
    if Dialog::show(owner, &title, &body, &[&tr("Not now"), &tr("Download")], None, 0, 0) != 1 {
        return;
    }
    let (p2, u2) = (Package::with(&pkg.root, pkg.game_dir.as_deref(), &pkg.data), u.clone());
    let name = format!("build {}", u.build);
    match run_progress(owner, &title, move |say, cancel| updater::install(&p2, &u2, &mut |d, t| say(&pct(&name, d, t)), cancel)) {
        Some(Ok(folder)) => offer_to_choose(owner, pkg, &folder),
        Some(Err(e)) => Dialog::info(owner, &tr("The download failed"), &e),
        None => {}
    }
}

/// "Check for a new build" on the page: looks, then offers or says there is none.
pub fn check_and_offer(owner: Option<HWND>, pkg: &Package) {
    let prerelease = false;
    match run_progress(owner, &tr("Looking for a new build"), move |say, _| {
        say(&tr("Asking GitHub for Mangrove's releases..."));
        updater::check(prerelease, true).map(|u| PathBuf::from(u.map(|u| u.build.to_string()).unwrap_or_default()))
    }) {
        Some(Ok(p)) if p.as_os_str().is_empty() => Dialog::info(owner, &tr("Up to date"), &tr("You have the newest build of Mangrove.")),
        Some(Ok(_)) => {
            if let Ok(Some(u)) = updater::check(false, false) {
                offer_update(owner, pkg, &u);
            }
        }
        Some(Err(e)) => Dialog::info(owner, &tr("Couldn't look"), &e),
        None => {}
    }
}

/// Whether this PC has used Mangrove before: settings (options.ini, launcher.ini), a play history or ledger,
/// or the game folder's logs. The setup never comes to such an install.
fn existing_install(pkg: &Package) -> bool {
    let has_text = |p: &std::path::Path| std::fs::read_to_string(p).is_ok_and(|t| t.lines().any(|l| l.contains('=')));
    let home = crate::ui_logic::home();
    has_text(&pkg.options_ini())
        || super::package::launcher_ini().is_file()
        || ["history.tsv", "sessions.tsv"].iter().any(|f| home.join(f).is_file())
        || pkg.game_dir.as_ref().is_some_and(|g| g.join(crate::play::LOG_FOLDER).join("play.log").is_file())
}

/// Whether the window opens the first-start page now (`Setup` in Ignition comes when there is nothing set up
/// yet): the first run on this PC, with no build in the library and none chosen. Looking at the page once is
/// enough: it is noted in launcher.ini (`setup_seen`), and "Later" is not asked again at each start.
pub fn setup_wanted(pkg: &Package) -> bool {
    !existing_install(pkg) && setup::needed(pkg)
}

/// The first-start page of the first run; notes that it was shown.
pub fn first_run(owner: Option<HWND>, pkg: &Package) {
    let _ = super::package::write_ini(&super::package::launcher_ini(), &[("setup_seen", "1".to_owned())]);
    first_start(owner, pkg);
}

/// The buttons of the first-start page (English; shown through `tr`).
pub const FIRST_START_BUTTONS: [&str; 3] = ["Later", "Choose a zip...", "Download the newest"];

/// The first-start page's text: the library, and a zip waiting in Downloads when there is one.
pub fn first_start_body(library: &str, zip: Option<&str>) -> String {
    let body = lf("Welcome to Mangrove. This one is ready to play. Other builds live in your library, {0}; get one now, or later from the Builds page.", &[&library]);
    match zip {
        Some(z) => format!("{body}\n\n{}", lf("A zip is waiting in your Downloads: {0}.", &[&z])),
        None => body,
    }
}

/// First start: the library holds no build and none is chosen. Download the newest release, or unpack a zip.
pub fn first_start(owner: Option<HWND>, pkg: &Package) {
    if !setup::needed(pkg) {
        return;
    }
    let st = setup::state(pkg);
    let zip = st.zips.first().cloned();
    let zip_name = zip.as_ref().and_then(|z| z.path.file_name()).map(|n| n.to_string_lossy().into_owned());
    let body = first_start_body(&st.library.display().to_string(), zip_name.as_deref());
    let r = Dialog::show(owner, &tr("Get a build"), &body, &FIRST_START_BUTTONS.map(tr).iter().map(String::as_str).collect::<Vec<_>>(), Some(2), 0, 0);
    let p2 = Package::with(&pkg.root, pkg.game_dir.as_deref(), &pkg.data);
    let got = match r {
        1 => {
            let Some(z) = zip.map(|z| z.path).or_else(|| pick_zip(&tr("A Mangrove build (zip)"))) else { return };
            run_progress(owner, &tr("Unpacking"), move |say, _| {
                say(&tr("Unpacking the build into the library..."));
                setup::install_zip(&p2, &z)
            })
        }
        2 => run_progress(owner, &tr("Downloading the newest build"), move |say, cancel| {
            say(&tr("Asking GitHub for Mangrove's releases..."));
            let list = github::releases(false)?;
            let newest = list.iter().filter(|r| !r.prerelease && r.zip().is_some()).max_by_key(|r| r.build().unwrap_or(0)).cloned().ok_or_else(|| tr("No release with a build was found."))?;
            let name = newest.name.clone();
            setup::install_release(&p2, &newest, &mut |d, t| say(&pct(&name, d, t)), cancel)
        }),
        _ => None,
    };
    match got {
        Some(Ok(folder)) => offer_to_choose(owner, pkg, &folder),
        Some(Err(e)) => Dialog::info(owner, &tr("Couldn't get the build"), &e),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_text_is_a_percentage() {
        assert_eq!(pct("build 5", 25, 100), "Downloading build 5... 25%");
        assert_eq!(pct("x", 1, 0), "Downloading x... 0%");
    }

    #[test]
    fn progress_popup_ends_when_the_work_does() {
        let mut p = Progress::new(1.0, "t", |say, _| {
            say("working");
            Ok(PathBuf::from("done"))
        });
        let mut host = Host { hwnd: Default::default(), closing: false, redraw: false };
        for _ in 0..200 {
            p.tick(&mut host);
            if host.closing {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(host.closing);
        assert_eq!(p.result, Some(Ok(PathBuf::from("done"))));
    }
}

pub fn unused() -> bool {
    measure(1.0, &th().pick("Text Regular", 9.0), "x", 0, ONE).0 > 0
}
