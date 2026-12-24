// Ported from Ignition's Program.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `larp launcher-shot <design> <page> <png>`: the window rendered at 1400x860 into a PNG, nothing shown
//! (the faithfulness check against Ignition's own screenshots).

use std::path::Path;

use super::logic::PlayModel;
use super::main_form::{App, Page};

/// The window size of the original's screenshots, and the zoom the original gives a window that size
/// (`zoom_with_window`: the smaller of the width and height ratios to 1240 x 800, in steps of 5%).
pub fn zoom_for(w: i32, h: i32) -> f32 {
    let z = (w as f32 / 1240.0).min(h as f32 / 800.0).clamp(1.0, 2.5);
    (z * 20.0).round_ties_even() / 20.0
}

pub fn render_png(design: &str, page: &str, out: &Path, game_dir: &Path) -> Result<(), String> {
    // `splash:<ms>`: a frame of the start-up splash; `splash:svg`: its design master
    if let Some(what) = page.strip_prefix("splash:") {
        return super::splash::shot(what, out);
    }
    super::design::force(design, None);
    let ini = super::package::read_ini(&super::package::launcher_ini());
    super::lang::load(ini.get("language").map_or("en", String::as_str));
    // the popups that are windows of their own (survey, builds, changelog, dialog, update) as pictures
    if let Some(bmp) = dialog_picture(page) {
        return save_bitmap(&bmp, out);
    }
    // `mods:open`, `saves:window` ...: the page, then what is done on it (see `PageView::script`; `dialog`,
    // `accounts` and `account-edit` open the popups); `reshade` is the Mods page's ReShade sub-page
    let page = if page == "reshade" { "mods:reshade-preview" } else { page };
    // `fly:<ms>`: the Play page with the splash's M that far into its flight to the logo
    let fly_ms = page.strip_prefix("fly:").map(|v| v.parse::<f32>().map_err(|_| format!("fly:{v}: a time in milliseconds"))).transpose()?;
    let page = if fly_ms.is_some() { "play" } else { page };
    let (page, steps) = page.split_once(':').unwrap_or((page, ""));
    let controls = page == "controls" || page == "controls-controller";
    let controller = page == "controls-controller";
    let page = if controls { "settings" } else { page };
    let page = Page::from_slug(page).ok_or_else(|| format!("no page {page}: play, mods, saves, settings, controls, log, crash, best, folders, reports, reshade, builds, survey, changelog, update or dialog"))?;
    let sample = sample_package();
    super::mods_kit::set_package(Some(sample.clone()));
    super::mods_kit::set_game_running(Some(false));
    // LARP_SHOT_SIZE=WxH: another window size (the splash fly-in checks at a smaller or larger window)
    let (w, h) = super::splash::shot_size().unwrap_or((1400, 860));
    let mut app = App::new(PlayModel::read(game_dir, false), 96.0 * zoom_for(w, h));
    app.width = w;
    app.height = h;
    app.sidebar.width = app.s(278.0);
    app.sidebar.height = h;
    // the art, decoded here (the window does it in the background)
    let files = super::art::backgrounds();
    let pick = files.iter().find(|f| f.file_name().is_some_and(|n| n == "background.jpg")).or(files.first()).cloned();
    if let Some(p) = pick {
        if let Some(img) = super::art::decode(&p, 2600) {
            app.hero.set_picture(Some(std::rc::Rc::new(img)), Some(p));
        }
    }
    if let Some(img) = super::art::decode(&super::art::vi_logo(), 256) {
        app.sidebar.logo = Some(std::rc::Rc::new(img));
    }
    app.sidebar.thumb = app.hero.picture.clone();
    // the Rafa design's "On your card" (the PC scan and history), read here instead of in the background
    if let Some(r) = app.rafa.as_mut() {
        r.read_now();
    }
    if app.shelled() && app.rafa.is_none() {
        let n = app.ids.tiles.len();
        for (i, id) in app.ids.tiles.clone().into_iter().enumerate() {
            if files.is_empty() {
                break;
            }
            if let Some(img) = super::art::decode(&files[i * files.len() / n], 900) {
                let showcase = app.shell() == "showcase";
                if let super::controls::Kind::Tile(d) = &mut app.ctl[id].kind {
                    d.source = Some(std::rc::Rc::new(img));
                    d.zoom = if files.len() >= n { 1.15 } else if showcase { 2.2 } else { 1.5 };
                }
            }
        }
    }
    app.show_page(page);
    // the Rafa design's Shaders row: no count is run for a picture (`play:compile=left` ... below)
    crate::compile::show_as(crate::compile::State::Done);
    for step in steps.split(',').filter(|s| !s.is_empty() && !controls) {
        match step {
            // `compile=done|left|changed|first|running|stopping`: the Shaders row in that state
            // `bench=idle|confirm|running|done|busy|failed`: the Benchmark row in that state
            s if s.starts_with("bench=") => crate::bench::show_as(match &s[6..] {
                "confirm" => crate::bench::State::Confirm,
                "running" => crate::bench::State::Running { pass: 3, of: 6 },
                "done" => crate::bench::State::Done { fps: 41.5, p99_ms: 28.5, busy: false },
                "busy" => crate::bench::State::Done { fps: 39.2, p99_ms: 37.8, busy: true },
                "failed" => crate::bench::State::Failed("Pass 1: phase duration outside the 1 s tolerance".to_owned()),
                _ => crate::bench::State::Idle { installed: false },
            }),
            s if s.starts_with("compile=") => crate::compile::show_as(match &s[8..] {
                "left" => crate::compile::State::Left { left: 1_204, changed: false },
                "changed" => crate::compile::State::Left { left: 83_579, changed: true },
                "first" => crate::compile::State::PlayFirst,
                "running" => crate::compile::State::Running { made: 35_120, of: 83_579 },
                "stopping" => crate::compile::State::Stopping,
                _ => crate::compile::State::Done,
            }),
            "accounts" => super::mods_kit::open(Box::new(super::accounts_window::AccountsWindow::new())),
            "account-edit" => super::mods_kit::open(Box::new(super::accounts_window::AccountEdit::new(None, Box::new(|| {})))),
            "message" => super::mods_kit::message("Mangrove", "Stop the game first. Mods can only change while it isn't running."),
            // the Rafa design's CONFIGURE dialog (`play:configure`)
            "configure" => super::mods_kit::open(Box::new(super::rafa_configure::Configure::new(sample.clone()))),
            cmd => {
                if let Some((_, v)) = app.page_views.iter_mut().find(|(p, _)| *p == page) {
                    v.script(cmd);
                }
            }
        }
    }
    if page == Page::Settings {
        // LARP_SHOT_SCROLL=<group title> scrolls the card to that group (Game, Graphics, Launcher...)
        let mut sp = super::settings_page::SettingsPage::new();
        super::page::PageView::script(&mut sp, &format!("play-dir:{}", app.model.game_dir));
        if let Ok(g) = std::env::var("LARP_SHOT_SCROLL") {
            sp.scroll_to(&g);
        }
        app.page_views.retain(|(p, _)| *p != Page::Settings);
        app.page_views.push((Page::Settings, Box::new(sp)));
    }
    if controls {
        // `controls:unfold,pick:OnFoot.X:1,mods:shift,down:X ...`: see `ControlsWindow::script`
        let mut cw = super::controls_window::ControlsWindow::with_package(sample.clone());
        cw.show_tab(controller);
        for step in steps.split(',').filter(|s| !s.is_empty()) {
            cw.script(&step.replace('=', ":"));
        }
        super::mods_kit::open(Box::new(cw));
    }
    for c in &mut app.ctl {
        c.slide = None;
        c.hover.set(false);
        // the page's tab as it ends up marked, not at the start of its fade
        c.sel.finish();
    }
    // LARP_SHOT_LANG=open: the Rafa design's language menu open
    if std::env::var_os("LARP_SHOT_LANG").is_some() {
        if let Some(r) = app.rafa.as_mut() {
            r.open_language_menu();
        }
    }
    super::mark::watch();
    let over = super::window::shot_console_popup(&mut app);
    let buf = super::window::render(&mut app);
    if let Some(draw) = over {
        draw(buf);
    }
    let logo = super::mark::seen().map(|r| [r.x, r.y, r.w, r.h]);
    if let Some(ms) = fly_ms {
        return super::splash::fly_shot(w, h, buf.bits(), logo, ms, out);
    }
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in buf.bits().chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    let pm = tiny_skia::Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(w as u32, h as u32).ok_or("size")?).ok_or("pixmap")?;
    if let Some(d) = out.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    pm.save_png(out).map_err(|e| e.to_string())
}

/// A package in a temp folder with two saves (the screenshots and tests never touch the real saves).
fn sample_package() -> crate::ui_logic::Package {
    let root = std::env::temp_dir().join(format!("mangrove-shot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let pkg = crate::ui_logic::Package::with(&root, None, &root.join("data"));
    let _ = std::fs::create_dir_all(&root);
    let _ = std::fs::write(pkg.options_ini(), "console = x\nmods_off = SampleTrainer.asi\n");
    // the Mods page's mods folder: made-up files (nothing of this PC), one off, one as a catalogue mod installs
    if let Ok(m) = crate::ui_logic::mods::ensure_folder(&root) {
        let _ = std::fs::write(m.join("SampleTrainer.asi"), b"sample");
        let _ = std::fs::write(m.join("SampleMenu.dll"), b"sample");
        let _ = std::fs::create_dir_all(m.join("gta-vi-spotify-radio"));
        let _ = std::fs::write(m.join("gta-vi-spotify-radio").join("vi_radio.asi"), b"sample");
    }
    for (slot, mission, pct) in [("SARC0001", "Mission 3: The bank", 31.0f32), ("SARC0002", "Free roam", 100.0)] {
        let folder = pkg.saves_dir().join(crate::ui_logic::saves::folder_name_of(slot));
        let v = folder.join("v1");
        let _ = std::fs::create_dir_all(&v);
        let mut b = vec![0u8; 0x200];
        b[..4].copy_from_slice(b"ASAV");
        for (i, c) in mission.encode_utf16().enumerate() {
            b[0x28 + i * 2..0x2A + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        b[0x158..0x15C].copy_from_slice(&pct.to_le_bytes());
        let _ = std::fs::write(v.join("0"), b);
        let _ = std::fs::write(v.join("manifest"), crate::play::launcher::saves::manifest(slot, mission, &["0".to_owned()]));
    }
    pkg
}

fn save_bitmap(bmp: &super::gdi::GdiBitmap, out: &Path) -> Result<(), String> {
    let (w, h) = (bmp.width, bmp.height);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in bmp.bits().chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    let pm = tiny_skia::Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(w as u32, h as u32).ok_or("size")?).ok_or("pixmap")?;
    if let Some(d) = out.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    pm.save_png(out).map_err(|e| e.to_string())
}

fn made_up_build(n: &str, commit: &str, chosen: bool, running: bool, dir: &str) -> crate::builds::Build {
    use crate::builds::{Build, Known, Origin};
    Build { exe: format!("C:\\builds\\{dir}\\mangrove.exe").into(), dir: format!("C:\\builds\\{dir}").into(), build: n.into(), commit: commit.into(), known: Known::Marker, origin: Origin::Added, modified: "2026-12-11T05:28:00Z".into(), size: 5_400_000, chosen, running }
}

/// The popups as pictures (made-up numbers; nothing from this PC): survey, builds, changelog, dialog.
fn dialog_picture(page: &str) -> Option<super::gdi::GdiBitmap> {
    use crate::history::{Agg, BuildStats};
    use crate::ui_logic::github::Release;
    match page {
        "survey" => Some(super::survey_dialog::picture(false)),
        "update" => {
            let body = "Mangrove build 35 is out (96 MB). You run build 34.\n\nMangrove doesn't replace anything by itself: the download goes into your library and you choose when to use it.";
            let mut d = super::dialog::Dialog::new(super::dialog::scale_for(None), "Build 35 is out", body, &["Not now", "Download"], None, 0, 0);
            Some(super::dialog::render(&mut d))
        }
        "setup" => {
            let body = super::update_ui::first_start_body("C:\\Users\\you\\AppData\\Local\\mangrove\\builds", Some("mangrove-build35.zip"));
            let buttons: Vec<String> = super::update_ui::FIRST_START_BUTTONS.map(super::lang::t).to_vec();
            let mut d = super::dialog::Dialog::new(super::dialog::scale_for(None), "Get a build", &body, &buttons.iter().map(String::as_str).collect::<Vec<_>>(), Some(2), 0, 0);
            Some(super::dialog::render(&mut d))
        }
        "dialog" => {
            let mut d = super::dialog::Dialog::new(super::dialog::scale_for(None), "Uninstall ReShade?", "Mangrove moves ReShade, its settings, effects and looks out of mangrove-run to the Recycle Bin. The game starts without it.", &["Cancel", "Uninstall"], None, 0, 0);
            Some(super::dialog::render(&mut d))
        }
        "builds" => {
            let agg = |s: usize, h: f64, fps: f64, ms: f64, cr: usize, rating: f64| Agg { sessions: s, played: s, hours: h, median_fps: Some(fps), median_ms: Some(ms), long_pm: Some(6.5), crashes: cr, rated: s / 2, rating: Some(rating), problems: vec![("flicker".into(), 2), ("popin".into(), 1)], ..Default::default() };
            let stats = vec![
                BuildStats { build: "34".into(), commit: "e0b6e2d".into(), all: agg(14, 9.3, 42.0, 23.8, 0, 4.2), groups: Vec::new() },
                BuildStats { build: "33".into(), commit: "cafe123".into(), all: agg(6, 2.1, 32.1, 31.2, 1, 3.4), groups: Vec::new() },
            ];
            let builds = vec![made_up_build("34", "e0b6e2d", true, false, "mangrove-build34"), made_up_build("33", "cafe123", false, false, "mangrove-build33"), made_up_build("30", "abc0001", false, false, "mangrove-build30")];
            let rel = |tag: &str| Release { tag: tag.into(), name: format!("Mangrove {tag}"), body: String::new(), published: "2026-12-11T01:00:00Z".into(), prerelease: false, html_url: String::new(), assets: Vec::new() };
            Some(super::build_chooser::picture(builds, stats, vec![rel("build35"), rel("build34")]))
        }
        "changelog" => {
            let r = |tag: &str, day: &str, body: &str| Release { tag: tag.into(), name: format!("Build {}", &tag[5..]), body: body.into(), published: format!("{day}T10:00:00Z"), prerelease: false, html_url: String::new(), assets: Vec::new() };
            let rs = vec![
                r("build35", "2026-12-11", "## Fixed\n- The **Log** tab follows the end of play.log\n- Crash look-up reads [crashes.log](https://example.com)\n## Install\n- unzip it\n## Added\n- A builds page with numbers from your own play"),
                r("build34", "2026-12-09", "## Fixed\n- Shadows no longer blink in the first cutscene\n- Fewer long frames while walking"),
            ];
            Some(super::changelog::picture(&rs, 34))
        }
        _ => None,
    }
}
