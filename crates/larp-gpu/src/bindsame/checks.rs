//! `LARP_BIND_SAME=1`, second count: each check of a view table's list
//! (`State::stand`) by whether the title bound the table at the address it
//! had at the list's last check of that root slot, by what the check found,
//! and the processor cycles it took; whether the table's records changed at
//! the same address, and whether the check saw it; and the title's own mask
//! of what changed since its last draw ([`title_mask`]) against the roots
//! that did.
//!
//! Reading the records brings them into the cache for the next check, so
//! host lists take turns: of those with an even number the records and roots
//! are compared, of those with an odd one the checks are timed.
//!
//! The mask is of the thread that records the title's call: with deferred
//! recording (`crate::list` `defer`) another thread binds, and its binds
//! have none. A run for the mask wants `LARP_DEFER=0`.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What a check found, the least work first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// The list stood and the stage's entries owed nothing.
    Nothing,
    /// It stood; entries the stage reads were made readable (their first
    /// read, or owed again since the host list's refreshes were emptied or
    /// a lock opened).
    Worked,
    /// A staged view's slot may have moved: every entry was looked up again
    /// and no word changed.
    RetakenSame,
    /// As above, and a word changed.
    RetakenOther,
    /// It did not stand and was built.
    Built,
    /// The check failed (the draw is dropped).
    Failed,
}
const FOUND: usize = 6;

/// The table's address against the list's last check of its root slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Address {
    First,
    New,
    Same,
}

/// What a list was before its check.
#[derive(Clone, Copy)]
pub(crate) struct Before {
    pub(crate) stood: bool,
    pub(crate) moved: u64,
    pub(crate) owed: u32,
    pub(crate) place: (usize, u64),
}

/// What the check of a list that was `b` found; `now`: the count of staged
/// views moved, the entries owed and the list's place after it.
pub(crate) fn found(b: &Before, moved: u64, owed: u32, place: (usize, u64), made: bool) -> Found {
    if !made {
        Found::Failed
    } else if !b.stood {
        Found::Built
    } else if b.moved != moved {
        if b.place == place { Found::RetakenSame } else { Found::RetakenOther }
    } else if b.owed != owed || b.place != place {
        Found::Worked
    } else {
        Found::Nothing
    }
}

/// One root slot's table at the list's last check of it.
#[derive(Clone, Copy)]
struct Last {
    slot: (bool, u8),
    table: u64,
    /// Its records as a number, and its count of writes (a persistent one).
    records: u64,
    writes: u64,
}

/// The checks of one host list so far.
#[derive(Default)]
pub(crate) struct Checks {
    last: Vec<Last>,
    /// Each side's roots at its last bind, a number each by slot, then the
    /// pipeline and the heaps.
    roots: [Vec<u64>; 2],
}

/// Whether records and roots are compared on host list `list` (else timed).
pub(crate) fn compares(list: u64) -> bool {
    list % 2 == 0
}

fn one(n: &AtomicU64) {
    n.fetch_add(1, Relaxed);
}

/// Checks and cycles by address and finding (lists that are timed).
static CHECKS: [[[AtomicU64; 2]; FOUND]; 3] = [const { [const { [const { AtomicU64::new(0) }; 2] }; FOUND] }; 3];
/// `State::table_lists` whole, on the same lists: calls, cycles.
static WHOLE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Checks at an unchanged address whose records changed, by finding, and of
/// them those of a table whose count of writes had moved (lists compared).
static IN_PLACE: [[AtomicU64; 2]; FOUND] = [const { [const { AtomicU64::new(0) }; 2] }; FOUND];
static COMPARED: AtomicU64 = AtomicU64::new(0);

impl Checks {
    pub(crate) fn clear(&mut self) {
        self.last.clear();
        self.roots.iter_mut().for_each(Vec::clear);
    }

    /// The table at `table` was checked for root slot `slot` in `cycles`,
    /// with `found`; `records` and `writes` on a list that compares.
    pub(crate) fn checked(&mut self, slot: (bool, u8), table: u64, found: Found, cycles: u64, compared: Option<(u64, u64)>) {
        let (records, writes) = compared.unwrap_or_default();
        let now = Last { slot, table, records, writes };
        let last = self.last.iter_mut().find(|l| l.slot == slot);
        let address = match &last {
            None => Address::First,
            Some(l) if l.table == table => Address::Same,
            Some(_) => Address::New,
        };
        if compared.is_none() {
            let n = &CHECKS[address as usize][found as usize];
            one(&n[0]);
            n[1].fetch_add(cycles, Relaxed);
        } else {
            one(&COMPARED);
            if let Some(l) = &last
                && address == Address::Same
                && l.records != records
            {
                one(&IN_PLACE[found as usize][usize::from(l.writes != writes)]);
            }
        }
        match last {
            Some(l) => *l = now,
            None => self.last.push(now),
        }
    }
}

/// Staged views said moved, by the line of `descriptor/stage.rs` that says it.
static MOVED_BY: std::sync::Mutex<std::collections::BTreeMap<u32, u64>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

pub(crate) fn moved_by(line: u32) {
    *MOVED_BY.lock().unwrap_or_else(|e| e.into_inner()).entry(line).or_default() += 1;
}

/// A timed list's whole `State::table_lists`.
pub(crate) fn whole(cycles: u64) {
    one(&WHOLE[0]);
    WHOLE[1].fetch_add(cycles, Relaxed);
}

pub(crate) fn cycles() -> u64 {
    // SAFETY: reads the time stamp counter.
    unsafe { core::arch::x86_64::_rdtsc() }
}

// ---- the title's mask

/// The columns of the mask's table: root slots, then these.
pub(crate) const SLOTS: usize = 24;
pub(crate) const PIPELINE: usize = SLOTS;
pub(crate) const HEAPS: usize = SLOTS + 1;
const COLUMNS: usize = SLOTS + 2;
const BITS: usize = 48;

thread_local! {
    /// The title's list, and the mask of its changes not bound yet.
    static MASK: Cell<Option<(usize, u64)>> = const { Cell::new(None) };
}

/// A title function that ends in an indirect execution on `list` begins (or
/// one of the functions it sets its changes with), its changes being `mask`.
/// Kept until the call binds; what an earlier call that bound nothing left
/// stays in it.
pub fn title_mask(list: usize, mask: u64) {
    MASK.with(|m| {
        let had = m.get().filter(|h| h.0 == list).map_or(0, |h| h.1);
        m.set(Some((list, had | mask)));
    });
}

/// As [`title_mask`], from a function that sets changes, if a call is under way.
pub fn title_mask_more(list: usize, mask: u64) {
    MASK.with(|m| {
        if let Some((l, had)) = m.get().filter(|h| h.0 == list) {
            m.set(Some((l, had | mask)));
        }
    });
}

pub(crate) fn take_mask() -> Option<u64> {
    MASK.with(|m| m.take()).map(|m| m.1)
}

/// Binds with a mask that had the bit and binds that did not.
static WITH: [[[AtomicU64; 2]; BITS]; 2] = [const { [const { [const { AtomicU64::new(0) }; 2] }; BITS] }; 2];
/// Of them, those where the column changed.
static CHANGED: [[[[AtomicU64; 2]; COLUMNS]; BITS]; 2] =
    [const { [const { [const { [const { AtomicU64::new(0) }; 2] }; COLUMNS] }; BITS] }; 2];
/// By column: changes in binds with a mask, and of them with no bit set.
static NO_BIT: [[[AtomicU64; 2]; COLUMNS]; 2] = [const { [const { [const { AtomicU64::new(0) }; 2] }; COLUMNS] }; 2];
/// Binds: without a mask, first on their list, compared, of them mask 0,
/// nothing changed.
static BINDS: [[AtomicU64; 5]; 2] = [const { [const { AtomicU64::new(0) }; 5] }; 2];

impl Checks {
    /// A bind whose side's roots are the numbers `roots` (the pipeline and
    /// the heaps at their columns), with the title's `mask`.
    pub(crate) fn bound(&mut self, compute: bool, roots: Vec<u64>, mask: Option<u64>) {
        let side = usize::from(compute);
        let last = std::mem::replace(&mut self.roots[side], roots);
        let roots = &self.roots[side];
        let Some(mask) = mask else { return one(&BINDS[side][0]) };
        if last.is_empty() {
            return one(&BINDS[side][1]);
        }
        one(&BINDS[side][2]);
        let changed: Vec<usize> = (0..COLUMNS).filter(|&c| last.get(c) != roots.get(c)).collect();
        let mask = mask & ((1 << BITS) - 1);
        if mask == 0 {
            one(&BINDS[side][3]);
        }
        if changed.is_empty() {
            one(&BINDS[side][4]);
        }
        for &c in &changed {
            one(&NO_BIT[side][c][0]);
            if mask == 0 {
                one(&NO_BIT[side][c][1]);
            }
        }
        for b in 0..BITS {
            let clear = usize::from(mask >> b & 1 == 0);
            one(&WITH[side][b][clear]);
            for &c in &changed {
                one(&CHANGED[side][b][c][clear]);
            }
        }
    }
}

fn column(c: usize) -> String {
    match c {
        PIPELINE => "pipeline".to_owned(),
        HEAPS => "heaps".to_owned(),
        c => format!("root {c}"),
    }
}

/// The counts since the last lines, per frame.
pub(crate) fn line(frames: f64, ms_a_cycle: f64) {
    let take = |n: &AtomicU64| n.swap(0, Relaxed) as f64 / frames;
    const NAMES: [&str; FOUND] = ["nothing", "entries made readable", "looked up again, same", "looked up again, a word changed", "built", "failed"];
    let [calls, whole] = WHOLE.each_ref().map(&take);
    let mut parts = Vec::new();
    let (mut n, mut ms) = (0.0, 0.0);
    for (rows, address) in CHECKS.iter().zip(["first on the list", "address new", "address same"]) {
        for (cell, name) in rows.iter().zip(NAMES) {
            let [k, c] = cell.each_ref().map(&take);
            if k > 0.0 {
                parts.push(format!("{address}, {name}: {k:.0} in {:.3} ms", c * ms_a_cycle));
            }
            n += k;
            ms += c * ms_a_cycle;
        }
    }
    tracing::info!(
        "table checks (LARP_BIND_SAME, host lists of odd number) a frame: {n:.0} in {ms:.3} ms of the {:.3} ms of {calls:.0} stage binds' lists: {}",
        whole * ms_a_cycle,
        parts.join("; ")
    );
    let moved = std::mem::take(&mut *MOVED_BY.lock().unwrap_or_else(|e| e.into_inner()));
    let moved: Vec<String> = moved.into_iter().map(|(line, n)| format!("line {line}: {:.2}", n as f64 / frames)).collect();
    tracing::info!("staged views moved a frame, by the place in descriptor/stage.rs that says so: {}", if moved.is_empty() { "none".to_owned() } else { moved.join(", ") });
    let compared = take(&COMPARED);
    let parts: Vec<String> = IN_PLACE
        .iter()
        .zip(NAMES)
        .map(|(cell, name)| (cell.each_ref().map(&take), name))
        .filter(|([a, b], _)| a + b > 0.0)
        .map(|([unseen, written], name)| format!("{name}: {written:.2} with the table's count of writes moved, {unseen:.2} without"))
        .collect();
    let parts = if parts.is_empty() { "none".to_owned() } else { parts.join("; ") };
    tracing::info!("table checks (host lists of even number) a frame: {compared:.0}; records changed at the same address, by what the check found: {parts}");
    for (side, name) in ["draws", "dispatches"].into_iter().enumerate() {
        let [none, first, with, zero, same] = BINDS[side].each_ref().map(&take);
        if with == 0.0 && none == 0.0 {
            continue;
        }
        let missed: Vec<String> = NO_BIT[side]
            .iter()
            .enumerate()
            .map(|(c, n)| (c, n.each_ref().map(&take)))
            .filter(|(_, [all, _])| *all > 0.0)
            .map(|(c, [all, unsaid])| format!("{} {all:.1} ({unsaid:.2})", column(c)))
            .collect();
        tracing::info!(
            "title mask, {name} a frame: {with:.0} binds compared, {zero:.1} with no bit, {same:.1} with nothing changed; {first:.1} first on a list, {none:.0} without a mask; \
             changes by root (of them with no bit set): {}",
            missed.join(", ")
        );
        for b in 0..BITS {
            let [set, clear] = WITH[side][b].each_ref().map(&take);
            let mut cols: Vec<(f64, f64, usize)> = CHANGED[side][b]
                .iter()
                .enumerate()
                .map(|(c, n)| {
                    let [s, u] = n.each_ref().map(&take);
                    (if set > 0.0 { s / set } else { 0.0 }, if clear > 0.0 { u / clear } else { 0.0 }, c)
                })
                .filter(|c| c.0 > 0.0)
                .collect();
            if set == 0.0 {
                continue;
            }
            cols.sort_by(|a, b| (b.0 - b.1).total_cmp(&(a.0 - a.1)));
            let cols: Vec<String> =
                cols.iter().take(6).map(|(s, u, c)| format!("{} {:.0}% (clear: {:.1}%)", column(*c), 100.0 * s, 100.0 * u)).collect();
            tracing::info!("title mask, {name}, bit {b}: set in {set:.1} binds a frame; changed then: {}", cols.join(", "));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_same_check_says_what_it_found() {
        let b = Before { stood: true, moved: 5, owed: 2, place: (1, 64) };
        assert_eq!(found(&b, 5, 2, (1, 64), true), Found::Nothing);
        assert_eq!(found(&b, 5, 0, (1, 64), true), Found::Worked);
        assert_eq!(found(&b, 6, 2, (1, 64), true), Found::RetakenSame);
        assert_eq!(found(&b, 6, 2, (1, 128), true), Found::RetakenOther);
        assert_eq!(found(&Before { stood: false, ..b }, 6, 2, (1, 64), true), Found::Built);
        assert_eq!(found(&b, 5, 2, (1, 64), false), Found::Failed);
    }

    #[test]
    fn bind_same_mask_is_kept_until_a_bind_takes_it() {
        assert_eq!(take_mask(), None);
        title_mask_more(9, 4);
        assert_eq!(take_mask(), None);
        title_mask(9, 1);
        title_mask_more(9, 4);
        title_mask_more(8, 16);
        title_mask(9, 2);
        assert_eq!(take_mask(), Some(7));
        title_mask(9, 1);
        title_mask(8, 2);
        assert_eq!(take_mask(), Some(2));
        assert_eq!(take_mask(), None);
    }
}
