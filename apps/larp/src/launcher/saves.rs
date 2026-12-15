//! The game's saves as the layer keeps them (`larp-hle` `xgamesave.rs`): under
//! `<data>\<title id>\saves\<user>\<configuration>\` one folder per save (`<name>~<hash>`), holding
//! numbered versions (`v1`, `v2`, ...; the highest is the save). A version's `manifest` is
//! length-prefixed strings (u32 little-endian, UTF-8): the save's name, the name the game shows,
//! then its data files' names; data file i is the file `i` beside it. What is inside the data files
//! is the game's own and is not read. A change is made as the layer makes a save: a new version is
//! written as `v<n>.new` and renamed to `v<n>` when whole, so a save is never half written.
//!
//! The save list, backups (every save into one zip), restore, export of one save to a zip, import of
//! a zip, and a new display name. The game must not be running while they change files.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::zip::{Archive, Writer};

/// One save: its newest version.
#[derive(Clone, Debug, PartialEq)]
pub struct Save {
    /// The save's folder, `<name>~<hash>`.
    pub folder: PathBuf,
    /// The newest version's folder.
    pub version: PathBuf,
    pub name: String,
    pub display: String,
    pub blobs: Vec<String>,
    pub modified: SystemTime,
    pub size: u64,
}

impl Save {
    /// What the list shows: the name the game shows, else the slot's own.
    pub fn title(&self) -> &str {
        let slot = |s: &str| s.len() == 8 && s[..4].eq_ignore_ascii_case("SARC") && s[4..].bytes().all(|b| b.is_ascii_digit());
        if !self.display.trim().is_empty() && !slot(self.display.trim()) { &self.display } else { &self.name }
    }

    pub fn folder_name(&self) -> String {
        self.folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// A manifest's strings, or `None` when the bytes are no manifest.
pub fn strings(b: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 4 <= b.len() {
        let n = u32::from_le_bytes(b[at..at + 4].try_into().ok()?) as usize;
        at += 4;
        let s = b.get(at..at.checked_add(n)?)?;
        out.push(String::from_utf8_lossy(s).into_owned());
        at += n;
    }
    (at == b.len()).then_some(out)
}

pub fn manifest(name: &str, display: &str, blobs: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in [name, display].into_iter().chain(blobs.iter().map(String::as_str)) {
        out.extend_from_slice(&(part.len() as u32).to_le_bytes());
        out.extend_from_slice(part.as_bytes());
    }
    out
}

/// The version number a folder name stands for (`v3`).
fn version_of(name: &str) -> Option<u32> {
    name.strip_prefix(['v', 'V']).filter(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())).and_then(|r| r.parse().ok())
}

fn highest(folder: &Path) -> u32 {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            version_of(n.strip_suffix(".new").unwrap_or(&n))
        })
        .max()
        .unwrap_or(0)
}

/// Every save under `dir`, newest first. Empty when the game has not saved yet.
pub fn find(dir: &Path) -> Vec<Save> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<Save>) {
        // A save folder holds `v<n>` folders with a manifest each.
        let versions: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| version_of(&e.file_name().to_string_lossy()).map(|n| (n, e.path())))
            .filter(|(_, p)| p.join("manifest").is_file())
            .collect();
        if let Some((_, v)) = versions.iter().max_by_key(|(n, _)| *n) {
            if let Some(s) = read(v) {
                out.push(s);
            }
            return;
        }
        if depth >= 4 {
            return;
        }
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&e.path(), depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 0, &mut out);
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out
}

fn read(version: &Path) -> Option<Save> {
    let m = version.join("manifest");
    let parts = strings(&std::fs::read(&m).ok()?)?;
    if parts.len() < 2 {
        return None;
    }
    let mut size = 0;
    for i in 0..parts.len() - 2 {
        size += std::fs::metadata(version.join(i.to_string())).map_or(0, |m| m.len());
    }
    Some(Save {
        folder: version.parent()?.to_owned(),
        version: version.to_owned(),
        name: parts[0].clone(),
        display: parts[1].clone(),
        blobs: parts[2..].to_vec(),
        modified: std::fs::metadata(&m).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH),
        size,
    })
}

/// A save's files: (name inside the version folder, bytes), the manifest first. Every data file the
/// manifest lists must be there.
fn files_of(s: &Save) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = vec![("manifest".to_owned(), std::fs::read(s.version.join("manifest")).map_err(|e| e.to_string())?)];
    for i in 0..s.blobs.len() {
        let n = i.to_string();
        let b = std::fs::read(s.version.join(&n)).map_err(|_| format!("{}: a data file is missing", s.title()))?;
        out.push((n, b));
    }
    Ok(out)
}

/// A save with another name in the game's list: a new version with the same data files.
pub fn rename(s: &Save, display: &str) -> Result<(), String> {
    let display = display.trim();
    if display.is_empty() {
        return Err("The name is empty.".into());
    }
    let n = highest(&s.folder) + 1;
    let (staged, done) = (s.folder.join(format!("v{n}.new")), s.folder.join(format!("v{n}")));
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
    let result = (|| -> Result<(), String> {
        for i in 0..s.blobs.len() {
            std::fs::copy(s.version.join(i.to_string()), staged.join(i.to_string())).map_err(|_| "A data file of the save is missing.".to_owned())?;
        }
        std::fs::write(staged.join("manifest"), manifest(&s.name, display, &s.blobs)).map_err(|e| e.to_string())?;
        std::fs::rename(&staged, &done).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staged);
    }
    result
}

/// One save's current version in a zip (`<folder>/v<n>/<file>`), the form [`import`] takes.
pub fn export(s: &Save, zip: &Path) -> Result<(), String> {
    let mut w = Writer::new();
    let v = s.version.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "v1".into());
    for (n, b) in files_of(s)? {
        w.add(&format!("{}/{v}/{n}", s.folder_name()), &b);
    }
    w.finish(zip)
}

/// Every save's current version in a zip, each under its place below the saves folder
/// (`<user>/<configuration>/<folder>/v<n>/<file>`). The number of saves.
pub fn backup(saves_dir: &Path, zip: &Path) -> Result<usize, String> {
    let found = find(saves_dir);
    if found.is_empty() {
        return Err("There are no saves to back up yet.".into());
    }
    let mut w = Writer::new();
    for s in &found {
        let rel = s.version.strip_prefix(saves_dir).map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
        for (n, b) in files_of(s)? {
            w.add(&format!("{rel}/{n}"), &b);
        }
    }
    w.finish(zip)?;
    Ok(found.len())
}

/// A save found in an archive.
#[derive(Clone, Debug)]
pub struct Packed {
    /// The save folder's path in the zip (`<folder>` or `<user>/<configuration>/<folder>`).
    pub dir: String,
    #[allow(dead_code)]
    pub name: String,
    #[allow(dead_code)]
    pub display: String,
    /// (file name, index into the archive's entries).
    pub files: Vec<(String, usize)>,
}

/// The saves in an archive: for each save folder, the highest version whose manifest reads and
/// whose data files are all there.
pub fn saves_in(a: &Archive) -> Vec<Packed> {
    let mut best: Vec<(u32, Packed)> = Vec::new();
    for (i, e) in a.entries.iter().enumerate() {
        let Some((dir, file)) = e.name.rsplit_once('/') else { continue };
        if file != "manifest" {
            continue;
        }
        let Some((save_dir, v)) = dir.rsplit_once('/') else { continue };
        let Some(n) = version_of(v) else { continue };
        let Some(parts) = a.read(e).ok().and_then(|b| strings(&b)).filter(|p| p.len() >= 2) else { continue };
        let mut files = vec![("manifest".to_owned(), i)];
        let mut whole = true;
        for k in 0..parts.len() - 2 {
            let want = format!("{dir}/{k}");
            match a.entries.iter().position(|x| x.name == want) {
                Some(at) => files.push((k.to_string(), at)),
                None => whole = false,
            }
        }
        if !whole {
            continue;
        }
        let p = Packed { dir: save_dir.to_owned(), name: parts[0].clone(), display: parts[1].clone(), files };
        match best.iter_mut().find(|(_, q)| q.dir == p.dir) {
            Some(slot) if slot.0 < n => *slot = (n, p),
            Some(_) => {}
            None => best.push((n, p)),
        }
    }
    best.into_iter().map(|(_, p)| p).collect()
}

/// Puts a packed save in `dest` (the folder that holds save folders) as a new version above any
/// there, so the game takes it as the newest. `full`: the zip's own place in it is kept (a backup's
/// `<user>/<configuration>/<folder>`), else only its folder's name (an exported save's).
pub fn put_back(a: &Archive, p: &Packed, dest: &Path, full: bool) -> Result<(), String> {
    let rel = if full { p.dir.as_str() } else { p.dir.rsplit('/').next().unwrap_or(&p.dir) };
    let folder = safe_join(dest, rel).ok_or_else(|| format!("The zip has a save at a place outside the saves folder ({rel}); nothing was imported from it."))?;
    let n = highest(&folder) + 1;
    let (staged, done) = (folder.join(format!("v{n}.new")), folder.join(format!("v{n}")));
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir_all(&staged).map_err(|e| format!("{}: {e}", staged.display()))?;
    let result = (|| -> Result<(), String> {
        for (name, at) in &p.files {
            std::fs::write(staged.join(name), a.read(&a.entries[*at])?).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&staged, &done).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staged);
    }
    result
}

/// `dest` with the zip's folder path `rel` (`/` between parts) below it, or `None` when a part could
/// leave `dest` or is no plain folder name: `..`, `.`, empty, a drive (`C:`), a `\\` or a name
/// Windows treats specially. A zip from elsewhere (an import) is not trusted to stay inside.
pub fn safe_join(dest: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = dest.to_owned();
    for part in rel.split('/') {
        let bad = part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'));
        if bad {
            return None;
        }
        out.push(part);
    }
    out.starts_with(dest).then_some(out)
}

/// A backup of the saves there are now, before they are restored over or imported into: the zip, or
/// `Ok(None)` when there are none yet. An `Err` stops the change (nothing is put back unbacked).
pub fn safety_backup(saves_dir: &Path, backups: &Path, why: &str) -> Result<Option<PathBuf>, String> {
    if find(saves_dir).is_empty() {
        return Ok(None);
    }
    let zip = backups.join(format!("before-{why}-{}.zip", stamp(SystemTime::now())));
    backup(saves_dir, &zip).map(|_| Some(zip)).map_err(|e| format!("Your saves could not be backed up first, so nothing was changed: {e}"))
}

/// Every save's place in the zip is checked before any is written, so a bad one changes nothing.
fn check_places(found: &[Packed]) -> Result<(), String> {
    match found.iter().find(|p| safe_join(Path::new("x"), &p.dir).is_none()) {
        Some(p) => Err(format!("The zip has a save at a place outside the saves folder ({}); nothing was imported from it.", p.dir)),
        None => Ok(()),
    }
}

/// What a restore (`restore`) or an import of `zip` would replace, read before anything is written (the
/// confirmation names them): the number of saves in the zip, and the names (as the game shows them) of the
/// saves here that the zip's go over. A zip that would be refused gives its error.
pub fn would_replace(zip: &Path, saves_dir: &Path, restore: bool) -> Result<(usize, Vec<String>), String> {
    let a = Archive::open(zip)?;
    let found = saves_in(&a);
    if found.is_empty() {
        return Err("The zip has no saves in it.".into());
    }
    check_places(&found)?;
    let have = find(saves_dir);
    let mut homes: Vec<PathBuf> = have.iter().filter_map(|s| s.folder.parent().map(Path::to_path_buf)).collect();
    homes.sort();
    homes.dedup();
    let last = |dir: &str| dir.rsplit('/').next().unwrap_or(dir).to_owned();
    let mut names = Vec::new();
    for p in &found {
        // the folder `put_back` would write into, as `restore` and `import` choose it
        let folder = if p.dir.contains('/') {
            safe_join(saves_dir, &p.dir)
        } else if restore {
            safe_join(saves_dir, &last(&p.dir))
        } else if homes.len() == 1 {
            safe_join(&homes[0], &last(&p.dir))
        } else {
            None
        };
        if let Some(s) = folder.and_then(|f| have.iter().find(|s| s.folder == f)) {
            names.push(s.title().to_owned());
        }
    }
    Ok((found.len(), names))
}

/// Restores every save of a backup zip (put back as the newest versions). The number restored.
pub fn restore(zip: &Path, saves_dir: &Path) -> Result<usize, String> {
    let a = Archive::open(zip)?;
    let found = saves_in(&a);
    if found.is_empty() {
        return Err("The zip has no saves in it.".into());
    }
    check_places(&found)?;
    for p in &found {
        put_back(&a, p, saves_dir, p.dir.contains('/'))?;
    }
    Ok(found.len())
}

/// Imports the saves of a zip (an exported save, or a backup). An exported save goes next to the
/// saves there are, in the folder that holds them when that is only one; a backup keeps its places.
pub fn import(zip: &Path, saves_dir: &Path) -> Result<usize, String> {
    let a = Archive::open(zip)?;
    let found = saves_in(&a);
    if found.is_empty() {
        return Err("The zip has no saves in it.".into());
    }
    check_places(&found)?;
    let mut homes: Vec<PathBuf> = find(saves_dir).iter().filter_map(|s| s.folder.parent().map(Path::to_path_buf)).collect();
    homes.sort();
    homes.dedup();
    for p in &found {
        if p.dir.contains('/') {
            put_back(&a, p, saves_dir, true)?;
        } else if homes.len() == 1 {
            put_back(&a, p, &homes[0], false)?;
        } else {
            return Err(if homes.is_empty() {
                "The game has not saved yet, so there is no place to put the save in. Start the game and save once, then import again.".into()
            } else {
                "There is more than one save place (user or configuration); import a backup zip instead.".into()
            });
        }
    }
    Ok(found.len())
}

/// The backups in `dir`, newest first: (path, size, time).
pub fn backups(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((e.path(), m.len(), m.modified().ok()?))
        })
        .collect();
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out
}

/// `20261211-141502` for a file name, from the clock (UTC).
pub fn stamp(t: SystemTime) -> String {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// "3 min ago", "2 h ago", "5 days ago".
pub fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).map_or(0, |d| d.as_secs());
    match s {
        0..=59 => "just now".to_owned(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

pub fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 20 { format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64) } else { format!("{} KB", (bytes + 1023) >> 10) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(root: &Path, rel: &str, name: &str, display: &str, versions: &[u32]) {
        for v in versions {
            let dir = root.join(rel).join(format!("v{v}"));
            std::fs::create_dir_all(&dir).unwrap();
            let blobs = vec!["a.bin".to_owned(), "b.bin".to_owned()];
            std::fs::write(dir.join("manifest"), manifest(name, display, &blobs)).unwrap();
            std::fs::write(dir.join("0"), format!("zero-v{v}")).unwrap();
            std::fs::write(dir.join("1"), format!("one-v{v}")).unwrap();
        }
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mangrove-saves-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_restore_names_the_saves_it_replaces_before_writing() {
        let root = temp("would-replace");
        let saves = root.join("saves");
        make(&saves, "u/c/SARC0001~aa", "SARC0001", "Mission 3: The bank", &[1]);
        make(&saves, "u/c/SARC0002~bb", "SARC0002", "Free roam", &[1]);
        let zip = root.join("b.zip");
        backup(&saves, &zip).unwrap();
        // one of the two is gone since the backup: only the other is replaced
        std::fs::remove_dir_all(saves.join("u/c/SARC0002~bb")).unwrap();
        let (n, names) = would_replace(&zip, &saves, true).unwrap();
        assert_eq!((n, names), (2, vec!["Mission 3: The bank".to_owned()]));
        assert!(!saves.join("u/c/SARC0001~aa/v2").exists(), "nothing written");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manifests_round_trip_and_bad_ones_are_refused() {
        let m = manifest("SARC0001", "Chapter 2", &["x".into(), "y".into()]);
        assert_eq!(strings(&m).unwrap(), ["SARC0001", "Chapter 2", "x", "y"]);
        assert!(strings(&m[..m.len() - 1]).is_none());
        assert!(strings(&[255, 255, 255, 255, 1]).is_none());
    }

    #[test]
    fn the_newest_version_of_each_save_is_listed() {
        let d = temp("find");
        make(&d, "u/c/SARC0001~aa", "SARC0001", "SARC0001", &[1, 2]);
        make(&d, "u/c/story~bb", "story", "Opening", &[3]);
        let found = find(&d);
        assert_eq!(found.len(), 2);
        let slot = found.iter().find(|s| s.name == "SARC0001").unwrap();
        assert_eq!(slot.version.file_name().unwrap(), "v2");
        assert_eq!(slot.title(), "SARC0001");
        assert_eq!(found.iter().find(|s| s.name == "story").unwrap().title(), "Opening");
        assert_eq!(slot.size, 13);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn rename_writes_a_new_version_with_the_same_data() {
        let d = temp("rename");
        make(&d, "u/c/SARC0001~aa", "SARC0001", "SARC0001", &[1]);
        let s = find(&d).remove(0);
        rename(&s, "  Before the heist ").unwrap();
        let s2 = find(&d).remove(0);
        assert_eq!(s2.version.file_name().unwrap(), "v2");
        assert_eq!(s2.display, "Before the heist");
        assert_eq!(std::fs::read_to_string(s2.version.join("1")).unwrap(), "one-v1");
        // The old version is still there until the layer drops it.
        assert!(s.version.join("manifest").is_file());
        assert!(rename(&s2, "  ").is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn backup_then_restore_puts_the_saves_back_as_newer_versions() {
        let d = temp("backup");
        let saves = d.join("saves");
        make(&saves, "u/c/story~bb", "story", "Opening", &[1]);
        let zip = d.join("backups").join("b.zip");
        assert_eq!(backup(&saves, &zip).unwrap(), 1);
        // The save changes after the backup.
        std::fs::write(saves.join("u/c/story~bb/v1/0"), "changed").unwrap();
        assert_eq!(restore(&zip, &saves).unwrap(), 1);
        let s = find(&saves).remove(0);
        assert_eq!(s.version.file_name().unwrap(), "v2");
        assert_eq!(std::fs::read_to_string(s.version.join("0")).unwrap(), "zero-v1");
        assert_eq!(backups(&d.join("backups")).len(), 1);
        assert!(backup(&d.join("nothing"), &d.join("x.zip")).is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn export_then_import_adds_the_save_to_the_one_place() {
        let d = temp("export");
        let a = d.join("a");
        let b = d.join("b");
        make(&a, "u/c/story~bb", "story", "Opening", &[1]);
        make(&b, "u2/c2/other~cc", "other", "Other", &[1]);
        let s = find(&a).remove(0);
        let zip = d.join("one.zip");
        export(&s, &zip).unwrap();
        assert_eq!(import(&zip, &b).unwrap(), 1);
        let names: Vec<String> = find(&b).iter().map(|s| s.name.clone()).collect();
        assert!(names.contains(&"story".to_owned()) && names.contains(&"other".to_owned()), "{names:?}");
        assert!(b.join("u2/c2/story~bb/v1/manifest").is_file());
        // Nowhere to put it: no saves yet.
        assert!(import(&zip, &d.join("empty")).is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_zip_cannot_put_a_save_outside_the_saves_folder() {
        let d = temp("slip");
        let saves = d.join("saves");
        std::fs::create_dir_all(&saves).unwrap();
        for bad in ["../../evil", "u/../../evil", "C:", "u/C:/x", "u\\..\\x", "", "u//c", "./x", "con.", "a/b "] {
            assert!(safe_join(&saves, bad).is_none(), "{bad:?} was let through");
        }
        assert_eq!(safe_join(&saves, "u/c/story~bb").unwrap(), saves.join("u").join("c").join("story~bb"));
        // A crafted backup: its save folder climbs out. Restore refuses it and writes nothing outside.
        let mut w = Writer::new();
        let blobs = vec!["a".to_owned()];
        w.add("u/../../../escaped~aa/v1/manifest", &manifest("escaped", "x", &blobs));
        w.add("u/../../../escaped~aa/v1/0", b"data");
        let zip = d.join("evil.zip");
        w.finish(&zip).unwrap();
        assert!(restore(&zip, &saves).is_err());
        assert!(import(&zip, &saves).is_err());
        assert!(!d.join("escaped~aa").exists() && !d.parent().unwrap().join("escaped~aa").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_safety_backup_is_made_or_says_there_is_nothing() {
        let d = temp("safety");
        let saves = d.join("saves");
        assert_eq!(safety_backup(&saves, &d.join("b"), "restore").unwrap(), None);
        make(&saves, "u/c/story~bb", "story", "Opening", &[1]);
        let z = safety_backup(&saves, &d.join("b"), "restore").unwrap().unwrap();
        assert!(z.is_file());
        // A save whose data file is gone cannot be backed up: the change must stop.
        std::fs::remove_file(saves.join("u/c/story~bb/v1/1")).unwrap();
        assert!(safety_backup(&saves, &d.join("b"), "restore").is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_stamp_is_a_civil_date() {
        assert_eq!(stamp(SystemTime::UNIX_EPOCH), "19700101-000000");
        assert_eq!(stamp(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)), "20231114-221320");
    }
}
