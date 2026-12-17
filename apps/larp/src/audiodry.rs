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
//! `LARP_AUDIO_MMCSS=1`: the output thread joins Windows' "Pro Audio" class
//! (the multimedia class scheduler), as Windows asks of a thread that feeds
//! a device: ahead of every normal thread of the PC for the few
//! microseconds a block's copy takes. The title gives it 15, the highest
//! outside the real-time classes, which its recording threads can have too.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The build the addresses are of.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// `call ring_record(count, records, channel)` in the render function, and that function.
const SITE: usize = 0x43A_E037;
const TARGET: usize = 0x4D9_FB90;
/// The block's frames, a dword of the render function's frame (`[rsp+24h]` at the call).
const FRAMES_AT: usize = 0x24;
/// The time between two lines.
const SPAN: Duration = Duration::from_secs(60);

static BLOCKS: AtomicU64 = AtomicU64::new(0);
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
    static SINCE: OnceLock<(Instant, AtomicU64)> = OnceLock::new();
    let (start, last) = SINCE.get_or_init(|| (Instant::now(), AtomicU64::new(0)));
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

/// Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    if !(counting() || switch("LARP_AUDIO_MMCSS")) || blake3_hex != BUILD {
        return;
    }
    // SAFETY: the offsets are this exact image's (its hash), mapped at `base`, and no title code
    // runs yet; `redirect_call` checks the call's bytes.
    match unsafe { larp_loader::callhook::redirect_call(base + SITE, base + TARGET, at_ring) } {
        Ok(()) if counting() => {
            tracing::info!("audio output: blocks without a mix are counted, one line a minute (LARP_AUDIO_DRY=1)")
        }
        Ok(()) => {}
        Err(e) => tracing::warn!("audio output: the output thread is not watched: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
