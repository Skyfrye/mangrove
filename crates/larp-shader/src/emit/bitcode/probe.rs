//! Calls of a finished body replaced by other code, for the compute probes of a mesh
//! program's two forms ([`crate::emit::probe`], the offline equality harness of
//! `LARP_MESHVS`). Nothing here runs in a translation the layer asks for.

use super::{Const, Module, Op, Term, V, map_operands};

/// What becomes of a call ([`Module::replace_calls`]).
pub(crate) enum Call {
    /// It stays where it is.
    Keep,
    /// It goes, and nothing reads it (a call without a value).
    Drop,
    /// It goes, and this value stands for it wherever it was read.
    Value(V),
    /// It stays where it is, with these arguments (as many, of the same types).
    Args(Vec<V>),
}

impl Module {
    /// Asks `f` about every call in the blocks the entry reaches, in the blocks' order and
    /// each block's own: the block, the called function's name and the arguments. What `f`
    /// builds in that block meanwhile (with the module's own builders) takes the call's
    /// place in the block's order, the call itself coming last if it is kept. Declarations
    /// no call names any more leave the module.
    pub(crate) fn replace_calls(&mut self, f: &mut dyn FnMut(&mut Module, usize, &str, &[V]) -> Call) {
        let reached = self.reached();
        let mut gone: Vec<(u32, V)> = Vec::new();
        for b in (0..self.blocks.len()).filter(|&b| reached[b]) {
            let old = std::mem::take(&mut self.blocks[b].body);
            for i in old {
                let call = match &self.insts[i as usize].op {
                    Op::Call(g, args) => Some((self.funcs[*g as usize].name.clone(), args.clone())),
                    _ => None,
                };
                let Some((name, args)) = call else {
                    self.blocks[b].body.push(i);
                    continue;
                };
                match f(self, b, &name, &args) {
                    Call::Keep => self.blocks[b].body.push(i),
                    Call::Drop => {}
                    Call::Value(v) => gone.push((i, v)),
                    Call::Args(new) => {
                        if let Op::Call(_, args) = &mut self.insts[i as usize].op {
                            debug_assert_eq!(args.len(), new.len());
                            *args = new;
                        }
                        self.blocks[b].body.push(i);
                    }
                }
            }
        }
        if !gone.is_empty() {
            let mut stands: Vec<Option<V>> = vec![None; self.insts.len()];
            for &(i, v) in &gone {
                stands[i as usize] = Some(v);
            }
            let map = |v: &mut V| {
                if let V::Inst(j) = *v
                    && let Some(x) = stands[j as usize]
                {
                    *v = x;
                }
            };
            for inst in &mut self.insts {
                map_operands(&mut inst.op, map);
            }
            for block in &mut self.blocks {
                if let Some(Term::CondBr(c, ..)) = &mut block.term {
                    map(c);
                }
            }
        }
        self.drop_unused_functions();
    }

    /// The number of instructions in `block` that are no joins.
    pub(crate) fn body_len(&self, block: usize) -> usize {
        self.blocks[block].body.len()
    }

    /// Moves the instructions of `block` from place `from` on (what was built since
    /// [`Module::body_len`] gave `from`) to the block's front, in their order. For values
    /// of the entry block that everything after must be able to read.
    pub(crate) fn to_front(&mut self, block: usize, from: usize) {
        self.blocks[block].body.rotate_left(from);
    }

    /// The called function's name and the arguments, if a call made `v`.
    pub(crate) fn call_parts(&self, v: V) -> Option<(&str, &[V])> {
        match v {
            V::Inst(i) => match &self.insts[i as usize].op {
                Op::Call(g, args) => Some((self.funcs[*g as usize].name.as_str(), args.as_slice())),
                _ => None,
            },
            _ => None,
        }
    }

    /// The fields of a constant struct or array of integers.
    pub(crate) fn aggregate_ints(&self, v: V) -> Option<Vec<i64>> {
        let V::Const(i) = v else { return None };
        let Const::Aggregate(fields) = &self.consts[i as usize].1 else { return None };
        fields.iter().map(|&f| self.int_value(V::Const(f))).collect()
    }

    /// Both operands of `v`, if an `and` made it.
    #[cfg(test)]
    pub(crate) fn and_parts(&self, v: V) -> Option<(V, V)> {
        match v {
            V::Inst(i) => match self.insts[i as usize].op {
                Op::Bin(super::Bin::And, a, b) => Some((a, b)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The arguments of every call of the function `name` in the reached blocks.
    #[cfg(test)]
    pub(crate) fn calls_of(&self, name: &str) -> Vec<Vec<V>> {
        let reached = self.reached();
        let mut out = Vec::new();
        for b in (0..self.blocks.len()).filter(|&b| reached[b]) {
            for &i in &self.blocks[b].body {
                if let Op::Call(g, args) = &self.insts[i as usize].op
                    && self.funcs[*g as usize].name == name
                {
                    out.push(args.clone());
                }
            }
        }
        out
    }

    /// Condition and both values of `v`, if a select made it.
    pub(crate) fn select_parts(&self, v: V) -> Option<(V, V, V)> {
        match v {
            V::Inst(i) => match self.insts[i as usize].op {
                Op::Select(c, t, f) => Some((c, t, f)),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::twice::tests::eval;
    use super::super::{Attr, Bin};
    use super::*;

    /// A call with a value is replaced by code built in its place, a call without one is
    /// dropped, the others stay, and the order of the block is kept.
    #[test]
    fn calls_are_replaced_in_place() {
        let mut m = Module::default();
        let (void, i32t) = (m.void(), m.int(32));
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let seven = m.i32(7);
        let a = m.mark_thread(b);
        let sum = m.bin(b, Bin::Add, a, seven);
        let gone = m.dx_op("gone", Attr::NoUnwind, void, i32t, &[sum]);
        let k = m.i32(1);
        m.call(b, gone, vec![k, sum]);
        let kept = m.dx_op("kept.i32", Attr::ReadNone, i32t, i32t, &[sum]);
        let last = m.call(b, kept, vec![k, sum]);
        let twice = m.bin(b, Bin::Add, last, sum);
        m.terminate(b, Term::Ret);
        let front = m.body_len(b);
        let five = m.i32(5);
        let early = m.bin(b, Bin::Add, five, five);
        m.to_front(b, front);
        let mut seen = Vec::new();
        m.replace_calls(&mut |m, block, name, args| {
            seen.push(name.to_owned());
            match name {
                "larp.mark.thread" => {
                    let one = m.i32(1);
                    Call::Value(m.bin(block, Bin::Shl, early, one))
                }
                "dx.op.gone" => {
                    assert_eq!(args.len(), 2);
                    Call::Drop
                }
                "dx.op.kept.i32" => {
                    let three = m.i32(3);
                    let masked = m.bin(block, Bin::And, args[1], three);
                    Call::Args(vec![args[0], masked])
                }
                _ => Call::Keep,
            }
        });
        assert_eq!(seen, ["larp.mark.thread", "dx.op.gone", "dx.op.kept.i32"]);
        assert_eq!(m.called(), ["dx.op.kept.i32"]);
        assert!(m.no_markers_left());
        // early = 10 at the front; the marker is 20; sum 27; the kept call's value is given
        assert_eq!(eval(&m, sum, &[]), 27);
        assert_eq!(eval(&m, twice, &[(last, 100)]), 127);
        // the kept call reads its new argument, built before it: sum & 3
        let kept = m.calls_of("dx.op.kept.i32");
        assert_eq!(kept.len(), 1);
        assert_eq!(m.and_parts(kept[0][1]).map(|(a, _)| a), Some(sum));
        assert_eq!(eval(&m, kept[0][1], &[]), 27 & 3);
        m.check_blocks().unwrap();
    }
}
