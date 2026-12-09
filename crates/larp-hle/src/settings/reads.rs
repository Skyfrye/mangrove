//! `LARP_SETTINGS_READS=1` (off by default): which fields of the title's
//! current settings block its own code reads, a diagnostic. The 12-08
//! settings sweep found 62 of 85 options changing nothing visible though
//! the title's apply takes each value; a field no title code reads after
//! the apply is one no setting of it can change.
//!
//! The pages that hold the manager's current block get `PAGE_GUARD` once
//! the manager is first seen ([`arm`], from `asking`). An access to them
//! raises a guard-page violation, which clears the guard: an access by
//! title code (its instruction in the title's image) inside the block is
//! noted for the 4-byte field it touched, with the instruction's address;
//! the thread then runs the one instruction (the trap flag) and the guard
//! is put back at the single step that follows. Accesses by other code, or
//! to other bytes of the pages, are let through the same way. Another
//! thread touching a page while one steps is not seen (the guard is one
//! per page): a survey of who reads what, not a count.
//!
//! A copy of the whole block (the apply's) touches every field from one
//! or two instructions: an instruction seen at more than [`COPY_FIELDS`]
//! fields is taken for a copy and left out of the verdict. Every 30 s,
//! while something new was seen, a line names the fields read and by what;
//! the options of the file and the menu whose fields no title code read
//! but a copy are listed by key.
//!
//! What it cannot tell (rd1, 12-08): title code reads the profile fields
//! below 0x3d8 from this block, but the graphics part (0x460 on) only
//! through the apply's copy (two instructions, 101 fields each) into blocks
//! of its own. An option listed as unread is then read from such a copy,
//! not shown to be ignored; the copies' destinations are not watched.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

use larp_game::settings::{BLOCK_SIZE, SETTINGS, Target};
use windows_sys::Win32::Foundation::{EXCEPTION_SINGLE_STEP, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::Memory::{
    MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_PROTECTION_FLAGS, VirtualProtect, VirtualQuery,
};

const STATUS_GUARD_PAGE_VIOLATION: NTSTATUS = 0x8000_0001_u32 as NTSTATUS;
const FIELDS: usize = BLOCK_SIZE.div_ceil(4);
/// Instructions kept per field.
const SLOTS: usize = 8;
/// An instruction seen at more fields than this is a copy of the block.
const COPY_FIELDS: usize = 16;
const PAGE: usize = 0x1000;

/// Whether the switch is on.
pub(super) fn wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SETTINGS_READS").is_ok_and(|v| v.trim() == "1"))
}

/// The block's address, the guarded pages (first, end) and their
/// protection before the guard; the title's image (base, end).
static BLOCK: AtomicUsize = AtomicUsize::new(0);
static PAGES: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static PROTECT: AtomicU32 = AtomicU32::new(0);
static IMAGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// Per field, the title's instructions seen touching it (image offsets + 1;
/// 0 free), and the accesses noted.
static SEEN: [[AtomicU64; SLOTS]; FIELDS] = [const { [const { AtomicU64::new(0) }; SLOTS] }; FIELDS];
static HITS: [AtomicU32; FIELDS] = [const { AtomicU32::new(0) }; FIELDS];
/// Accesses by other code (the layer's own copies, the menu).
static OTHERS: AtomicU64 = AtomicU64::new(0);
/// Something new was noted since the last line.
static NEW: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The page this thread steps through, to guard again at its step.
    static STEPPING: Cell<usize> = const { Cell::new(0) };
}

static ONCE: std::sync::Once = std::sync::Once::new();

/// The block is watched (or the attempt was made).
pub(super) fn armed() -> bool {
    ONCE.is_completed()
}

/// The title's settings manager was first seen: guards its current block
/// (`manager + current_at`), once, with the switch on.
pub(super) fn arm(manager: usize, current_at: usize) {
    if !wanted() || manager == 0 {
        return;
    }
    ONCE.call_once(|| {
        // The title's image from the manager's table of functions.
        // SAFETY: the manager is the title's object; its first word is its
        // table, in the title's image.
        let table = unsafe { (manager as *const usize).read() };
        let Some((base, end)) = image_of(table) else {
            tracing::warn!("settings reads: the title's image not found from the manager's table {table:#x}");
            return;
        };
        let block = manager + current_at;
        let first = block & !(PAGE - 1);
        let end_page = (block + BLOCK_SIZE).next_multiple_of(PAGE);
        // SAFETY: MEMORY_BASIC_INFORMATION is plain data; a query of our own space.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(first as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            return;
        }
        BLOCK.store(block, Relaxed);
        PAGES[0].store(first, Relaxed);
        PAGES[1].store(end_page, Relaxed);
        PROTECT.store(info.Protect & !PAGE_GUARD, Relaxed);
        IMAGE[0].store(base, Relaxed);
        IMAGE[1].store(end, Relaxed);
        // SAFETY: a handler that reads the record it is given, changes the
        // context's trap flag and guards pages of the block again.
        unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
        let mut page = first;
        while page < end_page {
            guard(page);
            page += PAGE;
        }
        tracing::info!(
            block = format_args!("{block:#x}"),
            pages = (end_page - first) / PAGE,
            "settings reads (LARP_SETTINGS_READS=1): the title's current settings block is watched"
        );
        let _ = std::thread::Builder::new().name("larp-settings-reads".into()).spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            if NEW.swap(false, Relaxed) {
                report();
            }
        });
    });
}

/// The image holding `address`: its base (the allocation's) and end (its
/// PE header's size of image).
fn image_of(address: usize) -> Option<(usize, usize)> {
    // SAFETY: as in `arm`.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { VirtualQuery(address as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return None;
    }
    let base = info.AllocationBase as usize;
    // SAFETY: an image's first page holds its headers: "MZ", then at
    // +0x3C the PE header's offset, whose optional header holds the size
    // of the image at +0x50 from the signature.
    unsafe {
        if (base as *const u16).read_unaligned() != 0x5A4D {
            return None;
        }
        let pe = base + (base as *const u8).add(0x3C).cast::<u32>().read_unaligned() as usize;
        if (pe as *const u32).read_unaligned() != 0x4550 {
            return None;
        }
        let size = ((pe + 0x50) as *const u32).read_unaligned() as usize;
        (address < base + size).then_some((base, base + size))
    }
}

fn guard(page: usize) {
    let mut old: PAGE_PROTECTION_FLAGS = 0;
    // SAFETY: a committed page of the manager's object, given its own
    // protection again with the guard.
    unsafe { VirtualProtect(page as *const _, PAGE, PROTECT.load(Relaxed) | PAGE_GUARD, &mut old) };
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes the exception being dispatched.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    if record.ExceptionCode == EXCEPTION_SINGLE_STEP {
        let page = STEPPING.with(|s| s.replace(0));
        if page == 0 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        guard(page);
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    if record.ExceptionCode != STATUS_GUARD_PAGE_VIOLATION || record.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let at = record.ExceptionInformation[1];
    let (first, end) = (PAGES[0].load(Relaxed), PAGES[1].load(Relaxed));
    if at < first || at >= end {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let rip = record.ExceptionAddress as usize;
    let (base, image_end) = (IMAGE[0].load(Relaxed), IMAGE[1].load(Relaxed));
    let block = BLOCK.load(Relaxed);
    if (base..image_end).contains(&rip) {
        if (block..block + BLOCK_SIZE).contains(&at) {
            note((at - block) / 4, (rip - base) as u64 + 1);
        }
    } else {
        OTHERS.fetch_add(1, Relaxed);
    }
    // Run the instruction, then guard the page again at the single step.
    STEPPING.with(|s| s.set(at & !(PAGE - 1)));
    context.EFlags |= 0x100;
    EXCEPTION_CONTINUE_EXECUTION
}

fn note(field: usize, rip: u64) {
    HITS[field].fetch_add(1, Relaxed);
    for slot in &SEEN[field] {
        match slot.compare_exchange(0, rip, Relaxed, Relaxed) {
            Ok(_) => {
                NEW.store(true, Relaxed);
                return;
            }
            Err(held) if held == rip => return,
            Err(_) => {}
        }
    }
}

/// The line: fields read by title code that is no copy, by what; then the
/// options whose fields only a copy touched.
fn report() {
    let mut fields_of: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    for f in &SEEN {
        for slot in f {
            match slot.load(Relaxed) {
                0 => {}
                rip => *fields_of.entry(rip).or_default() += 1,
            }
        }
    }
    let copy = |rip: u64| fields_of.get(&rip).copied().unwrap_or(0) > COPY_FIELDS;
    let read = |field: usize| SEEN[field].iter().any(|s| matches!(s.load(Relaxed), r if r != 0 && !copy(r)));
    let mut lines = Vec::new();
    for field in 0..FIELDS {
        if !read(field) {
            continue;
        }
        let rips: Vec<String> = SEEN[field]
            .iter()
            .filter_map(|s| match s.load(Relaxed) {
                0 => None,
                r if copy(r) => None,
                r => Some(format!("+{:#x}", r - 1)),
            })
            .collect();
        lines.push(format!("{:#x} x{} by {}", field * 4, HITS[field].load(Relaxed), rips.join(" ")));
    }
    let mut unread = Vec::new();
    for s in SETTINGS {
        if let Target::Field { at, .. } = s.target {
            if at < BLOCK_SIZE && !read(at / 4) {
                unread.push(format!("{}@{at:#x}", s.key));
            }
        }
    }
    let copies: Vec<String> = fields_of.iter().filter(|&(_, &n)| n > COPY_FIELDS).map(|(r, n)| format!("+{:#x} ({n})", r - 1)).collect();
    tracing::info!(
        "settings reads: title code read {} fields of the block (copies left out: {}; the layer's own accesses {}): {}",
        lines.len(),
        if copies.is_empty() { "none".to_owned() } else { copies.join(" ") },
        OTHERS.load(Relaxed),
        lines.join("; ")
    );
    tracing::info!("settings reads: options whose field no title code read yet ({}): {}", unread.len(), unread.join(" "));
}
