// Ported from Ignition's MainForm.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The non-UI facts the window shows. The sibling agent's `ui_logic` module (branch `ign-logic`) owns the
//! real versions of these; until it is merged they are small stubs behind these functions, so the window
//! compiles and draws on its own. Each stub says what it is to be replaced by.

use std::path::Path;

/// What the Play page and the shells show about this PC's package.
#[derive(Clone, Debug)]
pub struct PlayModel {
    /// The game's folder (`Package.GameDir`).
    pub game_dir: String,
    /// The folder holds the game's exe (`Package.IsGameDir`).
    pub game_ok: bool,
    /// The frame rate the Play page's line says (`FpsShown`).
    pub fps: u32,
    /// The build line ("larp v1.2.4" in the original): this program's build.
    pub build: String,
    /// All play time so far, seconds (`launcher.ini`'s `play_seconds`).
    pub play_seconds: u64,
    /// When it was last played ("Today, 21:40", `LastPlayedText`), None: never.
    pub last_played: Option<String>,
    pub series_s: bool,
    /// The account's name (`Accounts.Current`).
    pub account: String,
}

impl PlayModel {
    /// What the Play page shows, read from the game folder, the play ledger and history, and the accounts.
    pub fn read(game_dir: &Path, series_s: bool) -> PlayModel {
        // the play time: the ledger of sessions (`sessions.rs`), made once from the two logs the game's folder keeps
        crate::sessions::import_once(&game_dir.join("mangrove-logs"));
        // (with the games the play history has from other starts, as the Reports page counts them)
        let (play_seconds, last, _) = crate::sessions::totals_all();
        PlayModel {
            game_dir: game_dir.display().to_string(),
            game_ok: game_dir.join("game_scarlett_master.exe").is_file(),
            fps: 60,
            build: crate::summary::build_stamp(),
            play_seconds,
            last_played: last.and_then(|end| crate::sessions::last_played_text(&end, crate::sessions::now_utc())),
            series_s,
            account: crate::ui_logic::accounts::current().name,
        }
    }
}

/// The build this launcher belongs to, as the Rafa sidebar shows it: "build 58" (else "v0.1.0" without a build number).
pub fn build_label() -> String {
    option_env!("MANGROVE_BUILD").map_or_else(|| format!("v{}", env!("CARGO_PKG_VERSION")), |b| format!("build {b}"))
}

/// `Tools.Duration`: "1 h 05 min", "12 min", "40 s".
pub fn duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min")
    } else {
        format!("{s} s")
    }
}

/// `Package.IsGameDir`.
pub fn is_game_dir(dir: &str) -> bool {
    !dir.trim().is_empty() && Path::new(dir.trim()).join("game_scarlett_master.exe").is_file()
}
