//! The title's own Settings screen. Its rows are made from the title's
//! reflected settings (parser members of the settings blocks): one row
//! object per member that carries the menu's metadata, made by
//! `settings_menu_row_init(row, source)` with `source` 24 bytes (the
//! member, the structure, the instance).
//!
//! The screen gets the graphics tab the console build leaves out (its rows
//! are the title's own, made from the graphics, advanced graphics and video
//! parts of the settings block), and the tab's text: its name, its
//! sections' names, and each row's name and description
//! (`super::gfxtab`), put into the title's text table (`super::gfxtext`)
//! as the rows are made.
//!
//! `LARP_MENU_DUMP=1` logs every row the screen makes, once per member:
//! the source, the member's data and its metadata object, and the row's
//! fields as the title filled them (label and description keys, range,
//! kind), for working out how a row binds to a field.

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::{firstperson, gfxtab, gfxtext, hidden};

/// A tab of the Settings screen as `settings_menu_add_category` takes it.
#[derive(Debug, Clone, Copy)]
pub struct Category {
    /// The rows' category key (joaat of `GraphicsSetting`'s name in the
    /// title's tables; the rows' metadata names it).
    pub category: u32,
    /// joaat of the tab's name.
    pub id: u32,
    /// The tab's text key.
    pub label: u32,
}

/// The display tab's category key (the tab the graphics tab follows).
pub const DISPLAY: u32 = 0x8CB1_18F1;

/// The graphics tab: its rows' category (the title's `GraphicsSetting`),
/// `graphics`, and `PM_SCR_GRAPHICS`, the text key its rows give their
/// section.
pub const GRAPHICS: Category = Category { category: 0x7A62_CA2D, id: 0xBC09_8ED9, label: gfxtab::TAB };

static BASE: AtomicUsize = AtomicUsize::new(0);
static SEEN: Mutex<Option<HashSet<(usize, usize)>>> = Mutex::new(None);
static STRUCTURES: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
/// The Settings screen last built: its sections are at +0x220 (count at
/// +0x21C), 0x20 bytes each: capacity, count, the rows, then the text key.
static SCREEN: AtomicUsize = AtomicUsize::new(0);
/// A Settings screen was built in this run.
static SCREEN_SEEN: AtomicBool = AtomicBool::new(false);
/// The vtables of the settings block's graphics, advanced graphics and video
/// parts ([`gfxtab::PARTS`]), which tell a row's part.
static PART_VTABLES: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
/// The section keys named, and the fields without text said.
static NAMED: Mutex<Option<HashSet<u32>>> = Mutex::new(None);
static UNNAMED: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
/// Rows given text.
static ROWS: AtomicUsize = AtomicUsize::new(0);
/// The settings block the Settings screen's rows set (the screen's copy,
/// which the title applies when the player leaves it), by the last row of
/// the graphics tab's parts made.
static MENU_BLOCK: AtomicUsize = AtomicUsize::new(0);

/// The Settings screen's copy of the settings block, while it can be read:
/// what the player chose there.
pub fn menu_block() -> Option<*const u8> {
    let block = MENU_BLOCK.load(Ordering::Acquire);
    (block != 0 && readable(block, larp_game::settings::BLOCK_SIZE)).then_some(block as *const u8)
}

/// Mutable pointer to the Settings screen's copy of the settings block, while
/// it is live and readable (for syncing snapped stepper choices back to the UI).
pub fn menu_block_mut() -> Option<*mut u8> {
    let block = MENU_BLOCK.load(Ordering::Acquire);
    (block != 0 && readable(block, larp_game::settings::BLOCK_SIZE)).then_some(block as *mut u8)
}

/// Whether rows are logged (`LARP_MENU_DUMP`).
pub fn dumping() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MENU_DUMP").is_ok_and(|v| v == "1"))
}

/// Whether the Settings screen gets the graphics tab
/// (`LARP_GRAPHICS_TAB`, on unless `0`).
pub fn graphics_tab() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_GRAPHICS_TAB").map_or(true, |v| v != "0"))
}

/// The settings block the title applies: its parts' vtables, which tell
/// which part a row of the menu's copy of the block sets.
///
/// # Safety
/// `block` is a settings block of the title's.
pub unsafe fn parts(block: *const u8) {
    for (i, (at, _)) in gfxtab::PARTS.iter().enumerate() {
        // SAFETY: inside the block (the caller); a part's first word is its vtable.
        let vt = unsafe { block.add(*at).cast::<usize>().read_unaligned() };
        PART_VTABLES[i].store(vt, Ordering::Relaxed);
    }
}

/// The graphics tab went into a Settings screen's tab list, the list at
/// `screen + 0xED8` (count at +0x1C, items at +0x20), as its last item:
/// its name goes into the title's text.
pub fn graphics_added(screen: usize) {
    gfxtext::add(gfxtab::TAB, "Graphics");
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| println!("titlemenu      the Settings screen has the graphics tab (after display)"));
    if dumping() {
        let list = screen + 0xED8;
        let count = if readable(list + 0x1C, 4) {
            // SAFETY: checked readable.
            unsafe { ((list + 0x1C) as *const u32).read() as usize }
        } else {
            0
        };
        let items = qword(list + 0x20);
        if count > 0 && items != 0 {
            let item = qword(items + (count - 1) * 8);
            println!("titlemenu      graphics tab item {} label at +0x38: {}", at(item), hex(item + 0x30, 0x10));
        }
    }
}

/// A Settings screen at `screen` is being built (its tab list).
pub fn screen_built(screen: usize) {
    SCREEN.store(screen, Ordering::Release);
    SCREEN_SEEN.store(true, Ordering::Release);
    // The screen's copy of the block is made with it: it holds every change before.
    super::screen_opened();
}

/// Whether a Settings screen of the title's was built in this run: a
/// change an apply brings while the game is paused after it is the
/// player's, made there.
pub fn screen_seen() -> bool {
    SCREEN_SEEN.load(Ordering::Acquire)
}

/// The image's base, for offsets in the log; the quality stepper words missing
/// from the shipped text tables (`Ultra`, `Custom`, `Special` for converter
/// `0xFF1C2A78`, plus `ULTRA` for the five-word table); numeric stepper hooks;
/// and the label getters' trace if asked for (`LARP_GFX_TEXT_TRACE=1`).
pub fn hooked(base: usize) {
    BASE.store(base, Ordering::Relaxed);
    if graphics_tab() {
        gfxtext::add_to(gfxtext::Table::Words, gfxtext::ULTRA, "Ultra");
        for (key, word) in [
            (gfxtext::QUALITY_ULTRA, "Ultra"),
            (gfxtext::QUALITY_CUSTOM, "Custom"),
            (gfxtext::QUALITY_SPECIAL, "Special"),
        ] {
            gfxtext::add_to(gfxtext::Table::Global, key, word);
            gfxtext::add(key, word);
        }
        gfxtext::add(gfxtab::TAB, "Graphics");
        // SAFETY: called from hook placement (`apps/larp` `settings_menu`) before
        // title code runs; `steppers::install` verifies all six vtable slots and
        // the notifier prologue before patching.
        unsafe { super::steppers::install(base) };
    }
    gfxtext::trace(base);
    // SAFETY: called from the hook placement (`apps/larp` `settings_menu`), for the build of
    // the hooks' table mapped at `base`, before any title code runs; `install` checks the
    // bytes it changes.
    unsafe { firstperson::install(base) };
    // SAFETY: as above.
    unsafe { hidden::install(base) };
}

/// Whether `n` bytes at `p` can be read (committed, not a guard or
/// no-access page), by the pages' protections.
pub(crate) fn readable(p: usize, n: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    if p < 0x10000 || p.checked_add(n).is_none() {
        return false;
    }
    let mut at = p;
    while at < p + n {
        // SAFETY: a query of this process's address space into a local.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if got == 0 || info.State != MEM_COMMIT || info.Protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 || info.Protect == 0 {
            return false;
        }
        at = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

fn hex(p: usize, n: usize) -> String {
    if !readable(p, n) {
        return "?".into();
    }
    // SAFETY: checked readable above.
    let b = unsafe { std::slice::from_raw_parts(p as *const u8, n) };
    b.chunks(4)
        .map(|c| c.iter().rev().map(|x| format!("{x:02x}")).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn qword(p: usize) -> usize {
    if readable(p, 8) {
        // SAFETY: checked readable.
        unsafe { (p as *const usize).read_unaligned() }
    } else {
        0
    }
}

/// An address as an offset in the image when it is one.
fn at(p: usize) -> String {
    let base = BASE.load(Ordering::Relaxed);
    if base != 0 && p >= base && p < base + 0x1_0000_0000 {
        format!("t+{:#x}", p - base)
    } else {
        format!("{p:#x}")
    }
}

/// The image offsets of the type ids (counters the title numbers at start)
/// its settings code asks metadata objects for.
const COMPONENT_IDS: [usize; 12] = [
    0x98D_5340, 0x98D_5348, 0x98D_534C, 0x98D_5368, 0x98D_5374, 0x98D_5378, 0x98D_537C, 0x98D_5380, 0x98D_53A0,
    0x98D_5408, 0x98D_541C, 0x98D_5440,
];

/// Logs the components a metadata object has for each type id the
/// settings code asks for (`meta->vtbl[1](type_id)`, as the title's row
/// read does).
///
/// # Safety
/// `meta` is a metadata object of the title's.
unsafe fn components(meta: usize) {
    let base = BASE.load(Ordering::Relaxed);
    let get = qword(qword(meta) + 8);
    if base == 0 || get < base || get >= base + 0x0A00_0000 {
        return;
    }
    // SAFETY: the object's own lookup, which takes the object and a type id.
    let get: extern "system" fn(usize, u32) -> usize = unsafe { std::mem::transmute(get) };
    let mut out = Vec::new();
    for id in COMPONENT_IDS {
        if !readable(base + id, 4) {
            continue;
        }
        // SAFETY: checked readable.
        let type_id = unsafe { ((base + id) as *const u32).read() };
        let c = get(meta, type_id);
        if c != 0 {
            out.push(format!("{id:#x}={}", hex(c, 0x20)));
        }
    }
    println!("titlemenu        components {}", out.join(" | "));
}

/// At the entry of `settings_menu_make_row(source)`: whether the row of
/// `source` (24 bytes: the member, the structure, the instance) is made. A
/// row of the graphics tab's parts whose field the tab leaves out
/// ([`gfxtab::shown`]) is not: the screen skips a member without a row.
pub fn row_wanted(source: usize) -> bool {
    if !readable(source, 24) {
        return true;
    }
    if firstperson::rows_shown()
        && let Some(record) = record_of(qword(source))
        && hidden::left_out(record)
    {
        return false;
    }
    if !graphics_tab() {
        return true;
    }
    let Some((_, at)) = field_of(qword(source), qword(source + 16)) else {
        return true;
    };
    if gfxtab::shown(at) {
        return true;
    }
    let mut said = UNNAMED.lock().unwrap_or_else(|e| e.into_inner());
    if said.get_or_insert_with(HashSet::new).insert(at | 1 << 40) {
        println!("titlemenu      the row of the block's +{at:#x} left out of the graphics tab");
    }
    false
}

/// After `settings_menu_row_init(row, source)`: the row, once per source.
///
/// # Safety
/// `row` is the row object the title just made and `source` its 24-byte
/// source.
pub unsafe fn row_made(row: usize, source: usize) {
    if !readable(source, 24) {
        return;
    }
    if graphics_tab() {
        text_for(row, qword(source), qword(source + 16));
    }
    if firstperson::rows_shown() {
        hidden_text(row, qword(source));
    }
    if !dumping() {
        return;
    }
    let member = qword(source);
    let structure = qword(source + 8);
    let instance = qword(source + 16);
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.get_or_insert_with(HashSet::new).insert((member, structure)) {
            return;
        }
    }
    let data = if member != 0 { qword(member + 8) } else { 0 };
    let meta = if data != 0 { qword(data) } else if structure != 0 { qword(structure + 0x10) } else { 0 };
    println!(
        "titlemenu      row {} source member={} (vt {}) structure={} (vt {}) instance={}",
        at(row),
        at(member),
        at(qword(member)),
        at(structure),
        at(qword(structure)),
        at(instance)
    );
    if data != 0 {
        println!("titlemenu        member data {}: {}", at(data), hex(data, 0x48));
    }
    if structure != 0 {
        println!("titlemenu        structure {}: {}", at(structure), hex(structure, 0x40));
    }
    if meta != 0 {
        println!("titlemenu        meta {} (vt {}): {}", at(meta), at(qword(meta)), hex(meta, 0x60));
        // SAFETY: the metadata object the title's row code asks the same way.
        unsafe { components(meta) };
    }
    println!("titlemenu        row fields +0x18: {}", hex(row + 0x18, 0x50));
    members_of(structure, member);
}

/// The offset in the image of a member's parser record (its data, the
/// member's +8), if it lies in the image.
fn record_of(member: usize) -> Option<usize> {
    let data = if member != 0 { qword(member + 8) } else { 0 };
    in_image(data).then(|| data - BASE.load(Ordering::Relaxed))
}

/// A hidden row of the title's made visible (`super::firstperson`): its
/// name and description into the title's text (`super::hidden`), under the
/// row's keys or keys of ours written into it.
fn hidden_text(row: usize, member: usize) {
    let Some(record) = record_of(member) else { return };
    let Some(texts) = hidden::text_of(record) else { return };
    for ((key, text), field) in texts.into_iter().zip([0x1C, 0x20]) {
        if text.is_empty() || !readable(row + field, 4) {
            continue;
        }
        let key = match key {
            Some(ours) => {
                // SAFETY: the row the title just made, checked readable; its key field.
                unsafe { ((row + field) as *mut u32).write_unaligned(ours) };
                ours
            }
            None => dword(row + field),
        };
        if key != 0 {
            gfxtext::add(key, &text);
        }
    }
}

fn dword(p: usize) -> u32 {
    if readable(p, 4) {
        // SAFETY: checked readable.
        unsafe { (p as *const u32).read_unaligned() }
    } else {
        0
    }
}

/// The part of the settings block a row's field lies in (its index in
/// [`gfxtab::PARTS`]) and the field's offset in the block, by the row's
/// member (its data's +0x10 is the field's offset in its part) and the
/// field's address: the part's vtable is at the address less the offset.
pub(super) fn field_of(member: usize, instance: usize) -> Option<(usize, usize)> {
    let data = if member != 0 { qword(member + 8) } else { 0 };
    if data == 0 || instance == 0 {
        return None;
    }
    let offset = dword(data + 0x10) as usize;
    let vt = qword(instance.checked_sub(offset)?);
    if vt == 0 {
        return None;
    }
    let part = PART_VTABLES.iter().position(|p| p.load(Ordering::Relaxed) == vt)?;
    Some((part, gfxtab::PARTS[part].0 + offset))
}

/// A row the title made of `member` at `instance`: if it sets a field of
/// the graphics tab's parts, its name and description go into the title's
/// text under the row's keys, or under keys of ours written into a row the
/// title gave none (its label key at +0x1C, its description's at +0x20);
/// then the sections' names.
fn text_for(row: usize, member: usize, instance: usize) {
    let Some((part, at)) = field_of(member, instance) else {
        return;
    };
    MENU_BLOCK.store(instance.wrapping_sub(at), Ordering::Release);
    match gfxtab::row_text(at) {
        Some((label, about)) => {
            for (field, ours, text) in [(0x1C, gfxtab::label_key(at), &label), (0x20, gfxtab::about_key(at), &about)] {
                let mut key = dword(row + field);
                if key == 0 && readable(row + field, 4) {
                    key = ours;
                    // SAFETY: the row the title just made, read above; its key field.
                    unsafe { ((row + field) as *mut u32).write_unaligned(key) };
                }
                gfxtext::add(key, text);
            }
            let n = ROWS.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n % 40 == 0 {
                let (added, present, failed) = gfxtext::counts();
                println!(
                    "titlemenu      rows given our text: {n} (this one +{at:#x} {label}); texts put in {added}, the title's already {present}, not put in {failed}"
                );
            }
        }
        None => {
            let mut said = UNNAMED.lock().unwrap_or_else(|e| e.into_inner());
            if said.get_or_insert_with(HashSet::new).insert(at) {
                println!("titlemenu      no text for the row of the block's +{at:#x}");
            }
        }
    }
    name_sections(part);
}

/// Names the sections of the Settings screen whose key the title's text
/// lacks and whose rows set fields of the graphics tab's parts: by the part
/// of their first row, or for the last section, without rows yet, by the
/// part of the row being made (`part`); a section's rows go in after the
/// row is made, and a section with no section key of its own takes the one
/// of the structure its rows belong to.
fn name_sections(part: usize) {
    let screen = SCREEN.load(Ordering::Acquire);
    if screen == 0 {
        return;
    }
    let count = dword(screen + 0x21C) as usize;
    let list = qword(screen + 0x220);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        let keys: Vec<String> =
            (0..count.min(16)).map(|i| format!("{:08x}/{}", dword(list + i * 0x20 + 0x10), dword(list + i * 0x20 + 4))).collect();
        println!(
            "titlemenu      the screen {}'s sections: {count} at {} (capacity {}): {}",
            at(screen),
            at(list),
            dword(screen + 0x218),
            keys.join(" ")
        );
    }
    if count == 0 || count > 256 || !readable(list, count * 0x20) {
        return;
    }
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let named = named.get_or_insert_with(HashSet::new);
    for i in 0..count {
        let entry = list + i * 0x20;
        let key = dword(entry + 0x10);
        if key == 0 || named.contains(&key) {
            continue;
        }
        if gfxtext::has(key) {
            named.insert(key);
            continue;
        }
        let rows = dword(entry + 4);
        let of = if rows > 0 {
            let first = qword(qword(entry + 8));
            field_of(qword(first + 0x40), qword(first + 0x50)).map(|p| p.0)
        } else if i + 1 == count {
            Some(part)
        } else {
            None
        };
        if let Some(p) = of {
            let name = gfxtab::PARTS[p].1;
            gfxtext::add(key, name);
            named.insert(key);
            println!("titlemenu      section {i} (key {key:08x}, {rows} rows so far) named {name}");
        }
    }
}

fn in_image(p: usize) -> bool {
    let base = BASE.load(Ordering::Relaxed);
    base != 0 && p >= base && p < base + 0x0A00_0000
}

/// Logs, once per structure, the structure's member list: an array of
/// pointers to member objects (each with a vtable in the image) at one of
/// its first 16 words, the one that holds the row's member.
fn members_of(structure: usize, member: usize) {
    if structure == 0 || member == 0 {
        return;
    }
    {
        let mut seen = STRUCTURES.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.get_or_insert_with(HashSet::new).insert(structure) {
            return;
        }
    }
    for off in (0..0x80).step_by(8) {
        let array = qword(structure + off);
        if array == 0 || !readable(array, 8) {
            continue;
        }
        let mut list = Vec::new();
        while list.len() < 400 {
            let m = qword(array + list.len() * 8);
            if m == 0 || !in_image(qword(m)) || !readable(qword(m + 8), 0x28) {
                break;
            }
            list.push(m);
        }
        if !list.contains(&member) {
            continue;
        }
        println!("titlemenu      structure {} members at +{off:#x}: {}", at(structure), list.len());
        for (i, m) in list.iter().enumerate() {
            let data = qword(m + 8);
            println!("titlemenu        member {i} {} vt {} data {}", at(*m), at(qword(*m)), hex(data, 0x30));
        }
        return;
    }
    println!("titlemenu      structure {}: no member list found in its first words", at(structure));
}
