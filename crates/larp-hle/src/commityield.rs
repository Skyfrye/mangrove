//! `LARP_COMMIT_YIELD=1` (off by default): the wait for another thread to
//! commit a block of pool memory gives its processor away.
//!
//! `sub_14004C030`, called by the title's pool allocator (0x1451E6C50),
//! keeps a 16-bit word for each 64 KB of a pool. The first thread to need a
//! block commits its memory and then adds 0x100 to the word; every other
//! one that needs it loops with a pause at 0x14004C08E until the word is
//! 0x100 or more. The loop never gives its processor away: with as many
//! threads in it as there are processors, the thread that commits can stay
//! without one. Seen once with stacks (run fs15-1, 12-22, six processors): a
//! frame of 2,579 ms while loading, four or five of the five running threads in this
//! loop, 20 to 28 more ready with no processor. Which of those was to finish
//! the commit was not seen.
//!
//! With the switch on the loop is a jump to a stub that looks at the word
//! [`SPINS`] times with a pause between, then waits in [`wait`]
//! (`spinyield`'s form: the processor given away, a sleep of 1 ms after
//! every 5) and looks again. The word is only read, as the title does, and
//! its address is read anew at every look, as the title does.
//!
//! Its own switch: `LARP_SPIN_YIELD` is another loop. `=count` spins as the
//! title does and counts. A line every 10 s with either.

use std::sync::atomic::{AtomicBool, AtomicU16, Ordering::Relaxed};

use larp_loader::callhook;

use crate::spinyield::{Counts, SPINS, call_saved_then_start, mode_of};

/// The loop: `pause`, `mov rax, [rsi+0x18]`, `movzx eax, word [rax+rdi*2]`,
/// `cmp ax, 0x100`, `jb` back. rsi: the pool; rdi: the word's index.
const SITE: usize = 0x4_C08E;
const BLOCK: [u8; 16] = [0xF3, 0x90, 0x48, 0x8B, 0x46, 0x18, 0x0F, 0xB7, 0x04, 0x78, 0x66, 0x3D, 0x00, 0x01, 0x72, 0xF0];
/// The look before it with the jump past it, and the jump and the load after it.
const BEFORE: [u8; 14] = [0x48, 0x8B, 0x46, 0x18, 0x0F, 0xB7, 0x04, 0x78, 0x66, 0x3D, 0xFF, 0x00, 0x77, 0x50];
const AFTER: [u8; 5] = [0xEB, 0x3E, 0x48, 0x8B, 0x0E];
/// The word of a block whose memory is there, at least.
const COMMITTED: u16 = 0x100;

static COUNT_ONLY: AtomicBool = AtomicBool::new(false);
static COUNTS: Counts = Counts::new();

/// Returns when block `index - 1` of the pool is committed.
///
/// # Safety
/// `words` is the live pool's +0x18, `index` one of its words.
unsafe extern "C" fn wait(words: *const *const AtomicU16, index: usize) {
    // SAFETY: the caller's; the title's own two loads.
    COUNTS.wait_until(COUNT_ONLY.load(Relaxed), || unsafe { (*words.read_volatile().add(index)).load(Relaxed) >= COMMITTED });
}

/// The stub. `resume` follows the block. rax is the word at the end, as
/// after the block; every other register is as it was.
fn stub(wait: usize, resume: usize) -> Vec<u8> {
    let mut c: Vec<u8> = vec![0x51, 0xB9]; // push rcx; mov ecx, SPINS
    c.extend(SPINS.to_le_bytes());
    let spin = c.len();
    c.extend(&BLOCK[..14]); // pause; the two loads; cmp ax, 0x100
    let done = c.len();
    c.extend([0x73, 0]); // jae done
    c.extend([0xFF, 0xC9]); // dec ecx
    let back = spin as i64 - (c.len() as i64 + 2);
    c.extend([0x75, back as i8 as u8]); // jne spin
    c.push(0x59); // pop rcx
    let slow = c.len();
    c.extend([0xEB, 0]); // jmp slow
    c[done + 1] = (c.len() - (done + 2)) as u8; // done:
    c.extend([0x59, 0xFF, 0x25, 0, 0, 0, 0]); // pop rcx; jmp [rip]
    c.extend((resume as u64).to_le_bytes());
    c[slow + 1] = (c.len() - (slow + 2)) as u8; // slow:
    call_saved_then_start(&mut c, &[0x48, 0x8D, 0x4E, 0x18, 0x48, 0x89, 0xFA], wait); // lea rcx, [rsi+0x18]; mov rdx, rdi
    c
}

/// Places the stub, with the switch on, on the known build.
///
/// # Safety
/// `base` is the mapped title image and no title code runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    let Some(count_only) = mode_of("LARP_COMMIT_YIELD", std::env::var("LARP_COMMIT_YIELD").ok().as_deref()) else { return };
    if !blake3_hex.eq_ignore_ascii_case(crate::joinwake::KNOWN_BLAKE3) {
        tracing::warn!("commit yield (LARP_COMMIT_YIELD): another build of the title; nothing placed");
        return;
    }
    let at = base + SITE;
    COUNT_ONLY.store(count_only, Relaxed);
    // SAFETY: the caller's; the bytes around the block and the block itself
    // are compared before anything is written, unmapped ones refused.
    let placed = unsafe {
        callhook::expect(at - BEFORE.len(), &BEFORE)
            .and_then(|()| callhook::expect(at + BLOCK.len(), &AFTER))
            .and_then(|()| callhook::replace_block(at, &BLOCK, &stub(wait as *const () as usize, at + BLOCK.len())))
    };
    match placed {
        Err(error) => tracing::warn!(%error, "commit yield (LARP_COMMIT_YIELD): the title's code is not the known one; nothing placed"),
        Ok(()) => {
            tracing::info!(
                "commit yield (LARP_COMMIT_YIELD={}): the wait for another thread's commit of 64 KB of a pool (0x14004c08e): {SPINS} looks with a pause, then {}",
                if count_only { "count" } else { "1" },
                if count_only { "spinning, counted" } else { "the processor given away until it is there" },
            );
            let _ = std::thread::Builder::new().name("larp-commit-yield".into()).spawn(|| COUNTS.lines("commit yield"));
        }
    }
}

#[cfg(test)]
mod tests;
