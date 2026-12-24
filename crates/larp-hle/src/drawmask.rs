//! `LARP_BIND_SAME=1` (off by default, a count): the title's own mask of
//! what changed since its last draw, told to `larp_gpu::bindsame` at the six
//! small title functions that end in nearly every ExecuteIndirect.
//!
//! The mask is pending at the context's +0x20 and, moved there under the
//! constant at 0x14615C3A0, at +0x12520 (graphics, the low 8 bytes) and
//! +0x12528 (compute); the functions that set what it names take it and
//! clear it. A callback of the title's may add to it in between, so those
//! are watched as well. The context's list is at +0x127C8 (the compute
//! context's at +0x12348). Bytes are checked first: nothing is placed on
//! another build.

use larp_loader::callhook::{self, Regs};

/// Which bits of +0x20 go to the graphics and to the compute mask.
const GRAPHICS: u64 = 0x0000_03FF_FFFD_FFFF;
const COMPUTE: u64 = 0x0000_0372_0002_F0FF;

/// # Safety
/// `at` is inside a live title context.
unsafe fn word(context: u64, at: u64) -> u64 {
    // SAFETY: the caller's.
    unsafe { ((context + at) as *const u64).read_unaligned() }
}

/// The three draws and the mesh draw, on entry: `rcx` the context.
unsafe extern "C" fn graphics(r: *mut Regs) {
    // SAFETY: the thunk's registers; the function's context.
    unsafe {
        let c = (*r).rcx;
        larp_gpu::bindsame::title_mask(word(c, 0x127C8) as usize, word(c, 0x20) & GRAPHICS | word(c, 0x12520));
    }
}
unsafe extern "C" fn dispatch(r: *mut Regs) {
    // SAFETY: as above.
    unsafe {
        let c = (*r).rcx;
        larp_gpu::bindsame::title_mask(word(c, 0x127C8) as usize, word(c, 0x20) & COMPUTE | word(c, 0x12528));
    }
}
unsafe extern "C" fn async_dispatch(r: *mut Regs) {
    // SAFETY: as above, a compute context.
    unsafe {
        let c = (*r).rcx;
        larp_gpu::bindsame::title_mask(word(c, 0x12348) as usize, word(c, 0x20));
    }
}
/// The functions that set the changes: the graphics ones are given the mask.
unsafe extern "C" fn sets_graphics(r: *mut Regs) {
    // SAFETY: as above.
    unsafe { larp_gpu::bindsame::title_mask_more(word((*r).rcx, 0x127C8) as usize, (*r).rdx) }
}
unsafe extern "C" fn sets_compute(r: *mut Regs) {
    // SAFETY: as above.
    unsafe { larp_gpu::bindsame::title_mask_more(word((*r).rcx, 0x127C8) as usize, word((*r).rcx, 0x12528)) }
}
unsafe extern "C" fn sets_async(r: *mut Regs) {
    // SAFETY: as above.
    unsafe { larp_gpu::bindsame::title_mask_more(word((*r).rcx, 0x12348) as usize, word((*r).rcx, 0x20)) }
}

/// `push r15; push r14; push r12`, `push r15; push r14; push r13`, and
/// `push r15; push r14; push rsi`.
const A: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54];
const B: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const C: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x56];

/// Places the watches, with the switch on, on the known build.
///
/// # Safety
/// `base` is the mapped title image and no title code runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !larp_gpu::bindsame::on() || !blake3_hex.eq_ignore_ascii_case(crate::joinwake::KNOWN_BLAKE3) {
        return;
    }
    let places: [(usize, &[u8], callhook::Before); 10] = [
        (0x555_E800, A, graphics),
        (0x248_D000, B, graphics),
        (0x248_D500, A, graphics),
        (0x4E3_3E10, B, graphics),
        (0x248_CA90, B, dispatch),
        (0x9_4360, C, async_dispatch),
        (0x3_2130, B, sets_graphics),
        (0x3_2520, B, sets_graphics),
        (0x248_C2A0, B, sets_compute),
        (0x248_C6B0, B, sets_async),
    ];
    // SAFETY: inside the mapped image.
    let bits = unsafe { ((base + 0x615_C3A0) as *const [u64; 2]).read_unaligned() };
    if bits != [GRAPHICS, COMPUTE] {
        tracing::warn!("title mask (LARP_BIND_SAME): the masks at 0x14615c3a0 are {bits:x?}, not the known ones; nothing placed");
        return;
    }
    let mut placed = 0;
    for (at, prologue, before) in places {
        // SAFETY: the caller's; the bytes are checked by `hook_entry`.
        match unsafe { callhook::hook_entry(base + at, prologue, before) } {
            Ok(()) => placed += 1,
            Err(e) => tracing::warn!("title mask (LARP_BIND_SAME): {:#x} not watched: {e}", 0x1_4000_0000usize + at),
        }
    }
    tracing::info!("title mask (LARP_BIND_SAME=1): {placed} of {} title functions watched (deferred draws have no mask: LARP_DEFER=0)", places.len());
}
