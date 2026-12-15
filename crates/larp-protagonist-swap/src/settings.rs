//! The mod's settings: `protagonist-swap.ini` beside the DLL, read again every second while the game
//! runs, and set from the F5 menu (which writes the file). For each of the two leads: which
//! character's look they wear, and which of that character's looks.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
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
    /// b'f' a woman, b'm' a man, b'?' not told by the name; 0 for the lead.
    pub kind: u8,
}

/// The leads: 0 Lucia, 1 Jason.
pub const LEADS: usize = 2;

/// The characters seen working for each lead (by id), in the order the menu has had them: the
/// "main cast", first in the lead's list. Everyone else of `roster::ALL` follows, for both leads
/// alike (asked for on Discord, 2026-12-06 and 07: Mia, Kat, "Mathias" = cs_mattia, and a man for
/// Lucia or a woman for Jason): the lead's own kind by name, then those whose name does not tell,
/// then the other kind. The other kind is experimental: a man's look on Lucia's own skeleton has
/// stretched hands (the user, 2026-12-07); women on Lucia and men on Jason looked right. One
/// that cannot be worn is said so in the menu.
const TESTED: [&[&str]; LEADS] = [&["vicki", "mandy", "baelux", "roxy"], &["cal", "boobie", "drequan", "raul", "brian"]];
const OWN_KIND: [u8; LEADS] = [b'f', b'm'];
/// The leads' own models (player_story000_00 and _01). Each lead is offered the other one, at
/// the end of the main cast (asked for on 2026-12-07: "why can't Lucy be Jason and Jason Lucia"):
/// in Lucia's list "jason" is Jason the character, in Jason's "lucia" is Lucia.
pub const LEAD_KEYS: [u64; LEADS] = [0x6b13_b6b4_3f95_9856, 0xfbf1_dae4_1545_b75d];
static ROSTERS: [OnceLock<Vec<Character>>; LEADS] = [OnceLock::new(), OnceLock::new()];

/// The groups of a lead's list, in the list's order.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Group {
    Own,
    Main,
    Same,
    Unknown,
    Other,
}

/// The characters offered for a lead: the lead, the main cast, then all the others by group.
pub fn roster(lead: usize) -> &'static [Character] {
    ROSTERS[lead].get_or_init(|| {
        let all = crate::roster::ALL;
        let make = |c: &(&'static str, &'static str, u64, u8)| Character { id: c.0, name: c.1, key: c.2, kind: c.3 };
        let mut list = vec![Character { id: ["lucia", "jason"][lead], name: ["Lucia (herself)", "Jason (himself)"][lead], key: 0, kind: 0 }];
        list.extend(TESTED[lead].iter().filter_map(|id| all.iter().find(|c| c.0 == *id)).map(make));
        list.push(Character { id: ["jason", "lucia"][lead], name: ["Jason", "Lucia"][lead], key: LEAD_KEYS[1 - lead], kind: OWN_KIND[1 - lead] });
        let rest = |kind: u8| all.iter().filter(move |c| c.3 == kind && !TESTED[lead].contains(&c.0));
        let other = if lead == 0 { b'm' } else { b'f' };
        list.extend(rest(OWN_KIND[lead]).map(make));
        list.extend(rest(b'?').map(make));
        list.extend(rest(other).map(make));
        list
    })
}

/// The group of the character at `index` of a lead's list.
pub fn group(lead: usize, index: usize) -> Group {
    let list = roster(lead);
    let kind = list[index.min(list.len() - 1)].kind;
    if index == 0 {
        Group::Own
    } else if index <= TESTED[lead].len() + 1 {
        Group::Main
    } else if kind == OWN_KIND[lead] {
        Group::Same
    } else if kind == b'?' {
        Group::Unknown
    } else {
        Group::Other
    }
}

/// How many of a lead's list Left and Right step through on the "plays as" row: the lead and
/// the main cast. Everyone else is reached through the picker.
pub fn quick(lead: usize) -> usize {
    2 + TESTED[lead].len()
}

/// Whether the character at `index` of a lead's list is of the other kind than the lead (a man
/// for Lucia, a woman for Jason), as far as the names tell: experimental on the lead's skeleton.
pub fn other_kind(lead: usize, index: usize) -> bool {
    let list = roster(lead);
    let kind = list[index.min(list.len() - 1)].kind;
    index != 0 && kind != b'?' && kind != OWN_KIND[lead]
}

/// The characters a lead was last given in the picker (ids, newest first, five at most), kept
/// in the file: the picker shows them first.
static RECENT: Mutex<[Vec<&'static str>; LEADS]> = Mutex::new([Vec::new(), Vec::new()]);
/// EXPERIMENTAL (alpha 1.5): the lead is built from the character's own model, skeleton and
/// all, where otherwise the lead keeps their own model and wears the character's look. Off
/// unless the file or the menu says so. See `wears::build_entered`.
static BODY: [AtomicBool; LEADS] = [AtomicBool::new(false), AtomicBool::new(false)];
/// Whether the body switch is offered at all. Off since alpha 1.5 test 6: on test 4 it worked
/// (a new game with Lucia built from Raul's model and Jason from Vicki's), but the lead built
/// that way had no voice once rebuilt, no melee, and a red health bar until a save and load
/// made while playing as them (the user, 2026-12-07). Left out of the release until what a
/// playable lead's model carries can be given to the other model. The file's lines are still
/// read and kept, so turning this on brings a setting back as it was.
pub const BODY_SWITCH: bool = true;
/// TEST 22: whose moves (the brawling style) a lead built from a character's model gets:
/// 0 the lead's own, 1 the other lead's, 2 the character's own. See `wears::body_lend`.
static MOVES: [AtomicU8; LEADS] = [AtomicU8::new(0), AtomicU8::new(0)];

/// Alpha 2.2: the key that opens and closes the menu (`menu_key` in the file: F1 to F12, or a
/// Windows virtual-key code like 0x77). F5 unless the file says otherwise.
static MENU_KEY: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0x74);

pub fn menu_key() -> u16 {
    MENU_KEY.load(Relaxed)
}

/// Named keys besides F1-F12, A-Z, 0-9 and Numpad0-9.
const KEY_NAMES: [(u16, &str); 13] = [
    (0x2D, "Insert"), (0x2E, "Delete"), (0x24, "Home"), (0x23, "End"), (0x21, "PageUp"), (0x22, "PageDown"),
    (0x13, "Pause"), (0x91, "ScrollLock"), (0x09, "Tab"), (0x08, "Backspace"), (0xC0, "Tilde"), (0x6A, "NumpadMultiply"), (0x6D, "NumpadMinus"),
];

/// A key's name for the menu and the file: "F8", "Insert", "M", "Numpad5", or the code as "0x77".
pub fn key_name(k: u16) -> String {
    match k {
        0x70..=0x7B => format!("F{}", k - 0x6F),
        0x41..=0x5A | 0x30..=0x39 => (k as u8 as char).to_string(),
        0x60..=0x69 => format!("Numpad{}", k - 0x60),
        _ => KEY_NAMES.iter().find(|n| n.0 == k).map_or_else(|| format!("{k:#04x}"), |n| n.1.to_string()),
    }
}

pub fn menu_key_name() -> String {
    key_name(menu_key())
}

/// Whether a key may open the menu: not the keys the menu itself uses (arrows, Enter, Escape),
/// not mouse buttons, Shift, Ctrl, Alt or the Windows keys.
pub fn key_allowed(k: u16) -> bool {
    (0x08..=0xFE).contains(&k) && !matches!(k, 0x0D | 0x1B | 0x25..=0x28 | 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

fn parse_menu_key(v: &str) -> Option<u16> {
    let v = v.trim();
    let k = if let Some(hex) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).ok()?
    } else {
        (0x08..=0xFEu16).find(|k| key_name(*k).eq_ignore_ascii_case(v))?
    };
    key_allowed(k).then_some(k)
}

/// Sets the menu key (from the menu's "Menu key" row) and writes the file.
pub fn set_menu_key(k: u16) {
    if !key_allowed(k) {
        return;
    }
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    MENU_KEY.store(k, Relaxed);
    save();
}

pub fn moves(lead: usize) -> u8 {
    MOVES[lead].load(Relaxed).min(2)
}

fn moves_text(lead: usize) -> &'static str {
    ["own", "other", "theirs"][moves(lead) as usize]
}

/// TEST 25: further words of a lead's model record (offsets) lent with Body: Theirs, from the ini
/// line `lend_extra` (hex offsets, comma separated): to find the one behind the health bar.
static LEND_EXTRA: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Test 28: the full spoof found on 2026-12-09 (every word of the lead's record that loads safely
/// on a character's body; 1c0 among them cures the red health bar). Used when the ini names none.
const LEND_DEFAULT: [usize; 19] = [0x170, 0x17c, 0x1fc, 0x218, 0x228, 0x240, 0x244, 0x19c, 0x1c0, 0x1cc, 0x1d4, 0x1d8, 0x204, 0x208, 0x234, 0x268, 0x26c, 0x288, 0x294];

pub fn lend_extra() -> Vec<usize> {
    let v = LEND_EXTRA.lock().map(|v| v.clone()).unwrap_or_default();
    if v.is_empty() { LEND_DEFAULT.to_vec() } else { v }
}

fn lend_extra_text() -> String {
    lend_extra().iter().map(|o| format!("{o:x}")).collect::<Vec<_>>().join(", ")
}

pub fn set_moves(lead: usize, moves: u8) {
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    MOVES[lead].store(moves.min(2), Relaxed);
    save();
}

/// The places in a lead's list of the characters last picked for them.
pub fn recent(lead: usize) -> Vec<usize> {
    let ids = RECENT.lock().map(|r| r[lead].clone()).unwrap_or_default();
    ids.iter().filter_map(|id| roster(lead).iter().position(|c| c.id == *id)).collect()
}

fn recent_text(lead: usize) -> String {
    RECENT.lock().map(|r| r[lead].join(", ")).unwrap_or_default()
}

/// Whether the lead is to be built from the character's own model (experimental).
pub fn body_theirs(lead: usize) -> bool {
    BODY_SWITCH && BODY[lead].load(Relaxed)
}

/// What the file says of the body switch, kept as it is while the switch is not offered.
fn body_text(lead: usize) -> &'static str {
    if BODY[lead].load(Relaxed) { "theirs" } else { "own" }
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
/// Whether Lucia has ever played as another character with this settings file. Only then does
/// the mod give her her own look back when she is herself again (`wears::Lead::worn`, "the way
/// back"). Before alpha 1.3.1 that ran for everyone, also with nothing chosen yet: a report of
/// 2026-12-06 (alpha 1.2 and 1.3, another build of the runtime, nobody chosen) crashed at every
/// load right after the mod had read an outfit of Lucia's own with only her head in it, which
/// that rule took for one made as another character.
static SWAPPED: [AtomicBool; LEADS] = [AtomicBool::new(false), AtomicBool::new(false)];
/// Jason picked in the menu as himself while he already was: his own default look is put on
/// at once (taken by `wears::tick`, [`take_back`]) and the way back runs for him from here on.
/// For saves made with alpha 1.3, whose file never said he had played as someone else: a
/// tester's save (2026-12-12) held an outfit of his hair and clothes with no body under it, and
/// as nothing said he had been swapped, the way back never ran and he stayed invisible.
static BACK: [AtomicBool; LEADS] = [AtomicBool::new(false), AtomicBool::new(false)];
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

/// Whether the menu asked for the lead's own default look at once (see [`BACK`]); asked once.
pub fn take_back(lead: usize) -> bool {
    BACK[lead].swap(false, Relaxed)
}

/// Whether a lead has ever played as another character (see [`SWAPPED`]).
pub fn swapped(lead: usize) -> bool {
    SWAPPED[lead].load(Relaxed)
}

/// Whether the character a lead plays as is shown as that lead (the two swap places).
pub fn swap_places() -> bool {
    PLACES.load(Relaxed)
}

const HEAD: &str = "\
; The Protagonist Swap mod (standalone DLL). Read again while the game runs.
; F5 in the game opens the menu, where all of these are set (Menyoo DX12's Story characters picks characters too); changes are written here.
; mod: on, or off (both leads as the game has them).
; lucia: lucia (herself), or a character's id as the F5 picker lists them (vicki, mandy, baelux, roxy, raul, mia, kat, ...).   lucia_look: that character's outfit, from 0.
; wardrobe: off (always the look above) or on (the game's wardrobe, barber and shops on Lucia).
; jason_wardrobe: off or on, the same for Jason.
; jason: jason (himself), or a character's id (cal, boobie, drequan, raul, brian, vicki, mattia, ...).   jason_look: that character's outfit, from 0.
; swap_places: on, the character a lead plays as is shown as that lead (no doubles in scenes); off, as the game has them.
; lucia_body, jason_body: own (the lead keeps their own skeleton and wears the character's look) or theirs (EXPERIMENTAL: the lead is built from the character's own model; shows after a load).
; lucia_moves, jason_moves: with body theirs, whose fighting moves the lead gets: own (the lead's), other (the other lead's) or theirs (the character's own); shows after a load.
; menu_key: the key that opens and closes the menu (also set in the menu itself): F1 to F12, A to Z, 0 to 9, Numpad0 to Numpad9, Insert, Delete, Home, End, PageUp, PageDown, Pause, ScrollLock, Tab, or a Windows virtual-key code like 0x2D. F5 by default.
; lucia_recent, jason_recent: the characters last picked, kept by the mod for the picker.
; lucia_was_swapped, jason_was_swapped: kept by the mod (yes once that lead has played as someone else: only then is their own look given back).
";

pub fn file() -> Option<PathBuf> {
    crate::SELF_PATH.get().map(|p| p.with_file_name("protagonist-swap.ini"))
}

fn text_now() -> String {
    let head: String = HEAD.lines().map(|l| format!("{l}\r\n")).collect();
    format!(
        "{head}mod = {}\r\nlucia = {}\r\nlucia_look = {}\r\nwardrobe = {}\r\njason = {}\r\njason_look = {}\r\njason_wardrobe = {}\r\nswap_places = {}\r\nlucia_was_swapped = {}\r\njason_was_swapped = {}\r\nlucia_body = {}\r\njason_body = {}\r\nlucia_moves = {}\r\njason_moves = {}\r\nmenu_key = {}\r\nlend_extra = {}\r\nlucia_recent = {}\r\njason_recent = {}\r\n",
        if restore() { "off" } else { "on" },
        character(0).id,
        look(0),
        if wardrobe(0) == Wardrobe::Off { "off" } else { "on" },
        character(1).id,
        look(1),
        if wardrobe(1) == Wardrobe::Off { "off" } else { "on" },
        if swap_places() { "on" } else { "off" },
        if swapped(0) { "yes" } else { "no" },
        if swapped(1) { "yes" } else { "no" },
        body_text(0),
        body_text(1),
        moves_text(0),
        moves_text(1),
        menu_key_name(),
        lend_extra_text(),
        recent_text(0),
        recent_text(1),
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
    let mut jason_line = false;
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
            "lucia_body" => BODY[0].store(v == "theirs", Relaxed),
            "jason_body" => BODY[1].store(v == "theirs", Relaxed),
            "lend_extra" => {
                let list: Vec<usize> = v.split(',').filter_map(|x| usize::from_str_radix(x.trim().trim_start_matches("0x").trim_start_matches('+'), 16).ok()).collect();
                if let Ok(mut e) = LEND_EXTRA.lock() {
                    *e = list;
                }
            }
            "menu_key" => MENU_KEY.store(parse_menu_key(&v).unwrap_or(0x74), Relaxed),
            "lucia_moves" | "jason_moves" => MOVES[usize::from(k == "jason_moves")].store(
                match v.as_str() {
                    "other" => 1,
                    "theirs" => 2,
                    _ => 0,
                },
                Relaxed,
            ),
            "lucia_recent" | "jason_recent" => {
                let lead = usize::from(k == "jason_recent");
                let ids: Vec<&'static str> = v.split(',').filter_map(|id| roster(lead).iter().find(|c| c.key != 0 && c.id == id.trim()).map(|c| c.id)).take(5).collect();
                if let Ok(mut r) = RECENT.lock() {
                    r[lead] = ids;
                }
            }
            "lucia_was_swapped" => {
                // Never taken back by the file: once yes, yes.
                if matches!(v.as_str(), "yes" | "on" | "1") {
                    SWAPPED[0].store(true, Relaxed);
                }
            }
            "jason_was_swapped" => {
                jason_line = true;
                if matches!(v.as_str(), "yes" | "on" | "1") {
                    SWAPPED[1].store(true, Relaxed);
                }
            }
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
    // A file of a version before alpha 2.2 has no `jason_was_swapped` line, so it cannot say
    // whether Jason played as someone else, and a save made while he did holds an outfit with
    // no body under it (2026-12-12: a file of 12-09, Jason as himself, on a save made while
    // he wore another look: only his shirt and shorts were drawn). Taken as yes: the outfit
    // the game puts on him is then weighed against his own default look (under two thirds of
    // its pieces and the default look is put on), at worst his default clothes in place of an
    // outfit of the game's that holds few of them. A file this version writes has the line.
    if !jason_line && !SWAPPED[1].swap(true, Relaxed) {
        save();
    }
    // A file of an earlier version, or one written by hand, with a character for Lucia: she has
    // played as someone else. Kept in the file from here on.
    for lead in 0..LEADS {
        if character(lead).key != 0 && !SWAPPED[lead].swap(true, Relaxed) {
            save();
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
    let was_self = character(lead).key == 0;
    CHARACTER[lead].store(index.min(roster(lead).len() - 1), Relaxed);
    LOOK[lead].store(0, Relaxed);
    if character(lead).key == 0 && lead == 1 {
        // Jason as himself, picked in the menu (see [`BACK`]).
        SWAPPED[lead].store(true, Relaxed);
        if was_self {
            BACK[lead].store(true, Relaxed);
        }
    } else if character(lead).key != 0 {
        SWAPPED[lead].store(true, Relaxed);
        let id = character(lead).id;
        if let Ok(mut r) = RECENT.lock() {
            r[lead].retain(|x| *x != id);
            r[lead].insert(0, id);
            r[lead].truncate(5);
        }
    }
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

pub fn set_body(lead: usize, theirs: bool) {
    let _held = FILE.lock().unwrap_or_else(|e| e.into_inner());
    BODY[lead].store(theirs, Relaxed);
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
