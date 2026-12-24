//! `LARP_AUDIO_DRY=1`: counts the blocks the title's sound output came too late for.
//!
//! The title mixes 256 frames at a time into one ring per output channel
//! (`audio_engine_update`, title+0x6D_8DA0, a job its audio thread waits
//! for) and a thread of its own (title+0x43A_DC40) hands Windows a block,
//! 480 frames at 48 kHz, each time the device asks for one
//! (title+0x43A_DF30). That function copies a channel's block only when
//! the ring holds more than the block (`cmp rcx, rax; jae` at
//! title+0x43A_E053) and otherwise leaves the device's buffer as it is: a
//! gap of one block, 10 ms, heard as a stutter. Nothing in the title or in
//! Windows says so.
//!
//! The ring is looked at where the title does, inside its locks: the call
//! at title+0x43A_E037 fetches the channel's ring record (its fill, in
//! bytes, at +8). Only the first channel of a stream is counted: the
//! mixer fills them together.
//!
//! The other way to a gap is the output thread itself coming late: Windows
//! then plays nothing for the block. The line has the blocks handed over
//! against those the span was due, and the longest time between two.
//!
//! `LARP_AUDIO_SILENT_GAP` (on; `=0` off): such a block gets silence. The
//! title has already taken the device's buffer for it (`GetBuffer`, its
//! pointer at the caller's `[rsp+0x30]`) and hands it back unwritten, so the
//! device plays whatever that memory held: an older block, again for each
//! block of a run of gaps, heard as buzzing or distortion rather than a
//! pause (the RTX 5050 laptop tester's "audio distortion", up to 224 such
//! blocks a minute on build 59). Zeroing it costs nothing when the mix is
//! there (the title writes the whole block over it) and turns a gap into
//! 10 ms of silence. The mix coming late is not changed by it.
//!
//! `LARP_AUDIO_MMCSS=1`: the output thread joins Windows' "Pro Audio" class
//! (the multimedia class scheduler), as Windows asks of a thread that feeds
//! a device: ahead of every normal thread of the PC for the few
//! microseconds a block's copy takes. The title gives it 15, the highest
//! outside the real-time classes, which its recording threads can have too.
//!
//! The mix comes late because the title keeps only 4 mix steps (4 x 256
//! frames, 21.3 ms) between its mixer and Windows, and the mixer sleeps after
//! each step. `LARP_AUDIO_RING=<5..16>` makes the title keep that many steps
//! (the ring, its memory and the silent start-up fill all follow from the one
//! number); the sound comes 5.3 ms later for each step added. `=0`: the
//! title's 4, said so that a profile does not set it. `LARP_AUDIO_MIX_PACE=0`:
//! the mixer does not sleep after a step while the ring has room, so it
//! catches up after a delay.
//!
//! `LARP_AUDIO_LATE_TEST=1` (tests only): holds the sound update by a fixed
//! plan, to make mixes late on a PC where they are not ([`held`]).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The build the addresses are of.
pub(crate) const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// `call ring_record(count, records, channel)` in the render function, and that function.
const SITE: usize = 0x43A_E037;
const TARGET: usize = 0x4D9_FB90;
/// The block's frames, a dword of the render function's frame (`[rsp+24h]` at the call).
const FRAMES_AT: usize = 0x24;
/// The device buffer `GetBuffer` gave for the block, in the caller's frame.
const BUFFER_AT: usize = 0x30;
/// The time between two lines.
const SPAN: Duration = Duration::from_secs(60);

static BLOCKS: AtomicU64 = AtomicU64::new(0);
/// Blocks given silence ([`silence_if_dry`]), since the start.
static SILENCED: AtomicU64 = AtomicU64::new(0);
static DRY: AtomicU64 = AtomicU64::new(0);
/// Dry blocks in a row, now and at most in the span.
static RUN: AtomicU32 = AtomicU32::new(0);
static LONGEST: AtomicU32 = AtomicU32::new(0);
/// The least the ring held beyond the block asked for, in frames, in the span.
static LEAST_SPARE: AtomicU32 = AtomicU32::new(u32::MAX);
/// When the last block was handed over, in microseconds since the first, and the longest time between two in the span.
static LAST_BLOCK: AtomicU64 = AtomicU64::new(0);
static LONGEST_WAIT: AtomicU64 = AtomicU64::new(0);
/// A longer time between two blocks is a stream that was stopped and started, not a late one.
const STOPPED_US: u64 = 2_000_000;

fn switch(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

/// `LARP_AUDIO_SILENT_GAP`: on unless set to `0`.
fn silent_gap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_AUDIO_SILENT_GAP").map_or(true, |v| v.trim() != "0"))
}

/// Zeroes the device buffer of a block the title will not copy into (its
/// ring holds no more than the block): the title's own test, on this
/// channel's record (`ring_record`: `records + 16 * channel` while `channel`
/// is under `channels`, else none, read by the title as empty).
///
/// # Safety
/// `r` is the thunk's saved registers at the call at [`SITE`], with the
/// caller's frame above its return address.
unsafe fn silence_if_dry(r: &larp_loader::callhook::Regs) {
    let (channels, channel) = (r.rcx as u32, r.r8 as u32);
    // SAFETY: the caller's frame, above the return address (the caller's).
    let (frames, buffer) = unsafe {
        let frame = (&raw const r.ret).cast::<u8>().add(8);
        (frame.add(FRAMES_AT).cast::<u32>().read_unaligned(), frame.add(BUFFER_AT).cast::<*mut u8>().read_unaligned())
    };
    if buffer.is_null() || frames == 0 || frames > 48_000 {
        return;
    }
    let held = if channel < channels && r.rdx != 0 {
        // SAFETY: the record the title reads right after this call, under its lock.
        unsafe { ((r.rdx + 16 * u64::from(channel) + 8) as *const u32).read_unaligned() }
    } else {
        0
    };
    if !copied(frames, held) {
        // SAFETY: the buffer `GetBuffer` gave for `frames` mono float samples,
        // the size the title copies into it (`frames * 4`).
        unsafe { buffer.write_bytes(0, frames as usize * 4) };
        SILENCED.fetch_add(1, Relaxed);
    }
}

fn counting() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch("LARP_AUDIO_DRY"))
}

/// The output thread (the caller) joins the "Pro Audio" class, once (`LARP_AUDIO_MMCSS=1`).
fn join_pro_audio() {
    use windows_sys::Win32::System::Threading::{AvSetMmThreadCharacteristicsW, GetCurrentThread, GetThreadPriority};
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        // SAFETY: the calling thread's own pseudo handle.
        let was = unsafe { GetThreadPriority(GetCurrentThread()) };
        if !switch("LARP_AUDIO_MMCSS") {
            tracing::info!("audio output: the output thread keeps its priority (LARP_AUDIO_MMCSS=0): {was}");
            return;
        }
        let name: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        let mut task = 0u32;
        // SAFETY: a terminated name and a local to write to; the class is left when the thread ends.
        if unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut task) }.is_null() {
            let e = std::io::Error::last_os_error();
            tracing::warn!("audio output: the output thread could not join Windows' Pro Audio class: {e}");
        } else {
            tracing::info!("audio output: the output thread is in Windows' Pro Audio class (LARP_AUDIO_MMCSS=1); its priority was {was}");
        }
    });
}

/// Whether the title copies a block of `frames` out of a ring holding `held` bytes.
fn copied(frames: u32, held: u32) -> bool {
    u64::from(frames) * 4 < u64::from(held)
}

fn count(frames: u32, held: u32) {
    BLOCKS.fetch_add(1, Relaxed);
    if copied(frames, held) {
        RUN.store(0, Relaxed);
        LEAST_SPARE.fetch_min(held / 4 - frames, Relaxed);
    } else {
        DRY.fetch_add(1, Relaxed);
        LONGEST.fetch_max(RUN.fetch_add(1, Relaxed) + 1, Relaxed);
        LEAST_SPARE.store(0, Relaxed);
    }
}

/// One span's line.
fn line(blocks: u64, dry: u64, longest: u32, spare: u32, frames: u32, secs: f32, wait_us: u64) -> String {
    let ms = |frames: f32| frames / 48.0;
    format!(
        "audio output: {dry} of {blocks} blocks in {secs:.0} s found the title's mix not ready (each a gap of {:.0} ms); the longest \
         gap {:.0} ms; the least mixed ahead {:.1} ms; {:.0} blocks were due, the longest time between two was {:.1} ms",
        ms(frames as f32),
        ms(longest as f32 * frames as f32),
        ms(if spare == u32::MAX { 0.0 } else { spare as f32 }),
        secs * 48_000.0 / frames as f32,
        wait_us as f32 / 1000.0,
    )
}

unsafe extern "C" fn at_ring(regs: *mut larp_loader::callhook::Regs) {
    // SAFETY: the thunk's saved registers.
    let r = unsafe { &*regs };
    if silent_gap() {
        // SAFETY: the thunk's registers at this site.
        unsafe { silence_if_dry(r) };
    }
    let (channels, channel) = (r.rcx as u32, r.r8 as u32);
    if channel != 0 || channels == 0 || r.rdx == 0 {
        return;
    }
    join_pro_audio();
    if !counting() {
        return;
    }
    // SAFETY: as the title reads them right after this call: the first of `channels` records of
    // 16 bytes, under the title's lock; and the caller's frame, above the return address.
    let (held, frames) = unsafe {
        (
            ((r.rdx + 8) as *const u32).read_unaligned(),
            (&raw const r.ret).cast::<u8>().add(8 + FRAMES_AT).cast::<u32>().read_unaligned(),
        )
    };
    if frames == 0 || frames > 48_000 {
        return;
    }
    count(frames, held);
    static LAST_LINE: AtomicU64 = AtomicU64::new(0);
    let (start, last) = (CLOCK.get_or_init(Instant::now), &LAST_LINE);
    let us = start.elapsed().as_micros() as u64;
    let wait = us - LAST_BLOCK.swap(us, Relaxed).min(us);
    if wait < STOPPED_US {
        LONGEST_WAIT.fetch_max(wait, Relaxed);
    }
    let now = us / 1000;
    let was = last.load(Relaxed);
    if now - was < SPAN.as_millis() as u64 {
        return;
    }
    last.store(now, Relaxed);
    let text = line(
        BLOCKS.swap(0, Relaxed),
        DRY.swap(0, Relaxed),
        LONGEST.swap(0, Relaxed),
        LEAST_SPARE.swap(u32::MAX, Relaxed),
        frames,
        (now - was) as f32 / 1000.0,
        LONGEST_WAIT.swap(0, Relaxed),
    );
    tracing::info!("{text}");
}

/// `jne` at the start of `audio_tick` (title+0x43A_E230) to its own call of the update
/// (title+0x43A_E2EF); the same 6 bytes as a `jmp` there.
const TICK_BRANCH: usize = 0x43A_E246;
const TICK_JNE: [u8; 6] = [0x0F, 0x85, 0xA3, 0x00, 0x00, 0x00];
const TICK_JMP: [u8; 6] = [0xE9, 0xA4, 0x00, 0x00, 0x00, 0x90];

/// `LARP_AUDIO_TICK_INLINE=1`: the title's audio thread runs the engine's sound update (the mix,
/// Opus decoding, the DSP convolutions) itself, every tick.
///
/// `audio_tick` hands the update to a job worker, sleeps 2 ms (the word at title+0x9AE_9988,
/// set by `audio_system_init`) and runs it itself only if no worker has begun it; once a
/// worker has, it waits for that worker (title+0x178_4D0). On a busy processor the worker is a
/// thread at priority 6 to 10 among the title's busiest, and the mix comes late: the RTX 5050
/// laptop tester's gaps (up to 271 of 6000 blocks a minute) follow its long frames (r 0.73
/// over 62 minutes of build 58), and in 4 of 16 thread dumps of build 59 the audio thread
/// (priority 15) was waiting for that worker. The title runs the update itself when that word
/// is 0 (as at shutdown) or two flags are set: the same path, taken always.
///
/// Off by default and not in the tester set: on this PC with the game held to 3 threads
/// (runs at-on1, at-off1, at-on2, 12-18, about 50 ms of title CPU a frame) it gave no fewer
/// gaps (on: 0-103 a minute, off: 0-4).
fn inline_tick(base: usize) {
    if !switch("LARP_AUDIO_TICK_INLINE") {
        return;
    }
    // SAFETY: this exact image's (its hash) code, mapped at `base`, run by no thread yet;
    // `patch_bytes` checks the bytes it replaces.
    match unsafe { larp_loader::callhook::patch_bytes(base + TICK_BRANCH, &TICK_JNE, &TICK_JMP) } {
        Ok(()) => tracing::info!(
            "audio: the title's audio thread runs the sound update itself, without waiting for a job worker (LARP_AUDIO_TICK_INLINE=1)"
        ),
        Err(e) => tracing::warn!("audio: the sound update stays on the job workers: {e}"),
    }
}

/// `mov dword ptr [rcx+0E10h], 4` (title+0x1E7_F5BD): the mix steps the ring
/// holds. The ring's bytes, its allocation and the silent fill at the start
/// are computed from that field.
const RING_STEPS: usize = 0x1E7_F5BD;
const RING_STEPS_4: [u8; 10] = [0xC7, 0x81, 0x10, 0x0E, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00];

/// The same instruction storing `steps`.
fn ring_steps_bytes(steps: u8) -> [u8; 10] {
    let mut b = RING_STEPS_4;
    b[6] = steps;
    b
}

/// What `LARP_AUDIO_RING` asks for.
#[derive(Debug, PartialEq, Eq)]
enum Ring {
    /// Unset or `0`: the title's 4.
    Title,
    Steps(u8),
    Ignored,
}

fn parse_ring(value: Option<&str>) -> Ring {
    let Some(v) = value else { return Ring::Title };
    match v.trim().parse::<u8>() {
        Ok(0) => Ring::Title,
        Ok(n @ 5..=16) => Ring::Steps(n),
        _ => Ring::Ignored,
    }
}

/// `LARP_AUDIO_RING=<n>` (see the module).
fn ring_size(base: usize) {
    let value = std::env::var("LARP_AUDIO_RING").ok();
    let steps = match parse_ring(value.as_deref()) {
        Ring::Title => return,
        Ring::Ignored => {
            tracing::warn!("audio: LARP_AUDIO_RING={} ignored (5 to 16, or 0 for the title's 4)", value.unwrap_or_default());
            return;
        }
        Ring::Steps(n) => n,
    };
    // SAFETY: this exact image's (its hash) code, mapped at `base`, run by no thread yet;
    // `patch_bytes` checks the bytes it replaces.
    match unsafe { larp_loader::callhook::patch_bytes(base + RING_STEPS, &RING_STEPS_4, &ring_steps_bytes(steps)) } {
        Ok(()) => tracing::info!(
            "audio: the title's mix ring holds {steps} steps, {:.1} ms, instead of 4 (LARP_AUDIO_RING={steps})",
            f32::from(steps) * 256.0 / 48.0
        ),
        Err(e) => tracing::warn!("audio: the mix ring keeps the title's 4 steps: {e}"),
    }
}

/// `vcvttss2si ebp, xmm0` (title+0x1E9_51A5): the milliseconds the mix thread
/// sleeps after a step, into the argument of its `Sleep`. `xor ebp, ebp; nop`
/// there makes it `Sleep(0)`. With the ring full the thread does not pass here
/// and keeps its `Sleep(1)`.
const MIX_PACE: usize = 0x1E9_51A5;
const MIX_PACE_SLEEP: [u8; 4] = [0xC5, 0xFA, 0x2C, 0xE8];
const MIX_PACE_NONE: [u8; 4] = [0x31, 0xED, 0x66, 0x90];

/// `LARP_AUDIO_MIX_PACE=0` (see the module).
fn mix_pace(base: usize) {
    if !std::env::var("LARP_AUDIO_MIX_PACE").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    // SAFETY: as in `ring_size`.
    match unsafe { larp_loader::callhook::patch_bytes(base + MIX_PACE, &MIX_PACE_SLEEP, &MIX_PACE_NONE) } {
        Ok(()) => tracing::info!("audio: the title's mix thread does not sleep after a step while its ring has room (LARP_AUDIO_MIX_PACE=0)"),
        Err(e) => tracing::warn!("audio: the mix thread keeps its pacing sleep: {e}"),
    }
}

/// The update worker's `call audio_engine_update` (title+0x537_F82D), and that function.
const UPDATE_SITE: usize = 0x537_F82D;
const UPDATE: usize = 0x6D_8DA0;

/// The start of the minutes of [`held`] and of the "audio output:" lines: the first
/// block counted, or the first update, whichever comes first.
static CLOCK: OnceLock<Instant> = OnceLock::new();

/// How the late test holds an update.
#[derive(Debug, PartialEq, Eq)]
enum Hold {
    No,
    /// Busy, as a slower update is.
    Busy(Duration),
    /// Asleep, as a thread that is not run is.
    Sleep(Duration),
}

/// The late test's plan at `secs` since [`CLOCK`]: minute 1 nothing, minute 2 3 ms more on
/// every update, minute 3 20 ms once a second, minute 4 40 ms once a second, then nothing.
/// `new_second` is true for the first update of its second.
fn held(secs: u64, new_second: bool) -> Hold {
    let ms = Duration::from_millis;
    match secs / 60 {
        1 => Hold::Busy(ms(3)),
        2 if new_second => Hold::Sleep(ms(20)),
        3 if new_second => Hold::Sleep(ms(40)),
        _ => Hold::No,
    }
}

/// Runs on the update worker before each update (`LARP_AUDIO_LATE_TEST=1`).
unsafe extern "C" fn late(_: *mut larp_loader::callhook::Regs) {
    static SECOND: AtomicU64 = AtomicU64::new(u64::MAX);
    static MINUTE: AtomicU64 = AtomicU64::new(0);
    let secs = CLOCK.get_or_init(Instant::now).elapsed().as_secs();
    let new_second = SECOND.swap(secs, Relaxed) != secs;
    if MINUTE.swap(secs / 60, Relaxed) != secs / 60 {
        tracing::info!("audio late test: minute {} begins", secs / 60 + 1);
    }
    match held(secs, new_second) {
        Hold::No => {}
        Hold::Busy(d) => {
            let from = Instant::now();
            while from.elapsed() < d {
                std::hint::spin_loop();
            }
        }
        Hold::Sleep(d) => std::thread::sleep(d),
    }
}

/// `LARP_AUDIO_LATE_TEST=1` (see the module).
fn late_test(base: usize) {
    if !switch("LARP_AUDIO_LATE_TEST") {
        return;
    }
    // SAFETY: as in `ring_size`; `redirect_call` checks the call's bytes.
    match unsafe { larp_loader::callhook::redirect_call(base + UPDATE_SITE, base + UPDATE, late) } {
        Ok(()) => tracing::info!(
            "audio: TEST: the sound update is held on purpose: minute 2 +3 ms each, minute 3 20 ms a second, minute 4 40 ms a \
             second (LARP_AUDIO_LATE_TEST=1)"
        ),
        Err(e) => tracing::warn!("audio: the late test is not on: {e}"),
    }
}

/// Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    if blake3_hex != BUILD {
        return;
    }
    inline_tick(base);
    ring_size(base);
    mix_pace(base);
    late_test(base);
    if !(counting() || switch("LARP_AUDIO_MMCSS") || silent_gap()) {
        return;
    }
    // SAFETY: the offsets are this exact image's (its hash), mapped at `base`, and no title code
    // runs yet; `redirect_call` checks the call's bytes.
    match unsafe { larp_loader::callhook::redirect_call(base + SITE, base + TARGET, at_ring) } {
        Ok(()) => {
            if counting() {
                tracing::info!("audio output: blocks without a mix are counted, one line a minute (LARP_AUDIO_DRY=1)");
            }
            if silent_gap() {
                tracing::info!(
                    "audio output: a block the title's mix is not ready for gets silence, not what the device's buffer \
                     held (LARP_AUDIO_SILENT_GAP=0: left as it was)"
                );
            }
        }
        Err(e) => tracing::warn!("audio output: the output thread is not watched: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tick_jump_goes_where_the_branch_went() {
        const UPDATE_CALL: usize = 0x43A_E2EF;
        let rel = |b: &[u8]| i32::from_le_bytes(b.try_into().unwrap()) as isize;
        assert_eq!(TICK_BRANCH.wrapping_add_signed(6 + rel(&TICK_JNE[2..6])), UPDATE_CALL);
        assert_eq!(TICK_BRANCH.wrapping_add_signed(5 + rel(&TICK_JMP[1..5])), UPDATE_CALL);
    }

    #[test]
    fn the_ring_size_takes_5_to_16_and_0_keeps_the_titles() {
        assert_eq!(parse_ring(None), Ring::Title);
        assert_eq!(parse_ring(Some("0")), Ring::Title);
        assert_eq!(parse_ring(Some("5")), Ring::Steps(5));
        assert_eq!(parse_ring(Some(" 8 ")), Ring::Steps(8));
        assert_eq!(parse_ring(Some("16")), Ring::Steps(16));
        for bad in ["", "1", "4", "17", "256", "-8", "8.0", "on"] {
            assert_eq!(parse_ring(Some(bad)), Ring::Ignored, "{bad:?}");
        }
    }

    #[test]
    fn the_ring_patch_changes_only_the_stored_number() {
        assert_eq!(RING_STEPS_4[6..10], 4u32.to_le_bytes());
        let b = ring_steps_bytes(8);
        assert_eq!(b, [0xC7, 0x81, 0x10, 0x0E, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00]);
        assert_eq!(MIX_PACE_SLEEP.len(), MIX_PACE_NONE.len());
    }

    #[test]
    fn the_late_test_follows_its_minutes() {
        let ms = Duration::from_millis;
        for new_second in [false, true] {
            assert_eq!(held(0, new_second), Hold::No);
            assert_eq!(held(59, new_second), Hold::No);
            assert_eq!(held(60, new_second), Hold::Busy(ms(3)));
            assert_eq!(held(119, new_second), Hold::Busy(ms(3)));
            assert_eq!(held(240, new_second), Hold::No);
        }
        assert_eq!(held(120, true), Hold::Sleep(ms(20)));
        assert_eq!(held(180, true), Hold::Sleep(ms(40)));
        assert_eq!(held(120, false), Hold::No);
        assert_eq!(held(239, false), Hold::No);
    }

    /// The saved registers with the caller's frame right above them, as the
    /// thunk leaves them on the stack.
    #[repr(C)]
    struct AtSite {
        regs: larp_loader::callhook::Regs,
        frame: [u8; 0x40],
    }

    fn at_site(channels: u32, channel: u32, records: &[[u32; 4]], frames: u32, buffer: *mut f32) -> AtSite {
        let mut s = AtSite {
            regs: larp_loader::callhook::Regs {
                r11: 0,
                r10: 0,
                r9: 0,
                r8: u64::from(channel),
                rdx: records.as_ptr() as u64,
                rcx: u64::from(channels),
                rax: 0,
                flags: 0,
                ret: 0,
            },
            frame: [0; 0x40],
        };
        s.frame[FRAMES_AT..FRAMES_AT + 4].copy_from_slice(&frames.to_le_bytes());
        s.frame[BUFFER_AT..BUFFER_AT + 8].copy_from_slice(&(buffer as u64).to_le_bytes());
        s
    }

    #[test]
    fn a_block_without_a_mix_gets_silence_and_one_with_it_is_left_to_the_title() {
        // Two channels: the first's ring holds 1924 bytes, the second's 1920.
        let records = [[0, 0, 1924, 0], [0, 0, 1920, 0]];
        let mut buffer = vec![0.5f32; 480];
        let s = at_site(2, 0, &records, 480, buffer.as_mut_ptr());
        unsafe { silence_if_dry(&s.regs) };
        assert!(buffer.iter().all(|&x| x == 0.5), "a mix there: the title copies it");
        let s = at_site(2, 1, &records, 480, buffer.as_mut_ptr());
        unsafe { silence_if_dry(&s.regs) };
        assert!(buffer.iter().all(|&x| x == 0.0), "no mix: silence");
        // A channel past the records is read by the title as empty.
        buffer.fill(0.5);
        let s = at_site(2, 2, &records, 480, buffer.as_mut_ptr());
        unsafe { silence_if_dry(&s.regs) };
        assert!(buffer.iter().all(|&x| x == 0.0));
        // No buffer or a block size out of reason: nothing written.
        let s = at_site(2, 1, &records, 480, std::ptr::null_mut());
        unsafe { silence_if_dry(&s.regs) };
        buffer.fill(0.5);
        let s = at_site(2, 1, &records, 0, buffer.as_mut_ptr());
        unsafe { silence_if_dry(&s.regs) };
        assert!(buffer.iter().all(|&x| x == 0.5));
    }

    #[test]
    fn a_block_is_copied_only_when_the_ring_holds_more_than_it() {
        assert!(!copied(480, 0));
        assert!(!copied(480, 1920));
        assert!(copied(480, 1924));
    }

    #[test]
    fn the_line_gives_gaps_in_milliseconds() {
        let l = line(5998, 3, 2, 0, 480, 60.0, 21_400);
        assert!(l.contains("3 of 5998 blocks in 60 s"), "{l}");
        assert!(l.contains("a gap of 10 ms"), "{l}");
        assert!(l.contains("longest gap 20 ms"), "{l}");
        assert!(l.contains("6000 blocks were due, the longest time between two was 21.4 ms"), "{l}");
        assert!(line(6000, 0, 0, 240, 480, 60.0, 10_000).contains("ahead 5.0 ms"));
    }
}
