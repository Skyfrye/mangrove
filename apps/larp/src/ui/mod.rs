// Ported from Ignition's Program.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The launcher window: a Rust port of Ignition's UI core (C#, WinForms; MIT, (c) 2026 zro; see
//! `licenses/IGNITION-MIT.txt`), renamed Mangrove. One file per C# file where sensible; see `README.md`
//! for the framework the page ports build on.
//!
//! | C# | Rust |
//! |----|------|
//! | `Native.cs`, `Program.cs` (the parts that apply) | `window.rs`, `package.rs` |
//! | `GdiBitmap.cs` | `gdi.rs` (and `gdip.rs`: System.Drawing's GDI+) |
//! | `Design.cs` | `design.rs` |
//! | `Animation.cs` | `anim.rs` |
//! | `Lang.cs`, `lang\*.txt` | `lang.rs`, `lang/*.txt` |
//! | `Controls.cs`, `Shell.cs` | `controls.rs`, `tile.rs`, `sidebar.rs`, `hero.rs`, `theme.rs` |
//! | `MainForm*.cs` | `main_form.rs`, `window.rs` |
//! | Launcher do Rafa's `MainWindow.axaml` (RParagon, MIT) | `rafa.rs`, `rafa_configure.rs`, `rafa_pages.rs` |
#![allow(dead_code, clippy::too_many_arguments, clippy::many_single_char_names, clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, clippy::cast_possible_wrap)]

pub mod accounts_window;
pub mod anim;
pub mod art;
pub mod best_page;
pub mod build_chooser;
pub mod changelog;
pub mod controls;
pub mod controls_window;
pub mod design;
pub mod dialog;
pub mod doc;
pub mod gdi;
pub mod gdip;
pub mod hero;
pub mod kit;
pub mod lang;
pub mod logic;
pub mod main_form;
pub mod mark;
pub mod mods_kit;
pub mod menyoo_page;
pub mod mods_page;
pub mod package;
pub mod page;
pub mod pages;
pub mod rafa;
pub mod rafa_configure;
pub mod rafa_pages;
pub mod reshade_page;
pub mod save_browser;
pub mod save_window;
pub mod saves_page;
pub mod settings_page;
pub mod shells;
pub mod shot;
pub mod sidebar;
pub mod splash;
pub mod splash_scene;
pub mod survey_dialog;
pub mod theme;
pub mod tile;
pub mod update_ui;
pub mod window;

pub use window::Outcome;

/// Opens the window and waits for it (`mangrove.exe` with no arguments). Any error, a panic included (one
/// in the window's procedures closes the window), comes back as `Err`: the caller's dialogs follow.
pub fn show(game_dir: &std::path::Path, series_s: bool) -> Result<Outcome, String> {
    std::panic::catch_unwind(|| {
        let ini = package::read_ini(&package::launcher_ini());
        lang::load(ini.get("language").map_or("auto", String::as_str));
        window::run(logic::PlayModel::read(game_dir, series_s))
    })
    .unwrap_or_else(|p| Err(format!("the window stopped on an error of its own ({})", window::panic_text(p.as_ref()))))
}
