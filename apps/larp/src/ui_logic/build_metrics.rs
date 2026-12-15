//! Mangrove addition (no C# file): the per-build numbers for a Builds page, over `history.rs`. Each
//! finished run leaves a line in the history (build, console, settings, frame times, end, the
//! player's answers); this groups them per build and per console and settings, and compares two
//! builds only where the settings match. Nothing is duplicated: the work is `history::per_build`,
//! `table_rows` and `compare`.

pub(crate) use crate::history::{BuildStats, Comparison, HEADERS, Record};

use crate::history;

/// Every recorded run (the history file under `%LOCALAPPDATA%\mangrove`).
pub(crate) fn records() -> Vec<Record> {
    history::load()
}

/// The numbers per build, the newest build first.
pub(crate) fn stats(records: &[Record]) -> Vec<BuildStats> {
    history::per_build(records)
}

/// The table's columns.
pub fn headers() -> [&'static str; 12] {
    HEADERS
}

/// Plain text rows under [`headers`].
pub(crate) fn rows(stats: &[BuildStats]) -> Vec<Vec<String>> {
    history::table_rows(stats)
}

/// The builds' labels (`build 34 (e0b6e2d)`), for the pickers of a comparison.
pub(crate) fn labels(stats: &[BuildStats]) -> Vec<String> {
    stats.iter().map(BuildStats::label).collect()
}

/// Two builds side by side (labels from [`labels`]); None when either has no runs.
pub(crate) fn compare(stats: &[BuildStats], a: &str, b: &str) -> Option<Comparison> {
    history::compare(stats, a, b)
}

/// The numbers of one build, by its label.
pub(crate) fn of<'a>(stats: &'a [BuildStats], label: &str) -> Option<&'a BuildStats> {
    stats.iter().find(|s| s.label() == label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_runs_means_no_rows() {
        let s = stats(&[]);
        assert!(s.is_empty() && rows(&s).is_empty() && labels(&s).is_empty());
        assert!(compare(&s, "a", "b").is_none());
        assert_eq!(headers().len(), 12);
    }
}
