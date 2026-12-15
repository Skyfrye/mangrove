// Ported from Ignition's ReShade.cs, (c) 2026 zro, MIT License
//! ReShade.cs: ReShade (reshade.me, by crosire), effects drawn over the game's picture, ported as
//! Ignition did it, for Mangrove's run folder `<game>\mangrove-run`, where the game's program
//! runs and loads `dxgi.dll` from. OFF BY DEFAULT: nothing here runs, downloads or writes unless
//! a page calls it after the player's click. UNTESTED with Mangrove's own Direct3D 12 layer
//! ([`UNTESTED`]): the page must say so.
//!
//! MANGROVE DOES NOT DOWNLOAD OR LOAD DLLS. Ignition downloaded ReShade's setup from reshade.me and
//! put `ReShade64.dll` next to the game as `dxgi.dll` (a DLL the game then loads), and fetched effect
//! packages from any repository ReShade's list names. Mangrove keeps none of that: [`install`],
//! [`install_package`] and turning ReShade on ([`set_enabled`] with `true`) refuse with [`NO_DLLS`],
//! nothing is looked up on reshade.me or GitHub ([`latest`], [`packages`] read only what is kept here),
//! and a new run folder never gets the DLL ([`carry_over`]). What stays works on a ReShade the player
//! put in `mangrove-run` themselves: its `ReShade.ini` (values and comments kept), the looks (preset
//! files), turning it off (`dxgi.dll` renamed to `dxgi.dll.off`) and uninstalling it (to the Recycle
//! Bin).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::{Package, saves};

pub const SITE: &str = "https://reshade.me";
/// What the page says next to the switch.
pub const UNTESTED: &str = "ReShade has not been tested with Mangrove's Direct3D 12 layer. It is off unless you install it, and removing it puts the game back as it was.";
/// Why ReShade is not installed, turned on or given packages from here.
pub const NO_DLLS: &str = "Mangrove doesn't download or load DLLs, so it doesn't install ReShade, turn it on or download its effects.";

/// The folder ReShade goes in: `<game>\mangrove-run`.
pub fn folder(pkg: &Package) -> Option<PathBuf> {
    pkg.run_dir()
}

fn dll(dir: &Path) -> PathBuf {
    dir.join("dxgi.dll")
}
fn dll_off(dir: &Path) -> PathBuf {
    dir.join("dxgi.dll.off")
}
pub fn ini_path(dir: &Path) -> PathBuf {
    dir.join("ReShade.ini")
}
fn shaders(dir: &Path) -> PathBuf {
    dir.join("reshade-shaders")
}
/// Where ReShade looks for effects: the packages' and the player's own .fx files.
pub fn effects_folder(dir: &Path) -> PathBuf {
    shaders(dir).join("Shaders")
}
fn manifests(dir: &Path) -> PathBuf {
    shaders(dir).join(".mangrove")
}
fn looks_dir(dir: &Path) -> PathBuf {
    dir.join("reshade-presets")
}
fn version_file(dir: &Path) -> PathBuf {
    dir.join("ReShade.version")
}
fn paused_file() -> PathBuf {
    super::home().join("reshade-paused.txt")
}

/// Whether a DLL is ReShade: its file details (UTF-16 text) name it.
pub fn is_reshade(file: &Path) -> bool {
    let Ok(bytes) = std::fs::read(file) else { return false };
    let needle: Vec<u8> = "ReShade".encode_utf16().flat_map(u16::to_le_bytes).collect();
    memchr::memmem::find(&bytes, &needle).is_some()
}

pub fn installed(dir: &Path) -> bool {
    is_reshade(&dll(dir)) || is_reshade(&dll_off(dir))
}
pub fn enabled(dir: &Path) -> bool {
    is_reshade(&dll(dir))
}
/// A dxgi.dll that is not ReShade (another tool's): left alone.
pub fn foreign(dir: &Path) -> bool {
    dll(dir).is_file() && !is_reshade(&dll(dir))
}
/// The version kept when ReShade was installed here.
pub fn installed_version(dir: &Path) -> Option<String> {
    std::fs::read_to_string(version_file(dir)).ok().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
}

/// The newest setup on reshade.me: never looked up (Mangrove doesn't download ReShade, [`NO_DLLS`]).
pub fn latest() -> Result<Option<(String, String)>, String> {
    Ok(None)
}

// ------------------------------------------------------------------ installing

/// Ignition downloaded ReShade's setup here and put `ReShade64.dll` into the folder as dxgi.dll.
/// Mangrove doesn't download or load DLLs: refused, nothing is fetched or written.
pub fn install(_dir: &Path, _version: &str, _url: &str, _progress: &mut dyn FnMut(u64, u64), _cancel: &AtomicBool) -> Result<(), String> {
    Err(NO_DLLS.to_owned())
}

/// `ReShade.ini` as Ignition sets it up: its effects and textures under reshade-shaders\, Home
/// opens its menu, Scroll Lock turns the effects on and off, Print Screen saves a screenshot, only
/// the effects in use are compiled, the controller is left to the game, the tutorial is skipped.
/// An existing file keeps its values; only missing ones are added.
pub fn configure(dir: &Path) -> Result<(), String> {
    let ini = ini_path(dir);
    let default = |section: &str, key: &str, value: &str| -> Result<(), String> {
        if get(&ini, section, key).is_none() { set(&ini, section, key, value) } else { Ok(()) }
    };
    default("GENERAL", "EffectSearchPaths", ".\\reshade-shaders\\Shaders\\**")?;
    default("GENERAL", "TextureSearchPaths", ".\\reshade-shaders\\Textures\\**")?;
    default("GENERAL", "PresetPath", ".\\ReShadePreset.ini")?;
    default("GENERAL", "PerformanceMode", "0")?;
    default("GENERAL", "SkipLoadingDisabledEffects", "1")?;
    default("INPUT", "KeyOverlay", "36,0,0,0")?;
    default("INPUT", "KeyEffects", "145,0,0,0")?;
    default("INPUT", "KeyScreenshot", "44,0,0,0")?;
    default("INPUT", "GamepadNavigation", "0")?;
    default("OVERLAY", "TutorialProgress", "4")?;
    default("OVERLAY", "ShowFPS", "0")?;
    default("SCREENSHOT", "SavePath", &default_screenshots().to_string_lossy())?;
    default("SCREENSHOT", "FileFormat", "1")
}

pub fn default_screenshots() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Pictures").join("Grand Theft Auto VI")
}

/// Turns ReShade off with the mods' master switch (`vise::set_enabled`): a ReShade that is on goes
/// off and is remembered; back on, it comes back.
pub fn pause(dir: &Path, pause: bool) -> Result<(), String> {
    if pause {
        if !enabled(dir) {
            return Ok(());
        }
        set_enabled(dir, false)?;
        std::fs::write(paused_file(), "1").map_err(|e| e.to_string())
    } else {
        // Mangrove doesn't turn a DLL on ([`NO_DLLS`]): ReShade stays off until the player turns it on
        let _ = std::fs::remove_file(paused_file());
        Ok(())
    }
}

/// Whether ReShade is off because the mods' master switch was turned off.
pub fn paused() -> bool {
    std::fs::read_to_string(paused_file()).is_ok_and(|t| t.trim() == "1")
}

/// ReShade turned on or off by hand: no longer waiting for the master switch.
pub fn forget_pause() {
    let _ = std::fs::remove_file(paused_file());
}

/// Off renames `dxgi.dll` to `dxgi.dll.off`; on is refused ([`NO_DLLS`]): Mangrove never makes the game
/// load a DLL.
pub fn set_enabled(dir: &Path, on: bool) -> Result<(), String> {
    let (from, to) = if on { (dll_off(dir), dll(dir)) } else { (dll(dir), dll_off(dir)) };
    if !is_reshade(&from) {
        return Ok(());
    }
    if on {
        return Err(NO_DLLS.to_owned());
    }
    let _ = std::fs::remove_file(&to);
    std::fs::rename(&from, &to).map_err(|e| e.to_string())
}

/// Takes ReShade out of the folder: its DLL, settings, log, effects and looks go to the Recycle Bin.
pub fn uninstall(dir: &Path) -> Result<(), String> {
    for f in [dll(dir), dll_off(dir)] {
        if is_reshade(&f) {
            saves::recycle(&f)?;
        }
    }
    for f in [ini_path(dir), dir.join("ReShadePreset.ini"), dir.join("ReShade.log"), version_file(dir)] {
        if f.is_file() {
            saves::recycle(&f)?;
        }
    }
    for d in [shaders(dir), looks_dir(dir)] {
        if d.is_dir() {
            saves::recycle(&d)?;
        }
    }
    forget_pause();
    Ok(())
}

/// A new run folder takes ReShade's settings, effects and looks from the old one (where it has none of
/// its own), never its DLL ([`NO_DLLS`]).
pub fn carry_over(old: &Path, new: &Path) -> Result<(), String> {
    std::fs::create_dir_all(new).map_err(|e| e.to_string())?;
    for name in ["ReShade.ini", "ReShadePreset.ini", "ReShade.version"] {
        let (from, to) = (old.join(name), new.join(name));
        if from.is_file() && !to.is_file() {
            std::fs::copy(&from, &to).map_err(|e| e.to_string())?;
        }
    }
    for name in ["reshade-shaders", "reshade-presets"] {
        let (from, to) = (old.join(name), new.join(name));
        if from.is_dir() && !to.is_dir() {
            copy_tree(&from, &to)?;
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    for e in walkdir::WalkDir::new(from).into_iter().flatten() {
        let Ok(rel) = e.path().strip_prefix(from) else { continue };
        let dest = to.join(rel);
        if e.file_type().is_dir() {
            std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        } else if e.file_type().is_file() {
            if let Some(d) = dest.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            std::fs::copy(e.path(), &dest).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ ReShade.ini

pub fn get(path: &Path, section: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut current = String::new();
    for raw in text.lines() {
        let t = raw.trim();
        if t.starts_with('[') && t.ends_with(']') {
            current = t[1..t.len() - 1].trim().to_owned();
            continue;
        }
        if let Some((k, v)) = t.split_once('=')
            && !k.trim().is_empty()
            && current.eq_ignore_ascii_case(section)
            && k.trim().eq_ignore_ascii_case(key)
        {
            return Some(v.trim().to_owned());
        }
    }
    None
}

pub fn set(path: &Path, section: &str, key: &str, value: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let line = format!("{key}={value}");
    let head = format!("[{section}]");
    match lines.iter().position(|l| l.trim().eq_ignore_ascii_case(&head)) {
        None => {
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(head);
            lines.push(line);
        }
        Some(start) => {
            let end = lines[start + 1..].iter().position(|l| l.trim_start().starts_with('[')).map_or(lines.len(), |p| start + 1 + p);
            let at = (start + 1..end).find(|&i| lines[i].split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key)));
            match at {
                Some(i) => lines[i] = line,
                None => {
                    let mut last = end;
                    while last > start + 1 && lines[last - 1].trim().is_empty() {
                        last -= 1;
                    }
                    lines.insert(last, line);
                }
            }
        }
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    crate::play::launcher::ini::write_atomic(path, (lines.join("\r\n") + "\r\n").as_bytes()).map_err(|e| e.to_string())
}

/// A key as ReShade.ini keeps it (`36,0,0,0`: the key, then Ctrl, Shift and Alt), as its key code.
pub fn key_of(dir: &Path, name: &str, fallback: u32) -> u32 {
    get(&ini_path(dir), "INPUT", name).and_then(|v| v.split(',').next().and_then(|k| k.trim().parse().ok())).unwrap_or(fallback)
}

pub fn set_key(dir: &Path, name: &str, key: u32) -> Result<(), String> {
    set(&ini_path(dir), "INPUT", name, &format!("{key},0,0,0"))
}

// ------------------------------------------------------------------ effect packages

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffectPackage {
    pub name: String,
    pub description: String,
    pub install_path: String,
    pub texture_install_path: Option<String>,
    pub download_url: String,
    pub repository_url: String,
    pub required: bool,
    pub deny_effect_files: Vec<String>,
}

impl EffectPackage {
    /// The file name its manifest is kept under in reshade-shaders\.mangrove\.
    pub fn key(&self) -> String {
        key_of_name(&self.name)
    }
}

fn key_of_name(name: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

fn inside(rel: &str) -> bool {
    rel.replace('/', "\\").to_ascii_lowercase().starts_with(".\\reshade-shaders\\") && !rel.contains("..")
}

/// ReShade's list of packages, parsed; only those that download over https and install under
/// reshade-shaders\.
pub fn parse_packages(text: &str) -> Vec<EffectPackage> {
    let mut list: Vec<EffectPackage> = Vec::new();
    for raw in text.split('\n') {
        let t = raw.trim();
        if t.starts_with('[') {
            list.push(EffectPackage::default());
            continue;
        }
        let (Some((k, v)), Some(cur)) = (t.split_once('='), list.last_mut()) else { continue };
        let v = v.trim().to_owned();
        match k.trim() {
            "PackageName" => cur.name = v,
            "PackageDescription" => cur.description = v,
            "InstallPath" => cur.install_path = v,
            "TextureInstallPath" => cur.texture_install_path = Some(v),
            "DownloadUrl" => cur.download_url = v,
            "RepositoryUrl" => cur.repository_url = v,
            "Required" => cur.required = v == "1",
            "DenyEffectFiles" => cur.deny_effect_files = v.split(',').map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()).collect(),
            _ => {}
        }
    }
    list.into_iter()
        .filter(|x| !x.name.is_empty() && x.download_url.to_ascii_lowercase().starts_with("https://") && inside(&x.install_path) && x.texture_install_path.as_deref().is_none_or(inside))
        .collect()
}

fn list_cache() -> PathBuf {
    super::home().join("reshade").join("EffectPackages.ini")
}

pub fn has_package_cache() -> bool {
    list_cache().is_file()
}

/// ReShade's list of effect packages as kept here (an older Ignition's copy); never fetched
/// ([`NO_DLLS`]), so `fresh` changes nothing.
pub fn packages(_fresh: bool) -> Result<Vec<EffectPackage>, String> {
    Ok(std::fs::read_to_string(list_cache()).map(|t| parse_packages(&t)).unwrap_or_default())
}

pub const STANDARD: &str = "Standard effects";
pub const SWEETFX: &str = "SweetFX by CeeJay.dk";

pub fn has_package(dir: &Path, name: &str) -> bool {
    manifests(dir).join(format!("{}.txt", key_of_name(name))).is_file()
}

/// Ignition downloaded a package from the repository ReShade's list names. Mangrove doesn't download
/// ReShade's effects ([`NO_DLLS`]): refused, nothing is fetched.
pub fn install_package(_dir: &Path, e: &EffectPackage, _progress: &mut dyn FnMut(u64, u64), _cancel: &AtomicBool) -> Result<(), String> {
    Err(format!("{}: {NO_DLLS}", e.name))
}

pub fn glob_match(pattern: &str, name: &str) -> bool {
    fn m(p: &[u8], n: &[u8]) -> bool {
        match p.split_first() {
            None => n.is_empty(),
            Some((b'*', rest)) => (0..=n.len()).any(|i| m(rest, &n[i..])),
            Some((b'?', rest)) => !n.is_empty() && m(rest, &n[1..]),
            Some((c, rest)) => n.first().is_some_and(|x| x.eq_ignore_ascii_case(c)) && m(rest, &n[1..]),
        }
    }
    m(pattern.as_bytes(), name.as_bytes())
}

/// Takes a package's files out (those another installed package also brought stay).
pub fn remove_package(dir: &Path, name: &str) -> Result<(), String> {
    let manifest = manifests(dir).join(format!("{}.txt", key_of_name(name)));
    let Ok(text) = std::fs::read_to_string(&manifest) else { return Ok(()) };
    let others: Vec<String> = std::fs::read_dir(manifests(dir))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p != &manifest && p.extension().is_some_and(|x| x == "txt"))
        .flat_map(|p| std::fs::read_to_string(p).unwrap_or_default().lines().map(str::to_ascii_lowercase).collect::<Vec<_>>())
        .collect();
    for rel in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if others.contains(&rel.to_ascii_lowercase()) || rel.contains("..") {
            continue;
        }
        let _ = std::fs::remove_file(dir.join(rel));
    }
    std::fs::remove_file(&manifest).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ looks

/// The looks offered: a preset each, written into reshade-presets\ the first time it is picked. All
/// but `none` and `own` use SweetFX's effects; `own` is ReShade's own preset file.
pub const LOOK_IDS: [&str; 5] = ["none", "sharp", "vivid", "cinematic", "own"];

fn look_file(id: &str) -> String {
    format!(".\\reshade-presets\\Mangrove-{id}.ini")
}

pub fn look_needs_sweetfx(id: &str) -> bool {
    matches!(id, "sharp" | "vivid" | "cinematic")
}

/// The look ReShade.ini points at: one of ours, or `own` for any other preset.
pub fn current_look(dir: &Path) -> &'static str {
    let path = get(&ini_path(dir), "GENERAL", "PresetPath").unwrap_or_default();
    LOOK_IDS.iter().copied().find(|id| *id != "own" && path.eq_ignore_ascii_case(&look_file(id))).unwrap_or("own")
}

pub fn set_look(dir: &Path, id: &str) -> Result<(), String> {
    if !LOOK_IDS.contains(&id) {
        return Err(format!("no look {id}"));
    }
    if id == "own" {
        return set(&ini_path(dir), "GENERAL", "PresetPath", ".\\ReShadePreset.ini");
    }
    let file = dir.join(look_file(id).trim_start_matches(".\\"));
    if !file.is_file() {
        std::fs::create_dir_all(looks_dir(dir)).map_err(|e| e.to_string())?;
        std::fs::write(&file, look_text(id)).map_err(|e| e.to_string())?;
    }
    set(&ini_path(dir), "GENERAL", "PresetPath", &look_file(id))
}

fn look_text(id: &str) -> &'static str {
    match id {
        "sharp" => "Techniques=ContrastAdaptiveSharpen@CAS.fx\r\nTechniqueSorting=ContrastAdaptiveSharpen@CAS.fx\r\n\r\n[CAS.fx]\r\nContrast=0.000000\r\nSharpening=0.600000\r\n",
        "vivid" => "Techniques=Vibrance@Vibrance.fx,Curves@Curves.fx,ContrastAdaptiveSharpen@CAS.fx\r\nTechniqueSorting=Vibrance@Vibrance.fx,Curves@Curves.fx,ContrastAdaptiveSharpen@CAS.fx\r\n\r\n[CAS.fx]\r\nContrast=0.000000\r\nSharpening=0.400000\r\n\r\n[Curves.fx]\r\nContrast=0.150000\r\nFormula=4\r\nMode=0\r\n\r\n[Vibrance.fx]\r\nVibrance=0.250000\r\nVibranceRGBBalance=1.000000,1.000000,1.000000\r\nVibrance_Luma=0\r\n",
        "cinematic" => "Techniques=Tonemap@Tonemap.fx,Curves@Curves.fx,Vignette@Vignette.fx,FilmGrain@FilmGrain.fx\r\nTechniqueSorting=Tonemap@Tonemap.fx,Curves@Curves.fx,Vignette@Vignette.fx,FilmGrain@FilmGrain.fx\r\n\r\n[Curves.fx]\r\nContrast=0.250000\r\nFormula=4\r\nMode=0\r\n\r\n[FilmGrain.fx]\r\nIntensity=0.150000\r\nMean=0.500000\r\nSignalToNoiseRatio=6\r\nVariance=0.400000\r\n\r\n[Tonemap.fx]\r\nBleach=0.100000\r\nDefog=0.000000\r\nExposure=0.000000\r\nFogColor=0.000000,0.000000,1.000000\r\nGamma=1.000000\r\nSaturation=-0.100000\r\n\r\n[Vignette.fx]\r\nAmount=-0.500000\r\nCenter=0.500000,0.500000\r\nRadius=1.600000\r\nRatio=1.000000\r\nSlope=2\r\nType=0\r\n",
        _ => "Techniques=\r\nTechniqueSorting=\r\n",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn no_dll_is_ever_downloaded_written_or_turned_on() {
        let dir = temp("reshade-nodll");
        let r = install(&dir, "6.1.0", "https://reshade.me/downloads/ReShade_Setup_6.1.0.exe", &mut |_, _| {}, &AtomicBool::new(false));
        assert_eq!(r.unwrap_err(), NO_DLLS);
        assert!(!dll(&dir).exists() && !dll_off(&dir).exists());
        assert_eq!(latest(), Ok(None));
        let pk = EffectPackage { name: "SweetFX by CeeJay.dk".into(), download_url: "https://example.com/a.zip".into(), install_path: ".\\reshade-shaders\\Shaders".into(), ..Default::default() };
        assert!(install_package(&dir, &pk, &mut |_, _| {}, &AtomicBool::new(false)).is_err());
        // a ReShade the player put there: it can be turned off and stays off; it is never turned on
        let mut real = b"MZ....".to_vec();
        real.extend("ProductName ReShade".encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(dll(&dir), &real).unwrap();
        assert!(enabled(&dir) && installed(&dir) && !foreign(&dir));
        set_enabled(&dir, false).unwrap();
        assert!(!enabled(&dir) && dll_off(&dir).is_file());
        assert_eq!(set_enabled(&dir, true).unwrap_err(), NO_DLLS);
        assert!(!enabled(&dir) && dll_off(&dir).is_file());
        // a new run folder gets the settings, never the DLL
        std::fs::write(ini_path(&dir), "[GENERAL]\r\n").unwrap();
        let new = temp("reshade-nodll-new");
        carry_over(&dir, &new).unwrap();
        assert!(ini_path(&new).is_file() && !dll(&new).exists() && !dll_off(&new).exists());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&new);
    }

    #[test]
    fn a_foreign_dxgi_is_left_alone() {
        let dir = temp("reshade-foreign");
        std::fs::write(dll(&dir), b"MZ some other tool").unwrap();
        assert!(foreign(&dir) && !installed(&dir));
        assert!(install(&dir, "6.1.0", "https://reshade.me/downloads/ReShade_Setup_6.1.0.exe", &mut |_, _| {}, &AtomicBool::new(false)).is_err());
        assert_eq!(std::fs::read(dll(&dir)).unwrap(), b"MZ some other tool");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_lists_are_pinned() {
        let list = "[a]\nPackageName=Standard effects\nInstallPath=.\\reshade-shaders\\Shaders\nTextureInstallPath=.\\reshade-shaders\\Textures\nDownloadUrl=https://x.y/a.zip\nDenyEffectFiles=Depth*.fx\n[b]\nPackageName=Bad\nInstallPath=..\\evil\nDownloadUrl=https://x.y/b.zip\n[c]\nPackageName=Plain http\nInstallPath=.\\reshade-shaders\\Shaders\nDownloadUrl=http://x.y/c.zip\n";
        let p = parse_packages(list);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].key().as_str(), p[0].deny_effect_files.clone()), ("Standard-effects", vec!["Depth*.fx".to_owned()]));
        assert!(glob_match("Depth*.fx", "DepthHaze.fx") && !glob_match("Depth*.fx", "Other.fx"));
    }

    #[test]
    fn the_ini_keeps_what_is_there_and_looks_are_written_once() {
        let dir = temp("reshade-ini");
        set(&ini_path(&dir), "INPUT", "KeyOverlay", "35,0,0,0").unwrap();
        configure(&dir).unwrap();
        assert_eq!(get(&ini_path(&dir), "INPUT", "KeyOverlay").as_deref(), Some("35,0,0,0"), "a value that is there stays");
        assert_eq!(key_of(&dir, "KeyEffects", 0), 145);
        set_key(&dir, "KeyEffects", 123).unwrap();
        assert_eq!(key_of(&dir, "KeyEffects", 0), 123);
        assert_eq!(current_look(&dir), "own");
        set_look(&dir, "vivid").unwrap();
        assert_eq!(current_look(&dir), "vivid");
        assert!(dir.join("reshade-presets").join("Mangrove-vivid.ini").is_file());
        assert!(set_look(&dir, "../x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
