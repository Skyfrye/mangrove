//! The F6 "Money" menu for the single-player story mode (Xbox Series 1.0.2.1 only).
//!
//! Wallet, bank and stash cash are read and changed through the game's own inventory functions,
//! ported to Rust from Kerosene's `src/wallet.cpp` (ACDevkit/Kerosene, MIT), which credits
//! KillianG/gta6-mod-sdk `src/game/wallet.cpp` (MIT) and letilav0/VISE
//! `plugins/vise-menu/src/scarlett_runtime.cpp` (MIT). The menu follows the F5 Protagonist Swap
//! menu's pattern (`larp-protagonist-swap`).
//!
//! Nothing hooks the game and nothing scans or ticks: a game call is made only when a menu row
//! is pressed, queued by the menu and run on the game's script thread by the tick, every call guarded against faults ([`guard`]), and nothing
//! is called at all unless the image's timestamp, size and signatures match ([`wallet::verify`]).
//! `LARP_MONEY_MENU=0` leaves it out.

#![allow(clippy::missing_safety_doc)]

mod guard;
mod ui;
pub mod wallet;

/// Whether the title mapped at `base` is the build the addresses are for; the reason if not.
pub fn bind(base: usize) -> Result<(), String> {
    wallet::bind(base)
}

/// Run once per game frame on the game's script thread (the tick): does the action a menu
/// press queued, with every guard.
pub fn tick() {
    ui::tick();
}

/// Starts the menu's thread (F6, or RB + D-pad Left on an Xbox pad). Call after [`bind`].
pub fn start() -> Result<(), String> {
    ui::start()
}

/// The menu's key on or off while the game runs (Menyoo's Mods submenu): off closes the menu and
/// F6 does nothing until it is on again.
pub fn set_enabled(on: bool) {
    ui::set_enabled(on);
}

/// Whether the menu's thread runs (it was started and its window made).
pub fn started() -> bool {
    ui::started()
}
