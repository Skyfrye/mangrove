// Ported from Ignition's MainForm.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `MainForm.cs`, `MainForm.Features.cs` (play time, layouts) and `MainForm.Shells.cs`: the window, the
//! sidebar, the tabs, the picture, the four shells (classic, showcase, dashboard, library) and the Play
//! page with its layouts (classic, minimal, centered); the other pages are page views of their own (`page.rs`).
//! Based on Ignition by zro (MIT).

use std::rc::Rc;

use super::anim::{self, Slide};
use super::controls::*;
use super::gdi::GdiBitmap;
use super::gdip::{Color, Graphics, Image, Rect, RectF};
use super::hero::{Hero, Plate, ShadeKind};
use super::lang;
use super::logic::PlayModel;
use super::sidebar::Sidebar;
use super::theme::th;

/// The tabs, in reading order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Play,
    Mods,
    Saves,
    Settings,
    Log,
    Crash,
    /// "Best settings for this PC": opened by the Play page's button of that name (no tab).
    Best,
    /// The Rafa design's Folders (the package's folders, each to open) and Reports (the play history).
    Folders,
    Reports,
}

pub const PAGES: [Page; 6] = [Page::Play, Page::Mods, Page::Saves, Page::Settings, Page::Log, Page::Crash];

impl Page {
    pub fn label(self) -> &'static str {
        match self {
            Page::Play => "Play",
            Page::Mods => "Mods",
            Page::Saves => "Saves",
            Page::Settings => "Settings",
            Page::Log => "Log",
            Page::Crash => "Crash",
            Page::Best => "Best settings for this PC",
            Page::Folders => "Folders",
            Page::Reports => "Reports",
        }
    }
    /// The page's name over its card in the Rafa design (the original's `BACKUP DOS SAVES`).
    pub fn title(self) -> &'static str {
        match self {
            Page::Play => "Library",
            Page::Saves => "Save backups",
            Page::Crash => "Crash help",
            Page::Folders => "Mangrove's folders",
            Page::Reports => "Your play sessions",
            p => p.label(),
        }
    }
    pub fn slug(self) -> &'static str {
        match self {
            Page::Play => "play",
            Page::Mods => "mods",
            Page::Saves => "saves",
            Page::Settings => "settings",
            Page::Log => "log",
            Page::Crash => "crash",
            Page::Best => "best",
            Page::Folders => "folders",
            Page::Reports => "reports",
        }
    }
    pub fn from_slug(s: &str) -> Option<Page> {
        PAGES.iter().copied().chain([Page::Best, Page::Folders, Page::Reports]).find(|p| p.slug() == s)
    }
    fn glyph(self) -> &'static str {
        match self {
            Page::Play => "\u{E768}",
            Page::Mods => "\u{E74C}",
            Page::Saves => "\u{E74E}",
            Page::Settings => "\u{E713}",
            Page::Log => "\u{E8A5}",
            Page::Crash => "\u{E7BA}",
            Page::Best => "\u{E9D9}",
            Page::Folders => "\u{E8B7}",
            Page::Reports => "\u{E9D2}",
        }
    }
}

pub use super::page::{Cursor, PageEvent, PageView};

/// Where the pieces of the window are (names of indices into `App::ctl`).
#[derive(Default, Clone)]
pub struct Ids {
    pub tabs: Vec<Id>,
    pub account: Id,
    pub title: Id,
    pub sub: Id,
    pub status: Id,
    pub folder: Id,
    pub play: Id,
    pub menu: Id,
    pub console: Id,
    pub tiles: Vec<Id>,
    pub arrow_prev: Id,
    /// The two buttons under the console box (classic layout): Settings and Log.
    pub settings_btn: Id,
    pub log_btn: Id,
    /// Under them: "Best settings for this PC".
    pub best_btn: Id,
    pub arrow_next: Id,
    pub pt_caption: Id,
    pub pt_value: Id,
    pub min: Id,
    pub max: Id,
    pub close: Id,
    // the shells' own
    pub brand: Id,
    pub status_chip: Id,
    pub news_chip: Id,
    pub state_chip: Id,
    pub console_switch: Id,
    pub options_link: Id,
    pub build_line: Id,
    pub last_caption: Id,
    pub last_value: Id,
    pub build_caption: Id,
    pub build_value: Id,
    pub folder_caption: Id,
    pub section_label: Id,
    pub foot_right: Id,
    pub head_kicker: Id,
    pub head_title: Id,
    pub game_name: Id,
    pub panel_title: Id,
    pub updates_title: Id,
    pub updates_text: Id,
    pub check_link: Id,
}

pub struct App {
    pub ctl: Vec<Control>,
    pub ids: Ids,
    /// Back to front is the reverse of this order (the first control added is on top, as in WinForms).
    pub order: Vec<Id>,
    pub sidebar: Sidebar,
    pub hero: Hero,
    pub model: PlayModel,
    pub k: f32,
    pub width: i32,
    pub height: i32,
    pub page: Page,
    pub layout: String,
    pub tab_look: TabLook,
    pub caption_ink: Color,
    pub tile_start: usize,
    pub tiles_visible: usize,
    pub sidebar_closed: bool,
    pub maximized: bool,
    pub series_s: bool,
    pub running: bool,
    pub hover: Option<Id>,
    pub pressed: Option<Id>,
    pub shell_play: Vec<Id>,
    pub shell_chrome: Vec<Id>,
    pub shell_unused: Vec<Id>,
    pub buffer: Option<GdiBitmap>,
    pub page_views: Vec<(Page, Box<dyn PageView>)>,
    pub close_hover: bool,
    pub close_f: anim::Fader,
    pub pending: Option<Action>,
    pub intro_started: bool,
    pub card_area: Rect,
    /// The Rafa design's shell (`rafa.rs`): it draws the window but the window buttons and the account.
    pub rafa: Option<super::rafa::Rafa>,
    /// Whether this window is the Rafa design. `rafa` is taken out while it paints or handles input
    /// (`window.rs`), so a layout asked for then (a page change from its sidebar) must not read its absence
    /// as another design: it laid out the Library design's controls over the Rafa page (build 41).
    pub rafa_on: bool,
    /// A layout ran while `rafa` was taken out: run it again once it is back (the card's place needs it).
    pub relayout: bool,
}

/// What a click asks the window's owner to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Play { series_s: bool },
    Close,
    Minimize,
    ToggleMaximize,
    OpenFolder(String),
    OpenPath(String),
    Url(String),
    PlayMenu(usize),
    Console(bool),
    Page(Page),
    Changelog,
    ToggleSidebar,
    /// The Play menu's "Copy bug report".
    CopyReport,
    /// The Play menu's "Create desktop shortcut".
    Shortcut,
}

fn tab_look_of(shell: &str) -> TabLook {
    match shell {
        "showcase" => TabLook::Pill,
        "dashboard" => TabLook::Underline,
        "library" => TabLook::Rail,
        _ => TabLook::Classic,
    }
}

impl App {
    pub fn new(model: PlayModel, dpi: f32) -> App {
        let t = th();
        let shell = t.d.shell();
        let ini = super::package::read_ini(&super::package::launcher_ini());
        let layout = ini.get("layout").map(|s| s.to_lowercase()).filter(|l| ["classic", "minimal", "centered"].contains(&l.as_str())).unwrap_or_else(|| "classic".into());
        let mut a = App {
            ctl: Vec::new(),
            ids: Ids::default(),
            order: Vec::new(),
            sidebar: Sidebar::new(),
            hero: Hero::new(),
            series_s: model.series_s,
            model,
            k: dpi / 96.0,
            width: 1240,
            height: 800,
            page: Page::Play,
            layout,
            tab_look: tab_look_of(shell),
            caption_ink: if matches!(shell, "dashboard" | "library") { t.p().heading } else { Color::WHITE },
            tile_start: 0,
            tiles_visible: 3,
            sidebar_closed: false,
            maximized: false,
            running: false,
            hover: None,
            pressed: None,
            shell_play: Vec::new(),
            shell_chrome: Vec::new(),
            shell_unused: Vec::new(),
            buffer: None,
            page_views: vec![(Page::Mods, Box::new(super::mods_page::ModsView::new()) as Box<dyn PageView>), (Page::Saves, Box::new(super::saves_page::SavesView::new()) as Box<dyn PageView>)],
            close_hover: false,
            close_f: anim::Fader::new(150.0),
            pending: None,
            intro_started: false,
            card_area: Rect::default(),
            rafa_on: shell == "rafa",
            relayout: false,
            rafa: (shell == "rafa").then(|| {
                let mut r = super::rafa::Rafa::new();
                r.collapsed = ini.get("rafa_sidebar").is_some_and(|v| v == "narrow");
                r
            }),
        };
        a.sidebar.show_version = ini.get("show_version").is_some_and(|v| v == "1");
        a.build_ui();
        a.page_views.push((Page::Settings, Box::new(super::settings_page::SettingsPage::new())));
        a.page_views.push((Page::Log, Box::new(super::pages::CardView::new(super::shells::log_page()))));
        a.page_views.push((Page::Crash, Box::new(super::pages::CardView::new(super::shells::crash_page()))));
        a.page_views.push((Page::Best, Box::new(super::best_page::BestPage::new())));
        a.page_views.push((Page::Folders, Box::new(super::rafa_pages::FoldersPage::new())));
        a.page_views.push((Page::Reports, Box::new(super::rafa_pages::ReportsPage::new())));
        a.sync_settings_dir();
        a
    }

    /// Tells the Settings page which folder the Play page shows (it falls back to it when options.ini names none).
    pub fn sync_settings_dir(&mut self) {
        let cmd = format!("play-dir:{}", self.model.game_dir);
        if let Some((_, v)) = self.page_views.iter_mut().find(|(p, _)| *p == Page::Settings) {
            v.script(&cmd);
        }
    }

    fn add(&mut self, kind: Kind) -> Id {
        let id = self.ctl.len();
        self.ctl.push(Control::new(id, kind));
        self.order.push(id);
        id
    }

    fn label(&mut self, font: super::gdi::FontSpec, color: Color, text: &str) -> Id {
        let id = self.add(Kind::Label { link: false });
        let c = &mut self.ctl[id];
        c.font = font;
        c.color = color;
        c.text = text.to_owned();
        id
    }

    pub fn s(&self, v: f32) -> i32 {
        (v * self.k).round() as i32
    }
    fn z(&self, v: f32) -> i32 {
        self.s(v)
    }

    pub fn shell(&self) -> &'static str {
        th().d.shell()
    }
    pub fn shelled(&self) -> bool {
        th().d.shelled()
    }
    fn layer_name(&self) -> &'static str {
        "Mangrove"
    }

    // ---------------------------------------------------------------------------------------------
    // Building (BuildUi, BuildShell)
    // ---------------------------------------------------------------------------------------------

    fn build_ui(&mut self) {
        let t = th();
        // the tabs, then the account button
        for p in PAGES {
            let id = self.add(Kind::Tab { label: lang::t(p.label()), glyph: String::new(), selected: p == Page::Play, glow: false });
            self.ids.tabs.push(id);
        }
        self.ids.account = self.add(account_kind());

        // Play page
        self.ids.title = self.add(Kind::Label { link: false });
        {
            let id = self.ids.title;
            let name = self.layer_name().to_owned();
            let c = &mut self.ctl[id];
            c.font = t.hero();
            c.color = t.on_picture;
            c.text = name;
            if let Some(img) = super::art::decode(&super::art::logo("full_size_logo.png"), 1400) {
                c.picture = Some(Rc::new(img));
            }
        }
        self.ids.sub = self.label(t.card_title(), Color::rgb(240, 240, 240), "");
        self.ids.play = self.add(Kind::Play { running: false, needs_folder: false });
        self.ids.menu = self.add(Kind::Dots);
        self.ids.console = self.add(Kind::Dropdown { caption: t.case(&lang::t("CONSOLE")), choices: vec!["Xbox Series X".into(), "Xbox Series S".into()], index: self.series_s as usize, open: false });
        self.ids.status = self.label(t.body(), Color::rgb(220, 220, 220), "");
        self.ids.folder = self.add(Kind::Label { link: true });
        {
            let c = &mut self.ctl[self.ids.folder];
            c.font = t.small();
            c.color = t.on_picture_muted;
            c.hand = true;
        }
        self.ids.arrow_prev = self.add(Kind::Arrow { left: true });
        self.ids.arrow_next = self.add(Kind::Arrow { left: false });
        // the title is sent to the back (its see-through box reaches past the word)
        let title = self.order.remove(self.order.iter().position(|&i| i == self.ids.title).unwrap());
        self.order.push(title);
        let tiles = [("\u{E713}", lang::t("Settings")), ("\u{E8A5}", lang::t("Log: the game's output from the last run")), ("\u{E74E}", lang::t("Saves: your saves, with their pictures")), ("\u{E7FC}", lang::t("Game folder: open it in Explorer")), ("\u{E81C}", lang::t("Changelog: what changed in each version"))];
        for (glyph, title) in tiles {
            let id = self.add(Kind::Tile(Box::new(TileData { glyph: glyph.into(), title, is_icon: true, overline: None, look: TileLook::Classic, on_surface: false, kicker: String::new(), sub: String::new(), focus: 0.5, selected: false, source: None, zoom: 1.5 })));
            self.ids.tiles.push(id);
        }
        self.ids.settings_btn = self.add(Kind::Button { text: lang::t("Settings") });
        self.ids.log_btn = self.add(Kind::Button { text: lang::t("Log") });
        self.ids.best_btn = self.add(Kind::Button { text: lang::t("Best settings for this PC") });
        // play time
        self.ids.pt_caption = self.label(t.section(), Color::rgb(220, 220, 220), "");
        self.ids.pt_value = self.label(t.pick("Display Bold", 22.0), t.on_picture, "");
        // window buttons, top right
        self.ids.min = self.add(Kind::Caption { role: CaptionRole::Minimize, maximized: false });
        self.ids.max = self.add(Kind::Caption { role: CaptionRole::Maximize, maximized: false });
        self.ids.close = self.add(Kind::Caption { role: CaptionRole::Close, maximized: false });
        self.build_shell();
        self.update_hero_text();
        self.update_playtime();
    }

    fn chip(&mut self) -> Id {
        let t = th();
        self.add(Kind::Chip(Box::new(ChipData {
            badge: String::new(),
            dot: None,
            fill: Color::argb(150, 12, 12, 14),
            line: Color::argb(46, 255, 255, 255),
            ink: Color::WHITE,
            badge_fill: t.p().accent,
            badge_ink: t.p().on_accent,
            caps: false,
            clickable: false,
        })))
    }

    fn build_shell(&mut self) {
        if !self.shelled() {
            return;
        }
        let t = th();
        let shell = self.shell();
        self.sidebar.visible = false;
        for id in self.ids.tabs.clone() {
            if let Kind::Tab { glyph, .. } = &mut self.ctl[id].kind {
                *glyph = String::new();
            }
        }
        for (i, p) in PAGES.iter().enumerate() {
            let id = self.ids.tabs[i];
            if let Kind::Tab { glyph, .. } = &mut self.ctl[id].kind {
                *glyph = p.glyph().to_owned();
            }
        }
        self.ids.brand = self.add(Kind::Brand { mark_only: shell == "library", ink: if shell == "dashboard" { t.p().heading } else { Color::WHITE }, hide_mark: false });
        self.ids.status_chip = self.chip();
        self.ids.news_chip = self.chip();
        self.ids.state_chip = self.chip();
        if shell == "library" {
            if let Kind::Chip(d) = &mut self.ctl[self.ids.state_chip].kind {
                d.fill = t.p().accent;
                d.line = Color::TRANSPARENT;
                d.ink = t.p().on_accent;
            }
        }
        self.ids.console_switch = self.add(Kind::Segment { choices: vec!["Xbox Series X".into(), "Xbox Series S".into()], index: self.series_s as usize, hot: None });
        let soft = Color::rgb(168, 168, 174);
        let on_surface = shell == "dashboard";
        let cap_color = if on_surface { t.p().label } else { soft };
        self.ids.options_link = self.add(Kind::Label { link: true });
        {
            let c = &mut self.ctl[self.ids.options_link];
            c.font = t.small();
            c.color = soft;
            c.text = format!("{}  ›", lang::t("Launch options"));
            c.hand = true;
        }
        self.ids.build_line = self.label(t.small(), t.picture_good, "");
        self.ids.last_caption = self.label(t.section(), cap_color, &t.case(&lang::t("LAST PLAYED")));
        self.ids.last_value = self.label(t.pick("Text Bold", 10.5), if on_surface { t.p().text } else { t.on_picture }, "");
        self.ids.build_caption = self.label(t.section(), cap_color, &t.case(&lang::t("MANGROVE BUILD")));
        self.ids.build_value = self.label(t.pick("Text Bold", 10.5), t.p().text, "");
        self.ids.folder_caption = self.label(t.section(), cap_color, &t.case(&lang::t("GAME FOLDER")));
        let sect_text = if shell == "showcase" { t.case(&lang::t("QUICK ACCESS")) } else if shell == "library" { lang::t("Your shortcuts") } else { lang::t("Shortcuts") };
        self.ids.section_label = self.label(if shell == "showcase" { t.section() } else { t.pick("Display Bold", 12.0) }, if shell == "showcase" { soft } else { t.p().heading }, &sect_text);
        self.ids.foot_right = self.add(Kind::Label { link: true });
        {
            let c = &mut self.ctl[self.ids.foot_right];
            c.font = t.small();
            c.color = Color::rgb(130, 130, 136);
            c.text = format!("Mangrove {}  ·  {}", super::logic::build_label(), lang::t("Changelog"));
            c.hand = true;
        }
        self.ids.head_kicker = self.label(t.section(), t.p().accent, &t.case("MANGROVE LAUNCHER"));
        self.ids.head_title = self.label(t.display(30.0), t.p().heading, "");
        self.ids.game_name = self.label(t.body_bold(), t.p().accent, "Grand Theft Auto VI");
        self.ids.panel_title = self.label(t.pick("Display Bold", 12.0), t.p().heading, &lang::t("Status"));
        self.ids.updates_title = self.label(t.pick("Display Bold", 12.0), t.p().heading, &lang::t("Updates"));
        self.ids.updates_text = self.label(t.body(), t.p().body, "");
        self.ids.check_link = self.add(Kind::Label { link: true });
        {
            let c = &mut self.ctl[self.ids.check_link];
            c.font = t.body_bold();
            c.color = t.p().accent;
            c.text = format!("{}  →", lang::t("Check now"));
            c.hand = true;
        }
        // the play time: small, as one of the figures
        self.ctl[self.ids.pt_caption].color = cap_color;
        self.ctl[self.ids.pt_value].font = t.pick("Text Bold", 10.5);
        if on_surface {
            self.ctl[self.ids.pt_value].color = t.p().text;
        }
        if self.ctl[self.ids.title].picture.is_none() {
            self.ctl[self.ids.title].font = if shell == "showcase" { t.pick("Display Black", 64.0) } else { t.display(64.0) };
        }
        // the shortcut tiles
        let looks = if shell == "showcase" { TileLook::Card } else { TileLook::Poster };
        let kickers: Vec<String> = ["LAUNCHER", "LAST RUN", "SAVES", "FILES", "MANGROVE"].iter().map(|s| t.case(&lang::t(s))).collect();
        let titles = [lang::t("Settings"), lang::t("Log"), lang::t("Saves"), lang::t("Game folder"), lang::t("Changelog")];
        let subs = [String::new(), lang::t("The game's output from the last run"), lang::t("Open the game's data folder"), lang::t("Open it in Explorer"), lang::t("What changed in each version")];
        let focus = [0.1, 0.3, 0.5, 0.7, 0.9];
        for (i, id) in self.ids.tiles.clone().into_iter().enumerate() {
            if let Kind::Tile(d) = &mut self.ctl[id].kind {
                d.look = looks;
                d.on_surface = on_surface;
                d.kicker = kickers[i].clone();
                d.title = titles[i].clone();
                d.sub = subs[i].clone();
                d.focus = focus[i];
            }
        }
        let ids = self.ids.clone();
        let (chrome, play, unused): (Vec<Id>, Vec<Id>, Vec<Id>) = match shell {
            "showcase" => (
                vec![ids.brand, ids.status_chip, ids.foot_right, ids.folder],
                vec![ids.options_link, ids.build_line, ids.last_caption, ids.last_value, ids.section_label, ids.news_chip, ids.console_switch],
                vec![ids.console],
            ),
            "dashboard" => (
                vec![ids.brand, ids.game_name],
                vec![ids.build_caption, ids.build_value, ids.last_caption, ids.last_value, ids.folder_caption, ids.section_label, ids.panel_title, ids.updates_title, ids.updates_text, ids.check_link, ids.news_chip, ids.state_chip],
                vec![],
            ),
            _ => (vec![ids.brand, ids.head_kicker, ids.head_title], vec![ids.state_chip, ids.section_label], vec![]),
        };
        for id in &unused {
            self.ctl[*id].visible = false;
        }
        self.shell_chrome = chrome;
        self.shell_play = play;
        self.shell_unused = unused;
        // the pieces added last are lowest; the title goes to the back again
        let title = self.order.remove(self.order.iter().position(|&i| i == self.ids.title).unwrap());
        self.order.push(title);
        self.update_shell_state();
    }

    // ---------------------------------------------------------------------------------------------
    // Texts that depend on state
    // ---------------------------------------------------------------------------------------------

    pub fn update_hero_text(&mut self) {
        let t = th();
        let m = &self.model;
        // no line under the title: the old "60 fps, default budget" was a fixed stub, not a fact about this PC
        self.ctl[self.ids.sub].text = String::new();
        self.ctl[self.ids.status].text = if self.running { lang::t("Playing…") } else { lang::t("Ready.") };
        let ok = m.game_ok;
        let folder = if ok { lang::f("Game: {0}", &[&m.game_dir]) } else { lang::f("No game folder yet. Choose the one that holds {0}.", &[&"game_scarlett_master.exe"]) };
        let c = &mut self.ctl[self.ids.folder];
        c.text = folder;
        c.color = if ok { t.on_picture_muted } else { t.picture_bad };
        if let Kind::Play { needs_folder, .. } = &mut self.ctl[self.ids.play].kind {
            *needs_folder = !ok;
        }
        if !self.shelled() {
            let ids = self.ids.tiles.clone();
            if let Kind::Tile(d) = &mut self.ctl[ids[0]].kind {
                d.title = lang::t("Settings");
            }
        }
        self.update_shell_state();
    }

    pub fn update_playtime(&mut self) {
        let t = th();
        self.ctl[self.ids.pt_caption].text = t.case(&lang::t("PLAY TIME"));
        let secs = self.model.play_seconds;
        self.ctl[self.ids.pt_value].text = if secs < 60 { lang::t("Not played yet") } else { super::logic::duration(secs) };
    }

    pub fn update_shell_state(&mut self) {
        if !self.shelled() || self.ids.brand == 0 {
            return;
        }
        let t = th();
        let ok = self.model.game_ok;
        let running = self.running;
        let shell = self.shell();
        let build = self.model.build.clone();
        {
            let c = &mut self.ctl[self.ids.status_chip];
            c.text = if running { lang::t("Playing now") } else if ok { lang::t("Ready to play") } else { lang::t("No game folder") };
            if let Kind::Chip(d) = &mut c.kind {
                d.dot = Some(if running { t.p().accent } else if ok { t.picture_good } else { t.picture_bad });
            }
        }
        {
            let c = &mut self.ctl[self.ids.state_chip];
            if shell == "library" {
                c.text = if running { lang::t("Playing now") } else if self.model.play_seconds > 0 { lang::t("Continue playing") } else { lang::t("Ready to play") };
            } else {
                c.text = if ok { lang::t("Installed") } else { lang::t("No game folder") };
                if let Kind::Chip(d) = &mut c.kind {
                    d.dot = Some(if ok { t.picture_good } else { t.picture_bad });
                }
            }
        }
        {
            let short = self.layer_name_short().to_owned();
            let c = &mut self.ctl[self.ids.news_chip];
            c.text = build.clone();
            if let Kind::Chip(d) = &mut c.kind {
                d.badge = if shell == "showcase" { short } else { String::new() };
                d.clickable = false;
            }
        }
        self.ctl[self.ids.build_line].text = format!("●  {build}");
        self.ctl[self.ids.build_line].color = t.picture_good;
        self.ctl[self.ids.build_value].text = build.clone();
        self.ctl[self.ids.last_value].text = if running { lang::t("Now") } else { self.model.last_played.clone().unwrap_or_else(|| lang::t("Never")) };
        self.ctl[self.ids.updates_text].text = build;
        let sub = self.ctl[self.ids.sub].text.clone();
        let tid = self.ids.tiles[0];
        if let Kind::Tile(d) = &mut self.ctl[tid].kind {
            d.sub = sub;
        }
    }

    fn layer_name_short(&self) -> &'static str {
        "larp"
    }

    // ---------------------------------------------------------------------------------------------
    // Layout
    // ---------------------------------------------------------------------------------------------

    /// A canvas for measuring only.
    pub fn with_measure<R>(&self, f: impl FnOnce(&Canvas) -> R) -> R {
        thread_local! {
            static SCRATCH: (GdiBitmap, Graphics, Image) = {
                let b = GdiBitmap::new(4, 4);
                let (g, i) = b.graphics();
                (b, g, i)
            };
        }
        SCRATCH.with(|(b, g, _)| {
            let c = Canvas { g, hdc: b.hdc(), ox: 0, oy: 0, k: self.k };
            f(&c)
        })
    }

    pub fn hero_x(&self) -> i32 {
        if self.sidebar.visible { self.sidebar.width } else { 0 }
    }

    fn sidebar_width(&self, closed: bool) -> i32 {
        self.z(if closed { 100.0 } else { 278.0 })
    }

    fn current_is_play(&self) -> bool {
        self.page == Page::Play
    }

    fn place(&mut self, id: Id, x: i32, y: i32, max_w: i32) {
        let (w, h) = self.with_measure(|c| self.ctl[id].measure_label(c, max_w.max(1)));
        self.ctl[id].b = Rect::new(x, y, w.min(max_w), h);
    }

    fn place_right(&mut self, id: Id, right: i32, y: i32, max_w: i32) {
        let (w, h) = self.with_measure(|c| self.ctl[id].measure_label(c, max_w.max(1)));
        let w = w.min(max_w);
        self.ctl[id].b = Rect::new(right - w, y, w, h);
    }

    fn place_chip(&mut self, id: Id, x: i32, y: i32) {
        let look = self.tab_look;
        let (w, h) = self.with_measure(|c| self.ctl[id].preferred(c, look));
        self.ctl[id].b = Rect::new(x, y, w, h);
    }

    fn place_title(&mut self, x: i32, y: i32, h: i32, max_w: i32) {
        let id = self.ids.title;
        if self.ctl[id].picture.is_some() {
            let mut ps = self.ctl[id].picture_size(h);
            if ps.0 > max_w {
                ps = self.ctl[id].picture_size((h * max_w / ps.0).max(1));
            }
            self.ctl[id].b = Rect::new(x, y, ps.0, ps.1);
        } else {
            let (w, hh) = self.with_measure(|c| self.ctl[id].measure_label(c, max_w));
            self.ctl[id].b = Rect::new(x - self.z(4.0), y, w, hh);
        }
    }

    fn caption_buttons(&mut self, w: i32, y: i32, bw: i32, bh: i32, right: i32) {
        let (c, m, n) = (self.ids.close, self.ids.max, self.ids.min);
        self.ctl[c].b = Rect::new(w - right - bw, y, bw, bh);
        let cl = self.ctl[c].b.x;
        self.ctl[m].b = Rect::new(cl - bw, y, bw, bh);
        let ml = self.ctl[m].b.x;
        self.ctl[n].b = Rect::new(ml - bw, y, bw, bh);
    }

    fn tab_pref(&self, id: Id) -> (i32, i32) {
        let look = self.tab_look;
        self.with_measure(|c| self.ctl[id].preferred(c, look))
    }

    /// `LayoutHero`.
    pub fn layout(&mut self) {
        for c in &mut self.ctl {
            c.slide = None;
        }
        if self.rafa_on || self.rafa.is_some() {
            self.layout_rafa();
            return;
        }
        let shelled = self.shelled();
        let shell = self.shell();
        self.hero.set_shade(if shelled { if shell == "showcase" { ShadeKind::Showcase } else { ShadeKind::None } } else if self.layout == "centered" { ShadeKind::Middle } else { ShadeKind::Left });
        let hx = self.hero_x();
        let (w, h) = (self.width - hx, self.height);
        if w <= 0 || h <= 0 {
            return;
        }
        if shelled {
            self.hero.set_picture_span(w, w);
        } else {
            self.hero.set_picture_span(self.width - self.sidebar_width(false), self.width - self.sidebar_width(true));
        }
        let mut shell_cards: Option<Rect> = None;
        let play = self.current_is_play();
        let ids = self.ids.clone();
        // small window buttons in the corner, tabs below them
        {
            let (bw, bh) = (self.z(30.0), self.z(26.0));
            self.ctl[ids.close].b = Rect::new(w - bw, 0, bw, bh);
            self.ctl[ids.max].b = Rect::new(w - bw * 2, 0, bw, bh);
            self.ctl[ids.min].b = Rect::new(w - bw * 3, 0, bw, bh);
            let ab = self.z(36.0);
            let mut x = w - self.z(56.0) - ab;
            self.ctl[ids.account].b = Rect::new(x, self.z(65.0) - ab / 2, ab, ab);
            x -= self.z(24.0);
            let tab_gap = self.tab_gap(x - self.z(24.0), self.z(44.0), self.z(12.0));
            for &id in ids.tabs.iter().rev() {
                let (tw, th_) = self.tab_pref(id);
                x -= tw;
                self.ctl[id].b = Rect::new(x, self.z(65.0) - th_ / 2, tw, th_);
                x -= tab_gap;
            }
        }
        for &id in &ids.tabs {
            let _ = id;
        }
        if shelled {
            shell_cards = Some(self.layout_shell(w, h));
        } else if self.layout == "centered" {
            self.ctl[ids.menu].visible = play;
            self.layout_centered(w, h);
            for &t in &ids.tiles {
                self.ctl[t].visible = false;
            }
            self.ctl[ids.arrow_prev].visible = false;
            self.ctl[ids.arrow_next].visible = false;
        } else {
            let (left, top) = (self.z(58.0), self.z(161.0));
            self.ctl[ids.play].b = Rect::new(left, self.z(359.0), self.z(207.0), self.z(63.0));
            let pb = self.ctl[ids.play].b;
            self.ctl[ids.menu].b = Rect::new(pb.right() + self.z(5.0), pb.y, self.z(49.0), self.z(63.0));
            self.ctl[ids.menu].visible = play;
            let mb = self.ctl[ids.menu].b;
            if self.ctl[ids.title].picture.is_some() {
                let ps = self.ctl[ids.title].picture_size(self.z(200.0));
                self.ctl[ids.title].b = Rect::new(left - self.z(4.0), pb.y - ps.1 - self.z(20.0), ps.0, ps.1);
            } else {
                let (tw, thh) = self.with_measure(|c| self.ctl[ids.title].measure_label(c, w));
                self.ctl[ids.title].b = Rect::new(left - self.z(6.0), pb.y - thh + self.z(8.0), tw, thh);
            }
            self.ctl[ids.console].b = Rect::new(left, pb.bottom() + self.z(12.0), mb.right() - left, self.z(54.0));
            let cb = self.ctl[ids.console].b;
            let (bgap, bh) = (self.z(10.0), self.z(44.0));
            let bw = (cb.w - bgap) / 2;
            let by = cb.bottom() + self.z(10.0);
            self.ctl[ids.settings_btn].b = Rect::new(cb.x, by, bw, bh);
            self.ctl[ids.log_btn].b = Rect::new(cb.x + bw + bgap, by, cb.w - bw - bgap, bh);
            let by = by + bh + bgap;
            self.ctl[ids.best_btn].b = Rect::new(cb.x, by, cb.w, bh);
            let mut y = by + bh + self.z(14.0);
            let x0 = self.ctl[ids.title].b.right().max(mb.right()) + self.z(58.0);
            let mut text_w = x0 - left - self.z(20.0);
            let (_, ssh) = self.with_measure(|c| self.ctl[ids.sub].measure_label(c, text_w));
            self.ctl[ids.sub].b = Rect::new(left + self.z(1.0), y, text_w, ssh);
            y = self.ctl[ids.sub].b.bottom() + self.z(4.0);
            let (_, sth) = self.with_measure(|c| self.ctl[ids.status].measure_label(c, text_w));
            self.ctl[ids.status].b = Rect::new(left + self.z(1.0), y, text_w, sth);
            y = self.ctl[ids.status].b.bottom() + self.z(3.0);
            let (fw, fh) = self.with_measure(|c| self.ctl[ids.folder].measure_label(c, text_w));
            self.ctl[ids.folder].b = Rect::new(left + self.z(1.0), y, fw.min(text_w), fh);
            if self.layout == "minimal" {
                text_w = (w - left - self.z(40.0)).min(self.z(720.0));
            }
            let fb = self.ctl[ids.folder].b.bottom();
            self.layout_playtime_left(left, fb, text_w);
            // the big tiles and their arrow are gone from this layout: Settings and Log are the two buttons
            // above (Saves, Game folder and Changelog are in the side bar)
            let _ = (x0, top);
            for &t in &ids.tiles {
                self.ctl[t].visible = false;
            }
            self.ctl[ids.arrow_prev].visible = false;
            self.ctl[ids.arrow_next].visible = false;
        }
        // the cards (Settings, Log ...): where they go
        let _ = shell_cards.unwrap_or(Rect::new(self.z(40.0), self.z(110.0), w - self.z(80.0), h - self.z(110.0) - self.z(40.0)));
        self.card_area = shell_cards.unwrap_or(Rect::new(self.z(40.0), self.z(110.0), w - self.z(80.0), h - self.z(110.0) - self.z(40.0)));
        // controls of the Play page show on the Play page only
        for id in self.play_controls() {
            if !self.shell_chrome.contains(&id) && !self.shell_unused.contains(&id) {
                // visible only when the layout shows them (the layouts set the tiles; the rest follow the page)
                if !ids.tiles.contains(&id) && id != ids.menu && id != ids.arrow_prev && id != ids.arrow_next {
                    self.ctl[id].visible = play;
                }
            }
        }
        let classic = !shelled && self.layout != "centered" && self.layout != "minimal";
        self.ctl[ids.settings_btn].visible = play && classic;
        self.ctl[ids.log_btn].visible = play && classic;
        self.ctl[ids.best_btn].visible = play && classic;
        if !play {
            for &t in &ids.tiles {
                self.ctl[t].visible = false;
            }
            self.ctl[ids.arrow_prev].visible = false;
            self.ctl[ids.arrow_next].visible = false;
            self.ctl[ids.menu].visible = false;
        }
    }

    fn play_controls(&self) -> Vec<Id> {
        let ids = &self.ids;
        let mut v = vec![ids.title, ids.sub, ids.play, ids.console, ids.status, ids.folder, ids.pt_caption, ids.pt_value];
        if self.shelled() {
            for id in &self.shell_play {
                if !self.shell_chrome.contains(id) && !self.shell_unused.contains(id) && !v.contains(id) {
                    v.push(*id);
                }
            }
        }
        v
    }

    fn tab_gap(&self, span: i32, gap: i32, min: i32) -> i32 {
        let sum: i32 = self.ids.tabs.iter().map(|&t| self.tab_pref(t).0).sum();
        min.max(gap.min((span - sum) / (PAGES.len() as i32 - 1)))
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(dead_code)]
    fn layout_tiles(&mut self, w: i32, x0: i32, y0: i32, tw: i32, th_: i32, gap: i32, count: usize) {
        let ids = self.ids.clone();
        self.tiles_visible = count;
        self.tile_start = self.tile_start.min(ids.tiles.len().saturating_sub(count));
        let play = self.current_is_play();
        for (i, &t) in ids.tiles.iter().enumerate() {
            let show = play && i >= self.tile_start && i <= self.tile_start + count && x0 + (i as i32 - self.tile_start as i32) * (tw + gap) < w;
            self.ctl[t].visible = show;
            if show {
                self.ctl[t].b = Rect::new(x0 + (i as i32 - self.tile_start as i32) * (tw + gap), y0, tw, th_);
            }
        }
        let a = self.z(40.0);
        let ay = y0 + (th_ - self.z(40.0)) / 2 - a / 2;
        self.ctl[ids.arrow_prev].b = Rect::new(x0 - a - self.z(9.0), ay, a, a);
        self.ctl[ids.arrow_next].b = Rect::new(w - a - self.z(3.0), ay, a, a);
        self.ctl[ids.arrow_prev].visible = play && self.tile_start > 0;
        self.ctl[ids.arrow_next].visible = play && self.tile_start + count < ids.tiles.len();
    }

    fn layout_playtime_left(&mut self, left: i32, y: i32, text_w: i32) {
        let ids = self.ids.clone();
        let (cw, ch) = self.with_measure(|c| self.ctl[ids.pt_caption].measure_label(c, text_w));
        self.ctl[ids.pt_caption].b = Rect::new(left + self.z(1.0), y + self.z(18.0), cw.min(text_w), ch);
        let (vw, vh) = self.with_measure(|c| self.ctl[ids.pt_value].measure_label(c, text_w));
        let cb = self.ctl[ids.pt_caption].b.bottom();
        self.ctl[ids.pt_value].b = Rect::new(left - self.z(1.0), cb + self.z(4.0), vw.min(text_w), vh);
    }

    fn layout_centered(&mut self, w: i32, h: i32) {
        let ids = self.ids.clone();
        let cx = w / 2;
        let width = (w - self.z(80.0)).min(self.z(720.0));
        let mut y = self.z(96.0).max((h - self.z(600.0)) / 2);
        if self.ctl[ids.title].picture.is_some() {
            let ps = self.ctl[ids.title].picture_size(self.z(170.0));
            self.ctl[ids.title].b = Rect::new(cx - ps.0 / 2, y, ps.0, ps.1);
        } else {
            let (tw, th_) = self.with_measure(|c| self.ctl[ids.title].measure_label(c, w));
            self.ctl[ids.title].b = Rect::new(cx - tw / 2, y, tw, th_);
        }
        let group_w = self.z(207.0) + self.z(5.0) + self.z(49.0);
        let tb = self.ctl[ids.title].b.bottom();
        self.ctl[ids.play].b = Rect::new(cx - group_w / 2, tb + self.z(20.0), self.z(207.0), self.z(63.0));
        let pb = self.ctl[ids.play].b;
        self.ctl[ids.menu].b = Rect::new(pb.right() + self.z(5.0), pb.y, self.z(49.0), self.z(63.0));
        self.ctl[ids.console].b = Rect::new(pb.x, pb.bottom() + self.z(12.0), group_w, self.z(54.0));
        y = self.ctl[ids.console].b.bottom() + self.z(16.0);
        for id in [ids.sub, ids.status, ids.folder] {
            let (sw, sh) = self.with_measure(|c| self.ctl[id].measure_label(c, width));
            let sw = sw.min(width);
            self.ctl[id].b = Rect::new(cx - sw / 2, y, sw, sh);
            y = self.ctl[id].b.bottom() + self.z(4.0);
        }
        let (cw, ch) = self.with_measure(|c| self.ctl[ids.pt_caption].measure_label(c, width));
        self.ctl[ids.pt_caption].b = Rect::new(cx - cw / 2, y + self.z(14.0), cw, ch);
        let (vw, vh) = self.with_measure(|c| self.ctl[ids.pt_value].measure_label(c, width));
        let vw = vw.min(width);
        let cb = self.ctl[ids.pt_caption].b.bottom();
        self.ctl[ids.pt_value].b = Rect::new(cx - vw / 2, cb + self.z(4.0), vw, vh);
    }

    // ---- the shells

    /// The Rafa design draws its own window (`rafa.rs`); of the controls only the window buttons (the
    /// original's 46 x 40 `Button.win` in the corner) and the account (in the top bar) are left.
    fn layout_rafa(&mut self) {
        let (w, h, k) = (self.width, self.height, self.k);
        let ids = self.ids.clone();
        let keep = [ids.min, ids.max, ids.close, ids.account];
        for (i, c) in self.ctl.iter_mut().enumerate() {
            c.visible = keep.contains(&i);
        }
        self.sidebar.visible = false;
        let (bw, bh) = (self.s(46.0), self.s(40.0));
        self.caption_buttons(w, self.s(6.0), bw, bh, self.s(4.0));
        let close_left = self.ctl[ids.min].b.x;
        let (account, _) = super::rafa::Rafa::top_right(k, close_left);
        self.ctl[ids.account].b = account;
        match &self.rafa {
            Some(r) => self.card_area = r.card_rect(k, w, h),
            None => self.relayout = true,
        }
    }

    /// Puts the Rafa shell back after `window.rs` took it out, and runs a layout that was asked for meanwhile.
    pub fn give_back_rafa(&mut self, r: super::rafa::Rafa) {
        self.rafa = Some(r);
        if std::mem::take(&mut self.relayout) {
            self.layout();
        }
    }

    fn layout_shell(&mut self, w: i32, h: i32) -> Rect {
        let play = self.current_is_play();
        let ids = self.ids.clone();
        for &t in &ids.tiles {
            self.ctl[t].visible = false;
        }
        self.ctl[ids.arrow_prev].visible = false;
        self.ctl[ids.arrow_next].visible = false;
        self.ctl[ids.menu].visible = false;
        let mut plates: Vec<Plate> = Vec::new();
        let cards = match self.shell() {
            "showcase" => self.layout_showcase(w, h, &mut plates, play),
            "dashboard" => self.layout_dashboard(w, h, &mut plates, play),
            _ => self.layout_library(w, h, &mut plates, play),
        };
        let size = (w, h);
        self.hero.set_plates(plates, size.0, size.1);
        cards
    }

    fn layout_showcase(&mut self, w: i32, h: i32, plates: &mut Vec<Plate>, play: bool) -> Rect {
        let ids = self.ids.clone();
        let k = self.k;
        let z = move |v: f32| (v * k).round() as i32;
        let (top_h, foot_h) = (z(60.0), z(36.0));
        let line = Color::argb(30, 255, 255, 255);
        let pl = |r: RectF, fill: Color| Plate { r, fill, ..Plate::default() };
        plates.push(pl(RectF::new(0.0, 0.0, w as f32, top_h as f32), Color::argb(178, 9, 9, 11)));
        plates.push(pl(RectF::new(0.0, (top_h - 1) as f32, w as f32, 1.0), line));
        plates.push(pl(RectF::new(0.0, (h - foot_h) as f32, w as f32, foot_h as f32), Color::argb(210, 9, 9, 11)));
        plates.push(pl(RectF::new(0.0, (h - foot_h) as f32, w as f32, 1.0), line));
        self.caption_buttons(w, (top_h - z(30.0)) / 2, z(38.0), z(30.0), z(10.0));
        self.ctl[ids.brand].b.h = z(34.0);
        let bw = self.with_measure(|c| self.ctl[ids.brand].brand_width(c));
        self.ctl[ids.brand].b = Rect::new(z(22.0), (top_h - z(34.0)) / 2, bw, z(34.0));
        let mut x = self.ctl[ids.brand].b.right() + z(30.0);
        for &t in &ids.tabs {
            let (tw, th_) = self.tab_pref(t);
            self.ctl[t].b = Rect::new(x, (top_h - th_) / 2, tw, th_);
            x += tw + z(4.0);
        }
        let ab = z(36.0);
        let minl = self.ctl[ids.min].b.x;
        self.ctl[ids.account].b = Rect::new(minl - z(14.0) - ab, (top_h - ab) / 2, ab, ab);
        self.place_chip(ids.status_chip, 0, 0);
        let cs = self.ctl[ids.status_chip].b;
        self.ctl[ids.status_chip].b = Rect::new(self.ctl[ids.account].b.x - z(14.0) - cs.w, (top_h - cs.h) / 2, cs.w, cs.h);
        // the footer
        let fy = h - foot_h;
        let (fw, fh) = self.with_measure(|c| self.ctl[ids.folder].measure_label(c, w * 2 / 3));
        self.ctl[ids.folder].b = Rect::new(z(22.0), fy + (foot_h - fh) / 2, fw.min(w * 2 / 3), fh);
        let (vw, vh) = self.with_measure(|c| self.ctl[ids.foot_right].measure_label(c, w / 3));
        self.ctl[ids.foot_right].b = Rect::new(w - z(22.0) - vw, fy + (foot_h - vh) / 2, vw, vh);
        let cards = Rect::new(z(40.0), top_h + z(24.0), z(200.0).max(w - z(80.0)), z(200.0).max(fy - z(24.0) - top_h - z(24.0)));
        if !play {
            return cards;
        }
        // the play card, bottom right
        let (pad, cw) = (z(22.0), z(392.0));
        let ch = pad + z(40.0) + z(14.0) + z(64.0) + z(14.0) + z(20.0) + z(14.0) + 1 + z(14.0) + z(44.0) + pad;
        let (cx, cy) = (w - z(36.0) - cw, fy - z(28.0) - ch);
        plates.push(Plate { r: RectF::new(cx as f32, cy as f32, cw as f32, ch as f32), radius: z(16.0) as f32, fill: Color::argb(224, 14, 14, 16), line: Color::argb(40, 255, 255, 255), ..Plate::default() });
        let (ix, iw) = (cx + pad, cw - pad * 2);
        let mut y = cy + pad;
        self.ctl[ids.console_switch].b = Rect::new(ix, y, iw, z(40.0));
        y += z(40.0) + z(14.0);
        self.ctl[ids.play].b = Rect::new(ix, y, iw, z(64.0));
        y += z(64.0) + z(14.0);
        let (ow, oh) = self.with_measure(|c| self.ctl[ids.options_link].measure_label(c, iw / 2));
        self.ctl[ids.options_link].b = Rect::new(ix + iw - ow, y + (z(20.0) - oh) / 2, ow, oh);
        let bh = self.with_measure(|c| self.ctl[ids.build_line].measure_label(c, iw).1);
        self.place(ids.build_line, ix, y + (z(20.0) - bh) / 2, iw - ow - z(12.0));
        y += z(20.0) + z(14.0);
        plates.push(Plate { r: RectF::new(ix as f32, y as f32, iw as f32, 1.0), fill: Color::argb(34, 255, 255, 255), ..Plate::default() });
        y += 1 + z(14.0);
        let half = iw / 2;
        self.place(ids.last_caption, ix, y, half - z(8.0));
        let lb = self.ctl[ids.last_caption].b.bottom();
        self.place(ids.last_value, ix, lb + z(4.0), half - z(8.0));
        self.place(ids.pt_caption, ix + half, y, half);
        let pb = self.ctl[ids.pt_caption].b.bottom();
        self.place(ids.pt_value, ix + half, pb + z(4.0), half);
        // the left: the title, what's new, the settings line and the state
        let left = z(56.0);
        let col_w = z(200.0).max(z(560.0).min(cx - left - z(40.0)));
        let title_h = ((h as f32 * 0.22) as i32).clamp(z(110.0), z(190.0));
        let ty = top_h + ((h - z(800.0)) / 3 + z(56.0)).clamp(z(32.0), z(200.0));
        self.place_title(left, ty, title_h, col_w);
        y = self.ctl[ids.title].b.bottom() + z(20.0);
        self.place_chip(ids.news_chip, left, y);
        y = self.ctl[ids.news_chip].b.bottom() + z(16.0);
        self.place(ids.sub, left, y, col_w);
        let sb = self.ctl[ids.sub].b.bottom();
        self.place(ids.status, left, sb + z(6.0), col_w);
        // quick access along the bottom
        let (gap, tile_h, row_left) = (z(14.0), z(96.0), z(36.0));
        let avail = cx - z(24.0) - row_left;
        let n = ((avail + gap) / (z(228.0) + gap)).clamp(1, ids.tiles.len() as i32);
        let tw = (avail - gap * (n - 1)) / n;
        let ty_top = fy - z(28.0) - tile_h;
        self.place(ids.section_label, row_left + z(2.0), ty_top - z(26.0), avail);
        let room = self.ctl[ids.status].b.bottom() < self.ctl[ids.section_label].b.y - z(10.0) && avail > z(150.0);
        self.ctl[ids.section_label].visible = room;
        for (i, &t) in ids.tiles.iter().enumerate() {
            self.ctl[t].visible = room && (i as i32) < n;
            if (i as i32) < n {
                self.ctl[t].b = Rect::new(row_left + i as i32 * (tw + gap), ty_top, tw, tile_h);
            }
        }
        cards
    }

    fn layout_dashboard(&mut self, w: i32, h: i32, plates: &mut Vec<Plate>, play: bool) -> Rect {
        let ids = self.ids.clone();
        let t = th();
        let k = self.k;
        let z = move |v: f32| (v * k).round() as i32;
        let (m, top_h, right_w, gap) = (z(24.0), z(66.0), z(300.0), z(20.0));
        self.caption_buttons(w, (top_h - z(30.0)) / 2, z(38.0), z(30.0), z(10.0));
        self.ctl[ids.brand].b.h = z(34.0);
        let bw = self.with_measure(|c| self.ctl[ids.brand].brand_width(c));
        self.ctl[ids.brand].b = Rect::new(m, (top_h - z(34.0)) / 2, bw, z(34.0));
        let (gw, gh) = self.with_measure(|c| self.ctl[ids.game_name].measure_label(c, w / 3));
        let gx = self.ctl[ids.brand].b.right() + z(40.0);
        self.ctl[ids.game_name].b = Rect::new(gx, (top_h - gh) / 2, gw, gh);
        let gb = self.ctl[ids.game_name].b;
        plates.push(Plate { r: RectF::new(gb.x as f32, (gb.bottom() + z(8.0)) as f32, gw as f32, z(2.0) as f32), fill: t.p().accent, ..Plate::default() });
        let ab = z(36.0);
        let minl = self.ctl[ids.min].b.x;
        self.ctl[ids.account].b = Rect::new(minl - z(20.0) - ab, (top_h - ab) / 2, ab, ab);
        let mut x = self.ctl[ids.account].b.x - z(22.0);
        for &tb in ids.tabs.iter().rev() {
            let (tw, th_) = self.tab_pref(tb);
            x -= tw;
            self.ctl[tb].b = Rect::new(x, (top_h - th_) / 2, tw, th_);
            x -= z(18.0);
        }
        if !play {
            let frame = Rect::new(m, top_h, w - m * 2, h - top_h - m);
            plates.insert(0, Plate { r: frame.f(), radius: z(18.0) as f32, fill: t.p().window, outside: true, ..Plate::default() });
            plates.push(Plate { r: frame.f(), radius: z(18.0) as f32, fill: Color::argb(120, 0, 0, 0), ..Plate::default() });
            return frame.inflate(-z(20.0), -z(20.0));
        }
        let avail = h - top_h - m;
        let label_h = z(30.0) + z(12.0) + z(20.0);
        let poster_h = (avail - z(390.0) - label_h).clamp(z(120.0), z(214.0));
        let posters = avail - poster_h - label_h >= z(330.0);
        let card_h = if posters { avail - poster_h - label_h } else { avail };
        let card = Rect::new(m, top_h, w - m * 2 - right_w - gap, card_h);
        plates.push(Plate { r: card.f(), radius: z(18.0) as f32, fill: t.p().window, outside: true, ..Plate::default() });
        plates.push(Plate { r: card.f(), radius: z(18.0) as f32, shade_left: 210, shade_bottom: 140, ..Plate::default() });
        let (ix, iw) = (card.x + z(36.0), z(240.0).max(card.w * 3 / 5));
        let mut y = card.y + z(30.0);
        self.place_chip(ids.state_chip, ix, y);
        let sr = self.ctl[ids.state_chip].b.right();
        self.place_chip(ids.news_chip, sr + z(8.0), y);
        y = self.ctl[ids.state_chip].b.bottom() + z(16.0);
        self.place_title(ix, y, (card_h * 3 / 10).clamp(z(70.0), z(140.0)), iw);
        let tb = self.ctl[ids.title].b.bottom();
        self.place(ids.sub, ix, tb + z(12.0), iw);
        let by = card.bottom() - z(28.0) - z(52.0);
        self.ctl[ids.play].b = Rect::new(ix, by, z(196.0), z(52.0));
        let pr = self.ctl[ids.play].b.right();
        self.ctl[ids.console].b = Rect::new(pr + z(10.0), by, z(210.0), z(52.0));
        let cr = self.ctl[ids.console].b.right();
        self.ctl[ids.menu].b = Rect::new(cr + z(10.0), by, z(52.0), z(52.0));
        self.ctl[ids.menu].visible = true;
        let (sw, sh) = self.with_measure(|c| self.ctl[ids.status].measure_label(c, iw));
        let sb = self.ctl[ids.sub].b.bottom();
        self.ctl[ids.status].b = Rect::new(ix, (sb + z(8.0)).max(by - z(14.0) - sh), sw.min(iw), sh);
        // the status column
        let (rx, pad) = (card.right() + gap, z(20.0));
        let rw = w - m - rx;
        let rin = rw - pad * 2;
        y = top_h + pad;
        self.place(ids.panel_title, rx + pad, y, rin);
        y = self.ctl[ids.panel_title].b.bottom() + z(14.0);
        for (cap, val) in [(ids.pt_caption, ids.pt_value), (ids.last_caption, ids.last_value), (ids.build_caption, ids.build_value), (ids.folder_caption, ids.folder)] {
            self.place(cap, rx + pad, y, rin);
            let cb = self.ctl[cap].b.bottom();
            self.place(val, rx + pad, cb + z(4.0), rin);
            y = self.ctl[val].b.bottom() + z(14.0);
        }
        plates.push(Plate { r: RectF::new(rx as f32, top_h as f32, rw as f32, (y - top_h + z(6.0)) as f32), radius: z(14.0) as f32, fill: t.p().surface, line: t.p().surface_line, ..Plate::default() });
        let uy = y + z(6.0) + z(16.0);
        self.place(ids.updates_title, rx + pad, uy + pad, rin);
        let ub = self.ctl[ids.updates_title].b.bottom();
        self.place(ids.updates_text, rx + pad, ub + z(10.0), rin);
        let utb = self.ctl[ids.updates_text].b.bottom();
        self.place(ids.check_link, rx + pad, utb + z(12.0), rin);
        let uh = self.ctl[ids.check_link].b.bottom() + pad - uy;
        let updates = uy + uh <= h - m;
        for id in [ids.updates_title, ids.updates_text, ids.check_link] {
            self.ctl[id].visible = updates;
        }
        if updates {
            plates.push(Plate { r: RectF::new(rx as f32, uy as f32, rw as f32, uh as f32), radius: z(14.0) as f32, fill: t.p().surface, line: t.p().surface_line, ..Plate::default() });
        }
        // the shortcuts, as posters under the card
        self.ctl[ids.section_label].visible = posters;
        if posters {
            self.place(ids.section_label, m + z(2.0), card.bottom() + z(20.0), card.w);
            let pg = z(16.0);
            let py = self.ctl[ids.section_label].b.bottom() + z(12.0);
            let n = ((card.w + pg) / (z(150.0) + pg)).clamp(1, ids.tiles.len() as i32);
            let tw = (card.w - pg * (n - 1)) / n;
            for i in 0..n {
                let tid = ids.tiles[i as usize];
                self.ctl[tid].visible = true;
                self.ctl[tid].b = Rect::new(m + i * (tw + pg), py, tw, h - m - py);
            }
        }
        Rect::new(m, top_h, w - m * 2, h - top_h - m).inflate(-z(20.0), -z(20.0))
    }

    fn layout_library(&mut self, w: i32, h: i32, plates: &mut Vec<Plate>, play: bool) -> Rect {
        let ids = self.ids.clone();
        let t = th();
        let k = self.k;
        let z = move |v: f32| (v * k).round() as i32;
        let (rail_w, top, rm) = (z(72.0), z(118.0), z(40.0));
        let lx = rail_w + z(40.0);
        self.caption_buttons(w, 0, z(38.0), z(30.0), 0);
        self.ctl[ids.brand].b = Rect::new((rail_w - z(40.0)) / 2, z(22.0), z(40.0), z(40.0));
        let mut ty = z(104.0);
        for &tb in &ids.tabs {
            let (tw, th_) = self.tab_pref(tb);
            self.ctl[tb].b = Rect::new((rail_w - tw) / 2, ty, tw, th_);
            ty += th_ + z(10.0);
        }
        let ab = z(40.0);
        self.ctl[ids.account].b = Rect::new(w - rm - ab, z(48.0), ab, ab);
        self.place(ids.head_kicker, lx + z(2.0), z(30.0), w - lx);
        self.ctl[ids.head_title].text = t.case(&if play { lang::t("LIBRARY") } else { lang::t(self.page.label()) });
        let kb = self.ctl[ids.head_kicker].b.bottom();
        self.place(ids.head_title, lx, kb, w - lx - z(200.0));
        let cards = Rect::new(lx, top, w - lx - rm, h - top - z(36.0));
        if !play {
            plates.push(Plate { r: RectF::default(), fill: t.p().window, outside: true, ..Plate::default() });
            plates.push(Plate { r: RectF::new(0.0, 0.0, rail_w as f32, h as f32), fill: Color::rgb(17, 17, 17), ..Plate::default() });
            return cards;
        }
        let bh = ((h as f32 * 0.43) as i32).clamp(z(240.0), z(350.0));
        let banner = Rect::new(lx, top, w - lx - rm, bh);
        plates.push(Plate { r: banner.f(), radius: z(20.0) as f32, fill: t.p().window, outside: true, ..Plate::default() });
        plates.push(Plate { r: banner.f(), radius: z(20.0) as f32, shade_left: 200, shade_bottom: 150, ..Plate::default() });
        plates.push(Plate { r: RectF::new(0.0, 0.0, rail_w as f32, h as f32), fill: Color::rgb(17, 17, 17), ..Plate::default() });
        let (ix, iw) = (banner.x + z(32.0), z(220.0).max(banner.w / 2));
        self.place_chip(ids.state_chip, ix, banner.y + z(28.0));
        let sb = self.ctl[ids.state_chip].b.bottom();
        self.place_title(ix, sb + z(14.0), (bh * 34 / 100).clamp(z(70.0), z(124.0)), iw);
        let tb = self.ctl[ids.title].b.bottom();
        self.place(ids.sub, ix, tb + z(10.0), iw);
        let sub_b = self.ctl[ids.sub].b.bottom();
        self.place(ids.status, ix, sub_b + z(4.0), iw);
        let (pr, pb) = (banner.right() - z(28.0), banner.bottom() - z(24.0));
        self.ctl[ids.play].b = Rect::new(pr - z(180.0), pb - z(54.0), z(180.0), z(54.0));
        let pl = self.ctl[ids.play].b;
        self.ctl[ids.menu].b = Rect::new(pl.x - z(10.0) - z(54.0), pl.y, z(54.0), z(54.0));
        self.ctl[ids.menu].visible = true;
        let ml = self.ctl[ids.menu].b.x;
        self.ctl[ids.console].b = Rect::new(ml - z(10.0) - z(200.0), pl.y, z(200.0), z(54.0));
        let cl = self.ctl[ids.console].b.x;
        let fw = z(80.0).max(cl - ix - z(24.0));
        let (fw2, fh) = self.with_measure(|c| self.ctl[ids.folder].measure_label(c, fw));
        self.ctl[ids.folder].b = Rect::new(ix, pb - fh - z(2.0), fw2.min(fw), fh);
        let (_, vh) = self.with_measure(|c| self.ctl[ids.pt_value].measure_label(c, z(300.0)));
        self.place_right(ids.pt_value, pr, pl.y - z(14.0) - vh, z(300.0));
        let (_, chh) = self.with_measure(|c| self.ctl[ids.pt_caption].measure_label(c, z(300.0)));
        let vt = self.ctl[ids.pt_value].b.y;
        self.place_right(ids.pt_caption, pr, vt - z(4.0) - chh, z(300.0));
        // the shortcuts, as posters on the page
        self.place(ids.section_label, lx + z(2.0), banner.bottom() + z(26.0), banner.w);
        let py = self.ctl[ids.section_label].b.bottom() + z(14.0);
        let ph = z(300.0).min(h - z(28.0) - py);
        let posters = ph >= z(120.0);
        self.ctl[ids.section_label].visible = posters;
        if posters {
            let pg = z(18.0);
            let n = ids.tiles.len() as i32;
            let tw = ((banner.w - pg * (n - 1)) / n).min((ph as f32 * 0.95) as i32);
            for (i, &tid) in ids.tiles.iter().enumerate() {
                self.ctl[tid].visible = true;
                self.ctl[tid].b = Rect::new(lx + i as i32 * (tw + pg), py, tw, ph);
            }
        }
        cards
    }

    // ---------------------------------------------------------------------------------------------
    // Pages
    // ---------------------------------------------------------------------------------------------

    pub fn show_page(&mut self, page: Page) {
        let changed = self.page != page;
        self.page = page;
        for (i, p) in PAGES.iter().enumerate() {
            let id = self.ids.tabs[i];
            self.ctl[id].set_selected(*p == page, changed);
            if !changed {
                self.ctl[id].sel.set(*p == page);
            }
        }
        self.layout();
        if changed && page == Page::Play {
            self.animate_play();
        }
        if changed {
            if let Some((_, v)) = self.page_views.iter_mut().find(|(p, _)| *p == page) {
                v.opened();
            }
        }
    }

    fn animate_play(&mut self) {
        let ids = self.ids.clone();
        let mut i = 0.0;
        let mut list = vec![ids.title, ids.play, ids.menu, ids.console, ids.sub, ids.status, ids.folder, ids.pt_caption, ids.pt_value];
        list.extend(self.shell_play.clone());
        for id in list {
            if self.ctl[id].visible && !self.shell_chrome.contains(&id) {
                self.ctl[id].slide = Some(Slide::new(-self.z(22.0), 0, 340.0, i * 30.0));
                i += 1.0;
            }
        }
        let mut j = 0.0;
        for &t in &ids.tiles {
            if self.ctl[t].visible {
                self.ctl[t].slide = Some(Slide::new(0, self.z(28.0), 380.0, 70.0 + j * 60.0));
                j += 1.0;
            }
        }
    }

    /// Eases the window's play controls in (the opening, as the page change does).
    pub fn play_intro(&mut self) {
        self.animate_play();
    }

    pub fn card_rect(&self) -> Rect {
        let a = self.card_area;
        match self.shell() {
            "classic" if self.page == Page::Settings || self.page == Page::Crash || self.page == Page::Best => Rect::new(a.x, a.y, a.w.min(self.z(940.0)), a.h),
            _ => a,
        }
    }

    /// The card's body in the card's own pixels: Ignition's `DarkCard` body, under the `DialogHeader`
    /// (136 high in Classic, 86 in Showcase and Dashboard; 48 and no title in Library, where the page's
    /// big title says it) with the padding `(TextLeft, 12, 44, 26)`.
    pub fn body_in_card(&self) -> Rect {
        let k = self.k;
        let s = |v: f32| (v * k).round() as i32;
        let card = self.card_rect();
        let shell = self.shell();
        if shell == "rafa" {
            return super::rafa::Rafa::body_in_card(k, card);
        }
        let text_left = if shell == "classic" { s(120.0) } else { s(36.0) };
        let header = if shell == "classic" { s(136.0) } else if shell == "library" { s(48.0) } else { s(86.0) };
        let top = header + s(12.0);
        Rect::new(text_left, top, card.w - text_left - s(44.0), card.h - top - s(26.0))
    }

    /// The body in the window's pixels.
    pub fn body_rect(&self) -> Rect {
        let b = self.body_in_card();
        let card = self.card_rect();
        Rect::new(self.hero_x() + card.x + b.x, card.y + b.y, b.w, b.h)
    }
}

/// The account button's content: the account in use, its name and its picture (`AccountButton.Show`).
pub fn account_kind() -> Kind {
    let a = crate::ui_logic::accounts::current();
    let picture = super::art::decode(&a.picture(), 128).map(std::rc::Rc::new);
    Kind::Account { name: a.name, picture }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build 41: clicking Library in the Rafa sidebar laid out the Library design's controls (shortcut cards,
    /// console box, PLAY) over the Rafa page, because the window takes `rafa` out while it handles input and
    /// `layout()` read its absence as another design.
    #[test]
    fn a_page_change_while_the_rafa_shell_is_taken_out_keeps_the_rafa_layout() {
        super::super::design::force("rafa", None);
        if th().d.shell() != "rafa" {
            return; // another design was read first in this test process
        }
        let dir = std::env::temp_dir().join("mangrove-test-no-game");
        let mut app = App::new(PlayModel::read(&dir, false), 96.0);
        app.width = 1400;
        app.height = 860;
        app.layout();
        let ids = app.ids.clone();
        let keep = [ids.min, ids.max, ids.close, ids.account];
        let r = app.rafa.take().expect("the Rafa design has its shell");
        app.show_page(Page::Saves);
        app.show_page(Page::Play);
        let shown: Vec<Id> = (0..app.ctl.len()).filter(|&i| app.ctl[i].visible && !keep.contains(&i)).collect();
        assert!(shown.is_empty(), "controls of another design shown: {shown:?}");
        assert!(app.relayout);
        app.give_back_rafa(r);
        assert!(!app.relayout);
        assert!(app.card_area.w > 0 && app.card_area.h > 0);
    }
}
