//! `LARP_CONSTANT_HEAP_PROBE=1` (off by default; log only): counts how often the title's allocator of per-instance
//! shader constants (the 18 MiB heap of 16-byte units, allocator at title+0xF9F00) finds no run or every unit used.
//! At either the allocator marks the whole heap used and hands out the 16 bytes before it, which no caller checks
//! (the claim of iamsandakelum/ravana 54878f46d1, GPL-3.0; nothing ties it to our removals yet). Nothing is changed
//! but a counter: each of the two sites gets a call to a stub that counts, flags and registers kept, and does the
//! instruction it stands in for. A line every ten seconds in which a count moved says both. The overflow, which
//! gives the heap a 32 MiB tail, and clancy's watch are the next steps and wait for what this reports.
//!
//! Each site's bytes are compared first (`larp_loader::call_stub`); a build whose bytes differ gets no probe.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// Where the allocator's second pass found no run: `mov r8d, -1; mov r14d, r15d`.
const NO_RUN: usize = 0xF_A018;
const NO_RUN_OLD: [u8; 9] = [0x41, 0xB8, 0xFF, 0xFF, 0xFF, 0xFF, 0x45, 0x89, 0xFE];
/// The allocator finding every unit used: `mov r14d, -1`, the `jmp` after it stays.
const ALL_USED: usize = 0xF_9FE9;
const ALL_USED_OLD: [u8; 6] = [0x41, 0xBE, 0xFF, 0xFF, 0xFF, 0xFF];

static NO_RUN_HITS: AtomicU64 = AtomicU64::new(0);
static ALL_USED_HITS: AtomicU64 = AtomicU64::new(0);

/// The stub: `pushfq; push rax; mov rax, counter; lock inc [rax]; pop rax; popfq`, then `rest` (what the old
/// instructions did), then `ret`.
fn counting_stub(counter: usize, rest: &[u8]) -> Vec<u8> {
    let mut stub = vec![0x9C, 0x50, 0x48, 0xB8];
    stub.extend((counter as u64).to_le_bytes());
    stub.extend([0xF0, 0x48, 0xFF, 0x00, 0x58, 0x9D]);
    stub.extend(rest);
    stub.push(0xC3);
    stub
}

fn on() -> bool {
    std::env::var("LARP_CONSTANT_HEAP_PROBE").is_ok_and(|v| v.trim() == "1")
}

/// Puts the probe in, on `LARP_CONSTANT_HEAP_PROBE=1`, in the build `blake3_hex` names.
pub fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.eq_ignore_ascii_case(crate::titleguards::BUILD) || !on() {
        return;
    }
    let no_run = counting_stub(
        std::ptr::addr_of!(NO_RUN_HITS) as usize,
        &[0x41, 0xB8, 0xFF, 0xFF, 0xFF, 0xFF, 0x45, 0x89, 0xFE],
    );
    let all_used = counting_stub(std::ptr::addr_of!(ALL_USED_HITS) as usize, &[0x41, 0xBE, 0xFF, 0xFF, 0xFF, 0xFF]);
    // SAFETY: whole instructions of this exact image, whose bytes are compared; entered by no branch but at their
    // first (the fork's own detours stand on the same sites); the stubs keep every register and the flags; no title
    // code runs yet.
    let a = unsafe { larp_loader::call_stub(base + NO_RUN, &NO_RUN_OLD, &no_run) };
    // SAFETY: as above.
    let b = unsafe { larp_loader::call_stub(base + ALL_USED, &ALL_USED_OLD, &all_used) };
    if a.is_err() || b.is_err() {
        tracing::warn!(no_run = ?a, all_used = ?b, "constant heap probe: not fully placed (LARP_CONSTANT_HEAP_PROBE)");
    } else {
        tracing::info!("constant heap probe: counting no-run and all-used at title+{NO_RUN:#x}, +{ALL_USED:#x}");
    }
    let _ = std::thread::Builder::new().name("larp-constheap".into()).spawn(|| {
        let mut said = (0, 0);
        loop {
            std::thread::sleep(Duration::from_secs(10));
            let now = (NO_RUN_HITS.load(Relaxed), ALL_USED_HITS.load(Relaxed));
            if now != said {
                tracing::warn!(no_run = now.0, all_used = now.1, "constant heap probe: the title's constant heap ran out");
                said = now;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_counts_keeps_the_flags_and_returns() {
        let s = counting_stub(0x1122_3344_5566_7788, &[0x90]);
        assert_eq!(&s[..4], &[0x9C, 0x50, 0x48, 0xB8]);
        assert_eq!(&s[4..12], &0x1122_3344_5566_7788_u64.to_le_bytes());
        assert_eq!(&s[12..18], &[0xF0, 0x48, 0xFF, 0x00, 0x58, 0x9D]);
        assert_eq!(&s[18..], &[0x90, 0xC3]);
    }

    #[test]
    fn another_build_places_nothing() {
        install("0000", 0);
    }
}
