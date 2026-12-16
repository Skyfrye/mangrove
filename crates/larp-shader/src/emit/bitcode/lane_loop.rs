//! `LARP_SHADER_LANE_LOOP`: the console compiler's loop over lanes of equal value, run once.
//!
//! Where the lanes of a wave may hold different values of something only one of which can
//! be used at a time (a texture's descriptor), the console's code loops: read the first
//! running lane's value, compare it with the lane's own, the lanes that hold the same do
//! the work with it and leave, the others go round again. Translated one to one, that is a
//! block that branches to itself:
//!
//! ```text
//! loop:  n    = phi [0, before], [n1, loop]
//!        kept = phi [was, before], [take, loop]          (any number of these)
//!        f    = first-lane read of x                     (x from before the loop)
//!        same = f == x                                   (one test or several, of packed words)
//!        new  = ... reads of buffers and textures, arithmetic ...
//!        take = select same, new, kept
//!        n1   = n + 1
//!        br (not same) and n1 < limit, loop, after
//! ```
//!
//! A lane leaves in the round in which the first running lane holds what it holds, and
//! what it takes in that round is computed from its own values alone: the reads are used
//! for nothing but the test, nothing in the block writes, and nothing but the limit reads
//! the round's number. So one round with every read taken as the lane's own value computes,
//! for every lane, what the loop computes. That is what this pass makes of the loop: each
//! read is replaced by its operand, and the block is otherwise left as it is (its test is
//! then true in the first round).
//!
//! Only this exact shape is taken ([`Module::lane_loops`] says what it checks). Any other
//! block that branches to itself and holds a first-lane read is left as it is and counted,
//! with the reason.
//!
//! Off unless the switch names the program's stage (`mesh`, `compute`, joined by `+`; `1`
//! is `mesh`). Pixel programs are not taken: a sample with implicit derivatives inside the
//! loop takes its neighbours from the lanes that run the round, which this pass has no
//! word on.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Attr, Bin, Module, Op, Term, V, for_each_operand, map_operands, pred};

/// The stages `LARP_SHADER_LANE_LOOP` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stages {
    pub mesh: bool,
    pub compute: bool,
}

impl Stages {
    pub fn any(self) -> bool {
        self.mesh || self.compute
    }

    /// `mesh`, `compute`, `mesh+compute` (also joined by `,`), `1` for `mesh`; anything
    /// else names nothing.
    pub fn parse(text: &str) -> Stages {
        let mut s = Stages::default();
        for word in text.split(['+', ',']).map(str::trim) {
            match word {
                "1" | "mesh" => s.mesh = true,
                "compute" => s.compute = true,
                _ => {}
            }
        }
        s
    }
}

#[cfg(test)]
thread_local! {
    static TEST_STAGES: std::cell::Cell<Option<Stages>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// [`with_lane_loop`]'s stages for this thread's translations.
    static ASKED: std::cell::Cell<Option<Stages>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with this thread's translations made as if `LARP_SHADER_LANE_LOOP` named
/// `stages`, whatever the environment says: for the equality harness, which translates one
/// program both ways in one process. Nothing in the layer calls it.
pub fn with_lane_loop<R>(stages: Stages, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Stages>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ASKED.set(self.0);
        }
    }
    let _was = Restore(ASKED.replace(Some(stages)));
    f()
}

/// `LARP_SHADER_LANE_LOOP`, read once (unset: no stage). Part of the translation, but not
/// one of [`crate::SWITCHES`]: the shader cache takes it into its key only when set.
pub fn lane_loop() -> Stages {
    #[cfg(test)]
    if let Some(s) = TEST_STAGES.get() {
        return s;
    }
    if let Some(s) = ASKED.get() {
        return s;
    }
    static ON: std::sync::OnceLock<Stages> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SHADER_LANE_LOOP").map(|v| Stages::parse(&v)).unwrap_or_default())
}

/// `LARP_SHADER_LANE_LOOP`'s text for the shader cache's key: empty when no stage is named.
pub fn lane_loop_key() -> &'static str {
    match lane_loop() {
        Stages { mesh: true, compute: true } => "mesh+compute",
        Stages { mesh: true, compute: false } => "mesh",
        Stages { mesh: false, compute: true } => "compute",
        Stages { mesh: false, compute: false } => "",
    }
}

/// `LARP_SHADER_LANE_LOOP_ROUNDS=<n>` (a measuring form, never a picture to keep): the loops
/// the pass would take are left as loops and their round limit becomes `n`, so that a lane
/// whose value the first lane does not hold within `n` rounds leaves without its work. The
/// card time of a program at `n` = 1, 2, 4... against the loop as it is says how many
/// rounds its waves take. Unset or 0: off.
pub fn lane_loop_rounds() -> u32 {
    static N: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("LARP_SHADER_LANE_LOOP_ROUNDS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

static TAKEN: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);

/// Loops taken and loops left by every translation of this process so far.
pub fn lane_loop_counts() -> (u64, u64) {
    (TAKEN.load(Ordering::Relaxed), LEFT.load(Ordering::Relaxed))
}

/// What [`Module::lane_loops`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LaneLoops {
    /// Loops whose reads were replaced by their operands.
    pub taken: u32,
    /// Blocks that branch to themselves and hold a first-lane read, left as they were, each
    /// with the reason.
    pub left: Vec<&'static str>,
}

/// Programs the pass leaves as they are though their loops have the shape: the offline
/// comparison of the old form with the new (`larp shader-diff mesh`, `LARP_DIFF_LANE_LOOP=1`)
/// did not finish for them in every world. By program hash, sorted.
const LEFT_OUT: &[u64] = &[];

/// Whether the program of this hash is on the list the pass leaves as it is.
pub(crate) fn left_out(hash: u64) -> bool {
    LEFT_OUT.binary_search(&hash).is_ok()
}

/// The fewest rounds a loop's limit must allow: the lanes of the largest console wave.
const LANES: i64 = 64;
/// The most tests of equality one loop may have (all their outcomes are tried).
const TESTS: usize = 4;

impl Module {
    /// The first-lane read `i` is, and its operand: the `dx.op` call or the vertex form's
    /// marker.
    fn first_read(&self, i: u32) -> Option<V> {
        let Op::Call(f, args) = &self.insts[i as usize].op else { return None };
        // (a call of a function this module does not declare is no read)
        let name = self.funcs.get(*f as usize)?.name.as_str();
        if name.starts_with("dx.op.waveReadLaneFirst") {
            args.get(1).copied()
        } else if name.starts_with("larp.mark.first.") {
            args.first().copied()
        } else {
            None
        }
    }

    /// Takes every loop over lanes of equal value (the file's head) as one round: its
    /// first-lane reads become their operands. A loop is taken when all of this holds:
    ///
    /// - it is one block whose branch goes to itself or on;
    /// - each first-lane read in it reads a value from outside the block, and is used only
    ///   inside the block, only through widenings, shifts and ORs, and only in tests of
    ///   equality whose two sides are the same expression once each read is its operand;
    /// - there are at most [`TESTS`] such tests, and for every outcome of them the branch
    ///   leaves exactly when all are true or the limit is reached;
    /// - the limit, if there is one, is a count of rounds from 0 by 1 against a constant of
    ///   [`LANES`] or more, read by nothing else;
    /// - every other phi keeps its value in a round whose tests are not all true and takes
    ///   a new one in the round in which they are;
    /// - nothing in the block writes: no store, no atomic, no call that is not declared
    ///   as reading only.
    pub(crate) fn lane_loops(&mut self, dry: bool) -> LaneLoops {
        let mut out = LaneLoops::default();
        let mut users: Option<Vec<Vec<u32>>> = None;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(go, t, f)) = self.blocks[b].term else { continue };
            if (t == b) == (f == b) {
                continue;
            }
            let reads: Vec<(u32, V)> = self.blocks[b].body.iter().filter_map(|&i| self.first_read(i).map(|x| (i, x))).collect();
            if reads.is_empty() {
                continue;
            }
            if users.is_none() {
                let mut made = vec![Vec::new(); self.insts.len()];
                for (i, inst) in self.insts.iter().enumerate() {
                    for_each_operand(&inst.op, |v| {
                        if let V::Inst(x) = v {
                            made[x as usize].push(i as u32);
                        }
                    });
                }
                users = Some(made);
            }
            match self.lane_loop(b, go, t == b, &reads, users.as_deref().unwrap_or(&[])) {
                Ok(_) if dry => out.taken += 1,
                Ok(limit) if lane_loop_rounds() != 0 => {
                    // the measuring form: the loop stays, with the limit asked for
                    if let Some(test) = limit {
                        let rounds = self.i32(lane_loop_rounds());
                        if let Op::Cmp(_, _, k) = &mut self.insts[test as usize].op {
                            *k = rounds;
                        }
                    }
                    out.taken += 1;
                }
                Ok(_) => {
                    let replace: Vec<(V, V)> = reads.iter().map(|&(i, x)| (V::Inst(i), x)).collect();
                    let block = &self.blocks[b];
                    let inside: Vec<u32> = block.phis.iter().chain(&block.body).copied().collect();
                    for i in inside {
                        map_operands(&mut self.insts[i as usize].op, |v| {
                            if let Some(&(_, x)) = replace.iter().find(|(r, _)| r == v) {
                                *v = x;
                            }
                        });
                    }
                    self.blocks[b].body.retain(|i| !reads.iter().any(|(r, _)| r == i));
                    // (the users of the reads changed; the next loop reads them anew)
                    users = None;
                    out.taken += 1;
                    TAKEN.fetch_add(1, Ordering::Relaxed);
                }
                Err(why) => {
                    out.left.push(why);
                    if !dry {
                        LEFT.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        out
    }

    /// Whether the block `b`, which leaves by `go` (to itself when `go` is `stays`), is a
    /// loop over lanes of equal value: [`Module::lane_loops`]'s list.
    /// Returns the limit's test, if the loop has a limit.
    fn lane_loop(&self, b: usize, go: V, stays: bool, reads: &[(u32, V)], users: &[Vec<u32>]) -> Result<Option<u32>, &'static str> {
        let block = &self.blocks[b];
        let inside: HashSet<u32> = block.phis.iter().chain(&block.body).copied().collect();
        let is_read = |v: V| matches!(v, V::Inst(i) if reads.iter().any(|(r, _)| *r == i));
        // nothing writes
        for &i in &block.body {
            match &self.insts[i as usize].op {
                Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return Err("the loop writes memory"),
                Op::Call(f, _) if self.first_read(i).is_none() => {
                    if !matches!(self.funcs.get(*f as usize).and_then(|f| f.attr), Some(Attr::ReadNone | Attr::ReadOnly)) {
                        return Err("the loop calls what may write");
                    }
                }
                _ => {}
            }
        }
        // the reads: of values from outside, used for the tests alone
        let mut tests: Vec<u32> = Vec::new();
        for &(r, x) in reads {
            if matches!(x, V::Inst(i) if inside.contains(&i)) {
                return Err("a read of a value the loop makes");
            }
            let mut stack = vec![r];
            let mut seen = HashSet::new();
            while let Some(v) = stack.pop() {
                if !seen.insert(v) {
                    continue;
                }
                if users[v as usize].is_empty() {
                    return Err("a read that nothing tests");
                }
                for &u in &users[v as usize] {
                    if !inside.contains(&u) {
                        return Err("a read used outside the loop");
                    }
                    match &self.insts[u as usize].op {
                        Op::Cmp(p, ..) if *p == pred::EQ => {
                            if !tests.contains(&u) {
                                tests.push(u);
                            }
                        }
                        Op::Cast(..) | Op::Bin(Bin::Or | Bin::Shl, ..) => stack.push(u),
                        _ => return Err("a read used for more than a test of equality"),
                    }
                }
            }
        }
        if tests.is_empty() || tests.len() > TESTS {
            return Err("too many tests of equality");
        }
        for &t in &tests {
            let Op::Cmp(_, l, r) = self.insts[t as usize].op else { unreachable!() };
            if !self.same_but_reads(l, r, reads, 8) {
                return Err("a test of a read against something else than its own operand");
            }
        }
        // the limit: the tests of the branch that are no test of equality
        let mut limit: Option<(u32, u32, u32)> = None; // (the test, the sum, the count)
        let mut stack = vec![go];
        let mut seen = HashSet::new();
        while let Some(v) = stack.pop() {
            let V::Inst(i) = v else {
                if self.int_value(v).is_none() {
                    return Err("a branch on something that is no test");
                }
                continue;
            };
            if tests.contains(&i) || !seen.insert(i) {
                continue;
            }
            if !inside.contains(&i) {
                return Err("a branch on a value from outside the loop");
            }
            match &self.insts[i as usize].op {
                Op::Bin(Bin::And | Bin::Or | Bin::Xor, a, c) => stack.extend([*a, *c]),
                Op::Select(a, c, d) => stack.extend([*a, *c, *d]),
                Op::Cmp(p, V::Inst(sum), k) if *p == pred::IULT && limit.is_none() => {
                    if self.int_value(*k).is_none_or(|k| k < LANES) {
                        return Err("a limit of fewer rounds than a wave has lanes");
                    }
                    let count = match &self.insts[*sum as usize].op {
                        Op::Bin(Bin::Add, V::Inst(n), one) | Op::Bin(Bin::Add, one, V::Inst(n)) if self.int_value(*one) == Some(1) => *n,
                        _ => return Err("a limit that is no count of rounds"),
                    };
                    let from_zero = match &self.insts[count as usize].op {
                        Op::Phi(inc) if block.phis.contains(&count) && inc.len() == 2 => inc.iter().all(|&(v, from)| if from == b { v == V::Inst(*sum) } else { self.int_value(v) == Some(0) }),
                        _ => false,
                    };
                    if !from_zero || users[count as usize] != [*sum] || !users[*sum as usize].iter().all(|u| *u == i || *u == count) {
                        return Err("a limit that is no count of rounds");
                    }
                    limit = Some((i, *sum, count));
                }
                _ => return Err("a branch on more than the tests and a limit"),
            }
        }
        // every outcome of the tests: the branch leaves exactly when all are true, and a
        // kept value is taken anew exactly then
        let keeps: Vec<(u32, V)> = block
            .phis
            .iter()
            .filter(|&&p| limit.is_none_or(|(_, _, count)| count != p))
            .map(|&p| match &self.insts[p as usize].op {
                Op::Phi(inc) => inc.iter().find(|(_, from)| *from == b).map(|&(v, _)| (p, v)).ok_or("a phi without the loop's own edge"),
                _ => Err("a phi that is none"),
            })
            .collect::<Result<_, _>>()?;
        let mut takes = Vec::new();
        for &(p, v) in &keeps {
            match v {
                V::Inst(s) if inside.contains(&s) => match self.insts[s as usize].op {
                    Op::Select(c, _, old) if old == V::Inst(p) => takes.push(c),
                    _ => return Err("a value carried round that is not kept until the lane's round"),
                },
                _ => return Err("a value carried round that is not kept until the lane's round"),
            }
        }
        for outcome in 0..1u32 << tests.len() {
            let all = outcome == (1 << tests.len()) - 1;
            let value = |v: V| self.truth(v, &tests, outcome, limit.map(|l| l.0), 16);
            // (below the limit: the limit's test is true)
            match value(go) {
                Some(g) if g == stays => {
                    if all {
                        return Err("a lane whose tests are all true goes round again");
                    }
                }
                Some(_) => {
                    if !all {
                        return Err("a lane leaves before the round of its own value");
                    }
                }
                None => return Err("a branch this pass cannot work out"),
            }
            for &c in &takes {
                if value(c) != Some(all) {
                    return Err("a value taken in another round than the lane's");
                }
            }
        }
        // (a read's operand, the tests and the kept values are all the loop hands on: a
        // value made in the block and read after it is the last round's, the lane's own)
        let _ = is_read;
        Ok(limit.map(|l| l.0))
    }

    /// Whether `a` and `b` are the same expression once each read is its operand.
    fn same_but_reads(&self, a: V, b: V, reads: &[(u32, V)], depth: u32) -> bool {
        let own = |v: V| match v {
            V::Inst(i) => reads.iter().find(|(r, _)| *r == i).map_or(v, |&(_, x)| x),
            _ => v,
        };
        let (a, b) = (own(a), own(b));
        if a == b {
            return true;
        }
        let (V::Inst(x), V::Inst(y)) = (a, b) else { return false };
        if depth == 0 {
            return false;
        }
        match (&self.insts[x as usize].op, &self.insts[y as usize].op) {
            (Op::Cast(k, p), Op::Cast(l, q)) => k == l && self.insts[x as usize].ty == self.insts[y as usize].ty && self.same_but_reads(*p, *q, reads, depth - 1),
            (Op::Bin(k, p, q), Op::Bin(l, r, s)) => k == l && self.same_but_reads(*p, *r, reads, depth - 1) && self.same_but_reads(*q, *s, reads, depth - 1),
            _ => false,
        }
    }

    /// The truth of `v` when test `tests[k]` is bit `k` of `outcome` and `limit` is true.
    fn truth(&self, v: V, tests: &[u32], outcome: u32, limit: Option<u32>, depth: u32) -> Option<bool> {
        let V::Inst(i) = v else { return self.int_value(v).map(|k| k & 1 != 0) };
        if let Some(k) = tests.iter().position(|t| *t == i) {
            return Some(outcome >> k & 1 != 0);
        }
        if limit == Some(i) {
            return Some(true);
        }
        if depth == 0 {
            return None;
        }
        let t = |v: V| self.truth(v, tests, outcome, limit, depth - 1);
        match self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) => match (t(a), t(b)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            },
            Op::Bin(Bin::Or, a, b) => match (t(a), t(b)) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            },
            Op::Bin(Bin::Xor, a, b) => Some(t(a)? ^ t(b)?),
            Op::Select(c, a, b) => match t(c) {
                Some(true) => t(a),
                Some(false) => t(b),
                None => match (t(a), t(b)) {
                    (Some(x), Some(y)) if x == y => Some(x),
                    _ => None,
                },
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, Module, Op, Term, V, pred};
    use super::*;

    /// What a test's loop has that the shape has not.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Odd {
        Nothing,
        /// The read's value is also added to what the lane takes.
        ReadUsed,
        /// The limit is 32 rounds.
        ShortLimit,
        /// The lane leaves when the first of its two tests is true.
        LeavesEarly,
        /// The block stores.
        Writes,
        /// The value taken is not kept in the other rounds.
        NotKept,
    }

    /// before -> loop (itself) -> after; returns the module, the loop's block, the reads
    /// and the value read after the loop.
    fn build(odd: Odd) -> (Module, usize, Vec<V>, V) {
        let mut m = Module::default();
        let i32t = m.int(32);
        let (before, lp, after) = (m.new_block(), m.new_block(), m.new_block());
        let thread = {
            let f = m.dx_op("flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, i32t, &[]);
            let code = m.i32(96);
            m.call(before, f, vec![code])
        };
        let (k3, k5) = (m.i32(3), m.i32(5));
        let x0 = m.bin(before, Bin::And, thread, k3);
        let x1 = m.bin(before, Bin::LShr, thread, k5);
        m.terminate(before, Term::Br(lp));
        let n = m.phi(lp, i32t);
        let kept = m.phi(lp, i32t);
        let first = |m: &mut Module, x: V| {
            let f = m.dx_op("waveReadLaneFirst.i32", Attr::ReadNone, i32t, i32t, &[x]);
            let code = m.i32(118);
            m.call(lp, f, vec![code, x])
        };
        let (r0, r1) = (first(&mut m, x0), first(&mut m, x1));
        let same0 = m.cmp(lp, pred::EQ, r0, x0);
        let same1 = m.cmp(lp, pred::EQ, r1, x1);
        let same = m.bin(lp, Bin::And, same1, same0);
        let k7 = m.i32(7);
        let mut new = m.bin(lp, Bin::Mul, x0, k7);
        if odd == Odd::ReadUsed {
            new = m.bin(lp, Bin::Add, new, r0);
        }
        if odd == Odd::Writes {
            let g = m.global("memory", i32t, 0);
            m.store(lp, g, new);
        }
        let take = if odd == Odd::NotKept { new } else { m.select(lp, same, new, kept) };
        let yes = m.bool(true);
        let differs = m.bin(lp, Bin::Xor, same0, yes);
        let again = if odd == Odd::LeavesEarly { differs } else { m.select(lp, same1, differs, yes) };
        let one = m.i32(1);
        let n1 = m.bin(lp, Bin::Add, n, one);
        let limit = m.i32(if odd == Odd::ShortLimit { 32 } else { 256 });
        let below = m.cmp(lp, pred::IULT, n1, limit);
        let go = m.bin(lp, Bin::And, again, below);
        let zero = m.i32(0);
        m.set_phi(n, vec![(zero, before), (n1, lp)]);
        m.set_phi(kept, vec![(zero, before), (take, lp)]);
        m.terminate(lp, Term::CondBr(go, lp, after));
        let out = m.bin(after, Bin::Add, take, one);
        m.terminate(after, Term::Ret);
        (m, lp, vec![r0, r1], out)
    }

    fn reads_left(m: &Module, lp: usize) -> usize {
        m.blocks[lp].body.iter().filter(|&&i| m.first_read(i).is_some()).count()
    }

    #[test]
    fn the_loop_over_lanes_of_equal_value_is_taken() {
        let (mut m, lp, reads, _) = build(Odd::Nothing);
        assert_eq!(reads_left(&m, lp), 2);
        // counted without a change
        assert_eq!(m.lane_loops(true), LaneLoops { taken: 1, left: Vec::new() });
        assert_eq!(reads_left(&m, lp), 2);
        // taken: no read is left, and each test compares a value with itself
        assert_eq!(m.lane_loops(false), LaneLoops { taken: 1, left: Vec::new() });
        assert_eq!(reads_left(&m, lp), 0);
        for &i in &m.blocks[lp].body {
            let mut names = false;
            for_each_operand(&m.insts[i as usize].op, |v| names |= reads.contains(&v));
            assert!(!names, "a read is still named");
            if let Op::Cmp(p, a, b) = m.insts[i as usize].op
                && p == pred::EQ
            {
                assert_eq!(a, b);
            }
        }
        // nothing more to take
        assert_eq!(m.lane_loops(false), LaneLoops::default());
    }

    #[test]
    fn a_loop_that_differs_in_a_detail_is_left() {
        for (odd, why) in [
            (Odd::ReadUsed, "a read used for more than a test of equality"),
            (Odd::ShortLimit, "a limit of fewer rounds than a wave has lanes"),
            (Odd::LeavesEarly, "a lane leaves before the round of its own value"),
            (Odd::Writes, "the loop writes memory"),
            (Odd::NotKept, "a value carried round that is not kept until the lane's round"),
        ] {
            let (mut m, lp, _, _) = build(odd);
            assert_eq!(m.lane_loops(false), LaneLoops { taken: 0, left: vec![why] });
            assert_eq!(reads_left(&m, lp), 2, "{why}");
        }
    }

    #[test]
    fn the_switch_names_stages() {
        assert_eq!(Stages::parse(""), Stages::default());
        assert_eq!(Stages::parse("0"), Stages::default());
        assert_eq!(Stages::parse("pixel"), Stages::default());
        assert_eq!(Stages::parse("1"), Stages { mesh: true, compute: false });
        assert_eq!(Stages::parse("compute"), Stages { mesh: false, compute: true });
        assert_eq!(Stages::parse("mesh+compute"), Stages { mesh: true, compute: true });
        assert_eq!(Stages::parse("mesh, compute"), Stages { mesh: true, compute: true });
    }
}
