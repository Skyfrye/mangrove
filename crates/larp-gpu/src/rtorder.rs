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
    /// Every build's scratch range, `[start, end)`.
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
        } else if self.scratch.iter().any(|&(s, e)| s < scratch.1 && scratch.0 < e) {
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
            self.scratch.push(scratch);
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
