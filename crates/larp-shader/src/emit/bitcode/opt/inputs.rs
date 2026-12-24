//! `LARP_GFX_REG_OPT`, `LARP_LOCAL_INPUTS` and `LARP_INPUT_CASTS` (each off unless its variable
//! is set, to anything but `0`, `off`, `false` or `no`; vodka runs all three unless told not
//! to). In a pixel program (`LARP_GFX_REG_OPT`), the loads of interpolants and the casts of
//! them move down to the block that first needs them (`sink_stage_inputs`; never into a
//! loop, and only where every use is a lane-local operation); with `LARP_LOCAL_INPUTS`
//! after that, one load for each interpolant of a block, put just before the instruction
//! that first reads it (`local_inputs`), and with `LARP_INPUT_CASTS` also the casts of an
//! interpolant read once, more than 8 instructions after the load, moved down to their use
//! (`delay_input_casts`). The last two run only inside `LARP_GFX_REG_OPT`, as in vodka. They
//! change where a value is computed, never what. Not ported: the automatic pick of the
//! register-pressure optimisation profile (`LARP_GFX_REG_OPT`'s other use; this tree has no
//! profiles). Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs`, GPL-3.0.

use super::super::{Cast, FxMap, Module, Op, Term, V, for_each_operand};
use super::{Effect, resolve};
use std::collections::BTreeMap;

/// `LARP_GFX_REG_OPT` (off by default): see the module's doc.
pub(crate) fn gfx_reg_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_GFX_REG_OPT"))
}

/// `LARP_LOCAL_INPUTS` (off by default): see the module's doc.
pub(crate) fn local_inputs_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_LOCAL_INPUTS"))
}

/// `LARP_INPUT_CASTS` (off by default): see the module's doc.
pub(crate) fn input_casts_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_INPUT_CASTS"))
}

impl Module {
    /// An operation of one lane's own operands, which a use of an interpolant may sink to.
    fn lane_local_use(&self, i: u32) -> bool {
        let op = &self.insts[i as usize].op;
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
            Op::Call(f, _) => {
                self.propagates_demand(op) || self.funcs[*f as usize].name.starts_with("dx.op.storeOutput.")
            }
            _ => false,
        }
    }

    /// The nesting depth of loops of each block.
    fn loop_depths(&self, tree: &super::Tree) -> Vec<u32> {
        let nb = self.blocks.len();
        let mut depth = vec![0u32; nb];
        let mut headers: FxMap<usize, Vec<usize>> = FxMap::default();
        for &h in &tree.order {
            for &p in &tree.preds[h] {
                if Self::dominates(&tree.idom, h, p) {
                    headers.entry(h).or_default().push(p);
                }
            }
        }
        let mut in_loop = vec![false; nb];
        let mut work = Vec::new();
        // (the depths are sums: the order of the headers does not matter)
        for (h, tails) in headers {
            in_loop.fill(false);
            in_loop[h] = true;
            work.clear();
            for t in tails {
                if !in_loop[t] {
                    in_loop[t] = true;
                    work.push(t);
                }
            }
            while let Some(b) = work.pop() {
                for &p in &tree.preds[b] {
                    if p < nb && !in_loop[p] {
                        in_loop[p] = true;
                        work.push(p);
                    }
                }
            }
            for b in 0..nb {
                if in_loop[b] {
                    depth[b] += 1;
                }
            }
        }
        depth
    }

    /// `LARP_GFX_REG_OPT`: see the module's doc. Interpolant loads and the casts of them move
    /// down to the lowest block that dominates every use (never into a loop), where all their
    /// uses are lane-local operations.
    pub(super) fn sink_stage_inputs(&mut self) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let is_input: Vec<bool> = self.funcs.iter().map(|f| f.name.starts_with("dx.op.loadInput.")).collect();
        if !is_input.iter().any(|&r| r) {
            return false;
        }
        let tree = self.dominator_tree();
        let loop_depth = self.loop_depths(&tree);
        let reached = |b: usize| b == 0 || tree.idom.get(b).is_some_and(|&d| d != usize::MAX);
        // the depth of each block in the dominator tree, for the common dominator of two
        let mut level = vec![0usize; self.blocks.len()];
        for &b in tree.order.iter().skip(1) {
            level[b] = level[tree.idom[b]] + 1;
        }
        let common = |mut a: usize, mut b: usize| {
            while a != b {
                if level[a] >= level[b] {
                    a = tree.idom[a];
                } else {
                    b = tree.idom[b];
                }
            }
            a
        };
        let mut changed = false;
        for round in 0..2 {
            let ni = self.insts.len();
            let input_call =
                |m: &Self, v: V| matches!(m.op_of(v), Some(Op::Call(f, _)) if is_input[*f as usize]);
            let movable = |m: &Self, id: u32| match &m.insts[id as usize].op {
                Op::Call(f, _) => round == 1 && is_input[*f as usize],
                &Op::Cast(Cast::Bitcast | Cast::ZExt, src) => round == 0 && input_call(m, src),
                _ => false,
            };
            let mut lca = vec![usize::MAX; ni];
            let mut pinned = vec![false; ni];
            let add_use = |lca: &mut [usize], v: V, at: usize| {
                if let V::Inst(u) = v {
                    let cur = lca[u as usize];
                    lca[u as usize] = if cur == usize::MAX { at } else { common(cur, at) };
                }
            };
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    if let Op::Phi(incoming) = &self.insts[p as usize].op {
                        for &(v, from) in incoming {
                            if reached(from) {
                                add_use(&mut lca, v, from);
                            } else if let V::Inst(u) = v {
                                pinned[u as usize] = true;
                            }
                        }
                    }
                }
                for &id in &self.blocks[b].body {
                    let local = self.lane_local_use(id);
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        add_use(&mut lca, v, b);
                        if !local && let V::Inst(u) = v {
                            pinned[u as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(v, _, _)) = self.blocks[b].term {
                    add_use(&mut lca, v, b);
                }
            }
            for (b, blk) in self.blocks.iter().enumerate() {
                if reached(b) {
                    continue;
                }
                for &id in blk.phis.iter().chain(&blk.body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            pinned[u as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), _, _)) = blk.term {
                    pinned[u as usize] = true;
                }
            }
            let mut moved = vec![false; ni];
            let mut prefix: Vec<Vec<u32>> = vec![Vec::new(); self.blocks.len()];
            for &b in &tree.order {
                for &id in &self.blocks[b].body {
                    if pinned[id as usize] || lca[id as usize] == usize::MAX || !movable(self, id) {
                        continue;
                    }
                    let mut dst = lca[id as usize];
                    while dst != b && loop_depth[dst] > loop_depth[b] {
                        dst = tree.idom[dst];
                    }
                    if dst == b || !Self::dominates(&tree.idom, b, dst) {
                        continue;
                    }
                    moved[id as usize] = true;
                    prefix[dst].push(id);
                    changed = true;
                }
            }
            if !changed {
                continue;
            }
            for &b in &tree.order {
                let mut body = std::mem::take(&mut prefix[b]);
                for id in self.blocks[b].body.drain(..) {
                    if !moved[id as usize] {
                        body.push(id);
                    }
                }
                self.blocks[b].body = body;
            }
        }
        changed
    }

    /// `LARP_INPUT_CASTS`: the cast of an interpolant that is read once, 8 or more
    /// instructions after the load and by a lane-local operation, moves down to that use (no
    /// write or lane operation between).
    fn delay_input_casts(&mut self) {
        let effects = self.effects();
        for b in 0..self.blocks.len() {
            let body = &self.blocks[b].body;
            if body.len() < 12 {
                continue;
            }
            let mut reads = FxMap::default();
            for &id in body {
                if let Op::Call(f, args) = &self.insts[id as usize].op
                    && self.funcs[*f as usize].name.starts_with("dx.op.loadInput.")
                    && args.iter().all(|v| matches!(v, V::Const(_)))
                {
                    reads.insert(id, 0usize);
                }
            }
            if reads.is_empty() {
                continue;
            }
            let mut casts: FxMap<u32, (u32, usize, usize)> = FxMap::default();
            let mut pending = FxMap::default();
            let mut epoch = 0usize;
            for (at, &id) in body.iter().enumerate() {
                let op = &self.insts[id as usize].op;
                for_each_operand(op, |v| {
                    let V::Inst(src) = v else { return };
                    if let Some(count) = reads.get_mut(&src) {
                        *count += 1;
                    }
                    if let Some((input, start, segment)) = casts.remove(&src)
                        && epoch == segment
                        && at >= start + 8
                        && self.lane_local_use(id)
                    {
                        pending.insert(src, (input, id));
                    }
                });
                if let Op::Cast(Cast::Bitcast | Cast::ZExt, V::Inst(input)) = *op
                    && reads.contains_key(&input)
                {
                    casts.insert(id, (input, at, epoch));
                }
                if matches!(self.class(&effects, id), Effect::Writes | Effect::Lanes) {
                    epoch += 1;
                }
            }
            pending.retain(|_, (input, _)| reads[&*input] == 1);
            if pending.is_empty() {
                continue;
            }
            let mut before: FxMap<u32, Vec<u32>> = FxMap::default();
            let mut out = Vec::with_capacity(body.len());
            for &id in body {
                if let Some((_, first)) = pending.get(&id) {
                    before.entry(*first).or_default().push(id);
                } else {
                    if let Some(ids) = before.remove(&id) {
                        out.extend(ids);
                    }
                    out.push(id);
                }
            }
            self.blocks[b].body = out;
        }
    }

    /// `LARP_LOCAL_INPUTS` (with `LARP_INPUT_CASTS` and `casts`): see the module's doc. One
    /// load for each interpolant of a block, placed just before its first reader (and the
    /// loads nothing reads in the block at its end).
    pub(super) fn local_inputs(&mut self, casts: bool) {
        if !self.funcs.iter().any(|f| f.name.starts_with("dx.op.loadInput.")) {
            return;
        }
        if casts {
            self.delay_input_casts();
        }
        let mut repl = vec![None; self.insts.len()];
        for block in &mut self.blocks {
            let mut seen = FxMap::default();
            let mut pending = BTreeMap::new();
            let mut out = Vec::with_capacity(block.body.len());
            for id in std::mem::take(&mut block.body) {
                let op = &self.insts[id as usize].op;
                if let Op::Call(f, args) = op
                    && self.funcs[*f as usize].name.starts_with("dx.op.loadInput.")
                    && args.iter().all(|arg| matches!(arg, V::Const(_)))
                {
                    let first = *seen.entry((*f, args.clone())).or_insert(id);
                    if first != id {
                        repl[id as usize] = Some(V::Inst(first));
                    } else {
                        pending.insert(id, ());
                    }
                    continue;
                }
                for_each_operand(op, |arg| {
                    if let V::Inst(src) = resolve(&repl, arg)
                        && pending.remove(&src).is_some()
                    {
                        out.push(src);
                    }
                });
                out.push(id);
            }
            out.extend(pending.into_keys());
            block.body = out;
        }
        self.rewrite_values(&repl);
    }
}
