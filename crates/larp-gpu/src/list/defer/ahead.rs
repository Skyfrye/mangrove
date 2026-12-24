//! What a piece of deferred recording asks into the cache some calls before the call that reads it
//! (`crate::recordcpu`: `LARP_RECORDS_AHEAD`, `ra`; `LARP_VIEWS_AHEAD`, `va`;
//! `LARP_PIPELINES_AHEAD`, `pa`).
//!
//! A draw's bind follows chains of pointers: from a table to its records, from a record to the
//! entry of its view and on to the view; from the title's pipeline to the host's, its stages, their
//! tables. Each step is a line that another core wrote or that was last read some pieces ago, and
//! the next address is known only when it is there, so the processor waits for them one after the
//! other. A piece's calls are all known when its recording begins, so the first step of a later
//! draw's chain is asked for while this draw is recorded, the second a few calls later, when the
//! first is there, and so on: nothing waits for any of them.
//!
//! What is asked for is not used: the bind reads all of it again itself, so a record written
//! or a pipeline made in between is read as it then is. The steps read the memory the bind of the
//! same piece reads a few calls later, by the same ways (a pipeline through [`crate::pipeline`],
//! a record's words as they lie), and take nothing: a view's address is only asked for, never read
//! through, as a view may end meanwhile.

use super::Op;
use crate::descriptor::stage;

/// How many calls ahead of the one being recorded a table's records are asked for: three to five
/// draws of the title's, some 20 us.
pub(super) const RECORDS: usize = 16;
/// The same for the entries of the views the records name (the records are there by then), and
/// for the views.
const ENTRIES: usize = 10;
const VIEWS: usize = 5;
/// The same for the steps of a pipeline's chain ([`crate::pipeline::ask`]), the first the farthest.
const PIPELINES: [usize; crate::pipeline::ASK_STEPS] = [18, 15, 12, 9, 6, 3];

/// The most records of one table whose views are asked for.
const MOST: usize = 24;

/// The views asked for and not yet read on from: room for the tables of the calls between
/// [`ENTRIES`] and [`VIEWS`].
const ROOM: usize = 128;

/// What the state a piece is recorded with knows of a view and of a table
/// ([`crate::draw::State`]).
pub(super) trait Knows {
    /// Whether the host list names the view at heap slot `index` already: a bind then needs the
    /// view's entry alone.
    fn named(&self, index: u32) -> bool;
    /// How many records lie between `table` and the end of the title's view heap that is set; 0
    /// for a table of another heap.
    fn room(&self, table: u64) -> usize;
}

impl Knows for crate::draw::State {
    fn named(&self, index: u32) -> bool {
        self.view_named(index)
    }

    fn room(&self, table: u64) -> usize {
        self.records_from(table)
    }
}

pub(super) struct Ahead {
    records: bool,
    views: bool,
    pipelines: bool,
    /// The pipelines this piece has bound lately, by their address: their lines are here.
    lately: [usize; 32],
    /// The entries asked for, each with its call, in the calls' order, as a ring: the next to be
    /// put and the next to be read on from (counted on, not wrapped).
    found: [Option<(usize, stage::Place)>; ROOM],
    put: usize,
    read: usize,
}

impl Ahead {
    /// For one piece: the switches are read here, once a piece.
    pub(super) fn new() -> Ahead {
        Ahead {
            records: crate::recordcpu::RECORDS_AHEAD.on(),
            views: crate::recordcpu::VIEWS_AHEAD.on(),
            pipelines: crate::recordcpu::PIPELINES_AHEAD.on(),
            lately: [0; 32],
            found: [None; ROOM],
            put: 0,
            read: 0,
        }
    }

    /// Before call `i` of `ops` is recorded with `state`: asks for what the calls after it will
    /// read.
    #[inline]
    pub(super) fn before(&mut self, ops: &[Op], i: usize, state: &impl Knows) {
        if self.records && let Some((table, count)) = table(ops, i + RECORDS) {
            crate::draw::prefetch_records(table, count);
        }
        if self.views {
            self.views(ops, i, state);
        }
        if self.pipelines {
            self.pipelines(ops, i);
        }
    }

    fn views(&mut self, ops: &[Op], i: usize, state: &impl Knows) {
        // (Only a table the title's thread filled just before it bound it: its layout says how many
        // records it has. They are read here, so none past the heap's end, as at the bind.)
        if let Some((table, Some(count))) = table(ops, i + ENTRIES) {
            for k in 0..count.min(MOST).min(state.room(table)) as u64 {
                if self.put - self.read == ROOM {
                    break;
                }
                if let Some(place) = crate::descriptor::record_ahead(table + k * 32).and_then(|r| stage::ask(&r)) {
                    self.found[self.put % ROOM] = Some((i + ENTRIES, place));
                    self.put += 1;
                }
            }
        }
        while self.read != self.put
            && let Some((call, place)) = self.found[self.read % ROOM]
            && call <= i + VIEWS
        {
            stage::ask_view(place, |index| state.named(index));
            self.read += 1;
        }
    }

    fn pipelines(&mut self, ops: &[Op], i: usize) {
        for (step, &ahead) in PIPELINES.iter().enumerate() {
            let Some(&Op::Pipeline(pipeline)) = ops.get(i + ahead) else { continue };
            let lately = &mut self.lately[lately_at(pipeline)];
            if *lately == pipeline {
                continue;
            }
            crate::pipeline::ask(pipeline as super::This, step);
            if step + 1 == PIPELINES.len() {
                *lately = pipeline;
            }
        }
    }
}

/// The place of a pipeline in [`Ahead::lately`]: its address, without the bits every heap block
/// has alike.
fn lately_at(pipeline: usize) -> usize {
    (pipeline >> 6 ^ pipeline >> 11) % 32
}

/// The table call `at` binds, if it binds one, and how many slots it has, if the title's thread
/// filled it just before (else it is a persistent table's, or a sampler table).
fn table(ops: &[Op], at: usize) -> Option<(u64, Option<usize>)> {
    match ops.get(at) {
        Some(&Op::Table { handle, noted, .. }) if handle != 0 => Some((handle, noted.map(crate::tablefill::size))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's view heap, and every other view named.
    struct Heap(std::ops::Range<u64>);

    impl Knows for Heap {
        fn named(&self, index: u32) -> bool {
            index % 2 == 0
        }

        fn room(&self, table: u64) -> usize {
            if self.0.contains(&table) { ((self.0.end - table) / 32) as usize } else { 0 }
        }
    }

    fn with(records: bool, views: bool, pipelines: bool) -> Ahead {
        Ahead { records, views, pipelines, lately: [0; 32], found: [None; ROOM], put: 0, read: 0 }
    }

    /// A layout as the title lays it out, as far as its size.
    fn layout(slots: u16) -> Vec<u64> {
        vec![0, u64::from(slots), 0, 0]
    }

    #[test]
    fn a_call_that_binds_a_table_gives_its_place_and_size() {
        let layout = layout(9);
        let ops = [
            Op::Topology(4),
            Op::Table { compute: false, slot: 0, handle: 0x100, noted: Some(layout.as_ptr() as u64) },
            Op::Table { compute: true, slot: 3, handle: 0x200, noted: None },
            Op::Table { compute: true, slot: 3, handle: 0, noted: None },
        ];
        let tables: Vec<_> = (0..6).map(|at| table(&ops, at)).collect();
        assert_eq!(tables, [None, Some((0x100, Some(9))), Some((0x200, None)), None, None, None]);
    }

    /// Records of every kind and of none, in tables of any size, in calls in any order: nothing is
    /// read past a table, the ring keeps its room, and what was asked for is read on from in time.
    #[test]
    fn any_calls_are_looked_ahead_of() {
        let layouts: Vec<Vec<u64>> = [0u16, 1, 7, 24, 200].iter().map(|&n| layout(n)).collect();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        // (100 records and room to begin on 32 bytes, fewer than the largest table has; words that
        // are now and then a view's tag)
        let words: Vec<u32> = (0..8 * 101)
            .map(|k| if k % 8 == 0 && next() % 4 != 0 { u32::from_le_bytes(*b"vVIE") } else { next() as u32 >> (next() % 32) })
            .collect();
        let from = (words.as_ptr() as u64).next_multiple_of(32);
        let heap = Heap(from..from + 100 * 32);
        let ops: Vec<Op> = (0..2_000)
            .map(|_| match next() % 3 {
                0 => Op::Topology(4),
                1 => Op::Pipeline(0),
                _ => {
                    let noted = (next() % 5 != 0).then(|| layouts[next() as usize % layouts.len()].as_ptr() as u64);
                    Op::Table { compute: false, slot: 0, handle: from + next() % 103 * 32, noted }
                }
            })
            .collect();
        let mut ahead = with(true, true, true);
        for i in 0..ops.len() {
            ahead.before(&ops, i, &heap);
            assert!(ahead.put - ahead.read <= ROOM);
            if ahead.read != ahead.put {
                let (call, _) = ahead.found[ahead.read % ROOM].unwrap();
                assert!(call > i + VIEWS && call <= i + ENTRIES, "call {call} at {i}");
            }
        }
        assert_eq!(ahead.read, ahead.put);
    }
}
