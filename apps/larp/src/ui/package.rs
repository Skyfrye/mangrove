// Ported from Ignition's Program.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The package's folder and launcher.ini (`Package` in `Program.cs`, the parts the UI needs).
//! The art lives in `%LOCALAPPDATA%\mangrove\art` (see `art.rs`), not in the package.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The package's folder: the program's folder, or its parent when the program sits in `bin`.
pub fn root() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin")) { dir.parent().map(Path::to_path_buf).unwrap_or(dir) } else { dir }
}

pub fn launcher_ini() -> PathBuf {
    root().join("launcher.ini")
}

/// `key = value` lines (keys in lower case), as `Package.ReadIni`.
pub fn read_ini(path: &Path) -> HashMap<String, String> {
    let mut d = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else { return d };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            d.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    d
}

/// Updates keys in the file, keeping its other lines (`Package.WriteIni`).
/// The key's last line is the one changed (the one `read_ini` takes); comments stay; the file is written
/// whole through a temporary one, and one that cannot be read is not written over.
pub fn write_ini(path: &Path, values: &[(&str, String)]) -> std::io::Result<()> {
    let old = crate::play::launcher::ini::read_text(path)?;
    let mut lines: Vec<String> = old.lines().map(str::to_owned).collect();
    for (k, v) in values {
        let at = lines.iter().rposition(|l| {
            let t = l.trim_start().trim_start_matches('\u{feff}');
            !t.starts_with([';', '#']) && t.split_once('=').is_some_and(|(a, _)| a.trim().eq_ignore_ascii_case(k))
        });
        match at {
            Some(i) => lines[i] = format!("{k} = {v}"),
            None => lines.push(format!("{k} = {v}")),
        }
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    crate::play::launcher::ini::write_atomic(path, (lines.join("\r\n") + "\r\n").as_bytes())
}

/// `%LOCALAPPDATA%\mangrove`.
pub fn app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map_or_else(|| root().join("data"), |l| PathBuf::from(l).join("mangrove"))
}
