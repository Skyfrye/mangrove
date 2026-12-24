// SPDX-License-Identifier: GPL-3.0-or-later
//! Byte-checked guards in the title's code (build 1.0.2.1 only), each off unless its switch is `1`:
//!
//! - `LARP_CHILD_GUARD=1`: a composite entity's child whose first eight bytes are zero (the object is gone and its
//!   memory given back or cleared; on the console freed memory keeps its contents) is skipped, where the title
//!   calls through its null vtable (`+0xdab0f1: call [rax+0x28]`, a read of 0x28) or asks it what it is
//!   (`+0xdab162`, `call [rax+0x90]`). Two call stubs. Adapted from larp-more-better v0.6.3 (af6892c) via
//!   recompdev/tequila a8907938d7 (GPL-3.0-or-later).
//! - `LARP_POOL_FULL_NULL=1`: the take from the title's element pool (`+0xC32580`) with an empty list (head
//!   0x1FFFE) or unbacked storage jumps to its own null return instead of the `int3` at `+0xC32642`, which ends
//!   the process with 0x80000003. Its four callers (+0x665418, +0x6655F4, +0x1BD8CCD, +0x549D228) and the one
//!   that hands the result on (+0x1BD8C90, caller +0x1BD8C2A) test the result for 0. One byte patch of ten
//!   bytes. The fork also counts the empty takes through a detour; that part is not taken here. From
//!   clearfieldswimming_com/leonida/mandy e441c16725 and recompdev/tequila (GPL-3.0-or-later).
//! - `LARP_RECORD_ROOM=1`: the allocator of the title's 48-byte draw records (`+0x4F3FAD0`; its pool of 20,000
//!   made once at start) with every record in use finds none, takes the lock once more, returns null, and the
//!   caller writes the record there: an access violation writing 0x10 at `+0x4F3FC13` on every thread that wants
//!   one. At that point (`mov [rsi], eax; mov rax, rdi`, rdi null) a stub gives the caller a record of ours (64
//!   bytes for each thread, written to and never read) and the index of the record that stands for none (what a
//!   set is created with, never given back): what asked is drawn without its textures until the title makes its
//!   record again. Covers the second caller and the check-then-pop race `poolfix` leaves. The fork's raise of the
//!   pool to 40,000 records (into memory behind the frame heaps) is not taken. From VGLALALA/vodka-rdna
//!   64ecb2a40e (skuza-oss/vodka #3802 by sanleesam; GPL-3.0).
//!
//! Every site's bytes are compared before anything is written; another build, or other bytes, place nothing.

/// The build the addresses are of.
pub(crate) const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// `mov rax, [r15]` / `call [rax+0x28]`, in the loop that passes state on to each child.
const PASS_ON: usize = 0x00da_b0ee;
const PASS_ON_OLD: [u8; 6] = [0x49, 0x8b, 0x07, 0xff, 0x50, 0x28];
/// A null vtable skips the child (the return goes on to the loop's test at `+0xdab11f`, past the copy of the
/// state into the child); any other child gets the call as before (a jump, so the callee returns where the call
/// would have).
///
/// ```text
/// mov rax, [r15]; test rax, rax; jz skip
/// jmp [rax+0x28]
/// skip: add qword [rsp], 0x2c; ret
/// ```
const PASS_ON_STUB: [u8; 17] =
    [0x49, 0x8b, 0x07, 0x48, 0x85, 0xc0, 0x74, 0x03, 0xff, 0x60, 0x28, 0x48, 0x83, 0x04, 0x24, 0x2c, 0xc3];

/// `mov edx, 0x1d458290`, the first of the three type questions asked of each child (`+0xdab162` and on).
const ASK: usize = 0x00da_b157;
const ASK_OLD: [u8; 5] = [0xba, 0x90, 0x82, 0x45, 0x1d];
/// A null vtable skips the child (the return goes on to `+0xdab196`, the next child).
///
/// ```text
/// cmp qword [rdi], 0; je skip
/// mov edx, 0x1d458290; ret
/// skip: add qword [rsp], 0x3a; ret
/// ```
const ASK_STUB: [u8; 18] =
    [0x48, 0x83, 0x3f, 0x00, 0x74, 0x06, 0xba, 0x90, 0x82, 0x45, 0x1d, 0xc3, 0x48, 0x83, 0x04, 0x24, 0x3a, 0xc3];

/// The take's trap and the `xor edi, edi` after it: the `int3` (`+0xC32642`) becomes a short jump back to the take's
/// empty return (`xor edi, edi; jmp` to the epilogue, at `+0xC3263B`).
const POOL_TRAP: usize = 0xC3_263B;
const POOL_TRAP_OLD: [u8; 10] = [0x31, 0xFF, 0xE9, 0xA6, 0x00, 0x00, 0x00, 0xCC, 0x31, 0xFF];
const POOL_TRAP_NEW: [u8; 10] = [0x31, 0xFF, 0xE9, 0xA6, 0x00, 0x00, 0x00, 0xEB, 0xF7, 0xCC];

/// `mov [rsi], eax; mov rax, rdi` in the record allocator, behind its lock.
const RECORD_TAKEN: usize = 0x4F3_FC06;
const RECORD_TAKEN_OLD: [u8; 5] = [0x89, 0x06, 0x48, 0x89, 0xF8];
/// The index (u32) of the record that stands for none.
const RECORD_NONE: usize = 0x6BA_7C30;

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, Ordering};

/// Where a record goes that has no place in the pool. Nothing reads it.
#[repr(align(64))]
struct Nowhere(UnsafeCell<[u8; 64]>);

thread_local! {
    /// One for each thread: the title writes the record before the function that asked for it returns, so no two
    /// writers share one, and it outlives the last write.
    static NOWHERE: Nowhere = const { Nowhere(UnsafeCell::new([0; 64])) };
}

/// Records asked for with none left.
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// The pool is full: where to write the record instead.
extern "system" fn full() -> *mut u8 {
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(count = n, "record pool: full; drawn without its textures, where the title would have ended");
    }
    NOWHERE.with(|nowhere| nowhere.0.get().cast())
}

/// In place of `mov [rsi], eax; mov rax, rdi`: the same, after a null record is turned into `full`'s memory and
/// the index of the record for none (at `none`).
fn taken_stub(full: usize, none: usize) -> Vec<u8> {
    let mut stub = vec![0x48, 0x85, 0xFF, 0x75, 0]; // test rdi,rdi; jnz behind
    stub.extend([0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8]); // sub rsp,28h; mov rax, full
    stub.extend((full as u64).to_le_bytes());
    stub.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x28, 0x48, 0x89, 0xC7, 0x48, 0xB9]); // call rax; add rsp,28h; mov rdi,rax; mov rcx, none
    stub.extend((none as u64).to_le_bytes());
    stub.extend([0x8B, 0x01]); // mov eax,[rcx]
    stub[4] = (stub.len() - 5) as u8;
    stub.extend([0x89, 0x06, 0x48, 0x89, 0xF8, 0xC3]); // mov [rsi],eax; mov rax,rdi; ret
    stub
}

fn on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

/// Puts in the guards whose switch is `1`.
pub fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.eq_ignore_ascii_case(BUILD) {
        return;
    }
    if on("LARP_CHILD_GUARD") {
        // SAFETY: the mapped title image of the verified build, before it runs; `call_stub` compares the bytes
        // first and leaves the code as it was on an error.
        let first = unsafe { larp_loader::call_stub(base + PASS_ON, &PASS_ON_OLD, &PASS_ON_STUB) };
        // SAFETY: as above.
        let second = unsafe { larp_loader::call_stub(base + ASK, &ASK_OLD, &ASK_STUB) };
        match (first, second) {
            (Ok(()), Ok(())) => {
                tracing::info!("child guard: a child entity with no vtable is skipped (LARP_CHILD_GUARD=1)")
            }
            (a, b) => tracing::warn!(pass_on = ?a, ask = ?b, "child guard: not fully installed"),
        }
    }
    if on("LARP_POOL_FULL_NULL") {
        // SAFETY: as above; `patch` compares the ten bytes first.
        match unsafe { larp_loader::patch(base + POOL_TRAP, &POOL_TRAP_OLD, &POOL_TRAP_NEW) } {
            Ok(()) => tracing::info!(
                "pool full: the element pool's empty take returns 0 instead of trapping at title+{:#x} (LARP_POOL_FULL_NULL=1)",
                POOL_TRAP + 7
            ),
            Err(e) => tracing::warn!("pool full: the element pool's trap at title+{POOL_TRAP:#x} not patched: {e:?}"),
        }
    }
    if on("LARP_RECORD_ROOM") {
        let stub = taken_stub(full as *const () as usize, base + RECORD_NONE);
        // SAFETY: two whole instructions of this exact image, whose bytes are compared, entered by no branch but at
        // the first; the stub does the same and leaves what the allocator's last lines need (rsi and rdi are its
        // own, and it sets rcx, rdx and xmm0 again or not at all); the stack is aligned there; no title code runs yet.
        match unsafe { larp_loader::call_stub(base + RECORD_TAKEN, &RECORD_TAKEN_OLD, &stub) } {
            Ok(()) => tracing::info!("record pool: its end is caught at title+{RECORD_TAKEN:#x} (LARP_RECORD_ROOM=1)"),
            Err(e) => tracing::warn!("record pool: its end not caught ({e:?})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stubs_end_in_ret_and_the_sites_hold_a_call() {
        assert!(PASS_ON_OLD.len() >= 5 && ASK_OLD.len() >= 5);
        assert_eq!(PASS_ON_STUB.last(), Some(&0xc3));
        assert_eq!(ASK_STUB.last(), Some(&0xc3));
    }

    /// The patch turns the `int3` into `jmp -9` (back to the `xor edi, edi; jmp` before it) and keeps the length.
    #[test]
    fn the_pool_trap_becomes_a_jump_back_to_the_empty_return() {
        assert_eq!(POOL_TRAP_OLD.len(), POOL_TRAP_NEW.len());
        assert_eq!(POOL_TRAP_OLD[7], 0xCC);
        assert_eq!(POOL_TRAP_NEW[7..9], [0xEB, 0xF7]);
        // `jmp rel8` at +7 (2 bytes) lands at 9 - 9 = 0, the `xor edi, edi`.
        assert_eq!(9i32 + i32::from(0xF7u8 as i8), 0);
        assert_eq!(POOL_TRAP_OLD[..7], POOL_TRAP_NEW[..7]);
    }

    /// The stub run as the title runs it: rsi points at the caller's index, rdi is the record or null, eax its index.
    #[test]
    fn a_full_pool_gives_the_record_for_none_and_memory_of_ours() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualAlloc(at: *const u8, bytes: usize, how: u32, protect: u32) -> *mut u8;
        }
        static NONE: u32 = 77;
        let stub = taken_stub(full as *const () as usize, &raw const NONE as usize);
        // push rsi; push rdi; sub rsp,28h; mov rsi,rcx; mov rdi,rdx; mov eax,r8d; call behind; add rsp,28h; pop rdi;
        // pop rsi; ret. The call leaves the stack as the title's own does.
        let mut code = vec![0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0x48, 0x89, 0xD7, 0x44, 0x89, 0xC0];
        code.extend([0xE8, 7, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3]);
        code.extend(&stub);
        // SAFETY: code of ours in a page of its own, called with the signature it is written for.
        let run: extern "system" fn(*mut u32, usize, u32) -> usize = unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, 0x3000, 0x40); // reserve and commit, executable and writable
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            std::mem::transmute(page)
        };
        let before = REFUSED.load(Ordering::Relaxed);
        let mut index = 0;
        assert_eq!(run(&mut index, 0x1234_5678_9ABC, 5), 0x1234_5678_9ABC);
        assert_eq!((index, REFUSED.load(Ordering::Relaxed)), (5, before));
        let here = NOWHERE.with(|nowhere| nowhere.0.get() as usize);
        assert_eq!(run(&mut index, 0, 0xDEAD), here);
        assert_eq!((index, REFUSED.load(Ordering::Relaxed)), (77, before + 1));
        assert!(size_of::<Nowhere>() >= 48);
        assert_eq!(RECORD_TAKEN_OLD, stub[stub.len() - 6..stub.len() - 1]);
    }

    #[test]
    fn another_build_places_nothing() {
        // No title is mapped in a test: a hash that is not the build returns before any address is touched.
        install("0000000000000000", 0);
        install("", 0);
    }
}
