// Ported from Ignition's Dialog.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `Dialog.cs`: the launcher's popups. A dark window with the mark, a small caption over a large title, a
//! thin line, grey text and round-ended buttons (the main one white), in place of Windows' message boxes.
//! `Dialog::show` is `Dialog.Show`. The window itself is [`run_modal`]: a borderless popup that fades in and
//! out, disables its owner and runs its own message loop until it closes, for any [`Modal`] (the build
//! chooser, the changelog, the questionnaire ... are Modals too). The pieces the Settings page reuses
//! (`PillButton`, `PillRadio`, `BoxCheck`, `DialogHeader`) are in `kit.rs`. Based on Ignition by zro (MIT).
#![allow(unsafe_code)]

use std::path::PathBuf;
use std::sync::Once;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

use super::anim::now;
use super::controls::Canvas;
use super::gdi::{self, FontSpec, GdiBitmap, Tf, wide};
use super::gdip::{Pen, Rect, RectF};
use super::kit::*;
use super::lang;
use super::theme::{rounded_exact, th};

// -------------------------------------------------------------------------------------------------
// The popup window
// -------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pointer {
    Move,
    Down,
    Up,
}

/// What a popup shows and does; the host window around it is [`run_modal`].
pub trait Modal {
    fn scene(&mut self) -> &mut Scene;
    /// The client size in pixels.
    fn size(&self) -> (i32, i32);
    /// The frame, the header and whatever the popup draws itself; the scene's widgets come after.
    fn paint(&mut self, c: &Canvas);
    /// A widget was used.
    fn event(&mut self, ev: Ev, host: &mut Host);
    /// About every 15 ms while open: poll a worker, count down.
    fn tick(&mut self, _host: &mut Host) {}
    fn wheel(&mut self, _delta: i32, _x: i32, _y: i32) -> bool {
        false
    }
    /// Pointer events for what the popup paints itself (lists). True when taken.
    fn pointer(&mut self, _e: Pointer, _x: i32, _y: i32, _host: &mut Host) -> bool {
        false
    }
    /// A key the popup wants before the widgets (true: taken).
    fn key(&mut self, _vk: u16, _host: &mut Host) -> bool {
        false
    }
    /// Esc, or the window's close.
    fn cancel(&mut self, host: &mut Host) {
        host.close();
    }
    /// Whether a press here moves the window.
    fn draggable(&self, _x: i32, _y: i32) -> bool {
        true
    }
    /// True while something of its own moves (keeps the frames coming).
    fn animating(&self) -> bool {
        false
    }
}

pub struct Host {
    pub hwnd: HWND,
    pub closing: bool,
    pub redraw: bool,
}

impl Host {
    pub fn close(&mut self) {
        self.closing = true;
    }
    pub fn repaint(&mut self) {
        self.redraw = true;
    }
}

struct State {
    m: *mut dyn Modal,
    host: Host,
    bmp: Option<GdiBitmap>,
    born: f64,
    closing_at: Option<f64>,
    tracking: bool,
    done: bool,
    blink: i64,
    size: (i32, i32),
}

fn state(hwnd: HWND) -> Option<&'static mut State> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut State;
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

/// The scale a window opened over `owner` uses: its dpi (and the zoom the launcher gave it, 1).
pub fn scale_for(owner: Option<HWND>) -> f32 {
    super::window::dpi_aware();
    unsafe {
        match owner {
            Some(o) => GetDpiForWindow(o).max(96) as f32 / 96.0,
            None => windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as f32 / 96.0,
        }
    }
}

/// Paints a popup into a bitmap (the window's paint, and the screenshots').
pub fn render(m: &mut dyn Modal) -> GdiBitmap {
    let (w, h) = m.size();
    let k = m.scene().k;
    let buf = GdiBitmap::new(w, h);
    {
        let (g, _keep) = buf.graphics();
        g.smooth(true);
        let c = Canvas { g: &g, hdc: buf.hdc(), ox: 0, oy: 0, k };
        m.paint(&c);
        m.scene().paint(&c);
    }
    buf
}

const WM_MOUSELEAVE: u32 = 0x02A3;
const FADE_IN: f64 = 160.0;
const FADE_OUT: f64 = 110.0;

/// Opens the popup over `owner` (or the screen's middle) and returns when it has closed.
pub fn run_modal(owner: Option<HWND>, m: &mut dyn Modal) {
    unsafe {
        super::window::dpi_aware();
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        static REG: Once = Once::new();
        let class = wide("MangroveDialog");
        REG.call_once(|| {
            let (icon, icon_small) = super::window::app_icons();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW | CS_DBLCLKS,
                lpfnWndProc: Some(dlg_proc),
                hIcon: icon,
                hIconSm: icon_small,
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let (w, h) = m.size();
        let (mut x, mut y) = (0, 0);
        let mut area = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) };
        if let Some(o) = owner {
            let mut r = RECT::default();
            if GetWindowRect(o, &mut r).is_ok() && !IsIconic(o).as_bool() {
                area = r;
            }
        }
        x = x.max(area.left + (area.right - area.left - w) / 2);
        y = y.max(area.top + (area.bottom - area.top - h) / 2);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        x = x.clamp(0, (sw - w).max(0));
        y = y.clamp(0, (sh - h).max(0));
        // SAFETY (lifetime): the pointer lives only while this function runs the window's loop.
        let mp: *mut dyn Modal = std::mem::transmute::<&mut dyn Modal, &'static mut dyn Modal>(m);
        let mut st = Box::new(State { m: mp, host: Host { hwnd: HWND::default(), closing: false, redraw: false }, bmp: None, born: now(), closing_at: None, tracking: false, done: false, blink: 0, size: (w, h) });
        let hwnd = match CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PCWSTR(class.as_ptr()),
            PCWSTR(wide(&lang::t("Mangrove")).as_ptr()),
            WS_POPUP,
            x,
            y,
            w,
            h,
            owner,
            None,
            Some(hinst.into()),
            Some(&mut *st as *mut State as *const _),
        ) {
            Ok(h) => h,
            Err(_) => return,
        };
        st.host.hwnd = hwnd;
        let round = 2i32;
        let _ = DwmSetWindowAttribute(hwnd, windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(33), &round as *const i32 as *const _, 4);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        if let Some(o) = owner {
            let _ = EnableWindow(o, false);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetTimer(Some(hwnd), 1, 15, None);
        let mut msg = MSG::default();
        while !st.done && !caught() {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                if r.0 == 0 {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(o) = owner {
            let _ = EnableWindow(o, true);
            let _ = SetForegroundWindow(o);
        }
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        drop(st);
    }
    rethrow();
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn dispatch(st: &mut State, evs: Vec<Ev>) {
    for e in evs {
        let m = unsafe { &mut *st.m };
        m.event(e, &mut st.host);
    }
}

thread_local! {
    /// A panic caught in a dialog's or a list's procedure, carried out of its message loop to the code
    /// that opened it ([`rethrow`]): a launcher window that opened it closes, and the dialogs follow.
    static CAUGHT: std::cell::RefCell<Option<Box<dyn std::any::Any + Send>>> = const { std::cell::RefCell::new(None) };
}

fn caught() -> bool {
    CAUGHT.with(|c| c.borrow().is_some())
}

fn rethrow() {
    if let Some(p) = CAUGHT.with(|c| c.borrow_mut().take()) {
        std::panic::resume_unwind(p);
    }
}

/// A procedure under the guards of the launcher window's (`window::wnd_proc`): a message sent while it
/// already runs further up the stack (a dialog over this dialog) leaves its state alone (the screen keeps
/// what is on it, input and timers wait); a panic stops the dialog's loop.
fn guarded(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, f: fn(HWND, u32, WPARAM, LPARAM) -> LRESULT) -> LRESULT {
    unsafe {
        if caught() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let Some(inside) = super::window::enter(hwnd) else {
            return match msg {
                // the screen keeps what is on it; the dialog's own timer repaints it once it runs again
                WM_PAINT => {
                    let _ = ValidateRect(Some(hwnd), None);
                    LRESULT(0)
                }
                WM_TIMER | WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_MOUSEWHEEL | WM_KEYDOWN | WM_CHAR => LRESULT(0),
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            };
        };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(hwnd, msg, wp, lp)));
        drop(inside);
        r.unwrap_or_else(|p| {
            CAUGHT.with(|c| *c.borrow_mut() = Some(p));
            LRESULT(0)
        })
    }
}

extern "system" fn dlg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    guarded(hwnd, msg, wp, lp, dlg_handle)
}

fn dlg_handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let Some(st) = state(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
        let m = &mut *st.m;
        let (mx, my) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
        match msg {
            WM_NCHITTEST => {
                let mut pt = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
                let _ = ScreenToClient(hwnd, &mut pt);
                let over = m.scene().over_widget(pt.x, pt.y);
                if !over && m.draggable(pt.x, pt.y) {
                    return LRESULT(HTCAPTION as isize);
                }
                return LRESULT(HTCLIENT as isize);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let b = render(m);
                b.blit(hdc, 0, 0, 0, 0, st.size.0, st.size.1);
                st.bmp = Some(b);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                if (lp.0 & 0xffff) as u32 == HTCLIENT {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = ScreenToClient(hwnd, &mut pt);
                    let id = if m.scene().hand_at(pt.x, pt.y) {
                        IDC_HAND
                    } else if m.scene().text_cursor_at(pt.x, pt.y) {
                        IDC_IBEAM
                    } else {
                        IDC_ARROW
                    };
                    SetCursor(LoadCursorW(None, id).ok());
                    return LRESULT(1);
                }
            }
            WM_MOUSEMOVE => {
                if !st.tracking {
                    st.tracking = true;
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                }
                let taken = m.pointer(Pointer::Move, mx, my, &mut st.host);
                let _ = taken;
                m.scene().mouse_move(mx, my);
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                st.tracking = false;
                m.scene().mouse_leave();
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let _ = SetFocus(Some(hwnd));
                if !m.pointer(Pointer::Down, mx, my, &mut st.host) {
                    m.scene().mouse_down(mx, my);
                }
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if !m.pointer(Pointer::Up, mx, my, &mut st.host) {
                    let evs = m.scene().mouse_up(mx, my);
                    dispatch(st, evs);
                }
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as i16 as i32;
                let mut pt = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
                let _ = ScreenToClient(hwnd, &mut pt);
                if m.wheel(delta, pt.x, pt.y) {
                    invalidate(hwnd);
                }
                return LRESULT(0);
            }
            WM_CHAR => {
                if let Some(c) = char::from_u32(wp.0 as u32) {
                    let evs = m.scene().char(c);
                    dispatch(st, evs);
                    invalidate(hwnd);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                if vk == VK_ESCAPE.0 {
                    m.cancel(&mut st.host);
                } else if m.key(vk, &mut st.host) {
                } else if ctrl && (vk == 0x56 || vk == 0x43 || vk == 0x58) && m.scene().focused_edit() {
                    if vk == 0x56 {
                        if let Some(t) = paste_text(hwnd) {
                            let evs = m.scene().paste(&t);
                            dispatch(st, evs);
                        }
                    } else if let Some(t) = m.scene().selected_text() {
                        crate::play::launcher::sys::copy_text(hwnd.0 as isize, &t);
                        if vk == 0x58 {
                            let evs = m.scene().key_down(0x2e, false, false);
                            dispatch(st, evs);
                        }
                    }
                } else {
                    let evs = m.scene().key_down(vk, ctrl, shift);
                    dispatch(st, evs);
                }
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_TIMER => {
                let t = now();
                m.tick(&mut st.host);
                let mut any = m.scene().step() | m.animating();
                let phase = (t / 530.0) as i64;
                if m.scene().focused_edit() && phase != st.blink {
                    any = true;
                }
                st.blink = phase;
                // the fade in and out
                let alpha = match st.closing_at {
                    None => ((t - st.born) / FADE_IN).clamp(0.0, 1.0),
                    Some(c) => 1.0 - ((t - c) / FADE_OUT).clamp(0.0, 1.0),
                };
                if st.host.closing && st.closing_at.is_none() {
                    st.closing_at = Some(t);
                }
                if (st.closing_at.is_none() && t - st.born < FADE_IN + 30.0) || st.closing_at.is_some() {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), (alpha * 255.0) as u8, LWA_ALPHA);
                }
                if st.closing_at.is_some() && alpha <= 0.0 {
                    st.done = true;
                    return LRESULT(0);
                }
                if any || st.host.redraw {
                    st.host.redraw = false;
                    invalidate(hwnd);
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                m.cancel(&mut st.host);
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                st.done = true;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// Text from the clipboard.
pub fn paste_text(hwnd: HWND) -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: the clipboard is open only here; the block is read while locked and copied.
    unsafe {
        if OpenClipboard(hwnd.0 as _) == 0 {
            return None;
        }
        let mut out = None;
        let h = GetClipboardData(CF_UNICODETEXT);
        if !h.is_null() {
            let p = GlobalLock(h as _).cast::<u16>();
            if !p.is_null() {
                let mut n = 0;
                while *p.add(n) != 0 && n < 1 << 16 {
                    n += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                GlobalUnlock(h as _);
            }
        }
        CloseClipboard();
        out
    }
}

// -------------------------------------------------------------------------------------------------
// Dialog.Show
// -------------------------------------------------------------------------------------------------

const BTN: u32 = 100;

pub struct Dialog {
    scene: Scene,
    w: i32,
    h: i32,
    title: String,
    body: String,
    body_rect: Rect,
    texts: Vec<String>,
    cancel: usize,
    primary: usize,
    pub result: usize,
    wait: u32,
    wait_started: f64,
    shown_wait: u32,
    k: f32,
}

impl Dialog {
    /// The popup for `Dialog.Show`: `buttons` left to right, `primary` the white one (None: the last), `cancel`
    /// the answer for Esc and the close mark, `wait_seconds` the seconds the main button counts down first.
    pub fn new(k: f32, title: &str, body: &str, buttons: &[&str], primary: Option<usize>, cancel: usize, wait_seconds: u32) -> Dialog {
        let t = th();
        let s = |v: f32| sc(k, v);
        let texts: Vec<String> = if buttons.is_empty() { vec![lang::t("OK")] } else { buttons.iter().map(|b| (*b).to_owned()).collect() };
        let primary = primary.unwrap_or(texts.len() - 1).min(texts.len() - 1);
        let mut scene = Scene::new(k, t.p().surface);
        let left = header_text_left(k);
        let right = s(44.0);
        let hh = header_height(k);
        // the buttons first: a longer (translated) label widens the popup
        let (bh, gap) = (s(54.0), s(16.0));
        let widths: Vec<i32> = texts
            .iter()
            .enumerate()
            .map(|(i, tx)| {
                let label = if i == primary && wait_seconds > 0 { format!("{}  ({wait_seconds})", t.case(tx)) } else { tx.clone() };
                s(170.0).max(measure(k, &t.pick("Display Bold", 11.0), &t.case(&label), 0, ONE).0 + s(64.0))
            })
            .collect();
        let row: i32 = widths.iter().sum::<i32>() + gap * (texts.len() as i32 - 1);
        let w = s(780.0).max(row + left + right);
        let body_font = t.pick("Text Regular", 11.25);
        let (_, bh_text) = measure(k, &body_font, body, w - left - right, WRAP);
        let body_rect = Rect::new(left, hh + s(18.0), w - left - right, bh_text);
        let y = (hh + s(110.0)).max(body_rect.y + bh_text + s(56.0));
        let mut x = w - right;
        for i in (0..texts.len()).rev() {
            x -= widths[i];
            scene.pill(BTN + i as u32, &texts[i], i == primary, 11.0, Rect::new(x, y, widths[i], bh));
            if let Some(wd) = scene.get(BTN + i as u32) {
                if let Kind::Pill { primary: p, .. } = &mut wd.kind {
                    p.set(i == primary);
                }
            }
            x -= gap;
        }
        scene.put(1, || Kind::Close, close_rect(w, k));
        let h = y + bh + s(36.0);
        scene.focus_id(BTN + primary as u32);
        let mut d = Dialog { scene, w, h, title: title.to_owned(), body: body.to_owned(), body_rect, texts, cancel, primary, result: cancel, wait: wait_seconds, wait_started: now(), shown_wait: wait_seconds, k };
        if wait_seconds > 0 {
            d.scene.set_enabled(BTN + primary as u32, false);
            d.set_wait_label();
            // Enter can't press the waiting one: focus another button, when there is one
            if let Some(o) = (0..d.texts.len()).find(|&i| i != primary) {
                d.scene.focus_id(BTN + o as u32);
            }
        }
        d
    }

    fn set_wait_label(&mut self) {
        let text = self.texts[self.primary].clone();
        let label = if self.shown_wait > 0 { format!("{}  ({})", th().case(&text), self.shown_wait) } else { text };
        let id = BTN + self.primary as u32;
        if let Some(w) = self.scene.get(id) {
            if let Kind::Pill { text: t, .. } = &mut w.kind {
                *t = if self.shown_wait > 0 { label } else { th().case(&label) };
            }
        }
    }

    /// `Dialog.Show`: the index of the button pressed (the cancel index when closed by the mark or Esc).
    pub fn show(owner: Option<HWND>, title: &str, body: &str, buttons: &[&str], primary: Option<usize>, cancel: usize, wait_seconds: u32) -> usize {
        let k = scale_for(owner);
        let mut d = Dialog::new(k, title, body, buttons, primary, cancel, wait_seconds);
        run_modal(owner, &mut d);
        d.result
    }

    /// The common one: a message with an OK button.
    pub fn info(owner: Option<HWND>, title: &str, body: &str) {
        let ok = lang::t("OK");
        Dialog::show(owner, title, body, &[&ok], None, 0, 0);
    }
}

impl Modal for Dialog {
    fn scene(&mut self) -> &mut Scene {
        &mut self.scene
    }
    fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }
    fn paint(&mut self, c: &Canvas) {
        paint_frame(c, self.w, self.h);
        paint_header(c, self.w, &self.title, true, self.k);
        c.text(&self.body, &th().pick("Text Regular", 11.25), self.body_rect, th().p().body, WRAP);
    }
    fn event(&mut self, ev: Ev, host: &mut Host) {
        match ev.id {
            1 => {
                self.result = self.cancel;
                host.close();
            }
            id if id >= BTN && ev.what == What::Click => {
                self.result = (id - BTN) as usize;
                host.close();
            }
            _ => {}
        }
    }
    fn tick(&mut self, _host: &mut Host) {
        if self.wait > 0 && self.shown_wait > 0 {
            let left = self.wait.saturating_sub(((now() - self.wait_started) / 1000.0) as u32);
            if left != self.shown_wait {
                self.shown_wait = left;
                self.set_wait_label();
                if left == 0 {
                    self.scene.set_enabled(BTN + self.primary as u32, true);
                    self.scene.focus_id(BTN + self.primary as u32);
                }
            }
        }
    }
    fn cancel(&mut self, host: &mut Host) {
        self.result = self.cancel;
        host.close();
    }
}

// -------------------------------------------------------------------------------------------------
// The choice list under a picker (`ChoiceList`)
// -------------------------------------------------------------------------------------------------

struct ListData {
    items: Vec<String>,
    chosen: i32,
    hot: i32,
    top: usize,
    rows: usize,
    k: f32,
    w: i32,
    h: i32,
    row: i32,
    result: Option<usize>,
    done: bool,
}

fn list_row_at(d: &ListData, x: i32, y: i32) -> i32 {
    let pad = sc(d.k, 5.0);
    if x < pad || x >= d.w - pad || y < pad {
        return -1;
    }
    let i = (y - pad) / d.row.max(1);
    if (i as usize) < d.rows && d.top + (i as usize) < d.items.len() { (d.top + i as usize) as i32 } else { -1 }
}

fn paint_list(d: &ListData, hdc: HDC) {
    let t = th();
    let p = t.p();
    let buf = GdiBitmap::new(d.w, d.h);
    {
        let (g, _k) = buf.graphics();
        g.smooth(true);
        g.clear(p.control);
        let k = d.k;
        let cv = Canvas { g: &g, hdc: buf.hdc(), ox: 0, oy: 0, k };
        let pad = sc(k, 5.0);
        let spec = t.pick("Text Medium", 9.25);
        for i in 0..d.rows {
            let at = d.top + i;
            let Some(text) = d.items.get(at) else { break };
            let r = Rect::new(pad, pad + i as i32 * d.row, d.w - 2 * pad, d.row);
            let hot = d.hot == at as i32;
            if hot {
                g.fill_path(&t.rounded(r.f(), 3.0 * k), p.control_hover);
            }
            let col = if at as i32 == d.chosen || hot { p.heading } else { p.text };
            let x = sc(k, 16.0);
            cv.text(text, &spec, Rect::new(x, r.y, r.right() - x - sc(k, 30.0), r.h), col, Tf(MIDDLE.0 | Tf::END_ELLIPSIS.0));
            if at as i32 == d.chosen {
                let (cx, cy, a) = (d.w as f32 - 22.0 * k, r.y as f32 + r.h as f32 / 2.0, 4.5 * k);
                g.draw_lines(Pen::new(p.accent, 1.8 * k).round(), &[(cx - a, cy), (cx - a / 3.0, cy + a * 0.7), (cx + a, cy - a * 0.7)]);
            }
        }
        g.draw_path(&rounded_exact(RectF::new(0.5, 0.5, d.w as f32 - 1.5, d.h as f32 - 1.5), 4.0 * k), Pen::new(p.surface_line, 1.0));
    }
    buf.blit(hdc, 0, 0, 0, 0, d.w, d.h);
}

extern "system" fn list_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    guarded(hwnd, msg, wp, lp, list_handle)
}

fn list_handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ListData;
        if p.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let d = &mut *p;
        let (mx, my) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
        match msg {
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_list(d, hdc);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let h = list_row_at(d, mx, my);
                if h != d.hot {
                    d.hot = h;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                SetCursor(LoadCursorW(None, if h >= 0 { IDC_HAND } else { IDC_ARROW }).ok());
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as i16 as i32;
                let max = d.items.len().saturating_sub(d.rows);
                d.top = if delta > 0 { d.top.saturating_sub(1) } else { (d.top + 1).min(max) };
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP => {
                let inside = mx >= 0 && my >= 0 && mx < d.w && my < d.h;
                if msg == WM_LBUTTONDOWN && !inside {
                    d.done = true;
                } else if msg == WM_LBUTTONUP && inside {
                    let i = list_row_at(d, mx, my);
                    if i >= 0 {
                        d.result = Some(i as usize);
                        d.done = true;
                    }
                }
                return LRESULT(0);
            }
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                d.done = true;
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// `ChoiceList.ShowUnder`: a dark list under `anchor` (client coordinates of `owner`); the index picked.
pub fn choose_from(owner: HWND, anchor: Rect, items: &[String], chosen: i32, k: f32) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        static REG: Once = Once::new();
        let class = wide("MangroveChoice");
        REG.call_once(|| {
            let wc = WNDCLASSW { style: CS_DROPSHADOW, lpfnWndProc: Some(list_proc), hInstance: hinst.into(), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
            RegisterClassW(&wc);
        });
        let mut pt = POINT { x: anchor.x, y: anchor.bottom() };
        let _ = ClientToScreen(owner, &mut pt);
        let row = sc(k, 36.0);
        let pad = sc(k, 5.0);
        let rows = items.len().min(9);
        let (w, h) = (anchor.w.max(sc(k, 160.0)), rows as i32 * row + 2 * pad);
        let top = if chosen >= 0 { (chosen as usize).saturating_sub(rows / 2).min(items.len() - rows) } else { 0 };
        let mut data = Box::new(ListData { items: items.to_vec(), chosen, hot: -1, top, rows, k, w, h, row, result: None, done: false });
        let y = pt.y + sc(k, 4.0);
        let p = match CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST, PCWSTR(class.as_ptr()), PCWSTR::null(), WS_POPUP, pt.x, y, w, h, Some(owner), None, Some(hinst.into()), Some(&mut *data as *mut ListData as *const _)) {
            Ok(p) => p,
            Err(_) => return None,
        };
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, sc(k, 8.0), sc(k, 8.0));
        SetWindowRgn(p, Some(rgn), true);
        let _ = ShowWindow(p, SW_SHOWNOACTIVATE);
        SetCapture(p);
        let mut msg = MSG::default();
        while !data.done && !caught() {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                if r.0 == 0 {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                break;
            }
            // keys go to the list, which does not take the focus
            if msg.message == WM_KEYDOWN && msg.wParam.0 as u16 == VK_ESCAPE.0 {
                data.done = true;
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = ReleaseCapture();
        let _ = DestroyWindow(p);
        rethrow();
        data.result
    }
}

/// Opens the list of the picker widget `id` of a popup and sets its choice; true when it changed.
pub fn pick_for(host: &Host, scene: &mut Scene, id: Wid, items: &[String]) -> Option<usize> {
    let w = scene.ws.iter().find(|w| w.id == id)?;
    let (r, cur) = (w.r, scene.index(id) as i32);
    scene.set_open(id, true);
    let got = choose_from(host.hwnd, r, items, cur, scene.k);
    scene.set_open(id, false);
    if let Some(i) = got {
        scene.set_index(id, i);
    }
    got
}

// -------------------------------------------------------------------------------------------------
// File and folder pickers
// -------------------------------------------------------------------------------------------------

/// Windows' folder picker.
pub fn pick_folder(title: &str) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::{FILEOPENDIALOGOPTIONS, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows::core::HSTRING;
    // SAFETY: COM on this thread, the dialog's own calls; the path is freed after it is copied.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(FILEOPENDIALOGOPTIONS(options.0 | FOS_PICKFOLDERS.0 | FOS_FORCEFILESYSTEM.0)).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// Windows' file picker for a zip.
pub fn pick_zip(title: &str) -> Option<PathBuf> {
    crate::play::launcher::sys::pick_zip_to_open(title)
}

/// Measures text at scale `k` (no canvas needed).
pub fn measure(k: f32, spec: &FontSpec, s: &str, max_w: i32, f: Tf) -> (i32, i32) {
    gdi::measure_text(s, &gdi::font(spec, 96.0 * k), max_w, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_is_laid_out_and_answers_its_buttons() {
        let mut d = Dialog::new(1.0, "Title", "A line of text for the body of the popup.", &["Cancel", "Delete"], None, 0, 0);
        let (w, h) = d.size();
        assert!(w >= 780 && h > 200);
        // the main button is the last one, and Esc answers the cancel index
        assert_eq!(d.primary, 1);
        let mut host = Host { hwnd: HWND::default(), closing: false, redraw: false };
        d.event(Ev { id: BTN + 1, what: What::Click }, &mut host);
        assert!(host.closing && d.result == 1);
        let mut d2 = Dialog::new(1.0, "T", "b", &["OK"], None, 0, 3);
        // the waiting main button is disabled and counts
        assert!(!d2.scene.ws.iter().find(|w| w.id == BTN).unwrap().enabled);
        assert!(d2.scene.text_of(BTN).contains("(3)"));
        d2.wait_started -= 4000.0;
        d2.tick(&mut host);
        assert!(d2.scene.ws.iter().find(|w| w.id == BTN).unwrap().enabled);
    }
}
