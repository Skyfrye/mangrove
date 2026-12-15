// Ported from Ignition's Mods.cs, (c) 2026 zro, MIT License
//! Mods.cs and mods.json: the catalog of mods and their on and off switches. The catalog model is
//! Ignition's (id, name, author, category, summary, page, repository) in `mods.json`, embedded in
//! the program; what differs is what a mod is. Mangrove has three mods built into its one program,
//! each a switch the game reads at its start:
//!
//! - Money menu (F6, `LARP_MONEY_MENU`),
//! - First person (V, `LARP_FIRST_PERSON`),
//! - PC key icons (options.ini's `pc_icons`),
//!
//! and one it downloads on the player's click (`download: true`): Menyoo DX12 (F7, `LARP_MENYOO`,
//! `menyoo.rs`), which carries Mangrove's Story characters plugin over the Protagonist Swap engine
//! (whose F5 menu is retired; `LARP_PROTAGONIST_SWAP=0` still turns the engine off). It is listed
//! with the built-in ones once it is installed.
//!
//! The Protagonist Swap engine (`LARP_PROTAGONIST_SWAP`, whose characters are chosen in Menyoo's
//! Story characters) has a switch like them.
//!
//! The switches are kept in options.ini's `switches` (through `launcher::items`, comments and
//! unknown keys stay). The other mods of Ignition's catalog are listed with `in_mangrove: false`
//! and the reason.
//!
//! The mods folder: `mods\` in the Mangrove folder (the package root, [`folder`]). Every `.dll` and
//! `.asi` in it ("loose" mods) and every subfolder `mods\<name>\` (a mod installed from the
//! catalogue goes to `mods\<id>\`, [`super::mod_install`]) is a mod the game loads at its start
//! while it is on (`crate::mods`): in a subfolder all its `.asi`, or, when it has none, its `.dll`
//! but the runtime and proxy libraries ([`is_runtime_dll`]). Which are off is options.ini's
//! `mods_off`: the names in the mods folder, separated by `|` (a character no file name has).
//! `MenyooDX12.dll` is never one of them (Menyoo is loaded from the run folder, `crate::menyoo`).
//!
//! The catalogue of portwatch-vi.xyz's mods (`portwatch.json`, merged into mods.json's catalog
//! without doubles): a mod with an `install` block is installed on the player's click, its files
//! pinned by size and SHA-256; the others say why not.

use std::path::{Path, PathBuf};

use crate::builds::json::{self, Value};
use crate::play::launcher::items::{self, Files, Store};

use super::Package;

const CATALOG: &str = include_str!("mods.json");
/// portwatch-vi.xyz's mod list, taken 2026-12-13: id, name, author, category, summary, licence,
/// page, and an `install` block (pinned files) or `why_not`.
const PORTWATCH: &str = include_str!("portwatch.json");

/// The mods folder's name in the Mangrove folder.
pub const FOLDER: &str = "mods";
/// options.ini's key of the mods folder's names that are off.
pub const OFF_KEY: &str = "mods_off";
/// The id of a loose mod: `file:` and its file name; of a subfolder that is not a catalogue mod's:
/// `dir:` and its name.
pub const FILE_ID: &str = "file:";
pub const DIR_ID: &str = "dir:";
/// Loaded by `crate::menyoo` from the run folder, never as a mods-folder mod.
pub const MENYOO_DLL: &str = "MenyooDX12.dll";
/// How deep a subfolder mod's plugins are looked for (a zip may nest its files in a folder or two).
const DEPTH: usize = 4;

/// How a catalogue mod is installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// The files go to `mods\<id>\` as they are.
    Files,
    /// The one zip is unpacked into `mods\<id>\`.
    Zip,
}

/// A file a catalogue mod is installed from, pinned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallFile {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub kind: InstallKind,
    pub version: String,
    pub files: Vec<InstallFile>,
}

/// One catalog entry (Ignition's `ModInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModInfo {
    pub id: String,
    pub name: String,
    pub author: String,
    pub category: String,
    pub summary: String,
    pub page: String,
    pub github: String,
    /// Built into the program, with an on and off switch.
    pub builtin: bool,
    /// Downloaded on the player's click from the Mods page (Menyoo DX12), with an on and off
    /// switch once installed.
    pub download: bool,
    /// False for a mod of Ignition's catalog that Mangrove does not offer.
    pub in_mangrove: bool,
    /// Why it is not in Mangrove.
    pub reason: String,
    /// The key that opens it in the game.
    pub key: String,
    /// The `LARP_` switch of a built-in mod, or the empty text.
    pub switch: String,
    /// The options.ini key of a built-in mod kept there (PC key icons).
    pub option: String,
    /// The picture of its card: a file of `art/thumbs` (fetched at run time like the other art, never
    /// part of the program), or the empty text.
    pub thumb: String,
    /// Its licence as the catalogue says (the empty text when it says none).
    pub licence: String,
    /// How it is installed into the mods folder (portwatch's catalogue), when it can be.
    pub install: Option<Install>,
    /// From portwatch's catalogue (third-party code, installed on the player's click).
    pub catalogue: bool,
}

/// A name that can be a file or folder name as it is: no separators, no `..`, no drive, nothing
/// Windows changes or treats as a device.
pub fn plain_name(n: &str) -> bool {
    let devices = ["con", "prn", "aux", "nul", "conin$", "conout$"];
    let stem = n.split('.').next().unwrap_or("").to_ascii_lowercase();
    !n.is_empty()
        && n.len() <= 120
        && n != "."
        && n != ".."
        && !n.ends_with('.')
        && !n.ends_with(' ')
        && !n.starts_with(' ')
        && !n.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        && !devices.contains(&stem.as_str())
        && !((stem.starts_with("com") || stem.starts_with("lpt")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit())
}

/// A catalogue id that names its folder: letters, digits, `-`, `_`, `.`, not starting with `.`.
fn plain_id(id: &str) -> bool {
    plain_name(id) && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The catalog: mods.json and portwatch's catalogue.
pub fn catalog() -> Vec<ModInfo> {
    // parsed once: the launcher asks for it at every paint of the mod menu's switch
    static CAT: std::sync::OnceLock<Vec<ModInfo>> = std::sync::OnceLock::new();
    CAT.get_or_init(|| merge(parse_catalog(CATALOG).unwrap_or_default(), parse_portwatch(PORTWATCH).unwrap_or_default())).clone()
}

pub fn parse_catalog(text: &str) -> Result<Vec<ModInfo>, String> {
    let v = json::parse(text)?;
    let list = v.get("mods").and_then(Value::as_array).ok_or("no mods list")?;
    Ok(list
        .iter()
        .map(|m| {
            let s = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
            ModInfo {
                id: s("id"),
                name: s("name"),
                author: s("author"),
                category: s("category"),
                summary: s("summary"),
                page: s("page"),
                github: s("github"),
                builtin: m.get("builtin").and_then(Value::as_bool).unwrap_or(false),
                download: m.get("download").and_then(Value::as_bool).unwrap_or(false),
                in_mangrove: m.get("in_mangrove").and_then(Value::as_bool).unwrap_or(true),
                reason: s("reason"),
                key: s("key"),
                switch: s("switch"),
                option: s("option"),
                thumb: s("thumb"),
                licence: s("licence"),
                install: None,
                catalogue: false,
            }
        })
        .collect())
}

/// An install block that is whole: a known kind, files with plain names, https addresses, a size
/// and a SHA-256 each (one file for a zip).
fn parse_install(v: &Value) -> Option<Install> {
    let kind = match v.get("kind").and_then(Value::as_str)? {
        "files" => InstallKind::Files,
        "zip" => InstallKind::Zip,
        _ => return None,
    };
    let files: Vec<InstallFile> = v
        .get("files")
        .and_then(Value::as_array)?
        .iter()
        .map(|f| {
            let s = |k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
            InstallFile { name: s("name"), url: s("url"), size: f.get("size").and_then(Value::as_f64).unwrap_or(0.0) as u64, sha256: s("sha256").to_ascii_lowercase() }
        })
        .collect();
    let whole = |f: &InstallFile| {
        plain_name(&f.name) && f.url.starts_with("https://") && f.size > 0 && f.sha256.len() == 64 && f.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    };
    if files.is_empty() || !files.iter().all(whole) || (kind == InstallKind::Zip && files.len() != 1) {
        return None;
    }
    Some(Install { kind, version: v.get("version").and_then(Value::as_str).unwrap_or("").to_owned(), files })
}

/// portwatch's catalogue: each mod installable when its install block is whole, else with the
/// reason it is not.
pub fn parse_portwatch(text: &str) -> Result<Vec<ModInfo>, String> {
    let v = json::parse(text)?;
    let list = v.get("mods").and_then(Value::as_array).ok_or("no mods list")?;
    Ok(list
        .iter()
        .filter_map(|m| {
            let s = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
            let id = s("id");
            if !plain_id(&id) {
                return None;
            }
            let install = m.get("install").and_then(parse_install);
            let reason = match (&install, s("why_not")) {
                (Some(_), _) => String::new(),
                (None, w) if !w.is_empty() => w,
                (None, _) => "its catalogue entry has no download Mangrove can check".to_owned(),
            };
            Some(ModInfo {
                id,
                name: s("name"),
                author: s("author"),
                category: s("category"),
                summary: s("summary"),
                page: s("page"),
                github: String::new(),
                builtin: false,
                download: false,
                in_mangrove: install.is_some(),
                reason,
                key: String::new(),
                switch: String::new(),
                option: String::new(),
                thumb: String::new(),
                licence: s("licence"),
                install,
                catalogue: true,
            })
        })
        .collect())
}

/// mods.json's catalog with portwatch's merged in: a mod both list is mods.json's when Mangrove
/// offers it (Menyoo DX12: its own tab), else portwatch's in its place (Kerosene).
pub fn merge(mut ours: Vec<ModInfo>, theirs: Vec<ModInfo>) -> Vec<ModInfo> {
    for m in theirs {
        match ours.iter().position(|o| o.id == m.id) {
            Some(i) if ours[i].in_mangrove => {}
            Some(i) => ours[i] = m,
            None => ours.push(m),
        }
    }
    ours
}

/// A mod that can be switched (built in, Menyoo once installed, or in the mods folder) and whether
/// it is on now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub key: String,
    pub on: bool,
    /// One line on what it is.
    pub summary: String,
    /// In the mods folder: its file or folder there (None for a built-in mod).
    pub path: Option<PathBuf>,
}

impl Entry {
    /// A mod of the mods folder (loose or a subfolder).
    pub fn in_folder(&self) -> bool {
        self.path.is_some()
    }
}

/// A mod of the mods folder: a loose `.dll`/`.asi`, or a subfolder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderMod {
    /// Its name in the mods folder (what `mods_off` lists).
    pub name: String,
    pub path: PathBuf,
    /// A subfolder (`mods\<name>\`), not a loose file.
    pub dir: bool,
    pub on: bool,
    /// What the game loads of it: the file itself, or the subfolder's plugins ([`plugins_in`]).
    pub plugins: Vec<PathBuf>,
}

/// The mods folder of the Mangrove folder `root`.
pub fn folder(root: &Path) -> PathBuf {
    root.join(FOLDER)
}

const README: &str = "\
Mangrove's mods folder
======================

Drop .dll or .asi mods here (or a mod's own folder with them inside). Mangrove loads each one
that is on into the game when it starts, after its own hooks are in place.

Turn them on or off in Menyoo DX12 (F7) > Plugins > Mods, or on the launcher's Mods page.
A change counts at the next start of the game unless the row says live.

Mods from the launcher's catalogue are installed in a folder of their own here (mods\\<id>\\).
They are other people's code: Mangrove has not reviewed or tested them, and they run inside the
game with your rights. If the game no longer starts, use \"All mods off\" on the Mods page.
";

/// Makes the mods folder with its README.txt when it is missing (the launcher; the game never
/// makes it).
pub fn ensure_folder(root: &Path) -> Result<PathBuf, String> {
    let dir = folder(root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let readme = dir.join("README.txt");
    if !readme.exists() {
        let text: String = README.lines().map(|l| format!("{l}\r\n")).collect();
        std::fs::write(&readme, text).map_err(|e| format!("{}: {e}", readme.display()))?;
    }
    Ok(dir)
}

fn ext_is(p: &Path, e: &str) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case(e))
}

/// A `.dll` or `.asi`.
pub fn is_plugin_file(p: &Path) -> bool {
    ext_is(p, "dll") || ext_is(p, "asi")
}

/// A library a mod carries for others to load (a runtime, a graphics or input library, a proxy of
/// a system DLL, an upscaler's): never loaded as a mod of its own.
pub fn is_runtime_dll(file: &str) -> bool {
    let f = file.to_ascii_lowercase();
    let stem = f.strip_suffix(".dll").unwrap_or(&f);
    const EXACT: [&str; 16] = [
        "ucrtbase", "dxgi", "dxil", "dxcompiler", "opengl32", "vulkan-1", "dsound", "version", "winmm", "winhttp", "wininet", "dbghelp",
        "webview2loader", "d3d12core", "d3d12sdklayers", "concrt",
    ];
    const PREFIX: [&str; 22] = [
        "vcruntime", "msvcp", "concrt", "api-ms-", "ext-ms-", "d3d", "xinput", "dinput", "steam", "sdl", "qt", "libcrypto", "libssl", "zlib",
        "nvngx", "sl.", "amd_", "ffx_", "libxe", "libxess", "dxgi", "dxcompiler",
    ];
    EXACT.contains(&stem) || PREFIX.iter().any(|p| stem.starts_with(p))
}

fn files_under(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<_> = rd.flatten().collect();
    items.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
    for e in items {
        let Ok(t) = e.file_type() else { continue };
        if t.is_symlink() {
            continue;
        }
        if t.is_dir() {
            if depth > 0 {
                files_under(&e.path(), depth - 1, out);
            }
        } else if t.is_file() {
            out.push(e.path());
        }
    }
}

/// What the game loads of a subfolder mod: all its `.asi` (in it or nested up to a few folders
/// down); when it has none, its `.dll` but the runtime and proxy libraries.
pub fn plugins_in(dir: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    files_under(dir, DEPTH, &mut all);
    let asi: Vec<PathBuf> = all.iter().filter(|p| ext_is(p, "asi")).cloned().collect();
    if !asi.is_empty() {
        return asi;
    }
    all.into_iter()
        .filter(|p| ext_is(p, "dll") && !p.file_name().is_some_and(|n| is_runtime_dll(&n.to_string_lossy()) || n.to_string_lossy().eq_ignore_ascii_case(MENYOO_DLL)))
        .collect()
}

/// options.ini's `mods_off` as names.
pub fn off_names(value: &str) -> Vec<String> {
    value.split('|').map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned).collect()
}

/// The mods of the folder `dir` with `off` the names turned off: loose `.dll`/`.asi` files (not
/// MenyooDX12.dll) and subfolders (not ones starting with `.`, which are installs in progress),
/// by name. Other files are left alone.
pub fn scan(dir: &Path, off: &[String]) -> Vec<FolderMod> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<FolderMod> = rd
        .flatten()
        .filter_map(|e| {
            let t = e.file_type().ok()?;
            let name = e.file_name().to_string_lossy().into_owned();
            let on = !off.iter().any(|o| o.eq_ignore_ascii_case(&name));
            let path = e.path();
            if t.is_dir() && !t.is_symlink() {
                if name.starts_with('.') {
                    return None;
                }
                let plugins = plugins_in(&path);
                Some(FolderMod { name, path, dir: true, on, plugins })
            } else if t.is_file() && is_plugin_file(&path) && !name.eq_ignore_ascii_case(MENYOO_DLL) {
                Some(FolderMod { name, path: path.clone(), dir: false, on, plugins: vec![path] })
            } else {
                None
            }
        })
        .collect();
    v.sort_by_key(|m| m.name.to_lowercase());
    v
}

/// The mods folder's mods of the package, with their switches.
pub fn folder_mods(pkg: &Package) -> Vec<FolderMod> {
    let opts = crate::play::launcher::ini::Ini::load(&pkg.options_ini());
    scan(&folder(&pkg.root), &off_names(&opts.get_with(OFF_KEY, true).unwrap_or_default()))
}

/// The id a folder mod is listed under: a catalogue mod's id for its folder, else `file:`/`dir:`
/// and the name.
fn folder_id(m: &FolderMod, cat: &[ModInfo]) -> String {
    if m.dir && cat.iter().any(|c| c.install.is_some() && c.id.eq_ignore_ascii_case(&m.name)) {
        m.name.clone()
    } else {
        format!("{}{}", if m.dir { DIR_ID } else { FILE_ID }, m.name)
    }
}

/// The name in the mods folder an id names, when it is a folder mod's id.
fn folder_name_of(id: &str, cat: &[ModInfo]) -> Option<String> {
    if let Some(n) = id.strip_prefix(FILE_ID).or_else(|| id.strip_prefix(DIR_ID)) {
        return Some(n.to_owned());
    }
    cat.iter().find(|c| c.id == id && c.install.is_some()).map(|c| c.id.clone())
}

fn files(pkg: &Package) -> Files {
    Files::load(&pkg.settings_ini(), &pkg.options_ini())
}

/// The item of a built-in mod, by its catalog entry.
fn item_of(pkg: &Package, m: &ModInfo) -> Option<items::Item> {
    let name = match m.id.as_str() {
        "menyoo-dx12" => "Menyoo DX12",
        "money-menu" => "Money menu",
        "first-person" => "First person",
        "pc-icons" => "PC key icons",
        SWAP_ENGINE => "Protagonist Swap engine",
        _ => return None,
    };
    items::mods(&pkg.root).into_iter().find(|e| e.name == name).map(|e| e.item)
}

fn is_on_value(item: &items::Item, value: &str) -> bool {
    match &item.store {
        Store::Switch(_) => value != "0",
        _ => !value.eq_ignore_ascii_case("off"),
    }
}

/// Whether a downloaded mod is installed in the game's run folder.
pub fn is_installed(pkg: &Package, m: &ModInfo) -> bool {
    m.builtin || (m.download && m.id == super::menyoo::ID && pkg.run_dir().is_some_and(|r| super::menyoo::installed(&r)))
}

/// The Protagonist Swap engine's id (its switch `LARP_PROTAGONIST_SWAP`).
pub const SWAP_ENGINE: &str = "swap-engine";

/// The built-in mods, the downloaded ones that are installed, then the mods folder's, with their
/// state now.
pub fn list(pkg: &Package) -> Vec<Entry> {
    let f = files(pkg);
    let cat = catalog();
    let mut v: Vec<Entry> = cat
        .iter()
        .filter(|m| is_installed(pkg, m))
        .filter_map(|m| {
            let item = item_of(pkg, m)?;
            let on = is_on_value(&item, &item.current(&f));
            Some(Entry { id: m.id.clone(), name: m.name.clone(), key: m.key.clone(), on, summary: m.summary.clone(), path: None })
        })
        .collect();
    for fm in folder_mods(pkg) {
        let id = folder_id(&fm, &cat);
        let known = cat.iter().find(|c| c.id == id);
        let summary = match known {
            Some(c) => format!("{} (by {}, from the catalogue: not reviewed or tested by Mangrove)", c.summary, c.author),
            None if fm.dir => format!("The mods folder's {}\\ ({} plugin{} loaded at the start while on)", fm.name, fm.plugins.len(), if fm.plugins.len() == 1 { "" } else { "s" }),
            None => format!("The mods folder's {}, loaded at the start while on", fm.name),
        };
        v.push(Entry { id, name: known.map_or_else(|| fm.name.clone(), |c| c.name.clone()), key: String::new(), on: fm.on, summary, path: Some(fm.path) });
    }
    v
}

/// Turns a mods-folder name on or off in options.ini's `mods_off` (comments and other keys stay).
pub fn set_folder_enabled(pkg: &Package, name: &str, on: bool) -> Result<(), String> {
    let mut opts = crate::play::launcher::ini::Ini::load(&pkg.options_ini());
    let mut off = off_names(&opts.get_with(OFF_KEY, true).unwrap_or_default());
    off.retain(|n| !n.eq_ignore_ascii_case(name));
    if !on {
        if !folder(&pkg.root).join(name).exists() {
            return Err(format!("no mod {name} in the mods folder"));
        }
        off.push(name.to_owned());
    }
    opts.set(None, OFF_KEY, &off.join(" | "));
    opts.save()
}

/// Whether a built-in mod is turned off (a mod that is not built in, or unknown, is not off).
pub fn is_off(pkg: &Package, id: &str) -> bool {
    list(pkg).iter().any(|e| e.id == id && !e.on)
}

/// Turns a mod on or off: a built-in one (read at the next start, or live where the game can take
/// it, `crate::mods`), or one of the mods folder (`file:`/`dir:` and its name, or an installed
/// catalogue mod's id). Others cannot be switched.
pub fn set_enabled(pkg: &Package, id: &str, on: bool) -> Result<(), String> {
    let cat = catalog();
    if let Some(name) = folder_name_of(id, &cat) {
        return set_folder_enabled(pkg, &name, on);
    }
    let m = cat.into_iter().find(|m| m.id == id).ok_or_else(|| format!("no mod {id}"))?;
    if !m.in_mangrove {
        return Err(format!("{} is not in Mangrove: {}", m.name, m.reason));
    }
    let item = item_of(pkg, &m).ok_or("not a built-in mod")?;
    let value = match (&item.store, on) {
        (Store::Switch(_), true) => "",
        (Store::Switch(_), false) => "0",
        (_, true) => "auto",
        (_, false) => "off",
    };
    let mut f = files(pkg);
    item.set(&mut f, value)
}

/// The "mods" lines of the bug report: each built-in mod on or off.
pub fn summary_line(pkg: &Package) -> String {
    let parts: Vec<String> = list(pkg).iter().map(|e| format!("{} {}", e.name, if e.on { "on" } else { "off" })).collect();
    if parts.is_empty() { String::new() } else { format!("Mods: {}\n", parts.join(", ")) }
}

/// Where the state is kept while the mods are paused (see `vise.rs`).
pub fn hold_file() -> PathBuf {
    super::home().join("mods-paused.txt")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn the_catalog_has_the_builtins_and_marks_the_rest_not_in_mangrove() {
        let c = catalog();
        let ids: Vec<&str> = c.iter().filter(|m| m.builtin).map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["money-menu", "first-person", "pc-icons", SWAP_ENGINE]);
        let downloads: Vec<&ModInfo> = c.iter().filter(|m| m.download).collect();
        assert_eq!(downloads.iter().map(|m| (m.id.as_str(), m.key.as_str(), m.switch.as_str())).collect::<Vec<_>>(), [("menyoo-dx12", "F7", "LARP_MENYOO")]);
        assert!(downloads[0].in_mangrove && downloads[0].author == "joeplenty");
        assert!(c.iter().all(|m| m.id != "protagonist-swap"), "the F5 menu's entry is retired");
        assert!(c.iter().filter(|m| !m.builtin && !m.download && !m.catalogue).all(|m| !m.in_mangrove && !m.reason.is_empty()));
        // portwatch's: installable with a whole install block, else with the reason
        assert!(c.iter().filter(|m| m.catalogue).all(|m| m.in_mangrove == m.install.is_some() && (m.install.is_some() || !m.reason.is_empty())));
        assert!(c.iter().filter(|m| m.install.is_some()).count() >= 40);
        let mut seen: Vec<&str> = c.iter().map(|m| m.id.as_str()).collect();
        let n = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), n, "ids are unique");
        // in both lists: Menyoo stays ours (its tab), Kerosene is portwatch's installable entry
        let menyoo = c.iter().find(|m| m.id == "menyoo-dx12").unwrap();
        assert!(menyoo.download && !menyoo.catalogue);
        let k = c.iter().find(|m| m.id == "kerosene").unwrap();
        assert!(k.catalogue && k.install.as_ref().is_some_and(|i| i.kind == InstallKind::Zip));
    }

    #[test]
    fn a_builtin_mod_switches_in_options_ini_and_others_refuse() {
        let d = temp("mods");
        std::fs::write(d.join("options.ini"), "; mine\nconsole = x\nswitches = LARP_X_LOOK=0\n").unwrap();
        let pkg = Package::with(&d, None, &d.join("data"));
        assert!(list(&pkg).iter().all(|e| e.on), "all on by default");
        set_enabled(&pkg, "money-menu", false).unwrap();
        set_enabled(&pkg, "pc-icons", false).unwrap();
        assert!(is_off(&pkg, "money-menu") && is_off(&pkg, "pc-icons") && !is_off(&pkg, "first-person"));
        let text = std::fs::read_to_string(d.join("options.ini")).unwrap();
        assert!(text.contains("; mine") && text.contains("LARP_X_LOOK=0") && text.contains("LARP_MONEY_MENU=0") && text.contains("pc_icons = off"));
        set_enabled(&pkg, "money-menu", true).unwrap();
        assert!(!is_off(&pkg, "money-menu"));
        assert!(set_enabled(&pkg, "modmee", true).unwrap_err().contains("not in Mangrove"));
        set_enabled(&pkg, SWAP_ENGINE, false).unwrap();
        assert!(is_off(&pkg, SWAP_ENGINE) && std::fs::read_to_string(d.join("options.ini")).unwrap().contains("LARP_PROTAGONIST_SWAP=0"));
        assert!(summary_line(&pkg).contains("PC key icons off"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn menyoo_is_listed_and_switched_once_installed() {
        let d = temp("mods-menyoo");
        std::fs::write(d.join("options.ini"), "switches = \n").unwrap();
        let game = d.join("game");
        let pkg = Package::with(&d, Some(&game), &d.join("data"));
        assert!(!list(&pkg).iter().any(|e| e.id == "menyoo-dx12"), "not installed: not listed");
        let run = pkg.run_dir().unwrap();
        std::fs::create_dir_all(run.join("mods")).unwrap();
        std::fs::write(super::super::menyoo::dll_path(&run), b"MZ").unwrap();
        let e = list(&pkg).into_iter().find(|e| e.id == "menyoo-dx12").unwrap();
        assert!(e.on && e.key == "F7");
        set_enabled(&pkg, "menyoo-dx12", false).unwrap();
        assert!(is_off(&pkg, "menyoo-dx12") && !super::super::menyoo::enabled(&pkg));
        assert!(std::fs::read_to_string(d.join("options.ini")).unwrap().contains("LARP_MENYOO=0"));
        assert!(summary_line(&pkg).contains("Menyoo DX12 off"));
        set_enabled(&pkg, "menyoo-dx12", true).unwrap();
        assert!(!is_off(&pkg, "menyoo-dx12"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_folder_scan_takes_plugins_skips_menyoo_and_other_files() {
        let d = temp("mods-scan");
        let m = ensure_folder(&d).unwrap();
        assert!(m.join("README.txt").is_file() && std::fs::read_to_string(m.join("README.txt")).unwrap().contains("Menyoo DX12 (F7) > Plugins > Mods"));
        for f in ["Trainer.asi", "b.dll", "MenyooDX12.dll", "menyoodx12.DLL", "notes.txt", "c.dll.bak"] {
            std::fs::write(m.join(f), b"MZ").unwrap();
        }
        // a catalogue mod's folder, nested one down as zips do: its .asi, not its runtime
        let k = m.join("kerosene").join("Kerosene-0.11");
        std::fs::create_dir_all(&k).unwrap();
        for f in ["kerosene.asi", "vcruntime140.dll", "readme.md"] {
            std::fs::write(k.join(f), b"MZ").unwrap();
        }
        // a folder with no .asi: its own .dll, not the runtime and proxy ones
        let p = m.join("palmline");
        std::fs::create_dir_all(&p).unwrap();
        for f in ["palmline.dll", "palmline_core.dll", "dxgi.dll", "MSVCP140.dll", "d3d12core.dll", "nvngx_dlss.dll", "sl.interposer.dll", "steam_api64.dll", "run.exe"] {
            std::fs::write(p.join(f), b"MZ").unwrap();
        }
        std::fs::create_dir_all(m.join(".kerosene.installing")).unwrap();
        let v = scan(&m, &off_names(" b.dll |PALMLINE| "));
        let names: Vec<(&str, bool, bool)> = v.iter().map(|f| (f.name.as_str(), f.dir, f.on)).collect();
        assert_eq!(names, [("b.dll", false, false), ("kerosene", true, true), ("palmline", true, false), ("Trainer.asi", false, true)]);
        let file_names = |f: &FolderMod| f.plugins.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(file_names(&v[1]), ["kerosene.asi"]);
        assert_eq!(file_names(&v[2]), ["palmline.dll", "palmline_core.dll"]);
        assert_eq!(file_names(&v[3]), ["Trainer.asi"]);
        for r in ["vcruntime140_1.dll", "api-ms-win-crt-runtime-l1-1-0.dll", "D3D12Core.dll", "dxgi.dll", "xinput1_3.dll", "version.dll", "winmm.dll", "libcrypto-3-x64.dll", "ffx_fsr3.dll", "libxess.dll", "Qt5Core.dll", "SDL2.dll", "zlib1.dll", "amd_fidelityfx_dx12.dll", "WebView2Loader.dll", "ucrtbase.dll", "dbghelp.dll", "concrt140.dll"] {
            assert!(is_runtime_dll(r), "{r}");
        }
        for own in ["palmline.dll", "Achievements.dll", "fp_drivecam.dll", "kerosene.dll"] {
            assert!(!is_runtime_dll(own), "{own}");
        }
        assert!(scan(&d.join("none"), &[]).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn folder_mods_switch_in_options_ini_beside_the_builtin_ones() {
        let d = temp("mods-folder");
        std::fs::write(d.join("options.ini"), "; mine\nodd_key = 7\nswitches = LARP_X_LOOK=0\n").unwrap();
        let m = ensure_folder(&d).unwrap();
        std::fs::write(m.join("Trainer.asi"), b"MZ").unwrap();
        std::fs::create_dir_all(m.join("kerosene")).unwrap();
        std::fs::write(m.join("kerosene").join("k.asi"), b"MZ").unwrap();
        std::fs::create_dir_all(m.join("mine")).unwrap();
        let pkg = Package::with(&d, None, &d.join("data"));
        let l = list(&pkg);
        let ids: Vec<&str> = l.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["money-menu", "first-person", "pc-icons", SWAP_ENGINE, "kerosene", "dir:mine", "file:Trainer.asi"]);
        assert!(l.iter().all(|e| e.on));
        assert!(l.iter().find(|e| e.id == "kerosene").unwrap().summary.contains("not reviewed or tested"));
        set_enabled(&pkg, "file:Trainer.asi", false).unwrap();
        set_enabled(&pkg, "kerosene", false).unwrap();
        set_enabled(&pkg, "first-person", false).unwrap();
        let text = std::fs::read_to_string(d.join("options.ini")).unwrap();
        assert!(text.contains("; mine") && text.contains("odd_key = 7") && text.contains("LARP_X_LOOK=0") && text.contains("LARP_FIRST_PERSON=0"), "{text}");
        assert!(text.contains("mods_off = Trainer.asi | kerosene"), "{text}");
        assert!(is_off(&pkg, "file:Trainer.asi") && is_off(&pkg, "kerosene") && !is_off(&pkg, "dir:mine"));
        assert!(folder_mods(&pkg).iter().filter(|f| !f.on).count() == 2);
        set_enabled(&pkg, "file:Trainer.asi", true).unwrap();
        assert!(!is_off(&pkg, "file:Trainer.asi"));
        assert!(std::fs::read_to_string(d.join("options.ini")).unwrap().contains("mods_off = kerosene"));
        assert!(set_enabled(&pkg, "file:gone.dll", false).unwrap_err().contains("no mod gone.dll"));
        set_enabled(&pkg, "file:gone.dll", true).unwrap();
        assert!(summary_line(&pkg).contains("Trainer.asi on") && summary_line(&pkg).contains("Kerosene off"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_catalogue_refuses_entries_that_are_not_whole() {
        let ok = r#"{"mods":[{"id":"a","name":"A","author":"x","install":{"kind":"zip","version":"1","files":[{"name":"a.zip","url":"https://e.example/a.zip","size":10,"sha256":"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"}]}}]}"#;
        let v = parse_portwatch(ok).unwrap();
        assert!(v[0].in_mangrove && v[0].install.as_ref().unwrap().files[0].size == 10);
        for bad in [ok.replace("https://", "http://"), ok.replace("a.zip\",\"url", "../a.zip\",\"url"), ok.replace("\"size\":10", "\"size\":0"), ok.replace("eeff\"}", "eef\"}"), ok.replace("\"zip\"", "\"exe\"")] {
            let v = parse_portwatch(&bad).unwrap();
            assert!(!v[0].in_mangrove && v[0].install.is_none() && !v[0].reason.is_empty(), "{bad}");
        }
        assert!(parse_portwatch(&ok.replace("\"id\":\"a\"", "\"id\":\"../a\"")).unwrap().is_empty(), "an id that is not a folder name is left out");
        for n in ["con", "NUL.txt", "com1", "a/b", "a\\b", "..", "x.", "c:d"] {
            assert!(!plain_name(n), "{n}");
        }
        assert!(plain_name("Kerosene-0.11.0.zip"));
    }
}
