//! Barriers inside one batch of ray-tracing structure builds
//! (`LARP_RT_BUILD_BARRIERS`, on; `=0`: none between the builds, one after
//! the batch, as before).
//!
//! `crate::rt` records a batch's builds back to back with one UAV barrier
//! after them. D3D12 runs builds with no barrier between them in any order
//! and at once, so a build that reads what another of the same batch writes
//! races it:
//! - a top level reads the bottom levels its instances name: one of them
//!   built earlier in the batch must be done first;
//! - a bottom level rebuilt or updated in place after a top level that reads
//!   it must not be rewritten while that top level reads it;
//! - two builds whose scratch ranges overlap would trample each other's;
//! - a structure built twice in a batch.
//!
//! [`Order`] says, build by build, where one barrier is needed: only there,
//! not after every build. What a top level can read is known exactly: its
//! instance descriptions name only the card addresses of the table its
//! instance pass translated them with (an address missing from it is made
//! a null instance, `rt::INSTANCES`).
//!
//! From the `rt.rs` part of gamingwithhomie/larp PR #455 (top after bottoms,
//! same scratch) and PR #639 (overlapping scratch ranges).

use std::collections::HashSet;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Why a barrier comes before a build ([`Order::before`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// A top level reads a bottom level built earlier in the batch.
    TopReadsBottom = 0,
    /// A bottom level is written where a top level built earlier in the
    /// batch reads it.
    BottomReadByTop = 1,
    /// Its scratch overlaps a build's earlier in the batch.
    Scratch = 2,
    /// Its destination is a build's earlier in the batch.
    SameDest = 3,
}

impl Why {
    fn text(self) -> &'static str {
        match self {
            Why::TopReadsBottom => "a top level reads a bottom level built before it in the batch",
            Why::BottomReadByTop => "a bottom level is rewritten where a top level built before it in the batch reads it",
            Why::Scratch => "its scratch overlaps a build's before it in the batch",
            Why::SameDest => "its destination is a build's before it in the batch",
        }
    }
}

/// The builds of one batch since its last barrier, in recording order.
#[derive(Default)]
pub(crate) struct Order<'a> {
    /// Bottom levels built: their card addresses.
    bottoms: HashSet<u64>,
    /// Top levels built: their instance passes' tables (title address, card
    /// address pairs), not yet in [`Order::read`].
    tops: Vec<&'a [u64]>,
    /// The card addresses the top levels built can read.
    read: HashSet<u64>,
    /// Every build's destination (card address).
    dests: HashSet<u64>,
    /// Every build's scratch range, `[start, end)`; with
    /// `LARP_BARRIERS_SORTED_RT=1` sorted by start and joined
    /// ([`insert_sorted_range`]), looked at by halves.
    scratch: Vec<(u64, u64)>,
}

impl<'a> Order<'a> {
    /// Before recording a build of a top (`top`) or bottom level at card
    /// address `dest`, with `table` (a top level's instance table, empty
    /// for a bottom level or a top level without instances) and the scratch
    /// range `scratch` (`[start, end)`): why a UAV barrier must come first,
    /// if one must. The build is then taken as recorded, after that barrier
    /// when there is one.
    pub(crate) fn before(&mut self, top: bool, dest: u64, table: &'a [u64], scratch: (u64, u64)) -> Option<Why> {
        let why = if self.dests.contains(&dest) {
            Some(Why::SameDest)
        } else if top && !self.bottoms.is_empty() && table.chunks_exact(2).any(|e| self.bottoms.contains(&e[1])) {
            Some(Why::TopReadsBottom)
        } else if !top && self.read_by_tops(dest) {
            Some(Why::BottomReadByTop)
        } else if if sorted_rt() {
            ranges_overlap_sorted(&self.scratch, &[scratch])
        } else {
            self.scratch.iter().any(|&(s, e)| s < scratch.1 && scratch.0 < e)
        } {
            Some(Why::Scratch)
        } else {
            None
        };
        if why.is_some() {
            self.bottoms.clear();
            self.tops.clear();
            self.read.clear();
            self.dests.clear();
            self.scratch.clear();
        }
        self.dests.insert(dest);
        if top {
            if !table.is_empty() {
                self.tops.push(table);
            }
        } else {
            self.bottoms.insert(dest);
        }
        if scratch.1 > scratch.0 {
            if sorted_rt() {
                insert_sorted_range(&mut self.scratch, scratch.0, scratch.1);
            } else {
                self.scratch.push(scratch);
            }
        }
        why
    }

    /// Whether a top level built since the last barrier can read the
    /// structure at `dest` (its tables are put in a set the first time a
    /// bottom level follows them: a batch of one level never pays for it).
    fn read_by_tops(&mut self, dest: u64) -> bool {
        for table in self.tops.drain(..) {
            self.read.extend(table.chunks_exact(2).map(|e| e[1]));
        }
        self.read.contains(&dest)
    }
}

/// `LARP_BARRIERS_SORTED_RT=1` (larp-more-better v0.6.3 by way of tequila
/// 0.5.1, on in both; off unless set here): a batch's scratch ranges kept
/// sorted and joined, a build's overlap found by halves in place of a look
/// at every range before it.
fn sorted_rt() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_BARRIERS_SORTED_RT", "ray-tracing builds' scratch ranges sorted (tequila port)")
}

// The sorted ranges, from tequila 0.5.1's `barriers.rs` (larp-more-better v0.6.3, GPL-3.0-or-later).

/// True if any non-empty half-open range of `incoming` meets one of `sorted`
/// (sorted ascending by start and coalesced, as [`merge_sorted_ranges`]
/// keeps it). O(M log K).
pub(crate) fn ranges_overlap_sorted(sorted: &[(u64, u64)], incoming: &[(u64, u64)]) -> bool {
    let (Some(first), Some(last)) = (sorted.first(), sorted.last()) else { return false };
    let (min_start, max_end) = (first.0, last.1);
    incoming.iter().any(|&(s, e)| {
        if e <= s || e <= min_start || s >= max_end {
            return false;
        }
        // The last range starting before `e`: coalesced ranges end in the
        // order they start, so it is the only one that can reach past `s`.
        let i = sorted.partition_point(|&(start, _)| start < e);
        i > 0 && sorted[i - 1].1 > s
    })
}

/// Adds `incoming` to `dst`, keeping it sorted ascending by start and
/// coalesced (overlapping or touching ranges joined; empty ones dropped).
/// The batch form of [`insert_sorted_range`] (the build batch inserts one
/// range a build), and its reference in the tests.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn merge_sorted_ranges(dst: &mut Vec<(u64, u64)>, incoming: &[(u64, u64)]) {
    let before = dst.len();
    dst.extend(incoming.iter().copied().filter(|&(s, e)| s < e));
    if dst.len() == before || dst.len() <= 1 {
        return;
    }
    dst.sort_unstable_by_key(|&(s, _)| s);
    let mut write = 0usize;
    for read in 1..dst.len() {
        let (s, e) = dst[read];
        if s <= dst[write].1 {
            dst[write].1 = dst[write].1.max(e);
        } else {
            write += 1;
            dst[write] = (s, e);
        }
    }
    dst.truncate(write + 1);
}

/// Adds the one range `[s, e)` to sorted, coalesced `dst` in O(log K) plus a
/// move of the tail: the per-build insert of a batch.
pub(crate) fn insert_sorted_range(dst: &mut Vec<(u64, u64)>, s: u64, e: u64) {
    if e <= s {
        return;
    }
    // The first range ending at or after `s` (touching joins), and the first
    // starting after `e`: those between them join the new one.
    let lo = dst.partition_point(|&(_, end)| end < s);
    let hi = dst.partition_point(|&(start, _)| start <= e);
    if lo == hi {
        dst.insert(lo, (s, e));
        return;
    }
    let joined = (dst[lo].0.min(s), dst[hi - 1].1.max(e));
    dst[lo] = joined;
    dst.drain(lo + 1..hi);
}

/// `LARP_RT_BUILD_BARRIERS` (on; `=0` off).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_RT_BUILD_BARRIERS").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "host ray tracing: a UAV barrier between two builds of one batch where the second reads what the first \
             writes or their scratch overlaps (LARP_RT_BUILD_BARRIERS=0: only one after the batch)"
        );
        on
    })
}

/// Barriers put between builds, by [`Why`].
static PUT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A barrier was put before a build for `why`: counted, the first of each
/// kind said.
pub(crate) fn note(why: Why) {
    if PUT[why as usize].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::info!(why = why.text(), "host ray tracing: a barrier between builds of one batch (the first for this reason)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: (u64, u64) = (0, 0);

    #[test]
    fn bottoms_alone_need_no_barrier() {
        let mut o = Order::default();
        assert_eq!(o.before(false, 0x1000, &[], (0x9000, 0x9100)), None);
        assert_eq!(o.before(false, 0x2000, &[], (0x9100, 0x9200)), None);
        assert_eq!(o.before(false, 0x3000, &[], NONE), None);
    }

    #[test]
    fn a_top_waits_only_for_bottoms_it_reads() {
        let table = [0x1000, 0x1000, 0x7000, 0x5000];
        let mut o = Order::default();
        assert_eq!(o.before(false, 0x2000, &[], NONE), None);
        // It reads 0x1000 and 0x5000; 0x2000 is not in its table.
        assert_eq!(o.before(true, 0x8000, &table, NONE), None);
        let mut o = Order::default();
        assert_eq!(o.before(false, 0x5000, &[], NONE), None);
        assert_eq!(o.before(true, 0x8000, &table, NONE), Some(Why::TopReadsBottom));
        // After the barrier the bottom level is done: the next top level needs none.
        assert_eq!(o.before(true, 0x8800, &table, NONE), None);
    }

    #[test]
    fn a_bottom_read_by_an_earlier_top_waits() {
        let table = [0x1000, 0x1000];
        let mut o = Order::default();
        assert_eq!(o.before(true, 0x8000, &table, NONE), None);
        assert_eq!(o.before(false, 0x2000, &[], NONE), None);
        assert_eq!(o.before(false, 0x1000, &[], NONE), Some(Why::BottomReadByTop));
    }

    #[test]
    fn overlapping_scratch_waits() {
        let mut o = Order::default();
        assert_eq!(o.before(false, 0x1000, &[], (0x100, 0x200)), None);
        assert_eq!(o.before(false, 0x2000, &[], (0x200, 0x300)), None);
        assert_eq!(o.before(true, 0x3000, &[], (0x2ff, 0x400)), Some(Why::Scratch));
        // Only what came after the barrier counts.
        assert_eq!(o.before(false, 0x4000, &[], (0x100, 0x200)), None);
        assert_eq!(o.before(false, 0x5000, &[], (0x100, 0x101)), Some(Why::Scratch));
    }

    #[test]
    fn the_same_destination_twice_waits() {
        let mut o = Order::default();
        assert_eq!(o.before(false, 0x1000, &[], NONE), None);
        assert_eq!(o.before(false, 0x1000, &[], NONE), Some(Why::SameDest));
    }
}

/// `LARP_BARRIERS_SORTED_RT` (tests from tequila 0.5.1).
#[cfg(test)]
mod sorted_rt_range_tests {
    use super::*;

    #[test]
    fn merge_sorted_ranges_sorts_coalesces_and_drops_empty() {
        let mut merged = Vec::new();
        merge_sorted_ranges(&mut merged, &[(0x3000, 0x4000), (0x1000, 0x2000), (0x2000, 0x2800), (0x5000, 0x5000)]);
        assert_eq!(merged, [(0x1000, 0x2800), (0x3000, 0x4000)]);
        assert!(!ranges_overlap_sorted(&merged, &[(0x2800, 0x3000), (0x4000, 0x5000)]));
        assert!(ranges_overlap_sorted(&merged, &[(0x27ff, 0x3000)]));
        assert!(ranges_overlap_sorted(&merged, &[(0x0, 0x1001)]));
        assert!(ranges_overlap_sorted(&merged, &[(0x3500, 0x3600)]));
        assert!(!ranges_overlap_sorted(&merged, &[(0x3500, 0x3500)]), "an empty range meets nothing");
        merge_sorted_ranges(&mut merged, &[(0x2800, 0x3000)]);
        assert_eq!(merged, [(0x1000, 0x4000)]);
        assert!(!ranges_overlap_sorted(&[], &[(0, u64::MAX)]));
    }

    #[test]
    fn insert_sorted_range_matches_merge_and_a_brute_force_overlap() {
        // A small deterministic generator: no extra dependency.
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..200 {
            let mut inserted = Vec::new();
            let mut merged = Vec::new();
            let mut all: Vec<(u64, u64)> = Vec::new();
            for _ in 0..24 {
                let s = next(64) * 16;
                let e = s + next(8) * 16;
                insert_sorted_range(&mut inserted, s, e);
                merge_sorted_ranges(&mut merged, &[(s, e)]);
                all.push((s, e));
                assert_eq!(inserted, merged);
                assert!(inserted.windows(2).all(|w| w[0].1 < w[1].0), "sorted, coalesced: {inserted:?}");
                let qs = next(64) * 16;
                let qe = qs + next(16) * 16 + 8;
                let brute = all.iter().any(|&(s, e)| s < e && qs < e && s < qe);
                assert_eq!(ranges_overlap_sorted(&inserted, &[(qs, qe)]), brute, "{qs:#x}..{qe:#x} in {inserted:?}");
            }
        }
    }

    #[test]
    fn sorted_scratch_orders_builds_as_the_scan_does() {
        // With the switch read as it is (off in tests), and the helpers
        // straight: the same answers for the same builds.
        let mut scan: Vec<(u64, u64)> = Vec::new();
        let mut sorted = Vec::new();
        for (s, e) in [(0x100, 0x200), (0x400, 0x480), (0x200, 0x300), (0x1000, 0x1100)] {
            let a = scan.iter().any(|&(x, y)| x < e && s < y);
            assert_eq!(ranges_overlap_sorted(&sorted, &[(s, e)]), a);
            scan.push((s, e));
            insert_sorted_range(&mut sorted, s, e);
        }
        assert!(ranges_overlap_sorted(&sorted, &[(0x2ff, 0x400)]));
        assert!(!ranges_overlap_sorted(&sorted, &[(0x300, 0x400)]));
    }
}
