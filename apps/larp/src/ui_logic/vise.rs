// Ported from Ignition's Vise.cs, (c) 2026 zro, MIT License
//! Vise.cs: VISE is the script and mod loader Ignition installs (a proxy `xinput1_4.dll` that
//! loads plugins and scripts). Mangrove does not download VISE or install a proxy: a VISE folder
//! the player puts in the mods folder (`mods\VISE\`, with `vise_core.dll`, its `ViceHook.dll` and
//! `plugins\`) is started by the game like VISE's proxy would (`crate::mods`), and VISE loads its
//! own plugins; [`installed`] says whether there is one. What the Vise.cs master switch did for the mods as a whole (turning
//! VISE off paused every mod and turning it on brought them back) is kept for the built-in mods:
//! [`set_enabled`] pauses them all, remembering which were on, and puts exactly those back
//! (Menyoo DX12 too, once the Mods page installed it: it is a switch like the built-in ones).

use super::{Package, mods};

/// Ignition's loader (for the page's text only).
pub const REPO: &str = "letilav0/VISE";
pub const STATUS: &str = "from the mods folder";
pub const WHY: &str = "Mangrove does not download VISE. A VISE folder put in the mods folder (mods\\VISE\\ with vise_core.dll, ViceHook.dll and plugins\\) is started by the game and loads its own plugins; it has its switch on the Mods page like the other mods-folder mods.";

/// Whether the mods folder has a VISE install (a subfolder with `vise_core.dll` at its top).
pub fn installed(pkg: &Package) -> bool {
    mods::vise_folder(&pkg.root).is_some()
}

/// The master switch is on while no built-in mod is paused by it.
pub fn enabled(pkg: &Package) -> bool {
    enabled_in(pkg, &mods::hold_file())
}

pub fn enabled_in(pkg: &Package, hold: &std::path::Path) -> bool {
    !hold.is_file() || mods::list(pkg).iter().any(|e| e.on)
}

/// Pauses every built-in mod that is on (writing their ids to a file) or brings back the ones
/// paused. Returns how many changed.
pub fn set_enabled(pkg: &Package, on: bool) -> Result<usize, String> {
    set_enabled_in(pkg, on, &mods::hold_file())
}

pub fn set_enabled_in(pkg: &Package, on: bool, hold: &std::path::Path) -> Result<usize, String> {
    if on {
        let text = std::fs::read_to_string(hold).unwrap_or_default();
        let mut n = 0;
        for id in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            // a mods-folder mod removed while paused has nothing to come back to
            match mods::set_enabled(pkg, id, true) {
                Ok(()) => n += 1,
                Err(e) if e.starts_with("no mod") => {}
                Err(e) => return Err(e),
            }
        }
        let _ = std::fs::remove_file(hold);
        Ok(n)
    } else {
        let on_now: Vec<String> = mods::list(pkg).into_iter().filter(|e| e.on).map(|e| e.id).collect();
        // Kept before anything is turned off, so a failure part-way loses nothing.
        let mut keep = std::fs::read_to_string(hold).unwrap_or_default();
        for id in &on_now {
            if !keep.lines().any(|l| l.trim() == id) {
                keep.push_str(&format!("{id}\n"));
            }
        }
        if let Some(d) = hold.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        crate::play::launcher::ini::write_atomic(hold, keep.as_bytes()).map_err(|e| e.to_string())?;
        for id in &on_now {
            mods::set_enabled(pkg, id, false)?;
        }
        Ok(on_now.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn pausing_remembers_what_was_on_and_puts_back_only_that() {
        let d = temp("vise");
        std::fs::write(d.join("options.ini"), "console = x\n").unwrap();
        let pkg = Package::with(&d, None, &d.join("data"));
        let hold = d.join("paused.txt");
        mods::set_enabled(&pkg, "first-person", false).unwrap();
        assert!(!installed(&pkg));
        // a mods-folder mod is paused with the built-in ones
        std::fs::create_dir_all(d.join("mods")).unwrap();
        std::fs::write(d.join("mods").join("Trainer.asi"), b"MZ").unwrap();
        assert_eq!(set_enabled_in(&pkg, false, &hold).unwrap(), 4);
        assert!(mods::list(&pkg).iter().all(|e| !e.on));
        assert!(!enabled_in(&pkg, &hold));
        assert_eq!(set_enabled_in(&pkg, true, &hold).unwrap(), 4);
        let on: Vec<String> = mods::list(&pkg).into_iter().filter(|e| e.on).map(|e| e.id).collect();
        assert_eq!(on, ["money-menu", "pc-icons", mods::SWAP_ENGINE, "file:Trainer.asi"], "first person stays off");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_vise_folder_in_the_mods_folder_counts_as_installed() {
        let d = temp("vise-installed");
        let pkg = Package::with(&d, None, &d.join("data"));
        assert!(!installed(&pkg));
        std::fs::create_dir_all(d.join("mods").join("VISE").join("plugins")).unwrap();
        std::fs::write(d.join("mods").join("VISE").join("plugins").join("x.asi"), b"MZ").unwrap();
        assert!(!installed(&pkg), "plugins without VISE's core");
        std::fs::write(d.join("mods").join("VISE").join("vise_core.dll"), b"MZ").unwrap();
        assert!(installed(&pkg));
        let _ = std::fs::remove_dir_all(&d);
    }
}
