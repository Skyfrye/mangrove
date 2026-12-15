//! Counts of cases the layer handles and no run has measured on a
//! tester's PC, said in the release log.
//!
//! A [`Tally`] says its line at the 1st, 10th, 100th ... time it is
//! counted, so a log of any length carries the order of the count in at
//! most twenty lines and a count of none says nothing. The diagnostics
//! counters (`crate::barriers` `stats`, `crate::copystat`) are in no
//! tester's build: these are for the questions a tester round has to
//! answer.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// One counted case and its line.
pub(crate) struct Tally {
    count: AtomicU64,
    what: &'static str,
}

impl Tally {
    pub(crate) const fn new(what: &'static str) -> Self {
        Self { count: AtomicU64::new(0), what }
    }

    /// Counts one, and says the line (with `detail` after it) at each
    /// power of ten.
    pub(crate) fn seen(&self, detail: impl FnOnce() -> String) {
        let n = self.count.fetch_add(1, Relaxed) + 1;
        if said_at(n) {
            tracing::info!("counted: {} ({n} this run; said at each power of ten){}", self.what, detail());
        }
    }

    /// Counts `n` in one step, for a case common enough that its callers
    /// count a call's worth at a time: says the line when the count passes
    /// a power of ten.
    pub(crate) fn seen_many(&self, n: u64) {
        if n == 0 {
            return;
        }
        let before = self.count.fetch_add(n, Relaxed);
        let now = before.saturating_add(n);
        if passed(before, now) {
            tracing::info!("counted: {} ({now} this run; said as it passes each power of ten)", self.what);
        }
    }

    /// How many so far.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn count(&self) -> u64 {
        self.count.load(Relaxed)
    }
}

/// Whether a power of ten lies in `(before, now]`.
fn passed(before: u64, now: u64) -> bool {
    let mut power = 1u64;
    loop {
        if power > now {
            return false;
        }
        if power > before {
            return true;
        }
        let Some(next) = power.checked_mul(10) else { return false };
        power = next;
    }
}

/// Whether `n` is a power of ten.
fn said_at(mut n: u64) -> bool {
    if n == 0 {
        return false;
    }
    while n.is_multiple_of(10) {
        n /= 10;
    }
    n == 1
}

#[cfg(test)]
mod tests {
    use super::{Tally, passed, said_at};

    #[test]
    fn says_at_powers_of_ten_only() {
        let said: Vec<u64> = (0..=100_000).filter(|&n| said_at(n)).collect();
        assert_eq!(said, [1, 10, 100, 1000, 10_000, 100_000]);
        assert!(said_at(10_000_000_000_000_000_000));
        assert!(!said_at(u64::MAX));
    }

    #[test]
    fn counts_each() {
        let t = Tally::new("a test's case");
        for _ in 0..12 {
            t.seen(String::new);
        }
        assert_eq!(t.count(), 12);
        t.seen_many(0);
        t.seen_many(30);
        assert_eq!(t.count(), 42);
    }

    #[test]
    fn a_step_says_when_it_passes_a_power_of_ten() {
        // One at a time it is the same rule as `said_at`.
        for n in 1..=100_000u64 {
            assert_eq!(passed(n - 1, n), said_at(n), "{n}");
        }
        assert!(passed(0, 1) && passed(0, 5) && passed(7, 12) && passed(99, 100) && passed(3, 4000));
        assert!(!passed(1, 9) && !passed(10, 99) && !passed(100, 100) && !passed(5, 5));
        assert!(passed(9_999_999_999_999_999_999, u64::MAX));
        assert!(!passed(10_000_000_000_000_000_000, u64::MAX));
    }
}
