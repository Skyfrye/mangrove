//! The mod's settings: `protagonist-swap.ini` beside the DLL, read again every second while the game
//! runs, and set from the F5 menu (which writes the file). For each of the two leads: which
//! character's look they wear, and which of that character's looks.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::Relaxed};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wardrobe {
    Off,
    On,
    Auto,
}

/// A character a lead can wear the look of: the name in the file, the name in the menu, and the
/// game's 64-bit key of the character's model (0: the lead as the game has them). The keys are
/// those of Menyoo DX12 3.1.0's names.json (MIT), whose keys for cs_vicki and the two leads are
/// the ones this mod had already.
pub struct Character {
    pub id: &'static str,
    pub name: &'static str,
    pub key: u64,
}

/// The leads: 0 Lucia, 1 Jason.
pub const LEADS: usize = 2;

const LUCIA_AS: &[Character] = &[
    Character { id: "lucia", name: "Lucia (herself)", key: 0 },
    Character { id: "vicki", name: "Vicki", key: 0x6307_3d1e_e4a0_783a },
    Character { id: "mandy", name: "Mandy", key: 0x9546_0bfd_b390_7738 },
    Character { id: "baelux", name: "Bae-Luxe", key: 0x83b2_f7d6_6155_d398 },
    Character { id: "roxy", name: "Roxy", key: 0x607d_06da_3e30_8a2c },
];
const JASON_AS: &[Character] = &[
    Character { id: "jason", name: "Jason (himself)", key: 0 },
    Character { id: "cal", name: "Cal", key: 0x78b2_6fde_4636_0cd8 },
    Character { id: "boobie", name: "Boobie Ike", key: 0x1ac3_3233_2a7e_7c3f },
    Character { id: "drequan", name: "Dre'Quan", key: 0x7bec_e054_2858_499b },
    Character { id: "raul", name: "Raul", key: 0x0520_920f_df95_1443 },
    Character { id: "brian", name: "Brian Heder", key: 0xb691_2a80_ed6c_91a8 },
];

/// The characters offered for a lead.
pub fn roster(lead: usize) -> &'static [Character] {
    if lead == 0 { LUCIA_AS } else { JASON_AS }
}

/// Both leads start as themselves; a character is chosen in the menu.
static CHARACTER: [AtomicUsize; LEADS] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static LOOK: [AtomicUsize; LEADS] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// On unless the file says off: Lucia's 2 (the wardrobe's things go on, an outfit made for
/// Lucia herself does not), Jason's 1.
static WARDROBE: [AtomicU8; LEADS] = [AtomicU8::new(2), AtomicU8::new(1)];
static RESTORE: AtomicBool = AtomicBool::new(false);
/// "Swap places" (alpha 1.3): the character a lead plays as is shown as that lead wherever the
/// game has them, so that no scene shows the same character twice (off unless the file or the
/// menu says on).
static PLACES: AtomicBool = AtomicBool::new(false);
/// Held while the file is read or written, so that a read never puts back what the menu has
/// just changed.
static FILE: Mutex<()> = Mutex::new(());

pub fn character_index(lead: usize) -> usize {
    CHARACTER[lead].load(Relaxed).min(roster(lead).len() - 1)
}

pub fn character(lead: usize) -> &'static Character {
    &roster(lead)[character_index(lead)]
}

pub fn look(lead: usize) -> usize {
    LOOK[lead].load(Relaxed)
}

/// Whether the game's own composed outfits (its wardrobe, barber, shops, a save's) go on a
/// lead who wears a character. AUTO is Lucia's only; for Jason it counts as ON.
pub fn wardrobe(lead: usize) -> Wardrobe {
    match WARDROBE[lead].load(Relaxed) {
        1 => Wardrobe::On,
        2 => Wardrobe::Auto,
        _ => Wardrobe::Off,
    }
}

/// The mod off: nobody is dressed in another look, and Lucia gets her own look back.
pub fn restore() -> bool {
    RESTORE.load(Relaxed)
}

/// Whether the character a lead plays as is shown as that lead (the two swap places).
pub fn swap_places() -> bool {
    PLACES.load(Relaxed)
}

const HEAD: &str = "\
; The Protagonist Swap mod (standalone DLL). Read again while the game runs.
; F5 in the game opens the menu, where all of these are set; its changes are written here.
; mod: on, or off (both leads as the game has them).
; lucia: lucia (herself), vicki, mandy, baelux, roxy.   lucia_look: that character's outfit, from 0.
; wardrobe: off (always the look above) or on (the game's wardrobe, barber and shops on Lucia).
; jason_wardrobe: off or on, the same for Jason.
; jason: jason (himself), cal, boobie, drequan, raul, brian.   jason_look: that character's outfit, from 0.
; swap_places: on, the character a lead plays as is shown as that lead (no doubles in scenes); off, as the game has them.
";

pub fn file() -> Option<PathBuf> {
    crate::SELF_PATH.get().map(|p| p.with_file_name("protagonist-swap.ini"))
}

fn text_now() -> String {
    let head: String = HEAD.lines().map(|l| format!("{l}\r\n")).collect();
    format!(
        "{head}mod = {}\r\nlucia = {}\r\nlucia_look = {}\r\nwardrobe = {}\r\njason = {}\r\njason_look = {}\r\njason_wardrobe = {}\r\nswap_places = {}\r\n",
        if restore() { "off" } else { "on" },
        character(0).id,
        look(0),
        if wardrobe(0) == Wardrobe::Off { "off" } else { "on" },
        character(1).id,
        look(1),
        if wardrobe(1) == Wardrobe::Off { "off" } else { "on" },
        if swap_places() { "on" } else { "off" },
    )
}

fn summary() -> String {
    format!(
        "settings: mod {}, Lucia as {} look {}, wardrobe {:?}, Jason as {} look {}, wardrobe {:?}, swap places {}",
        if restore() { "OFF" } else { "ON" },
        character(0).name,
        look(0),
        wardrobe(0),
        character(1).name,
        look(1),
        wardrobe(1),
        if swap_places() { "ON" } else { "OFF" }
    )
}

/// Reads the file (writing one if there is none). Returns a line for the log when something
/// changed.
pub fn reload() -> Option<String> {
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    let path = file()?;
    if !path.exists() {
        let _ = std::fs::write(&path, text_now());
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let before = summary();
    for line in text.lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase());
        let number = v.parse::<usize>().ok().filter(|n| *n < 64);
        let named = |lead: usize| roster(lead).iter().position(|c| c.id == v);
        match k.as_str() {
            "mod" => RESTORE.store(matches!(v.as_str(), "off" | "0"), Relaxed),
            "wardrobe" | "lucia_wardrobe" => WARDROBE[0].store(
                match v.as_str() {
                    // "on" is what "auto" was (and "auto" is still read): the menu has
                    // only OFF and ON for Lucia since 0.6.0.
                    "on" | "1" | "auto" => 2,
                    _ => 0,
                },
                Relaxed,
            ),
            "jason_wardrobe" => WARDROBE[1].store(if matches!(v.as_str(), "off" | "0") { 0 } else { 1 }, Relaxed),
            "swap_places" => PLACES.store(matches!(v.as_str(), "on" | "1"), Relaxed),
            // `look` is alpha 4.0's name for Lucia's.
            "look" | "lucia_look" => {
                if let Some(n) = number {
                    LOOK[0].store(n, Relaxed);
                }
            }
            "jason_look" => {
                if let Some(n) = number {
                    LOOK[1].store(n, Relaxed);
                }
            }
            "lucia" => {
                if let Some(i) = named(0) {
                    CHARACTER[0].store(i, Relaxed);
                }
            }
            "jason" => {
                if let Some(i) = named(1) {
                    CHARACTER[1].store(i, Relaxed);
                }
            }
            _ => {}
        }
    }
    let after = summary();
    (after != before).then_some(after)
}

/// The menu's changes: applied at once and written to the file, so the next start keeps them.
///
/// A look picked in the menu is kept: the lead's wardrobe goes off with it, so that the game's
/// own outfit is not laid over the look the next time the game dresses the lead or a save is
/// loaded (2026-12-05: outfit 12 picked with the wardrobe on was back under the save's clothes
/// fifteen seconds later, and again after every load, while the menu still said 12). Turning
/// the wardrobe on in the menu gives the clothes back to the game. The last of the two wins.
pub fn set_look(lead: usize, n: usize) {
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    LOOK[lead].store(n.min(63), Relaxed);
    WARDROBE[lead].store(0, Relaxed);
    save();
}

/// Another character for a lead: their looks are numbered anew, so the look goes back to 0.
pub fn set_character(lead: usize, index: usize) {
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    CHARACTER[lead].store(index.min(roster(lead).len() - 1), Relaxed);
    LOOK[lead].store(0, Relaxed);
    save();
}

pub fn set_wardrobe(lead: usize, w: Wardrobe) {
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    WARDROBE[lead].store(
        match w {
            Wardrobe::Off => 0,
            Wardrobe::On => 1,
            Wardrobe::Auto => 2,
        },
        Relaxed,
    );
    save();
}

pub fn set_swap_places(on: bool) {
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    PLACES.store(on, Relaxed);
    save();
}

pub fn set_restore(off: bool) {
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    RESTORE.store(off, Relaxed);
    save();
}

/// Writes the file with the current values (to a new file, then put in place, so that a read
/// never sees half of it). Called with [`FILE`] held.
fn save() {
    let Some(path) = file() else { return };
    let tmp = path.with_extension("ini.new");
    if std::fs::write(&tmp, text_now()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}
