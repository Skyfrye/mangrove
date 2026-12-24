// Ported from Ignition's ForkLaunch.cs, (c) 2026 zro, MIT License
//! ForkLaunch.cs: starting the build the player chose. Ignition read a fork's PowerShell launch
//! script to find the switches and restart codes it set; Mangrove has no scripts, the chosen build
//! is one of its own programs. This is the Builds page's chooser: the builds on this PC (the
//! library, the folders the player added, the siblings), the choice kept in options.ini's `build`,
//! and the start through `builds::hand_off`: the chosen program is started with
//! `play --series-x|--series-s`, asks nothing again, and its exit code is this one's.
//!
//! Not ported: the script reader (`RestartCodes`, `Switches`, `Apply`): there is no script.

use std::path::{Path, PathBuf};

use crate::builds::{self, Build, HandOver};

use super::Package;

/// The builds on this PC: the running program's folder, its siblings, the game's folder's, the
/// folders the player added and the library (builds downloaded or unpacked there).
pub fn list(pkg: &Package, own_exe: &Path) -> Vec<Build> {
    let ini = pkg.options_ini();
    let mut extra = builds::extra_folders(&ini);
    let lib = builds::library(&ini);
    if lib.is_dir() && !extra.iter().any(|d| builds::same_path(d, &lib)) {
        extra.push(lib);
    }
    let chosen = builds::chosen(&ini);
    builds::list(own_exe, pkg.game_dir.as_deref(), &extra, chosen.as_deref())
}

/// The build PLAY starts (options.ini's `build`), when it is a program that is there.
pub fn chosen(pkg: &Package) -> Option<PathBuf> {
    builds::chosen(&pkg.options_ini())
}

/// Chooses the build PLAY starts (`None`: the program that runs).
pub fn choose(pkg: &Package, exe: Option<&Path>) -> Result<(), String> {
    builds::set_chosen(&pkg.options_ini(), exe).map_err(|e| e.to_string())
}

/// What a start hands over: the options.ini the choices are in and this start's own choices.
pub fn hand_over(pkg: &Package, this_start: Vec<(String, String)>, env: Vec<(String, String)>) -> HandOver {
    HandOver { options_ini: pkg.options_ini(), this_start, env }
}

/// Starts the chosen build in place of `own_exe` and waits; its exit code. None: nothing to hand
/// off (no choice, or the choice is this program, or this already is a hand-off). Some(Err): it
/// did not start, this program plays instead.
pub fn start(pkg: &Package, own_exe: &Path, series_s: bool, intro: bool, over: &HandOver) -> Option<Result<i32, String>> {
    let chosen = builds::chosen_for_start(&pkg.options_ini()).0;
    builds::hand_off(chosen.as_deref(), own_exe, series_s, intro, over)
}

/// Whether this process was started by another build's hand-off (it asks nothing again).
pub fn handed_off() -> bool {
    builds::handed_off()
}

/// Whether the build's program runs now (a build that runs is not moved or deleted).
pub fn running(b: &Build) -> bool {
    b.running || super::process_list::started_since(std::time::UNIX_EPOCH, b.exe.file_name().map(|n| n.to_string_lossy()).as_deref()).into_iter().any(|pid| super::process_list::exe_path(pid).is_some_and(|p| builds::same_path(&p, &b.exe)))
}

/// Adds a folder to look for builds in; the folder the player picked.
pub fn add_folder(pkg: &Package, dir: &Path) -> Result<(), String> {
    builds::add_folder(&pkg.options_ini(), dir).map_err(|e| e.to_string())
}

pub fn remove_folder(pkg: &Package, dir: &Path) -> Result<(), String> {
    builds::remove_folder(&pkg.options_ini(), dir).map_err(|e| e.to_string())
}

/// Copies a build's folder into the library (the original stays); the new folder.
pub fn add_to_library(pkg: &Package, src: &Path) -> Result<PathBuf, String> {
    builds::add_to_library(src, &builds::library(&pkg.options_ini()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn the_choice_is_kept_in_options_ini_and_a_missing_program_is_no_choice() {
        let d = temp("fork-launch");
        std::fs::write(d.join("options.ini"), "; mine\nconsole = x\n").unwrap();
        let pkg = Package::with(&d, None, &d.join("data"));
        let exe = d.join("mangrove-x.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        choose(&pkg, Some(&exe)).unwrap();
        assert_eq!(chosen(&pkg), Some(exe.clone()));
        assert!(std::fs::read_to_string(d.join("options.ini")).unwrap().contains("; mine"));
        std::fs::remove_file(&exe).unwrap();
        assert_eq!(chosen(&pkg), None);
        choose(&pkg, None).unwrap();
        // with nothing chosen there is nothing to hand off
        let over = hand_over(&pkg, Vec::new(), Vec::new());
        assert!(start(&pkg, &d.join("mangrove.exe"), false, false, &over).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
