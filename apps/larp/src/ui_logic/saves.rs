// Ported from Ignition's Saves.cs, (c) 2026 zro, MIT License
//! Saves.cs: the list of saves with what the game wrote in them (mission, progress, autosave), and
//! the actions on one: rename, mark newest, export, copy in from another place, delete to the
//! Recycle Bin, backup, restore and import. The file work is `launcher::saves` (versions kept, a
//! new version above the old one, staging beside, zip names checked, a safety backup before a
//! restore or import); this adds the header reading and the places other programs keep saves.
//!
//! Not ported: the mission pictures Ignition downloads from its own repository (no download here);
//! the table that names a mission's picture file is kept as data ([`MISSION_THUMB_RULES`]) for
//! art a package carries.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::play::launcher::saves as base;

#[allow(unused_imports)]
pub use base::{Packed, ago, backups, import, restore, safe_join, safety_backup, size_text, stamp, would_replace};

use super::Package;

/// A save with what its data files say (Ignition's `SaveInfo`).
#[derive(Clone, Debug)]
pub struct SaveInfo {
    pub save: base::Save,
    /// The mission the game's header names (None when it has no header).
    pub mission: Option<String>,
    /// The progress in percent (-1 when unknown).
    pub percent: i32,
    pub is_autosave: bool,
}

impl SaveInfo {
    /// What the list shows: the name the user or the game gave, else the header's mission, else
    /// the slot's name.
    pub fn title(&self) -> String {
        let t = self.save.title();
        let slot = t == self.save.name;
        if slot && let Some(m) = self.mission.as_ref().filter(|m| !m.trim().is_empty()) {
            return m.clone();
        }
        t.to_owned()
    }
    pub fn folder_name(&self) -> String {
        self.save.folder_name()
    }
    pub fn modified(&self) -> SystemTime {
        self.save.modified
    }
}

fn decode_utf16_z(b: &[u8], offset: usize, length: usize) -> String {
    let mut s = String::new();
    let mut i = offset;
    while i + 1 < length.min(b.len()) {
        let ch = u16::from(b[i]) | (u16::from(b[i + 1]) << 8);
        if ch == 0 {
            break;
        }
        if (0x20..0x7F).contains(&ch) {
            s.push(char::from(ch as u8));
        }
        i += 2;
    }
    s.trim().to_owned()
}

/// The mission, progress and autosave flag the header of a data file gives: the Xbox save header
/// (first four bytes 6, 0, 0, 0; progress a 16-bit word at 26; the mission as UTF-16 at 36) or the
/// ASAV container (the magic, the mission at 0x28, a float percent at 0x158).
pub fn read_header(buf: &[u8]) -> Option<(Option<String>, i32)> {
    if buf.len() >= 40 && buf[..4] == [6, 0, 0, 0] {
        let word = u32::from(buf[26]) | (u32::from(buf[27]) << 8);
        let mut p = (f64::from(word) / 65535.0 * 100.0 + 0.5) as i32;
        if buf[27] == 0xFF || p > 100 {
            p = 100;
        }
        let t = decode_utf16_z(buf, 36, buf.len());
        return (!t.is_empty()).then_some((Some(t), p));
    }
    if buf.len() >= 0x160 && &buf[..4] == b"ASAV" {
        let t = decode_utf16_z(buf, 0x28, buf.len());
        let raw = f32::from_le_bytes(buf[0x158..0x15C].try_into().ok()?);
        let p = if raw.is_finite() && (0.0..=100.0).contains(&raw) { raw.round() as i32 } else { -1 };
        return Some(((!t.is_empty()).then_some(t), p));
    }
    None
}

fn is_slot(name: &str) -> bool {
    name.len() > 4 && name[..4].eq_ignore_ascii_case("SARC") && name[4..].bytes().all(|b| b.is_ascii_digit())
}

/// Reads the header of a save's smallest data files (the header files are a few hundred bytes).
fn info_of(save: base::Save) -> SaveInfo {
    let mut files: Vec<(u64, PathBuf)> = (0..save.blobs.len()).map(|i| save.version.join(i.to_string())).map(|p| (std::fs::metadata(&p).map_or(u64::MAX, |m| m.len()), p)).collect();
    files.sort();
    let (mut mission, mut percent) = (None, -1);
    for (_, f) in files {
        let mut buf = vec![0u8; 512];
        let got = std::fs::File::open(&f).and_then(|mut h| std::io::Read::read(&mut h, &mut buf)).unwrap_or(0);
        if let Some((m, p)) = read_header(&buf[..got]) {
            if m.is_some() {
                mission = m;
            }
            if p >= 0 {
                percent = p;
            }
            if buf[..4] == [6, 0, 0, 0] {
                break;
            }
        }
    }
    // As Ignition: a header counts for a slot-named save, or one with progress.
    if !is_slot(&save.name) && percent <= 0 {
        mission = None;
        percent = -1;
    }
    let is_autosave = mission.as_ref().is_some_and(|m| m.to_ascii_lowercase().contains("autosave"));
    SaveInfo { save, mission, percent, is_autosave }
}

/// Every save under a folder, newest first.
pub fn find_in(dir: &Path) -> Vec<SaveInfo> {
    base::find(dir).into_iter().map(info_of).collect()
}

/// Every save of this package, newest first (Ignition's `Saves.Find(pkg)`).
pub fn find(pkg: &Package) -> Vec<SaveInfo> {
    find_in(&pkg.saves_dir())
}

/// The folder name the game gives the save called `name`: every byte but letters, digits, `-` and
/// `_` written `%XX`, cut to 100 characters, then `~` and the name's 64-bit FNV-1a hash.
pub fn folder_name_of(name: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut readable = String::new();
    for b in name.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            readable.push(char::from(b));
        } else {
            readable.push_str(&format!("%{b:02X}"));
        }
    }
    readable.truncate(100);
    format!("{readable}~{h:016x}")
}

/// A save with another name in the game's list: a new version with the same data files.
pub fn rename(s: &SaveInfo, display: &str) -> Result<(), String> {
    base::rename(&s.save, display)
}

/// Puts the save first in the game's list (its manifest's time becomes now).
pub fn mark_newest(s: &SaveInfo) -> Result<(), String> {
    let f = std::fs::OpenOptions::new().write(true).open(s.save.version.join("manifest")).map_err(|e| e.to_string())?;
    f.set_modified(SystemTime::now()).map_err(|e| e.to_string())
}

/// One save's current version in a zip.
pub fn export(s: &SaveInfo, zip: &Path) -> Result<(), String> {
    base::export(&s.save, zip)
}

/// Every save of this package in a zip; the number of saves.
pub fn backup(pkg: &Package, zip: &Path) -> Result<usize, String> {
    base::backup(&pkg.saves_dir(), zip)
}

// ------------------------------------------------------------------ other places

/// A folder that holds saves another program made.
#[derive(Clone, Debug)]
pub struct Place {
    pub name: String,
    pub dir: PathBuf,
    pub saves: Vec<SaveInfo>,
}

fn full(p: &Path) -> String {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned()).to_string_lossy().trim_end_matches('\\').to_ascii_lowercase()
}

/// Whether two folders are the same one.
pub fn same(a: &Path, b: &Path) -> bool {
    full(a) == full(b)
}

/// The places other programs keep saves that hold any and are not this package's own: this
/// program's older home (`%LOCALAPPDATA%\larp\data`), a `LARP_DATA_DIR` set in Windows, the other
/// installs the carry list knows, and any folder with larp in its name in `%APPDATA%` or
/// `%LOCALAPPDATA%` (a fork keeps its saves in a folder of its own).
pub fn other_places(pkg: &Package) -> Vec<Place> {
    let mut places = Vec::new();
    let mut seen = vec![full(&pkg.data)];
    let mut add = |name: String, dir: PathBuf| {
        if dir.as_os_str().is_empty() || seen.contains(&full(&dir)) {
            return;
        }
        seen.push(full(&dir));
        let saves = find_in(&dir);
        if !saves.is_empty() {
            places.push(Place { name, dir, saves });
        }
    };
    let local = super::local_app_data();
    add("larp's own folder".to_owned(), local.join("larp").join("data"));
    if let Ok(d) = std::env::var("LARP_DATA_DIR") {
        add("LARP_DATA_DIR".to_owned(), PathBuf::from(d));
    }
    for other in super::carry::others(&pkg.root) {
        add(format!("Mangrove: {}", other.display()), other.join("data"));
    }
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
    for root in [roaming, local] {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("larp"))).collect();
        dirs.sort();
        for d in dirs {
            let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            add(name, d.join("data"));
        }
    }
    places
}

/// The saves in a folder picked by hand: another program's folder (its `data` folder when that has
/// saves) or the folder the saves are in; None when it holds none.
pub fn place_in(folder: &Path) -> Option<Place> {
    let data = folder.join("data");
    let mut dir = data.clone();
    let mut saves = if data.is_dir() { find_in(&data) } else { Vec::new() };
    if saves.is_empty() {
        dir = folder.to_owned();
        saves = find_in(folder);
    }
    (!saves.is_empty()).then(|| Place { name: folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), dir, saves })
}

/// Where a save from elsewhere goes in this package: the same place under data\ (from the
/// title's folder on: `<title>\saves\<user>\<configuration>`), else the folder this package's
/// saves are in, else None.
pub fn destination(pkg: &Package, s: &SaveInfo) -> Option<PathBuf> {
    let parent = s.save.folder.parent()?;
    let parts: Vec<_> = parent.components().collect();
    let at = parts.iter().rposition(|c| c.as_os_str().eq_ignore_ascii_case("saves"));
    // only plain folder names are carried over: a drive or a root pushed onto the path would replace it
    let plain = |from: usize| parts[from..].iter().all(|c| matches!(c, std::path::Component::Normal(_)));
    if let Some(at) = at.filter(|&a| a >= 1 && plain(a - 1)) {
        let mut d = pkg.data.clone();
        for c in &parts[at - 1..] {
            d.push(c.as_os_str());
        }
        return Some(d);
    }
    home(pkg)
}

/// The folder this package's saves are in (the parent of the first save's folder), else None.
pub fn home(pkg: &Package) -> Option<PathBuf> {
    find(pkg).first().and_then(|s| s.save.folder.parent().map(Path::to_owned))
}

fn highest_version(folder: &Path) -> u32 {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            n.strip_prefix('v').map(|r| r.trim_end_matches(".new")).and_then(|r| r.parse::<u32>().ok())
        })
        .max()
        .unwrap_or(0)
}

/// Copies a save (its current version) into `dest`, as a new version above any save of the same
/// name there (so the old one stays and the game's list shows the new one). Written whole beside
/// first, then renamed in. The save it was copied from stays.
pub fn copy_in(s: &SaveInfo, dest: &Path) -> Result<(), String> {
    if (0..s.save.blobs.len()).any(|i| !s.save.version.join(i.to_string()).is_file()) {
        return Err("Some of the save's data files are missing.".to_owned());
    }
    let target = dest.join(s.folder_name());
    std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
    let n = highest_version(&target) + 1;
    let (staged, done) = (target.join(format!("v{n}.new")), target.join(format!("v{n}")));
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        for i in 0..s.save.blobs.len() {
            std::fs::copy(s.save.version.join(i.to_string()), staged.join(i.to_string())).map_err(|e| e.to_string())?;
        }
        let manifest = staged.join("manifest");
        std::fs::copy(s.save.version.join("manifest"), &manifest).map_err(|e| e.to_string())?;
        // When it was saved stays as it was.
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&manifest) {
            let _ = f.set_modified(s.save.modified);
        }
        std::fs::rename(&staged, &done).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staged);
    }
    result
}

/// Sends the save's folder to the Recycle Bin (no permanent deletion; the player can bring it
/// back from there).
pub fn delete(s: &SaveInfo) -> Result<(), String> {
    recycle(&s.save.folder)
}

/// Sends a file or folder to the Recycle Bin.
pub fn recycle(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
    // The path ends in two NULs.
    let mut from: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        // FOF_WANTNUKEWARNING: where the Recycle Bin cannot take it (too large, a drive without one) Windows
        // asks before deleting it for good instead of doing so silently
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: a valid operation record whose path text lives through the call.
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc == 0 && op.fAnyOperationsAborted == 0 { Ok(()) } else { Err(format!("{} could not be moved to the Recycle Bin (error {rc}).", path.display())) }
}

/// The first picture kept inside the save (a JPEG or PNG among its data files): its bytes.
pub fn picture(s: &SaveInfo) -> Option<Vec<u8>> {
    let mut files: Vec<(u64, PathBuf)> = (0..s.save.blobs.len()).map(|i| s.save.version.join(i.to_string())).map(|p| (std::fs::metadata(&p).map_or(u64::MAX, |m| m.len()), p)).collect();
    files.sort();
    for (_, f) in files {
        let Ok(bytes) = std::fs::read(&f) else { continue };
        let bytes = &bytes[..bytes.len().min(16 << 20)];
        if let Some(img) = image_in(bytes) {
            return Some(img);
        }
    }
    None
}

/// A JPEG (FF D8 FF ... FF D9) or PNG (signature ... IEND) inside the bytes.
pub fn image_in(b: &[u8]) -> Option<Vec<u8>> {
    let find = |needle: &[u8], from: usize| b.get(from..).and_then(|r| r.windows(needle.len()).position(|w| w == needle)).map(|p| p + from);
    if let Some(s) = find(&[0xFF, 0xD8, 0xFF], 0) {
        let e = find(&[0xFF, 0xD9], s + 3)?;
        return Some(b[s..e + 2].to_vec());
    }
    let sig = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    let s = find(&sig, 0)?;
    let e = find(b"IEND", s)?;
    Some(b[s..(e + 8).min(b.len())].to_vec())
}

/// Mission name (lower case, a part of it) and the picture file of the mission, longest and exact
/// matches first (Saves.cs `MissionThumbRules`). Data only: nothing is downloaded.
pub const MISSION_THUMB_RULES: &[(&str, &str)] = &[
    ("clean up after donnie", "clean-up-donnie.jpg"),
    ("the end of the road", "end-of-the-road.jpg"),
    ("unwanted attention", "unwanted-attention.jpg"),
    ("discharge time", "discharge-time.jpg"),
    ("home sweet home", "home-sweet-home.jpg"),
    ("just a scratch", "just-a-scratch.jpg"),
    ("island dreams", "island-dreams.jpg"),
    ("recalibration", "recalibration.jpg"),
    ("down to earth", "down-to-earth.jpg"),
    ("company cars", "company-cars.jpg"),
    ("gone fishing", "gone-fishing.jpg"),
    ("coming home", "coming-home.jpg"),
    ("clear skies", "clear-skies.jpg"),
    ("day release", "day-release.jpg"),
    ("tourist trap", "tourist-trap.jpg"),
    ("bye bye don", "don-gone.jpg"),
    ("hey arnold", "hey-arnold.jpg"),
    ("jason house", "jason-house.jpg"),
    ("fang shui", "fang-shui.jpg"),
    ("prologue", "prologue.jpg"),
    ("pipework", "pipework.jpg"),
    ("lab fees", "lab-fees.jpg"),
    ("gear up", "gear-up.jpg"),
    ("buck me", "buck-me.jpg"),
    ("swamped", "swamped.jpg"),
    ("don gone", "don-gone.jpg"),
    ("prepare for vice city", "prepare-for-vice-city.jpg"),
    ("behind on payments", "behind-on-payments.jpg"),
    ("painkiller supplier", "painkiller-supplier.jpg"),
    ("chapter 1", "pipework.jpg"),
];

/// The picture file for a save's mission, from its names.
pub fn mission_thumb_file(s: &SaveInfo) -> Option<&'static str> {
    let hay = [s.mission.clone().unwrap_or_default(), s.title(), s.save.display.clone(), s.save.name.clone()].join(" ").to_ascii_lowercase();
    MISSION_THUMB_RULES.iter().find(|(m, _)| hay.contains(m)).map(|(_, f)| *f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::launcher::{saves as lib, zip::Writer};
    use crate::ui_logic::temp;

    fn make_save(dir: &Path, name: &str, display: &str, data: &[u8]) -> PathBuf {
        let folder = dir.join(folder_name_of(name));
        let v = folder.join("v1");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join("0"), data).unwrap();
        std::fs::write(v.join("manifest"), lib::manifest(name, display, &["0".to_owned()])).unwrap();
        folder
    }

    fn asav(mission: &str, pct: f32) -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[..4].copy_from_slice(b"ASAV");
        for (i, c) in mission.encode_utf16().enumerate() {
            b[0x28 + i * 2..0x2A + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        b[0x158..0x15C].copy_from_slice(&pct.to_le_bytes());
        b
    }

    #[test]
    fn the_folder_name_is_the_games() {
        assert_eq!(folder_name_of(""), "~cbf29ce484222325");
        let n = folder_name_of("SARC0001");
        assert!(n.starts_with("SARC0001~") && n.len() == 8 + 1 + 16);
        assert!(folder_name_of("a b").starts_with("a%20b~"));
        assert_eq!(folder_name_of(&"x".repeat(150)).split('~').next().unwrap().len(), 100);
    }

    #[test]
    fn headers_give_mission_and_progress() {
        let (m, p) = read_header(&asav("Pipework", 42.4)).unwrap();
        assert_eq!((m.as_deref(), p), (Some("Pipework"), 42));
        let mut x = vec![0u8; 80];
        x[0] = 6;
        x[26] = 0xFF;
        x[27] = 0xFF;
        for (i, c) in "Gear Up".encode_utf16().enumerate() {
            x[36 + i * 2..38 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        assert_eq!(read_header(&x), Some((Some("Gear Up".to_owned()), 100)));
        assert_eq!(read_header(b"plain"), None);
    }

    #[test]
    fn a_save_lists_renames_copies_and_round_trips_through_a_zip() {
        let root = temp("saves");
        let (a, b) = (root.join("a"), root.join("b"));
        make_save(&a, "SARC0001", "SARC0001", &asav("Autosave: Gear Up", 12.0));
        let found = find_in(&a);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].mission.as_deref(), Some("Autosave: Gear Up"));
        assert!(found[0].is_autosave && found[0].percent == 12);
        assert_eq!(found[0].title(), "Autosave: Gear Up");
        assert_eq!(mission_thumb_file(&found[0]), Some("gear-up.jpg"));
        rename(&found[0], "My save").unwrap();
        let found = find_in(&a);
        assert_eq!(found[0].title(), "My save");
        copy_in(&found[0], &b).unwrap();
        copy_in(&found[0], &b).unwrap();
        let copied = find_in(&b);
        assert_eq!(copied.len(), 1);
        assert!(copied[0].save.version.ends_with("v2"), "the second copy is a new version above the first");
        mark_newest(&found[0]).unwrap();
        // zip: export, then a zip-slip name is refused
        let zip = root.join("one.zip");
        export(&found[0], &zip).unwrap();
        assert!(zip.is_file());
        let mut w = Writer::new();
        w.add("../evil.txt", b"x");
        let bad = root.join("bad.zip");
        w.finish(&bad).unwrap();
        assert!(import(&bad, &root.join("c")).is_err() || !root.join("evil.txt").exists());
        assert!(safe_join(&root, "../x").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_picture_inside_the_data_is_found() {
        let mut d = vec![1u8, 2, 3];
        d.extend([0xFF, 0xD8, 0xFF, 0xE0, 9, 9, 0xFF, 0xD9]);
        assert_eq!(image_in(&d).unwrap(), vec![0xFF, 0xD8, 0xFF, 0xE0, 9, 9, 0xFF, 0xD9]);
        assert!(image_in(&[1, 2, 3]).is_none());
    }
}
