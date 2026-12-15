//! The mod switches' door for a menu in another module of the same process: Mangrove's Menyoo
//! DX12 plugin (`crates/mangrove-menyoo-plugin`, the trainer's "Mods" submenu) lists the mods and
//! turns them on or off through this table, which the game's program implements over the one
//! store the launcher's Mods page uses too (`ui_logic::mods` in `apps/larp`: options.ini's
//! `switches`, `pc_icons` and `mods_off`).
//!
//! The pattern is the swap engine's (`larp_protagonist_swap::api`): the table is a `static` in the
//! game's program, its address handed over in the process's environment as [`ENV`] (`0x` and the
//! address in hex), set before Menyoo loads. The plugin checks that the address lies in the game's
//! program and that the table begins with [`MAGIC`], a [`VERSION`] it knows and a size at least
//! its own before it calls anything. The fields are only ever appended to.
//!
//! The list is made once, the first time it is asked for: the built-in mods (Money menu, First
//! person, PC key icons, the Protagonist Swap engine, Menyoo DX12 once installed) and every
//! `.dll` / `.asi` of the Mangrove folder's `mods\`. A switch that can take effect in the running
//! game does ([`live`](ModsTable::live)); the others are stored and count at the next start.
//! Nothing is unloaded while the game runs.

use std::ffi::c_char;

/// The environment variable that holds the table's address.
pub const ENV: &str = "MANGROVE_MODS_TABLE";
pub const MAGIC: [u8; 8] = *b"MGMODS\0\x01";
pub const VERSION: u32 = 1;

/// [`ModsTable::set_on`]'s answers: stored and in effect now.
pub const NOW: i32 = 1;
/// Stored; counts at the next start of the game.
pub const NEXT_START: i32 = 0;
/// No mod at that place.
pub const BAD_ARG: i32 = -4;
/// The store (options.ini) could not be written; nothing changed. The game's log says why.
pub const NOT_SAVED: i32 = -5;

#[repr(C)]
pub struct ModsTable {
    pub magic: [u8; 8],
    pub version: u32,
    /// `size_of::<ModsTable>()` of the program that made it.
    pub size: u32,
    /// How many mods the list has.
    pub count: extern "C" fn() -> u32,
    /// A mod's id as the store names it (`money-menu`, `file:Trainer.asi`), NUL-ended, kept for
    /// the process's life (null for a place that is not in the list).
    pub id: extern "C" fn(index: u32) -> *const c_char,
    /// Its name as the menus show it ("Money menu", "Trainer.asi"), NUL-ended.
    pub name: extern "C" fn(index: u32) -> *const c_char,
    /// One line on what it is and when a change counts, NUL-ended.
    pub description: extern "C" fn(index: u32) -> *const c_char,
    /// 1 when it is on in the store (what the next start uses, and the running game too for a
    /// live switch), 0 when off, -1 for a bad place.
    pub is_on: extern "C" fn(index: u32) -> i32,
    /// Turns it on (`on` not 0) or off in the store, and in the running game when the switch is
    /// live: [`NOW`], [`NEXT_START`], [`BAD_ARG`] or [`NOT_SAVED`].
    pub set_on: extern "C" fn(index: u32, on: i32) -> i32,
    /// 1 when a change of this switch takes effect in the running game, 0 when at the next start.
    pub live: extern "C" fn(index: u32) -> i32,
}
