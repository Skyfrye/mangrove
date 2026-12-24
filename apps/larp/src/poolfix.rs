// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from larp-more-better apps/larp/src/poolfix.rs (v0.5.2-hotfix-experimental, 42e1644).

//! The title's 48-byte render record pool (in GPU slab R3) and its 32-byte
//! GPU record pool (sub-pool 9, in GPU slab R4), made deeper at the start
//! (`LARP_RECORD_POOL=1`; off by default: it hooks the title and adds up to
//! 8 MiB to its slabs).
//!
//! The fault it cures: `sub_144F3FAD0` pops the 48-byte pool's free list
//! (`qword_148F237C8`), twice, and writes the record's template through the
//! result without a test. With all records in use (20,000 as shipped) the
//! list holds its end mark `0x1FFFF`, the result is null and the write at
//! title+0x4F3FC13 faults (`0xC0000005`, write to +0x10). Dense crowds get
//! there.
//!
//! Three detours, all placed or none:
//! 1. `gpu_slabs_init`: 4 MiB more for R3 (and for R4 when the 32-byte pool
//!    grows too) before the title allocates them. Should the larger
//!    allocation fail, the title's sizes are put back and it is called again.
//! 2. `frameheap_layout_init`: the 48-byte pool's record count in the
//!    caller's block, raised before the title lays R3 out from it.
//! 3. `gpupool_count_lookup`: the 32-byte pool's count, raised for all four
//!    of the title's readers (`LARP_RECORD_POOL_32=0` leaves this one out
//!    and R4 as it is).
//!
//! The bound of 40,000, checked in the title's code for this port: a record
//! given up goes into a per-frame list of 40,000 indices with no test for
//! room (`sub_1400B4480`: two such lists at title+0x8F71F50, each
//! 8 + 40,000 * 4 bytes, the count at title+0x8FC0178), and is back in the
//! pool only two frames on (`sub_145244D50`). So one frame's list holds each
//! record at most once, and a pool of up to 40,000 cannot overrun it; a
//! larger one could. The other limits lie above it: the free list's index
//! is 17 bits with `0x1FFFF` as its end, and `sub_140CC0F80` makes the pool
//! only below `0x600000` bytes.
//!
//! Not settled by reading: the 24 GPU sub-pools share one such list of
//! 40,000 (`sub_1400B44B0`, title+0x8F23D30), so a deeper sub-pool 9 raises
//! what one frame could put there. The start-up line of detour 2 gives the
//! sum of their counts, before and after.
//!
//! `LARP_RECORD_POOL`: unset, `0`, `off`, `false`, `no`: nothing is changed.
//! `1`, `on`, `true`, `yes`, `auto`: 40,000 records in each pool. A number:
//! that many, held to 20,000..=40,000.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use larp_game::hooks::{Function, RecordPools};

/// Added to R3, and to R4 when the 32-byte pool grows, before the title
/// allocates them (it rounds each to 64 KiB).
const R3_EXTRA_BYTES: u64 = 4 * 1024 * 1024;
const R4_EXTRA_BYTES: u64 = 4 * 1024 * 1024;
/// Of that, left unused for the title's alignment of what follows.
const SLAB_HEADROOM_BYTES: u64 = 1024 * 1024;

const RECORD48_STRIDE: u64 = 48;
const RECORD32_STRIDE: u64 = 32;

/// The 48-byte pool's count as shipped; a pool is never made smaller.
const MIN_RECORD_COUNT: u32 = 20_000;
/// A frame's list of records given up (see the module).
const RING_SLOTS: u32 = 40_000;
const DEFAULT_RECORD_COUNT: u32 = 40_000;
const MAX_RECORD_COUNT: u32 = RING_SLOTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolConfig {
    Default,
    Explicit(u32),
}

struct At {
    rp: RecordPools,
    base: usize,
    cfg: PoolConfig,
    grow32: bool,
}

static AT: OnceLock<At> = OnceLock::new();
static SLABS_GROWN: AtomicBool = AtomicBool::new(false);
static LOGGED_RECORD32: AtomicBool = AtomicBool::new(false);

static ORIG_GPU_SLABS_INIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_FRAMEHEAP_LAYOUT_INIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GPUPOOL_COUNT_LOOKUP: AtomicUsize = AtomicUsize::new(0);

fn at() -> &'static At {
    AT.get().expect("poolfix hooks installed before title runs")
}

/// `LARP_RECORD_POOL` as the module says: `Ok(None)` is off.
fn parse_config(value: Option<&str>) -> Result<Option<PoolConfig>, String> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(None),
        "1" | "on" | "true" | "auto" | "yes" => Ok(Some(PoolConfig::Default)),
        _ => match trimmed.parse::<u32>() {
            Ok(0) => Ok(None),
            Ok(n) => Ok(Some(PoolConfig::Explicit(n.clamp(MIN_RECORD_COUNT, MAX_RECORD_COUNT)))),
            Err(_) => Err(format!("invalid LARP_RECORD_POOL={raw:?}")),
        },
    }
}

/// `LARP_RECORD_POOL_32`: whether the 32-byte pool grows with the 48-byte
/// one. Only an explicit off says no.
fn parse_grow32(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// The count to give a pool of `stock` records when `desired` are wanted:
/// at most `MAX_RECORD_COUNT` and what the slab's extra bytes hold, never
/// below `stock`, and 0 for a pool that has none.
fn bounded_target(stock: u32, desired: u32, stride: u64, extra_slab_bytes: u64) -> u32 {
    if stock == 0 {
        return 0;
    }
    let usable = extra_slab_bytes.saturating_sub(SLAB_HEADROOM_BYTES);
    let max_delta = (usable / stride).min(u64::from(u32::MAX)) as u32;
    let budget_cap = stock.saturating_add(max_delta).min(MAX_RECORD_COUNT);
    desired.min(budget_cap).max(stock)
}

fn record48_target_count(stock: u32, cfg: PoolConfig) -> u32 {
    let desired = match cfg {
        PoolConfig::Default => DEFAULT_RECORD_COUNT,
        PoolConfig::Explicit(n) => n,
    };
    bounded_target(stock, desired, RECORD48_STRIDE, R3_EXTRA_BYTES)
}

fn record32_target_count(stock: u32, cfg: PoolConfig) -> u32 {
    let desired = match cfg {
        // Twice the stock, 40,000 at least, so the pool gains room whatever
        // the game configuration gave it.
        PoolConfig::Default => DEFAULT_RECORD_COUNT.max(stock.saturating_mul(2)),
        PoolConfig::Explicit(n) => n,
    };
    bounded_target(stock, desired, RECORD32_STRIDE, R4_EXTRA_BYTES)
}

/// In place of `gpu_slabs_init`: the slab sizes raised, then the function.
/// If its allocation fails, the title's sizes are put back, `SLABS_GROWN`
/// stays false (so no count is raised) and it is called again.
extern "system" fn hook_gpu_slabs_init() -> u64 {
    let t = at();
    // SAFETY: the function as it was.
    let orig: extern "system" fn() -> u64 = unsafe { std::mem::transmute(ORIG_GPU_SLABS_INIT.load(Ordering::Acquire)) };
    let r3_ptr = (t.base + t.rp.r3_slab_size) as *mut u64;
    let r4_ptr = (t.base + t.rp.r4_slab_size) as *mut u64;

    // SAFETY: the title's two u64 slab sizes, read only by `gpu_slabs_init`,
    // once, at its start.
    let (old_r3, old_r4) = unsafe { (r3_ptr.read_unaligned(), r4_ptr.read_unaligned()) };
    if old_r3 == 0 || old_r4 == 0 {
        return orig();
    }

    let new_r3 = old_r3.saturating_add(R3_EXTRA_BYTES);
    let new_r4 = if t.grow32 { old_r4.saturating_add(R4_EXTRA_BYTES) } else { old_r4 };
    // SAFETY: as above.
    unsafe {
        r3_ptr.write_unaligned(new_r3);
        r4_ptr.write_unaligned(new_r4);
    }

    let ret = orig();
    if (ret as u8) != 0 {
        SLABS_GROWN.store(true, Ordering::Release);
        tracing::info!(
            "poolfix: grew GPU slabs R3 {} -> {} MiB, R4 {} -> {} MiB",
            old_r3 >> 20,
            new_r3 >> 20,
            old_r4 >> 20,
            new_r4 >> 20
        );
        return ret;
    }

    // The function has freed what it had allocated (`sub_142481C30`).
    SLABS_GROWN.store(false, Ordering::Release);
    // SAFETY: as above.
    unsafe {
        r3_ptr.write_unaligned(old_r3);
        r4_ptr.write_unaligned(old_r4);
    }
    tracing::warn!("poolfix: the larger R3/R4 allocation failed; the title's own sizes again, pools left as they are");
    orig()
}

/// In place of `frameheap_layout_init(cfg, r4_bytes, n)`: the 48-byte pool's
/// count in `cfg` raised, then the function.
extern "system" fn hook_frameheap_layout_init(cfg_ptr: usize, r4_bytes: usize, param_3: i32) {
    let t = at();
    // SAFETY: the function as it was.
    let orig: extern "system" fn(usize, usize, i32) =
        unsafe { std::mem::transmute(ORIG_FRAMEHEAP_LAYOUT_INIT.load(Ordering::Acquire)) };

    if SLABS_GROWN.load(Ordering::Acquire) && cfg_ptr != 0 {
        let count_ptr = (cfg_ptr + t.rp.record48_count_offset) as *mut u32;
        // SAFETY: the caller's block on its stack, alive for this call; the
        // u32 there is the pool's record count.
        let old_n = unsafe { count_ptr.read_unaligned() };
        let new_n = record48_target_count(old_n, t.cfg);
        if new_n > old_n {
            // SAFETY: as above.
            unsafe { count_ptr.write_unaligned(new_n) };
            let extra_kib = (u64::from(new_n - old_n) * RECORD48_STRIDE) >> 10;
            tracing::info!("poolfix: 48-byte render record pool {old_n} -> {new_n} (+{extra_kib} KiB in R3)");
        }
        log_sub_pools(t);
    }

    // `LARP_TEST_LAYOUT_LATE=<ms>` (tests only): the set-up comes that much later, so the loading screen asks its
    // frame memory before it and the title stops at the start (what `LARP_FRAME_POOL_WAIT` is for).
    if let Some(ms) = std::env::var("LARP_TEST_LAYOUT_LATE").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
        tracing::warn!("poolfix: the frame memory's set-up held back {ms} ms (LARP_TEST_LAYOUT_LATE, tests only)");
        std::thread::sleep(std::time::Duration::from_millis(ms.min(8_000)));
    }
    orig(cfg_ptr, r4_bytes, param_3);
}

/// One line: the sum of the GPU sub-pools' counts as the title has them and
/// as they are after the growth, beside the 40,000 places of the one list a
/// frame's given-up sub-pool records go into (see the module).
fn log_sub_pools(t: &At) {
    // With detour 3 in place the title's own answer is behind its
    // trampoline; without it the function stands as it was. The caller of
    // `frameheap_layout_init` has just asked it for every pool itself.
    let stock: extern "system" fn(u32) -> u32 = match ORIG_GPUPOOL_COUNT_LOOKUP.load(Ordering::Acquire) {
        // SAFETY: the title's function at its place in the mapped image.
        0 => unsafe { std::mem::transmute(t.base + t.rp.gpupool_count_lookup.rva) },
        // SAFETY: the function as it was.
        trampoline => unsafe { std::mem::transmute(trampoline) },
    };
    let (mut before, mut after) = (0u64, 0u64);
    for i in 0..t.rp.sub_pools {
        let n = stock(i);
        before += u64::from(n);
        after += u64::from(if t.grow32 && i == t.rp.record32_pool_index { record32_target_count(n, t.cfg) } else { n });
    }
    tracing::info!(
        "poolfix: the {} GPU sub-pools hold {before} records in all, {after} with the growth; their frame list has {RING_SLOTS} places",
        t.rp.sub_pools
    );
}

/// In place of `gpupool_count_lookup(pool)`: the function, and for the
/// 32-byte pool its count raised.
extern "system" fn hook_gpupool_count_lookup(pool_idx: u32) -> u32 {
    let t = at();
    // SAFETY: the function as it was.
    let orig: extern "system" fn(u32) -> u32 =
        unsafe { std::mem::transmute(ORIG_GPUPOOL_COUNT_LOOKUP.load(Ordering::Acquire)) };
    let stock = orig(pool_idx);

    if pool_idx == t.rp.record32_pool_index && SLABS_GROWN.load(Ordering::Acquire) {
        let grown = record32_target_count(stock, t.cfg);
        if grown > stock && !LOGGED_RECORD32.swap(true, Ordering::AcqRel) {
            let extra_kib = (u64::from(grown - stock) * RECORD32_STRIDE) >> 10;
            tracing::info!("poolfix: 32-byte GPU record pool[{pool_idx}] {stock} -> {grown} (+{extra_kib} KiB in R4)");
        }
        return grown;
    }

    stock
}

/// Places every detour of `detours`; if one fails, the ones already placed
/// are taken out again and their trampoline pointers cleared.
fn install_all_atomic<FDetour, FRestore>(
    base: usize,
    detours: &[(&str, Function, usize, &AtomicUsize)],
    mut apply_detour: FDetour,
    mut restore_bytes: FRestore,
) -> Result<usize, String>
where
    FDetour: FnMut(usize, &[u8], &[usize], usize, &AtomicUsize) -> Result<(), String>,
    FRestore: FnMut(usize, &[u8]),
{
    let mut placed: Vec<(usize, &'static [u8], &AtomicUsize)> = Vec::with_capacity(detours.len());
    for &(name, f, hook, original) in detours {
        if let Err(e) = apply_detour(base + f.rva, f.entry, f.rip_relative, hook, original) {
            for (addr, orig_bytes, orig_tramp) in placed.into_iter().rev() {
                restore_bytes(addr, orig_bytes);
                orig_tramp.store(0, Ordering::Release);
            }
            return Err(format!("{name} at title+{:#x} not detoured: {e}; all poolfix hooks taken out again", f.rva));
        }
        placed.push((base + f.rva, f.entry, original));
    }
    Ok(placed.len())
}

/// # Safety
/// `target` is mapped code of `orig.len()` bytes that no thread runs.
unsafe fn restore_code_bytes(target: usize, orig: &[u8]) {
    let mut current = vec![0u8; orig.len()];
    // SAFETY: by contract.
    unsafe { core::ptr::copy_nonoverlapping(target as *const u8, current.as_mut_ptr(), orig.len()) };
    if current != orig {
        // SAFETY: by contract.
        if let Err(e) = unsafe { larp_loader::patch(target, &current, orig) } {
            tracing::error!("poolfix: could not put the bytes at {target:#x} back: {e}");
        }
    }
}

/// Places the record pool growth in the image at `base` when
/// `LARP_RECORD_POOL` asks for it and the build has a table: every place is
/// compared first, and any difference leaves all of them out. Call before
/// the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let raw = std::env::var("LARP_RECORD_POOL").ok();
    let cfg = match parse_config(raw.as_deref()) {
        Ok(Some(c)) => c,
        Ok(None) => {
            tracing::info!("poolfix: off (LARP_RECORD_POOL=1 makes the title's record pools deeper)");
            return;
        }
        Err(why) => {
            tracing::warn!("poolfix: {why}; off");
            return;
        }
    };
    let grow32 = parse_grow32(std::env::var("LARP_RECORD_POOL_32").ok().as_deref());

    let Some(rp) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.record_pools) else {
        tracing::warn!("poolfix: no record pool table for this build, left out");
        return;
    };

    let mut detours: Vec<(&str, Function, usize, &AtomicUsize)> = vec![
        ("gpu_slabs_init", rp.gpu_slabs_init, hook_gpu_slabs_init as *const () as usize, &ORIG_GPU_SLABS_INIT),
        (
            "frameheap_layout_init",
            rp.frameheap_layout_init,
            hook_frameheap_layout_init as *const () as usize,
            &ORIG_FRAMEHEAP_LAYOUT_INIT,
        ),
    ];
    if grow32 {
        detours.push((
            "gpupool_count_lookup",
            rp.gpupool_count_lookup,
            hook_gpupool_count_lookup as *const () as usize,
            &ORIG_GPUPOOL_COUNT_LOOKUP,
        ));
    }
    // The lookup is compared also when it is not detoured: the sub-pool line calls it.
    for (name, f) in [
        ("gpu_slabs_init", rp.gpu_slabs_init),
        ("frameheap_layout_init", rp.frameheap_layout_init),
        ("gpupool_count_lookup", rp.gpupool_count_lookup),
    ] {
        // SAFETY: the mapped title image, before any title thread runs.
        let got = unsafe { core::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        if got != f.entry {
            tracing::warn!("poolfix: title+{:#x} ({name}) is not the code of this build; left out", f.rva);
            return;
        }
    }

    // The hooks read `AT`; it is there before the first of them can run.
    if AT.set(At { rp, base, cfg, grow32 }).is_err() {
        return;
    }
    match install_all_atomic(
        base,
        &detours,
        |addr, entry, rip_rel, hook, orig| {
            // SAFETY: every place compared above, before any title thread runs.
            unsafe { larp_loader::detour(addr, entry, rip_rel, hook, orig) }.map_err(|e| e.to_string())
        },
        // SAFETY: as above.
        |addr, orig| unsafe { restore_code_bytes(addr, orig) },
    ) {
        Ok(placed) => {
            let pools = if grow32 { "the 48-byte and 32-byte record pools" } else { "the 48-byte record pool (LARP_RECORD_POOL_32=0)" };
            tracing::info!("poolfix: on (LARP_RECORD_POOL), {placed} hooks placed to deepen {pools}");
        }
        Err(why) => tracing::warn!("poolfix: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    /// Ours: the switch is off unless it is set, so build 49's behaviour stays.
    #[test]
    fn the_growth_is_off_unless_asked_for() {
        assert_eq!(parse_config(None), Ok(None));
        assert_eq!(parse_config(Some("")), Ok(None));
        assert_eq!(parse_config(Some("  ")), Ok(None));
        assert_eq!(parse_config(Some("0")), Ok(None));
        assert_eq!(parse_config(Some("off")), Ok(None));
        assert_eq!(parse_config(Some("FALSE")), Ok(None));
        assert_eq!(parse_config(Some("no")), Ok(None));
    }

    #[test]
    fn env_config_parses_on_and_clamped_explicit() {
        assert_eq!(parse_config(Some("1")), Ok(Some(PoolConfig::Default)));
        assert_eq!(parse_config(Some("auto")), Ok(Some(PoolConfig::Default)));
        assert_eq!(parse_config(Some(" On ")), Ok(Some(PoolConfig::Default)));
        assert_eq!(parse_config(Some("32000")), Ok(Some(PoolConfig::Explicit(32_000))));
        assert_eq!(parse_config(Some("50000")), Ok(Some(PoolConfig::Explicit(40_000))));
        assert_eq!(parse_config(Some("500")), Ok(Some(PoolConfig::Explicit(MIN_RECORD_COUNT))));
        assert_eq!(parse_config(Some("999999")), Ok(Some(PoolConfig::Explicit(MAX_RECORD_COUNT))));
        assert!(parse_config(Some("bogus")).is_err());
    }

    /// Ours: the 32-byte pool follows the 48-byte one unless it is switched off by name.
    #[test]
    fn the_32_byte_pool_grows_unless_switched_off() {
        assert!(parse_grow32(None));
        assert!(parse_grow32(Some("1")));
        assert!(parse_grow32(Some("")));
        assert!(!parse_grow32(Some("0")));
        assert!(!parse_grow32(Some(" OFF ")));
    }

    #[test]
    fn targets_respect_the_ring_the_sentinel_and_the_slab_budgets() {
        // The title's limits:
        // 1. a frame's list of given-up records has 40,000 places and no test for room;
        assert!(MAX_RECORD_COUNT <= RING_SLOTS);
        // 2. sub-pool indices are kept as u16 in the 48-byte record;
        assert!(MAX_RECORD_COUNT < u32::from(u16::MAX));
        // 3. the free list's end mark is 0x1FFFF;
        assert!(MAX_RECORD_COUNT < 0x1_FFFF);
        // 4. `sub_140CC0F80` makes the 48-byte pool only below 0x600000 bytes.
        assert!(u64::from(MAX_RECORD_COUNT) * RECORD48_STRIDE < 0x60_0000);

        // A pool the title has none of stays so.
        assert_eq!(record48_target_count(0, PoolConfig::Default), 0);
        assert_eq!(record32_target_count(0, PoolConfig::Default), 0);

        assert_eq!(record48_target_count(20_000, PoolConfig::Default), 40_000);
        assert_eq!(record32_target_count(20_000, PoolConfig::Default), 40_000);
        assert_eq!(record32_target_count(40_000, PoolConfig::Default), 40_000);
        // Never smaller than the title's own.
        assert_eq!(record48_target_count(50_000, PoolConfig::Default), 50_000);
        // No count asked for passes 40,000, and the growth fits the extra slab bytes.
        for asked in [20_001, 39_999, 40_000, 40_001, 60_000, u32::MAX] {
            let r48 = record48_target_count(20_000, PoolConfig::Explicit(asked));
            assert!((20_000..=40_000).contains(&r48));
            assert!(u64::from(r48 - 20_000) * RECORD48_STRIDE <= R3_EXTRA_BYTES - SLAB_HEADROOM_BYTES);
        }
        let r32 = record32_target_count(16_384, PoolConfig::Explicit(65_000));
        assert_eq!(r32, 40_000);
        assert!(u64::from(r32 - 16_384) * RECORD32_STRIDE <= R4_EXTRA_BYTES - SLAB_HEADROOM_BYTES);
    }

    #[test]
    fn partial_detour_failure_rolls_back_every_site() {
        let rp = larp_game::hooks::hooks(BUILD).and_then(|h| h.record_pools).expect("1.0.2.1 record_pools table");
        let origs: [AtomicUsize; 3] = std::array::from_fn(|_| AtomicUsize::new(0));
        let detours = [
            ("gpu_slabs_init", rp.gpu_slabs_init, 1, &origs[0]),
            ("frameheap_layout_init", rp.frameheap_layout_init, 2, &origs[1]),
            ("gpupool_count_lookup", rp.gpupool_count_lookup, 3, &origs[2]),
        ];
        let patched: std::cell::RefCell<std::collections::BTreeMap<usize, Vec<u8>>> =
            std::cell::RefCell::new(std::collections::BTreeMap::new());
        let mut calls = 0usize;
        let res = install_all_atomic(
            0x2000_0000,
            &detours,
            |addr, entry, _rip, _hook, orig| {
                calls += 1;
                if calls == 3 {
                    return Err("injected failure on detour #3".to_owned());
                }
                patched.borrow_mut().insert(addr, vec![0xE9; entry.len()]);
                orig.store(0xBEEF_0000 + calls, Ordering::Release);
                Ok(())
            },
            |addr, orig_bytes| {
                patched.borrow_mut().insert(addr, orig_bytes.to_vec());
            },
        );
        assert!(res.is_err());
        let patched = patched.borrow();
        assert_eq!(patched.get(&(0x2000_0000 + rp.gpu_slabs_init.rva)).map(Vec::as_slice), Some(rp.gpu_slabs_init.entry));
        assert_eq!(
            patched.get(&(0x2000_0000 + rp.frameheap_layout_init.rva)).map(Vec::as_slice),
            Some(rp.frameheap_layout_init.entry)
        );
        for orig in &origs {
            assert_eq!(orig.load(Ordering::Acquire), 0);
        }
    }
}
