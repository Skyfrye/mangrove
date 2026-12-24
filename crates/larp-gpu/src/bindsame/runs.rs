//! `LARP_BIND_SAME=1`, third count: the runs of consecutive geometry calls
//! (a mesh call drawn in vertex form, one record, no count buffer) on a host
//! list that one ExecuteIndirect of many records could take. In a run the
//! host pipeline, root signature, heaps, targets and fixed state stay and
//! nothing else is recorded between; root constants and root views may
//! differ, for a command signature can set those per record. Counted twice:
//! with the title's descriptor tables the same, and with only the tables of
//! our host root signature the same (we read the title's view tables through
//! lists at root views, so those may differ per record too).
//!
//! What is recorded between calls is told by the thread that records it
//! ([`mark`]): with deferred recording that is not always the calls' thread,
//! so a run for this count wants `LARP_DEFER=0`.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Why a call does not join the one before, a bit each.
pub(crate) const PIPELINE: u32 = 1;
pub(crate) const TABLE: u32 = 2;
pub(crate) const BARRIER: u32 = 4;
pub(crate) const TARGET: u32 = 8;
/// Another draw, dispatch, copy, clear, resolve or query.
pub(crate) const COMMAND: u32 = 16;
/// Viewport, scissor, blend factor, stencil reference, depth bounds or bias.
pub(crate) const STATE: u32 = 32;
/// Another host list, or the first call on it.
pub(crate) const LIST: u32 = 64;
const CAUSES: [(u32, &str); 7] = [
    (LIST, "another host list"),
    (PIPELINE, "pipeline"),
    (TABLE, "table"),
    (BARRIER, "barrier"),
    (TARGET, "target"),
    (COMMAND, "another command"),
    (STATE, "other state"),
];

thread_local! {
    static BETWEEN: Cell<u32> = const { Cell::new(0) };
}

/// The thread records something that ends a run (with the switch on).
pub(crate) fn mark(cause: u32) {
    if super::on() {
        BETWEEN.with(|b| b.set(b.get() | cause));
    }
}

/// A geometry call as numbers to compare.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Call {
    pub(crate) list: u64,
    /// The host pipeline and root signature.
    pub(crate) pipeline: [usize; 2],
    /// The heaps, then the title's tables; the heaps, then the host's.
    pub(crate) tables: [u64; 2],
    pub(crate) targets: u64,
    pub(crate) state: u64,
}

/// The causes that keep `now` from joining `last`, by the title's tables and
/// by the host's; `between`: what was recorded since.
pub(crate) fn causes(now: &Call, last: Option<&Call>, between: u32) -> [u32; 2] {
    let Some(last) = last.filter(|l| l.list == now.list) else { return [LIST; 2] };
    let bit = |differs: bool, cause: u32| if differs { cause } else { 0 };
    let all = between
        | bit(now.pipeline != last.pipeline, PIPELINE)
        | bit(now.targets != last.targets, TARGET)
        | bit(now.state != last.state, STATE);
    [0, 1].map(|i| all | bit(now.tables[i] != last.tables[i], TABLE))
}

struct Counted {
    runs: AtomicU64,
    /// Calls in runs of at least 2, 4, 16 and 64.
    longer: [AtomicU64; 4],
    longest: AtomicU64,
    /// Calls that did not join: with the cause, and with it alone.
    ends: [[AtomicU64; 2]; 7],
}
static COUNTED: [Counted; 2] = [const {
    Counted {
        runs: AtomicU64::new(0),
        longer: [const { AtomicU64::new(0) }; 4],
        longest: AtomicU64::new(0),
        ends: [const { [const { AtomicU64::new(0) }; 2] }; 7],
    }
}; 2];
static CALLS: AtomicU64 = AtomicU64::new(0);
/// Mesh calls that are no such call.
static OTHERS: AtomicU64 = AtomicU64::new(0);
const AT_LEAST: [u64; 4] = [2, 4, 16, 64];

/// The run under way of one title list's state.
#[derive(Default)]
pub(crate) struct Runs {
    last: Option<Call>,
    length: [u64; 2],
}

impl Runs {
    /// A geometry call is about to be recorded, everything for it set.
    pub(crate) fn call(&mut self, now: Call) {
        let between = BETWEEN.with(Cell::take);
        CALLS.fetch_add(1, Relaxed);
        for (i, cause) in causes(&now, self.last.as_ref(), between).into_iter().enumerate() {
            if cause != 0 {
                self.close(i);
                for ((bit, _), n) in CAUSES.iter().zip(&COUNTED[i].ends) {
                    if cause & bit != 0 {
                        n[0].fetch_add(1, Relaxed);
                        n[1].fetch_add(u64::from(cause == *bit), Relaxed);
                    }
                }
            }
            self.length[i] += 1;
        }
        self.last = Some(now);
    }

    fn close(&mut self, i: usize) {
        let n = std::mem::take(&mut self.length[i]);
        if n == 0 {
            return;
        }
        COUNTED[i].runs.fetch_add(1, Relaxed);
        COUNTED[i].longest.fetch_max(n, Relaxed);
        for (least, calls) in AT_LEAST.iter().zip(&COUNTED[i].longer) {
            if n >= *least {
                calls.fetch_add(n, Relaxed);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.close(0);
        self.close(1);
        self.last = None;
    }
}

/// A mesh call that is no geometry call as above.
pub(crate) fn other_mesh() {
    OTHERS.fetch_add(1, Relaxed);
}

pub(crate) fn line(frames: f64) {
    let take = |n: &AtomicU64| n.swap(0, Relaxed) as f64 / frames;
    let calls = take(&CALLS);
    tracing::info!("geometry runs (LARP_BIND_SAME) a frame: {calls:.0} calls in vertex form of one record; {:.0} other mesh calls", take(&OTHERS));
    for (c, what) in COUNTED.iter().zip(["the title's tables the same", "only the host's tables the same"]) {
        let runs = take(&c.runs);
        let longer = c.longer.each_ref().map(&take);
        let ends: Vec<String> = CAUSES
            .iter()
            .zip(&c.ends)
            .map(|((_, name), n)| (name, n.each_ref().map(&take)))
            .filter(|(_, n)| n[0] > 0.0)
            .map(|(name, [any, alone])| format!("{name} {any:.0} (alone {alone:.0})"))
            .collect();
        let shares: Vec<String> =
            AT_LEAST.iter().zip(longer).map(|(k, n)| format!("{k} or more {:.1}%", 100.0 * n / calls.max(1e-9))).collect();
        tracing::info!(
            "geometry runs, {what}: {runs:.0} runs a frame, longest {}; calls in runs of {}; what ended them: {}",
            c.longest.swap(0, Relaxed),
            shares.join(", "),
            ends.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_same_run_ends_at_what_a_record_cannot_change() {
        let a = Call { list: 1, pipeline: [2, 3], tables: [4, 5], targets: 6, state: 7 };
        assert_eq!(causes(&a, None, 0), [LIST; 2]);
        assert_eq!(causes(&a, Some(&a), 0), [0; 2]);
        assert_eq!(causes(&a, Some(&a), BARRIER), [BARRIER; 2]);
        assert_eq!(causes(&Call { list: 9, ..a.clone() }, Some(&a), COMMAND), [LIST; 2]);
        // The title's table elsewhere, our own where it was.
        assert_eq!(causes(&Call { tables: [9, 5], ..a.clone() }, Some(&a), 0), [TABLE, 0]);
        let b = Call { pipeline: [9, 3], targets: 9, state: 9, ..a.clone() };
        assert_eq!(causes(&b, Some(&a), 0), [PIPELINE | TARGET | STATE; 2]);
    }

    #[test]
    fn bind_same_run_counts_its_calls() {
        let mut r = Runs::default();
        let a = Call { list: 1, ..Call::default() };
        for _ in 0..3 {
            r.call(a.clone());
        }
        assert_eq!(r.length, [3; 2]);
        r.call(Call { tables: [1, 0], ..a.clone() });
        assert_eq!(r.length, [1, 4]);
        r.clear();
        assert_eq!(r.length, [0; 2]);
        assert!(COUNTED[1].longest.load(Relaxed) >= 4);
    }
}
