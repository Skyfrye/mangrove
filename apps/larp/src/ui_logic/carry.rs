// Ported from Ignition's Carry.cs, (c) 2026 zro, MIT License
//! Carry.cs: Mangrove's other installs. Every start can note its folder in
//! `%LOCALAPPDATA%\mangrove\installs.txt`, so a new install (a new folder, a new copy of the
//! program) can take the player's options and keys over from the one used before, and the Saves
//! page can find the saves of the others. Installs from before the list existed are looked for
//! near the new one and in Downloads, Desktop and Documents.
//!
//! Where Ignition carried launcher.ini, options.ini and controls.ini, Mangrove carries options.ini
//! and bindings.ini, merged line by line through `launcher::ini` (comments and unknown keys
//! stay). The saves live in `%LOCALAPPDATA%\mangrove\data`, shared by every install, so only a
//! `data` folder an older install kept beside itself is copied, and only when this one has none.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::play::launcher::ini::Ini;

use super::Package;

/// The list file.
pub fn list_file() -> PathBuf {
    super::home().join("installs.txt")
}

fn full(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).map(|c| PathBuf::from(c.to_string_lossy().trim_start_matches(r"\\?\"))).unwrap_or_else(|_| p.to_owned())
}

fn same(a: &Path, b: &Path) -> bool {
    full(a).to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(full(b).to_string_lossy().trim_end_matches('\\'))
}

fn read_list(file: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(file).map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect()).unwrap_or_default()
}

/// Notes this install's folder (moved to the end: the list is oldest first, 30 kept).
pub fn note(root: &Path) {
    note_in(&list_file(), root);
}

pub fn note_in(file: &Path, root: &Path) {
    let mut list: Vec<PathBuf> = read_list(file).into_iter().filter(|r| !same(r, root)).collect();
    list.push(full(root));
    let skip = list.len().saturating_sub(30);
    let text: String = list[skip..].iter().map(|p| format!("{}\r\n", p.display())).collect();
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = crate::play::launcher::ini::write_atomic(file, text.as_bytes());
}

/// An install of Mangrove with the player's options in it.
fn is_install(dir: &Path) -> bool {
    dir.join("options.ini").is_file() && (dir.join("mangrove.exe").is_file() || dir.join("bin").join("mangrove.exe").is_file())
}

fn subs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && !e.path().symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()))
        .map(|e| e.path())
        .collect()
}

fn last_used(dir: &Path) -> SystemTime {
    ["options.ini", "bindings.ini", "mangrove-logs\\play.log"].iter().filter_map(|f| std::fs::metadata(dir.join(f)).and_then(|m| m.modified()).ok()).max().unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The other installs that are still there, the one used last first: those in the list, then ones
/// found near `root` and in Downloads, Desktop and Documents (two folders down).
pub fn others(root: &Path) -> Vec<PathBuf> {
    others_from(root, &list_file(), &search_places(root))
}

fn search_places(root: &Path) -> Vec<PathBuf> {
    let mut places = Vec::new();
    if let Some(up) = full(root).parent() {
        places.push(up.to_owned());
        if let Some(up2) = up.parent() {
            places.push(up2.to_owned());
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        places.push(home.join("Downloads"));
        places.push(home.join("Desktop"));
        places.push(home.join("Documents"));
    }
    places
}

pub fn others_from(root: &Path, list: &Path, places: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for d in read_list(list).into_iter().rev() {
        if !same(&d, root) && !found.iter().any(|f| same(f, &d)) && is_install(&d) {
            found.push(full(&d));
        }
    }
    let mut near: Vec<(PathBuf, SystemTime)> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for p in places {
        if seen.iter().any(|s| same(s, p)) || !p.is_dir() {
            continue;
        }
        seen.push(p.clone());
        let level1 = subs(p);
        let level2: Vec<PathBuf> = level1.iter().flat_map(|d| subs(d)).collect();
        for d in std::iter::once(p.clone()).chain(level1).chain(level2) {
            if !same(&d, root) && is_install(&d) && !found.iter().any(|f| same(f, &d)) && !near.iter().any(|(n, _)| same(n, &d)) {
                near.push((full(&d), last_used(&d)));
            }
        }
    }
    near.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    found.extend(near.into_iter().map(|(d, _)| d));
    found
}

/// Takes the values of `from`'s ini into `into` that `into` lacks or has different (a key the
/// install itself owns is skipped by `skip`); returns whether the file changed.
fn merge(from: &Path, into: &Path, skip: &dyn Fn(&str) -> bool) -> Result<bool, String> {
    if !from.is_file() {
        return Ok(false);
    }
    if !into.is_file() {
        if let Some(d) = into.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        std::fs::copy(from, into).map_err(|e| e.to_string())?;
        return Ok(true);
    }
    let theirs = Ini::load(from);
    let mut mine = Ini::load(into);
    let mut any = false;
    for (k, v) in theirs.entries() {
        if skip(&k) || mine.get_with(&k, true).is_some() {
            continue;
        }
        mine.set(None, &k, &v);
        any = true;
    }
    if any {
        mine.save()?;
    }
    Ok(any)
}

/// options.ini keys that belong to the install itself, not the player.
fn install_key(k: &str) -> bool {
    matches!(k.to_ascii_lowercase().as_str(), "build" | "build_folders")
}

/// For a new install: the options and keys of the install used before, where this one has none of
/// its own yet (a key it already has is kept), and a `data` folder kept beside that install when
/// this one's has no files. Returns that install's folder, or None when there was none to take
/// them from or nothing was taken.
pub fn over(pkg: &Package, log: &mut dyn FnMut(&str)) -> Option<PathBuf> {
    let from = others(&pkg.root).into_iter().next()?;
    over_from(pkg, &from, log)
}

pub fn over_from(pkg: &Package, from: &Path, log: &mut dyn FnMut(&str)) -> Option<PathBuf> {
    let mut any = false;
    match merge(&from.join("options.ini"), &pkg.options_ini(), &install_key) {
        Ok(c) => any |= c,
        Err(e) => log(&format!("carry options.ini: {e}")),
    }
    match merge(&from.join("bindings.ini"), &pkg.bindings_ini(), &|_| false) {
        Ok(c) => any |= c,
        Err(e) => log(&format!("carry bindings.ini: {e}")),
    }
    let (src, to) = (from.join("data"), pkg.root.join("data"));
    let empty = !walkdir::WalkDir::new(&to).into_iter().flatten().any(|e| e.file_type().is_file());
    if empty && src.is_dir() {
        for e in walkdir::WalkDir::new(&src).into_iter().flatten().filter(|e| e.file_type().is_file()) {
            let Ok(rel) = e.path().strip_prefix(&src) else { continue };
            let dest = to.join(rel);
            if let Some(d) = dest.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            match std::fs::copy(e.path(), &dest) {
                Ok(_) => any = true,
                Err(e) => log(&format!("carry data: {e}")),
            }
        }
    }
    log(&if any { format!("options and saves taken over from {}", from.display()) } else { format!("nothing to take over from {}", from.display()) });
    any.then(|| from.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    fn install(dir: &Path, options: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("options.ini"), options).unwrap();
        std::fs::write(dir.join("mangrove.exe"), b"x").unwrap();
    }

    #[test]
    fn the_list_keeps_the_last_30_newest_last() {
        let root = temp("carry-list");
        let file = root.join("installs.txt");
        for i in 0..35 {
            let d = root.join(format!("i{i}"));
            std::fs::create_dir_all(&d).unwrap();
            note_in(&file, &d);
        }
        note_in(&file, &root.join("i3"));
        let list = read_list(&file);
        assert_eq!(list.len(), 30);
        assert!(list.last().unwrap().ends_with("i3"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_new_install_takes_the_options_it_lacks() {
        let root = temp("carry-over");
        let (old, new) = (root.join("old"), root.join("new"));
        install(&old, "; mine\nframe_rate = 90\nbuild = C:\\x\\mangrove.exe\nlight = on\n");
        install(&new, "frame_rate = 60\n");
        std::fs::create_dir_all(old.join("data").join("T")).unwrap();
        std::fs::write(old.join("data").join("T").join("f"), b"s").unwrap();
        let list = root.join("installs.txt");
        note_in(&list, &old);
        let found = others_from(&new, &list, &[]);
        assert_eq!(found.len(), 1);
        let pkg = Package::with(&new, None, &root.join("appdata"));
        let mut lines = Vec::new();
        assert!(over_from(&pkg, &found[0], &mut |l| lines.push(l.to_owned())).is_some());
        let ini = Ini::load(&new.join("options.ini"));
        assert_eq!(ini.get("frame_rate").as_deref(), Some("60"), "what the new install has stays");
        assert_eq!(ini.get("light").as_deref(), Some("on"));
        assert!(ini.get("build").is_none(), "the build is the install's");
        assert!(new.join("data").join("T").join("f").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }
}
