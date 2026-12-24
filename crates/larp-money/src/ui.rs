//! The menu: F6 (or RB + D-pad Left on an Xbox pad) opens and closes it. A small window laid
//! over the game window (topmost, never focused, mouse passes through), drawn with plain Windows
//! drawing, as the F5 menu is. Up/Down choose a row; Enter, Right or A applies a row; on the
//! custom row Left/Right change the amount and Enter applies it. A press only queues the action;
//! the game's tick runs it on the game's script thread ([`tick`]), and the menu says "applying..."
//! until then. While open, the keys it uses
//! are hidden from the game (import-table entries chained in front of whatever is there).

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect,
    PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_DOWN, VK_F6, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP};
use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
    XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_STATE, XInputGetState,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetClientRect, GetForegroundWindow,
    GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible, LWA_ALPHA, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, TranslateMessage,
    WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::wallet::{self, Bucket};

static OPEN: AtomicBool = AtomicBool::new(false);
/// The key is on (Menyoo's Mods submenu turns it off and on while the game runs).
static ENABLED: AtomicBool = AtomicBool::new(true);
/// The menu's thread made its window.
static STARTED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Relaxed);
    tracing::info!("money: the menu's key turned {} (Menyoo's Mods)", if on { "on" } else { "off" });
}

pub fn started() -> bool {
    STARTED.load(Relaxed)
}
static ROW: AtomicUsize = AtomicUsize::new(0);
static OVERLAY: AtomicUsize = AtomicUsize::new(0);

fn is_open() -> bool {
    OPEN.load(Relaxed)
}

struct Shown {
    balances: Option<[i64; 4]>,
    result: String,
    step: usize,
}
static SHOWN: Mutex<Shown> = Mutex::new(Shown { balances: None, result: String::new(), step: 3 });

const ROWS: usize = 6;
const WIDTH: i32 = 560;
const ROW_H: i32 = 34;
const INFO_Y: i32 = 56;
const TOP: i32 = 124;
const HEIGHT: i32 = TOP + ROWS as i32 * ROW_H + 100;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn row_text(row: usize, step: usize) -> (String, String) {
    match row {
        0 => ("Wallet".into(), "+ $5,000  (wallet holds at most $20,000)".into()),
        1 => ("Bank".into(), "+ $1,000".into()),
        2 => ("Bank".into(), "+ $10,000".into()),
        3 => ("Bank".into(), "+ $100,000".into()),
        4 => ("Bank, custom".into(), format!("+ {}", wallet::dollars(wallet::STEPS[step]))),
        _ => ("Read balances again".into(), String::new()),
    }
}

/// What a menu press queues; the game's tick runs it.
#[derive(Clone, Copy)]
enum Action {
    Refresh,
    Add(Bucket, i64),
}

static MAILBOX: Mutex<Option<Action>> = Mutex::new(None);
static QUEUED: AtomicBool = AtomicBool::new(false);
static APPLYING: AtomicBool = AtomicBool::new(false);

/// Single slot: a press while one is waiting or running is dropped.
fn queue(a: Action) {
    let mut m = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    if m.is_none() && !APPLYING.load(Relaxed) {
        *m = Some(a);
        QUEUED.store(true, Relaxed);
    }
}

/// On the game's script thread, once per frame (the tick): runs the queued action.
pub fn tick() {
    if !QUEUED.load(Relaxed) {
        return;
    }
    let action = {
        let mut m = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
        APPLYING.store(true, Relaxed);
        QUEUED.store(false, Relaxed);
        m.take()
    };
    if let Some(a) = action {
        let (result, bal) = match a {
            Action::Refresh => match wallet::balances() {
                Ok(b) => (None, Some(b)),
                Err(e) => (Some(e.text().to_string()), None),
            },
            Action::Add(bucket, amount) => {
                let label = if bucket == Bucket::Wallet { "wallet" } else { "bank" };
                let text = match wallet::add(bucket, amount) {
                    Ok((before, after)) => format!("ok: {label} {} -> {}", wallet::dollars(before), wallet::dollars(after)),
                    Err(e) => e.text().to_string(),
                };
                (Some(text), wallet::balances().ok())
            }
        };
        let mut s = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = result {
            s.result = r;
        } else {
            s.result.clear();
        }
        s.balances = bal;
    }
    APPLYING.store(false, Relaxed);
}

fn refresh(_s: &mut Shown) {
    queue(Action::Refresh);
}

fn apply(row: usize, dir: i32) {
    let mut s = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    if row == 4 && dir != 0 {
        s.step = wallet::step_index(s.step, dir);
        return;
    }
    if dir < 0 {
        return;
    }
    let (bucket, amount) = match row {
        0 => (Bucket::Wallet, 5_000),
        1 => (Bucket::Bank, 1_000),
        2 => (Bucket::Bank, 10_000),
        3 => (Bucket::Bank, 100_000),
        4 => (Bucket::Bank, wallet::STEPS[s.step]),
        _ => {
            s.result.clear();
            refresh(&mut s);
            return;
        }
    };
    s.result.clear();
    queue(Action::Add(bucket, amount));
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
    fill(RECT { left: 0, top: 0, right: WIDTH, bottom: 46 }, rgb(30, 120, 70));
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
    let s = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    text(16, 9, "MONEY", rgb(255, 255, 255), big);
    text(WIDTH - 150, 15, "F6 to close", rgb(210, 240, 220), small);
    let line = match s.balances {
        Some(b) => format!(
            "Wallet {}     Bank {}     Stash {}",
            wallet::dollars(b[0]),
            wallet::dollars(b[1]),
            wallet::dollars(b[2])
        ),
        None => "Wallet -     Bank -     Stash -".into(),
    };
    text(16, INFO_Y, &line, rgb(235, 235, 240), normal);
    text(16, INFO_Y + 30, if wallet::is_off() { "cash editing is OFF for this session" } else { "story mode, single player" }, rgb(150, 150, 160), small);
    let selected = ROW.load(Relaxed);
    for row in 0..ROWS {
        let y = TOP + row as i32 * ROW_H;
        if row == selected {
            fill(RECT { left: 8, top: y - 3, right: WIDTH - 8, bottom: y + ROW_H - 5 }, rgb(46, 66, 52));
        }
        let (name, value) = row_text(row, s.step);
        let c = if row == selected { rgb(255, 255, 255) } else { rgb(190, 190, 200) };
        text(20, y, &name, c, normal);
        if !value.is_empty() {
            let v = if row == 4 { format!("<  {value}  >") } else { value };
            text(220, y, &v, c, normal);
        }
    }
    let ry = TOP + ROWS as i32 * ROW_H + 2;
    if QUEUED.load(Relaxed) || APPLYING.load(Relaxed) {
        text(16, ry, "applying...", rgb(255, 230, 150), normal);
    } else if !s.result.is_empty() {
        text(16, ry, &s.result, rgb(255, 230, 150), normal);
    }
    text(16, HEIGHT - 52, "Up/Down: choose   Enter or Right: apply   Left/Right: custom amount", rgb(150, 150, 160), small);
    text(16, HEIGHT - 30, "Xbox pad: D-pad and A;  RB + D-pad Left opens/closes", rgb(150, 150, 160), small);
    drop(s);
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

// ---- hiding the menu's keys from the game while it is open -------------------------------------

static REAL_ASYNC: AtomicUsize = AtomicUsize::new(0);
static REAL_XINPUT: AtomicUsize = AtomicUsize::new(0);
static REAL_RAW: AtomicUsize = AtomicUsize::new(0);

fn menu_key(vk: i32) -> bool {
    matches!(vk, 0x25..=0x28 | 0x0D | 0x75) // arrows, Enter, F6
}

unsafe extern "system" fn async_key_state(vk: i32) -> i16 {
    if is_open() && menu_key(vk) {
        return 0;
    }
    let real: unsafe extern "system" fn(i32) -> i16 = unsafe { std::mem::transmute(REAL_ASYNC.load(Relaxed)) };
    unsafe { real(vk) }
}

unsafe extern "system" fn xinput_get_state(user: u32, state: *mut u8) -> u32 {
    let real: unsafe extern "system" fn(u32, *mut u8) -> u32 = unsafe { std::mem::transmute(REAL_XINPUT.load(Relaxed)) };
    let r = unsafe { real(user, state) };
    if r == 0 && !state.is_null() && is_open() {
        // XINPUT_STATE: dwPacketNumber (4), then XINPUT_GAMEPAD (12): all of it reads as idle.
        unsafe { std::ptr::write_bytes(state.add(4), 0, 12) };
    }
    r
}

unsafe extern "system" fn raw_input_data(input: *mut c_void, command: u32, data: *mut u8, size: *mut u32, header: u32) -> u32 {
    let real: unsafe extern "system" fn(*mut c_void, u32, *mut u8, *mut u32, u32) -> u32 =
        unsafe { std::mem::transmute(REAL_RAW.load(Relaxed)) };
    let r = unsafe { real(input, command, data, size, header) };
    const RID_INPUT: u32 = 0x1000_0003;
    if is_open() && command == RID_INPUT && !data.is_null() && r != u32::MAX && r >= 24 + 16 {
        let kind = unsafe { std::ptr::read_unaligned(data as *const u32) };
        if kind == 1 {
            let vkey = unsafe { data.add(24 + 6) } as *mut u16;
            if menu_key(i32::from(unsafe { std::ptr::read_unaligned(vkey) })) {
                unsafe { std::ptr::write_unaligned(vkey, 0xFF) };
                unsafe { std::ptr::write_unaligned(data.add(24) as *mut u16, 0) };
            }
        }
    }
    r
}

/// The menu's own reads of the keys, past its own hiding (and past the F5 menu's, which is
/// never the layer in front for these keys' purpose here: its entry is what ours calls on).
fn real_async(vk: i32) -> i16 {
    let real = REAL_ASYNC.load(Relaxed);
    if real == 0 {
        return unsafe { GetAsyncKeyState(vk) };
    }
    let real: unsafe extern "system" fn(i32) -> i16 = unsafe { std::mem::transmute(real) };
    unsafe { real(vk) }
}

fn real_pad(user: u32, state: *mut XINPUT_STATE) -> u32 {
    let real = REAL_XINPUT.load(Relaxed);
    if real == 0 {
        return unsafe { XInputGetState(user, state) };
    }
    let real: unsafe extern "system" fn(u32, *mut u8) -> u32 = unsafe { std::mem::transmute(real) };
    unsafe { real(user, state.cast()) }
}

fn install_hiding() -> String {
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let mut done = Vec::new();
    for (dll, name, ours, real) in [
        ("user32.dll", "GetAsyncKeyState", async_key_state as *const () as usize, &REAL_ASYNC),
        ("xinput1_4.dll", "XInputGetState", xinput_get_state as *const () as usize, &REAL_XINPUT),
        ("user32.dll", "GetRawInputData", raw_input_data as *const () as usize, &REAL_RAW),
    ] {
        if let Some(slot) = import_slot(base, dll, name) {
            let old = unsafe { std::ptr::read_volatile(slot as *const usize) };
            real.store(old, Relaxed);
            let mut prot = 0;
            unsafe {
                if VirtualProtect(slot as _, 8, PAGE_READWRITE, &mut prot) != 0 {
                    std::ptr::write_volatile(slot as *mut usize, ours);
                    VirtualProtect(slot as _, 8, prot, &mut prot);
                    done.push(name);
                } else {
                    real.store(0, Relaxed);
                }
            }
        }
    }
    format!("menu keys hidden from the game while open: {}", if done.is_empty() { "none".to_string() } else { done.join(", ") })
}

fn import_slot(base: usize, dll: &str, name: &str) -> Option<usize> {
    let rd32 = |a: usize| unsafe { std::ptr::read_unaligned(a as *const u32) } as usize;
    let rd64 = |a: usize| unsafe { std::ptr::read_unaligned(a as *const u64) };
    let cstr = |a: usize| unsafe { std::ffi::CStr::from_ptr(a as *const std::ffi::c_char) }.to_string_lossy().into_owned();
    let pe = base + rd32(base + 0x3c);
    let imports = rd32(pe + 24 + 112 + 8);
    if imports == 0 {
        return None;
    }
    let mut d = base + imports;
    loop {
        let (names, dll_name, iat) = (rd32(d), rd32(d + 12), rd32(d + 16));
        if dll_name == 0 {
            return None;
        }
        if cstr(base + dll_name).eq_ignore_ascii_case(dll) {
            let lookup = if names != 0 { names } else { iat };
            let mut i = 0;
            loop {
                let entry = rd64(base + lookup + i * 8);
                if entry == 0 {
                    break;
                }
                if entry >> 63 == 0 && cstr(base + entry as usize + 2) == name {
                    return Some(base + iat + i * 8);
                }
                i += 1;
            }
        }
        d += 20;
    }
}

pub fn start() -> Result<(), String> {
    tracing::info!("money: {}", install_hiding());
    std::thread::Builder::new().name("money menu".into()).spawn(run).map(|_| ()).map_err(|e| e.to_string())
}

fn run() {
    let class = wide("MangroveMoneyMenu\0");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
        lpszClassName: class.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    unsafe { RegisterClassW(&wc) };
    let title = wide("Money\0");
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
        tracing::warn!("money: the menu's window could not be made");
        return;
    }
    OVERLAY.store(hwnd as usize, Relaxed);
    STARTED.store(true, Relaxed);
    unsafe { SetLayeredWindowAttributes(hwnd, 0, 235, LWA_ALPHA) };
    tracing::info!("money: menu ready: F6 (or RB + D-pad Left on an Xbox pad) opens it");

    let mut keys_before = [false; 6];
    let mut pad_before: u16 = 0;
    let mut shown = false;
    let mut was_busy = false;
    let mut poll = larp_core::menupoll::MenuPoll::from_env();
    loop {
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let front = foreground_is_ours();
        let vks = [VK_F6, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN];
        let mut pressed = [false; 6];
        for (i, vk) in vks.iter().enumerate() {
            let down = real_async(i32::from(*vk)) as u16 & 0x8000 != 0;
            pressed[i] = front && down && !keys_before[i];
            keys_before[i] = down;
        }
        let pad = poll.buttons(std::time::Instant::now(), |user| {
            let mut st: XINPUT_STATE = unsafe { std::mem::zeroed() };
            (real_pad(user, &mut st) == 0).then_some(st.Gamepad.wButtons)
        });
        let pad_new = pad & !pad_before;
        pad_before = pad;
        let pad_on = |b: u16| front && pad_new & b != 0;
        let enabled = ENABLED.load(Relaxed);
        let toggle = enabled && (pressed[0] || (front && pad & XINPUT_GAMEPAD_RIGHT_SHOULDER != 0 && pad_new & XINPUT_GAMEPAD_DPAD_LEFT != 0));
        let mut dirty = false;
        if !enabled && OPEN.load(Relaxed) {
            // turned off while open: closed
            OPEN.store(false, Relaxed);
            dirty = true;
        }
        if toggle {
            let open = !OPEN.load(Relaxed);
            if open {
                // Opening is a press: read the balances now.
                let mut s = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
                s.result.clear();
                refresh(&mut s);
            }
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
                apply(row, -1);
                dirty = true;
            }
            if pressed[4] || pad_on(XINPUT_GAMEPAD_DPAD_RIGHT) {
                // Right on the custom row steps the amount; on the others it applies.
                apply(row, 1);
                dirty = true;
            }
            if pressed[5] || pad_on(XINPUT_GAMEPAD_A) {
                // Enter applies, also on the custom row (dir 0).
                apply_enter(row);
                dirty = true;
            }
        }
        let busy = QUEUED.load(Relaxed) || APPLYING.load(Relaxed);
        if busy != was_busy {
            dirty = true; // the tick has run the action: show its result
        }
        was_busy = busy;
        let want = OPEN.load(Relaxed) && front;
        if want {
            let game = game_window();
            let mut p = POINT { x: 40, y: 40 };
            if !game.is_null() {
                unsafe { ClientToScreen(game, &mut p) };
            }
            unsafe { SetWindowPos(hwnd, HWND_TOPMOST, p.x, p.y, WIDTH, HEIGHT, SWP_NOACTIVATE | SWP_SHOWWINDOW) };
            if dirty || !shown {
                unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            }
        } else if shown {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        shown = want;
        std::thread::sleep(std::time::Duration::from_millis(poll.wait_ms(OPEN.load(Relaxed)).into()));
    }
}

/// Enter / A: applies the row; the custom row applies its amount.
fn apply_enter(row: usize) {
    // `apply` treats dir 0 on the custom row as "apply".
    apply(row, 0);
}
