//! Ignition's logic in Rust, for Mangrove.
//!
//! A file-by-file port of the non-UI part of Ignition (a C# launcher by zro, MIT, (c) 2026, commit
//! ed653a59: the design and the logic only). One Rust file per C# file with the same name in
//! snake_case; what a page needs from `Package`, `LarpSettings`, `Saves` and the others is here
//! with the same names and shapes, onto Mangrove's own files (options.ini, bindings.ini,
//! settings.ini in `%LOCALAPPDATA%\mangrove\data\<title id>`, `mangrove-logs` in the game's folder).
//!
//! Nothing here draws or opens a window: the pages (`crate::play::launcher::pages`) call it.
//! Where the program already did the work (`launcher::ini`, `launcher::saves`, `builds`,
//! `history`, `autoset`, `pcscan`) the module wraps it instead of copying it. `README.md` in this
//! folder is the API and the list of what was left out. Darner.cs and DarnerSettings.cs are not
//! ported: Darner is another runtime.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

pub mod accounts;
pub mod best;
pub mod build_metrics;
pub mod carry;
pub mod crash_help;
pub mod dilih_keymap;
pub mod key_edits;
pub mod discord_presence;
pub mod exe_identity;
pub mod extras;
pub mod fork_launch;
pub mod game_window;
pub mod github;
pub mod hardware;
pub mod larp_settings;
pub mod menyoo;
pub mod modes;
pub mod mod_install;
pub mod mods;
pub mod mouse_lock;
pub mod process_list;
pub mod questionnaire;
pub mod quit_hotkey;
pub mod reshade;
pub mod saves;
pub mod setup;
pub mod shell;
pub mod updater;
pub mod vise;

/// The title's executable (Ignition's `Package.GameExeName`).
pub const GAME_EXE_NAME: &str = crate::play::TITLE_EXE;
/// The title's id: the folder under data\ that holds settings.ini and saves\.
pub const TITLE_ID: &str = crate::play::TITLE_ID;
/// Mangrove's program name.
pub const APP_NAME: &str = "Mangrove";
/// The one repository builds and updates come from.
pub const REPO: &str = crate::builds::REPO;

static RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// One piece of work on another thread that PLAY waits for (a download, an install, a save change): counted
/// from [`Running::start`] until it is dropped, on that thread, whether the work ended or panicked.
#[must_use]
pub struct Running(());

impl Running {
    pub fn start() -> Running {
        RUNNING.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Running(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Whether such work is still running (the window's PLAY waits; the game must not start over a half
/// written save or build).
pub fn busy() -> bool {
    RUNNING.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// `%LOCALAPPDATA%` (empty path when it is not set).
pub fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default()
}

/// `%LOCALAPPDATA%\mangrove`: Mangrove's own home.
pub fn home() -> PathBuf {
    local_app_data().join("mangrove")
}

/// The package: Ignition's `Package` (where its files are), onto Mangrove's. `root` is the folder
/// of options.ini and bindings.ini; `game_dir` the game's folder when it is known.
#[derive(Clone, Debug)]
pub struct Package {
    pub root: PathBuf,
    pub game_dir: Option<PathBuf>,
    /// The user's data folder (the one that holds `<title id>`); the current account's.
    pub data: PathBuf,
}

impl Package {
    /// The package at `root`; the game's folder from options.ini, the data of the current account.
    pub fn new(root: &Path) -> Package {
        let mut p = Package { root: root.to_owned(), game_dir: None, data: home().join("data") };
        p.game_dir = p.read_game_dir();
        p.data = accounts::data_dir(&p, &home().join("data"));
        p
    }

    /// A package with every place named (tests, and callers that know them).
    pub fn with(root: &Path, game_dir: Option<&Path>, data: &Path) -> Package {
        Package { root: root.to_owned(), game_dir: game_dir.map(Path::to_owned), data: data.to_owned() }
    }

    pub fn options_ini(&self) -> PathBuf {
        self.root.join("options.ini")
    }
    pub fn bindings_ini(&self) -> PathBuf {
        self.root.join("bindings.ini")
    }
    /// The title's data: `data\<title id>`.
    pub fn title_data(&self) -> PathBuf {
        self.data.join(TITLE_ID)
    }
    pub fn settings_ini(&self) -> PathBuf {
        self.title_data().join("settings.ini")
    }
    pub fn saves_dir(&self) -> PathBuf {
        self.title_data().join("saves")
    }
    /// The save backups (beside data\, as the launcher keeps them).
    pub fn backups_dir(&self) -> PathBuf {
        self.data.parent().unwrap_or(&self.data).join("backups")
    }
    /// `<game>\mangrove-logs`, or None while the game's folder is not known.
    pub fn logs_dir(&self) -> Option<PathBuf> {
        self.game_dir.as_ref().map(|g| g.join(crate::play::LOG_FOLDER))
    }
    pub fn log_file(&self) -> Option<PathBuf> {
        self.logs_dir().map(|d| d.join("play.log"))
    }
    /// `<game>\mangrove-run`, where the program runs the game from and where ReShade goes.
    pub fn run_dir(&self) -> Option<PathBuf> {
        self.game_dir.as_ref().map(|g| g.join(crate::play::RUN_FOLDER))
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }

    /// options.ini's `game_dir`, when it names a folder with the game in it.
    pub fn read_game_dir(&self) -> Option<PathBuf> {
        let ini = crate::play::launcher::ini::Ini::load(&self.options_ini());
        let d = PathBuf::from(ini.get_with("game_dir", true)?.trim().trim_matches('"'));
        (!d.as_os_str().is_empty() && d.join(GAME_EXE_NAME).is_file()).then_some(d)
    }

    /// Whether the game's folder is set and has the game's program.
    pub fn game_folder_ok(&self) -> bool {
        self.game_dir.as_ref().is_some_and(|d| d.join(GAME_EXE_NAME).is_file())
    }

    /// The launcher's paths in the form the launcher's own code takes.
    pub fn paths(&self) -> crate::play::launcher::Paths {
        let game = self.game_dir.clone().unwrap_or_default();
        let logs = self.logs_dir().unwrap_or_default();
        crate::play::launcher::Paths::new(&self.root, &self.data, &logs, &game)
    }
}

/// Wide, NUL-ended text for the Windows calls.
pub(crate) fn wide0(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A scratch folder for the tests of this module tree.
#[cfg(test)]
pub(crate) fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mangrove-ui-logic-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}
