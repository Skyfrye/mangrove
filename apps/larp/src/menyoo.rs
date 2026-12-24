//! Menyoo DX12 (joeplenty's mod menu) in the game's process. The launcher's Mods page installs it
//! (the player's click: the official release downloaded on the player's PC, `ui_logic::menyoo`)
//! into the game's run folder in Menyoo's mods-folder mode: `mods\MenyooDX12.dll` beside the
//! game's program, its data in `menyooStuff\` (trainer mode), Mangrove's Story characters plugin in
//! `menyooStuff\plugins\`.
//!
//! The load route: the game loads `mods\MenyooDX12.dll` itself with `LoadLibraryW`, at the start of
//! `run`, before the title is mapped and before any D3D12 device or DXGI factory is made, when the
//! file is there and `LARP_MENYOO` is not `0`/`off`. Menyoo's docs (INSTALL.md, "mods\ Folder
//! Mode") say that loaded under a name other than dxgi.dll it hooks DXGI itself (late attach
//! included) and needs no dxgi.dll; nothing in them asks for an ASI loader's timing. So no proxy
//! dxgi.dll goes into the run folder, and the program's own imports (dxgi.dll, d3d12.dll from
//! System32 and `D3D12\`), Streamline and DLSS are loaded as without it.
//!
//! Before Menyoo loads, the process's environment gets `MANGROVE_SWAP_TABLE` (the Protagonist Swap
//! engine's function table, `larp_protagonist_swap::api`): the Story characters plugin reads it
//! when Menyoo starts it, and `MANGROVE_MODS_TABLE` (the mod switches' table, `crate::mods`) for
//! its Mods submenu. Set whether Menyoo is installed or not (it costs nothing).

use std::path::{Path, PathBuf};

/// Where the launcher puts Menyoo, relative to the game's program.
pub const DLL: &str = "mods\\MenyooDX12.dll";
/// The switch: `0` or `off` leaves Menyoo out without uninstalling it.
pub const SWITCH: &str = "LARP_MENYOO";

pub fn dll_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join(DLL)
}

/// Whether the switch's value leaves Menyoo out.
pub fn switched_off(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off"))
}

/// What to do at the start: Some(path) to load, or None with the line that says why not.
fn decide(exe_dir: Option<&Path>, switch: Option<&str>) -> Result<PathBuf, String> {
    if switched_off(switch) {
        return Err(format!("Menyoo DX12: off ({SWITCH}=0), not loaded"));
    }
    let Some(dir) = exe_dir else { return Err("Menyoo DX12: the program's folder is not known, not loaded".to_owned()) };
    let dll = dll_path(dir);
    if !dll.is_file() {
        return Err(format!("Menyoo DX12: not installed ({} is not there)", dll.display()));
    }
    Ok(dll)
}

/// At the start of `run`, before the title is mapped (`main.rs`): the swap table's address into
/// the environment, then Menyoo, when installed and not switched off.
pub fn load() {
    let table = larp_protagonist_swap::api::env_value();
    // SAFETY: the start of the run, before the title's threads and the layer's own workers exist;
    // nothing else reads or writes the environment now.
    unsafe { std::env::set_var(larp_protagonist_swap::api::ENV, &table) };
    // The mod switches' table for the plugin's Mods submenu (`crate::mods`).
    // SAFETY: as above.
    unsafe { std::env::set_var(mangrove_mods_api::ENV, crate::mods::env_value()) };
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let dll = match decide(exe_dir.as_deref(), std::env::var(SWITCH).ok().as_deref()) {
        Ok(d) => d,
        Err(line) => {
            tracing::info!("{line}");
            return;
        }
    };
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let wide: Vec<u16> = dll.as_os_str().encode_wide_nul();
    // SAFETY: a NUL-ended path; the library runs its own start (Menyoo's hooks) as any loaded DLL.
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        // SAFETY: right after the failed call, on this thread.
        let err = unsafe { GetLastError() };
        tracing::warn!("Menyoo DX12: {} did not load (Windows error {err}); the game starts without it", dll.display());
    } else {
        tracing::info!(
            "Menyoo DX12: loaded {} (module {:#x}, mods-folder mode, no dxgi.dll proxy); F7 or RB + D-pad Down opens it; Story characters: {}={table}",
            dll.display(),
            module as usize,
            larp_protagonist_swap::api::ENV
        );        // Menyoo wins over our people and cars (`larp_hle::light`) where its own settings set them.
        let ini = exe_dir.as_deref().map(|d| d.join("menyooStuff").join("menyooConfig.ini"));
        let text = ini.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        let set = larp_game::light::menyoo_population(&text);
        larp_hle::light::menyoo_sets(set.peds, set.cars, &set.said);
    }
}

trait WideNul {
    fn encode_wide_nul(&self) -> Vec<u16>;
}

impl WideNul for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain([0]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaded_only_when_installed_and_not_switched_off() {
        let d = std::env::temp_dir().join(format!("mangrove-menyoo-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert!(decide(Some(&d), None).unwrap_err().contains("not installed"));
        std::fs::create_dir_all(d.join("mods")).unwrap();
        std::fs::write(dll_path(&d), b"MZ").unwrap();
        assert_eq!(decide(Some(&d), None).unwrap(), d.join("mods").join("MenyooDX12.dll"));
        assert_eq!(decide(Some(&d), Some("")).unwrap(), dll_path(&d));
        assert_eq!(decide(Some(&d), Some("1")).unwrap(), dll_path(&d));
        for off in ["0", "off", " OFF "] {
            assert!(decide(Some(&d), Some(off)).unwrap_err().contains("LARP_MENYOO=0"), "{off}");
        }
        assert!(decide(None, None).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
