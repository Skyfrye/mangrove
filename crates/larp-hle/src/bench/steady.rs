//! The steady clock of bench mode: a game patch (`LARP_BENCH_STEADY=1`, off by default) and the
//! time jumps a scenario's `steady <ms>` line asks for.
//!
//! The title's frame-timer update (`timer_update` 0x1422264D0, once a frame from the main loop)
//! reads the performance counter, turns the ticks since the last frame into seconds with one
//! instruction (`vmulss xmm7, xmm0, [seconds_per_tick]` at title+0x22266D4) and advances nine time
//! sets from that step (`timeset_advance` 0x142226040: each set's step is the frame's seconds
//! clamped to [least step, a fifteenth] and times its scale; its milliseconds, frame count, the
//! milliseconds before, the step, its inverse and a fraction of a millisecond). With the patch the
//! instruction is a call to a stub of ours: while [`STEP_BITS`] is 0 the stub does what the
//! instruction did (real time); otherwise the frame's seconds are that fixed step, whatever the
//! frame took. So every set moves by the same amount each frame, at 20 or at 200 frames a second.
//!
//! The jumps ([`jump`], from the bench at the start of each picture-taking part of a step): the four
//! sets the title's time scale applies to (the game's own times; the renderer's time constants are
//! copied from one of them in the same update) are set forward to the step's own base time
//! ([`base_ms`]), the same in every start. With the fixed step the game's time at the k-th frame
//! of a flight is then the same in every start, and so is everything that is a function of it
//! (water, wind sway, clouds, flicker). Only forward: a set already past the base is left alone.
//!
//! Seen (run st-perf-1, 12-18): holding the sets at one instant EVERY frame froze the title's
//! frame loop 20 frames later (no present for minutes; the process was killed). So the time is
//! never held, only moved forward once per step. A watchdog drops the fixed step (real time
//! again) if no frame is presented for 5 s while it is on.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// The instruction the patch replaces: `vmulss xmm7, xmm0, dword ptr [rip+0x7C28EE4]` (the target
/// is the seconds per tick, title+0x9E4F5C0).
pub const SITE: usize = 0x222_66D4;
pub const SITE_BYTES: [u8; 8] = [0xC5, 0xFA, 0x59, 0x3D, 0xE4, 0x8E, 0xC2, 0x07];
/// The seconds per performance-counter tick (`.bss`, set at start-up).
pub const SECONDS_PER_TICK: usize = 0x9E4_F5C0;

/// The time sets the title's time scale applies to (title offsets), each advanced by
/// `timeset_advance` 0x142226040; field 0 is its milliseconds, field 2 the milliseconds before.
/// `0xABBEF40` is the game's clock (`ENGINE_TIME_MS` of `crate::mouselook`; its seconds go to the
/// renderer's per-frame constants at 0x14ABCE278).
pub const HELD: [(usize, &str); 4] =
    [(0xAB5_D010, "always-scaled"), (0xABB_EF40, "game"), (0x74F_A558, "game-unclamped"), (0x856_C6B4, "scaled-e")];

/// The base time of step 0 (10 minutes: past any start's game time at the bench's begin plus its
/// first steps; the game's clock had 53 s when a bench began after 85 s of start-up) and the time
/// each later step's base adds (a minute: more than any step's own frames at 16 ms take).
pub const BASE_MS: u32 = 600_000;
pub const BASE_STEP_MS: u32 = 60_000;

/// The stub's cell: the fixed step in seconds as `f32` bits (0: the title's real time) and, 8 bytes
/// on, the count of the stub's calls, one per title frame (`timer_update` runs once a frame): the
/// frame clock's ticks (`super::frameclock`).
#[repr(C, align(16))]
struct Cell {
    step_bits: AtomicU32,
    _pad: u32,
    frames: AtomicU64,
}

static CELL: Cell = Cell { step_bits: AtomicU32::new(0), _pad: 0, frames: AtomicU64::new(0) };
/// The fixed step in seconds as `f32` bits; 0: the title's real time.
static STEP_BITS: &AtomicU32 = &CELL.step_bits;

/// Title frames the patched timer update has run so far (0 without the patch).
pub fn frames() -> u64 {
    CELL.frames.load(Ordering::Acquire)
}
/// The patch is in.
static PATCHED: AtomicBool = AtomicBool::new(false);

/// `LARP_BENCH_STEADY=1`, or the frame clock (`LARP_BENCH_FRAME_CLOCK`, which needs the patch).
pub fn switched_on() -> bool {
    std::env::var("LARP_BENCH_STEADY").is_ok_and(|v| v.trim() == "1") || super::frameclock::step_ms().is_some()
}

/// The stub the instruction becomes a call to: it counts the call in the quadword at `cell + 8`
/// (one a title frame); then with the fixed step's bits at `cell` not 0, the step is that; else the
/// instruction's own multiply, through `seconds_per_tick`. Uses rax and the flags (rax holds the
/// tick count the instruction no longer needs; the next instruction is a call that clobbers both).
/// Ends in `ret`; position independent.
pub fn stub_code(cell: usize, seconds_per_tick: usize) -> Vec<u8> {
    let mut c = vec![0x48, 0xB8];
    c.extend((cell as u64).to_le_bytes()); // mov rax, cell
    c.extend([0xF0, 0x48, 0xFF, 0x40, 0x08]); // lock inc qword ptr [rax+8]
    c.extend([0x8B, 0x00]); // mov eax, [rax]
    c.extend([0x85, 0xC0]); // test eax, eax
    c.extend([0x74, 0x05]); // jz real
    c.extend([0xC5, 0xF9, 0x6E, 0xF8]); // vmovd xmm7, eax
    c.push(0xC3); // ret
    c.extend([0x48, 0xB8]); // real: mov rax, seconds_per_tick
    c.extend((seconds_per_tick as u64).to_le_bytes());
    c.extend([0xC5, 0xFA, 0x59, 0x38]); // vmulss xmm7, xmm0, [rax]
    c.push(0xC3); // ret
    c
}

/// Puts the patch in with `LARP_BENCH_STEADY=1` (nothing otherwise).
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    if !switched_on() {
        return;
    }
    let stub = stub_code(&CELL as *const Cell as usize, base + SECONDS_PER_TICK);
    // SAFETY: the caller's promise; `call_stub` compares the bytes first (another build keeps its
    // code); the stub leaves every register the timer reads afterwards as the instruction did.
    match unsafe { larp_loader::call_stub(base + SITE, &SITE_BYTES, &stub) } {
        Ok(()) => {
            PATCHED.store(true, Ordering::Release);
            watchdog();
            tracing::info!(
                "bench steady: the title's frame step is ours while a scenario holds it (timer_update t+{SITE:#x}; LARP_BENCH_STEADY=1)"
            );
        }
        Err(e) => tracing::warn!("bench steady: the frame-step patch is not in ({e:?}); the clock stays the title's"),
    }
}

/// Whether the patch is in.
pub fn patched() -> bool {
    PATCHED.load(Ordering::Acquire)
}

/// The fixed step from now on (`ms` milliseconds; 0: the title's real time again).
pub fn fix_step(ms: f32) {
    let bits = if ms > 0.0 { (ms / 1000.0).to_bits() } else { 0 };
    STEP_BITS.store(bits, Ordering::Release);
}

/// The fields of one time set.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeSet {
    pub ms: u32,
    pub frames: u32,
    pub ms_before: u32,
    pub step: f32,
}

/// Reads time set `i` of [`HELD`].
///
/// # Safety
/// `base` is the mapped title image.
unsafe fn read(base: usize, i: usize) -> TimeSet {
    let p = (base + HELD[i].0) as *const u32;
    // SAFETY: the caller's image; the set's first four fields.
    unsafe {
        TimeSet {
            ms: p.read_volatile(),
            frames: p.add(1).read_volatile(),
            ms_before: p.add(2).read_volatile(),
            step: f32::from_bits(p.add(3).read_volatile()),
        }
    }
}

/// The base time of step `index` (milliseconds).
pub fn base_ms(index: usize) -> u32 {
    BASE_MS.saturating_add(BASE_STEP_MS.saturating_mul(index as u32))
}

/// Which sets move to `to`: those whose time is not past it (a set never goes back in time).
pub fn movable(times: &[u32], to: u32) -> u32 {
    times.iter().enumerate().filter(|(_, t)| **t <= to).fold(0, |m, (i, _)| m | 1 << i)
}

/// Moves the four sets forward to `to` milliseconds (the milliseconds and the milliseconds
/// before), each set that is not past it; logs them before and after.
///
/// # Safety
/// `base` is the mapped title image; called on the script thread inside the tick.
pub unsafe fn jump(base: usize, to: u32, why: &str) {
    if base == 0 {
        return;
    }
    // SAFETY: the caller's image.
    let before: Vec<TimeSet> = (0..HELD.len()).map(|i| unsafe { read(base, i) }).collect();
    let mask = movable(&before.iter().map(|s| s.ms).collect::<Vec<_>>(), to);
    for (i, (at, _)) in HELD.iter().enumerate() {
        if mask & 1 << i == 0 {
            continue;
        }
        let p = (base + at) as *mut u32;
        // SAFETY: the caller's image; plain stores to the set's millisecond fields, which only the
        // main thread's timer update writes (before the scripts run in the same frame).
        unsafe {
            p.write_volatile(to);
            p.add(2).write_volatile(to);
        }
    }
    let line: Vec<String> = before
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "{} {} ms (frame {}, step {:.4} s){}",
                HELD[i].1,
                s.ms,
                s.frames,
                s.step,
                if mask & 1 << i != 0 { "" } else { " PAST, left" }
            )
        })
        .collect();
    tracing::info!("bench steady: time sets to {to} ms ({why}); they were {}", line.join(", "));
}

/// Ends the fixed step.
pub fn end() {
    fix_step(0.0);
}

/// A thread that drops the fixed step if no frame is presented for 5 s while it is on.
fn watchdog() {
    let _ = std::thread::Builder::new().name("bench-steady-watch".into()).spawn(|| {
        let mut last = larp_gpu::frame::current();
        let mut moved = std::time::Instant::now();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let f = larp_gpu::frame::current();
            if f != last {
                last = f;
                moved = std::time::Instant::now();
                continue;
            }
            if STEP_BITS.load(Ordering::Acquire) != 0 && moved.elapsed() >= std::time::Duration::from_secs(5) {
                STEP_BITS.store(0, Ordering::Release);
                tracing::warn!("bench steady: no frame for 5 s with the fixed step on: the title's real time again (frame {f})");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_is_the_instruction_or_the_fixed_step() {
        let c = stub_code(0x1122_3344_5566_7788, 0x0102_0304_0506_0708);
        assert_eq!(&c[..2], &[0x48, 0xB8]);
        assert_eq!(u64::from_le_bytes(c[2..10].try_into().unwrap()), 0x1122_3344_5566_7788);
        // The frame count: lock inc qword [rax+8], before anything reads the step.
        assert_eq!(&c[10..15], &[0xF0, 0x48, 0xFF, 0x40, 0x08]);
        assert_eq!(&c[15..17], &[0x8B, 0x00]);
        // jz skips exactly the vmovd and the ret.
        let jz = c.iter().position(|&b| b == 0x74).unwrap();
        assert_eq!(c[jz + 1], 5);
        assert_eq!(&c[jz + 2..jz + 7], &[0xC5, 0xF9, 0x6E, 0xF8, 0xC3]);
        assert_eq!(&c[jz + 7..jz + 9], &[0x48, 0xB8]);
        assert_eq!(u64::from_le_bytes(c[jz + 9..jz + 17].try_into().unwrap()), 0x0102_0304_0506_0708);
        assert_eq!(&c[c.len() - 5..], &[0xC5, 0xFA, 0x59, 0x38, 0xC3]);
        // Fits a call stub's slot (48 bytes).
        assert!(c.len() <= 48, "{}", c.len());
        // The replaced instruction's own multiply has the same register form (reg xmm7, vvvv xmm0).
        assert_eq!(&SITE_BYTES[..3], &[0xC5, 0xFA, 0x59]);
        assert_eq!(SITE_BYTES[3] & 0x38, 0x38);
    }

    #[test]
    fn the_cell_holds_the_step_then_the_frame_count_8_bytes_on() {
        let base = &CELL as *const Cell as usize;
        assert_eq!(STEP_BITS.as_ptr() as usize, base);
        assert_eq!(CELL.frames.as_ptr() as usize, base + 8);
        assert_eq!(base % 8, 0);
    }

    #[test]
    fn sets_only_move_forward() {
        assert_eq!(movable(&[1000, BASE_MS, BASE_MS + 1, 0], BASE_MS), 0b1011);
        assert_eq!(movable(&[], BASE_MS), 0);
        assert_eq!(base_ms(0), BASE_MS);
        assert_eq!(base_ms(3), BASE_MS + 3 * BASE_STEP_MS);
        assert_eq!(base_ms(usize::MAX >> 40), u32::MAX);
    }

    #[test]
    fn the_fixed_step_is_seconds_bits_and_zero_is_real_time() {
        fix_step(16.0);
        assert_eq!(f32::from_bits(STEP_BITS.load(Ordering::Relaxed)), 0.016);
        fix_step(0.0);
        assert_eq!(STEP_BITS.load(Ordering::Relaxed), 0);
    }
}
