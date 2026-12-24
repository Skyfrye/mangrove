// Window design ported from Launcher do Rafa by RParagon (https://github.com/RParagon/Launcher-do-rafa, commit
// 1ec9ac0: LauncherDoRafa/MainWindow.axaml and its MainWindow.*.cs partials), MIT License
// (licenses/LAUNCHER-DO-RAFA-MIT.txt). Redrawn with Mangrove's own GDI+ kit; none of its art, logos or fonts.
//! The Rafa design (launcher.ini `design = rafa`, the default): Launcher do Rafa's window with only Mangrove on
//! it. A dark sidebar on the left (the mark, Library = the Mangrove page, Saves, Folders, Reports, Mods, the
//! help pages, Settings and the version, a collapse button), a thin top bar (the account and the language
//! pill beside the window buttons) and the page: on Library the hero card (the art Mangrove already fetches,
//! the card's features as pills, the big title, PLAY, the mod-menu switch, CONFIGURE and the status line) over
//! three cards (What's new, On your card, and the rows Game folder / Mangrove build / Controls); any other
//! page sits in one rounded card with a pink title and a close cross, its body drawn by the page's own view.
//!
//! Left out of the original on purpose: the multi-port library and its downloads, online counters, stars,
//! donations, rankings, community, the AI helper, co-op, error reports to its server and its updater (see
//! `ui/README.md`). The window holds no state of its own beyond hover and the collapse: every action goes to
//! the same code the other designs use (`mods_kit::signal` for the windows of their own, the page views,
//! `ui_logic` for the files).

use std::rc::Rc;

use super::controls::Canvas;
use super::gdi::FontSpec;
use super::gdip::{Color, Fill, Image, Pen, Rect, RectF};
use super::lang;
use super::main_form::{App, Page};
use super::mods_kit::{self, CENTER, Job, LINE, LINE_V};
use super::page::{Cursor, PageEvent};
use super::theme::{rounded_exact, th};
use crate::ui_logic::{Package, hardware, modes};

// ---------------------------------------------------------------------------------------------------------
// The original's colours (MainWindow.axaml), over its window colour #0B0912
// ---------------------------------------------------------------------------------------------------------

pub const PINK: Color = Color::rgb(0xFF, 0x2A, 0x6D);
pub const ORANGE: Color = Color::rgb(0xFF, 0x8F, 0x3D);
const PINK_HOVER: Color = Color::rgb(0xFF, 0x4F, 0x88);
const ORANGE_HOVER: Color = Color::rgb(0xFF, 0xAA, 0x5C);
/// Links and the selected things' text (`Button.link`).
pub const PINK_TEXT: Color = Color::rgb(0xFF, 0x7A, 0xA2);
/// The spaced capitals over a card (`NOVIDADES`, `NA SUA PLACA`).
pub const KICKER: Color = Color::rgb(0xFF, 0x6A, 0x95);
const BODY: Color = Color::rgb(0xC9, 0xC1, 0xD6);
const MUTED: Color = Color::rgb(0x9A, 0x93, 0xAB);
const NAV: Color = Color::rgb(0xA6, 0x9B, 0xB3);
const NAV_SELECTED: Color = Color::rgb(0x22, 0x1B, 0x2E);
const NAV_HOVER: Color = Color::argb(0x14, 255, 255, 255);
const SECTION: Color = Color::rgb(0x5E, 0x56, 0x6E);
pub const GOOD: Color = Color::rgb(0x3D, 0xDC, 0x97);
pub const WARN: Color = Color::rgb(0xFF, 0xD1, 0x66);
pub const BAD: Color = Color::rgb(0xFF, 0x5C, 0x5C);
pub const WINDOW: Color = Color::rgb(0x0B, 0x09, 0x12);
const SIDEBAR: Color = Color::rgb(0x09, 0x07, 0x0D);
/// The cards (`#B80E0A14`), a little lighter so the 1 px line is not all that sets them apart.
pub const CARD: Color = Color::rgb(0x10, 0x0C, 0x18);
pub const CARD_LINE: Color = Color::rgb(0x26, 0x20, 0x30);
const GHOST: Color = Color::argb(0x14, 255, 255, 255);
const GHOST_HOVER: Color = Color::argb(0x26, 255, 255, 255);
const GHOST_LINE: Color = Color::argb(0x33, 255, 255, 255);
const HEROBTN: Color = Color::argb(0x1F, 255, 255, 255);
const HEROBTN_LINE: Color = Color::argb(0x38, 255, 255, 255);

// ---------------------------------------------------------------------------------------------------------
// Sizes (the original's dips times 1.36: its 980 x 580 window drawn in Mangrove's 1240 x 800)
// ---------------------------------------------------------------------------------------------------------

const SIDE_W: f32 = 214.0;
const SIDE_W_SHUT: f32 = 66.0;
const TOP_H: f32 = 52.0;
const MARGIN: f32 = 40.0;
const CARDS_H: f32 = 206.0;
const GAP: f32 = 14.0;

/// What a point of the window is (the parts the shell draws itself).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Nav(Page),
    Collapse,
    Version,
    Language,
    /// One of the language menu's languages (`lang::LANGUAGES`).
    LangItem(usize),
    /// The language menu between its rows (nothing).
    LangMenu,
    Play,
    ModMenu,
    Configure,
    Change,
    Versions,
    Keys,
    /// The Shaders row's COMPILE / STOP (`crate::compile`).
    Compile,
    /// The Benchmark row's RUN / STOP (`crate::bench`).
    Bench,
    Changelog,
    /// WHAT EACH MODE SETS: the Best settings page.
    Best,
    /// One of the graphics modes (`modes::ALL`).
    Mode(usize),
    CloseCard,
}

/// The sidebar's rows: the page, its Segoe MDL2 glyph and its label.
const NAV_TOP: [(Page, &str, &str); 5] = [(Page::Play, "\u{E80F}", "Library"), (Page::Saves, "\u{E74E}", "Saves"), (Page::Folders, "\u{E8B7}", "Folders"), (Page::Reports, "\u{E9D2}", "Reports"), (Page::Mods, "\u{EA86}", "Mods")];
const NAV_HELP: [(Page, &str, &str); 2] = [(Page::Log, "\u{E8A5}", "Log"), (Page::Crash, "\u{E7BA}", "Crash help")];

/// What the "On your card" card says, read off the window's thread (the PC scan and the play history).
#[derive(Clone, Debug, Default)]
pub struct OnCard {
    pub card: String,
    pub class: Option<String>,
    /// The features of this card Mangrove uses, as the hero's pills.
    pub pills: Vec<String>,
    /// The player's own runs on this PC: sessions, median fps, crashes.
    pub runs: Option<(usize, Option<f64>, usize)>,
    /// The controllers connected (XInput, then SDL's gamepads).
    pub controllers: Vec<String>,
    /// The PC scan the graphics modes are worked out from.
    pub scan: crate::pcscan::Scan,
    /// The card in a few words for the Graphics card ("RTX 5080 · 16 GB").
    pub card_short: String,
    /// The modes' plans for this PC, in `modes::ALL`'s order.
    pub plans: Vec<modes::Plan>,
    /// The mode the files hold now (`None`: Custom).
    pub mode_now: Option<modes::Mode>,
}

/// A card's name without the vendor's words, and its memory: "RTX 5080 · 16 GB".
pub fn short_card(scan: &crate::pcscan::Scan) -> String {
    let Some(c) = scan.card.as_ref() else { return String::new() };
    let mut n = c.name.clone();
    for w in ["NVIDIA ", "GeForce ", "AMD ", "Radeon(TM) ", "Intel(R) ", "Laptop GPU", "(TM)", "(R)"] {
        n = n.replace(w, "");
    }
    let n = n.split_whitespace().collect::<Vec<_>>().join(" ");
    if c.own_mb == 0 { n } else { format!("{n} · {} GB", (c.own_mb as f64 / 1024.0).round() as u64) }
}

impl OnCard {
    pub fn read(bin: &std::path::Path) -> OnCard {
        let scan = crate::pcscan::scan();
        let cards = hardware::cards(&scan);
        let card = hardware::main_card(&cards);
        let mut pills = Vec::new();
        if let Some(c) = card {
            pills.push(if c.rtx { "NVIDIA RTX".to_owned() } else if c.nvidia { "NVIDIA".to_owned() } else if c.amd { "AMD Radeon".to_owned() } else if c.intel { "Intel Arc".to_owned() } else { "DirectX 12".to_owned() });
        }
        // Mangrove draws its lights with ray tracing on the RT cores; then the upscalers and frame generation
        // this card and the package's files have (the original's "DLSS", "Frame Gen")
        if card.is_some_and(|c| c.rtx) {
            pills.push("Ray tracing".to_owned());
        }
        let features = hardware::larp_features(card, bin);
        let yes = |name: &str| features.iter().any(|f| f.yes && f.name == name);
        if yes("DLSS upscaling") {
            pills.push("DLSS".to_owned());
        }
        if yes("DLSS frame generation") || yes("FSR frame generation") {
            pills.push("Frame Gen".to_owned());
        }
        if yes("FSR upscaling") {
            pills.push("FSR".to_owned());
        }
        pills.truncate(4);
        let records = crate::history::load();
        let runs = (!records.is_empty()).then(|| {
            let mut fps: Vec<f64> = records.iter().filter(|r| r.fps > 0.0).map(|r| r.fps).collect();
            fps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median = (!fps.is_empty()).then(|| fps[fps.len() / 2]);
            let crashes = records.iter().filter(|r| matches!(r.end, crate::history::End::Crash | crate::history::End::Removed)).count();
            (records.len(), median, crashes)
        });
        let controllers = crate::play::controllers(bin);
        OnCard { card: card.map_or_else(|| lang::t("not found"), hardware::Card::shown), class: crate::ui_logic::best::class_of(scan.card_mb()).map(|i| crate::ui_logic::best::CLASSES[i].label.to_owned()), pills, runs, controllers, card_short: short_card(&scan), plans: modes::plans(&scan), mode_now: modes::current(&mods_kit::package(), &scan), scan }
    }
}

/// The "What's new" card: the notes of the build in use (or the newest) from the release list Mangrove keeps
/// after the changelog or the update check looked (`ui_logic::github`); nothing is fetched for it.
#[derive(Clone, Debug, Default)]
pub struct News {
    pub title: String,
    /// The notes are of the build in use (else the newest kept, of another build: "BUILD 54 NOTES").
    pub mine: bool,
    pub date: String,
    pub points: Vec<String>,
}

impl News {
    pub fn read() -> News {
        let releases = crate::ui_logic::github::cached_releases();
        let mine = option_env!("MANGROVE_BUILD").unwrap_or("").trim().to_owned();
        let pick = releases.iter().filter(|r| !r.prerelease).find(|r| !mine.is_empty() && r.tag.chars().filter(char::is_ascii_digit).collect::<String>() == mine).or_else(|| releases.iter().find(|r| !r.prerelease));
        match pick {
            Some(r) => {
                let name = if r.name.trim().is_empty() { r.tag.as_str() } else { r.name.trim() };
                let title = name.strip_prefix("Mangrove ").unwrap_or(name).to_owned();
                let mine_ = !mine.is_empty() && r.tag.chars().filter(char::is_ascii_digit).collect::<String>() == mine;
                News { title, mine: mine_, date: r.published.split('T').next().unwrap_or("").to_owned(), points: news_points(&r.body) }
            }
            None => News { title: crate::summary::build_stamp(), mine: true, date: String::new(), points: vec![lang::t("Open the changelog to read what changed in each build.")] },
        }
    }
}

/// The notes' top-level bullets, each to its first sentence (the card has a line for each); the install
/// steps are left out. With no bullets, the first sentence of the notes.
pub fn news_points(body: &str) -> Vec<String> {
    let first_sentence = |t: &str| -> String {
        let t = super::changelog::plain(t.trim());
        let t = match t.find(". ") {
            Some(i) if i > 12 => t[..=i].to_owned(),
            _ => t,
        };
        // a bullet that leads into its own list ("Crashes from freed memory:") ends without the colon
        t.trim_end_matches([':', ';']).to_owned()
    };
    let mut points = Vec::new();
    let mut skip = false;
    let mut opening = None;
    for line in body.lines() {
        let l = line.trim_end();
        if let Some(h) = l.trim_start().strip_prefix('#') {
            let h = h.trim_start_matches('#').trim().to_ascii_lowercase();
            skip = h.contains("how to") || h.contains("install") || h.contains("notes");
            continue;
        }
        if skip || l.trim().is_empty() {
            continue;
        }
        if let Some(p) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
            let p = first_sentence(p);
            if p.split_whitespace().count() >= 3 {
                points.push(p);
            }
        } else if opening.is_none() && !l.starts_with(' ') && !l.starts_with("**") {
            opening = Some(first_sentence(l));
        }
        if points.len() >= 6 {
            break;
        }
    }
    if points.is_empty() {
        points.extend(opening);
    }
    points
}

pub struct Rafa {
    pub collapsed: bool,
    hits: Vec<(Rect, Hit)>,
    hot: Option<Hit>,
    press: Option<Hit>,
    on_card: Option<OnCard>,
    job: Option<Job<OnCard>>,
    news: News,
    /// The mod-menu switch's state, read from options.ini at most twice a second (it is painted often).
    menu: Option<(std::time::Instant, MenuState, Vec<String>)>,
    /// The shader compile's state as last painted (`crate::compile::changes`).
    compile_seen: u64,
    /// The benchmark's state as last painted (`crate::bench::changes`).
    bench_seen: u64,
    /// A graphics mode's result for the status line, said for a few seconds.
    best_said: Option<(std::time::Instant, Color, String)>,
    /// When the mode the files hold was last read (CONFIGURE, Settings and F10 change the files).
    mode_read: Option<std::time::Instant>,
    /// The language pill's menu is open.
    lang_open: bool,
    k: f32,
}

impl Rafa {
    pub fn new() -> Rafa {
        Rafa { collapsed: false, hits: Vec::new(), hot: None, press: None, on_card: None, job: None, news: News::read(), menu: None, compile_seen: u64::MAX, bench_seen: u64::MAX, best_said: None, mode_read: None, lang_open: false, k: 1.0 }
    }

    /// The PC scan and the history now, on this thread (the screenshot command).
    pub fn read_now(&mut self) {
        self.on_card = Some(OnCard::read(&mods_kit::package().bin_dir()));
    }

    fn s(&self, v: f32) -> i32 {
        (v * self.k).round() as i32
    }

    pub fn side_w(&self, k: f32) -> i32 {
        ((if self.collapsed { SIDE_W_SHUT } else { SIDE_W }) * k).round() as i32
    }

    pub fn top_h(k: f32) -> i32 {
        (TOP_H * k).round() as i32
    }

    /// The card a page other than Library sits in.
    pub fn card_rect(&self, k: f32, w: i32, h: i32) -> Rect {
        let s = |v: f32| (v * k).round() as i32;
        let x = self.side_w(k) + s(MARGIN) - s(8.0);
        let y = Self::top_h(k) + s(6.0);
        Rect::new(x, y, (w - x - s(MARGIN) + s(8.0)).max(s(200.0)), (h - y - s(26.0)).max(s(200.0)))
    }

    /// The page's body inside its card, in the card's own pixels (under the pink title).
    pub fn body_in_card(k: f32, card: Rect) -> Rect {
        let s = |v: f32| (v * k).round() as i32;
        Rect::new(s(30.0), s(72.0), card.w - s(60.0), card.h - s(72.0) - s(22.0))
    }

    /// The account button's place (a control of the window) and the language pill's, in the top bar.
    pub fn top_right(k: f32, close_left: i32) -> (Rect, Rect) {
        let s = |v: f32| (v * k).round() as i32;
        let ph = s(32.0);
        let y = (Self::top_h(k) - ph) / 2;
        let pill = Rect::new(close_left - s(130.0) - s(14.0), y, s(130.0) - s(40.0), ph);
        let account = Rect::new(pill.right() + s(6.0), y, ph, ph);
        (account, pill)
    }

    fn hit_at(&self, x: i32, y: i32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    /// Whether a point is one of the shell's buttons (the window does not drag the window from it).
    pub fn hot_at(&self, x: i32, y: i32) -> bool {
        self.hit_at(x, y).is_some()
    }

    /// The background work of the page: true when the page should be painted again.
    pub fn poll(&mut self) -> bool {
        if self.on_card.is_none() && self.job.is_none() {
            let bin = mods_kit::package().bin_dir();
            self.job = Some(Job::spawn(move || OnCard::read(&bin)));
        }
        if let Some(r) = self.job.as_ref().and_then(Job::take) {
            self.on_card = Some(r);
            self.job = None;
            return true;
        }
        // the Shaders row: a count's answer, a compile's progress
        crate::compile::changes() != self.compile_seen || crate::bench::changes() != self.bench_seen
    }

    // -----------------------------------------------------------------------------------------------------
    // Painting
    // -----------------------------------------------------------------------------------------------------

    pub fn paint(&mut self, app: &mut App, c: &Canvas, w: i32, h: i32) {
        self.k = c.k;
        self.hits.clear();
        let g = c.g;
        g.smooth(true);
        g.fill_rect(RectF::new(0.0, 0.0, w as f32, h as f32), WINDOW);
        self.paint_sidebar(app, c, h);
        self.paint_top(app, c, w);
        if app.page == Page::Play {
            self.paint_library(app, c, w, h);
        } else {
            self.paint_card(app, c, w, h);
        }
        if self.lang_open {
            self.paint_lang_menu(app, c);
        }
        // the window's rim (`RootFrame`: #40FF6B9D)
        if !app.maximized {
            g.draw_path(&rounded_exact(RectF::new(0.5, 0.5, w as f32 - 1.0, h as f32 - 1.0), 2.0), Pen::new(Color::argb(0x40, 0xFF, 0x6B, 0x9D), 1.0));
        }
    }

    fn hot(&self, h: Hit) -> bool {
        self.hot == Some(h)
    }

    fn paint_sidebar(&mut self, app: &App, c: &Canvas, h: i32) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let sw = self.side_w(k);
        let s = |v: f32| (v * k).round() as i32;
        g.fill_rect(RectF::new(0.0, 0.0, sw as f32, h as f32), SIDEBAR);
        g.fill_rect(RectF::new((sw - 1) as f32, 0.0, 1.0, h as f32), Color::argb(0x10, 255, 255, 255));
        let pad = s(12.0);
        // the mark and the name (the original's logo: an icon and the name in its gradient)
        let mark = RectF::new(s(16.0) as f32, s(14.0) as f32, s(34.0) as f32, s(34.0) as f32);
        super::mark::draw(g, mark, 1.0);
        if !self.collapsed {
            let f = FontSpec::new("Impact", 17.0, false);
            let r = Rect::new(s(58.0), s(16.0), sw - s(66.0), s(30.0));
            gradient_text(c, "MANGROVE", &f, r, PINK, ORANGE);
        }
        let row_h = s(34.0);
        let mut y = s(66.0);
        let rows: Vec<(Page, &str, &str)> = NAV_TOP.to_vec();
        for (page, glyph, label) in rows {
            self.nav_row(c, Rect::new(pad, y, sw - 2 * pad, row_h), page, glyph, &lang::t(label), app.page == page);
            y += row_h + s(3.0);
        }
        y += s(16.0);
        if !self.collapsed {
            c.draw_spaced(&lang::t("HELP").to_uppercase(), &t.pick("Text Bold", 7.5), Rect::new(pad + s(10.0), y, c.spaced_width(&lang::t("HELP").to_uppercase(), &t.pick("Text Bold", 7.5), 2.2 * k), s(14.0)), SECTION, 2.2 * k);
        } else {
            g.fill_rect(RectF::new((pad + s(8.0)) as f32, (y + s(6.0)) as f32, (sw - 2 * pad - s(16.0)) as f32, 1.0), Color::argb(0x18, 255, 255, 255));
        }
        y += s(22.0);
        for (page, glyph, label) in NAV_HELP {
            self.nav_row(c, Rect::new(pad, y, sw - 2 * pad, row_h), page, glyph, &lang::t(label), app.page == page);
            y += row_h + s(3.0);
        }
        // the foot: Settings, the version and the collapse button
        let foot = h - s(14.0) - s(24.0);
        self.nav_row(c, Rect::new(pad, foot - s(8.0) - row_h, sw - 2 * pad, row_h), Page::Settings, "\u{E713}", &lang::t("Settings"), app.page == Page::Settings);
        if !self.collapsed {
            let ver = option_env!("MANGROVE_BUILD").map_or_else(|| format!("v{}", env!("CARGO_PKG_VERSION")), |b| format!("build {b}"));
            let f = t.pick("Text Regular", 8.25);
            let vw = c.measure(&ver, &f, 0, LINE).0;
            let vr = Rect::new(pad + s(4.0), foot, vw, s(24.0));
            c.text(&ver, &f, vr, if self.hot(Hit::Version) { PINK_TEXT } else { MUTED }, LINE_V);
            self.hits.push((vr, Hit::Version));
        }
        let tr = Rect::new(sw - pad - s(30.0), foot, s(30.0), s(24.0));
        if self.hot(Hit::Collapse) {
            g.fill_path(&rounded_exact(tr.f(), s(6.0) as f32), NAV_HOVER);
        }
        let (cx, cy) = ((tr.x + tr.w / 2) as f32, (tr.y + tr.h / 2) as f32);
        let a = s(4.0) as f32;
        let pen = Pen::new(if self.hot(Hit::Collapse) { Color::WHITE } else { Color::argb(0xCC, 255, 255, 255) }, 1.5 * k);
        let dir = if self.collapsed { -1.0 } else { 1.0 };
        for off in [-a, a] {
            let x0 = cx + off * 0.9;
            g.draw_lines(pen, &[(x0 + a * dir, cy - a * 1.1), (x0 - a * dir * 0.2, cy), (x0 + a * dir, cy + a * 1.1)]);
        }
        self.hits.push((tr, Hit::Collapse));
    }

    fn nav_row(&mut self, c: &Canvas, r: Rect, page: Page, glyph: &str, label: &str, selected: bool) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let hit = Hit::Nav(page);
        let hot = self.hot(hit);
        if selected || hot {
            g.fill_path(&rounded_exact(r.f(), 9.0 * k), if selected { NAV_SELECTED } else { NAV_HOVER });
        }
        let ink = if selected || hot { Color::WHITE } else { NAV };
        let gx = if self.collapsed { r.x + (r.w - s(20.0)) / 2 } else { r.x + s(10.0) };
        c.text(glyph, &t.mdl2(11.0), Rect::new(gx, r.y, s(20.0), r.h), ink, CENTER);
        if !self.collapsed {
            let f = if selected { t.pick("Text Bold", 10.5) } else { t.pick("Text Medium", 10.5) };
            c.text(label, &f, Rect::new(r.x + s(40.0), r.y, r.w - s(44.0), r.h), ink, LINE_V);
        }
        self.hits.push((r, hit));
    }

    fn paint_top(&mut self, app: &App, c: &Canvas, _w: i32) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let close_left = app.ctl[app.ids.min].b.x;
        let (_, pill) = Self::top_right(k, close_left);
        // the pill (`#A80B0810`, a hairline): the language, as the original's globe and "PT"
        let hot = self.hot(Hit::Language);
        let path = rounded_exact(pill.f(), pill.h as f32 / 2.0);
        g.fill_path(&path, if hot { Color::rgb(0x1E, 0x18, 0x28) } else { Color::rgb(0x10, 0x0D, 0x17) });
        g.draw_path(&path, Pen::new(if hot { PINK } else { Color::argb(0x20, 255, 255, 255) }, 1.0));
        let code = lang::code().to_uppercase();
        let code = if code.len() > 3 || code.is_empty() { "EN".to_owned() } else { code };
        c.text("\u{E774}", &t.mdl2(11.0), Rect::new(pill.x + s(14.0), pill.y, s(18.0), pill.h), Color::argb(0xDD, 255, 255, 255), CENTER);
        c.text(&code, &t.pick("Text Bold", 9.0), Rect::new(pill.x + s(38.0), pill.y, pill.w - s(44.0), pill.h), Color::argb(0xDD, 255, 255, 255), LINE_V);
        self.hits.push((pill, Hit::Language));
    }

    /// The language pill's menu: the languages under the pill, the one in use marked; a pick starts
    /// Mangrove again in it.
    fn paint_lang_menu(&mut self, app: &App, c: &Canvas) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let close_left = app.ctl[app.ids.min].b.x;
        let (_, pill) = Self::top_right(k, close_left);
        let (rh, pad, note_h) = (s(34.0), s(6.0), s(40.0));
        let w = s(230.0);
        let n = lang::LANGUAGES.len() as i32;
        let box_ = Rect::new(pill.right() - w, pill.bottom() + s(8.0), w, pad * 2 + rh * n + note_h);
        // a soft shadow, the card, a hairline
        for i in 1..=4 {
            let o = (i * s(3.0)) as f32;
            let r = RectF::new(box_.x as f32 - o / 2.0, box_.y as f32 - o / 4.0, box_.w as f32 + o, box_.h as f32 + o);
            g.fill_path(&rounded_exact(r, 12.0 * k + o / 2.0), Color::argb(0x0E, 0, 0, 0));
        }
        // the menu's own area takes the clicks between its rows (pushed first: the rows are over it)
        self.hits.push((box_, Hit::LangMenu));
        let card = rounded_exact(box_.f(), 12.0 * k);
        g.fill_path(&card, Color::rgb(0x14, 0x10, 0x1C));
        g.draw_path(&card, Pen::new(Color::argb(0x30, 0xFF, 0x6B, 0x9D), 1.0));
        let now = lang::code();
        for (i, (code, name)) in lang::LANGUAGES.iter().enumerate() {
            let r = Rect::new(box_.x + pad, box_.y + pad + i as i32 * rh, box_.w - 2 * pad, rh);
            let hit = Hit::LangItem(i);
            let on = *code == now;
            if self.hot(hit) || on {
                g.fill_path(&rounded_exact(r.f(), 8.0 * k), Color::argb(if self.hot(hit) { 0x26 } else { 0x14 }, 255, 255, 255));
            }
            if on {
                let bar = RectF::new(r.x as f32 + 4.0 * k, r.y as f32 + 9.0 * k, 3.0 * k, r.h as f32 - 18.0 * k);
                g.fill_path(&rounded_exact(bar, 1.5 * k), Fill::Linear(bar, PINK, ORANGE, 90.0));
            }
            let f = t.pick(if on { "Text Bold" } else { "Text Regular" }, 10.0);
            c.text(name, &f, Rect::new(r.x + s(16.0), r.y, r.w - s(58.0), r.h), if on { Color::WHITE } else { Color::argb(0xD8, 255, 255, 255) }, LINE_V);
            c.text(&code.to_uppercase(), &t.pick("Text Bold", 8.0), Rect::new(r.right() - s(42.0), r.y, s(32.0), r.h), MUTED, mods_kit::LINE_V);
            self.hits.push((r, hit));
        }
        let nr = Rect::new(box_.x + s(16.0), box_.bottom() - note_h - pad / 2, box_.w - s(32.0), note_h);
        c.text(&lang::t("Mangrove starts again in the language you pick."), &t.pick("Text Regular", 8.0), nr, MUTED, mods_kit::WRAP);
    }

    /// Library: the hero card and the three cards under it (port.png of the original).
    fn paint_library(&mut self, app: &mut App, c: &Canvas, w: i32, h: i32) {
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let x0 = self.side_w(k) + s(MARGIN);
        let x1 = w - s(MARGIN);
        let top = Self::top_h(k) + s(6.0);
        let cards_h = s(CARDS_H);
        let bottom = h - s(26.0);
        let hero = Rect::new(x0, top, x1 - x0, (bottom - cards_h - s(GAP) - top).max(s(260.0)));
        self.paint_hero(app, c, hero);
        let cy = hero.bottom() + s(GAP);
        let ch = bottom - cy;
        let total = x1 - x0 - 2 * s(13.0);
        let w1 = total * 28 / 100;
        let w2 = total * 33 / 100;
        let w3 = total - w1 - w2;
        let r1 = Rect::new(x0, cy, w1, ch);
        let r2 = Rect::new(r1.right() + s(13.0), cy, w2, ch);
        let r3 = Rect::new(r2.right() + s(13.0), cy, w3, ch);
        self.paint_news(c, r1);
        self.paint_on_card(c, r2);
        self.paint_rows(app, c, r3);
    }

    fn paint_hero(&mut self, app: &mut App, c: &Canvas, r: Rect) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let radius = 16.0 * k;
        let rf = r.f();
        // the art, cut to the card; the original darkens the left and the bottom where the text sits
        let picture: Option<Rc<Image>> = app.hero.picture.clone();
        match picture.as_deref() {
            Some(img) => {
                let st = g.save();
                g.clip_path(&rounded_exact(rf, radius));
                g.high_quality_images(true);
                super::hero::draw_cover(g, img, r, 0.62);
                g.restore(st);
            }
            None => {
                g.fill_path(&rounded_exact(rf, radius), Fill::Linear(rf, Color::rgb(0x3A, 0x10, 0x3A), Color::rgb(0xC2, 0x4A, 0x3A), 20.0));
            }
        }
        let st = g.save();
        g.clip_path(&rounded_exact(rf, radius));
        let left = RectF::new(rf.x, rf.y, rf.w * 0.62, rf.h);
        g.fill_rect(left, Fill::Linear(left, Color::argb(215, 11, 9, 18), Color::argb(0, 11, 9, 18), 0.0));
        let low = RectF::new(rf.x, rf.y + rf.h * 0.42, rf.w, rf.h * 0.58 + 1.0);
        g.fill_rect(low, Fill::Linear(low, Color::argb(0, 11, 9, 18), Color::argb(235, 11, 9, 18), 90.0));
        g.restore(st);
        g.draw_path(&rounded_exact(rf, radius), Pen::new(Color::argb(0x17, 255, 255, 255), 1.0));

        let pad = s(28.0);
        let ix = r.x + pad;
        let bottom = r.bottom();
        // the status line (`StatusRow`): a dot and a sentence
        let (dot, line) = self.status(app);
        let sy = bottom - s(40.0);
        g.fill_ellipse(RectF::new(ix as f32, (sy + s(5.0)) as f32, s(7.0) as f32, s(7.0) as f32), dot);
        c.text(&line, &t.pick("Text Regular", 10.5), Rect::new(ix + s(16.0), sy, r.w - pad * 2 - s(16.0), s(18.0)), Color::rgb(0xE6, 0xE0, 0xEE), LINE_V);
        // the buttons: PLAY, the mod menu, CONFIGURE (`HeroButtons`)
        let bh = s(54.0);
        let by = sy - s(12.0) - bh;
        let play = Rect::new(ix, by, s(216.0), bh);
        self.paint_play(app, c, play);
        let mods = Rect::new(play.right() + s(12.0), by, s(196.0), bh);
        self.paint_mod_menu(c, mods);
        let conf = Rect::new(mods.right() + s(12.0), by, s(150.0), bh);
        self.hero_button(c, conf, Hit::Configure, "\u{E713}", &lang::t("CONFIGURE"));
        // the right of the buttons: the player's own numbers (the original's "Stable · 94% didn't crash")
        let played = if app.running { lang::t("Playing now") } else if app.model.play_seconds >= 60 { lang::f("Played {0}", &[&super::logic::duration(app.model.play_seconds)]) } else { lang::t("Not played yet") };
        let chip = match &app.model.last_played {
            Some(l) if !app.running => format!("{played}  ·  {l}"),
            _ => played,
        };
        let cf = t.pick("Text Bold", 9.75);
        let cw = c.measure(&chip, &cf, 0, LINE).0 + s(38.0);
        let cr = Rect::new(r.right() - pad - cw, by + (bh - s(30.0)) / 2, cw, s(30.0));
        if cr.x > conf.right() + s(16.0) {
            let path = rounded_exact(cr.f(), cr.h as f32 / 2.0);
            g.fill_path(&path, Color::argb(0xB0, 0x0B, 0x08, 0x10));
            g.draw_path(&path, Pen::new(Color::argb(0x18, 255, 255, 255), 1.0));
            g.fill_ellipse(RectF::new((cr.x + s(13.0)) as f32, (cr.y + cr.h / 2 - s(4.0)) as f32, s(8.0) as f32, s(8.0) as f32), if app.model.game_ok { GOOD } else { WARN });
            c.text(&chip, &cf, Rect::new(cr.x + s(28.0), cr.y, cr.w - s(32.0), cr.h), Color::WHITE, LINE_V);
        }
        // the game, its build, and the title in the gradient
        let sub = format!("Grand Theft Auto VI  ·  {}", app.model.build);
        let sub_y = by - s(12.0) - s(20.0);
        c.text(&sub, &t.pick("Text Regular", 10.5), Rect::new(ix, sub_y, r.w - pad * 2, s(20.0)), Color::rgb(0xE6, 0xE0, 0xEE), LINE_V);
        let tf = FontSpec::new("Impact", 58.0, false);
        let (_, th_) = c.measure("MANGROVE", &tf, 0, LINE);
        let ty = sub_y - th_ + s(6.0);
        gradient_text(c, "MANGROVE", &tf, Rect::new(ix - s(2.0), ty, r.w - pad * 2, th_), PINK, ORANGE);
        // the card's features (`PortPageTags`)
        let pills = self.on_card.as_ref().map(|o| o.pills.clone()).unwrap_or_default();
        let pf = t.pick("Text Bold", 8.25);
        let mut px = ix;
        let py = ty - s(4.0) - s(22.0);
        for p in &pills {
            let pw = c.measure(p, &pf, 0, LINE).0 + s(18.0);
            let pr = RectF::new(px as f32, py as f32, pw as f32, s(22.0) as f32);
            g.fill_path(&rounded_exact(pr, pr.h / 2.0), Color::argb(0x40, 255, 255, 255));
            c.text(p, &pf, Rect::new(px, py, pw, s(22.0)), Color::WHITE, CENTER);
            px += pw + s(7.0);
        }
    }

    fn status(&self, app: &App) -> (Color, String) {
        if app.running {
            (PINK, lang::t("Playing now. The launcher waits for the game to close."))
        } else if let Some((_, color, line)) = self.best_said.as_ref().filter(|(at, ..)| at.elapsed().as_secs() < 10) {
            (*color, line.clone())
        } else if !app.model.game_ok {
            (BAD, lang::t("Choose the game's folder first: CHANGE, in Game folder below."))
        } else if crate::ui_logic::busy() {
            (WARN, lang::t("Mangrove is still working (a download, an install or a change to your saves)."))
        } else {
            (GOOD, lang::f("All good. {0} is ready to play.", &[&app.model.build]))
        }
    }

    fn paint_play(&mut self, app: &App, c: &Canvas, r: Rect) {
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let hot = self.hot(Hit::Play);
        let pressed = self.press == Some(Hit::Play) && hot;
        let rf = r.f();
        let path = rounded_exact(rf, 12.0 * k);
        // the pink glow of the screen's main button (`0 10 28 #66FF2A6D`)
        for i in (1..=5).rev() {
            let d = i as f32 * 2.2 * k;
            g.fill_path(&rounded_exact(RectF::new(rf.x - d, rf.y - d + 6.0 * k, rf.w + 2.0 * d, rf.h + 2.0 * d), 12.0 * k + d), Color::argb(9, 0xFF, 0x2A, 0x6D));
        }
        if pressed {
            g.fill_path(&path, Color::rgb(0xE0, 0x24, 0x5F));
        } else if hot {
            g.fill_path(&path, Fill::Linear(rf, PINK_HOVER, ORANGE_HOVER, 20.0));
        } else {
            g.fill_path(&path, Fill::Linear(rf, PINK, ORANGE, 20.0));
        }
        let label = if app.model.game_ok { lang::t("PLAY").to_uppercase() } else { lang::t("CHOOSE FOLDER").to_uppercase() };
        let f = FontSpec::new("Impact", if label.chars().count() > 8 { 15.0 } else { 20.0 }, false);
        let tracking = 3.0 * k;
        let tw = c.spaced_width(&label, &f, tracking);
        let tri = s(14.0);
        let total = tri + s(14.0) + tw;
        let x = r.x + (r.w - total) / 2;
        let (cy, half) = ((r.y + r.h / 2) as f32, tri as f32 / 2.0);
        g.fill_polygon(Color::WHITE, &[(x as f32, cy - half * 1.1), (x as f32 + tri as f32 * 0.95, cy), (x as f32, cy + half * 1.1)]);
        c.draw_spaced(&label, &f, Rect::new(x + tri + s(14.0), r.y, tw, r.h), Color::WHITE, tracking);
        self.hits.push((r, Hit::Play));
    }

    fn paint_mod_menu(&mut self, c: &Canvas, r: Rect) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let hot = self.hot(Hit::ModMenu);
        let rf = r.f();
        let path = rounded_exact(rf, 12.0 * k);
        g.fill_path(&path, if hot { Color::argb(0x4D, 0xFF, 0x2A, 0x6D) } else { Color::argb(0x26, 0xFF, 0x2A, 0x6D) });
        // the outline in the PLAY gradient (`Button.modplay`)
        let line = RectF::new(rf.x + 0.75 * k, rf.y + 0.75 * k, rf.w - 1.5 * k, rf.h - 1.5 * k);
        g.draw_path(&rounded_exact(line, 11.5 * k), Pen::new(Color::rgb(0xFF, 0x3D, 0x8B), 1.5 * k));
        if self.menu.as_ref().is_none_or(|(at, ..)| at.elapsed().as_millis() > 500) {
            let (state, keys) = mod_menu_state(&mods_kit::package());
            self.menu = Some((std::time::Instant::now(), state, keys));
        }
        let (state, keys) = self.menu.as_ref().map(|(_, s, k)| (*s, k.clone())).unwrap_or((MenuState::Off, Vec::new()));
        c.text("\u{E7FC}", &t.mdl2(15.0), Rect::new(r.x + s(14.0), r.y, s(26.0), r.h), Color::rgb(0xFF, 0xD0, 0xDE), CENTER);
        let tx = r.x + s(50.0);
        c.text(&lang::t("MOD MENU").to_uppercase(), &t.pick("Text Black", 10.0), Rect::new(tx, r.y + s(10.0), r.w - s(110.0), s(18.0)), Color::WHITE, LINE_V);
        let sub = if keys.is_empty() { lang::t("none built in") } else { keys.join(" · ") };
        c.text(&sub, &t.pick("Text Bold", 7.5), Rect::new(tx, r.y + s(28.0), r.w - s(110.0), s(14.0)), PINK_TEXT, LINE_V);
        // the switch (`ToggleSwitch.modtoggle`): on in the PLAY pink; half when only some are on
        let sw = Rect::new(r.right() - s(14.0) - s(44.0), r.y + (r.h - s(22.0)) / 2, s(44.0), s(22.0));
        let on = state != MenuState::Off;
        let sp = rounded_exact(sw.f(), sw.h as f32 / 2.0);
        if on {
            g.fill_path(&sp, if state == MenuState::Some { Color::rgb(0x9A, 0x2A, 0x5A) } else { PINK });
        } else {
            g.fill_path(&sp, Color::argb(0x30, 255, 255, 255));
            g.draw_path(&sp, Pen::new(Color::argb(0x80, 255, 255, 255), 1.0 * k));
        }
        let kd = s(14.0);
        let kx = if on { sw.right() - s(4.0) - kd } else { sw.x + s(4.0) };
        g.fill_ellipse(RectF::new(kx as f32, (sw.y + (sw.h - kd) / 2) as f32, kd as f32, kd as f32), Color::WHITE);
        self.hits.push((r, Hit::ModMenu));
    }

    fn hero_button(&mut self, c: &Canvas, r: Rect, hit: Hit, glyph: &str, text: &str) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let hot = self.hot(hit);
        let path = rounded_exact(r.f(), 12.0 * k);
        g.fill_path(&path, if hot { Color::argb(0x30, 255, 255, 255) } else { HEROBTN });
        g.draw_path(&path, Pen::new(if hot { PINK } else { HEROBTN_LINE }, 1.0));
        let f = t.pick("Text Black", 10.0);
        let tw = c.measure(text, &f, 0, LINE).0;
        let total = s(16.0) + s(10.0) + tw;
        let x = r.x + (r.w - total) / 2;
        c.text(glyph, &t.mdl2(11.0), Rect::new(x, r.y, s(16.0), r.h), PINK_TEXT, CENTER);
        c.text(text, &f, Rect::new(x + s(26.0), r.y, tw + s(4.0), r.h), Color::WHITE, LINE_V);
        self.hits.push((r, hit));
    }

    fn card_ground(c: &Canvas, r: Rect) {
        let k = c.k;
        let path = rounded_exact(r.f(), 16.0 * k);
        c.g.fill_path(&path, CARD);
        c.g.draw_path(&path, Pen::new(CARD_LINE, 1.0));
    }

    fn paint_news(&mut self, c: &Canvas, r: Rect) {
        let t = th();
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        Self::card_ground(c, r);
        let pad = s(18.0);
        let (ix, iw) = (r.x + pad, r.w - pad * 2);
        let mut y = r.y + s(18.0);
        let date = self.news.date.clone();
        let df = t.pick("Text Regular", 8.25);
        let dw = if date.is_empty() { 0 } else { c.measure(&date, &df, 0, LINE).0 };
        let hits_before = self.hits.len();
        // another build's notes (the build in use has none kept yet) say whose they are
        let kick = if self.news.mine {
            format!("{}  ·  {}", lang::t("WHAT'S NEW").to_uppercase(), self.news.title.to_uppercase())
        } else {
            lang::f("{0} NOTES", &[&self.news.title.to_uppercase()])
        };
        // short of room (the smallest window): the title whole, without the date
        let dw = if dw > 0 && c.spaced_width(&kick, &t.pick("Text Bold", 8.25), 2.0 * k) > iw - dw - s(12.0) { 0 } else { dw };
        kicker(c, &kick, ix, y, iw - dw - s(12.0));
        if dw > 0 {
            c.text(&date, &df, Rect::new(r.right() - pad - dw, y, dw, s(16.0)), MUTED, LINE_V);
        }
        y += s(28.0);
        let bf = t.pick("Text Regular", 9.75);
        let line_h = c.measure("Ag", &bf, 0, LINE).1 + s(3.0);
        let link_y = r.bottom() - s(16.0) - s(18.0);
        for p in &self.news.points {
            if y + line_h > link_y - s(4.0) {
                break;
            }
            c.text("•", &bf, Rect::new(ix + s(2.0), y, s(12.0), line_h), Color::rgb(0xE6, 0xE0, 0xEE), LINE);
            c.text(p, &bf, Rect::new(ix + s(18.0), y, iw - s(18.0), line_h), Color::rgb(0xE6, 0xE0, 0xEE), LINE);
            y += line_h;
        }
        let lf = t.pick("Text Bold", 9.0);
        let text = format!("{}  →", lang::t("Changelog"));
        let lw = c.measure(&text, &lf, 0, LINE).0;
        let lr = Rect::new(ix, link_y, lw, s(18.0));
        c.text(&text, &lf, lr, if self.hot(Hit::Changelog) { WARN } else { PINK_TEXT }, LINE_V);
        self.hits.truncate(hits_before);
        self.hits.push((lr, Hit::Changelog));
    }

    /// The Graphics card: the modes as one switch, what the chosen (or hovered) one gives on this PC,
    /// and the way to the page that lists what each sets.
    fn paint_on_card(&mut self, c: &Canvas, r: Rect) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        Self::card_ground(c, r);
        let pad = s(18.0);
        let (ix, iw) = (r.x + pad, r.w - pad * 2);
        let mut y = r.y + s(18.0);
        // CONFIGURE, Settings and F10 change the files: the mode they hold, read again now and then
        if self.mode_read.is_none_or(|at| at.elapsed().as_millis() > 1500) {
            self.mode_read = Some(std::time::Instant::now());
            if let Some(o) = self.on_card.as_mut() {
                o.mode_now = modes::current(&mods_kit::package(), &o.scan);
            }
        }
        let small = t.pick("Text Regular", 8.25);
        let card = self.on_card.as_ref().map(|o| o.card_short.clone()).unwrap_or_default();
        let cw = if card.is_empty() { 0 } else { c.measure(&card, &small, 0, LINE).0.min(iw / 2) };
        kicker(c, &lang::t("GRAPHICS").to_uppercase(), ix, y, iw - cw - s(10.0));
        if cw > 0 {
            c.text(&card, &small, Rect::new(r.right() - pad - cw, y, cw, s(16.0)), MUTED, LINE_V);
        }
        y += s(28.0);
        let Some((plans, now)) = self.on_card.as_ref().map(|o| (o.plans.clone(), o.mode_now)) else {
            c.text(&lang::t("Looking at this PC…"), &t.pick("Text Regular", 9.75), Rect::new(ix, y, iw, s(20.0)), MUTED, LINE_V);
            return;
        };
        // the modes, one switch
        let gap = s(6.0);
        let bh = s(34.0);
        let bw = (iw - gap * 3) / 4;
        // the names at one size that fits the narrowest window's buttons (BALANCED is the longest)
        let names: Vec<String> = modes::ALL.iter().map(|m| lang::t(m.name()).to_uppercase()).collect();
        let bf = [8.25f32, 7.5, 6.75, 6.0]
            .iter()
            .map(|&pt| t.pick("Text Bold", pt))
            .find(|f| names.iter().all(|n| c.measure(n, f, 0, LINE).0 <= bw - s(10.0)))
            .unwrap_or_else(|| t.pick("Text Bold", 6.0));
        for (i, m) in modes::ALL.iter().enumerate() {
            let br = Rect::new(ix + i as i32 * (bw + gap), y, bw, bh);
            let on = now == Some(*m);
            let hot = self.hot(Hit::Mode(i));
            let path = rounded_exact(br.f(), 9.0 * k);
            if on {
                g.fill_path(&path, Fill::Linear(br.f(), PINK, ORANGE, 0.0));
            } else {
                g.fill_path(&path, if hot { Color::argb(0x30, 255, 255, 255) } else { Color::argb(0x12, 255, 255, 255) });
                g.draw_path(&path, Pen::new(if hot { PINK_TEXT } else { Color::argb(0x2A, 255, 255, 255) }, 1.0));
            }
            c.text(&names[i], &bf, br, Color::WHITE, CENTER);
            self.hits.push((br, Hit::Mode(i)));
        }
        y += bh + s(12.0);
        // what the hovered mode, else the chosen one, gives on this PC
        let shown = match self.hot {
            Some(Hit::Mode(i)) => Some(i),
            _ => now.and_then(|m| modes::ALL.iter().position(|x| *x == m)),
        };
        let af = t.pick("Text Bold", 9.75);
        let lf = t.pick("Text Regular", 9.0);
        let link_y = r.bottom() - s(16.0) - s(18.0);
        match shown.and_then(|i| plans.get(i)) {
            Some(p) => {
                c.text(&lang::t(p.mode.aim()), &af, Rect::new(ix, y, iw, s(18.0)), Color::WHITE, LINE_V);
                y += s(20.0);
                let line = p.summary();
                let lh = c.measure(&line, &lf, iw, mods_kit::WRAP_FREE).1.min(s(34.0));
                c.text(&line, &lf, Rect::new(ix, y, iw, lh), MUTED, mods_kit::WRAP);
                y += lh + s(3.0);
                if let Some(w) = &p.warn {
                    let w = lang::t(w);
                    let wh = c.measure(&w, &lf, iw, mods_kit::WRAP_FREE).1.min((link_y - y - s(2.0)).max(0));
                    c.text(&w, &lf, Rect::new(ix, y, iw, wh), WARN, mods_kit::WRAP);
                }
            }
            None => {
                c.text(&lang::t("Custom: your own settings"), &af, Rect::new(ix, y, iw, s(18.0)), Color::WHITE, LINE_V);
                y += s(20.0);
                let line = lang::t("Pick a mode to set the graphics for this PC in one press.");
                let lh = c.measure(&line, &lf, iw, mods_kit::WRAP_FREE).1.min(s(34.0));
                c.text(&line, &lf, Rect::new(ix, y, iw, lh), MUTED, mods_kit::WRAP);
            }
        }
        let lf = t.pick("Text Bold", 9.0);
        let text = format!("{}  →", lang::t("WHAT EACH MODE SETS"));
        let lw = c.measure(&text, &lf, 0, LINE).0.min(iw);
        let lr = Rect::new(ix, link_y, lw, s(18.0));
        c.text(&text, &lf, lr, if self.hot(Hit::Best) { WARN } else { PINK_TEXT }, LINE_V);
        self.hits.push((lr, Hit::Best));
    }

    fn paint_rows(&mut self, app: &App, c: &Canvas, r: Rect) {
        let t = th();
        let g = c.g;
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        Self::card_ground(c, r);
        let pad = s(16.0);
        let inner = Rect::new(r.x + pad, r.y + s(8.0), r.w - pad * 2, r.h - s(16.0));
        let folder = if app.model.game_ok { app.model.game_dir.clone() } else { lang::t("Not chosen yet") };
        let controls = match self.on_card.as_ref().map(|o| o.controllers.len()) {
            Some(n) if n > 0 => lang::t("Keyboard, mouse and a controller"),
            _ => lang::t("Keyboard and mouse"),
        };
        // the Shaders row (the original's PRÉ-COMPILAR row): what is left counted once a window
        crate::compile::look(app.series_s);
        self.compile_seen = crate::compile::changes();
        let compile = crate::compile::state();
        let (shaders, shaders_ink, compile_button) = shaders_row(&compile);
        crate::bench::look();
        self.bench_seen = crate::bench::changes();
        let (bench, bench_ink, bench_button) = bench_row(&crate::bench::state());
        let rows: [(&str, &str, String, Hit, &str, Color); 5] = [
            ("\u{E8B7}", "GAME FOLDER", folder, Hit::Change, "CHANGE", if app.model.game_ok { Color::WHITE } else { WARN }),
            ("\u{E898}", "MANGROVE BUILD", app.model.build.clone(), Hit::Versions, "CHOOSE", Color::WHITE),
            ("\u{E945}", "SHADERS", shaders, Hit::Compile, compile_button, shaders_ink),
            ("\u{E7FC}", "CONTROLS", controls, Hit::Keys, "EDIT", Color::WHITE),
            ("\u{E9D9}", "BENCHMARK", bench, Hit::Bench, bench_button, bench_ink),
        ];
        let rh = inner.h / rows.len() as i32;
        for (i, (glyph, caption, value, hit, button, ink)) in rows.iter().enumerate() {
            let y = inner.y + i as i32 * rh;
            if i > 0 {
                g.fill_rect(RectF::new(inner.x as f32, y as f32, inner.w as f32, 1.0), Color::argb(0x10, 255, 255, 255));
            }
            c.text(glyph, &t.mdl2(12.0), Rect::new(inner.x, y, s(20.0), rh), KICKER, CENTER);
            let bw = s(120.0);
            let br = Rect::new(inner.right() - bw, y + (rh - s(30.0)) / 2, bw, s(30.0));
            // no button where a press would do nothing (the shaders all compiled, being checked or stopping)
            if !button.is_empty() {
                ghost_button(c, br, &lang::t(button).to_uppercase(), self.hot == Some(*hit));
                self.hits.push((br, *hit));
            }
            let tx = inner.x + s(32.0);
            let tw = br.x - tx - s(12.0);
            let cap = lang::t(caption).to_uppercase();
            // spaced capitals, closer together where the row is short of room (the smallest window)
            let cf = t.pick("Text Bold", 7.5);
            let track = [1.8f32, 1.0, 0.3].iter().map(|&a| a * k).find(|&a| c.spaced_width(&cap, &cf, a) <= tw).unwrap_or(0.0);
            let cf = if c.spaced_width(&cap, &cf, track) <= tw { cf } else { t.pick("Text Bold", 6.5) };
            let cw = c.spaced_width(&cap, &cf, track).min(tw);
            c.draw_spaced(&cap, &cf, Rect::new(tx, y + rh / 2 - s(18.0), cw, s(14.0)), MUTED, track);
            let vf = t.pick("Text Regular", 10.5);
            if *hit == Hit::Bench && c.measure(value, &vf, 0, LINE).0 > tw {
                // the last row, at the card's edge: one line, smaller
                c.text(value, &t.pick("Text Regular", 8.5), Rect::new(tx, y + rh / 2 - s(1.0), tw, s(16.0)), *ink, mods_kit::LINE_V);
            } else if *hit == Hit::Compile && c.measure(value, &vf, 0, LINE).0 > tw {
                // the Shaders row's longer words, smaller on two lines
                c.text(value, &t.pick("Text Regular", 8.5), Rect::new(tx, y + rh / 2 - s(4.0), tw, rh / 2 + s(3.0)), *ink, mods_kit::WRAP);
            } else {
                c.text(value, &vf, Rect::new(tx, y + rh / 2 - s(3.0), tw, s(20.0)), *ink, mods_kit::LINE_V);
            }
            // the compile's progress under its line
            if let (Hit::Compile, crate::compile::State::Running { made, of }) = (hit, &compile) {
                let bar = RectF::new(tx as f32, (y + rh / 2 + s(17.0)) as f32, tw as f32, 2.0 * k);
                g.fill_rect(bar, Color::argb(0x1A, 255, 255, 255));
                let done = bar.w * crate::compile::percent(*made, *of) as f32 / 100.0;
                g.fill_rect(RectF::new(bar.x, bar.y, done, bar.h), PINK);
            }
        }
    }

    /// Any page but Library: one card with the page's name in the spaced pink capitals and a close cross
    /// (saves.png of the original), the page's own view in its body.
    fn paint_card(&mut self, app: &mut App, c: &Canvas, w: i32, h: i32) {
        let t = th();
        let k = c.k;
        let s = |v: f32| (v * k).round() as i32;
        let r = self.card_rect(k, w, h);
        Self::card_ground(c, r);
        // the Play page's picture behind the page's title, fading into the card (the GTA look on every page)
        if let Some(img) = app.hero.picture.clone() {
            let band = Rect::new(r.x, r.y, r.w, s(170.0).min(r.h));
            let st = c.g.save();
            c.g.clip_path(&rounded_exact(r.f(), 16.0 * k));
            c.g.high_quality_images(true);
            super::hero::draw_cover(c.g, &img, band, 0.62);
            let bf = band.f();
            c.g.fill_rect(bf, Fill::Linear(bf, Color::argb(0xC4, 0x10, 0x0C, 0x18), CARD, 90.0));
            let left = RectF::new(bf.x, bf.y, bf.w * 0.55, bf.h);
            c.g.fill_rect(left, Fill::Linear(left, Color::argb(0x90, 0x10, 0x0C, 0x18), Color::argb(0, 0x10, 0x0C, 0x18), 0.0));
            c.g.restore(st);
            c.g.draw_path(&rounded_exact(r.f(), 16.0 * k), Pen::new(CARD_LINE, 1.0));
        }
        let title = lang::t(app.page.title()).to_uppercase();
        let f = t.pick("Text Black", 12.0);
        let tracking = 2.6 * k;
        let tw = c.spaced_width(&title, &f, tracking).min(r.w - s(120.0));
        c.draw_spaced(&title, &f, Rect::new(r.x + s(30.0), r.y + s(24.0), tw, s(24.0)), KICKER, tracking);
        // the close cross
        let cr = Rect::new(r.right() - s(48.0), r.y + s(18.0), s(32.0), s(32.0));
        let hot = self.hot(Hit::CloseCard);
        if hot {
            c.g.fill_path(&rounded_exact(cr.f(), s(8.0) as f32), Color::argb(0x22, 255, 255, 255));
        }
        let (cx, cy, a) = ((cr.x + cr.w / 2) as f32, (cr.y + cr.h / 2) as f32, s(6.0) as f32);
        let pen = Pen::new(if hot { Color::WHITE } else { Color::argb(0xCC, 255, 255, 255) }, 1.5 * k);
        c.g.draw_line(pen, cx - a, cy - a, cx + a, cy + a);
        c.g.draw_line(pen, cx - a, cy + a, cx + a, cy - a);
        self.hits.push((cr, Hit::CloseCard));
        let body = Self::body_in_card(k, r);
        let page = app.page;
        if let Some((_, v)) = app.page_views.iter_mut().find(|(p, _)| *p == page) {
            c.g.translate(r.x as f32, r.y as f32);
            let cc = Canvas { g: c.g, hdc: c.hdc, ox: c.ox + r.x, oy: c.oy + r.y, k };
            let cut = cc.clip(Rect::new(body.x, body.y, r.w - body.x, body.h));
            v.paint(&cc, body);
            cc.unclip(cut);
            c.g.translate(-(r.x as f32), -(r.y as f32));
        }
    }

    // -----------------------------------------------------------------------------------------------------
    // Input
    // -----------------------------------------------------------------------------------------------------

    fn set_hot(&mut self, h: Option<Hit>) -> bool {
        if self.hot != h {
            self.hot = h;
            return true;
        }
        false
    }

    /// One input message: the shell's own buttons first, then the page's view. True when it was used.
    pub fn event(&mut self, app: &mut App, e: &PageEvent) -> bool {
        let to_view = |app: &mut App, e: &PageEvent| -> bool {
            let page = app.page;
            page != Page::Play && app.page_views.iter_mut().find(|(p, _)| *p == page).is_some_and(|(_, v)| v.event(e))
        };
        match *e {
            PageEvent::Move(x, y) => {
                let h = self.hit_at(x, y);
                self.set_hot(h);
                to_view(app, e);
                h.is_some()
            }
            PageEvent::Leave => {
                self.set_hot(None);
                to_view(app, e);
                false
            }
            PageEvent::Down(x, y) => {
                // the language menu open: a click outside it only closes it
                if self.lang_open && !matches!(self.hit_at(x, y), Some(Hit::LangItem(_) | Hit::LangMenu | Hit::Language)) {
                    self.lang_open = false;
                    self.press = None;
                    return true;
                }
                if let Some(h) = self.hit_at(x, y) {
                    self.press = Some(h);
                    return true;
                }
                self.press = None;
                to_view(app, e)
            }
            PageEvent::Up(x, y) => {
                let pressed = self.press.take();
                match (pressed, self.hit_at(x, y)) {
                    (Some(p), Some(h)) if p == h => {
                        self.act(app, h);
                        true
                    }
                    (Some(_), _) => true,
                    _ => to_view(app, e),
                }
            }
            PageEvent::Key(0x1B, ..) if self.lang_open => {
                self.lang_open = false;
                true
            }
            _ => to_view(app, e),
        }
    }

    /// The language menu open (`launcher-shot`'s `LARP_SHOT_LANG`).
    pub fn open_language_menu(&mut self) {
        self.lang_open = true;
    }

    pub fn cursor(&self, app: &App, x: i32, y: i32) -> Option<Cursor> {
        if self.hot_at(x, y) {
            return Some(Cursor::Hand);
        }
        let page = app.page;
        if page == Page::Play {
            return None;
        }
        app.page_views.iter().find(|(p, _)| *p == page).map(|(_, v)| v.cursor(x, y))
    }

    fn act(&mut self, app: &mut App, h: Hit) {
        let pkg = mods_kit::package();
        match h {
            Hit::Nav(p) => app.show_page(p),
            Hit::CloseCard => app.show_page(Page::Play),
            Hit::Collapse => {
                self.collapsed = !self.collapsed;
                let _ = super::package::write_ini(&super::package::launcher_ini(), &[("rafa_sidebar", if self.collapsed { "narrow" } else { "wide" }.to_owned())]);
                app.layout();
            }
            Hit::Version | Hit::Changelog => mods_kit::signal("changelog"),
            Hit::Language => self.lang_open = !self.lang_open,
            Hit::LangMenu => {}
            Hit::LangItem(i) => {
                self.lang_open = false;
                let code = lang::LANGUAGES.get(i).map_or("en", |l| l.0);
                if code != lang::code() && super::package::write_ini(&super::package::launcher_ini(), &[("language", code.to_owned())]).is_ok() {
                    mods_kit::signal("restart");
                }
            }
            Hit::Play => {
                if app.model.game_ok {
                    mods_kit::signal("play");
                } else {
                    self.change_folder(app);
                }
            }
            Hit::ModMenu => {
                toggle_mod_menu(&pkg);
                self.menu = None;
            }
            Hit::Configure => mods_kit::open(Box::new(super::rafa_configure::Configure::new(pkg))),
            Hit::Change => self.change_folder(app),
            Hit::Versions => mods_kit::signal("builds"),
            Hit::Keys => mods_kit::open(Box::new(super::controls_window::ControlsWindow::with_package(pkg))),
            Hit::Compile => match crate::compile::state() {
                crate::compile::State::Running { .. } => crate::compile::stop(),
                crate::compile::State::Left { .. } | crate::compile::State::Off(_) => crate::compile::start(app.series_s),
                _ => {}
            },
            Hit::Bench => crate::bench::press(app.series_s),
            Hit::Best => app.show_page(Page::Best),
            Hit::Mode(i) => {
                let Some(o) = self.on_card.as_mut() else { return };
                let m = modes::ALL[i];
                let name = lang::t(m.name());
                let said = match modes::apply(&pkg, m, &o.scan) {
                    Ok(n) => {
                        o.mode_now = Some(m);
                        self.mode_read = Some(std::time::Instant::now());
                        mods_kit::signal(if crate::ui_logic::larp_settings::read(&pkg, "o:console").as_deref() == Some("s") { "console-s" } else { "console-x" });
                        if n == 0 {
                            (GOOD, lang::f("Graphics: {0} is already set for this PC.", &[&name]))
                        } else {
                            (GOOD, lang::f("Graphics: {0} set for this PC ({1} settings). The game uses it the next time it starts.", &[&name, &n]))
                        }
                    }
                    Err(e) => (BAD, e),
                };
                self.best_said = Some((std::time::Instant::now(), said.0, said.1));
            }
        }
    }

    /// CHANGE: the folder picker, then options.ini's `game_dir` and the page's facts again.
    fn change_folder(&mut self, app: &mut App) {
        let Some(dir) = super::settings_page::browse_folder(&lang::t("Choose the folder with the game in it")) else { return };
        let pkg = mods_kit::package();
        let mut ini = crate::play::launcher::ini::Ini::load(&pkg.options_ini());
        ini.set(None, "game_dir", dir.trim());
        if let Err(e) = ini.save() {
            mods_kit::message("Mangrove", &e);
            return;
        }
        let series_s = app.series_s;
        app.model = super::logic::PlayModel::read(std::path::Path::new(dir.trim()), series_s);
        app.update_hero_text();
        if !app.model.game_ok {
            mods_kit::message("Mangrove", &lang::f("{0} isn't in this folder.", &[&crate::ui_logic::GAME_EXE_NAME]));
        }
    }
}

impl Default for Rafa {
    fn default() -> Rafa {
        Rafa::new()
    }
}

// ---------------------------------------------------------------------------------------------------------
// The mod menu: one switch for Mangrove's in-game menus (the built-in mods that open with a key)
// ---------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuState {
    Off,
    Some,
    All,
}

/// The built-in mods that are menus in the game (each opens with its key; PC key icons is not one).
fn menus(pkg: &Package) -> Vec<crate::ui_logic::mods::Entry> {
    crate::ui_logic::mods::list(pkg).into_iter().filter(|e| !e.key.trim().is_empty() && e.id != "pc-icons").collect()
}

/// Whether the menus are on (all, some or none) and their keys.
pub fn mod_menu_state(pkg: &Package) -> (MenuState, Vec<String>) {
    let list = menus(pkg);
    let on = list.iter().filter(|e| e.on).count();
    let state = if on == 0 { MenuState::Off } else if on == list.len() { MenuState::All } else { MenuState::Some };
    (state, list.iter().map(|e| e.key.clone()).collect())
}

/// The switch: all of them on, or (when all are on) all off. Not while the game runs: the game reads them at
/// its start (the Mods page says the same).
pub fn toggle_mod_menu(pkg: &Package) {
    if mods_kit::game_running() {
        mods_kit::message("Mangrove", &lang::t("Stop the game first. Mods can only change while it isn't running."));
        return;
    }
    let (state, _) = mod_menu_state(pkg);
    let on = state != MenuState::All;
    for e in menus(pkg) {
        if let Err(err) = crate::ui_logic::mods::set_enabled(pkg, &e.id, on) {
            mods_kit::message("Mangrove", &err);
            return;
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Drawing pieces
// ---------------------------------------------------------------------------------------------------------

/// Text in a left-to-right gradient (the original's title and logo): the line drawn in narrow strips, each
/// cut to its place and in its colour along the way (GDI text has one colour).
pub fn gradient_text(c: &Canvas, text: &str, f: &FontSpec, r: Rect, from: Color, to: Color) {
    let w = c.measure(text, f, 0, LINE).0.max(1);
    let strips = 24;
    for i in 0..strips {
        let x0 = r.x + w * i / strips;
        let x1 = r.x + w * (i + 1) / strips;
        let cut = c.clip(Rect::new(x0, r.y, (x1 - x0).max(1), r.h));
        c.text(text, f, Rect::new(r.x, r.y, w + 4, r.h), Color::mix(from, to, (i as f32 + 0.5) / strips as f32), LINE);
        c.unclip(cut);
    }
}

/// The spaced pink capitals over a card (`NOVIDADES`); returns their width.
pub fn kicker(c: &Canvas, text: &str, x: i32, y: i32, max_w: i32) -> i32 {
    let f = th().pick("Text Bold", 8.25);
    let tracking = 2.0 * c.k;
    let mut chars: Vec<char> = text.chars().collect();
    let mut shown = text.to_owned();
    while c.spaced_width(&shown, &f, tracking) > max_w && chars.len() > 4 {
        chars.pop();
        shown = chars.iter().collect::<String>().trim_end().to_owned() + "…";
    }
    let w = c.spaced_width(&shown, &f, tracking);
    c.draw_spaced(&shown, &f, Rect::new(x, y, w, (16.0 * c.k) as i32), KICKER, tracking);
    w
}

/// `Button.ghost`: see-through white, a hairline, white bold capitals; the pink line under the mouse.
pub fn ghost_button(c: &Canvas, r: Rect, text: &str, hot: bool) {
    let k = c.k;
    let path = rounded_exact(r.f(), 8.0 * k);
    c.g.fill_path(&path, if hot { GHOST_HOVER } else { GHOST });
    c.g.draw_path(&path, Pen::new(if hot { PINK } else { GHOST_LINE }, 1.0));
    c.text(text, &th().pick("Text Black", 9.0), r, Color::WHITE, CENTER);
}

/// The Shaders row's line, its colour and its button: COMPILE, or STOP while it compiles.
fn shaders_row(state: &crate::compile::State) -> (String, Color, &'static str) {
    use crate::compile::State;
    match state {
        State::Looking => (lang::t("Checking..."), MUTED, ""),
        State::PlayFirst => (lang::t("Play once first: the game's first start lists its shaders"), WARN, ""),
        State::Done => (lang::t("All compiled"), GOOD, ""),
        State::Left { left, changed: true } => (lang::f("{0} to compile (this build changed them)", &[left]), WARN, "COMPILE"),
        State::Left { left, changed: false } => (lang::f("{0} to compile", &[left]), WARN, "COMPILE"),
        State::Running { made, of } if *of > 0 => (lang::f("Compiling {0}%", &[&crate::compile::percent(*made, *of)]), Color::WHITE, "STOP"),
        State::Running { .. } => (lang::t("Compiling..."), Color::WHITE, "STOP"),
        State::Stopping => (lang::t("Stopping, keeping what is made..."), MUTED, ""),
        State::Off(why) => (why.clone(), MUTED, "COMPILE"),
    }
}

/// The Benchmark row's line, its colour and its button: RUN, or STOP while it runs.
fn bench_row(state: &crate::bench::State) -> (String, Color, &'static str) {
    use crate::bench::State;
    match state {
        State::Idle { installed: true } => (lang::t("Flyover test, about 10 min"), MUTED, "RUN"),
        State::Idle { installed: false } => (lang::t("Flyover test (7.7 MB download)"), MUTED, "RUN"),
        State::Confirm => (lang::t("Third-party 7.7 MB: RUN again"), WARN, "RUN"),
        State::Downloading(pct) => (lang::f("Downloading VIrage {0}%", &[pct]), Color::WHITE, "STOP"),
        State::Running { of: 0, .. } => (lang::t("Starting the game..."), Color::WHITE, "STOP"),
        State::Running { pass, of } => (lang::f("Flying pass {0} of {1}", &[pass, of]), Color::WHITE, "STOP"),
        State::Stopping => (lang::t("Stopping..."), MUTED, "STOP"),
        State::Done { fps, p99_ms, busy: false } => (lang::f("{0} fps average (slowest: {1} ms)", &[&format!("{fps:.0}"), &format!("{p99_ms:.0}")]), GOOD, "RUN"),
        State::Done { fps, p99_ms, busy: true } => (
            lang::f("{0} fps (PC was busy)", &[&format!("{fps:.1}"), &format!("{p99_ms:.1}")]),
            WARN,
            "RUN",
        ),
        State::Failed(why) => (lang::f("Did not finish: {0}", &[why]), WARN, "RUN"),
    }
}

/// The PLAY gradient as a small button (`Button.cta`): the main action of a dialog.
pub fn cta_button(c: &Canvas, r: Rect, text: &str, hot: bool) {
    let k = c.k;
    let rf = r.f();
    let path = rounded_exact(rf, 8.0 * k);
    if hot {
        c.g.fill_path(&path, Fill::Linear(rf, PINK_HOVER, ORANGE_HOVER, 20.0));
    } else {
        c.g.fill_path(&path, Fill::Linear(rf, PINK, ORANGE, 20.0));
    }
    c.text(text, &th().pick("Text Black", 9.0), r, Color::WHITE, CENTER);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whats_new_takes_the_top_bullets_and_leaves_the_install_steps_out() {
        let body = "Fix for build 35. Download `mangrove-build36.zip`, extract it.\n\n**Fixed**\n- The game could freeze, then close by itself. It was seen after the pause menu.\n  - an indented detail\n- Black or flashing hair on [some cards](https://x).\n- Fixed\n\n## How to run\n\n- Download the zip and start it here.\n";
        let p = news_points(body);
        assert_eq!(p, vec!["The game could freeze, then close by itself.".to_owned(), "Black or flashing hair on some cards.".to_owned()]);
        // no bullets: the notes' first sentence
        assert_eq!(news_points("Crash fixes, mostly ported from larp. Download the zip.\n\n## How to run\n- Step one of it."), vec!["Crash fixes, mostly ported from larp.".to_owned()]);
        assert!(news_points("").is_empty());
    }

    #[test]
    fn the_mod_menu_switch_turns_every_menu_on_then_off_and_leaves_pc_icons_alone() {
        let root = crate::ui_logic::temp("rafa-modmenu");
        let pkg = Package::with(&root, None, &root.join("data"));
        std::fs::create_dir_all(pkg.title_data()).unwrap();
        std::fs::write(pkg.options_ini(), "; options\r\n").unwrap();
        let icons = |pkg: &Package| crate::ui_logic::mods::list(pkg).into_iter().find(|e| e.id == "pc-icons").map(|e| e.on);
        let before = icons(&pkg);
        let (_, keys) = mod_menu_state(&pkg);
        assert!(!keys.is_empty(), "no menu mods with a key");
        // the menus are on by default; the switch turns them all off, then all on again
        assert_eq!(mod_menu_state(&pkg).0, MenuState::All);
        toggle_mod_menu(&pkg);
        assert_eq!(mod_menu_state(&pkg).0, MenuState::Off);
        toggle_mod_menu(&pkg);
        assert_eq!(mod_menu_state(&pkg).0, MenuState::All);
        // one off (the Mods page): half, and the switch turns all of them on
        let first = menus(&pkg)[0].id.clone();
        crate::ui_logic::mods::set_enabled(&pkg, &first, false).unwrap();
        if menus(&pkg).len() > 1 {
            assert_eq!(mod_menu_state(&pkg).0, MenuState::Some);
            toggle_mod_menu(&pkg);
            assert_eq!(mod_menu_state(&pkg).0, MenuState::All);
        }
        assert_eq!(icons(&pkg), before);
        let _ = std::fs::remove_dir_all(root);
    }
}
