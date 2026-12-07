//! The mod's menu: F5 (or RB + D-pad Right on an Xbox pad) opens and closes it. It is a small
//! window of its own laid over the game window (topmost, never focused, mouse passes through),
//! drawn with plain Windows drawing, so it is the same on every runtime and never touches the
//! game's picture. Up/Down choose a row, Left/Right (or Enter / A) change it; every change
//! applies at once and is written to protagonist-swap.ini.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
    InvalidateRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TextOutW, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_F5, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
    XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_STATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetClientRect,
    GetForegroundWindow, GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible, LWA_ALPHA, MSG,
    PM_REMOVE, PeekMessageW, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, TranslateMessage, WM_PAINT, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::settings::{self, Wardrobe};

static OPEN: AtomicBool = AtomicBool::new(false);
static ROW: AtomicUsize = AtomicUsize::new(0);
static OVERLAY: AtomicUsize = AtomicUsize::new(0);

pub fn is_open() -> bool {
    OPEN.load(Relaxed)
}

const ROWS: usize = 8;
const WIDTH: i32 = 560;
const ROW_H: i32 = 34;
const TOP: i32 = 58;
const HEIGHT: i32 = TOP + ROWS as i32 * ROW_H + 64;
/// Where a row's value begins.
const VALUE_X: i32 = 220;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// The lead a row is about: rows 1 to 3 Lucia's, 4 to 6 Jason's.
fn lead_of_row(row: usize) -> usize {
    if row >= 4 { 1 } else { 0 }
}

fn character_text(lead: usize) -> String {
    let c = settings::character(lead);
    match crate::wears::status(lead) {
        crate::wears::NO_LOOKS if c.key != 0 => format!("{}  (has no looks: can't be worn)", c.name),
        crate::wears::NOT_FOUND if c.key != 0 => format!("{}  (not in the game)", c.name),
        _ => c.name.to_string(),
    }
}

fn look_text(lead: usize) -> String {
    if settings::character(lead).key == 0 {
        return "-".into();
    }
    match crate::wears::looks(lead) {
        0 => settings::look(lead).to_string(),
        n => format!("{}  (0 to {})", settings::look(lead).min(n - 1), n - 1),
    }
}

/// The name of the look row: the character's own outfits are what it picks from, so it is named
/// after the character ("Raul's outfit"), not after the lead ("Jason's look" read as Jason's own
/// clothes, 2026-12-06).
fn look_name(lead: usize) -> String {
    let c = settings::character(lead);
    let who = if c.key == 0 { ["Lucia", "Jason"][lead] } else { c.name };
    format!("{who}'s outfit")
}

fn row_text(row: usize) -> (String, String) {
    match row {
        0 => ("Mod".into(), if settings::restore() { "OFF".into() } else { "ON".into() }),
        1 => ("Lucia plays as".into(), character_text(0)),
        2 => (look_name(0), look_text(0)),
        3 => ("Lucia's wardrobe".into(), wardrobe_text(0)),
        4 => ("Jason plays as".into(), character_text(1)),
        5 => (look_name(1), look_text(1)),
        6 => ("Jason's wardrobe".into(), wardrobe_text(1)),
        // On, the character a lead plays as is shown as that lead wherever the game has them,
        // so that no scene shows the same character twice.
        _ => ("Swap places".into(), if settings::swap_places() { "ON  (no doubles)".into() } else { "OFF".into() }),
    }
}

/// The wardrobe row says what each setting does to the outfit above it: off, the outfit picked
/// is kept as it is; on, the game's own clothes go over it.
fn wardrobe_text(lead: usize) -> String {
    if settings::wardrobe(lead) == Wardrobe::Off { "OFF  (keeps the outfit)".into() } else { "ON  (game's clothes)".into() }
}

/// Left (-1) or right (+1) on a row.
fn change(row: usize, step: i32) {
    let lead = lead_of_row(row);
    match row {
        0 => {
            settings::set_restore(!settings::restore());
            crate::log(&format!("menu: mod {}", if settings::restore() { "OFF" } else { "ON" }));
        }
        1 | 4 => {
            let n = settings::roster(lead).len() as i32;
            let i = (settings::character_index(lead) as i32 + step).rem_euclid(n) as usize;
            settings::set_character(lead, i);
            crate::log(&format!("menu: {} plays as {}", if lead == 0 { "Lucia" } else { "Jason" }, settings::character(lead).name));
        }
        2 | 5 => {
            if settings::character(lead).key == 0 {
                return;
            }
            // The character's own number of looks once it is known, else as far as is looked.
            let n = match crate::wears::looks(lead) {
                0 => 32,
                n => n as i32,
            };
            let look = (settings::look(lead) as i32 + step).rem_euclid(n) as usize;
            settings::set_look(lead, look);
            crate::log(&format!("menu: {}'s look {look}", if lead == 0 { "Lucia" } else { "Jason" }));
        }
        3 => {
            // ON is what was AUTO: the wardrobe's things go on, an outfit the game makes for
            // Lucia herself does not.
            let w = if settings::wardrobe(0) == Wardrobe::Off { Wardrobe::Auto } else { Wardrobe::Off };
            settings::set_wardrobe(0, w);
            crate::log(&format!("menu: Lucia's wardrobe {}", if w == Wardrobe::Off { "OFF" } else { "ON" }));
        }
        6 => {
            let w = if settings::wardrobe(1) == Wardrobe::Off { Wardrobe::On } else { Wardrobe::Off };
            settings::set_wardrobe(1, w);
            crate::log(&format!("menu: Jason's wardrobe {w:?}"));
        }
        _ => {
            settings::set_swap_places(!settings::swap_places());
            crate::log(&format!("menu: swap places {}", if settings::swap_places() { "ON" } else { "OFF" }));
        }
    }
}
const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let dc = unsafe { BeginPaint(hwnd, &mut ps) };
    let fill = |r: RECT, c: u32| unsafe {
        let b = CreateSolidBrush(c);
        FillRect(dc, &r, b);
        DeleteObject(b);
    };
    fill(RECT { left: 0, top: 0, right: WIDTH, bottom: HEIGHT }, rgb(14, 14, 18));
    fill(RECT { left: 0, top: 0, right: WIDTH, bottom: 46 }, rgb(176, 38, 98));
    let face = wide("Segoe UI\0");
    let big = unsafe { CreateFontW(26, 0, 0, 0, 700, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr()) };
    let normal = unsafe { CreateFontW(21, 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr()) };
    let small = unsafe { CreateFontW(16, 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr()) };
    unsafe { SetBkMode(dc, TRANSPARENT as i32) };
    let text = |x: i32, y: i32, s: &str, color: u32, font| unsafe {
        SelectObject(dc, font);
        SetTextColor(dc, color);
        let w = wide(s);
        TextOutW(dc, x, y, w.as_ptr(), w.len() as i32);
    };
    text(16, 9, "PROTAGONIST SWAP", rgb(255, 255, 255), big);
    text(WIDTH - 150, 15, "F5 to close", rgb(255, 220, 235), small);
    let selected = ROW.load(Relaxed);
    for row in 0..ROWS {
        let y = TOP + row as i32 * ROW_H;
        if row == selected {
            fill(RECT { left: 8, top: y - 3, right: WIDTH - 8, bottom: y + ROW_H - 5 }, rgb(58, 46, 66));
        }
        let (name, value) = row_text(row);
        let c = if row == selected { rgb(255, 255, 255) } else { rgb(190, 190, 200) };
        text(20, y, &name, c, normal);
        text(VALUE_X, y, &format!("<  {value}  >"), c, normal);
    }
    text(16, HEIGHT - 52, "Up/Down: choose   Left/Right or Enter: change", rgb(150, 150, 160), small);
    text(16, HEIGHT - 30, "Xbox pad: D-pad and A;  RB + D-pad Right opens/closes", rgb(150, 150, 160), small);
    unsafe {
        DeleteObject(big);
        DeleteObject(normal);
        DeleteObject(small);
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        unsafe { paint(hwnd) };
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// The game's window: the largest visible top-level window of this process that is not ours.
fn game_window() -> HWND {
    struct Find {
        pid: u32,
        ours: usize,
        best: HWND,
        area: i64,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
        let f = unsafe { &mut *(lparam as *mut Find) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == f.pid && hwnd as usize != f.ours && unsafe { IsWindowVisible(hwnd) } != 0 {
            let mut r: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut r) };
            let area = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
            if area > f.area {
                f.area = area;
                f.best = hwnd;
            }
        }
        1
    }
    let mut f = Find { pid: unsafe { GetCurrentProcessId() }, ours: OVERLAY.load(Relaxed), best: std::ptr::null_mut(), area: 0 };
    unsafe { EnumWindows(Some(each), &mut f as *mut Find as LPARAM) };
    f.best
}

fn foreground_is_ours() -> bool {
    let w = unsafe { GetForegroundWindow() };
    if w.is_null() {
        return false;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(w, &mut pid) };
    pid == unsafe { GetCurrentProcessId() }
}

/// The menu's thread: makes the window, then every 16 ms reads the keys and the pad.
pub fn run() {
    let class = wide("ProtagonistSwapMenu\0");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
        lpszClassName: class.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    unsafe { RegisterClassW(&wc) };
    let title = wide("Protagonist Swap\0");
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            WIDTH,
            HEIGHT,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            wc.hInstance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        crate::log("menu: its window could not be made");
        return;
    }
    OVERLAY.store(hwnd as usize, Relaxed);
    unsafe { SetLayeredWindowAttributes(hwnd, 0, 235, LWA_ALPHA) };
    crate::log("menu ready: F5 (or RB + D-pad Right on an Xbox pad) opens it");

    let mut keys_before = [false; 6];
    let mut pad_before: u16 = 0;
    let mut shown = false;
    let mut frame = 0u64;
    loop {
        frame += 1;
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let front = foreground_is_ours();
        // The keyboard: edges of F5, the arrows and Enter (our own reads, not the hidden ones).
        let vks = [VK_F5, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN];
        let mut pressed = [false; 6];
        for (i, vk) in vks.iter().enumerate() {
            let down = crate::iat::real_async(i32::from(*vk)) as u16 & 0x8000 != 0;
            pressed[i] = front && down && !keys_before[i];
            keys_before[i] = down;
        }
        // The first Xbox pad that answers.
        let mut pad: u16 = 0;
        for user in 0..4 {
            let mut st: XINPUT_STATE = unsafe { std::mem::zeroed() };
            if crate::iat::real_pad(user, &mut st) == 0 {
                pad = st.Gamepad.wButtons;
                break;
            }
        }
        let pad_new = pad & !pad_before;
        pad_before = pad;
        let pad_on = |b: u16| front && pad_new & b != 0;
        let toggle = pressed[0] || (front && pad & XINPUT_GAMEPAD_RIGHT_SHOULDER != 0 && pad_new & XINPUT_GAMEPAD_DPAD_RIGHT != 0);
        let mut dirty = false;
        if toggle {
            let open = !OPEN.load(Relaxed);
            OPEN.store(open, Relaxed);
            dirty = true;
        } else if OPEN.load(Relaxed) {
            let row = ROW.load(Relaxed);
            if pressed[1] || pad_on(XINPUT_GAMEPAD_DPAD_UP) {
                ROW.store((row + ROWS - 1) % ROWS, Relaxed);
                dirty = true;
            }
            if pressed[2] || pad_on(XINPUT_GAMEPAD_DPAD_DOWN) {
                ROW.store((row + 1) % ROWS, Relaxed);
                dirty = true;
            }
            if pressed[3] || pad_on(XINPUT_GAMEPAD_DPAD_LEFT) {
                change(row, -1);
                dirty = true;
            }
            if pressed[4] || pressed[5] || pad_on(XINPUT_GAMEPAD_DPAD_RIGHT) || pad_on(XINPUT_GAMEPAD_A) {
                change(row, 1);
                dirty = true;
            }
        }
        // Shown while open and the game is in front; placed over the game window's top left.
        let want = OPEN.load(Relaxed) && front;
        if want {
            let game = game_window();
            let mut p = POINT { x: 40, y: 40 };
            if !game.is_null() {
                unsafe { ClientToScreen(game, &mut p) };
            }
            unsafe { SetWindowPos(hwnd, HWND_TOPMOST, p.x, p.y, WIDTH, HEIGHT, SWP_NOACTIVATE | SWP_SHOWWINDOW) };
            // Also twice a second: what is known of a character (its looks, whether it can be
            // worn) comes in from the game's thread after the choice.
            if dirty || !shown || frame % 30 == 0 {
                unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            }
        } else if shown {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        shown = want;
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
}
