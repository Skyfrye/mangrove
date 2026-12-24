// Ported from Ignition's Native.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The Win32 side of the window (the WinForms `Form` of `MainForm.cs`): one borderless, resizable window
//! that paints everything itself on one buffer, the hover and press handling the controls had, the
//! caption area, the popups (`ChoiceList`) and the timers. Based on Ignition by zro (MIT).
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

use super::anim;
use super::controls::*;
use super::gdi::{self, GdiBitmap, Tf, wide};
use super::gdip::{Color, Pen, Rect, RectF};
use super::lang;
use super::logic::PlayModel;
use super::main_form::{Action, App, Cursor, PAGES, Page, PageEvent};
use super::theme::{rounded_exact, th};

/// Not in the `windows` features this crate enables: without it the match arm below binds every message.
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_PICK: u32 = WM_APP + 1;
const WM_ART: u32 = WM_APP + 2;
/// Opens one of the windows of its own (`wp`: [`OPEN_CHANGELOG`], [`OPEN_BUILDS`], [`OPEN_UPDATES`]) once the
/// handler that asked for it is through: they run their own message loop.
const WM_OPEN: u32 = WM_APP + 3;
const OPEN_CHANGELOG: usize = 1;
const OPEN_BUILDS: usize = 2;
const OPEN_UPDATES: usize = 3;
const OPEN_SETUP: usize = 4;
const TIMER_FRAME: usize = 1;
const TIMER_SLIDE: usize = 2;
const TIMER_PAGE: usize = 3;

thread_local! {
    /// The window procedures running on this thread, by window: a message to one of them that comes in
    /// while it runs was sent from inside its own handler (a dialog's or a file picker's message loop,
    /// `DestroyWindow`, `ShowWindow`), while the window's state is in use further up the stack.
    static INSIDE: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// What came in meanwhile, done once the handler is through: [`LATER_SIZE`], [`LATER_PAINT`],
    /// [`LATER_DPI`], [`LATER_PICK`].
    static LATER: Cell<u8> = const { Cell::new(0) };
    static LATER_ARGS: Cell<(usize, isize, usize, isize)> = const { Cell::new((0, 0, 0, 0)) };
    /// The panic that closed the window: `run` gives it back as its error, and the dialogs follow.
    static PANICKED: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The launcher window (the owner the pages' dialogs and pickers get).
    static MAIN: Cell<isize> = const { Cell::new(0) };
}
const LATER_SIZE: u8 = 1;
const LATER_PAINT: u8 = 2;
const LATER_DPI: u8 = 4;
const LATER_PICK: u8 = 8;

/// While the window is open (any thread): the panic hook writes the log and shows no box of its own (a
/// panic of the window's thread closes it and the dialogs follow; another thread's ends only its work).
static OPEN: AtomicBool = AtomicBool::new(false);

pub fn window_open() -> bool {
    OPEN.load(Ordering::SeqCst)
}

/// The launcher window, or a null handle when it is not open.
pub fn main_hwnd() -> HWND {
    HWND(MAIN.get() as *mut core::ffi::c_void)
}

/// Marks `hwnd`'s procedure as running until the guard drops; `None` when it already runs further up.
pub(crate) fn enter(hwnd: HWND) -> Option<Inside> {
    let key = hwnd.0 as isize;
    INSIDE.with(|v| {
        let mut v = v.borrow_mut();
        if v.contains(&key) {
            return None;
        }
        v.push(key);
        Some(Inside(key))
    })
}

pub(crate) struct Inside(isize);

impl Drop for Inside {
    fn drop(&mut self) {
        INSIDE.with(|v| v.borrow_mut().retain(|k| *k != self.0));
    }
}

/// The text of a caught panic.
pub(crate) fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".to_owned())
}

/// How the window ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Play { series_s: bool },
    Closed,
}

struct Win {
    hwnd: HWND,
    app: App,
    tracking: bool,
    timer_on: bool,
    outcome: Outcome,
    popup_kind: u8,
    popup_items: Vec<Action>,
    /// The open popup list's window (it never takes the focus: the keys come to the main window and are passed on).
    popup_hwnd: HWND,
    art_loading: bool,
    /// The start-up splash while it has the window (`splash.rs`).
    splash: Option<super::splash::Splash>,
}

fn win(hwnd: HWND) -> Option<&'static mut Win> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Win;
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

/// The program's icon (the resource `build.rs` embeds, group 1): the big one for Alt+Tab and the taskbar, the
/// small one for the title bar; empty when the program has none (a build without `mangrove.ico`).
pub fn app_icons() -> (HICON, HICON) {
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return Default::default() };
        let load = |cx: i32, cy: i32| LoadImageW(Some(hinst.into()), PCWSTR(1usize as *const u16), IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR).map(|h| HICON(h.0)).unwrap_or_default();
        (load(GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON)), load(GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)))
    }
}

/// Dpi-awareness, once, before any window.
pub fn dpi_aware() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Opens the window and runs it until it closes.
pub fn run(model: PlayModel) -> Result<Outcome, String> {
    dpi_aware();
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = wide("MangroveLauncherWindow");
        let (icon, icon_small) = app_icons();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS | CS_DROPSHADOW,
            lpfnWndProc: Some(wnd_proc),
            hIcon: icon,
            hIconSm: icon_small,
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let pc = wide("MangrovePopup");
        let pw = WNDCLASSW { style: CS_DROPSHADOW, lpfnWndProc: Some(popup_proc), hInstance: hinst.into(), lpszClassName: PCWSTR(pc.as_ptr()), ..Default::default() };
        RegisterClassW(&pw);

        let dpi = 96.0f32.max(GetDpiForSystem() as f32);
        let app = App::new(model, dpi);
        let k = dpi / 96.0;
        let (w, h) = ((1240.0 * k) as i32, (800.0 * k) as i32);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            PCWSTR(class.as_ptr()),
            PCWSTR(wide("Mangrove").as_ptr()),
            WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            w,
            h,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| e.to_string())?;
        let mut state = Box::new(Win { hwnd, app, tracking: false, timer_on: false, outcome: Outcome::Closed, popup_kind: 0, popup_items: Vec::new(), popup_hwnd: HWND::default(), art_loading: false, splash: None });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *state as *mut Win as isize);
        MAIN.set(hwnd.0 as isize);
        OPEN.store(true, Ordering::SeqCst);
        PANICKED.with(|p| *p.borrow_mut() = None);
        let round = 2i32;
        let _ = DwmSetWindowAttribute(hwnd, windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(33), &round as *const i32 as *const _, 4);
        // centred on the screen
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let dpi_w = GetDpiForWindow(hwnd) as f32;
        let k = dpi_w / 96.0;
        state.app.k = k;
        let (w, h) = ((1240.0 * k) as i32, (800.0 * k) as i32);
        let _ = SetWindowPos(hwnd, None, (sw - w) / 2, (sh - h) / 2, w, h, SWP_NOZORDER | SWP_FRAMECHANGED);
        state.app.sidebar.width = state.app.s(278.0);
        // the splash (its own thread paints it from here on) or the window as it is
        if super::splash::wanted() {
            state.splash = Some(super::splash::Splash::start(hwnd));
            super::splash::show(hwnd);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        sync_size(&mut state);
        start_art(&mut state);
        let _ = SetTimer(Some(hwnd), TIMER_PAGE, 400, None);
        let _ = SetTimer(Some(hwnd), TIMER_SLIDE, super::hero::SLIDE_EVERY_MS as u32, None);
        state.app.play_intro();
        want_frames(&mut state);
        // the first run on this PC: the setup page, once the window is up (an install with settings is left alone)
        if super::update_ui::setup_wanted(&super::mods_kit::package()) {
            match state.splash.as_mut() {
                Some(s) => s.setup_after = true,
                None => state.open_later(OPEN_SETUP),
            }
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        MAIN.set(0);
        OPEN.store(false, Ordering::SeqCst);
        if IsWindow(Some(hwnd)).as_bool() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        if let Some(what) = PANICKED.with(|p| p.borrow_mut().take()) {
            return Err(format!("the window stopped on an error of its own ({what})"));
        }
        let out = state.outcome;
        Ok(out)
    }
}

fn client(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    (r.right, r.bottom)
}

fn sync_size(w: &mut Win) {
    let (cw, ch) = client(w.hwnd);
    w.app.width = cw;
    w.app.height = ch;
    w.app.sidebar.height = ch;
    w.app.layout();
}

fn want_frames(w: &mut Win) {
    if !w.timer_on {
        w.timer_on = true;
        unsafe {
            SetTimer(Some(w.hwnd), TIMER_FRAME, 15, None);
        }
    }
}

/// The art in the background: the first picture and the logos are decoded off the window's thread.
/// A file of the art folder has arrived (`art::fetch_missing`).
static ART_ARRIVED: AtomicBool = AtomicBool::new(false);

fn start_art(w: &mut Win) {
    if w.art_loading {
        return;
    }
    w.art_loading = true;
    super::art::fetch_missing(&ART_ARRIVED);
    load_background(w);
}

fn load_background(w: &mut Win) {
    let files = super::art::backgrounds();
    w.app.hero.files = files.clone();
    // the picture on show stays when the art is looked at again (new files arrived)
    if w.app.hero.picture.is_none() {
        if let Some(first) = w.app.hero.take_random() {
            if let Some(img) = super::art::decode(&first, 2600) {
                w.app.hero.set_picture(Some(std::rc::Rc::new(img)), Some(first));
            }
        }
    }
    if let Some(img) = super::art::decode(&super::art::vi_logo(), 256) {
        w.app.sidebar.logo = Some(std::rc::Rc::new(img));
    }
    // the tiles' own pictures (the shells): parts of the backgrounds
    let n = w.app.ids.tiles.len();
    if w.app.shelled() && w.app.rafa.is_none() && !files.is_empty() {
        for (i, id) in w.app.ids.tiles.clone().into_iter().enumerate() {
            let file = &files[i * files.len() / n];
            if let Some(img) = super::art::decode(file, 900) {
                let showcase = w.app.shell() == "showcase";
                if let Kind::Tile(d) = &mut w.app.ctl[id].kind {
                    d.source = Some(std::rc::Rc::new(img));
                    d.zoom = if files.len() >= n { 1.15 } else if showcase { 2.2 } else { 1.5 };
                }
            }
        }
    }
    // the sidebar's thumbnail is the picture
    w.app.sidebar.thumb = w.app.hero.picture.clone();
    w.app.layout();
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn hit_ctl(app: &App, x: i32, y: i32) -> Option<Id> {
    let hx = app.hero_x();
    if x < hx {
        return None;
    }
    for &id in &app.order {
        let c = &app.ctl[id];
        if !c.visible || !c.enabled && !matches!(c.kind, Kind::Tile(_)) {
            continue;
        }
        if matches!(c.kind, Kind::Label { .. }) && !c.hand {
            continue;
        }
        let (ox, oy) = c.offset();
        if Rect::new(c.b.x + hx + ox, c.b.y + oy, c.b.w, c.b.h).contains(x, y) {
            return Some(id);
        }
    }
    None
}

impl Win {
    fn hit_test(&self, x: i32, y: i32) -> LRESULT {
        let app = &self.app;
        let (w, h) = (app.width, app.height);
        let m = app.s(6.0);
        if !app.maximized {
            let (l, r, t, b) = (x < m, x >= w - m, y < m, y >= h - m);
            let code = match (t, b, l, r) {
                (true, _, true, _) => HTTOPLEFT,
                (true, _, _, true) => HTTOPRIGHT,
                (_, true, true, _) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (_, _, true, _) => HTLEFT,
                (_, _, _, true) => HTRIGHT,
                (true, ..) => HTTOP,
                (_, true, ..) => HTBOTTOM,
                _ => 0,
            };
            if code != 0 {
                return LRESULT(code as isize);
            }
        }
        if let Some(r) = &app.rafa {
            // the Rafa design: its top bar drags the window, but for its own buttons and the window's
            if y < super::rafa::Rafa::top_h(app.k) && hit_ctl(app, x, y).is_none() && !r.hot_at(x, y) {
                return LRESULT(HTCAPTION as isize);
            }
            return LRESULT(HTCLIENT as isize);
        }
        let drag = if !app.shelled() { app.s(40.0) } else if app.shell() == "library" { app.z_pub(100.0) } else { app.z_pub(60.0) };
        if y < drag && hit_ctl(app, x, y).is_none() && !(app.sidebar.visible && x < app.sidebar.width && app.sidebar.row_at(x, y, app.k).is_some()) {
            return LRESULT(HTCAPTION as isize);
        }
        LRESULT(HTCLIENT as isize)
    }

    /// The window's one input path: a popup drawn over the window (`mods_kit`'s overlays, the Controls
    /// window) takes every message while one is open; else the view of the page shown gets it (the Play page
    /// has none). Then what the views asked for is done. True when a popup or the view used the message.
    fn route(&mut self, e: PageEvent) -> bool {
        let overlay = super::mods_kit::active();
        let used = if overlay {
            super::mods_kit::event(&e);
            true
        } else if let Some(mut r) = self.app.rafa.take() {
            // the Rafa design: its sidebar, top bar and Library first, then the page's view
            let used = r.event(&mut self.app, &e);
            self.app.give_back_rafa(r);
            used
        } else if self.app.page != Page::Play {
            let page = self.app.page;
            self.app.page_views.iter_mut().find(|(p, _)| *p == page).is_some_and(|(_, v)| v.event(&e))
        } else {
            false
        };
        if self.answer_signals() {
            return true;
        }
        if overlay || self.app.page != Page::Play || super::mods_kit::active() || self.app.rafa.is_some() {
            want_frames(self);
            invalidate(self.hwnd);
        }
        used
    }

    /// What the pages and popups asked of the window (`mods_kit::signal`); true when the window is closing.
    fn answer_signals(&mut self) -> bool {
        if super::mods_kit::take_signal("account") {
            let id = self.app.ids.account;
            self.app.model.account = super::mods_kit::account_name();
            self.app.ctl[id].kind = super::main_form::account_kind();
        }
        if super::mods_kit::take_signal("restart") {
            // Settings' RESTART MANGROVE (a new language, design or colors): the launcher window again
            // (`play --ask` shows it even when options.ini names a console), then this one closes
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).args(["play", "--ask"]).env(crate::once::RESTARTED_FROM, std::process::id().to_string()).current_dir(super::package::root()).spawn();
            }
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            return true;
        }
        for (signal, what) in [("builds", OPEN_BUILDS), ("checknow", OPEN_UPDATES), ("changelog", OPEN_CHANGELOG)] {
            if super::mods_kit::take_signal(signal) {
                self.open_later(what);
            }
        }
        // the Rafa design's Folders and Reports pages: a page to show, or the game folder changed
        for (signal, page) in [("page-saves", Page::Saves), ("page-crash", Page::Crash), ("page-log", Page::Log)] {
            if super::mods_kit::take_signal(signal) {
                self.app.show_page(page);
            }
        }
        if super::mods_kit::take_signal("game-folder") {
            let pkg = crate::ui_logic::Package::new(&super::package::root());
            if let Some(dir) = pkg.game_dir {
                let series_s = self.app.series_s;
                self.app.model = super::logic::PlayModel::read(&dir, series_s);
                self.app.update_hero_text();
                self.app.sync_settings_dir();
            }
        }
        // the Best settings page's console row: the console switch follows
        for (signal, s) in [("console-s", true), ("console-x", false)] {
            if super::mods_kit::take_signal(signal) {
                self.set_console(s);
            }
        }
        if super::mods_kit::take_signal("play") {
            self.outcome_play();
            return !matches!(self.outcome, Outcome::Closed);
        }
        false
    }

    /// One of the windows of its own (the changelog, the build chooser, the update check), opened when the
    /// handler that asked is through ([`WM_OPEN`]).
    fn open_later(&self, what: usize) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_OPEN, WPARAM(what), LPARAM(0));
        }
    }

    fn open_now(&mut self, what: usize) {
        let pkg = super::mods_kit::package();
        match what {
            OPEN_CHANGELOG => super::changelog::show(Some(self.hwnd)),
            OPEN_BUILDS => super::build_chooser::show(self.hwnd),
            OPEN_UPDATES => super::update_ui::check_and_offer(Some(self.hwnd), &pkg),
            OPEN_SETUP => super::update_ui::first_run(Some(self.hwnd), &pkg),
            _ => {}
        }
        // a build chosen, the library changed: the pages read the files again
        let page = self.app.page;
        if let Some((_, v)) = self.app.page_views.iter_mut().find(|(p, _)| *p == page) {
            v.opened();
        }
        want_frames(self);
        invalidate(self.hwnd);
    }

    /// `<game>\mangrove-logs\launcher.log` (Ignition's `LogFile`), or its folder while there is no log yet.
    fn log_path(&self) -> String {
        let dir = std::path::Path::new(&self.app.model.game_dir).join(crate::play::LOG_FOLDER);
        let file = dir.join("launcher.log");
        if file.is_file() { file } else { dir }.display().to_string()
    }

    fn mouse_move(&mut self, x: i32, y: i32) {
        let overlay = super::mods_kit::active();
        self.route(PageEvent::Move(x, y));
        if overlay {
            return;
        }
        let app = &mut self.app;
        let id = hit_ctl(app, x, y);
        let mut changed = false;
        if id != app.hover {
            if let Some(old) = app.hover {
                app.ctl[old].set_hover(false);
                if let Kind::Segment { hot, .. } = &mut app.ctl[old].kind {
                    *hot = None;
                }
            }
            if let Some(n) = id {
                app.ctl[n].set_hover(true);
            }
            app.hover = id;
            changed = true;
        }
        if let Some(n) = id {
            let hx = app.hero_x();
            let c = &mut app.ctl[n];
            if let Kind::Segment { choices, hot, .. } = &mut c.kind {
                let i = (((x - hx - c.b.x) * choices.len() as i32) / c.b.w.max(1)).clamp(0, choices.len() as i32 - 1) as usize;
                if *hot != Some(i) {
                    *hot = Some(i);
                    changed = true;
                }
            }
        }
        if app.sidebar.visible {
            let k = app.k;
            let (row, over) = if x < app.sidebar.width { (app.sidebar.row_at(x, y, k), app.sidebar.over_toggle(x, y, k)) } else { (None, false) };
            if row != app.sidebar.hover_row || over != app.sidebar.toggle_hover {
                app.sidebar.set_hover(row, over);
                changed = true;
            }
        }
        if changed {
            want_frames(self);
            invalidate(self.hwnd);
        }
        if !self.tracking {
            self.tracking = true;
            unsafe {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
            }
        }
    }

    fn mouse_leave(&mut self) {
        self.tracking = false;
        self.route(PageEvent::Leave);
        let app = &mut self.app;
        if let Some(old) = app.hover.take() {
            app.ctl[old].set_hover(false);
            if let Kind::Segment { hot, .. } = &mut app.ctl[old].kind {
                *hot = None;
            }
        }
        app.sidebar.set_hover(None, false);
        want_frames(self);
        invalidate(self.hwnd);
    }

    fn mouse_down(&mut self, x: i32, y: i32) {
        unsafe {
            SetCapture(self.hwnd);
        }
        if self.route(PageEvent::Down(x, y)) {
            return;
        }
        let id = hit_ctl(&self.app, x, y);
        self.app.pressed = id;
        if let Some(n) = id {
            self.app.ctl[n].press.to(true);
            want_frames(self);
        }
    }

    fn mouse_up(&mut self, x: i32, y: i32) {
        unsafe {
            let _ = ReleaseCapture();
        }
        if self.route(PageEvent::Up(x, y)) {
            return;
        }
        let id = hit_ctl(&self.app, x, y);
        if let Some(p) = self.app.pressed.take() {
            self.app.ctl[p].press.to(false);
        }
        if let Some(n) = id {
            self.click(n, x, y);
        } else if self.app.sidebar.visible && x < self.app.sidebar.width {
            let k = self.app.k;
            if self.app.sidebar.over_toggle(x, y, k) {
                self.toggle_sidebar();
            } else if let Some(row) = self.app.sidebar.row_at(x, y, k) {
                self.sidebar_row(row);
            }
        } else if self.app.page != Page::Play {
            // the card's close button
            let card = self.app.card_rect();
            let hx = self.app.hero_x();
            let k = self.app.k;
            let close = Rect::new(hx + card.x + card.w - (46.0 * k) as i32, card.y + (12.0 * k) as i32, (34.0 * k) as i32, (30.0 * k) as i32);
            if close.contains(x, y) {
                self.app.show_page(Page::Play);
            }
        }
        want_frames(self);
        invalidate(self.hwnd);
    }

    fn sidebar_row(&mut self, row: usize) {
        match row {
            0 => self.app.show_page(Page::Play),
            1 => do_action(&Action::OpenFolder(super::package::app_data().join("data").display().to_string())),
            2 => do_action(&Action::OpenPath(self.log_path())),
            3 => do_action(&Action::OpenFolder(self.app.model.game_dir.clone())),
            4 => do_action(&Action::OpenFolder(super::package::root().display().to_string())),
            _ => self.open_later(OPEN_CHANGELOG),
        }
    }

    fn toggle_sidebar(&mut self) {
        let closing = !self.app.sidebar_closed;
        self.app.sidebar_closed = closing;
        self.app.sidebar.arrow_right = closing;
        self.app.sidebar.collapsed = closing;
        self.app.sidebar.width = self.app.s(if closing { 100.0 } else { 278.0 });
        self.app.layout();
    }

    fn click(&mut self, id: Id, x: i32, y: i32) {
        let ids = self.app.ids.clone();
        let hwnd = self.hwnd;
        if let Some(i) = ids.tabs.iter().position(|&t| t == id) {
            self.app.show_page(PAGES[i]);
        } else if id == ids.account {
            super::mods_kit::open(Box::new(super::accounts_window::AccountsWindow::new()));
        } else if id == ids.play {
            if self.app.model.game_ok || true {
                self.outcome_play();
            }
        } else if id == ids.min {
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        } else if id == ids.max {
            unsafe {
                let _ = ShowWindow(hwnd, if self.app.maximized { SW_RESTORE } else { SW_MAXIMIZE });
            }
        } else if id == ids.close {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        } else if id == ids.console {
            self.popup_kind = 0;
            let items = vec!["Xbox Series X".to_owned(), "Xbox Series S".to_owned()];
            let chosen = self.app.series_s as i32;
            self.open_popup(id, items, chosen, 44.0, false);
        } else if id == ids.menu || id == ids.options_link {
            self.popup_kind = 1;
            let items = [
                ("Open game folder", Action::OpenFolder(self.app.model.game_dir.clone())),
                ("Open log", Action::OpenPath(self.log_path())),
                ("Saves folder", Action::OpenFolder(super::package::app_data().join("data").display().to_string())),
                ("Package folder", Action::OpenFolder(super::package::root().display().to_string())),
                ("Best settings for this PC", Action::Page(Page::Best)),
                ("Copy bug report", Action::CopyReport),
                ("Create desktop shortcut", Action::Shortcut),
            ];
            self.popup_items = items.iter().map(|(_, a)| a.clone()).collect();
            let texts: Vec<String> = items.iter().map(|(t, _)| lang::t(t)).collect();
            self.open_popup(id, texts, -1, 36.0, true);
        } else if id == ids.settings_btn {
            self.app.show_page(Page::Settings);
        } else if id == ids.log_btn {
            self.app.show_page(Page::Log);
        } else if id == ids.best_btn {
            self.app.show_page(Page::Best);
        } else if id == ids.arrow_prev {
            self.app.tile_start = self.app.tile_start.saturating_sub(self.app.tiles_visible);
            self.app.layout();
            self.slide_tiles(-1);
        } else if id == ids.arrow_next {
            self.app.tile_start += self.app.tiles_visible;
            self.app.layout();
            self.slide_tiles(1);
        } else if let Some(i) = ids.tiles.iter().position(|&t| t == id) {
            match i {
                0 => self.app.show_page(Page::Settings),
                1 => self.app.show_page(Page::Log),
                2 => self.app.show_page(Page::Saves),
                3 => do_action(&Action::OpenFolder(self.app.model.game_dir.clone())),
                _ => self.open_later(OPEN_CHANGELOG),
            }
        } else if id == ids.folder {
            self.app.show_page(Page::Settings);
        } else if id == ids.foot_right && ids.foot_right != 0 {
            self.open_later(OPEN_CHANGELOG);
        } else if id == ids.check_link && ids.check_link != 0 {
            // "Check now": Skyfrye/mangrove's releases, looked at only on this click
            self.open_later(OPEN_UPDATES);
        } else if let Kind::Segment { choices, .. } = &self.app.ctl[id].kind {
            let hx = self.app.hero_x();
            let b = self.app.ctl[id].b;
            let n = choices.len() as i32;
            let i = (((x - hx - b.x) * n) / b.w.max(1)).clamp(0, n - 1) as usize;
            let _ = y;
            self.set_console(i == 1);
        }
        want_frames(self);
        invalidate(hwnd);
    }

    fn set_console(&mut self, s: bool) {
        self.app.series_s = s;
        let ids = self.app.ids.clone();
        if let Kind::Dropdown { index, .. } = &mut self.app.ctl[ids.console].kind {
            *index = s as usize;
        }
        if ids.console_switch != 0 {
            if let Kind::Segment { index, .. } = &mut self.app.ctl[ids.console_switch].kind {
                *index = s as usize;
            }
        }
    }

    fn slide_tiles(&mut self, dir: i32) {
        let ids = self.app.ids.clone();
        let z = self.app.s(60.0);
        for (j, &t) in ids.tiles.iter().filter(|&&t| self.app.ctl[t].visible).collect::<Vec<_>>().into_iter().enumerate() {
            self.app.ctl[t].slide = Some(anim::Slide::new(dir * z, 0, 300.0, j as f32 * 40.0));
        }
    }

    fn outcome_play(&mut self) {
        // the game must not start over a save, mod or build still being written
        if crate::ui_logic::busy() {
            super::mods_kit::message("Mangrove", &lang::t("Mangrove is still working (a download, an install or a change to your saves). Press PLAY again when it is done."));
            want_frames(self);
            invalidate(self.hwnd);
            return;
        }
        self.outcome = Outcome::Play { series_s: self.app.series_s };
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    // ---- popups

    fn open_popup(&mut self, under: Id, items: Vec<String>, chosen: i32, row_dip: f32, right_align: bool) {
        let app = &self.app;
        let k = app.k;
        let c = &app.ctl[under];
        let hx = app.hero_x();
        let mut pt = POINT { x: hx + c.b.x, y: c.b.y + c.b.h };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut pt);
        }
        let font = app.with_measure(|cv| cv.font(&th().pick("Text Medium", 9.75)));
        let widest = items.iter().map(|t| gdi::measure_text(t, &font, 0, Tf::NONE).0).max().unwrap_or(0);
        let width = if right_align { (widest + (48.0 * k) as i32).max((200.0 * k) as i32) } else { c.b.w };
        let pad = (5.0 * k) as i32;
        let height = items.len() as i32 * (row_dip * k) as i32 + 2 * pad;
        let x = if right_align { pt.x + c.b.w - width } else { pt.x };
        let mut y = pt.y + (6.0 * k) as i32;
        // kept on the screen: above the box when there is no room below it
        let mut work = RECT::default();
        unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                work = mi.rcWork;
            }
        }
        let gap = (6.0 * k) as i32;
        let box_top = pt.y - c.b.h;
        let (room_below, room_above) = (work.bottom - y, box_top - gap - work.top);
        if work.bottom > work.top && height > room_below && room_above >= room_below {
            y = (box_top - gap - height).max(work.top);
        }
        let x = if work.right > work.left { x.min(work.right - width).max(work.left) } else { x };
        let data = Box::new(PopupData { owner: self.hwnd, items, chosen, row_dip, k, hot: -1, kind: self.popup_kind, w: width, h: height });
        unsafe {
            let class = wide("MangrovePopup");
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let p = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST, PCWSTR(class.as_ptr()), PCWSTR::null(), WS_POPUP, x, y, width, height, Some(self.hwnd), None, Some(hinst.into()), Some(Box::into_raw(data) as *const _));
            if let Ok(p) = p {
                let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, (8.0 * k) as i32, (8.0 * k) as i32);
                SetWindowRgn(p, Some(rgn), true);
                let _ = ShowWindow(p, SW_SHOWNOACTIVATE);
                SetCapture(p);
                self.popup_hwnd = p;
            }
        }
        if let Kind::Dropdown { open, .. } = &mut self.app.ctl[under].kind {
            *open = true;
        }
    }

    fn picked(&mut self, kind: u8, index: i32) {
        let ids = self.app.ids.clone();
        if let Kind::Dropdown { open, .. } = &mut self.app.ctl[ids.console].kind {
            *open = false;
        }
        if index < 0 {
            invalidate(self.hwnd);
            return;
        }
        if kind == 0 {
            self.set_console(index == 1);
        } else if let Some(a) = self.popup_items.get(index as usize).cloned() {
            match a {
                Action::CopyReport => self.copy_report(),
                Action::Page(p) => self.app.show_page(p),
                Action::Shortcut => {
                    let made = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| crate::ui_logic::extras::create_shortcut_on_desktop(&exe));
                    match made {
                        Ok(link) => super::mods_kit::message("Mangrove", &lang::f("The shortcut is on your desktop: {0}", &[&link.display().to_string()])),
                        Err(e) => super::mods_kit::message("Mangrove", &lang::f("The shortcut wasn't made: {0}", &[&e])),
                    }
                }
                a => do_action(&a),
            }
        }
        invalidate(self.hwnd);
    }
}

/// Opens a folder, a file or a web page with Windows' own `ShellExecuteW` (no command line is built):
/// only https addresses.
pub fn do_action(a: &Action) {
    use crate::play::launcher::sys;
    match a {
        Action::OpenFolder(p) if !p.is_empty() => sys::open_folder(std::path::Path::new(p)),
        Action::OpenPath(p) if !p.is_empty() => sys::open_path(std::path::Path::new(p)),
        Action::Url(u) if u.starts_with("https://") => sys::open_text(u),
        _ => {}
    }
}

impl Win {
    /// The Play menu's "Copy bug report": the same report the Log page copies.
    fn copy_report(&mut self) {
        let pkg = super::mods_kit::package();
        let exit = crate::ui_logic::crash_help::last_cause(&pkg).exit_code;
        let console = if self.app.series_s { "Series S" } else { "Series X" };
        let report = crate::ui_logic::extras::bug_report(&pkg, None, console, "", "", false, exit);
        let done = crate::play::launcher::sys::copy_text(self.hwnd.0 as isize, &report);
        super::mods_kit::message("Mangrove", &lang::t(if done { "The bug report is copied. Paste it into your report." } else { "The bug report couldn't be copied." }));
    }
}

impl App {
    pub fn z_pub(&self, v: f32) -> i32 {
        self.s(v)
    }
}

// -------------------------------------------------------------------------------------------------
// Painting
// -------------------------------------------------------------------------------------------------

/// Paints the whole window into the app's buffer.
pub fn render(app: &mut App) -> &GdiBitmap {
    let (w, h) = (app.width.max(1), app.height.max(1));
    if app.buffer.as_ref().is_none_or(|b| b.width != w || b.height != h) {
        app.buffer = Some(GdiBitmap::new(w, h));
    }
    let hx = app.hero_x();
    // the finished background first (it borrows the hero mutably), then everything else on top of a copy
    let buf = app.buffer.take().unwrap();
    buf.fill(0, 0, w, h, th().p().window);
    let rafa = app.rafa.is_some();
    if !rafa {
        let frame = app.hero.frame(w - hx, h);
        frame.blit(buf.hdc(), hx, 0, 0, 0, w - hx, h);
    }
    let (g, _keep) = buf.graphics();
    g.smooth(true);
    let ctx = PaintCtx { tab_look: app.tab_look, caption_ink: app.caption_ink };
    if let Some(mut r) = app.rafa.take() {
        // the Rafa design draws the window itself (the art inside its hero card); the window buttons and
        // the account are the only controls left
        let c = Canvas { g: &g, hdc: buf.hdc(), ox: 0, oy: 0, k: app.k };
        r.paint(app, &c, w, h);
        app.give_back_rafa(r);
    } else if app.sidebar.visible {
        g.reset_transform();
        g.clip_rect(Rect::new(0, 0, app.sidebar.width, h));
        let c = Canvas { g: &g, hdc: buf.hdc(), ox: 0, oy: 0, k: app.k };
        app.sidebar.paint(&c);
    }
    if app.page != Page::Play && !rafa {
        g.reset_transform();
        g.reset_clip();
        paint_card(app, &g, &buf);
    }
    for &id in app.order.iter().rev() {
        let c = &app.ctl[id];
        if !c.visible {
            continue;
        }
        if app.page != Page::Play && is_play_only(app, id) {
            continue;
        }
        let (ox, oy) = c.offset();
        let (x, y) = (hx + c.b.x + ox, c.b.y + oy);
        g.reset_transform();
        g.translate(x as f32, y as f32);
        g.clip_rect(Rect::new(0, 0, c.b.w, c.b.h));
        let cv = Canvas { g: &g, hdc: buf.hdc(), ox: x, oy: y, k: app.k };
        c.paint(&cv, &ctx);
    }
    if super::mods_kit::active() {
        g.reset_transform();
        g.reset_clip();
        let c = Canvas { g: &g, hdc: buf.hdc(), ox: 0, oy: 0, k: app.k };
        super::mods_kit::paint(&c, w, h);
    }
    drop(g);
    app.buffer = Some(buf);
    app.buffer.as_ref().unwrap()
}

fn is_play_only(app: &App, id: Id) -> bool {
    let ids = &app.ids;
    if app.shell_chrome.contains(&id) || ids.tabs.contains(&id) || [ids.account, ids.min, ids.max, ids.close].contains(&id) {
        return false;
    }
    if id == ids.head_title && ids.head_title != 0 {
        return false;
    }
    true
}

/// The placeholder card (`DarkCard` + `DialogHeader`): the surface colour, the header, a close button.
fn paint_card(app: &mut App, g: &super::gdip::Graphics, buf: &GdiBitmap) {
    let t = th();
    let p = t.p();
    let k = app.k;
    let hx = app.hero_x();
    let card = app.card_rect();
    let r = Rect::new(hx + card.x, card.y, card.w, card.h);
    let radius = if app.shelled() { 9.0 * k * t.d.style.round } else { 0.0 };
    g.smooth(true);
    let path = rounded_exact(r.f(), radius);
    g.fill_path(&path, p.surface);
    g.draw_path(&path, Pen::new(p.surface_line, 1.0));
    g.translate(r.x as f32, r.y as f32);
    let c = Canvas { g, hdc: buf.hdc(), ox: r.x, oy: r.y, k };
    let title = lang::t(app.page.label());
    let s = |v: f32| (v * k).round() as i32;
    let shell = app.shell();
    let text_left = if shell == "classic" { s(120.0) } else { s(36.0) };
    match shell {
        "showcase" => {
            super::mark::draw(g, RectF::new(s(34.0) as f32, s(26.0) as f32, s(32.0) as f32, s(32.0) as f32), 1.0);
            let f = t.pick("Display Black", 20.0);
            c.text(&title, &f, Rect::new(s(80.0), s(26.0), r.w, s(32.0)), p.heading, Tf(Tf::NO_PADDING.0 | Tf::V_CENTER.0));
            g.draw_line(Pen::new(p.surface_line, 1.0), s(34.0) as f32, s(78.0) as f32, (r.w - s(34.0)) as f32, s(78.0) as f32);
        }
        "dashboard" => {
            let f = t.display(23.0);
            g.fill_rect(RectF::new(s(36.0) as f32, (s(42.0) - s(13.0)) as f32, s(4.0) as f32, s(26.0) as f32), p.accent);
            c.text(&title, &f, Rect::new(s(50.0), s(24.0), r.w, s(36.0)), p.heading, Tf::NO_PADDING);
            g.draw_line(Pen::new(p.surface_line, 1.0), 0.0, s(80.0) as f32, r.w as f32, s(80.0) as f32);
        }
        // the library's card sits under the page's own big title: only the close button is drawn
        "library" => {}
        _ => {
            super::mark::draw(g, RectF::new(s(40.0) as f32, s(44.0) as f32, s(58.0) as f32, s(58.0) as f32), 1.0);
            c.text("Mangrove", &t.pick("Text Bold", 8.25), Rect::new(text_left + s(2.0), s(40.0), r.w, s(20.0)), p.heading, Tf::NO_PADDING);
            c.text(&title, &t.pick("Display Regular", 28.0), Rect::new(text_left - s(3.0), s(56.0), r.w, s(56.0)), p.heading, Tf::NO_PADDING);
            g.draw_line(Pen::new(p.surface_line, 1.0), text_left as f32, s(126.0) as f32, (r.w - s(44.0)) as f32, s(126.0) as f32);
        }
    }
    // close
    let (cx, cy, a) = ((r.w - s(46.0) + s(17.0)) as f32, (s(12.0) + s(15.0)) as f32, s(6.0) as f32);
    let pen = Pen::new(p.muted, 1.3 * k);
    g.draw_line(pen, cx - a, cy - a, cx + a, cy + a);
    g.draw_line(pen, cx - a, cy + a, cx + a, cy - a);
    let body = app.body_in_card();
    let page = app.page;
    if let Some((_, v)) = app.page_views.iter_mut().find(|(p, _)| *p == page) {
        // the body is cut out for the view: GDI's text too (it ignores GDI+'s clip), so nothing a view
        // scrolls up writes over the header; the strip right of it keeps the scroll bars
        let cut = c.clip(Rect::new(body.x, body.y, r.w - body.x, body.h));
        v.paint(&c, body);
        c.unclip(cut);
    } else {
        c.text(&lang::t("This page is coming: it is being ported from Ignition."), &t.pick("Text Regular", 11.25), body, p.body, Tf::WORD_BREAK | Tf::NO_PADDING);
    }
    g.translate(-(r.x as f32), -(r.y as f32));
}

// -------------------------------------------------------------------------------------------------
// The window procedure
// -------------------------------------------------------------------------------------------------

/// The window procedure: [`handle`] under two guards. A message sent while the window's own handler is
/// already running further up the stack (a dialog's or a file picker's message loop, `DestroyWindow`,
/// `ShowWindow`) goes to [`while_inside`], which leaves the window's state alone. A panic closes the window
/// (`run` returns it as its error, and the dialogs follow) instead of aborting the process.
extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if PANICKED.with(|p| p.borrow().is_some()) {
        // the window is going: its state is not touched again
        return unsafe {
            if msg == WM_DESTROY {
                PostQuitMessage(0);
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        };
    }
    let Some(inside) = enter(hwnd) else { return unsafe { while_inside(hwnd, msg, wp, lp) } };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let r = handle(hwnd, msg, wp, lp);
        // what came in while the handler ran, now that the state is free
        let later = LATER.replace(0);
        if later != 0 {
            after_inside(hwnd, later);
        }
        r
    }));
    drop(inside);
    match r {
        Ok(r) => r,
        Err(p) => {
            let what = panic_text(p.as_ref());
            PANICKED.with(|k| *k.borrow_mut() = Some(what));
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
    }
}

/// A message while the window's handler runs further up the stack: nothing here touches the window's
/// state. The screen keeps what is on it (Windows composes it), input waits for the dialog to close, a
/// resize, a new scale and a pick are done after ([`after_inside`]).
unsafe fn while_inside(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let later = |bit: u8| LATER.set(LATER.get() | bit);
    unsafe {
        match msg {
            WM_NCCALCSIZE if wp.0 != 0 => LRESULT(0),
            WM_NCHITTEST => LRESULT(HTCLIENT as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                later(LATER_PAINT);
                LRESULT(0)
            }
            WM_SIZE => {
                let (_, _, d, l) = LATER_ARGS.get();
                LATER_ARGS.set((wp.0, lp.0, d, l));
                later(LATER_SIZE);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                let (a, b, _, l) = LATER_ARGS.get();
                LATER_ARGS.set((a, b, wp.0, l));
                later(LATER_DPI);
                LRESULT(0)
            }
            WM_PICK => {
                let (a, b, d, _) = LATER_ARGS.get();
                LATER_ARGS.set((a, b, d, ((wp.0 as isize) << 32) | (lp.0 & 0xffff_ffff)));
                later(LATER_PICK);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_CLOSE | WM_TIMER | WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSEWHEEL | WM_KEYDOWN | WM_KEYUP | WM_CHAR | WM_OPEN => LRESULT(0),
            // a WM_OPEN or a key is dropped: it was the click of a window now covered by the dialog
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Does what [`while_inside`] put off, with the window's state free again.
fn after_inside(hwnd: HWND, later: u8) {
    let (size_wp, size_lp, dpi_wp, pick) = LATER_ARGS.get();
    if later & LATER_DPI != 0 {
        if let Some(w) = win(hwnd) {
            w.app.k = (dpi_wp & 0xffff) as f32 / 96.0;
            w.app.sidebar.width = w.app.s(if w.app.sidebar_closed { 100.0 } else { 278.0 });
        }
    }
    if later & (LATER_SIZE | LATER_DPI) != 0 {
        let _ = handle(hwnd, WM_SIZE, WPARAM(size_wp), LPARAM(size_lp));
    }
    if later & LATER_PICK != 0 {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_PICK, WPARAM((pick >> 32) as usize), LPARAM(pick as i32 as isize));
        }
    }
    invalidate(hwnd);
}

/// While the start-up splash has the window (`splash.rs` paints it from a thread of its own): this thread
/// paints nothing, gives the splash the launcher's picture when it asks, and takes a click or a key as
/// "skip". Once the splash is over the window is the launcher's again (`None`: the message is handled as ever).
fn splash_message(w: &mut Win, msg: u32) -> Option<LRESULT> {
    let s = w.splash.as_ref()?;
    if !s.covers() {
        let setup = s.setup_after;
        w.splash = None;
        if setup {
            w.open_later(OPEN_SETUP);
        }
        want_frames(w);
        invalidate(w.hwnd);
        return None;
    }
    match msg {
        super::splash::WM_SPLASH => {
            // with where the window's logo is: the splash's M flies there
            super::mark::watch();
            let buf = render(&mut w.app);
            let logo = super::mark::seen().map(|r| [r.x, r.y, r.w, r.h]);
            s.give(buf.width, buf.height, buf.bits(), logo);
        }
        WM_PAINT => unsafe {
            let _ = ValidateRect(Some(w.hwnd), None);
        },
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_KEYDOWN => s.skip(),
        WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONUP | WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_XBUTTONDOWN | WM_CHAR | WM_KEYUP => {}
        _ => return None,
    }
    Some(LRESULT(0))
}

fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let Some(w) = win(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
        if w.splash.is_some() {
            if let Some(r) = splash_message(w, msg) {
                return r;
            }
        }
        let (mx, my) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
        match msg {
            WM_NCCALCSIZE if wp.0 != 0 => return LRESULT(0),
            WM_NCHITTEST => {
                let mut pt = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
                let _ = ScreenToClient(hwnd, &mut pt);
                return w.hit_test(pt.x, pt.y);
            }
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                let k = w.app.k;
                mmi.ptMinTrackSize = POINT { x: (1040.0 * k) as i32, y: (620.0 * k) as i32 };
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    mmi.ptMaxPosition = POINT { x: mi.rcWork.left - mi.rcMonitor.left, y: mi.rcWork.top - mi.rcMonitor.top };
                    mmi.ptMaxSize = POINT { x: mi.rcWork.right - mi.rcWork.left, y: mi.rcWork.bottom - mi.rcWork.top };
                }
                return LRESULT(0);
            }
            WM_SIZE => {
                w.app.maximized = wp.0 as u32 == SIZE_MAXIMIZED;
                let ids = w.app.ids.clone();
                if let Kind::Caption { maximized, .. } = &mut w.app.ctl[ids.max].kind {
                    *maximized = w.app.maximized;
                }
                if wp.0 as u32 != SIZE_MINIMIZED {
                    sync_size(w);
                }
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                w.app.k = (wp.0 & 0xffff) as f32 / 96.0;
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                w.app.sidebar.width = w.app.s(if w.app.sidebar_closed { 100.0 } else { 278.0 });
                sync_size(w);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let (cw, ch) = client(hwnd);
                if cw > 0 && ch > 0 {
                    let buf = render(&mut w.app);
                    buf.blit(hdc, 0, 0, 0, 0, cw, ch);
                }
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                w.mouse_move(mx, my);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                w.mouse_leave();
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                w.mouse_down(mx, my);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                w.mouse_up(mx, my);
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                w.route(PageEvent::RightUp(mx, my));
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {
                w.mouse_down(mx, my);
                return LRESULT(0);
            }
            WM_NCLBUTTONDBLCLK => {
                let _ = ShowWindow(hwnd, if w.app.maximized { SW_RESTORE } else { SW_MAXIMIZE });
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                if (lp.0 & 0xffff) as u32 == HTCLIENT {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = ScreenToClient(hwnd, &mut pt);
                    let rafa_cursor = if super::mods_kit::active() { None } else { w.app.rafa.as_ref().and_then(|r| r.cursor(&w.app, pt.x, pt.y)) };
                    if let Some(cur) = super::mods_kit::cursor(pt.x, pt.y).or(rafa_cursor).or_else(|| w.app.page_views.iter().find(|(p, _)| *p == w.app.page).map(|(_, v)| v.cursor(pt.x, pt.y))).filter(|c| *c != Cursor::Arrow) {
                        SetCursor(LoadCursorW(None, if cur == Cursor::Hand { IDC_HAND } else { IDC_IBEAM }).ok());
                        return LRESULT(1);
                    }
                    let hand = hit_ctl(&w.app, pt.x, pt.y).is_some_and(|id| w.app.ctl[id].hand && w.app.ctl[id].enabled)
                        || (w.app.sidebar.visible && pt.x < w.app.sidebar.width && (w.app.sidebar.row_at(pt.x, pt.y, w.app.k).is_some() || w.app.sidebar.over_toggle(pt.x, pt.y, w.app.k)));
                    SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
                    return LRESULT(1);
                }
            }
            WM_TIMER => {
                if wp.0 == TIMER_FRAME {
                    let mut any = false;
                    for c in &mut w.app.ctl {
                        any |= c.step();
                    }
                    any |= w.app.sidebar.step();
                    any |= w.app.hero.step();
                    any |= super::mods_kit::step();
                    let page = w.app.page;
                    if let Some((_, v)) = w.app.page_views.iter_mut().find(|(p, _)| *p == page) {
                        any |= v.step();
                    }
                    invalidate(hwnd);
                    if !any {
                        let _ = KillTimer(Some(hwnd), TIMER_FRAME);
                        w.timer_on = false;
                    }
                } else if wp.0 == TIMER_PAGE {
                    // the slow timer: a caret blinks, and while no animation runs the frame timer, the page's
                    // background work (a lookup, the log's end) is looked at here
                    let frames = w.timer_on;
                    // the art that arrived since the window opened (the first start has none): the picture and
                    // logo at once, the tiles' pictures when the pass has ended
                    let arrived = ART_ARRIVED.swap(false, Ordering::SeqCst) && (w.app.hero.picture.is_none() || w.app.sidebar.logo.is_none());
                    if super::art::PASS_ENDED.swap(false, Ordering::SeqCst) || arrived {
                        load_background(w);
                        want_frames(w);
                        invalidate(hwnd);
                    }
                    let page = w.app.page;
                    let (moved, blink) = match w.app.page_views.iter_mut().find(|(p, _)| *p == page) {
                        Some((_, v)) if page != Page::Play => (!frames && v.step(), v.blinking()),
                        _ => (false, false),
                    };
                    let moved = moved | (!frames && super::mods_kit::step());
                    // the Rafa design's background reads (the PC scan for "On your card")
                    let moved = moved | w.app.rafa.as_mut().is_some_and(super::rafa::Rafa::poll);
                    if moved {
                        want_frames(w);
                    }
                    if moved || blink {
                        invalidate(hwnd);
                    }
                } else if wp.0 == TIMER_SLIDE {
                    // a new picture every 15 seconds (not while minimized, or the game runs)
                    if w.app.rafa.is_none() && w.app.hero.files.len() > 1 && !w.app.hero.game_running && !IsIconic(hwnd).as_bool() && w.app.hero.slide < 0.0 {
                        if let Some(f) = w.app.hero.take_random() {
                            if let Some(img) = super::art::decode(&f, 2600) {
                                let hx = w.app.hero_x();
                                let (cw, ch) = (w.app.width - hx, w.app.height);
                                w.app.hero.start_slide(std::rc::Rc::new(img), f, cw, ch);
                                want_frames(w);
                            }
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_PICK => {
                w.picked(wp.0 as u8, lp.0 as i32);
                return LRESULT(0);
            }
            WM_ART => return LRESULT(0),
            WM_OPEN => {
                w.open_now(wp.0);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let mut pt = POINT { x: mx, y: my };
                let _ = ScreenToClient(hwnd, &mut pt);
                w.route(PageEvent::Wheel(pt.x, pt.y, ((wp.0 >> 16) & 0xffff) as i16 as i32));
                return LRESULT(0);
            }
            WM_CHAR => {
                w.route(PageEvent::Char(wp.0 as u16));
                return LRESULT(0);
            }
            WM_KEYUP | WM_SYSKEYUP => {
                if w.route(PageEvent::KeyUp(wp.0 as u32)) || super::mods_kit::active() {
                    return LRESULT(0);
                }
                if msg == WM_SYSKEYUP {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                return LRESULT(0);
            }
            // the middle and side buttons: only the Controls window (capturing a key) wants them
            WM_MBUTTONDOWN => {
                w.route(PageEvent::Button(4));
                return LRESULT(0);
            }
            WM_XBUTTONDOWN => {
                let which = ((wp.0 >> 16) & 0xffff) as u16;
                w.route(PageEvent::Button(if which == 1 { 5 } else { 6 }));
                return LRESULT(1);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                // an open dropdown list has the keys
                if msg == WM_KEYDOWN && !w.popup_hwnd.is_invalid() && IsWindow(Some(w.popup_hwnd)).as_bool() {
                    SendMessageW(w.popup_hwnd, WM_KEYDOWN, Some(wp), Some(lp));
                    return LRESULT(0);
                }
                let down = |vk: i32| GetKeyState(vk) < 0;
                if w.route(PageEvent::Key(wp.0 as u32, down(0x11), down(0x10))) || super::mods_kit::active() {
                    return LRESULT(0);
                }
                if msg == WM_SYSKEYDOWN {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                if wp.0 as u16 == VK_ESCAPE.0 && w.app.page != Page::Play {
                    w.app.show_page(Page::Play);
                    want_frames(w);
                    invalidate(hwnd);
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

// -------------------------------------------------------------------------------------------------
// The popup list (`ChoiceList`)
// -------------------------------------------------------------------------------------------------

struct PopupData {
    owner: HWND,
    items: Vec<String>,
    chosen: i32,
    row_dip: f32,
    k: f32,
    hot: i32,
    kind: u8,
    w: i32,
    h: i32,
}

fn popup(hwnd: HWND) -> Option<&'static mut PopupData> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PopupData;
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

fn popup_row_at(d: &PopupData, x: i32, y: i32) -> i32 {
    let (pad, rh) = ((5.0 * d.k) as i32, (d.row_dip * d.k) as i32);
    if x < pad || x >= d.w - pad {
        return -1;
    }
    let i = (y - pad) / rh.max(1);
    if y >= pad && i >= 0 && (i as usize) < d.items.len() { i } else { -1 }
}

fn paint_popup(d: &PopupData, hwnd: HWND, hdc: HDC) {
    let t = th();
    let p = t.p();
    let buf = GdiBitmap::new(d.w, d.h);
    {
        let (g, _k) = buf.graphics();
        g.smooth(true);
        g.clear(p.control);
        let k = d.k;
        let cv = Canvas { g: &g, hdc: buf.hdc(), ox: 0, oy: 0, k };
        let (pad, rh) = ((5.0 * k) as i32, (d.row_dip * k) as i32);
        let spec = t.pick("Text Medium", 9.25);
        for (i, text) in d.items.iter().enumerate() {
            let r = Rect::new(pad, pad + i as i32 * rh, d.w - 2 * pad, rh);
            let hv = if d.hot == i as i32 { 1.0 } else { 0.0 };
            if hv > 0.0 {
                g.fill_path(&t.rounded(r.f(), 3.0 * k), p.control_hover);
            }
            let cur = i as i32 == d.chosen;
            if cur {
                // the current value: an accent bar at the row's left edge (as in the Settings dropdowns)
                let rf = r.f();
                g.fill_path(&t.rounded(RectF::new(rf.x + 4.0 * k, rf.y + rf.h * 0.22, 3.0 * k, rf.h * 0.56), 1.5 * k), p.accent);
            }
            let col = if cur || hv > 0.0 { p.heading } else { p.text };
            let x = (16.0 * k) as i32;
            cv.text(text, &spec, Rect::new(x, r.y, r.right() - x - (8.0 * k) as i32, r.h), col, Tf(Tf::V_CENTER.0 | Tf::NO_PADDING.0 | Tf::SINGLE_LINE.0 | Tf::END_ELLIPSIS.0));
        }
        g.draw_path(&rounded_exact(RectF::new(0.5, 0.5, d.w as f32 - 1.5, d.h as f32 - 1.5), 4.0 * k), Pen::new(p.surface_line, 1.0));
    }
    buf.blit(hdc, 0, 0, 0, 0, d.w, d.h);
    let _ = hwnd;
}

/// The popup list's procedure: a panic in it closes the launcher window, as one in [`wnd_proc`] does.
extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if PANICKED.with(|p| p.borrow().is_some()) {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| popup_handle(hwnd, msg, wp, lp))) {
        Ok(r) => r,
        Err(p) => {
            PANICKED.with(|k| *k.borrow_mut() = Some(panic_text(p.as_ref())));
            unsafe {
                let main = main_hwnd();
                let _ = ReleaseCapture();
                if !main.is_invalid() {
                    let _ = DestroyWindow(main);
                }
            }
            LRESULT(0)
        }
    }
}

fn popup_handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let Some(d) = popup(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
        let (mx, my) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
        match msg {
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_popup(d, hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let h = popup_row_at(d, mx, my);
                if h != d.hot {
                    d.hot = h;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                SetCursor(LoadCursorW(None, if h >= 0 { IDC_HAND } else { IDC_ARROW }).ok());
                return LRESULT(0);
            }
            WM_LBUTTONUP | WM_LBUTTONDOWN => {
                let inside = mx >= 0 && my >= 0 && mx < d.w && my < d.h;
                if msg == WM_LBUTTONDOWN && !inside {
                    let _ = ReleaseCapture();
                    let _ = PostMessageW(Some(d.owner), WM_PICK, WPARAM(d.kind as usize), LPARAM(-1));
                    let _ = DestroyWindow(hwnd);
                } else if msg == WM_LBUTTONUP && inside {
                    let i = popup_row_at(d, mx, my);
                    if i >= 0 {
                        let _ = ReleaseCapture();
                        let _ = PostMessageW(Some(d.owner), WM_PICK, WPARAM(d.kind as usize), LPARAM(i as isize));
                        let _ = DestroyWindow(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                let n = d.items.len() as i32;
                let vk = wp.0 as u16;
                let cur = if d.hot >= 0 { d.hot } else { d.chosen };
                let step = |to: i32| to.clamp(0, (n - 1).max(0));
                let to = match vk {
                    v if v == VK_DOWN.0 => Some(if cur < 0 { 0 } else { step(cur + 1) }),
                    v if v == VK_UP.0 => Some(if cur < 0 { step(n - 1) } else { step(cur - 1) }),
                    v if v == VK_NEXT.0 => Some(step(cur.max(0) + 5)),
                    v if v == VK_PRIOR.0 => Some(step(cur.max(0) - 5)),
                    v if v == VK_HOME.0 => Some(0),
                    v if v == VK_END.0 => Some(step(n - 1)),
                    _ => None,
                };
                if let Some(i) = to {
                    if n > 0 && i != d.hot {
                        d.hot = i;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                } else if vk == VK_ESCAPE.0 || vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                    let pick = if vk == VK_ESCAPE.0 { -1 } else { cur };
                    let _ = ReleaseCapture();
                    let _ = PostMessageW(Some(d.owner), WM_PICK, WPARAM(d.kind as usize), LPARAM(pick as isize));
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let b = Box::from_raw(d as *mut PopupData);
                drop(b);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

pub fn color_unused(_: Color) {}

/// Screenshots only (`LARP_SHOT_CONSOLE=open`): the console dropdown open on the Play page. The popup is a
/// window of its own, so its picture is laid over the shot afterwards: this marks the box open and gives back
/// what draws the list.
pub fn shot_console_popup(app: &mut App) -> Option<Box<dyn FnOnce(&GdiBitmap)>> {
    if std::env::var("LARP_SHOT_CONSOLE").as_deref() != Ok("open") || app.page != Page::Play {
        return None;
    }
    let id = app.ids.console;
    if id == 0 || !app.ctl[id].visible {
        return None;
    }
    if let Kind::Dropdown { open, .. } = &mut app.ctl[id].kind {
        *open = true;
    }
    let (k, hx, b) = (app.k, app.hero_x(), app.ctl[id].b);
    let (pad, row) = ((5.0 * k) as i32, (44.0 * k) as i32);
    let d = PopupData { owner: HWND::default(), items: vec!["Xbox Series X".to_owned(), "Xbox Series S".to_owned()], chosen: app.series_s as i32, row_dip: 44.0, k, hot: if std::env::var("LARP_SHOT_CONSOLE_HOT").is_ok() { 1 } else { -1 }, kind: 0, w: b.w, h: 2 * row + 2 * pad };
    let (x, y) = (hx + b.x, b.y + b.h + (6.0 * k) as i32);
    Some(Box::new(move |buf: &GdiBitmap| paint_popup_at(&d, buf.hdc(), x, y)))
}

fn paint_popup_at(d: &PopupData, hdc: HDC, x: i32, y: i32) {
    let b = GdiBitmap::new(d.w, d.h);
    paint_popup(d, HWND::default(), b.hdc());
    b.blit(hdc, x, y, 0, 0, d.w, d.h);
}
