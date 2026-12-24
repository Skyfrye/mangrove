//! [`super::GUARDS`]: what a value is needed for, traced back from its uses. A select's
//! sides are needed only where its condition takes them, an `and` or `or` of conditions,
//! and what feeds them, likewise; a branch condition, a write, a join of a loop's header
//! and anything that reads other lanes or memory need the value everywhere. Where every
//! use of a select (an `and`, an `or` of `i1`) needs it only under conditions that decide
//! its own condition, it gives the side taken there: the lowering guards each instruction
//! behind a branch with the branch's condition, and a register's select keeps its old value
//! for the lanes that do not write it, which nothing behind the same condition reads.
//! Exact where the value is read: the lanes where it differs are the lanes whose result
//! no use takes. Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs`
//! (`remove_guarded_selects` and what it asks), GPL-3.0.

use super::super::{Bin, Module, Op, Term, V, for_each_operand};

/// Conditions that hold (each with the side it holds on) wherever a value is needed: at
/// most four, a fifth taking the last place (fewer conditions: needed in more lanes).
#[derive(Clone, Copy, PartialEq, Eq)]
struct GuardSet {
    entries: [(V, bool); 4],
    len: u8,
}

impl GuardSet {
    const DUMMY: (V, bool) = (V::Inst(0), false);

    fn empty() -> Self {
        Self { entries: [Self::DUMMY; 4], len: 0 }
    }

    fn single(v: V, holds: bool) -> Self {
        Self {
            entries: [(v, holds), Self::DUMMY, Self::DUMMY, Self::DUMMY],
            len: 1,
        }
    }

    fn slice(&self) -> &[(V, bool)] {
        &self.entries[..self.len as usize]
    }

    fn push(&mut self, v: V, holds: bool) {
        if self.slice().contains(&(v, holds)) {
            return;
        }
        if (self.len as usize) < self.entries.len() {
            self.entries[self.len as usize] = (v, holds);
            self.len += 1;
        } else {
            self.entries[3] = (v, holds);
        }
    }

    fn with(mut self, v: V, holds: bool) -> Self {
        self.push(v, holds);
        self
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Demand {
    #[default]
    Unused,
    When(GuardSet),
    Always,
}

impl Demand {
    fn record(self, demands: &mut [Self], operand: V) {
        if let V::Inst(i) = operand {
            let previous = &mut demands[i as usize];
            if *previous == Self::Unused {
                *previous = self;
            } else if *previous != self && self != Self::Unused {
                *previous = Self::Always;
            }
        }
    }
}

impl Module {
    pub(super) fn dominates(idom: &[usize], a: usize, mut b: usize) -> bool {
        loop {
            if b == a {
                return true;
            }
            let p = idom[b];
            if p == b || p == usize::MAX {
                return false;
            }
            b = p;
        }
    }

    pub(super) fn guard_implies(&self, guard: V, holds: bool, target: V, depth: u32) -> Option<bool> {
        if guard == target {
            return Some(holds);
        }
        if depth == 0 {
            return None;
        }
        if let Some(op) = self.op_of(guard) {
            match *op {
                Op::Bin(Bin::And, a, b) if holds => {
                    if let Some(r) = self.guard_implies(a, true, target, depth - 1) {
                        return Some(r);
                    }
                    if let Some(r) = self.guard_implies(b, true, target, depth - 1) {
                        return Some(r);
                    }
                }
                Op::Bin(Bin::Or, a, b) if !holds => {
                    if let Some(r) = self.guard_implies(a, false, target, depth - 1) {
                        return Some(r);
                    }
                    if let Some(r) = self.guard_implies(b, false, target, depth - 1) {
                        return Some(r);
                    }
                }
                Op::Bin(Bin::Xor, a, b) => {
                    let inner = match (self.int_k(a), self.int_k(b)) {
                        (None, Some((1, 1))) => Some(a),
                        (Some((1, 1)), None) => Some(b),
                        _ => None,
                    };
                    if let Some(x) = inner
                        && let Some(r) = self.guard_implies(x, !holds, target, depth - 1)
                    {
                        return Some(r);
                    }
                }
                Op::Select(c, t, f) if self.int_bits(self.type_of(guard)) == Some(1) => {
                    let kt = self.int_k(t).map(|k| k.1);
                    let kf = self.int_k(f).map(|k| k.1);
                    if holds {
                        if kt == Some(0) {
                            if let Some(r) = self.guard_implies(c, false, target, depth - 1) {
                                return Some(r);
                            }
                            if let Some(r) = self.guard_implies(f, true, target, depth - 1) {
                                return Some(r);
                            }
                        } else if kf == Some(0) {
                            if let Some(r) = self.guard_implies(c, true, target, depth - 1) {
                                return Some(r);
                            }
                            if let Some(r) = self.guard_implies(t, true, target, depth - 1) {
                                return Some(r);
                            }
                        }
                    } else if kt == Some(1) {
                        if let Some(r) = self.guard_implies(c, false, target, depth - 1) {
                            return Some(r);
                        }
                        if let Some(r) = self.guard_implies(f, false, target, depth - 1) {
                            return Some(r);
                        }
                    } else if kf == Some(1) {
                        if let Some(r) = self.guard_implies(c, true, target, depth - 1) {
                            return Some(r);
                        }
                        if let Some(r) = self.guard_implies(t, false, target, depth - 1) {
                            return Some(r);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(nt) = self.bool_not(target) {
            return self.guard_implies(guard, holds, nt, depth - 1).map(|v| !v);
        }
        None
    }

    /// Operations whose output depends only on the operands of this lane.
    /// Memory, handles and operations that observe other lanes end the walk.
    pub(super) fn propagates_demand(&self, op: &Op) -> bool {
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) => true,
            Op::Call(f, args) => {
                let Some(name) = self.funcs[*f as usize].name.strip_prefix("dx.op.") else {
                    return false;
                };
                match name.split('.').next().unwrap() {
                    "unary" => args
                        .first()
                        .and_then(|&v| self.int_value(v))
                        .is_some_and(|code| matches!(code, 6..=29)),
                    "binary"
                    | "tertiary"
                    | "unaryBits"
                    | "dot2"
                    | "dot3"
                    | "dot4"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16" => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn guards_imply(&self, gs: &GuardSet, target: V, depth: u32) -> Option<bool> {
        for &(g, h) in gs.slice() {
            if let Some(r) = self.guard_implies(g, h, target, depth) {
                return Some(r);
            }
        }
        if depth > 0
            && let Some(op) = self.op_of(target)
        {
            match *op {
                Op::Bin(Bin::And, a, b) => {
                    let ra = self.guards_imply(gs, a, depth - 1);
                    if ra == Some(false) {
                        return Some(false);
                    }
                    let rb = self.guards_imply(gs, b, depth - 1);
                    if rb == Some(false) {
                        return Some(false);
                    }
                    if ra == Some(true) && rb == Some(true) {
                        return Some(true);
                    }
                }
                Op::Bin(Bin::Or, a, b) => {
                    let ra = self.guards_imply(gs, a, depth - 1);
                    if ra == Some(true) {
                        return Some(true);
                    }
                    let rb = self.guards_imply(gs, b, depth - 1);
                    if rb == Some(true) {
                        return Some(true);
                    }
                    if ra == Some(false) && rb == Some(false) {
                        return Some(false);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn collect_conjuncts(&self, g: V, h: bool, out: &mut [(V, bool); 16], len: &mut usize, depth: u32) {
        if *len >= out.len() {
            return;
        }
        if !out[..*len].contains(&(g, h)) {
            out[*len] = (g, h);
            *len += 1;
        }
        if depth == 0 || *len >= out.len() {
            return;
        }
        let Some(op) = self.op_of(g) else { return };
        match *op {
            Op::Bin(Bin::And, a, b) if h => {
                self.collect_conjuncts(a, true, out, len, depth - 1);
                self.collect_conjuncts(b, true, out, len, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !h => {
                self.collect_conjuncts(a, false, out, len, depth - 1);
                self.collect_conjuncts(b, false, out, len, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => match (self.int_k(a), self.int_k(b)) {
                (None, Some((1, 1))) => self.collect_conjuncts(a, !h, out, len, depth - 1),
                (Some((1, 1)), None) => self.collect_conjuncts(b, !h, out, len, depth - 1),
                _ => {}
            },
            Op::Select(c, t, f) if self.int_bits(self.type_of(g)) == Some(1) => {
                let kt = self.int_k(t).map(|k| k.1);
                let kf = self.int_k(f).map(|k| k.1);
                if h {
                    if kt == Some(0) {
                        self.collect_conjuncts(c, false, out, len, depth - 1);
                        self.collect_conjuncts(f, true, out, len, depth - 1);
                    } else if kf == Some(0) {
                        self.collect_conjuncts(c, true, out, len, depth - 1);
                        self.collect_conjuncts(t, true, out, len, depth - 1);
                    }
                } else if kt == Some(1) {
                    self.collect_conjuncts(c, false, out, len, depth - 1);
                    self.collect_conjuncts(f, false, out, len, depth - 1);
                } else if kf == Some(1) {
                    self.collect_conjuncts(c, true, out, len, depth - 1);
                    self.collect_conjuncts(t, false, out, len, depth - 1);
                }
            }
            _ => {}
        }
    }

    fn record_demand(&self, demands: &mut [Demand], demand: Demand, operand: V) {
        let V::Inst(i) = operand else { return };
        let previous = &mut demands[i as usize];
        if *previous == Demand::Unused {
            *previous = demand;
        } else if *previous != demand && demand != Demand::Unused {
            match (*previous, demand) {
                (Demand::When(g1), Demand::When(g2)) => {
                    let mut merged = GuardSet::empty();
                    for &(a, ha) in g1.slice() {
                        if self.guards_imply(&g2, a, 4) == Some(ha) {
                            merged.push(a, ha);
                        }
                    }
                    for &(b, hb) in g2.slice() {
                        if self.guards_imply(&g1, b, 4) == Some(hb) {
                            merged.push(b, hb);
                        }
                    }
                    if merged.len == 0 {
                        let mut c1 = [GuardSet::DUMMY; 16];
                        let mut n1 = 0usize;
                        for &(a, ha) in g1.slice() {
                            self.collect_conjuncts(a, ha, &mut c1, &mut n1, 5);
                        }
                        for &(a, ha) in &c1[..n1] {
                            if self.guards_imply(&g2, a, 5) == Some(ha) {
                                merged.push(a, ha);
                            }
                        }
                    }
                    *previous = if merged.len > 0 {
                        Demand::When(merged)
                    } else {
                        Demand::Always
                    };
                }
                _ => *previous = Demand::Always,
            }
        }
    }

    /// Trace use conditions back from register selects, including through nested
    /// selects, shared ALU expressions, and acyclic `Op::Phi` joins whenever
    /// every use needs the same or implied lanes.
    pub(super) fn remove_guarded_selects(&mut self) -> bool {
        let tree = self.dominator_tree();
        let effects = self.effects();
        let k_false = self.bool(false);
        let k_true = self.bool(true);
        let nb = self.blocks.len();
        let mut rpo_pos = vec![usize::MAX; nb];
        for (pos, &b) in tree.order.iter().enumerate() {
            rpo_pos[b] = pos;
        }
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut phi_always = vec![false; nb];
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                def_block[p as usize] = b;
            }
            for &id in &self.blocks[b].body {
                def_block[id as usize] = b;
            }
            if tree.preds[b]
                .iter()
                .any(|&pred| rpo_pos[pred] == usize::MAX || rpo_pos[pred] >= rpo_pos[b])
            {
                phi_always[b] = true;
            }
        }
        let mut demands = vec![Demand::Unused; self.insts.len()];
        let mut repl = vec![None; self.insts.len()];
        for &b in &tree.order {
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                Demand::Always.record(&mut demands, c);
            }
            if phi_always[b] {
                for &p in &self.blocks[b].phis {
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        Demand::Always.record(&mut demands, v);
                    });
                }
            }
        }
        let mut changed = false;
        for &b in tree.order.iter().rev() {
            for &i in self.blocks[b].body.iter().rev() {
                let op = &self.insts[i as usize].op;
                let demand = demands[i as usize];
                if demand == Demand::Unused && !self.has_effect(&effects, i) {
                    continue;
                }
                match *op {
                    Op::Select(c, t, f) => {
                        if let Demand::When(gs) = demand
                            && let Some(c_val) = self.guards_imply(&gs, c, 5)
                        {
                            let chosen = if c_val { t } else { f };
                            self.record_demand(&mut demands, demand, chosen);
                            repl[i as usize] = Some(chosen);
                            changed = true;
                        } else {
                            self.record_demand(&mut demands, demand, c);
                            let dt = match demand {
                                Demand::When(gs) => Demand::When(gs.with(c, true)),
                                _ => Demand::When(GuardSet::single(c, true)),
                            };
                            let df = match demand {
                                Demand::When(gs) => Demand::When(gs.with(c, false)),
                                _ => Demand::When(GuardSet::single(c, false)),
                            };
                            self.record_demand(&mut demands, dt, t);
                            self.record_demand(&mut demands, df, f);
                        }
                    }
                    Op::Bin(Bin::And, a, b_op)
                        if self.int_bits(self.insts[i as usize].ty) == Some(1) =>
                    {
                        if let Demand::When(gs) = demand {
                            if let Some(av) = self.guards_imply(&gs, a, 4) {
                                let chosen = if av { b_op } else { k_false };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                            if let Some(bv) = self.guards_imply(&gs, b_op, 4) {
                                let chosen = if bv { a } else { k_false };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                        }
                        self.record_demand(&mut demands, demand, a);
                        self.record_demand(&mut demands, demand, b_op);
                    }
                    Op::Bin(Bin::Or, a, b_op)
                        if self.int_bits(self.insts[i as usize].ty) == Some(1) =>
                    {
                        if let Demand::When(gs) = demand {
                            if let Some(av) = self.guards_imply(&gs, a, 4) {
                                let chosen = if av { k_true } else { b_op };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                            if let Some(bv) = self.guards_imply(&gs, b_op, 4) {
                                let chosen = if bv { k_true } else { a };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                        }
                        self.record_demand(&mut demands, demand, a);
                        self.record_demand(&mut demands, demand, b_op);
                    }
                    _ => {
                        let operands = if self.propagates_demand(op) {
                            demand
                        } else {
                            Demand::Always
                        };
                        for_each_operand(op, |v| self.record_demand(&mut demands, operands, v));
                    }
                }
            }
            if !phi_always[b] {
                for &p in &self.blocks[b].phis {
                    let d = demands[p as usize];
                    if d == Demand::Unused {
                        continue;
                    }
                    let phi_d = match d {
                        Demand::When(gs) => {
                            let mut kept = GuardSet::empty();
                            for &(g, h) in gs.slice() {
                                let dom_ok = match g {
                                    V::Inst(gi) => {
                                        let gb = def_block[gi as usize];
                                        gb != usize::MAX
                                            && gb != b
                                            && Self::dominates(&tree.idom, gb, b)
                                    }
                                    _ => true,
                                };
                                if dom_ok {
                                    kept.push(g, h);
                                }
                            }
                            if kept.len > 0 {
                                Demand::When(kept)
                            } else {
                                Demand::Always
                            }
                        }
                        other => other,
                    };
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        self.record_demand(&mut demands, phi_d, v);
                    });
                }
            }
        }
        if changed {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.rewrite_values(&repl);
        }
        changed
    }

}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V, pred};
    use super::super::{Extra, GUARDS, MODULE};

    /// `s = c ? x : y`, read only through `s + 1` on the side of `c ? s + 1 : z` that `c`
    /// takes: `s` is `x` wherever it is needed. With the port the add reads `x`; without it,
    /// the select stays; a second use of `s` everywhere keeps it.
    #[test]
    fn a_select_read_only_where_its_condition_holds_gives_that_side() {
        for (ports, other_use, gone) in [(0, false, false), (GUARDS, false, true), (GUARDS, true, false)] {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
            let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let b = m.new_block();
            let (zero, one, two, three) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3));
            let x = m.call(b, reads, vec![zero, zero]);
            let y = m.call(b, reads, vec![one, zero]);
            let z = m.call(b, reads, vec![two, zero]);
            let k = m.call(b, reads, vec![three, zero]);
            let c = m.cmp(b, pred::SLT, k, zero);
            let s = m.select(b, c, x, y);
            let t = m.bin(b, Bin::Add, s, one);
            let r = m.select(b, c, t, z);
            m.call(b, writes, vec![zero, r]);
            if other_use {
                m.call(b, writes, vec![one, s]);
            }
            m.terminate(b, Term::Ret);
            m.optimise(MODULE, &Extra { passes: ports, ..Extra::default() });
            let V::Inst(t) = t else { unreachable!() };
            let reads_x = matches!(m.insts[t as usize].op, Op::Bin(Bin::Add, a, _) if a == x);
            assert_eq!(reads_x, gone, "ports {ports:#x}, other use {other_use}");
        }
    }
}
