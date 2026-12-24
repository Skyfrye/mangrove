//! A program body run two (or four) times in one function, with values carried between the
//! runs (`LARP_MESHVS`, the vertex form of a mesh program).
//!
//! A mesh program runs one lane per vertex and primitive of its group. Its vertex form runs
//! for one corner of one primitive: first as the primitive's lane, to learn the primitive's
//! word, then as the lane of the corner that word names, to export the vertex. The lowering
//! writes the body once and leaves markers in it; [`Module::two_pass`] copies the body once
//! per pass and joins the copies:
//!
//! ```text
//! entry: vertex id, thread = vertex id / 3
//!   [companion at the thread's first lane: exports nothing, keeps the first-lane operands]
//!   primitive pass at that thread: exports nothing, keeps the primitive's word
//!   no word, or the word culled -> the NaN block, return
//!   [companion at the corner's first lane]
//!   vertex pass at the corner's thread: exports its outputs
//!   no position exported -> the NaN block, else return
//! ```
//!
//! With a count marker ([`Module::mark_count`], `LARP_MESHVS_EARLY`) the entry first runs the
//! body up to that marker as lane 0, the lane that tells the console the group's counts, and
//! a vertex whose primitive is at or past the count goes to the NaN block at once: more than
//! two in five of the title's primitive slots are past it, and each ran a companion and a
//! primitive pass to find that out.
//!
//! With [`Plan::indexed`] (`LARP_MESHVS_INDEXED`) the vertex id is the corner's lane already:
//! the draw's index data names it, taken from the mesh's own triangle list, which is all the
//! primitive pass reads. Then only the companion at the corner's first lane and the vertex
//! pass are made.
//!
//! The markers are calls of private functions (`larp.mark.*`) that no DXIL module may hold:
//!
//! - [`Module::mark_thread`]: the lane number. Every pass puts its own thread there.
//! - [`Module::mark_prim`]: "this lane exports the primitive word W". The primitive pass
//!   keeps the word of the last one it ran ([`Module::reaching`]); no pass keeps the call.
//! - [`Module::mark_first`]: a first-lane read of X. Without a companion it is X. With one,
//!   the companion runs the body at the first lane of the thread's console wave, where the
//!   read is X, and the pass after it takes the X the companion's last run of the marker had.
//!   Where the companion did not run the marker (the wave's first lane does not get there
//!   and the pass's thread does), the read is the pass's own X: right for a value the
//!   lanes of a wave share, which is the only kind of read a caller may have under a
//!   branch the lanes take differently.
//!
//! This file knows nothing of the console program: what a vertex id is, how a word names a
//! corner, which calls are outputs and what the NaN block stores all come from the caller
//! ([`Plan`]). Nothing here runs unless [`Module::two_pass`] is called, and nothing calls it
//! but the vertex form's lowering and the tests below.
//!
//! No clean-up runs here. The copies hold much that their pass does not need (the primitive
//! pass everything that only feeds an export); the clean-up every module gets before it is
//! written (`opt.rs`, in `Shader::try_finish`) removes it. The marker functions themselves
//! are taken out here, so the module is valid with the clean-up switched off too.

use super::{Attr, Bin, Module, Op, Term, Ty, TypeDef, V, map_operands, successors};

/// The name every marker function starts with.
const MARK: &str = "larp.mark.";
const THREAD: &str = "larp.mark.thread";
const PRIM: &str = "larp.mark.prim";
const COUNT: &str = "larp.mark.count";
/// Followed by the number of the operand's type.
const FIRST: &str = "larp.mark.first.";

/// What a call is to the passes ([`Plan::output`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Kept by every pass.
    Other,
    /// An export: kept by the vertex pass alone.
    Output,
    /// An export of the position: as [`Kind::Output`], and a vertex pass that runs none
    /// ends in the NaN block.
    Position,
}

/// The markers of a body, in the blocks' order and each block's own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Markers {
    /// The calls that give the lane number.
    pub threads: Vec<V>,
    /// Block and word of each primitive export.
    pub prims: Vec<(usize, V)>,
    /// Block and operand of each count.
    pub counts: Vec<(usize, V)>,
    /// Block, call and operand of each first-lane read.
    pub firsts: Vec<(usize, V, V)>,
}

/// What the caller knows and [`Module::two_pass`] does not.
pub(crate) struct Plan<'a> {
    /// Builds the vertex id (an `i32`) in the block given: the new entry.
    pub vertex: &'a mut dyn FnMut(&mut Module, usize) -> V,
    /// Builds, in the block given, from the primitive's word and the vertex id: whether the
    /// primitive is culled (an `i1`) and the thread of the vertex's corner (an `i32`).
    pub corner_of: &'a mut dyn FnMut(&mut Module, usize, V, V) -> (V, V),
    /// Fills the block that a vertex without a primitive or a position ends in (four NaN to
    /// the position). The block's return is added here.
    pub nan_block: &'a mut dyn FnMut(&mut Module, usize),
    /// What a call of the function of this name with these arguments is.
    pub output: &'a dyn Fn(&Module, &str, &[V]) -> Kind,
    /// Run a companion before each pass, for a console wave of `1 << bits` lanes.
    pub companion: Option<u32>,
    /// Where the vertex pass's thread is in the primitive pass's wave, take what the first
    /// companion kept and do not run the second (`LARP_MESHVS_ONE_COMPANION`): both run
    /// the body at the same lane, so they keep the same values.
    pub one_companion: bool,
    /// The vertex id is the thread of the vertex's corner (`LARP_MESHVS_INDEXED`): no
    /// primitive pass, and `corner_of` is not called.
    pub indexed: bool,
    /// For reading what a program's triangles are made of: one pass alone, at the thread the
    /// vertex id is, that exports nothing; this stores its primitive's word (zero where the
    /// lane exports none) in the block given. With [`Plan::indexed`].
    pub word: Option<&'a mut dyn FnMut(&mut Module, usize, V)>,
}

/// What [`Module::two_pass`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Passes {
    /// Copies of the body: 2, or 4 with companions; half of that with [`Plan::indexed`].
    pub copies: u32,
    /// With [`Module::mark_count`], the condition (`thread >= count`) by which a vertex past
    /// the group's primitive count leaves before the first pass.
    pub early: Option<V>,
    /// Whether some way through the vertex pass exports no position (the pass then ends in
    /// a test that sends such a vertex to the NaN block).
    pub position_tested: bool,
}

/// A copy of the body ([`Module::copy_body`]).
pub(crate) struct Copied {
    /// The copy of the body's first block.
    pub entry: usize,
    /// The copies of the blocks that returned, in the body's order: left without an end.
    pub exits: Vec<usize>,
    /// By block of the body: its copy (`usize::MAX` for any other block).
    blocks: Vec<usize>,
    /// By instruction of the body: what stands for it in the copy.
    values: Vec<Option<V>>,
}

impl Copied {
    /// The copy of a block of the body.
    pub fn block(&self, b: usize) -> usize {
        self.blocks[b]
    }

    /// What stands in the copy for a value of the body: the copied instruction, or what
    /// replaced it. Any other value (a constant, a value from outside the body) is itself.
    pub fn value(&self, v: V) -> V {
        match v {
            V::Inst(i) => self.values.get(i as usize).copied().flatten().unwrap_or(v),
            _ => v,
        }
    }
}

impl Module {
    fn marker(&mut self, name: &str, attr: Option<Attr>, ret: Ty, params: Vec<Ty>) -> V {
        let ty = self.func_ty(ret, params);
        self.ptr(ty);
        self.function(name, ty, attr, false)
    }

    /// The lane number, for the pass to fill in: an `i32`.
    pub(crate) fn mark_thread(&mut self, block: usize) -> V {
        let i32t = self.int(32);
        let f = self.marker(THREAD, Some(Attr::ReadNone), i32t, Vec::new());
        self.call(block, f, Vec::new())
    }

    /// "The lane that runs this exports the primitive word `word`" (an `i32`).
    pub(crate) fn mark_prim(&mut self, block: usize, word: V) {
        let (void, i32t) = (self.void(), self.int(32));
        let f = self.marker(PRIM, None, void, vec![i32t]);
        self.call(block, f, vec![word]);
    }

    /// "The group has `count` primitives" (an `i32`, the same in every lane): at a place every
    /// way through the body passes once, before any export.
    pub(crate) fn mark_count(&mut self, block: usize, count: V) {
        let (void, i32t) = (self.void(), self.int(32));
        let f = self.marker(COUNT, None, void, vec![i32t]);
        self.call(block, f, vec![count]);
    }

    /// The value `x` has in the first lane of the wave.
    pub(crate) fn mark_first(&mut self, block: usize, x: V) -> V {
        let ty = self.type_of(x);
        let f = self.marker(&format!("{FIRST}{}", ty.0), Some(Attr::ReadOnly), ty, vec![ty]);
        self.call(block, f, vec![x])
    }

    fn marker_name(&self, f: u32) -> Option<&str> {
        let name = self.funcs[f as usize].name.as_str();
        name.starts_with(MARK).then_some(name)
    }

    /// The markers in the blocks the entry reaches.
    pub(crate) fn markers(&self) -> Markers {
        let reached = self.reached();
        let mut found = Markers::default();
        for (b, block) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in &block.body {
                let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
                match self.marker_name(*f) {
                    Some(THREAD) => found.threads.push(V::Inst(i)),
                    Some(PRIM) => found.prims.push((b, args[0])),
                    Some(COUNT) => found.counts.push((b, args[0])),
                    Some(_) => found.firsts.push((b, V::Inst(i), args[0])),
                    None => {}
                }
            }
        }
        found
    }

    /// The names of the functions called in the blocks the entry reaches, each once, in the
    /// order first met.
    pub(crate) fn called(&self) -> Vec<&str> {
        let reached = self.reached();
        let mut seen = vec![false; self.funcs.len()];
        let mut names = Vec::new();
        for block in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]).map(|(_, block)| block) {
            for &i in &block.body {
                if let Op::Call(f, _) = &self.insts[i as usize].op
                    && !std::mem::replace(&mut seen[*f as usize], true)
                {
                    names.push(self.funcs[*f as usize].name.as_str());
                }
            }
        }
        names
    }

    /// Whether the module holds no marker: no call in any block and no function declared.
    /// A module that holds one is no DXIL.
    pub(crate) fn no_markers_left(&self) -> bool {
        let called = self.blocks.iter().flat_map(|b| b.phis.iter().chain(&b.body)).any(|&i| {
            matches!(&self.insts[i as usize].op, Op::Call(f, _) if self.marker_name(*f).is_some())
        });
        !called && !self.funcs.iter().any(|f| f.name.starts_with(MARK))
    }

    /// The zero of a number type; an undefined value of any other.
    fn zero_of(&mut self, ty: Ty) -> V {
        match self.types[ty.0 as usize] {
            TypeDef::Int(_) => self.int_const(ty, 0),
            TypeDef::Float => self.f32(0),
            TypeDef::Half => self.f16(0),
            _ => self.undef(ty),
        }
    }

    /// Copies the blocks `body` (the first is its entry; every block they branch to must be
    /// among them) with their instructions, joins included.
    ///
    /// - `subst`: instructions of the body that are not copied, each with the value that
    ///   stands for it. That value may itself be a value of the body (then its copy stands
    ///   for it) or another replaced instruction.
    /// - `drop`: instructions of the body that are not copied and have no value.
    ///
    /// A block of the body that returns gets no end in the copy: it is listed in
    /// [`Copied::exits`] for the caller to lead on. Loop limits ([`Module::limited_latch`])
    /// are the copies' too.
    pub(crate) fn copy_body(
        &mut self,
        body: &[usize],
        subst: &[(V, V)],
        drop: &dyn Fn(&Module, u32) -> bool,
    ) -> Copied {
        let old = self.insts.len();
        let mut blocks = vec![usize::MAX; self.blocks.len()];
        for &b in body {
            blocks[b] = self.new_block();
        }
        let mut replaced: Vec<Option<V>> = vec![None; old];
        for &(from, to) in subst {
            let V::Inst(i) = from else { panic!("a replaced value that is no instruction") };
            replaced[i as usize] = Some(to);
        }
        let mut values: Vec<Option<V>> = vec![None; old];
        let mut in_body = vec![false; old];
        for &b in body {
            let nb = blocks[b];
            for join in [true, false] {
                let list = if join { self.blocks[b].phis.clone() } else { self.blocks[b].body.clone() };
                for i in list {
                    in_body[i as usize] = true;
                    if replaced[i as usize].is_some() || drop(self, i) {
                        continue;
                    }
                    let new = self.insts.len() as u32;
                    let inst = self.insts[i as usize].clone();
                    self.insts.push(inst);
                    values[i as usize] = Some(V::Inst(new));
                    let block = &mut self.blocks[nb];
                    if join { block.phis.push(new) } else { block.body.push(new) }
                }
            }
        }
        for &(from, _) in subst {
            let V::Inst(i) = from else { unreachable!() };
            let mut to = from;
            // (a chain of replaced values is no longer than the list)
            for _ in 0..=subst.len() {
                match to {
                    V::Inst(j) if (j as usize) < old && replaced[j as usize].is_some() => {
                        to = replaced[j as usize].unwrap();
                    }
                    _ => break,
                }
            }
            values[i as usize] = Some(match to {
                V::Inst(j) if (j as usize) < old && in_body[j as usize] => {
                    values[j as usize].expect("a value replaced by one the copy does not have")
                }
                other => other,
            });
        }
        let map = |values: &[Option<V>], v: &mut V| {
            if let V::Inst(j) = *v
                && let Some(Some(x)) = values.get(j as usize)
            {
                *v = *x;
            }
        };
        let mut exits = Vec::new();
        for &b in body {
            let nb = blocks[b];
            for k in 0..self.blocks[nb].phis.len() + self.blocks[nb].body.len() {
                let joins = self.blocks[nb].phis.len();
                let i = if k < joins { self.blocks[nb].phis[k] } else { self.blocks[nb].body[k - joins] };
                let op = &mut self.insts[i as usize].op;
                if let Op::Phi(incoming) = op {
                    // (from a block outside the body: one nothing reaches)
                    incoming.retain(|x| blocks.get(x.1).is_some_and(|&c| c != usize::MAX));
                    for x in incoming.iter_mut() {
                        x.1 = blocks[x.1];
                    }
                }
                map_operands(op, |v| map(&values, v));
            }
            match self.blocks[b].term {
                Some(Term::Ret) => exits.push(nb),
                Some(Term::Br(t)) => self.blocks[nb].term = Some(Term::Br(blocks[t])),
                Some(Term::CondBr(mut c, t, f)) => {
                    map(&values, &mut c);
                    self.blocks[nb].term = Some(Term::CondBr(c, blocks[t], blocks[f]));
                }
                None => {}
            }
        }
        for k in 0..self.limited.len() {
            if let Some(&c) = blocks.get(self.limited[k])
                && c != usize::MAX
            {
                self.limited.push(c);
            }
        }
        Copied { entry: blocks[body[0]], exits, blocks, values }
    }

    /// The value a variable has on every way into block `at`, as joins: `default` at the
    /// start of block `from`, and from the end of each block in `defs` on the value given
    /// with it (of one block's several, the last in the list). Only the blocks `from` leads
    /// to are looked at, and no branch in them may lead back to `from` itself. Loops work: a
    /// definition inside one reaches the loop's head on the way round.
    ///
    /// A join is made only where two ways bring different values, and only if the answer
    /// needs it: all ways the same gives that value itself, no definition on any way gives
    /// `default`.
    pub(crate) fn reaching(&mut self, defs: &[(usize, V)], default: V, from: usize, at: usize) -> V {
        /// A value known, or the join a block may need.
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Val {
            Known(V),
            Join(usize),
        }
        let n = self.blocks.len();
        // The blocks `from` leads to, each after the blocks all ways to it pass.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(from, 0usize)];
        seen[from] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match successors(self.blocks[b].term).get(k) {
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
        if !seen[at] {
            return default;
        }
        post.reverse();
        let order = post;
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in successors(self.blocks[b].term).iter() {
                preds[s].push(b);
            }
        }
        debug_assert!(preds[from].is_empty(), "a branch back to the block the variable starts in");
        let mut last: Vec<Option<V>> = vec![None; n];
        for &(b, v) in defs {
            last[b] = Some(v);
        }
        // What each block starts with and ends with.
        let mut start = vec![Val::Known(default); n];
        let mut end = vec![Val::Known(default); n];
        for &b in &order {
            start[b] = match &preds[b][..] {
                _ if b == from => Val::Known(default),
                // (one way in: from a block all ways pass, so its end is known by now)
                [p, rest @ ..] if rest.iter().all(|q| q == p) => end[*p],
                _ => Val::Join(b),
            };
            end[b] = last[b].map_or(start[b], Val::Known);
        }
        // A join of one value (and itself) is that value.
        let mut same: Vec<Option<Val>> = vec![None; n];
        let resolve = |same: &[Option<Val>], mut v: Val| {
            while let Val::Join(b) = v
                && let Some(x) = same[b]
            {
                v = x;
            }
            v
        };
        let joins: Vec<usize> = order.iter().copied().filter(|&b| start[b] == Val::Join(b)).collect();
        loop {
            let mut changed = false;
            for &b in &joins {
                if same[b].is_some() {
                    continue;
                }
                let mut one = None;
                let mut several = false;
                for &p in &preds[b] {
                    let v = resolve(&same, end[p]);
                    if v == Val::Join(b) {
                        continue;
                    }
                    match one {
                        None => one = Some(v),
                        Some(x) if x == v => {}
                        Some(_) => several = true,
                    }
                }
                if !several {
                    same[b] = Some(one.unwrap_or(Val::Known(default)));
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // The joins the answer needs, made in the order found.
        let ty = self.type_of(default);
        let answer = resolve(&same, start[at]);
        let mut made: Vec<Option<V>> = vec![None; n];
        let mut work = Vec::new();
        if let Val::Join(b) = answer {
            made[b] = Some(self.phi(b, ty));
            work.push(b);
        }
        let mut k = 0;
        while k < work.len() {
            let b = work[k];
            k += 1;
            let mut incoming = Vec::with_capacity(preds[b].len());
            for &p in &preds[b] {
                let v = match resolve(&same, end[p]) {
                    Val::Known(v) => v,
                    Val::Join(j) => match made[j] {
                        Some(v) => v,
                        None => {
                            let v = self.phi(j, ty);
                            made[j] = Some(v);
                            work.push(j);
                            v
                        }
                    },
                };
                incoming.push((v, p));
            }
            self.set_phi(made[b].unwrap(), incoming);
        }
        match answer {
            Val::Known(v) => v,
            Val::Join(b) => made[b].unwrap(),
        }
    }

    /// Whether some way from block `b` leads back to it.
    pub(super) fn in_loop(&self, b: usize) -> bool {
        let mut seen = vec![false; self.blocks.len()];
        let mut stack: Vec<usize> = successors(self.blocks[b].term).to_vec();
        while let Some(x) = stack.pop() {
            if x == b {
                return true;
            }
            if !std::mem::replace(&mut seen[x], true) {
                stack.extend(successors(self.blocks[x].term).iter());
            }
        }
        false
    }

    /// The blocks of `body` on the ways from its entry to block `at`, `at` with them, in the
    /// body's order: all the code that runs before the end of `at`, if every way through the
    /// body passes `at`, once. `None` if one does not, or `at` is in a loop. A way may end
    /// before `at` where a loop limit stops a lane ([`Module::limited_latch`]), in a return
    /// that did nothing: those blocks are among them. No other return may: lanes it does not
    /// stop go on, and state a count.
    fn up_to(&self, body: &[usize], at: usize) -> Option<Vec<usize>> {
        if self.in_loop(at) {
            return None;
        }
        let mut before = vec![false; self.blocks.len()];
        before[at] = true;
        loop {
            let more: Vec<usize> = body
                .iter()
                .copied()
                .filter(|&b| !before[b] && successors(self.blocks[b].term).iter().any(|&s| before[s]))
                .collect();
            if more.is_empty() {
                break;
            }
            for b in more {
                before[b] = true;
            }
        }
        let stopped = |b: usize| {
            let block = &self.blocks[b];
            block.phis.is_empty() && block.body.is_empty() && matches!(block.term, Some(Term::Ret))
        };
        let mut with = before.clone();
        for &b in body.iter().filter(|&&b| before[b] && b != at) {
            for &s in successors(self.blocks[b].term).iter().filter(|&&s| !before[s]) {
                // (a way that leaves them elsewhere than at `at` does not pass it)
                if !self.limited.contains(&b) || !stopped(s) {
                    return None;
                }
                with[s] = true;
            }
        }
        let blocks: Vec<usize> = body.iter().copied().filter(|&b| with[b]).collect();
        (blocks.first() == body.first()).then_some(blocks)
    }

    /// Turns the body with markers into the passes of the file's head. The module's entry
    /// stays block 0. Returns why not, with the module untouched and `plan` not called:
    ///
    /// - no primitive marker, no position among the outputs, or no return;
    /// - with a companion, a first-lane marker inside a loop: the companion keeps one value
    ///   for each marker, the one of its last run, and a loop's rounds may read different
    ///   ones.
    pub(crate) fn two_pass(&mut self, plan: Plan<'_>) -> Result<Passes, &'static str> {
        let Plan { vertex, corner_of, nan_block, output, companion, one_companion, indexed, word: word_only } = plan;
        let marks = self.markers();
        if marks.prims.is_empty() {
            return Err("no primitive export");
        }
        let reached = self.reached();
        let body: Vec<usize> = (0..self.blocks.len()).filter(|&b| reached[b]).collect();
        if !body.iter().any(|&b| matches!(self.blocks[b].term, Some(Term::Ret))) {
            return Err("no return");
        }
        // Instructions by what the passes do with them.
        let mut kinds = vec![Kind::Other; self.insts.len()];
        let mut prim = vec![false; self.insts.len()];
        let mut positions = Vec::new();
        for &b in &body {
            for &i in &self.blocks[b].body {
                let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
                let name = self.funcs[*f as usize].name.as_str();
                if name == PRIM || name == COUNT {
                    prim[i as usize] = true;
                } else if !name.starts_with(MARK) {
                    kinds[i as usize] = output(self, name, args);
                    if kinds[i as usize] == Kind::Position {
                        positions.push(b);
                    }
                }
            }
        }
        if positions.is_empty() {
            return Err("no position export");
        }
        if companion.is_some() && marks.firsts.iter().any(|&(b, ..)| self.in_loop(b)) {
            return Err("a first-lane read in a loop");
        }

        // The blocks before the group's primitive count is known, if the body says where.
        let counted = match marks.counts[..] {
            [(at, count)] if !indexed => self.up_to(&body, at).map(|blocks| (blocks, at, count)),
            _ => None,
        };

        let (i1, i32t) = (self.int(1), self.int(32));
        let (yes, no) = (self.bool(true), self.bool(false));
        // With companions, each first-lane marker gets in the body, behind it, the choice
        // between what the companion kept and the pass's own operand: two placeholders (did
        // the companion run the marker; what it kept) that each pass has its values for,
        // and the test and the choice, which the passes copy.
        struct Choice {
            ran: V,
            kept: V,
            test: V,
            choice: V,
        }
        let mut choices: Vec<Choice> = Vec::new();
        if companion.is_some() {
            let zero = self.i32(0);
            for &(b, call, x) in &marks.firsts {
                let V::Inst(at) = call else { unreachable!("a marker is a call") };
                let before = self.blocks[b].body.len();
                let ran = self.mark_thread(b);
                let kept = self.mark_first(b, x);
                let test = self.cmp(b, super::pred::NE, ran, zero);
                let choice = self.select(b, test, kept, x);
                let made: Vec<u32> = self.blocks[b].body.drain(before..).collect();
                let place = self.blocks[b].body.iter().position(|&i| i == at).expect("the marker in its block") + 1;
                self.blocks[b].body.splice(place..place, made);
                choices.push(Choice { ran, kept, test, choice });
            }
            kinds.resize(self.insts.len(), Kind::Other);
            prim.resize(self.insts.len(), false);
        }
        let own_only: Vec<bool> = {
            let mut own = vec![false; self.insts.len()];
            for c in &choices {
                for v in [c.test, c.choice] {
                    if let V::Inst(i) = v {
                        own[i as usize] = true;
                    }
                }
            }
            own
        };
        let entry = self.new_block();
        let vid = vertex(self, entry);
        let thread = if indexed {
            vid
        } else {
            let three = self.i32(3);
            self.bin(entry, Bin::UDiv, vid, three)
        };
        let nan = self.new_block();
        nan_block(self, nan);
        self.terminate(nan, Term::Ret);
        debug_assert!(self.type_of(vid) == i32t && self.type_of(yes) == i1);

        // The way to the count, as lane 0: its first-lane reads are its own operands, as in a
        // companion. Then the vertices past the count leave.
        let mut cur = entry;
        let mut early = None;
        if let Some((blocks, at, count)) = counted {
            let zero = self.i32(0);
            let mut subst: Vec<(V, V)> = marks.threads.iter().map(|&t| (t, zero)).collect();
            subst.extend(marks.firsts.iter().map(|&(_, call, x)| (call, x)));
            for (c, &(_, _, x)) in choices.iter().zip(&marks.firsts) {
                subst.push((c.ran, zero));
                subst.push((c.kept, x));
            }
            // (the copy ends where the count is known)
            let on = self.blocks[at].term.replace(Term::Ret);
            let copy = self.copy_body(&blocks, &subst, &|_, i| {
                prim[i as usize] || kinds[i as usize] != Kind::Other || own_only[i as usize]
            });
            self.blocks[at].term = on;
            // (a first lane its loop limit stopped states no count: a group without primitives)
            for &x in copy.exits.iter().filter(|&&x| x != copy.block(at)) {
                self.terminate(x, Term::Br(nan));
            }
            self.terminate(entry, Term::Br(copy.entry));
            let (end, n) = (copy.block(at), copy.value(count));
            let past = self.cmp(end, super::pred::IUGE, thread, n);
            early = Some(past);
            cur = self.new_block();
            self.terminate(end, Term::CondBr(past, nan, cur));
        }

        // One pass from the open block `cur` at `thread`: the copy and the block its
        // returns lead to. `firsts`: what each first-lane marker is (its operand if none).
        let pass = |m: &mut Module, cur: usize, thread: V, firsts: &[(V, V)], outputs: bool| {
            let mut subst: Vec<(V, V)> = marks.threads.iter().map(|&t| (t, thread)).collect();
            // (a pass whose reads are their operands has no use for the choices)
            let own = firsts.is_empty();
            if own {
                subst.extend(marks.firsts.iter().map(|&(_, call, x)| (call, x)));
                let zero = m.i32(0);
                for (c, &(_, _, x)) in choices.iter().zip(&marks.firsts) {
                    subst.push((c.ran, zero));
                    subst.push((c.kept, x));
                }
            } else {
                subst.extend_from_slice(firsts);
            }
            let copy = m.copy_body(&body, &subst, &|_, i| {
                prim[i as usize] || (!outputs && kinds[i as usize] != Kind::Other) || (own && own_only[i as usize])
            });
            m.terminate(cur, Term::Br(copy.entry));
            let join = m.new_block();
            for &x in &copy.exits {
                m.terminate(x, Term::Br(join));
            }
            (copy, join)
        };
        // The companion of the pass at `thread`: what each first-lane marker is after it,
        // and the open block after it.
        let before = |m: &mut Module, cur: usize, thread: V, copies: &mut u32| {
            let Some(bits) = companion else { return (Vec::new(), cur) };
            if marks.firsts.is_empty() {
                return (Vec::new(), cur);
            }
            let mask = m.i32(!(1u32.checked_shl(bits).unwrap_or(0).wrapping_sub(1)));
            let first = m.bin(cur, Bin::And, thread, mask);
            let (copy, join) = pass(m, cur, first, &[], false);
            *copies += 1;
            let mut kept = Vec::with_capacity(3 * marks.firsts.len());
            let (ran, not) = (m.i32(1), m.i32(0));
            for (c, &(b, call, x)) in choices.iter().zip(&marks.firsts) {
                let zero = m.zero_of(m.type_of(x));
                let v = m.reaching(&[(copy.block(b), copy.value(x))], zero, copy.entry, join);
                let did = m.reaching(&[(copy.block(b), ran)], not, copy.entry, join);
                kept.extend([(call, c.choice), (c.ran, did), (c.kept, v)]);
            }
            (kept, join)
        };

        let mut copies = 0;
        let mut position_tested = false;
        if let Some(store) = word_only {
            let (firsts, cur) = before(self, cur, thread, &mut copies);
            let (copy, join) = pass(self, cur, thread, &firsts, false);
            copies += 1;
            let words: Vec<(usize, V)> = marks.prims.iter().map(|&(b, w)| (copy.block(b), copy.value(w))).collect();
            let zero = self.i32(0);
            let word = self.reaching(&words, zero, copy.entry, join);
            store(self, join, word);
            self.terminate(join, Term::Ret);
        } else {
            // The primitive pass and its word.
            let (corner, first_kept, go) = if indexed {
                (thread, Vec::new(), cur)
            } else {
                let (firsts, cur) = before(self, cur, thread, &mut copies);
                // (the entries whose value is not the choice the passes copy: what the companion
                // ran and kept, computed where every later block has passed)
                let first_kept = firsts.clone();
                let (copy, join) = pass(self, cur, thread, &firsts, false);
                copies += 1;
                let ran: Vec<(usize, V)> = marks.prims.iter().map(|&(b, _)| (copy.block(b), yes)).collect();
                let words: Vec<(usize, V)> = marks.prims.iter().map(|&(b, w)| (copy.block(b), copy.value(w))).collect();
                let has = self.reaching(&ran, no, copy.entry, join);
                let zero = self.i32(0);
                let word = self.reaching(&words, zero, copy.entry, join);
                let (culled, corner) = corner_of(self, join, word, vid);
                let skip = if has == yes {
                    culled
                } else {
                    let none = self.bin(join, Bin::Xor, has, yes);
                    self.bin(join, Bin::Or, none, culled)
                };
                let go = self.new_block();
                self.terminate(join, Term::CondBr(skip, nan, go));
                (corner, first_kept, go)
            };
            // The vertex pass.
            let (firsts, cur) = match companion {
                Some(bits) if one_companion && !first_kept.is_empty() => {
                    let mask = self.i32(!(1u32.checked_shl(bits).unwrap_or(0).wrapping_sub(1)));
                    let prim_wave = self.bin(go, Bin::And, thread, mask);
                    let corner_wave = self.bin(go, Bin::And, corner, mask);
                    let same = self.cmp(go, super::pred::EQ, prim_wave, corner_wave);
                    let other = self.new_block();
                    let (own, ran) = before(self, other, corner, &mut copies);
                    let merged = self.new_block();
                    self.terminate(go, Term::CondBr(same, merged, other));
                    self.terminate(ran, Term::Br(merged));
                    let mut kept = Vec::with_capacity(own.len());
                    for (&(from, first), &(_, second)) in first_kept.iter().zip(&own) {
                        let v = if first == second {
                            first
                        } else {
                            let ty = self.type_of(first);
                            let phi = self.phi(merged, ty);
                            self.set_phi(phi, vec![(first, go), (second, ran)]);
                            phi
                        };
                        kept.push((from, v));
                    }
                    (kept, merged)
                }
                _ => before(self, go, corner, &mut copies),
            };
            let (copy, join) = pass(self, cur, corner, &firsts, true);
            copies += 1;
            let stored: Vec<(usize, V)> = positions.iter().map(|&b| (copy.block(b), yes)).collect();
            let placed = self.reaching(&stored, no, copy.entry, join);
            position_tested = placed != yes;
            if position_tested {
                let done = self.new_block();
                self.terminate(done, Term::Ret);
                self.terminate(join, Term::CondBr(placed, done, nan));
            } else {
                self.terminate(join, Term::Ret);
            }
        }

        // The new entry becomes block 0 (it has no joins and nothing branches to it); the
        // body the copies were made of is left empty, with nothing leading to it.
        self.blocks.swap(0, entry);
        let mut emptied = vec![false; self.blocks.len()];
        for &b in &body {
            let b = if b == 0 { entry } else { b };
            emptied[b] = true;
            let block = &mut self.blocks[b];
            block.phis.clear();
            block.body.clear();
            block.term = Some(Term::Ret);
        }
        // (the body's entry, block 0, cannot be a loop's latch: nothing branches to it)
        self.limited.retain(|&b| !emptied[b]);
        self.drop_unused_functions();
        debug_assert!(self.no_markers_left());
        #[cfg(debug_assertions)]
        if let Err(e) = self.check_blocks() {
            panic!("the passes left a broken module: {e}");
        }
        Ok(Passes { copies, early, position_tested })
    }
}

#[cfg(test)]
pub(crate) mod tests;
