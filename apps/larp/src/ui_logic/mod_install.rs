//! Installing a mod of portwatch's catalogue (`mods::catalog`, `portwatch.json`) into the Mangrove
//! folder's `mods\<id>\`, only on the player's click on the Mods page and after its warning
//! ([`warning`]): third-party code Mangrove has not reviewed or tested, running inside the game
//! with the player's rights.
//!
//! The files are downloaded over https from the catalogue's pinned addresses with the launcher's
//! downloader (`github::curl_to_file`, as Menyoo DX12's install), each to a part file in
//! Mangrove's cache, then checked against the catalogue's size and SHA-256: any mismatch and
//! nothing is installed. A mod of kind `files` gets its files as they are; one of kind `zip` is
//! unpacked ([`unpack_zip`]) with no absolute paths, no `..`, no links, at most [`MAX_ENTRIES`]
//! entries and [`MAX_UNPACKED`] bytes. Nothing of it is ever started (an `.exe`, `.cmd`, `.bat` or
//! `.ps1` in it is data); the game loads its plugins at the next start (`mods::plugins_in`). A
//! download with no plugin Mangrove can load is removed again and the player is told so.
//!
//! The mod is unpacked into `mods\.<id>.installing\` (which the scan skips) and put in place when
//! whole. UNINSTALL removes `mods\<id>\` and its line in `mods_off`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use sha2::{Digest, Sha256};

use super::mods::{self, InstallKind, ModInfo};
use super::{Package, github};
use crate::play::launcher::zip::Archive;

/// The most a mod's zip may unpack to.
pub const MAX_UNPACKED: u64 = 600 << 20;
/// The most entries a mod's zip may have.
pub const MAX_ENTRIES: usize = 20_000;
/// What Mangrove writes into the mod's folder: where it came from.
pub const RECORD: &str = ".mangrove-mod.txt";

/// What an install did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub folder: PathBuf,
    pub files: usize,
    /// The plugins the game will load, as paths inside the folder.
    pub plugins: Vec<String>,
}

/// The confirm dialog's text before anything is downloaded.
pub fn warning(m: &ModInfo) -> String {
    let by = if m.author.is_empty() { "an unknown author".to_owned() } else { m.author.clone() };
    format!(
        "{} is third-party code from {by}. Mangrove has not reviewed or tested it. It runs inside the game with your rights (it can do anything your account can).\n\n\
         It is downloaded from the address in Mangrove's catalogue and checked against the size and SHA-256 written there, then put in the mods folder (mods\\{}). It loads the next time the game starts.\n\n\
         If the game no longer starts, use \"All mods off\" on this page.",
        m.name, m.id
    )
}

/// The SHA-256 of a file, in lower-case hex.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

/// Whether the downloaded file is the one the catalogue pins: its size, then its SHA-256.
pub fn check(path: &Path, size: u64, sha256: &str) -> Result<(), String> {
    let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let len = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
    if len != size {
        return Err(format!("{name} is {len} bytes, the catalogue says {size}: not installed"));
    }
    let got = sha256_file(path)?;
    if !got.eq_ignore_ascii_case(sha256) {
        return Err(format!("{name} is not the file the catalogue pins (SHA-256 {got}, expected {sha256}): not installed"));
    }
    Ok(())
}

/// The path an entry of a zip names inside the folder it unpacks into, or None when it would land
/// outside it or is not a plain name (absolute, a drive, `..`, a device, a stream).
pub fn safe_rel(name: &str) -> Option<PathBuf> {
    let n = name.trim_end_matches('/');
    if n.is_empty() || n.starts_with('/') || n.contains(':') || n.contains('\\') {
        return None;
    }
    let mut p = PathBuf::new();
    for c in n.split('/') {
        if !mods::plain_name(c) {
            return None;
        }
        p.push(c);
    }
    Some(p)
}

/// Unpacks `zip` into `dest` (made), every entry checked first: no link, no place outside `dest`,
/// at most [`MAX_ENTRIES`] entries and [`MAX_UNPACKED`] bytes. Returns how many files.
pub fn unpack_zip(zip: &Path, dest: &Path) -> Result<usize, String> {
    let archive = Archive::open(zip)?;
    if archive.entries.len() > MAX_ENTRIES {
        return Err(format!("the zip has {} entries, more than the {MAX_ENTRIES} a mod may have: not installed", archive.entries.len()));
    }
    let mut total = 0u64;
    let mut plan = Vec::new();
    for e in &archive.entries {
        if e.is_symlink() {
            return Err(format!("the zip holds a link ({}): not installed", e.name));
        }
        let rel = safe_rel(&e.name).ok_or_else(|| format!("the zip names a place outside its folder ({}): not installed", e.name))?;
        total += e.size();
        if total > MAX_UNPACKED {
            return Err(format!("the zip unpacks to more than {} MB: not installed", MAX_UNPACKED >> 20));
        }
        plan.push((e, rel));
    }
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let mut files = 0;
    for (e, rel) in plan {
        let to = dest.join(&rel);
        if e.is_dir() {
            std::fs::create_dir_all(&to).map_err(|err| format!("{}: {err}", to.display()))?;
            continue;
        }
        let data = archive.read(e)?;
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d).map_err(|err| format!("{}: {err}", d.display()))?;
        }
        std::fs::write(&to, &data).map_err(|err| format!("{}: {err}", to.display()))?;
        files += 1;
    }
    Ok(files)
}

fn staging(root: &Path, id: &str) -> PathBuf {
    mods::folder(root).join(format!(".{id}.installing"))
}

/// The folder an installed catalogue mod has.
pub fn folder_of(root: &Path, id: &str) -> PathBuf {
    mods::folder(root).join(id)
}

/// Whether the catalogue mod `id` is installed (its folder is there).
pub fn installed(pkg: &Package, id: &str) -> bool {
    mods::plain_name(id) && folder_of(&pkg.root, id).is_dir()
}

/// The version an installed mod was installed at, from its record.
pub fn installed_version(pkg: &Package, id: &str) -> Option<String> {
    let text = std::fs::read_to_string(folder_of(&pkg.root, id).join(RECORD)).ok()?;
    text.lines().find_map(|l| l.strip_prefix("version = ")).map(str::to_owned)
}

/// Puts the downloaded, not yet checked `files` (in the catalogue's order) in place as the mod
/// `m` of the Mangrove folder `root`: each checked, then copied or unpacked into the staging
/// folder, its plugins looked for, then moved to `mods\<id>\` (an older copy replaced).
pub fn install_from(root: &Path, m: &ModInfo, files: &[PathBuf]) -> Result<Installed, String> {
    let inst = m.install.as_ref().ok_or_else(|| format!("{} has no download Mangrove can check: {}", m.name, m.reason))?;
    if !mods::plain_name(&m.id) || m.id.starts_with('.') || files.len() != inst.files.len() {
        return Err(format!("{}: not installed", m.name));
    }
    for (f, pin) in files.iter().zip(&inst.files) {
        check(f, pin.size, &pin.sha256)?;
    }
    mods::ensure_folder(root)?;
    let stage = staging(root, &m.id);
    let _ = std::fs::remove_dir_all(&stage);
    let placed = (|| -> Result<usize, String> {
        match inst.kind {
            InstallKind::Files => {
                std::fs::create_dir_all(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
                for (f, pin) in files.iter().zip(&inst.files) {
                    std::fs::copy(f, stage.join(&pin.name)).map_err(|e| format!("{}: {e}", pin.name))?;
                }
                Ok(files.len())
            }
            InstallKind::Zip => unpack_zip(&files[0], &stage),
        }
    })();
    let count = match placed {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(e);
        }
    };
    let plugins = mods::plugins_in(&stage);
    if plugins.is_empty() {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(format!("This download has no plugin Mangrove can load (no .asi or .dll of its own), so it was removed again. Its page: {}", m.page));
    }
    let mut record = format!("; Installed by Mangrove from its catalogue; delete this folder to remove the mod.\r\nid = {}\r\nversion = {}\r\n", m.id, inst.version);
    for pin in &inst.files {
        record.push_str(&format!("file = {} | {} | {} bytes | sha256 {}\r\n", pin.name, pin.url, pin.size, pin.sha256));
    }
    let _ = std::fs::write(stage.join(RECORD), record);
    let folder = folder_of(root, &m.id);
    if folder.exists() {
        std::fs::remove_dir_all(&folder).map_err(|e| format!("{}: {e} (is the game running?)", folder.display()))?;
    }
    std::fs::rename(&stage, &folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let plugins = mods::plugins_in(&folder).iter().map(|p| p.strip_prefix(&folder).unwrap_or(p).display().to_string()).collect();
    Ok(Installed { folder, files: count, plugins })
}

/// Downloads the mod's pinned files into Mangrove's cache and installs them (a slow call: on a
/// thread). `progress(bytes so far, bytes in all)`.
pub fn install(pkg: &Package, m: &ModInfo, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<Installed, String> {
    let inst = m.install.as_ref().ok_or_else(|| format!("{} has no download Mangrove can check: {}", m.name, m.reason))?;
    let dir = super::home().join("cache").join("mods").join(&m.id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let all: u64 = inst.files.iter().map(|f| f.size).sum();
    let mut before = 0u64;
    let mut got = Vec::new();
    for pin in &inst.files {
        let part = dir.join(format!("{}.part", pin.name));
        github::curl_to_file(&pin.url, &part, pin.size, &mut |n, _| progress(before + n, all), cancel)?;
        before += pin.size;
        got.push(part);
    }
    let done = install_from(&pkg.root, m, &got);
    let _ = std::fs::remove_dir_all(&dir);
    done
}

/// Removes an installed catalogue mod: its folder, and its line in `mods_off`.
pub fn uninstall(pkg: &Package, id: &str) -> Result<(), String> {
    if !mods::plain_name(id) || id.starts_with('.') {
        return Err(format!("no mod {id}"));
    }
    let folder = folder_of(&pkg.root, id);
    if !folder.is_dir() {
        return Err(format!("{id} is not installed"));
    }
    std::fs::remove_dir_all(&folder).map_err(|e| format!("{}: {e} (is the game running?)", folder.display()))?;
    mods::set_folder_enabled(pkg, id, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::launcher::zip::Writer;
    use crate::ui_logic::mods::{Install, InstallFile};
    use crate::ui_logic::temp;

    fn sha(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    /// A catalogue mod of `kind` whose pins are `files`' (name, bytes).
    fn made_up(id: &str, kind: InstallKind, files: &[(&str, &[u8])]) -> ModInfo {
        let mut m = mods::parse_portwatch(&format!(r#"{{"mods":[{{"id":"{id}","name":"Made up","author":"someone","page":"https://example.invalid/{id}","why_not":"x"}}]}}"#)).unwrap().remove(0);
        m.install = Some(Install {
            kind,
            version: "1.0".to_owned(),
            files: files.iter().map(|(n, b)| InstallFile { name: (*n).to_owned(), url: format!("https://example.invalid/{n}"), size: b.len() as u64, sha256: sha(b) }).collect(),
        });
        m.in_mangrove = true;
        m
    }

    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = Writer::new();
        for (n, b) in entries {
            w.add(n, b);
        }
        w.finish_bytes()
    }

    #[test]
    fn a_zip_mod_is_checked_unpacked_and_removed_again() {
        let d = temp("install-zip");
        let zip = zip_of(&[("Kero-1.0/kerosene.asi", b"MZ asi"), ("Kero-1.0/vcruntime140.dll", b"MZ"), ("Kero-1.0/setup.exe", b"MZ exe"), ("Kero-1.0/docs/", b"")]);
        let z = d.join("dl.zip");
        std::fs::write(&z, &zip).unwrap();
        let m = made_up("kero", InstallKind::Zip, &[("kero.zip", &zip)]);
        let root = d.join("pkg");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("options.ini"), "mods_off = kero\n").unwrap();
        let done = install_from(&root, &m, std::slice::from_ref(&z)).unwrap();
        assert_eq!(done.folder, root.join("mods").join("kero"));
        assert_eq!(done.files, 3);
        assert_eq!(done.plugins, ["Kero-1.0\\kerosene.asi"]);
        assert!(done.folder.join("Kero-1.0").join("setup.exe").is_file(), "kept as data, never started");
        assert!(!root.join("mods").join(".kero.installing").exists());
        let pkg = Package::with(&root, None, &root.join("data"));
        assert!(installed(&pkg, "kero") && installed_version(&pkg, "kero").as_deref() == Some("1.0"));
        // the scan sees it under the catalogue's id (made up here, so as dir:)
        assert!(mods::list(&pkg).iter().any(|e| e.id == "dir:kero" && !e.on));
        uninstall(&pkg, "kero").unwrap();
        assert!(!installed(&pkg, "kero") && !std::fs::read_to_string(root.join("options.ini")).unwrap().contains("kero"));
        assert!(uninstall(&pkg, "kero").is_err() && uninstall(&pkg, "..").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_that_is_not_the_pinned_one_installs_nothing() {
        let d = temp("install-hash");
        let f = d.join("a.asi");
        std::fs::write(&f, b"MZ the real one").unwrap();
        let m = made_up("a", InstallKind::Files, &[("a.asi", b"MZ the real one")]);
        std::fs::write(&f, b"MZ the evil one").unwrap();
        let root = d.join("pkg");
        let e = install_from(&root, &m, std::slice::from_ref(&f)).unwrap_err();
        assert!(e.contains("not the file the catalogue pins"), "{e}");
        std::fs::write(&f, b"MZ short").unwrap();
        assert!(install_from(&root, &m, std::slice::from_ref(&f)).unwrap_err().contains("bytes, the catalogue says"));
        assert!(!root.join("mods").join("a").exists());
        // the right bytes: files go in as they are
        std::fs::write(&f, b"MZ the real one").unwrap();
        let done = install_from(&root, &m, std::slice::from_ref(&f)).unwrap();
        assert_eq!(done.plugins, ["a.asi"]);
        assert_eq!(std::fs::read(root.join("mods").join("a").join("a.asi")).unwrap(), b"MZ the real one");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn zip_slip_links_and_oversized_zips_are_refused() {
        let d = temp("install-slip");
        for (bad, why) in [
            (zip_of(&[("../evil.asi", b"MZ")]), "outside its folder"),
            (zip_of(&[("a/../../evil.asi", b"MZ")]), "outside its folder"),
            (zip_of(&[("/abs.asi", b"MZ")]), "outside its folder"),
            (zip_of(&[("C:/Windows/evil.dll", b"MZ")]), "outside its folder"),
            (zip_of(&[("a\\..\\..\\evil.asi", b"MZ")]), "outside its folder"),
            (zip_of(&[("ok.asi:stream", b"MZ")]), "outside its folder"),
            (zip_of(&[("con.asi", b"MZ")]), "outside its folder"),
            (
                {
                    let mut w = Writer::new();
                    w.add("ok.asi", b"MZ");
                    w.add_symlink("link.asi", "C:/Windows/System32/kernel32.dll");
                    w.finish_bytes()
                },
                "holds a link",
            ),
        ] {
            let z = d.join("bad.zip");
            std::fs::write(&z, &bad).unwrap();
            let dest = d.join("out");
            let e = unpack_zip(&z, &dest).unwrap_err();
            assert!(e.contains(why), "{e}");
            assert!(!dest.exists(), "nothing written before every entry is checked");
            assert!(!d.parent().unwrap().join("evil.asi").exists());
        }
        assert_eq!(safe_rel("a/b/c.asi"), Some(PathBuf::from("a").join("b").join("c.asi")));
        assert_eq!(safe_rel("dir/"), Some(PathBuf::from("dir")));
        // more than the cap: a zip that unpacks to 707 MB (seven runs of zeros)
        let big = vec![0u8; 101 << 20];
        let names = ["b0.dll", "b1.dll", "b2.dll", "b3.dll", "b4.dll", "b5.dll", "b6.dll"];
        let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (*n, big.as_slice())).collect();
        let z = d.join("big.zip");
        std::fs::write(&z, zip_of(&entries)).unwrap();
        drop(big);
        assert!(unpack_zip(&z, &d.join("big")).unwrap_err().contains("more than 600 MB"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_zip_with_no_plugin_is_removed_again_with_the_page() {
        let d = temp("install-none");
        let zip = zip_of(&[("tool/launcher.exe", b"MZ"), ("tool/readme.txt", b"hi"), ("tool/vcruntime140.dll", b"MZ"), ("tool/d3d12.dll", b"MZ")]);
        let z = d.join("dl.zip");
        std::fs::write(&z, &zip).unwrap();
        let m = made_up("tool", InstallKind::Zip, &[("tool.zip", &zip)]);
        let root = d.join("pkg");
        let e = install_from(&root, &m, std::slice::from_ref(&z)).unwrap_err();
        assert!(e.contains("no plugin Mangrove can load") && e.contains("https://example.invalid/tool"), "{e}");
        assert!(!root.join("mods").join("tool").exists() && !root.join("mods").join(".tool.installing").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_warning_names_the_author_and_the_risk() {
        let m = made_up("w", InstallKind::Files, &[("w.asi", b"MZ")]);
        let w = warning(&m);
        assert!(w.contains("third-party code from someone") && w.contains("not reviewed or tested") && w.contains("with your rights"));
    }
}
