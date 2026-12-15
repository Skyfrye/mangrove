// Ported from Ignition's Setup.cs, (c) 2026 zro, MIT License
//! Setup.cs: the first start. Ignition's setup installed larp into the folder the launcher sat in
//! (from a zip beside it, or downloaded). Mangrove's program is already the launcher and the game;
//! what a first start needs is a build library, the folder builds are kept in
//! (`%LOCALAPPDATA%\mangrove\builds`, outside the game's folder), and a first build in it when
//! the player wants more than this program: from a `mangrove-build*.zip` in Downloads or from the
//! newest release of `Skyfrye/mangrove`. Installs go into the library and never into the game's
//! folder. The page asks before it installs; nothing here runs by itself.
//!
//! Not ported: moving the launcher to another folder, the copy that deletes itself, and larp's
//! and Darner's installs (there is no other layer here).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::builds::{self, Zip};

use super::{Package, github};

/// What the first-start page needs to know.
#[derive(Clone, Debug)]
pub struct State {
    pub library: PathBuf,
    pub library_exists: bool,
    /// The builds already in the library.
    pub in_library: usize,
    /// The `mangrove-build*.zip` files in Downloads, newest build first.
    pub zips: Vec<Zip>,
}

pub fn state(pkg: &Package) -> State {
    let library = builds::library(&pkg.options_ini());
    let in_library = std::fs::read_dir(&library).into_iter().flatten().flatten().filter(|e| e.path().is_dir() && !builds::programs_in(&e.path()).is_empty()).count();
    let zips = builds::downloads().map(|d| builds::zips(&d)).unwrap_or_default();
    State { library_exists: library.is_dir(), library, in_library, zips }
}

/// Whether the first-start page is worth showing: the library holds no build and none is chosen.
pub fn needed(pkg: &Package) -> bool {
    let s = state(pkg);
    s.in_library == 0 && builds::chosen(&pkg.options_ini()).is_none()
}

/// Makes the library folder (options.ini names it, or the default).
pub fn ensure_library(pkg: &Package) -> Result<PathBuf, String> {
    let lib = builds::library(&pkg.options_ini());
    std::fs::create_dir_all(&lib).map_err(|e| format!("{}: {e}", lib.display()))?;
    Ok(lib)
}

/// Another library folder (None: the default). Not one inside the game's folder.
pub fn set_library(pkg: &Package, dir: Option<&Path>) -> Result<(), String> {
    if let Some(d) = dir {
        library_problem(pkg, d)?;
    }
    builds::set_library(&pkg.options_ini(), dir).map_err(|e| e.to_string())
}

/// Why `dir` cannot be the library: a build kept inside the game's folder would be mixed up with the
/// game's own files (and go with them when the game is reinstalled).
pub fn library_problem(pkg: &Package, dir: &Path) -> Result<(), String> {
    match &pkg.game_dir {
        Some(game) if is_inside(dir, game) => Err("Builds can't be kept inside the game's folder. Choose another folder.".to_owned()),
        _ => Ok(()),
    }
}

/// Whether `dir` is `parent` or in it (by full path, case and a trailing slash aside, whether or not
/// either folder is there yet).
fn is_inside(dir: &Path, parent: &Path) -> bool {
    // the deepest folder that is there, in its real spelling (short 8.3 names, case), then what is not there yet
    let full = |p: &Path| {
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let mut rest = PathBuf::new();
        let mut at = abs.as_path();
        let p = loop {
            if let Ok(real) = std::fs::canonicalize(at) {
                break real.join(&rest);
            }
            match (at.parent(), at.file_name()) {
                (Some(up), Some(name)) => {
                    rest = Path::new(name).join(&rest);
                    at = up;
                }
                _ => break abs.clone(),
            }
        };
        p.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase().replace('/', "\\").trim_end_matches('\\').to_owned()
    };
    let (d, g) = (full(dir), full(parent));
    !g.is_empty() && (d == g || d.starts_with(&format!("{g}\\")))
}

/// Whether a folder holds nothing a build could be mixed up with: it is empty, or has only zips
/// and the library's own downloads folder (`FolderIsFree`).
pub fn folder_is_free(dir: &Path) -> bool {
    std::fs::read_dir(dir).map(|it| it.flatten().all(|e| {
        let n = e.file_name().to_string_lossy().to_ascii_lowercase();
        n.ends_with(".zip") || n.ends_with(".part") || n == "mangrove-downloads"
    })).unwrap_or(true)
}

/// Unpacks a build zip into the library as `mangrove-<name>`; the new folder. The zip stays (the
/// page decides whether to send it to the Recycle Bin).
pub fn install_zip(pkg: &Package, zip: &Path) -> Result<PathBuf, String> {
    let lib = ensure_library(pkg)?;
    let stem = zip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = builds::zip_build(&stem).map_or_else(|| stem.clone(), |n| format!("build{n}"));
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ' | '(' | ')')) {
        return Err("the zip's name has characters a folder cannot take".to_owned());
    }
    builds::unpack(zip, &builds::unpack_target(&lib, &name))
}

/// Downloads a release's zip and unpacks it into the library; the new folder. Only when called
/// (the page calls it after the player's click); HTTPS from the repository only.
pub fn install_release(pkg: &Package, release: &github::Release, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<PathBuf, String> {
    let lib = ensure_library(pkg)?;
    let asset = release.zip().ok_or("the release has no zip")?;
    let dest = builds::unpack_target(&lib, &release.tag);
    if dest.exists() {
        return Err(format!("{} is there already", dest.display()));
    }
    let zip = github::download(release, asset, &lib.join("mangrove-downloads"), progress, cancel)?;
    let folder = builds::unpack(&zip, &dest);
    let _ = std::fs::remove_file(&zip);
    folder
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn a_folder_is_free_with_only_zips_in_it() {
        let d = temp("setup-free");
        assert!(folder_is_free(&d));
        std::fs::write(d.join("mangrove-build34.zip"), b"x").unwrap();
        assert!(folder_is_free(&d));
        std::fs::write(d.join("notes.txt"), b"x").unwrap();
        assert!(!folder_is_free(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_library_is_refused_inside_the_games_folder() {
        let d = temp("setup-inside");
        let game = d.join("Game Folder");
        std::fs::create_dir_all(game.join("mangrove")).unwrap();
        let pkg = Package::with(&d, Some(&game), &d.join("data"));
        for bad in [game.clone(), game.join("builds"), game.join("mangrove"), game.join("a").join("b"), PathBuf::from(game.to_string_lossy().to_uppercase())] {
            let e = set_library(&pkg, Some(&bad)).unwrap_err();
            assert_eq!(e, "Builds can't be kept inside the game's folder. Choose another folder.", "{}", bad.display());
            assert!(crate::ui_logic::larp_settings::write(&pkg, "o:build_library", &bad.to_string_lossy()).is_err());
        }
        // a sibling with the same start of its name is not inside, and nothing is refused without a game folder
        let near = d.join("Game Folder 2");
        set_library(&pkg, Some(&near)).unwrap();
        assert_eq!(builds::library(&pkg.options_ini()), near);
        let loose = Package::with(&d, None, &d.join("data"));
        assert!(library_problem(&loose, &game.join("builds")).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_state_names_the_library_and_counts_its_builds() {
        let d = temp("setup-state");
        let lib = d.join("lib");
        std::fs::write(d.join("options.ini"), format!("build_library = {}\n", lib.display())).unwrap();
        let pkg = Package::with(&d, None, &d.join("data"));
        assert_eq!(state(&pkg).library, lib);
        assert!(!state(&pkg).library_exists);
        ensure_library(&pkg).unwrap();
        std::fs::create_dir_all(lib.join("mangrove-build1")).unwrap();
        std::fs::write(lib.join("mangrove-build1").join("mangrove.exe"), b"MZ").unwrap();
        assert_eq!(state(&pkg).in_library, 1);
        assert!(!needed(&pkg));
        let _ = std::fs::remove_dir_all(&d);
    }
}
