//! Native mods: every `.dll` and `.asi` in the folder `LARP_MODS_DIR` names
//! is loaded into the process before the title starts. Off unless that
//! variable names a folder: there is no folder looked in by default, since
//! what loads here runs as the game does, with all its rights. Each file
//! is logged (loaded, failed with the Windows error, or left to its plugin
//! host).
//!
//! The `.asi` files beside a plugin host ([`ASI_HOSTS`], ViceHook) are left
//! to that host, which loads them itself once it has loaded; if it fails to
//! load, they are loaded here as without it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Plugin hosts that load the `.asi` files beside them themselves.
const ASI_HOSTS: &[&str] = &["vicehook.dll"];

/// What happened to one mod file in [`load_folders`].
#[derive(Debug, PartialEq, Eq)]
enum ModEvent {
    /// Loaded.
    Loaded(PathBuf),
    /// `LoadLibraryW` failed with this Windows error.
    Failed(PathBuf, u32),
    /// An `.asi` beside a plugin host that loaded: the host loads it. Loaded
    /// here as well, it would run twice, or fail with error 126 when it sorts
    /// before the host DLL it imports.
    LeftToHost { asi: PathBuf, host: PathBuf },
}

fn load_library(path: &Path) -> Result<(), u32> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
        fn GetLastError() -> u32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: a NUL-terminated UTF-16 path; the module stays loaded for the process.
    let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
    if handle.is_null() {
        // SAFETY: a plain query of this thread's last error.
        Err(unsafe { GetLastError() })
    } else {
        Ok(())
    }
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// Loads the mods of `folders` (each one's `.dll` and `.asi` files, the
/// folders in order) with `load`, by file name within a folder, a file
/// name already seen in an earlier folder skipped, and tells `event` what
/// happened to each. In a folder with a plugin host, the `.asi` files wait
/// for the host's result: left to the host once it has loaded, else loaded
/// after it, as without a host.
fn load_folders(folders: Vec<Vec<PathBuf>>, mut load: impl FnMut(&Path) -> Result<(), u32>, mut event: impl FnMut(ModEvent)) {
    let lower = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut load_one = |path: PathBuf, event: &mut dyn FnMut(ModEvent)| -> bool {
        match load(&path) {
            Ok(()) => {
                event(ModEvent::Loaded(path));
                true
            }
            Err(code) => {
                event(ModEvent::Failed(path, code));
                false
            }
        }
    };
    for mut files in folders {
        files.sort();
        let host = files
            .iter()
            .find(|p| lower(p).is_some_and(|n| ASI_HOSTS.contains(&n.as_str()) && !seen.contains(&n)))
            .cloned();
        let mut waiting: Vec<PathBuf> = Vec::new();
        let mut host_loaded = false;
        for path in files {
            let Some(name) = lower(&path) else { continue };
            if !seen.insert(name) {
                continue;
            }
            if host.is_some() && has_ext(&path, "asi") {
                waiting.push(path);
            } else if host.as_ref() == Some(&path) {
                host_loaded = load_one(path, &mut event);
            } else {
                load_one(path, &mut event);
            }
        }
        for asi in waiting {
            match &host {
                Some(host) if host_loaded => event(ModEvent::LeftToHost { asi, host: host.clone() }),
                _ => {
                    load_one(asi, &mut event);
                }
            }
        }
    }
}

/// The folders `LARP_MODS_DIR` names: one, or several separated by `;`.
fn mod_dirs(value: Option<&str>) -> Vec<PathBuf> {
    value
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Loads the `.dll` and `.asi` mods of the folders `LARP_MODS_DIR` names
/// ([`load_folders`]); nothing when it is unset. Call before the title is
/// mapped and started.
pub fn load_mods() {
    let value = std::env::var("LARP_MODS_DIR").ok();
    let dirs = mod_dirs(value.as_deref());
    if dirs.is_empty() {
        tracing::debug!("mods: none loaded (LARP_MODS_DIR names no folder)");
        return;
    }
    let folders: Vec<Vec<PathBuf>> = dirs
        .iter()
        .filter_map(|dir| match std::fs::read_dir(dir) {
            Ok(entries) => Some(
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file() && (has_ext(p, "dll") || has_ext(p, "asi")))
                    .collect(),
            ),
            Err(e) => {
                tracing::warn!(folder = %dir.display(), error = %e, "mods: the folder LARP_MODS_DIR names is not readable");
                None
            }
        })
        .collect();
    tracing::info!(
        folders = %dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join("; "),
        files = folders.iter().map(Vec::len).sum::<usize>(),
        "mods: native code from these folders is loaded into the game's process (LARP_MODS_DIR)"
    );
    load_folders(folders, load_library, |event| match event {
        ModEvent::Loaded(path) => {
            tracing::info!(path = %path.display(), "mod loaded");
            println!("mod            loaded {}", path.display());
        }
        ModEvent::Failed(path, code) => {
            tracing::warn!(path = %path.display(), error = code, "mod not loaded (Windows error); running without it");
            println!("mod            not loaded (Windows error {code}): {}", path.display());
        }
        ModEvent::LeftToHost { asi, host } => {
            tracing::info!(path = %asi.display(), host = %host.display(), "mod left to its plugin host, which loads it");
            println!("mod            left to {}: {}", host.display(), asi.display());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{ModEvent, load_folders, mod_dirs};
    use std::path::PathBuf;

    fn run(folders: Vec<Vec<&str>>, fail: &[&str]) -> Vec<ModEvent> {
        let folders = folders.into_iter().map(|f| f.into_iter().map(PathBuf::from).collect()).collect();
        let mut events = Vec::new();
        load_folders(folders, |p| if fail.iter().any(|f| p.ends_with(f)) { Err(126) } else { Ok(()) }, |e| events.push(e));
        events
    }

    #[test]
    fn no_folder_unless_one_is_named() {
        assert!(mod_dirs(None).is_empty());
        assert!(mod_dirs(Some("")).is_empty());
        assert!(mod_dirs(Some(" ; ")).is_empty());
        assert_eq!(mod_dirs(Some("D:\\mods; E:\\more")), [PathBuf::from("D:\\mods"), PathBuf::from("E:\\more")]);
    }

    #[test]
    fn loads_dlls_and_asis_and_skips_duplicate_names() {
        let events = run(vec![vec!["a/menu.dll", "a/trainer.asi"], vec!["b/MENU.dll", "b/other.dll"]], &[]);
        assert_eq!(
            events,
            vec![
                ModEvent::Loaded("a/menu.dll".into()),
                ModEvent::Loaded("a/trainer.asi".into()),
                ModEvent::Loaded("b/other.dll".into()),
            ]
        );
    }

    #[test]
    fn asis_beside_vicehook_are_left_to_it_unless_it_fails() {
        let events = run(vec![vec!["m/x.asi", "m/ViceHook.dll"]], &[]);
        assert_eq!(
            events,
            vec![
                ModEvent::Loaded("m/ViceHook.dll".into()),
                ModEvent::LeftToHost { asi: "m/x.asi".into(), host: "m/ViceHook.dll".into() },
            ]
        );
        let events = run(vec![vec!["m/x.asi", "m/ViceHook.dll"]], &["ViceHook.dll"]);
        assert_eq!(events, vec![ModEvent::Failed("m/ViceHook.dll".into(), 126), ModEvent::Loaded("m/x.asi".into())]);
    }
}
