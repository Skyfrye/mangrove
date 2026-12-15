//! The swap engine's door for a menu in another module of the same process: Mangrove's Menyoo DX12
//! plugin ("Story characters", `crates/mangrove-menyoo-plugin`) lists the leads' characters and
//! picks one through this table, the same thing the F5 menu did when a row was picked
//! (`settings::set_character`, then the game's thread dresses the lead).
//!
//! The table is a `static` in the game's program. Its address is handed over in the process's
//! environment: the game sets `MANGROVE_SWAP_TABLE` (`0x` and the address in hex, [`ENV`]) before
//! it loads Menyoo, and the plugin reads it when Menyoo starts it. The plugin checks that the
//! address lies in the game's program (the process's main module) and that the table begins
//! with [`MAGIC`], its [`VERSION`] and its size before it calls anything. The fields are only
//! ever appended to.
//!
//! Every function takes a lead (0 Lucia, 1 Jason) and a place in that lead's list
//! (`settings::roster`: the lead, the main cast, the other lead, then everyone else of the 312
//! story characters by group). Nothing here changes the game until [`choose`] is called, and
//! [`choose`] does nothing while the engine is not running (`LARP_PROTAGONIST_SWAP=0`, another
//! game version): it answers [`NOT_RUNNING`].

use std::ffi::{CString, c_char};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::settings::{self, Group, LEADS};

/// The environment variable that holds the table's address.
pub const ENV: &str = "MANGROVE_SWAP_TABLE";
pub const MAGIC: [u8; 8] = *b"MGSWAP\0\x01";
pub const VERSION: u32 = 1;

/// [`choose`]'s answers.
pub const DONE: i32 = 0;
pub const NOT_RUNNING: i32 = -2;
pub const BAD_ARG: i32 = -4;

/// The groups' numbers in the table (`group`).
pub const GROUP_OWN: u32 = 0;
pub const GROUP_MAIN: u32 = 1;
pub const GROUP_SAME: u32 = 2;
pub const GROUP_UNKNOWN: u32 = 3;
pub const GROUP_OTHER: u32 = 4;

#[repr(C)]
pub struct SwapTable {
    pub magic: [u8; 8],
    pub version: u32,
    /// `size_of::<SwapTable>()` of the program that made it.
    pub size: u32,
    /// 1 while the engine runs (its hooks are placed), 0 if it is off or not for this game.
    pub running: extern "C" fn() -> i32,
    /// How many characters a lead's list has (0 for a lead that is not 0 or 1).
    pub count: extern "C" fn(lead: u32) -> u32,
    /// A character's id as the settings file names it, NUL-ended, kept for the process's life
    /// (null for a place that is not in the list).
    pub id: extern "C" fn(lead: u32, index: u32) -> *const c_char,
    /// A character's name as the menu shows it ("Vicki", "Lucia (herself)"), NUL-ended.
    pub name: extern "C" fn(lead: u32, index: u32) -> *const c_char,
    /// A character's group: [`GROUP_OWN`] .. [`GROUP_OTHER`] (u32::MAX for a bad place).
    pub group: extern "C" fn(lead: u32, index: u32) -> u32,
    /// A group's name in that lead's list, as the F5 picker headed it ("Main cast", "Women",
    /// "Others", "Men, experimental on Lucia"); the empty text for the lead's own place.
    pub group_name: extern "C" fn(lead: u32, group: u32) -> *const c_char,
    /// Whether the character is of the other kind than the lead (experimental on their skeleton).
    pub other_kind: extern "C" fn(lead: u32, index: u32) -> i32,
    /// The place the lead plays as now (0: themselves).
    pub current: extern "C" fn(lead: u32) -> u32,
    /// The lead plays as the character at `index` (0: as themselves again), written to the
    /// settings file as the F5 menu did; [`DONE`], [`NOT_RUNNING`] or [`BAD_ARG`].
    pub choose: extern "C" fn(lead: u32, index: u32) -> i32,
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Said by `start` once the hooks are placed.
pub(crate) fn set_running() {
    RUNNING.store(true, Relaxed);
}

/// The names, NUL-ended, made once: (id, name) of each place of each lead's list.
fn names() -> &'static [Vec<(CString, CString)>; LEADS] {
    static NAMES: OnceLock<[Vec<(CString, CString)>; LEADS]> = OnceLock::new();
    NAMES.get_or_init(|| {
        let make = |lead: usize| {
            settings::roster(lead)
                .iter()
                .map(|c| (CString::new(c.id).unwrap_or_default(), CString::new(c.name).unwrap_or_default()))
                .collect()
        };
        [make(0), make(1)]
    })
}

fn place(lead: u32, index: u32) -> Option<(usize, usize)> {
    let lead = lead as usize;
    (lead < LEADS && (index as usize) < settings::roster(lead).len()).then_some((lead, index as usize))
}

extern "C" fn running() -> i32 {
    i32::from(RUNNING.load(Relaxed))
}

extern "C" fn count(lead: u32) -> u32 {
    if (lead as usize) < LEADS { settings::roster(lead as usize).len() as u32 } else { 0 }
}

extern "C" fn id(lead: u32, index: u32) -> *const c_char {
    place(lead, index).map_or(std::ptr::null(), |(l, i)| names()[l][i].0.as_ptr())
}

extern "C" fn name(lead: u32, index: u32) -> *const c_char {
    place(lead, index).map_or(std::ptr::null(), |(l, i)| names()[l][i].1.as_ptr())
}

pub(crate) fn group_number(g: Group) -> u32 {
    match g {
        Group::Own => GROUP_OWN,
        Group::Main => GROUP_MAIN,
        Group::Same => GROUP_SAME,
        Group::Unknown => GROUP_UNKNOWN,
        Group::Other => GROUP_OTHER,
    }
}

extern "C" fn group(lead: u32, index: u32) -> u32 {
    place(lead, index).map_or(u32::MAX, |(l, i)| group_number(settings::group(l, i)))
}

extern "C" fn group_name(lead: u32, group: u32) -> *const c_char {
    static NAMES: OnceLock<[Vec<CString>; LEADS]> = OnceLock::new();
    let all = NAMES.get_or_init(|| {
        let make = |lead: usize| {
            [Group::Own, Group::Main, Group::Same, Group::Unknown, Group::Other]
                .iter()
                .map(|g| CString::new(crate::ui::group_name(lead, *g)).unwrap_or_default())
                .collect()
        };
        [make(0), make(1)]
    });
    match all.get(lead as usize).and_then(|v| v.get(group as usize)) {
        Some(s) => s.as_ptr(),
        None => std::ptr::null(),
    }
}

extern "C" fn other_kind(lead: u32, index: u32) -> i32 {
    place(lead, index).map_or(0, |(l, i)| i32::from(settings::other_kind(l, i)))
}

extern "C" fn current(lead: u32) -> u32 {
    if (lead as usize) < LEADS { settings::character_index(lead as usize) as u32 } else { 0 }
}

extern "C" fn choose(lead: u32, index: u32) -> i32 {
    let Some((lead, index)) = place(lead, index) else { return BAD_ARG };
    if !RUNNING.load(Relaxed) {
        return NOT_RUNNING;
    }
    // The menu that had the "Mod" switch is gone: a character picked means the mod is on.
    if settings::restore() {
        settings::set_restore(false);
        crate::log("Menyoo: the mod was off in the settings file; a character was picked, so it is on again");
    }
    settings::set_character(lead, index);
    crate::log(&format!("Menyoo: {} plays as {} (picked in Story characters)", ["Lucia", "Jason"][lead], settings::character(lead).name));
    DONE
}

/// The table (one for the process).
pub static TABLE: SwapTable = SwapTable {
    magic: MAGIC,
    version: VERSION,
    size: std::mem::size_of::<SwapTable>() as u32,
    running,
    count,
    id,
    name,
    group,
    group_name,
    other_kind,
    current,
    choose,
};

/// Whether the engine runs (its hooks are placed): for the game's program, which turns the mod
/// on and off live from Menyoo's Mods submenu.
pub fn is_running() -> bool {
    RUNNING.load(Relaxed)
}

/// The mod on or off while the game runs: the settings file's `mod = on/off`, read again by the
/// engine (off: both leads as the game has them). Does nothing while the engine is not running;
/// returns whether it ran.
pub fn set_mod_on(on: bool) -> bool {
    if !RUNNING.load(Relaxed) {
        return false;
    }
    settings::set_restore(!on);
    crate::log(&format!("Menyoo: the mod turned {} in Mods", if on { "on" } else { "off (both leads as the game has them)" }));
    true
}

/// The table's address, as [`ENV`] holds it.
pub fn table_address() -> usize {
    &TABLE as *const SwapTable as usize
}

/// [`ENV`]'s value for this process: `0x` and the table's address in hex.
pub fn env_value() -> String {
    format!("{:#x}", table_address())
}
