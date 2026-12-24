//! Hooks in the title's own code, placed before it runs: the table for
//! the build is `larp_game::hooks`, the detours are the loader's, and
//! what a hook learns goes to the graphics side.

use std::sync::atomic::{AtomicUsize, Ordering};

/// The title's fence wait ([`fence_wait`]): the original, the default
/// comparison helper's address, and counts.
static FENCE_WAIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static FENCE_DEFAULT_COMPARE: AtomicUsize = AtomicUsize::new(0);
static FENCE_WAIT_COUNTS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Ported from larpcity/larp #4477 (25234f61): the title waits on a fence
/// value by spinning a core (12-10: the frame-latency limiter's wait on the
/// card at native, about 1.4 ms a frame, beside the recording threads).
/// The detour keeps the title's comparison, spins 64 times, then blocks on
/// the value's address (`WaitOnAddress`, woken by our fence's set, 1 ms
/// timeout); a wait it does not know goes to the original.
/// `LARP_OPT_FENCE_WAIT=0` leaves it out.
pub fn fence_wait(blake3_hex: &str, base: usize) {
    if std::env::var("LARP_OPT_FENCE_WAIT").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    let Some(hook) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.fence_wait) else {
        tracing::debug!("hook: no fence wait for this build");
        return;
    };
    FENCE_DEFAULT_COMPARE.store(base + hook.default_compare, Ordering::Relaxed);
    let f = hook.wait;
    // SAFETY: this build's entry and signature are known; the title has
    // not started.
    match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, fence_wait_detour as *const () as usize, &FENCE_WAIT_ORIG)
    } {
        Ok(()) => tracing::info!("hook: the title's fence wait blocks instead of spinning (LARP_OPT_FENCE_WAIT=0 off)"),
        Err(error) => tracing::warn!(%error, "hook: could not install the title's fence wait"),
    }
}

#[repr(C)]
struct FenceDesc {
    context: usize,
    compare: usize,
}

/// The title's wrapping comparison.
/// The safety-net timeout of `fence_wait_detour`'s `WaitOnAddress`, ms: `crate::fence::set`
/// (the one place a fence's value is written) wakes the waiters at once, so this only bounds
/// a missed wake; 1 ms woke the title's thread about 20-30 times a frame for nothing.
/// `LARP_FENCE_WAIT_MS` (1 to 100), default 25 (larpcity dc607460 #5602, GPL-3.0).
fn fence_wait_ms() -> u32 {
    static MS: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| {
        std::env::var("LARP_FENCE_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|ms| (1..=100).contains(ms))
            .unwrap_or(25)
    });
    *MS
}

fn fence_reached(observed: u64, expected: u64) -> bool {
    observed.wrapping_sub(expected) & 0x0080_0000_0000_0000 == 0
}

extern "system" fn fence_wait_detour(obj: *const std::ffi::c_void, expected: u64, desc: *const FenceDesc, mode: u8) {
    use std::sync::atomic::AtomicU64;
    let count = |i: usize| {
        let n = FENCE_WAIT_COUNTS[i].fetch_add(1, Ordering::Relaxed) + 1;
        if i == 3 && (n == 1 || n.is_power_of_two() && n >= 1024) {
            let [fast, spun, fallback, woken, timeouts] = FENCE_WAIT_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
            tracing::info!(fast, spun, fallback, woken, timeouts, "hook: the title's fence waits so far");
        }
    };
    let fallback = || {
        count(2);
        type Original = extern "system" fn(*const std::ffi::c_void, u64, *const FenceDesc, u8);
        // SAFETY: the detour saved the original with this ABI.
        let original: Original = unsafe { std::mem::transmute(FENCE_WAIT_ORIG.load(Ordering::Acquire)) };
        original(obj, expected, desc, mode);
    };
    if obj.is_null() || desc.is_null() {
        return fallback();
    }
    // SAFETY: the title passes a live descriptor.
    let d = unsafe { &*desc };
    if d.context != 0 || d.compare != FENCE_DEFAULT_COMPARE.load(Ordering::Relaxed) {
        return fallback();
    }
    type Address = extern "system" fn(*const std::ffi::c_void) -> u64;
    // SAFETY: the title's live fence object: its address method at slot 12.
    let get_address: Address = unsafe {
        let vtable = *obj.cast::<*const usize>();
        std::mem::transmute(*vtable.add(0x60 / size_of::<usize>()))
    };
    let addr = get_address(obj);
    if addr == 0 || addr & 7 != 0 {
        return fallback();
    }
    // SAFETY: the fence owns this aligned qword for the call.
    let value = unsafe { &*(addr as *const AtomicU64) };
    let mut observed = value.load(Ordering::Acquire);
    if observed == u64::MAX {
        return fallback();
    }
    if fence_reached(observed, expected) {
        return count(0);
    }
    for _ in 0..64 {
        std::hint::spin_loop();
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            return count(1);
        }
    }
    // The blocking waits' longest per frame, for a long frame's line
    // (`larp_gpu::longframe`).
    let blocked = std::time::Instant::now();
    let waited = || larp_gpu::longframe::longest(larp_gpu::longframe::Item::TitleFenceWait, blocked.elapsed().as_micros() as u64);
    loop {
        // SAFETY: an aligned live qword and a local of the same size.
        let woken = unsafe { larp_gpu::fence::wait_on_address(addr as *const _, (&raw const observed).cast(), 8, fence_wait_ms()) };
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            waited();
            return fallback();
        }
        if fence_reached(observed, expected) {
            waited();
            return count(3);
        }
        if !woken {
            count(4);
        }
    }
}

/// The retail build the tint lookup's addresses are of ([`tint_lookup_exit`]).
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The tint lookup's step to the next group, the int3 padding the cave goes
/// in, the lookup's exit and its loop ([`tint_lookup_exit`]).
const TINT_STEP: usize = 0x050E_B9D1;
const TINT_CAVE: usize = 0x055E_824D;
const TINT_EXIT: usize = 0x050E_B910;
const TINT_LOOP: usize = 0x050E_B80F;

/// Lets the retail build's per-object tint lookup (`+0x50EB750`) give up
/// when the object is not in the table. The title probes the table's
/// 16-slot groups until it finds the key and never stops at an empty slot,
/// so a missing key spins its render worker forever and no frame begins
/// again. That happens when an object is still in a view's draw list after
/// its entry was removed, as when the house repairs task completes. The
/// probe's step to the next group (`+0x50EB9D1`) jumps to int3 padding
/// (`+0x55E824D`), which returns through the function's own exit
/// (`+0x50EB910`) if the group has an empty slot and steps on otherwise.
/// The object then draws without its tint. Call before the title runs.
/// `LARP_TINT_LOOKUP_EXIT=0` leaves the lookup as it is.
///
/// From gamingwithhomie/larp PR #553 (dot-mike).
pub fn tint_lookup_exit(blake3_hex: &str, base: usize) {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        return;
    }
    if std::env::var("LARP_TINT_LOOKUP_EXIT").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("hook: tint lookup left as it is (LARP_TINT_LOOKUP_EXIT=0)");
        return;
    }
    let (cave, step) = tint_lookup_code();
    let padding = vec![0xCC; cave.len()];
    let stock_step = [0xFF, 0xC0, 0xE9, 0x37, 0xFE, 0xFF, 0xFF]; // inc eax; jmp LOOP
    // SAFETY: verified retail build hash, and no title code runs yet; both
    // writes check the exact stock bytes first, and the padding is written
    // before the jump into it.
    let placed = unsafe {
        larp_loader::patch(base + TINT_CAVE, &padding, &cave)
            .and_then(|()| larp_loader::patch(base + TINT_STEP, &stock_step, &step))
    };
    match placed {
        Ok(()) => tracing::info!("hook: tint lookup returns on a missing key"),
        Err(e) => tracing::warn!("hook: tint lookup not patched: {e}"),
    }
}

/// The texture streamer's choice of its scale s (`tex_stream` scales, in the
/// job at title+0xB18F20): `cmp byte [flag], 0; je bias_path`, then
/// `vmovss xmm0, [1.0]`, the s it takes while the flag is set.
const STREAM_SCALE_TEST: usize = 0x00B1_8F83;
const STREAM_SCALE_LOAD: usize = 0x00B1_8F8C;
/// Where the streamer keeps s and s squared (two `f32`).
const STREAM_SCALES: usize = 0x0712_883C;

/// Lets the texture streamer pick texture levels for the output size where
/// DLSS or FSR upscales (`larp_gpu::dlss` `set_stream_scale` says why): the
/// test of the flag becomes a 9-byte no-op and the load of its 1.0 reads a
/// float of ours instead, the output's width over the render's (1 on the
/// title's own upscaler and before the first dispatch).
/// Off by default: `LARP_STREAM_FOR_OUTPUT=1` turns it on. Its A/B (12-10,
/// Series S at 1080p, the docks balcony, still camera) showed no visible
/// difference on the near surfaces in view (already at their top level);
/// what it changes is mid and far texture levels, not yet compared.
/// Call before the title runs.
pub fn stream_for_output(blake3_hex: &str, base: usize) {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        return;
    }
    // `LARP_STREAM_FINER` (larp_gpu::dlss::stream_finer) needs the same hook.
    let finer = std::env::var("LARP_STREAM_FINER").ok().and_then(|v| v.trim().parse::<f32>().ok()).is_some_and(|v| v > 0.0);
    if !finer && !std::env::var("LARP_STREAM_FOR_OUTPUT").is_ok_and(|v| v.trim() == "1") {
        tracing::info!("hook: the texture streamer picks levels for the render size (LARP_STREAM_FOR_OUTPUT=1: the output size)");
        larp_hle::dlss::stream_scale_at(0, base + STREAM_SCALES);
        return;
    }
    let ours = match larp_loader::near_data(base + STREAM_SCALE_LOAD, 64) {
        Ok(at) => at,
        Err(e) => {
            tracing::warn!("hook: the texture streamer's scale not aimed at the output: {e}");
            return;
        }
    };
    // SAFETY: a fresh page of ours.
    unsafe { (ours as *mut f32).write(1.0) };
    let Some((old, new)) = stream_scale_code(base, ours) else {
        tracing::warn!("hook: the texture streamer's scale not aimed at the output: ours is out of reach");
        return;
    };
    // SAFETY: verified retail build hash, and no title code runs yet; the
    // write checks the exact stock bytes first.
    match unsafe { larp_loader::patch(base + STREAM_SCALE_TEST, &old, &new) } {
        Ok(()) => {
            larp_hle::dlss::stream_scale_at(ours, base + STREAM_SCALES);
            tracing::info!("hook: the texture streamer picks levels for the output size where DLSS or FSR upscales");
        }
        Err(e) => tracing::warn!("hook: the texture streamer's scale not aimed at the output: {e}"),
    }
}

/// Where the strand-hair submit composes bit 28 of the hair's draw flags (title+0x3B10A5):
/// from three bytes the title sets once at boot, only when `rt_local_shadows` is above Low.
/// With the bit the submit adds a box of type 4 around the hair and the tile classifier sends
/// its tiles to the sun's hair shadow programs (`CS_ShadowRenderTiledMiscHair*`); without it
/// (Low, the title's own and ours) they go through `CS_ShadowRenderTiledMiscAlpha` and hair lit
/// from behind glows through its volume.
const HAIR_FLAGS_AT: usize = 0x3B_10A5;
/// `cmp byte [rip+89C9A34h], 0; je +1Ah; mov cl, [rip+89A8B75h]`: two of the three boot bytes
/// and the flags-off path (to 0x3B10C8).
const HAIR_FLAGS_OLD: [u8; 15] = [0x80, 0x3D, 0x34, 0x9A, 0x9C, 0x08, 0x00, 0x74, 0x1A, 0x8A, 0x0D, 0x75, 0x8B, 0x9A, 0x08];
/// `mov eax, [rbp-10h]; mov ecx, 10000000h; jmp +1Eh` (to 0x3B10CD, where both paths meet:
/// `and eax, 0xEFFFFFFF` then the bit put in), and a five-byte no-op never reached.
const HAIR_FLAGS_NEW: [u8; 15] = [0x8B, 0x45, 0xF0, 0xB9, 0x00, 0x00, 0x00, 0x10, 0xEB, 0x1E, 0x0F, 0x1F, 0x44, 0x00, 0x00];

/// `LARP_HAIR_TILE_SHADOWS=1`: strand hair goes into the sun's tiled hair shadows whatever
/// `rt_local_shadows` is, so hair lit from behind no longer glows through its volume at Low
/// ([`HAIR_FLAGS_AT`]); the boot bytes, and the local lights' ray-traced shadows they turn on,
/// are left as the title made them. Port of skuza-oss/vodka PR 4595 (from larp-more-better
/// v0.6.3, its issue #12, via vodka-rdna; GPL-3.0-or-later). Call before the title runs.
pub fn hair_tile_shadows(blake3_hex: &str, base: usize) {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        return;
    }
    if !std::env::var("LARP_HAIR_TILE_SHADOWS").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    // SAFETY: verified retail build hash, and no title code runs yet; the write checks the
    // exact stock bytes first, three whole instructions at the start of a block entered only
    // there, given way to three whole instructions.
    match unsafe { larp_loader::patch(base + HAIR_FLAGS_AT, &HAIR_FLAGS_OLD, &HAIR_FLAGS_NEW) } {
        Ok(()) => tracing::info!(
            "hook: hair in the sun's tiled hair shadows whatever rt_local_shadows is (title+{HAIR_FLAGS_AT:#x}, LARP_HAIR_TILE_SHADOWS=1)"
        ),
        Err(e) => tracing::warn!(
            "hook: the hair's draw flags at title+{HAIR_FLAGS_AT:#x} not patched: {e}; hair glows in the sun at rt_local_shadows Low"
        ),
    }
}

#[cfg(test)]
mod hair_tests {
    use super::{HAIR_FLAGS_AT, HAIR_FLAGS_NEW, HAIR_FLAGS_OLD};

    /// The hair patch gives three whole instructions way to three of the same length that
    /// load the flags, set bit 28 alone and jump past both of the title's paths.
    #[test]
    fn the_hair_tile_shadows_set_bit_28_and_jump_past_both_paths() {
        let (old, new) = (HAIR_FLAGS_OLD, HAIR_FLAGS_NEW);
        let rip = |at: usize, end: usize| {
            (HAIR_FLAGS_AT + end).wrapping_add_signed(i32::from_le_bytes(old[at..at + 4].try_into().unwrap()) as isize)
        };
        assert_eq!(old[..2], [0x80, 0x3D]);
        assert_eq!(old[6], 0x00);
        assert_eq!(rip(2, 7), 0x8D7_AAE0);
        assert_eq!(old[7], 0x74, "je rel8");
        assert_eq!(HAIR_FLAGS_AT + 9 + old[8] as usize, 0x3B_10C8);
        assert_eq!(old[9..11], [0x8A, 0x0D]);
        assert_eq!(rip(11, 15), 0x8D5_9C29);
        assert_eq!(new[..3], [0x8B, 0x45, 0xF0]);
        assert_eq!(new[3], 0xB9);
        assert_eq!(u32::from_le_bytes(new[4..8].try_into().unwrap()), 1 << 28);
        assert_eq!(new[8], 0xEB, "jmp rel8");
        assert_eq!(HAIR_FLAGS_AT + 10 + new[9] as usize, 0x3B_10CD);
        assert_eq!(new[10..], [0x0F, 0x1F, 0x44, 0x00, 0x00]);
    }
}

/// The stock bytes at [`STREAM_SCALE_TEST`] and ours: `cmp byte [rip+..], 0;
/// je +10; vmovss xmm0, [rip+..]` becomes a 9-byte no-op and the load from
/// `ours`.
fn stream_scale_code(base: usize, ours: usize) -> Option<(Vec<u8>, Vec<u8>)> {
    let old = vec![
        0x80, 0x3D, 0x66, 0xF8, 0x60, 0x06, 0x00, // cmp byte ptr [rip+0x660F866], 0
        0x74, 0x0A, // je +10
        0xC5, 0xFA, 0x10, 0x05, 0x44, 0xDF, 0x4A, 0x05, // vmovss xmm0, [rip+0x54ADF44] (1.0)
    ];
    let end = base + STREAM_SCALE_LOAD + 8;
    let disp = i32::try_from(ours as i64 - end as i64).ok()?;
    let mut new = vec![0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC5, 0xFA, 0x10, 0x05];
    new.extend(disp.to_le_bytes());
    Some((old, new))
}

/// A rel32 from the end of an instruction at `from_end` to `to`.
fn rel(from_end: usize, to: usize) -> [u8; 4] {
    ((to as i64 - from_end as i64) as i32).to_le_bytes()
}

/// The code of [`tint_lookup_exit`]: the cave, and the step's jump into it.
fn tint_lookup_code() -> (Vec<u8>, Vec<u8>) {
    let mut cave = vec![
        0x4C, 0x8D, 0x1C, 0xC0, // lea r11, [rax + rax*8]
        0x49, 0xC1, 0xE3, 0x04, // shl r11, 4
        0xC4, 0xA1, 0x7A, 0x6F, 0x0C, 0x1A, // vmovdqu xmm1, [rdx + r11]
        0xC5, 0x79, 0xD7, 0xD9, // vpmovmskb r11d, xmm1: one bit per empty (0x80) slot
        0x45, 0x85, 0xDB, // test r11d, r11d
        0x0F, 0x85, // jne EXIT
    ];
    cave.extend(rel(TINT_CAVE + cave.len() + 4, TINT_EXIT));
    cave.extend([0xFF, 0xC0, 0xE9]); // inc eax; jmp LOOP
    cave.extend(rel(TINT_CAVE + cave.len() + 4, TINT_LOOP));
    let mut step = vec![0xE9];
    step.extend(rel(TINT_STEP + 5, TINT_CAVE));
    step.extend([0x90, 0x90]);
    (cave, step)
}

/// `LARP_HITCH_SAMPLE=1`: starts the sampler of long frames, and counts the
/// `Sleep(1)` the title's upload ring waits for a free block with (the one
/// call of `Sleep`'s thunk inside that function, compared before it changes).
pub fn hitch_sample(base: usize) {
    const RESERVE: usize = 0x49B0;
    const LEN: usize = 0x182;
    const SLEEP_THUNK: usize = 0x92_ECA0;
    larp_loader::frame_load_start(frame_feed, larp_gpu::longframe::watched_threads, larp_gpu::longframe::video_memory);
    larp_loader::cpu_sample_start(frame_feed, larp_gpu::longframe::watched_threads);
    if !larp_loader::hitch_sample_on() && !larp_loader::frame_load_on() {
        return;
    }
    // SAFETY: the function's bytes in the mapped image.
    let code = unsafe { std::slice::from_raw_parts((base + RESERVE) as *const u8, LEN) };
    let calls: Vec<(usize, [u8; 5])> = code
        .windows(5)
        .enumerate()
        .filter_map(|(at, w)| {
            let old: [u8; 5] = w.try_into().ok()?;
            let rel = i32::from_le_bytes([old[1], old[2], old[3], old[4]]);
            (old[0] == 0xE8 && (RESERVE + at + 5).wrapping_add_signed(rel as isize) == SLEEP_THUNK).then_some((at, old))
        })
        .collect();
    match calls.as_slice() {
        // SAFETY: before the title runs; the call's bytes are compared.
        &[(at, old)] => match unsafe { larp_loader::call_site(base + RESERVE + at, &old, ring_sleep as *const () as usize) } {
            Ok(()) => tracing::info!("hook: the upload ring's Sleep at title+{:#x} (counted: LARP_HITCH_SAMPLE, LARP_FRAME_LOAD)", RESERVE + at),
            Err(e) => tracing::warn!("LARP_HITCH_SAMPLE: the upload ring's Sleep not counted: {e}"),
        },
        _ => tracing::warn!("LARP_HITCH_SAMPLE: the upload ring's Sleep not counted: {} calls of it found", calls.len()),
    }
    larp_loader::hitch_sample_start(frame_feed, larp_gpu::longframe::watched_threads);
}

/// The presents so far, the draws so far and the last frame's microseconds.
fn frame_feed() -> (u64, u64, u32) {
    let (presents, us) = larp_gpu::longframe::last_present();
    (presents, larp_gpu::frame::draws(), us)
}

/// The title's `Sleep(ms)` of the upload ring's wait, timed.
extern "system" fn ring_sleep(ms: u32) {
    let began = std::time::Instant::now();
    // Win32's `Sleep`, as the title has it: Rust's own sleep uses a finer timer.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        safe fn Sleep(ms: u32);
    }
    Sleep(ms);
    larp_loader::hitch_ring_slept(began.elapsed());
}

#[cfg(test)]
mod tint_tests {
    use super::*;

    /// The step's jump replaces exactly its 7 stock bytes and lands on the
    /// cave; the cave's jumps land on the lookup's exit and its loop, where
    /// the stock step's own jump goes.
    #[test]
    fn tint_lookup_jumps_land_where_they_should() {
        let (cave, step) = tint_lookup_code();
        let lands = |code: &[u8], at: usize, end: usize| {
            at as i64 + end as i64 + i64::from(i32::from_le_bytes(code[end - 4..end].try_into().unwrap()))
        };
        assert_eq!(step.len(), 7, "inc eax; jmp LOOP is 7 bytes");
        assert_eq!(lands(&step, TINT_STEP, 5), TINT_CAVE as i64);
        assert_eq!(cave.len(), 34);
        assert_eq!(lands(&cave, TINT_CAVE, 27), TINT_EXIT as i64, "jne EXIT");
        assert_eq!(lands(&cave, TINT_CAVE, 34), TINT_LOOP as i64, "jmp LOOP");
        assert_eq!(rel(TINT_STEP + 7, TINT_LOOP), [0x37, 0xFE, 0xFF, 0xFF], "the stock step's jump");
    }

    /// The streamer's patch keeps its length, its load ends where the stock
    /// load ends (so the `jmp` after it stays), and the stock load's own
    /// displacement aims at the title's 1.0 (title+0x5FC6ED8).
    #[test]
    fn stream_scale_load_reads_ours() {
        let base = 0x1_4000_0000;
        let ours = base - 0x1_0000;
        let (old, new) = stream_scale_code(base, ours).unwrap();
        assert_eq!(old.len(), 17);
        assert_eq!(new.len(), old.len());
        let disp = |code: &[u8]| i64::from(i32::from_le_bytes(code[13..17].try_into().unwrap()));
        let end = (base + STREAM_SCALE_LOAD + 8) as i64;
        assert_eq!(end + disp(&new), ours as i64);
        assert_eq!(STREAM_SCALE_LOAD + 8 + disp(&old) as usize, 0x5FC_6ED8);
        assert_eq!(STREAM_SCALE_TEST + 9, STREAM_SCALE_LOAD);
    }
}

/// Patches the title's constant buffer uploads in the image at `base` to
/// allocate on 256 bytes of the transient pool, if it is a build we have
/// them for (`larp_game::hooks::Hooks::constant_alignments`): a table's
/// constant view in the fed graphics heap is then on 256 bytes of its card
/// buffer, and bound where it is with no copy where no heap view reads it
/// (`larp_gpu`'s `draw::table_constants`). Without them such a view is
/// copied into the list's scratch memory there, as any view off 256 bytes
/// is. Call before the title runs.
pub fn constant_uploads(blake3_hex: &str, base: usize) {
    let Some(hooks) = larp_game::hooks::hooks(blake3_hex).filter(|h| !h.constant_alignments.is_empty()) else {
        tracing::warn!("hook: none for this build (constant buffer uploads): tables' constant views are copied");
        return;
    };
    let placed = hooks
        .constant_alignments
        .iter()
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet; `mov r8d, 10h` becomes
        // `mov r8d, 100h`.
        .filter(|&&rva| match unsafe {
            larp_loader::patch(base + rva, &[0x41, 0xB8, 0x10, 0, 0, 0], &[0x41, 0xB8, 0, 1, 0, 0])
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: constant alignment at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: {placed} of {} constant buffer uploads allocate on 256 bytes of the transient pool (bound in place)",
        hooks.constant_alignments.len()
    );
}

/// Whether the title is in its mode without an audio output, as the last
/// [`audio_output_mode`] saw it.
static AUDIO_NO_OUTPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Entered at `aud_engine_set_no_output_q(engine, on)`: says when the title
/// gives up on an audio output, and when it has one again after that.
unsafe extern "C" fn audio_output_mode(regs: *mut larp_loader::callhook::Regs) {
    // SAFETY: the thunk passes its saved registers.
    let on = unsafe { (*regs).rdx } & 0xFF != 0;
    let was = AUDIO_NO_OUTPUT.swap(on, Ordering::Relaxed);
    if on && !was {
        tracing::warn!(
            "audio: the title found no audio output it could use and runs without sound (it may stay silent until the playback device changes or the game restarts)"
        );
    } else if !on && was {
        tracing::info!("audio: the title has an output again");
    }
}

/// Points the early return of the title's audio mix, taken when it has no
/// output stream, at the function's own exit that gives the stream
/// manager's lock back, and says when the title runs without an output
/// (`larp_game::hooks::AudioMixUnlock`), if it is a build we have them
/// for. Without the first, once the title's setup of the playback device
/// has failed the audio thread waits for the lock forever and the title
/// breaks when an effect command buffer is full. Call before the title
/// runs.
pub fn audio_mix_unlock(blake3_hex: &str, base: usize) {
    let Some(p) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.audio_mix_unlock.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (audio mix lock): without a playback device the title's audio stalls and it breaks"
        );
        return;
    };
    let f = &p.no_output;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet; `hook_entry` checks the prologue,
    // which is whole instructions without a relative operand.
    if let Err(e) = unsafe { larp_loader::callhook::hook_entry(base + f.rva, f.entry, audio_output_mode) } {
        tracing::warn!("hook: audio output mode not watched: {e}");
    }
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; a read of its code.
    let tail = unsafe { std::slice::from_raw_parts((base + p.tail) as *const u8, p.tail_bytes.len()) };
    if tail != p.tail_bytes {
        tracing::warn!(
            "hook: audio mix lock not patched: the unlocking exit at title+{:#x} is {tail:02x?}, expected {:02x?}",
            p.tail,
            p.tail_bytes
        );
        return;
    }
    let Some(new) = p.patched() else {
        tracing::warn!("hook: audio mix lock not patched: the unlocking exit is out of a jump's reach");
        return;
    };
    // SAFETY: as above, and no title code runs yet; a `je rel32` becomes
    // one of the same length to another exit of the same function.
    match unsafe { larp_loader::patch(base + p.rva, &p.bytes, &new) } {
        Ok(()) => tracing::debug!("hook: the audio mix gives the stream lock back when it has no output stream"),
        Err(e) => tracing::warn!("hook: audio mix lock at title+{:#x} not patched: {e}", p.rva),
    }
}

/// The write-combined heap's size given to the title in place of the
/// console's: the most its allocator's u32 offsets hold, on the heap's
/// 2 MiB pages.
const WC_HEAP: u64 = 0xF000_0000;
/// The alias pool's pages given to the title in place of the console's:
/// the most the title's count holds, since its page allocation turns the
/// count into bytes with a 32-bit `shl 16` (4 GiB less one page). The
/// pages are a reserved section never committed (`larp_hle`
/// `alias_pool_pages`), so the count costs addresses, not memory. 2 GiB
/// (0x8000) was not enough for Series X at 3840x2160 native with every
/// quality option at ultra: the placer (`+0x2473E20`) wanted 0x975D0000
/// bytes and broke at `+0x2473E88` on every start.
///
/// Ported from larpcity/larp #4585 (c885a105, 48aa89de; gamingwithhomie).
const ALIAS_PAGES: u32 = 0xFFFF;

#[cfg(test)]
mod alias_pool_tests {
    use super::ALIAS_PAGES;

    #[test]
    fn alias_pool_count_survives_the_titles_32_bit_shift() {
        // The page allocation does `mov ecx, count; shl ecx, 16` and then
        // asks for `(bytes + 0xFFFF) >> 16` pages: the count must come back.
        let bytes = ALIAS_PAGES.checked_mul(1 << 16).expect("count fits the title's 32-bit bytes");
        assert_eq!((u64::from(bytes) + 0xFFFF) >> 16, u64::from(ALIAS_PAGES));
        // The most bytes of aliased resources at one step seen on Series X
        // at 3840x2160 with every quality option at ultra.
        assert!(u64::from(ALIAS_PAGES) << 16 >= 0x975D_0000);
    }
}

/// `xmem_extheap_alloc_vfn` and `xmem_extheap_free_vfn` as they were.
static WC_HEAP_ALLOC: AtomicUsize = AtomicUsize::new(0);
static WC_HEAP_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_extheap_alloc_vfn(allocator, size, align)`: the
/// function as it was, then the pages of what it handed out are committed
/// if the allocator is the write-combined heap's (`larp_gpu::wcdemand`).
extern "system" fn wc_heap_alloc(allocator: u64, size: u64, align: u64) -> u64 {
    // SAFETY: the function as it was, with its arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_ALLOC.load(Ordering::Acquire)) };
    let at = original(allocator, size, align);
    larp_hle::wcdemand::allocated(allocator as usize, at as usize, size as usize);
    at
}

/// In place of `xmem_extheap_free_vfn(allocator, address)`: the pages only
/// this allocation holds are given back, then the function as it was.
extern "system" fn wc_heap_free(allocator: u64, at: u64) -> u64 {
    larp_hle::wcdemand::freeing(allocator as usize, at as usize);
    // SAFETY: the function as it was, with its arguments; its `rax` is passed back.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_FREE.load(Ordering::Acquire)) };
    original(allocator, at)
}

/// Gives the title's write-combined heap and its alias pool room past the
/// console's (`larp_game::hooks::Capacities`), in the image at `base`,
/// if it is a build we have them for. Both are sized for the console's
/// memory, by the model the title sees, and the title stops at a break
/// when its render targets do not fit: at the render sizes and quality
/// options this host is given they do not (the pool's placer wanted 811
/// and 1293 MiB of its 710; the heap had no range for a target of the
/// output's size). Here neither size is memory: the heap is a reservation
/// committed as the title allocates from it (`larp_gpu::wcdemand`), and
/// the pool's pages are a section never committed, its targets and buffers
/// on the card only (`larp_gpu::regions`).
///
/// The pool's page numbers lie in a table in the image with room for 1 GiB
/// of pages, so the table moves to memory of ours near the image and the
/// four instructions that address it are aimed there; without that the
/// pool keeps the console's size. Call before the title runs.
pub fn capacities(blake3_hex: &str, base: usize) {
    let Some(c) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.capacities.as_ref()) else {
        tracing::warn!("hook: none for this build (capacities): the write-combined heap and the alias pool are the console's");
        return;
    };
    larp_hle::title_wc_heap(base + c.wc_heap_allocator);
    backbuffer_budget(c, base);
    game_clock_most_step(base);
    vehicle_locks(base);
    system_times(base);
    // The heap committed as it is used: both entries hooked, or the heap
    // stays the title's own commit (at the size patched below).
    let entries = [
        ("xmem_extheap_alloc_vfn", c.wc_heap_alloc, wc_heap_alloc as *const () as usize, &WC_HEAP_ALLOC),
        ("xmem_extheap_free_vfn", c.wc_heap_free, wc_heap_free as *const () as usize, &WC_HEAP_FREE),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = entries
        .iter()
        .find(|(_, f, ..)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    match differs {
        Some((name, f, ..)) => tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva),
        None => {
            // SAFETY: the table is for this exact image (its hash), mapped at `base`, its
            // entries compared above, and no title code runs yet. The alloc's detour goes
            // first: alone it commits pages that are committed already.
            let placed = entries.iter().all(|&(name, f, hook, original)| {
                match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                        false
                    }
                }
            });
            if placed {
                larp_hle::wcdemand::arm(base + c.wc_heap_allocator);
                tracing::debug!("hook: write-combined heap reserved, committed as the title allocates from it");
            }
        }
    }
    // SAFETY (every patch below): the table is for this exact image (its
    // hash), mapped at `base`; each patch replaces bytes it compares
    // first with as many, and no title code runs yet.
    let heap = c
        .wc_heap
        .iter()
        .filter(|&&(rva, size)| match unsafe {
            larp_loader::patch(base + rva, &size.to_le_bytes(), &WC_HEAP.to_le_bytes())
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: write-combined heap size at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: write-combined heap of {WC_HEAP:#x} bytes in {heap} of {} rows of the title's sizes",
        c.wc_heap.len()
    );

    let table = match larp_loader::near_data(base + c.alias_page_table, ALIAS_PAGES as usize * 8) {
        Ok(table) => table,
        Err(e) => {
            tracing::warn!("hook: alias pool not enlarged: {e}");
            return;
        }
    };
    // An instruction that addresses the table, aimed at `to`.
    let lea = |rva: usize, head: [u8; 3], to: usize| -> Option<[u8; 7]> {
        let disp = i32::try_from(to as i64 - (base + rva + 7) as i64).ok()?;
        let mut code = [0u8; 7];
        code[..3].copy_from_slice(&head);
        code[3..].copy_from_slice(&disp.to_le_bytes());
        Some(code)
    };
    let image = base + c.alias_page_table;
    let mut moved = 0;
    for &(rva, head) in &c.alias_page_table_uses {
        let done = match (lea(rva, head, image), lea(rva, head, table)) {
            (Some(old), Some(new)) => unsafe { larp_loader::patch(base + rva, &old, &new) }.map_err(|e| e.to_string()),
            _ => Err("the table of ours is out of reach".to_owned()),
        };
        if let Err(e) = done {
            tracing::warn!("hook: alias pool not enlarged: its page table's use at title+{rva:#x}: {e}");
            break;
        }
        moved += 1;
    }
    if moved < c.alias_page_table_uses.len() {
        // All four or none: the page allocation fills the table the placer reads.
        for &(rva, head) in &c.alias_page_table_uses[..moved] {
            if let (Some(old), Some(new)) = (lea(rva, head, image), lea(rva, head, table)) {
                // SAFETY: as above; the bytes written a moment ago.
                let _ = unsafe { larp_loader::patch(base + rva, &new, &old) };
            }
        }
        return;
    }
    let pages = c
        .alias_pages
        .iter()
        .filter(|&&(rva, opcode, count)| {
            let code = |n: u32| {
                let mut code = [opcode; 5];
                code[1..].copy_from_slice(&n.to_le_bytes());
                code
            };
            match unsafe { larp_loader::patch(base + rva, &code(count), &code(ALIAS_PAGES)) } {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("hook: alias pool page count at title+{rva:#x} not patched: {e}");
                    false
                }
            }
        })
        .count();
    if pages > 0 {
        larp_hle::alias_pool_pages(ALIAS_PAGES as usize);
    }
    tracing::debug!(
        "hook: alias pool of {ALIAS_PAGES:#x} pages ({} MiB) in {pages} of {} console models' counts, its page table moved to {table:#x}",
        ALIAS_PAGES as usize >> 4,
        c.alias_pages.len()
    );
}

/// The title's vehicle lock setter as it was (`vehicle_locks`).
static SET_LOCK: AtomicUsize = AtomicUsize::new(0);
/// Lock states the title set, counted by state (0..=20), for the log.
static LOCKS_SET: [std::sync::atomic::AtomicU32; 21] = [const { std::sync::atomic::AtomicU32::new(0) }; 21];
/// The lock states `LARP_UNLOCK_CARS` turns into unlocked (1), a bit each.
static UNLOCKED_STATES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `vehicle_set_lock(component, state, a, b)` (title+0xFC5030; what
/// `SET_VEHICLE_DOORS_LOCKED` ends in, and the title's own code in 22
/// places): counts the states set (`vehicle locks:` lines, the first of
/// each state and every 500th call), and turns the states named by
/// `LARP_UNLOCK_CARS` into 1 (unlocked): a car with no lock is got into
/// without a break-in and so without its hotwire (user 12-09: skip the
/// car jacking keys, modding the game if need be).
extern "system" fn vehicle_set_lock(comp: u64, state: u32, a: u32, b: u32) -> u64 {
    let mut state = state;
    if let Some(n) = LOCKS_SET.get(state as usize) {
        let k = n.fetch_add(1, Ordering::Relaxed);
        if k == 0 || k % 500 == 0 {
            let counts: Vec<String> = LOCKS_SET
                .iter()
                .enumerate()
                .filter_map(|(i, c)| match c.load(Ordering::Relaxed) { 0 => None, c => Some(format!("{i}:{c}")) })
                .collect();
            tracing::info!(state, a, b, counts = counts.join(" "), "vehicle locks: the title set a lock state");
        }
    }
    if state < 32 && UNLOCKED_STATES.load(Ordering::Relaxed) & (1 << state) != 0 {
        state = 1;
    }
    // SAFETY: the function as it was, with its arguments.
    let original: extern "system" fn(u64, u32, u32, u32) -> u64 =
        unsafe { std::mem::transmute(SET_LOCK.load(Ordering::Acquire)) };
    original(comp, state, a, b)
}

/// Hooks the title's vehicle lock setter ([`vehicle_set_lock`]).
/// `LARP_UNLOCK_CARS=<states>` (a comma list; `7,8` by default, `none`
/// for no change) makes those lock states unlocked; `LARP_VEHICLE_LOCKS=0` leaves the setter alone.
fn vehicle_locks(base: usize) {
    if std::env::var("LARP_VEHICLE_LOCKS").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    // 7 and 8: the break-in states (the series' "can be broken into" and
    // its lasting form); t23 saw 1:1001 3:4 7:104 11:2 20:138 on a walk.
    // `LARP_UNLOCK_CARS=none` keeps every lock the title's.
    let states = std::env::var("LARP_UNLOCK_CARS").unwrap_or_else(|_| "7,8".to_owned());
    let bits = states
        .split(',')
        .filter_map(|v| v.trim().parse::<u32>().ok())
        .filter(|&v| v < 32 && v != 1)
        .fold(0u32, |b, v| b | 1 << v);
    UNLOCKED_STATES.store(bits, Ordering::Relaxed);
    const AT: usize = 0xFC_5030;
    // push r15, r14, r13, r12, rsi, rdi, rbp, rbx.
    const ENTRY: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];
    // SAFETY: the entry's bytes are compared by the detour (another build
    // keeps its code); no title code runs yet; the hook has its signature.
    match unsafe { larp_loader::detour(base + AT, &ENTRY, &[], vehicle_set_lock as *const () as usize, &SET_LOCK) } {
        Ok(()) => tracing::info!(unlocked = format_args!("{bits:#x}"), "hook: vehicle locks counted (LARP_UNLOCK_CARS=<states>: those states unlocked)"),
        Err(e) => tracing::warn!("hook: vehicle lock setter not hooked: {e}"),
    }
}

/// `LARP_SYSTEM_TIMES=1` (diagnostic, off by default): times the title's per-frame systems. The
/// game tick runs its systems in phases (1, 2, 4, 8, 16, 32) through one runner (title+0x2225870,
/// registry at title+0x7127458): a phase's parallel systems go to the job workers, each through
/// one wrapper (title+0x162B2A0, the job: its system's entry at +80, whose function comes first,
/// the phase at +88), and the tick waits for them (12-19 fd5: long fast-drive ticks wait there,
/// in phases 16 and 32). Both are timed; a tick of `LARP_LONG_FRAME_MS` (35) or more logs its
/// phases and its ten dearest systems, the others are summed and logged once a minute.
static SYSTEM_JOB: AtomicUsize = AtomicUsize::new(0);
static SYSTEM_PHASE: AtomicUsize = AtomicUsize::new(0);
static SYSTEM_BASE: AtomicUsize = AtomicUsize::new(0);
static SYSTEM_TIMES_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Default, Clone, Copy)]
struct SysTime {
    us: u64,
    n: u32,
    most: u64,
}

struct SysTimes {
    /// This tick's systems by (function's title offset, phase), summed over threads.
    tick: std::collections::HashMap<(u32, u32), SysTime>,
    phases: [u64; 6],
    minute: std::collections::HashMap<(u32, u32), SysTime>,
    minute_phases: [u64; 6],
    minute_ticks: u32,
    since: std::time::Instant,
    long_us: u64,
    lines: u32,
}

static SYSTEM_TIMES: std::sync::Mutex<Option<SysTimes>> = std::sync::Mutex::new(None);

extern "system" fn system_job(job: usize) -> u8 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u8 = unsafe { std::mem::transmute(SYSTEM_JOB.load(Ordering::Acquire)) };
    // SAFETY: the title's job record, as its runner writes it: the system's entry at +80 (its
    // function first), the phase at +88.
    let (f, phase) = unsafe {
        let entry = ((job + 80) as *const usize).read_unaligned();
        let f = if entry == 0 { 0 } else { (entry as *const usize).read_unaligned() };
        (f, ((job + 88) as *const u32).read_unaligned())
    };
    let at = std::time::Instant::now();
    let result = original(job);
    let us = at.elapsed().as_micros() as u64;
    let rva = f.wrapping_sub(SYSTEM_BASE.load(Ordering::Relaxed)) as u32;
    if let Ok(mut times) = SYSTEM_TIMES.lock()
        && let Some(t) = times.as_mut()
    {
        let e = t.tick.entry((rva, phase)).or_default();
        e.us += us;
        e.n += 1;
        e.most = e.most.max(us);
    }
    result
}

extern "system" fn system_phase(registry: usize, phase: u32) {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, u32) = unsafe { std::mem::transmute(SYSTEM_PHASE.load(Ordering::Acquire)) };
    let at = std::time::Instant::now();
    original(registry, phase);
    let us = at.elapsed().as_micros() as u64;
    let i = phase.trailing_zeros() as usize;
    if i < 6
        && let Ok(mut times) = SYSTEM_TIMES.lock()
        && let Some(t) = times.as_mut()
    {
        t.phases[i] += us;
    }
}

fn system_list(map: &std::collections::HashMap<(u32, u32), SysTime>, take: usize, per: f64) -> String {
    let mut top: Vec<((u32, u32), SysTime)> = map.iter().map(|(&k, &v)| (k, v)).collect();
    top.sort_by(|a, b| b.1.us.cmp(&a.1.us));
    top.iter()
        .take(take)
        .map(|((rva, phase), v)| format!("+{rva:#x}/{phase} {:.2} ms x{:.1} (most {:.1})", v.us as f64 / 1e3 / per, v.n as f64 / per, v.most as f64 / 1e3))
        .collect::<Vec<_>>()
        .join(", ")
}

fn system_times_tick(tick_us: u64) {
    let Ok(mut times) = SYSTEM_TIMES.lock() else { return };
    let Some(t) = times.as_mut() else { return };
    let ms = |us: &u64| format!("{:.1}", *us as f64 / 1e3);
    if tick_us >= t.long_us && t.lines < 400 {
        t.lines += 1;
        tracing::info!(
            "system times: long tick {:.1} ms; phases 1/2/4/8/16/32 {} ms; systems (summed over threads): {}",
            tick_us as f64 / 1e3,
            t.phases.iter().map(ms).collect::<Vec<_>>().join("/"),
            system_list(&t.tick, 10, 1.0)
        );
    } else {
        let tick = std::mem::take(&mut t.tick);
        for (k, v) in tick {
            let e = t.minute.entry(k).or_default();
            e.us += v.us;
            e.n += v.n;
            e.most = e.most.max(v.most);
        }
        for i in 0..6 {
            t.minute_phases[i] += t.phases[i];
        }
        t.minute_ticks += 1;
    }
    t.tick.clear();
    t.phases = [0; 6];
    if t.since.elapsed() >= std::time::Duration::from_secs(60) && t.minute_ticks > 0 {
        let per = t.minute_ticks as f64;
        tracing::info!(
            "system times: {} ordinary ticks of the last minute, a tick on average: phases 1/2/4/8/16/32 {} ms; systems: {}",
            t.minute_ticks,
            t.minute_phases.iter().map(|us| format!("{:.2}", *us as f64 / 1e3 / per)).collect::<Vec<_>>().join("/"),
            system_list(&t.minute, 15, per)
        );
        t.minute.clear();
        t.minute_phases = [0; 6];
        t.minute_ticks = 0;
        t.since = std::time::Instant::now();
    }
}

fn system_times(base: usize) {
    if !std::env::var("LARP_SYSTEM_TIMES").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    SYSTEM_BASE.store(base, Ordering::Relaxed);
    // (start, end, first bytes) in title 1.0.2.1: push rsi; push rdi; push rbx; sub rsp, 20h | push r15..r12.
    const JOB: (usize, usize, [u8; 8]) = (0x162_B2A0, 0x162_B313, [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48]);
    const PHASE: (usize, usize, [u8; 8]) = (0x222_5870, 0x222_5CB6, [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54]);
    for (rva, _, entry) in [JOB, PHASE] {
        // SAFETY: the mapped image's code at `base`.
        let bytes = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, 8) };
        if bytes != entry {
            tracing::warn!("hook: system times not placed: title+{rva:#x} is not the expected code (another build)");
            return;
        }
    }
    let places = [
        (JOB, system_job as *const () as usize, &SYSTEM_JOB),
        (PHASE, system_phase as *const () as usize, &SYSTEM_PHASE),
    ];
    for ((rva, end, _), hook, original) in places {
        // SAFETY: whole functions of this build (their first bytes compared above), mapped at
        // `base`; no title code runs yet.
        if let Err(e) = unsafe { larp_loader::detour_found(base + rva, base + end, hook, original) } {
            tracing::warn!("hook: system times: title+{rva:#x} not placed: {e}");
            return;
        }
    }
    let long_ms = std::env::var("LARP_LONG_FRAME_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(35);
    *SYSTEM_TIMES.lock().unwrap_or_else(|e| e.into_inner()) = Some(SysTimes {
        tick: std::collections::HashMap::new(),
        phases: [0; 6],
        minute: std::collections::HashMap::new(),
        minute_phases: [0; 6],
        minute_ticks: 0,
        since: std::time::Instant::now(),
        long_us: long_ms * 1000,
        lines: 0,
    });
    SYSTEM_TIMES_ON.store(true, Ordering::Relaxed);
    tracing::info!("hook: system times (LARP_SYSTEM_TIMES=1): the title's systems timed, ticks of {long_ms} ms or more logged");
}

/// The game clock's most step a frame. The title's timer sets
/// (`fwTimeSet` update at title+0x2226040, every set: game, camera, the
/// unpaused ones) take the frame's real time between a least step (made
/// from the frame-rate cap) and a most step of a fifteenth of a second
/// (the constant at title+0x6159EC0): a frame longer than that moves the
/// game by a fifteenth only, so below 15 frames a second the game runs in
/// slow motion (a tester's 8 GB laptop at 10-20 fps, 12-09). The most step
/// is read from a tenth of a second instead (the constant at title+0x5FC7020),
/// by the one instruction that loads it (`vmovss xmm3, [rip+..]` at
/// title+0x2226045): the game keeps real time down to 10 frames a second.
/// `LARP_CLOCK_MOST_STEP=0` keeps the title's.
fn game_clock_most_step(base: usize) {
    if std::env::var("LARP_CLOCK_MOST_STEP").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("hook: the game clock's most step is the title's, a fifteenth of a second (LARP_CLOCK_MOST_STEP=0)");
        return;
    }
    const AT: usize = 0x222_6045;
    let disp = |target: usize| ((target as i64 - (AT + 8) as i64) as i32).to_le_bytes();
    let code = |target: usize| {
        let mut c = [0xC5, 0xFA, 0x10, 0x1D, 0, 0, 0, 0];
        c[4..].copy_from_slice(&disp(target));
        c
    };
    // SAFETY: the bytes at the site are compared before the write (another
    // build leaves them as they are); both constants are in the image's
    // read-only data; the timer has not run yet.
    match unsafe { larp_loader::patch(base + AT, &code(0x615_9EC0), &code(0x5FC_7020)) } {
        Ok(()) => tracing::info!("hook: the game clock's most step is a tenth of a second (the title's: a fifteenth): real time kept down to 10 fps (LARP_CLOCK_MOST_STEP=0: the title's)"),
        Err(e) => tracing::warn!("hook: the game clock's most step not patched: {e}"),
    }
}

/// The budget of the block the title's back buffers are carved from, sized
/// for this run's final output. `tex_backbuffers_create_q`
/// (title+0x247AD10; once, from the render thread's device init) selects a
/// stock budget by console class (Series S `0x5200000`, Series X `0x4000000`)
/// and hands it to an allocation hook, which takes one block of that size and
/// carves every back buffer from it; the title then breaks at `+0x247AF2D`
/// unless `0 <= budget - used <= 0x1FFFFF` (under 2 MiB left). So the budget
/// must match the final output rounded up to 2 MiB, never too small and never
/// 2 MiB or more too large.
///
/// The use here: at `3840x2160` (`larp_hle::settings` `ui_layout` turns the UI
/// plane off), two 4K back buffers (`0x3FC0000` -> `0x4000000`); at any other
/// output (`ui_layout` turns the 4K UI plane on), two 4K UI buffers plus two
/// output buffers (`1920x1080` `0x5200000`, `2560x1440` `0x5E00000`,
/// `1664x936` `0x4E00000`, `1280x720` `0x4800000`), using this layer's RGBA8
/// footprint (`larp_gpu` `resource.rs` `footprint`: 64 KiB tiles of 128x128).
///
/// Always deferred to `larp_hle::settings::on_output` (the title's first
/// settings apply, which comes after `dlss` init and before the device is
/// made): patching eagerly from `LARP_RESOLUTION` before `dlss` init broke
/// Series X (and Series S) when neither DLSS nor FSR answered and `applying`
/// kept the console's own output size while the budget had already been
/// patched to the requested size.
// shortcut: two buffers a set (the title makes three with triple buffering
// on) of four bytes a pixel, at the size asked for (the title takes the
// nearest of its listed modes).
fn backbuffer_budget(c: &larp_game::hooks::Capacities, base: usize) {
    let sites = c.backbuffer_budget;
    larp_hle::settings::on_output(move |w, h| patch_backbuffer_budget(&sites, base, w, h));
}

/// Byte footprint of the title's back-buffer set for a `w` x `h` output, matching
/// `larp_hle::settings` `ui_layout` (UI plane off at `3840x2160`, on at `3840x2160`
/// for every other output).
fn backbuffer_used_bytes(w: u32, h: u32) -> Option<u64> {
    if w == 0 || h == 0 {
        return None;
    }
    let surface = |w: u32, h: u32| u64::from(w.div_ceil(128)) * u64::from(h.div_ceil(128)) * 0x10000;
    Some(if (w, h) == (3840, 2160) {
        2 * surface(3840, 2160)
    } else {
        2 * surface(3840, 2160) + 2 * surface(w, h)
    })
}

/// The budget for a `w` x `h` output (rounded up to 2 MiB so `budget - used < 2 MiB`),
/// or `None` for invalid sizes.
fn backbuffer_budget_for(w: u32, h: u32) -> Option<u32> {
    u32::try_from(backbuffer_used_bytes(w, h)?.next_multiple_of(0x20_0000)).ok()
}

/// Whether `sites` (`[Series S, Series X]`) needs patching for `console` at `w` x `h`:
/// `None` when the active console's stock immediate already equals the needed budget.
fn backbuffer_budget_target(
    console: larp_hle::console::Console,
    sites: &[(usize, u8, u32); 2],
    w: u32,
    h: u32,
) -> Option<u32> {
    let size = backbuffer_budget_for(w, h)?;
    let active_stock = match console {
        larp_hle::console::Console::SeriesS => sites[0].2,
        larp_hle::console::Console::SeriesX => sites[1].2,
    };
    (active_stock != size).then_some(size)
}

/// The back-buffer block's budget patched for a `w` x `h` output, once a run.
fn patch_backbuffer_budget(sites: &[(usize, u8, u32); 2], base: usize, w: u32, h: u32) {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let console = larp_hle::console::current();
    // Ultrawide: the picture's two buffers and the UI plane's at its own size (the title's
    // 2 MiB check of the block is patched out with it).
    let wide = crate::ultrawide::target().filter(|t| t.output == (w, h));
    let wanted = match wide {
        Some(t) => larp_ultrawide::backbuffer_bytes(t.output, t.ui),
        None => backbuffer_budget_target(console, sites, w, h),
    };
    let Some(size) = wanted else {
        if let Some(stock) = backbuffer_budget_for(w, h) {
            tracing::info!(
                "hook: back-buffer block kept at stock {stock:#x} bytes for a {w}x{h} output ({})",
                console.name()
            );
        }
        return;
    };
    if DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut patched = 0;
    let mut needed = 0;
    for &(rva, opcode, stock) in sites {
        if stock == size {
            continue;
        }
        needed += 1;
        let code = |n: u32| {
            let mut code = [opcode; 5];
            code[1..].copy_from_slice(&n.to_le_bytes());
            code
        };
        // SAFETY: the table is for this exact image, mapped at `base`; the
        // stock bytes are compared before the write; the back buffers'
        // creation, the only code that runs these, has not run yet.
        match unsafe { larp_loader::patch(base + rva, &code(stock), &code(size)) } {
            Ok(()) => patched += 1,
            Err(e) => tracing::warn!("hook: back-buffer budget at title+{rva:#x} not patched: {e}"),
        }
    }
    let ui = match wide {
        Some(t) => format!("ultrawide, the UI plane at {}x{}", t.ui.0, t.ui.1),
        None if (w, h) == (3840, 2160) => "UI plane off".to_owned(),
        None => "the UI plane at 4K".to_owned(),
    };
    tracing::info!("hook: back-buffer block of {size:#x} bytes for a {w}x{h} output ({ui}), {patched} of {needed} budgets patched");
}

/// The title's functions as they were, for the detours below, and where
/// its globals for the pager's windows are.
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static RELEASE_MAP: AtomicUsize = AtomicUsize::new(0);
static VERTEX_FILLS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WINDOW_GLOBALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// The pager's windows as the title's globals hold them now.
fn pager_windows() -> larp_hle::streamed::Windows {
    // SAFETY: the title's globals, eight bytes each, in its mapped image
    // (their addresses were stored before any detour could run).
    let read = |i: usize| unsafe { (WINDOW_GLOBALS[i].load(Ordering::Relaxed) as *const usize).read_volatile() };
    larp_hle::streamed::Windows { cpu: read(0), size: read(1), gpu: read(2) }
}

/// The physical chunks of a resource map as the title lays it out: counts
/// of virtual and physical chunks at +0 and +1, chunks of 24 bytes
/// `{source, destination, size}` from +16, the physical ones after the
/// virtual ones; (destination, size) of each.
///
/// # Safety
/// `map` is a resource map the title passed to one of its functions, alive
/// for the call.
unsafe fn physical_chunks(map: *const u8) -> Vec<(usize, usize)> {
    // SAFETY: by the contract, the header and the chunks it counts.
    unsafe {
        let (virtuals, physicals) = (usize::from(map.read()), usize::from(map.add(1).read()));
        (virtuals..virtuals + physicals)
            .map(|i| {
                let chunk = map.add(16 + 24 * i).cast::<u64>();
                (chunk.add(1).read_unaligned() as usize, chunk.add(2).read_unaligned() as usize)
            })
            .collect()
    }
}

/// In place of `xmem_pager_writeback_ranges_if_unaliased_q(map)`, with the
/// layer's allocator in the pager's place (`larp_gpu::pager`): the map's
/// physical chunks are final. The title's function does nothing else on a
/// console with a GPU, and with the pager's windows one it writes the
/// chunks' cache lines back, which is the console's concern and not the
/// host's. It has no result (what it leaves in the register is the window's
/// address or its loop's counter).
extern "system" fn chunks_placed(map: *const u8) {
    // SAFETY: the map the title passed, alive for this call.
    let chunks = unsafe { physical_chunks(map) };
    larp_hle::streamed::placed(pager_windows(), &chunks);
}

/// In place of `xmem_stream_free_single_chunk_q(address, size,
/// is_physical)`: a physical chunk stops being final, then the function
/// gives it back (from then on it can be handed out again).
extern "system" fn chunk_released(address: u64, size: u64, is_physical: u64) -> u64 {
    // SAFETY: as above, three arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(RELEASE.load(Ordering::Acquire)) };
    // A byte, in the low byte of its register.
    if is_physical & 0xff != 0 {
        larp_hle::streamed::released(
            pager_windows(),
            address as usize,
            size as usize,
            larp_hle::streamed::Release::Chunk,
        );
    }
    original(address, size, is_physical)
}

/// In place of `xmem_resource_map_release_q(manager, map)`: the map's
/// physical chunks that go back other than through
/// `xmem_stream_free_single_chunk_q` (under 0x801 bytes, to the tiny slab;
/// all of a map with a page count at +2) stop being final, then the
/// function releases the map.
extern "system" fn map_released(manager: usize, map: *const u8) -> u64 {
    // SAFETY: as above, two arguments.
    let original: extern "system" fn(usize, *const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_MAP.load(Ordering::Acquire)) };
    // SAFETY: the map the title passed, alive for this call.
    let (whole, chunks) = unsafe { (map.add(2).cast::<u16>().read_unaligned() != 0, physical_chunks(map)) };
    let windows = pager_windows();
    for (address, size) in chunks {
        if address != 0 && (whole || size < 0x801) {
            larp_hle::streamed::released(windows, address, size, larp_hle::streamed::Release::InMap);
        }
    }
    original(manager, map)
}

/// In place of one of the three functions that write the vertices of a
/// vertex-buffer editor copy (`fn(owner, ...)`): the function itself, then
/// the bytes of the vertex buffer of the copy the owner now shows are final
/// (`larp_gpu::streamed::filled`). The buffer has no resource of the API
/// (bind 9: `gbuf_wants_d3d_resource` is false), so its range is read from
/// the title's buffer object.
fn vertex_copy_filled<const N: usize>(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; it takes at most four integer
    // arguments and its `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(VERTEX_FILLS[N].load(Ordering::Acquire)) };
    let result = original(owner, b, c, d);
    // SAFETY: the owner the title passed, alive for this call: its current
    // copy at +32 (null if none was made), the copy's vertex buffer object
    // at +32 (null if its creation failed), which the copy keeps alive.
    let (memory, len) = unsafe {
        let copy = (owner as *const u8).add(32).cast::<usize>().read_unaligned();
        let buffer = if copy == 0 { 0 } else { (copy as *const u8).add(32).cast::<usize>().read_unaligned() };
        if buffer == 0 {
            (0, 0)
        } else {
            let buffer = resource_at(buffer as *const u8);
            (buffer.memory, buffer.len)
        }
    };
    larp_hle::streamed::filled(pager_windows(), memory, len);
    result
}

extern "system" fn vertex_copy_filled_0(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<0>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_1(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<1>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_2(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<2>(owner, b, c, d)
}

/// Detours the streaming pager's placement and releases of chunks in the
/// image at `base`, if it is a build we have them for: what they say makes
/// physical chunks final for the host copies (`larp_gpu::streamed`).
/// Call before the title runs.
pub fn streamed_final(blake3_hex: &str, base: usize) {
    let Some(chunks) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.streamed) else {
        tracing::warn!("hook: none for this build (streamed chunks): no streamed chunk is final");
        return;
    };
    for (slot, rva) in WINDOW_GLOBALS.iter().zip([chunks.window_a, chunks.window_size, chunks.window_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    // The vertex copies' fills: without them a vertex copy's piece keeps
    // the bytes it had when it was made (`larp_gpu::pieces::filled`).
    let fills = [
        ("gbuf_vertex_copy_fill_q", vertex_copy_filled_0 as *const () as usize),
        ("gbuf_vertex_copy_fill_from_editor_q", vertex_copy_filled_1 as *const () as usize),
        ("gbuf_vertex_copy_fill_b_q", vertex_copy_filled_2 as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&chunks.vertex_copy_fills).zip(&VERTEX_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e}; vertex copies it fills keep the bytes \
                 they were made with (streamed chunks)",
                f.rva
            ),
        }
    }
    // The releases first: a placement detoured without them would leave
    // ranges final after their release.
    let detours = [
        ("xmem_stream_free_single_chunk_q", &chunks.release, chunk_released as *const () as usize, &RELEASE),
        ("xmem_resource_map_release_q", &chunks.release_map, map_released as *const () as usize, &RELEASE_MAP),
    ];
    for (name, f, hook, original) in detours {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; no streamed chunk is final \
                     (streamed chunks)",
                    f.rva
                );
                return;
            }
        }
    }
    let f = &chunks.place;
    // SAFETY: as above; the function is replaced for good (its entry is
    // compared first).
    match unsafe { larp_loader::replace(base + f.rva, f.entry, chunks_placed as *const () as usize) } {
        Ok(()) => tracing::debug!(
            "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} replaced (streamed chunks)",
            f.rva
        ),
        Err(e) => {
            tracing::warn!(
                "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} not replaced: {e}; no \
                 streamed chunk is final (streamed chunks)",
                f.rva
            );
            return;
        }
    }
}

/// Where the title keeps what the replacements of its pager read: the
/// windows' bases and size, the prereserved window and its size (offsets
/// resolved to addresses), and the functions the readback's destination
/// calls.
static PAGER_GLOBALS: std::sync::OnceLock<PagerGlobals> = std::sync::OnceLock::new();

struct PagerGlobals {
    window_a: usize,
    window_size: usize,
    window_b: usize,
    prereserved: usize,
    prereserved_size: usize,
    readback: larp_game::hooks::ReadbackCalls,
    base: usize,
}

fn pager_globals() -> &'static PagerGlobals {
    PAGER_GLOBALS.get().expect("set before the replacements are placed")
}

/// In place of `xmem_pager_init(window_size, pool_size)`: the arena of the
/// layer's allocator, of the window's size (the prereserved window's, which
/// overrides the argument as in the title's code), in the title's window's
/// address range (XMem flags 0x21: from 4 GiB to 2^40), published as both
/// windows; no pool, no pool view, no queue. Beside it, by the same call,
/// the range of the pieces' addresses (`larp_gpu::pieces`), of the
/// same size: reserved, never backed. 0 if the windows are set already, or
/// the arena cannot be reserved (said).
extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    let g = pager_globals();
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let read = |at: usize| unsafe { (at as *const u64).read_volatile() };
    if read(g.window_a) != 0 {
        return 0;
    }
    let (pre, pre_size) = (read(g.prereserved), read(g.prereserved_size));
    let size = if pre != 0 && pre_size != 0 { pre_size } else { window_size } as usize;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 4;
    let arena =
        larp_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if arena.is_null() {
        larp_hle::pager::not_reserved(size);
        return 0;
    }
    larp_hle::pager::open(arena as usize, size);
    let pieces =
        larp_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if pieces.is_null() {
        larp_hle::pieces::not_reserved(size);
    } else {
        larp_hle::pieces::open(pieces as usize, size);
    }
    // SAFETY: the title's globals, as above; no title thread reads them
    // before the init returns.
    unsafe {
        (g.window_size as *mut u64).write_volatile(size as u64);
        (g.window_b as *mut u64).write_volatile(arena as u64);
        (g.window_a as *mut u64).write_volatile(arena as u64);
    }
    1
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`.
extern "system" fn pager_alloc_map(_cmds: usize, map: *mut u8) -> u64 {
    // SAFETY: the title's resource map, alive for the call.
    u64::from(unsafe { larp_hle::pager::alloc_map(map) })
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`.
extern "system" fn pager_free_map(_cmds: usize, map: *mut u8) {
    // SAFETY: as above.
    unsafe { larp_hle::pager::free_map(map) }
}

/// In place of `xmem_pager_span_encode(address, size)`: no span of pool
/// pages, so every read names its destination by address.
extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// In place of `xmem_readback_item_alloc_dest_q(item)` (0x1409799E0, read
/// in its disassembly): it sizes the item and says where the CPU reads the
/// texture, as the title's does with three differences. The copy into a
/// block of the general heap is made whenever `tex_readback_copy_wanted_q`
/// says so (the title's test that window A is not window B is gone: the
/// card's memory is apart from the processor's here, always); the
/// texture's address is taken as it is (the title moves one in window B
/// into window A; the allocator's arena is both windows); and an item over
/// a texture the card writes reads a block of the layer's (below).
///
/// The item (`rage_tex_readback_item`): +8 its descriptor (width +8, height
/// +0xA, depth +0xC, dimension +0xE, format +0xF), +0x18 the CPU's source,
/// +0x24 the size, +0x30 the texture, +0x38 the getter, +0x40 the mip
/// (eight bytes copied), +0x48 the kind, +0x50 the copy's destination,
/// +0x58 the row pitch. The texture (`rage_gpu_resource`): +8 the count,
/// +0xC the stride (low 12 bits), +0xE the bind flags, +0x10 the memory
/// flags, +0x18 the memory, +0x20 the resource, +0x30 the attribute list,
/// +0x38 its descriptor, whose byte +0xC (+0x44) holds the flags.
extern "system" fn readback_dest(item: *mut u8) -> u64 {
    let g = pager_globals();
    let calls = &g.readback;
    let at = |rva: usize| g.base + rva;
    // SAFETY: the title's functions at their offsets in this build, with
    // the signatures read in their disassembly.
    let (substitute, blocks, bits, getter, set_getter, copy_wanted, new16, plain_size) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.substitute)),
            std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(at(calls.blocks)),
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.bits)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(at(calls.getter)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(at(calls.set_getter)),
            std::mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(at(calls.copy_wanted)),
            std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(at(calls.new16)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(at(calls.plain_size)),
        )
    };
    // SAFETY: the item the title passed and its texture, alive for the call,
    // at the offsets above.
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        // Block-compressed formats (BC1 to BC5, BC6H and BC7, and 121 to 124):
        // a row of blocks is four rows of pixels.
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = blocks(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        // Bits times width, in bytes (per row of blocks for a compressed
        // format), on 256 bytes, at least 256.
        let row = (bits(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF) & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth =
            if item.add(0xE).read() == 3 { u32::from(item.add(0xC).cast::<u16>().read_unaligned()) } else { 1 };
        item.add(0x24).cast::<u32>().write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);
        // A texture the card writes: the console's reader read its memory
        // in place, through a layout of the texture's. Here the item reads
        // a block of the layer's holding the item's level, rows in order at
        // the item's pitch (`crate::copyback::item_block`), through the
        // layout of the item's description (its level the first) in the
        // plain layout: swizzle mode (byte 8) 0 and flags byte 0xC without
        // 0x10, which would force a tiled mode (`tex_desc_to_d3d_desc`).
        let resource = texture.add(0x20).cast::<usize>().read_unaligned();
        if crate::copyback::card_written(resource) {
            let mut block = [0u64; 4];
            let b = block.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(item.add(8).cast_const(), b, 14);
            b.add(8).write(0);
            b.add(0xC).write(b.add(0xC).read() & !0x10);
            b.add(0xE).write(texture.add(0x10).read() & 3);
            b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
            b.add(0x1C).write(item.add(0x48).read());
            let layout = getter(b);
            set_getter(item, layout);
            return crate::copyback::item_block(item as usize, resource, layout);
        }
        // The getter's block: the texture's descriptor (its first 14
        // bytes), the memory flags' low two bits, the item's mip (eight
        // bytes), the bind flags, the kind. The title leaves byte 15 and
        // the last three as its stack held them; here they are 0.
        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        b.cast::<u64>().write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        b.add(6).cast::<u64>().write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x10).cast::<u64>().write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        set_getter(item, getter(b));
        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            // The resource's GPU address (its vtable's +88).
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 = std::mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF)
            .wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if copy_wanted(texture.add(0x30).cast::<usize>().read_unaligned(), texture.add(0x44).read()) != 0 {
            memory = new16(u64::from(bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if bytes != 0 { bytes } else { plain_size(item.add(8)) };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}

/// Replaces the streaming pager's entry points in the image at `base` with
/// the layer's allocator (`larp_gpu::pager`). All or none: every entry
/// is compared before the first is written. The layer serves streamed
/// memory only through the allocator, so a build with no table, or an
/// image whose entries are not the code the table names, is an error that
/// stops the run. Call before the title runs, and before
/// [`streamed_final`], which follows it.
/// `budget`: the pool budget the launch asked for in the title's place, in
/// bytes (`larp_gpu::pager`, `lower_budget`).
pub fn stream_pager(blake3_hex: &str, base: usize, budget: Option<u64>) -> Result<(), String> {
    let Some(p) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_pager) else {
        return Err("no table of the streaming pager's entry points for this build (stream pager): the layer serves \
                    streamed memory only through its allocator in the pager's place"
            .into());
    };
    let replacements = [
        ("xmem_pager_init", p.init, pager_init as *const () as usize),
        ("xmem_pager_alloc_resource_map", p.alloc_map, pager_alloc_map as *const () as usize),
        ("xmem_pager_free_resource_map", p.free_map, pager_free_map as *const () as usize),
        ("xmem_pager_span_encode", p.span_encode, pager_span_encode as *const () as usize),
        ("xmem_readback_item_alloc_dest_q", p.readback_dest, readback_dest as *const () as usize),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = replacements
        .iter()
        .find(|(_, f, _)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f, _)) = differs {
        return Err(format!(
            "{name} at title+{:#x} is not the code the table names (stream pager): the layer serves streamed memory \
             only through its allocator in the pager's place",
            f.rva
        ));
    }
    let _ = PAGER_GLOBALS.set(PagerGlobals {
        window_a: base + p.window_a,
        window_size: base + p.window_size,
        window_b: base + p.window_b,
        prereserved: base + p.prereserved,
        prereserved_size: base + p.prereserved_size,
        readback: p.readback_calls,
        base,
    });
    larp_hle::pager::install(
        larp_hle::pager::Title {
            lock: base + p.lock,
            lock_fn: base + p.lock_fn,
            unlock_fn: base + p.unlock_fn,
            used: base + p.used,
            budget: base + p.budget,
            starved: base + p.starved,
            peak: base + p.peak,
            categories: base + p.categories,
        },
        larp_hle::modules::dstorage::destination_in_flight,
        budget,
    );
    for (name, f, hook) in replacements {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, its entries compared above, and no title code runs yet.
        match unsafe { larp_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (stream pager)", f.rva),
            // With some replaced and not all, hand-outs and releases would
            // go to two allocators.
            Err(e) => panic!("{name} at title+{:#x} not replaced after its entry was compared: {e}; the pager would be \
                              half replaced", f.rva),
        }
    }
    Ok(())
}

/// The title's function that calls a render phase, as it was; the offset
/// of the phase's number in its record; and for each number the names of
/// its zone on the card's rows and of its zone on the recording thread.
static PHASE_INVOKE: AtomicUsize = AtomicUsize::new(0);
static PHASE_ID: AtomicUsize = AtomicUsize::new(0);
static PHASE_NAMES: std::sync::OnceLock<Vec<(&'static str, &'static str)>> = std::sync::OnceLock::new();

/// In place of the title's call of a render phase: the same call, with the
/// phase named to the layer for as long as it records
/// (`larp_hle::cardzones::title_records`), and a zone on this thread.
extern "system" fn phase_invoke(phase: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(PHASE_INVOKE.load(Ordering::Acquire)) };
    // SAFETY: the title's record of the phase, which it is about to read.
    let id = unsafe { ((phase + PHASE_ID.load(Ordering::Relaxed)) as *const u32).read_unaligned() };
    let names = PHASE_NAMES.get().and_then(|names| names.get(id as usize)).copied();
    let _zone = larp_tracy::Zone::named(names.map_or("title records a phase", |n| n.1));
    let before = larp_hle::cardzones::title_records(names.map(|n| n.0));
    if id == FRAME_BEGINS {
        MOVED.store(0, Ordering::Relaxed);
        study_take();
        hold_frame_begins();
    }
    if TRACE_ON.load(Ordering::Relaxed)
        && let Some(slot) = PHASE_FN.get(id as usize)
        && slot.load(Ordering::Relaxed) == 0
    {
        // SAFETY: the title's record of the phase: its function at +8.
        let f = unsafe { ((phase + 8) as *const usize).read_unaligned() };
        slot.store(f.wrapping_sub(TITLE_BASE.load(Ordering::Relaxed)), Ordering::Relaxed);
    }
    if PIN_ON.load(Ordering::Relaxed) {
        pin_recorder(id);
    }
    larp_loader::profile_thread();
    larp_gpu::pathstamps::phase_begins();
    let begun = PHASE_TIMES.get().map(|t| t.elapsed().as_nanos() as u64);
    if id == FRAME_BEGINS
        && let Some(begun) = begun
    {
        take_frame_begins(begun);
        trace_frame_begins(begun);
    }
    let stage_at = larp_gpu::longframe::stages_on().then(std::time::Instant::now);
    let result = original(phase);
    if let Some(at) = stage_at {
        larp_gpu::longframe::stage(larp_gpu::longframe::Stage::Phases, at.elapsed().as_micros() as u64);
    }
    larp_gpu::pathstamps::phase_ends();
    if let Some(begun) = begun {
        phase_timed(id, begun);
        trace_phase(id, begun);
    }
    larp_hle::cardzones::title_records(before);
    result
}

/// `LARP_RECORDER_PIN=1`: each of the title's recording threads (the
/// threads that record its parallel render phases) is pinned to a physical
/// core of its own (one logical processor of it, by
/// `GetLogicalProcessorInformationEx`), and every other thread of the
/// process (the title's job pools, render and update threads, ours, the
/// driver's) to the remaining logical processors, again every 2 s for new
/// threads: whether recorders sharing cores is what makes recording 1.6x
/// slower when they all record at once (12-10 floor report).
static PIN_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The physical cores' masks, the recorders pinned so far (thread ids).
static PIN_CORES: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
static PINNED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// On a thread's first phase: a thread whose first phase is a parallel one
/// (not the render thread's serial 62 or 64) is a recording thread and is
/// pinned to the next free core's first logical processor.
fn pin_recorder(id: u32) {
    thread_local!(static SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if SEEN.with(|s| s.replace(true)) || id == FRAME_BEGINS || id == 64 {
        return;
    }
    let Some(cores) = PIN_CORES.get() else { return };
    // SAFETY: plain query.
    let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let mut pinned = PINNED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(&core) = cores.get(pinned.len()) else { return };
    let mask = core & core.wrapping_neg();
    let ok = larp_loader::pin_me(mask);
    pinned.push(me);
    tracing::info!(thread = me, mask = format!("{mask:#x}"), ok, phase = id, "LARP_RECORDER_PIN: recording thread pinned");
}

/// Starts the pinning (`LARP_RECORDER_PIN=1`).
fn pin_start() {
    if std::env::var("LARP_RECORDER_PIN").map_or(true, |v| v.trim() != "1") {
        return;
    }
    let cores = larp_loader::core_masks();
    if cores.len() < 2 {
        tracing::warn!(cores = cores.len(), "LARP_RECORDER_PIN: the cores could not be read; nothing pinned");
        return;
    }
    tracing::info!(cores = ?cores.iter().map(|m| format!("{m:#x}")).collect::<Vec<_>>(), "LARP_RECORDER_PIN: physical cores");
    let _ = PIN_CORES.set(cores);
    PIN_ON.store(true, Ordering::Relaxed);
    let _ = std::thread::Builder::new().name("larp-recorder-pin".into()).spawn(|| {
        let mut last = (usize::MAX, 0usize);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let Some(cores) = PIN_CORES.get() else { return };
            let pinned = PINNED.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let all: usize = cores.iter().fold(0, |a, m| a | m);
            let theirs: usize = cores.iter().take(pinned.len()).fold(0, |a, m| a | (m & m.wrapping_neg()));
            let rest = all & !theirs;
            if rest == 0 {
                continue;
            }
            let n = larp_loader::pin_others(&pinned, rest);
            if (rest, n) != last {
                last = (rest, n);
                tracing::info!(recorders = pinned.len(), rest = format!("{rest:#x}"), others = n, "LARP_RECORDER_PIN: other threads pinned to the rest");
            }
        }
    });
}

/// `LARP_PHASE_TRACE=1`: one frame every 5 s (`LARP_PHASE_TRACE_MS`), each
/// phase the title records in it, with the thread that recorded it and its
/// start and end (µs after the frame's first phase): which phases run one
/// after another on one thread and which in parallel, where the threads
/// wait, and which thread ends the frame. With `LARP_PHASE_READY` the line
/// names the take's state the frame ran in.
static TRACE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How often a frame is traced (ns; `LARP_PHASE_TRACE_MS`, default 5000).
static TRACE_EVERY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(5_000_000_000);
/// The take's state (an index into `TAKE_AB`'s states) of the traced frame.
static TRACE_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Per phase number, its function as an offset in the title's image (the
/// trace's last line names them), and the image's base.
static PHASE_FN: [AtomicUsize; 256] = [const { AtomicUsize::new(0) }; 256];
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
/// Whether a frame is being traced, and when the last one began (ns).
static TRACING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TRACE_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The traced frame's phases: (phase, thread, begun ns, ended ns).
static TRACE: std::sync::Mutex<Vec<(u32, u32, u64, u64)>> = std::sync::Mutex::new(Vec::new());

fn trace_frame_begins(now: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !TRACE_ON.load(Relaxed) {
        return;
    }
    if TRACING.swap(false, Relaxed) {
        let rows = std::mem::take(&mut *TRACE.lock().unwrap_or_else(|e| e.into_inner()));
        let from = TRACE_AT.load(Relaxed);
        tracing::info!("{}", trace_text(&rows, from, now, take_state_name(TRACE_STATE.load(Relaxed))));
    }
    if now.saturating_sub(TRACE_AT.load(Relaxed)) > TRACE_EVERY.load(Relaxed) {
        TRACE_AT.store(now, Relaxed);
        TRACE_STATE.store(TAKE_INDEX.load(Relaxed), Relaxed);
        TRACING.store(true, Relaxed);
    }
}

fn trace_phase(id: u32, begun: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !TRACING.load(Relaxed) {
        return;
    }
    let ended = PHASE_TIMES.get().map_or(begun, |t| t.elapsed().as_nanos() as u64);
    // SAFETY: plain query.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    TRACE.lock().unwrap_or_else(|e| e.into_inner()).push((id, thread, begun, ended));
}

/// The traced frame as text: per thread (the one with the most phases
/// first) its phases as `id@start+took` in µs after `from`, its busy µs and
/// last end; `to` is the next frame's first phase; `state` the take's state
/// the frame ran in, if `LARP_PHASE_READY` names one (else empty).
fn trace_text(rows: &[(u32, u32, u64, u64)], from: u64, to: u64, state: &str) -> String {
    let mut threads: Vec<u32> = rows.iter().map(|r| r.1).collect();
    threads.sort_unstable();
    threads.dedup();
    let us = |ns: u64| (ns.saturating_sub(from) / 1000) as i64;
    let mut lines: Vec<(usize, String)> = threads
        .iter()
        .map(|&t| {
            let mut mine: Vec<_> = rows.iter().filter(|r| r.1 == t).collect();
            mine.sort_by_key(|r| r.2);
            let busy: u64 = mine.iter().map(|r| r.3.saturating_sub(r.2)).sum::<u64>() / 1000;
            let last = mine.iter().map(|r| us(r.3)).max().unwrap_or(0);
            let list: Vec<String> =
                mine.iter().map(|r| format!("{}@{}+{}", r.0, us(r.2), r.3.saturating_sub(r.2) / 1000)).collect();
            (mine.len(), format!("thread {t} ({} phases, busy {busy} us, last end {last} us): {}", mine.len(), list.join(" ")))
        })
        .collect();
    lines.sort_by_key(|l| std::cmp::Reverse(l.0));
    let mut ids: Vec<u32> = rows.iter().map(|r| r.0).collect();
    ids.sort_unstable();
    ids.dedup();
    let fns: Vec<String> = ids
        .iter()
        .map(|&i| format!("{i}=+{:#x}", PHASE_FN.get(i as usize).map_or(0, |f| f.load(std::sync::atomic::Ordering::Relaxed))))
        .collect();
    let state = if state.is_empty() { String::new() } else { format!(", take state {state}") };
    format!(
        "phase timeline (LARP_PHASE_TRACE), frame of {} us, {} phases on {} threads{state} | {} | functions: {}",
        to.saturating_sub(from) / 1000,
        rows.len(),
        threads.len(),
        lines.into_iter().map(|l| l.1).collect::<Vec<_>>().join(" | "),
        fns.join(" ")
    )
}

/// The clock the phases' times are taken on, once they are
/// (`LARP_PHASE_ORDER`, `LARP_PHASE_TIMES`); with `LARP_PHASE_TIMES=1`, per
/// phase number its calls, its ns recording, its longest ns and the sum of
/// its starts' ns after the frame's first phase began.
static PHASE_TIMES: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static PHASE_LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PHASE_STATS: [[std::sync::atomic::AtomicU64; 4]; 256] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 4] }; 256];
/// The frame's first phase's start (ns), the frames counted, the last line's ns.
static PHASE_FRAME: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
/// The phase that begins the frame's draws.
const FRAME_BEGINS: u32 = 62;
/// Per phase number, the µs a call of it records, as an average that
/// follows the last eight calls or so.
static PHASE_COST: [std::sync::atomic::AtomicU32; 256] = [const { std::sync::atomic::AtomicU32::new(0) }; 256];

fn phase_timed(id: u32, begun: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(clock) = PHASE_TIMES.get() else { return };
    let ended = clock.elapsed().as_nanos() as u64;
    let took = ended.saturating_sub(begun);
    take_phase_ended(ended);
    if let Some(cost) = PHASE_COST.get(id as usize) {
        let us = (took / 1000).min(u64::from(u32::MAX / 8)) as u32;
        let old = cost.load(Relaxed);
        cost.store(if old == 0 { us } else { (old * 7 + us) / 8 }, Relaxed);
    }
    if !PHASE_LOG.load(Relaxed) {
        return;
    }
    if id == FRAME_BEGINS {
        PHASE_FRAME[0].store(begun, Relaxed);
        let frames = PHASE_FRAME[1].fetch_add(1, Relaxed) + 1;
        if begun.saturating_sub(PHASE_FRAME[2].load(Relaxed)) > 5_000_000_000 {
            PHASE_FRAME[2].store(begun, Relaxed);
            PHASE_FRAME[1].store(0, Relaxed);
            phase_line(frames);
        }
    }
    let Some(s) = PHASE_STATS.get(id as usize) else { return };
    s[0].fetch_add(1, Relaxed);
    s[1].fetch_add(took, Relaxed);
    s[2].fetch_max(took, Relaxed);
    s[3].fetch_add(begun.saturating_sub(PHASE_FRAME[0].load(Relaxed)), Relaxed);
}

/// The phases' times since the line before, the heaviest first
/// (`LARP_PHASE_TIMES=1`).
fn phase_line(frames: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let f = frames.max(1) as f64;
    let mut rows: Vec<(usize, [u64; 4])> = PHASE_STATS
        .iter()
        .enumerate()
        .map(|(id, s)| (id, s.each_ref().map(|a| a.swap(0, Relaxed))))
        .filter(|r| r.1[0] > 0)
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1[1]));
    let text: Vec<String> = rows
        .iter()
        .take(16)
        .map(|(id, [n, ns, most, at])| {
            let name = PHASE_NAMES.get().and_then(|v| v.get(*id)).map_or("?", |v| v.0);
            format!(
                "{name} {:.2} ms ({:.1} calls, the longest {:.2}, begun {:.1} ms after the frame's first)",
                *ns as f64 / 1e6 / f,
                *n as f64 / f,
                *most as f64 / 1e6,
                *at as f64 / 1e6 / *n as f64
            )
        })
        .collect();
    tracing::info!(
        moved = MOVED_TOTAL.swap(0, Relaxed),
        ahead_of_closed = AHEAD_TOTAL.swap(0, Relaxed),
        "render phases recorded, per frame over {frames} frames, the heaviest 16 (LARP_PHASE_TIMES): {}",
        text.join("; ")
    );
}

/// The lock function the recording threads' take of a job called, and the
/// queue's ring, last index taken and count, in the image.
static TAKE_LOCK: AtomicUsize = AtomicUsize::new(0);
static PHASE_QUEUE: std::sync::OnceLock<(usize, usize, usize)> = std::sync::OnceLock::new();
/// A job that records for this long (µs) or longer is taken before the
/// lighter ones queued ahead of it (`LARP_PHASE_ORDER_US`; default 8000, the
/// value port-gellhorn measured with on its PC).
static HEAVY_US: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(8000);
/// 12-17 (cpupath agent, idle=all and real street stop at night, 1280x720
/// render one third, tester profile): with the default bar, two moves a
/// frame take phase 11 (+0x1258ad0, 4-5 ms; taken in the run's order at
/// 9-10.5 ms, it ended the recording in nearly every traced frame) early
/// too: idle frame -0.75 ms owner PC, -0.55 second bench, -0.9 owner PC on
/// 8 threads; with `LARP_JOB_PRIORITY=1` real street 16.54 -> 15.55 (owner
/// PC), 15.03 -> 14.64 (second bench). Three moves measured no better.
/// The most jobs moved to the front a frame (`LARP_PHASE_ORDER_MOVES`, 1 to
/// 4; default 2, port-gellhorn's). Never without a limit: a phase job can
/// wait inside for the work of a job queued before it (title +0x527b80
/// waits on per-object gates), so the threads that take in the run's
/// order must stay the most; with every take moved (12-10 fl-lpt) all
/// recording threads waited on jobs still queued and the title's own
/// watchdog ended the game ("GPU Loc Sig", title +0x23cf683).
static MOST_MOVES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(2);
/// Study words of a bench stop (`flag=moves2`, `flag=heavy3000`): the
/// most jobs moved a frame and the bar, for this stop only, so one start
/// compares them; the run's own values when no word is there. Read at
/// each frame's first phase.
fn study_take() {
    use std::sync::atomic::Ordering::Relaxed;
    static BASE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    let &(moves, heavy) = BASE.get_or_init(|| (MOST_MOVES.load(Relaxed), HEAVY_US.load(Relaxed)));
    let word = |p: &str| larp_gpu::perfprobe::word_num(p).and_then(|n| u32::try_from(n).ok());
    MOST_MOVES.store(word("moves").map_or(moves, |n| n.min(8)), Relaxed);
    HEAVY_US.store(word("heavy").map_or(heavy, |n| n.clamp(500, 20_000)), Relaxed);
}

/// Jobs moved to the front since the frame's first phase began, and in all
/// since the last phase line.
static MOVED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static MOVED_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// In place of the lock call before a recording thread takes the next
/// phase job: the lock, then, with the queue under it, the take's state
/// (`TAKE_STATE`): `ORDER` (`LARP_PHASE_ORDER=1`) moves the heaviest queued
/// job of the run whose gate is open to the front ([`heaviest_first`]), two
/// a frame: the lists are sent in the run's order, so the light jobs that
/// come first are kept flowing to the sender on the other threads
/// (port-gellhorn: with every heavy one first, the sender waited for them
/// and sent the frame's lists late; four a frame measured no better than
/// none). `READY` (`LARP_PHASE_READY`, TT1): when the next job's gate is
/// closed, the first job of the run whose gate is open goes first
/// ([`ready_first`]), so the thread records it instead of parking on the
/// gate. Both move a job ahead of a closed one only within the bound
/// ([`may_pass`]); past it the take is the title's own.
extern "system" fn take_locked(lock: usize) -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    // SAFETY: the function the call named, as `render_phases` read it.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(TAKE_LOCK.load(Ordering::Acquire)) };
    if HOLD_OPEN.load(Ordering::Acquire) {
        hold_for_the_long_one();
    }
    let result = original(lock);
    let Some(&(ring, read, count)) = PHASE_QUEUE.get() else { return result };
    // This thread is back for its next job: a job it took ahead of a closed
    // one has ended. Everything below runs under the queue's lock.
    if AHEAD_MINE.with(|m| m.replace(false)) {
        AHEAD_OUT.fetch_sub(1, Relaxed);
    }
    if !RECORDER_SEEN.with(|s| s.replace(true)) {
        RECORDERS.fetch_add(1, Relaxed);
    }
    let state = TAKE_STATE.load(Relaxed);
    if state == 0 {
        PASSED.store(0, Relaxed);
        return result;
    }
    let ring = ring as *mut usize;
    // SAFETY: the title's queue, under its lock, just taken.
    let (read, count) = unsafe { ((read as *const i32).read(), (count as *const i32).read()) };
    // SAFETY: as above; a queued job names its phase entry at +0.
    let closed = unsafe { head_if_closed(ring, read, count) };
    let may = closed.is_some_and(may_pass);
    let mut ahead = false;
    if state & ORDER != 0
        && MOVED.load(Relaxed) < MOST_MOVES.load(Relaxed)
        && (closed.is_none() || may)
        // SAFETY: as above.
        && unsafe { heaviest_first(ring, read, count) }
    {
        MOVED.fetch_add(1, Relaxed);
        MOVED_TOTAL.fetch_add(1, Relaxed);
        ahead = closed.is_some();
    }
    if HOLD.load(Relaxed) {
        // SAFETY: as above.
        unsafe { hold_learns(ring, read, count) };
    }
    let Some(head) = closed else {
        PASSED.store(0, Relaxed);
        return result;
    };
    if !ahead && state & READY != 0 && may {
        // SAFETY: as above.
        ahead = unsafe { ready_first(ring, read, count) };
    }
    let book = &SEGMENT;
    if ahead {
        AHEAD_OUT.fetch_add(1, Relaxed);
        AHEAD_MINE.with(|m| m.set(true));
        if PASSED.load(Relaxed) != head {
            PASSED.store(head, Relaxed);
            PASSED_TIMES.store(0, Relaxed);
        }
        PASSED_TIMES.fetch_add(1, Relaxed);
        AHEAD_TOTAL.fetch_add(1, Relaxed);
        book[0].fetch_add(1, Relaxed);
    } else {
        // The closed job is taken now, as the title would: with no job of
        // the run open, or at the bound.
        PASSED.store(0, Relaxed);
        if state & READY != 0 {
            book[if may { 2 } else { 1 }].fetch_add(1, Relaxed);
        }
    }
    result
}

/// `LARP_TAKE_HOLD=1` (off by default; the word `hold1` / `nohold1` of a bench
/// stop): the recording threads' first takes of a frame wait until the
/// frame's longest job, phase 1, is in the queue. The render thread hands the
/// jobs out one by one, each push waking a thread that then takes the
/// queue's lock from it, and phase 1 comes about ninth: it began 0.15 to
/// 0.17 ms after the first push while the threads fought for the lock, and it
/// ends last in 86 to 91 % of frames, so the frame waits for that start
/// (big-1223 headstart, 12-23). Held, the pushes run without the fight and
/// the first take finds phase 1, which [`heaviest_first`] puts in front.
/// The wait has an end ([`HOLD_MOST`]): the title may wait in the middle of
/// the run for the jobs before it.
static HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether the frame's hold still stands: set as phase 62 begins (the render
/// thread records it alone, before the first push), cleared by the first
/// thread that finds phase 1 queued or has waited long enough.
static HOLD_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The queue's last written index as the frame began.
static HOLD_FROM: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// The pushes until phase 1 is in, as the frame before had them; 0: not known.
static HOLD_NEED: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// The first takes' waits: frames, ns, and those that ended at [`HOLD_MOST`].
static HOLD_STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
/// The longest a first take waits.
const HOLD_MOST: std::time::Duration = std::time::Duration::from_micros(60);
/// The phase waited for: the lighting.
const LIGHTING: u32 = 1;
/// The title's job records, 48 bytes each, behind the ring of 128 pointers,
/// its lock, indices and semaphore; a job's place in the run is its record's.
const JOB_RECORDS: usize = 0x430;
const JOB_RECORD: usize = 48;

/// The queue's last written index: two 32-bit words before the count.
fn queue_written() -> Option<i32> {
    let &(_, _, count) = PHASE_QUEUE.get()?;
    // SAFETY: the title's queue in its image; an aligned word others write.
    Some(unsafe { ((count - 8) as *const i32).read_volatile() })
}

fn hold_frame_begins() {
    use std::sync::atomic::Ordering::Relaxed;
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| std::env::var("LARP_TAKE_HOLD").is_ok_and(|v| v.trim() == "1"));
    let on = (asked || larp_gpu::perfprobe::word_num("hold").is_some()) && larp_gpu::perfprobe::word_num("nohold").is_none();
    HOLD.store(on, Relaxed);
    let from = queue_written();
    if let Some(from) = from.filter(|_| on && HOLD_NEED.load(Relaxed) > 0) {
        HOLD_FROM.store(from, Relaxed);
        HOLD_OPEN.store(true, Ordering::Release);
    }
    if on && HOLD_STATS[0].load(Relaxed) == 3000 {
        let [frames, ns, late] = HOLD_STATS.each_ref().map(|a| a.swap(0, Relaxed));
        tracing::info!(
            "take hold: over {frames} frames the first take waited {:.1} us on average for the lighting job, number {} of the run; {late} \
             waits ended at the limit",
            ns as f64 / 1e3 / frames as f64,
            HOLD_NEED.load(Relaxed)
        );
    }
}

/// Pushes since index `from` of a ring of 128 written up to `written`.
fn pushes_since(from: i32, written: i32) -> i32 {
    (written - from).rem_euclid(128)
}

fn hold_for_the_long_one() {
    use std::sync::atomic::Ordering::Relaxed;
    let (from, need) = (HOLD_FROM.load(Relaxed), HOLD_NEED.load(Relaxed));
    let begun = std::time::Instant::now();
    while HOLD_OPEN.load(Ordering::Acquire) {
        let there = queue_written().is_none_or(|w| pushes_since(from, w) >= need);
        let waited = begun.elapsed();
        if there || waited >= HOLD_MOST {
            if HOLD_OPEN.swap(false, Ordering::AcqRel) {
                HOLD_STATS[0].fetch_add(1, Relaxed);
                HOLD_STATS[1].fetch_add(waited.as_nanos() as u64, Relaxed);
                HOLD_STATS[2].fetch_add(u64::from(!there), Relaxed);
            }
            return;
        }
        std::hint::spin_loop();
    }
}

/// The place in its run of the job whose record lies at `job`, of the queue
/// whose ring lies at `ring`; `None` if it is not one of the 128 records.
fn job_place(ring: usize, job: usize) -> Option<i32> {
    let at = job.checked_sub(ring + JOB_RECORDS)?;
    (at % JOB_RECORD == 0 && at / JOB_RECORD < 128).then_some((at / JOB_RECORD) as i32)
}

/// At a take of phase 1: how many pushes its run had up to it.
///
/// # Safety
/// As [`heaviest_first`].
unsafe fn hold_learns(ring: *mut usize, read: i32, count: i32) {
    if count <= 0 {
        return;
    }
    // SAFETY: by contract.
    let job = unsafe { ring.add((i64::from(read) + 1).rem_euclid(128) as usize).read() };
    // SAFETY: by contract, a job not null has its phase number at +8.
    if job != 0 && unsafe { ((job + 8) as *const u32).read() } == LIGHTING {
        let need = job_place(ring as usize, job).map_or(0, |place| place + 1);
        HOLD_NEED.store(need, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The take's states: `READY` = ready-first (TT1), `ORDER` = heaviest-first
/// with the gate guard (TT2 with `LARP_PHASE_ORDER_US=4000`).
const READY: u8 = 1;
const ORDER: u8 = 2;
/// The take's state now (`READY` | `ORDER`), set at each frame's first
/// phase; its index in `TAKE_AB`'s states.
static TAKE_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static TAKE_INDEX: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// `LARP_PHASE_READY`: how long each state lasts (s, 0 = one state for the
/// whole run) and the states, in turn.
static TAKE_AB: std::sync::OnceLock<(u32, Vec<u8>)> = std::sync::OnceLock::new();
/// The bound on moving jobs ahead of a closed one, so a closed job is never
/// passed over without end and never by every recording thread at once:
/// - at most `AHEAD_MOST` recording threads at a time are inside a job taken
///   ahead of a closed one (`LARP_PHASE_READY_OUT`; default and ceiling: the
///   recording threads seen less one), so one at least always comes back to
///   the queue and takes the closed job, as the title would, even if the
///   jobs taken ahead waited inside on the closed job's work (no title job
///   was seen to: rework audit-title TT1 checks, innerwait.py);
/// - one closed job is passed over at most `PASS_MOST` times in a row
///   (`LARP_PHASE_READY_SKIPS`, default 64, half the ring; a run holds ~58
///   jobs, so a closed job is passed at most by the rest of its run anyway:
///   the render thread pushes no new run before every job of this one is
///   recorded).
static AHEAD_OUT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static AHEAD_MOST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static PASS_MOST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(64);
/// The closed job passed over last and how many times in a row.
static PASSED: AtomicUsize = AtomicUsize::new(0);
static PASSED_TIMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The recording threads seen at the queue's take.
static RECORDERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Jobs taken ahead of a closed one since the last phase line.
static AHEAD_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
thread_local! {
    /// Whether this thread's last job was taken ahead of a closed one.
    static AHEAD_MINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether this thread was counted in `RECORDERS`.
    static RECORDER_SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a job may go ahead of the closed job `head` now ([`take_locked`]
/// holds the queue's lock).
fn may_pass(head: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let cap = RECORDERS.load(Relaxed).saturating_sub(1);
    let most = match AHEAD_MOST.load(Relaxed) {
        0 => cap,
        n => n.min(cap),
    };
    let passed = if PASSED.load(Relaxed) == head { PASSED_TIMES.load(Relaxed) } else { 0 };
    pass_allowed(AHEAD_OUT.load(Relaxed), most, passed, PASS_MOST.load(Relaxed))
}

/// The bound itself: fewer than `most` threads out on jobs taken ahead of a
/// closed one, and the closed job passed over fewer than `pass_most` times.
fn pass_allowed(out: u32, most: u32, passed: u32, pass_most: u32) -> bool {
    out < most && passed < pass_most
}

/// Whether a queued job's gate is closed. The job's record names its phase
/// entry at +0, the entry its gate at +0 (null: none), a 32-bit counter the
/// recording thread raises with `lock inc` and waits on while the result is
/// above 0 (title +0x43c42e6..+0x43c4337): closed while it is 0 or more.
///
/// # Safety
/// `job` is a queued job (not null) whose entry, if not null, is readable.
unsafe fn gate_closed(job: usize) -> bool {
    // SAFETY: by contract; the title reads both at the take.
    let entry = unsafe { (job as *const usize).read_volatile() };
    if entry == 0 {
        return false;
    }
    // SAFETY: as above.
    let gate = unsafe { (entry as *const usize).read_volatile() };
    // SAFETY: the gate's counter, which other threads change with `lock`.
    gate != 0 && unsafe { (gate as *const i32).read_volatile() } >= 0
}

/// The next queued job (after index `read` of the 128 at `ring`), if there
/// is one and its gate is closed.
///
/// # Safety
/// As [`heaviest_first`].
unsafe fn head_if_closed(ring: *mut usize, read: i32, count: i32) -> Option<usize> {
    if count <= 0 {
        return None;
    }
    // SAFETY: by contract.
    let head = unsafe { ring.add((i64::from(read) + 1).rem_euclid(128) as usize).read() };
    // SAFETY: by contract.
    (head != 0 && unsafe { gate_closed(head) }).then_some(head)
}

/// Moves the `j`th job queued after index `read` to the front; the ones
/// before it keep their order behind it.
///
/// # Safety
/// As [`heaviest_first`]; `j` is under the queued count.
unsafe fn to_front(ring: *mut usize, read: i32, j: usize) {
    let slot = |k: usize| (i64::from(read) + 1 + k as i64).rem_euclid(128) as usize;
    // SAFETY: by contract.
    let moved = unsafe { ring.add(slot(j)).read() };
    for k in (0..j).rev() {
        // SAFETY: by contract.
        unsafe { ring.add(slot(k + 1)).write(ring.add(slot(k)).read()) };
    }
    // SAFETY: by contract.
    unsafe { ring.add(slot(0)).write(moved) };
}

/// TT1 (rework PLAN rank 1): of the `count` jobs queued after index `read`
/// of the 128 at `ring`, up to the first null (a run's end), when the first
/// one's gate is closed, the first one whose gate is open goes first; the
/// closed ones before it keep their order behind it, so once their gate
/// opens they are taken next and their lists reach the in-order send as
/// early as before. Whether one moved (not when all are closed: the take is
/// then the title's, which parks on the gate). Seven g-buffer jobs gated on
/// phase 90 sit right behind phase 85, so today 7 of 8 recording threads
/// park on them from ~2.5 ms into the frame until phase 90 ends while ~30
/// jobs that could run wait behind them. The render thread sends the lists
/// in the order it pushed the jobs, whoever records them first.
///
/// # Safety
/// As [`heaviest_first`]; a job not null names its phase entry at +0.
unsafe fn ready_first(ring: *mut usize, read: i32, count: i32) -> bool {
    let n = count.clamp(0, 128) as usize;
    let slot = |j: usize| (i64::from(read) + 1 + j as i64).rem_euclid(128) as usize;
    // SAFETY: by contract.
    let job = |j: usize| unsafe { ring.add(slot(j)).read() };
    // SAFETY: by contract.
    if n < 2 || job(0) == 0 || !unsafe { gate_closed(job(0)) } {
        return false;
    }
    for j in 1..n {
        let at = job(j);
        if at == 0 {
            return false;
        }
        // SAFETY: by contract.
        if !unsafe { gate_closed(at) } {
            // SAFETY: by contract, `j` < `n`.
            unsafe { to_front(ring, read, j) };
            return true;
        }
    }
    false
}

/// Of the `count` jobs queued after index `read` of the 128 at `ring`, up
/// to the first null (a run's end), the one whose phase records longest
/// goes first, if it is [`HEAVY_US`] or more and its gate is open (TT2: a
/// closed job moved ahead of the job that opens it parked every thread,
/// 12-10 fl-lpt); the others keep their order. Whether one moved. The jobs'
/// lists are sent in the run's order whoever records them first, so only
/// the time each is recorded at changes: a heavy phase begun last held the
/// frame (port-gellhorn: the recording thread on lighting ran 9.5 ms past
/// the others').
///
/// # Safety
/// `ring` is the queue's ring of 128 job pointers, held under its lock;
/// a job not null has its phase number at +8 and names its phase entry at
/// +0 (null, or readable, its gate at +0 null or readable).
unsafe fn heaviest_first(ring: *mut usize, read: i32, count: i32) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let slot = |j: usize| (i64::from(read) + 1 + j as i64).rem_euclid(128) as usize;
    // SAFETY: by contract.
    let job = |j: usize| unsafe { ring.add(slot(j)).read() };
    let cost = |job: usize| {
        // SAFETY: by contract.
        let id = unsafe { ((job + 8) as *const u32).read() };
        PHASE_COST.get(id as usize).map_or(0, |c| c.load(Relaxed))
    };
    let (mut best, mut most) = (0, 0);
    for j in 0..count.clamp(0, 128) as usize {
        let at = job(j);
        if at == 0 {
            break;
        }
        let c = cost(at);
        // SAFETY: by contract.
        if c > most && !unsafe { gate_closed(at) } {
            (best, most) = (j, c);
        }
    }
    if best == 0 || most < HEAVY_US.load(Relaxed) {
        return false;
    }
    // SAFETY: by contract, `best` < the queued count.
    unsafe { to_front(ring, read, best) };
    true
}

/// `LARP_PHASE_READY`: `off`, `ready` (or `1`), `order`, `ready+order`, or
/// `ab:<secs>:<state>,<state>,...` (the states in turn, each for <secs> s,
/// so one run compares them over the same route). The length of each state
/// (0: one state) and the states; `None` if the text is not one of these.
fn take_states(text: &str) -> Option<(u32, Vec<u8>)> {
    let one = |s: &str| match s.trim() {
        "off" | "0" => Some(0),
        "ready" | "1" => Some(READY),
        "order" => Some(ORDER),
        "ready+order" | "order+ready" => Some(READY | ORDER),
        _ => None,
    };
    let text = text.trim();
    let Some(ab) = text.strip_prefix("ab:") else {
        return one(text).map(|s| (0, vec![s]));
    };
    let (secs, states) = ab.split_once(':')?;
    let secs = secs.trim().parse::<u32>().ok().filter(|s| (1..=600).contains(s))?;
    let states: Option<Vec<u8>> = states.split(',').map(one).collect();
    states.filter(|s| (1..=4).contains(&s.len())).map(|s| (secs, s))
}

/// A state's name, as `LARP_PHASE_READY` writes it; empty when the switch
/// is not set.
fn take_state_name(index: u8) -> &'static str {
    let Some((_, states)) = TAKE_AB.get() else { return "" };
    match states.get(index as usize).copied().unwrap_or(0) {
        0 => "off",
        READY => "ready",
        ORDER => "order",
        _ => "ready+order",
    }
}

/// Which of `states` holds at `ns` after the clock's start, each for
/// `secs` s in turn.
fn take_index(ns: u64, secs: u32, states: usize) -> u8 {
    if secs == 0 || states < 2 {
        return 0;
    }
    ((ns / (u64::from(secs) * 1_000_000_000)) % states as u64) as u8
}

/// The frames' book per state of the take (`LARP_PHASE_READY`): frames that
/// record 30 phases or more (not the loading screen's), their length (one
/// frame's first phase to the next's) and their last recording thread's
/// end (the last phase ended on a thread other than the frame's first
/// phase's, after that first phase began: the trace's "last list end"), in
/// histograms of 0.1 ms to 60 ms.
static BOOK_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const BINS: usize = 600;
static BOOK_LENGTH: [[std::sync::atomic::AtomicU32; BINS]; 4] =
    [const { [const { std::sync::atomic::AtomicU32::new(0) }; BINS] }; 4];
static BOOK_LAST: [[std::sync::atomic::AtomicU32; BINS]; 4] =
    [const { [const { std::sync::atomic::AtomicU32::new(0) }; BINS] }; 4];
/// Per state: frames, length µs, last end µs, frames over 17 ms, over 33 ms,
/// jobs taken ahead of a closed one, closed jobs taken as the title would
/// because of the bound, closed jobs taken with no job of the run open.
static BOOK_SUMS: [[std::sync::atomic::AtomicU64; 8]; 4] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 8] }; 4];
/// This state's stretch so far: taken ahead, held by the bound, none open
/// (the take's), then frames, length µs, last end µs, over 17 ms.
static SEGMENT: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];
/// The frame's first phase's start, the last end on a recording thread,
/// the phases ended since, the frame's first phase's thread.
static FRAME_BEGUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FRAME_LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FRAME_PHASES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static FRAME_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Stretches of a state ended.
static STRETCHES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A phase ended at `ended` (ns): counted in its frame, and its end kept if
/// it ran on a recording thread.
fn take_phase_ended(ended: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !BOOK_ON.load(Relaxed) {
        return;
    }
    FRAME_PHASES.fetch_add(1, Relaxed);
    // SAFETY: plain query.
    if unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() } != FRAME_THREAD.load(Relaxed) {
        FRAME_LAST.fetch_max(ended, Relaxed);
    }
}

/// A frame's first phase begins at `now` (ns): the frame before goes into
/// its state's book, and the state for this frame is chosen; at a change,
/// the stretch that ended is logged, and after each round of the states
/// (or each 60 s of one) the books so far.
fn take_frame_begins(now: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !BOOK_ON.load(Relaxed) {
        return;
    }
    let Some((secs, states)) = TAKE_AB.get() else { return };
    let before = FRAME_BEGUN.swap(now, Relaxed);
    let last = FRAME_LAST.swap(0, Relaxed);
    let phases = FRAME_PHASES.swap(0, Relaxed);
    let index = TAKE_INDEX.load(Relaxed);
    if before != 0 && phases >= 30 {
        let length = now.saturating_sub(before) / 1000;
        let last = last.saturating_sub(before) / 1000;
        let bin = |us: u64| ((us / 100) as usize).min(BINS - 1);
        let i = index as usize & 3;
        BOOK_LENGTH[i][bin(length)].fetch_add(1, Relaxed);
        BOOK_LAST[i][bin(last)].fetch_add(1, Relaxed);
        for (k, v) in [(0, 1), (1, length), (2, last), (3, u64::from(length > 17_000)), (4, u64::from(length > 33_000))] {
            BOOK_SUMS[i][k].fetch_add(v, Relaxed);
        }
        for (k, v) in [(3, 1), (4, length), (5, last), (6, u64::from(length > 17_000))] {
            SEGMENT[k].fetch_add(v, Relaxed);
        }
    }
    // SAFETY: plain query.
    FRAME_THREAD.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Relaxed);
    let length = if *secs == 0 { 10 } else { *secs };
    let stretch = now / (u64::from(length) * 1_000_000_000);
    if STRETCH_AT.swap(stretch, Relaxed) == stretch {
        return;
    }
    let s: [u64; 7] = SEGMENT.each_ref().map(|a| a.swap(0, Relaxed));
    let i = index as usize & 3;
    for (k, v) in [(5, s[0]), (6, s[1]), (7, s[2])] {
        BOOK_SUMS[i][k].fetch_add(v, Relaxed);
    }
    let frames = s[3].max(1) as f64;
    tracing::info!(
        "phase take A/B (LARP_PHASE_READY): state {} for {length} s: {} frames, frame {:.2} ms, last recording end {:.2} ms \
         (averages), {:.1}% over 17 ms; jobs taken ahead of a closed one {}, closed ones taken at the bound {}, with none open {}",
        take_state_name(index),
        s[3],
        s[4] as f64 / 1000.0 / frames,
        s[5] as f64 / 1000.0 / frames,
        s[6] as f64 * 100.0 / frames,
        s[0],
        s[1],
        s[2]
    );
    let stretches = STRETCHES.fetch_add(1, Relaxed) + 1;
    if *secs == 0 {
        if stretches % 6 == 0 {
            take_books_line(1);
        }
        return;
    }
    let next = take_index(now, *secs, states.len());
    TAKE_INDEX.store(next, Relaxed);
    TAKE_STATE.store(states[next as usize], Relaxed);
    if next == 0 {
        take_books_line(states.len());
    }
}
/// The stretch now: its number of `LARP_PHASE_READY` lengths (or of 10 s)
/// since the clock's start.
static STRETCH_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The middle of a histogram of 0.1 ms bins (ms).
fn median_ms(bins: &[u32]) -> f64 {
    let n: u64 = bins.iter().map(|&b| u64::from(b)).sum();
    let mut seen = 0;
    for (i, &b) in bins.iter().enumerate() {
        seen += u64::from(b);
        if n > 0 && seen * 2 >= n {
            return (i as f64 + 0.5) / 10.0;
        }
    }
    0.0
}

/// Each state's book over the run so far.
fn take_books_line(states: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let text: Vec<String> = (0..states.min(4))
        .map(|i| {
            let sums: [u64; 8] = BOOK_SUMS[i].each_ref().map(|a| a.load(Relaxed));
            let length: Vec<u32> = BOOK_LENGTH[i].iter().map(|a| a.load(Relaxed)).collect();
            let last: Vec<u32> = BOOK_LAST[i].iter().map(|a| a.load(Relaxed)).collect();
            let frames = sums[0].max(1) as f64;
            format!(
                "{}: {} frames, frame median {:.1} ms (avg {:.2}), last recording end median {:.1} ms (avg {:.2}), \
                 {:.1}% over 17 ms, {} over 33 ms, taken ahead {}, at the bound {}, none open {}",
                take_state_name(i as u8),
                sums[0],
                median_ms(&length),
                sums[1] as f64 / 1000.0 / frames,
                median_ms(&last),
                sums[2] as f64 / 1000.0 / frames,
                sums[3] as f64 * 100.0 / frames,
                sums[4],
                sums[5],
                sums[6],
                sums[7]
            )
        })
        .collect();
    tracing::info!("phase take A/B so far (LARP_PHASE_READY): {}", text.join(" | "));
}

/// Detours the title's call of a render phase in the image at `base`, if
/// it is a build we have it for. In a build that is a profiler's client the
/// zones of the card's time are grouped by the phase whose work they are.
/// `LARP_PHASE_ORDER=1` (port-gellhorn c4dd2f2, off by default): each
/// phase's time is kept, and the recording threads take the heaviest queued
/// phase first ([`take_locked`]). `LARP_PHASE_READY` (TT1, off by default):
/// the recording threads take a job whose gate is open before a closed one
/// ([`ready_first`]), in one state or several in turn (`ab:<secs>:...`),
/// each state's frames booked and logged. tt1-third (Series X, third res,
/// ab:8:off,ready,ready+order): `ready` alone moved the last recording end
/// by -0.1 ms (book) / +0.2 ms (trace) against `off`, under its 1 ms bar, so
/// it stays off; `ready+order` -1.65 / -1.4 ms against `ready` (lighting
/// begun at 1.2 ms not 10), kept as a state for a run with the states'
/// order turned. `LARP_PHASE_TIMES=1`: the phases'
/// times are logged every 5 s. Call before the title runs.
pub fn render_phases(blake3_hex: &str, base: usize) {
    let traced = std::env::var("LARP_PHASE_TRACE").is_ok_and(|v| v.trim() == "1");
    TRACE_ON.store(traced, Ordering::Relaxed);
    if let Some(ms) = std::env::var("LARP_PHASE_TRACE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
        TRACE_EVERY.store(ms.clamp(100, 60_000) * 1_000_000, Ordering::Relaxed);
    }
    let ready = std::env::var("LARP_PHASE_READY").ok().filter(|v| !v.trim().is_empty());
    // Unset (and no LARP_PHASE_ORDER): `order` with a 4 ms bar and one move
    // a frame, the default since 2026-12-11 (BACKLOG 1n, q1-depthwarm:
    // `order` -2.0 ms against `off` in the last recording end over the
    // rotated states, `ready` added nothing; default pending a run with
    // the game in front).
    let defaulted = ready.is_none() && std::env::var_os("LARP_PHASE_ORDER").is_none();
    if defaulted {
        HEAVY_US.store(4000, Ordering::Relaxed);
        MOST_MOVES.store(1, Ordering::Relaxed);
    }
    let take = match ready.as_deref().map(take_states) {
        None if defaulted => Some((0, vec![ORDER])),
        None => None,
        Some(Some(t)) => Some(t),
        Some(None) => {
            tracing::warn!(
                "LARP_PHASE_READY={}: not off, ready, order, ready+order or ab:<secs>:<state>,...; the take stays the \
                 title's",
                ready.as_deref().unwrap_or_default()
            );
            None
        }
    };
    let taking = take.is_some();
    TITLE_BASE.store(base, Ordering::Relaxed);
    pin_start();
    let logged = traced || std::env::var("LARP_PHASE_TIMES").is_ok_and(|v| v.trim() == "1");
    let ordered = std::env::var("LARP_PHASE_ORDER").is_ok_and(|v| v.trim() == "1");
    let profiled = std::env::var("LARP_PROFILE").is_ok();
    // The pool of deferred recording too, when asked (`LARP_PROFILE_POOL=1`;
    // a run with it crashed in the sampler's unwind, 12-10).
    if profiled && std::env::var("LARP_PROFILE_POOL").is_ok_and(|v| v.trim() == "1") {
        larp_gpu::on_recording_thread(larp_loader::profile_thread);
    }
    if !(logged
        || ordered
        || taking
        || profiled
        || larp_tracy::ON
        || std::env::var("LARP_RECORDER_PIN").is_ok_and(|v| v.trim() == "1"))
    {
        return;
    }
    if let Some(us) = std::env::var("LARP_PHASE_ORDER_US").ok().and_then(|v| v.trim().parse::<u32>().ok()) {
        HEAVY_US.store(us, Ordering::Relaxed);
    }
    if let Some(n) = std::env::var("LARP_PHASE_ORDER_MOVES").ok().and_then(|v| v.trim().parse::<u32>().ok()) {
        MOST_MOVES.store(n.clamp(1, 4), Ordering::Relaxed);
    }
    if let Some(n) = std::env::var("LARP_PHASE_READY_OUT").ok().and_then(|v| v.trim().parse::<u32>().ok()) {
        AHEAD_MOST.store(n, Ordering::Relaxed);
    }
    if let Some(n) = std::env::var("LARP_PHASE_READY_SKIPS").ok().and_then(|v| v.trim().parse::<u32>().ok()) {
        PASS_MOST.store(n.clamp(1, 128), Ordering::Relaxed);
    }
    if logged || ordered || taking {
        let _ = PHASE_TIMES.set(std::time::Instant::now());
        PHASE_LOG.store(logged, Ordering::Relaxed);
    }
    const WITHOUT: &str = "the zones of the card's time are not grouped by the title's phases";
    let Some(phases) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases) else {
        tracing::warn!("hook: none for this build (render phases): {WITHOUT}");
        return;
    };
    PHASE_ID.store(phases.id, Ordering::Relaxed);
    let _ = PHASE_NAMES.set(
        (0..256u32)
            .map(|id| -> (&'static str, &'static str) {
                let text = match phases.names.iter().find(|(n, _)| *n == id) {
                    Some((_, name)) => format!("phase {id}: {name}"),
                    None => format!("phase {id}"),
                };
                let recorded = format!("title records {text}");
                (Box::leak(text.into_boxed_str()), Box::leak(recorded.into_boxed_str()))
            })
            .collect(),
    );
    let f = phases.invoke;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, phase_invoke as *const () as usize, &PHASE_INVOKE) } {
        Ok(()) => tracing::debug!("hook: frame_render_phase_invoke at title+{:#x} (render phases)", f.rva),
        Err(e) => {
            tracing::warn!("hook: frame_render_phase_invoke at title+{:#x} not placed: {e}; {WITHOUT} (render phases)", f.rva);
            return;
        }
    }
    if !(ordered || taking) {
        return;
    }
    let q = phases.queue;
    let site = base + q.take_lock.rva;
    let rel = i32::from_le_bytes([q.take_lock.bytes[1], q.take_lock.bytes[2], q.take_lock.bytes[3], q.take_lock.bytes[4]]);
    TAKE_LOCK.store((site + 5).wrapping_add_signed(rel as isize), Ordering::Release);
    // SAFETY: as above; the call's bytes are compared before they change.
    match unsafe { larp_loader::call_site(site, &q.take_lock.bytes, take_locked as *const () as usize) } {
        Ok(()) => {
            let _ = PHASE_QUEUE.set((base + q.ring, base + q.read, base + q.count));
            let order = if ordered { ORDER } else { 0 };
            let (secs, states) = match take {
                // LARP_PHASE_ORDER=1 joins a fixed state; the A/B states say
                // themselves whether they order.
                Some((0, states)) => (0, vec![states[0] | order]),
                Some(t) => t,
                None => (0, vec![order]),
            };
            TAKE_STATE.store(states[0], Ordering::Relaxed);
            TAKE_INDEX.store(0, Ordering::Relaxed);
            if ordered {
                tracing::info!(
                    heavy_us = HEAVY_US.load(Ordering::Relaxed),
                    moves = MOST_MOVES.load(Ordering::Relaxed),
                    "LARP_PHASE_ORDER=1: the recording threads take the heaviest queued render phase whose gate is \
                     open first, two a frame (port-gellhorn c4dd2f2)"
                );
            }
            if taking {
                let n = states.len();
                let _ = TAKE_AB.set((secs, states));
                BOOK_ON.store(true, Ordering::Relaxed);
                let names: Vec<&str> = (0..n).map(|i| take_state_name(i as u8)).collect();
                tracing::info!(
                    heavy_us = HEAVY_US.load(Ordering::Relaxed),
                    moves = MOST_MOVES.load(Ordering::Relaxed),
                    out_most = AHEAD_MOST.load(Ordering::Relaxed),
                    skips_most = PASS_MOST.load(Ordering::Relaxed),
                    "LARP_PHASE_READY={}: states {} {}; ready = a recording thread takes the first job of the run \
                     whose gate is open when the next one's is closed (TT1), order = the heaviest job whose gate is \
                     open first (TT2). Bound: at most the recording threads less one (or out_most) at a time inside \
                     jobs taken ahead of a closed one, one closed job passed over at most skips_most times in a row; \
                     past either the closed job is taken as the title would",
                    ready.as_deref().unwrap_or_default().trim(),
                    names.join(", "),
                    if secs == 0 { "for the whole run".to_string() } else { format!("in turn, {secs} s each") }
                );
            }
        }
        Err(e) => tracing::warn!(
            "hook: the phase queue's take at title+{:#x} not placed: {e}; phases are taken in the title's order \
             (LARP_PHASE_ORDER, LARP_PHASE_READY)",
            q.take_lock.rva
        ),
    }
}

/// `frame_render_phases_create` as it was.
static PHASES_CREATE: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_render_phases_create()`: the function, which ends
/// with the title's own wait for all its pipeline jobs, then the layer's
/// wait, on the title's loading screen, for every host pipeline queued
/// (`larp_gpu::pipeline`, `make::wait_until_all_made`): the title's menus
/// run while they are made, and its world starts with them all made.
extern "system" fn phases_created() -> u64 {
    // SAFETY: the function as it was; it takes no argument.
    let original: extern "system" fn() -> u64 = unsafe { std::mem::transmute(PHASES_CREATE.load(Ordering::Acquire)) };
    let result = original();
    larp_hle::modules::d3d12x::wait_until_all_made();
    result
}

/// Detours the routine that builds the title's render phases in the image
/// at `base`, if it is a build we have it for: the title then waits there
/// for the host pipelines too, and its world does not start before they
/// are made. Call before the title runs.
pub fn render_phases_create(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a first run's world starts while its pipelines are still being made";
    let Some(f) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases_create) else {
        tracing::warn!("hook: none for this build (frame_render_phases_create): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, phases_created as *const () as usize, &PHASES_CREATE) } {
        Ok(()) => tracing::debug!("hook: frame_render_phases_create at title+{:#x} (held until every pipeline is made)", f.rva),
        Err(e) => tracing::warn!("hook: frame_render_phases_create at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// `frame_game_state_ingame_tick_q` as it was.
static INGAME_TICK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_game_state_ingame_tick_q(state)`: the function,
/// between the driver's sleep with the start of a frame's simulation and
/// that simulation's end (`larp_gpu::reflex`).
extern "system" fn ingame_ticking(state: usize) -> usize {
    // SAFETY: the function as it was; its caller passes the state alone.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(INGAME_TICK.load(Ordering::Acquire)) };
    larp_gpu::pathstamps::mark(larp_gpu::pathstamps::Point::TickCall);
    larp_gpu::jobprio::update_thread();
    larp_hle::reflex::tick_begin();
    larp_gpu::pathstamps::mark(larp_gpu::pathstamps::Point::Tick);
    let stage_at = larp_gpu::longframe::stages_on().then(std::time::Instant::now);
    let systems_at = SYSTEM_TIMES_ON.load(Ordering::Relaxed).then(std::time::Instant::now);
    larp_loader::profile_tick(true);
    let result = original(state);
    larp_loader::profile_tick(false);
    if let Some(at) = systems_at {
        system_times_tick(at.elapsed().as_micros() as u64);
    }
    if let Some(at) = stage_at {
        larp_gpu::longframe::stage(larp_gpu::longframe::Stage::Tick, at.elapsed().as_micros() as u64);
    }
    larp_gpu::pathstamps::mark(larp_gpu::pathstamps::Point::TickEnd);
    larp_hle::reflex::tick_end();
    result
}

/// `frame_post_frame_token` as it was.
static POST_FRAME_TOKEN: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_post_frame_token(token)`, which the render thread
/// calls as it begins a frame: the frame takes its number
/// (`larp_gpu::reflex`), a change of upscaler not yet taken asks for the
/// title's frame reset (`larp_gpu::dlss` `render_frame_begins`), as does a
/// request of the title's own or the layer's settings held for this moment
/// (`larp_hle::settings::render_frame_begins`), then the function, which
/// posts the item the submit thread runs.
extern "system" fn frame_token_posting(token: u64) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(POST_FRAME_TOKEN.load(Ordering::Acquire)) };
    larp_gpu::pathstamps::mark(larp_gpu::pathstamps::Point::Token);
    larp_gpu::jobprio::render_thread();
    larp_gpu::perfprobe::study_spin("spintoken");
    larp_hle::reflex::frame_posted(token);
    larp_hle::dlss::render_frame_begins();
    larp_hle::settings::render_frame_begins();
    original(token)
}

/// Detours the title's in-game tick and its render thread's posting of a
/// frame's token item in the image at `base`, if it is a build we have them
/// for: the driver's low latency mode then decides when a frame's
/// simulation starts, the frame's number goes with it to its present, and
/// the render thread's frame begin is where the upscaler asks for a frame reset
/// (the third place, the frame heaps' flip, is a heap event's hook). Call
/// before the title runs.
pub fn reflex(blake3_hex: &str, base: usize) {
    let hooks = larp_game::hooks::hooks(blake3_hex);
    const NO_TICK: &str = "Reflex's markers have no simulation and its sleep is not called";
    const NO_POST: &str = "no present carries its tick's frame number, and a change of upscaler waits for the next start";
    let places = [
        ("frame_game_state_ingame_tick_q", hooks.and_then(|h| h.ingame_tick), ingame_ticking as *const () as usize, &INGAME_TICK, NO_TICK),
        ("frame_post_frame_token", hooks.and_then(|h| h.post_frame_token), frame_token_posting as *const () as usize, &POST_FRAME_TOKEN, NO_POST),
    ];
    for (name, function, replacement, original, without) in places {
        let Some(f) = function else {
            tracing::warn!("hook: none for this build ({name}): {without}");
            continue;
        };
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, replacement, original) } {
            Ok(()) => {
                tracing::debug!("hook: {name} at title+{:#x} (Reflex)", f.rva);
                if std::ptr::eq(original, &POST_FRAME_TOKEN) {
                    larp_hle::dlss::render_thread_hooked();
                }
            }
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {without}", f.rva),
        }
    }
}

/// The two functions that bind a global block's shared table, as they
/// were; where the title's byte per block is and how many blocks there are;
/// the lock one thread holds while a block's table is rewritten; first
/// binds that took the lock, and those of them that found another thread
/// holding it.
static GLOBAL_TABLE_BINDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_WRITTEN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GLOBAL_TABLE_COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
thread_local! {
    /// This thread is inside a bind that holds the lock (a block's setter
    /// may bind another block).
    static GLOBAL_TABLE_INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// In place of `desc_global_table_bind_gfx_q(context, block)` and
/// `desc_global_table_bind_compute_q(context, block)`: the function, with
/// one thread at a time in it while the block's byte says its table is not
/// written this frame. The first thread rewrites the table and sets the
/// byte; the others wait, find the byte set and bind the address alone, so
/// no thread rewrites a table that another already records draws from
/// (`larp_game::hooks::GlobalTables`). A bind that finds the byte set
/// takes no lock: the byte is set after the last entry is written.
///
/// The title takes no lock here: two threads that find the byte clear both
/// rewrite the table, and a rewrite first writes the entry of the render
/// slot's state as the null view and then puts a view of a fresh copy
/// there. The console's card reads the entries when the lists run, after
/// every rewrite; the layer reads them as each draw is recorded
/// (`larp_gpu` `table_lists`), where a draw on one thread met another
/// thread's rewrite and read that entry as null for one frame.
fn global_table_bound<const N: usize>(context: u64, block: u64) -> u64 {
    // SAFETY: the function as it was, two integer arguments.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(GLOBAL_TABLE_BINDS[N].load(Ordering::Acquire)) };
    let index = block as u32 as usize;
    let written = index < GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed)
        // SAFETY: the title's array of a byte per block, in its image.
        && unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() } & 1 != 0;
    if written || GLOBAL_TABLE_INSIDE.get() {
        return original(context, block);
    }
    if crate::table_locks::each_its_own() {
        // `LARP_TABLE_LOCKS=1`: a lock for each block; a bind inside a rewrite of the same block, or one whose
        // wait could be part of a circle and that waited its 2 ms, goes on without one.
        let _held = crate::table_locks::enter(index);
        return original(context, block);
    }
    let held = match GLOBAL_TABLE_LOCK.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
            if waited.is_power_of_two() {
                tracing::debug!(
                    "global tables: a frame's first bind found another thread in one {waited} times so far, of {} \
                     first binds",
                    GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                );
            }
            GLOBAL_TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    GLOBAL_TABLE_INSIDE.set(true);
    let result = original(context, block);
    GLOBAL_TABLE_INSIDE.set(false);
    drop(held);
    result
}

extern "system" fn global_table_bound_gfx(context: u64, block: u64) -> u64 {
    global_table_bound::<0>(context, block)
}

extern "system" fn global_table_bound_compute(context: u64, block: u64) -> u64 {
    global_table_bound::<1>(context, block)
}

/// Detours the two functions that bind a global block's shared table in
/// the image at `base`, if it is a build we have them for, so that one
/// thread rewrites a block's table in a frame and no other thread records
/// from it meanwhile. Call before the title runs.
pub fn global_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "threads that record may rewrite a shared table of views while another reads it";
    let Some(tables) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.global_tables) else {
        tracing::warn!("hook: none for this build (global tables): {WITHOUT}");
        return;
    };
    GLOBAL_TABLE_WRITTEN[0].store(base + tables.written, Ordering::Relaxed);
    GLOBAL_TABLE_WRITTEN[1].store(tables.blocks, Ordering::Relaxed);
    if crate::table_locks::each_its_own() {
        larp_hle::bench::add_end_text(crate::table_locks::text);
    }
    let binds = [
        ("desc_global_table_bind_gfx_q", global_table_bound_gfx as *const () as usize),
        ("desc_global_table_bind_compute_q", global_table_bound_compute as *const () as usize),
    ];
    for (((name, hook), f), original) in binds.into_iter().zip(&tables.binds).zip(&GLOBAL_TABLE_BINDS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (global tables)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT} (global tables)", f.rva),
        }
    }
}

/// The two fill functions as they were (graphics, async compute).
static TABLE_FILLS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// In place of a descriptor table fill `fn(binding block, layout, table)`:
/// the function fills the table, then the layer is told the table and its
/// layout, for the bind that follows on this thread
/// (`larp_gpu::tablefill`).
fn table_filled<const N: usize>(block: u64, layout: u64, table: u64) -> u64 {
    // SAFETY: the function as it was, three integer arguments; it returns
    // nothing, and `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TABLE_FILLS[N].load(Ordering::Acquire)) };
    let result = original(block, layout, table);
    larp_hle::tablefill::filled(table, layout);
    result
}

extern "system" fn table_filled_gfx(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<0>(block, layout, table)
}

extern "system" fn table_filled_compute(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<1>(block, layout, table)
}

/// Detours the two functions that fill a transient descriptor table in the
/// image at `base`, and places the title's array of persistent tables, so
/// that the layer is told what each table a draw binds holds. Without them
/// (another build, or a detour not placed) no transient table is described
/// and every draw or dispatch that reads one is dropped: the layer has no
/// other way to a table's contents. Call before the title runs.
pub fn descriptor_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "every draw or dispatch that reads a transient descriptor table is dropped";
    let Some(tables) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.descriptor_tables) else {
        tracing::error!("hook: none for this build (descriptor table fills): {WITHOUT}");
        return;
    };
    larp_hle::tablefill::persistent_tables(
        base + tables.objects,
        tables.count,
        base + tables.made,
        tables.layout_at,
        tables.table_at,
    );
    let fills = [
        ("descriptor_table_fill", table_filled_gfx as *const () as usize),
        ("cctx_descriptor_table_fill_impl", table_filled_compute as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&tables.fills).zip(&TABLE_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (descriptor tables)", f.rva),
            Err(e) => tracing::error!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
        }
    }
}

/// The title's functions as they were, for the write-combined heap's
/// detours below.
#[cfg(feature = "diagnostics")]
static RING_LOCK: AtomicUsize = AtomicUsize::new(0);
static TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static RELEASE_PARTS: AtomicUsize = AtomicUsize::new(0);
static RING_FILL: AtomicUsize = AtomicUsize::new(0);
static BUFFER_RELEASE: AtomicUsize = AtomicUsize::new(0);
/// The fills that say how much they wrote, as they were.
static COUNTED_FILLS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static SCENE_FILL: AtomicUsize = AtomicUsize::new(0);
/// The functions that make rings whose members are taken, as they were.
static TAKEN_RINGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
/// The functions that make rings whose members are buffer objects, as they
/// were.
static OBJECT_RINGS: [AtomicUsize; 1] = [const { AtomicUsize::new(0) }; 1];
/// The open-lock diagnostic's rings: where their globals are, and their
/// offsets in the image (their names).
#[cfg(feature = "diagnostics")]
static WATCHED_RINGS: [(AtomicUsize, AtomicUsize); 2] = [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 2];

/// A title buffer's fields the write-combined heap's events need, as
/// `larp_game::hooks::WcHeapWrites` lays them out, and its bind flags
/// (+0xE, two bytes) for the diagnostics.
///
/// # Safety
/// `resource` is a resource object the title passed to one of its
/// functions, alive for the call.
pub(crate) unsafe fn resource_at(resource: *const u8) -> larp_hle::wcheap::Resource {
    // SAFETY: by the contract, the object's header.
    unsafe {
        let count = resource.add(8).cast::<u32>().read_unaligned() as usize;
        let stride = (resource.add(0xC).cast::<u16>().read_unaligned() & 0xFFF) as usize;
        larp_hle::wcheap::Resource {
            mem_flags: resource.add(0x10).cast::<u16>().read_unaligned(),
            bind: resource.add(0xE).cast::<u16>().read_unaligned(),
            memory: resource.add(0x18).cast::<u64>().read_unaligned() as usize,
            len: count * stride,
        }
    }
}

/// A title lock as it is now (`rage_tex_lock`).
///
/// # Safety
/// `lock` is a lock the title passed to one of its functions, alive for
/// the call; its resource, if not null, is alive too.
pub(crate) unsafe fn lock_at(lock: *const u8) -> larp_hle::wcheap::Lock {
    // SAFETY: by the contract, the lock's 64 bytes and its resource.
    unsafe {
        let resource = lock.add(0x30).cast::<u64>().read_unaligned() as *const u8;
        larp_hle::wcheap::Lock {
            ptr: lock.cast::<u64>().read_unaligned() as usize,
            size: lock.add(0x18).cast::<u32>().read_unaligned() as usize,
            mode: lock.add(0x3C).read(),
            resource: (!resource.is_null()).then(|| resource_at(resource)),
        }
    }
}

/// In place of `gbuf_ring_lock_write(ring, lock) -> bool` (diagnostics
/// builds): the function (which ends in `tex_lock`, told above), then a
/// lock of a watched ring is told to the open-lock diagnostic.
#[cfg(feature = "diagnostics")]
extern "system" fn ring_locked(ring: usize, lock: *mut u8) -> u64 {
    // SAFETY: as above, two arguments.
    let original: extern "system" fn(usize, *mut u8) -> u64 =
        unsafe { std::mem::transmute(RING_LOCK.load(Ordering::Acquire)) };
    let result = original(ring, lock);
    if result & 0xff != 0 {
        watched_ring_locked(ring, lock);
    }
    result
}

/// A ring lock that succeeded, if the ring is one the open-lock
/// diagnostic watches: its member locked, its members and its counter.
#[cfg(feature = "diagnostics")]
fn watched_ring_locked(ring: usize, lock: *const u8) {
    for (global, name) in &WATCHED_RINGS {
        let global = global.load(Ordering::Relaxed);
        // SAFETY: the title's global, eight bytes in its mapped image.
        if global == 0 || unsafe { (global as *const usize).read_volatile() } != ring {
            continue;
        }
        // SAFETY: the ring the title locked and the lock it passed, alive
        // for this call (`rage_gpu_buffer_ring`: members +0, flags +0x18,
        // counter +0x20; the lock's resource +0x30; a member's memory
        // +0x18).
        unsafe {
            let ring_at = ring as *const u8;
            let count: u8 = if ring_at.add(0x18).cast::<u32>().read_unaligned() & 2 != 0 { 3 } else { 2 };
            let resource = lock.add(0x30).cast::<usize>().read_unaligned();
            let mut members = [0usize; 3];
            let mut member = None;
            for i in 0..count as usize {
                let buffer = ring_at.add(8 * i).cast::<usize>().read_unaligned();
                if buffer != 0 {
                    members[i] = (buffer as *const u8).add(0x18).cast::<usize>().read_unaligned();
                }
                if buffer == resource {
                    member = Some(i as u8);
                }
            }
            let counter = ring_at.add(0x20).cast::<u64>().read_unaligned();
            larp_hle::wcheap::watched_ring_locked(name.load(Ordering::Relaxed), ring, member, members, count, counter);
        }
        return;
    }
}

/// In place of `tex_unlock(lock)`: the end of the write window is told,
/// then the function runs with the lock's mode left for the Unmap it makes
/// (the texture events take it there: `tex_lock` never passes the mode to
/// the API), and the mode is taken back after it.
extern "system" fn tex_unlocking(lock: *mut u8) -> u64 {
    // SAFETY: as above, one argument; `rax` is passed back as it comes.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(TEX_UNLOCK.load(Ordering::Acquire)) };
    // SAFETY: the lock the title passed, alive for this call.
    let l = unsafe { lock_at(lock) };
    larp_hle::wcheap::unlocking(l);
    larp_hle::texevents::unlocking(Some(l.mode));
    let result = original(lock);
    larp_hle::texevents::unlocking(None);
    result
}

/// In place of `gbuf_release(buffer)`: a buffer on borrowed memory is told
/// released (one that owns its memory is told by `gbuf_release_parts`,
/// which this calls) and a buffer over streamed memory ended, its piece
/// with it (`larp_gpu::pieces`: this is where the title ends a buffer
/// object's resource, from every class's destructor and for an object it
/// makes again); then the function runs.
extern "system" fn buffer_released(buffer: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(BUFFER_RELEASE.load(Ordering::Acquire)) };
    // SAFETY: the buffer the title passed, alive for this call.
    let resource = unsafe { resource_at(buffer) };
    larp_hle::pieces::ended(buffer as usize, resource.memory);
    larp_hle::wcheap::buffer_releasing(resource);
    original(buffer)
}

/// In place of `gbuf_ring_fill(ring, flags, factory) -> bool`: the buffers
/// created while it runs on this thread are ring members.
extern "system" fn ring_filled(ring: *mut u8, flags: u32, factory: *const u8) -> u64 {
    // SAFETY: as above, three arguments; `rax` passed back.
    let original: extern "system" fn(*mut u8, u32, *const u8) -> u64 =
        unsafe { std::mem::transmute(RING_FILL.load(Ordering::Acquire)) };
    larp_hle::wcheap::ring_filling(true);
    let result = original(ring, flags, factory);
    larp_hle::wcheap::ring_filling(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// taken (at most three arguments; the four argument registers are passed
/// as found): the ring members made while it runs on this thread are the
/// GPU's.
extern "system" fn taken_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TAKEN_RINGS[N].load(Ordering::Acquire)) };
    larp_hle::wcheap::taken_rings_making(true);
    let result = original(a, b, c, d);
    larp_hle::wcheap::taken_rings_making(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// buffer objects despite their bind (at most three arguments; the four
/// argument registers are passed as found): the ring members made while it
/// runs on this thread are in the CPU-written class.
extern "system" fn object_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(OBJECT_RINGS[N].load(Ordering::Acquire)) };
    larp_hle::wcheap::object_rings_making(true);
    let result = original(a, b, c, d);
    larp_hle::wcheap::object_rings_making(false);
    result
}

/// In place of counted fill `N` (at most two arguments; the four argument
/// registers are passed as found): the lock of its buffer, closed while it
/// runs on this thread, sends what the count says and not the whole.
extern "system" fn counted_filled<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(COUNTED_FILLS[N].load(Ordering::Acquire)) };
    larp_hle::filled::counted_filling(N, a as usize, || original(a, b, c, d))
}

/// In place of `rt_scene_fill` (at most four arguments): the same for the
/// rings it fills.
extern "system" fn scene_filled(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(SCENE_FILL.load(Ordering::Acquire)) };
    larp_hle::filled::scene_filling(|| original(a, b, c, d))
}

/// The fills that say how much they wrote (`larp_gpu::filled`): without a
/// hook, or with `LARP_FILLED_PART` off, their buffers go up as at any close.
fn counted_fills(writes: &larp_game::hooks::WcHeapWrites, base: usize) {
    use larp_game::hooks::FilledTo;
    use larp_hle::filled;
    if !filled::on() {
        return;
    }
    for (i, f) in writes.counted_fills.iter().enumerate() {
        let to = match f.to {
            FilledTo::Buffer(at) => filled::To::Buffer(at),
            FilledTo::Ring(at) => filled::To::Ring(at),
        };
        filled::counted(i, filled::Count { to, filled: f.filled, mask: f.mask, item: f.item });
    }
    let rings = writes.scene_fill.rings.iter().map(|r| filled::RingCount {
        ring: base + r.ring,
        counts: r.counts.map(|(at, size)| (base + at, size)),
        item: r.item,
    });
    filled::scene_rings(rings.collect());
    let hooks = [
        (&writes.counted_fills[0].fill, counted_filled::<0> as *const () as usize, &COUNTED_FILLS[0]),
        (&writes.counted_fills[1].fill, counted_filled::<1> as *const () as usize, &COUNTED_FILLS[1]),
        (&writes.scene_fill.fill, scene_filled as *const () as usize, &SCENE_FILL),
    ];
    for (f, hook, original) in hooks {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a counted fill at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a counted fill at title+{:#x} not placed: {e}; its buffers are read whole (write-combined heap)",
                f.rva
            ),
        }
    }
}

/// In place of `gbuf_release_parts(parts)`: the buffer's memory is told
/// released, then the function gives it back.
extern "system" fn buffer_parts_released(parts: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_PARTS.load(Ordering::Acquire)) };
    // SAFETY: the parts record the title passed, alive for this call.
    let (memory, cpu_kind) =
        unsafe { (parts.add(0x18).cast::<u64>().read_unaligned() as usize, parts.add(0x10).read()) };
    larp_hle::wcheap::released(memory, cpu_kind);
    original(parts)
}

/// Detours the write-combined heap's write windows (`gbuf_ring_lock_write`,
/// `tex_unlock`) and its buffers' release in the image at `base`, if it is
/// a build we have them for, and has the replacements of `tex_lock` and
/// `gbuf_create_resource` tell their events (`crate::pieces`): what they
/// say makes buffers there final for the host copies
/// (`larp_gpu::wcheap`). Call before the title runs.
pub fn wcheap_final(blake3_hex: &str, base: usize) {
    let Some(writes) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.wcheap) else {
        tracing::warn!("hook: none for this build (write-combined heap): nothing in the write-combined heap is final");
        return;
    };
    // The ends first: the release (without it a range would stay final
    // over memory handed to another owner), the unlock, then the lock's
    // event and the ring fill, then the creation's event. A failure leaves
    // the rest unplaced, and what is placed makes nothing final without
    // what follows it. The ring fill goes before the creation's event:
    // without it a ring member could not be told apart from a buffer the GPU
    // is given, and no creation is seen.
    let detours = [
        ("gbuf_release_parts", &writes.release, buffer_parts_released as *const () as usize, &RELEASE_PARTS),
        ("tex_unlock", &writes.unlock, tex_unlocking as *const () as usize, &TEX_UNLOCK),
        ("gbuf_ring_fill", &writes.ring_fill, ring_filled as *const () as usize, &RING_FILL),
    ];
    for (i, (name, f, hook, original)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed \
                     (write-combined heap)",
                    f.rva
                );
                if i == 2 {
                    crate::pieces::wcheap_hooked(false);
                }
                return;
            }
        }
    }
    crate::pieces::wcheap_hooked(true);
    // The rings whose members are taken: without a hook its rings'
    // members are mirrored ring members, as every other ring's.
    let hooks = [
        taken_rings_made::<0> as *const () as usize,
        taken_rings_made::<1> as *const () as usize,
        taken_rings_made::<2> as *const () as usize,
        taken_rings_made::<3> as *const () as usize,
    ];
    for ((f, hook), original) in writes.taken_rings.iter().zip(hooks).zip(&TAKEN_RINGS) {
        // SAFETY: as above.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of taken rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of taken rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The rings whose members are buffer objects: without a hook its rings'
    // members are mirrored ring members, as every other ring's with a
    // copy-destination bind.
    let hooks = [object_rings_made::<0> as *const () as usize];
    for ((f, hook), original) in writes.object_rings.iter().zip(hooks).zip(&OBJECT_RINGS) {
        // SAFETY: as above.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of object rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of object rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    counted_fills(&writes, base);
    // The open-lock diagnostic's rings and its detour of the ring lock.
    #[cfg(feature = "diagnostics")]
    {
        let watched = &writes.watched_rings;
        for ((global, name), &rva) in WATCHED_RINGS.iter().zip(watched.rings) {
            global.store(base + rva, Ordering::Relaxed);
            name.store(rva, Ordering::Relaxed);
        }
        larp_hle::wcheap::watch_rings(larp_hle::wcheap::RingWatch {
            tls_index: larp_loader::title_tls_index(),
            flags_at: watched.thread_flags,
            flags_mask: watched.thread_mask,
            live_counter: base + watched.live_counter,
            snapshot_counter: base + watched.snapshot_counter,
        });
        let f = &writes.ring_lock;
        let hook = ring_locked as *const () as usize;
        // SAFETY: as above.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &RING_LOCK) } {
            Ok(()) => tracing::debug!("hook: gbuf_ring_lock_write at title+{:#x} (write-combined heap, diagnostics)", f.rva),
            Err(e) => tracing::debug!(
                "hook: gbuf_ring_lock_write at title+{:#x} not placed: {e}; the watched rings' line is empty \
                 (write-combined heap, diagnostics)",
                f.rva
            ),
        }
    }
    // The release of a buffer on borrowed memory: without it no such
    // buffer is registered (`larp_gpu::wcheap::created_borrowed`), and
    // a piece ends only when its object is made again or the allocator
    // takes its memory back (so too where a failure above left this
    // unplaced).
    let f = &writes.buffer_release;
    let hook = buffer_released as *const () as usize;
    // SAFETY: as above.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &BUFFER_RELEASE) } {
        Ok(()) => {
            larp_hle::wcheap::borrowed_releases_seen();
            tracing::debug!("hook: gbuf_release at title+{:#x} (write-combined heap; a piece's end)", f.rva);
        }
        Err(e) => tracing::warn!(
            "hook: gbuf_release at title+{:#x} not placed: {e}; no buffer on borrowed memory is registered \
             (write-combined heap), and no piece ends with its buffer object",
            f.rva
        ),
    }
}

/// The title's upscaler pick as it was, and where its caps are.
static PICK_MODE: AtomicUsize = AtomicUsize::new(0);
static UPSCALER_CAPS: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_upscaler_pick_mode() -> u32`: the function itself,
/// then where it picked the title's own upscaler (6) on a device that is
/// not a Series S, FidelityFX (7) under the same condition on the caps as
/// its Series S branch (0x40), read after the call (it fills them on first
/// use), while the settings have DLSS or FSR as the title last took them
/// (`larp_gpu::dlss` `answers`). FidelityFX is then answered by that.
extern "system" fn upscaler_mode_picked() -> u32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns the mode in eax.
    let original: extern "system" fn() -> u32 = unsafe { std::mem::transmute(PICK_MODE.load(Ordering::Acquire)) };
    let picked = original();
    // SAFETY: the title's global, a byte in its mapped image.
    let caps = unsafe { (UPSCALER_CAPS.load(Ordering::Relaxed) as *const u8).read_volatile() };
    let answered = if picked == 6 && caps & 0x40 != 0 && larp_hle::dlss::answers() { 7 } else { picked };
    larp_hle::dlss::mode_picked(picked, answered);
    answered
}

/// The title's viewport records, as addresses ([`camera_source`]).
static VIEWPORTS: std::sync::OnceLock<(larp_game::hooks::Viewports, usize, u32)> = std::sync::OnceLock::new();

/// The calling thread's block of the title's static thread-local data.
/// The title's code reads it as slot 0 of the thread's TLS array (it was
/// built as the process's executable); the loader maps the title as a
/// library with a TLS index of its own and redirects those loads
/// (`larp_loader::title_tls_index`), so code of ours that does what a
/// title function does takes the block from that index. Slot 0 is another
/// module's block: a write at a title offset there lands past its end, in
/// whatever the heap put behind it.
pub(crate) fn title_tls_block() -> usize {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    let index = larp_loader::title_tls_index().unwrap_or(0) as usize;
    // SAFETY: the array has a slot for every TLS index of the process.
    unsafe { ((array + index * 8) as *const usize).read() }
}

/// The camera of the frame the calling thread draws, from the title's
/// viewport record: the one `pass_postfx_chain_q` takes its upscaler's
/// planes and field of view from, picked as it picks it (by the thread's
/// flags). For frame generation (`larp_gpu::dlssfg`), which checks it
/// against the dispatch.
fn camera() -> Option<larp_hle::dlssfg::Camera> {
    let (v, base, tls_index) = VIEWPORTS.get()?;
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    if array == 0 {
        return None;
    }
    // SAFETY: the thread's TLS array and, if the thread has one, the
    // title's static block in it (the dispatch is recorded by a thread of
    // the title's); the title's globals in its mapped image, the index
    // bounded so that the record read is inside it.
    unsafe {
        let block = ((array + 8 * *tls_index as usize) as *const usize).read();
        if block == 0 {
            return None;
        }
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(larp_hle::dlssfg::Camera { matrix, near, far, fov_degrees, aspect })
    }
}

/// Gives frame generation the title's camera, if this build's viewport
/// records are known; false if not. Call before the title runs.
pub fn camera_source(blake3_hex: &str, base: usize) -> bool {
    let Some(viewports) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.viewports) else {
        return false;
    };
    let Some(tls_index) = larp_loader::title_tls_index() else {
        return false;
    };
    let _ = VIEWPORTS.set((viewports, base, tls_index));
    larp_hle::dlssfg::set_camera_source(camera);
    true
}

/// The FidelityFX object's render size as it was.
static FSR_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);

/// The frame reset's callback that sets the sizes, as it was.
static RESET_SIZES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_reset_cb_output_render_size()`: what the settings ask
/// of the upscaler is taken (`larp_gpu::dlss` `resetting`), then the function
/// itself, which asks the upscaler's pick and render size, as does every
/// callback of the reset after it.
extern "system" fn reset_sizes() {
    larp_hle::dlss::resetting();
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns nothing.
    let original: extern "system" fn() = unsafe { std::mem::transmute(RESET_SIZES.load(Ordering::Acquire)) };
    original()
}

/// `frame_reset_raise()` and `frame_reset_asked()` as they were.
static RESET_RAISE: AtomicUsize = AtomicUsize::new(0);
static RESET_ASKED: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_reset_raise()` (the frame reset object's slot 0x98,
/// which the settings manager's set calls for a change of its restart
/// list on the thread that hands the change over): the request is raised
/// on the render thread as it begins its next frame
/// (`larp_hle::settings::defer_frame_reset`), as the upscaler's own is; the
/// function itself where that thread's frame begins are not seen yet.
/// Placed only with `LARP_FRAME_RESET_DEFER=1`.
extern "system" fn frame_reset_raised() {
    if larp_hle::settings::defer_frame_reset() {
        return;
    }
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which reads no argument and returns nothing.
    let original: extern "system" fn() = unsafe { std::mem::transmute(RESET_RAISE.load(Ordering::Acquire)) };
    original()
}

/// In place of `frame_reset_asked()` (slot 0xA0): the request as it is, or
/// one waiting for the render thread's next frame begin.
extern "system" fn frame_reset_is_asked() -> u8 {
    // SAFETY: as in `frame_reset_raised`; the function returns the byte in
    // `al`.
    let original: extern "system" fn() -> u8 = unsafe { std::mem::transmute(RESET_ASKED.load(Ordering::Acquire)) };
    let asked = original() & 1;
    asked | u8::from(larp_hle::settings::frame_reset_deferred())
}

/// In place of `frame_upscaler_fsr_render_size`: the function itself, then
/// a render size of ours over its results. On a device that is not a
/// Series S the function gives the output size, which no state of the
/// title renders at (its own upscaler renders at 0.6667 of the output on
/// both consoles, its Series S branch here too) and whose render targets
/// the title's write-combined heap has no room for.
/// The render size on the path DLSS or FSR answers is the part of the output size
/// the settings ask for, on the title's grid (`larp_gpu::dlss`
/// `render_size`); the title's own on its consoles is 0.6667, DLSS Quality.
extern "system" fn fsr_render_size(fsr: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    type Original = extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32;
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let original: Original = unsafe { std::mem::transmute(FSR_RENDER_SIZE.load(Ordering::Acquire)) };
    original(fsr, width, height, out_width, out_height);
    let (w, h) = larp_hle::dlss::render_size(out_width, out_height);
    // SAFETY: the two results the title's function has just written.
    unsafe {
        width.write(w);
        height.write(h);
    }
    h
}

/// The title's own upscaler's render size and resolve size as they were
/// (the render scale counts with the upscaler off). Port of larpcity larp acbe232e (#5288), GPL-3.0.
static OWN_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);
static OWN_RESOLVE_SIZE: AtomicUsize = AtomicUsize::new(0);
/// Whether both detours are placed: until then (or if one could not be)
/// each passes the title's sizes through, so the render size is never
/// changed without the resolve size.
static OWN_BOTH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The render size last said (width in the high half), so that a line is
/// written only when it changes.
static OWN_SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

type OwnSize = extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32;

/// In place of the title's own upscaler's (TAA2) render size: the function
/// itself, which gives two thirds of the output whatever the render scale
/// says, then, where the settings set the render scale, that part of the
/// output size (`larp_gpu::dlss` `own_sizes`).
extern "system" fn own_render_size(this: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let original: OwnSize = unsafe { std::mem::transmute(OWN_RENDER_SIZE.load(Ordering::Acquire)) };
    let result = original(this, width, height, out_width, out_height);
    if width.is_null() || height.is_null() {
        return result;
    }
    // SAFETY: the two results the title's function has just written, not null.
    let title = unsafe { (width.read(), height.read()) };
    let taken = own_sizes_if_both(out_width, out_height).map(|(render, _)| render);
    if let Some((w, h)) = taken {
        // SAFETY: as above.
        unsafe {
            width.write(w);
            height.write(h);
        }
    }
    let (w, h) = taken.unwrap_or(title);
    let said = (u64::from(w as u32) << 32) | u64::from(h as u32);
    if OWN_SAID.swap(said, Ordering::Relaxed) != said {
        tracing::info!(
            "upscaler: the title's own renders at {w}x{h} of a {out_width}x{out_height} output ({})",
            if taken.is_some() {
                format!("the render scale set; the title's own would be {}x{}", title.0, title.1)
            } else {
                "the title's own scale; set the render scale to change it".to_owned()
            }
        );
    }
    result
}

/// In place of the title's own upscaler's resolve size: the function
/// itself (two thirds of the output on a Series X), then the whole output
/// where the settings set the render scale, as FidelityFX resolves.
extern "system" fn own_resolve_size(this: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let original: OwnSize = unsafe { std::mem::transmute(OWN_RESOLVE_SIZE.load(Ordering::Acquire)) };
    let result = original(this, width, height, out_width, out_height);
    if width.is_null() || height.is_null() {
        return result;
    }
    if let Some((_, (w, h))) = own_sizes_if_both(out_width, out_height) {
        // SAFETY: the two results the title's function has just written, not null.
        unsafe {
            width.write(w);
            height.write(h);
        }
    }
    result
}

/// The sizes the settings set (`larp_gpu::dlss` `own_sizes`), but only
/// once both detours are placed.
fn own_sizes_if_both(out_width: i32, out_height: i32) -> Option<((i32, i32), (i32, i32))> {
    if !OWN_BOTH.load(Ordering::Acquire) {
        return None;
    }
    larp_hle::dlss::own_sizes(out_width, out_height)
}

/// The first of `fs` whose code in the image at `base` is not the code its
/// detour was written for, if any.
fn first_other_code<'a>(base: usize, fs: &[&'a larp_game::hooks::Function]) -> Option<&'a larp_game::hooks::Function> {
    fs.iter().copied().find(|f| {
        // SAFETY: the caller's image is mapped at `base`, and each entry
        // lies in its code.
        unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) != f.entry }
    })
}

/// Detours the title's own upscaler's render and resolve sizes in the
/// image at `base`, so that a render scale set in the settings counts on
/// that path. Both or neither: both entries are checked before either is
/// placed, and the sizes change only once both are. False if they do not,
/// which leaves the title's sizes. Call before the title runs.
pub fn own_upscaler_sizes(base: usize, mode: &larp_game::hooks::UpscalerMode) -> bool {
    if let Some(f) = first_other_code(base, &[&mode.own_render_size, &mode.own_resolve_size]) {
        tracing::warn!(
            "upscaler: the title's own upscaler's sizes not placed: the code at title+{:#x} is not the code the \
             hook was written for; it renders at two thirds of the output whatever the render scale",
            f.rva
        );
        return false;
    }
    for (f, entry, slot, name) in [
        (&mode.own_render_size, own_render_size as *const () as usize, &OWN_RENDER_SIZE, "render size"),
        (&mode.own_resolve_size, own_resolve_size as *const () as usize, &OWN_RESOLVE_SIZE, "resolve size"),
    ] {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, slot) } {
            Ok(()) => tracing::debug!("hook: the title's own upscaler's {name} at title+{:#x}: the render scale set", f.rva),
            Err(e) => {
                // A detour placed before this one passes the sizes through:
                // `OWN_BOTH` stays false.
                tracing::warn!(
                    "upscaler: the title's own upscaler's {name} at title+{:#x} not placed: {e}; it renders at two \
                     thirds of the output whatever the render scale",
                    f.rva
                );
                return false;
            }
        }
    }
    OWN_BOTH.store(true, Ordering::Release);
    true
}

/// Detours the title's upscaler pick in the image at `base` so that the
/// FidelityFX path is taken (`LARP_UPSCALER`), and that path's render size;
/// false if not placed, which leaves the pick as it was. Call before the
/// title runs.
pub fn upscaler_mode(base: usize, mode: &larp_game::hooks::UpscalerMode) -> bool {
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    // The render size first: the path is not taken without it.
    let f = &mode.render_size;
    let entry = fsr_render_size as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &FSR_RENDER_SIZE) } {
        Ok(()) => tracing::debug!(
            "hook: frame_upscaler_fsr_render_size at title+{:#x} (LARP_UPSCALER): the settings' part of the output size",
            f.rva
        ),
        Err(e) => {
            println!("dlss           not used: frame_upscaler_fsr_render_size at title+{:#x} not placed: {e}", f.rva);
            larp_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            return false;
        }
    }
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x} (LARP_UPSCALER): the FidelityFX path, answered by DLSS or FSR",
                f.rva
            );
            // The frame reset last: a change of the settings while the
            // title runs needs it, the start does not.
            let f = &mode.reset_sizes;
            let entry = reset_sizes as *const () as usize;
            // SAFETY: as above.
            match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &RESET_SIZES) } {
                Ok(()) => {
                    larp_hle::dlss::reset_hooked(base + mode.reset_request);
                    larp_hle::settings::reset_request_at(base + mode.reset_request);
                    tracing::debug!(
                        "hook: frame_reset_cb_output_render_size at title+{:#x} (LARP_UPSCALER): the settings' \
                         upscaler and render size taken at the title's frame reset",
                        f.rva
                    );
                    // With LARP_FRAME_RESET_DEFER=1, the title's own raise
                    // of the request, then its test (the raise without the
                    // test would answer "not asked" between a raise and the
                    // render thread's next frame).
                    if !larp_hle::settings::frame_reset_defer_wanted() {
                        return true;
                    }
                    let (raise, asked) = (&mode.reset_raise, &mode.reset_asked);
                    // SAFETY: as above.
                    let placed = unsafe {
                        larp_loader::detour(
                            base + asked.rva,
                            asked.entry,
                            asked.rip_relative,
                            frame_reset_is_asked as *const () as usize,
                            &RESET_ASKED,
                        )
                        .and_then(|()| {
                            larp_loader::detour(
                                base + raise.rva,
                                raise.entry,
                                raise.rip_relative,
                                frame_reset_raised as *const () as usize,
                                &RESET_RAISE,
                            )
                        })
                    };
                    match placed {
                        Ok(()) => tracing::debug!(
                            "hook: frame_reset_raise at title+{:#x}, frame_reset_asked at title+{:#x}: the title's \
                             own frame reset requests raised on the render thread as it begins a frame",
                            raise.rva,
                            asked.rva
                        ),
                        Err(e) => tracing::warn!(
                            "frame reset: frame_reset_raise or frame_reset_asked not placed: {e}; the title raises its \
                             own requests on the thread that asks"
                        ),
                    }
                }
                Err(e) => tracing::warn!(
                    "upscaler: frame_reset_cb_output_render_size at title+{:#x} not placed: {e}; a change of upscaler \
                     or its render size waits for the next start",
                    f.rva
                ),
            }
            true
        }
        Err(e) => {
            println!("dlss           not used: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            larp_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            false
        }
    }
}

/// `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` as they were.
static BVH_ALLOC: AtomicUsize = AtomicUsize::new(0);
static BVH_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer's card address
/// (`larp_gpu::bvh::structure_block`), or what the function as it was makes, a block of the
/// write-combined heap.
extern "system" fn bvh_alloc(size: u64) -> u64 {
    larp_hle::bvh::structure_block(size, |size| {
        // SAFETY: the function as it was, which takes the size and returns the address.
        let original: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute(BVH_ALLOC.load(Ordering::Acquire)) };
        original(size)
    })
}

/// In place of `xmem_free_bvh(memory)`: the layer ends what it holds at the address
/// (`larp_gpu::bvh::structure_freed`), then the function as it was gives the memory back
/// unless it was a buffer of the layer's. The function returns nothing (it ends in jumps to
/// the two frees, or returns what a test left in `rax`; the callers read in the database call
/// it for nothing back), so 0 stands for it when it does not run.
extern "system" fn bvh_freed(memory: u64) -> u64 {
    if !larp_hle::bvh::structure_freed(memory) {
        return 0;
    }
    // SAFETY: the function as it was, which takes the address; its `rax` is passed back.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(BVH_FREE.load(Ordering::Acquire)) };
    original(memory)
}

/// Detours `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` in the image at `base`, both or
/// neither (both entries compared first), and gives `larp_gpu::bvh` the structure arena's
/// global and the allocation-failure counts. True when both are in place: only then may the
/// builder's imports be hooked (`run.rs` `bvh_builder`), so that the title's structure memory
/// is the layer's buffers exactly when the layer builds the title's structures. Until the
/// imports are hooked the detours run the functions as they were. Call before the title runs.
pub fn bvh_memory(blake3_hex: &str, base: usize) -> bool {
    let hooks = larp_game::hooks::hooks(blake3_hex);
    let (Some(alloc), Some(free), Some(arena)) =
        (hooks.and_then(|h| h.bvh_alloc), hooks.and_then(|h| h.bvh_free), hooks.and_then(|h| h.bvh_arena))
    else {
        tracing::warn!("hook: none for this build (xmem_alloc_wc_256_or_break, xmem_free_bvh, g_mem_bvh_arena_q)");
        return false;
    };
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = [("xmem_alloc_wc_256_or_break", alloc), ("xmem_free_bvh", free)]
        .into_iter()
        .find(|(_, f)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f)) = differs {
        tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva);
        return false;
    }
    larp_hle::bvh::arena_at(base + arena, hooks.and_then(|h| h.bvh_alloc_fail).map(|rva| base + rva));
    let placed = [
        ("xmem_alloc_wc_256_or_break", alloc, bvh_alloc as *const () as usize, &BVH_ALLOC),
        ("xmem_free_bvh", free, bvh_freed as *const () as usize, &BVH_FREE),
    ];
    for (name, f, hook, original) in placed {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry
        // compared above, and no title code runs yet. A detour placed before the other fails
        // runs the function as it was until the imports are hooked, which they then are not.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (host ray tracing)", f.rva),
            Err(e) => {
                tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                return false;
            }
        }
    }
    true
}

/// `desc_view_pool_free` as it was.
static VIEW_POOL_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `desc_view_pool_free(slot)`: the layer is told that the
/// slot is no texture's any more; the slot's record is made to read as no
/// view and the slot is held back from the title's pool until no list in
/// flight can name it, when the function as it was pushes it
/// (`larp_gpu::slotfree`); then the layer is told that the slot holds no
/// view (`larp_gpu::descriptor`). The function's `rax` was its
/// compare-and-exchange's leftover, which no caller reads:
/// `desc_view_free_slot` and `gbuf_release_parts` return nothing, and
/// `desc_view_free_slot_nocheck` leaves `rax` as it came when the view has
/// no slot.
extern "system" fn view_pool_freed(slot: u64) -> u64 {
    larp_hle::view_slot_freeing(slot);
    larp_hle::slotfree::defer(slot);
    larp_hle::view_slot_freed(slot);
    0
}

/// Detours `desc_view_pool_free` in the image at `base`, if it is a build
/// we have it for: a view slot the title frees is told to the layer, which
/// no device call does. Call before the title runs.
pub fn view_pool_free(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a freed view slot is found by the sweep of the buffer views picked by index";
    let Some(f) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.view_pool_free) else {
        tracing::warn!("hook: none for this build (desc_view_pool_free): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, view_pool_freed as *const () as usize, &VIEW_POOL_FREE) } {
        Ok(()) => {
            larp_hle::slotfree::placed(VIEW_POOL_FREE.load(Ordering::Acquire));
            tracing::debug!("hook: desc_view_pool_free at title+{:#x} (freed view slots, held back from the pool)", f.rva);
        }
        Err(e) => tracing::warn!("hook: desc_view_pool_free at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// In place of `tex_stream_band_from_thresholds(d2, thresholds, n, scale)`:
/// the title's band (`larp_game::hooks` `Hooks::stream_band` has its
/// rule), less the levels the texture detail asks for
/// (`larp_hle::cardmem::band_drop`), at least 0.
///
/// The title asks for a texture's levels by band, one mip level a band, 3
/// the finest, from its distance against thresholds four times apart (two
/// times in distance). So every band less k is every streamed texture asked
/// for k levels coarser at every distance: the finest k levels of those
/// near the camera, and as far out as their bands reach. Scaling the
/// thresholds instead (the title's free-memory scale, the view's scale
/// terms) moves the bands outward but leaves the nearest textures whole, and
/// misses paths that build thresholds without that term or shrinks the
/// range of entities streamed at all. The title drops the
/// levels through its own jobs and sets its own views; a texture whose
/// class has fewer levels is capped by the title after this, as before.
extern "system" fn stream_band(d2: f32, thresholds: *const f32, n: u32, scale: f32) -> u32 {
    let x = d2 * scale;
    // With none the title reads nothing (the pointer need not be one).
    let i = if n == 0 {
        0
    } else {
        // SAFETY: the title's `n` thresholds, as the function it replaces
        // reads them.
        let thresholds = unsafe { std::slice::from_raw_parts(thresholds, n as usize) };
        thresholds.iter().position(|&t| t > x).unwrap_or(n as usize)
    };
    let band = 3u32.saturating_sub(i as u32);
    // The player's texture detail, our pressure's uniform levels, or (with
    // `LARP_STREAM_PRESSURE=1`) the streaming pressure's thinning by distance
    // where that asks for more (`larp_hle::cardmem::band_drop`; larpcity/larp #5690).
    band.saturating_sub(larp_hle::cardmem::band_drop(band))
}

/// Replaces the title's band choice of streamed textures in the image at
/// `base` ([`stream_band`]), if it is a build we have it for: the texture
/// detail of the menu then takes effect. Call before the title runs.
pub fn stream_band_choice(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the texture detail option does nothing";
    let Some(f) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_band) else {
        tracing::warn!("hook: none for this build (tex_stream_band_from_thresholds): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry compared by
    // the call; the replacement has the function's signature and no title code runs yet.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, stream_band as *const () as usize) } {
        Ok(()) => {
            larp_hle::cardmem::texture_drop_placed();
            tracing::debug!("hook: tex_stream_band_from_thresholds at title+{:#x} replaced (texture detail)", f.rva);
        }
        Err(e) => tracing::warn!("hook: tex_stream_band_from_thresholds at title+{:#x} not replaced: {e}; {WITHOUT}", f.rva),
    }
}

/// `frame_settings_mgr_apply` and `frame_settings_mgr_update` as they were.
static SETTINGS_APPLY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static SETTINGS_UPDATE: AtomicUsize = AtomicUsize::new(0);
/// `frame_settings_mgr_needs_update` as it was.
static SETTINGS_ASK: AtomicUsize = AtomicUsize::new(0);
/// `frame_settings_mgr_set` as it was.
static SETTINGS_SET: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_settings_mgr_set(manager, settings)`: a change the
/// title's Settings screen hands over keeps the fields of the title's
/// restart list out (they wait for the next start,
/// `larp_hle::settings::screen_set`); the set then takes the block, or
/// our copy of it, as it would. `al` returned.
extern "system" fn settings_set(manager: usize, settings: usize) -> u64 {
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_SET.load(Ordering::Acquire)) };
    // SAFETY: the title's settings manager and the block it is handed.
    match unsafe { larp_hle::settings::screen_set(manager, settings as *const u8) } {
        // The set copies the block and does not keep it.
        Some(copy) => original(manager, copy.as_ptr() as usize),
        None => original(manager, settings),
    }
}

/// In place of `frame_settings_mgr_apply(manager, settings, flag)`: the
/// layer's settings go into the block (`larp_hle::settings`), then the
/// function applies it. Every reader of the settings reads them from the
/// block this makes current.
extern "system" fn settings_applied(manager: usize, settings: usize, flag: u32) -> u64 {
    // SAFETY: the title's settings block, 0x6F8 bytes, which it is about to
    // read whole on this thread.
    unsafe { larp_hle::settings::applying(settings as *mut u8) };
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize, u32) -> u64 =
        unsafe { std::mem::transmute(SETTINGS_APPLY.load(Ordering::Acquire)) };
    original(manager, settings, flag)
}

/// In place of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted (`larp_hle::settings`). The function takes its one
/// argument in rcx and returns in al.
#[cfg(feature = "diagnostics")]
extern "system" fn settings_updated(manager: usize) -> u64 {
    // SAFETY: the title's settings manager.
    unsafe { larp_hle::settings::updating(manager) };
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_UPDATE.load(Ordering::Acquire)) };
    original(manager)
}

/// In place of `frame_settings_mgr_needs_update(manager)`, the condition
/// of the update's node: a change of the layer's settings that takes
/// effect in this run goes to the manager's set first
/// (`larp_hle::settings::asking`), then the condition answers with what
/// the set left pending. One argument in rcx; `al` returned.
extern "system" fn settings_asked(manager: usize) -> u64 {
    // SAFETY: the title's settings manager, at the entry of its update's
    // condition.
    unsafe { larp_hle::settings::asking(manager) };
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_ASK.load(Ordering::Acquire)) };
    original(manager)
}

/// `settings_menu_row_init` as it was.
static MENU_ROW: AtomicUsize = AtomicUsize::new(0);

/// In place of `settings_menu_row_init(row, source)`: the row as the
/// title makes it, then given its text and, with `LARP_MENU_DUMP=1`,
/// logged (`larp_hle::settings::titlemenu`).
extern "system" fn menu_row_made(row: usize, source: usize) -> usize {
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize) -> usize = unsafe { std::mem::transmute(MENU_ROW.load(Ordering::Acquire)) };
    let made = original(row, source);
    // SAFETY: the row the title just made and its source.
    unsafe { larp_hle::settings::titlemenu::row_made(row, source) };
    made
}

/// `settings_menu_make_row` as it was.
static MENU_MAKE: AtomicUsize = AtomicUsize::new(0);

/// In place of `settings_menu_make_row(source)`: no row for a field the
/// graphics tab leaves out (`larp_hle::settings::titlemenu::row_wanted`),
/// which the screen skips as it skips a member without a row; else the
/// row as the title makes it. Its argument registers passed on as they
/// came.
extern "system" fn menu_row_make(source: usize, a: usize, b: usize, c: usize) -> usize {
    if !larp_hle::settings::titlemenu::row_wanted(source) {
        return 0;
    }
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize =
        unsafe { std::mem::transmute(MENU_MAKE.load(Ordering::Acquire)) };
    original(source, a, b, c)
}

/// `resource_place` as it was.
static RESOURCE_PLACE: AtomicUsize = AtomicUsize::new(0);

/// In place of `resource_place(context, out, keep)`: the resource placed as
/// the title places it, and a text table of the title's among them gets
/// the graphics tab's text (`larp_hle::settings::gfxtext`).
extern "system" fn resource_placed(context: usize, out: usize, keep: usize, d: usize) -> u64 {
    // SAFETY: the title's context, as the function is about to read it.
    let text = unsafe { larp_hle::settings::gfxtext::placing(context) };
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(RESOURCE_PLACE.load(Ordering::Acquire)) };
    let r = original(context, out, keep, d);
    if let Some(header) = text {
        // SAFETY: the context the function was called with, and what
        // `placing` gave for it.
        unsafe { larp_hle::settings::gfxtext::placed(context, header) };
    }
    r
}

/// `settings_menu_add_category` as it was.
static MENU_CATEGORY: AtomicUsize = AtomicUsize::new(0);

/// In place of `settings_menu_add_category(screen, &category, id, label,
/// style)`: the tab as asked, and after the display tab the graphics tab
/// the title's rows name but this build never adds
/// (`larp_hle::settings::titlemenu::GRAPHICS`).
extern "system" fn menu_category_added(screen: usize, category: *const u32, id: u32, label: u32, style: u32) -> usize {
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, *const u32, u32, u32, u32) -> usize =
        unsafe { std::mem::transmute(MENU_CATEGORY.load(Ordering::Acquire)) };
    let made = original(screen, category, id, label, style);
    larp_hle::settings::titlemenu::screen_built(screen);
    // SAFETY: the title's category key, read where its caller put it.
    if unsafe { category.read() } == larp_hle::settings::titlemenu::DISPLAY {
        if larp_hle::settings::titlemenu::graphics_tab() {
            let g = larp_hle::settings::titlemenu::GRAPHICS;
            original(screen, &g.category, g.id, g.label, style);
            larp_hle::settings::titlemenu::graphics_added(screen);
        }
        if larp_hle::settings::nativetabs::enabled() {
            for t in larp_hle::settings::nativetabs::tabs() {
                original(screen, &t.category, t.id, t.label, style);
            }
            larp_hle::settings::nativetabs::tabs_added();
        }
    }
    made
}

/// `settings_menu_fill_tabs` as it was.
static MENU_FILL_TABS: AtomicUsize = AtomicUsize::new(0);

/// In place of `settings_menu_fill_tabs(screen)`: the tabs as the title adds
/// them (the native tabs after its display tab, [`menu_category_added`]),
/// and the native tabs appended if no display tab came
/// (`larp_hle::settings::nativetabs`).
extern "system" fn menu_tabs_filled(screen: usize) -> usize {
    larp_hle::settings::nativetabs::tabs_begin();
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(MENU_FILL_TABS.load(Ordering::Acquire)) };
    let r = original(screen);
    if larp_hle::settings::nativetabs::tabs_missing() {
        let at = match MENU_CATEGORY.load(Ordering::Acquire) {
            0 => larp_hle::settings::nativetabs::add_category_at(),
            trampoline => trampoline,
        };
        // SAFETY: `settings_menu_add_category` (as it was, or the title's own), on the screen
        // whose tabs were just filled.
        let add: extern "system" fn(usize, *const u32, u32, u32, u32) -> usize = unsafe { std::mem::transmute(at) };
        let tabs = larp_hle::settings::nativetabs::tabs();
        for t in &tabs {
            add(screen, &t.category, t.id, t.label, larp_hle::settings::nativetabs::TAB_STYLE);
        }
        tracing::info!("settings menu: no display tab; {} native tabs appended", tabs.len());
    }
    r
}

/// `settings_menu_fill_rows` as it was.
static MENU_FILL_ROWS: AtomicUsize = AtomicUsize::new(0);

/// In place of `settings_menu_fill_rows(page, &category)`: the rows as the
/// title makes them, then a native tab's own.
extern "system" fn menu_rows_filled(page: usize, category: *const u32) -> usize {
    // SAFETY: the caller's category key.
    let key = if category.is_null() { 0 } else { unsafe { category.read() } };
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, *const u32) -> usize = unsafe { std::mem::transmute(MENU_FILL_ROWS.load(Ordering::Acquire)) };
    let r = original(page, category);
    // SAFETY: the page model the title just filled.
    unsafe { larp_hle::settings::nativetabs::filled(page, key) };
    r
}

/// `settings_menu_update` as it was.
static MENU_UPDATE: AtomicUsize = AtomicUsize::new(0);

/// In place of `settings_menu_update(screen)`: after a change of a setting,
/// a native tab's rows synced again and the description refreshed.
extern "system" fn menu_updated(screen: usize) -> usize {
    // SAFETY: the title's Settings screen.
    let refresh = unsafe { larp_hle::settings::nativetabs::before_update(screen) };
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(MENU_UPDATE.load(Ordering::Acquire)) };
    let r = original(screen);
    if refresh {
        // SAFETY: as above.
        unsafe { larp_hle::settings::nativetabs::after_update(screen) };
    }
    r
}

/// `text_lookup` as it was.
static TEXT_LOOKUP: AtomicUsize = AtomicUsize::new(0);

/// In place of `text_lookup(context, hash, flag)`: a native tab's text for
/// one of its keys, else the title's.
extern "system" fn text_looked_up(context: usize, hash: u32, flag: usize) -> usize {
    if let Some(text) = larp_hle::settings::nativetabs::text(hash) {
        return text as usize;
    }
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, u32, usize) -> usize = unsafe { std::mem::transmute(TEXT_LOOKUP.load(Ordering::Acquire)) };
    original(context, hash, flag)
}

/// `settings_menu_restore_row` as it was.
static MENU_RESTORE_ROW: AtomicUsize = AtomicUsize::new(0);

/// In place of `settings_menu_restore_row(screen)` (Restore default, X): on
/// a native tab the focused row is put back by the layer as the title finds
/// it, else the title's restore alone.
extern "system" fn menu_row_restored(screen: usize) -> usize {
    // SAFETY: the title's Settings screen.
    let ours = unsafe { larp_hle::settings::nativetabs::restore_begin(screen) };
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(MENU_RESTORE_ROW.load(Ordering::Acquire)) };
    let r = original(screen);
    if ours {
        larp_hle::settings::nativetabs::restore_end(false);
    }
    r
}

/// `settings_menu_restore_all` as it was.
static MENU_RESTORE_ALL: AtomicUsize = AtomicUsize::new(0);

/// In place of `settings_menu_restore_all(screen)` (Restore all, Y): on a
/// native tab its rows are put back by the layer as the title visits them.
extern "system" fn menu_all_restored(screen: usize) -> usize {
    // SAFETY: the title's Settings screen.
    let ours = unsafe { larp_hle::settings::nativetabs::restore_begin(screen) };
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(MENU_RESTORE_ALL.load(Ordering::Acquire)) };
    let r = original(screen);
    if ours {
        larp_hle::settings::nativetabs::restore_end(true);
    }
    r
}

/// Detours the title's Settings screen in the image at `base`: its tab list
/// gets the graphics tab and the tab's rows their text (unless
/// `LARP_GRAPHICS_TAB=0`), and with `LARP_MENU_DUMP=1` every row it makes
/// is logged.
pub fn settings_menu(blake3_hex: &str, base: usize) {
    let Some(m) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.settings_menu.as_ref()) else {
        tracing::warn!("hook: none for this build (settings_menu): the Settings screen has the title's tabs alone");
        return;
    };
    larp_hle::settings::titlemenu::hooked(base);
    let native = larp_hle::settings::nativetabs::enabled();
    if larp_hle::settings::titlemenu::graphics_tab() || native {
        let f = &m.add_category;
        // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
        // code runs yet.
        match unsafe {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, menu_category_added as *const () as usize, &MENU_CATEGORY)
        } {
            Ok(()) => tracing::debug!("hook: settings_menu_add_category at title+{:#x} (the graphics tab, the native tabs)", f.rva),
            Err(e) => tracing::warn!("hook: settings_menu_add_category at title+{:#x} not placed: {e}; no graphics tab", f.rva),
        }
    }
    if native {
        larp_hle::settings::nativetabs::hooked(base);
        let hooks: [(&larp_game::hooks::Function, usize, &'static AtomicUsize, &str, &str); 6] = [
            (&m.fill_tabs, menu_tabs_filled as *const () as usize, &MENU_FILL_TABS, "settings_menu_fill_tabs", "the native tabs may be missing"),
            (&m.fill_rows, menu_rows_filled as *const () as usize, &MENU_FILL_ROWS, "settings_menu_fill_rows", "the native tabs may be empty"),
            (&m.screen_update, menu_updated as *const () as usize, &MENU_UPDATE, "settings_menu_update", "a change shows when the tab is opened again"),
            (&m.text_lookup, text_looked_up as *const () as usize, &TEXT_LOOKUP, "text_lookup", "the native tabs may be blank"),
            (&m.restore_row, menu_row_restored as *const () as usize, &MENU_RESTORE_ROW, "settings_menu_restore_row", "Restore default leaves the native tabs' rows to the title"),
            (&m.restore_all, menu_all_restored as *const () as usize, &MENU_RESTORE_ALL, "settings_menu_restore_all", "Restore all leaves the native tabs' rows to the title"),
        ];
        for (f, hook, original, name, without) in hooks {
            // SAFETY: as above.
            match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
                Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (the native tabs, LARP_NATIVE_PC_TABS)", f.rva),
                Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {without}", f.rva),
            }
        }
    }
    if larp_hle::settings::titlemenu::graphics_tab() {
        let f = &m.row_make;
        // SAFETY: as above.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, menu_row_make as *const () as usize, &MENU_MAKE) } {
            Ok(()) => tracing::debug!("hook: settings_menu_make_row at title+{:#x} (rows the graphics tab leaves out)", f.rva),
            Err(e) => tracing::warn!("hook: settings_menu_make_row at title+{:#x} not placed: {e}; the graphics tab has every row", f.rva),
        }
        let f = &m.resource_place;
        // SAFETY: as above.
        match unsafe {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, resource_placed as *const () as usize, &RESOURCE_PLACE)
        } {
            Ok(()) => tracing::debug!("hook: resource_place at title+{:#x} (the graphics tab's text)", f.rva),
            Err(e) => tracing::warn!("hook: resource_place at title+{:#x} not placed: {e}; the graphics tab has no text", f.rva),
        }
    }
    if larp_hle::settings::titlemenu::graphics_tab() || larp_hle::settings::titlemenu::dumping() {
        let f = &m.row_init;
        // SAFETY: as above.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, menu_row_made as *const () as usize, &MENU_ROW) } {
            Ok(()) => tracing::debug!("hook: settings_menu_row_init at title+{:#x} (rows' text)", f.rva),
            Err(e) => tracing::warn!("hook: settings_menu_row_init at title+{:#x} not placed: {e}; the graphics tab's rows have no text", f.rva),
        }
    }
}

/// `pass_rain_collision_render_prepare_q` as it was.
static RAIN_PREPARE: AtomicUsize = AtomicUsize::new(0);

/// In place of `pass_rain_collision_render_prepare_q(phase)`: the function
/// copies the phase's view for its depth draws, then the layer copies the
/// height range that goes with that view (`larp_hle::rainrange`).
extern "system" fn rain_collision_prepared(phase: usize) -> u64 {
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(RAIN_PREPARE.load(Ordering::Acquire)) };
    let result = original(phase);
    // SAFETY: the rain collision phase object, whose prepare this is.
    unsafe { larp_hle::rainrange::prepared(phase) };
    result
}

/// In place of `pass_rain_collision_phase_get()` at the height map build's
/// two calls: the load after each reads the copy's top or bottom.
extern "system" fn rain_height_range_read() -> usize {
    larp_hle::rainrange::read()
}

/// Detours the rain collision phase's prepare and retargets the height
/// map build's two reads of the phase's height range in the image at
/// `base`, if it is a build we have them for: the build then turns a
/// frame's depth into heights with the range that depth was drawn with,
/// not with what the next tick has made of it (`larp_hle::rainrange`).
/// Call before the title runs.
pub fn rain_height_range(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the height map's build reads the range as the tick leaves it (heights off for a frame when it changes)";
    let Some(r) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.rain_height_range.as_ref()) else {
        tracing::warn!("hook: none for this build (rain height range): {WITHOUT}");
        return;
    };
    for site in &r.reads {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`.
        if unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, 5) } != site.bytes {
            tracing::warn!("hook: the height map build's call at title+{:#x} is not the code the table names: {WITHOUT}", site.rva);
            return;
        }
    }
    larp_hle::rainrange::hooked(r);
    let f = &r.prepare;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, rain_collision_prepared as *const () as usize, &RAIN_PREPARE)
    } {
        Ok(()) => tracing::debug!("hook: pass_rain_collision_render_prepare_q at title+{:#x} (the height range copied with the view)", f.rva),
        Err(e) => {
            tracing::warn!("hook: pass_rain_collision_render_prepare_q at title+{:#x} not placed: {e}; {WITHOUT}", f.rva);
            return;
        }
    }
    for site in &r.reads {
        // SAFETY: a direct call of this exact image, compared above; the hook has the called
        // function's signature; no title code runs yet.
        match unsafe { larp_loader::call_site(base + site.rva, &site.bytes, rain_height_range_read as *const () as usize) } {
            Ok(()) => tracing::debug!("hook: the height map build's call at title+{:#x} reads the copied height range", site.rva),
            Err(e) => panic!(
                "the height map build's call at title+{:#x} not changed after it was compared: {e}; its two reads would \
                 be of different ranges",
                site.rva
            ),
        }
    }
}

/// Detours the title's settings apply and its settings manager's update
/// in the image at `base`, if it is a build we have them for: the layer's
/// settings (the settings file and the menu, `larp_hle::settings`,
/// among them the frame-rate cap of `LARP_FRAME_RATE`) reach the title
/// at its own points. Call before the title runs, after the settings are
/// loaded.
pub fn settings(blake3_hex: &str, base: usize) {
    let Some(m) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.settings.as_ref()) else {
        tracing::warn!("hook: none for this build (frame_settings_mgr_apply): the title's settings are not changed");
        return;
    };
    let f = &m.apply;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_applied as *const () as usize, &SETTINGS_APPLY)
    } {
        Ok(()) => tracing::debug!("hook: frame_settings_mgr_apply at title+{:#x} (settings)", f.rva),
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_apply at title+{:#x} not placed: {e}; the title's settings are not changed", f.rva);
            return;
        }
    }
    let f = &m.needs_update;
    // SAFETY: as above.
    let live = match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_asked as *const () as usize, &SETTINGS_ASK)
    } {
        Ok(()) => {
            tracing::debug!("hook: frame_settings_mgr_needs_update at title+{:#x} (settings changed while the title runs)", f.rva);
            true
        }
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_needs_update at title+{:#x} not placed: {e}; every change waits for the next start", f.rva);
            false
        }
    };
    let f = &m.set;
    // SAFETY: as above.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_set as *const () as usize, &SETTINGS_SET) } {
        Ok(()) => tracing::debug!("hook: frame_settings_mgr_set at title+{:#x} (the Settings screen's restart-list changes wait)", f.rva),
        Err(e) => tracing::warn!(
            "settings: frame_settings_mgr_set at title+{:#x} not placed: {e}; a restart-list change made in the Settings screen takes the frame reset",
            f.rva
        ),
    }
    #[cfg(feature = "diagnostics")]
    {
        let f = &m.update;
        // SAFETY: as above.
        match unsafe {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_updated as *const () as usize, &SETTINGS_UPDATE)
        } {
            Ok(()) => tracing::debug!("hook: frame_settings_mgr_update at title+{:#x} (counted)", f.rva),
            Err(e) => tracing::debug!("settings: frame_settings_mgr_update at title+{:#x} not placed: {e}; its calls are not counted", f.rva),
        }
    }
    larp_hle::settings::hooked(m, live);
    lod_scale(blake3_hex, base, live);
    // The reflections' guards (`larp_hle::rtguard`): their offsets are for this table's image.
    // SAFETY: the image the table is for, mapped at `base`, before the title runs.
    unsafe { larp_hle::rtguard::install(base, live) };
}

/// Where the title keeps its world LOD scale (`larp_game::hooks::LodScale`), for the hold of
/// the value the settings block's `lod_scale` gets (`larp_hle::light`), once the apply's
/// store is as the table says. The hold runs in the settings manager's update condition
/// (`live`); without it the title's LOD start-up wins.
fn lod_scale(blake3_hex: &str, base: usize, live: bool) {
    let Some(l) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.lod_scale) else {
        tracing::warn!("hook: none for this build (world LOD scale): lod_scale lasts until the title's LOD start-up");
        return;
    };
    let site = base + l.apply_store;
    // SAFETY: inside the mapped image (the table is for this image), read before the title runs.
    let code: [u8; 8] = unsafe { (site as *const [u8; 8]).read_unaligned() };
    let disp = i32::from_le_bytes([code[4], code[5], code[6], code[7]]);
    if code[..4] != [0xC5, 0xFA, 0x11, 0x05] || (l.apply_store as i64 + 8 + i64::from(disp)) as usize != l.scale {
        tracing::warn!("settings: the apply's store of lod_scale is not as expected ({code:02x?}); lod_scale is not held");
        return;
    }
    if !live {
        tracing::warn!("settings: the update's condition is not watched: lod_scale is not held");
        return;
    }
    larp_hle::light::lod_scale_at(base + l.scale);
}

/// Mip streaming's decisions as they were, for the diagnostics counts
/// (`larp_gpu::texevents::mips`): add entry, eligible, lower caps,
/// records' expiry, handle release, record init, owner band (the swap-in's
/// count is taken by its replacement, `crate::mips`).
#[cfg(feature = "diagnostics")]
static MIP_COUNTS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

/// # Safety
/// Slot `i` of [`MIP_COUNTS`] holds the function as it was, of type `F`.
#[cfg(feature = "diagnostics")]
unsafe fn mip_original<F: Copy>(i: usize) -> F {
    let at = MIP_COUNTS[i].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

/// In place of `tex_mip_job_add_entry_q(job, texinfo, target, prio)`:
/// four register arguments, nothing read above its return address; `rax`
/// (0 added, 1 the job's pages, 2 its ring) passed back.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_add_entry(job: u64, texinfo: u64, target: u64, prio: u64) -> u64 {
    use larp_hle::texevents::mips;
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(0) };
    let queued = mips::queued(texinfo as usize);
    let outcome = original(job, texinfo, target, prio);
    mips::asked(texinfo as usize, target as u8, queued, outcome as u32);
    outcome
}

/// In place of `tex_mip_request_eligible_q(class, slot, job, target,
/// force)`: the fifth argument is on the stack and is passed on there;
/// the result is al.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_eligible(class: u64, slot: u64, job: u64, target: u64, force: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(1) };
    let result = original(class, slot, job, target, force);
    larp_hle::texevents::mips::eligible(
        class as u32,
        slot as u16,
        job as usize,
        target as u8,
        force as u8 != 0,
        result as u8 != 0,
    );
    result
}

/// In place of `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi)`.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_lower_caps(saved: u64, shortfall: u64, lo: u64, hi: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(2) };
    let read = || {
        if saved == 0 {
            return 0;
        }
        // SAFETY: the title's i64 the function adds to, alive through its call.
        unsafe { (saved as *const i64).read_unaligned() }
    };
    let before = read();
    let result = original(saved, shortfall, lo, hi);
    larp_hle::texevents::mips::lowered(shortfall as i64, read().wrapping_sub(before));
    result
}

/// In place of `tex_stream_records_expire_q(map)`: the thread marked while
/// it runs.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_expire(map: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(3) };
    larp_hle::texevents::mips::expiring(true);
    let result = original(map);
    larp_hle::texevents::mips::expiring(false);
    result
}

/// In place of `tex_stream_handle_release(&handle)`: a live handle counted
/// before the call (which clears it).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_release(handle: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(4) };
    // SAFETY: the title's handle dword, alive through its own call.
    if handle != 0 && unsafe { (handle as *const u32).read_unaligned() } & 0x1FFF_FFFF != 0 {
        larp_hle::texevents::mips::released();
    }
    original(handle)
}

/// In place of `tex_stream_record_init_q`: seven arguments, the last three
/// on the stack (the sixth a float, passed on by its bits).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_record_init(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(5) };
    larp_hle::texevents::mips::record_made();
    original(a, b, c, d, e, f, g)
}

/// In place of `tex_stream_owner_set_band(owner, band)`: the owner's band
/// (+13 bits 4-6) read before the call.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_set_band(owner: u64, band: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64) -> u64 = unsafe { mip_original(6) };
    // SAFETY: the title's owner, alive through its own call.
    let old = if owner != 0 { (unsafe { (owner as *const u8).add(13).read() } >> 4) & 7 } else { 4 };
    larp_hle::texevents::mips::band_set(old, band as u8);
    original(owner, band)
}

/// Diagnostics builds: detours mip streaming's decisions and the stream
/// records' life in the image at `base`, if it is a build we have them
/// for, for the counts that follow each mip slot and the stream memory's
/// state (`larp_gpu::texevents::mips`). Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn mip_counts(blake3_hex: &str, base: usize) {
    let Some(m) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.mip_counts) else {
        tracing::debug!("hook: none for this build (mip counts): mip slots are not followed");
        return;
    };
    larp_hle::texevents::mips::hooked(larp_hle::texevents::mips::Globals {
        slots: base + m.slots,
        classes: base + m.classes,
        limits: base + m.limits,
        starved: base + m.starved,
        pressure: base + m.pressure,
        reserve: base + m.reserve,
        used: base + m.used,
        budget: base + m.budget,
        step: base + m.step,
        view: base + m.view,
        scales: base + m.scales,
        mip_bias: base + m.mip_bias,
        motion: base + m.motion,
    });
    let detours: [(&str, &larp_game::hooks::Function, usize); 7] = [
        ("tex_mip_job_add_entry_q", &m.add_entry, mip_add_entry as *const () as usize),
        ("tex_mip_request_eligible_q", &m.eligible, mip_eligible as *const () as usize),
        ("tex_stream_budget_lower_caps", &m.lower_caps, mip_lower_caps as *const () as usize),
        ("tex_stream_records_expire_q", &m.expire, mip_expire as *const () as usize),
        ("tex_stream_handle_release", &m.release, mip_release as *const () as usize),
        ("tex_stream_record_init_q", &m.record_init, mip_record_init as *const () as usize),
        ("tex_stream_owner_set_band", &m.set_band, mip_set_band as *const () as usize),
    ];
    for (i, (name, f, hook)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &MIP_COUNTS[i]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (mip counts)", f.rva),
            Err(e) => tracing::debug!("hook: {name} at title+{:#x} not placed: {e} (mip counts)", f.rva),
        }
    }
}

/// `tex_bink_writeback_frame_planes` as it was, and where its player's
/// fields are (`larp_game::hooks::VideoPlanes`).
static WRITEBACK: AtomicUsize = AtomicUsize::new(0);
static VIDEO_FIELDS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];

/// In place of `tex_bink_writeback_frame_planes(player)`: the function
/// itself (it only writes cache lines back), then, as it decides, the
/// present planes of the set just decoded are told to the texture events
/// (`larp_gpu::texevents::video_written`) with their window-A pointers,
/// or why it did nothing. Wrapped: one argument in rcx, nothing read above
/// its return address; the other argument registers are passed on as they
/// come and `rax` is passed back.
extern "system" fn planes_written_back(player: u64, b: u64, c: u64, d: u64) -> u64 {
    use larp_hle::texevents::VideoSkip;
    // SAFETY: the function as it was.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WRITEBACK.load(Ordering::Acquire)) };
    let result = original(player, b, c, d);
    let field = |i: usize| VIDEO_FIELDS[i].load(Ordering::Relaxed);
    let [no_textures_at, state_at, playing, set_at, sets_at, set_stride, plane_stride, sets, planes] =
        std::array::from_fn(field);
    let p = player as *const u8;
    if p.is_null() {
        return result;
    }
    // SAFETY: the player the title passed, alive through its own call; the
    // offsets are the build's (`VideoPlanes`).
    let (no_textures, state) = unsafe { (p.add(no_textures_at).read(), p.add(state_at).read()) };
    if no_textures != 0 {
        larp_hle::texevents::video_skipped(VideoSkip::NoTextures);
        return result;
    }
    if usize::from(state) != playing {
        larp_hle::texevents::video_skipped(VideoSkip::NotPlaying);
        return result;
    }
    // SAFETY: as above.
    let set = unsafe { p.add(set_at).cast::<u32>().read_unaligned() };
    if set as usize >= sets {
        larp_hle::texevents::video_skipped(VideoSkip::SetIndex);
        return result;
    }
    let mut present = Vec::with_capacity(planes);
    for plane in 0..planes {
        // SAFETY: as above: the set's planes, 16 bytes each.
        let (buffer, allocate) = unsafe {
            let at = p.add(sets_at + set_stride * set as usize + plane_stride * plane);
            (at.cast::<u64>().read_unaligned(), at.add(8).cast::<u32>().read_unaligned())
        };
        if allocate != 0 && buffer != 0 {
            present.push((plane as u32, buffer as usize));
        }
    }
    larp_hle::texevents::video_written(pager_windows(), player as usize, set, &present);
    result
}

/// Detours the video player's write-back of a decoded frame's planes in
/// the image at `base`, if it is a build we have it for and the pager's
/// windows are known (`streamed_final` placed its detours: the plane
/// pointers are window-A addresses): each plane of the set just decoded
/// goes up whole into the host textures at its window-B address
/// (`larp_gpu::texevents`). Call after `streamed_final`, before the
/// title runs.
pub fn video_planes(blake3_hex: &str, base: usize) {
    let Some(v) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.video_planes) else {
        tracing::warn!("hook: none for this build (video planes): video planes get no statement of their write-back (texture events)");
        return;
    };
    if WINDOW_GLOBALS[0].load(Ordering::Relaxed) == 0 {
        tracing::warn!(
            "hook: tex_bink_writeback_frame_planes not placed: the pager's windows are not known; video \
             planes get no statement of their write-back (texture events)"
        );
        return;
    }
    let fields = [
        v.no_textures_at,
        v.state_at,
        usize::from(v.playing),
        v.set_at,
        v.sets_at,
        v.set_stride,
        v.plane_stride,
        v.sets as usize,
        v.planes as usize,
    ];
    for (slot, value) in VIDEO_FIELDS.iter().zip(fields) {
        slot.store(value, Ordering::Relaxed);
    }
    let f = &v.writeback;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe {
        larp_loader::detour(base + f.rva, f.entry, f.rip_relative, planes_written_back as *const () as usize, &WRITEBACK)
    } {
        Ok(()) => tracing::debug!("hook: tex_bink_writeback_frame_planes at title+{:#x} (texture events)", f.rva),
        Err(e) => tracing::warn!(
            "hook: tex_bink_writeback_frame_planes at title+{:#x} not placed: {e}; video planes get no \
             statement of their write-back (texture events)",
            f.rva
        ),
    }
}

/// TEMPORARY (phone audio): `aud_speech_line_play_q` and the two speech
/// prepares as they were.
#[cfg(feature = "diagnostics")]
static LINE_PLAY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_SOUND: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_WITH_DSP: AtomicUsize = AtomicUsize::new(0);

/// A title string of at most 96 bytes, or `-` for a null pointer.
#[cfg(feature = "diagnostics")]
fn title_str(at: usize) -> String {
    if at == 0 {
        return "-".into();
    }
    // SAFETY: a string the title reads in the same function.
    let bytes = (0..96).map(|i| unsafe { ((at + i) as *const u8).read() }).take_while(|&b| b != 0);
    String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned()
}

/// In place of `aud_speech_line_play_q(line, params)`: the function, and a
/// line naming the line, its volume type and route, the player index the
/// route set, the result and the speech sound and owner it made, which the
/// prepare lines name.
#[cfg(feature = "diagnostics")]
extern "system" fn speech_line_play(line: usize, params: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(LINE_PLAY.load(Ordering::Acquire)) };
    // SAFETY: the title's line and its sound parameters, which the function reads.
    let ((context, other, kind), route, player) = unsafe {
        let desc = ((line + 48) as *const usize).read();
        let names = if desc == 0 {
            ("-".to_string(), "-".to_string(), u32::MAX)
        } else {
            (
                title_str((desc as *const usize).read()),
                title_str(((desc + 8) as *const usize).read()),
                ((desc + 16) as *const u32).read(),
            )
        };
        (names, ((params + 96) as *const u32).read(), ((params + 404) as *const u8).read())
    };
    let result = original(line, params);
    // SAFETY: as above; the sound the function stored, live unless its state is 6.
    let (sound, owner) = unsafe {
        let sound = ((line + 24) as *const usize).read();
        let live = sound != 0 && ((sound + 532) as *const u32).read() != 6;
        (sound, if live { ((sound + 456) as *const usize).read() } else { 0 })
    };
    tracing::debug!(
        %context,
        %other,
        volume_type = kind,
        route = format_args!("{route:#010x}"),
        player,
        played = result as u8,
        sound = format_args!("{sound:#x}"),
        owner = format_args!("{owner:#x}"),
        "speech line"
    );
    result
}

/// The last result each speech owner's prepare gave, by function.
#[cfg(feature = "diagnostics")]
fn speech_prepared(which: &'static str, owner: usize, slot: usize, result: u32) {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<(&'static str, usize), u32>>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let before = last.get_or_insert_with(Default::default).insert((which, owner), result);
    if before != Some(result) {
        tracing::debug!(
            owner = format_args!("{owner:#x}"),
            slot = format_args!("{slot:#x}"),
            before = ?before,
            result,
            "speech {which}: result changed (0 ready, 1 pending, 2 failed)"
        );
    }
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_sound(owner: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_SOUND.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare", owner, slot, result as u32);
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_with_dsp(owner: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_WITH_DSP.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare with DSP presets", owner, slot, result as u32);
    result
}

/// TEMPORARY (phone audio): detours the title's speech line play and its
/// speech prepares, in a diagnostics build, to log what each line does.
/// Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn speech(blake3_hex: &str, base: usize) {
    let Some(s) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.speech) else {
        tracing::warn!("hook: none for this build (speech): no speech lines are logged");
        return;
    };
    let hooks: [(&str, larp_game::hooks::Function, usize, &AtomicUsize); 3] = [
        ("aud_speech_line_play_q", s.line_play, speech_line_play as *const () as usize, &LINE_PLAY),
        ("aud_speech_prepare_sound_q", s.prepare_sound, speech_prepare_sound as *const () as usize, &PREPARE_SOUND),
        ("aud_speech_prepare_with_dsp_q", s.prepare_with_dsp, speech_prepare_with_dsp as *const () as usize, &PREPARE_WITH_DSP),
    ];
    for (name, f, hook, original) in hooks {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (speech lines)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e} (speech lines)", f.rva),
        }
    }
}

/// `sub_140BC0380(this, size, slot)` as it was.
static SLOT_ENSURE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The allocator's recursive critical section, as the image has it: the
/// object, the lock and the unlock.
static ALLOCATOR_LOCK_OBJECT: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_LOCK: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_UNLOCK: AtomicUsize = AtomicUsize::new(0);
/// The allocator's capacity, watermark and two list heads, and whether the
/// one-shot log of them has run.
static RANGE_GLOBALS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static RANGE_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The slot ensure's arguments and result, and the lock's one argument.
type SlotEnsureFn = unsafe extern "system" fn(usize, u32, usize) -> usize;
type LockFn = unsafe extern "system" fn(usize);

/// Says once what the allocator's globals hold: the node array's capacity,
/// the free-range watermark and the two reserved list heads, and whether the
/// heads are the init's adjacent top pair (values `capacity-2`/`capacity-1`,
/// one apart, as the init at `+0x5BA9270` sets them — the globals themselves
/// sit two bytes apart, `0x908f030`/`0x908f032`). That is what makes the
/// free-node patch's `jbe` exactly the out-of-range half rather than a
/// guess (issue #395, S2 §2.2).
fn range_geometry_once() {
    if RANGE_LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: the title's four globals in its mapped image, read as the title
    // writes them (a u32 and three u16); this is a diagnostic of values the
    // allocator keeps for the run.
    let (capacity, watermark, head_a, head_b) = unsafe {
        (
            (RANGE_GLOBALS[0].load(Ordering::Relaxed) as *const u32).read_volatile(),
            (RANGE_GLOBALS[1].load(Ordering::Relaxed) as *const u16).read_volatile(),
            (RANGE_GLOBALS[2].load(Ordering::Relaxed) as *const u16).read_volatile(),
            (RANGE_GLOBALS[3].load(Ordering::Relaxed) as *const u16).read_volatile(),
        )
    };
    tracing::info!(
        capacity,
        watermark,
        head_a,
        head_b,
        "hook: range allocator's nodes, watermark, heads (heads adjacent, capacity-2/capacity-1: {})",
        head_a.wrapping_add(1) == head_b
    );
}

/// In place of `sub_140BC0380`: the slot's A and B sizes are read, the four
/// free/alloc helpers are called and the tail call runs as one step under the
/// allocator's own lock, so two workers cannot both pass the size test on one
/// slot and overwrite a live node (issue #395: a list cycle a walker spins on,
/// or a dangling -1 link whose merge writes 20 bytes times 0xFFFFFFFF past the
/// array). The helpers take the same object and it is recursive (the lock at
/// `+0x4B40` counts its owner's re-entries), so their own lock/unlock nest.
unsafe extern "system" fn slot_ensure_locked(this: usize, size: u32, slot: usize) -> usize {
    // SAFETY: all three are stored before the detour is placed and never change.
    let (lock, unlock, original) = unsafe {
        (
            std::mem::transmute::<usize, LockFn>(ALLOCATOR_LOCK.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, LockFn>(ALLOCATOR_UNLOCK.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, SlotEnsureFn>(SLOT_ENSURE_ORIGINAL.load(Ordering::Acquire)),
        )
    };
    let object = ALLOCATOR_LOCK_OBJECT.load(Ordering::Relaxed);
    range_geometry_once();
    // SAFETY: the allocator's own object and entry points, and the body as it
    // was with its own arguments.
    unsafe {
        lock(object);
        let out = original(this, size, slot);
        unlock(object);
        out
    }
}

/// Wraps the title's 16-bit range allocator's slot ensure in the allocator's
/// own lock and makes its free-node check reject the -1 link, in the image at
/// `base`, if it is a build we have them for
/// (`larp_game::hooks::RangeAllocator`). Without the first, two workers can
/// both pass the slot size test and overwrite a live node: the free lists take
/// a cycle (a walker spins for good) or a link becomes -1 (the merge scales it
/// by the node's 20 bytes and writes far outside the array). Without the
/// second, `is_free_node(-1)` is true and the "mint a node" path hands -1 to
/// that merge. Call before the title runs.
///
/// Ported from Victory-xmem's `crates/victory-loader/src/range_allocator.rs`
/// (upstream PR #466, by vMohammad24, GPL-3.0-or-later; ported 2026-12-06;
/// ported from GIMZZY larp 2.0.0 (GPL-3.0-or-later), 2026-12-07):
/// the same two fixes at the same three RVAs, with `larp_loader::detour`
/// building the relay, the copy of the displaced prologue and the jump back,
/// so no page is written executable and writable at once and no hand-written
/// trampoline is needed.
pub fn range_allocator(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "#395's hang and its -1 crash are not fixed";
    let Some(r) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.range_allocator.as_ref()) else {
        tracing::warn!("hook: none for this build (range allocator): {WITHOUT}");
        return;
    };
    for (slot, rva) in RANGE_GLOBALS.iter().zip([r.capacity, r.watermark, r.head_a, r.head_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    ALLOCATOR_LOCK_OBJECT.store(base + r.lock_object, Ordering::Relaxed);
    ALLOCATOR_LOCK.store(base + r.lock, Ordering::Relaxed);
    ALLOCATOR_UNLOCK.store(base + r.unlock, Ordering::Relaxed);
    let f = &r.slot_ensure;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // the entry bytes are whole instructions with no rip-relative operand and
    // no branch into them, and no title code runs yet.
    match unsafe {
        larp_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            slot_ensure_locked as *const () as usize,
            &SLOT_ENSURE_ORIGINAL,
        )
    } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", f.rva),
            "hook: range allocator's slot ensure runs under the allocator's lock (the race between workers is gone)"
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's slot ensure at title+{:#x} not placed: {e}; {WITHOUT}",
            f.rva
        ),
    }
    let p = &r.is_free_node_head;
    // SAFETY: as above; the patch replaces bytes it compares first with as many.
    match unsafe { larp_loader::patch(base + p.rva, p.old, p.new) } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", p.rva),
            "hook: range allocator's free-node check rejects the -1 link (the merge's wild write is unreachable from there)"
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's free-node check at title+{:#x} not patched: {e}; {WITHOUT}",
            p.rva
        ),
    }
}

/// The range allocator's node array and its watermark, for [`merge_guarded`].
static RANGE_NODES: AtomicUsize = AtomicUsize::new(0);

/// One of the range allocator's 20-byte nodes (`larp_game::hooks::RangeAllocator::merge`).
#[repr(C)]
struct RangeNode {
    prev: i16,
    next: i16,
    size_link: i16,
    size_back: u16,
    f08: u32,
    size: u32,
    f10: u32,
}

const _: () = assert!(size_of::<RangeNode>() == 20);

/// The title's merge of nodes `cx` and `dx` (`+0xAD52F0`), instruction for
/// instruction, but a neighbour link that is negative (-1, "none") is not
/// followed: the title's code sign-extends it and then zero-extends it from
/// 32 bits, so -1 wrote 20 * 0xFFFFFFFF bytes past the array (the crash at
/// `+0xAD533C`). Every other write is the title's, in its order.
///
/// # Safety
/// `nodes` is the allocator's array and `cx`, `dx` index nodes of it (the
/// title's callers' promise, as for the original).
unsafe fn range_merge(nodes: *mut RangeNode, watermark: u16, cx: u16, dx: u16) {
    // SAFETY: the caller's promise; a link followed is non-negative, so a
    // node of the array as the title links them.
    unsafe {
        let a = nodes.add(usize::from(cx));
        let b = nodes.add(usize::from(dx));
        if watermark > cx {
            // `cx` goes into `dx`, which takes its size, +8 and `next`.
            (*b).size = (*b).size.wrapping_add((*a).size);
            (*b).f08 = (*a).f08;
            (*a).size = 0;
            let next = (*a).next;
            (*b).next = next;
            if next >= 0 {
                (*nodes.add(next as usize)).prev = dx as i16;
            }
            a.cast::<u64>().write_unaligned(u64::MAX);
        } else {
            // `dx` goes into `cx`, which takes its size, `prev` and (with
            // `dx` past the watermark too) its size-list link.
            (*a).size = (*a).size.wrapping_add((*b).size);
            (*b).size = 0;
            let prev = (*b).prev;
            (*a).prev = prev;
            if prev >= 0 {
                (*nodes.add(prev as usize)).next = cx as i16;
            }
            if watermark <= dx {
                let link = (*b).size_link;
                (*a).size_link = link;
                if link >= 0 {
                    (*nodes.add(link as usize)).size_back = cx;
                }
            }
            b.cast::<u64>().write_unaligned(u64::MAX);
        }
    }
}

/// In place of `+0xAD52F0` ([`range_merge`] on the image's globals).
extern "system" fn merge_guarded(cx: u16, dx: u16) {
    let [nodes, watermark] = [&RANGE_NODES, &RANGE_GLOBALS[1]].map(|a| a.load(Ordering::Relaxed));
    // SAFETY: both are the image's globals, stored before the replacement
    // was placed; the title's caller holds the allocator as for the original.
    unsafe {
        let nodes = (nodes as *const *mut RangeNode).read_volatile();
        let watermark = (watermark as *const u16).read_volatile();
        if nodes.is_null() {
            return;
        }
        range_merge(nodes, watermark, cx, dx);
    }
}

/// Replaces the range allocator's node merge with [`merge_guarded`], which
/// does not follow a -1 neighbour link (`larp_game::hooks::RangeAllocator::merge`).
/// The free-node patch of [`range_allocator`] keeps -1 from being handed to
/// the merge as a node; this covers a -1 left in a merged node's own links.
/// `LARP_RANGE_MERGE_GUARD=0` leaves the title's merge as it is. Call before
/// the title runs.
pub fn range_merge_guard(blake3_hex: &str, base: usize) {
    let Some(r) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.range_allocator.as_ref()) else {
        return;
    };
    if std::env::var("LARP_RANGE_MERGE_GUARD").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
        tracing::info!("hook: range allocator's merge left as it is (LARP_RANGE_MERGE_GUARD=0)");
        return;
    }
    RANGE_NODES.store(base + r.nodes, Ordering::Relaxed);
    RANGE_GLOBALS[1].store(base + r.watermark, Ordering::Relaxed);
    let f = &r.merge;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // `entry` is the merge's first whole instruction and no branch targets
    // it; the replacement does all the merge did; no title code runs yet.
    match unsafe { larp_loader::replace(base + f.rva, f.entry, merge_guarded as *const () as usize) } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", f.rva),
            "hook: range allocator's merge does not follow a -1 link (the crash at +0xAD533C)"
        ),
        Err(e) => tracing::warn!("hook: range allocator's merge at title+{:#x} not replaced: {e}", f.rva),
    }
}

#[cfg(test)]
mod range_merge_tests {
    use super::{RangeNode, range_merge};

    fn node(prev: i16, next: i16, size_link: i16, size: u32) -> RangeNode {
        RangeNode { prev, next, size_link, size_back: 0, f08: 0, size, f10: 0 }
    }

    fn freed(n: &RangeNode) -> bool {
        (n.prev, n.next, n.size_link, n.size_back) == (-1, -1, -1, 0xFFFF)
    }

    /// Below the watermark, `cx` goes into `dx`: sizes added, `dx` takes
    /// `cx`'s +8 and `next`, the next node's `prev` is `dx`, `cx` is freed.
    #[test]
    fn below_the_watermark_cx_goes_into_dx() {
        let mut n = [node(-1, 2, -1, 40), node(7, 0, 5, 60), node(0, -1, -1, 9)];
        n[0].f08 = 0x1234;
        unsafe { range_merge(n.as_mut_ptr(), 3, 0, 1) };
        assert_eq!((n[1].size, n[1].f08, n[1].next, n[1].prev), (100, 0x1234, 2, 7));
        assert_eq!(n[2].prev, 1);
        assert_eq!(n[0].size, 0);
        assert!(freed(&n[0]));
    }

    /// The same with `cx`'s `next` -1: nothing is written for it.
    #[test]
    fn a_next_of_minus_one_is_not_followed() {
        let mut n = [node(-1, -1, -1, 40), node(7, 0, 5, 60)];
        unsafe { range_merge(n.as_mut_ptr(), 2, 0, 1) };
        assert_eq!((n[1].size, n[1].next), (100, -1));
        assert!(freed(&n[0]));
    }

    /// At or past the watermark, `dx` goes into `cx`: `cx` takes `dx`'s
    /// `prev` and, with `dx` past it too, its size-list link; a -1 in
    /// either is not followed.
    #[test]
    fn past_the_watermark_dx_goes_into_cx_and_minus_one_links_are_not_followed() {
        let mut n = [node(0, 0, 0, 0), node(-1, -1, -1, 50), node(0, 0, 0, 25)];
        unsafe { range_merge(n.as_mut_ptr(), 1, 2, 1) };
        assert_eq!((n[2].size, n[2].prev, n[2].size_link), (75, -1, -1));
        assert!(freed(&n[1]));

        let mut n = [node(5, 5, 5, 0), node(0, 4, 3, 50), node(9, 9, 9, 25), node(0, 0, 0, 0)];
        unsafe { range_merge(n.as_mut_ptr(), 1, 2, 1) };
        assert_eq!((n[2].size, n[2].prev, n[2].size_link), (75, 0, 3));
        assert_eq!(n[0].next, 2, "the merged-away node's prev now leads to cx");
        assert_eq!(n[3].size_back, 2);
        assert!(freed(&n[1]));
    }

    /// With `dx` below the watermark (and `cx` not), the size-list link stays `cx`'s own.
    #[test]
    fn past_the_watermark_with_dx_below_it_keeps_cxs_size_link() {
        let mut n = [node(-1, 0, 7, 10), node(0, 0, 0, 0), node(0, 0, 4, 5)];
        unsafe { range_merge(n.as_mut_ptr(), 1, 2, 0) };
        assert_eq!((n[2].size, n[2].prev, n[2].size_link), (15, -1, 4));
        assert!(freed(&n[0]));
    }
}

#[cfg(test)]
mod range_allocator_tests {
    const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    fn range_allocator() -> larp_game::hooks::RangeAllocator {
        larp_game::hooks::hooks(RETAIL_BUILD).and_then(|h| h.range_allocator).expect("the build's entry")
    }

    /// The free-node patch changes one byte of the check, `je` to `jbe`: same
    /// length, same target, so the free set only ever narrows (issue #395).
    #[test]
    fn the_free_node_check_rejects_the_negative_index() {
        let p = range_allocator().is_free_node_head;
        assert_eq!(p.old.len(), p.new.len());
        assert_eq!(p.old[7], 0x74, "je short");
        assert_eq!(p.new[7], 0x76, "jbe short");
        assert_eq!(&p.old[..7], &p.new[..7], "the compare is as it was");
        assert_eq!(p.old[8], p.new[8], "the same target");
        assert_eq!(p.old.iter().zip(p.new).filter(|(old, new)| old != new).count(), 1);
    }

    /// The slot ensure's prologue is whole instructions that fit a detour's
    /// displacement (5 to 19 bytes) and hold no RIP-relative operand, so the
    /// detour can move it to its copy (`larp_loader::detour`).
    #[test]
    fn the_slot_ensure_prologue_fits_a_detour() {
        let f = range_allocator().slot_ensure;
        assert_eq!(f.entry.len(), 15);
        assert!((5..=19).contains(&f.entry.len()));
        assert!(f.rip_relative.is_empty());
    }

    /// The allocator's globals sit where the init reads and writes them: the
    /// capacity's dword, then the watermark and the two heads as u16s. The
    /// globals sit two bytes apart (`+0x14`/`+0x16` from the capacity's
    /// RVA); their VALUES are `capacity-2`/`capacity-1`, adjacent, which is
    /// what `jbe` relies on.
    #[test]
    fn the_allocator_geometry_is_the_one_the_init_sets() {
        let r = range_allocator();
        assert_eq!(r.watermark, r.capacity + 0x12);
        assert_eq!(r.head_a, r.capacity + 0x14);
        assert_eq!(r.head_b, r.capacity + 0x16);
        assert_eq!(r.head_b - r.head_a, 2);
        assert_eq!(r.nodes, r.capacity + 4, "the node array's pointer");
    }

    /// The merge's first instruction is the load of the node array through
    /// its RIP-relative pointer: from the instruction's end, the displacement
    /// lands on `nodes`.
    #[test]
    fn the_merge_entry_loads_the_node_array() {
        let r = range_allocator();
        let f = r.merge;
        assert_eq!(&f.entry[..3], &[0x48, 0x8B, 0x05], "mov rax, [rip+disp32]");
        let disp = i32::from_le_bytes(f.entry[3..7].try_into().unwrap());
        assert_eq!((f.rva + f.entry.len()).wrapping_add_signed(disp as isize), r.nodes);
    }
}

#[cfg(test)]
mod backbuffer_budget_tests {
    use larp_hle::console::Console;

    use super::{backbuffer_budget_for, backbuffer_budget_target, backbuffer_used_bytes};

    const STOCK_SITES: [(usize, u8, u32); 2] = [
        (0x247_AD45, 0xB8, 0x0520_0000), // Series S stock
        (0x247_AD4A, 0xB9, 0x0400_0000), // Series X stock
    ];

    #[test]
    fn budget_always_satisfies_title_2mib_slack_assertion_on_both_consoles() {
        let sizes = [
            (1280, 720),
            (1664, 936),
            (1920, 1080),
            (2560, 1440),
            (3440, 1440),
            (3840, 2160),
            (5120, 1440),
        ];
        assert_eq!(backbuffer_budget_for(0, 1080), None);
        assert_eq!(backbuffer_budget_for(1920, 0), None);
        assert_eq!(backbuffer_budget_for(3840, 2160), Some(0x0400_0000));
        assert_eq!(backbuffer_budget_for(1920, 1080), Some(0x0520_0000));
        assert_eq!(backbuffer_budget_for(2560, 1440), Some(0x05E0_0000));
        assert_eq!(backbuffer_budget_for(1664, 936), Some(0x04E0_0000));
        assert_eq!(backbuffer_budget_for(1280, 720), Some(0x0480_0000));

        for (w, h) in sizes {
            let used = backbuffer_used_bytes(w, h).unwrap();
            let budget = u64::from(backbuffer_budget_for(w, h).unwrap());
            // Exact invariant asserted by tex_backbuffers_create_q (+0x247AF2D) and
            // its allocation hook (+0x56A2AFD): 0 <= budget - used <= 0x1FFFFF.
            assert!(used <= budget, "{w}x{h}: used {used:#x} > budget {budget:#x}");
            assert!(
                budget - used <= 0x1F_FFFF,
                "{w}x{h}: slack {:#x} exceeds 0x1FFFFF",
                budget - used
            );
            for console in [Console::SeriesX, Console::SeriesS] {
                let effective_budget = match backbuffer_budget_target(console, &STOCK_SITES, w, h) {
                    Some(patched) => u64::from(patched),
                    None => u64::from(match console {
                        Console::SeriesS => STOCK_SITES[0].2,
                        Console::SeriesX => STOCK_SITES[1].2,
                    }),
                };
                assert!(
                    used <= effective_budget && effective_budget - used <= 0x1F_FFFF,
                    "{console:?} {w}x{h}: effective budget {effective_budget:#x} vs used {used:#x}"
                );
            }
        }
    }

    #[test]
    fn stock_consoles_need_no_patch_at_native_and_series_s_at_4k_patches_down() {
        assert_eq!(backbuffer_budget_target(Console::SeriesX, &STOCK_SITES, 3840, 2160), None);
        assert_eq!(backbuffer_budget_target(Console::SeriesS, &STOCK_SITES, 1920, 1080), None);
        // Series S at 4K (UI plane off) must patch 0x5200000 -> 0x4000000 (else slack 0x1240000 > 0x1FFFFF).
        assert_eq!(
            backbuffer_budget_target(Console::SeriesS, &STOCK_SITES, 3840, 2160),
            Some(0x0400_0000)
        );
        // Series X at 1080p (UI plane on) must patch 0x4000000 -> 0x5200000.
        assert_eq!(
            backbuffer_budget_target(Console::SeriesX, &STOCK_SITES, 1920, 1080),
            Some(0x0520_0000)
        );
        // Both consoles at 1440p patch to 0x5E00000.
        assert_eq!(
            backbuffer_budget_target(Console::SeriesX, &STOCK_SITES, 2560, 1440),
            Some(0x05E0_0000)
        );
        assert_eq!(
            backbuffer_budget_target(Console::SeriesS, &STOCK_SITES, 2560, 1440),
            Some(0x05E0_0000)
        );
    }
}

/// The Protagonist Swap mod (alpha 2.2 by Sweet-Victory, GPL-3.0-or-later; built in from its
/// source, `larp-protagonist-swap`): Lucia or Jason plays as any of the game's story characters
/// (their look, or their own body). They are chosen in its menu (F5), or
/// in Menyoo DX12's "Story characters" submenu (Mangrove's plugin, `crate::menyoo`), which calls
/// this engine through `larp_protagonist_swap::api`. Nothing changes until a character is chosen
/// there. Its `protagonist-swap.ini` and `.log` are beside the exe
/// (`LARP_PROTAGONIST_SWAP_DIR=<folder>` elsewhere); `LARP_PROTAGONIST_SWAP=0` leaves it out. It checks the title's bytes at each of its
/// places itself (game_scarlett_master.exe 1.0.2.1 only) and stays off on any other.
pub fn protagonist_swap(base: usize) {
    if std::env::var("LARP_PROTAGONIST_SWAP").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
        tracing::info!("protagonist swap mod: off (LARP_PROTAGONIST_SWAP=0)");
        return;
    }
    if !larp_protagonist_swap::fits(base) {
        tracing::info!("protagonist swap mod: not for this build (its places differ), left out");
        return;
    }
    let dir = std::env::var_os("LARP_PROTAGONIST_SWAP_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_exe().ok().and_then(|e| e.parent().map(std::path::Path::to_path_buf)));
    let Some(dir) = dir else {
        tracing::warn!("protagonist swap mod: no folder for its files, left out");
        return;
    };
    match larp_protagonist_swap::start(&dir, base) {
        Ok(()) => tracing::info!(
            "protagonist swap mod {}: hooks placed, {} opens its menu; files in {}",
            larp_protagonist_swap::VERSION,
            larp_protagonist_swap::menu_key_name(),
            dir.display()
        ),
        Err(e) => tracing::warn!("protagonist swap mod: left out: {e}"),
    }
}

/// The F6 money menu (`larp-money`, after Kerosene's wallet, MIT): wallet, bank and stash cash
/// of the story mode, read and added through the game's own inventory functions, only when a
/// menu row is pressed. No hook is placed. It binds only to game_scarlett_master.exe 1.0.2.1
/// (timestamp, size and the first bytes of every function used checked); `LARP_MONEY_MENU=0`
/// leaves it out.
pub fn money_menu(base: usize) {
    if std::env::var("LARP_MONEY_MENU").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
        tracing::info!("money menu: off (LARP_MONEY_MENU=0)");
        return;
    }
    if let Err(e) = larp_money::bind(base) {
        tracing::info!("money menu: not for this build, left out ({e})");
        return;
    }
    larp_hle::bench::on_tick(larp_money::tick);
    match larp_money::start() {
        Ok(()) => tracing::info!("money menu: F6 opens it (actions run on the game's tick)"),
        Err(e) => tracing::warn!("money menu: left out: {e}"),
    }
}

#[cfg(test)]
mod phase_order_tests {
    /// The heaviest queued job of the run goes first, the others keep their
    /// order, a run's end (a null job) bounds the look, and a light one
    /// stays where it is (`LARP_PHASE_ORDER`).
    #[test]
    fn a_jobs_place_and_the_pushes_up_to_it() {
        use super::{job_place, pushes_since};
        let ring = 0x9C3_BA30;
        assert_eq!(job_place(ring, 0x9C3_BE60), Some(0));
        assert_eq!(job_place(ring, 0x9C3_BE60 + 8 * 48), Some(8));
        assert_eq!(job_place(ring, 0x9C3_BE60 + 8 * 48 + 4), None);
        assert_eq!(job_place(ring, 0x9C3_BE60 + 128 * 48), None);
        assert_eq!(job_place(ring, ring), None);
        assert_eq!([pushes_since(5, 5), pushes_since(5, 14), pushes_since(126, 3)], [0, 9, 5]);
    }

    #[test]
    fn heaviest_first_takes_the_heavy_job_of_the_run_first() {
        use super::{PHASE_COST, heaviest_first};
        use std::sync::atomic::Ordering::Relaxed;
        // Jobs with phase numbers 200 to 204 at +8; 203 the heaviest, 204
        // behind a null.
        let jobs: Vec<[u32; 4]> = (200..205).map(|id| [0, 0, id, 0]).collect();
        let at = |i: usize| jobs[i].as_ptr() as usize;
        for (id, us) in [(200, 100), (201, 9000), (202, 50), (203, 12_000), (204, 90_000)] {
            PHASE_COST[id].store(us, Relaxed);
        }
        let mut ring = [0usize; 128];
        // Taken up to index 125: the queue wraps past 127.
        let queued = [at(0), at(1), at(2), at(3), 0, at(4)];
        for (j, &job) in queued.iter().enumerate() {
            ring[(126 + j) % 128] = job;
        }
        // SAFETY: a ring of 128 and jobs with their numbers at +8.
        assert!(unsafe { heaviest_first(ring.as_mut_ptr(), 125, 6) });
        assert_eq!([ring[126], ring[127], ring[0], ring[1], ring[2], ring[3]], [at(3), at(0), at(1), at(2), 0, at(4)]);
        // Nothing heavy ahead of the run's end: the order stays.
        PHASE_COST[203].store(10, Relaxed);
        PHASE_COST[201].store(10, Relaxed);
        let before = ring;
        // SAFETY: as above.
        assert!(!unsafe { heaviest_first(ring.as_mut_ptr(), 125, 6) });
        assert_eq!(ring, before);
    }

    use std::sync::atomic::AtomicI32;

    /// A gate as the title keeps it: a counter that is closed while 0 or more.
    fn gate(counter: i32) -> &'static AtomicI32 {
        Box::leak(Box::new(AtomicI32::new(counter)))
    }

    /// A queued job as the title lays it out: its record names its phase
    /// entry at +0 and holds its phase number at +8; the entry names its
    /// gate at +0 (null: none).
    fn job(id: u32, gate: Option<&'static AtomicI32>) -> usize {
        let entry: &'static [usize; 1] = Box::leak(Box::new([gate.map_or(0, |g| g.as_ptr() as usize)]));
        let record: &'static [usize; 4] = Box::leak(Box::new([entry.as_ptr() as usize, id as usize, 0, 0]));
        record.as_ptr() as usize
    }

    /// The ring with `queued` after index 125 (so the queue wraps past 127).
    fn ring_of(queued: &[usize]) -> [usize; 128] {
        let mut ring = [0usize; 128];
        for (j, &job) in queued.iter().enumerate() {
            ring[(126 + j) % 128] = job;
        }
        ring
    }

    fn queued(ring: &[usize; 128], n: usize) -> Vec<usize> {
        (0..n).map(|j| ring[(126 + j) % 128]).collect()
    }

    /// A closed head with an open job behind it: the first open job of the
    /// run goes first, the closed ones keep their order behind it; with an
    /// open head nothing moves.
    #[test]
    fn ready_first_takes_the_first_open_job_past_closed_ones() {
        use super::ready_first;
        let shut = gate(0);
        let (a, b) = (job(66, Some(shut)), job(67, Some(shut)));
        // No gate, then a gate already opened (counter below 0).
        let (c, d, e) = (job(69, None), job(70, Some(gate(-3))), job(71, None));
        let mut ring = ring_of(&[a, b, c, d, 0, e]);
        // SAFETY: a ring of 128 and jobs laid out as the title's.
        assert!(unsafe { ready_first(ring.as_mut_ptr(), 125, 6) });
        assert_eq!(queued(&ring, 6), [c, a, b, d, 0, e]);
        let before = ring;
        // SAFETY: as above.
        assert!(!unsafe { ready_first(ring.as_mut_ptr(), 125, 6) }, "an open head is taken as it is");
        assert_eq!(ring, before);
        // A record whose entry is null (none seen in the title) is open.
        let bare: &'static [usize; 4] = Box::leak(Box::new([0, 72, 0, 0]));
        let mut ring = ring_of(&[a, bare.as_ptr() as usize]);
        // SAFETY: as above.
        assert!(unsafe { ready_first(ring.as_mut_ptr(), 125, 2) });
        assert_eq!(queued(&ring, 2), [bare.as_ptr() as usize, a]);
    }

    /// All closed, or the open one behind the run's end (a null): the take
    /// stays the title's (the thread parks on the head's gate as today).
    #[test]
    fn ready_first_leaves_a_run_of_closed_jobs_and_stops_at_the_null() {
        use super::ready_first;
        let shut = gate(2);
        let (a, b, e) = (job(66, Some(shut)), job(67, Some(shut)), job(69, None));
        let mut ring = ring_of(&[a, b, 0, e]);
        let before = ring;
        // SAFETY: a ring of 128 and jobs laid out as the title's.
        assert!(!unsafe { ready_first(ring.as_mut_ptr(), 125, 4) });
        assert_eq!(ring, before);
        // The count bounds the look too: `e` is not queued yet.
        let mut ring = ring_of(&[a, b, e]);
        let before = ring;
        // SAFETY: as above.
        assert!(!unsafe { ready_first(ring.as_mut_ptr(), 125, 2) });
        assert_eq!(ring, before);
        // Nothing queued, or one job.
        // SAFETY: as above.
        assert!(!unsafe { ready_first(ring.as_mut_ptr(), 125, 0) });
        // SAFETY: as above.
        assert!(!unsafe { ready_first(ring.as_mut_ptr(), 125, 1) });
    }

    /// The gated jobs passed over stay at the head: once their gate opens
    /// they are taken before the open jobs queued after them (their lists
    /// reach the in-order send as early as before).
    #[test]
    fn opened_gated_jobs_stay_ahead_of_later_open_jobs() {
        use super::ready_first;
        let shut = gate(0);
        let (a, b) = (job(66, Some(shut)), job(67, Some(shut)));
        let (c, d) = (job(69, None), job(78, None));
        let mut ring = ring_of(&[a, b, c, d]);
        // SAFETY: a ring of 128 and jobs laid out as the title's.
        assert!(unsafe { ready_first(ring.as_mut_ptr(), 125, 4) });
        assert_eq!(queued(&ring, 4), [c, a, b, d]);
        // `c` is taken (read moves on to 126); the gate opens (the opener
        // sets it below 0).
        shut.store(-1, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: as above.
        assert!(!unsafe { ready_first(ring.as_mut_ptr(), 126, 3) });
        assert_eq!([ring[127], ring[0], ring[1]], [a, b, d]);
    }

    /// TT2's guard: the heaviest job moved first is one whose gate is open;
    /// a closed heavy job stays where it is.
    #[test]
    fn heaviest_first_never_moves_a_closed_job() {
        use super::{PHASE_COST, heaviest_first};
        use std::sync::atomic::Ordering::Relaxed;
        for (id, us) in [(210, 100), (211, 20_000), (212, 9000)] {
            PHASE_COST[id].store(us, Relaxed);
        }
        let shut = gate(0);
        let (light, heavy_shut, heavy) = (job(210, None), job(211, Some(shut)), job(212, None));
        let mut ring = ring_of(&[light, heavy_shut, heavy]);
        // SAFETY: a ring of 128 and jobs laid out as the title's.
        assert!(unsafe { heaviest_first(ring.as_mut_ptr(), 125, 3) });
        assert_eq!(queued(&ring, 3), [heavy, light, heavy_shut]);
        let mut ring = ring_of(&[light, heavy_shut]);
        let before = ring;
        // SAFETY: as above.
        assert!(!unsafe { heaviest_first(ring.as_mut_ptr(), 125, 2) });
        assert_eq!(ring, before);
    }

    /// The bound: fewer than `most` threads out on jobs taken ahead of a
    /// closed one, and the closed job passed over fewer than `pass_most`
    /// times; none at all before two recording threads are seen.
    #[test]
    fn jobs_go_ahead_of_a_closed_one_only_within_the_bound() {
        use super::pass_allowed;
        assert!(pass_allowed(0, 7, 0, 64));
        assert!(pass_allowed(6, 7, 63, 64));
        assert!(!pass_allowed(7, 7, 0, 64), "one recording thread always stays to take the closed job");
        assert!(!pass_allowed(0, 7, 64, 64), "a closed job is not passed over without end");
        assert!(!pass_allowed(0, 0, 0, 64));
    }

    /// `LARP_PHASE_READY`'s forms, and the state each moment of an A/B run
    /// is in.
    #[test]
    fn phase_ready_states_and_their_turns() {
        use super::{ORDER, READY, take_index, take_states};
        assert_eq!(take_states("off"), Some((0, vec![0])));
        assert_eq!(take_states(" ready "), Some((0, vec![READY])));
        assert_eq!(take_states("1"), Some((0, vec![READY])));
        assert_eq!(take_states("order"), Some((0, vec![ORDER])));
        assert_eq!(take_states("ready+order"), Some((0, vec![READY | ORDER])));
        assert_eq!(take_states("ab:8:off,ready,ready+order"), Some((8, vec![0, READY, READY | ORDER])));
        for bad in ["", "fast", "ab:0:off,ready", "ab:8:", "ab:8:off,quick", "ab:x:off", "ab:8:off,off,off,off,off"] {
            assert_eq!(take_states(bad), None, "{bad}");
        }
        let s = 1_000_000_000u64;
        assert_eq!(take_index(0, 8, 3), 0);
        assert_eq!(take_index(8 * s - 1, 8, 3), 0);
        assert_eq!(take_index(8 * s, 8, 3), 1);
        assert_eq!(take_index(16 * s, 8, 3), 2);
        assert_eq!(take_index(24 * s, 8, 3), 0);
        assert_eq!(take_index(30 * s, 0, 3), 0);
        assert_eq!(take_index(30 * s, 8, 1), 0);
    }

    /// The middle of a histogram of 0.1 ms bins.
    #[test]
    fn median_of_the_frame_bins() {
        use super::median_ms;
        let mut bins = [0u32; 600];
        assert_eq!(median_ms(&bins), 0.0);
        bins[150] = 3; // 15.0-15.1 ms
        bins[200] = 2;
        assert!((median_ms(&bins) - 15.05).abs() < 1e-9);
        bins[200] = 4;
        assert!((median_ms(&bins) - 20.05).abs() < 1e-9);
    }
}

#[cfg(test)]
mod own_size_tests {
    use super::first_other_code;

    #[test]
    fn own_upscaler_sizes_are_refused_both_when_either_entry_is_other_code() {
        use larp_game::hooks::Function;
        let render = Function { rva: 0, entry: &[0xC5, 0xFA, 0x10, 0x81, 0x90, 0, 0, 0], rip_relative: &[] };
        let resolve = Function { rva: 8, entry: &[0xC5, 0xFA, 0x10, 0x89, 0x94, 0, 0, 0], rip_relative: &[] };
        let mut image = [0u8; 16];
        image[..8].copy_from_slice(render.entry);
        image[8..].copy_from_slice(resolve.entry);
        let base = image.as_ptr() as usize;
        assert!(first_other_code(base, &[&render, &resolve]).is_none());
        // Only the second differs: the first is not placed either.
        image[8] = 0xCC;
        let base = image.as_ptr() as usize;
        assert_eq!(first_other_code(base, &[&render, &resolve]).map(|f| f.rva), Some(8));
        image[8] = 0xC5;
        image[0] = 0xCC;
        let base = image.as_ptr() as usize;
        assert_eq!(first_other_code(base, &[&render, &resolve]).map(|f| f.rva), Some(0));
    }
}
