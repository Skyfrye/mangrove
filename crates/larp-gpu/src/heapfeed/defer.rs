//! `LARP_GC_WRITEBACK_DEFER=1` (off by default): the copies of the draw
//! record builds are not made on the job threads as each build returns but
//! by the thread that submits, ahead of the lists, with ranges that touch
//! made one.
//!
//! A build's ranges are only put on a list of its thread. [`drain`] takes
//! every thread's list, sorts it, joins the ranges that meet or touch (no
//! gap is bridged: a byte nothing announced is not copied) and announces
//! each run as any announcement ([`super::written`]), reading title memory
//! then. It runs ahead of every host submission and at the frame heaps'
//! flip, so a list that reads a build's bytes is sent after their copy: the
//! build returned before any list that names it was recorded. This is what
//! the feed by the copy queue does too, where copies wait for the next
//! submission.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::{Event, tsc};

/// `LARP_GC_WRITEBACK_DEFER=1`.
pub fn writeback_defer() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_GC_WRITEBACK_DEFER").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "the fed graphics heap: the draw record builds' copies are made ahead of each submission, joined \
                 (LARP_GC_WRITEBACK_DEFER=1; off by default)"
            );
        }
        on
    })
}

/// Ranges `(address, end)` of one thread, not yet copied.
type List = Arc<Mutex<Vec<(usize, usize)>>>;

/// Every announcing thread's list.
static LISTS: Mutex<Vec<List>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: List = {
        let list = List::default();
        LISTS.lock().unwrap_or_else(PoisonError::into_inner).push(list.clone());
        list
    };
}

/// One drain at a time, held until its copies are made: a submission that
/// finds another drain under way waits for it, since that one may hold the
/// ranges its lists read. Holds the drain's buffer.
static DRAIN: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Drains that found ranges, the ranges, the runs they made, the runs'
/// bytes and the drains' cycles, since [`taken`].
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The drains since the last ask: how many found ranges, the ranges they
/// took, the runs those made, the runs' bytes and the cycles spent.
pub fn taken() -> [u64; 5] {
    std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed))
}

/// The bytes of one build's announcements `ranges` (address, length), to be
/// copied by the next [`drain`].
pub fn put_off(ranges: &[(usize, usize, Event)]) {
    MINE.with(|list| {
        let mut list = list.lock().unwrap_or_else(PoisonError::into_inner);
        for &(address, len, _) in ranges {
            if len != 0 {
                push(&mut list, address, address.saturating_add(len));
            }
        }
    });
}

/// `[from, to)` onto `list`, joined with its last range where they meet or
/// touch.
fn push(list: &mut Vec<(usize, usize)>, from: usize, to: usize) {
    if let Some(last) = list.last_mut()
        && from <= last.1
        && to >= last.0
    {
        *last = (last.0.min(from), last.1.max(to));
        return;
    }
    list.push((from, to));
}

/// `ranges` sorted, and those that meet or touch made one, in place.
fn join(ranges: &mut Vec<(usize, usize)>) {
    ranges.sort_unstable();
    let mut n = 0;
    for i in 0..ranges.len() {
        let (a, b) = ranges[i];
        if n > 0 && a <= ranges[n - 1].1 {
            ranges[n - 1].1 = ranges[n - 1].1.max(b);
        } else {
            ranges[n] = (a, b);
            n += 1;
        }
    }
    ranges.truncate(n);
}

/// Every range put off so far is copied into the card buffer when this
/// returns.
pub fn drain() {
    if !writeback_defer() {
        return;
    }
    let mut ranges = DRAIN.lock().unwrap_or_else(PoisonError::into_inner);
    let from = tsc();
    for list in LISTS.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        ranges.append(&mut list.lock().unwrap_or_else(PoisonError::into_inner));
    }
    if ranges.is_empty() {
        return;
    }
    let taken = ranges.len() as u64;
    join(&mut ranges);
    let mut bytes = 0;
    for &(a, b) in ranges.iter() {
        super::written(a, b - a, Event::WriteBack);
        bytes += (b - a) as u64;
    }
    for (count, n) in COUNTS.iter().zip([1, taken, ranges.len() as u64, bytes, tsc() - from]) {
        count.fetch_add(n, Ordering::Relaxed);
    }
    ranges.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_that_meet_or_touch_are_one_and_no_gap_is_bridged() {
        let mut list = Vec::new();
        for (a, b) in [(100, 120), (120, 140), (141, 150), (10, 20), (15, 30), (150, 160)] {
            push(&mut list, a, b);
        }
        assert_eq!(list, [(100, 140), (141, 150), (10, 30), (150, 160)]);
        join(&mut list);
        assert_eq!(list, [(10, 30), (100, 140), (141, 160)]);
    }
}
