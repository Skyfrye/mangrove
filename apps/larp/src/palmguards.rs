//! Two guards of the title's start and of its removals, each behind its own switch (off by default; `1` turns it
//! on). Both are byte-checked in the build `titleguards::BUILD` names and place nothing where one byte differs.
//! Ports of DismalWraps/Palmline 482d9bc9dd and 64befb61c4 (GPL-3.0), same build.
//!
//! - `LARP_FRAME_POOL_WAIT=1`: the title's frame pools (six, each a word with the low and high mark) are written by
//!   a set-up on another thread at the start; an allocation at +0x31E80 that reads its pool's word before that
//!   reads 0, logs and stops at its own `int3` (the "Game Init, frame 0" stop, about one start in 22 on the PC the
//!   fork found it on; the owner's PC, build 67, 12-22, on the loading screen). A vectored handler for exactly the
//!   allocation's two breaks (from the top, from the bottom) waits in 1 ms steps up to 10 s until the set-up has
//!   written the pool's word and address and the last pool's last row, gives back the lock the title took before
//!   its break, and has the allocation begin again where it first reads the pool: what it had worked out from the
//!   address was the old one's (the fork went on behind the word's read, with that and with the lock held). A
//!   pool set up and full, a set-up not done after the wait, and every other exception go on as the title has
//!   them. The cost is at most a 10 s wait at start.
//! - `LARP_LEAVING_GUARD=1`: the title takes a person's or a vehicle's record away a little before its place is
//!   free, and its removals use the record they look up unchecked: a write to +0x14 at +0x24A5EEE, reads of +0x6A0
//!   at +0x2363D4C and +0x2363D86. The three calls to the lookups now get, where the lookup finds none, a record
//!   that says "already leaving", and the title's own tests end the removal. The time is said in the log at 1, 2,
//!   4, 8... times.



use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{EXCEPTION_BREAKPOINT, GetLastError, NTSTATUS, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};

fn on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

// ---- LARP_FRAME_POOL_WAIT ---------------------------------------------------------------------------------------

/// The allocation's break when it takes from the top of a pool, with the call after it that gives the lock back.
const BREAKS: usize = 0x3_1F50;
/// `int3; mov rcx, rbp; call UNLOCK`
const BREAKS_OLD: [u8; 9] = [0xCC, 0x48, 0x89, 0xE9, 0xE8, 0x57, 0xBB, 0xD6, 0x04];
/// The same from the bottom: `int3; lea rcx, [LOCK]; call UNLOCK`.
const BREAKS_LOW: usize = 0x3_202C;
const BREAKS_LOW_OLD: [u8; 13] = [0xCC, 0x48, 0x8D, 0x0D, 0x74, 0xC4, 0x77, 0x07, 0xE8, 0x77, 0xBA, 0xD6, 0x04];
/// Where the allocation goes on: `mov ebx, [rcx+r12*4]; add rbx, [rsi+r12*8]; lea rcx, [ROWS]; mov rdi, rax;
/// lea rax, [r12+r12*2]; sub rbx, [rcx+rax*8]; lea rax, [STATES]; mov r14, [rax+r12*8]; test bpl, bpl; je <low>`.
/// It needs `rcx` = the offsets, `rsi` = the addresses, `rax` = the alignment (`rdi` at either break), `bpl` = 0
/// from the bottom or not, `r12` = the pool and the size at `[rsp+0x20]`, which no break has changed.
const GOES_ON: usize = 0x3_1EC6;
const GOES_ON_OLD: [u8; 46] = [
    0x42, 0x8B, 0x1C, 0xA1, 0x4A, 0x03, 0x1C, 0xE6, 0x48, 0x8D, 0x0D, 0xFB, 0xC2, 0x77, 0x07, 0x48, 0x89, 0xC7, 0x4B, 0x8D, 0x04, 0x64, 0x48,
    0x2B, 0x1C, 0xC1, 0x48, 0x8D, 0x05, 0x59, 0xC4, 0x77, 0x07, 0x4E, 0x8B, 0x34, 0xE0, 0x40, 0x84, 0xED, 0x0F, 0x84, 0xE1, 0x00, 0x00, 0x00,
];
/// The lock both breaks hold, and the title's function that gives it back.
const LOCK: usize = 0x77A_E4A8;
const UNLOCK: usize = 0x4D9_DAB0;
/// The pools' words (u64 each), and how many pools there are.
const STATES: usize = 0x77A_E340;
const POOLS: u64 = 6;
/// The pools' addresses now (u64 each) and their offsets (u32 each).
const ADDRESSES: usize = 0x77A_E310;
const OFFSETS: usize = 0x77A_E2A0;
/// The set-up (+0xCC8170) writes every pool's word first and then, pool by pool, its address, its offset and its
/// row of addresses, 24 bytes a pool at +0x77AE1D0: the second of the last pool's row is what it writes last.
const LAST_WRITTEN: usize = 0x77A_E1D0 + 5 * 24 + 8;
/// What the title's image must reach to for the guard to look at it.
const NEEDED: usize = LOCK + 32;
const WAIT_MOST: Duration = Duration::from_secs(10);

/// The break the handler acts for: image base, or 0 for none.
static BASE: AtomicUsize = AtomicUsize::new(0);
static CAUGHT: AtomicU32 = AtomicU32::new(0);
static WAIT_MOST_MS: AtomicU64 = AtomicU64::new(WAIT_MOST.as_millis() as u64);

/// Whether a break at `at` (offset from the image) with these registers is one of the allocation's with a pool
/// never set up: the word read as 0 (`r14`), a pool number the title has (`r12`). `Some(true)` from the top.
fn never_set_up(at: usize, r12: u64, r14: u64) -> Option<bool> {
    let top = match at {
        _ if at == BREAKS || at == BREAKS + 1 => true,
        _ if at == BREAKS_LOW || at == BREAKS_LOW + 1 => false,
        _ => return None,
    };
    (r14 == 0 && r12 < POOLS).then_some(top)
}

/// The word of pool `pool` once the set-up has written all six pools, 0 before. `read` reads the u64 at an offset
/// from the image, in the order asked (the set-up's last write first, so what is read after it is written too).
fn set_up(read: impl Fn(usize) -> u64, pool: usize) -> u64 {
    if read(LAST_WRITTEN) == 0 || read(ADDRESSES + pool * 8) == 0 {
        return 0;
    }
    read(STATES + pool * 8)
}

/// Has the allocation begin again at `GOES_ON`, where it first reads the pool.
fn begin_again(context: &mut CONTEXT, base: usize, top: bool) {
    context.Rcx = (base + OFFSETS) as u64;
    context.Rsi = (base + ADDRESSES) as u64;
    context.Rax = context.Rdi;
    context.Rbp = u64::from(top);
    context.Rip = (base + GOES_ON) as u64;
}

/// The word `state` gives once it is written (not 0), looked at a millisecond apart for at most `most`.
fn wait_for_word(state: impl Fn() -> u64, most: Duration) -> (Duration, Option<u64>) {
    let start = Instant::now();
    loop {
        let now = state();
        if now != 0 {
            return (start.elapsed(), Some(now));
        }
        let waited = start.elapsed();
        if waited >= most {
            return (waited, None);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

unsafe extern "system" fn on_break(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes the exception being dispatched; the record is read first.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_BREAKPOINT as NTSTATUS {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: the context of the thread that raised the exception.
    let context = unsafe { &mut *(*info).ContextRecord };
    let at = (record.ExceptionAddress as usize).wrapping_sub(base);
    let Some(top) = never_set_up(at, context.R12, context.R14) else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    // The wait and the log lines run between two of the title's instructions: the last error is put back.
    // SAFETY: plain reads and writes of the calling thread's own value.
    let last_error = unsafe { GetLastError() };
    let pool = context.R12 as usize;
    // SAFETY: the pools' values lie in the image's data, aligned; the set-up writes them from another thread.
    let read = |at: usize| unsafe { (*((base + at) as *const AtomicU64)).load(Ordering::Acquire) };
    let most = Duration::from_millis(WAIT_MOST_MS.load(Ordering::Relaxed));
    let (waited, written) = wait_for_word(|| set_up(read, pool), most);
    let result = match written {
        None => {
            tracing::error!(
                pool = context.R12,
                "frame pool wait: a pool was never set up and still is not after {} ms; the title's stop stands",
                most.as_millis()
            );
            EXCEPTION_CONTINUE_SEARCH
        }
        Some(_) => {
            // SAFETY: the title's own unlock, whose call stands right behind either break (compared as the handler
            // was placed), for the lock this thread took just before it.
            let unlock: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(base + UNLOCK) };
            unlock(base + LOCK);
            if CAUGHT.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    pool = context.R12,
                    waited_ms = waited.as_millis() as u64,
                    "frame pool wait: an allocation asked a pool before its set-up wrote it; it waited and goes on"
                );
            }
            begin_again(context, base, top);
            EXCEPTION_CONTINUE_EXECUTION
        }
    };
    // SAFETY: as above.
    unsafe { SetLastError(last_error) };
    result
}

fn frame_pool_wait(base: usize) {
    // SAFETY: inside the mapped image of the build, read only (the build is known, the offsets lie in its code).
    let same = |rva: usize, old: &[u8]| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, old.len()) == old };
    if !(same(BREAKS, &BREAKS_OLD) && same(BREAKS_LOW, &BREAKS_LOW_OLD) && same(GOES_ON, &GOES_ON_OLD)) {
        tracing::warn!("frame pool wait (LARP_FRAME_POOL_WAIT): the allocation's read or breaks differ; not placed");
        return;
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: the handler reads the record and the pools' values and changes the context only of the two breaks.
    if unsafe { AddVectoredExceptionHandler(1, Some(on_break)) }.is_null() {
        BASE.store(0, Ordering::Release);
        tracing::warn!("frame pool wait (LARP_FRAME_POOL_WAIT): the handler was not registered");
        return;
    }
    tracing::info!("frame pool wait: a pool not yet set up is waited for at title+{BREAKS:#x} (LARP_FRAME_POOL_WAIT=1)");
}

// ---- LARP_LEAVING_GUARD -----------------------------------------------------------------------------------------

/// A call of a removal that uses the record it looks up unchecked, the instruction after it that reads the answer
/// (compared too), the lookup it calls, and the stand-in.
struct RecordCall {
    what: &'static str,
    at: usize,
    old: [u8; 5],
    read: &'static [u8],
    lookup: usize,
    own: &'static AtomicUsize,
    ours: extern "system" fn(u32) -> usize,
}

static PERSON_RECORD: AtomicUsize = AtomicUsize::new(0);
static VEHICLE_RECORD: AtomicUsize = AtomicUsize::new(0);
const RECORD_CALLS: [RecordCall; 3] = [
    RecordCall {
        what: "a person already leaving is not deleted again",
        at: 0x24A_5EE9,
        old: [0xE8, 0x62, 0x32, 0x9B, 0x02],
        // lock bts dword [rax+0x14], 0; jb <out>
        read: &[0xF0, 0x0F, 0xBA, 0x68, 0x14, 0x00, 0x72],
        lookup: 0x4E5_9150,
        own: &PERSON_RECORD,
        ours: person_record,
    },
    RecordCall {
        what: "a vehicle already leaving is not deleted again",
        at: 0x236_3D47,
        old: [0xE8, 0xF4, 0x25, 0xA5, 0x02],
        // mov r15d, [rax+0x6A0]; test r15b, 0xA; jne <out>
        read: &[0x44, 0x8B, 0xB8, 0xA0, 0x06, 0x00, 0x00, 0x41, 0xF6, 0xC7, 0x0A, 0x0F, 0x85],
        lookup: 0x4DB_6340,
        own: &VEHICLE_RECORD,
        ours: vehicle_record,
    },
    RecordCall {
        what: "a vehicle may hang on one already leaving",
        at: 0x236_3D81,
        old: [0xE8, 0xBA, 0x25, 0xA5, 0x02],
        // test byte [rax+0x6A0], 2; je <take it instead>
        read: &[0xF6, 0x80, 0xA0, 0x06, 0x00, 0x00, 0x02, 0x74],
        lookup: 0x4DB_6340,
        own: &VEHICLE_RECORD,
        ours: vehicle_record,
    },
];

/// The record given for one that is gone, with the flags each removal tests for "already leaving": a person's bit
/// 0 at +0x14, a vehicle's bits 1 and 3 at +0x6A0. Nothing else of it is used.
static LEAVING: [AtomicU32; 0x6A4 / 4] = {
    let mut words = [const { AtomicU32::new(0) }; 0x6A4 / 4];
    words[0x14 / 4] = AtomicU32::new(1);
    words[0x6A0 / 4] = AtomicU32::new(0xA);
    words
};
static LEAVING_GIVEN: AtomicU32 = AtomicU32::new(0);

extern "system" fn person_record(id: u32) -> usize {
    record_or_leaving(&PERSON_RECORD, id, "person")
}

extern "system" fn vehicle_record(id: u32) -> usize {
    record_or_leaving(&VEHICLE_RECORD, id, "vehicle")
}

fn record_or_leaving(own: &AtomicUsize, id: u32, what: &str) -> usize {
    // SAFETY: the title's lookup (stored before the call is placed), with the call's own argument.
    let lookup: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(own.load(Ordering::Acquire)) };
    let found = lookup(id);
    if found != 0 {
        return found;
    }
    let times = LEAVING_GIVEN.fetch_add(1, Ordering::Relaxed).saturating_add(1);
    if times.is_power_of_two() {
        tracing::warn!(id, times, "leaving guard: a {what} already leaving was deleted again; let go");
    }
    LEAVING.as_ptr() as usize
}

fn leaving(base: usize, image_size: usize) {
    let all_ok = RECORD_CALLS.iter().all(|c| {
        let after = c.at + 5;
        c.lookup < image_size
            && after + c.read.len() <= image_size
            // SAFETY: inside the mapped image (checked first), read only.
            && unsafe { std::slice::from_raw_parts((base + after) as *const u8, c.read.len()) } == c.read
    });
    if !all_ok {
        tracing::warn!("leaving guard (LARP_LEAVING_GUARD): the code after the removals' lookups differs; not placed");
        return;
    }
    for c in &RECORD_CALLS {
        c.own.store(base + c.lookup, Ordering::Release);
        // SAFETY: the bytes are the build's, mapped at `base` and compared before they are written; the stand-in has
        // the lookup's signature and calling convention, and the code after each call reads only its answer; no
        // title code runs yet.
        match unsafe { larp_loader::call_site(base + c.at, &c.old, c.ours as *const () as usize) } {
            Ok(()) => tracing::info!("leaving guard: {} (title+{:#x}; LARP_LEAVING_GUARD=1)", c.what, c.at),
            Err(e) => tracing::warn!("leaving guard: {}: not placed at title+{:#x} ({e:?})", c.what, c.at),
        }
    }
}

/// Puts in the guards whose switch is `1`, in the build `blake3_hex` names.
pub fn install(blake3_hex: &str, base: usize, image_size: usize) {
    if !blake3_hex.eq_ignore_ascii_case(crate::titleguards::BUILD) {
        return;
    }
    if on("LARP_FRAME_POOL_WAIT") && NEEDED <= image_size {
        frame_pool_wait(base);
    }
    if on("LARP_LEAVING_GUARD") {
        leaving(base, image_size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_break_with_a_pool_read_as_never_set_up_is_taken() {
        assert_eq!(never_set_up(BREAKS, 1, 0), Some(true));
        assert_eq!(never_set_up(BREAKS + 1, 5, 0), Some(true), "reported just past the int3");
        assert_eq!(never_set_up(BREAKS_LOW, 1, 0), Some(false), "from the bottom");
        assert_eq!(never_set_up(BREAKS, 1, 0x0040_0000_0000_0000), None, "a pool set up and full");
        assert_eq!(never_set_up(BREAKS, 6, 0), None, "a pool number the title has none of");
        assert_eq!(never_set_up(BREAKS + 2, 1, 0), None, "another int3");
        assert_eq!(never_set_up(0x1000, 1, 0), None, "a breakpoint elsewhere");
    }

    #[test]
    fn the_breaks_give_back_the_lock_and_the_way_on_reads_the_pool() {
        let to = |at: usize, d: &[u8]| at.wrapping_add_signed(i32::from_le_bytes(d.try_into().unwrap()) as isize);
        assert_eq!(to(BREAKS + 9, &BREAKS_OLD[5..9]), UNLOCK);
        assert_eq!(to(BREAKS_LOW + 8, &BREAKS_LOW_OLD[4..8]), LOCK);
        assert_eq!(to(BREAKS_LOW + 13, &BREAKS_LOW_OLD[9..13]), UNLOCK);
        assert_eq!(to(GOES_ON + 15, &GOES_ON_OLD[11..15]) + 5 * 24 + 8, LAST_WRITTEN);
        assert_eq!(to(GOES_ON + 33, &GOES_ON_OLD[29..33]), STATES);
    }

    #[test]
    fn a_pool_is_ready_only_once_the_set_up_wrote_the_last_one() {
        let memory = |last: u64, address: u64, word: u64| {
            move |at: usize| match at {
                LAST_WRITTEN => last,
                _ if at == ADDRESSES + 8 => address,
                _ if at == STATES + 8 => word,
                _ => 0,
            }
        };
        assert_eq!(set_up(memory(0, 0, 0), 1), 0);
        assert_eq!(set_up(memory(0, 0, 9), 1), 0, "the words are written first");
        assert_eq!(set_up(memory(0, 7, 9), 1), 0, "its own row not yet");
        assert_eq!(set_up(memory(5, 7, 9), 1), 9);
    }

    #[test]
    fn the_allocation_begins_again_with_what_its_first_read_needs() {
        // SAFETY: plain numbers, for which 0 is a value.
        let mut c: CONTEXT = unsafe { std::mem::zeroed() };
        (c.Rdi, c.R12) = (128, 1);
        for (top, flag) in [(true, 1), (false, 0)] {
            begin_again(&mut c, 0x1000_0000, top);
            assert_eq!((c.Rip, c.Rbp & 0xFF), (0x1000_0000 + GOES_ON as u64, flag));
            assert_eq!([c.Rcx, c.Rsi], [OFFSETS, ADDRESSES].map(|a| 0x1000_0000 + a as u64));
            assert_eq!((c.Rax, c.Rdi, c.R12), (128, 128, 1));
        }
    }

    #[test]
    fn a_word_is_waited_for_and_given_up_after_the_most() {
        let (_, got) = wait_for_word(|| 7, Duration::ZERO);
        assert_eq!(got, Some(7));
        let word = std::sync::Arc::new(AtomicU64::new(0));
        let writer = {
            let word = word.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                word.store(9, Ordering::Release);
            })
        };
        let (waited, got) = wait_for_word(|| word.load(Ordering::Acquire), Duration::from_secs(5));
        writer.join().unwrap();
        assert_eq!(got, Some(9));
        assert!(waited >= Duration::from_millis(15));
        let most = Duration::from_millis(30);
        let (waited, got) = wait_for_word(|| 0, most);
        assert_eq!(got, None);
        assert!(waited >= most);
    }

    extern "system" fn record_of(id: u32) -> usize {
        id as usize
    }

    #[test]
    fn a_person_or_vehicle_with_no_record_reads_as_one_already_leaving() {
        PERSON_RECORD.store(record_of as *const () as usize, Ordering::Release);
        VEHICLE_RECORD.store(record_of as *const () as usize, Ordering::Release);
        assert_eq!([person_record(7), vehicle_record(9)], [7, 9]);
        // SAFETY: inside LEAVING, which both offsets lie in.
        let word = |record: usize, at: usize| unsafe { &*((record + at) as *const AtomicU32) };
        for _ in 0..2 {
            assert_eq!(word(person_record(0), 0x14).fetch_or(1, Ordering::Relaxed) & 1, 1);
            assert_eq!(word(vehicle_record(0), 0x6A0).load(Ordering::Relaxed) & 0xA, 0xA);
        }
    }

    #[test]
    fn the_record_calls_name_the_lookups_they_call() {
        for c in &RECORD_CALLS {
            let to = i32::from_le_bytes(c.old[1..].try_into().unwrap());
            assert_eq!((c.old[0], (c.at + 5).wrapping_add_signed(to as isize)), (0xE8, c.lookup), "{}", c.what);
        }
        assert!(0x6A0 + 4 <= std::mem::size_of_val(&LEAVING));
    }

    #[test]
    fn another_build_places_nothing() {
        install("0000", 0, 0);
    }
}
