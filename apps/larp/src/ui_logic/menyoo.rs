//! Menyoo DX12 (joeplenty/menyoo-dx12), a mod menu, for the Mods page: install, update, remove,
//! and its on and off switch. Nothing here runs unless a page calls it after the player's click.
//!
//! INSTALL and UPDATE download the latest official release's zip from the repository's GitHub
//! release on the player's PC ([`latest`], [`download`]: GitHub's `releases/latest`, HTTPS only,
//! the asset's address pinned to the repository's release files) and unpack what the game needs
//! into the game's run folder `<game>\mangrove-run` ([`install_zip`]), in Menyoo's mods-folder
//! mode and trainer mode: `mods\MenyooDX12.dll` (the release's trainer build of its core), and
//! `menyooStuff\` with the release's data, `install_mode.txt = trainer` and `version.txt`. No
//! firewall rule, no co-op, no dxgi.dll proxy, none of the release's scripts. Menyoo is open
//! source (MIT) since v4.3.1; its official release is still never part of Mangrove's packages or
//! repository, only downloaded here. The game loads it at its start
//! (`crate::menyoo`) while `LARP_MENYOO` (options.ini's switches) is not `0`.
//!
//! Every file and folder the install made is listed in `menyooStuff\mangrove-installed.txt`;
//! REMOVE ([`remove`]) deletes exactly those files, then those folders that are left empty.
//! What Menyoo itself writes while the game runs (its logs, saved outfits and vehicles) stays.
//! An update keeps the player's `menyooConfig.ini` and `keybinds.ini`.
//!
//! Mangrove's own plugin for it, Story characters (`crates/mangrove-menyoo-plugin`, shipped as
//! `bin\menyoo\mangrove_story_characters.dll`), goes into `menyooStuff\plugins\` at the install
//! and at every start when it changed ([`sync_plugin`]).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::{Package, github};
use crate::builds::json;
use crate::play::launcher::ini::{Ini, Switches, write_atomic};
use crate::play::launcher::zip::Archive;

pub const NAME: &str = "Menyoo DX12";
pub const ID: &str = "menyoo-dx12";
pub const REPO: &str = "joeplenty/menyoo-dx12";
pub const PAGE: &str = "https://github.com/joeplenty/menyoo-dx12";
const API_LATEST: &str = "https://api.github.com/repos/joeplenty/menyoo-dx12/releases/latest";
/// The keys that open it (its docs/keybinds.example.ini: "OpenKey (F7)"; the README's pad combo).
pub const KEY: &str = "F7";
pub const PAD_KEY: &str = "RB + D-pad Down";
pub const SWITCH: &str = crate::menyoo::SWITCH;
/// Where the DLL goes in the run folder (mods-folder mode).
pub const DLL: &str = crate::menyoo::DLL;
pub const PLUGIN: &str = "mangrove_story_characters.dll";
const STUFF: &str = "menyooStuff";
const MANIFEST: &str = "menyooStuff\\mangrove-installed.txt";
/// The player's own settings in `menyooStuff`: written by an install only while not there.
const KEEP: [&str; 2] = ["menyooConfig.ini", "keybinds.ini"];
/// The folders Menyoo's own installer makes in `menyooStuff`.
const FOLDERS: [&str; 12] = ["Outfits", "Vehicles", "Loadouts", "Spooner", "Maps", "Sounds", "Fonts", "Previews", "Captures", "plugins", "languages", "scripts"];
/// A release's core is several MB: anything this small is not one (their installer's check).
const MIN_DLL: usize = 1 << 20;

/// The latest release: its tag and its Windows zip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Latest {
    pub tag: String,
    pub name: String,
    pub size: u64,
    pub url: String,
}

fn plain(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// `Menyoo-DX12-v<a>.<b>.<c>-Windows-x64.zip`, the one asset of a release.
fn is_release_zip(name: &str) -> bool {
    let Some(v) = name.strip_prefix("Menyoo-DX12-v").and_then(|r| r.strip_suffix("-Windows-x64.zip")) else { return false };
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// GitHub's answer to `releases/latest`: the release's tag and its zip, whose address must be the
/// repository's own release file for that tag.
pub fn parse_latest(body: &str) -> Result<Latest, String> {
    let v = json::parse(body)?;
    if let Some(m) = v.get("message").and_then(json::Value::as_str) {
        return Err(github::rate_limit_text(m).unwrap_or_else(|| format!("GitHub says: {m}")));
    }
    let tag = v.get("tag_name").and_then(json::Value::as_str).unwrap_or("").to_owned();
    if !plain(&tag) {
        return Err("GitHub's answer has no usable release tag".to_owned());
    }
    let assets = v.get("assets").and_then(json::Value::as_array).cloned().unwrap_or_default();
    for a in &assets {
        let s = |k: &str| a.get(k).and_then(json::Value::as_str).unwrap_or("").to_owned();
        let name = s("name");
        if !is_release_zip(&name) {
            continue;
        }
        let url = s("browser_download_url");
        if url != format!("https://github.com/{REPO}/releases/download/{tag}/{name}") {
            return Err(format!("the release's zip is not one of {REPO}'s release files: not downloaded"));
        }
        let size = a.get("size").and_then(json::Value::as_f64).unwrap_or(0.0) as u64;
        return Ok(Latest { tag, name, size, url });
    }
    Err(format!("release {tag} has no Menyoo-DX12-v...-Windows-x64.zip"))
}

/// Asks GitHub for the latest release (a slow call: on a thread).
pub fn latest() -> Result<Latest, String> {
    parse_latest(&github::get_text(API_LATEST)?)
}

/// Downloads the release's zip into Mangrove's cache (`%LOCALAPPDATA%\mangrove\cache\menyoo`),
/// through a `.part` file renamed when whole, its size checked.
pub fn download(l: &Latest, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<PathBuf, String> {
    if !is_release_zip(&l.name) || !plain(&l.tag) || l.url != format!("https://github.com/{REPO}/releases/download/{}/{}", l.tag, l.name) {
        return Err(format!("not one of {REPO}'s release files: not downloaded"));
    }
    let dir = super::home().join("cache").join("menyoo");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (done, part) = (dir.join(&l.name), dir.join(format!("{}.part", l.name)));
    github::curl_to_file(&l.url, &part, l.size, progress, cancel)?;
    let _ = std::fs::remove_file(&done);
    std::fs::rename(&part, &done).map_err(|e| format!("{}: {e}", done.display()))?;
    Ok(done)
}

// ------------------------------------------------------------------ what is installed

/// The DLL the game loads.
pub fn dll_path(run_dir: &Path) -> PathBuf {
    run_dir.join(DLL)
}

pub fn installed(run_dir: &Path) -> bool {
    dll_path(run_dir).is_file()
}

/// Installed by Mangrove (its list of files is there): only then can it be removed or updated here.
pub fn ours(run_dir: &Path) -> bool {
    run_dir.join(MANIFEST).is_file()
}

/// The release installed (`menyooStuff\version.txt`).
pub fn version(run_dir: &Path) -> Option<String> {
    std::fs::read_to_string(run_dir.join(STUFF).join("version.txt")).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Whether `tag` is newer than `mine` (`v4.3.1` against `v4.1.1`; numbers compared).
pub fn newer(tag: &str, mine: &str) -> bool {
    let nums = |s: &str| s.trim_start_matches(['v', 'V']).split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    nums(tag) > nums(mine)
}

/// The list of what an install made: the files and the folders, relative to the run folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    pub files: BTreeSet<String>,
    pub dirs: BTreeSet<String>,
}

impl Manifest {
    pub fn read(run_dir: &Path) -> Manifest {
        let mut m = Manifest::default();
        let text = std::fs::read_to_string(run_dir.join(MANIFEST)).unwrap_or_default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("version", v)) => m.version = v.trim().to_owned(),
                Some(("file", v)) if safe_rel(v.trim()) => {
                    m.files.insert(v.trim().to_owned());
                }
                Some(("dir", v)) if safe_rel(v.trim()) => {
                    m.dirs.insert(v.trim().to_owned());
                }
                _ => {}
            }
        }
        m
    }

    fn text(&self) -> String {
        let mut s = String::from("; Menyoo DX12, installed by Mangrove's Mods page: what REMOVE deletes (files Menyoo makes itself stay).\r\n");
        s.push_str(&format!("version={}\r\n", self.version));
        for d in &self.dirs {
            s.push_str(&format!("dir={d}\r\n"));
        }
        for f in &self.files {
            s.push_str(&format!("file={f}\r\n"));
        }
        s
    }
}

/// A relative path of plain parts (no `..`, no drive, no root): never a place outside the folder.
fn safe_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with(['\\', '/'])
        && rel.split(['\\', '/']).all(|p| !p.is_empty() && p != "." && p != ".." && !p.contains(':') && !p.ends_with([' ', '.']))
}

// ------------------------------------------------------------------ install

/// What an install did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub version: String,
    /// Files written.
    pub written: usize,
    /// The player's settings files kept as they were.
    pub kept: usize,
}

/// The release's files the game needs, as (place in the run folder, bytes): the core first.
struct Plan {
    files: Vec<(String, Vec<u8>)>,
}

/// The package's top folder in the zip: "" when `dxgi.dll` is at the top, else the one folder that
/// holds it (their installer's `Find-ExtractedMenyooPackageRoot`).
fn package_root(a: &Archive) -> Result<String, String> {
    let names: Vec<&str> = a.entries.iter().map(|e| e.name.as_str()).collect();
    if names.contains(&"dxgi.dll") {
        return Ok(String::new());
    }
    names
        .iter()
        .filter_map(|n| n.strip_suffix("/dxgi.dll"))
        .find(|d| !d.contains('/'))
        .map(|d| format!("{d}/"))
        .ok_or_else(|| "the zip has no dxgi.dll: not a Menyoo DX12 release".to_owned())
}

fn plan(a: &Archive) -> Result<Plan, String> {
    let root = package_root(a)?;
    let find = |rel: &str| a.entries.iter().find(|e| e.name == format!("{root}{rel}"));
    // The trainer build for the mods folder when the release has one (`bins\trainer\MenyooDX12.dll`,
    // v4.3.1's single-role builds: no DXGI or version.dll exports), else the trainer proxy build
    // (`bins\trainer\dxgi.dll`, which v4.3.1 ships), else the one at the top.
    let core = find("bins/trainer/MenyooDX12.dll")
        .or_else(|| find("bins/trainer/dxgi.dll"))
        .or_else(|| find("dxgi.dll"))
        .ok_or("the zip has no dxgi.dll")?;
    let dll = a.read(core)?;
    if dll.len() < MIN_DLL || !dll.starts_with(b"MZ") {
        return Err(format!("the zip's {} is not a whole Windows library ({} bytes)", core.name, dll.len()));
    }
    if find("menyooStuff/languages/en-US.json").is_none() && find("config/menyooConfig.example.ini").is_none() {
        return Err("the zip has neither menyooStuff\\languages\\en-US.json nor config\\menyooConfig.example.ini: not a Menyoo DX12 release".to_owned());
    }
    let mut files = vec![(DLL.to_owned(), dll)];
    let stuff_prefix = format!("{root}{STUFF}/");
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for e in &a.entries {
        let Some(rest) = e.name.strip_prefix(&stuff_prefix) else { continue };
        if rest.is_empty() || rest.ends_with('/') {
            continue;
        }
        if !safe_rel(rest) {
            return Err(format!("the zip names a place outside menyooStuff ({}): not installed", e.name));
        }
        let to = format!("{STUFF}\\{}", rest.replace('/', "\\"));
        taken.insert(to.to_ascii_lowercase());
        files.push((to, a.read(e)?));
    }
    // What their installer takes from `config\` when `menyooStuff\` of the zip lacks it.
    let mut from_config = |rel: &str, to: &str| -> Result<(), String> {
        let to = format!("{STUFF}\\{to}");
        if taken.contains(&to.to_ascii_lowercase()) {
            return Ok(());
        }
        if let Some(e) = find(&format!("config/{rel}")) {
            taken.insert(to.to_ascii_lowercase());
            files.push((to, a.read(e)?));
        }
        Ok(())
    };
    from_config("menyooConfig.example.ini", "menyooConfig.ini")?;
    from_config("keybinds.example.ini", "keybinds.example.ini")?;
    from_config("rvas.example.json", "rvas.example.json")?;
    from_config("rvas.json", "rvas.json")?;
    from_config("names.json", "names.json")?;
    let lang_prefix = format!("{root}config/languages/");
    let langs: Vec<String> = a.entries.iter().filter_map(|e| e.name.strip_prefix(&lang_prefix).map(str::to_owned)).filter(|r| !r.is_empty() && !r.contains('/') && safe_rel(r)).collect();
    for l in langs {
        from_config(&format!("languages/{l}"), &format!("languages\\{l}"))?;
    }
    Ok(Plan { files })
}

fn is_kept(rel: &str) -> bool {
    rel.strip_prefix("menyooStuff\\").is_some_and(|r| KEEP.iter().any(|k| r.eq_ignore_ascii_case(k)))
}

fn write_file(run_dir: &Path, rel: &str, bytes: &[u8], made: &mut Manifest) -> Result<(), String> {
    let to = run_dir.join(rel);
    let mut dir = PathBuf::new();
    let parts: Vec<&str> = rel.split('\\').collect();
    for p in &parts[..parts.len() - 1] {
        dir.push(p);
        let abs = run_dir.join(&dir);
        if !abs.is_dir() {
            std::fs::create_dir(&abs).map_err(|e| format!("{}: {e}", abs.display()))?;
            made.dirs.insert(dir.to_string_lossy().into_owned());
        }
    }
    write_atomic(&to, bytes).map_err(|e| format!("{}: {e}", to.display()))?;
    made.files.insert(rel.to_owned());
    Ok(())
}

/// Unpacks the release `zip` into `run_dir` (mods-folder mode, trainer mode), with the Story
/// characters plugin when `plugin` names it, and lists what it made. An update over an install of
/// Mangrove's adds to its list and keeps the player's settings files. A Menyoo put there by
/// another installer (its DLL there, no list of Mangrove's) is left alone.
pub fn install_zip(zip: &Path, run_dir: &Path, version: &str, plugin: Option<&Path>) -> Result<Installed, String> {
    if installed(run_dir) && !ours(run_dir) {
        return Err(format!("{} is already there and Mangrove didn't put it there: left alone", dll_path(run_dir).display()));
    }
    let archive = Archive::open(zip)?;
    let plan = plan(&archive)?;
    std::fs::create_dir_all(run_dir).map_err(|e| format!("{}: {e}", run_dir.display()))?;
    let mut made = Manifest::read(run_dir);
    made.version = version.to_owned();
    let (mut written, mut kept) = (0, 0);
    // The list first, so that a failure part-way leaves what was written removable.
    let save = |m: &Manifest| -> Result<(), String> {
        let p = run_dir.join(MANIFEST);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        write_atomic(&p, m.text().as_bytes()).map_err(|e| format!("{}: {e}", p.display()))
    };
    if !run_dir.join(STUFF).is_dir() {
        made.dirs.insert(STUFF.to_owned());
    }
    save(&made)?;
    for (rel, bytes) in &plan.files {
        if is_kept(rel) && run_dir.join(rel).is_file() {
            kept += 1;
            continue;
        }
        write_file(run_dir, rel, bytes, &mut made)?;
        written += 1;
    }
    for d in FOLDERS {
        let rel = format!("{STUFF}\\{d}");
        if !run_dir.join(&rel).is_dir() {
            std::fs::create_dir_all(run_dir.join(&rel)).map_err(|e| format!("{rel}: {e}"))?;
            made.dirs.insert(rel);
        }
    }
    for (rel, text) in [
        ("menyooStuff\\install_mode.txt", "trainer\r\n".to_owned()),
        ("menyooStuff\\version.txt", format!("{version}\r\n")),
        ("menyooStuff\\install_proxy.txt", format!("{DLL}\r\n")),
        ("menyooStuff\\.menyoo_mods_installed", format!("{DLL}\r\n")),
    ] {
        write_file(run_dir, rel, text.as_bytes(), &mut made)?;
        written += 1;
    }
    if let Some(p) = plugin {
        if put_plugin(run_dir, p, &mut made)? {
            written += 1;
        }
    }
    save(&made)?;
    Ok(Installed { version: version.to_owned(), written, kept })
}

fn plugin_rel() -> String {
    format!("{STUFF}\\plugins\\{PLUGIN}")
}

/// The plugin copied in when its bytes differ; `Ok(true)`: copied.
fn put_plugin(run_dir: &Path, plugin: &Path, made: &mut Manifest) -> Result<bool, String> {
    let bytes = std::fs::read(plugin).map_err(|e| format!("{}: {e}", plugin.display()))?;
    let rel = plugin_rel();
    let same = std::fs::read(run_dir.join(&rel)).is_ok_and(|b| b == bytes);
    if same {
        made.files.insert(rel);
        return Ok(false);
    }
    write_file(run_dir, &rel, &bytes, made)?;
    Ok(true)
}

/// At every start (`play.rs`), and after an install: the Story characters plugin into
/// `menyooStuff\plugins\` when Menyoo is installed by Mangrove and the plugin's bytes changed.
/// The line for the log, or None when Menyoo is not installed.
pub fn sync_plugin(run_dir: &Path, plugin: Option<&Path>) -> Option<String> {
    if !installed(run_dir) {
        return None;
    }
    let v = version(run_dir).unwrap_or_else(|| "?".to_owned());
    if !ours(run_dir) {
        return Some(format!("Menyoo DX12 {v}: installed by something else than Mangrove; the Story characters plugin is not copied"));
    }
    let Some(p) = plugin.filter(|p| p.is_file()) else {
        return Some(format!("Menyoo DX12 {v}: the Story characters plugin ({PLUGIN}) is not in this package"));
    };
    let mut made = Manifest::read(run_dir);
    let said = match put_plugin(run_dir, p, &mut made) {
        Ok(true) => "Story characters plugin copied into menyooStuff\\plugins",
        Ok(false) => "Story characters plugin up to date",
        Err(e) => return Some(format!("Menyoo DX12 {v}: the Story characters plugin was not copied ({e})")),
    };
    let _ = write_atomic(&run_dir.join(MANIFEST), made.text().as_bytes());
    Some(format!("Menyoo DX12 {v}: {said}"))
}

/// Where this package keeps the plugin: `bin\menyoo\` of the package, else beside the program (a
/// build's own folder).
pub fn plugin_in_package(root: &Path, exe_dir: &Path) -> Option<PathBuf> {
    [root.join("bin").join("menyoo").join(PLUGIN), exe_dir.join(PLUGIN)].into_iter().find(|p| p.is_file())
}

// ------------------------------------------------------------------ remove

/// What a removal did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub files: usize,
    /// Files left in `menyooStuff` that Menyoo made itself (logs, saved outfits).
    pub left: usize,
}

/// Deletes exactly the files the install listed, then the folders it made that are now empty,
/// then the list. Refused for a Menyoo that Mangrove did not install.
pub fn remove(run_dir: &Path) -> Result<Removed, String> {
    if !ours(run_dir) {
        return Err(if installed(run_dir) {
            format!("{} wasn't installed by Mangrove, so Mangrove leaves it alone (Menyoo's own Uninstall-Menyoo.cmd removes it)", dll_path(run_dir).display())
        } else {
            "Menyoo DX12 isn't installed".to_owned()
        });
    }
    let m = Manifest::read(run_dir);
    let mut files = 0;
    for f in &m.files {
        let p = run_dir.join(f);
        match std::fs::remove_file(&p) {
            Ok(()) => files += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e} (is the game running?)", p.display())),
        }
    }
    let _ = std::fs::remove_file(run_dir.join(MANIFEST));
    // The deepest folders first; a folder with anything left in it stays.
    let mut dirs: Vec<&String> = m.dirs.iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.matches('\\').count()));
    for d in dirs {
        let _ = std::fs::remove_dir(run_dir.join(d));
    }
    let left = walk_count(&run_dir.join(STUFF));
    Ok(Removed { files, left })
}

fn walk_count(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten().map(|e| if e.path().is_dir() { walk_count(&e.path()) } else { 1 }).sum()
}

// ------------------------------------------------------------------ the switch

fn options(pkg: &Package) -> Ini {
    Ini::load(&pkg.options_ini())
}

/// On unless options.ini's switches say `LARP_MENYOO=0` (or `off`).
pub fn enabled(pkg: &Package) -> bool {
    let sw = Switches::parse(&options(pkg).get("switches").unwrap_or_default());
    !crate::menyoo::switched_off(sw.get(SWITCH))
}

/// Turns it on (the switch taken out) or off (`LARP_MENYOO=0`), read at the next start.
pub fn set_enabled(pkg: &Package, on: bool) -> Result<(), String> {
    let mut ini = options(pkg);
    let mut sw = Switches::parse(&ini.get("switches").unwrap_or_default());
    sw.set(SWITCH, if on { None } else { Some("0") });
    ini.set(None, "switches", &sw.text());
    ini.save()
}

/// The Mods page's and the log's one line on it.
pub fn state_line(pkg: &Package) -> String {
    let Some(run) = pkg.run_dir() else { return format!("{NAME}: the game's folder is not set") };
    if !installed(&run) {
        return format!("{NAME}: not installed");
    }
    format!("{NAME} {}: installed, {}", version(&run).unwrap_or_else(|| "?".to_owned()), if enabled(pkg) { "on" } else { "off (LARP_MENYOO=0)" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::launcher::zip::Writer;
    use crate::ui_logic::temp;

    const LATEST: &str = r#"{"tag_name":"v4.3.1","html_url":"https://github.com/joeplenty/menyoo-dx12/releases/tag/v4.3.1","assets":[{"name":"Menyoo-DX12-v4.3.1-Windows-x64.zip","size":22446080,"browser_download_url":"https://github.com/joeplenty/menyoo-dx12/releases/download/v4.3.1/Menyoo-DX12-v4.3.1-Windows-x64.zip"}]}"#;

    #[test]
    fn the_latest_release_is_pinned_to_the_repository() {
        let l = parse_latest(LATEST).unwrap();
        assert_eq!((l.tag.as_str(), l.size), ("v4.3.1", 22446080));
        assert!(l.url.starts_with("https://github.com/joeplenty/menyoo-dx12/releases/download/v4.3.1/"));
        for bad in [
            LATEST.replace("https://github.com/joeplenty", "https://evil.example/joeplenty"),
            LATEST.replace("releases/download/v4.3.1/", "releases/download/v4.1.1/"),
            LATEST.replace("https://", "http://"),
        ] {
            assert!(parse_latest(&bad).unwrap_err().contains("not one of"), "{bad}");
        }
        assert!(parse_latest(&LATEST.replace("Windows-x64.zip\",\"size", "Windows-x64.exe\",\"size")).unwrap_err().contains("has no"));
        assert!(parse_latest(&LATEST.replace("\"v4.3.1\",\"html", "\"..\\\\x\",\"html")).is_err());
        assert!(parse_latest(r#"{"message":"API rate limit exceeded for 1.2.3.4"}"#).unwrap_err().contains("stopped answering"));
        assert!(is_release_zip("Menyoo-DX12-v10.0.21-Windows-x64.zip") && !is_release_zip("Menyoo-DX12-v4.1-Windows-x64.zip"));
        assert!(newer("v4.3.1", "v4.1.1") && newer("v4.10.0", "v4.9.9") && !newer("v4.3.1", "v4.3.1"));
    }

    /// A made-up release of the documented layout (no real Menyoo file anywhere): a top folder,
    /// dxgi.dll and bins\<mode>\dxgi.dll, menyooStuff\ with languages and names, config\, scripts.
    fn fake_release(dir: &Path, top: &str) -> PathBuf {
        let mut w = Writer::new();
        let core = |tag: u8| {
            let mut b = vec![tag; MIN_DLL + 10];
            b[0] = b'M';
            b[1] = b'Z';
            b
        };
        w.add(&format!("{top}dxgi.dll"), &core(1));
        w.add(&format!("{top}bins/trainer/dxgi.dll"), &core(2));
        w.add(&format!("{top}bins/online/dxgi.dll"), &core(3));
        w.add(&format!("{top}Install-Menyoo.cmd"), b"@echo off\r\n");
        w.add(&format!("{top}scripts/install.ps1"), b"# no\r\n");
        w.add(&format!("{top}menyooStuff/languages/en-US.json"), b"{}");
        w.add(&format!("{top}menyooStuff/names.json"), b"{\"peds\":[]}");
        w.add(&format!("{top}menyooStuff/Cards/a.png"), b"png");
        w.add(&format!("{top}config/menyooConfig.example.ini"), b"[settings]\r\nopen_key = 118\r\n");
        w.add(&format!("{top}config/keybinds.example.ini"), b"; F7 is protected\r\n");
        w.add(&format!("{top}config/languages/en-US.json"), b"{\"old\":1}");
        w.add(&format!("{top}config/languages/fr-FR.json"), b"{}");
        let z = dir.join("Menyoo-DX12-v4.3.1-Windows-x64.zip");
        w.finish(&z).unwrap();
        z
    }

    #[test]
    fn the_single_role_mods_folder_build_is_taken_when_there() {
        let d = temp("menyoo-asi");
        let mut w = Writer::new();
        let core = |tag: u8| {
            let mut b = vec![tag; MIN_DLL + 10];
            b[..2].copy_from_slice(b"MZ");
            b
        };
        w.add("dxgi.dll", &core(1));
        w.add("bins/trainer/dxgi.dll", &core(2));
        w.add("bins/trainer/MenyooDX12.dll", &core(4));
        w.add("config/menyooConfig.example.ini", b"[settings]\r\n");
        let z = d.join("Menyoo-DX12-v4.3.2-Windows-x64.zip");
        w.finish(&z).unwrap();
        let p = plan(&Archive::open(&z).unwrap()).unwrap();
        assert_eq!((p.files[0].0.as_str(), p.files[0].1[2]), (DLL, 4));
    }

    #[test]
    fn install_update_and_remove_touch_exactly_their_own_files() {
        let d = temp("menyoo-install");
        let z = fake_release(&d, "Menyoo-DX12-v4.3.1/");
        let run = d.join("mangrove-run");
        std::fs::create_dir_all(&run).unwrap();
        // the game's own files in the run folder stay
        std::fs::write(run.join("mangrove-game.exe"), b"game").unwrap();
        let plugin = d.join(PLUGIN);
        std::fs::write(&plugin, b"MZ plugin 1").unwrap();
        assert!(!installed(&run) && remove(&run).is_err());

        let done = install_zip(&z, &run, "v4.3.1", Some(&plugin)).unwrap();
        assert_eq!(done.kept, 0);
        assert!(installed(&run) && ours(&run));
        assert_eq!(std::fs::read(dll_path(&run)).unwrap()[2], 2, "the trainer build of the core");
        assert!(!run.join("dxgi.dll").exists() && !run.join("version.dll").exists(), "no proxy");
        let stuff = run.join("menyooStuff");
        assert_eq!(std::fs::read_to_string(stuff.join("install_mode.txt")).unwrap().trim(), "trainer");
        assert_eq!(version(&run).as_deref(), Some("v4.3.1"));
        assert_eq!(std::fs::read(stuff.join("languages").join("en-US.json")).unwrap(), b"{}", "menyooStuff's own wins over config's");
        assert!(stuff.join("languages").join("fr-FR.json").is_file() && stuff.join("Cards").join("a.png").is_file());
        assert!(stuff.join("menyooConfig.ini").is_file() && stuff.join("keybinds.example.ini").is_file());
        assert_eq!(std::fs::read(stuff.join("plugins").join(PLUGIN)).unwrap(), b"MZ plugin 1");
        assert!(stuff.join("Outfits").is_dir());
        assert!(!run.join("Install-Menyoo.cmd").exists() && !run.join("scripts").exists() && !run.join("bins").exists());

        // the player plays: Menyoo saves an outfit and changes its settings
        std::fs::write(stuff.join("Outfits").join("mine.json"), b"{}").unwrap();
        std::fs::write(stuff.join("menyooConfig.ini"), b"[settings]\r\nopen_key = F8\r\n").unwrap();
        // the next start: the plugin changed
        std::fs::write(&plugin, b"MZ plugin 2").unwrap();
        assert!(sync_plugin(&run, Some(&plugin)).unwrap().contains("copied"));
        assert!(sync_plugin(&run, Some(&plugin)).unwrap().contains("up to date"));
        assert_eq!(std::fs::read(stuff.join("plugins").join(PLUGIN)).unwrap(), b"MZ plugin 2");

        // update: the player's settings stay
        let again = install_zip(&z, &run, "v4.3.2", Some(&plugin)).unwrap();
        assert_eq!(again.kept, 1);
        assert_eq!(std::fs::read_to_string(stuff.join("menyooConfig.ini")).unwrap(), "[settings]\r\nopen_key = F8\r\n");
        assert_eq!(version(&run).as_deref(), Some("v4.3.2"));

        // the switch, in options.ini's switches
        std::fs::write(d.join("options.ini"), "; mine\nswitches = LARP_X=1\n").unwrap();
        let pkg = Package::with(&d, Some(&d), &d.join("data"));
        assert!(enabled(&pkg));
        set_enabled(&pkg, false).unwrap();
        assert!(!enabled(&pkg));
        assert!(std::fs::read_to_string(d.join("options.ini")).unwrap().contains("LARP_MENYOO=0"));
        assert!(state_line(&pkg).contains("off"));
        set_enabled(&pkg, true).unwrap();
        assert!(enabled(&pkg) && std::fs::read_to_string(d.join("options.ini")).unwrap().contains("LARP_X=1"));

        // remove: exactly what was put there; Menyoo's own outfit stays, the game's files stay
        let r = remove(&run).unwrap();
        assert!(r.files > 5);
        assert_eq!(r.left, 1, "the saved outfit");
        assert!(!installed(&run) && !ours(&run));
        assert!(stuff.join("Outfits").join("mine.json").is_file());
        assert!(!stuff.join("languages").exists() && !stuff.join("plugins").exists() && !run.join("mods").exists());
        assert!(run.join("mangrove-game.exe").is_file());
        assert!(sync_plugin(&run, Some(&plugin)).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_zip_that_is_not_a_release_or_a_menyoo_of_someone_else_is_refused() {
        let d = temp("menyoo-refuse");
        let run = d.join("run");
        // no dxgi.dll
        let mut w = Writer::new();
        w.add("menyooStuff/languages/en-US.json", b"{}");
        let z = d.join("a.zip");
        w.finish(&z).unwrap();
        assert!(install_zip(&z, &run, "v1.0.0", None).unwrap_err().contains("no dxgi.dll"));
        // a dll too small
        let mut w = Writer::new();
        w.add("dxgi.dll", b"MZ tiny");
        w.add("config/menyooConfig.example.ini", b"x");
        w.finish(&z).unwrap();
        assert!(install_zip(&z, &run, "v1.0.0", None).unwrap_err().contains("not a whole"));
        // a place outside menyooStuff
        let z2 = fake_release(&d, "");
        let a = Archive::open(&z2).unwrap();
        assert!(plan(&a).is_ok());
        assert!(!safe_rel("..\\x") && !safe_rel("a\\..\\b") && !safe_rel("C:x") && !safe_rel("\\x") && safe_rel("menyooStuff\\a b\\c.json"));
        // a Menyoo already there that Mangrove didn't install
        std::fs::create_dir_all(run.join("mods")).unwrap();
        std::fs::write(dll_path(&run), b"MZ theirs").unwrap();
        assert!(install_zip(&z2, &run, "v4.3.1", None).unwrap_err().contains("left alone"));
        assert!(remove(&run).unwrap_err().contains("leaves it alone"));
        assert_eq!(std::fs::read(dll_path(&run)).unwrap(), b"MZ theirs");
        let _ = std::fs::remove_dir_all(&d);
    }
}
