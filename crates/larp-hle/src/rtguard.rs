//! Three guards on the title's ray-traced reflections (`LARP_RT_GUARDS`, on
//! unless `=0`).
//!
//! Port of the always-on part of larp-more-better v0.5.0
//! `crates/larp-hle/src/rtultra.rs` (cbcdac2, GPL-3.0-or-later), itself after
//! sov87/larp-rt-ultra 2.0.0 (GPL-3.0-or-later). Their experimental RT tier
//! (`LARP_RT_EXPERIMENTAL`) and live denoiser presets (`LARP_RT_ULTRA`) are
//! look changes and are not ported. The offsets are for the image whose hash
//! begins b99f876b (the only one `larp_game::hooks` knows); each was read in
//! that image before porting:
//!
//! - The quality table's rows are 0x100 apart from `+0x6B4D760`. The ultra
//!   row's (`+0x6B4DA60`) two roughness vectors (+0x60, +0x70) and three
//!   remap vectors (+0x80..+0xA0) are all `[1, 1, 1, 1]`: a remap from e0 to
//!   e1 divides by `e1 - e0 = 0`, so every reflection at ultra takes a NaN or
//!   an infinity. The reflection reset (`+0x1EEA9E0`) copies the active row's
//!   vectors to the live ones (`+0x6B4DF70..`, `+0x876E160..`), which are
//!   also `[1, 1, 1, 1]` in the image until the first reset. Both are written
//!   with the high row's values (`[1, 2, 1, 1]`, `[0, 0.25, 0, 0]`).
//! - `+0x6B4DF58` (reflections upscaled, 1 in the image) is also written by a
//!   title tunable (`+0x15EB674`), not only with the tier the reset picks
//!   (`+0x6B4DEF4`). It is kept at `tier != 3`: the ultra tier traces at full
//!   size and must not be upscaled again, the others trace at part size and
//!   must be. Theirs says a mismatch is an 8x8 grid of blue/purple dots on
//!   cars and metal. This is not the 8x8 local-shadow tile bug of
//!   07c93bfb77fecebb/4e816e1ef600ddcf (those are shader fixes).
//! - In one branch the reset copies the second set of tile-list pointers
//!   (`+0x876E680`, views `+0x876E6A0`, three each) into the first
//!   (`+0x876E640`, `+0x876E660`); the reflection destroy (`+0x358D170`,
//!   called at a frame reset) then frees each twice. Before it runs, a first
//!   pointer equal to its second is set to 0.
//!
//! Every change is counted and the first ones are logged, so a run says
//! whether a guard did anything (at the console and high tiers none of the
//! vectors is degenerate, and the upscale flag stays 1 unless the tunable
//! clears it).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};

use larp_loader::callhook::{self, Regs};

const Q3: usize = 0x06B4_DA60;
const Q3_VECTORS: [usize; 5] = [Q3 + 0x60, Q3 + 0x70, Q3 + 0x80, Q3 + 0x90, Q3 + 0xA0];
const LIVE_ROUGH: [usize; 3] = [0x06B4_DF70, 0x06B4_DF80, 0x06B4_DF90];
const LIVE_REMAP: [usize; 3] = [0x0876_E160, 0x0876_E170, 0x0876_E180];
const TIER: usize = 0x06B4_DEF4;
const UPSCALE: usize = 0x06B4_DF58;
const TILE_PAIRS: [(usize, usize); 2] = [(0x0876_E640, 0x0876_E680), (0x0876_E660, 0x0876_E6A0)];
const RESET: usize = 0x01EE_A9E0;
const RESET_ENTRY: [u8; 7] = [0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const DESTROY: usize = 0x0358_D170;
const DESTROY_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28,
];
/// The high row's vectors, finite in every remap.
const SAFE_ROUGH: [f32; 4] = [1.0, 2.0, 1.0, 1.0];
const SAFE_REMAP: [f32; 4] = [0.0, 0.25, 0.0, 0.0];

static BASE: AtomicUsize = AtomicUsize::new(0);
static UPSCALE_OK: AtomicBool = AtomicBool::new(false);
static VECTORS: AtomicU32 = AtomicU32::new(0);
static UPSCALES: AtomicU32 = AtomicU32::new(0);
static ALIASES: AtomicU32 = AtomicU32::new(0);

/// `LARP_RT_GUARDS`: on unless `0`, `off` or `false`.
pub fn wanted() -> bool {
    !std::env::var("LARP_RT_GUARDS").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
}

/// A vector whose first two parts are equal (and not the zero of an unused
/// slot): a remap through it divides by zero.
fn degenerate(v: [f32; 4]) -> bool {
    (v[1] - v[0]).abs() < 1e-4 && v[0] > 0.5
}

/// # Safety
/// `base + rva` is in the mapped title image and holds a `T`.
unsafe fn read<T: Copy>(base: usize, rva: usize) -> T {
    // SAFETY: the caller's promise.
    unsafe { ((base + rva) as *const T).read_volatile() }
}

/// # Safety
/// As [`read`], and the place is writable data.
unsafe fn write<T: Copy>(base: usize, rva: usize, v: T) {
    // SAFETY: the caller's promise.
    unsafe { ((base + rva) as *mut T).write_volatile(v) }
}

/// Writes the safe values over the degenerate vectors; returns how many.
///
/// # Safety
/// `base` is the mapped image the offsets are for.
unsafe fn vectors(base: usize) -> u32 {
    let mut n = 0;
    let rough = [Q3_VECTORS[0], Q3_VECTORS[1], LIVE_ROUGH[0], LIVE_ROUGH[1], LIVE_ROUGH[2]];
    let remap = [Q3_VECTORS[2], Q3_VECTORS[3], Q3_VECTORS[4], LIVE_REMAP[0], LIVE_REMAP[1], LIVE_REMAP[2]];
    for (rvas, safe) in [(&rough[..], SAFE_ROUGH), (&remap[..], SAFE_REMAP)] {
        for &rva in rvas {
            // SAFETY: the caller's image; these are 16-byte data slots.
            unsafe {
                if degenerate(read(base, rva)) {
                    write(base, rva, safe);
                    n += 1;
                }
            }
        }
    }
    n
}

/// Keeps the upscale flag at `tier != 3`.
///
/// # Safety
/// As [`vectors`].
unsafe fn upscale(base: usize) {
    if !UPSCALE_OK.load(Relaxed) {
        return;
    }
    // SAFETY: the caller's image.
    unsafe {
        let tier: i32 = read(base, TIER);
        let want = u8::from(tier != 3);
        let was: u8 = read(base, UPSCALE);
        if was != want {
            write(base, UPSCALE, want);
            if UPSCALES.fetch_add(1, Relaxed) < 8 {
                tracing::info!(tier, was, now = want, "rt guards: reflection upscale flag put in step with the tier");
            }
        }
    }
}

fn guard(base: usize, at: &str) {
    // SAFETY: `base` was stored by `install` for the image the offsets are for.
    let n = unsafe { vectors(base) };
    if n > 0 && VECTORS.fetch_add(n, Relaxed) < 16 {
        tracing::info!(n, at, "rt guards: degenerate ultra reflection vectors made finite");
    }
    // SAFETY: as above.
    unsafe { upscale(base) };
}

unsafe extern "C" fn on_reset(_regs: *mut Regs) {
    let base = BASE.load(Relaxed);
    if base != 0 {
        guard(base, "reset");
    }
}

unsafe extern "C" fn on_destroy(_regs: *mut Regs) {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    let mut cleared = 0;
    for (a, b) in TILE_PAIRS {
        for k in 0..3 {
            // SAFETY: the image's tile-list pointer slots, on the thread that destroys them.
            unsafe {
                let x: u64 = read(base, a + k * 8);
                if x != 0 && x == read::<u64>(base, b + k * 8) {
                    write(base, a + k * 8, 0u64);
                    cleared += 1;
                }
            }
        }
    }
    if cleared > 0 && ALIASES.fetch_add(1, Relaxed) < 8 {
        tracing::info!(cleared, "rt guards: shared reflection tile lists cleared before the destroy (no double free)");
    }
}

/// Places the reset and destroy hooks and makes the vectors finite once.
/// `live`: the settings manager's per-frame condition calls [`frame`]; else a
/// thread does, four times a second.
///
/// # Safety
/// `base` is the mapped image whose hash begins b99f876b, before any of its
/// code runs.
pub unsafe fn install(base: usize, live: bool) {
    if !wanted() {
        tracing::info!("rt guards: off (LARP_RT_GUARDS=0)");
        return;
    }
    // SAFETY: the caller's image.
    let flag: u8 = unsafe { read(base, UPSCALE) };
    UPSCALE_OK.store(flag == 1, Relaxed);
    if flag != 1 {
        tracing::warn!(flag, "rt guards: the reflection upscale flag is not the image's 1; it is left alone");
    }
    BASE.store(base, Relaxed);
    // SAFETY: as above.
    let n = unsafe { vectors(base) };
    // SAFETY: as above; `hook_entry` compares the bytes before it changes them.
    let reset = unsafe { callhook::hook_entry(base + RESET, &RESET_ENTRY, on_reset) };
    // SAFETY: as above.
    let destroy = unsafe { callhook::hook_entry(base + DESTROY, &DESTROY_ENTRY, on_destroy) };
    if let Err(e) = &reset {
        tracing::warn!("rt guards: reflection reset not hooked ({e}); the guards run per frame only");
    }
    if let Err(e) = &destroy {
        tracing::warn!("rt guards: reflection destroy not hooked ({e}); shared tile lists are not cleared");
    }
    if !live {
        let started = std::thread::Builder::new().name("larp-rt-guards".to_owned()).spawn(|| loop {
            frame();
            std::thread::sleep(std::time::Duration::from_millis(250));
        });
        if let Err(e) = started {
            tracing::warn!("rt guards: no per-frame caller and no thread ({e})");
        }
    }
    tracing::info!(
        vectors = n,
        reset = reset.is_ok(),
        destroy = destroy.is_ok(),
        "rt guards: on (ultra vectors finite, upscale flag with the tier, shared tile lists; LARP_RT_GUARDS=0 turns them off)"
    );
}

/// Once a frame (the settings manager's update condition).
pub fn frame() {
    let base = BASE.load(Relaxed);
    if base != 0 {
        guard(base, "frame");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_vectors_are_degenerate_and_the_safe_ones_are_not() {
        assert!(degenerate([1.0; 4]));
        assert!(!degenerate([0.0; 4]));
        for v in [SAFE_ROUGH, SAFE_REMAP] {
            assert!(!degenerate(v));
            assert!((1.0 / (v[1] - v[0])).is_finite());
        }
    }

    #[test]
    fn the_vectors_are_fixed_in_place() {
        // A fake image big enough for the live remap vectors.
        let len = LIVE_REMAP[2] + 16;
        let mut mem = vec![0u8; len + 16];
        let base = (mem.as_mut_ptr() as usize + 15) & !15;
        unsafe {
            for rva in Q3_VECTORS.iter().chain(&LIVE_ROUGH).chain(&LIVE_REMAP) {
                write(base, *rva, [1.0f32; 4]);
            }
            assert_eq!(vectors(base), 11);
            assert_eq!(read::<[f32; 4]>(base, Q3_VECTORS[0]), SAFE_ROUGH);
            assert_eq!(read::<[f32; 4]>(base, Q3_VECTORS[2]), SAFE_REMAP);
            assert_eq!(read::<[f32; 4]>(base, LIVE_REMAP[1]), SAFE_REMAP);
            assert_eq!(vectors(base), 0);
        }
    }
}
