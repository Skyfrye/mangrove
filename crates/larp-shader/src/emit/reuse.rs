//! The stages before the lowering, made once for both translations of a pixel program: the
//! normal one ([`super::translate`]) and the quad mask variant
//! ([`super::translate_quad_masked`]), which the layer asks for after it.
//!
//! Only the lowering reads the quad mask switch (`lower::with_quad_mask`). What comes before it
//! is a function of the container's bytes, of whether the host runs 32-lane waves (the code
//! replaced by hash reads it) and, for a structurisation and the resources tracked on it, of
//! the live-quads mode (`structure::without_live_quads`); every other setting it reads is fixed
//! for the process (the held literals, the tables by hash, the sites table). An [`Analysis`]
//! is kept by the container's whole BLAKE3 and that host setting ([`Key`]); the live-quads
//! modes have a slot each in every [`super::Form`]. The memo is used only by translations that
//! begin with killed lanes going on with their quad ([`structure::live_quads`]), as every
//! translation does unless its caller is inside `without_live_quads`: such a translation makes
//! its own.
//! Each translation still runs its own tries, lowerings and fallbacks, and logs and leaves
//! behind what it did ([`super::live_quads_fell_back`], [`super::live_quads_lowered`], the
//! sites line, which each translation logs as when it made the analysis itself).
//!
//! What is kept, and for how long:
//! - only what a normal translation of a pixel program made (the container's DXIL part names a
//!   pixel program, and the program built is one): its variant is the one later translation
//!   that takes it; a variant that finds nothing makes its own and keeps none, and one that
//!   finds it lets it go when it takes it;
//! - until both translations of the container have been made, or until a translation (of any
//!   program, the memo on or off) begins [`AGE`] or more after the last translation that took
//!   it finished: there is no timer, so if nothing is translated any more the entries stay
//!   (a variant asked for much later, at a first masked draw, makes its own);
//! - of the entries no translation is using, at most [`CAP`] and about [`BYTES`] (as
//!   [`Analysis::bytes`] estimates them): past either, one larger than [`BYTES`] on its own
//!   goes first, then the least recently used. The entries in use (a normal translation
//!   still running) are as many as the translations at once, and count against neither cap.
//!   Entries go when a translation begins or finishes with the memo, and are freed outside
//!   its lock.
//!
//! What a translation holds at once is as without the memo: the program as built, its form
//! with the sites substituted if any, and one form's stages in one live-quads mode at a time
//! (and what the lowering makes). The stages of a try that failed go before the next try's
//! are made (`Form::release`), whether or not the variant takes the analysis, unless the
//! structurisation failed (they then hold little, and fail again as they did): a variant
//! that tries it again makes them again (its lowering may go otherwise). An entry keeps the
//! forms and the stages of the try that ended its normal translation. So two variants hold
//! two sets of stages at once, one from the entry while they make the other again: one
//! whose normal translation fell back to killed lanes leaving at the kill (the second try's,
//! while it makes the first try's again), and one whose normal translation failed on the
//! sites form and ended on the program as built (the plain form's, while it makes the sites
//! form's again). A translation whose analysis no other one takes ([`Held::Owned`]: another
//! stage's, the memo's off, or the variant that takes the last of it) also lets go of the
//! sites form after its try.
//!
//! Of the corpus's 12,067 pixel programs, with every try made: an entry takes at most about
//! 10 MB ([`Analysis::bytes`]), 0.9 MB on average, and the largest 8 about 77 MB together;
//! with both live-quads modes' stages, as the first of those variants holds them, at most
//! about 13 MB. None of them has a sites form; one that had would hold that form's program
//! besides, and the second variant two sets of stages of about the same size. So 12
//! translations at once hold at most about 120 MB of analyses (160 MB if every one is such a
//! variant), and the entries no translation is using at most about 80 MB: the count cap
//! binds before the byte cap.
//!
//! A translation that finds the container's entry while another makes its analysis waits for
//! that one (each [`super::Form`] stage likewise). No stage made under the memo translates
//! anything, so none waits for itself.
//!
//! `LARP_SHADER_REUSE=0` turns the memo off. The output is the same either way, so the switch
//! is not among [`crate::SWITCHES`]: it is for checking that, and for timing each translation
//! on its own.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::Form;
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};
use crate::ir;
use crate::native::NativeProgram;
use crate::resource::Resources;
use crate::structure::{self, Structured};

/// Entries no translation is using kept at most.
pub(super) const CAP: usize = 8;
/// About how much of the heap the entries no translation is using take at most
/// ([`Analysis::bytes`]).
pub(super) const BYTES: usize = 256 << 20;
/// How long an entry no translation is using is kept: until a translation begins this long
/// after the last one finished with it (see the module notes).
pub(super) const AGE: Duration = Duration::from_secs(120);

/// Which translation of a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Variant {
    /// [`super::translate`].
    Normal,
    /// [`super::translate_quad_masked`].
    Quad,
    /// [`super::translate_vertex_form`]: a mesh program lowered as a vertex shader. It takes
    /// nothing from the memo and leaves nothing there ([`take`]), so a translation of one
    /// form never goes on with what another form's made.
    Vertex,
}

impl Variant {
    fn bit(self) -> u8 {
        match self {
            Variant::Normal => 1,
            Variant::Quad => 2,
            Variant::Vertex => 4,
        }
    }
}

/// What the stages before the lowering make of a container's program.
pub(super) struct Analysis {
    /// The program [`super::translate`] translates.
    pub(super) native: NativeProgram,
    /// The program as built.
    pub(super) plain: Form,
    /// The program with its sites substituted ([`super::sites`]), if it is listed and passes.
    pub(super) sites: Option<Form>,
    /// What [`super::sites::substituted`] logs of it, if it is listed.
    pub(super) note: Option<String>,
}

impl Analysis {
    /// Roughly what the analysis takes of the heap, with the stages made of its forms so far.
    pub(super) fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.native.code.len()
            + self.plain.bytes()
            + self.sites.as_ref().map_or(0, Form::bytes)
    }
}

/// An [`Analysis`] being made or made, or the error of a stage that made none.
type Made = OnceLock<Result<Analysis, ShaderError>>;

/// What an [`Analysis`] is kept by: the BLAKE3 of the container's bytes, and whether the host
/// runs 32-lane waves ([`super::host_uses_wave32`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Key {
    container: [u8; 32],
    wave32: bool,
}

impl Key {
    pub(super) fn of(c: &Container, wave32: bool) -> Self {
        Key { container: *blake3::hash(c.raw).as_bytes(), wave32 }
    }
}

/// One entry: an [`Analysis`] being made, or kept.
struct Slot {
    key: Key,
    made: Arc<Made>,
    /// When a translation last took it or finished with it.
    used: Instant,
    /// The translations using it now.
    users: usize,
    /// The [`Variant::bit`]s of the translations that finished with it.
    done: u8,
    /// Known to be a pixel program's analysis, kept for its variant ([`Memo::keep`]); until
    /// then, and while a translation uses it, it counts against neither cap.
    kept: bool,
    /// [`Analysis::bytes`] when a translation last finished with it.
    bytes: usize,
}

/// The kept analyses, and what became of the translations that asked.
pub(super) struct Memo {
    slots: Mutex<Vec<Slot>>,
    /// [`CAP`] and [`BYTES`] (others in tests).
    cap: usize,
    bytes: usize,
    hits: AtomicU64,
    misses: AtomicU64,
    dropped: AtomicU64,
    /// The most the kept entries took ([`Analysis::bytes`]) after a translation kept or
    /// finished with one.
    peak: AtomicUsize,
}

/// The process's.
static MEMO: Memo = Memo::new(CAP, BYTES);

/// Whether the memo is on: unless `LARP_SHADER_REUSE=0`.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SHADER_REUSE").map_or(true, |v| v.trim() != "0"))
}

/// Whether the DXIL part of `c` says it holds a pixel program (the kind in the high half of
/// its program version). Only a pixel program's analysis is kept; one the program built says
/// otherwise of is let go of after it is made ([`Taken::hold`]).
fn pixel_part(c: &Container) -> bool {
    c.part(FourCC::DXIL).is_some_and(|part| crate::dxbc::u32_at(part.data, 0).is_ok_and(|w| w >> 16 == 0))
}

/// The analysis of `c`'s program for one translation of it (`variant`), from the memo if
/// `reuse` and it holds one: see the module notes.
pub(super) fn take(c: &Container, variant: Variant, reuse: bool) -> Taken<'static> {
    // (whether or not this one uses the memo: what no translation came for goes)
    MEMO.expire(Instant::now());
    if variant == Variant::Vertex || !reuse || !pixel_part(c) || !structure::live_quads() {
        return Taken::alone(variant);
    }
    MEMO.take(Key::of(c, super::host_uses_wave32()), variant, Instant::now())
}

/// Forgets every analysis the memo keeps, so that the next translation of each container makes
/// its own: for timing translations one after another (the corpus tool's `--repeat`). The
/// counts ([`reuse_counts`]) stay.
pub fn clear_reuse() {
    MEMO.clear();
}

/// What became of the translations that asked the memo, since the process began, and what it
/// keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReuseCounts {
    /// Took an analysis another translation made (or was making).
    pub hits: u64,
    /// Made their own (with the memo on, for a pixel program's container).
    pub misses: u64,
    /// Entries dropped before their second translation came: too old, or past the caps.
    pub dropped: u64,
    /// Entries kept now.
    pub held: usize,
    /// About how much of the heap they take ([`Analysis::bytes`], as estimated when a
    /// translation last finished with each).
    pub bytes_held: usize,
    /// The most that ever was.
    pub peak_bytes: usize,
}

/// [`ReuseCounts`] of the process.
pub fn reuse_counts() -> ReuseCounts {
    MEMO.counts()
}

impl Memo {
    pub(super) const fn new(cap: usize, bytes: usize) -> Self {
        Memo {
            slots: Mutex::new(Vec::new()),
            cap,
            bytes,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            peak: AtomicUsize::new(0),
        }
    }

    /// The slots: a translation that panicked never does so while holding them.
    fn lock(&self) -> MutexGuard<'_, Vec<Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `f` on the slots; the entries it takes out (into its second argument) are freed after
    /// the lock is let go.
    fn with<T>(&self, f: impl FnOnce(&mut Vec<Slot>, &mut Vec<Slot>) -> T) -> T {
        let mut gone = Vec::new();
        let r = f(&mut self.lock(), &mut gone);
        drop(gone);
        r
    }

    /// Takes out the entries no translation is using that were last used [`AGE`] or more
    /// before `now`.
    pub(super) fn expire(&self, now: Instant) {
        self.with(|slots, gone| self.expire_in(slots, now, gone));
    }

    /// The analysis of `key` for one translation of it, at `now`.
    pub(super) fn take(&self, key: Key, variant: Variant, now: Instant) -> Taken<'_> {
        self.with(|slots, gone| {
            self.expire_in(slots, now, gone);
            if let Some(s) = slots.iter_mut().find(|s| s.key == key) {
                s.users += 1;
                s.used = now;
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Taken { memo: Some(self), made: Arc::clone(&s.made), variant };
            }
            self.misses.fetch_add(1, Ordering::Relaxed);
            if variant != Variant::Normal {
                // (its normal translation came and went, or was not asked of this process: none
                // takes what this one makes)
                return Taken::alone(variant);
            }
            let made = Arc::new(OnceLock::new());
            // (counted against the caps once it is known to be kept)
            slots.push(Slot { key, made: Arc::clone(&made), used: now, users: 1, done: 0, kept: false, bytes: 0 });
            Taken { memo: Some(self), made, variant }
        })
    }

    /// [`Memo::expire`] on the slots.
    fn expire_in(&self, slots: &mut Vec<Slot>, now: Instant, gone: &mut Vec<Slot>) {
        let mut i = 0;
        while i < slots.len() {
            if slots[i].users == 0 && now.saturating_duration_since(slots[i].used) >= AGE {
                let s = slots.remove(i);
                if s.kept {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
                gone.push(s);
            } else {
                i += 1;
            }
        }
    }

    /// Takes out kept entries no translation is using while they are more than the caps
    /// allow: one larger than the byte cap on its own first, then the least recently used.
    fn evict(&self, slots: &mut Vec<Slot>, gone: &mut Vec<Slot>) {
        let idle = |s: &Slot| s.kept && s.users == 0;
        loop {
            let (count, bytes) = slots.iter().filter(|s| idle(s)).fold((0, 0), |(n, b), s| (n + 1, b + s.bytes));
            if count <= self.cap && bytes <= self.bytes {
                break;
            }
            let large = slots.iter().position(|s| idle(s) && s.bytes > self.bytes);
            let oldest = || {
                let unused = slots.iter().enumerate().filter(|(_, s)| idle(s));
                unused.min_by_key(|(_, s)| s.used).map(|(i, _)| i)
            };
            let Some(i) = large.or_else(oldest) else { break };
            gone.push(slots.remove(i));
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        let held = slots.iter().filter(|s| s.kept).map(|s| s.bytes).sum();
        self.peak.fetch_max(held, Ordering::Relaxed);
    }

    /// The entry of `made` is a pixel program's, kept for its variant: it counts against the
    /// caps from now on.
    fn keep(&self, made: &Arc<Made>, now: Instant) {
        self.with(|slots, gone| {
            if let Some(s) = slots.iter_mut().find(|s| Arc::ptr_eq(&s.made, made)) {
                s.kept = true;
                s.used = now;
            }
            self.evict(slots, gone);
        });
    }

    /// A translation of `variant` finished with `made`, at `now`, which then took `bytes`
    /// ([`Analysis::bytes`]): the entry goes once both translations have, or at once if it
    /// is not kept.
    fn done(&self, made: &Arc<Made>, variant: Variant, bytes: Option<usize>, now: Instant) {
        self.with(|slots, gone| {
            if let Some(i) = slots.iter().position(|s| Arc::ptr_eq(&s.made, made)) {
                let s = &mut slots[i];
                s.users -= 1;
                s.used = now;
                s.done |= variant.bit();
                if let Some(bytes) = bytes {
                    s.bytes = bytes;
                }
                if s.done == Variant::Normal.bit() | Variant::Quad.bit() || (!s.kept && s.users == 0) {
                    gone.push(slots.remove(i));
                }
            }
            self.expire_in(slots, now, gone);
            self.evict(slots, gone);
        });
    }

    /// Takes out the entry of `made`.
    fn remove(&self, made: &Arc<Made>) {
        self.with(|slots, gone| {
            if let Some(i) = slots.iter().position(|s| Arc::ptr_eq(&s.made, made)) {
                gone.push(slots.remove(i));
            }
        });
    }

    pub(super) fn clear(&self) {
        self.with(|slots, gone| gone.append(slots));
    }

    pub(super) fn counts(&self) -> ReuseCounts {
        let (held, bytes_held) = self.with(|slots, _| {
            let kept = slots.iter().filter(|s| s.kept);
            (kept.clone().count(), kept.map(|s| s.bytes).sum())
        });
        ReuseCounts {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            held,
            bytes_held,
            peak_bytes: self.peak.load(Ordering::Relaxed),
        }
    }

    /// Whether an entry of `key` is kept.
    #[cfg(test)]
    fn holds(&self, key: Key) -> bool {
        self.lock().iter().any(|s| s.key == key && s.kept)
    }
}

/// One translation's hold on an analysis ([`take`]): when it is dropped, the translation has
/// finished with it.
pub(super) struct Taken<'a> {
    /// The memo that keeps the analysis; none if it is this translation's alone.
    memo: Option<&'a Memo>,
    made: Arc<Made>,
    variant: Variant,
}

/// The analysis a translation goes on with ([`Taken::hold`]).
// (one per translation, moved once: no need to box the analysis)
#[allow(clippy::large_enum_variant)]
pub(super) enum Held<'a> {
    /// No other translation takes it: the translation lets go of what it is done with.
    Owned(Result<Analysis, ShaderError>),
    /// Kept for the container's other translation, or taken from it while it runs.
    Shared(Taken<'a>),
}

impl<'a> Taken<'a> {
    /// An analysis no memo keeps.
    fn alone(variant: Variant) -> Self {
        Taken { memo: None, made: Arc::new(OnceLock::new()), variant }
    }

    /// The analysis, made by `make` unless another translation made it or is making it (then
    /// it is waited for). `make` must not translate.
    fn analysis(&self, make: impl FnOnce() -> Result<Analysis, ShaderError>) -> &Result<Analysis, ShaderError> {
        self.made.get_or_init(make)
    }

    /// The analysis ([`Taken::analysis`]), kept for the container's other translation if
    /// `keep` says so of it and this is the normal translation; let go of otherwise (another
    /// stage's, or the variant's: the last to take it), and this translation's alone unless
    /// another one is using it still.
    pub(super) fn hold(
        mut self,
        make: impl FnOnce() -> Result<Analysis, ShaderError>,
        keep: impl FnOnce(&Analysis) -> bool,
    ) -> Held<'a> {
        let kept = self.analysis(make).as_ref().is_ok_and(keep);
        if let Some(memo) = self.memo {
            if kept && self.variant == Variant::Normal {
                memo.keep(&self.made, Instant::now());
                return Held::Shared(self);
            }
            memo.remove(&self.made);
            self.memo = None;
        }
        let made = std::mem::replace(&mut self.made, Arc::new(OnceLock::new()));
        match Arc::try_unwrap(made) {
            Ok(made) => Held::Owned(made.into_inner().expect("the analysis is made above")),
            Err(made) => {
                self.made = made;
                Held::Shared(self)
            }
        }
    }

    /// The analysis held ([`Taken::hold`]).
    pub(super) fn get(&self) -> Result<&Analysis, ShaderError> {
        self.made.get().expect("the analysis is made before it is held").as_ref().map_err(ShaderError::clone)
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        if let Some(memo) = self.memo {
            // (what it takes now, with the stages this translation made; outside the lock)
            let bytes = self.made.get().and_then(|r| r.as_ref().ok()).map(Analysis::bytes);
            memo.done(&self.made, self.variant, bytes, Instant::now());
        }
    }
}

/// Estimates of what the stages' results take of the heap, for the memo's caps: the sizes of
/// their tables. Most of a large program's is its instructions and the node tables of its
/// structurisation's [`structure::Bools`] (the nodes and their unique table; the memo of
/// results goes when the structurisation is made): per node. (Against a counting allocator
/// on the corpus's largest pixel programs, 2,500-8,500 instructions and 2,100-62,000 nodes,
/// within about 10%.)
const NODE_BYTES: usize = 48;
/// Per entry of a hash table, for small keys and values (with the table's slack).
const ENTRY_BYTES: usize = 24;
/// Per instruction, beyond its [`ir::Inst`]: its operands' fields.
const FIELDS_BYTES: usize = 40;

/// What a vector's buffer takes.
fn buffer<T>(v: &Vec<T>) -> usize {
    v.capacity() * std::mem::size_of::<T>()
}

/// Roughly what a program built ([`ir::Program`]) takes of the heap.
pub(super) fn program_bytes(p: &ir::Program) -> usize {
    let block = |b: &ir::Block| {
        let phis: usize = b.phis.iter().map(|phi| buffer(&phi.args)).sum();
        let insts: usize =
            b.insts.iter().map(|i| FIELDS_BYTES + buffer(&i.machine.words) + buffer(&i.reads) + buffer(&i.writes)).sum();
        buffer(&b.preds) + buffer(&b.phis) + buffer(&b.insts) + phis + insts
    };
    buffer(&p.blocks) + p.blocks.iter().map(block).sum::<usize>() + buffer(&p.inputs)
}

/// Roughly what a structurisation takes of the heap: its node tables ([`NODE_BYTES`] per node)
/// and its results.
pub(super) fn structured_bytes(st: &Structured) -> usize {
    let guards: usize = st.guards.iter().map(|g| std::mem::size_of_val(&g[..])).sum();
    let entries = st.masks.len()
        + st.highs.len()
        + st.active.len()
        + st.phi_masks.values().map(|m| 1 + m.len()).sum::<usize>()
        + st.wide.len()
        + st.scc_some.len()
        + st.left.len()
        + st.revived.len()
        + st.leaks.len();
    st.bools.len() * NODE_BYTES + guards + entries * ENTRY_BYTES + (st.reach.len() + st.exits.len()) * 16
}

/// Roughly what tracked resources take of the heap.
pub(super) fn resources_bytes(res: &Resources) -> usize {
    use std::mem::size_of_val;
    size_of_val(&res.scalar[..])
        + size_of_val(&res.descriptors[..])
        + size_of_val(&res.root_indexed_views[..])
        + size_of_val(&res.params[..])
        + size_of_val(&res.lane_copied[..])
        + size_of_val(&res.bvh[..])
        + 256
}

#[cfg(test)]
mod tests {
    use super::{AGE, Analysis, CAP, Held, Key, Memo, Variant};
    use crate::ShaderError;
    use crate::structure;
    use std::time::{Duration, Instant};

    fn key(n: u8) -> Key {
        Key { container: [n; 32], wave32: true }
    }

    /// An analysis: of a small pixel program.
    fn made() -> Result<Analysis, ShaderError> {
        let container = pixel_container(&[0x7E00_0301, 0xBF81_0000]);
        super::super::analyse(&crate::dxbc::Container::parse(&container)?)
    }

    /// An analysis of a larger pixel program: 400 `v_mov_b32`.
    fn large() -> Result<Analysis, ShaderError> {
        let mut code = vec![0x7E00_0301; 400];
        code.push(0xBF81_0000);
        super::super::analyse(&crate::dxbc::Container::parse(&pixel_container(&code))?)
    }

    fn fail() -> Result<Analysis, ShaderError> {
        Err(ShaderError::Malformed("test"))
    }

    /// `take` and `hold` of `key` for `variant` on `memo` at `now`, the analysis kept if it is
    /// one: whether this translation's alone.
    fn hold(memo: &Memo, key: Key, variant: Variant, now: Instant) -> Held<'_> {
        memo.take(key, variant, now).hold(made, |_| true)
    }

    #[test]
    fn kept_from_the_normal_translation_until_the_variant_takes_it() {
        let memo = Memo::new(CAP, usize::MAX);
        let now = Instant::now();
        let normal = hold(&memo, key(1), Variant::Normal, now);
        assert!(matches!(normal, Held::Shared(_)));
        assert!(memo.holds(key(1)));
        drop(normal);
        assert!(memo.holds(key(1)));
        assert!(memo.counts().bytes_held > 0);
        let quad = hold(&memo, key(1), Variant::Quad, now);
        assert!(matches!(quad, Held::Owned(Ok(_))), "the variant, the last to take it, has it alone");
        assert!(!memo.holds(key(1)));
        let c = memo.counts();
        assert_eq!((c.hits, c.misses, c.dropped, c.held, c.bytes_held), (1, 1, 0, 0, 0));
        assert!(c.peak_bytes > 0);
    }

    #[test]
    fn a_variant_alone_keeps_nothing() {
        let memo = Memo::new(CAP, usize::MAX);
        let quad = hold(&memo, key(2), Variant::Quad, Instant::now());
        assert!(matches!(quad, Held::Owned(Ok(_))));
        assert!(!memo.holds(key(2)));
        assert_eq!(memo.counts().misses, 1);
    }

    #[test]
    fn host_wave_is_part_of_the_key() {
        let memo = Memo::new(CAP, usize::MAX);
        let now = Instant::now();
        let normal = memo.take(key(3), Variant::Normal, now);
        let other = Key { wave32: false, ..key(3) };
        let quad = memo.take(other, Variant::Quad, now);
        assert!(!std::sync::Arc::ptr_eq(&normal.made, &quad.made));
        assert_eq!(memo.counts().hits, 0);
    }

    #[test]
    fn what_is_not_kept_goes_at_once() {
        let memo = Memo::new(CAP, usize::MAX);
        let now = Instant::now();
        let other_stage = memo.take(key(4), Variant::Normal, now).hold(made, |_| false);
        assert!(matches!(other_stage, Held::Owned(Ok(_))));
        let failed = memo.take(key(5), Variant::Normal, now).hold(fail, |_| true);
        assert!(matches!(failed, Held::Owned(Err(_))));
        assert!(memo.lock().is_empty());
        assert_eq!(memo.counts().dropped, 0);
    }

    #[test]
    fn the_second_translation_takes_what_the_first_made() {
        let memo = Memo::new(CAP, usize::MAX);
        let now = Instant::now();
        let normal = memo.take(key(6), Variant::Normal, now);
        let quad = memo.take(key(6), Variant::Quad, now);
        assert!(std::sync::Arc::ptr_eq(&normal.made, &quad.made));
        let mut times = 0;
        let normal = normal.hold(
            || {
                times += 1;
                made()
            },
            |_| true,
        );
        // (the variant, while the normal translation still uses it: shared)
        let quad = quad.hold(
            || {
                times += 1;
                made()
            },
            |_| true,
        );
        assert_eq!(times, 1);
        assert!(matches!(quad, Held::Shared(_)));
        assert!(!memo.holds(key(6)));
        drop((normal, quad));
        assert!(memo.lock().is_empty());
    }

    #[test]
    fn old_entries_go_unless_in_use() {
        let memo = Memo::new(CAP, usize::MAX);
        let now = Instant::now();
        drop(hold(&memo, key(7), Variant::Normal, now));
        let busy = hold(&memo, key(8), Variant::Normal, now);
        let later = now + AGE + Duration::from_secs(1);
        drop(memo.take(key(9), Variant::Quad, later));
        assert!(!memo.holds(key(7)));
        assert!(memo.holds(key(8)));
        assert_eq!(memo.counts().dropped, 1);
        drop(busy);
        // (as every translation begins, whether it takes the memo or not)
        memo.expire(later + AGE);
        assert!(!memo.holds(key(8)));
        assert_eq!((memo.counts().held, memo.counts().dropped), (0, 2));
    }

    #[test]
    fn entries_in_use_count_against_neither_cap() {
        let memo = Memo::new(CAP, usize::MAX);
        let now = Instant::now();
        let busy: Vec<_> = (0..2 * CAP as u8).map(|n| hold(&memo, key(140 + n), Variant::Normal, now)).collect();
        for n in 0..CAP as u8 {
            drop(hold(&memo, key(120 + n), Variant::Normal, now));
        }
        assert_eq!((memo.counts().held, memo.counts().dropped), (3 * CAP, 0));
        // as they finish, the least recently used go
        drop(busy);
        assert_eq!((memo.counts().held, memo.counts().dropped), (CAP, 2 * CAP as u64));
        assert!((0..CAP as u8).all(|n| !memo.holds(key(120 + n))));
    }

    #[test]
    fn one_past_the_bytes_on_its_own_goes_first() {
        let one = made().unwrap().bytes();
        let big = large().unwrap().bytes();
        assert!(big > 3 * one);
        let memo = Memo::new(CAP, 2 * one + one / 2);
        let now = Instant::now();
        drop(hold(&memo, key(50), Variant::Normal, now));
        drop(hold(&memo, key(51), Variant::Normal, now + Duration::from_millis(1)));
        drop(memo.take(key(52), Variant::Normal, now + Duration::from_millis(2)).hold(large, |_| true));
        assert!(memo.holds(key(50)) && memo.holds(key(51)) && !memo.holds(key(52)));
        assert_eq!(memo.counts().dropped, 1);
    }

    #[test]
    fn least_recently_used_go_past_the_count() {
        let memo = Memo::new(CAP, usize::MAX);
        let now = Instant::now();
        for n in 0..=CAP as u8 {
            drop(hold(&memo, key(100 + n), Variant::Normal, now + Duration::from_millis(u64::from(n))));
        }
        assert!(!memo.holds(key(100)));
        assert!((1..=CAP as u8).all(|n| memo.holds(key(100 + n))));
        assert_eq!(memo.counts().held, CAP);
        assert_eq!(memo.counts().dropped, 1);
        memo.clear();
        assert!(!memo.holds(key(101)));
        assert_eq!(memo.counts().bytes_held, 0);
    }

    #[test]
    fn only_a_kept_entry_makes_room() {
        let memo = Memo::new(CAP, usize::MAX);
        let now = Instant::now();
        for n in 0..CAP as u8 {
            drop(hold(&memo, key(60 + n), Variant::Normal, now + Duration::from_millis(u64::from(n))));
        }
        let later = now + Duration::from_secs(1);
        // (another stage's, found out once its analysis is made: nothing goes for it)
        let taken = memo.take(key(80), Variant::Normal, later);
        assert_eq!((memo.counts().held, memo.counts().dropped), (CAP, 0));
        drop(taken.hold(made, |_| false));
        assert_eq!((memo.counts().held, memo.counts().dropped), (CAP, 0));
        // a pixel program's: the least recently used goes
        drop(hold(&memo, key(81), Variant::Normal, later));
        assert!(!memo.holds(key(60)) && memo.holds(key(81)));
        assert_eq!((memo.counts().held, memo.counts().dropped), (CAP, 1));
    }

    #[test]
    fn least_recently_used_go_past_the_bytes() {
        let one = made().unwrap().bytes();
        // room for two
        let memo = Memo::new(CAP, 2 * one + one / 2);
        let now = Instant::now();
        for n in 0..3 {
            drop(hold(&memo, key(40 + n), Variant::Normal, now + Duration::from_millis(u64::from(n))));
        }
        assert!(!memo.holds(key(40)));
        assert!(memo.holds(key(41)) && memo.holds(key(42)));
        let c = memo.counts();
        assert_eq!((c.held, c.bytes_held, c.dropped), (2, 2 * one, 1));
        assert_eq!(c.peak_bytes, 2 * one);
        // one larger than the cap is not kept past its translation
        let memo = Memo::new(CAP, one / 2);
        drop(hold(&memo, key(43), Variant::Normal, now));
        assert!(!memo.holds(key(43)));
        assert_eq!(memo.counts().dropped, 1);
    }

    #[test]
    fn non_pixel_containers_do_not_take_the_memo() {
        // (a compute program's container: the DXIL part says so)
        let mut container = pixel_container(&[0xBF81_0000]);
        container[44..48].copy_from_slice(&0x5_0066_u32.to_le_bytes());
        let c = crate::dxbc::Container::parse(&container).unwrap();
        let taken = super::take(&c, Variant::Normal, true);
        assert!(taken.memo.is_none());
    }

    /// The vertex form of a mesh program (`Variant::Vertex`) never goes on with what a
    /// normal translation made: not from the process's memo for any container (a pixel
    /// program's included, which alone is kept), and not from an entry a normal translation
    /// of the same container holds or left.
    #[test]
    fn the_vertex_variant_takes_no_normal_analysis() {
        let container = pixel_container(&[0x7E00_0305, 0xBF81_0000]);
        let c = crate::dxbc::Container::parse(&container).unwrap();
        // (held by a normal translation, then kept for its variant)
        let normal = super::take(&c, Variant::Normal, true);
        assert!(normal.memo.is_some(), "the normal translation of a pixel program takes the memo");
        let vertex = super::take(&c, Variant::Vertex, true);
        assert!(vertex.memo.is_none());
        assert!(!std::sync::Arc::ptr_eq(&vertex.made, &normal.made));
        let held = normal.hold(|| Err(ShaderError::Malformed("made by the normal translation")), |_| true);
        let vertex = super::take(&c, Variant::Vertex, true);
        assert!(vertex.memo.is_none());
        // it makes its own, and what it makes is not the normal translation's
        let Held::Owned(own) = vertex.hold(|| Err(ShaderError::Malformed("made by the vertex form")), |_| true) else {
            panic!("the vertex form's analysis is its own");
        };
        assert!(matches!(own, Err(ShaderError::Malformed("made by the vertex form"))));
        drop(held);
        assert_ne!(Variant::Vertex.bit() & (Variant::Normal.bit() | Variant::Quad.bit()), Variant::Vertex.bit());
    }

    #[test]
    fn inside_without_live_quads_the_memo_is_not_taken() {
        let container = pixel_container(&[0x7E00_0305, 0xBF81_0000]);
        let c = crate::dxbc::Container::parse(&container).unwrap();
        let taken = structure::without_live_quads(|| super::take(&c, Variant::Normal, true));
        assert!(taken.memo.is_none());
    }

    /// A console container whose one program is a pixel program of `code` (wave32, one
    /// root-constants parameter, no inputs, no export patches), in the layouts `native.rs` reads.
    fn pixel_container(code: &[u32]) -> Vec<u8> {
        fn word(bytes: &mut [u8], at: usize, value: u32) {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn qword(bytes: &mut [u8], at: usize, value: u64) {
            bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        const RECORD: usize = 0x68;
        const STAGE_DATA: usize = RECORD + 0x54;
        // through the eight export patch slots (from 0x14c, 4 + 400 bytes each)
        const ROOT_LAYOUT: usize = STAGE_DATA + 0x14c + 8 * 404;
        const CODE: usize = ROOT_LAYOUT + 20;
        let mut payload = vec![0; CODE];
        qword(&mut payload, 0, 6);
        for slot in [0x08, 0x10, 0x18, 0x20, 0x28, 0x48, 0x60] {
            qword(&mut payload, slot, 0xDEAD_BEEF_DEAD_BEEF);
        }
        qword(&mut payload, 0x30, RECORD as u64);
        qword(&mut payload, RECORD, CODE as u64);
        qword(&mut payload, RECORD + 8, (code.len() * 4) as u64);
        word(&mut payload, RECORD + 0x14, 1 << 5); // wave32
        qword(&mut payload, RECORD + 0x28, ROOT_LAYOUT as u64);
        word(&mut payload, RECORD + 0x38, 1);
        word(&mut payload, RECORD + 0x50, 4);
        for mrt in 0..8 {
            word(&mut payload, STAGE_DATA + 0x14c + mrt * 404, u32::MAX);
        }
        word(&mut payload, ROOT_LAYOUT + 8, 4);
        payload.extend(code.iter().flat_map(|w| w.to_le_bytes()));
        let mut fssm = b"FSSM".to_vec();
        fssm.extend(0x101_u32.to_le_bytes());
        fssm.extend((payload.len() as u64).to_le_bytes());
        fssm.extend(payload);
        let mut compressed = vec![0; zlib_rs::compress_bound(fssm.len())];
        let (packed, status) = zlib_rs::compress_slice(&mut compressed, &fssm, Default::default());
        assert_eq!(status, zlib_rs::ReturnCode::Ok);
        const DXIL_PART: usize = 36;
        const PART_DATA: usize = DXIL_PART + 8;
        const XDAT: usize = PART_DATA + 24;
        const NATIVE_BLOB: usize = XDAT + 24;
        let mut container = vec![0; NATIVE_BLOB];
        container[..4].copy_from_slice(b"DXBC");
        word(&mut container, 20, 1);
        word(&mut container, 28, 1);
        word(&mut container, 32, DXIL_PART as u32);
        container[DXIL_PART..DXIL_PART + 4].copy_from_slice(b"DXIL");
        word(&mut container, PART_DATA, 0x66); // pixel, SM 6.6
        container[PART_DATA + 8..PART_DATA + 12].copy_from_slice(b"DXIL");
        word(&mut container, PART_DATA + 12, 0x106);
        container[XDAT..XDAT + 4].copy_from_slice(b"XDAT");
        word(&mut container, XDAT + 4, 1);
        word(&mut container, XDAT + 8, 0x24);
        word(&mut container, XDAT + 12, 0x0d);
        word(&mut container, XDAT + 16, (NATIVE_BLOB - PART_DATA) as u32);
        word(&mut container, XDAT + 20, (24 + packed.len()) as u32);
        container.extend(b"XBCH");
        container.extend(3_u32.to_le_bytes());
        container.extend((packed.len() as u64).to_le_bytes());
        container.extend((fssm.len() as u64).to_le_bytes());
        container.extend_from_slice(packed);
        let size = container.len().next_multiple_of(4);
        container.resize(size, 0);
        word(&mut container, 24, size as u32);
        word(&mut container, DXIL_PART + 4, (size - PART_DATA) as u32);
        word(&mut container, PART_DATA + 4, ((size - PART_DATA) / 4) as u32);
        container
    }

    type Translated = Result<super::super::HostShader, ShaderError>;

    fn normal(container: &[u8], reuse: bool) -> Translated {
        super::super::translate_as(container, Variant::Normal, reuse)
    }

    fn quad(container: &[u8], reuse: bool) -> Translated {
        super::super::lower::with_quad_mask(|| super::super::translate_as(container, Variant::Quad, reuse))
    }

    /// `LARP_SHADER_EXACT_HEAVY`: a program its list names is translated as with every
    /// phase-4 switch at its last level, and its rules say so (without the list reaching
    /// [`super::super::rules_for`] they would be none); with the list empty (the
    /// switch off), or for a program the list does not name, the translation and the rules
    /// are those of before.
    #[test]
    fn only_a_listed_program_takes_the_exact_passes() {
        use super::super::phase4::{EXACT_HEAVY_FOR_TEST, PHASE4_FOR_TEST, Phase4};
        use super::super::by_hash::{NO_RULES, rules_for};
        let last = Phase4 { edge_blocks: 2, guard_runs: 2, shift_opt: 2, addr_fuse: 1, legacy_mul: 1, licm: 1 };
        let levels = |p| PHASE4_FOR_TEST.with(|c| c.set(p));
        let list = |l| EXACT_HEAVY_FOR_TEST.with(|c| c.set(l));
        // `v_mul_legacy_f32 v0, v1, v1` (a product LEGACY_MUL makes plain), `exp mrt0 v0 x4 done vm`, `s_endpgm`
        let listed = pixel_container(&[0x7E02_0202, 0x0E00_0301, 0xF800_180F, 0x0000_0000, 0xBF81_0000]);
        // the same with `v_mul_legacy_f32 v0, v2, v2`
        let other = pixel_container(&[0x7E04_0202, 0x0E00_0502, 0xF800_180F, 0x0000_0000, 0xBF81_0000]);
        let hash = |c: &[u8]| super::super::by_hash::hash(&crate::dxbc::Container::parse(c).unwrap());
        let names: &'static [u64] = Box::leak(Box::new([hash(&listed)]));
        assert_ne!(hash(&listed), hash(&other));

        levels(Some(Phase4::default()));
        list(Some(&[]));
        let base = (normal(&listed, false).unwrap(), quad(&listed, false).unwrap(), normal(&other, false).unwrap());
        assert_eq!((rules_for(&listed), rules_for(&other)), (NO_RULES, NO_RULES));
        // (the passes need not change a program this small: `phase4`'s test on the title's
        // containers shows that they change the listed ones)
        levels(Some(last));
        let all = (normal(&listed, false).unwrap(), quad(&listed, false).unwrap());

        levels(Some(Phase4::default()));
        list(Some(names));
        assert_eq!((normal(&listed, false).unwrap(), quad(&listed, false).unwrap()), all, "listed: as with every switch at its last level");
        assert_eq!(normal(&other, false).unwrap(), base.2, "not listed: as before");
        assert_ne!(rules_for(&listed), NO_RULES, "a listed program's key holds its levels");
        assert_eq!(rules_for(&other), NO_RULES, "another's key is as before");
        // (through the memo of the stages before the lowering too)
        assert_eq!((normal(&listed, true).unwrap(), quad(&listed, true).unwrap()), all);

        levels(None);
        list(None);
    }

    #[test]
    fn a_pixel_program_is_kept_for_its_variant_and_translates_as_without() {
        // `v_mov_b32 v0, v1`, `s_endpgm`
        let container = pixel_container(&[0x7E00_0301, 0xBF81_0000]);
        let alone = (normal(&container, false), quad(&container, false));
        let c = crate::dxbc::Container::parse(&container).unwrap();
        let key = Key::of(&c, super::super::host_uses_wave32());
        let hits = super::MEMO.counts().hits;
        let n = normal(&container, true);
        assert!(super::MEMO.holds(key), "a pixel program's analysis is kept for its variant");
        let q = quad(&container, true);
        assert!(!super::MEMO.holds(key), "and dropped once the variant takes it");
        assert!(super::MEMO.counts().hits > hits);
        assert_eq!((n, q), alone);
        // the variant first: it finds nothing and keeps nothing
        let q = quad(&container, true);
        assert!(!super::MEMO.holds(key));
        let n = normal(&container, true);
        assert_eq!((n, q), alone);
        let c = super::MEMO.counts();
        assert!(c.hits + c.misses >= 4);
    }

    #[test]
    fn inside_without_live_quads_a_translation_makes_its_own() {
        // `v_mov_b32 v0, v3`, `s_endpgm`
        let container = pixel_container(&[0x7E00_0303, 0xBF81_0000]);
        let c = crate::dxbc::Container::parse(&container).unwrap();
        let key = Key::of(&c, super::super::host_uses_wave32());
        let alone = structure::without_live_quads(|| normal(&container, false));
        let n = structure::without_live_quads(|| normal(&container, true));
        assert!(!super::MEMO.holds(key));
        assert_eq!(n, alone);
    }

    #[test]
    fn two_threads_at_once_translate_as_without() {
        // `v_mov_b32 v0, v2`, `s_endpgm`
        let container = pixel_container(&[0x7E00_0302, 0xBF81_0000]);
        let alone = (normal(&container, false), quad(&container, false));
        for _ in 0..4 {
            let (n, q) = std::thread::scope(|s| {
                let n = s.spawn(|| normal(&container, true));
                let q = s.spawn(|| quad(&container, true));
                (n.join().unwrap(), q.join().unwrap())
            });
            assert_eq!(n, alone.0);
            assert_eq!(q, alone.1);
        }
    }
}
