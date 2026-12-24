//! `LARP_BIND_SAME=1` (off by default): a count, not for timing. Each bind
//! of a stage that reads its view tables through lists
//! (`State::stage_lists`) is compared with the stage's last bind on the same
//! host list, and with the last bind of the same program on it: the tables'
//! addresses, every record their descriptions name (read again at each
//! bind), the entries the root constants select, and the other roots. It
//! says how many binds a memory of the last one could leave out.

mod checks;
pub(crate) mod runs;
pub(crate) use checks::{Before, HEAPS, PIPELINE, SLOTS, compares, cycles, found, moved_by, take_mask, whole};
pub use checks::{title_mask, title_mask_more};

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_BIND_SAME").is_some_and(|v| v == "1"))
}

/// What one stage's bind had, as numbers to compare.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Had {
    /// The program (its translation's address).
    pub(crate) program: usize,
    /// The view heap, and each table's root slot, address and description.
    pub(crate) tables: u64,
    /// Every record the tables' descriptions name.
    pub(crate) records: u64,
    /// The entries the stage's root constants select.
    pub(crate) picks: u64,
    /// The roots that are not the stage's view tables.
    pub(crate) others: u64,
    /// The counts its lists stand under and the state's live serial.
    pub(crate) under: [u64; 5],
}

/// How a bind differs from an earlier one, the least first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Differs {
    Nothing,
    /// Roots that are no view table of the stage's.
    Roots,
    /// A root constant that selects a table's entry.
    Picks,
    /// Same tables, a record of theirs written since.
    Records,
    /// Tables elsewhere that hold the same records.
    Addresses,
    /// Tables elsewhere with other records.
    Both,
    /// No earlier bind on the list.
    First,
}
const N: usize = 7;

pub(crate) fn differs(now: &Had, before: Option<&Had>) -> Differs {
    let Some(b) = before else { return Differs::First };
    match (now.tables == b.tables, now.records == b.records) {
        (false, false) => Differs::Both,
        (false, true) => Differs::Addresses,
        (true, false) => Differs::Records,
        (true, true) if now.picks != b.picks => Differs::Picks,
        (true, true) if now.others != b.others => Differs::Roots,
        (true, true) => Differs::Nothing,
    }
}

/// The binds of one host list so far, of a title list's state.
#[derive(Default)]
pub(crate) struct Same {
    /// Its tables' checks and roots.
    pub(crate) checks: checks::Checks,
    pub(crate) runs: runs::Runs,
    list: u64,
    by_stage: Vec<(&'static str, Had)>,
    by_program: std::collections::HashMap<usize, Had>,
    /// Of the bind under way: the worst of its stages against the last bind
    /// of the stage (and whether another program's) and of the program.
    worst: Option<(Differs, bool, Differs)>,
}

/// Counts, by dispatch or not.
#[derive(Default)]
struct Counted {
    /// Stage binds by [`Differs`], the stage's last bind by the same program
    /// and by another.
    stages: [[AtomicU64; 2]; N],
    /// Stage binds against the last of the same program.
    programs: [AtomicU64; N],
    /// Of the same program's `Nothing` and `Roots`: under the same counts
    /// (nothing owed again either).
    settled: [AtomicU64; 2],
    /// Whole binds by the worst of their stages; the last place: another
    /// program in a stage.
    binds: [AtomicU64; N + 1],
    binds_programs: [AtomicU64; N],
    /// Binds none of whose stages reads a table through a list.
    without: AtomicU64,
}
static COUNTED: [Counted; 2] = [const {
    Counted {
        stages: [const { [const { AtomicU64::new(0) }; 2] }; N],
        programs: [const { AtomicU64::new(0) }; N],
        settled: [const { AtomicU64::new(0) }; 2],
        binds: [const { AtomicU64::new(0) }; N + 1],
        binds_programs: [const { AtomicU64::new(0) }; N],
        without: AtomicU64::new(0),
    }
}; 2];

fn one(n: &AtomicU64) {
    n.fetch_add(1, Ordering::Relaxed);
}

impl Same {
    /// A bind on host list `list` begins.
    pub(crate) fn begin(&mut self, list: u64) {
        if self.list != list {
            self.list = list;
            self.checks.clear();
            self.by_stage.clear();
            self.by_program.clear();
        }
        self.worst = None;
    }

    /// Stage `stage` of the bind under way had `now`.
    pub(crate) fn stage(&mut self, stage: &'static str, compute: bool, now: Had) {
        let c = &COUNTED[usize::from(compute)];
        let last = self.by_stage.iter_mut().find(|s| s.0 == stage);
        let by_stage = differs(&now, last.as_ref().map(|s| &s.1));
        let other = last.as_ref().is_some_and(|s| s.1.program != now.program);
        match last {
            Some(s) => s.1 = now,
            None => self.by_stage.push((stage, now)),
        }
        one(&c.stages[by_stage as usize][usize::from(other)]);
        let before = self.by_program.insert(now.program, now);
        let by_program = differs(&now, before.as_ref());
        one(&c.programs[by_program as usize]);
        if by_program <= Differs::Roots && before.is_some_and(|b| b.under == now.under) {
            one(&c.settled[by_program as usize]);
        }
        let w = self.worst.unwrap_or((Differs::Nothing, false, Differs::Nothing));
        self.worst = Some((w.0.max(by_stage), w.1 || other, w.2.max(by_program)));
    }

    /// The bind under way has every stage.
    pub(crate) fn end(&mut self, compute: bool) {
        let c = &COUNTED[usize::from(compute)];
        let Some((stage, other, program)) = self.worst.take() else {
            one(&c.without);
            return;
        };
        one(&c.binds[if other { N } else { stage as usize }]);
        one(&c.binds_programs[program as usize]);
    }

    pub(crate) fn clear(&mut self) {
        self.list = 0;
        self.runs.clear();
        self.checks.clear();
        self.by_stage.clear();
        self.by_program.clear();
        self.worst = None;
    }
}

/// The counts since the last line, per frame.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    // The time stamp counter's rate, from the first line to this one.
    static FROM: OnceLock<(std::time::Instant, u64)> = OnceLock::new();
    let (at, cycles0) = *FROM.get_or_init(|| (std::time::Instant::now(), cycles()));
    let ran = cycles().saturating_sub(cycles0);
    checks::line(frames, if ran > 1_000_000 { at.elapsed().as_secs_f64() * 1e3 / ran as f64 } else { 0.0 });
    runs::line(frames);
    const NAMES: [&str; N] = [
        "nothing changed",
        "only root values",
        "a root constant selects other entries",
        "same addresses, records changed",
        "other addresses, same records",
        "other addresses and records",
        "first on the list",
    ];
    for (c, what) in COUNTED.iter().zip(["draws", "dispatches"]) {
        let take = |n: &AtomicU64| n.swap(0, Ordering::Relaxed) as f64 / frames;
        let row = |v: &[f64]| {
            let all: f64 = v.iter().sum();
            let parts: Vec<String> = v
                .iter()
                .enumerate()
                .map(|(i, n)| format!("{} {n:.0} ({:.1}%)", NAMES.get(i).unwrap_or(&"another program"), 100.0 * n / all.max(1e-9)))
                .collect();
            format!("{all:.0}: {}", parts.join(", "))
        };
        let binds = c.binds.each_ref().map(&take);
        let binds_programs = c.binds_programs.each_ref().map(&take);
        let stages = c.stages.each_ref().map(|s| s.each_ref().map(&take));
        let programs = c.programs.each_ref().map(&take);
        let settled = c.settled.each_ref().map(&take);
        let without = take(&c.without);
        tracing::info!("bind same (LARP_BIND_SAME), {what} a frame, whole binds against each stage's last on the list: {}; without table lists {without:.0}", row(&binds));
        tracing::info!("bind same, {what} a frame, whole binds against each program's last on the list: {}", row(&binds_programs));
        tracing::info!("bind same, {what} a frame, stage binds, the stage's last of the same program: {}", row(&stages.map(|s| s[0])));
        tracing::info!("bind same, {what} a frame, stage binds, the stage's last of another program: {}", row(&stages.map(|s| s[1])));
        tracing::info!(
            "bind same, {what} a frame, stage binds against the program's last: {}; under the same counts: nothing changed {:.0}, only root values {:.0}",
            row(&programs),
            settled[0],
            settled[1]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Had = Had { program: 1, tables: 2, records: 3, picks: 4, others: 5, under: [0; 5] };

    #[test]
    fn bind_same_says_the_least_that_a_skip_must_look_at() {
        assert_eq!(differs(&A, None), Differs::First);
        assert_eq!(differs(&A, Some(&A)), Differs::Nothing);
        assert_eq!(differs(&Had { others: 9, ..A }, Some(&A)), Differs::Roots);
        assert_eq!(differs(&Had { others: 9, picks: 9, ..A }, Some(&A)), Differs::Picks);
        assert_eq!(differs(&Had { records: 9, picks: 9, ..A }, Some(&A)), Differs::Records);
        assert_eq!(differs(&Had { tables: 9, others: 9, ..A }, Some(&A)), Differs::Addresses);
        assert_eq!(differs(&Had { tables: 9, records: 9, ..A }, Some(&A)), Differs::Both);
    }

    #[test]
    fn bind_same_starts_empty_on_another_list() {
        let mut s = Same::default();
        s.begin(1);
        s.stage("ps", false, A);
        assert_eq!(s.worst, Some((Differs::First, false, Differs::First)));
        s.begin(1);
        s.stage("ps", false, A);
        assert_eq!(s.worst, Some((Differs::Nothing, false, Differs::Nothing)));
        // Another program at the stage, then the first again.
        s.begin(1);
        s.stage("ps", false, Had { program: 7, ..A });
        assert_eq!(s.worst, Some((Differs::Nothing, true, Differs::First)));
        s.begin(1);
        s.stage("ps", false, A);
        assert_eq!(s.worst, Some((Differs::Nothing, true, Differs::Nothing)));
        s.begin(2);
        s.stage("ps", false, A);
        assert_eq!(s.worst, Some((Differs::First, false, Differs::First)));
    }
}
