//! The jobs of the index data step: what a host list's mesh calls leave for the step that is put
//! in front of it at its submission, and which lists one step may feed.
//!
//! All of it is the processor's own bookkeeping, a list's under one lock that only the thread
//! recording the list and, later, the one submitting it take.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::{BLOCK, Count, HeapAt, Layout, ROOM, Step};

/// Ranges of title memory, `[from, to)`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    /// Adds a range, joined with one close by (a list's counts lie together).
    fn add(&mut self, (from, to): (u64, u64)) {
        const CLOSE: u64 = 4_096;
        match self.0.iter_mut().find(|r| from <= r.1 + CLOSE && r.0 <= to + CLOSE) {
            Some(r) => *r = (r.0.min(from), r.1.max(to)),
            None => self.0.push((from, to)),
        }
    }

    fn meet(&self, (from, to): (u64, u64)) -> bool {
        self.0.iter().any(|r| from < r.1 && r.0 < to)
    }
}

/// What the title's barriers made readable of what the card wrote.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Made {
    ranges: Vec<(u64, u64)>,
    /// The graphics heap, where meshes and most lists are, or what could not be told.
    all: bool,
}

impl Made {
    fn add(&mut self, range: Option<(u64, u64)>, heap: Option<(u64, u64)>) {
        match range {
            Some((from, to)) if heap.is_none_or(|h| to <= h.0 || h.1 <= from) => {
                if !self.ranges.contains(&(from, to)) {
                    self.ranges.push((from, to));
                }
            }
            _ => self.all = true,
        }
    }

    fn join(&mut self, other: &Made) {
        self.all |= other.all;
        for r in &other.ranges {
            if !self.ranges.contains(r) {
                self.ranges.push(*r);
            }
        }
    }

    fn holds(&self, reads: &Ranges) -> bool {
        self.all || self.ranges.iter().any(|&r| reads.meet(r))
    }
}

/// The title's graphics heap (start, end), once its card buffer is made.
fn graphics_heap() -> Option<(u64, u64)> {
    static HEAP: OnceLock<(u64, u64)> = OnceLock::new();
    HEAP.get().copied().or_else(|| {
        let (_, start, len) = crate::heapfeed::card_buffer()?;
        Some(*HEAP.get_or_init(|| (start, start + len)))
    })
}

/// Jobs one after another whose counts lie in one buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) first: u32,
    pub(crate) here: u32,
    /// The host address of the buffer of the counts; 0: its calls all state theirs.
    pub(crate) counts: u64,
}

fn put(spans: &mut Vec<Span>, job: u32, counts: u64) {
    if let Some(s) = spans.last_mut()
        && s.first + s.here == job
        && (counts == 0 || s.counts == 0 || s.counts == counts)
    {
        s.here += 1;
        s.counts = s.counts.max(counts);
    } else {
        spans.push(Span { first: job, here: 1, counts });
    }
}

/// A list by what comes again next frame: the program of its first call that could be fed, and
/// where that call's count is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    program: u64,
    counts: u64,
}

/// What is known of a list's steps.
#[derive(Debug, Default, Clone, Copy)]
struct Known {
    /// How often it is left out yet.
    rest: u32,
    /// How many small steps in a row count for nothing yet: it was in a large one.
    large: u32,
}

/// The lists that were in steps, by what they are known for.
static KNOWN: Mutex<Option<HashMap<Key, Known>>> = Mutex::new(None);

/// How often a list of a step of too few calls is left out before it is tried again.
const REST: u32 = 240;
/// How many small steps in a row it takes for a list that was in a large one. (Lists of one kind
/// begin alike and are now in a large step, now in a small one: left out for the small one, 14 %
/// of the calls kept the mesh form, large lists by the dozen among them.)
const TRIED: u32 = 1_000;

/// The fewest calls a step is worth its wait for (`LARP_MESHVS_FEED_LEAST`): a call saves some
/// 0.25 us of the card's time, a step costs some 30.
fn least() -> u32 {
    static LEAST: OnceLock<u32> = OnceLock::new();
    *LEAST.get_or_init(|| std::env::var("LARP_MESHVS_FEED_LEAST").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(120))
}

fn left_out(key: Key) -> bool {
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    match known.get_or_insert_default().get_mut(&key) {
        Some(k) if k.rest > 0 => {
            k.rest -= 1;
            true
        }
        _ => false,
    }
}

/// A step of `jobs` calls was made for the lists `keys`.
fn stepped(keys: &[Key], jobs: u32) {
    let small = jobs < least();
    if small {
        FEW.fetch_add(1, Relaxed);
    }
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_default();
    for key in keys {
        let k = known.entry(*key).or_default();
        match (small, k.large) {
            (false, _) => k.large = TRIED,
            (true, 0) => k.rest = REST,
            (true, _) => k.large -= 1,
        }
    }
}

/// A mesh call that could be fed.
pub(crate) struct Asked {
    /// Its mesh program.
    pub(crate) program: u64,
    pub(crate) count: Count,
    /// The title memory of its list of meshlets, of its offsets buffer and of the word of its
    /// constants that names the list, where it reads one.
    pub(crate) reads: [Option<(u64, u64)>; 3],
    /// It reads constants a list's prelude may fill.
    pub(crate) constants: bool,
    /// The title's view heap.
    pub(crate) heap: usize,
    /// Its job is written with the list's others when the list is closed (`LARP_JOBS_TOGETHER`).
    pub(crate) together: bool,
}

/// What a host list keeps for the step.
#[derive(Default)]
pub(crate) struct OnList(Mutex<Held>);

#[derive(Default)]
pub(crate) struct Held {
    key: Option<Key>,
    left_out: bool,
    heap: Option<HeapAt>,
    spans: Vec<Span>,
    /// The blocks of jobs it holds ([`Step::take_block`]), and what is left of the last.
    blocks: Vec<u32>,
    next: u32,
    left: u32,
    jobs: u32,
    reads: Ranges,
    constants: bool,
    made: Made,
    /// The jobs not in the step's buffer yet, and what they are ([`OnList::write`]).
    kept: Vec<(u32, [u32; 8])>,
    /// A step fed it: its jobs' records may be drawn from until it has run.
    fed: std::cell::Cell<bool>,
}

impl Held {
    pub(crate) fn jobs(&self) -> u32 {
        self.jobs
    }

    #[cfg(test)]
    pub(super) fn blocks(&self) -> Vec<u32> {
        self.blocks.clone()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if !self.blocks.is_empty()
            && let Some(step) = super::step()
        {
            step.give_blocks(&self.blocks);
        }
    }
}

impl OnList {
    pub(crate) fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The list is reset, every submission of it has run: its jobs are free.
    pub(crate) fn clear(&self) {
        let mut held = self.held();
        let mut kept = std::mem::take(&mut held.kept);
        drop(std::mem::take(&mut *held));
        kept.clear();
        held.kept = kept;
    }

    /// Writes job `job`, reserved here, as [`Step::write`] does; one asked for `together`
    /// ([`Asked`]) is kept until [`OnList::out`].
    pub(crate) fn write(&self, step: &Step, job: u32, words: [u32; 3], constant: u32, layout: &Layout, count: Count) {
        let record = Step::record_of(words, constant, layout, count);
        // (The call being recorded is the last that took a job.)
        if let Some(kept) = self.held().kept.iter_mut().rev().find(|k| k.0 == job) {
            kept.1 = record;
            return;
        }
        step.put(job, record);
    }

    /// The list is closed: the jobs kept go into the step's buffer, one after another. Memory the
    /// processor writes through write-combining buffers (`crate::host`'s `Words` says what a lock
    /// after each write there costs): two jobs a line, none written twice.
    /// `step`: the one they were reserved in ([`OnList::reserve`]).
    pub(crate) fn out(&self, step: &Step) {
        for (job, record) in self.held().kept.drain(..) {
            step.put(job, record);
        }
    }

    /// A barrier of the title's in the list makes `range` readable, which the card wrote before
    /// (`None`: it cannot be told what).
    pub(crate) fn made(&self, range: Option<(u64, u64)>) {
        self.held().made.add(range, graphics_heap());
    }

    /// The job of a call, or `None`: it keeps the mesh form. The job draws nothing until it is
    /// written ([`OnList::write`]). `heap` is asked for at the list's first.
    pub(crate) fn reserve(&self, step: &Step, asked: &Asked, heap: impl FnOnce() -> Option<HeapAt>) -> Option<u32> {
        let mut held = self.held();
        let held = &mut *held;
        let (counts, title) = match asked.count {
            Count::Direct(_) => (0, None),
            Count::At { buffer, title, .. } => (buffer, Some((title, title + 4))),
        };
        if held.key.is_none() {
            let key = Key { program: asked.program, counts: title.map_or(0, |t| t.0 >> 15) };
            held.key = Some(key);
            held.left_out = left_out(key);
        }
        let no = |why: usize| {
            NOT[why].fetch_add(1, Relaxed);
            None
        };
        if held.left_out {
            return no(0);
        }
        if held.made.all {
            return no(1);
        }
        let fixed = graphics_heap();
        let mut reads = Ranges::default();
        for r in std::iter::once(title).chain(asked.reads).flatten() {
            if fixed.is_none_or(|h| r.0 < h.0 || h.1 < r.1) {
                reads.add(r);
            }
        }
        if held.made.holds(&reads) {
            return no(1);
        }
        match &held.heap {
            Some(h) if h.title == asked.heap => {}
            Some(_) => return no(2),
            None => match heap() {
                Some(h) => held.heap = Some(h),
                None => return no(2),
            },
        }
        if held.left == 0 {
            let Some(block) = step.take_block() else { return no(3) };
            held.blocks.push(block);
            (held.next, held.left) = (block * BLOCK, BLOCK);
        }
        let job = held.next;
        held.next += 1;
        held.left -= 1;
        held.jobs += 1;
        held.constants |= asked.constants;
        for r in reads.0 {
            held.reads.add(r);
        }
        put(&mut held.spans, job, counts);
        if asked.together {
            held.kept.push((job, Step::record_of([0; 3], 0, &Layout::NONE, Count::Direct(0))));
        } else {
            step.write(job, [0; 3], 0, &Layout::NONE, Count::Direct(0));
        }
        Some(job)
    }
}

/// Why a step is begun.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// The submission's first.
    First,
    /// A list before made readable what this one reads.
    Made,
    /// The list's prelude fills constants the step reads.
    Filled,
    /// Another view heap.
    Heap,
    /// No room for this list's groups too.
    Room,
}

/// The lists one step feeds, as they are found one after another at a submission.
pub(crate) struct Batch {
    pub(crate) heap: HeapAt,
    pub(crate) spans: Vec<Span>,
    pub(crate) jobs: u32,
    made: Made,
    keys: Vec<Key>,
    /// It waits for everything before it: it writes records again that draws before it may read, or
    /// reads what a prelude fills.
    pub(crate) alone: bool,
}

impl Batch {
    /// The step in front of a list that holds jobs.
    pub(crate) fn new(held: &Held, why: Why) -> Option<Batch> {
        STEPS[why as usize].fetch_add(1, Relaxed);
        Some(Batch { heap: held.heap.clone()?, spans: Vec::new(), jobs: 0, made: Made::default(), keys: Vec::new(), alone: why == Why::Filled })
    }

    /// Why this step cannot feed the next list, if it cannot. `filled`: the list has a prelude.
    pub(crate) fn refuses(&self, held: &Held, filled: bool) -> Option<Why> {
        if self.made.holds(&held.reads) {
            Some(Why::Made)
        } else if filled && held.constants {
            Some(Why::Filled)
        } else if held.heap.as_ref().is_none_or(|h| h.title != self.heap.title) {
            Some(Why::Heap)
        } else if super::groups_of(self.jobs + held.jobs) > ROOM {
            Some(Why::Room)
        } else {
            None
        }
    }

    /// The step feeds the list too.
    pub(crate) fn take(&mut self, held: &Held) {
        self.jobs += held.jobs;
        self.alone |= held.fed.replace(true);
        self.keys.extend(held.key);
        for s in &held.spans {
            match self.spans.last_mut() {
                Some(last) if last.first + last.here == s.first && last.counts == s.counts => last.here += s.here,
                _ => self.spans.push(*s),
            }
        }
        LISTS.fetch_add(1, Relaxed);
    }

    /// The list runs behind the step, fed by it or not.
    pub(crate) fn passed(&mut self, held: &Held) {
        self.made.join(&held.made);
    }

    /// No list more: a step of few calls is not made again for its lists for a while.
    pub(crate) fn done(&self) {
        JOBS_FED.fetch_add(u64::from(self.jobs), Relaxed);
        stepped(&self.keys, self.jobs);
    }
}

/// Calls that kept the mesh form: of a list left out, reading what their own list made
/// readable, of another heap, without a job.
static NOT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Steps by [`Why`].
static STEPS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// The lists and jobs fed; the steps of too few calls.
static LISTS: AtomicU64 = AtomicU64::new(0);
static JOBS_FED: AtomicU64 = AtomicU64::new(0);
static FEW: AtomicU64 = AtomicU64::new(0);

/// The numbers above in words, since the start.
pub(super) fn line() -> String {
    let [first, made, filled, heap, room] = STEPS.each_ref().map(|n| n.load(Relaxed));
    let [small, own, other, full] = NOT.each_ref().map(|n| n.load(Relaxed));
    format!(
        "{} steps ({first} at a submission's first list, {made} behind a buffer made readable, {filled} behind a prelude, {heap} of \
         another heap, {room} for room; {} of few calls) fed {} lists of {} calls; in mesh form {small} calls of lists left out, {own} \
         behind a barrier of their own list, {other} of another heap, {full} without a job",
        first + made + filled + heap + room,
        FEW.load(Relaxed),
        LISTS.load(Relaxed),
        JOBS_FED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(first: u32, here: u32, counts: u64) -> Span {
        Span { first, here, counts }
    }

    #[test]
    fn jobs_in_a_row_share_a_span_while_their_counts_lie_in_one_buffer() {
        let mut spans = Vec::new();
        for (job, counts) in [(0, 0), (1, 7), (2, 0), (3, 7), (4, 9), (5, 0), (128, 9), (129, 9)] {
            put(&mut spans, job, counts);
        }
        assert_eq!(spans, [span(0, 4, 7), span(4, 2, 9), span(128, 2, 9)]);
    }

    #[test]
    fn a_list_is_fed_until_what_it_reads_is_made_readable_again() {
        let heap = Some((0x1000_0000, 0x2000_0000));
        let mut reads = Ranges::default();
        reads.add((0x9000, 0x9004));
        reads.add((0x9100, 0x9104));
        reads.add((0x2_0000, 0x2_0100));
        assert_eq!(reads.0, [(0x9000, 0x9104), (0x2_0000, 0x2_0100)]);
        let mut made = Made::default();
        assert!(!made.holds(&reads));
        made.add(Some((0x1_0000, 0x2_0000)), heap);
        assert!(!made.holds(&reads));
        let mut other = Made::default();
        other.add(Some((0x2_00ff, 0x3_0000)), heap);
        assert!(other.holds(&reads));
        made.join(&other);
        assert!(made.holds(&reads) && !made.all);
        // The graphics heap, or what cannot be told, is everything.
        for range in [Some((0x1fff_ff00, 0x3000_0000)), None] {
            let mut made = Made::default();
            made.add(range, heap);
            assert!(made.all && made.holds(&Ranges::default()));
        }
    }

    #[test]
    fn a_list_of_small_steps_only_rests() {
        let of = |program| Key { program, counts: 3 };
        let (small, both) = (of(0xfeed), of(0xfeee));
        assert!(!left_out(small));
        stepped(&[small], least() - 1);
        assert_eq!((0..REST + 2).filter(|_| left_out(small)).count() as u32, REST);
        assert!(!left_out(small));
        // One that was in a large step is not left out for a small one, only for many in a row.
        stepped(&[both], least());
        for _ in 0..TRIED {
            stepped(&[both], 1);
            assert!(!left_out(both));
        }
        stepped(&[both], 1);
        assert!(left_out(both));
    }
}
