//! The Protagonist Swap mod, built into larp.
//!
//! From the Protagonist Swap Mod alpha 1.3 by Sweet-Victory (GPL-3.0-or-later,
//! <https://github.com/Sweet-Victory/protagonist-swap-mod>, commit 6856f8d "Alpha 1.3: Swap
//! places"). Its hooks follow Darner's callhook; its character keys are Menyoo DX12 3.1.0's
//! names.json (MIT). `hook`, `iat`, `mem`, `settings`, `ui` and `wears` are the mod's own files;
//! the only changes are the menu reading the real keys (`iat::real_*`, since the menu now shares
//! the exe's import table with the game's input) and this entry, which replaces the DLL's
//! (no winmm.dll proxy, no search of memory for the game: larp hands over the image's base before
//! any title code runs). The mod's outfit-data patch (`datapatch`, unused in alpha 1.3) is left out.
//!
//! The mod changes nothing until a character is chosen in its menu: F5 (or RB + D-pad Right).
//! Its settings are `protagonist-swap.ini` and its log `protagonist-swap.log`, in the folder
//! given to [`start`].

#![allow(non_snake_case, static_mut_refs, clippy::missing_safety_doc)]

mod hook;
mod iat;
mod mem;
mod settings;
mod ui;
mod wears;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

pub const VERSION: &str = "alpha 1.3";

/// Where the mod's files go: `<folder>\protagonist-swap` (its `.ini` and `.log` are named from it).
pub(crate) static SELF_PATH: OnceLock<PathBuf> = OnceLock::new();

/// One line at a time: the game's thread and the menu's both write.
static LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn log(line: &str) {
    let Some(path) = SELF_PATH.get() else { return };
    let file = path.with_file_name("protagonist-swap.log");
    let _held = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}  {line}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
        );
    }
}

/// Whether the title's code at every one of the mod's places is as game_scarlett_master.exe
/// 1.0.2.1 has it (and no other hook stands there).
pub fn fits(base: usize) -> bool {
    wears::code_ready(base)
}

/// Places the mod's hooks in the title mapped at `base`, before any title code runs, then starts
/// its menu (F5) and its settings thread (the `.ini` read again every second). `dir` holds the
/// mod's `.ini` and `.log`.
pub fn start(dir: &Path, base: usize) -> Result<(), String> {
    let _ = SELF_PATH.set(dir.join("protagonist-swap"));
    // The log starts anew once it has grown past 4 MB.
    let file = dir.join("protagonist-swap.log");
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > 4 * 1024 * 1024) {
        let _ = std::fs::remove_file(&file);
    }
    log(&format!("Protagonist Swap {VERSION}, built into larp; game at 0x{base:X}"));
    if !wears::code_ready(base) {
        let e = "the title's code at the mod's places is not 1.0.2.1's (another version, or another hook there): the mod stays off";
        log(e);
        return Err(e.into());
    }
    if let Some(line) = settings::reload() {
        log(&line);
    }
    if let Err(e) = wears::install(base) {
        log(&format!("the hooks were NOT placed, the mod stays off: {e}"));
        return Err(e);
    }
    log(&iat::install());
    let menu = std::thread::Builder::new().name("protagonist-swap menu".into()).spawn(ui::run);
    if menu.is_err() {
        log("menu: its thread could not be started");
    }
    let _ = std::thread::Builder::new().name("protagonist-swap settings".into()).spawn(|| loop {
        std::thread::sleep(Duration::from_secs(1));
        if let Some(line) = settings::reload() {
            log(&line);
        }
    });
    Ok(())
}
