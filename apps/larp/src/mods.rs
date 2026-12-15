//! The Mangrove folder's mods in the game's process (`ui_logic::mods` is the store and the scan):
//!
//! - [`load_folder_mods`]: once the title is mapped and Mangrove's own hooks are placed, before
//!   title code runs (`run.rs`, after `hooks::protagonist_swap` and `hooks::money_menu`), every
//!   mod of `mods\` that is on is loaded with `LoadLibraryExW` and `LOAD_WITH_ALTERED_SEARCH_PATH`
//!   (so a plugin finds the libraries it brings in its own folder): a loose `.dll`/`.asi`, or the
//!   plugins of a subfolder (`mods::plugins_in`). One log line per plugin: loaded and its module's
//!   address, or the Windows error; a plugin that does not load never stops the game.
//!   `MenyooDX12.dll` is never one of them (`menyoo.rs` loads it from the run folder). The folder
//!   is the package root's (`LARP_MANGROVE_DIR`, which the launcher passes), or the one beside this
//!   program when it is run directly; the game never makes it.
//! - The trainer's table ([`TABLE`], `mangrove_mods_api::ModsTable`, its address in
//!   `MANGROVE_MODS_TABLE`, set by `menyoo.rs` before Menyoo loads): the Mods submenu of
//!   Mangrove's Menyoo plugin lists `mods::list` (the built-in mods, the Protagonist Swap engine,
//!   Menyoo, the mods folder's) and switches them in the same store the launcher's Mods page uses.
//!   Live where the game can take it: the Protagonist Swap engine (its `mod = on/off`), the money
//!   menu's F6 and the first-person key, when they were on at this start. Everything else counts
//!   at the next start; nothing is unloaded.

use std::ffi::{CString, c_char};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use mangrove_mods_api::{self as api, ModsTable};

use crate::ui_logic::{Package, mods as store};

/// The Mangrove folder: `LARP_MANGROVE_DIR`, else the folder of this program.
pub fn root() -> Option<PathBuf> {
    root_from(std::env::var_os("LARP_MANGROVE_DIR").map(PathBuf::from), std::env::current_exe().ok())
}

fn root_from(env: Option<PathBuf>, exe: Option<PathBuf>) -> Option<PathBuf> {
    env.filter(|d| !d.as_os_str().is_empty()).or_else(|| exe.and_then(|e| e.parent().map(Path::to_path_buf)))
}

/// The package of the Mangrove folder `root`, with the game's folder from its options.ini (for
/// whether Menyoo is installed).
fn package(root: &Path) -> Package {
    let mut p = Package::with(root, None, &root.join("data"));
    p.game_dir = p.read_game_dir();
    p
}

/// Before the title is mapped (`main.rs`): `LARP_MODS_DIR` (the upstream layer's folder of native
/// mods) is not read; one line says where Mangrove's mods folder is instead.
pub fn load_mods() {
    if let Ok(v) = std::env::var("LARP_MODS_DIR")
        && !v.trim().is_empty()
    {
        let line = format!("mods: LARP_MODS_DIR ({v}) is not used; Mangrove loads the mods of {}", root().map_or_else(|| "the Mangrove folder's mods\\".to_owned(), |r| store::folder(&r).display().to_string()));
        tracing::warn!("{line}");
        println!("{line}");
    }
}

/// What to load: (the mod's name, its plugins) of each mod that is on, and a line for each that is
/// not loaded.
fn plan(mods: &[store::FolderMod]) -> (Vec<(String, Vec<PathBuf>)>, Vec<String>) {
    let mut load = Vec::new();
    let mut said = Vec::new();
    for m in mods {
        if !m.on {
            said.push(format!("mods: {} is off (the Mods page or Menyoo's Mods), not loaded", m.name));
        } else if m.plugins.is_empty() {
            said.push(format!("mods: {}\\ has no plugin to load (no .asi, and no .dll of its own)", m.name));
        } else {
            load.push((m.name.clone(), m.plugins.clone()));
        }
    }
    (load, said)
}

fn load_library(path: &Path) -> Result<usize, u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-ended full path; the library runs its own start as any loaded DLL.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        // SAFETY: right after the failed call, on this thread.
        Err(unsafe { GetLastError() })
    } else {
        Ok(module as usize)
    }
}

/// Loads the mods folder's mods that are on (`run.rs`, after Mangrove's hooks, before title code).
pub fn load_folder_mods() {
    let Some(root) = root() else {
        tracing::info!("mods: the Mangrove folder is not known, no mods loaded");
        return;
    };
    let dir = store::folder(&root);
    if !dir.is_dir() {
        tracing::info!("mods: no mods folder ({} is not there), none loaded", dir.display());
        return;
    }
    let (load, said) = plan(&store::folder_mods(&package(&root)));
    for line in said {
        tracing::info!("{line}");
    }
    let mut loaded = 0;
    for (name, plugins) in &load {
        for p in plugins {
            match load_library(p) {
                Ok(module) => {
                    loaded += 1;
                    tracing::info!("mods: {name}: loaded {} (module {module:#x})", p.display());
                }
                Err(err) => tracing::warn!("mods: {name}: {} did not load (Windows error {err}); the game starts without it", p.display()),
            }
        }
    }
    tracing::info!("mods: {loaded} plugin{} loaded from {}", if loaded == 1 { "" } else { "s" }, dir.display());
}

// ------------------------------------------------------------------ the trainer's table

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Live {
    Swap,
    Money,
    FirstPerson,
    No,
}

struct Row {
    id: String,
    id_c: CString,
    name: CString,
    description: CString,
    live: Live,
    on: AtomicBool,
}

fn off(var: &str) -> bool {
    std::env::var(var).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off"))
}

fn live_of(id: &str) -> Live {
    match id {
        store::SWAP_ENGINE => Live::Swap,
        "money-menu" => Live::Money,
        "first-person" => Live::FirstPerson,
        _ => Live::No,
    }
}

/// Whether a switch of this kind takes effect in this run: it was on at the start (its hooks or
/// thread are there to gate).
fn can_be_live(l: Live) -> bool {
    match l {
        Live::Swap => !off("LARP_PROTAGONIST_SWAP"),
        Live::Money => !off("LARP_MONEY_MENU"),
        Live::FirstPerson => std::env::var("LARP_FIRST_PERSON").map_or(true, |v| v.trim() != "0"),
        Live::No => false,
    }
}

fn row_of(e: store::Entry) -> Row {
    let live = live_of(&e.id);
    let when = if can_be_live(live) { "Live: a change takes effect now." } else { "A change counts at the next start of the game." };
    let text = |s: &str| CString::new(s.replace('\0', " ")).unwrap_or_default();
    Row {
        id_c: text(&e.id),
        name: text(&e.name),
        description: text(&format!("{} {when}", e.summary.trim_end_matches('.'))),
        on: AtomicBool::new(e.on),
        live,
        id: e.id,
    }
}

/// The list, made the first time it is asked for.
fn rows() -> &'static [Row] {
    static ROWS: OnceLock<Vec<Row>> = OnceLock::new();
    ROWS.get_or_init(|| root().map(|r| store::list(&package(&r)).into_iter().map(row_of).collect()).unwrap_or_default())
}

fn row(i: u32) -> Option<&'static Row> {
    rows().get(i as usize)
}

extern "C" fn count() -> u32 {
    rows().len() as u32
}

extern "C" fn id(i: u32) -> *const c_char {
    row(i).map_or(std::ptr::null(), |r| r.id_c.as_ptr())
}

extern "C" fn name(i: u32) -> *const c_char {
    row(i).map_or(std::ptr::null(), |r| r.name.as_ptr())
}

extern "C" fn description(i: u32) -> *const c_char {
    row(i).map_or(std::ptr::null(), |r| r.description.as_ptr())
}

extern "C" fn is_on(i: u32) -> i32 {
    row(i).map_or(-1, |r| i32::from(r.on.load(Relaxed)))
}

extern "C" fn live(i: u32) -> i32 {
    row(i).map_or(0, |r| i32::from(can_be_live(r.live)))
}

/// Applies a live switch in the running game; whether it did.
fn apply_live(l: Live, on: bool) -> bool {
    match l {
        Live::Swap => larp_protagonist_swap::api::set_mod_on(on),
        Live::Money if larp_money::started() => {
            larp_money::set_enabled(on);
            true
        }
        Live::FirstPerson if larp_hle::settings::firstperson::key_ready() => {
            larp_hle::settings::firstperson::set_key_enabled(on);
            true
        }
        _ => false,
    }
}

extern "C" fn set_on(i: u32, on: i32) -> i32 {
    let Some(r) = row(i) else { return api::BAD_ARG };
    let on = on != 0;
    let Some(root) = root() else { return api::NOT_SAVED };
    if let Err(e) = store::set_enabled(&package(&root), &r.id, on) {
        tracing::warn!("mods: {} not turned {} from Menyoo: {e}", r.id, if on { "on" } else { "off" });
        return api::NOT_SAVED;
    }
    r.on.store(on, Relaxed);
    let now = apply_live(r.live, on);
    tracing::info!("mods: {} turned {} in Menyoo's Mods ({})", r.id, if on { "on" } else { "off" }, if now { "now" } else { "at the next start" });
    if now { api::NOW } else { api::NEXT_START }
}

/// The table (one for the process).
pub static TABLE: ModsTable = ModsTable {
    magic: api::MAGIC,
    version: api::VERSION,
    size: std::mem::size_of::<ModsTable>() as u32,
    count,
    id,
    name,
    description,
    is_on,
    set_on,
    live,
};

/// [`api::ENV`]'s value for this process: `0x` and the table's address in hex.
pub fn env_value() -> String {
    format!("{:#x}", &TABLE as *const ModsTable as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_the_packages_or_the_programs() {
        assert_eq!(root_from(Some(PathBuf::from("D:\\Mangrove")), Some(PathBuf::from("C:\\g\\mangrove-run\\larp.exe"))), Some(PathBuf::from("D:\\Mangrove")));
        assert_eq!(root_from(None, Some(PathBuf::from("C:\\m\\larp.exe"))), Some(PathBuf::from("C:\\m")));
        assert_eq!(root_from(Some(PathBuf::new()), Some(PathBuf::from("C:\\m\\larp.exe"))), Some(PathBuf::from("C:\\m")));
    }

    #[test]
    fn mods_that_are_off_or_empty_are_said_not_loaded() {
        let d = crate::ui_logic::temp("game-mods-plan");
        let m = store::ensure_folder(&d).unwrap();
        for f in ["a.asi", "b.dll", "MenyooDX12.dll", "x.txt"] {
            std::fs::write(m.join(f), b"not a library").unwrap();
        }
        std::fs::create_dir_all(m.join("empty")).unwrap();
        let (load, said) = plan(&store::scan(&m, &store::off_names("b.dll")));
        assert_eq!(load.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["a.asi"]);
        assert!(said.iter().any(|l| l.contains("b.dll is off")) && said.iter().any(|l| l.contains("empty\\ has no plugin")));
        // a file that is not a library: the Windows error, never a stop
        assert!(load_library(&m.join("a.asi")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_table_is_whole_and_answers_bad_places() {
        assert_eq!(TABLE.magic, api::MAGIC);
        assert_eq!(TABLE.size as usize, std::mem::size_of::<ModsTable>());
        assert!(env_value().starts_with("0x"));
        assert_eq!((TABLE.is_on)(u32::MAX), -1);
        assert!((TABLE.name)(u32::MAX).is_null());
        assert_eq!((TABLE.set_on)(u32::MAX, 1), api::BAD_ARG);
        assert_eq!(live_of(store::SWAP_ENGINE), Live::Swap);
        assert_eq!(live_of("pc-icons"), Live::No);
        assert!(!can_be_live(Live::No));
    }
}
