// SPDX-License-Identifier: GPL-3.0-or-later
//! A floor of processors for the title's own threads on a host with few
//! fast cores (`LARP_CORE_FLOOR=1`; off by default, and then nothing here
//! is used).
//!
//! Ported from larp-more-better `crates/larp-hle/src/modules/placement.rs`
//! and `crates/larp-core/src/thread_policy.rs` (v0.5.1, engine commit
//! 09feacd, GPL-3.0-or-later; it credits the AMER project for its hybrid
//! placement): the sorting of a hybrid host's slower cores into those that
//! share the fast cores' third-level cache (its "ring E" cores) and those
//! that do not (its "LP-E" cores, never used), its rule that the title's
//! worker threads may run on the fast cores and the first kind together
//! (its tier B), and the core layouts of its test. Its three tiers by soft
//! CPU sets, its choice of tier by the title's thread routine and its
//! priorities are not taken: here the mask is a hard one, as this module's
//! other masks are, and it is widened only below the floor.
//!
//! In `fast` mode the title's threads are bound to the host's fastest class
//! of core alone. The console gives the title fourteen processors; a laptop
//! with two, four or six fast cores gives it 4 to 12 that way while its
//! slower cores idle. With the floor on, where the bound processors are
//! fewer than fourteen, the threads the title creates may also run on the
//! slower cores under the same third-level cache. The title's main thread,
//! the layer's threads that run title code and the layer's frame threads
//! stay on the fast cores, and so does the reckoning of where background
//! pipeline work runs.

/// The processors a title-created thread may run on with the floor on:
/// `wanted` (the fast cores' processors the title is bound to, inside
/// `allowed`), and where those are fewer than `floor` on a host with more
/// than one class of core, also the processors in `allowed` of each slower
/// core under a third-level cache that `wanted` is under. `wanted` itself
/// where nothing is to be added: cores of one class, the floor met, no
/// cache described, or no such slower core.
///
/// `cores`: of each core its efficiency class (higher is faster) and its
/// processors. `caches`: of each third-level cache its size and the
/// processors under it.
pub(super) fn floored(cores: &[(u8, u64)], caches: &[(u64, u64)], wanted: u64, allowed: u64, floor: u32) -> u64 {
    let Some(fastest) = cores.iter().map(|core| core.0).max() else {
        return wanted;
    };
    if wanted == 0 || wanted.count_ones() >= floor || cores.iter().all(|core| core.0 == fastest) {
        return wanted;
    }
    // The processors under the caches the bound cores are under.
    let shared = caches
        .iter()
        .filter(|cache| cache.0 > 0 && cache.1 & wanted != 0)
        .fold(0, |all, cache| all | cache.1);
    // A core is whole: one whose processors are only in part under such a
    // cache is not taken.
    let slower = cores
        .iter()
        .filter(|core| core.0 < fastest && core.1 != 0 && core.1 & !shared == 0)
        .fold(0, |all, core| all | core.1);
    wanted | slower & allowed
}

#[cfg(test)]
mod tests {
    use super::floored;

    /// The console's processors, the floor.
    const FLOOR: u32 = 14;

    /// `fast` cores with `threads` processors each from processor 0, then
    /// `slow` cores of one processor each.
    fn laid(fast: u8, threads: u8, slow: u8) -> (Vec<(u8, u64)>, u64, u64) {
        let per = (1u64 << threads) - 1;
        let mut cores: Vec<(u8, u64)> = (0..fast).map(|c| (1u8, per << (c * threads))).collect();
        let first = fast * threads;
        cores.extend((0..slow).map(|c| (0u8, 1u64 << (first + c))));
        let p = (1u64 << first) - 1;
        let all = (1u64 << (first + slow)) - 1;
        (cores, p, all)
    }

    /// Core Ultra 9 185H: 6 fast cores of two threads (0-1, 10-19), 8 slower
    /// under their cache (2-9), 2 with no third-level cache (20-21).
    fn u185h() -> (Vec<(u8, u64)>, [(u64, u64); 1]) {
        let mut cores = vec![(1u8, 0b11u64)];
        cores.extend((2..10).map(|n| (0u8, 1u64 << n)));
        cores.extend((0..5).map(|c| (1u8, 0b11u64 << (10 + c * 2))));
        cores.extend([(0u8, 1u64 << 20), (0u8, 1u64 << 21)]);
        (cores, [(24 << 20, (1u64 << 20) - 1)])
    }

    #[test]
    fn few_fast_cores_get_the_slower_cores_under_their_cache() {
        // 2 fast cores of two threads and 8 slower: 4 processors become 12.
        let (cores, p, all) = laid(2, 2, 8);
        assert_eq!(p.count_ones(), 4);
        assert_eq!(floored(&cores, &[(12 << 20, all)], p, all, FLOOR), all);
        // Core Ultra 5 245K: 6 fast cores of one thread and 8 slower.
        let (cores, p, all) = laid(6, 1, 8);
        assert_eq!(floored(&cores, &[(24 << 20, all)], p, all, FLOOR), all);
        // Core Ultra 9 285K: 8 fast cores of one thread and 16 slower.
        let (cores, p, all) = laid(8, 1, 16);
        assert_eq!(floored(&cores, &[(36 << 20, all)], p, all, FLOOR), all);
        // i5-13400: 6 fast cores of two threads and 4 slower.
        let (cores, p, all) = laid(6, 2, 4);
        assert_eq!(p, 0x0FFF);
        assert_eq!(floored(&cores, &[(20 << 20, all)], p, all, FLOOR), 0xFFFF);
    }

    #[test]
    fn cores_with_no_shared_cache_are_never_taken() {
        let (cores, caches) = u185h();
        let p = 0b11u64 | 0x3FF << 10;
        let ring = 0xFFu64 << 2;
        let lpe = 0b11u64 << 20;
        let all = (1u64 << 22) - 1;
        let got = floored(&cores, &caches, p, all, FLOOR);
        assert_eq!(got, p | ring);
        assert_eq!(got & lpe, 0);
        // The same with those two under a cache of their own.
        let own = [caches[0], (2 << 20, lpe)];
        assert_eq!(floored(&cores, &own, p, all, FLOOR), p | ring);
        // A slower core half under the shared cache is not taken.
        let (mut cores, p, all) = laid(2, 2, 2);
        cores.push((0, 0b11 << 6));
        assert_eq!(floored(&cores, &[(8 << 20, 0x7F)], p, all | 0b11 << 6, FLOOR), 0x3F);
    }

    #[test]
    fn only_processors_the_process_has_are_added() {
        let (cores, caches) = u185h();
        let p = 0b11u64 | 0x3FF << 10;
        // Started on the fast cores, four of the slower and the two apart.
        let allowed = p | 0xF << 2 | 0b11 << 20;
        assert_eq!(floored(&cores, &caches, p, allowed, FLOOR), p | 0xF << 2);
        // Started on half the fast cores: those and the slower ones.
        let half = 0b11u64 | 0xF << 10;
        let allowed = half | 0xFF << 2;
        assert_eq!(floored(&cores, &caches, half, allowed, FLOOR), allowed);
    }

    #[test]
    fn a_host_at_the_floor_or_of_one_class_is_left_alone() {
        // i9-14900K: 8 fast cores of two threads, 16 processors, and 16 slower.
        let (cores, p, all) = laid(8, 2, 16);
        assert_eq!(floored(&cores, &[(36 << 20, all)], p, all, FLOOR), p);
        // 7 fast cores of two threads: exactly the floor.
        let (cores, p, all) = laid(7, 2, 8);
        assert_eq!(p.count_ones(), FLOOR);
        assert_eq!(floored(&cores, &[(30 << 20, all)], p, all, FLOOR), p);
        // Ryzen 9 9950X3D: one class, two caches, bound to the larger's 16.
        let cores: Vec<(u8, u64)> = (0..16u8).map(|c| (0u8, 0b11u64 << (c * 2))).collect();
        let caches = [(96 << 20, 0x0000_FFFF), (32 << 20, 0xFFFF_0000)];
        assert_eq!(floored(&cores, &caches, 0xFFFF, 0xFFFF_FFFF, FLOOR), 0xFFFF);
        // Ryzen 5 7600X3D beside nothing else: one class, 12 processors,
        // under the floor, and still nothing to add.
        let cores: Vec<(u8, u64)> = (0..6u8).map(|c| (0u8, 0b11u64 << (c * 2))).collect();
        assert_eq!(floored(&cores, &[(96 << 20, 0xFFF)], 0xFFF, 0xFFF, FLOOR), 0xFFF);
        // One class in two caches, bound to the larger's 12 of 24 (under the
        // floor): the other cache's cores are not slower ones.
        let cores: Vec<(u8, u64)> = (0..12u8).map(|c| (0u8, 0b11u64 << (c * 2))).collect();
        let caches = [(96 << 20, 0xFFF), (32 << 20, 0xFFF << 12)];
        assert_eq!(floored(&cores, &caches, 0xFFF, 0xFF_FFFF, FLOOR), 0xFFF);
    }

    #[test]
    fn nothing_is_added_where_the_host_tells_too_little() {
        let (cores, p, all) = laid(4, 2, 8);
        // No third-level cache described, or one of no size.
        assert_eq!(floored(&cores, &[], p, all, FLOOR), p);
        assert_eq!(floored(&cores, &[(0, all)], p, all, FLOOR), p);
        // A cache the bound cores are not under.
        assert_eq!(floored(&cores, &[(4 << 20, all & !p)], p, all, FLOOR), p);
        // No cores, or nothing bound.
        assert_eq!(floored(&[], &[(4 << 20, all)], p, all, FLOOR), p);
        assert_eq!(floored(&cores, &[(4 << 20, all)], 0, all, FLOOR), 0);
    }
}
