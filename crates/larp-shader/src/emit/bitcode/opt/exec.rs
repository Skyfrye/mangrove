//! `LARP_EXEC_CLEANUP` and `LARP_EXEC_EDGES` (each off unless its variable is set, to anything
//! but `0`, `off`, `false` or `no`; vodka runs both unless told not to): in a program that
//! is not a pixel program, a wave vote (`WaveActiveAnyTrue`) on a predicate a dominating
//! branch edge or an earlier vote in the block has settled gets that answer, and a select of
//! a select of the same condition reads through it (`fold_exec_masks`). With
//! `LARP_EXEC_EDGES` a vote's predicate that the edge's condition implies (`guard_implies`)
//! is answered by the edge too (it has no effect without `LARP_EXEC_CLEANUP`, as in vodka).
//! Exact where the votes are asked of the lanes that took the edge. Port of
//! skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs` `fold_exec_masks`, GPL-3.0.

use super::super::{FxMap, Module, Op, Term, V, for_each_operand};

/// `LARP_EXEC_CLEANUP` (off by default): see the module's doc.
pub(crate) fn exec_cleanup_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_EXEC_CLEANUP"))
}

/// `LARP_EXEC_EDGES` (off by default): see the module's doc.
pub(crate) fn exec_edges_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_EXEC_EDGES"))
}

impl Module {
    /// `LARP_EXEC_CLEANUP` (and, with `implications`, `LARP_EXEC_EDGES`): see the module's
    /// doc. A single incoming branch edge fixes its predicate for every participating lane,
    /// so a vote on that predicate has the same answer. Never propagates votes through joins
    /// or pixel discards.
    pub(super) fn fold_exec_masks(&mut self, implications: bool) -> bool {
        let tree = self.dominator_tree();
        let mut repl = vec![None; self.insts.len()];
        let mut changed = false;
        let mut uses = vec![0usize; self.insts.len()];
        for block in &self.blocks {
            for &id in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(i) = v {
                        uses[i as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                uses[i as usize] += 1;
            }
        }
        let yes_value = self.bool(true);
        let no_value = self.bool(false);
        for &b in &tree.order {
            let mut votes = FxMap::default();
            let mut edge = None;
            let mut vote_edge = None;
            if let &[parent] = tree.preds[b].as_slice()
                && let Some(Term::CondBr(cond, yes, no)) = self.blocks[parent].term
                && yes != no
            {
                let value = self.bool(b == yes);
                votes.insert(cond, value);
                edge = Some((cond, b == yes));
                if let Some([_, predicate]) = self.call_args(cond, "dx.op.waveAnyTrue") {
                    vote_edge = Some((*predicate, b == yes));
                    votes.insert(*predicate, value);
                }
            }
            let mut previous = None;
            for &id in &self.blocks[b].body {
                let v = V::Inst(id);
                if let Some(&[_, predicate]) = self.call_args(v, "dx.op.waveAnyTrue") {
                    let mut implied = None;
                    if implications && !votes.contains_key(&predicate) {
                        if let Some((test, holds)) = edge {
                            implied = self.guard_implies(test, holds, predicate, 4);
                        }
                        if implied.is_none()
                            && let Some((mask, any)) = vote_edge
                        {
                            implied = if any {
                                self.guard_implies(mask, true, predicate, 4).filter(|&v| v)
                            } else {
                                self.guard_implies(mask, false, predicate, 4)
                            };
                        }
                    }
                    let first = *votes.entry(predicate).or_insert(match implied {
                        Some(true) => yes_value,
                        Some(false) => no_value,
                        None => v,
                    });
                    if first != v {
                        repl[id as usize] = Some(first);
                        changed = true;
                    }
                }
                if let Op::Select(c, t, f) = self.insts[id as usize].op {
                    let mut arms = [t, f];
                    for (side, arm) in arms.iter_mut().enumerate() {
                        if Some(*arm) == previous
                            && matches!(*arm, V::Inst(i) if uses[i as usize] == 1)
                            && let Some(&Op::Select(inner, a, b)) = self.op_of(*arm)
                            && inner == c
                        {
                            *arm = [a, b][side];
                            changed = true;
                        }
                    }
                    self.insts[id as usize].op = Op::Select(c, arms[0], arms[1]);
                }
                previous = Some(v);
            }
        }
        if changed {
            self.rewrite_values(&repl);
        }
        changed
    }
}
