//! Windows commit pressure cuts the mip textures kept for speed (`LARP_COMMIT_PRESSURE=1`, off by default).
//!
//! Near the commit limit (memory and the page files) a commit the title or the layer asks for is refused (os error
//! 1455) and the run ends, while the layer still holds mip textures it keeps only so that a return to a place has
//! them at once ([`crate::mips`]'s kept ceiling, 128 to 512 MB). With the switch on, the headroom (what Windows can
//! still commit) is looked at once a second, and
//! - under 3 GiB ([`Level::Tight`]): the kept ceiling is halved;
//! - under 1.5 GiB ([`Level::Critical`]): no unused mip texture is kept.
//!
//! A level is left only well above where it is entered (5 GiB and 2.5 GiB), so a headroom that swings near a
//! threshold does not move it back and forth. A change of level is said once. Port of the mips part of
//! ka1qux/clancy-larp cbc35cb043 (CLANCY_COMMIT_PRESSURE; GPL-3.0); its cut of the kept empty texture heaps is not
//! ported. Meant for PCs with 16 GB of RAM and a small page file; none shown on the owner's PC.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum Level {
    Normal = 0,
    Tight = 1,
    Critical = 2,
}

/// Entered under, and left to the level below from (bytes of headroom).
const TIGHT_BELOW: u64 = 3 << 30;
const CRITICAL_BELOW: u64 = 3 << 29;
const NORMAL_FROM: u64 = 5 << 30;
const TIGHT_FROM: u64 = 5 << 29;

impl Level {
    fn from_stored(v: u8) -> Self {
        match v {
            1 => Level::Tight,
            2 => Level::Critical,
            _ => Level::Normal,
        }
    }

    /// The level after `was` for a look that finds `headroom` bytes.
    fn after(was: Level, headroom: u64) -> Level {
        if headroom >= NORMAL_FROM {
            return Level::Normal;
        }
        if headroom < CRITICAL_BELOW {
            return Level::Critical;
        }
        match was {
            Level::Normal if headroom < TIGHT_BELOW => Level::Tight,
            Level::Critical if headroom < TIGHT_FROM => Level::Critical,
            Level::Critical => Level::Tight,
            other => other,
        }
    }
}

fn mips_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_COMMIT_PRESSURE").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_COMMIT_PRESSURE_HEAPS=1` (off by default): the same levels cut the empty texture heaps the allocator
/// keeps in give-back mode (`LARP_KEEP_EMPTY_HEAPS=1`, [`crate::texheap::keep_empty`]) to their floor of two heaps
/// at [`Level::Tight`] and [`Level::Critical`]. The floor stays so that the heaps emptied last are still there
/// for a late read of their textures. The cut applies at the next ask and, with a change of level, at once.
/// Port of the heaps part of ka1qux/clancy-larp cbc35cb043 (CLANCY_COMMIT_PRESSURE; GPL-3.0).
fn heaps_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_COMMIT_PRESSURE_HEAPS").is_ok_and(|v| v.trim() == "1"))
}

fn on() -> bool {
    mips_on() || heaps_on()
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Normal as u8);
static LOOKED_MS: AtomicU64 = AtomicU64::new(0);

/// Windows' commit headroom now, in bytes.
fn headroom() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data; the length set as the call asks.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a structure of ours.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullAvailPageFile)
}

/// The level now, looked at no more than once a second (`Level::Normal` when neither switch is on).
fn look() -> Level {
    if !on() {
        return Level::Normal;
    }
    let now = crate::host::now_ms();
    let last = LOOKED_MS.load(Relaxed);
    if last == 0 || now.saturating_sub(last) >= 1000 {
        LOOKED_MS.store(now.max(1), Relaxed);
        if let Some(h) = headroom() {
            let was = Level::from_stored(LEVEL.load(Relaxed));
            let now_level = Level::after(was, h);
            if now_level != was {
                LEVEL.store(now_level as u8, Relaxed);
                if heaps_on() {
                    crate::texheap::recut_empty();
                }
                tracing::info!(
                    headroom_mib = h >> 20,
                    "memory: commit pressure {was:?} to {now_level:?} (LARP_COMMIT_PRESSURE=1); {}",
                    match now_level {
                        Level::Normal => "kept mip textures back to their usual ceiling",
                        Level::Tight => "kept mip textures held to half their ceiling",
                        Level::Critical => "no mip texture kept",
                    }
                );
            }
        }
    }
    Level::from_stored(LEVEL.load(Relaxed))
}

/// The level now for the kept mip textures: [`Level::Normal`] without `LARP_COMMIT_PRESSURE=1`.
pub(crate) fn level() -> Level {
    if mips_on() { look() } else { Level::Normal }
}

/// The level now for the empty texture heaps kept: [`Level::Normal`] without `LARP_COMMIT_PRESSURE_HEAPS=1`.
pub(crate) fn heap_level() -> Level {
    if heaps_on() { look() } else { Level::Normal }
}

/// The level last found, for the heaps, with no look: [`Level::Normal`] without the switch.
pub(crate) fn stored_heap_level() -> Level {
    if heaps_on() { Level::from_stored(LEVEL.load(Relaxed)) } else { Level::Normal }
}

/// The bytes of empty heaps kept for `most` asked: as asked when normal, held to `floor` when tight or critical.
pub(crate) fn empty_heaps_under(most: u64, floor: u64, level: Level) -> u64 {
    match level {
        Level::Normal => most,
        Level::Tight | Level::Critical => most.min(floor),
    }
}

/// `LARP_COMMIT_SHARE=1` (off by default): the alias pool's host copies share memory ([`crate::cardmem::share_pool`])
/// also on a card with room when Windows has under 3 GiB of commit headroom or over half of its commit limit is
/// used, at the pool's layout (a pool laid out is not taken apart). Port of larpcity/larp 278237d488 (#154; its
/// pooled-target clears are not taken), GPL-3.0.
pub(crate) fn share_under_pressure() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("LARP_COMMIT_SHARE").is_ok_and(|v| v.trim() == "1")) {
        return false;
    }
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data; the length set as the call asks.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a structure of ours.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return false;
    }
    commit_wants_sharing(m.ullAvailPageFile, m.ullTotalPageFile)
}

/// Whether `avail` of `total` bytes of commit call for sharing: under 3 GiB left, or over half used.
fn commit_wants_sharing(avail: u64, total: u64) -> bool {
    avail < TIGHT_BELOW || total.saturating_sub(avail) > total / 2
}

/// The kept mip textures' ceiling `limit` (`None`: none) at `level`: as it is when normal, half when tight, none
/// kept when critical.
pub(crate) fn kept_under(limit: Option<u64>, level: Level) -> Option<u64> {
    match level {
        Level::Normal => limit,
        Level::Tight => limit.map(|l| l / 2),
        Level::Critical => Some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn a_level_is_left_only_well_above_where_it_was_entered() {
        assert_eq!(Level::after(Level::Normal, 4 * GIB), Level::Normal);
        assert_eq!(Level::after(Level::Normal, 2 * GIB), Level::Tight);
        assert_eq!(Level::after(Level::Tight, 4 * GIB), Level::Tight);
        assert_eq!(Level::after(Level::Tight, 5 * GIB), Level::Normal);
        assert_eq!(Level::after(Level::Tight, GIB), Level::Critical);
        assert_eq!(Level::after(Level::Normal, GIB), Level::Critical);
        assert_eq!(Level::after(Level::Critical, 2 * GIB), Level::Critical);
        assert_eq!(Level::after(Level::Critical, 3 * GIB), Level::Tight);
        assert_eq!(Level::after(Level::Critical, 6 * GIB), Level::Normal);
    }

    #[test]
    fn the_ceiling_follows_the_level() {
        assert_eq!(kept_under(Some(400), Level::Normal), Some(400));
        assert_eq!(kept_under(None, Level::Normal), None);
        assert_eq!(kept_under(Some(400), Level::Tight), Some(200));
        assert_eq!(kept_under(None, Level::Tight), None);
        assert_eq!(kept_under(Some(400), Level::Critical), Some(0));
        assert_eq!(kept_under(None, Level::Critical), Some(0));
    }


    #[test]
    fn the_heaps_kept_are_held_to_the_floor_under_pressure() {
        assert_eq!(empty_heaps_under(900, 128, Level::Normal), 900);
        assert_eq!(empty_heaps_under(900, 128, Level::Tight), 128);
        assert_eq!(empty_heaps_under(900, 128, Level::Critical), 128);
        assert_eq!(empty_heaps_under(64, 128, Level::Critical), 64);
    }

    #[test]
    fn sharing_is_wanted_with_little_commit_left_or_half_used() {
        assert!(commit_wants_sharing(2 * GIB, 100 * GIB));
        assert!(commit_wants_sharing(20 * GIB, 60 * GIB));
        assert!(!commit_wants_sharing(60 * GIB, 100 * GIB));
        assert!(!commit_wants_sharing(50 * GIB, 100 * GIB));
    }
    #[test]
    fn nothing_is_looked_at_without_the_switch() {
        if !on() {
            assert_eq!(level(), Level::Normal);
            assert_eq!(LOOKED_MS.load(Relaxed), 0);
        }
    }
}
