//! Control-flow structurisation (decision 0003): the program as one lane
//! runs it, without EXEC.
//!
//! Lane masks (EXEC, compare and carry results, the SGPRs they are saved
//! in) become per-lane booleans ([`Bools`]). A branch on a wave-wide test of
//! a mask (`s_cbranch_execz`, `vccz`, SCC of a mask operation) becomes a
//! branch on the lane's own bit: compiled code only skips work that lanes
//! outside the mask would not change, or tests a value that is the same in
//! every lane, so either way each lane can decide alone. A path-sensitive
//! pass then proves, for each vector instruction, that EXEC holds in every
//! lane that reaches it; what it cannot prove stays as the instruction's
//! guard, a per-lane `if` around it.
//!
//! The control-flow graph keeps its shape and must be reducible (DXIL's
//! only requirement). Helper lanes of a pixel shader count as live: on PC
//! their side effects are dropped too, and what they compute is only read
//! through derivatives and quad reads.
//!
//! A pixel program's kill is the exception to "each lane can decide alone"
//! ([`live_quad_sources`]): the console clears the killed lanes from its live
//! mask, leaves when no lane of the wave is live, and otherwise goes on in
//! whole-quad mode (`s_wqm` of the live mask into EXEC), so a killed lane of a
//! quad that still has a live lane runs on and its quad reads its values. The
//! lane's condition for leaving is that no lane of its quad is live
//! ([`Atom::QuadLive`]), not that its own bit is clear.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use crate::ShaderError;
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, VCC, Value};

/// A per-lane boolean: a node of [`Bools`]. Equal functions are equal nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bool(u32);

impl Bool {
    pub const FALSE: Bool = Bool(0);
    pub const TRUE: Bool = Bool(1);
}

/// What a variable of [`Bools`] stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Atom {
    /// The lane's bit of the compare or carry result in this VALU-written
    /// value, before EXEC masking.
    Lane(Value),
    /// An SCC value, the same in every lane.
    Uniform(Value),
    /// A lane mask joined at a block entry, by its low dword's phi.
    Phi(Value),
    /// `s_wqm` result: some lane of the quad is in the source mask.
    Quad(Value),
    /// Some lane of the quad has its bit of this mask value set: a pixel program's live
    /// mask after a kill, which `s_wqm` widens into EXEC ([`live_quad_sources`]). The
    /// branch that leaves where SCC of the kill says no lane is live is taken by the
    /// lanes of the quads without a live lane.
    QuadLive(Value),
    /// A mask the pass cannot see into (loaded, built from scalars, an
    /// EXEC write it does not follow): the lane's bit of the register pair
    /// as it is read where the mask is used, (low dword, high dword); in
    /// wave32 both are the one dword. Lanes 32-63 take theirs from the high
    /// dword, whichever instruction wrote it: the halves of a mask moved
    /// apart (two `s_mov_b32`, a parked pair restored as two scalars) are
    /// still the pair the use reads.
    Opaque(Value, Value),
    /// A constant mask other than all lanes or none.
    Constant(u64),
}

impl Atom {
    /// The values the atom's lane bit is read from: one, both dwords of an
    /// opaque mask, none for a constant.
    pub fn values(self) -> impl Iterator<Item = Value> {
        let (a, b) = match self {
            Atom::Lane(v) | Atom::Uniform(v) | Atom::Phi(v) | Atom::Quad(v) | Atom::QuadLive(v) => (Some(v), None),
            Atom::Opaque(lo, hi) => (Some(lo), (hi != lo).then_some(hi)),
            Atom::Constant(_) => (None, None),
        };
        a.into_iter().chain(b)
    }
}

/// Reduced ordered binary decision diagrams over [`Atom`]s.
#[derive(Debug, Clone)]
pub struct Bools {
    /// (variable, low, high); nodes 0 and 1 are the constants.
    nodes: Vec<(u32, Bool, Bool)>,
    unique: Map<(u32, Bool, Bool), Bool>,
    memo: Map<(Bool, Bool, Bool), Bool>,
    atoms: Vec<Atom>,
    /// Reverse-postorder index of the block that defines each atom.
    born: Vec<usize>,
    ids: Map<Atom, u32>,
    overflow: bool,
}

/// The tables below have small integer keys; SipHash dominated run time.
type Map<K, V> = HashMap<K, V, BuildHasherDefault<Fx>>;
type Set<K> = HashSet<K, BuildHasherDefault<Fx>>;

/// FxHash's multiply-rotate step.
#[derive(Default)]
struct Fx(u64);

impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

const TERMINAL: u32 = u32::MAX;
const MAX_NODES: usize = 1 << 21;
/// Case splits [`Bools::meet`] makes before it gives up.
const MAX_MEET: usize = 1 << 16;
/// Conditions [`Meets`] keeps; past that, they are searched anew.
const MAX_MEETS: usize = 1 << 18;

/// What [`Bools::meet`] found out about one [`Bools`], for its later calls:
/// the conditions no lane satisfies.
///
/// A set of conditions (each a sorted list of codes, as `Bools::meet_in` makes them),
/// kept in one list instead of one allocation each, and found by a hash of the codes
/// computed once per condition.
#[derive(Debug, Default)]
pub struct Meets {
    /// The codes of the conditions kept, one after another.
    codes: Vec<u32>,
    /// Per condition kept: where its codes start and end in `codes`, and the condition
    /// kept before it with the same hash ([`NO_MEET`] if none).
    kept: Vec<(usize, usize, u32)>,
    /// The condition kept last per hash ([`codes_hash`]).
    last: HashMap<u64, u32, BuildHasherDefault<Hashed>>,
    /// The search's work list, kept for the next search.
    work: Vec<u32>,
}

const NO_MEET: u32 = u32::MAX;

impl Meets {
    /// Whether the condition `codes`, whose hash is `hash`, is kept.
    fn has(&self, hash: u64, codes: &[u32]) -> bool {
        let mut at = self.last.get(&hash).copied().unwrap_or(NO_MEET);
        while at != NO_MEET {
            let (start, end, before) = self.kept[at as usize];
            if self.codes[start..end] == *codes {
                return true;
            }
            at = before;
        }
        false
    }

    /// Keeps the condition `codes`, whose hash is `hash`; as a set, once however often
    /// it is added.
    fn add(&mut self, hash: u64, codes: &[u32]) {
        if self.has(hash, codes) {
            return;
        }
        let start = self.codes.len();
        self.codes.extend_from_slice(codes);
        let before = self
            .last
            .insert(hash, self.kept.len() as u32)
            .unwrap_or(NO_MEET);
        self.kept.push((start, self.codes.len(), before));
    }

    /// The number of conditions kept.
    fn len(&self) -> usize {
        self.kept.len()
    }

    fn clear(&mut self) {
        self.codes.clear();
        self.kept.clear();
        self.last.clear();
    }
}

/// The hash of a condition's codes for [`Meets`] (a function of its own: [`Fx`] stays as
/// it is for the other tables), mixed so that its low bits (the bucket) and its top bits
/// (the tag) both depend on every code.
fn codes_hash(codes: &[u32]) -> u64 {
    let mut h = codes.len() as u64;
    for pair in codes.chunks(2) {
        let word = u64::from(pair[0]) | pair.get(1).map_or(0, |&c| u64::from(c) << 32);
        h = (h.rotate_left(23) ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    // MurmurHash3's finalizer
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    h ^ h >> 33
}

/// The hasher of tables keyed by a hash already computed ([`codes_hash`]): the key itself.
#[derive(Default)]
struct Hashed(u64);

impl Hasher for Hashed {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

/// Conditions past which [`SCRATCH`] is dropped after a call rather than emptied: its
/// memory is not held on to, and emptying it stays cheap.
const SCRATCH_KEPT: usize = 1 << 12;

thread_local! {
    /// The [`Meets`] of [`Bools::meet`] on this thread, kept between calls for its
    /// allocations. Each call empties it first: the search starts from none, as with a
    /// fresh one.
    static SCRATCH: std::cell::RefCell<Meets> = std::cell::RefCell::new(Meets::default());
}

impl Bools {
    fn new() -> Self {
        Bools {
            nodes: vec![
                (TERMINAL, Bool::FALSE, Bool::FALSE),
                (TERMINAL, Bool::TRUE, Bool::TRUE),
            ],
            unique: Map::default(),
            memo: Map::default(),
            atoms: Vec::new(),
            born: Vec::new(),
            ids: Map::default(),
            overflow: false,
        }
    }

    /// Empties the table into what [`Self::new`] makes, keeping its allocations: the next
    /// round's table grows into memory the process already has, where a new one is mapped
    /// and zeroed afresh at each size it grows through. Nothing reads a table's capacity or
    /// the order of its maps, so the next round makes the same nodes as on a new table.
    fn clear(&mut self) {
        // (every field by name: one added later is a compile error here, not a value carried
        // over from the round before)
        let Bools {
            nodes,
            unique,
            memo,
            atoms,
            born,
            ids,
            overflow,
        } = self;
        nodes.truncate(2); // the two constants
        unique.clear();
        memo.clear();
        atoms.clear();
        born.clear();
        ids.clear();
        *overflow = false;
    }

    /// Gives back the room a table emptied by [`Self::clear`] kept from a larger round
    /// before: the maps go down to the fewest buckets that hold their entries (what growing
    /// in this round alone leaves them; then this changes nothing), a list longer than
    /// twice its length down to its length. The table is the result's from here on (held
    /// through the lowering, cloned, and measured by its length where it is kept). As
    /// [`Self::clear`], this changes no node and no answer: only capacities.
    fn trim(&mut self) {
        fn list<T>(v: &mut Vec<T>) {
            if v.capacity() > 2 * v.len().max(4) {
                v.shrink_to_fit();
            }
        }
        let Bools {
            nodes,
            unique,
            memo: _,
            atoms,
            born,
            ids,
            overflow: _,
        } = self;
        list(nodes);
        unique.shrink_to_fit();
        list(atoms);
        list(born);
        ids.shrink_to_fit();
    }

    /// An empty table that has a variable for each atom of `self`, a later atom nearer
    /// the root (here, it is the other way round).
    fn reversed(&self) -> Self {
        let mut b = Bools::new();
        b.atoms = self.atoms.iter().rev().copied().collect();
        b.born = self.born.iter().rev().copied().collect();
        b.ids = b.atoms.iter().enumerate().map(|(v, &a)| (a, v as u32)).collect();
        b
    }

    /// A table with the nodes and variables of `self`, without its memo of results.
    fn same_nodes(&self) -> Self {
        Bools {
            nodes: self.nodes.clone(),
            unique: self.unique.clone(),
            memo: Map::default(),
            atoms: self.atoms.clone(),
            born: self.born.clone(),
            ids: self.ids.clone(),
            overflow: self.overflow,
        }
    }

    /// `x`, a node of `other`, as a node here: its Shannon expansion rebuilt in this
    /// table's order, so the same function. `memo` holds the nodes of `other` this
    /// made before. Every atom of `other` has a variable here.
    fn import(&mut self, other: &Bools, x: Bool, memo: &mut Map<Bool, Bool>) -> Bool {
        if x == Bool::TRUE || x == Bool::FALSE {
            return x;
        }
        if let Some(&r) = memo.get(&x) {
            return r;
        }
        let (v, lo, hi) = other.nodes[x.0 as usize];
        let lo = self.import(other, lo, memo);
        let hi = self.import(other, hi, memo);
        let var = self.ids[&other.atoms[v as usize]];
        let var = self.mk(var, Bool::FALSE, Bool::TRUE);
        let r = self.ite(var, hi, lo);
        memo.insert(x, r);
        r
    }

    /// The atom tested at the top of `b` and the results when it is false
    /// and true; `None` for the constants.
    pub fn node(&self, b: Bool) -> Option<(Atom, Bool, Bool)> {
        let (v, lo, hi) = self.nodes[b.0 as usize];
        (v != TERMINAL).then(|| (self.atoms[v as usize], lo, hi))
    }

    /// The atoms `b` depends on, in variable order.
    pub fn support(&self, b: Bool) -> Vec<Atom> {
        let mut vars = self.vars(b);
        vars.sort_unstable();
        vars.into_iter().map(|v| self.atoms[v as usize]).collect()
    }

    /// The variables `b` depends on, in the order a depth-first walk meets them.
    fn vars(&self, b: Bool) -> Vec<u32> {
        let (mut seen, mut has) = (Set::default(), Set::default());
        let (mut vars, mut stack) = (Vec::new(), vec![b]);
        while let Some(b) = stack.pop() {
            let (v, lo, hi) = self.nodes[b.0 as usize];
            if v == TERMINAL || !seen.insert(b) {
                continue;
            }
            if has.insert(v) {
                vars.push(v);
            }
            stack.extend([lo, hi]);
        }
        vars
    }

    fn atom(&mut self, atom: Atom, born: usize) -> Bool {
        let v = *self.ids.entry(atom).or_insert_with(|| {
            self.atoms.push(atom);
            self.born.push(born);
            (self.atoms.len() - 1) as u32
        });
        self.mk(v, Bool::FALSE, Bool::TRUE)
    }

    fn mk(&mut self, v: u32, lo: Bool, hi: Bool) -> Bool {
        if lo == hi {
            return lo;
        }
        let full = self.len() >= MAX_NODES;
        // (the key is hashed once, and a node in the table is found in one search; std's
        // entry still reserves room for a new one and searches again to place it)
        match self.unique.entry((v, lo, hi)) {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(e) => {
                if full {
                    // The caller fails once it sees `overflow`.
                    self.overflow = true;
                    return Bool::FALSE;
                }
                let b = Bool(self.nodes.len() as u32);
                self.nodes.push((v, lo, hi));
                e.insert(b);
                b
            }
        }
    }

    /// Cofactors of `b` for `v`, which is `b`'s top variable or above it.
    fn split(&self, b: Bool, v: u32) -> (Bool, Bool) {
        match self.nodes[b.0 as usize] {
            (bv, lo, hi) if bv == v => (lo, hi),
            _ => (b, b),
        }
    }

    fn ite(&mut self, f: Bool, g: Bool, h: Bool) -> Bool {
        if f == Bool::TRUE || g == h {
            return g;
        }
        if f == Bool::FALSE {
            return h;
        }
        if (g, h) == (Bool::TRUE, Bool::FALSE) {
            return f;
        }
        if let Some(&r) = self.memo.get(&(f, g, h)) {
            return r;
        }
        let top = |b: Bool| self.nodes[b.0 as usize].0;
        let v = top(f).min(top(g)).min(top(h));
        let ((f0, f1), (g0, g1), (h0, h1)) = (self.split(f, v), self.split(g, v), self.split(h, v));
        let lo = self.ite(f0, g0, h0);
        let hi = self.ite(f1, g1, h1);
        let r = self.mk(v, lo, hi);
        self.memo.insert((f, g, h), r);
        r
    }

    pub(crate) fn and(&mut self, a: Bool, b: Bool) -> Bool {
        self.ite(a, b, Bool::FALSE)
    }

    pub(crate) fn or(&mut self, a: Bool, b: Bool) -> Bool {
        self.ite(a, Bool::TRUE, b)
    }

    pub(crate) fn not(&mut self, a: Bool) -> Bool {
        self.ite(a, Bool::FALSE, Bool::TRUE)
    }

    pub(crate) fn xor(&mut self, a: Bool, b: Bool) -> Bool {
        let nb = self.not(b);
        self.ite(a, nb, b)
    }

    /// Whether some lane can satisfy every `(b, holds)` of `all` at once:
    /// `b` where `holds`, its negation where not. Yes when the search grows
    /// too large to finish.
    pub fn meet(&self, all: &[(Bool, bool)]) -> bool {
        SCRATCH.with(|scratch| match scratch.try_borrow_mut() {
            Ok(mut seen) => {
                seen.clear();
                let found = self.meet_seen(all, &mut seen);
                if seen.len() > SCRATCH_KEPT {
                    *seen = Meets::default();
                } else {
                    seen.clear();
                }
                found
            }
            Err(_) => self.meet_seen(all, &mut Meets::default()),
        })
    }

    /// [`Self::meet`], which looks up in `seen` what earlier calls on these
    /// `Bools` found out and adds what it finds. Where `meet` answers that no
    /// lane satisfies them, so does this; it can also answer so where `meet`
    /// gives up.
    pub fn meet_seen(&self, all: &[(Bool, bool)], seen: &mut Meets) -> bool {
        self.meet_within(all, MAX_MEET, seen)
    }

    /// [`Self::meet_seen`] with `budget` case splits.
    fn meet_within(&self, all: &[(Bool, bool)], mut budget: usize, seen: &mut Meets) -> bool {
        let mut work = std::mem::take(&mut seen.work);
        work.clear();
        work.extend(all.iter().map(|&(b, holds)| b.0 << 1 | u32::from(holds)));
        let found = self.meet_in(0, &mut work, &mut budget, seen);
        seen.work = work;
        found
    }

    /// The search of [`Self::meet`] for the conditions `work[at..]` (a node
    /// doubled, plus one where it must hold), which it takes off `work`.
    ///
    /// The search is a case split on the top variable, and the cofactors of
    /// a few large functions come down to the same conditions over and over
    /// (a block's reach under a mask and under its negation share most of
    /// their nodes), so splitting each anew is exponential where the
    /// distinct conditions are few. `seen` keeps the conditions that no lane
    /// satisfies, and meeting one of them again costs nothing: the budget
    /// counts the splits this search makes, and it gives up only when the
    /// distinct conditions are that many. A search that splitting everything
    /// anew gives up for the paths through one large condition (a block's
    /// reach beside two small masks that exclude each other) finishes; and
    /// where splitting anew finds that no lane satisfies the conditions,
    /// this one finds the same.
    fn meet_in(
        &self,
        at: usize,
        work: &mut Vec<u32>,
        budget: &mut usize,
        seen: &mut Meets,
    ) -> bool {
        // Constants either fail or say nothing.
        let mut kept = at;
        for i in at..work.len() {
            let (b, holds) = (work[i] >> 1, work[i] & 1 != 0);
            if b > Bool::TRUE.0 {
                work[kept] = work[i];
                kept += 1;
            } else if (b == Bool::TRUE.0) != holds {
                work.truncate(at);
                return false;
            }
        }
        work.truncate(kept);
        if kept == at || *budget == 0 {
            work.truncate(at);
            return true;
        }
        // As a set: neither order nor repeats change the search.
        work[at..].sort_unstable();
        let mut end = at + 1;
        for i in at + 1..kept {
            if work[i] != work[end - 1] {
                work[end] = work[i];
                end += 1;
            }
        }
        work.truncate(end);
        // (hashed once: `work[at..end]` is as it is now when it is kept below)
        let hash = codes_hash(&work[at..]);
        if seen.has(hash, &work[at..]) {
            work.truncate(at);
            return false;
        }
        *budget -= 1;
        let top = |code: u32| self.nodes[(code >> 1) as usize].0;
        let v = work[at..].iter().map(|&c| top(c)).min().expect("not empty");
        let mut found = false;
        for value in [false, true] {
            for i in at..end {
                let (lo, hi) = self.split(Bool(work[i] >> 1), v);
                work.push((if value { hi } else { lo }).0 << 1 | work[i] & 1);
            }
            if self.meet_in(end, work, budget, seen) {
                found = true;
                break;
            }
        }
        if !found && seen.len() < MAX_MEETS {
            seen.add(hash, &work[at..end]);
        }
        work.truncate(at);
        found
    }

    pub(crate) fn implies(&mut self, a: Bool, b: Bool) -> bool {
        let nb = self.not(b);
        self.and(a, nb) == Bool::FALSE
    }

    /// `b` with every atom born at reverse-postorder index `from` or later
    /// existentially quantified: what still holds once those are redefined.
    fn forget(&mut self, b: Bool, from: usize, memo: &mut Map<Bool, Bool>) -> Bool {
        let (v, lo, hi) = self.nodes[b.0 as usize];
        if v == TERMINAL {
            return b;
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let lo = self.forget(lo, from, memo);
        let hi = self.forget(hi, from, memo);
        let r = if self.born[v as usize] >= from {
            self.or(lo, hi)
        } else {
            self.mk(v, lo, hi)
        };
        memo.insert(b, r);
        r
    }

    fn restrict(&mut self, b: Bool, v: u32, value: bool, memo: &mut Map<Bool, Bool>) -> Bool {
        let (bv, lo, hi) = self.nodes[b.0 as usize];
        if bv == TERMINAL || bv > v {
            return b;
        }
        if bv == v {
            return if value { hi } else { lo };
        }
        if let Some(&r) = memo.get(&b) {
            return r;
        }
        let l = self.restrict(lo, v, value, memo);
        let h = self.restrict(hi, v, value, memo);
        let r = self.mk(bv, l, h);
        memo.insert(b, r);
        r
    }

    /// Whether more nodes were asked for than the table holds: every result since is wrong.
    pub(crate) fn overflowed(&self) -> bool {
        self.overflow
    }

    /// The number of nodes in the table, the two constants included.
    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    /// The variable of `atom` as a boolean, if any function so far depends on it.
    pub(crate) fn var(&mut self, atom: Atom) -> Option<Bool> {
        let v = *self.ids.get(&atom)?;
        Some(self.mk(v, Bool::FALSE, Bool::TRUE))
    }

    /// `b` with the variable `var` (a [`Self::var`]) replaced by the function `f`.
    pub(crate) fn compose(&mut self, b: Bool, var: Bool, f: Bool) -> Bool {
        let v = self.nodes[var.0 as usize].0;
        if v == TERMINAL {
            return b;
        }
        let hi = self.restrict(b, v, true, &mut Map::default());
        let lo = self.restrict(b, v, false, &mut Map::default());
        self.ite(f, hi, lo)
    }

    /// `b` with every atom born at a reverse-postorder index for which `gone` holds
    /// existentially quantified: what still holds for some value of those atoms.
    pub(crate) fn forget_where(&mut self, b: Bool, gone: &dyn Fn(usize) -> bool) -> Bool {
        fn go(s: &mut Bools, b: Bool, gone: &dyn Fn(usize) -> bool, memo: &mut Map<Bool, Bool>) -> Bool {
            let (v, lo, hi) = s.nodes[b.0 as usize];
            if v == TERMINAL {
                return b;
            }
            if let Some(&r) = memo.get(&b) {
                return r;
            }
            let lo = go(s, lo, gone, memo);
            let hi = go(s, hi, gone, memo);
            let r = if gone(s.born[v as usize]) { s.or(lo, hi) } else { s.mk(v, lo, hi) };
            memo.insert(b, r);
            r
        }
        go(self, b, gone, &mut Map::default())
    }

    /// `b` with each atom that `known` decides replaced by its value.
    fn given(&mut self, mut b: Bool, known: Bool) -> Bool {
        for v in self.vars(b) {
            let x = self.mk(v, Bool::FALSE, Bool::TRUE);
            let nx = self.not(x);
            if self.implies(known, x) {
                b = self.restrict(b, v, true, &mut Map::default());
            } else if self.implies(known, nx) {
                b = self.restrict(b, v, false, &mut Map::default());
            }
        }
        b
    }
}

/// The lane booleans of a [`Bools`] in the opposite variable order, the latest atom at
/// the root: the form they are lowered to code from.
///
/// The structurisation creates a branch's condition after the conditions it is nested
/// in, and its table puts a later atom further from the root. A nested guard (its
/// parent's and one atom more) then tests that atom at the bottom of every path: it
/// shares no node with its parent's guard, and code made node by node repeats the whole
/// parent for each nested guard and each test of one. In this order the nested guard is
/// a node on the new atom whose other branch is the parent's guard itself, and its code
/// is the parent's and one instruction. A reduced ordered decision diagram is the
/// function under any variable order, so a guard imported here holds in the same lanes
/// (in diagnostics builds, [`Self::import`] imports each result back and checks that it
/// is the node it came from).
pub(crate) struct Reordered {
    b: Bools,
    /// The nodes of the structurisation's table imported so far, and theirs here.
    from: Map<Bool, Bool>,
    /// Diagnostics builds: a table with the structurisation's nodes, and the nodes of
    /// this one imported back into it.
    back: Option<(Bools, Map<Bool, Bool>)>,
}

impl Reordered {
    /// An empty table over the atoms of `of`.
    pub(crate) fn new(of: &Bools) -> Self {
        Reordered {
            b: of.reversed(),
            from: Map::default(),
            back: None,
        }
    }

    /// `x`, a node of `of` (the table this was made for), as a node here; `None` once
    /// this table is full.
    pub(crate) fn import(&mut self, of: &Bools, x: Bool) -> Option<Bool> {
        let r = self.b.import(of, x, &mut self.from);
        if self.b.overflowed() {
            return None;
        }
        if cfg!(feature = "diagnostics") {
            let (back, memo) = self.back.get_or_insert_with(|| (of.same_nodes(), Map::default()));
            let again = back.import(&self.b, r, memo);
            // (a copy too full to finish proves nothing either way)
            assert!(
                back.overflowed() || again == x,
                "a lane boolean reordered for lowering is another function"
            );
        }
        Some(r)
    }

    /// [`Bools::node`] of a node of this table.
    pub(crate) fn node(&self, b: Bool) -> Option<(Atom, Bool, Bool)> {
        self.b.node(b)
    }
}

/// How a lane leaves a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneExit {
    Jump(usize),
    /// To `taken` in lanes where `when` holds. A condition over
    /// [`Atom::Uniform`]s only is a uniform branch.
    Branch {
        when: Bool,
        taken: usize,
        not_taken: usize,
    },
    End,
    Indirect,
}

/// A [`Program`] as one lane runs it: same blocks, per-lane branches.
#[derive(Debug, Clone)]
pub struct Structured {
    pub bools: Bools,
    /// Per block.
    pub exits: Vec<LaneExit>,
    /// Per block and instruction: the condition, beyond reaching it, under
    /// which a lane runs a vector instruction; `None` when reaching it is
    /// enough (lanes outside EXEC then never get there, so a VGPR write
    /// needs no old value). Always `None` for scalar instructions.
    pub guards: Vec<Vec<Option<Bool>>>,
    /// Per block: what holds in every lane that enters it (over forward
    /// edges; a loop header forgets what its loop redefines).
    pub reach: Vec<Bool>,
    /// The lane's bit of each lane-mask value, by its low dword's value.
    pub masks: HashMap<Value, Bool>,
    /// Exact Wave64 pairs for checking masks at their uses.
    paired_masks: Map<Key, Bool>,
    /// Wave64 masks: low dword's value by the high dword's.
    pub highs: HashMap<Value, Value>,
    /// Masks (low dwords) set only in lanes whose EXEC bit is set where
    /// they are written: every such lane reaches the writing block, so a
    /// ballot there gives the mask as data. No split low dword, as in
    /// `masks`.
    pub active: HashSet<Value>,
    /// Incoming lane boolean per predecessor edge (in block predecessor order)
    /// for each [`Atom::Phi`] id.
    pub phi_masks: HashMap<Value, Vec<Bool>>,
    /// Blocks whose closing branch the whole wave takes together ([`structure_wide`]): its
    /// `when` is still the lane's own bit; the wave goes by all of them.
    pub wide: HashSet<usize>,
    /// Per block closed by a branch on a lane mask: whether the console takes it when some
    /// lane's `when` holds (`true`) or when every lane's does (`false`).
    pub wave_any: Vec<Option<bool>>,
    /// SCC values a mask operation sets when some lane's bit of its result is set, with that
    /// lane bit: as data such an SCC is "some lane of the wave has it".
    pub scc_some: HashMap<Value, Bool>,
    /// Per block closed by an `s_cbranch_execz` a stripped form left out
    /// ([`crate::ir::left`]): the lane's own condition for it (its EXEC bit is clear there).
    /// The console's wave takes the branch when that holds in every lane.
    pub left: HashMap<usize, Bool>,
    /// Instructions (block, index) inside the region of such a branch whose EXEC is not
    /// known to hold only lanes that were in EXEC at the branch: a wave the console takes
    /// past the region must be kept from them by more than their guard.
    pub revived: HashSet<(usize, usize)>,
    /// Such branches (by block) whose region may hand on an EXEC with lanes that were not
    /// in EXEC at the branch: after the region a wave the console took past it would have
    /// lanes it does not have on the console.
    pub leaks: HashSet<usize>,
}

impl Structured {
    pub(crate) fn mask_bits(&self, low: Value, high: Option<Value>) -> Option<Bool> {
        match high {
            Some(high) => self.paired_masks.get(&(low, high)),
            None => self.masks.get(&low),
        }
        .copied()
    }
}

/// The mask values an `s_wqm` reads (low and high dwords): a pixel program's live mask,
/// whose quads go on in whole-quad mode. SCC of the mask operation that writes such a value
/// (`s_andn2 live, live, exec`, the kill) is "some lane is live", and the branch on it that
/// leaves when none is ([`Atom::QuadLive`]) is not the lane's own bit's to take: past it
/// the console's EXEC is `wqm(live)`, which holds the killed lanes of every quad with a
/// live lane. The quad reads (`ds_swizzle` and DPP quad permutations, derivatives) after
/// it take those lanes' values.
pub fn live_quad_sources(program: &Program) -> HashSet<Value> {
    let mut sources = HashSet::new();
    for inst in program.blocks.iter().flat_map(|b| &b.insts) {
        if inst.name().starts_with("s_wqm_b") {
            sources.extend(inst.reads.iter().filter(|r| matches!(r.0, Reg::S(_))).map(|r| r.1));
        }
    }
    sources
}

thread_local! {
    /// Off inside [`without_live_quads`].
    static LIVE_QUADS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// `f` with a pixel program's killed lanes leaving at the kill on their own bit, as every
/// lane-mask branch is taken ([`Atom::QuadLive`] not made): for a program whose form with
/// them going on with their quad does not translate.
pub fn without_live_quads<T>(f: impl FnOnce() -> T) -> T {
    /// Puts the mode back as it was when dropped: also when `f` panics and a caller
    /// catches it, so the thread's later translations run in their own mode.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIVE_QUADS.set(self.0);
        }
    }
    let _restore = Restore(LIVE_QUADS.replace(false));
    f()
}

/// Whether this thread structurises with a pixel program's killed lanes going on with their
/// quad: yes but inside [`without_live_quads`].
pub(crate) fn live_quads() -> bool {
    LIVE_QUADS.get()
}

/// Builds the per-lane form of `program`.
pub fn structure(program: &Program) -> Result<Structured, ShaderError> {
    structure_wide(program, &HashSet::new())
}

/// [`structure`], with the branches that close the blocks of `wide` kept as the console has
/// them: one decision for the whole wave (`s_cbranch_execz` and `vccz`: taken when no lane's
/// bit is set; `execnz` and `vccnz`: when some lane's is; SCC of a mask operation likewise,
/// [`Structured::wave_any`]), which every lane follows. A lane
/// then learns nothing about its own bit from the way it went, so past such a branch EXEC
/// stays a guard on every vector instruction, as it is on the console. For a console wave
/// run as two host waves, which exchange that decision and can then meet (a group barrier)
/// inside the branch.
pub fn structure_wide(program: &Program, wide: &HashSet<usize>) -> Result<Structured, ShaderError> {
    let _zone = larp_tracy::zone!("shader: structurise");
    let mut l = Lanes::new(program)?;
    l.wide = wide.clone();
    loop {
        let execs = l.masks_in_order();
        let cond = l.paths()?;
        let (wrong, new_derived) = l.check_joins(&cond);
        if let Some(reason) = l.broken {
            return Err(ShaderError::Isa { offset: 0, reason });
        }
        if l.b.overflow {
            return Err(TOO_LARGE);
        }
        if wrong.is_empty() && new_derived.is_empty() {
            return l.finish(&execs, &cond);
        }
        l.unresolved.extend(wrong);
        l.derived_phis.extend(new_derived);
        l.reset();
    }
}

/// A lane mask by the values of its low and high dword (both the low one in
/// wave32).
type Key = (Value, Value);

struct Lanes<'a> {
    p: &'a Program,
    order: Vec<usize>,
    /// Reverse-postorder index per block.
    index: Vec<usize>,
    /// Per block, in predecessor order: (block, over its taken edge).
    incoming: Vec<Vec<(usize, bool)>>,
    /// Block and instruction index writing each value.
    defs: Map<Value, (usize, usize)>,
    /// Block and index of each phi value.
    phis: Map<Value, (usize, usize)>,
    /// Mask joins found wrong when resolved to a constant: atoms instead.
    unresolved: HashSet<Value>,
    /// Phi ids whose joins depend on EXEC or VALU results (including along
    /// back edges), carried across resets so their joins stay in `masks`.
    derived_phis: HashSet<Value>,
    b: Bools,
    /// Masks derived from EXEC and VALU results.
    masks: Map<Key, Bool>,
    /// Other values read as masks: constants, uniform selects, opaque ones.
    other: Map<Key, Bool>,
    /// Pairs read as masks that `mask` does not see: carry-ins, and pairs
    /// joins take over back edges.
    seen: Vec<Key>,
    /// For branches: SCC of a mask operation ("some lane is set") as the
    /// lane's own bit.
    scc_lane: Map<Value, Bool>,
    /// Joins resolved to a constant, to check once all edges are known.
    joins: Vec<Join>,
    /// [`Atom::Phi`] joins created in the current pass, resolved in
    /// `check_joins` and exported in `finish`.
    phi_joins: Vec<PhiJoin>,
    phi_join_ids: HashSet<Value>,
    /// Per block: what a lane knows on entry, over forward edges only.
    first: Vec<Bool>,
    /// Per block ending in a branch: when a lane takes it.
    when: Vec<Option<Bool>>,
    /// See [`Structured::active`].
    active: HashSet<Value>,
    /// See [`Structured::wide`].
    wide: HashSet<usize>,
    /// SCC values of [`Self::scc_lane`] that are set when EVERY lane's bit is (`s_cmp_eq` of
    /// two masks: "no lane differs"); the others are set when some lane's is.
    scc_every: HashSet<Value>,
    /// See [`Structured::wave_any`].
    wave_any: Vec<Option<bool>>,
    /// See [`Structured::left`].
    left: Vec<Option<Bool>>,
    /// [`live_quad_sources`]; empty inside [`without_live_quads`].
    quad_sources: HashSet<Value>,
    /// For branches: SCC of a kill ([`Atom::QuadLive`]), in place of [`Self::scc_lane`]'s.
    scc_quad: Map<Value, Bool>,
    /// [`Self::mask`]'s steps waiting for a mask (with their joins' arguments gone through),
    /// and their masks: kept between calls for their allocations.
    waiting: Vec<(Key, usize)>,
    open: Set<Key>,
    /// Why the program cannot be structured, found where the code before panicked or did
    /// not return: phi arguments out of step with the block's edges, a mask made of itself.
    broken: Option<&'static str>,
}

/// A mask join taken as `value` in every lane that reaches `block`: each
/// incoming mask held (or failed) on its edge.
struct Join {
    block: usize,
    /// The phi value naming the join.
    id: Value,
    value: bool,
    derived: bool,
    args: Vec<Key>,
}

/// A mask join represented as [`Atom::Phi`], whose incoming edge masks are
/// resolved once every block (including loop back edges) has been visited.
struct PhiJoin {
    block: usize,
    id: Value,
    derived: bool,
    args: Vec<Key>,
}

struct SopMasks {
    dst: Option<(Key, Bool)>,
    exec: Option<(Key, Bool)>,
    /// Some operand derives from EXEC or a VALU result.
    derived: bool,
    /// For branches: SCC ("result is not zero") per lane.
    scc: Option<Bool>,
}

const MAX_ROUNDS: usize = 256;

impl<'a> Lanes<'a> {
    fn new(p: &'a Program) -> Result<Self, ShaderError> {
        let blocks = &p.blocks;
        let order = crate::ir::reverse_postorder(blocks);
        let mut index = vec![usize::MAX; blocks.len()];
        for (i, &b) in order.iter().enumerate() {
            index[b] = i;
        }
        check_reducible(p, &order, &index)?;
        let mut incoming = vec![Vec::new(); blocks.len()];
        let (mut defs, mut phis) = (Map::default(), Map::default());
        for (b, block) in blocks.iter().enumerate() {
            for (k, s) in block.exit.successors().into_iter().enumerate() {
                incoming[s].push((b, k == 0));
            }
            for (i, phi) in block.phis.iter().enumerate() {
                phis.insert(phi.value, (b, i));
            }
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    defs.insert(v, (b, i));
                }
            }
        }
        Ok(Lanes {
            p,
            order,
            index,
            incoming,
            defs,
            phis,
            unresolved: HashSet::new(),
            derived_phis: HashSet::new(),
            b: Bools::new(),
            masks: Map::default(),
            other: Map::default(),
            seen: Vec::new(),
            scc_lane: Map::default(),
            joins: Vec::new(),
            phi_joins: Vec::new(),
            phi_join_ids: HashSet::new(),
            first: vec![Bool::FALSE; blocks.len()],
            when: vec![None; blocks.len()],
            active: HashSet::new(),
            wide: HashSet::new(),
            scc_every: HashSet::new(),
            wave_any: vec![None; blocks.len()],
            left: vec![None; blocks.len()],
            quad_sources: if live_quads() {
                live_quad_sources(p)
            } else {
                HashSet::new()
            },
            scc_quad: Map::default(),
            waiting: Vec::new(),
            open: Set::default(),
            broken: None,
        })
    }

    fn reset(&mut self) {
        self.b.clear();
        self.masks.clear();
        self.other.clear();
        self.seen.clear();
        self.scc_lane.clear();
        self.scc_quad.clear();
        self.scc_every.clear();
        self.wave_any.fill(None);
        self.joins.clear();
        self.phi_joins.clear();
        self.phi_join_ids.clear();
        self.first.fill(Bool::FALSE);
        self.when.fill(None);
        self.left.fill(None);
        self.active.clear();
    }

    /// Lane masks, branch conditions and forward-edge knowledge, block by
    /// block in reverse postorder; returns EXEC at each instruction reading it.
    fn masks_in_order(&mut self) -> Vec<Vec<Option<Bool>>> {
        let p = self.p;
        let input = |reg| p.inputs.iter().find(|i| i.0 == reg).map(|i| i.1);
        if let Some(lo) = input(Reg::S(EXEC)) {
            let hi = if p.wave64 {
                input(Reg::S(EXEC + 1)).unwrap_or(lo)
            } else {
                lo
            };
            self.masks.insert((lo, hi), Bool::TRUE);
            self.active.insert(lo);
        }
        let mut execs: Vec<Vec<Option<Bool>>> =
            p.blocks.iter().map(|b| vec![None; b.insts.len()]).collect();
        for n in 0..self.order.len() {
            let b = self.order[n];
            let mut c = if n == 0 { Bool::TRUE } else { Bool::FALSE };
            for k in 0..self.incoming[b].len() {
                let (q, taken) = self.incoming[b][k];
                if self.index[q] < n {
                    let e = self.edge(self.first[q], q, taken);
                    c = self.b.or(c, e);
                }
            }
            self.first[b] = c;
            // EXEC joined at the block's entry holds the lanes that arrive.
            for phi in &p.blocks[b].phis {
                if phi.reg == Reg::S(EXEC) {
                    self.active.insert(phi.value);
                }
            }
            // EXEC where known in this block (read or written so far).
            let mut now = None;
            for (i, inst) in p.blocks[b].insts.iter().enumerate() {
                if inst.read(Reg::S(EXEC)).is_some() {
                    let e = self.exec(inst);
                    execs[b][i] = Some(e);
                    now = Some(e);
                }
                self.step(inst, now);
                if let Some(k) = self.key(|r| inst.write(r), EXEC) {
                    now = self.masks.get(&k).or(self.other.get(&k)).copied();
                }
            }
            if let Exit::Branch { .. } = p.blocks[b].exit
                && let Some(last) = p.blocks[b].insts.last()
            {
                self.when[b] = Some(self.branch(last));
                self.wave_any[b] = self.wave_kind(last);
            }
            // A branch a stripped form left out: the block only goes on, and the lane's
            // condition for it is kept beside the path conditions (it narrows no edge).
            if let Exit::Jump(_) = p.blocks[b].exit
                && let Some(last) = p.blocks[b].insts.last()
                && last.name() == "s_cbranch_execz"
            {
                self.left[b] = Some(self.branch(last));
            }
        }
        execs
    }

    /// `c` narrowed by the branch at the end of `q` towards one successor.
    fn edge(&mut self, c: Bool, q: usize, taken: bool) -> Bool {
        if self.wide.contains(&q) {
            // the wave's decision: it says nothing about this lane's own bit
            return c;
        }
        match self.when[q] {
            Some(w) if taken => self.b.and(c, w),
            Some(w) => {
                let nw = self.b.not(w);
                self.b.and(c, nw)
            }
            None => c,
        }
    }

    /// Joins whose constant fails on some edge, and joins that need another
    /// pass because a later edge turned out to derive from EXEC or VALU.
    fn check_joins(&mut self, cond: &[Bool]) -> (Vec<Value>, Vec<Value>) {
        let mut wrong = Vec::new();
        let mut new_derived = Vec::new();
        let mut seen_derived = HashSet::new();
        let mut j = 0;
        let mut p = 0;
        // Checking an argument can resolve another join; it is checked too.
        while j < self.joins.len() || p < self.phi_joins.len() {
            while j < self.joins.len() {
                let (block, id, value, was_derived) = (
                    self.joins[j].block,
                    self.joins[j].id,
                    self.joins[j].value,
                    self.joins[j].derived,
                );
                let mut failed = false;
                for (n, a) in self.joins[j].args.clone().into_iter().enumerate() {
                    let (q, taken) = self.incoming[block][n];
                    let e = self.edge(cond[q], q, taken);
                    let (mut m, d) = self.mask(a);
                    if !was_derived
                        && d
                        && !self.derived_phis.contains(&id)
                        && seen_derived.insert(id)
                    {
                        new_derived.push(id);
                    }
                    if !value {
                        m = self.b.not(m);
                    }
                    if !failed && !self.b.implies(e, m) {
                        wrong.push(id);
                        failed = true;
                    }
                }
                j += 1;
            }
            while p < self.phi_joins.len() {
                let (id, was_derived) = (self.phi_joins[p].id, self.phi_joins[p].derived);
                for a in self.phi_joins[p].args.clone() {
                    let (_, d) = self.mask(a);
                    if !was_derived
                        && d
                        && !self.derived_phis.contains(&id)
                        && seen_derived.insert(id)
                    {
                        new_derived.push(id);
                    }
                }
                p += 1;
            }
        }
        (wrong, new_derived)
    }

    fn finish(
        mut self,
        execs: &[Vec<Option<Bool>>],
        cond: &[Bool],
    ) -> Result<Structured, ShaderError> {
        let phi_joins = std::mem::take(&mut self.phi_joins);
        let mut phi_masks = HashMap::with_capacity(phi_joins.len());
        // (per joined mask: its block, and what each edge brings where the edge is taken;
        // only where a stripped form left a branch out)
        let sites = crate::ir::left(self.p);
        let mut joined: Vec<(Value, usize, Vec<Bool>)> = Vec::new();
        for pj in phi_joins {
            let mut brought = Vec::new();
            let incoming: Vec<Bool> = pj
                .args
                .into_iter()
                .enumerate()
                .map(|(n, a)| {
                    let (q, taken) = self.incoming[pj.block][n];
                    let e = self.edge(cond[q], q, taken);
                    let m = self.mask(a).0;
                    if !sites.is_empty() {
                        brought.push(self.b.and(m, e));
                    }
                    self.b.given(m, e)
                })
                .collect();
            if !sites.is_empty() {
                joined.push((pj.id, pj.block, brought));
            }
            phi_masks.insert(pj.id, incoming);
        }
        let blocks = &self.p.blocks;
        let b = &mut self.b;
        // The guard per (EXEC, reach): every vector instruction between two EXEC writes asks
        // for the same one. Asking again would make only memo and unique-table hits (no node)
        // and get the same guard.
        let mut guard_of: Map<(Bool, Bool), Option<Bool>> = Map::default();
        let guards = blocks
            .iter()
            .enumerate()
            .map(|(n, block)| {
                block
                    .insts
                    .iter()
                    .zip(&execs[n])
                    .map(|(inst, exec)| match (exec, &inst.fields) {
                        (None, _)
                        | (_, Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. }) => {
                            None
                        }
                        (&Some(e), _) => *guard_of.entry((e, cond[n])).or_insert_with(|| {
                            if b.implies(cond[n], e) {
                                None
                            } else {
                                Some(b.given(e, cond[n]))
                            }
                        }),
                    })
                    .collect()
            })
            .collect();
        let exits = blocks
            .iter()
            .enumerate()
            .map(|(n, block)| match block.exit {
                Exit::Jump(t) => LaneExit::Jump(t),
                Exit::End => LaneExit::End,
                Exit::Indirect => LaneExit::Indirect,
                Exit::Branch { taken, not_taken } => LaneExit::Branch {
                    when: b.given(self.when[n].unwrap_or(Bool::FALSE), cond[n]),
                    taken,
                    not_taken,
                },
            })
            .collect();
        if self.b.overflow {
            return Err(TOO_LARGE);
        }
        // Exports go by low dword. A low dword read with two high dwords
        // (one rewritten alone) names no one mask: it is left out, so
        // lowering refuses what reads it instead of taking the other
        // pair's lanes 32-63. Not where the low dword holds a number: see
        // the shortcut in `mask`.
        let (mut high, mut split) = (Map::default(), HashSet::new());
        let keys = self.masks.keys().chain(self.other.keys());
        for &(lo, hi) in keys.chain(&self.seen) {
            if *high.entry(lo).or_insert(hi) != hi {
                split.insert(lo);
            }
        }
        self.masks.retain(|k, _| !split.contains(&k.0));
        self.active.retain(|lo| !split.contains(lo));
        let mut left = HashMap::new();
        let mut revived = HashSet::new();
        let mut leaks = HashSet::new();
        for site in &sites {
            let Some(gone) = self.left[site.block] else { continue };
            let stayed = self.b.not(gone);
            // Masks joined inside the region (the lanes still in a loop, the lanes of
            // either arm of a branch) hold only lanes that stayed if every edge brings
            // only such lanes, taking the same of the other joins: the largest set of
            // joins for which that holds, found by dropping the ones that fail.
            let mut tame: Vec<usize> =
                (0..joined.len()).filter(|&j| site.region[joined[j].1]).collect();
            let mut known;
            loop {
                known = Bool::TRUE;
                for &j in &tame {
                    let born = self.index[joined[j].1];
                    let phi = self.b.atom(Atom::Phi(joined[j].0), born);
                    let not = self.b.not(phi);
                    let within = self.b.or(not, stayed);
                    known = self.b.and(known, within);
                }
                let before = tame.len();
                tame.retain(|&j| {
                    joined[j].2.iter().all(|&m| {
                        let m = self.b.and(m, known);
                        self.b.implies(m, stayed)
                    })
                });
                if tame.len() == before {
                    break;
                }
            }
            for x in (0..blocks.len()).filter(|&x| site.region[x]) {
                for (i, e) in execs[x].iter().enumerate() {
                    let &Some(e) = e else { continue };
                    let e = self.b.and(e, cond[x]);
                    let e = self.b.and(e, known);
                    if !self.b.implies(e, stayed) {
                        revived.insert((x, i));
                    }
                }
            }
            // EXEC as the region leaves it: joined after the region from one of its blocks, or
            // written in it and read after it. (A pair no instruction reads as a mask is no
            // one's EXEC.)
            let wave64 = self.p.wave64;
            let mut handed: Vec<(Key, Bool)> = Vec::new();
            for (t, block) in blocks.iter().enumerate().filter(|(t, _)| !site.region[*t]) {
                // (`Some(None)`: a phi with fewer arguments than edges in, where the indexing
                // this replaces panicked)
                let arg = |reg: Reg, n: usize| {
                    block
                        .phis
                        .iter()
                        .find(|f| f.reg == reg)
                        .map(|f| f.args.get(n).copied())
                };
                for n in 0..self.incoming[t].len() {
                    let (q, taken) = self.incoming[t][n];
                    if !site.region[q] {
                        continue;
                    }
                    let Some(lo) = arg(Reg::S(EXEC), n) else { continue };
                    let hi = if wave64 { arg(Reg::S(EXEC + 1), n).unwrap_or(lo) } else { lo };
                    let (Some(lo), Some(hi)) = (lo, hi) else {
                        self.broken.get_or_insert(OUT_OF_STEP);
                        continue;
                    };
                    let e = self.edge(cond[q], q, taken);
                    handed.push(((lo, hi), e));
                }
                for inst in &block.insts {
                    let Some(k) = self.key(|r| inst.read(r), EXEC) else { continue };
                    let made = self.defs.get(&k.0).or(self.phis.get(&k.0)).map(|d| d.0);
                    if made.is_some_and(|x| site.region[x]) {
                        handed.push((k, Bool::TRUE));
                    }
                }
            }
            for (k, e) in handed {
                let Some(&m) = self.masks.get(&k).or(self.other.get(&k)) else { continue };
                let m = self.b.and(m, e);
                let m = self.b.and(m, known);
                if !self.b.implies(m, stayed) {
                    leaks.insert(site.block);
                }
            }
            left.insert(site.block, self.b.given(gone, cond[site.block]));
        }
        if let Some(reason) = self.broken {
            return Err(ShaderError::Isa { offset: 0, reason });
        }
        if !sites.is_empty() && self.b.overflow {
            return Err(TOO_LARGE);
        }
        // The memo of results is not kept with the table (it is cloned with it, and held
        // through the lowering): an operation on these nodes later makes the same nodes in
        // the same order without it. Every result in it is a node of the table (no table here
        // has overflowed) and so is everything computing it again reaches, each found in the
        // unique table, so where the memo would answer, the computation makes no node.
        self.b.memo = Map::default();
        self.b.trim();
        Ok(Structured {
            masks: self.masks.iter().map(|(&(lo, _), &m)| (lo, m)).collect(),
            highs: self
                .masks
                .keys()
                .filter(|(lo, hi)| lo != hi)
                .map(|&(lo, hi)| (hi, lo))
                .collect(),
            paired_masks: if self.p.wave64 { self.masks } else { Map::default() },
            active: self.active,
            wide: self.wide,
            wave_any: self.wave_any,
            scc_some: self
                .scc_lane
                .iter()
                .filter(|(scc, _)| !self.scc_every.contains(scc))
                .map(|(&scc, &m)| (scc, m))
                .collect(),
            phi_masks,
            left,
            revived,
            leaks,
            bools: self.b,
            exits,
            guards,
            reach: cond.to_vec(),
        })
    }

    fn key(&self, value: impl Fn(Reg) -> Option<Value>, code: u8) -> Option<Key> {
        let lo = value(Reg::S(code))?;
        let hi = if self.p.wave64 {
            value(Reg::S(code + 1))?
        } else {
            lo
        };
        Some((lo, hi))
    }

    fn born(&self, v: Value) -> usize {
        match (self.defs.get(&v), self.phis.get(&v)) {
            (Some(&(b, _)), _) | (_, Some(&(b, _))) => self.index[b],
            _ => 0,
        }
    }

    fn exec(&mut self, inst: &Inst) -> Bool {
        match self.key(|r| inst.read(r), EXEC) {
            Some(k) => self.mask(k).0,
            None => Bool::TRUE,
        }
    }

    /// [`Self::exec`] if the mask is known ([`Self::known`]).
    fn exec_step(&self, inst: &Inst) -> Result<Bool, Key> {
        match self.key(|r| inst.read(r), EXEC) {
            Some(k) => Ok(self.known(k)?.0),
            None => Ok(Bool::TRUE),
        }
    }

    /// [`Self::mask`] of `k` if it was worked out already, else `Err(k)`.
    fn known(&self, k: Key) -> Result<(Bool, bool), Key> {
        if let Some(&m) = self.masks.get(&k) {
            return Ok((m, true));
        }
        if let Some(&m) = self.other.get(&k) {
            return Ok((m, false));
        }
        Err(k)
    }

    /// The mask a value pair holds, and whether it derives from EXEC or a
    /// VALU result.
    ///
    /// A mask is made of others (a join of the masks coming in, a mask operation of its
    /// operands), in chains that can be thousands long (a mask carried through every join
    /// of a long program), so they are worked out on a stack of our own instead of by
    /// recursion on the thread's. [`Self::mask_step`] works out the mask on top, or stops at
    /// the first mask it reads that is not known yet, which then goes on top; once that one
    /// is known, the step runs again from the start. Whatever a step did before it stopped
    /// makes only memo and table hits when it runs again (a join's edge conditions, constant
    /// atoms, known masks), and the back edges a join already recorded are not recorded
    /// again (`done`): so masks, atoms, nodes and joins are made in the order the recursion
    /// made them, and each mask is cached as it was.
    fn mask(&mut self, k: Key) -> (Bool, bool) {
        if let Ok(known) = self.known(k) {
            return known;
        }
        let mut waiting = std::mem::take(&mut self.waiting);
        let mut open = std::mem::take(&mut self.open);
        let (mut top, mut done) = (k, 0);
        let made = loop {
            match self.mask_step(top, &mut done) {
                Ok((m, derived)) => {
                    let cache = if derived {
                        &mut self.masks
                    } else {
                        &mut self.other
                    };
                    cache.insert(top, m);
                    let Some(below) = waiting.pop() else {
                        break (m, derived);
                    };
                    open.remove(&below.0);
                    (top, done) = below;
                }
                Err(need) => {
                    waiting.push((top, done));
                    open.insert(top);
                    if open.contains(&need) {
                        // A mask made of itself: the recursion this replaces never returned.
                        // Every mask waiting is taken as no lane, and structuring fails.
                        self.broken.get_or_insert(CYCLIC);
                        for (x, _) in waiting.drain(..) {
                            self.other.insert(x, Bool::FALSE);
                        }
                        open.clear();
                        break (Bool::FALSE, false);
                    }
                    (top, done) = (need, 0);
                }
            }
        };
        self.waiting = waiting;
        self.open = open;
        made
    }

    /// `step` once every mask it reads is known: after it stops at one that is not
    /// ([`Self::known`]), that one is worked out ([`Self::mask`]) and the step runs again from
    /// the start. Whatever it did before it stopped makes only memo and table hits when it runs
    /// again (constant atoms, known masks).
    fn settled<T>(&mut self, mut step: impl FnMut(&mut Self) -> Result<T, Key>) -> T {
        loop {
            match step(self) {
                Ok(done) => return done,
                Err(need) => {
                    self.mask(need);
                }
            }
        }
    }

    /// One step of [`Self::mask`] for `k`: its mask, or the first mask it reads that is not
    /// known yet. `done`: how many arguments of its join the steps before went through
    /// ([`Self::join`]).
    fn mask_step(&mut self, k: Key, done: &mut usize) -> Result<(Bool, bool), Key> {
        if let Some(join) = self.join(k, done)? {
            return Ok(join);
        }
        let p = self.p;
        let (lo, hi) = (self.defs.get(&k.0).copied(), self.defs.get(&k.1).copied());
        let def = |d: Option<(usize, usize)>| d.map(|(b, i)| &p.blocks[b].insts[i]);
        let m = match (lo, hi) {
            (Some(at), Some(hi)) if at == hi => match def(lo) {
                Some(i) => self.sop_step(i)?.and_then(|r| r.dst).map(|d| d.1),
                None => None,
            },
            _ => None,
        };
        // What an EXEC write the pass does not follow leaves there.
        let exec_write = |d: Option<(usize, usize)>, v: Value| {
            def(d).is_some_and(|i| {
                i.write(Reg::S(EXEC)) == Some(v) || i.write(Reg::S(EXEC + 1)) == Some(v)
            })
        };
        let derived = exec_write(lo, k.0) || exec_write(hi, k.1);
        // The atom holds both dwords as read here, so each lane
        // tests its own half however the two were written.
        let m = m.unwrap_or_else(|| {
            let born = self.born(k.0).max(self.born(k.1));
            self.b.atom(Atom::Opaque(k.0, k.1), born)
        });
        Ok((m, derived))
    }

    /// A mask joined by phis at a block entry, and whether a mask coming in
    /// on a forward edge derives from EXEC or a VALU result. Where every
    /// lane arriving so far has the incoming mask set (or clear), the join
    /// is that constant, for a lane can only read it after arriving.
    ///
    /// `Err` with the first incoming mask not known yet ([`Self::mask_step`]); `done` is
    /// then how many arguments this went through, whose back edges it recorded (in `seen`)
    /// and the next run records no more.
    fn join(&mut self, k: Key, done: &mut usize) -> Result<Option<(Bool, bool)>, Key> {
        let p = self.p;
        let (lo, hi) = (self.phis.get(&k.0).copied(), self.phis.get(&k.1).copied());
        let block = match (lo, hi) {
            (Some((a, _)), Some((b, _))) if a != b => return Ok(None),
            (Some((b, _)), _) | (_, Some((b, _))) => b,
            _ => return Ok(None),
        };
        let target = &p.blocks[block];
        let arg = |phi: Option<(usize, usize)>, own: Value, n: usize| {
            phi.map_or(Some(own), |(_, i)| target.phis[i].args.get(n).copied())
        };
        let args: Option<Vec<Key>> = (0..target.preds.len())
            .map(|n| Some((arg(lo, k.0, n)?, arg(hi, k.1, n)?)))
            .collect();
        // A phi with fewer arguments than the block has predecessors, or more predecessors
        // than edges in (the indexing this replaces panicked).
        let Some(args) = args.filter(|args| args.len() <= self.incoming[block].len()) else {
            self.broken.get_or_insert(OUT_OF_STEP);
            return Ok(Some((Bool::FALSE, false)));
        };
        let id = lo.map_or(k.1, |_| k.0);
        let mut derived = self.derived_phis.contains(&id);
        // (edge condition, mask) per forward edge; back edges come later.
        let mut forward = Vec::new();
        for (n, &a) in args.iter().enumerate() {
            let (q, taken) = self.incoming[block][n];
            if self.index[q] < self.index[block] {
                let (m, d) = self.known(a).inspect_err(|_| *done = n)?;
                derived |= d;
                let e = self.edge(self.first[q], q, taken);
                forward.push((e, m));
            } else if n >= *done {
                self.seen.push(a);
            }
        }
        if forward.len() == args.len()
            && let Some(&(_, m)) = forward.first()
            && forward.iter().all(|f| f.1 == m)
        {
            return Ok(Some((m, derived)));
        }
        if !self.unresolved.contains(&id) {
            for value in [true, false] {
                let b = &mut self.b;
                let holds = forward.iter().all(|&(e, m)| {
                    let m = if value { m } else { b.not(m) };
                    b.implies(e, m)
                });
                if holds {
                    self.joins.push(Join {
                        block,
                        id,
                        value,
                        derived,
                        args,
                    });
                    let m = if value { Bool::TRUE } else { Bool::FALSE };
                    return Ok(Some((m, derived)));
                }
            }
        }
        if self.phi_join_ids.insert(id) {
            self.phi_joins.push(PhiJoin {
                block,
                id,
                derived,
                args,
            });
        }
        let born = self.index[block];
        Ok(Some((self.b.atom(Atom::Phi(id), born), derived)))
    }

    fn operand(&mut self, inst: &Inst, op: &Operand) -> Option<(Bool, bool)> {
        self.settled(|l| l.operand_step(inst, op))
    }

    /// [`Self::operand`] if the mask it reads is known ([`Self::known`]).
    fn operand_step(&mut self, inst: &Inst, op: &Operand) -> Result<Option<(Bool, bool)>, Key> {
        let wave64 = self.p.wave64;
        let constant = |b: &mut Bools, v: u64| {
            let v = if wave64 { v } else { v & 0xFFFF_FFFF };
            match v {
                0 => Bool::FALSE,
                _ if v == u64::MAX >> (32 * u8::from(!wave64)) => Bool::TRUE,
                _ => b.atom(Atom::Constant(v), 0),
            }
        };
        Ok(Some(match *op {
            Operand::Scalar { code, .. } if code != NULL => {
                let Some(k) = self.key(|r| inst.read(r), code) else {
                    return Ok(None);
                };
                self.known(k)?
            }
            Operand::Const(c @ 128..=208) => {
                let v = if c <= 192 {
                    i64::from(c) - 128
                } else {
                    192 - i64::from(c)
                };
                (constant(&mut self.b, v as u64), false)
            }
            Operand::Literal(x) => (constant(&mut self.b, u64::from(x)), false),
            _ => return Ok(None),
        }))
    }

    /// Lane-mask meaning of a lane-width scalar operation.
    fn sop(&mut self, inst: &Inst) -> Option<SopMasks> {
        self.settled(|l| l.sop_step(inst))
    }

    /// [`Self::sop`] if the masks it reads are known ([`Self::known`]). Everything it makes
    /// (nodes, atoms past its constant operands') it makes once they all are.
    fn sop_step(&mut self, inst: &Inst) -> Result<Option<SopMasks>, Key> {
        let Fields::Sop { dst, src, .. } = &inst.fields else {
            return Ok(None);
        };
        let width = if self.p.wave64 { "_b64" } else { "_b32" };
        let Some(op) = inst
            .name()
            .strip_prefix("s_")
            .and_then(|n| n.strip_suffix(width))
        else {
            return Ok(None);
        };
        let dst = match dst {
            Some(Operand::Scalar { code, .. }) if *code != NULL => {
                self.key(|r| inst.write(r), *code)
            }
            _ => None,
        };
        let exec_out = self.key(|r| inst.write(r), EXEC);
        let (save, f) = match (op.strip_suffix("_saveexec"), op.strip_suffix("_wrexec")) {
            (Some(f), _) => (Some(true), f),
            (_, Some(f)) => (Some(false), f),
            _ => (None, op),
        };
        let mut derived = exec_out.is_some() || save.is_some();
        let mut arg = |n: usize, l: &mut Self| -> Result<Option<Bool>, Key> {
            let Some(op) = src.get(n) else {
                return Ok(None);
            };
            Ok(l.operand_step(inst, op)?.map(|(m, d)| {
                derived |= d;
                m
            }))
        };
        if let Some(saveexec) = save {
            let Some(s) = arg(0, self)? else {
                return Ok(None);
            };
            let exec = self.exec_step(inst)?;
            let Some(new) = self.combine(f, s, exec) else {
                return Ok(None);
            };
            let saved = if saveexec { exec } else { new };
            return Ok(Some(SopMasks {
                dst: dst.map(|d| (d, saved)),
                exec: exec_out.map(|e| (e, new)),
                derived,
                scc: Some(new),
            }));
        }
        let (result, scc) = match op {
            "mov" => {
                let Some(a) = arg(0, self)? else {
                    return Ok(None);
                };
                (a, None)
            }
            "not" => {
                let Some(a) = arg(0, self)? else {
                    return Ok(None);
                };
                let r = self.b.not(a);
                (r, Some(r))
            }
            "wqm" => {
                let Some(a) = arg(0, self)? else {
                    return Ok(None);
                };
                let Some((lo, _)) = dst.or(exec_out) else {
                    return Ok(None);
                };
                let born = self.born(lo);
                let q = self.b.atom(Atom::Quad(lo), born);
                let r = self.b.or(a, q);
                (r, Some(r))
            }
            "cselect" => {
                let Some(a) = arg(0, self)? else {
                    return Ok(None);
                };
                let Some(c) = arg(1, self)? else {
                    return Ok(None);
                };
                let Some(scc) = inst.read(Reg::Scc) else {
                    return Ok(None);
                };
                if self.clear_after_loop(scc) {
                    (c, None)
                } else {
                    let born = self.born(scc);
                    let u = self.b.atom(Atom::Uniform(scc), born);
                    (self.b.ite(u, a, c), None)
                }
            }
            _ => {
                let Some(a) = arg(0, self)? else {
                    return Ok(None);
                };
                let Some(c) = arg(1, self)? else {
                    return Ok(None);
                };
                let Some(r) = self.combine(op, a, c) else {
                    return Ok(None);
                };
                (r, Some(r))
            }
        };
        Ok(Some(SopMasks {
            dst: dst.map(|d| (d, result)),
            exec: exec_out.map(|e| (e, result)),
            derived,
            scc,
        }))
    }

    /// Whether SCC value `scc` is clear wherever it is read: the instruction before an
    /// `s_cbranch_execnz` that closes a loop wrote it as "the EXEC it leaves is not
    /// empty" (`s_andn2_wrexec`, say), and the wave leaves `do { .. } while (EXEC)`
    /// with EXEC empty. A read inside the loop or behind another way out of it sees a
    /// join of this value, not the value itself.
    fn clear_after_loop(&self, scc: Value) -> bool {
        let Some(&(b, i)) = self.defs.get(&scc) else {
            return false;
        };
        let block = &self.p.blocks[b];
        let (Some(writer), Some(last)) = (block.insts.get(i), block.insts.last()) else {
            return false;
        };
        let exec = writer.write(Reg::S(EXEC));
        let back = match block.exit {
            Exit::Branch { taken, .. } => self.index[taken] <= self.index[b],
            _ => false,
        };
        back && i + 2 == block.insts.len()
            && exec.is_some()
            && last.name() == "s_cbranch_execnz"
            && last.read(Reg::S(EXEC)) == exec
            && (!self.p.wave64 || last.read(Reg::S(EXEC + 1)) == writer.write(Reg::S(EXEC + 1)))
    }

    fn combine(&mut self, f: &str, a: Bool, c: Bool) -> Option<Bool> {
        let b = &mut self.b;
        Some(match f {
            "and" => b.and(a, c),
            "or" => b.or(a, c),
            "xor" => b.xor(a, c),
            "andn2" => {
                let nc = b.not(c);
                b.and(a, nc)
            }
            "orn2" => {
                let nc = b.not(c);
                b.or(a, nc)
            }
            "andn1" => {
                let na = b.not(a);
                b.and(na, c)
            }
            "orn1" => {
                let na = b.not(a);
                b.or(na, c)
            }
            "nand" => {
                let r = b.and(a, c);
                b.not(r)
            }
            "nor" => {
                let r = b.or(a, c);
                b.not(r)
            }
            "xnor" => {
                let r = b.xor(a, c);
                b.not(r)
            }
            _ => return None,
        })
    }

    /// Records the masks `inst` defines; `exec` is EXEC there, if known.
    fn step(&mut self, inst: &Inst, exec: Option<Bool>) {
        let name = inst.name();
        match &inst.fields {
            Fields::Sop { src, .. } => {
                let mut takes_mask = false;
                for s in src {
                    if let Operand::Scalar { code, .. } = *s
                        && code != NULL
                        && let Some(k) = self.key(|r| inst.read(r), code)
                    {
                        let phi = self.phis.contains_key(&k.0) || self.phis.contains_key(&k.1);
                        takes_mask |= self.masks.contains_key(&k) || phi && self.mask(k).1;
                    }
                }
                let touches_exec =
                    inst.write(Reg::S(EXEC)).is_some() || inst.read(Reg::S(EXEC)).is_some();
                if (takes_mask || touches_exec)
                    && let Some(r) = self.sop(inst).filter(|r| r.derived)
                {
                    for (k, m) in r.dst.into_iter().chain(r.exec) {
                        self.masks.insert(k, m);
                        // EXEC itself holds the lanes that run here.
                        if r.exec.is_some_and(|e| e.0 == k)
                            || exec.is_some_and(|e| self.b.implies(m, e))
                        {
                            self.active.insert(k.0);
                        }
                    }
                    if let (Some(scc), Some(m)) = (inst.write(Reg::Scc), r.scc) {
                        self.scc_lane.insert(scc, m);
                        // A kill: SCC is "the result is not zero", and `s_wqm` widens the
                        // result into EXEC past the branch on it.
                        if let (Some((k, d)), None) = (r.dst, r.exec)
                            && d == m
                            && self.quad_sources.contains(&k.0)
                        {
                            let born = self.born(k.0);
                            let q = self.b.atom(Atom::QuadLive(k.0), born);
                            self.scc_quad.insert(scc, q);
                        }
                    }
                }
                // `s_cmp_eq/lg` of a mask: "no lane differs" per lane.
                let width = if self.p.wave64 { "64" } else { "32" };
                if takes_mask
                    && let (Some(rest), Some(scc)) =
                        (name.strip_prefix("s_cmp_"), inst.write(Reg::Scc))
                    && rest
                        .strip_suffix(width)
                        .is_some_and(|r| r == "eq_u" || r == "lg_u")
                    && let [a, c] = &src[..]
                    && let (Some((a, _)), Some((c, _))) =
                        (self.operand(inst, a), self.operand(inst, c))
                {
                    let ne = self.b.xor(a, c);
                    let m = if rest.starts_with("eq") {
                        self.b.not(ne)
                    } else {
                        ne
                    };
                    self.scc_lane.insert(scc, m);
                    if rest.starts_with("eq") {
                        self.scc_every.insert(scc);
                    }
                }
                // `s_bcnt1` of a mask every running lane sees alike (EXEC under a scalar
                // condition, or EXEC itself): its SCC, "some lane is set", is each lane's own
                // bit. A branch on it then reads no ballot.
                if takes_mask
                    && name.starts_with("s_bcnt1_i32_b")
                    && let Some(scc) = inst.write(Reg::Scc)
                    && let [a] = &src[..]
                    && let Some((m, true)) = self.operand(inst, a)
                {
                    let e = exec.unwrap_or(Bool::TRUE);
                    let own = self.b.given(m, e);
                    if self.b.implies(m, e)
                        && self.b.support(own).iter().all(|a| matches!(a, Atom::Uniform(_)))
                    {
                        self.scc_lane.insert(scc, own);
                    }
                }
            }
            Fields::Valu(v) => {
                let exec = self.exec(inst);
                let lane = |l: &mut Self, k: Key| {
                    let born = l.born(k.0);
                    let a = l.b.atom(Atom::Lane(k.0), born);
                    let m = l.b.and(exec, a);
                    l.masks.insert(k, m);
                    l.active.insert(k.0);
                };
                // A select reads a mask nothing else may: a join of compare
                // results is resolved here, as for EXEC. A carry-in is only
                // recorded for `finish`: resolving its join would turn a
                // refusal into a per-lane phi, wrong after a divergent branch.
                if (name == "v_cndmask_b32" || name.contains("_co_ci_"))
                    && let Some(&Operand::Scalar { code, .. }) = v.src.get(2)
                    && code != NULL
                    && let Some(k) = self.key(|r| inst.read(r), code)
                {
                    if name == "v_cndmask_b32" {
                        self.mask(k);
                    } else {
                        self.seen.push(k);
                    }
                }
                if matches!(name, "v_div_fmas_f32" | "v_div_fmas_f64")
                    && let Some(k) = self.key(|r| inst.read(r), VCC)
                {
                    self.mask(k);
                }
                if name.starts_with("v_cmpx") {
                    if let Some(k) = self.key(|r| inst.write(r), EXEC) {
                        lane(self, k);
                    }
                } else {
                    let compare = v.dst.filter(|_| name.starts_with("v_cmp"));
                    for op in compare.iter().chain(&v.carry) {
                        if let Operand::Scalar { code, .. } = *op
                            && let Some(k) = self.key(|r| inst.write(r), code)
                        {
                            lane(self, k);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The per-lane condition under which a block's closing branch is taken.
    /// How the console decides the branch `inst` on a lane mask, in terms of the lanes' own
    /// `when` ([`Self::branch`]): taken when some lane's holds (`true`) or when every lane's
    /// does (`false`). `execnz`/`vccnz` ask for some set bit, `execz`/`vccz` for none; SCC
    /// of a mask operation is "some lane's bit is set", SCC of `s_cmp_eq` of two masks is
    /// "every lane's is" ([`Self::scc_every`]), and `scc0` branches on the opposite. None
    /// for a branch on a scalar condition.
    fn wave_kind(&self, inst: &Inst) -> Option<bool> {
        match inst.name() {
            "s_cbranch_execnz" | "s_cbranch_vccnz" => Some(true),
            "s_cbranch_execz" | "s_cbranch_vccz" => Some(false),
            n @ ("s_cbranch_scc0" | "s_cbranch_scc1") => {
                let scc = inst.read(Reg::Scc)?;
                self.scc_lane.get(&scc)?;
                // set: SCC is 1 when some lane's bit is set (every lane's, for a compare)
                let every = self.scc_every.contains(&scc);
                Some((n == "s_cbranch_scc1") != every)
            }
            _ => None,
        }
    }

    fn branch(&mut self, inst: &Inst) -> Bool {
        let exec = self.exec(inst);
        match inst.name() {
            "s_cbranch_execz" => self.b.not(exec),
            "s_cbranch_execnz" => exec,
            n @ ("s_cbranch_vccz" | "s_cbranch_vccnz") => {
                let vcc = match self.key(|r| inst.read(r), VCC) {
                    Some(k) => self.mask(k).0,
                    None => Bool::FALSE,
                };
                let any = self.b.and(vcc, exec);
                if n.ends_with("nz") {
                    any
                } else {
                    self.b.not(any)
                }
            }
            n => {
                let Some(scc) = inst.read(Reg::Scc) else {
                    return Bool::FALSE;
                };
                let set = match self.scc_quad.get(&scc).or(self.scc_lane.get(&scc)) {
                    Some(&m) => m,
                    None => {
                        let born = self.born(scc);
                        self.b.atom(Atom::Uniform(scc), born)
                    }
                };
                if n == "s_cbranch_scc1" {
                    set
                } else {
                    self.b.not(set)
                }
            }
        }
    }

    /// What a lane knows on entering each block, to a fixpoint. A loop
    /// header forgets what the back edge says about atoms the loop redefines.
    fn paths(&mut self) -> Result<Vec<Bool>, ShaderError> {
        let n = self.p.blocks.len();
        let mut cond = vec![Bool::FALSE; n];
        if let Some(&entry) = self.order.first() {
            cond[entry] = Bool::TRUE;
        }
        // Blocks to compute again: a block none of whose predecessors' conditions changed
        // since it was last computed would make only memo and unique-table hits (no node,
        // nothing that changes the table, even once it is full) and get the condition it
        // has, so skipping it leaves every round as it was, and the round count.
        let mut dirty = vec![true; n];
        for _ in 0..MAX_ROUNDS {
            let mut changed = false;
            for i in 1..self.order.len() {
                let s = self.order[i];
                if !std::mem::replace(&mut dirty[s], false) {
                    continue;
                }
                let mut c = Bool::FALSE;
                for k in 0..self.incoming[s].len() {
                    let (q, taken) = self.incoming[s][k];
                    let mut e = self.edge(cond[q], q, taken);
                    if i <= self.index[q] {
                        e = self.b.forget(e, i, &mut Map::default());
                    }
                    c = self.b.or(c, e);
                }
                if c != cond[s] {
                    cond[s] = c;
                    changed = true;
                    // (the blocks that have `s` among their predecessors, `incoming`)
                    for t in self.p.blocks[s].exit.successors() {
                        dirty[t] = true;
                    }
                }
            }
            if self.b.overflow {
                return Err(TOO_LARGE);
            }
            if !changed {
                return Ok(cond);
            }
        }
        Err(ShaderError::Isa {
            offset: 0,
            reason: "lane conditions do not settle",
        })
    }
}

const TOO_LARGE: ShaderError = ShaderError::Isa {
    offset: 0,
    reason: "lane conditions too large",
};

/// [`Lanes::broken`]: a phi with fewer arguments than its block has predecessors, or a block
/// with more predecessors than edges in.
const OUT_OF_STEP: &str = "phi arguments out of step with the block's edges";
/// [`Lanes::broken`]: a lane mask made of itself (not through a back edge).
const CYCLIC: &str = "a lane mask made of itself";

/// `ir::build` splits irreducible loops; checked again because everything
/// here assumes a reducible graph.
fn check_reducible(p: &Program, order: &[usize], index: &[usize]) -> Result<(), ShaderError> {
    match crate::ir::irreducible_edge(&p.blocks, order, index) {
        Some((from, _)) => Err(ShaderError::Unsupported {
            offset: p.blocks[from].offset,
            what: "irreducible control flow",
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator (64-bit LCG, high bits).
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % n
        }
    }

    /// A table with `atoms` variables and `count` functions over them, built at random.
    fn random_bools(seed: u64, atoms: usize, count: usize) -> (Bools, Vec<Bool>) {
        let mut b = Bools::new();
        let fs = random_functions(&mut b, seed, atoms, count);
        (b, fs)
    }

    /// `count` functions over `atoms` variables, built at random in `b`.
    fn random_functions(b: &mut Bools, seed: u64, atoms: usize, count: usize) -> Vec<Bool> {
        let mut rng = Rng(seed);
        let mut fs: Vec<Bool> = (0..atoms)
            .map(|i| b.atom(Atom::Constant(i as u64 + 2), i))
            .collect();
        while fs.len() < atoms + count {
            let (x, y) = (fs[rng.below(fs.len())], fs[rng.below(fs.len())]);
            let f = match rng.below(4) {
                0 => b.and(x, y),
                1 => b.or(x, y),
                2 => b.xor(x, y),
                _ => {
                    let ny = b.not(y);
                    b.and(x, ny)
                }
            };
            fs.push(f);
        }
        fs.split_off(atoms)
    }

    #[test]
    fn vars_meets_variables_in_the_order_of_a_linear_scan() {
        // the walk `vars` makes, with membership by scanning (as it was before the sets)
        fn scanned(b: &Bools, root: Bool) -> Vec<u32> {
            let (mut seen, mut vars, mut stack) = (Vec::new(), Vec::new(), vec![root]);
            while let Some(x) = stack.pop() {
                let (v, lo, hi) = b.nodes[x.0 as usize];
                if v == TERMINAL || seen.contains(&x) {
                    continue;
                }
                seen.push(x);
                if !vars.contains(&v) {
                    vars.push(v);
                }
                stack.extend([lo, hi]);
            }
            vars
        }
        for seed in 0..8 {
            let (b, fs) = random_bools(seed, 12, 300);
            for &f in fs.iter().chain([&Bool::FALSE, &Bool::TRUE]) {
                assert_eq!(b.vars(f), scanned(&b, f));
            }
        }
    }

    #[test]
    fn len_counts_the_nodes_with_the_constants() {
        let mut b = Bools::new();
        assert_eq!(b.len(), 2);
        let (x, y) = (b.atom(Atom::Constant(2), 0), b.atom(Atom::Constant(3), 1));
        assert_eq!(b.len(), 4);
        let xy = b.and(x, y);
        assert_eq!(b.len(), 5);
        // the same function again: no node
        let yx = b.and(y, x);
        assert_eq!((yx, b.len()), (xy, 5));
    }

    #[test]
    fn a_cleared_table_makes_the_nodes_a_new_one_makes() {
        let mut used = Bools::new();
        random_functions(&mut used, 1, 10, 400);
        used.clear();
        let mut new = Bools::new();
        for seed in [2, 3] {
            let a = random_functions(&mut used, seed, 12, 300);
            let b = random_functions(&mut new, seed, 12, 300);
            assert_eq!(a, b);
            same_table(&used, &new);
        }
        assert!(!used.overflowed() && !new.overflowed());
    }

    /// Asserts that `a` and `b` hold the same table, field by field (a field added later
    /// is a compile error here until it is compared).
    fn same_table(a: &Bools, b: &Bools) {
        let Bools {
            nodes,
            unique,
            memo,
            atoms,
            born,
            ids,
            overflow,
        } = a;
        assert_eq!(nodes, &b.nodes);
        assert_eq!(unique, &b.unique);
        assert_eq!(memo, &b.memo);
        assert_eq!(atoms, &b.atoms);
        assert_eq!(born, &b.born);
        assert_eq!(ids, &b.ids);
        assert_eq!(overflow, &b.overflow);
    }

    #[test]
    fn a_table_trimmed_after_a_larger_round_holds_what_a_new_one_holds() {
        let mut used = Bools::new();
        random_functions(&mut used, 1, 16, 4000);
        let room = (used.nodes.capacity(), used.unique.capacity());
        used.clear();
        let mut new = Bools::new();
        random_functions(&mut used, 2, 6, 40);
        random_functions(&mut new, 2, 6, 40);
        assert!(room.1 > new.unique.capacity() && room.0 > 2 * used.nodes.len());
        used.trim();
        same_table(&used, &new);
        assert_eq!(used.unique.capacity(), new.unique.capacity());
        assert_eq!(used.ids.capacity(), new.ids.capacity());
        assert!(used.nodes.capacity() <= 2 * used.nodes.len().max(4));
        // a table grown in one round alone: nothing to give back
        let held = |b: &Bools| [b.nodes.capacity(), b.unique.capacity(), b.ids.capacity()];
        let before = held(&new);
        new.trim();
        assert_eq!(held(&new), before);
    }

    #[test]
    fn a_full_table_makes_no_node_and_still_finds_its_own() {
        let mut b = Bools::new();
        let first = b.mk(0, Bool::FALSE, Bool::TRUE);
        let mut v = 1;
        while b.len() < MAX_NODES {
            b.mk(v, Bool::FALSE, Bool::TRUE);
            v += 1;
        }
        assert!(!b.overflowed());
        assert_eq!(b.mk(0, Bool::FALSE, Bool::TRUE), first);
        assert_eq!(b.mk(v, Bool::FALSE, Bool::TRUE), Bool::FALSE);
        assert!(b.overflowed());
        assert_eq!((b.len(), b.unique.len()), (MAX_NODES, MAX_NODES - 2));
        // (the node asked for while full was not kept)
        assert_eq!(b.mk(v, Bool::FALSE, Bool::TRUE), Bool::FALSE);
        let last = Bool(MAX_NODES as u32 - 1);
        assert_eq!(b.mk(v - 1, Bool::FALSE, Bool::TRUE), last);
    }

    #[test]
    fn the_live_quads_mode_comes_back_after_a_panic() {
        assert!(live_quads());
        without_live_quads(|| {
            assert!(!live_quads());
            without_live_quads(|| assert!(!live_quads()));
            assert!(!live_quads());
        });
        assert!(live_quads());
        let failing = || without_live_quads(|| -> u32 { panic!("a translation that fails") });
        assert!(std::panic::catch_unwind(failing).is_err());
        assert!(live_quads());
    }

    /// [`Bools::meet_in`] with its conditions kept in a hash set of boxes, as it was.
    fn meet_in_boxed(
        b: &Bools,
        at: usize,
        work: &mut Vec<u32>,
        budget: &mut usize,
        seen: &mut Set<Box<[u32]>>,
    ) -> bool {
        let mut kept = at;
        for i in at..work.len() {
            let (x, holds) = (work[i] >> 1, work[i] & 1 != 0);
            if x > Bool::TRUE.0 {
                work[kept] = work[i];
                kept += 1;
            } else if (x == Bool::TRUE.0) != holds {
                work.truncate(at);
                return false;
            }
        }
        work.truncate(kept);
        if kept == at || *budget == 0 {
            work.truncate(at);
            return true;
        }
        work[at..].sort_unstable();
        let mut end = at + 1;
        for i in at + 1..kept {
            if work[i] != work[end - 1] {
                work[end] = work[i];
                end += 1;
            }
        }
        work.truncate(end);
        if seen.contains(&work[at..]) {
            work.truncate(at);
            return false;
        }
        *budget -= 1;
        let top = |code: u32| b.nodes[(code >> 1) as usize].0;
        let v = work[at..].iter().map(|&c| top(c)).min().expect("not empty");
        let mut found = false;
        for value in [false, true] {
            for i in at..end {
                let (lo, hi) = b.split(Bool(work[i] >> 1), v);
                work.push((if value { hi } else { lo }).0 << 1 | work[i] & 1);
            }
            if meet_in_boxed(b, end, work, budget, seen) {
                found = true;
                break;
            }
        }
        if !found && seen.len() < MAX_MEETS {
            seen.insert(work[at..end].into());
        }
        work.truncate(at);
        found
    }

    #[test]
    fn meets_answers_and_keeps_as_a_set_of_boxes() {
        for seed in 0..6 {
            let (b, fs) = random_bools(100 + seed, 14, 400);
            let mut rng = Rng(seed);
            let (mut seen, mut boxed) = (Meets::default(), Set::default());
            for _ in 0..600 {
                let all: Vec<(Bool, bool)> = (0..1 + rng.below(5))
                    .map(|_| (fs[rng.below(fs.len())], rng.below(2) == 0))
                    .collect();
                let budget = [0, 1, 3, 10, MAX_MEET][rng.below(5)];
                // kept between calls, with budgets that run out
                let ours = b.meet_within(&all, budget, &mut seen);
                let mut work = all
                    .iter()
                    .map(|&(x, holds)| x.0 << 1 | u32::from(holds))
                    .collect();
                let mut left = budget;
                let theirs = meet_in_boxed(&b, 0, &mut work, &mut left, &mut boxed);
                assert_eq!(ours, theirs);
                assert_eq!(seen.len(), boxed.len());
                // fresh for each call
                let mut work = all
                    .iter()
                    .map(|&(x, holds)| x.0 << 1 | u32::from(holds))
                    .collect();
                let mut left = MAX_MEET;
                let fresh = meet_in_boxed(&b, 0, &mut work, &mut left, &mut Set::default());
                assert_eq!(b.meet(&all), fresh);
            }
            for codes in &boxed {
                assert!(seen.has(codes_hash(codes), codes));
            }
        }
    }

    /// A wave32 scalar ALU instruction, reading and writing the values given by number.
    fn salu(
        encoding: crate::gfx10::Encoding,
        opcode: u16,
        w0: u32,
        reads: &[(Reg, u32)],
        writes: &[(Reg, u32)],
    ) -> Inst {
        let machine = crate::gfx10::Instruction {
            offset: 0,
            encoding,
            opcode,
            words: vec![w0],
        };
        let fields = machine.fields(false);
        let values = |rv: &[(Reg, u32)]| rv.iter().map(|&(r, v)| (r, Value(v))).collect();
        Inst {
            machine,
            fields,
            reads: values(reads),
            writes: values(writes),
        }
    }

    /// `s_and_b32 s[dst], s[a], s[b]`
    fn s_and_b32(dst: u8, a: u8, b: u8, reads: &[(Reg, u32)], writes: &[(Reg, u32)]) -> Inst {
        let w0 = 0b10 << 30 | 0x0e << 23 | u32::from(dst) << 16 | u32::from(b) << 8 | u32::from(a);
        salu(crate::gfx10::Encoding::Sop2, 0x0e, w0, reads, writes)
    }

    /// `s_and_saveexec_b32 s[dst], s[a]`, reading `a`'s value and EXEC's (value 1)
    fn s_and_saveexec_b32(dst: u8, a: u8, value: u32) -> Inst {
        let w0 = 0b1_0111_1101 << 23 | u32::from(dst) << 16 | 0x3c << 8 | u32::from(a);
        let (reads, writes) = (
            [(Reg::S(a), value), (Reg::S(EXEC), 1)],
            [(Reg::S(dst), 10), (Reg::S(EXEC), 11), (Reg::Scc, 12)],
        );
        salu(crate::gfx10::Encoding::Sop1, 0x3c, w0, &reads, &writes)
    }

    fn block(
        preds: Vec<usize>,
        phis: Vec<crate::ir::Phi>,
        insts: Vec<Inst>,
        exit: Exit,
    ) -> crate::ir::Block {
        crate::ir::Block {
            offset: 0,
            preds,
            phis,
            insts,
            exit,
        }
    }

    /// A wave32 program with EXEC (value 1), s0 (2) and s2 (3) on entry.
    fn program(blocks: Vec<crate::ir::Block>) -> Program {
        let inputs = vec![
            (Reg::S(EXEC), Value(1)),
            (Reg::S(0), Value(2)),
            (Reg::S(2), Value(3)),
        ];
        Program {
            wave64: false,
            vgprs: 0,
            blocks,
            inputs,
        }
    }

    /// The mask in s0 on entry carried through `n` blocks, joined anew at each (a phi of one
    /// argument), then taken into EXEC: a mask read through a chain of `n` joins.
    fn join_chain(n: usize) -> Program {
        let mut blocks = vec![block(vec![], vec![], vec![], Exit::Jump(1))];
        for i in 1..=n {
            let value = 1000 + i as u32;
            let arg = if i == 1 { 2 } else { value - 1 };
            let phi = crate::ir::Phi {
                reg: Reg::S(0),
                value: Value(value),
                args: vec![Value(arg)],
            };
            blocks.push(block(vec![i - 1], vec![phi], vec![], Exit::Jump(i + 1)));
        }
        blocks.push(block(
            vec![n],
            vec![],
            vec![s_and_saveexec_b32(1, 0, 1000 + n as u32)],
            Exit::End,
        ));
        program(blocks)
    }

    /// The mask in s0 on entry and-ed with the one in s2 `n` times over, each result in s0,
    /// then taken into EXEC: a mask read through a chain of `n` mask operations.
    fn and_chain(n: usize) -> Program {
        let mut insts: Vec<Inst> = (0..n as u32)
            .map(|i| {
                let a = if i == 0 { 2 } else { 2000 + i - 1 };
                s_and_b32(
                    0,
                    0,
                    2,
                    &[(Reg::S(0), a), (Reg::S(2), 3)],
                    &[(Reg::S(0), 2000 + i), (Reg::Scc, 1 << 20 | i)],
                )
            })
            .collect();
        insts.push(s_and_saveexec_b32(1, 0, 2000 + n as u32 - 1));
        program(vec![block(vec![], vec![], insts, Exit::End)])
    }

    #[test]
    fn meets_keeps_conditions_whose_hashes_collide_apart() {
        let mut seen = Meets::default();
        // three conditions under one hash: a chain of three
        seen.add(7, &[4, 6]);
        seen.add(7, &[5]);
        seen.add(7, &[4, 6, 8]);
        assert_eq!(seen.len(), 3);
        for codes in [&[4, 6][..], &[5], &[4, 6, 8]] {
            assert!(seen.has(7, codes), "{codes:?} kept");
            assert!(!seen.has(8, codes), "{codes:?} under another hash");
        }
        for codes in [&[4][..], &[6, 4], &[4, 6, 8, 10], &[]] {
            assert!(!seen.has(7, codes), "{codes:?} not kept");
        }
        // kept already (at the chain's head, inside it, at its end): kept once
        seen.add(7, &[4, 6, 8]);
        seen.add(7, &[5]);
        seen.add(7, &[4, 6]);
        assert_eq!(seen.len(), 3);
        seen.clear();
        assert_eq!(seen.len(), 0);
        assert!(!seen.has(7, &[5]));
    }

    #[test]
    fn a_join_waiting_for_a_forward_mask_records_its_back_edge_once() {
        // 0 -> 2 -> 3 <-> 1: block 3 joins s0 from the latch 1 (a back edge, listed first) and
        // from 2, where s0 is s0 & s2, not worked out before the join asks for it: the join
        // stops at it, and runs again once it is known
        let and = s_and_b32(
            0,
            0,
            2,
            &[(Reg::S(0), 2), (Reg::S(2), 3)],
            &[(Reg::S(0), 20), (Reg::Scc, 21)],
        );
        let phi = crate::ir::Phi {
            reg: Reg::S(0),
            value: Value(30),
            args: vec![Value(30), Value(20)],
        };
        let p = program(vec![
            block(vec![], vec![], vec![], Exit::Jump(2)),
            block(vec![3], vec![], vec![], Exit::Jump(3)),
            block(vec![0], vec![], vec![and], Exit::Jump(3)),
            block(vec![1, 2], vec![phi], vec![], Exit::Jump(1)),
        ]);
        let key = |v: u32| (Value(v), Value(v));
        let mut l = Lanes::new(&p).expect("lanes");
        l.masks_in_order();
        assert!(l.known(key(20)).is_err());
        l.mask(key(30));
        assert!(l.known(key(20)).is_ok());
        // the back edge's mask recorded once, as by the one pass of the recursion
        assert_eq!(l.seen, [key(30)]);
        // s0 & s2 worked out within the join, its operands' atoms in their order
        assert_eq!(
            l.b.atoms[..2],
            [
                Atom::Opaque(Value(2), Value(2)),
                Atom::Opaque(Value(3), Value(3))
            ]
        );
    }

    #[test]
    fn an_exec_join_out_of_step_where_a_skipped_region_hands_exec_over_fails() {
        // block 0 ends in `s_cbranch_execz` to block 2 (offset 0x20), left out: it goes on
        // into block 1, the region the branch skips; block 2 joins EXEC from it with no
        // argument, and nothing reads that EXEC as a mask (no join looks at it)
        let execz = salu(
            crate::gfx10::Encoding::Sopp,
            0x08,
            0b1_0111_1111 << 23 | 0x08 << 16 | 7,
            &[(Reg::S(EXEC), 1)],
            &[],
        );
        let exec = crate::ir::Phi {
            reg: Reg::S(EXEC),
            value: Value(40),
            args: vec![],
        };
        let mut blocks = vec![
            block(vec![], vec![], vec![execz], Exit::Jump(1)),
            block(vec![0], vec![], vec![], Exit::Jump(2)),
            block(vec![1], vec![exec], vec![], Exit::End),
        ];
        (blocks[1].offset, blocks[2].offset) = (0x10, 0x20);
        let p = program(blocks);
        let left = crate::ir::left(&p);
        assert_eq!(
            (left.len(), left[0].region[1], left[0].region[2]),
            (1, true, false)
        );
        match structure(&p) {
            Err(ShaderError::Isa { reason, .. }) => assert_eq!(reason, OUT_OF_STEP),
            other => panic!("not refused: {:?}", other.map(|_| ())),
        }
    }

    /// `f` on a thread with the 2 MiB stack of a translation worker.
    fn on_small_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
        std::thread::scope(|s| {
            let thread = std::thread::Builder::new()
                .stack_size(2 << 20)
                .spawn_scoped(s, f);
            thread.expect("thread").join().expect("no panic")
        })
    }

    #[test]
    fn a_mask_read_through_a_long_chain_of_joins_needs_no_deep_stack() {
        let st = on_small_stack(|| structure(&join_chain(50_000))).expect("structured");
        let m = st.masks[&Value(11)];
        assert_eq!(
            st.bools.node(m),
            Some((Atom::Opaque(Value(2), Value(2)), Bool::FALSE, Bool::TRUE))
        );
        assert_eq!(st.masks[&Value(10)], Bool::TRUE);
    }

    #[test]
    fn a_mask_read_through_a_long_chain_of_mask_operations_needs_no_deep_stack() {
        let st = on_small_stack(|| structure(&and_chain(50_000))).expect("structured");
        // s0 & s2, with s0's atom made first (the deepest operand first, as the recursion did):
        // the root's
        let (atom, lo, hi) = st.bools.node(st.masks[&Value(11)]).expect("not a constant");
        assert_eq!((atom, lo), (Atom::Opaque(Value(2), Value(2)), Bool::FALSE));
        assert_eq!(
            st.bools.node(hi),
            Some((Atom::Opaque(Value(3), Value(3)), Bool::FALSE, Bool::TRUE))
        );
    }

    #[test]
    fn joins_out_of_step_with_the_edges_and_masks_made_of_themselves_fail() {
        let reason = |p: &Program| match structure(p) {
            Err(ShaderError::Isa { reason, .. }) => reason,
            other => panic!("not refused: {:?}", other.map(|_| ())),
        };
        let phi = |args: Vec<u32>| crate::ir::Phi {
            reg: Reg::S(0),
            value: Value(5),
            args: args.into_iter().map(Value).collect(),
        };
        let read = || vec![s_and_saveexec_b32(1, 0, 5)];
        // two predecessors listed, one edge in
        let p = program(vec![
            block(vec![], vec![], vec![], Exit::Jump(1)),
            block(vec![0, 0], vec![phi(vec![2, 2])], read(), Exit::End),
        ]);
        assert_eq!(reason(&p), OUT_OF_STEP);
        // a phi with no argument for its predecessor
        let p = program(vec![
            block(vec![], vec![], vec![], Exit::Jump(1)),
            block(vec![0], vec![phi(vec![])], read(), Exit::End),
        ]);
        assert_eq!(reason(&p), OUT_OF_STEP);
        // s0 = s0 & s2, the same value read and written
        let and = s_and_b32(
            0,
            0,
            2,
            &[(Reg::S(0), 5), (Reg::S(2), 3)],
            &[(Reg::S(0), 5), (Reg::Scc, 6)],
        );
        let p = program(vec![block(
            vec![],
            vec![],
            vec![and, s_and_saveexec_b32(1, 0, 5)],
            Exit::End,
        )]);
        assert_eq!(reason(&p), CYCLIC);
    }
}
