//! The Protagonist Swap mod, built into larp.
//!
//! From the Protagonist Swap Mod alpha 2.2 by Sweet-Victory (GPL-3.0-or-later,
//! <https://github.com/Sweet-Victory/protagonist-swap-mod>, its source at commit 09abab7 "Alpha
//! 2.2: VODKA support, pick your own menu key"; earlier ports: 6856f8d alpha 1.3, da5ea4f alpha
//! 1.4). Its hooks follow Darner's callhook; its character keys and the story roster
//! (`roster`, made by the mod's tools/gen-roster.ps1) are Menyoo DX12 3.1.0's names.json (MIT).
//! `hook`, `iat`, `mem`, `roster`, `settings`, `ui`, `watch` and `wears` are the mod's own files;
//! the only changes are the menu reading the real keys (`iat::real_*`, since the menu now shares
//! the exe's import table with the game's input) and this entry, which replaces the DLL's
//! (no winmm.dll proxy, no search of memory for the game: larp hands over the image's base before
//! any title code runs). The mod's outfit-data patch (`datapatch`, unused since alpha 1.3) and
//! its winmm exports are left out. `watch` (research of the game's outfit records) is compiled
//! as the mod has it; as in the mod, nothing places its hooks.
//!
//! The mod changes nothing until a character is chosen: in its own menu (F5 by default; the "Menu
//! key" row or `menu_key` in the `.ini` picks another; or RB + D-pad Right), or in Menyoo DX12's
//! "Story characters" submenu (`crates/mangrove-menyoo-plugin`, through [`api`]). Its settings are
//! `protagonist-swap.ini` and its log `protagonist-swap.log`, in the folder given to [`start`].

// `dead_code`: the mod's research code (`watch`, its remote control in `iat`, the tests in
// `wears` it left unplaced) is kept as the mod has it; nothing calls it, as in the mod's DLL.
#![allow(non_snake_case, static_mut_refs, clippy::missing_safety_doc, dead_code)]

pub mod api;
mod hook;
mod iat;
mod mem;
mod roster;
mod settings;
mod ui;
mod watch;
mod wears;

#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

pub const VERSION: &str = "alpha 2.2";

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

/// The key that opens the mod's menu, by name ("F5" unless `menu_key` in its `.ini` says otherwise).
pub fn menu_key_name() -> String {
    settings::menu_key_name()
}

/// The 312 story characters of the roster (id, name, model key, kind), in roster.rs's order:
/// the one list both the engine and the Menyoo plugin's tests read.
pub fn story_characters() -> &'static [(&'static str, &'static str, u64, u8)] {
    roster::ALL
}

/// The ids of a lead's list (0 Lucia, 1 Jason) in the F5 menu's order: the lead, the main cast,
/// the other lead, then the rest of the roster by group.
pub fn lead_ids(lead: usize) -> Vec<&'static str> {
    settings::roster(lead.min(settings::LEADS - 1)).iter().map(|c| c.id).collect()
}

/// Whether the title's code at every one of the mod's places is as game_scarlett_master.exe
/// 1.0.2.1 has it (and no other hook stands there).
pub fn fits(base: usize) -> bool {
    wears::code_ready(base)
}

/// Places the mod's hooks in the title mapped at `base`, before any title code runs, then starts
/// its menu (F5) and its settings thread (the `.ini` read again every second). From here on
/// [`api`]'s `choose` works too (the Menyoo plugin's rows). `dir` holds the mod's `.ini` and `.log`.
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
    api::set_running();
    let _ = std::thread::Builder::new().name("protagonist-swap settings".into()).spawn(|| loop {
        std::thread::sleep(Duration::from_secs(1));
        if let Some(line) = settings::reload() {
            log(&line);
        }
        // As the mod's own loop (its test 22): what "body: theirs" lent to a character's record
        // goes back after a few seconds.
        wears::body_give_back(None, true);
    });
    Ok(())
}
