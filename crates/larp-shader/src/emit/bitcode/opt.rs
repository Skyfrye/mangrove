//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Every pass here is
//! exact: the module computes the same values and has the same effects for
//! every input.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, and identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value) give their operand. Float arithmetic is
//!   left alone: `x + 0.0` and `x * 1.0` are not `x` for every `x`.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a register read as a float again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the opposite
//!   comparison). The lowering branches on a lane's condition and then
//!   guards each instruction behind the branch with the same condition.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which).
//! - [`FIXED`]: a read of a buffer the program cannot change gives the
//!   result of the same read in a block above it (one every path to it has
//!   run), as a value without an effect does: in a program that stores to
//!   no buffer, every buffer read; in any program, the reads of the host's
//!   own tables (the lists of view slots, the views' shifts and strides).
//!   The handles and bounds made from a slot so read are then one value
//!   for [`REUSE`]. A read whose first place is inside a branch or a loop
//!   stays there. Not by the view's kind alone: a program can hold a
//!   writable view of memory its read-only views lie in (one of the whole
//!   graphics heap, where its constants are).
//!
//! Which passes run is `emit::shader_opt()` (`LARP_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.

use super::{
    Attr, Bin, Cast, Const, Dominance, Func, Fx, FxMap, MdDef, Module, Op, Term, Ty, TypeDef, V,
    for_each_operand, pred, successors,
};
use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};
use std::collections::hash_map::Entry;
use std::hash::{BuildHasher, BuildHasherDefault};

/// Dead-code elimination.
pub const DEAD: u32 = 1;
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// One read for one place within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// One read for one place of a buffer the program cannot change, over the
/// blocks above it.
pub const FIXED: u32 = 64;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// The passes over the module.
pub const MODULE: u32 = DEAD | FOLD | REUSE | FACTS | LOADS | FIXED;
/// Every pass.
pub const ALL: u32 = MODULE | FIRST;

// Phase 4: passes that change the output, each off unless its own switch
// turns it on (`emit::phase4`, which gives them in [`Extra`]). Outside
// [`ALL`], so `LARP_SHADER_OPT` cannot name them; they run only with
// [`DEAD`] and [`FOLD`], which drop and fold what they leave.

/// Integer facts in the folding (`LARP_SHADER_BITS`).
pub const BITS: u32 = 1 << 7;
/// Runs of guarded instructions under one branch
/// (`LARP_SHADER_GUARD_RUNS`).
pub const GUARD_RUNS: u32 = 1 << 8;
/// Small branches as selects (`LARP_SHADER_FLATTEN`).
pub const FLATTEN: u32 = 1 << 9;
/// Blocks that only forward a branch to its join left out
/// (`LARP_SHADER_EDGE_BLOCKS`).
pub const EDGE_BLOCKS: u32 = 1 << 10;
/// Fault records of a block's accesses under one branch
/// (`LARP_SHADER_FAULT_BATCH`).
pub const FAULT_BATCH: u32 = 1 << 11;
/// A test made again in the block that branches on it
/// (`LARP_SHADER_LOCAL_TESTS`).
pub const LOCAL_TESTS: u32 = 1 << 12;
/// A pixel program's inputs loaded where they are read
/// (`LARP_SHADER_LATE_INPUTS`).
pub const LATE_INPUTS: u32 = 1 << 13;
/// What both sides of a branch compute, computed above it
/// (`LARP_SHADER_HOIST`).
pub const HOIST: u32 = 1 << 14;
/// Joins the thread decides, as one branch (`LARP_SHADER_DIAMONDS` level 2).
pub const THREAD_JOINS: u32 = 1 << 15;
/// The folding part of `LARP_SHADER_DEAD_JOINS`.
pub const DEAD_JOINS: u32 = 1 << 16;
/// Every phase-4 pass.
pub const PHASE4: u32 = BITS
    | GUARD_RUNS
    | FLATTEN
    | EDGE_BLOCKS
    | FAULT_BATCH
    | LOCAL_TESTS
    | LATE_INPUTS
    | HOIST
    | THREAD_JOINS
    | DEAD_JOINS;
const _: () = assert!(ALL & PHASE4 == 0);

/// The phase-4 passes [`Module::optimise`] runs besides its `passes`, and
/// their levels (`emit::phase4`). The default runs none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Extra {
    /// Their bits (of [`PHASE4`]).
    pub passes: u32,
    /// [`EDGE_BLOCKS`]'s level: 1 drops the blocks that only forward a
    /// branch's side to a join, 2 also makes a block whose one way in is
    /// from a block that leads only to it part of that block.
    pub edge_level: u8,
}

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
}

/// What makes two instructions without an effect the same value, read
/// from the instruction (a call's arguments and an address's indices are
/// its own).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key<'a> {
    Bin(u8, V, V),
    Cast(u8, Ty, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, &'a [V]),
    Gep(Ty, V, &'a [V]),
    Load(V),
}

impl Key<'_> {
    fn hash(&self) -> u64 {
        BuildHasherDefault::<Fx>::default().hash_one(self)
    }
}

/// [`Module::merge`]'s tables of instructions by [`Key`]: open addressing,
/// linear probing, at most half full. An entry is a key's hash, the
/// instruction whose key it is, and a block. The key stays in the
/// instruction (no step of a walk changes an instruction it has passed),
/// so an entry allocates nothing. Never iterated: where an entry lies
/// reaches no output.
#[derive(Default)]
struct Keyed {
    /// A power of two many (or none); `inst == u32::MAX` is empty.
    slots: Vec<Slot>,
    /// The filled slots, to empty them.
    filled: Vec<u32>,
}

#[derive(Clone, Copy)]
struct Slot {
    hash: u64,
    inst: u32,
    block: u32,
}

const EMPTY: Slot = Slot {
    hash: 0,
    inst: u32::MAX,
    block: 0,
};

impl Keyed {
    fn clear(&mut self) {
        for &s in &self.filled {
            self.slots[s as usize] = EMPTY;
        }
        self.filled.clear();
    }

    /// Room for `n` more entries.
    fn reserve(&mut self, n: usize) {
        let want = (self.filled.len() + n) * 2;
        if want > self.slots.len() {
            self.grow(want);
        }
    }

    /// The slots grown to a power of two of at least `n`, the entries
    /// placed again.
    fn grow(&mut self, n: usize) {
        let n = n.next_power_of_two().max(16);
        let old = std::mem::replace(&mut self.slots, vec![EMPTY; n]);
        self.filled.clear();
        for s in old.into_iter().filter(|s| s.inst != u32::MAX) {
            let mut at = self.start(s.hash);
            while self.slots[at].inst != u32::MAX {
                at = (at + 1) & (n - 1);
            }
            self.slots[at] = s;
            self.filled.push(at as u32);
        }
    }

    /// Where probing for `hash` starts: its high bits after a multiply.
    fn start(&self, hash: u64) -> usize {
        let bits = self.slots.len().trailing_zeros();
        (hash.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - bits)) as usize
    }

    /// The entry of a key whose hash is `hash` (`same(j)`: whether
    /// instruction `j`'s key is that key), or, if it has none, `None` and a
    /// new entry of instruction `inst` in block `block`.
    fn entry(
        &mut self,
        hash: u64,
        inst: u32,
        block: usize,
        same: impl Fn(u32) -> bool,
    ) -> Option<&mut Slot> {
        if (self.filled.len() + 1) * 2 > self.slots.len() {
            self.grow((self.filled.len() + 1) * 2);
        }
        let mask = self.slots.len() - 1;
        let mut at = self.start(hash);
        loop {
            let s = self.slots[at];
            if s.inst == u32::MAX {
                self.slots[at] = Slot {
                    hash,
                    inst,
                    block: block as u32,
                };
                self.filled.push(at as u32);
                return None;
            }
            if s.hash == hash && same(s.inst) {
                return Some(&mut self.slots[at]);
            }
            at = (at + 1) & mask;
        }
    }
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.
#[derive(PartialEq)]
struct Tree {
    order: Vec<usize>,
    children: Vec<Vec<usize>>,
    /// Per block: the reached blocks that branch to it, once per edge.
    preds: Vec<Vec<usize>>,
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

/// What holds in the block being walked: values that are a known bit there,
/// and comparisons (by their operands) with a known outcome.
#[derive(Default)]
struct Facts {
    bits: FxMap<V, bool>,
    compares: FxMap<(u8, V, V), bool>,
}

/// What the rounds of [`Module::merge`] in one [`Module::optimise`] share.
/// The tables are emptied each round and keep their room; none is ever
/// iterated, so neither their room nor their order reaches the output. The
/// calls' effects stay: no round changes the functions. The dominator tree
/// is made from the blocks' successors alone, which `merge` leaves as they
/// are (it changes branch conditions, not targets): it stays until
/// [`Module::prune`] changes a branch.
#[derive(Default)]
struct Rounds {
    effects: Vec<Effect>,
    tree: Option<Tree>,
    known: Keyed,
    read: Keyed,
    joins: FxMap<Vec<(usize, V)>, V>,
}

/// The facts a block added, to forget when its part of the tree is done.
#[derive(Default)]
struct Learned {
    bits: Vec<V>,
    compares: Vec<(u8, V, V)>,
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

/// `x` of `bits` bits as a signed number.
fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

/// What `v` stands for after the replacements so far.
fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// What a call does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer and texture reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Stores, atomics, barriers, outputs, discards: always kept.
    Writes,
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer or resize a resource.
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy") || name.starts_with("getDimensions") =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

impl Module {
    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one), and
    /// the phase-4 passes `extra` names (only with [`DEAD`] and [`FOLD`]).
    pub(crate) fn optimise(&mut self, passes: u32, extra: &Extra) {
        debug_assert!(
            extra.passes & !PHASE4 == 0
                && (extra.passes == 0 || passes & (DEAD | FOLD) == DEAD | FOLD),
            "phase-4 passes {:#x} with {passes:#x}",
            extra.passes
        );
        if passes & (FOLD | REUSE | FACTS | LOADS | FIXED) != 0 {
            // Values merged in one round can make two joins the same in
            // the next (a loop's registers that only go round), and a
            // branch that goes one way leaves blocks with one way in.
            let mut rounds = Rounds {
                effects: self.effects(),
                ..Rounds::default()
            };
            for _ in 0..4 {
                let mut changed = self.merge(passes, &mut rounds);
                if passes & FOLD != 0 && self.prune() {
                    // A branch went one way: another tree.
                    rounds.tree = None;
                    changed = true;
                }
                if !changed {
                    break;
                }
            }
        }
        // (Phase 4, in this order, each where its bit is set: the thread's
        // joins, guard runs, fault batches, flattening, hoisting, late
        // inputs; then one more merge and prune round if any changed.)
        if passes & DEAD != 0 {
            self.drop_dead();
        }
        // Phase 4, last: the blocks left empty.
        if extra.passes & EDGE_BLOCKS != 0 {
            self.drop_forwarders(extra.edge_level >= 2);
        }
    }

    /// Loops whose iteration limit (the test the lowering adds at an unconditional back edge,
    /// [`Module::limited_latch`]) leaves the program from the latch (`lower.rs` `abort_block`, a
    /// return) get one block both ways out lead to: the loop's own exit edge and every edge of
    /// the loop into that return (its latch's, and those of the loops in it) go to a new block,
    /// from which a lane the limit stopped still leaves the program and the others go on to the
    /// exit. Where the loop has one exit edge whose block dominates the latch and every such
    /// edge, and leads to no loop header. Returns how many loops changed.
    ///
    /// The return was the loop's second way out, so the block after the loop did not
    /// post-dominate it and the host compiler did not bring the lanes together there: lanes that
    /// left the loop early ran the wave operations after it (a ballot, a first-lane read) without
    /// the lanes still in it. The console leaves such a loop as one wave. In the water's tile
    /// lists (`TV_GenerateTiles` in `by_hash`, a wave64 program run as two host waves)
    /// each half then counted part of its lanes and both wrote over the same places of the
    /// list: 8x4-tile blocks of the water had no light through it (VIctory, run wt1 and its
    /// replay; here that program has a fix of its own, `by_hash/code.rs`).
    ///
    /// A lane the limit stops leaves the program as before. (Letting it go on to the exit
    /// instead, with undefined values, lit the hair of the opening's cell orange: VIctory's run
    /// ff1.) Run when `LARP_LOOP_ONE_EXIT=1` (`emit::loop_one_exit`); ported from VIctory
    /// (AnyXbox nb3/ports 6b383feb, ce677898).
    pub(crate) fn one_loop_exit(&mut self) -> usize {
        // Inner loops first, so that an outer one finds their ways into the return.
        let depth_first = {
            let tree = self.dominator_tree();
            let mut depth = vec![0usize; self.blocks.len()];
            for &b in &tree.order {
                for &c in &tree.children[b] {
                    depth[c] = depth[b] + 1;
                }
            }
            let mut latches: Vec<(usize, usize)> = self
                .limited
                .iter()
                .filter_map(|&l| match self.blocks[l].term {
                    Some(Term::CondBr(_, header, _)) => Some((depth[header], l)),
                    _ => None,
                })
                .collect();
            latches.sort_by(|a, b| b.cmp(a));
            latches.into_iter().map(|(_, l)| l).collect::<Vec<_>>()
        };
        let mut changed = 0;
        for latch in depth_first {
            let tree = self.dominator_tree();
            let n = self.blocks.len();
            // Entry and exit numbers in the dominator tree: `a` dominates `b` when `b`'s lie
            // within `a`'s.
            let (mut pre, mut post) = (vec![usize::MAX; n], vec![0usize; n]);
            let mut clock = 0;
            let mut stack = vec![(0usize, 0usize)];
            if n > 0 {
                pre[0] = 0;
            }
            while let Some(top) = stack.last_mut() {
                let (b, k) = *top;
                top.1 += 1;
                match tree.children[b].get(k) {
                    Some(&c) => {
                        clock += 1;
                        pre[c] = clock;
                        stack.push((c, 0));
                    }
                    None => {
                        clock += 1;
                        post[b] = clock;
                        stack.pop();
                    }
                }
            }
            let dominates = |a: usize, b: usize| {
                pre[a] != usize::MAX && pre[b] != usize::MAX && pre[a] <= pre[b] && post[b] <= post[a]
            };
            let Some(Term::CondBr(_, header, abort)) = self.blocks[latch].term else {
                continue;
            };
            if !dominates(header, latch) || header == abort || !matches!(self.blocks[abort].term, Some(Term::Ret)) {
                continue;
            }
            // The natural loop of the back edge: the header and what reaches the latch without it.
            let mut body = vec![false; n];
            body[header] = true;
            let mut work = vec![latch];
            while let Some(b) = work.pop() {
                if !body[b] {
                    body[b] = true;
                    work.extend(tree.preds[b].iter().copied());
                }
            }
            // The loop's ways out: into the return (a lane the limit stopped, here or in a loop
            // inside), and the others.
            let (mut exits, mut stops, mut twice) = (Vec::new(), Vec::new(), false);
            for b in (0..n).filter(|&b| body[b]) {
                let to = successors(self.blocks[b].term);
                twice |= to.iter().filter(|&&s| s == abort).count() > 1;
                for &s in to.iter() {
                    if s == abort {
                        stops.push(b);
                    } else if !body[s] {
                        exits.push((b, s));
                    }
                }
            }
            let [(exiting, exit)] = exits[..] else { continue };
            let header_of_loop = tree.preds[exit].iter().any(|&p| dominates(exit, p));
            // (A join takes one value from a block: the exiting block must not stop lanes too.)
            if twice
                || header_of_loop
                || stops.contains(&exiting)
                || !stops.iter().all(|&b| dominates(exiting, b))
            {
                continue;
            }
            // The block both ways out lead to, and whether the limit stopped the lane.
            let i1 = self.int(1);
            let meet = self.new_block();
            let stopped = self.phi(meet, i1);
            let (no, yes) = (self.bool(false), self.bool(true));
            let mut incoming = vec![(no, exiting)];
            incoming.extend(stops.iter().map(|&b| (yes, b)));
            self.set_phi(stopped, incoming);
            self.terminate(meet, Term::CondBr(stopped, abort, exit));
            let redirect = |term: Option<Term>, from: usize| match term {
                Some(Term::Br(t)) if t == from => Some(Term::Br(meet)),
                Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(
                    c,
                    if t == from { meet } else { t },
                    if f == from { meet } else { f },
                )),
                t => t,
            };
            self.blocks[exiting].term = redirect(self.blocks[exiting].term, exit);
            for &b in &stops {
                self.blocks[b].term = redirect(self.blocks[b].term, abort);
            }
            // What the exit joined from the exiting block it now joins from the meeting.
            for k in 0..self.blocks[exit].phis.len() {
                let i = self.blocks[exit].phis[k] as usize;
                if let Op::Phi(incoming) = &mut self.insts[i].op {
                    for (_, from) in incoming.iter_mut().filter(|(_, from)| *from == exiting) {
                        *from = meet;
                    }
                }
            }
            debug_assert!(matches!(self.blocks[latch].term, Some(Term::CondBr(_, h, m)) if h == header && m == meet));
            changed += 1;
        }
        changed
    }


    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
        }
        Tree {
            order,
            children,
            preds,
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, v: V, holds: bool, facts: &mut Facts, learned: &mut Learned, depth: u32) {
        let V::Inst(i) = v else { return };
        if facts.bits.contains_key(&v) {
            return;
        }
        facts.bits.insert(v, holds);
        learned.bits.push(v);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, a, b) if holds => {
                self.learn(a, true, facts, learned, depth - 1);
                self.learn(b, true, facts, learned, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !holds => {
                self.learn(a, false, facts, learned, depth - 1);
                self.learn(b, false, facts, learned, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(x, holds != (k != 0), facts, learned, depth - 1);
            }
            // The opposite comparison of the same operands.
            Op::Cmp(p, a, b) => {
                let key = (opposite(p), a, b);
                if let std::collections::hash_map::Entry::Vacant(e) = facts.compares.entry(key) {
                    e.insert(!holds);
                    learned.compares.push(key);
                }
            }
            _ => {}
        }
    }

    fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    /// An integer constant's width and value (the bits of that width).
    fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    fn simplify(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => Some(a),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(b),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(a),
                    (Bin::Mul, Some(1), _) => Some(b),
                    (Bin::Mul | Bin::And, _, Some(0)) => Some(b),
                    (Bin::Mul | Bin::And, Some(0), _) => Some(a),
                    (Bin::And, _, Some(m)) if m == all => Some(a),
                    (Bin::And, Some(m), _) if m == all => Some(b),
                    (Bin::Or, _, Some(m)) if m == all => Some(b),
                    (Bin::Or, Some(m), _) if m == all => Some(a),
                    (Bin::And | Bin::Or, _, _) if a == b => Some(a),
                    _ => None,
                }
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                let (V::Const(x), V::Const(y)) = (a, b) else {
                    return None;
                };
                let (Const::Float(x), Const::Float(y)) =
                    (&self.consts[x as usize].1, &self.consts[y as usize].1)
                else {
                    return None;
                };
                let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                let unordered = x.is_nan() || y.is_nan();
                // Bits 0-2 of a predicate: equal, greater, less; bit 3:
                // or unordered.
                let holds = if unordered {
                    p & 8 != 0
                } else {
                    (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                };
                Some(self.bool(holds))
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bits: u32| {
                    let (sx, sy) = (signed(bits, x), signed(bits, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                    return Some(self.bool(holds(x, y, bits)));
                }
                if a == b {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                // A bit widened and tested again is the bit.
                if p == pred::NE
                    && self.int_k(b).is_some_and(|k| k.1 == 0)
                    && let V::Inst(z) = a
                    && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                None
            }
            Op::Select(c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                // Under the same condition an inner select is one of its
                // operands (two guarded writes of one register in a row).
                let mut inner = false;
                while let V::Inst(x) = t
                    && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(x) = f
                    && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(1)
                    && self.int_k(t).is_some_and(|k| k.1 == 1)
                    && self.int_k(f).is_some_and(|k| k.1 == 0)
                {
                    return Some(c);
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            Op::Cast(op, x) => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        // There and back: the bits are the same.
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        let V::Const(c) = x else { return None };
                        let to_float = matches!(self.types[ty.0 as usize], TypeDef::Float);
                        match self.consts[c as usize].1 {
                            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                                Some(self.f32(bits as u32))
                            }
                            Const::Float(bits) if self.int_bits(ty) == Some(32) => {
                                Some(self.int_const(ty, i64::from(bits as i32)))
                            }
                            _ => None,
                        }
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        // Widened and narrowed again.
                        if op == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// What kind of instruction `i` is for merging.
    fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                // A constant table reads the same whatever is stored.
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() => Effect::Pure,
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, _) => effects[*f as usize],
        }
    }

    /// Whether the program holds a store to a buffer or an atomic (texture
    /// stores change no buffer).
    fn stores_to_buffers(&self) -> bool {
        // (each function's name read once)
        let stores: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                name.starts_with("bufferStore")
                    || name.starts_with("rawBufferStore")
                    || name.starts_with("atomic")
            })
            .collect();
        stores.contains(&true)
            && self
                .blocks
                .iter()
                .flat_map(|blk| &blk.body)
                .any(|&i| matches!(self.insts[i as usize].op, Op::Call(f, _) if stores[f as usize]))
    }

    /// [`FIXED`]: whether `i` reads a buffer the program cannot change:
    /// any buffer read where the program stores to none (`every`), else a
    /// read of one of the host's own tables, which no view of the title's
    /// lies in.
    fn fixed_read(&self, i: u32, every: bool) -> bool {
        let call = |v: V, name: &str| -> Option<&[V]> {
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (self.funcs[*f as usize].name == name).then_some(&args[..])
        };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        let name = self.funcs[*f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        if !(name.starts_with("rawBufferLoad") || name.starts_with("bufferLoad")) {
            return false;
        }
        if every {
            return true;
        }
        // The handle's binding: (first, last, space, class), class 0 an SRV.
        let binding = || -> Option<bool> {
            let annotated = call(*args.get(1)?, "dx.op.annotateHandle")?;
            let made = call(*annotated.get(1)?, "dx.op.createHandleFromBinding")?;
            let V::Const(bind) = *made.get(1)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return None;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
            Some(tables.contains(&field(0)?) && field(2)? == u64::from(ROOT_CBV_SPACE) && field(3)? == 0)
        };
        binding().unwrap_or(false)
    }

    fn key(&self, i: u32) -> Option<Key<'_>> {
        let inst = &self.insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                // Integer sums, products and bit operations whichever way
                // round; float ones as written (which NaN an operation of
                // two NaNs gives is the hardware's choice by operand).
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.int_bits(inst.ty).is_some();
                let (a, b) = if commutes && b < a {
                    (*b, *a)
                } else {
                    (*a, *b)
                };
                Key::Bin(*op as u8, a, b)
            }
            Op::Cast(op, v) => Key::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => Key::Cmp(*p, *a, *b),
            Op::Select(c, t, f) => Key::Select(*c, *t, *f),
            Op::Extract(a, n) => Key::Extract(*a, *n),
            Op::Call(f, args) => Key::Call(*f, args),
            Op::Gep(ty, p, idx) => Key::Gep(*ty, *p, idx),
            Op::Load(p) => Key::Load(*p),
            _ => return None,
        })
    }

    /// [`FOLD`], [`REUSE`], [`FACTS`], [`LOADS`] and [`FIXED`]: one walk over the
    /// dominator tree, a round of `rounds`. Returns whether anything changed.
    fn merge(&mut self, passes: u32, rounds: &mut Rounds) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let effects: &[Effect] = &rounds.effects;
        let tree: &Tree = rounds.tree.get_or_insert_with(|| self.dominator_tree());
        debug_assert!(
            *tree == self.dominator_tree(),
            "the tree of an earlier round is not this one's"
        );
        let (known, read, joins) = (&mut rounds.known, &mut rounds.read, &mut rounds.joins);
        let fixed = (passes & FIXED != 0).then(|| !self.stores_to_buffers());
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one) {
                            repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far):
        // by key, the instruction and the block that computed it. An entry counts
        // while its block is `open` (on the tree's path from the entry to
        // the block being walked); one whose block was left is as gone, and
        // the next insert of its key replaces it. Room for an entry per
        // instruction (each adds one at most): it never grows while filled.
        // (Only REUSE and FIXED make a value unchanging.)
        known.clear();
        if passes & (REUSE | FIXED) != 0 {
            known.reserve(self.blocks.iter().map(|blk| blk.body.len()).sum());
        }
        let mut open = vec![false; self.blocks.len()];
        let mut facts = Facts::default();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(usize, Learned),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(b, learned) => {
                    open[b] = false;
                    for v in learned.bits {
                        facts.bits.remove(&v);
                    }
                    for k in learned.compares {
                        facts.compares.remove(&k);
                    }
                    continue;
                }
            };
            open[b] = true;
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            let mut learned = Learned::default();
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(resolve(&repl, c), b == t, &mut facts, &mut learned, 8);
            }
            let known_bit = |facts: &Facts, v: V| {
                if facts.bits.is_empty() {
                    return v;
                }
                match facts.bits.get(&v) {
                    Some(true) => yes,
                    Some(false) => no,
                    None => v,
                }
            };
            // `read`: the reads of the block being walked since its last
            // store.
            read.clear();
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                joins.clear();
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut key: Vec<(usize, V)> = Vec::with_capacity(incoming.len() + 1);
                    key.extend(incoming.iter().map(|&(v, from)| (from, resolve(&repl, v))));
                    key.sort();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match joins.entry(key) {
                        Entry::Occupied(first) => {
                            repl[p as usize] = Some(*first.get());
                            changed = true;
                        }
                        Entry::Vacant(slot) => {
                            slot.insert(V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&repl, v);
                    let bit = known_bit(&facts, v);
                    changed |= bit != v;
                    bit
                });
                if let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&(p, x, y))
                {
                    repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                if passes & FOLD != 0
                    && let Some(v) = self.simplify(i, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                let class = self.class(effects, i);
                let unchanging = match class {
                    Effect::Pure => passes & REUSE != 0,
                    Effect::Reads => fixed.is_some_and(|every| self.fixed_read(i, every)),
                    _ => false,
                };
                // Reads of memory, and wave operations (the same lanes run
                // the whole block): the block's own earlier one.
                let loads = passes & LOADS != 0 && matches!(class, Effect::Reads | Effect::Lanes);
                // An unchanging value goes in `known` alone: an instruction
                // with its key is unchanging too (the key gives the class and
                // the buffer read), so an earlier one in this block is in
                // `known` with this open block and `read` could hold nothing
                // more. (Each table looked up once.)
                if (unchanging || loads)
                    && let Some(key) = self.key(i)
                {
                    let same = |j: u32| self.key(j) == Some(key);
                    let first = if unchanging {
                        match known.entry(key.hash(), i, b, same) {
                            Some(entry) if open[entry.block as usize] => Some(entry.inst),
                            Some(entry) => {
                                // The one stored was of a block left (its
                                // key is this one: this instruction stands
                                // for it now).
                                (entry.inst, entry.block) = (i, b as u32);
                                None
                            }
                            None => None,
                        }
                    } else {
                        read.entry(key.hash(), i, b, same).map(|entry| entry.inst)
                    };
                    if let Some(first) = first {
                        repl[i as usize] = Some(V::Inst(first));
                        changed = true;
                        continue;
                    }
                }
                if class == Effect::Writes {
                    read.clear();
                }
                kept.push(i);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = known_bit(&facts, resolve(&repl, c));
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(b, learned));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    fn prune(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[b].term = Some(Term::Br(taken));
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    /// Whether instruction `i` must stay whatever reads it.
    fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    /// [`DEAD`]: keeps the instructions with an effect, the branch
    /// conditions, and what they read, transitively; the rest leave their
    /// blocks. Blocks no branch reaches are emptied (they are not written).
    fn drop_dead(&mut self) {
        let effects = self.effects();
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(&effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
        self.drop_unused_functions();
        self.drop_unused_tables();
    }

    /// [`EDGE_BLOCKS`]: a block left empty between one side of a branch and
    /// a join (the lowering's block for an edge into a join, `lower.rs`
    /// `edge`, where nothing it computed for the edge is read) goes: the
    /// branch goes to the join, whose joins take that side's value from the
    /// branching block. Not a loop's preheader or a block that leaves a loop
    /// (DXC's dedicated exits), nor one whose branch's other side goes to the
    /// same join (a branch with both sides one block), nor a latch of
    /// [`Module::limited_latch`]. With `merge_pairs`, a block whose one way
    /// in is from a block that leads only to it (and that is no loop header)
    /// also becomes that block's end: its joins of one value give the value,
    /// and the blocks after it join from that block. No instruction moves to
    /// another path, and a block that goes is no longer reached (and not
    /// written). Runs after [`DEAD`], so a block is empty when nothing reads
    /// what it computed. Returns whether a block went.
    fn drop_forwarders(&mut self, merge_pairs: bool) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        #[cfg(debug_assertions)]
        let whole = self.check_blocks().is_ok();
        let n = self.blocks.len();
        let (rpo, mut preds, idom) = self.analyze();
        let dom = Dominance::new(&idom);
        // Loop headers, and per block the headers of the natural loops it
        // lies in (the header, and what reaches a back edge without it).
        let mut is_header = vec![false; n];
        let mut loops: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut seen = vec![usize::MAX; n];
        for &h in &rpo {
            let mut work: Vec<usize> = preds[h]
                .iter()
                .copied()
                .filter(|&u| dom.dominates(h, u))
                .collect();
            if work.is_empty() {
                continue;
            }
            is_header[h] = true;
            seen[h] = h;
            loops[h].push(h);
            while let Some(b) = work.pop() {
                if seen[b] != h {
                    seen[b] = h;
                    loops[b].push(h);
                    work.extend(preds[b].iter().copied());
                }
            }
        }
        // (the joins of one value of merged blocks: their value)
        let mut repl: Vec<Option<V>> = Vec::new();
        let mut changed = false;
        loop {
            let mut round = false;
            for &b in &rpo {
                let [p] = preds[b][..] else { continue };
                if b == 0 || p == b {
                    continue;
                }
                match (self.blocks[p].term, self.blocks[b].term) {
                    (Some(Term::CondBr(c, x, y)), Some(Term::Br(t))) => {
                        let other = if x == b { y } else { x };
                        let blk = &self.blocks[b];
                        if t == b
                            || other == t
                            || !blk.phis.is_empty()
                            || !blk.body.is_empty()
                            || is_header[t]
                            || self.limited.contains(&b)
                            || !loops[p].iter().all(|h| loops[t].contains(h))
                        {
                            continue;
                        }
                        let to = |s: usize| if s == b { t } else { s };
                        self.blocks[p].term = Some(Term::CondBr(c, to(x), to(y)));
                        self.join_from(t, b, p);
                        for q in preds[t].iter_mut().filter(|q| **q == b) {
                            *q = p;
                        }
                    }
                    (Some(Term::Br(_)), Some(term)) if merge_pairs && !is_header[b] => {
                        // (one edge in: a join here has one value, or is no
                        // join of this block's edges)
                        let mut ones = Vec::new();
                        for &phi in &self.blocks[b].phis {
                            let one = match &self.insts[phi as usize].op {
                                Op::Phi(incoming) => match incoming[..] {
                                    [(v, q)] if q == p => Some(v),
                                    _ => None,
                                },
                                _ => None,
                            };
                            let Some(v) = one else { break };
                            ones.push((phi, v));
                        }
                        if ones.len() != self.blocks[b].phis.len() {
                            continue;
                        }
                        if !ones.is_empty() {
                            repl.resize(self.insts.len(), None);
                            // A join whose value is itself, at once or
                            // through this block's other joins (only a
                            // module that is not whole has one): the block
                            // stays. (None of them is replaced yet, so a
                            // value that leads back to one ends at it.)
                            let mut assigned = 0;
                            for &(phi, v) in &ones {
                                if resolve(&repl, v) == V::Inst(phi) {
                                    break;
                                }
                                repl[phi as usize] = Some(v);
                                assigned += 1;
                            }
                            if assigned != ones.len() {
                                for &(phi, _) in &ones[..assigned] {
                                    repl[phi as usize] = None;
                                }
                                continue;
                            }
                        }
                        self.blocks[b].phis.clear();
                        let body = std::mem::take(&mut self.blocks[b].body);
                        self.blocks[p].body.extend(body);
                        self.blocks[p].term = Some(term);
                        for &s in successors(Some(term)).iter() {
                            if s != b {
                                self.join_from(s, b, p);
                            }
                            for q in preds[s].iter_mut().filter(|q| **q == b) {
                                *q = p;
                            }
                        }
                        for l in self.limited.iter_mut().filter(|l| **l == b) {
                            *l = p;
                        }
                    }
                    _ => continue,
                }
                preds[b].clear();
                round = true;
            }
            if !round {
                break;
            }
            changed = true;
        }
        if repl.iter().any(Option::is_some) {
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for blk in blocks {
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
                }
            }
        }
        #[cfg(debug_assertions)]
        if changed
            && whole
            && let Err(e) = self.check_blocks()
        {
            panic!("EDGE_BLOCKS: {e}");
        }
        changed
    }

    /// The joins of block `to` that took a value from block `from` take it
    /// from block `instead`.
    fn join_from(&mut self, to: usize, from: usize, instead: usize) {
        for k in 0..self.blocks[to].phis.len() {
            let phi = self.blocks[to].phis[k] as usize;
            if let Op::Phi(incoming) = &mut self.insts[phi].op {
                for x in incoming.iter_mut().filter(|x| x.1 == from) {
                    x.1 = instead;
                }
            }
        }
    }

    /// The self-check after a pass that changes the blocks (debug builds):
    /// every reached block ends, each of its joins takes one value per edge
    /// into it, and every value is computed where it is read (above the
    /// reader in its block, or in a block that dominates the reader's; a
    /// join's value at the end of the block its edge leaves).
    #[cfg(any(test, debug_assertions))]
    fn check_blocks(&self) -> Result<(), String> {
        let (rpo, preds, idom) = self.analyze();
        let dom = Dominance::new(&idom);
        // Per instruction: its block and place (joins 0, the body from 1).
        let mut at = vec![(usize::MAX, 0usize); self.insts.len()];
        for &b in &rpo {
            for &p in &self.blocks[b].phis {
                at[p as usize] = (b, 0);
            }
            for (k, &i) in self.blocks[b].body.iter().enumerate() {
                at[i as usize] = (b, k + 1);
            }
        }
        let computed = |v: V, b: usize, place: usize| match v {
            V::Inst(d) => {
                let (db, dk) = at[d as usize];
                db != usize::MAX
                    && (if db == b {
                        dk < place
                    } else {
                        dom.dominates(db, b)
                    })
            }
            _ => true,
        };
        for &b in &rpo {
            let blk = &self.blocks[b];
            let mut edges = preds[b].clone();
            edges.sort_unstable();
            for &p in &blk.phis {
                let Op::Phi(incoming) = &self.insts[p as usize].op else {
                    return Err(format!("%{p} among block {b}'s joins is no join"));
                };
                let mut from: Vec<usize> = incoming.iter().map(|x| x.1).collect();
                from.sort_unstable();
                if from != edges {
                    return Err(format!(
                        "join %{p} of block {b} from {from:?}, its edges from {edges:?}"
                    ));
                }
                if let Some(&(v, q)) = incoming.iter().find(|&&(v, q)| !computed(v, q, usize::MAX))
                {
                    return Err(format!(
                        "join %{p} of block {b} takes {v:?} from block {q}, which does not have it"
                    ));
                }
            }
            for (k, &i) in blk.body.iter().enumerate() {
                let mut whole = true;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    whole &= computed(v, b, k + 1)
                });
                if !whole {
                    return Err(format!(
                        "%{i} in block {b} reads a value not computed above it"
                    ));
                }
            }
            match blk.term {
                None => return Err(format!("block {b} without an end")),
                Some(Term::CondBr(c, ..)) if !computed(c, b, usize::MAX) => {
                    return Err(format!(
                        "block {b} branches on a value not computed above it"
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        // The 64-bit integer type, if the module has one ([`Module::ty`] makes
        // each type once, so a type is it exactly when its number is).
        let i64t = self.type_ids.get(&TypeDef::Int(64)).map(|&t| Ty(t));
        let wide = |ty: Ty| Some(ty) == i64t;
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        // What a call of each function tells (each name read once).
        #[derive(Clone, Copy, PartialEq)]
        enum Called {
            Other,
            Wave,
            HeapHandle,
            Atomic64,
            TypedLoad,
        }
        let called: Vec<Called> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                if name.starts_with("wave") || name.starts_with("quad") {
                    Called::Wave
                } else if name == "createHandleFromHeap" {
                    Called::HeapHandle
                } else if name.starts_with("atomic") && name.ends_with(".i64") {
                    Called::Atomic64
                } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                    Called::TypedLoad
                } else {
                    Called::Other
                }
            })
            .collect();
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                if i64t.is_some() && !u.int64 {
                    u.int64 |= wide(inst.ty);
                    for_each_operand(&inst.op, |v| u.int64 |= wide(self.type_of(v)));
                }
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                match called[*f as usize] {
                    Called::Wave => u.wave_ops = true,
                    Called::HeapHandle => match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    },
                    Called::Atomic64 => u.atomic64 = true,
                    Called::TypedLoad => {
                        u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                            |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                        );
                    }
                    Called::Other => {}
                }
            }
        }
        u
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        let renumber = |v: V| match v {
            V::Global(g) if used[g as usize] => V::Global(new[g as usize]),
            v => v,
        };
        for inst in &mut self.insts {
            map_operands(&mut inst.op, renumber);
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        // (their functions' numbers changed)
        self.dx_ops.clear();
        // Instructions that left their block keep a stale number: nothing
        // reads them again.
        for inst in &mut self.insts {
            if let Op::Call(f, _) = &mut inst.op
                && used[*f as usize]
            {
                *f = new[*f as usize];
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `main` with one block, and a function that reads and one that
    /// writes.
    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit { m, b, reads, writes }
    }

    /// A loop that leaves the program at its iteration limit (`one_loop_exit`) gets one block
    /// both its exit edge and its latch's way into the return lead to, which sends a lane the
    /// limit stopped on to the return and the others to the exit; a loop with two exits keeps
    /// the return.
    #[test]
    fn a_limited_loop_leaves_through_its_own_exit() {
        for exits in [1, 2] {
            let Kit { mut m, b, reads, writes } = kit();
            let i32t = m.int(32);
            let (zero, one) = (m.i32(0), m.i32(1));
            let (head, latch, exit, abort) = (m.new_block(), m.new_block(), m.new_block(), m.new_block());
            m.terminate(b, Term::Br(head));
            let count = m.phi(head, i32t);
            let value = m.call(head, reads, vec![count, one]);
            let done = m.cmp(head, pred::IULT, value, one);
            m.terminate(head, Term::CondBr(done, exit, latch));
            let next = m.bin(latch, Bin::Add, count, one);
            let limit = m.i32(4096);
            let ok = m.cmp(latch, pred::IULT, next, limit);
            let other = if exits == 2 {
                // A second way out, from the latch's own block.
                let (side, more) = (m.new_block(), m.new_block());
                let far = m.cmp(latch, pred::IULT, value, zero);
                m.terminate(latch, Term::CondBr(far, side, more));
                m.terminate(side, Term::Ret);
                more
            } else {
                latch
            };
            m.terminate(other, Term::CondBr(ok, head, abort));
            m.limited_latch(other);
            m.set_phi(count, vec![(zero, b), (next, other)]);
            let joined = m.phi(exit, i32t);
            m.set_phi(joined, vec![(value, head)]);
            m.call(exit, writes, vec![joined, one]);
            m.terminate(exit, Term::Ret);
            m.terminate(abort, Term::Ret);
            let V::Inst(j) = joined else { unreachable!() };
            if exits == 1 {
                assert_eq!(m.one_loop_exit(), 1);
                let Some(Term::CondBr(_, h, meet)) = m.blocks[latch].term else { panic!("the latch") };
                assert_eq!(h, head);
                assert!(matches!(m.blocks[head].term, Some(Term::CondBr(_, t, f)) if t == meet && f == latch));
                assert!(matches!(m.blocks[meet].term, Some(Term::CondBr(_, t, f)) if t == abort && f == exit));
                let &[stopped] = &m.blocks[meet].phis[..] else { panic!("one join") };
                assert!(matches!(&m.insts[stopped as usize].op, Op::Phi(incoming)
                    if incoming.iter().map(|&(_, b)| b).collect::<Vec<_>>() == [head, latch]));
                assert!(matches!(&m.insts[j as usize].op, Op::Phi(incoming) if incoming[..] == [(value, meet)]));
            } else {
                assert_eq!(m.one_loop_exit(), 0);
                assert!(matches!(m.blocks[other].term, Some(Term::CondBr(_, _, x)) if x == abort));
                assert!(matches!(&m.insts[j as usize].op, Op::Phi(incoming) if incoming.len() == 1));
            }
            m.write().expect("a module the test made whole");
        }
    }

    /// `k.b` branches on a read to `fwd` (empty, on to `join`) and to
    /// `other` (a read, on to `join`); `join` joins the two reads and
    /// writes the join. Returns `fwd`, `other`, `join`, the join and the
    /// first read.
    fn forwarded(k: &mut Kit) -> (usize, usize, usize, V, V) {
        let m = &mut k.m;
        let i32t = m.int(32);
        let one = m.i32(1);
        let (fwd, other, join) = (m.new_block(), m.new_block(), m.new_block());
        let x = m.call(k.b, k.reads, vec![one, one]);
        let c = m.cmp(k.b, pred::EQ, x, one);
        m.terminate(k.b, Term::CondBr(c, fwd, other));
        m.terminate(fwd, Term::Br(join));
        let y = m.call(other, k.reads, vec![x, one]);
        m.terminate(other, Term::Br(join));
        let phi = m.phi(join, i32t);
        m.set_phi(phi, vec![(x, fwd), (y, other)]);
        m.call(join, k.writes, vec![phi, one]);
        m.terminate(join, Term::Ret);
        (fwd, other, join, phi, x)
    }

    /// The blocks the incoming values of join `phi` come from.
    fn joined_from(m: &Module, phi: V) -> Vec<usize> {
        let V::Inst(p) = phi else { panic!("a join") };
        let Op::Phi(incoming) = &m.insts[p as usize].op else {
            panic!("a join")
        };
        incoming.iter().map(|x| x.1).collect()
    }

    /// [`EDGE_BLOCKS`] (through `optimise`): the empty block between the
    /// branch and the join goes, and the join takes its value from the
    /// branching block; without the bit, the module keeps it.
    #[test]
    fn an_empty_forwarder_goes() {
        for extra in [
            Extra::default(),
            Extra {
                passes: EDGE_BLOCKS,
                edge_level: 1,
            },
        ] {
            let mut k = kit();
            let (fwd, other, join, phi, _) = forwarded(&mut k);
            let b = k.b;
            let m = &mut k.m;
            m.optimise(MODULE, &extra);
            if extra.passes == 0 {
                assert!(
                    matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == fwd && f == other)
                );
                assert!(m.reached()[fwd]);
                assert_eq!(joined_from(m, phi), [fwd, other]);
            } else {
                assert!(
                    matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == join && f == other)
                );
                assert!(!m.reached()[fwd]);
                assert_eq!(joined_from(m, phi), [b, other]);
            }
            m.check_blocks().expect("a whole module");
            m.write().expect("a whole module");
        }
    }

    /// A forwarder to a forwarder: both go, the second once the first has.
    #[test]
    fn forwarders_in_a_row_go() {
        let mut k = kit();
        let (fwd, other, join, phi, _) = forwarded(&mut k);
        let b = k.b;
        let m = &mut k.m;
        let first = m.new_block();
        m.terminate(first, Term::Br(fwd));
        let Some(Term::CondBr(c, _, f)) = m.blocks[b].term else {
            unreachable!()
        };
        m.terminate(b, Term::CondBr(c, first, f));
        assert!(m.drop_forwarders(false));
        assert!(matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == join && f == other));
        let reached = m.reached();
        assert!(!reached[first] && !reached[fwd]);
        assert_eq!(joined_from(m, phi), [b, other]);
        m.check_blocks().expect("a whole module");
    }

    /// The blocks that stay: one whose branch's other side is the join
    /// too, one with an instruction, one with a join, a loop's preheader,
    /// a block that leaves a loop, a limited latch, one with two ways in,
    /// one after a block that leads only to it (at level 1).
    #[test]
    fn a_forwarder_that_is_more_stays() {
        let cases = [
            "other side",
            "instruction",
            "join",
            "preheader",
            "loop exit",
            "limited",
            "two ways in",
            "straight",
        ];
        for case in cases {
            let mut k = kit();
            let (fwd, other, join, phi, x) = forwarded(&mut k);
            let b = k.b;
            let m = &mut k.m;
            let i32t = m.int(32);
            let one = m.i32(1);
            let Some(Term::CondBr(c, _, _)) = m.blocks[b].term else {
                unreachable!()
            };
            match case {
                "other side" => {
                    m.terminate(b, Term::CondBr(c, fwd, join));
                    m.set_phi(phi, vec![(x, fwd), (one, b)]);
                }
                "instruction" => {
                    m.call(fwd, k.writes, vec![x, one]);
                }
                "join" => {
                    let j = m.phi(fwd, i32t);
                    m.set_phi(j, vec![(x, b)]);
                    let y = joined_from_value(m, phi, 1);
                    m.set_phi(phi, vec![(j, fwd), (y, other)]);
                }
                "preheader" => {
                    // `join` heads a loop of one block.
                    let V::Inst(p) = phi else { unreachable!() };
                    let next = m.bin(join, Bin::Add, phi, one);
                    let again = m.cmp(join, pred::IULT, next, one);
                    let out = m.new_block();
                    m.terminate(join, Term::CondBr(again, join, out));
                    m.terminate(out, Term::Ret);
                    let Op::Phi(incoming) = &mut m.insts[p as usize].op else {
                        unreachable!()
                    };
                    incoming.push((next, join));
                }
                "loop exit" => {
                    // A loop of `head` and its latch `other`, left by `fwd`.
                    let head = m.new_block();
                    m.terminate(b, Term::Br(head));
                    m.terminate(head, Term::CondBr(c, fwd, other));
                    m.terminate(other, Term::Br(head));
                    m.set_phi(phi, vec![(x, fwd)]);
                }
                "limited" => m.limited_latch(fwd),
                "two ways in" => {
                    let y = joined_from_value(m, phi, 1);
                    let d = m.cmp(other, pred::EQ, y, one);
                    m.terminate(other, Term::CondBr(d, fwd, join));
                    m.set_phi(phi, vec![(x, fwd), (y, other)]);
                }
                _ => {
                    m.terminate(b, Term::Br(fwd));
                    m.set_phi(phi, vec![(x, fwd)]);
                }
            }
            m.check_blocks()
                .unwrap_or_else(|e| panic!("{case}: the test's module: {e}"));
            let ends = |m: &Module| {
                format!("{:?}", m.blocks.iter().map(|b| b.term).collect::<Vec<_>>())
            };
            let before = ends(m);
            assert!(!m.drop_forwarders(false), "{case}");
            assert_eq!(ends(m), before, "{case}");
            assert!(m.reached()[fwd], "{case}");
        }
    }

    /// Incoming value `n` of join `phi`.
    fn joined_from_value(m: &Module, phi: V, n: usize) -> V {
        let V::Inst(p) = phi else { panic!("a join") };
        let Op::Phi(incoming) = &m.insts[p as usize].op else {
            panic!("a join")
        };
        incoming[n].0
    }

    /// Level 2: a block whose one way in is from a block that leads only to
    /// it becomes that block's end, its join of one value gives the value,
    /// and the joins after it take their values from that block.
    #[test]
    fn a_block_after_one_that_leads_only_to_it_joins_it() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let i32t = m.int(32);
        let one = m.i32(1);
        let (mid, end) = (m.new_block(), m.new_block());
        let x = m.call(b, reads, vec![one, one]);
        m.terminate(b, Term::Br(mid));
        let j = m.phi(mid, i32t);
        m.set_phi(j, vec![(x, b)]);
        let y = m.call(mid, reads, vec![j, one]);
        m.terminate(mid, Term::Br(end));
        let e = m.phi(end, i32t);
        m.set_phi(e, vec![(y, mid)]);
        let w = m.call(end, writes, vec![e, one]);
        m.terminate(end, Term::Ret);
        assert!(!m.drop_forwarders(false));
        assert!(m.drop_forwarders(true));
        assert!(matches!(m.blocks[b].term, Some(Term::Ret)));
        let reached = m.reached();
        assert!(!reached[mid] && !reached[end]);
        let (V::Inst(x), V::Inst(y), V::Inst(w)) = (x, y, w) else {
            unreachable!()
        };
        assert_eq!(m.blocks[b].body, [x, y, w]);
        assert!(
            matches!(&m.insts[y as usize].op, Op::Call(_, args) if args[..] == [V::Inst(x), one])
        );
        assert!(
            matches!(&m.insts[w as usize].op, Op::Call(_, args) if args[..] == [V::Inst(y), one])
        );
        m.check_blocks().expect("a whole module");
        m.write().expect("a whole module");
    }

    /// Level 2 through `optimise`, after level 1: the branch's empty side
    /// goes, and the join, whose one way in is then the other side's,
    /// is not merged (it has two).
    #[test]
    fn level_two_keeps_the_joins() {
        let mut k = kit();
        let (_, other, join, phi, _) = forwarded(&mut k);
        let b = k.b;
        let m = &mut k.m;
        m.optimise(
            MODULE,
            &Extra {
                passes: EDGE_BLOCKS,
                edge_level: 2,
            },
        );
        assert!(matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == join && f == other));
        assert_eq!(joined_from(m, phi), [b, other]);
        m.check_blocks().expect("a whole module");
        m.write().expect("a whole module");
    }

    /// Both sides of a branch empty and on to one join: the first walked
    /// (the false side, in reverse postorder) goes; the other stays, as the
    /// branch's other side is then the join.
    #[test]
    fn of_two_forwarders_to_one_join_the_first_goes() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (i32t, one) = (m.int(32), m.i32(1));
        let (yes, no, join) = (m.new_block(), m.new_block(), m.new_block());
        let x = m.call(b, reads, vec![one, one]);
        let c = m.cmp(b, pred::EQ, x, one);
        m.terminate(b, Term::CondBr(c, yes, no));
        m.terminate(yes, Term::Br(join));
        m.terminate(no, Term::Br(join));
        let phi = m.phi(join, i32t);
        m.set_phi(phi, vec![(x, yes), (one, no)]);
        m.call(join, writes, vec![phi, one]);
        m.terminate(join, Term::Ret);
        assert!(m.drop_forwarders(false));
        assert!(matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == yes && f == join));
        let reached = m.reached();
        assert!(reached[yes] && !reached[no]);
        assert_eq!(joined_from(&m, phi), [yes, b]);
        m.check_blocks().expect("a whole module");
        m.write().expect("a whole module");
    }

    /// Level 2: a latch whose one way in is from its header, which leads
    /// only to it, becomes the header's end: the loop is one block, its
    /// join takes the value from it, and a limited latch is that block.
    #[test]
    fn a_latch_after_its_header_joins_it() {
        for limited in [false, true] {
            let Kit {
                mut m,
                b,
                reads,
                writes,
            } = kit();
            let (i32t, zero, one) = (m.int(32), m.i32(0), m.i32(1));
            let (head, latch, exit) = (m.new_block(), m.new_block(), m.new_block());
            m.terminate(b, Term::Br(head));
            let count = m.phi(head, i32t);
            let value = m.call(head, reads, vec![count, one]);
            m.terminate(head, Term::Br(latch));
            let next = m.bin(latch, Bin::Add, count, value);
            let limit = m.i32(4096);
            let again = m.cmp(latch, pred::IULT, next, limit);
            m.terminate(latch, Term::CondBr(again, head, exit));
            m.set_phi(count, vec![(zero, b), (next, latch)]);
            m.call(exit, writes, vec![next, one]);
            m.terminate(exit, Term::Ret);
            if limited {
                m.limited_latch(latch);
            }
            m.check_blocks().expect("the test's module");
            assert!(!m.drop_forwarders(false), "limited {limited}");
            assert!(m.drop_forwarders(true), "limited {limited}");
            assert!(
                matches!(m.blocks[head].term, Some(Term::CondBr(c, t, f)) if c == again && t == head && f == exit)
            );
            assert!(!m.reached()[latch]);
            assert_eq!(joined_from(&m, count), [b, head]);
            let (V::Inst(v), V::Inst(n), V::Inst(a)) = (value, next, again) else {
                unreachable!()
            };
            assert_eq!(m.blocks[head].body, [v, n, a]);
            assert_eq!(m.limited, if limited { vec![head] } else { vec![] });
            m.check_blocks().expect("a whole module");
            m.write().expect("a whole module");
        }
    }

    /// Level 2: the value of a merged block's join of one value replaces
    /// the join in the branch that block ended with, and in every reader.
    #[test]
    fn a_branch_on_a_merged_join_branches_on_its_value() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (i1, i32t, one) = (m.int(1), m.int(32), m.i32(1));
        let (mid, yes, no) = (m.new_block(), m.new_block(), m.new_block());
        let x = m.call(b, reads, vec![one, one]);
        let c = m.cmp(b, pred::EQ, x, one);
        m.terminate(b, Term::Br(mid));
        let j = m.phi(mid, i1);
        m.set_phi(j, vec![(c, b)]);
        m.terminate(mid, Term::CondBr(j, yes, no));
        let wide = m.cast(yes, Cast::ZExt, j, i32t);
        m.call(yes, writes, vec![wide, one]);
        m.terminate(yes, Term::Ret);
        m.terminate(no, Term::Ret);
        assert!(m.drop_forwarders(true));
        assert!(
            matches!(m.blocks[b].term, Some(Term::CondBr(d, t, f)) if d == c && t == yes && f == no)
        );
        let V::Inst(w) = wide else { unreachable!() };
        assert!(matches!(m.insts[w as usize].op, Op::Cast(Cast::ZExt, v) if v == c));
        m.check_blocks().expect("a whole module");
        m.write().expect("a whole module");
    }

    /// Level 2 leaves a block whose join's one value is the join itself,
    /// or whose two joins are each other's value (a module that is not
    /// whole: replacing them looped for ever), and goes on with the blocks
    /// after it.
    #[test]
    fn a_join_that_is_its_own_value_stays() {
        for case in ["itself", "each other"] {
            let Kit {
                mut m,
                b,
                reads,
                writes,
            } = kit();
            let (i32t, one) = (m.int(32), m.i32(1));
            let (mid, end) = (m.new_block(), m.new_block());
            m.terminate(b, Term::Br(mid));
            let j = m.phi(mid, i32t);
            let other = if case == "itself" {
                j
            } else {
                let k = m.phi(mid, i32t);
                m.set_phi(k, vec![(j, b)]);
                k
            };
            m.set_phi(j, vec![(other, b)]);
            let y = m.call(mid, reads, vec![j, one]);
            m.terminate(mid, Term::Br(end));
            let e = m.phi(end, i32t);
            m.set_phi(e, vec![(y, mid)]);
            let w = m.call(end, writes, vec![e, one]);
            m.terminate(end, Term::Ret);
            assert!(m.drop_forwarders(true), "{case}");
            assert!(
                matches!(m.blocks[b].term, Some(Term::Br(t)) if t == mid),
                "{case}"
            );
            assert!(matches!(m.blocks[mid].term, Some(Term::Ret)), "{case}");
            assert!(!m.reached()[end], "{case}");
            assert_eq!(joined_from(&m, j), [b], "{case}");
            assert_eq!(joined_from_value(&m, j, 0), other, "{case}");
            if other != j {
                assert_eq!(joined_from_value(&m, other, 0), j, "{case}");
            }
            let V::Inst(w) = w else { unreachable!() };
            assert!(
                matches!(&m.insts[w as usize].op, Op::Call(_, args) if args[..] == [y, one]),
                "{case}"
            );
        }
    }

    /// [`Keyed`] finds an entry exactly when one of an equal key went in
    /// since it was last emptied, and gives what went in last, as a map by
    /// key does: with every hash alike, with hashes some keys share, and
    /// with spread ones; through growing, reserving (within the slots, and
    /// past them with entries in, which places every entry again) and
    /// emptying.
    #[test]
    fn a_keyed_table_finds_what_a_map_finds() {
        use std::collections::HashMap;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for spread in [0u64, 7, u64::MAX] {
            let hash_of = |key: u64| match spread {
                0 => 0,
                u64::MAX => key.wrapping_mul(0xff51_afd7_ed55_8ccd).rotate_left(29),
                n => key % n,
            };
            let mut table = Keyed::default();
            // per instruction, its key
            let mut keys: Vec<u64> = Vec::new();
            for round in 0..3 {
                table.clear();
                if round == 1 {
                    table.reserve(700);
                }
                let mut map: HashMap<u64, (u32, u32)> = HashMap::new();
                for step in 0..2000 {
                    if round == 2 && step == 1000 {
                        // More room than the slots, with entries in: each is
                        // placed again, and found there.
                        let slots = table.slots.len();
                        table.reserve(slots);
                        assert!(table.slots.len() > slots && !map.is_empty());
                        assert_eq!(table.filled.len(), map.len());
                        for (&key, &value) in &map {
                            let keys = &keys;
                            let e =
                                table.entry(hash_of(key), u32::MAX, 0, |j| keys[j as usize] == key);
                            assert_eq!(e.map(|e| (e.inst, e.block)), Some(value));
                        }
                    }
                    let key = next(600);
                    let inst = keys.len() as u32;
                    keys.push(key);
                    let block = next(10) as usize;
                    let keys = &keys;
                    match table.entry(hash_of(key), inst, block, |j| keys[j as usize] == key) {
                        Some(e) => {
                            assert_eq!(Some((e.inst, e.block)), map.get(&key).copied());
                            if block.is_multiple_of(2) {
                                (e.inst, e.block) = (inst, block as u32);
                                map.insert(key, (inst, block as u32));
                            }
                        }
                        None => assert!(map.insert(key, (inst, block as u32)).is_none()),
                    }
                }
                assert_eq!(table.filled.len(), map.len());
            }
        }
    }

    /// What `usage` and `stores_to_buffers` find, from the functions a
    /// reached block calls and the values of 64 bits it holds: a 64-bit
    /// type alone, or a value of one in a block never reached, is no use.
    #[test]
    fn a_module_uses_what_its_reached_blocks_hold() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        // A wave operation and a 64-bit atomic.
        let more = |m: &mut Module| {
            let i32t = m.int(32);
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let attr = Some(Attr::NoUnwind);
            (
                m.function("dx.op.waveActiveOp.i32", fty, attr, false),
                m.function("dx.op.atomicBinOp.i64", fty, attr, false),
            )
        };
        let (wave, _) = more(&mut m);
        let one = m.i32(1);
        m.call(b, reads, vec![one, one]);
        m.terminate(b, Term::Ret);
        let used = m.usage();
        assert!(used.typed_uav_loads && !used.int64 && !used.wave_ops && !used.atomic64);
        assert!(!m.stores_to_buffers());
        // A 64-bit type, and a value of it in a block never reached.
        let (gone, i64t) = (m.new_block(), m.int(64));
        m.cast(gone, Cast::ZExt, one, i64t);
        m.call(gone, wave, vec![one, one]);
        m.terminate(gone, Term::Ret);
        assert_eq!(m.usage(), used);
        m.call(b, writes, vec![one, one]);
        assert!(m.stores_to_buffers());
        // A 64-bit constant read by a call.
        let k = m.int_const(i64t, 1);
        m.call(b, writes, vec![k, one]);
        assert!(m.usage().int64);
        // A 64-bit value, a wave operation and a 64-bit atomic.
        let Kit { mut m, b, .. } = kit();
        let (wave, atomic) = more(&mut m);
        let (i64t, one) = (m.int(64), m.i32(1));
        m.cast(b, Cast::ZExt, one, i64t);
        m.call(b, wave, vec![one, one]);
        m.call(b, atomic, vec![one, one]);
        m.terminate(b, Term::Ret);
        let used = m.usage();
        assert!(used.int64 && used.wave_ops && used.atomic64 && !used.typed_uav_loads);
    }
}
