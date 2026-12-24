//! Switches of the small processor-time fixes of 12-22 (study: CPU-STUDY-1222.md, section 2): each
//! leaves the picture as it is and is off unless its variable is `1`, `on`, `true` or `yes`
//! ([`crate::perf_flags::opt_in`]), read once.
//!
//! - `LARP_PIPELINE_ONCE`: a draw state keeps the host pipeline it resolved for the pipeline the
//!   title set, for the frame ([`Kept`]), and a stage the address of its translation
//!   (`crate::pipeline::host::Stage::translated`);
//! - `LARP_LOCK_SNAPSHOT`: what flights in the air may write (`crate::host::flights_write`) and the
//!   pieces' copies (`crate::pieces::answer`) read from a copy of the thread's own while nothing
//!   changed ([`Snapshot`]), without the locks every recording thread writes;
//! - `LARP_SHAPE_LANES`: a placed view's shape hashed in independent lanes
//!   (`crate::descriptor::shape_hash_lanes`);
//! - `LARP_NAMES_SHARED`: a host list holds the names of the pipelines it binds, for reports, not a
//!   copy of each ([`Names`]);
//! - `LARP_RECORD_ONCE`: a table entry's record read once for its list, not once for the compare and
//!   again for each way its word may be found (`crate::draw::State::stand`);
//! - `LARP_REUSE_ROOM`: no list made and thrown away where a kept piece's calls are looked through
//!   (`crate::list::defer`) nor for each announced range of the graphics heap (`crate::heapfeed`).
//!
//! Study word `sc`: all of them but `LARP_SHAPE_LANES` while a run goes on. A shape's hash is the
//! place of what is kept for it, so one of the two hashes holds for the whole run; what the others
//! change is each time either a look at the same thing by another way, or a note both ways read
//! ([`Names::all`]), so any draw may be recorded with them on and the next with them off.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

fn on(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = crate::perf_flags::opt_in(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var}=1; off unless set)");
        on
    })
}

/// A study word (`crate::perfprobe::word`), looked up once a probe: asked for at every draw and
/// table entry, where the look itself (a lock and a search of texts) would be what is measured.
pub(crate) struct Word {
    name: &'static str,
    /// The probe it was looked up for, twice, plus whether that has the word.
    kept: AtomicU32,
}

impl Word {
    pub(crate) const fn new(name: &'static str) -> Word {
        Word { name, kept: AtomicU32::new(0) }
    }

    /// Whether the current probe has it. One load while no probe was ever set. A probe set at the
    /// same moment is seen at one of the next asks, as with any other way of asking.
    #[inline]
    pub(crate) fn on(&self) -> bool {
        let probe = crate::perfprobe::epoch();
        if probe == 0 {
            return false;
        }
        let kept = self.kept.load(Ordering::Relaxed);
        if kept >> 1 == probe & (u32::MAX >> 1) { kept & 1 != 0 } else { self.look(probe) }
    }

    #[cold]
    fn look(&self, probe: u32) -> bool {
        let on = crate::perfprobe::word(self.name);
        // (words set between the two looks belong to a later probe, which is looked up again)
        self.kept.store(probe << 1 | u32::from(on), Ordering::Relaxed);
        on
    }
}

/// `sc`: the switches here that may change in a running game, all on.
static SC: Word = Word::new("sc");

#[inline]
pub(crate) fn pipeline_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    SC.on() || on(&ON, "LARP_PIPELINE_ONCE", "a title pipeline's host pipeline resolved once per set and frame")
}

#[inline]
pub(crate) fn lock_snapshot() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    SC.on() || on(&ON, "LARP_LOCK_SNAPSHOT", "flights' writes and pieces' copies read from the thread's own copy")
}

/// (Not with `sc`: see the module's words.)
#[inline]
pub(crate) fn shape_lanes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    on(&ON, "LARP_SHAPE_LANES", "placed views' shapes hashed in lanes")
}

#[inline]
pub(crate) fn names_shared() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    SC.on() || on(&ON, "LARP_NAMES_SHARED", "a list's pipeline names held, not copied")
}

#[inline]
pub(crate) fn record_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    SC.on() || on(&ON, "LARP_RECORD_ONCE", "a table entry's record read once for its list")
}

#[inline]
pub(crate) fn reuse_room() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    SC.on() || on(&ON, "LARP_REUSE_ROOM", "lists at kept pieces and announced ranges not made anew each time")
}

/// What a draw state resolved last for a title pipeline (`LARP_PIPELINE_ONCE`): good for that
/// pipeline, that ask (`which`: the quad mask variant's or not) and that frame. By frame, as what
/// the resolving notes is noted once a frame (`crate::pipeline::make::ready`: the frame a pipeline
/// is drawn in, which also keeps the heap cap from releasing it), and forgotten when the title sets
/// a pipeline: another may lie at the address of one it released.
pub(crate) struct Kept<T> {
    key: Option<(usize, u64, bool)>,
    found: *const T,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Kept { key: None, found: std::ptr::null() }
    }
}

// SAFETY: the pointer is of a made pipeline, which any thread may read; a state is one thread's at
// a time.
unsafe impl<T: Sync> Send for Kept<T> {}

impl<T> Kept<T> {
    pub(crate) fn forget(&mut self) {
        self.key = None;
    }

    /// What was kept for (`pipeline`, `frame`, `which`), else what `find` finds, kept. Nothing
    /// found (still being made, refused) is asked again.
    ///
    /// # Safety
    /// What `find` found stays at its address for the frame it was found in.
    #[inline]
    pub(crate) unsafe fn get<'a>(
        &mut self,
        (pipeline, frame, which): (usize, u64, bool),
        find: impl FnOnce() -> Option<&'a T>,
    ) -> Option<&'a T> {
        if self.key == Some((pipeline, frame, which)) {
            // SAFETY: the caller's word: found this frame, and lives.
            return Some(unsafe { &*self.found });
        }
        let found = find()?;
        self.key = Some((pipeline, frame, which));
        self.found = found;
        Some(found)
    }
}

/// The names of the pipelines a host list binds: copied, each once (the set), or held as they are
/// (`LARP_NAMES_SHARED`), some perhaps more than once.
#[derive(Default)]
pub(crate) struct Names {
    copied: BTreeSet<String>,
    held: Vec<Arc<str>>,
}

impl Names {
    pub(crate) fn note(&mut self, name: &Arc<str>, share: bool) {
        if share {
            if !self.held.last().is_some_and(|last| Arc::ptr_eq(last, name)) {
                self.held.push(name.clone());
            }
        } else if !self.copied.contains(&**name) {
            self.copied.insert(name.as_ref().to_owned());
        }
    }

    /// Every name noted, once, in order.
    pub(crate) fn all(&self) -> BTreeSet<String> {
        self.copied.iter().cloned().chain(self.held.iter().map(|n| n.as_ref().to_owned())).collect()
    }

    pub(crate) fn clear(&mut self) {
        self.copied.clear();
        self.held.clear();
    }
}

/// How often something a lock guards was changed, for the threads' own copies of it
/// (`LARP_LOCK_SNAPSHOT`). [`Changes::changed`] is told under the write lock, after the change and
/// before the lock is let go.
///
/// A reader that finds the count as at its copy answers from the copy: the answer the lock would
/// have given before the change that is under way, if one is. A change made before the reader's
/// ask (by its own thread, or by one it has synchronized with since) is seen, since the count is
/// then the new one for it.
pub(crate) struct Changes(AtomicU64);

impl Changes {
    pub(crate) const fn new() -> Self {
        Changes(AtomicU64::new(1))
    }

    pub(crate) fn changed(&self) {
        self.0.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn now(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// A thread's own copy of what a lock guards, as at a count of its [`Changes`] (0: none taken yet).
#[derive(Default)]
pub(crate) struct Snapshot<T> {
    at: u64,
    copy: T,
}

impl<T> Snapshot<T> {
    pub(crate) const fn new(copy: T) -> Self {
        Snapshot { at: 0, copy }
    }

    /// The copy, taken anew by `take` where something changed since. `take` runs under the read
    /// lock, taken by `lock`, in which the count stands still.
    #[inline]
    pub(crate) fn get<G>(&mut self, changes: &Changes, lock: impl FnOnce() -> G, take: impl FnOnce(&G, &mut T)) -> &T {
        if self.at != changes.now() {
            let guard = lock();
            take(&guard, &mut self.copy);
            self.at = changes.now();
        }
        &self.copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::RwLock;

    #[test]
    fn a_kept_answer_is_given_again_only_for_its_pipeline_frame_and_ask() {
        let (a, b) = (7u32, 8u32);
        let mut kept = Kept::<u32>::default();
        let mut asked = 0;
        let mut ask = |kept: &mut Kept<u32>, key, found: Option<&'static u32>| {
            // SAFETY: statics.
            unsafe {
                kept.get(key, || {
                    asked += 1;
                    found
                })
            }
            .copied()
        };
        let (a, b): (&'static u32, &'static u32) = (Box::leak(Box::new(a)), Box::leak(Box::new(b)));
        // Nothing found is not kept: asked again.
        assert_eq!(ask(&mut kept, (1, 1, false), None), None);
        assert_eq!(ask(&mut kept, (1, 1, false), Some(a)), Some(7));
        // The same: not asked (what the find would give is not looked at).
        assert_eq!(ask(&mut kept, (1, 1, false), Some(b)), Some(7));
        // Another frame, another ask, another pipeline: asked.
        assert_eq!(ask(&mut kept, (1, 2, false), Some(b)), Some(8));
        assert_eq!(ask(&mut kept, (1, 2, true), Some(a)), Some(7));
        assert_eq!(ask(&mut kept, (2, 2, true), Some(b)), Some(8));
        // A pipeline set: asked, though the address is the same.
        kept.forget();
        assert_eq!(ask(&mut kept, (2, 2, true), Some(a)), Some(7));
        assert_eq!(asked, 6);
    }

    /// A list's names noted now one way, now the other (`sc` set and taken away while it records).
    #[test]
    fn names_noted_both_ways_are_all_there_once() {
        let names: Vec<Arc<str>> = ["b", "a", "c"].map(Arc::from).to_vec();
        let mut mixed = Names::default();
        for (n, share) in [(0, false), (0, true), (1, true), (2, false), (1, false), (2, true)] {
            mixed.note(&names[n], share);
        }
        assert_eq!(mixed.all().into_iter().collect::<Vec<_>>(), ["a", "b", "c"]);
        mixed.clear();
        assert!(mixed.all().is_empty());
    }

    #[test]
    fn names_held_are_the_names_copied() {
        let names: Vec<Arc<str>> = ["b", "a", "b", "c", "a"].map(Arc::from).to_vec();
        let (mut copied, mut held) = (Names::default(), Names::default());
        for n in [0, 0, 1, 2, 3, 3, 4, 0] {
            copied.note(&names[n], false);
            held.note(&names[n], true);
            assert_eq!(copied.all(), held.all());
        }
        assert_eq!(held.all().into_iter().collect::<Vec<_>>(), ["a", "b", "c"]);
        held.clear();
        assert!(held.all().is_empty());
        assert!(names.iter().all(|n| Arc::strong_count(n) == 1));
    }

    #[test]
    fn a_snapshot_is_taken_again_after_each_change_alone() {
        static CHANGES: Changes = Changes::new();
        let shared = RwLock::new(vec![1]);
        let mut own = Snapshot::new(Vec::new());
        let mut taken = 0;
        let mut look = |own: &mut Snapshot<Vec<i32>>| {
            own.get(&CHANGES, || shared.read().unwrap(), |g, c| {
                taken += 1;
                c.clone_from(g);
            })
            .clone()
        };
        assert_eq!(look(&mut own), [1]);
        assert_eq!(look(&mut own), [1]);
        {
            let mut g = shared.write().unwrap();
            g.push(2);
            CHANGES.changed();
        }
        assert_eq!(look(&mut own), [1, 2]);
        assert_eq!(look(&mut own), [1, 2]);
        assert_eq!(taken, 2);
    }

    /// Readers beside a writer: every answer is one the lock would have given (whole, and never
    /// older than what the reader saw before or than what the writer had finished when it asked).
    #[test]
    fn snapshots_beside_a_writer_are_whole_and_in_order() {
        static CHANGES: Changes = Changes::new();
        static DONE: AtomicU64 = AtomicU64::new(0);
        let shared = RwLock::new(vec![0u64; 16]);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut own = Snapshot::new(Vec::new());
                    let mut last = 0;
                    while last < 20_000 {
                        let done = DONE.load(Ordering::Acquire);
                        let v = own.get(&CHANGES, || shared.read().unwrap(), |g, c| c.clone_from(g));
                        assert!(v.iter().all(|x| *x == v[0]), "torn: {v:?}");
                        assert!(v[0] >= last && v[0] >= done, "{} after {last}, {done} done", v[0]);
                        last = v[0];
                    }
                });
            }
            for n in 1..=20_000u64 {
                {
                    let mut g = shared.write().unwrap();
                    g.iter_mut().for_each(|x| *x = n);
                    CHANGES.changed();
                }
                DONE.store(n, Ordering::Release);
            }
        });
    }
}
