// Ported from Ignition's ModsPage.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The Mods tab's page, laid out like a mod site: a strip along the top with the switch that turns every mod
//! on or off, a search box and filters, then a grid of mod cards (cover, name, author, summary, category;
//! `ModViews.cs`: `ModGrid`, `ModViewBar`, and `ModOrderList` here as the Switches view). A card opens the
//! mod's own page: a big cover, its state, the switch, the whole description.
//!
//! What differs in Mangrove: the mods are the three built into the program (Money menu, First person, PC
//! key icons), each a switch the game reads at its start (`ui_logic::mods`), and Menyoo DX12, which its
//! own sub-page (`menyoo_page`, the third pill, which its card opens) downloads and installs on the
//! player's click and which has a switch like them once installed. There is no VISE and no load order,
//! so the cards of Ignition's other mods read "Not in Mangrove" with the reason, and the Updates and
//! Save files filters, Install and the arrows of the load order are left out. `savesOnly` is the
//! save browser of the Saves tab (`SaveBrowserWindow.cs`): the same grid, over the catalog's save
//! files, of which there are none yet. Based on Ignition by zro (MIT).
//!
//! The Mangrove folder's mods folder and portwatch's catalogue (`ui_logic::mods`): every mod of the
//! catalogue has a card (name, author, summary, licence, its page); one with a pinned download has
//! INSTALL, which asks first (third-party code, not reviewed or tested by Mangrove, running with
//! the player's rights) and then downloads, checks and unpacks it into `mods\<id>\`
//! (`ui_logic::mod_install`, on a thread); installed it has the same switch as the built-in mods
//! and UNINSTALL. The mods folder's own `.dll`/`.asi` files and folders get cards with switches
//! too. "Open mods folder" opens it; "All mods off" pauses every mod at once (the switch "Mods on"
//! brings back the ones that were on), for a mod that stops the game from starting.

use super::anim::mix;
use super::controls::Canvas;
use super::gdi::FontSpec;
use super::gdip::{Color, Image, Pen, Rect, RectF};
use super::lang;
use super::mods_kit::*;
use super::page::{Cursor, PageEvent};
use super::theme::th;
use crate::ui_logic::mod_install;
use crate::ui_logic::mods::{self, ModInfo};
use crate::ui_logic::vise;

/// What a confirm dialog's button asked for (the dialogs answer through an inbox).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ask {
    Install(String),
    Uninstall(String),
}

/// What the action pill of a mod's page does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    None,
    Install,
    Switch,
}

/// An install on its thread: the mod's id and name, the bytes so far, and its answer.
struct Installing {
    id: String,
    name: String,
    bytes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    of: u64,
    job: Job<Result<mod_install::Installed, String>>,
}

const SIZES: [f32; 3] = [180.0, 240.0, 330.0];
const LIST_PIC: [f32; 3] = [56.0, 80.0, 112.0];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Installed,
    Switches,
}

#[derive(Default, Clone, Copy)]
struct Lay {
    w: i32,
    h: i32,
    strip_h: i32,
    vise_text: Rect,
    search: Rect,
    pills: [Rect; 3],
    count: Rect,
    refresh: Rect,
    bar: Rect,
    bar_visible: bool,
    host: Rect,
    gw: i32,
    content_h: i32,
    empty: Rect,
    status: Rect,
    // a mod's page
    back: Rect,
    cover: Rect,
    name: Rect,
    byline: Rect,
    state: Rect,
    action: Rect,
    desc: Rect,
    link: Rect,
    remove: Rect,
    page_content: i32,
}

pub struct ModsPage {
    pub save_only: bool,
    all: Vec<ModInfo>,
    entries: Vec<mods::Entry>,
    paused: bool,
    shown: Vec<usize>,
    filter: Filter,
    vise_on: BoxCheck,
    search: TextField,
    pills: Vec<Pill>,
    refresh: Pill,
    open_folder: Pill,
    all_off: Pill,
    action: Pill,
    remove: Pill,
    asks: Inbox<Ask>,
    installing: Option<Installing>,
    as_list: bool,
    card_size: usize,
    bar_hot: Option<usize>,
    hot_card: Option<usize>,
    hot_row: Option<(usize, u8)>,
    back_hot: bool,
    link_hot: bool,
    search_hot: bool,
    scroll: Scroll,
    page_scroll: Scroll,
    open: Option<usize>,
    status: String,
    status_good: bool,
    loaded: bool,
    lay: Lay,
    k: f32,
    /// Where the page's top left is in the window.
    pub origin: (i32, i32),
    base: i32,
    subs: Vec<Pill>,
    /// The sub-page shown: 0 the mod browser, 1 ReShade (`reshade_page`), 2 Menyoo DX12
    /// (`menyoo_page`), each made the first time.
    sub: usize,
    reshade: Option<super::pages::CardView>,
    menyoo: Option<super::pages::CardView>,
    pub busy: bool,
    pub changed: bool,
    /// The card pictures read so far, by file name (`None`: not there yet, looked at again when drawn).
    covers: std::cell::RefCell<std::collections::HashMap<String, Option<std::rc::Rc<Image>>>>,
}

/// Whether the cards of Ignition's mods that Mangrove does not offer are listed (they are not: a card that
/// can only say "Not in Mangrove" is clutter; the state, the reason and the page are kept for a catalog
/// that has them).
const SHOW_NOT_IN_MANGROVE: bool = false;

fn matches(m: &ModInfo, q: &str) -> bool {
    let q = q.to_lowercase();
    [&m.name, &m.author, &m.summary, &m.category].iter().any(|x| x.to_lowercase().contains(&q))
}

pub fn is_save_file(m: &ModInfo) -> bool {
    m.category.to_lowercase().contains("save")
}

impl ModsPage {
    pub fn new(save_only: bool) -> ModsPage {
        let t = th();
        let ini = super::package::read_ini(&super::package::launcher_ini());
        let as_list = ini.get("mods_view").is_some_and(|v| v.eq_ignore_ascii_case("list"));
        let card_size = ini.get("mods_card_size").and_then(|s| ["small", "medium", "large"].iter().position(|x| x.eq_ignore_ascii_case(s))).unwrap_or(1);
        let mut pills = vec![Pill::new(&lang::t("All"), true, 10.0), Pill::new(&lang::t("Installed"), false, 10.0), Pill::new(&lang::t("Switches"), false, 10.0)];
        pills[0].prim.set(true);
        let mut p = ModsPage {
            save_only,
            all: Vec::new(),
            entries: Vec::new(),
            paused: false,
            shown: Vec::new(),
            filter: Filter::All,
            vise_on: BoxCheck::new(&lang::t("Mods on"), t.body_bold()),
            search: TextField::new(t.body()),
            pills,
            refresh: Pill::new(&lang::t("Refresh"), false, 9.75),
            open_folder: Pill::new(&lang::t("Open mods folder"), false, 9.75),
            all_off: Pill::new(&lang::t("All mods off"), false, 9.75),
            action: Pill::new("", true, 11.0),
            remove: Pill::new(&lang::t("Uninstall"), false, 11.0),
            asks: inbox(),
            installing: None,
            as_list,
            card_size,
            bar_hot: None,
            hot_card: None,
            hot_row: None,
            back_hot: false,
            link_hot: false,
            search_hot: false,
            scroll: Scroll::default(),
            page_scroll: Scroll::default(),
            open: None,
            status: String::new(),
            status_good: true,
            loaded: false,
            lay: Lay::default(),
            k: 1.0,
            origin: (0, 0),
            base: 0,
            subs: vec![Pill::new(&lang::t("Mod browser"), true, 11.0), Pill::new("ReShade", false, 11.0), Pill::new("Menyoo DX12", false, 11.0)],
            sub: 0,
            reshade: None,
            menyoo: None,
            busy: false,
            changed: false,
            covers: Default::default(),
        };
        p.load();
        p
    }

    /// `Opened`: the catalog and the switches as they are now.
    pub fn opened(&mut self) {
        self.load();
        self.vise_on.set_checked(vise::enabled(&package()), false);
        if let Some(r) = self.sub_view() {
            super::page::PageView::opened(r);
        }
    }

    /// The sub-page under the pills when it isn't the mod browser.
    fn sub_view(&mut self) -> Option<&mut super::pages::CardView> {
        match self.sub {
            1 => self.reshade.as_mut(),
            2 => self.menyoo.as_mut(),
            _ => None,
        }
    }

    fn sub_view_ref(&self) -> Option<&super::pages::CardView> {
        match self.sub {
            1 => self.reshade.as_ref(),
            2 => self.menyoo.as_ref(),
            _ => None,
        }
    }

    /// Shows the mod browser (0), ReShade (1) or Menyoo DX12 (2) under the pills (`PillRadio`'s
    /// `CheckedChanged`).
    pub fn show_sub(&mut self, i: usize) {
        if self.save_only || i == self.sub || i > 2 {
            return;
        }
        self.sub = i;
        for (j, p) in self.subs.iter_mut().enumerate() {
            p.set_primary(j == i, true);
        }
        let view = match i {
            1 => Some(self.reshade.get_or_insert_with(|| super::pages::CardView::new(super::reshade_page::reshade_page()))),
            2 => Some(self.menyoo.get_or_insert_with(|| super::pages::CardView::new(super::menyoo_page::menyoo_page()))),
            _ => None,
        };
        if let Some(r) = view {
            super::page::PageView::opened(r);
        }
    }

    fn load(&mut self) {
        let pkg = package();
        if !self.save_only && !cfg!(test) {
            // the launcher makes the mods folder (with its README) when it is missing
            let _ = mods::ensure_folder(&pkg.root);
        }
        self.all = mods::catalog();
        if self.save_only {
            self.all.retain(is_save_file);
        }
        self.entries = mods::list(&pkg);
        if !self.save_only {
            // the mods folder's own files and folders: a card each
            for e in self.entries.iter().filter(|e| e.in_folder()) {
                if !self.all.iter().any(|m| m.id == e.id) {
                    self.all.push(folder_card(e));
                }
            }
        }
        self.paused = !vise::enabled(&pkg);
        self.vise_on.set_checked(!self.paused, false);
        self.loaded = true;
        self.refilter();
    }

    fn entry(&self, id: &str) -> Option<&mods::Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    fn installed(&self, m: &ModInfo) -> bool {
        m.in_mangrove && self.entry(&m.id).is_some()
    }

    /// What the action pill of the mod's page does: INSTALL for a catalogue mod with a download that
    /// is not installed, the switch for one that is (and the built-in ones).
    fn action_of(&self, m: &ModInfo) -> Action {
        if self.installed(m) {
            Action::Switch
        } else if m.install.is_some() {
            Action::Install
        } else {
            Action::None
        }
    }

    fn off(&self, m: &ModInfo) -> bool {
        self.entry(&m.id).is_some_and(|e| !e.on)
    }

    fn refilter(&mut self) {
        let q = self.search.value();
        let q = q.trim();
        self.shown = (0..self.all.len())
            .filter(|&i| {
                let m = &self.all[i];
                (SHOW_NOT_IN_MANGROVE || m.in_mangrove || m.catalogue) && (q.is_empty() || matches(m, q)) && (self.filter != Filter::Installed || self.installed(m))
            })
            .collect();
        self.scroll.offset = 0;
    }

    /// A mod's card picture: its file of `art/thumbs`, read the first time it is there.
    /// A mod without a picture of its own gets one of the launcher's backgrounds, the same one each time.
    fn cover(&self, m: &ModInfo) -> Option<std::rc::Rc<Image>> {
        let own = !m.thumb.is_empty() && super::art::dir().join("thumbs").join(&m.thumb).is_file();
        let key = if own {
            format!("thumbs/{}", m.thumb)
        } else {
            let n = m.id.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 12 + 1;
            format!("backgrounds/background{n}.jpg")
        };
        let mut cache = self.covers.borrow_mut();
        if let Some(img) = cache.get(&key) {
            return img.clone();
        }
        let path = super::art::dir().join(&key);
        let img = if path.is_file() { super::art::decode(&path, 960).map(std::rc::Rc::new) } else { None };
        cache.insert(key, img.clone());
        img
    }

    fn say(&mut self, text: &str, good: bool) {
        self.status = text.to_owned();
        self.status_good = good;
    }

    // ------------------------------------------------------------------------------ actions

    fn change(&mut self, id: &str) {
        if self.busy {
            return;
        }
        if game_running() {
            self.say(&lang::t("Stop the game first. Mods can only change while it isn't running."), false);
            return;
        }
        let pkg = package();
        let on_now = self.entry(id).is_some_and(|e| e.on);
        let name = self.all.iter().find(|m| m.id == id).map_or(id.to_owned(), |m| m.name.clone());
        match mods::set_enabled(&pkg, id, !on_now) {
            Ok(()) => {
                let t = if on_now { lang::f("{0} is off. It stays installed but doesn't load.", &[&name]) } else { lang::f("{0} is on. The game uses it the next time it starts.", &[&name]) };
                self.say(&t, true);
                self.changed = true;
                signal("mods");
            }
            Err(e) => self.say(&e, false),
        }
        self.entries = mods::list(&pkg);
        self.paused = !vise::enabled(&pkg);
        self.vise_on.set_checked(!self.paused, true);
        self.refilter();
    }

    /// INSTALL: asks first (the warning), then the inbox starts it in [`Self::step`].
    fn ask_install(&mut self, m: &ModInfo) {
        if self.busy || self.installing.is_some() {
            return;
        }
        if game_running() {
            self.say(&lang::t("Stop the game first. Mods can only change while it isn't running."), false);
            return;
        }
        let (asks, id) = (self.asks.clone(), m.id.clone());
        confirm(&lang::f("Install {0}?", &[&m.name]), &mod_install::warning(m), &[&lang::t("Install"), &lang::t("Cancel")], 0, 1, move |b| {
            if b == 0 {
                asks.borrow_mut().push(Ask::Install(id));
            }
        });
    }

    fn ask_uninstall(&mut self, m: &ModInfo) {
        if self.busy || self.installing.is_some() {
            return;
        }
        if game_running() {
            self.say(&lang::t("Stop the game first. Mods can only change while it isn't running."), false);
            return;
        }
        let (asks, id) = (self.asks.clone(), m.id.clone());
        let place = mod_install::place_of(&package(), &m.id);
        let body = if place == m.id {
            lang::f("Its folder mods\\{0} is deleted. You can install it again from here.", &[&m.id])
        } else {
            lang::f("What it put in mods\\{0} is deleted. You can install it again from here.", &[&place])
        };
        confirm(&lang::f("Uninstall {0}?", &[&m.name]), &body, &[&lang::t("Uninstall"), &lang::t("Cancel")], 0, 1, move |b| {
            if b == 0 {
                asks.borrow_mut().push(Ask::Uninstall(id));
            }
        });
    }

    /// The asks of the dialogs: an install starts on its thread, an uninstall is done now.
    fn take_asks(&mut self) -> bool {
        let asks: Vec<Ask> = self.asks.borrow_mut().drain(..).collect();
        let any = !asks.is_empty();
        for a in asks {
            match a {
                Ask::Install(id) => {
                    let Some(m) = self.all.iter().find(|m| m.id == id).cloned() else { continue };
                    let Some(inst) = &m.install else { continue };
                    let of = inst.files.iter().map(|f| f.size).sum();
                    let bytes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let (b2, pkg, name) = (bytes.clone(), package(), m.name.clone());
                    let job = Job::spawn(move || {
                        let cancel = std::sync::atomic::AtomicBool::new(false);
                        mod_install::install(&pkg, &m, &mut |n, _| b2.store(n, std::sync::atomic::Ordering::Relaxed), &cancel)
                    });
                    self.busy = true;
                    self.say(&lang::f("Downloading {0}...", &[&name]), true);
                    self.installing = Some(Installing { id, name, bytes, of, job });
                }
                Ask::Uninstall(id) => {
                    let name = self.all.iter().find(|m| m.id == id).map_or(id.clone(), |m| m.name.clone());
                    match mod_install::uninstall(&package(), &id) {
                        Ok(()) => {
                            self.say(&lang::f("{0} is uninstalled.", &[&name]), true);
                            signal("mods");
                        }
                        Err(e) => self.say(&e, false),
                    }
                    self.load();
                }
            }
        }
        any
    }

    /// The install on its thread: its progress in the status line, then its answer.
    fn step_install(&mut self) -> bool {
        let Some(i) = &self.installing else { return false };
        match i.job.take() {
            None => {
                let n = i.bytes.load(std::sync::atomic::Ordering::Relaxed);
                let built = self.all.iter().any(|m| m.id == i.id && m.install.as_ref().is_some_and(|x| x.run.is_some()));
                let t = if built && i.of > 0 && n >= i.of {
                    lang::f("Installing {0}: its installer is building the mod from your game's files (a few minutes)", &[&i.name])
                } else {
                    lang::f("Downloading {0}: {1} of {2} MB", &[&i.name, &format!("{:.1}", n as f64 / 1048576.0), &format!("{:.1}", i.of as f64 / 1048576.0)])
                };
                if t != self.status {
                    self.say(&t, true);
                    return true;
                }
                false
            }
            Some(r) => {
                let (id, name) = (i.id.clone(), i.name.clone());
                self.installing = None;
                self.busy = false;
                match r {
                    Ok(done) => {
                        let place = done.folder.strip_prefix(mods::folder(&package().root)).map_or_else(|_| id.clone(), |p| p.display().to_string());
                        let t = lang::f("{0} is installed in mods\\{1} ({2}). It loads the next time the game starts.", &[&name, &place, &done.plugins.join(", ")]);
                        self.say(&t, true);
                        signal("mods");
                    }
                    Err(e) => self.say(&e, false),
                }
                self.load();
                true
            }
        }
    }

    /// "All mods off": every mod paused at once (the master switch), for a mod that keeps the game
    /// from starting.
    fn all_mods_off(&mut self) {
        if game_running() {
            self.say(&lang::t("Stop the game first. Mods can only change while it isn't running."), false);
            return;
        }
        match vise::set_enabled(&package(), false) {
            Ok(n) => {
                self.say(&lang::f("All mods are off ({0} turned off). The game starts without any mod; \"Mods on\" brings back the ones that were on.", &[&n]), true);
                self.changed = true;
                signal("mods");
            }
            Err(e) => self.say(&e, false),
        }
        self.load();
    }

    fn open_mods_folder(&mut self) {
        match mods::ensure_folder(&package().root) {
            Ok(dir) => crate::play::launcher::sys::open_folder(&dir),
            Err(e) => self.say(&e, false),
        }
    }

    fn toggle_vise(&mut self) {
        let want = !self.vise_on.checked;
        if game_running() {
            self.say(&lang::t("Stop the game first. Mods can only change while it isn't running."), false);
            return;
        }
        match vise::set_enabled(&package(), want) {
            Ok(_) => {
                self.say(&if want { lang::t("Mods are on. They load the next time the game starts.") } else { lang::t("Mods are off. The game starts without any mod.") }, true);
                self.changed = true;
                signal("mods");
            }
            Err(e) => self.say(&e, false),
        }
        self.load();
    }

    fn open_mod(&mut self, i: usize) {
        // Menyoo DX12's card opens its own sub-page: install, update, switch, remove
        if !self.save_only && self.all.get(i).is_some_and(|m| m.id == crate::ui_logic::menyoo::ID) {
            self.show_sub(2);
            return;
        }
        self.open = Some(i);
        self.page_scroll = Scroll::default();
        self.status.clear();
    }

    fn close_mod(&mut self) {
        self.open = None;
        self.status.clear();
    }

    // ------------------------------------------------------------------------------ layout

    fn grid_metrics(&self, k: f32, w: i32) -> (i32, i32, i32, i32, i32) {
        let gap = ((if self.as_list { 10.0 } else { 16.0 }) * k) as i32;
        let pad = (8.0 * k) as i32;
        let cols = if self.as_list { 1 } else { ((w + gap) / ((SIZES[self.card_size] * k) as i32 + gap)).max(1) };
        let cw = (w - gap * (cols - 1)) / cols;
        let ph = if self.as_list { (LIST_PIC[self.card_size] * k) as i32 } else { (cw - 2 * pad) * 9 / 16 };
        let ch = if self.as_list { ph + 2 * pad } else { pad + ph + (114.0 * k) as i32 };
        (cols, cw, ch, gap, ph)
    }

    fn grid_height(&self, k: f32, w: i32) -> i32 {
        let (cols, _, ch, gap, _) = self.grid_metrics(k, w);
        let rows = (self.shown.len() as i32 + cols - 1) / cols;
        if rows == 0 { 0 } else { rows * ch + (rows - 1) * gap + (4.0 * k) as i32 }
    }

    fn card_rect(&self, k: f32, w: i32, i: usize) -> Rect {
        let (cols, cw, ch, gap, _) = self.grid_metrics(k, w);
        let (col, row) = (i as i32 % cols, i as i32 / cols);
        Rect::new(col * (cw + gap), row * (ch + gap), cw, ch)
    }

    fn order_rows(&self) -> Vec<usize> {
        let q = self.search.value();
        let q = q.trim().to_lowercase();
        (0..self.all.len()).filter(|&i| self.installed(&self.all[i]) && (q.is_empty() || self.all[i].name.to_lowercase().contains(&q))).collect()
    }

    fn order_height(&self, k: f32, rows: usize) -> i32 {
        if rows == 0 { 0 } else { (34.0 * k) as i32 + rows as i32 * ((62.0 * k) as i32 + (8.0 * k) as i32) }
    }

    fn installed_open(&self) -> bool {
        self.open.is_some_and(|i| self.action_of(&self.all[i]) != Action::None)
    }

    fn browsing(&self) -> bool {
        self.open.is_none()
    }

    fn page_cols(&self) -> bool {
        self.save_only
    }

    fn arrange(&mut self, c: &Canvas, w: i32, h: i32) {
        let k = c.k;
        self.k = k;
        let sv = |v: f32| (v * k).round() as i32;
        let t = th();
        let mut l = Lay { w, h, ..Lay::default() };
        l.strip_h = sv(52.0);
        let mid = l.strip_h / 2;
        let top = if self.save_only { 0 } else { l.strip_h + sv(16.0) };
        let status_h = if self.status.is_empty() { 0 } else { sv(30.0) };
        let body = t.body();
        // the strip: the switch, and what it says
        if !self.save_only {
            let (cw, chh) = self.vise_on.preferred(c);
            self.vise_on.r = Rect::new(0, mid - chh / 2, cw, chh);
            let sx = cw + sv(20.0);
            let th_ = measure_wrap(c, &self.vise_text(), &body, (w - sx - sv(16.0)).max(sv(100.0)));
            l.vise_text = Rect::new(sx, mid - th_ / 2, (w - sx - sv(16.0)).max(sv(100.0)), th_ + 4);
        }
        self.vise_on.visible = !self.save_only;
        let browsing = self.browsing();
        let order = self.filter == Filter::Switches && !self.save_only;
        if browsing {
            let fh = sv(38.0);
            let n = if self.save_only { 0 } else { 3 };
            let order_idx = [2usize, 1, 0];
            let ws: Vec<i32> = order_idx.iter().take(n).map(|&i| sv(96.0).max(self.pills[i].text_width(c) + sv(40.0))).collect();
            let pills_w: i32 = ws.iter().sum::<i32>() + (n as i32 - 1).max(0) * sv(8.0);
            let two = !self.save_only && w - pills_w - sv(20.0) < sv(240.0);
            let mut py = if two { top + fh + sv(10.0) } else { top };
            let mut right = w;
            for (j, &i) in order_idx.iter().take(n).enumerate() {
                if right - ws[j] < 0 && right < w {
                    right = w;
                    py += fh + sv(8.0);
                }
                l.pills[i] = Rect::new(right - ws[j], py, ws[j], fh);
                right -= ws[j] + sv(8.0);
            }
            let first_left = if n > 0 { l.pills[order_idx[n - 1]].x } else { w };
            l.search = Rect::new(0, top, if two || self.save_only { w } else { first_left - sv(20.0) }, fh);
            let mut gy = (if self.save_only { top } else { py }) + fh + sv(14.0);
            let bar_vis = self.loaded && !self.all.is_empty() && !order;
            l.bar_visible = bar_vis;
            if !order {
                let bw = 5 * (30.0 * k) as i32 + (10.0 * k) as i32;
                let bh = (30.0 * k) as i32;
                l.bar = Rect::new(w - bw, gy, bw, bh);
                let row_h = if bar_vis { bh } else { sv(32.0) };
                self.refresh.r.w = self.refresh.text_width(c) + sv(36.0);
                self.refresh.r.h = row_h;
                let rx = (if bar_vis { l.bar.x - sv(12.0) } else { w }) - self.refresh.r.w;
                self.refresh.r.x = rx;
                self.refresh.r.y = gy;
                l.refresh = self.refresh.r;
                // "Open mods folder" and "All mods off" to the left of Refresh
                if !self.save_only {
                    let ow = self.open_folder.text_width(c) + sv(36.0);
                    self.open_folder.r = Rect::new(rx - sv(10.0) - ow, gy, ow, row_h);
                    let aw = self.all_off.text_width(c) + sv(36.0);
                    self.all_off.r = Rect::new(self.open_folder.r.x - sv(10.0) - aw, gy, aw, row_h);
                }
                self.open_folder.visible = !self.save_only;
                self.all_off.visible = !self.save_only;
                let cnt = self.count_text();
                let cs = measure(c, &cnt, &t.body());
                l.count = Rect::new(0, gy + (row_h - cs.1) / 2, cs.0, cs.1);
                gy += row_h + sv(12.0);
            } else {
                gy += sv(4.0);
            }
            l.host = Rect::new(0, gy, w, (h - gy - status_h).max(sv(60.0)));
            let rows = self.order_rows().len();
            let needed = if order { self.order_height(k, rows) } else { self.grid_height(k, w) };
            let gw = l.host.w - if needed > l.host.h { Scroll::width(k) } else { 0 };
            l.gw = gw.max(sv(200.0));
            let needed = if order { self.order_height(k, rows) } else { self.grid_height(k, l.gw) };
            l.content_h = needed;
            self.scroll.set(needed, l.host.h);
            l.empty = Rect::new(0, gy + sv(4.0), w, sv(60.0));
        } else if let Some(oi) = self.open {
            let m = self.all[oi].clone();
            l.host = Rect::new(0, top, w, (h - top - status_h).max(sv(60.0)));
            let oy = -self.page_scroll.offset;
            let mut full_w = l.host.w;
            // laid out for a width with or without the scroll bar
            let mut content = 0;
            for pass in 0..2 {
                let pw = full_w;
                let bf = t.body_bold();
                l.back = Rect::new(0, oy, measure(c, &self.back_text(), &bf).0, measure(c, "X", &bf).1);
                let mut y = l.back.bottom() + sv(14.0);
                let stacked = pw < sv(720.0);
                let bw = if stacked { pw.min(sv(640.0)).min(sv(240.0).max(l.host.h * 16 / 9 / 2)) } else { sv(560.0).min(pw * 11 / 20) };
                l.cover = Rect::new(0, y, bw, bw * 9 / 16);
                let rx = if stacked { 0 } else { bw + sv(28.0) };
                let rw = pw - rx;
                if stacked {
                    y = l.cover.bottom() + sv(18.0);
                }
                let nf = t.pick("Text Bold", 17.0);
                let nh = measure_wrap(c, &m.name, &nf, rw);
                l.name = Rect::new(rx, y, rw, nh);
                let by = self.byline(&m);
                let bh = measure_wrap(c, &by, &body, rw);
                l.byline = Rect::new(rx, l.name.bottom() + sv(6.0), rw, bh);
                let st = self.state_text(&m);
                let sh = if st.is_empty() { 0 } else { measure_wrap(c, &st, &t.section(), rw) };
                l.state = Rect::new(rx, l.byline.bottom() + sv(12.0), rw, sh);
                let ay = (if st.is_empty() { l.byline.bottom() } else { l.state.bottom() }) + sv(16.0);
                let act = self.action_of(&m);
                let has_action = act != Action::None;
                self.action.set_text(&match act {
                    Action::Install => lang::t("Install"),
                    _ if self.off(&m) => lang::t("Turn on"),
                    _ => lang::t("Turn off"),
                });
                l.action = if has_action { Rect::new(rx, ay, sv(170.0).max(self.action.text_width(c) + sv(64.0)), sv(50.0)) } else { Rect::new(rx, ay, 0, 0) };
                l.remove = if act == Action::Switch && m.catalogue {
                    Rect::new(l.action.right() + sv(12.0), ay, sv(150.0).max(self.remove.text_width(c) + sv(48.0)), sv(50.0))
                } else {
                    Rect::default()
                };
                let dy = (if stacked { 0 } else { l.cover.bottom() }).max(if has_action { l.action.bottom() } else { ay - sv(16.0) }) + sv(22.0);
                let dw = (pw - sv(8.0)).max(sv(100.0));
                let dtext = self.description(&m);
                let dh = measure_wrap(c, &dtext, &body, dw);
                l.desc = Rect::new(0, dy, dw, dh);
                l.link = Rect::default();
                let mut bottom = l.desc.bottom();
                if m.page.starts_with("https://") {
                    let lt = self.link_text(&m);
                    l.link = Rect::new(0, l.desc.bottom() + sv(12.0), measure(c, &lt, &body).0, measure(c, "X", &body).1);
                    bottom = l.link.bottom();
                }
                content = bottom - oy + sv(16.0);
                self.page_scroll.set(content, l.host.h);
                if pass == 0 && self.page_scroll.needed() && full_w == l.host.w {
                    full_w = l.host.w - Scroll::width(k);
                    continue;
                }
                break;
            }
            l.page_content = content;
            l.gw = full_w;
        }
        l.status = Rect::new(0, h - if status_h > 0 { measure(c, "X", &body).1 + 4 } else { 0 }, w, status_h);
        self.lay = l;
    }

    fn vise_text(&self) -> String {
        format!(
            "{}  ·  {}",
            lang::t("Built into Mangrove, Menyoo DX12 from its own tab, the catalogue and the mods folder"),
            lang::t("F6, V and F7 (Menyoo DX12; Plugins > Mods has the same switches) in the game.")
        )
    }

    fn count_text(&self) -> String {
        let n = if self.filter == Filter::Switches { self.order_rows().len() } else { self.shown.len() };
        if self.save_only {
            if n == 1 { lang::t("1 save") } else { lang::f("{0} saves", &[&n]) }
        } else if n == 1 {
            lang::t("1 mod")
        } else {
            lang::f("{0} mods", &[&n])
        }
    }

    fn back_text(&self) -> String {
        format!("‹  {}", if self.save_only { lang::t("All save files") } else { lang::t("All mods") })
    }

    fn byline(&self, m: &ModInfo) -> String {
        let kind = kind_text(m);
        [if m.author.is_empty() { String::new() } else { lang::f("by {0}", &[&m.author]) }, kind, m.category.clone()].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("   ·   ")
    }

    fn state_text(&self, m: &ModInfo) -> String {
        if m.catalogue && m.install.is_none() {
            return lang::f("No download Mangrove can install: {0}", &[&m.reason]);
        }
        if !m.in_mangrove {
            return lang::t("Not in Mangrove");
        }
        match self.entry(&m.id) {
            None if m.download || m.install.is_some() => lang::t("Not installed"),
            None => String::new(),
            Some(e) if !e.on => lang::t("Installed, turned off"),
            Some(_) => format!("✓  {}", lang::t("Installed")),
        }
    }

    fn state_color(&self, m: &ModInfo) -> Color {
        let p = th().p();
        if !m.in_mangrove || self.off(m) || !self.installed(m) { p.label } else { th().good }
    }

    fn description(&self, m: &ModInfo) -> String {
        let mut d = m.summary.clone();
        if m.catalogue {
            let lic = if m.licence.is_empty() { lang::t("not stated") } else { m.licence.clone() };
            d.push_str(&format!("\n\n{}", lang::f("Licence: {0}", &[&lic])));
            if let Some(i) = &m.install {
                let what = if i.kind == mods::InstallKind::Zip { lang::t("a zip, unpacked") } else { lang::t("its files") };
                d.push_str(&format!(
                    "\n\n{}",
                    lang::f("Third-party code: Mangrove has not reviewed or tested it, and it runs inside the game with your rights. INSTALL downloads version {0} ({1}) from its pinned address, checks its size and SHA-256 and puts it in mods\\{2}.", &[&i.version, &what, &m.id])
                ));
            }
        }
        if let Some(e) = self.entry(&m.id).filter(|e| e.in_folder()) {
            if let Some(path) = &e.path {
                d.push_str(&format!("\n\n{}", lang::f("In the mods folder: {0}", &[&path.display()])));
            }
        }
        if m.in_mangrove && !m.key.is_empty() {
            d.push_str(&format!("\n\n{}", lang::f("Opens with {0} in the game.", &[&m.key])));
        }
        if !m.in_mangrove && !m.reason.is_empty() {
            d.push_str(&format!("\n\n{}", m.reason));
        }
        d
    }

    fn link_text(&self, m: &ModInfo) -> String {
        let shown = m.page.trim_start_matches("https://").trim_start_matches("www.").trim_end_matches('/');
        format!("{} {shown}", if m.catalogue { lang::t("Open page:") } else { lang::t("Original:") })
    }

    // ------------------------------------------------------------------------------ painting

    /// The page with the row of the sub-pages above it (`Mod browser`, `ReShade`, `Menyoo DX12`), as `BuildModsCard`'s
    /// `SegmentRowOf(4, ...)` with the host panel under it.
    pub fn paint(&mut self, c: &Canvas, w: i32, h: i32) {
        if self.save_only {
            self.base = 0;
            self.paint_inner(c, w, h);
            return;
        }
        let sv = |v: f32| (v * c.k).round() as i32;
        let (row_h, gap) = (sv(46.0), sv(12.0));
        let col = w / 4;
        for (i, p) in self.subs.iter_mut().enumerate() {
            p.r = Rect::new(i as i32 * col, 0, col - gap, row_h);
            p.paint(c);
        }
        self.base = row_h + gap;
        let base = self.base;
        if let Some(r) = self.sub_view() {
            super::page::PageView::paint(r, c, Rect::new(0, base, w, h - base));
            return;
        }
        at(c, 0, base, |c| self.paint_inner(c, w, h - base));
    }

    /// The two pills over the sub-pages: hover, and a click switches. True when the message was theirs.
    fn sub_event(&mut self, e: &PageEvent) -> bool {
        if self.save_only {
            return false;
        }
        let (ox, oy) = self.origin;
        match *e {
            PageEvent::Move(x, y) => {
                for p in &mut self.subs {
                    p.set_hover(p.contains(x - ox, y - oy));
                }
                false
            }
            PageEvent::Leave => {
                for p in &mut self.subs {
                    p.set_hover(false);
                }
                false
            }
            PageEvent::Down(x, y) => self.subs.iter().any(|p| p.contains(x - ox, y - oy)),
            PageEvent::Up(x, y) => match self.subs.iter().position(|p| p.contains(x - ox, y - oy)) {
                Some(i) => {
                    self.show_sub(i);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    fn paint_inner(&mut self, c: &Canvas, w: i32, h: i32) {
        self.arrange(c, w, h);
        let t = th();
        let p = t.p();
        let l = self.lay;
        let k = c.k;
        let sv = |v: f32| (v * k).round() as i32;
        let body = t.body();
        // the strip
        if !self.save_only {
            self.vise_on.paint(c);
            c.text(&self.vise_text(), &body, l.vise_text, p.body, WRAP_FREE);
            c.g.draw_line(Pen::new(p.surface_line, 1.0), 0.0, l.strip_h as f32, w as f32, l.strip_h as f32);
        }
        if self.browsing() {
            self.paint_toolbar(c);
            let cl = clip(c, l.host);
            let order = self.filter == Filter::Switches && !self.save_only;
            at(c, l.host.x, l.host.y - self.scroll.offset, |c| {
                if order {
                    self.paint_order(c, l.gw);
                } else {
                    self.paint_grid(c, l.gw);
                }
            });
            unclip(c, cl);
            if self.scroll.needed() {
                self.scroll.paint(c, Rect::new(l.host.right() - Scroll::width(k), l.host.y, Scroll::width(k), l.host.h));
            }
            let e = self.empty_text();
            if !e.is_empty() {
                c.text(&e, &body, l.empty, p.body, WRAP_FREE);
            }
        } else {
            self.paint_open(c);
        }
        if !self.status.is_empty() {
            let col = if self.status_good { t.good } else { t.bad };
            c.text(&self.status, &body, Rect::new(0, l.status.y, w, sv(24.0)), col, WRAP_FREE);
        }
        // the view bar's tip
        if let Some(i) = self.bar_hot.filter(|_| self.browsing() && l.bar_visible) {
            let tip = bar_tip(i);
            let ts = measure(c, &tip, &t.small());
            let r = bar_part(l.bar, k, i);
            let tr = RectF::new((r.x + r.w / 2 - ts.0 / 2 - sv(8.0)).max(0) as f32, (r.bottom() + sv(6.0)) as f32, (ts.0 + sv(16.0)) as f32, (ts.1 + sv(8.0)) as f32);
            rrect(c, tr, 4.0 * k, Some(p.menu), Some(Pen::new(p.menu_line, 1.0)));
            c.text(&tip, &t.small(), Rect::new(tr.x as i32, tr.y as i32, tr.w as i32, tr.h as i32), p.text, CENTER);
        }
    }

    fn empty_text(&self) -> String {
        let q = self.search.value();
        let q = q.trim();
        if self.filter == Filter::Switches && !self.save_only {
            let n = self.order_rows().len();
            return if n == 0 { if q.is_empty() { lang::t("No mods installed.") } else { lang::t("No mods match.") } } else { String::new() };
        }
        if !self.loaded {
            return if self.save_only { lang::t("Looking for saves…") } else { lang::t("Loading mods…") };
        }
        if self.save_only && self.shown.is_empty() {
            return if q.is_empty() { lang::t("No save files yet. Check again later.") } else { lang::t("No save files match.") };
        }
        if self.all.is_empty() {
            return lang::t("No mods yet. Mods show up in the list once they've been checked. Check again later.");
        }
        if self.shown.is_empty() { lang::t("No mods match.") } else { String::new() }
    }

    fn paint_toolbar(&mut self, c: &Canvas) {
        let t = th();
        let p = t.p();
        let k = c.k;
        let l = self.lay;
        // the search field: a magnifier, then the text; a hint while empty
        let sr = l.search;
        c.g.smooth(false);
        c.g.fill_rect(sr.f(), p.control);
        let cx = (17.0 * k).round() as f32 + sr.x as f32;
        let cy = sr.y as f32 + sr.h as f32 / 2.0 - k;
        c.g.smooth(true);
        let pen = Pen::new(p.label, 1.6 * k);
        c.g.draw_ellipse(RectF::new(cx - 5.0 * k, cy - 5.0 * k, 10.0 * k, 10.0 * k), pen);
        c.g.draw_line(pen, cx + 3.6 * k, cy + 3.6 * k, cx + 7.5 * k, cy + 7.5 * k);
        c.g.smooth(false);
        c.g.draw_rect(RectF::new(sr.x as f32, sr.y as f32, sr.w as f32 - 1.0, sr.h as f32 - 1.0), Pen::new(if self.search.focused { p.accent } else { p.surface_line }, 1.0));
        c.g.smooth(true);
        let sh = measure(c, "Xg", &t.body()).1;
        self.search.r = Rect::new(sr.x + (34.0 * k) as i32, sr.y + (sr.h - sh) / 2, sr.w - (44.0 * k) as i32, sh);
        let r = self.search.r;
        self.search.paint(c, r, p.text, "");
        if !self.save_only {
            for i in 0..3 {
                self.pills[i].r = l.pills[i];
                self.pills[i].paint(c);
            }
        }
        if self.filter != Filter::Switches || self.save_only {
            if l.bar_visible {
                c.text(&self.count_text(), &t.body(), l.count, p.label, LINE);
                self.paint_bar(c);
            }
            self.refresh.paint(c);
            if !self.save_only {
                self.all_off.enabled = !self.busy;
                self.all_off.paint(c);
                self.open_folder.paint(c);
            }
        }
    }

    fn paint_bar(&self, c: &Canvas) {
        let p = th().p();
        let k = c.k;
        let b = (30.0 * k) as i32;
        let bar = self.lay.bar;
        c.g.smooth(true);
        let groups: [&[usize]; 2] = [&[0, 1], &[2, 3, 4]];
        for group in groups {
            let first = bar_part(bar, k, group[0]);
            let last = bar_part(bar, k, group[group.len() - 1]);
            let frame = RectF::new(first.x as f32 + 0.5, first.y as f32 + 0.5, (last.right() - first.x) as f32 - 1.0, b as f32 - 1.0);
            let fp = super::gdip::Path::rounded_exact(frame, 6.0 * k);
            c.g.fill_path(&fp, p.control);
            let st = c.g.save();
            c.g.clip_path(&fp);
            for &i in group {
                let r = bar_part(bar, k, i);
                let col = if self.chosen(i) { p.accent } else if self.bar_hot == Some(i) { p.control_hover } else { p.control };
                c.g.fill_rect(r.f(), col);
            }
            c.g.restore(st);
            c.g.draw_path(&fp, Pen::new(p.surface_line, 1.0));
            for j in 1..group.len() {
                let x = bar_part(bar, k, group[j]).x as f32;
                c.g.draw_line(Pen::new(p.surface_line, 1.0), x, (bar.y + 1) as f32, x, (bar.y + b - 2) as f32);
            }
        }
        for i in 0..5 {
            let r = bar_part(bar, k, i);
            let ink = if self.chosen(i) { Color::WHITE } else if self.bar_hot == Some(i) { p.heading } else { p.text };
            let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
            if i == 0 {
                let (s, gap) = (4.5 * k, 1.6 * k);
                for (dx, dy) in [(-1.0f32, -1.0f32), (0.0, -1.0), (-1.0, 0.0), (0.0, 0.0)] {
                    let x = cx + dx * (s + gap) + if dx == 0.0 { gap / 2.0 } else { -gap / 2.0 };
                    let y = cy + dy * (s + gap) + if dy == 0.0 { gap / 2.0 } else { -gap / 2.0 };
                    rrect(c, RectF::new(x, y, s, s), k, Some(ink), None);
                }
            } else if i == 1 {
                for row in -1..=1 {
                    let y = cy + row as f32 * 4.2 * k - 1.2 * k;
                    c.g.fill_rect(RectF::new(cx - 6.5 * k, y, 2.4 * k, 2.4 * k), ink);
                    c.g.fill_rect(RectF::new(cx - 2.6 * k, y, 9.0 * k, 2.4 * k), ink);
                }
            } else {
                let s = [6.0f32, 9.0, 12.0][i - 2] * k;
                rrect(c, RectF::new(cx - s / 2.0, cy - s / 2.0, s, s), 1.5 * k, Some(ink), None);
            }
        }
    }

    fn chosen(&self, i: usize) -> bool {
        if i < 2 { (i == 1) == self.as_list } else { i - 2 == self.card_size }
    }

    fn paint_grid(&self, c: &Canvas, w: i32) {
        let t = th();
        let p = t.p();
        let k = c.k;
        let (_, _, _, _, ph) = self.grid_metrics(c.k, w);
        let (view_top, view_h) = (self.scroll.offset, self.lay.host.h);
        let pad = (8.0 * k) as i32;
        let tf = t.pick("Text Bold", 10.5);
        let sf = t.small();
        c.g.smooth(true);
        for (n, &mi) in self.shown.iter().enumerate() {
            let r = self.card_rect(c.k, w, n);
            // only what shows
            if r.y > view_top + view_h || r.bottom() < view_top {
                continue;
            }
            let m = &self.all[mi];
            let hot = self.hot_card == Some(n);
            let fill = if hot { p.control_hover } else { p.control };
            let cardf = RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0);
            rrect(c, cardf, 8.0 * k, Some(fill), None);
            let ir = if self.as_list { Rect::new(r.x + pad, r.y + pad, ph * 16 / 9, ph) } else { Rect::new(r.x + pad, r.y + pad, r.w - 2 * pad, ph) };
            let cover = self.cover(m);
            draw_art(c, cover.as_deref(), ir.f(), 6.0 * k, fill, false);
            if cover.is_none() {
                glyph(c, ir, if self.as_list && self.card_size == 0 { 14.0 } else { 26.0 }, m.in_mangrove);
            }
            if hot {
                rrect(c, ir.f(), 6.0 * k, Some(Color::argb(28, 255, 255, 255)), None);
            }
            self.badge(c, m, ir);
            let kind = kind_text(m);
            let meta = [m.category.clone(), kind, m.licence.clone()].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("  ·  ");
            let lh = measure(c, "Xg", &sf).1;
            let tfh = measure(c, "Xg", &tf).1;
            if self.as_list {
                let x = ir.right() + (14.0 * k) as i32;
                let tw = r.right() - (14.0 * k) as i32 - x;
                let mut y = ir.y + k as i32;
                c.text(&m.name, &tf, Rect::new(x, y, tw, tfh + 2), p.heading, LINE);
                y += tfh + (2.0 * k) as i32;
                let by = [if m.author.is_empty() { String::new() } else { lang::f("by {0}", &[&m.author]) }, meta].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("  ·  ");
                c.text(&by, &sf, Rect::new(x, y, tw, lh + 2), p.label, LINE);
                y += lh + (6.0 * k) as i32;
                let lines = ((ir.bottom() - y) / lh.max(1)).max(0);
                if lines > 0 {
                    c.text(&m.summary, &sf, Rect::new(x, y, tw, lines * lh + (4.0 * k) as i32), p.body, if lines == 1 { LINE } else { WRAP });
                }
            } else {
                let padx = (12.0 * k) as i32;
                let tw = r.w - 2 * padx;
                let mut y = ir.bottom() + (10.0 * k) as i32;
                c.text(&m.name, &tf, Rect::new(r.x + padx, y, tw, tfh + 2), p.heading, LINE);
                y += tfh + (2.0 * k) as i32;
                if !m.author.is_empty() {
                    c.text(&lang::f("by {0}", &[&m.author]), &sf, Rect::new(r.x + padx, y, tw, lh + 2), p.label, LINE);
                }
                y += lh + (8.0 * k) as i32;
                c.text(&m.summary, &sf, Rect::new(r.x + padx, y, tw, lh * 2 + (4.0 * k) as i32), p.body, WRAP);
                c.text(&meta, &sf, Rect::new(r.x + padx, r.bottom() - pad - lh, tw, lh + 2), p.label, LINE);
            }
            c.g.smooth(true);
            let path = super::gdip::Path::rounded_exact(cardf, 8.0 * k);
            c.g.draw_path(&path, Pen::new(if hot { p.accent } else { p.surface_line }, if hot { 1.5 * k } else { 1.0 }));
        }
    }

    /// Installed / Off / Not in Mangrove, on the cover's corner.
    fn badge(&self, c: &Canvas, m: &ModInfo, ir: Rect) {
        let (text, col) = if !m.in_mangrove && m.catalogue {
            (lang::t("Page only"), Color::argb(230, 82, 82, 91))
        } else if !m.in_mangrove {
            (lang::t("Not in Mangrove"), Color::argb(230, 82, 82, 91))
        } else if self.off(m) {
            (lang::t("Off"), Color::argb(230, 82, 82, 91))
        } else if self.installed(m) {
            (lang::t("Installed"), Color::argb(230, 22, 163, 74))
        } else if m.install.is_some() {
            (lang::t("Install"), Color::argb(230, 37, 99, 235))
        } else {
            return;
        };
        let k = c.k;
        let text = text.to_uppercase();
        let bf = th().pick("Text Bold", 7.5);
        let ts = measure(c, &text, &bf);
        let inset = (if self.as_list && self.card_size == 0 { 5.0 } else { 8.0 }) * k;
        let br = RectF::new(ir.x as f32 + inset, ir.y as f32 + inset, (ts.0 as f32 + 14.0 * k).min(ir.w as f32 - 2.0 * inset), ts.1 as f32 + 6.0 * k);
        rrect(c, br, br.h / 2.0, Some(col), None);
        c.text(&text, &bf, Rect::new(br.x.round() as i32, br.y.round() as i32, br.w.round() as i32, br.h.round() as i32), Color::WHITE, CENTER);
    }

    fn paint_order(&self, c: &Canvas, w: i32) {
        let t = th();
        let p = t.p();
        let k = c.k;
        let rows = self.order_rows();
        if rows.is_empty() {
            return;
        }
        let (head, row_h, gap) = ((34.0 * k) as i32, (62.0 * k) as i32, (8.0 * k) as i32);
        let sf = t.small();
        c.text(&lang::t("Each mod has its own switch. A mod that's off stays installed but doesn't load; a change counts at the next start."), &sf, Rect::new(0, 0, w, head - (8.0 * k) as i32), p.label, LINE_V);
        c.g.smooth(true);
        for (i, &mi) in rows.iter().enumerate() {
            let m = &self.all[mi];
            let off = self.off(m);
            let r = Rect::new(0, head + i as i32 * (row_h + gap), w - 1, row_h);
            let row_hot = self.hot_row.is_some_and(|(n, _)| n == i);
            let part = self.hot_row.map_or(0, |(_, p)| p);
            rrect(c, RectF::new(r.x as f32 + 0.5, r.y as f32 + 0.5, r.w as f32 - 1.0, r.h as f32 - 1.0), 8.0 * k, Some(if row_hot { p.control_hover } else { p.control }), Some(Pen::new(p.surface_line, 1.0)));
            c.text(&(i + 1).to_string(), &t.pick("Text Bold", 12.0), Rect::new(r.x, r.y, (50.0 * k) as i32, r.h), if off { p.label } else { p.heading }, CENTER);
            let sw = order_switch(r, k);
            let mut track = if off { mix(p.label, p.control, 0.55) } else { p.accent };
            if row_hot && part == 1 {
                track = mix(track, Color::WHITE, 0.15);
            }
            rrect(c, sw.f(), sw.h as f32 / 2.0, Some(track), None);
            let d = sw.h as f32 - 6.0 * k;
            let kx = if off { sw.x as f32 + 3.0 * k } else { sw.right() as f32 - 3.0 * k - d };
            c.g.fill_ellipse(RectF::new(kx, sw.y as f32 + 3.0 * k, d, d), Color::WHITE);
            let nf = t.pick("Text Bold", 10.5);
            let nx = r.x + (110.0 * k) as i32;
            let nw = (r.right() - (12.0 * k) as i32 - nx).max(0);
            let nh = measure(c, "Xg", &nf).1;
            let sh = measure(c, "Xg", &sf).1;
            let ty = r.y + (r.h - nh - sh - (4.0 * k) as i32) / 2;
            let name_hot = row_hot && part == 5;
            c.text(&m.name, &nf, Rect::new(nx, ty, nw, nh + 2), if off { p.label } else if name_hot { p.accent } else { p.heading }, LINE);
            let sub = [if m.key.is_empty() { String::new() } else { m.key.clone() }, if off { lang::t("Off") } else { String::new() }].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("  ·  ");
            c.text(&sub, &sf, Rect::new(nx, ty + nh + (4.0 * k) as i32, nw, sh + 2), p.label, LINE);
        }
    }

    fn paint_open(&mut self, c: &Canvas) {
        let Some(oi) = self.open else { return };
        let t = th();
        let p = t.p();
        let l = self.lay;
        let k = c.k;
        let m = self.all[oi].clone();
        let body = t.body();
        let cl = clip(c, l.host);
        let oy = l.host.y;
        at(c, l.host.x, oy, |c| {
            let bf = t.body_bold();
            c.text(&self.back_text(), &bf.clone(), l.back, p.accent, NOPAD);
            if self.back_hot {
                let u = bf.underlined();
                c.text(&self.back_text(), &u, l.back, p.accent, NOPAD);
            }
            let cover = self.cover(&m);
            draw_art(c, cover.as_deref(), l.cover.f(), 10.0 * k, p.surface, true);
            if cover.is_none() {
                glyph(c, l.cover, 44.0, m.in_mangrove);
            }
            c.text(&m.name, &t.pick("Text Bold", 17.0), l.name, p.heading, WRAP_FREE);
            c.text(&self.byline(&m), &body, l.byline, p.label, WRAP_FREE);
            let st = self.state_text(&m);
            if !st.is_empty() {
                c.text(&st, &t.section(), l.state, self.state_color(&m), WRAP_FREE);
            }
            if self.action_of(&m) != Action::None {
                self.action.r = l.action;
                self.action.enabled = !self.busy;
                self.action.paint(c);
            }
            if l.remove.w > 0 {
                self.remove.r = l.remove;
                self.remove.enabled = !self.busy;
                self.remove.paint(c);
            }
            c.text(&self.description(&m), &body, l.desc, p.body, WRAP_FREE);
            if l.link.w > 0 {
                let f = if self.link_hot { body.underlined() } else { body.clone() };
                c.text(&self.link_text(&m), &f, l.link, p.accent, NOPAD);
            }
        });
        unclip(c, cl);
        if self.page_scroll.needed() {
            self.page_scroll.paint(c, Rect::new(l.host.right() - Scroll::width(k), l.host.y, Scroll::width(k), l.host.h));
        }
    }

    // ------------------------------------------------------------------------------ input

    pub fn step(&mut self) -> bool {
        let mut any = self.subs.iter_mut().fold(false, |a, p| a | p.step());
        if let Some(r) = self.sub_view() {
            return super::page::PageView::step(r) | any;
        }
        any |= self.vise_on.step() | self.refresh.step() | self.open_folder.step() | self.all_off.step();
        for p in &mut self.pills {
            any |= p.step();
        }
        any |= self.action.step() | self.remove.step();
        any |= self.take_asks() | self.step_install();
        if take_signal("mods") && !self.changed {
            self.load();
        }
        self.changed = false;
        any || self.search.focused
    }

    pub fn cursor(&self, x: i32, y: i32) -> Cursor {
        if !self.save_only && self.subs.iter().any(|p| p.contains(x - self.origin.0, y - self.origin.1)) {
            return Cursor::Hand;
        }
        if let Some(r) = self.sub_view_ref() {
            return super::page::PageView::cursor(r, x, y);
        }
        let (lx, ly) = (x - self.origin.0, y - self.origin.1 - self.base);
        let l = &self.lay;
        if self.browsing() {
            if l.search.contains(lx, ly) {
                return Cursor::IBeam;
            }
            if self.vise_on.contains(lx, ly)
                || self.pills.iter().any(|p| p.contains(lx, ly))
                || self.refresh.contains(lx, ly)
                || self.open_folder.contains(lx, ly)
                || self.all_off.contains(lx, ly)
                || (l.bar_visible && l.bar.contains(lx, ly) && self.bar_hot.is_some())
            {
                return Cursor::Hand;
            }
            if self.hot_card.is_some() || self.hot_row.is_some_and(|(_, p)| p > 0) {
                return Cursor::Hand;
            }
        } else if self.back_hot
            || self.link_hot
            || (self.action.visible && self.installed_open() && self.action.contains(lx - l.host.x, ly - l.host.y))
            || (l.remove.w > 0 && self.remove.contains(lx - l.host.x, ly - l.host.y))
        {
            return Cursor::Hand;
        }
        Cursor::Arrow
    }

    /// Handles a message of the window; true when the page used it.
    pub fn event(&mut self, e: &PageEvent) -> bool {
        if self.sub_event(e) {
            return true;
        }
        if let Some(r) = self.sub_view() {
            return super::page::PageView::event(r, e);
        }
        let (ox, oy) = (self.origin.0, self.origin.1 + self.base);
        let l = self.lay;
        let k = self.k;
        match *e {
            PageEvent::Move(x, y) => {
                let (lx, ly) = (x - ox, y - oy);
                if self.scroll.dragging() {
                    let bar_h = l.host.h;
                    self.scroll.drag_to(ly - l.host.y, bar_h);
                    return true;
                }
                if self.page_scroll.dragging() {
                    self.page_scroll.drag_to(ly - l.host.y, l.host.h);
                    return true;
                }
                self.hover(lx, ly);
                false
            }
            PageEvent::Leave => {
                self.hover(-1000, -1000);
                false
            }
            PageEvent::Down(x, y) => {
                let (lx, ly) = (x - ox, y - oy);
                if lx < 0 || ly < 0 || lx >= l.w || ly >= l.h {
                    self.search.focused = false;
                    return false;
                }
                let bar_x = l.host.right() - Scroll::width(k);
                if self.browsing() && self.scroll.needed() && l.host.contains(lx, ly) && lx >= bar_x {
                    self.scroll.press(ly - l.host.y, l.host.h);
                    return true;
                }
                if !self.browsing() && self.page_scroll.needed() && l.host.contains(lx, ly) && lx >= bar_x {
                    self.page_scroll.press(ly - l.host.y, l.host.h);
                    return true;
                }
                if self.browsing() && l.search.contains(lx, ly) {
                    self.search.focused = true;
                    let tx = lx - self.search.r.x;
                    self.search.press(tx, false);
                    return true;
                }
                self.search.focused = false;
                false
            }
            PageEvent::Up(x, y) => {
                let (lx, ly) = (x - ox, y - oy);
                self.search.release();
                if self.scroll.release() | self.page_scroll.release() {
                    return true;
                }
                if lx < 0 || ly < 0 || lx >= l.w || ly >= l.h {
                    return false;
                }
                self.clicked(lx, ly)
            }
            PageEvent::Wheel(x, y, d) => {
                let (lx, ly) = (x - ox, y - oy);
                if lx < 0 || ly < 0 || lx >= l.w || ly >= l.h {
                    return false;
                }
                if self.browsing() {
                    self.scroll.wheel(d, k);
                } else {
                    self.page_scroll.wheel(d, k);
                }
                self.hover(lx, ly);
                true
            }
            PageEvent::Key(vk, ctrl, shift) => {
                if self.search.focused {
                    let used = self.search.key(vk, ctrl, shift);
                    if self.search.take_changed() {
                        self.refilter();
                    }
                    return used || vk == 0x0D;
                }
                false
            }
            PageEvent::Char(u) => {
                let used = self.search.ch(u);
                if self.search.take_changed() {
                    self.refilter();
                }
                used
            }
            PageEvent::RightUp(..) | PageEvent::KeyUp(_) | PageEvent::Button(_) => false,
        }
    }

    fn hover(&mut self, lx: i32, ly: i32) {
        let l = self.lay;
        let k = self.k;
        self.vise_on.hover.to(self.vise_on.contains(lx, ly) && !self.save_only);
        for p in &mut self.pills {
            let on = p.contains(lx, ly);
            p.set_hover(on);
        }
        let on = self.refresh.contains(lx, ly) && self.refresh.enabled;
        self.refresh.set_hover(on);
        let on = self.open_folder.visible && self.open_folder.contains(lx, ly);
        self.open_folder.set_hover(on);
        let on = self.all_off.visible && self.all_off.contains(lx, ly) && self.all_off.enabled;
        self.all_off.set_hover(on);
        self.bar_hot = if l.bar_visible && self.browsing() && self.filter != Filter::Switches { (0..5).find(|&i| bar_part(l.bar, k, i).contains(lx, ly)) } else { None };
        self.scroll.hot = self.scroll.needed() && lx >= l.host.right() - Scroll::width(k) && l.host.contains(lx, ly);
        self.page_scroll.hot = self.page_scroll.needed() && lx >= l.host.right() - Scroll::width(k) && l.host.contains(lx, ly);
        self.hot_card = None;
        self.hot_row = None;
        self.back_hot = false;
        self.link_hot = false;
        if self.browsing() {
            if l.host.contains(lx, ly) && lx < l.host.x + l.gw {
                let (cx, cy) = (lx - l.host.x, ly - l.host.y + self.scroll.offset);
                if self.filter == Filter::Switches && !self.save_only {
                    let rows = self.order_rows().len();
                    let (head, row_h, gap) = ((34.0 * k) as i32, (62.0 * k) as i32, (8.0 * k) as i32);
                    for i in 0..rows {
                        let r = Rect::new(0, head + i as i32 * (row_h + gap), l.gw - 1, row_h);
                        if r.contains(cx, cy) {
                            let part = if order_switch(r, k).contains(cx, cy) {
                                1
                            } else if Rect::new(r.x + (110.0 * k) as i32, r.y, (r.w - (122.0 * k) as i32).max(0), r.h).contains(cx, cy) {
                                5
                            } else {
                                0
                            };
                            self.hot_row = Some((i, part));
                        }
                    }
                } else {
                    let (n, w) = (self.shown.len(), l.gw);
                    self.hot_card = (0..n).find(|&i| self.card_rect(k, w, i).contains(cx, cy));
                }
            }
        } else {
            let oy = l.host.y - self.page_scroll.offset;
            let (px, py) = (lx - l.host.x, ly - l.host.y);
            if l.host.contains(lx, ly) {
                self.back_hot = l.back.contains(px, py);
                self.link_hot = l.link.w > 0 && l.link.contains(px, py);
                let _ = oy;
                let on = self.action.contains(px, py);
                self.action.set_hover(on);
                let on = l.remove.w > 0 && self.remove.contains(px, py);
                self.remove.set_hover(on);
            }
        }
    }

    fn clicked(&mut self, lx: i32, ly: i32) -> bool {
        let l = self.lay;
        let k = self.k;
        if !self.save_only && self.vise_on.contains(lx, ly) && self.vise_on.enabled {
            self.toggle_vise();
            return true;
        }
        if self.browsing() {
            if !self.save_only {
                for i in 0..3 {
                    if self.pills[i].contains(lx, ly) {
                        self.set_filter(i);
                        return true;
                    }
                }
            }
            if self.filter != Filter::Switches || self.save_only {
                if !self.save_only && self.open_folder.contains(lx, ly) {
                    self.open_mods_folder();
                    return true;
                }
                if !self.save_only && self.all_off.contains(lx, ly) && self.all_off.enabled {
                    self.all_mods_off();
                    return true;
                }
                if self.refresh.contains(lx, ly) && self.refresh.enabled {
                    self.load();
                    self.say(&if self.save_only { lang::t("Save list checked.") } else { lang::t("Mod list checked.") }, true);
                    return true;
                }
                if l.bar_visible {
                    if let Some(i) = (0..5).find(|&i| bar_part(l.bar, k, i).contains(lx, ly)) {
                        if !self.chosen(i) {
                            if i < 2 {
                                self.as_list = i == 1;
                            } else {
                                self.card_size = i - 2;
                            }
                            let _ = super::package::write_ini(&super::package::launcher_ini(), &[("mods_view", if self.as_list { "list" } else { "grid" }.to_owned()), ("mods_card_size", ["small", "medium", "large"][self.card_size].to_owned())]);
                        }
                        return true;
                    }
                }
            }
            if let Some(n) = self.hot_card {
                if let Some(&mi) = self.shown.get(n) {
                    self.open_mod(mi);
                }
                return true;
            }
            if let Some((i, part)) = self.hot_row {
                let rows = self.order_rows();
                if let Some(&mi) = rows.get(i) {
                    let id = self.all[mi].id.clone();
                    match part {
                        1 => self.change(&id),
                        5 => self.open_mod(mi),
                        _ => {}
                    }
                }
                return true;
            }
        } else if let Some(oi) = self.open {
            let (px, py) = (lx - l.host.x, ly - l.host.y);
            if l.host.contains(lx, ly) {
                if l.back.contains(px, py) {
                    self.close_mod();
                    return true;
                }
                let m = self.all[oi].clone();
                if self.action.contains(px, py) && !self.busy {
                    match self.action_of(&m) {
                        Action::Switch => self.change(&m.id),
                        Action::Install => self.ask_install(&m),
                        Action::None => return false,
                    }
                    return true;
                }
                if l.remove.w > 0 && self.remove.contains(px, py) && !self.busy {
                    self.ask_uninstall(&m);
                    return true;
                }
                if l.link.w > 0 && l.link.contains(px, py) && m.page.starts_with("https://") {
                    crate::play::launcher::sys::open_text(&m.page);
                    return true;
                }
            }
        }
        false
    }

    fn set_filter(&mut self, i: usize) {
        self.filter = [Filter::All, Filter::Installed, Filter::Switches][i];
        for (j, p) in self.pills.iter_mut().enumerate() {
            p.set_primary(j == i, true);
        }
        self.refilter();
    }
}

fn package() -> crate::ui_logic::Package {
    super::mods_kit::package()
}

fn bar_part(bar: Rect, k: f32, i: usize) -> Rect {
    let b = (30.0 * k) as i32;
    let gap = (10.0 * k) as i32;
    Rect::new(bar.x + if i < 2 { i as i32 * b } else { 2 * b + gap + (i as i32 - 2) * b }, bar.y, b, b)
}

fn bar_tip(i: usize) -> String {
    lang::t(["Grid", "List", "Small cards", "Medium cards", "Large cards"][i])
}

fn order_switch(r: Rect, k: f32) -> Rect {
    Rect::new(r.x + (54.0 * k) as i32, r.y + (r.h - (22.0 * k) as i32) / 2, (40.0 * k) as i32, (22.0 * k) as i32)
}

/// The card of a mod of the mods folder that is not in the catalogue.
fn folder_card(e: &mods::Entry) -> ModInfo {
    ModInfo {
        id: e.id.clone(),
        name: e.name.clone(),
        author: String::new(),
        category: lang::t("Mods folder"),
        summary: e.summary.clone(),
        page: String::new(),
        github: String::new(),
        builtin: false,
        download: false,
        in_mangrove: true,
        reason: String::new(),
        key: String::new(),
        switch: String::new(),
        option: String::new(),
        thumb: String::new(),
        licence: String::new(),
        install: None,
        catalogue: false,
    }
}

/// Built in, downloaded on the player's click, from the catalogue or the mods folder, or not in
/// Mangrove.
fn kind_text(m: &ModInfo) -> String {
    if m.catalogue {
        if m.install.is_some() { lang::t("Catalogue, third-party") } else { lang::t("Catalogue, page only") }
    } else if m.id.starts_with(mods::FILE_ID) || m.id.starts_with(mods::DIR_ID) {
        lang::t("In the mods folder")
    } else if !m.in_mangrove {
        lang::t("Not in Mangrove")
    } else if m.download {
        lang::t("Installed from its tab")
    } else {
        lang::t("Built in")
    }
}

/// A faint puzzle piece on a cover whose picture is not there (yet).
fn glyph(c: &Canvas, r: Rect, pt: f32, ours: bool) {
    let a = if ours { 90 } else { 46 };
    c.text("\u{E74C}", &th().mdl2(pt), r, Color::argb(a, 255, 255, 255), CENTER);
}

pub fn unused(_: &FontSpec) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cards_are_the_catalog_and_search_filters_them() {
        let mut p = ModsPage::new(false);
        assert!(p.all.len() >= 5);
        let n = p.shown.len();
        assert_eq!(n, p.all.iter().filter(|m| m.in_mangrove || m.catalogue).count());
        assert!(n >= 100 && p.shown.iter().all(|&i| p.all[i].in_mangrove || p.all[i].catalogue));
        p.search.focused = true;
        for ch in "money".encode_utf16() {
            p.search.ch(ch);
        }
        p.refilter();
        assert!(!p.shown.is_empty() && p.shown.len() < n);
        assert!(p.shown.iter().any(|&i| p.all[i].id == "money-menu"));
    }

    #[test]
    fn external_mods_are_not_installed_and_the_installed_filter_keeps_the_built_in_ones() {
        let mut p = ModsPage::new(false);
        p.set_filter(1);
        assert!(!p.shown.is_empty());
        assert!(p.shown.iter().all(|&i| p.installed(&p.all[i])));
        let ext = p.all.iter().find(|m| !m.in_mangrove && !m.catalogue).unwrap().clone();
        assert!(!p.installed(&ext));
        assert!(p.state_text(&ext).contains("Not in Mangrove"));
        assert!(p.description(&ext).contains(&ext.reason));
        // a catalogue mod with no download says why; one with a download offers INSTALL
        let page_only = p.all.iter().find(|m| m.catalogue && m.install.is_none()).unwrap().clone();
        assert!(p.state_text(&page_only).contains(&page_only.reason) && p.action_of(&page_only) == Action::None);
        let k = p.all.iter().find(|m| m.id == "karma-control").unwrap().clone();
        assert!(p.action_of(&k) == Action::Install && p.description(&k).contains("not reviewed or tested") && p.link_text(&k).starts_with("Open page:"));
        assert!(kind_text(&k).contains("third-party"));
    }

    #[test]
    fn folder_mods_get_cards_with_switches() {
        let d = crate::ui_logic::temp("mods-page-folder");
        std::fs::write(d.join("options.ini"), "mods_off = Trainer.asi\n").unwrap();
        let m = mods::ensure_folder(&d).unwrap();
        std::fs::write(m.join("Trainer.asi"), b"MZ").unwrap();
        std::fs::create_dir_all(m.join("karma-control")).unwrap();
        std::fs::write(m.join("karma-control").join("k.asi"), b"MZ").unwrap();
        super::super::mods_kit::set_package(Some(crate::ui_logic::Package::with(&d, None, &d.join("data"))));
        let p = ModsPage::new(false);
        let t = p.all.iter().find(|m| m.id == "file:Trainer.asi").unwrap().clone();
        assert!(p.installed(&t) && p.off(&t) && p.action_of(&t) == Action::Switch && kind_text(&t) == "In the mods folder");
        let k = p.all.iter().find(|m| m.id == "karma-control").unwrap().clone();
        assert!(p.installed(&k) && !p.off(&k) && p.action_of(&k) == Action::Switch);
        super::super::mods_kit::set_package(None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_save_browser_lists_only_save_files() {
        let p = ModsPage::new(true);
        assert!(p.all.iter().all(is_save_file));
    }

    #[test]
    fn the_view_bar_parts_are_in_two_groups() {
        let bar = Rect::new(100, 10, 5 * 30 + 10, 30);
        assert_eq!(bar_part(bar, 1.0, 0).x, 100);
        assert_eq!(bar_part(bar, 1.0, 1).x, 130);
        assert_eq!(bar_part(bar, 1.0, 2).x, 100 + 60 + 10);
        assert!(bar_part(bar, 1.0, 4).right() <= bar.right());
    }
}

/// The Mods tab as the window sees it.
pub struct ModsView(pub ModsPage);

impl ModsView {
    pub fn new() -> ModsView {
        ModsView(ModsPage::new(false))
    }
}

impl ModsPage {
    /// Test and screenshot commands: `open`, `open-ext`, `order`, `installed`, `list`, `search:<text>`.
    pub fn script(&mut self, cmd: &str) {
        let first = |p: &ModsPage, builtin: bool| (0..p.all.len()).find(|&i| (p.installed(&p.all[i])) == builtin);
        match cmd {
            "open" => {
                if let Some(i) = first(self, true) {
                    self.open_mod(i);
                }
            }
            "open-ext" => {
                if let Some(i) = first(self, false) {
                    self.open_mod(i);
                }
            }
            "order" => self.set_filter(2),
            "reshade" | "reshade-preview" => {
                // the screenshots: `reshade-preview` is ReShade as if one were installed (a made-up folder,
                // nothing of this PC)
                if cmd == "reshade-preview" {
                    self.reshade = Some(super::pages::CardView::new(super::reshade_page::reshade_page_preview()));
                    self.sub = 0;
                }
                self.show_sub(1);
                // a picture is taken at once: the pills as they end, not at the start of their fade
                for p in &mut self.subs {
                    p.settle();
                }
            }
            "menyoo" => {
                self.show_sub(2);
                for p in &mut self.subs {
                    p.settle();
                }
            }
            "installed" => self.set_filter(1),
            c if c.starts_with("open:") => {
                if let Some(i) = self.all.iter().position(|m| m.id == c[5..]) {
                    self.open_mod(i);
                }
            }
            "list" => self.as_list = true,
            c if c.starts_with("search:") => {
                self.search.set(&c[7..]);
                self.refilter();
            }
            _ => {}
        }
    }
}

impl super::page::PageView for ModsView {
    fn script(&mut self, cmd: &str) {
        self.0.script(cmd);
    }
    fn paint(&mut self, c: &Canvas, body: Rect) {
        self.0.origin = (c.ox + body.x, c.oy + body.y);
        at(c, body.x, body.y, |c| self.0.paint(c, body.w, body.h));
    }
    fn event(&mut self, e: &PageEvent) -> bool {
        self.0.event(e)
    }
    fn step(&mut self) -> bool {
        self.0.step()
    }
    fn opened(&mut self) {
        self.0.opened();
    }
    fn cursor(&self, x: i32, y: i32) -> Cursor {
        self.0.cursor(x, y)
    }
    fn blinking(&self) -> bool {
        self.0.sub_view_ref().is_some_and(super::page::PageView::blinking)
    }
}
