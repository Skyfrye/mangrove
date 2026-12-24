//! `LARP_SPIN_YIELD=1` (off by default): the wait in the title's queue of
//! deferred events gives its processor away instead of spinning.
//!
//! `sub_1402425D0` puts an event into a ring many threads fill: it takes the
//! next slot (compare-exchange at +0x12), fills it, and marks it filled at
//! +0x14 with a second compare-exchange, 10 bytes at 0x1402426C3 repeated
//! with no pause until the slot before its own is marked. A thread that
//! loses its processor between the two stops every thread after it, and
//! those spin. On 6 processors with 15 job threads that was a frame of 132
//! to 405 ms with the camera still (7 in runs fz-1 to fz-3, 12-22): most of the
//! running threads in this loop, 20 to 36 more ready with no processor.
//!
//! With the switch on the block is a jump to a stub that makes the same
//! compare-exchange with the same operands. When it fails, it looks at the
//! mark [`SPINS`] times with a pause between, then [`wait`]s: gives the
//! processor away until the mark is this slot's, and makes the
//! compare-exchange again. Nothing is marked filled by anything but that
//! exchange, so the order of the slots and what is published are the
//! title's own.
//!
//! No lock of the queue's is held here, and a caller's lock is kept as long
//! either way: the thread can not go on before the slot before is marked.
//!
//! `LARP_SPIN_YIELD=count`: the same stub, but [`wait`] spins with no pause
//! as the title does and only counts: what the waits are without the change.
//!
//! A line every 10 s with either: the waits past the short spin and the
//! yields a frame, the longest wait, and how many were over 1, 5, 20, 50
//! and 100 ms.
//!
//! The title has one more loop of this shape, 0x144EA4ED1 in
//! `sub_144EA4DB0` (a ring moved into the shared one); it is left alone.

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use larp_loader::callhook;
use windows_sys::Win32::System::Threading::{Sleep, SwitchToThread};

/// The mark's compare-exchange and its loop: `mov eax, edi`,
/// `lock cmpxchg [rsi+0x14], dx`, `jne` back.
const SITE: usize = 0x24_26C3;
const BLOCK: [u8; 10] = [0x89, 0xF8, 0x66, 0xF0, 0x0F, 0xB1, 0x56, 0x14, 0x75, 0xF6];
/// The jump over an `int3` that enters the block, and the way out after it.
const BEFORE: [u8; 10] = [0x0F, 0xB7, 0x46, 0x10, 0x66, 0x39, 0xD0, 0x75, 0x01, 0xCC];
const AFTER: [u8; 11] = [0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5E, 0xC3];

/// Looks at the mark, a pause between, before a wait: a few microseconds,
/// longer than a slot takes to fill on a thread that runs.
pub(crate) const SPINS: u32 = 100;
/// How long the yields go on before one real sleep of a millisecond, for a
/// holder no yield of this thread reaches (another group of processors).
const YIELDS_FOR: Duration = Duration::from_millis(5);

static COUNT_ONLY: AtomicBool = AtomicBool::new(false);

const STEPS_MS: [u64; 5] = [1, 5, 20, 50, 100];

/// What the waits of one place in the title came to since its last line.
pub(crate) struct Counts {
    waits: AtomicU64,
    yielded: AtomicU64,
    slept: AtomicU64,
    waited_us: AtomicU64,
    longest_us: AtomicU64,
    over: [AtomicU64; 5],
}

static COUNTS: Counts = Counts::new();

/// One turn of a wait: the processor is given away, or the thread sleeps
/// once every [`YIELDS_FOR`].
///
/// Why both, by the model in the tests (12-22, 15 threads on 6 processors,
/// 4 s each; the longest wait for the slot before, in two runs): spinning
/// 504 and 449 ms, this form 2.8. With one filler at a lower priority either
/// call alone can leave it without a processor for the whole run: `Sleep(0)`
/// 5.3 s in the first, `SwitchToThread` 10.0 s in the second; this form
/// 43 ms. A sleep every 64 yields was worse (17 and 62 ms), so it comes only
/// after milliseconds.
pub(crate) fn turn(slept: &mut Instant, sleeps: &AtomicU64) {
    // SAFETY: plain calls.
    unsafe {
        SwitchToThread();
        // Whatever it said: two waiters that hand a processor to each other
        // are both told of a switch.
        if slept.elapsed() >= YIELDS_FOR {
            Sleep(1);
            *slept = Instant::now();
            sleeps.fetch_add(1, Relaxed);
        }
    }
}

impl Counts {
    pub(crate) const fn new() -> Counts {
        const ZERO: AtomicU64 = AtomicU64::new(0);
        Counts { waits: ZERO, yielded: ZERO, slept: ZERO, waited_us: ZERO, longest_us: ZERO, over: [ZERO; 5] }
    }

    /// Returns when `done`: gives the processor away until then ([`turn`]),
    /// or spins as the title does (`only_count`).
    pub(crate) fn wait_until(&self, only_count: bool, done: impl Fn() -> bool) {
        let from = Instant::now();
        let mut tries = 0u32;
        if only_count {
            while !done() {}
        } else {
            let mut slept = from;
            while !done() {
                turn(&mut slept, &self.slept);
                tries = tries.wrapping_add(1);
            }
        }
        // Counting is a few additions; no line is written here, as other
        // threads may still wait for this one.
        let us = from.elapsed().as_micros() as u64;
        self.waits.fetch_add(1, Relaxed);
        self.yielded.fetch_add(u64::from(tries), Relaxed);
        self.waited_us.fetch_add(us, Relaxed);
        self.longest_us.fetch_max(us, Relaxed);
        for (step, n) in STEPS_MS.iter().zip(&self.over) {
            if us < step * 1000 {
                break;
            }
            n.fetch_add(1, Relaxed);
        }
    }

    /// A line every 10 s, for a thread of its own.
    pub(crate) fn lines(&self, name: &str) {
        let mut frames = larp_gpu::bench::presented_frames();
        loop {
            std::thread::sleep(Duration::from_secs(10));
            let now = larp_gpu::bench::presented_frames();
            let n = now.saturating_sub(frames).max(1) as f64;
            frames = now;
            let take = |c: &AtomicU64| c.swap(0, Relaxed);
            let over: [u64; 5] = std::array::from_fn(|i| take(&self.over[i]));
            tracing::info!(
                "{name}: over {n:.0} frames, a frame: {:.2} waits past the short spin, {:.2} yields, {:.3} short sleeps, {:.3} ms waited (all threads); the longest wait {:.2} ms; waits over 1/5/20/50/100 ms: {}/{}/{}/{}/{}",
                take(&self.waits) as f64 / n,
                take(&self.yielded) as f64 / n,
                take(&self.slept) as f64 / n,
                take(&self.waited_us) as f64 / 1000.0 / n,
                take(&self.longest_us) as f64 / 1000.0,
                over[0], over[1], over[2], over[3], over[4],
            );
        }
    }
}

/// Returns when the ring's mark is `before`, the slot before the caller's.
///
/// # Safety
/// `mark` is the live ring's +0x14.
unsafe extern "C" fn wait(mark: *const AtomicU16, before: u32) {
    // SAFETY: the caller's.
    let mark = unsafe { &*mark };
    COUNTS.wait_until(COUNT_ONLY.load(Relaxed), || mark.load(Relaxed) == before as u16);
}

/// Appends a call of `wait` that leaves every register and the flags as
/// they were (the volatile ones and xmm0-5 are saved), at a place where the
/// stack is aligned; `arguments` is code that sets rcx and rdx from
/// registers the call keeps, then a jump back to the start of `c`.
pub(crate) fn call_saved_then_start(c: &mut Vec<u8>, arguments: &[u8], wait: usize) {
    c.extend([0x48, 0x8D, 0x64, 0x24, 0xF8]); // lea rsp, [rsp-8]: the stack is aligned here, the saves are for one that is not
    c.extend([0x9C, 0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53]);
    c.extend([0x48, 0x81, 0xEC, 0x88, 0, 0, 0]); // sub rsp, 0x88
    for x in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x7F, 0x44 | x << 3, 0x24, 0x20 + 0x10 * x]); // movdqu [rsp+..], xmmN
    }
    c.extend(arguments);
    c.extend([0x48, 0xB8]);
    c.extend((wait as u64).to_le_bytes()); // mov rax, wait
    c.extend([0xFF, 0xD0]); // call rax
    for x in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x6F, 0x44 | x << 3, 0x24, 0x20 + 0x10 * x]); // movdqu xmmN, [rsp+..]
    }
    c.extend([0x48, 0x81, 0xC4, 0x88, 0, 0, 0]); // add rsp, 0x88
    c.extend([0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58, 0x9D]);
    c.extend([0x48, 0x8D, 0x64, 0x24, 0x08, 0xE9]); // lea rsp, [rsp+8]; jmp start
    c.extend((-(c.len() as i32 + 4)).to_le_bytes());
}

/// The stub. `resume` follows the block. Every register the block does not
/// write is as it was: the slow way saves the volatile ones and xmm0-5 (the
/// flags are the last compare-exchange's, as in the block).
fn stub(wait: usize, resume: usize) -> Vec<u8> {
    let mut c: Vec<u8> = Vec::new();
    c.extend(&BLOCK[..8]); // mov eax, edi; lock cmpxchg [rsi+0x14], dx
    c.extend([0x75, 0x0E, 0xFF, 0x25, 0, 0, 0, 0]); // jne slow; jmp [rip]
    c.extend((resume as u64).to_le_bytes());
    c.extend([0x51, 0xB9]); // slow: push rcx; mov ecx, SPINS
    c.extend(SPINS.to_le_bytes());
    let spin = c.len();
    c.extend([0xF3, 0x90]); // pause
    c.extend([0x66, 0x39, 0x7E, 0x14]); // cmp [rsi+0x14], di
    c.extend([0x74, 0x07]); // je marked
    c.extend([0xFF, 0xC9]); // dec ecx
    let back = spin as i64 - (c.len() as i64 + 2);
    c.extend([0x75, back as i8 as u8]); // jne spin
    c.extend([0x59, 0xEB, 0x03]); // pop rcx; jmp over the next two
    // marked:
    let back = -(c.len() as i64 + 3);
    c.extend([0x59, 0xEB, back as i8 as u8]); // pop rcx; jmp start
    call_saved_then_start(&mut c, &[0x48, 0x8D, 0x4E, 0x14, 0x0F, 0xB7, 0xD7], wait); // lea rcx, [rsi+0x14]; movzx edx, di
    c
}

/// The variable's meaning: `None` off, else whether it only counts.
pub(crate) fn mode_of(switch: &str, raw: Option<&str>) -> Option<bool> {
    match raw.map(str::trim) {
        Some("1" | "on" | "true" | "yes") => Some(false),
        Some("count") => Some(true),
        None | Some("" | "0" | "off" | "false" | "no") => None,
        Some(other) => {
            tracing::warn!("{switch}={other}: not 0, 1 or count; nothing placed");
            None
        }
    }
}

/// Places the stub, with the switch on, on the known build.
///
/// # Safety
/// `base` is the mapped title image and no title code runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    let Some(count_only) = mode_of("LARP_SPIN_YIELD", std::env::var("LARP_SPIN_YIELD").ok().as_deref()) else { return };
    if !blake3_hex.eq_ignore_ascii_case(crate::joinwake::KNOWN_BLAKE3) {
        tracing::warn!("spin yield (LARP_SPIN_YIELD): another build of the title; nothing placed");
        return;
    }
    let at = base + SITE;
    let code = stub(wait as *const () as usize, at + BLOCK.len());
    COUNT_ONLY.store(count_only, Relaxed);
    // SAFETY: the caller's; the bytes around the block and the block itself
    // are compared before anything is written, unmapped ones refused.
    let placed = unsafe {
        callhook::expect(at - BEFORE.len(), &BEFORE)
            .and_then(|()| callhook::expect(at + BLOCK.len(), &AFTER))
            .and_then(|()| callhook::replace_block(at, &BLOCK, &code))
    };
    match placed {
        Err(error) => tracing::warn!(%error, "spin yield (LARP_SPIN_YIELD): the title's code is not the known one; nothing placed"),
        Ok(()) => {
            tracing::info!(
                "spin yield (LARP_SPIN_YIELD={}): the wait for the slot before in the title's event queue (0x1402426c3): {SPINS} looks with a pause, then {}",
                if count_only { "count" } else { "1" },
                if count_only { "spinning as the title does, counted" } else { "the processor given away (SwitchToThread) until it is marked" },
            );
            let _ = std::thread::Builder::new().name("larp-spin-yield".into()).spawn(|| COUNTS.lines("spin yield"));
        }
    }
}

#[cfg(test)]
mod tests;
