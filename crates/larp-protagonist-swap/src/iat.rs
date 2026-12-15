//! While the menu is open, the game must not see the keys and buttons that drive it. Both
//! runtimes read the keyboard with `GetAsyncKeyState` (Darner also with raw input) and Xbox pads
//! with `XInputGetState`, through their exe's import table; those entries are pointed at ours,
//! which ask the real functions and hide the menu's keys while it is open. (A pad read another
//! way, such as larp's SDL for PlayStation pads, is not hidden.)

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

static REAL_ASYNC: AtomicUsize = AtomicUsize::new(0);
static REAL_XINPUT: AtomicUsize = AtomicUsize::new(0);
static REAL_RAW: AtomicUsize = AtomicUsize::new(0);

/// The keys the menu uses; hidden from the game while it is open. While its picker is open a
/// name is typed into its search, so every key is the menu's then (or typing "w" would walk).
fn menu_key(vk: i32) -> bool {
    // Arrows, Enter, and the menu key (F5 unless the settings say otherwise).
    crate::ui::picking() || crate::ui::capturing() || matches!(vk, 0x25..=0x28 | 0x0D) || vk == i32::from(crate::settings::menu_key())
}

unsafe extern "system" fn async_key_state(vk: i32) -> i16 {
    if crate::ui::is_open() && menu_key(vk) {
        return 0;
    }
    if REMOTE_ON.load(Relaxed) && REMOTE_KEYS.lock().is_ok_and(|k| k.contains(&vk)) {
        return i16::MIN; // held down
    }
    let real: unsafe extern "system" fn(i32) -> i16 = unsafe { std::mem::transmute(REAL_ASYNC.load(Relaxed)) };
    unsafe { real(vk) }
}

unsafe extern "system" fn xinput_get_state(user: u32, state: *mut u8) -> u32 {
    let real: unsafe extern "system" fn(u32, *mut u8) -> u32 = unsafe { std::mem::transmute(REAL_XINPUT.load(Relaxed)) };
    let mut r = unsafe { real(user, state) };
    if r == 0 && !state.is_null() && crate::ui::is_open() {
        // XINPUT_STATE: dwPacketNumber (4), then XINPUT_GAMEPAD (12): all of it reads as idle.
        unsafe { std::ptr::write_bytes(state.add(4), 0, 12) };
    }
    if REMOTE_ON.load(Relaxed) && user == 0 && !state.is_null() {
        REMOTE_POLLS.fetch_add(1, Relaxed);
        if r != 0 {
            // No pad there: the remote control is one.
            unsafe { std::ptr::write_bytes(state, 0, 16) };
            r = 0;
        }
        let pad = REMOTE_PAD.load(Relaxed);
        // SAFETY: the caller's XINPUT_STATE: the packet number, then the pad (buttons u16,
        // triggers u8 x2, sticks i16 x4).
        unsafe {
            let packet = state as *mut u32;
            std::ptr::write_unaligned(packet, std::ptr::read_unaligned(packet).wrapping_add(REMOTE_CHANGES.load(Relaxed)));
            let buttons = state.add(4) as *mut u16;
            std::ptr::write_unaligned(buttons, std::ptr::read_unaligned(buttons) | pad as u16);
            if pad & 0x1_0000 != 0 {
                *state.add(6) = 255;
            }
            if pad & 0x2_0000 != 0 {
                *state.add(7) = 255;
            }
            for (bit, at, value) in [(18, 10, i16::MAX), (19, 10, i16::MIN), (20, 8, i16::MIN), (21, 8, i16::MAX), (22, 14, i16::MAX), (23, 14, i16::MIN), (24, 12, i16::MIN), (25, 12, i16::MAX)] {
                if pad & (1 << bit) != 0 {
                    std::ptr::write_unaligned(state.add(at) as *mut i16, value);
                }
            }
        }
    }
    r
}

// RESEARCH (test 19): a remote control for test runs nobody sits at. Only where the file
// `autotest.on` stands beside the DLL (the test copy): the file `protagonist-swap.keys` beside it
// is read ten times a second, taken away, and its lines are carried out one after another:
//   `<buttons> [ms]`   the pad buttons, joined with `+`, held for that long (300 ms if not said):
//                      a b x y up down left right start back lb rb ls rs lt rt, the sticks
//                      lsup lsdown lsleft lsright rsup rsdown rsleft rsright; a name starting
//                      with `k` is a keyboard key instead: kenter kback kesc ktab kup kdown kleft
//                      kright kq ke kspace
//   `wait <ms>`        nothing for that long
//   `dump`             what F6 writes (the game's outfit record and the watch's counts)
// The pad is the one the runtime reads with XInputGetState (user 0): where none is plugged in,
// the remote control is the pad.
static REMOTE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static REMOTE_PAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static REMOTE_CHANGES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static REMOTE_POLLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static REMOTE_KEYS: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

fn remote_button(name: &str) -> Option<(u32, i32)> {
    Some(match name {
        "up" => (0x0001, 0),
        "down" => (0x0002, 0),
        "left" => (0x0004, 0),
        "right" => (0x0008, 0),
        "start" => (0x0010, 0),
        "back" => (0x0020, 0),
        "ls" => (0x0040, 0),
        "rs" => (0x0080, 0),
        "lb" => (0x0100, 0),
        "rb" => (0x0200, 0),
        "a" => (0x1000, 0),
        "b" => (0x2000, 0),
        "x" => (0x4000, 0),
        "y" => (0x8000, 0),
        "lt" => (1 << 16, 0),
        "rt" => (1 << 17, 0),
        "lsup" => (1 << 18, 0),
        "lsdown" => (1 << 19, 0),
        "lsleft" => (1 << 20, 0),
        "lsright" => (1 << 21, 0),
        "rsup" => (1 << 22, 0),
        "rsdown" => (1 << 23, 0),
        "rsleft" => (1 << 24, 0),
        "rsright" => (1 << 25, 0),
        "kenter" => (0, 0x0D),
        "kback" => (0, 0x08),
        "kesc" => (0, 0x1B),
        "ktab" => (0, 0x09),
        "kup" => (0, 0x26),
        "kdown" => (0, 0x28),
        "kleft" => (0, 0x25),
        "kright" => (0, 0x27),
        "kq" => (0, 0x51),
        "ke" => (0, 0x45),
        "kspace" => (0, 0x20),
        _ => return None,
    })
}

/// The remote control's own thread (see above). Returns at once where `autotest.on` is not there.
pub fn remote_run() {
    let Some(path) = crate::SELF_PATH.get() else { return };
    if !path.with_file_name("autotest.on").exists() {
        return;
    }
    REMOTE_ON.store(true, Relaxed);
    crate::log("remote control: ON (autotest.on stands beside the DLL); the file protagonist-swap.keys is carried out");
    let file = path.with_file_name("protagonist-swap.keys");
    let sleep = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
    loop {
        sleep(100);
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let _ = std::fs::remove_file(&file);
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let mut words = line.split_whitespace();
            let what = words.next().unwrap_or("").to_ascii_lowercase();
            let ms = words.next().and_then(|w| w.parse::<u64>().ok());
            if what == "wait" {
                sleep(ms.unwrap_or(1000).min(600_000));
                continue;
            }
            if what == "dump" {
                crate::watch::dump();
                crate::log("remote control: dump");
                continue;
            }
            let (mut pad, mut keys) = (0u32, Vec::new());
            let mut unknown = false;
            for name in what.split('+') {
                match remote_button(name) {
                    Some((mask, 0)) => pad |= mask,
                    Some((_, vk)) => keys.push(vk),
                    None => unknown = true,
                }
            }
            if unknown {
                crate::log(&format!("remote control: not understood: {line}"));
                continue;
            }
            let ms = ms.unwrap_or(300).min(60_000);
            let polls = REMOTE_POLLS.load(Relaxed);
            if let Ok(mut k) = REMOTE_KEYS.lock() {
                *k = keys;
            }
            REMOTE_PAD.store(pad, Relaxed);
            REMOTE_CHANGES.fetch_add(1, Relaxed);
            sleep(ms);
            REMOTE_PAD.store(0, Relaxed);
            if let Ok(mut k) = REMOTE_KEYS.lock() {
                k.clear();
            }
            REMOTE_CHANGES.fetch_add(1, Relaxed);
            crate::log(&format!("remote control: {what} held {ms} ms (the pad was read {} times meanwhile)", REMOTE_POLLS.load(Relaxed).wrapping_sub(polls)));
            sleep(150);
        }
    }
}

unsafe extern "system" fn raw_input_data(input: *mut c_void, command: u32, data: *mut u8, size: *mut u32, header: u32) -> u32 {
    let real: unsafe extern "system" fn(*mut c_void, u32, *mut u8, *mut u32, u32) -> u32 = unsafe { std::mem::transmute(REAL_RAW.load(Relaxed)) };
    let r = unsafe { real(input, command, data, size, header) };
    const RID_INPUT: u32 = 0x1000_0003;
    if crate::ui::is_open() && command == RID_INPUT && !data.is_null() && r != u32::MAX && r >= 24 + 16 {
        // RAWINPUTHEADER (24 bytes on x64): dwType first; 1 is a keyboard. RAWKEYBOARD: MakeCode,
        // Flags, Reserved, VKey (u16 each), ...
        let kind = unsafe { std::ptr::read_unaligned(data as *const u32) };
        // A release (RI_KEY_BREAK, bit 0 of Flags) always reaches the game: a key it saw go down
        // before the menu opened (the menu key itself, if the game uses it too) must not stay held.
        let release = unsafe { std::ptr::read_unaligned(data.add(24 + 2) as *const u16) } & 1 != 0;
        if kind == 1 && !release {
            let vkey = unsafe { data.add(24 + 6) } as *mut u16;
            if menu_key(i32::from(unsafe { std::ptr::read_unaligned(vkey) })) {
                unsafe { std::ptr::write_unaligned(vkey, 0xFF) };
                unsafe { std::ptr::write_unaligned(data.add(24) as *mut u16, 0) };
            }
        }
    }
    r
}

/// The real `GetAsyncKeyState` (the menu's own reads; the import-table entry is ours once
/// [`install`] has run, and this exe's menu goes through the same table as the game's input).
pub fn real_async(vk: i32) -> i16 {
    let real = REAL_ASYNC.load(Relaxed);
    if real == 0 {
        return unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) };
    }
    let real: unsafe extern "system" fn(i32) -> i16 = unsafe { std::mem::transmute(real) };
    unsafe { real(vk) }
}

/// The real `XInputGetState`, as [`real_async`].
pub fn real_pad(user: u32, state: *mut windows_sys::Win32::UI::Input::XboxController::XINPUT_STATE) -> u32 {
    let real = REAL_XINPUT.load(Relaxed);
    if real == 0 {
        return unsafe { windows_sys::Win32::UI::Input::XboxController::XInputGetState(user, state) };
    }
    let real: unsafe extern "system" fn(u32, *mut u8) -> u32 = unsafe { std::mem::transmute(real) };
    unsafe { real(user, state.cast()) }
}

/// Points the host exe's imports at ours. Returns how many were changed, for the log.
pub fn install() -> String {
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
                }
            }
        }
    }
    format!("menu keys hidden from the game while the menu is open: {}", if done.is_empty() { "none (no imports found)".to_string() } else { done.join(", ") })
}

/// The address of the import-table entry of `dll!name` in the module at `base`.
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
