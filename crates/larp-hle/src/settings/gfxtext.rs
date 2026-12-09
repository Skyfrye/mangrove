//! Text of ours in the title's text tables, for the graphics tab of its
//! Settings screen: the tab's name, its sections' and its rows' names and
//! descriptions, which this build's text has none of (the console build
//! never shows the tab).
//!
//! A text table is a resource of `data.rpf` (`0DRP` at +0x10). Two take
//! text of ours: the Settings screen's, and a five-word table, the only
//! place the words a graphics row's stepper shows for its value are (Low,
//! Medium, High; also Leave, Lever), which lacks one for a fourth value
//! ([`ULTRA`]). A table is made of four blocks:
//!
//! * the strings, NUL-terminated (type 0x10);
//! * a SIMD hash map of the text keys (type 0x101): groups of 0x110 bytes,
//!   16 control bytes (a key's low 7 bits, 0x80 for an empty slot) then 16
//!   slots of 16 bytes (the key, four zero bytes, then the value). A key's
//!   home group is `key >> 7` of the groups; a full group sends it on to
//!   the next;
//! * the map's header (type 0x99331089): the groups, the keys, the map;
//! * the strings' elements (type 0xA8478889), 16 bytes each: eight bytes
//!   then the string.
//!
//! As stored, a pointer is a reference: an offset shifted left by 20 with
//! a block's number (from 1) in the low 20 bits. When the title places the
//! resource (`resource_place`, 0x144E95360) it fixes the blocks' pointers
//! up, then turns every reference of the elements, the map's header and the
//! map's slots into a pointer (the visitor 0x144E95680 with a program per
//! type; the resolver 0x144E95B70). A value that is not a reference of one
//! of the resource's blocks is left as it is. Once placed, a slot's value
//! points at its element and the element's second half at the string.
//!
//! The title looks a key up by probing the table's own map (the probe is
//! inlined where text is asked for; no one function of the title's takes
//! a key and gives its text). So the text goes into the map: the hook of
//! the title's `resource_place` ([`placing`], [`placed`]) takes each text
//! table it places whose map has the key of one of ours ([`Spec`]), and a
//! key of ours goes into an empty slot (the shipped settings table has 201
//! of its 1024 empty), its value a pointer to an element of ours (16-byte
//! aligned, so it is never taken for a reference) whose second half
//! points at our string. The title's own slots, elements, strings and
//! blocks are not touched; a key the table has keeps the title's text.
//! Every table placed again (the Settings screen's is placed each time
//! the screen is built) gets every text given so far, and a text given
//! later goes into every table taken that is still there.
//! `LARP_GRAPHICS_TEXT=0` puts nothing in.
//!
//! `LARP_GFX_TEXT_TRACE=1` (a diagnostic, off by default) logs where the
//! title asks the Settings screen's rows for their name and description
//! keys (the getters of the rows' label and description interfaces, their
//! vtable slots pointed at ours), once per call chain.

use std::ffi::{CStr, CString};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// One of the title's text tables we put text into, known by its map.
struct Spec {
    /// What the table is, for the log.
    what: &'static str,
    /// The map's groups (a power of two).
    groups: usize,
    /// The shipped map's keys (the least of its languages').
    keys: usize,
    /// A key the table has: `PM_SCR_DISPLAY` for the Settings screen's,
    /// the word High's for the words'.
    has: u32,
}

/// The tables, by [`Table`].
static SPECS: [Spec; TABLES] = [
    Spec { what: "settings", groups: 64, keys: 823, has: 0xC399_A717 },
    Spec { what: "words", groups: 2, keys: 5, has: 0x28AB_3915 },
    Spec { what: "global", groups: 4096, keys: 36_888, has: QUALITY_LOW },
];

/// A text table of the title's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Table {
    /// The Settings screen's.
    Settings = 0,
    /// The five words (Low, Medium, High, Leave, Lever; prefix state 0x0AD4CC51).
    Words = 1,
    /// The global text table (data.rpf 0x19BE010 in English; 4096 groups,
    /// 36888 keys across all 13 languages, 6 to 9 blocks), where the quality
    /// stepper converter (`0xFF1C2A78`) looks up Low/Medium/High.
    Global = 2,
}

const TABLES: usize = 3;

/// "Ultra", the word for the five-word table's prefix (state 0x0AD4CC51).
/// Kept for that table; the graphics quality steppers actually use
/// [`QUALITY_ULTRA`], [`QUALITY_CUSTOM`] and [`QUALITY_SPECIAL`].
pub const ULTRA: u32 = 0x127A_A26C;

/// The title's quality enum (`0x146D70D18`: Low 0, Medium 1, High 2, Ultra 3,
/// Custom 4, Special 5) is given `ConversionID = 0xFF1C2A78` in
/// `settings_menu_make_row` (title+0x23A1A7F). In `data.rpf`'s UI conversion
/// registry (`0x1C330000`, `PSIN` block `0x03[95]` / map in block `0x12` at
/// `+0x6C00`), `0xFF1C2A78` already maps all six values to text keys sharing
/// the unfinished joaat prefix `0x81942D68`:
///
/// * `0` -> `0xD4F738DF` (`prefix + "low"`, `"Low"`, in [`Table::Global`])
/// * `1` -> `0x5C989DF7` (`prefix + "med"`, `"Medium"`, in [`Table::Global`])
/// * `2` -> `0x9C1CC48D` (`prefix + "high"`, `"High"`, in [`Table::Global`])
/// * `3` -> `0x50A5E9C8` (missing in all shipped tables -> `"4 / 4"`)
/// * `4` -> `0xC7506FEE` (`prefix + "cust"`, missing -> water `"5 / 5"`)
/// * `5` -> `0x1A2C3409` (`prefix + "spec"`, missing)
pub const QUALITY_LOW: u32 = 0xD4F7_38DF;
pub const QUALITY_ULTRA: u32 = 0x50A5_E9C8;
pub const QUALITY_CUSTOM: u32 = 0xC750_6FEE;
pub const QUALITY_SPECIAL: u32 = 0x1A2C_3409;

const GROUP: usize = 0x110;
/// A map's control byte for an empty slot.
const EMPTY: u8 = 0x80;
/// A resource's header: its block table and its block count (a u16).
const BLOCKS: usize = 0x38;
const BLOCK_COUNT: usize = 0x4C;
/// The block type of a text table's map header: the groups (u32), the keys
/// (u32), the map.
const MAP_HEADER: u32 = 0x9933_1089;
/// A text table has 4 blocks (settings/words) or 6 to 9 blocks (global, across
/// all 13 languages); a resource of more is none.
const MOST_BLOCKS: usize = 12;

/// A placed map we put keys into: where it is, and the first half of its
/// elements (as the title's, for ours).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Patch {
    map: usize,
    head: u64,
}

/// An element of ours: its first half as the title's, its second a pointer
/// to our string. 16-byte aligned, as the title's are.
#[repr(C, align(16))]
struct Element {
    head: u64,
    text: u64,
}

struct Texts {
    /// Every text given (its table, key and text), put into each map
    /// taken.
    wanted: Vec<(usize, u32, CString)>,
    /// Each table's maps taken (placed again, it is taken again).
    patch: [Vec<Patch>; TABLES],
    added: usize,
    present: usize,
    failed: usize,
}

static TEXTS: Mutex<Texts> =
    Mutex::new(Texts { wanted: Vec::new(), patch: [const { Vec::new() }; TABLES], added: 0, present: 0, failed: 0 });

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_GRAPHICS_TEXT").map_or(true, |v| v != "0"))
}

fn texts() -> std::sync::MutexGuard<'static, Texts> {
    TEXTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// `n` bytes at `p` of this process, copied without touching the pages
/// directly (`None` where any is not readable): a map taken may have been
/// freed since.
fn copy(p: usize, n: usize) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut out = vec![0u8; n];
    let mut got = 0usize;
    // SAFETY: the system copies into our buffer, `n` bytes, and fails
    // instead of faulting where a page cannot be read.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), p as *const _, out.as_mut_ptr().cast(), n, &mut got) };
    (ok != 0 && got == n).then_some(out)
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap_or_default())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default())
}

/// Why the bytes at a place are not a placed map of a table of ours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reject {
    /// Not 16-byte aligned (the title reads a map's control bytes with
    /// aligned SIMD loads).
    Unaligned,
    /// Some of its bytes cannot be read.
    Unreadable,
    /// A control byte is neither empty nor its slot's key's low 7 bits.
    Controls,
    /// Fewer keys than the shipped map's, or not the table's key.
    Keys,
    /// A value not a pointer (still a reference: not placed yet), or one
    /// whose element or string cannot be read.
    Values,
}

/// A placed map as checked: its keys, and its first element's first half.
#[derive(Clone, Copy, Debug)]
struct Seen {
    keys: usize,
    head: u64,
}

/// A value of a placed map: a pointer to its element (8-byte aligned, in
/// the user address range).
fn pointer(v: u64) -> bool {
    (0x10000..0x8000_0000_0000).contains(&v) && v & 7 == 0
}

/// Checks the bytes at `map` as the placed map of `spec`'s table, through a
/// copy.
fn check(spec: &Spec, map: usize) -> Result<Seen, Reject> {
    if !map.is_multiple_of(16) {
        return Err(Reject::Unaligned);
    }
    let b = copy(map, spec.groups * GROUP).ok_or(Reject::Unreadable)?;
    let (mut keys, mut sample) = (0, None);
    for group in b.chunks_exact(GROUP) {
        for (i, &c) in group[..16].iter().enumerate() {
            if c == EMPTY {
                continue;
            }
            let slot = &group[16 + i * 16..32 + i * 16];
            if c & 0x80 != 0 || u32_at(slot, 0) & 0x7F != u32::from(c) {
                return Err(Reject::Controls);
            }
            keys += 1;
            let v = u64_at(slot, 8);
            if !pointer(v) {
                return Err(Reject::Values);
            }
            sample.get_or_insert(v as usize);
        }
    }
    if keys < spec.keys || !find(&b, spec.groups, spec.has).0 {
        return Err(Reject::Keys);
    }
    let element = sample.ok_or(Reject::Keys)?;
    let e = copy(element, 16).ok_or(Reject::Values)?;
    copy(u64_at(&e, 8) as usize, 1).ok_or(Reject::Values)?;
    Ok(Seen { keys, head: u64_at(&e, 0) })
}

/// Looks `key` up in a copy of a map of `groups` groups as the title's map
/// is probed: whether it is there, and the first empty slot on its way
/// (group, slot).
fn find(map: &[u8], groups: usize, key: u32) -> (bool, Option<(usize, usize)>) {
    let tag = (key & 0x7F) as u8;
    let home = (key >> 7) as usize & (groups - 1);
    for step in 0..groups {
        let g = (home + step) & (groups - 1);
        let group = &map[g * GROUP..(g + 1) * GROUP];
        for (i, &c) in group[..16].iter().enumerate() {
            if c == tag && u32_at(group, 16 + i * 16) == key {
                return (true, None);
            }
        }
        if let Some(i) = group[..16].iter().position(|&c| c == EMPTY) {
            return (false, Some((g, i)));
        }
    }
    (false, None)
}

/// At the entry of the title's `resource_place(context, out, keep)`: the
/// resource's header (`[context]`) if the resource may be a text table (a
/// map header among its few blocks), for [`placed`].
///
/// # Safety
/// `context` must be the context `resource_place` was called with, whose
/// header and block table it is about to read.
pub unsafe fn placing(context: usize) -> Option<usize> {
    if !on() || context == 0 {
        return None;
    }
    // SAFETY: the context's header, its block count and its block table,
    // which the title reads first thing (the caller).
    unsafe {
        let header = (context as *const usize).read();
        if header == 0 {
            return None;
        }
        let n = usize::from(((header + BLOCK_COUNT) as *const u16).read_unaligned());
        let blocks = ((header + BLOCKS) as *const usize).read_unaligned();
        if n == 0 || n > MOST_BLOCKS || blocks == 0 {
            return None;
        }
        (0..n).any(|b| ((blocks + b * 16) as *const u32).read_unaligned() == MAP_HEADER).then_some(header)
    }
}

/// After `resource_place` returned, for a resource [`placing`] took for a
/// text table: its map, if it is one of ours, is taken and gets every text
/// given so far. The header's blocks point at the resource as placed (a
/// caller that placed a copy points them back after this).
///
/// # Safety
/// `context` must be the context `resource_place` was called with, and
/// `header` what [`placing`] gave for it.
pub unsafe fn placed(context: usize, header: usize) {
    // Read through copies: a placement that kept a copy of its own frees
    // the header and clears the context.
    if copy(context, 8).map(|b| u64_at(&b, 0) as usize) != Some(header) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            println!("gfx text       a text table was placed as a copy of its own: not taken (said once)");
        }
        return;
    }
    let Some(head) = copy(header, 0x50) else { return };
    let n = usize::from(u16::from_le_bytes([head[BLOCK_COUNT], head[BLOCK_COUNT + 1]])).min(MOST_BLOCKS);
    let Some(blocks) = copy(u64_at(&head, BLOCKS) as usize, n * 16) else { return };
    for b in blocks.chunks_exact(16) {
        if u32_at(b, 0) != MAP_HEADER {
            continue;
        }
        let Some(h) = copy(u64_at(b, 8) as usize, 16) else { continue };
        let (groups, map) = (u32_at(&h, 0) as usize, u64_at(&h, 8) as usize);
        for (table, spec) in SPECS.iter().enumerate() {
            if groups == spec.groups
                && let Ok(seen) = check(spec, map)
            {
                take(table, Patch { map, head: seen.head }, seen.keys);
            }
        }
    }
}

/// `table`'s map placed: taken, and every text given for it put in.
fn take(table: usize, patch: Patch, keys: usize) {
    let mut t = texts();
    if !t.patch[table].contains(&patch) {
        t.patch[table].push(patch);
    }
    let wanted: Vec<(u32, CString)> =
        t.wanted.iter().filter(|(i, ..)| *i == table).map(|(_, k, s)| (*k, s.clone())).collect();
    let (mut added, mut present, mut failed) = (0, 0, 0);
    for (key, text) in &wanted {
        match insert(patch, table, *key, text) {
            Ok(true) => added += 1,
            Ok(false) => present += 1,
            Err(_) => failed += 1,
        }
    }
    t.added += added;
    t.failed += failed;
    static SAID: AtomicUsize = AtomicUsize::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 24 {
        println!(
            "gfx text       the {} text table placed, its map at {:#x} ({keys} keys): {added} of our {} texts put in, {present} the title's already, {failed} not",
            SPECS[table].what,
            patch.map,
            wanted.len()
        );
    }
}

/// Our `text` for the Settings screen's text key `key`, put into its table
/// now (every one taken still there) and into every one placed later. A
/// key the table has keeps the title's text.
pub fn add(key: u32, text: &str) {
    add_to(Table::Settings, key, text);
}

/// Our `text` for `key` of `table`, as [`add`].
pub fn add_to(table: Table, key: u32, text: &str) {
    if key == 0 || !on() {
        return;
    }
    let Ok(text) = CString::new(text) else { return };
    let table = table as usize;
    let mut t = texts();
    if t.wanted.iter().any(|(i, k, _)| *i == table && *k == key) {
        return;
    }
    t.wanted.push((table, key, text.clone()));
    let spec = &SPECS[table];
    // A map gone (its table unloaded) is forgotten.
    t.patch[table].retain(|p| check(spec, p.map).is_ok());
    for p in t.patch[table].clone() {
        match insert(p, table, key, &text) {
            Ok(true) => t.added += 1,
            Ok(false) => t.present += 1,
            Err(why) => {
                t.failed += 1;
                if t.failed <= 4 {
                    println!("gfx text       {key:08x} not put in: {why}");
                }
            }
        }
    }
}

/// How many texts went in, were the title's already, and failed.
pub fn counts() -> (usize, usize, usize) {
    let t = texts();
    (t.added, t.present, t.failed)
}

/// Whether a Settings screen's table taken and still there has `key`.
pub fn has(key: u32) -> bool {
    let t = texts();
    let spec = &SPECS[Table::Settings as usize];
    t.patch[Table::Settings as usize].iter().any(|p| {
        check(spec, p.map).is_ok() && copy(p.map, spec.groups * GROUP).is_some_and(|b| find(&b, spec.groups, key).0)
    })
}

/// Puts `key` with `text` into the map `p` of `table`: `Ok(false)` if it
/// has the key.
fn insert(p: Patch, table: usize, key: u32, text: &CStr) -> Result<bool, &'static str> {
    let spec = &SPECS[table];
    let b = copy(p.map, spec.groups * GROUP).ok_or("the map cannot be read")?;
    let (present, empty) = find(&b, spec.groups, key);
    if present {
        return Ok(false);
    }
    let (group, slot) = empty.ok_or("the map has no empty slot")?;
    let text: &'static CStr = Box::leak(Box::<CStr>::from(text));
    let element: &'static Element = Box::leak(Box::new(Element { head: p.head, text: text.as_ptr() as u64 }));
    let group = p.map + group * GROUP;
    // SAFETY: an empty slot of the map (checked above through a copy) and
    // its control byte: the slot first, so a lookup that sees the control
    // byte sees the slot.
    unsafe {
        let at = group + 16 + slot * 16;
        (at as *mut u32).write_volatile(key);
        ((at + 4) as *mut u32).write_volatile(0);
        ((at + 8) as *mut u64).write_volatile(std::ptr::from_ref(element) as u64);
        std::sync::atomic::fence(Ordering::Release);
        ((group + slot) as *mut u8).write_volatile((key & 0x7F) as u8);
    }
    Ok(true)
}

/// The Settings screen rows' getters of their name's and description's
/// keys (`row_label_key(iface, out)`, `row_about_key(iface, out)`: the key
/// into `*out`, `out` returned), their slots in the interfaces' vtables,
/// for the build whose `resource_place` is at 0x4E95360.
const TRACED: [(&str, usize, usize); 2] = [("name", 0x61C_5DF8, 0x239_ECA0), ("description", 0x61C_5E28, 0x239_EB80)];
static TRACE_BASE: AtomicUsize = AtomicUsize::new(0);
static TRACE_WAS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static TRACE_SEEN: Mutex<Option<std::collections::HashSet<[usize; 4]>>> = Mutex::new(None);

/// `LARP_GFX_TEXT_TRACE=1`: the getters' slots in the image at `base`
/// point at ours, which log their callers (see the module's comment).
pub fn trace(base: usize) {
    if std::env::var("LARP_GFX_TEXT_TRACE").map_or(true, |v| v != "1") {
        return;
    }
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    TRACE_BASE.store(base, Ordering::Relaxed);
    let ours: [usize; 2] = [traced_name as *const () as usize, traced_about as *const () as usize];
    for (i, &(what, slot, getter)) in TRACED.iter().enumerate() {
        let slot = base + slot;
        // SAFETY: a vtable slot of the image's read-only data, checked to
        // hold the getter; made writable for the one word.
        unsafe {
            if (slot as *const usize).read() != base + getter {
                println!("gfx text trace the {what} getter's slot does not hold it: not traced");
                continue;
            }
            TRACE_WAS[i].store(base + getter, Ordering::Release);
            let mut old = 0;
            if VirtualProtect(slot as *const _, 8, PAGE_READWRITE, &mut old) == 0 {
                continue;
            }
            (slot as *mut usize).write_volatile(ours[i]);
            VirtualProtect(slot as *const _, 8, old, &mut old);
        }
        println!("gfx text trace the rows' {what} getter traced");
    }
}

fn traced(i: usize, iface: usize, out: *mut u32) -> *mut u32 {
    // SAFETY: the getter as it was, with its own arguments.
    let getter: extern "system" fn(usize, *mut u32) -> *mut u32 =
        unsafe { std::mem::transmute(TRACE_WAS[i].load(Ordering::Acquire)) };
    let got = getter(iface, out);
    let mut frames = [std::ptr::null_mut(); 12];
    // SAFETY: our buffer of 12 frames.
    let n = usize::from(unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(1, 12, frames.as_mut_ptr(), std::ptr::null_mut())
    });
    let base = TRACE_BASE.load(Ordering::Relaxed);
    let at = |f: *mut core::ffi::c_void| (f as usize).wrapping_sub(base);
    let first = [0, 1, 2, 3].map(|j| if j < n { at(frames[j]) } else { 0 });
    let mut seen = TRACE_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(std::collections::HashSet::new);
    if seen.len() < 64 && seen.insert(first) {
        // SAFETY: the getter's out word, written by it.
        let key = unsafe { got.read() };
        let chain: Vec<String> = frames[..n].iter().map(|&f| format!("{:#x}", at(f))).collect();
        println!("gfx text trace {} key {key:08x} asked from title+{}", TRACED[i].0, chain.join(" < title+"));
    }
    got
}

extern "system" fn traced_name(iface: usize, out: *mut u32) -> *mut u32 {
    traced(0, iface, out)
}

extern "system" fn traced_about(iface: usize, out: *mut u32) -> *mut u32 {
    traced(1, iface, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The globals are the process's: one test at a time, each from a clean
    /// state.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        *texts() = Texts { wanted: Vec::new(), patch: [const { Vec::new() }; TABLES], added: 0, present: 0, failed: 0 };
        guard
    }

    /// The settings table's layout as shipped: its size once inflated, its
    /// map's place, its first group's control bytes.
    const SETTINGS_SIZE: usize = 0x13370;
    const SETTINGS_MAP_AT: usize = 0x9C10;
    const FIRST: [u8; 16] = [0x4F, 0x49, 0x28, 0x15, 0x11, 0x78, 0x06, 0x09, 0x6C, 0x7E, 0x6A, 0x58, 0x2D, 0x33, 0x80, 0x80];
    const MAGIC: (usize, &[u8; 4]) = (0x10, b"0DRP");
    /// Where a stored pointer's offsets start.
    const STORED: u64 = 0x5000_0000;

    fn rd(at: usize) -> u64 {
        // SAFETY: inside a resource of the test's.
        unsafe { (at as *const u64).read_unaligned() }
    }

    fn wr(at: usize, v: u64) {
        // SAFETY: inside a resource of the test's.
        unsafe { (at as *mut u64).write_unaligned(v) }
    }

    /// A resource read into memory of its own (16-byte aligned, kept for the
    /// process's life), its stored pointers fixed up as the loader does: the
    /// header's and the blocks'. Its references are not.
    fn place(bytes: Vec<u8>) -> usize {
        let mem: &'static mut [u128] = vec![0u128; bytes.len().div_ceil(16)].leak();
        let at = mem.as_mut_ptr() as usize;
        // SAFETY: `mem` has room for `bytes`.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        let fix = |p: usize| {
            let v = rd(p);
            if (STORED..STORED + bytes.len() as u64).contains(&v) {
                wr(p, v - STORED + at as u64);
            }
        };
        for field in [0x08, 0x28, BLOCKS, 0x40] {
            fix(at + field);
        }
        for b in 0..blocks(at) {
            fix(rd(at + BLOCKS) as usize + b * 16 + 8);
        }
        at
    }

    fn blocks(res: usize) -> usize {
        // SAFETY: the header's count, inside the resource.
        usize::from(unsafe { ((res + BLOCK_COUNT) as *const u16).read_unaligned() })
    }

    /// A block's (type, size, pointer).
    fn block(res: usize, b: usize) -> (u32, usize, usize) {
        let at = rd(res + BLOCKS) as usize + b * 16;
        (rd(at) as u32, (rd(at) >> 32) as usize, rd(at + 8) as usize)
    }

    /// The title's resolver (0x144E95B70): a reference's block pointer
    /// plus its offset (bits 20 to 55); 0 for a null one.
    fn resolve(res: usize, v: u64) -> u64 {
        if v << 8 == 0 {
            return 0;
        }
        let b = (v & 0xF_FFFF) as usize;
        block(res, b - 1).2 as u64 + ((v >> 20) & ((1 << 36) - 1))
    }

    /// The title's op 2 of its load visitor (0x144E95680, at 0x144E9583C):
    /// a reference at `at` becomes a pointer; a null one 0; one whose block
    /// number less 1 is not below the block count is left as it is.
    fn op2(res: usize, at: usize) {
        let v = rd(at);
        if v & 0x00FF_FFFF_FFFF_FFFF == 0 {
            wr(at, 0);
        } else if ((v & 0xF_FFFF) as usize).wrapping_sub(1) < blocks(res) {
            wr(at, resolve(res, v));
        }
    }

    /// The title's placing of a text table's references, its program for
    /// the three types with references: each element's string (+8), the
    /// map header's map (+8), every slot's value (+8) of every group.
    fn visit(res: usize) {
        for b in 0..blocks(res) {
            let (kind, size, ptr) = block(res, b);
            match kind {
                0xA847_8889 => (0..size / 16).for_each(|e| op2(res, ptr + e * 16 + 8)),
                MAP_HEADER => op2(res, ptr + 8),
                0x101 => (0..size / GROUP).for_each(|g| (0..16).for_each(|s| op2(res, ptr + g * GROUP + 16 + s * 16 + 8))),
                _ => {}
            }
        }
    }

    /// The map of a resource, by its map header.
    fn map_of(res: usize) -> usize {
        (0..blocks(res)).map(|b| block(res, b)).find(|b| b.0 == MAP_HEADER).map(|b| rd(b.2 + 8) as usize).expect("a map")
    }

    /// The title's `resource_place` of `res` with our hook around it: what
    /// [`placing`] took, the title's placing, then [`placed`]. `keep`: the
    /// placement keeps a copy of its own and clears the context.
    fn hooked_place(res: usize, keep: bool) -> Option<usize> {
        let context: &'static mut usize = Box::leak(Box::new(res));
        let context = std::ptr::from_mut(context) as usize;
        // SAFETY: a context of the test's: the resource's header.
        let header = unsafe { placing(context) };
        visit(res);
        if keep {
            wr(context, 0);
        }
        if let Some(h) = header {
            // SAFETY: as above.
            unsafe { placed(context, h) };
        }
        header
    }

    /// A key looked up in a placed map as its layout says: probed from its
    /// home group, the slot's value a pointer to the element, the element's
    /// second half a pointer to the string.
    fn look_up(spec: &Spec, map: usize, key: u32) -> Option<String> {
        let home = (key >> 7) as usize & (spec.groups - 1);
        for step in 0..spec.groups {
            let group = map + ((home + step) & (spec.groups - 1)) * GROUP;
            // SAFETY: inside the map.
            let control = unsafe { std::slice::from_raw_parts(group as *const u8, 16) };
            for (i, &c) in control.iter().enumerate() {
                let slot = group + 16 + i * 16;
                if c == (key & 0x7F) as u8 && rd(slot) as u32 == key {
                    let element = rd(slot + 8) as usize;
                    // SAFETY: a placed value: its element and string.
                    let s = unsafe { CStr::from_ptr(rd(element + 8) as *const _) };
                    return Some(s.to_string_lossy().into_owned());
                }
            }
            if control.contains(&EMPTY) {
                return None;
            }
        }
        None
    }

    /// Every key of a stored map (its pointers fixed up, its references
    /// not) and its string, through the stored references.
    fn stored_texts(res: usize, spec: &Spec) -> Vec<(u32, String)> {
        let map = resolve(res, rd((0..blocks(res)).map(|b| block(res, b)).find(|b| b.0 == MAP_HEADER).unwrap().2 + 8)) as usize;
        let mut out = Vec::new();
        for g in 0..spec.groups {
            for i in 0..16 {
                // SAFETY: inside the map.
                if unsafe { *((map + g * GROUP + i) as *const u8) } == EMPTY {
                    continue;
                }
                let slot = map + g * GROUP + 16 + i * 16;
                let element = resolve(res, rd(slot + 8)) as usize;
                let string = resolve(res, rd(element + 8)) as usize;
                // SAFETY: a string of the resource's strings block.
                let s = unsafe { CStr::from_ptr(string as *const _) };
                out.push((rd(slot) as u32, s.to_string_lossy().into_owned()));
            }
        }
        out
    }

    /// A settings table laid out as the title's, as stored: as many keys as
    /// the shipped map (made up, with the table's key among them), its first
    /// group as shipped, each key's string `text <n>`.
    fn made_up() -> Vec<u8> {
        let spec = &SPECS[Table::Settings as usize];
        let mut b = vec![0u8; SETTINGS_SIZE];
        let put64 = |b: &mut [u8], at: usize, v: u64| b[at..at + 8].copy_from_slice(&v.to_le_bytes());
        b[MAGIC.0..MAGIC.0 + 4].copy_from_slice(MAGIC.1);
        let (elements, strings, root) = (0x10000usize, 0x60usize, 0xE070usize);
        put64(&mut b, BLOCKS, STORED + 0xE010);
        b[BLOCK_COUNT..BLOCK_COUNT + 2].copy_from_slice(&4u16.to_le_bytes());
        for g in 0..spec.groups {
            b[SETTINGS_MAP_AT + g * GROUP..SETTINGS_MAP_AT + g * GROUP + 16].fill(EMPTY);
        }
        // The table's key, in its home group's slot 13.
        let mut keys = vec![((spec.has >> 7) as usize & (spec.groups - 1), 13, spec.has)];
        for (i, &c) in FIRST.iter().enumerate().filter(|(_, c)| **c != EMPTY) {
            keys.push((0, i, u32::from(c)));
        }
        'groups: for g in 1..spec.groups {
            for i in 0..13 {
                if keys.len() == spec.keys {
                    break 'groups;
                }
                keys.push((g, i, ((g as u32) << 7) | (0x40 + i as u32)));
            }
        }
        let mut text = strings;
        for (n, &(g, i, key)) in keys.iter().enumerate() {
            let group = SETTINGS_MAP_AT + g * GROUP;
            b[group + i] = (key & 0x7F) as u8;
            b[group + 16 + i * 16..group + 20 + i * 16].copy_from_slice(&key.to_le_bytes());
            put64(&mut b, group + 24 + i * 16, ((n as u64) << 24) | 1);
            let s = format!("text {n}\0");
            b[text..text + s.len()].copy_from_slice(s.as_bytes());
            put64(&mut b, elements + n * 16 + 8, (((text - strings) as u64) << 20) | 4);
            text += s.len();
        }
        put64(&mut b, root, (spec.groups as u64) | ((keys.len() as u64) << 32));
        put64(&mut b, root + 8, 3);
        for (n, (kind, size, at)) in [
            (0xA847_8889u32, keys.len() * 16, elements),
            (MAP_HEADER, 16, root),
            (0x101, spec.groups * GROUP, SETTINGS_MAP_AT),
            (0x10, text - strings, strings),
        ]
        .into_iter()
        .enumerate()
        {
            put64(&mut b, 0xE010 + n * 16, u64::from(kind) | ((size as u64) << 32));
            put64(&mut b, 0xE018 + n * 16, STORED + at as u64);
        }
        b
    }

    /// `n` texts of ours for keys the table lacks (and the tab's key).
    fn ours(spec: &Spec, have: &[(u32, String)], n: usize) -> Vec<(u32, String)> {
        let mut out = vec![(crate::settings::gfxtab::TAB, "Graphics".to_string())];
        let mut key = 0x1357_9BDFu32;
        while out.len() < n {
            key = key.wrapping_mul(0x9E37_79B9).wrapping_add(0x7F4A_7C15);
            if have.iter().all(|(k, _)| *k != key) && out.iter().all(|(k, _)| *k != key) {
                out.push((key, format!("ours {} of the {} table", out.len(), spec.what)));
            }
        }
        out.retain(|(k, _)| have.iter().all(|(h, _)| h != k));
        out
    }

    /// The whole path on a settings table placed as the title places it,
    /// through the hook: some texts of ours given before the placing, the
    /// rest after; then every key of the title's and of ours looked up,
    /// and a key it has kept.
    fn placed_table_takes_our_texts(res: usize, ours_n: usize) {
        let spec = &SPECS[Table::Settings as usize];
        let shipped = stored_texts(res, spec);
        assert!(shipped.len() >= spec.keys);
        let ours = ours(spec, &shipped, ours_n);
        let (before, after) = ours.split_at(ours.len() / 3);
        for (key, text) in before {
            add(*key, text);
        }
        assert!(hooked_place(res, false).is_some(), "taken for a text table");
        let map = map_of(res);
        assert_eq!(texts().patch[Table::Settings as usize].iter().map(|p| p.map).collect::<Vec<_>>(), vec![map]);
        for (key, text) in after {
            add(*key, text);
        }
        // A key the title has keeps its text.
        add(shipped[7].0, "not the title's");
        let (added, present, failed) = counts();
        assert_eq!((added, failed), (ours.len(), 0));
        assert_eq!(present, 1);
        for (key, text) in shipped.iter().chain(&ours) {
            assert_eq!(look_up(spec, map, *key).as_deref(), Some(text.as_str()), "key {key:08x}");
        }
        assert_eq!(check(spec, map).map(|s| s.keys), Ok(shipped.len() + ours.len()));
        assert!(has(ours[0].0) && has(shipped[0].0));
    }

    #[test]
    fn a_made_up_table_takes_our_texts() {
        let _serial = serial();
        placed_table_takes_our_texts(place(made_up()), 150);
    }

    #[test]
    fn a_table_placed_again_takes_them_again() {
        let _serial = serial();
        let spec = &SPECS[Table::Settings as usize];
        let first = place(made_up());
        hooked_place(first, false);
        add(0x0BAD_F00D, "ours");
        let second = place(made_up());
        hooked_place(second, false);
        for map in [map_of(first), map_of(second)] {
            assert_eq!(look_up(spec, map, 0x0BAD_F00D).as_deref(), Some("ours"));
        }
    }

    #[test]
    fn other_resources_and_copies_are_not_taken() {
        let _serial = serial();
        // A resource of many blocks: not looked at.
        let res = place(made_up());
        wr(res + BLOCK_COUNT, (rd(res + BLOCK_COUNT) & !0xFFFF) | 40);
        let context = std::ptr::from_ref(Box::leak(Box::new(res))) as usize;
        // SAFETY: a context of the test's.
        assert_eq!(unsafe { placing(context) }, None);
        // A placement that keeps a copy of its own: not taken.
        let res = place(made_up());
        assert!(hooked_place(res, true).is_some());
        assert!(texts().patch[Table::Settings as usize].is_empty());
        // A text table without the Settings screen's key: not taken.
        let mut bytes = made_up();
        let spec = &SPECS[Table::Settings as usize];
        let home = SETTINGS_MAP_AT + ((spec.has >> 7) as usize & (spec.groups - 1)) * GROUP;
        bytes[home + 16 + 13 * 16..home + 20 + 13 * 16].copy_from_slice(&(spec.has ^ 0x100).to_le_bytes());
        assert!(hooked_place(place(bytes), false).is_some());
        assert!(texts().patch[Table::Settings as usize].is_empty());
    }

    /// The title's own table, from the game's `data.rpf` read now
    /// (`LARP_TEST_DATA_RPF`, else the game's usual place): its zlib
    /// chunks of 64 KiB inflated, each at the 16-byte boundary after the
    /// last. Nothing of it is kept in the repository; without the file the
    /// tests using it pass without testing (they say so).
    fn from_data_rpf(offset: u64, size: usize) -> Option<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let path = std::env::var("LARP_TEST_DATA_RPF").unwrap_or_else(|_| r"C:\Games\GTA6 Xbox v1.0.2.1\data.rpf".into());
        let Ok(mut f) = std::fs::File::open(&path) else {
            println!("skipped: no {path}");
            return None;
        };
        let mut out = Vec::with_capacity(size);
        let mut at = offset;
        while out.len() < size {
            let mut input = vec![0u8; 0x14000];
            f.seek(SeekFrom::Start(at)).ok()?;
            let got = f.read(&mut input).ok()?;
            let mut chunk = vec![0u8; 0x10000];
            let mut z = zlib_rs::Inflate::new(true, 15);
            loop {
                let (i, o) = (z.total_in() as usize, z.total_out() as usize);
                match z.decompress(&input[i..got], &mut chunk[o..], zlib_rs::InflateFlush::NoFlush) {
                    Ok(zlib_rs::Status::StreamEnd) => break,
                    Ok(zlib_rs::Status::Ok) if (z.total_in() as usize, z.total_out() as usize) != (i, o) => {}
                    other => panic!("{path} at {at:#x}: not a zlib chunk ({other:?})"),
                }
            }
            let made = z.total_out() as usize;
            out.extend_from_slice(&chunk[..made]);
            at = (at + z.total_in() + 15) & !15;
            if made < chunk.len() {
                break;
            }
        }
        assert_eq!(out.len(), size, "{path} at {offset:#x}: the table's size");
        Some(out)
    }

    #[test]
    fn the_titles_settings_table_takes_our_texts() {
        let _serial = serial();
        let Some(bytes) = from_data_rpf(0x1B8_3010, SETTINGS_SIZE) else { return };
        assert_eq!(&bytes[MAGIC.0..MAGIC.0 + 4], MAGIC.1);
        assert_eq!(&bytes[SETTINGS_MAP_AT..SETTINGS_MAP_AT + 16], &FIRST);
        // Its 201 empty slots: 160 of ours.
        placed_table_takes_our_texts(place(bytes), 160);
    }

    /// joaat's per-character step undone: the hash before `word`.
    fn before(word: &str, h: u32) -> u32 {
        let undo_xor = |h: u32, n: u32| (0..32 / n + 1).fold(h, |r, _| h ^ (r >> n));
        let inverse = |m: u32| (0..5).fold(m, |x, _| x.wrapping_mul(2u32.wrapping_sub(m.wrapping_mul(x))));
        word.bytes().rev().fold(h, |h, c| undo_xor(h, 6).wrapping_mul(inverse(1 + (1 << 10))).wrapping_sub(u32::from(c)))
    }

    /// joaat's finish undone.
    fn unfinish(h: u32) -> u32 {
        let undo_xor = |h: u32, n: u32| (0..32 / n + 1).fold(h, |r, _| h ^ (r >> n));
        let inverse = |m: u32| (0..5).fold(m, |x, _| x.wrapping_mul(2u32.wrapping_sub(m.wrapping_mul(x))));
        undo_xor(h.wrapping_mul(inverse(1 + (1 << 15))), 11).wrapping_mul(inverse(1 + (1 << 3)))
    }

    #[test]
    fn the_ultra_key_follows_the_words_tables_keys() {
        use crate::settings::gfxtab::joaat;
        // Undoing works: a hash of "abc" + "high" back to the hash of "abc".
        let unfinished = |s: &str| unfinish(joaat(s));
        assert_eq!(before("high", unfinished("abchigh")), before("", unfinished("abc")));
        assert_eq!(unfinish(joaat("abc")), before("abc", unfinished("abcabc")));
        // The five keys share one prefix.
        let keys = [(0x28AB_3915, "high"), (0x154A_6CD8, "low"), (0x7827_82AD, "med"), (0xA36D_2958, "leave"), (0x949B_314F, "lever")];
        let prefix = before(keys[0].1, unfinish(keys[0].0));
        for (key, word) in keys {
            assert_eq!(before(word, unfinish(key)), prefix, "{word}");
        }
        // The prefix, then "ultra", finished as joaat finishes.
        let h = b"ultra".iter().fold(prefix, |h, &c| {
            let h = h.wrapping_add(u32::from(c));
            let h = h.wrapping_add(h << 10);
            h ^ (h >> 6)
        });
        let h = h.wrapping_add(h << 3);
        let h = h ^ (h >> 11);
        assert_eq!(h.wrapping_add(h << 15), ULTRA);
    }

    #[test]
    fn the_titles_words_table_takes_ultra() {
        let _serial = serial();
        let spec = &SPECS[Table::Words as usize];
        let Some(bytes) = from_data_rpf(0x19B_8930, 0x480) else { return };
        let res = place(bytes);
        let shipped = stored_texts(res, spec);
        assert_eq!(shipped.len(), spec.keys);
        add_to(Table::Words, ULTRA, "Ultra");
        assert!(hooked_place(res, false).is_some());
        let map = map_of(res);
        assert_eq!(counts(), (1, 0, 0));
        for (key, text) in &shipped {
            assert_eq!(look_up(spec, map, *key).as_deref(), Some(text.as_str()), "key {key:08x}");
        }
        assert_eq!(look_up(spec, map, ULTRA).as_deref(), Some("Ultra"));
    }

    #[test]
    fn the_quality_stepper_keys_follow_one_prefix() {
        // The keys mapped by ConversionID 0xFF1C2A78 in data.rpf 0x1C330000:
        // low (0xD4F738DF), med (0x5C989DF7), high (0x9C1CC48D), cust (0xC7506FEE),
        // spec (0x1A2C3409) all share unfinished joaat prefix 0x81942D68.
        let keys = [
            (QUALITY_LOW, "low"),
            (0x5C98_9DF7, "med"),
            (0x9C1C_C48D, "high"),
            (QUALITY_CUSTOM, "cust"),
            (QUALITY_SPECIAL, "spec"),
        ];
        let prefix = before(keys[0].1, unfinish(keys[0].0));
        assert_eq!(prefix, 0x8194_2D68);
        for (key, word) in keys {
            assert_eq!(before(word, unfinish(key)), prefix, "{word}");
        }
    }

    /// Inflates a single zlib stream from `data.rpf` at `offset` (e.g. the
    /// global text table at `0x19BE010`, 0x3B0000 bytes).
    fn from_data_rpf_stream(offset: u64, compressed_cap: usize, size: usize) -> Option<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let path = std::env::var("LARP_TEST_DATA_RPF").unwrap_or_else(|_| r"C:\Games\GTA6 Xbox v1.0.2.1\data.rpf".into());
        let Ok(mut f) = std::fs::File::open(&path) else {
            println!("skipped: no {path}");
            return None;
        };
        let mut input = vec![0u8; compressed_cap];
        f.seek(SeekFrom::Start(offset)).ok()?;
        let got = f.read(&mut input).ok()?;
        let mut out = vec![0u8; size];
        let mut z = zlib_rs::Inflate::new(true, 15);
        loop {
            let (i, o) = (z.total_in() as usize, z.total_out() as usize);
            match z.decompress(&input[i..got], &mut out[o..], zlib_rs::InflateFlush::NoFlush) {
                Ok(zlib_rs::Status::StreamEnd) => break,
                Ok(zlib_rs::Status::Ok) if (z.total_in() as usize, z.total_out() as usize) != (i, o) => {}
                other => panic!("{path} at {offset:#x}: not a zlib stream ({other:?})"),
            }
        }
        assert_eq!(z.total_out() as usize, size, "{path} at {offset:#x}: table size");
        Some(out)
    }

    #[test]
    fn the_titles_global_table_takes_quality_words() {
        let _serial = serial();
        let spec = &SPECS[Table::Global as usize];
        let Some(bytes) = from_data_rpf_stream(0x19B_E010, 0x16_0000, 0x3B_0000) else { return };
        let res = place(bytes);
        add_to(Table::Global, QUALITY_ULTRA, "Ultra");
        add_to(Table::Global, QUALITY_CUSTOM, "Custom");
        add_to(Table::Global, QUALITY_SPECIAL, "Special");
        assert!(hooked_place(res, false).is_some(), "global text table taken");
        let map = map_of(res);
        assert_eq!(counts(), (3, 0, 0));
        assert_eq!(look_up(spec, map, QUALITY_LOW).as_deref(), Some("Low"));
        assert_eq!(look_up(spec, map, 0x5C98_9DF7).as_deref(), Some("Medium"));
        assert_eq!(look_up(spec, map, 0x9C1C_C48D).as_deref(), Some("High"));
        assert_eq!(look_up(spec, map, QUALITY_ULTRA).as_deref(), Some("Ultra"));
        assert_eq!(look_up(spec, map, QUALITY_CUSTOM).as_deref(), Some("Custom"));
        assert_eq!(look_up(spec, map, QUALITY_SPECIAL).as_deref(), Some("Special"));
    }
}
