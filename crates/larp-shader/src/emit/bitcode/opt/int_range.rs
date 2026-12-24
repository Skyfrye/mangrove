//! [`super::INT_RANGE`]: integer bounds in the folding. A `UMin` with a constant that the
//! clamped value cannot pass gives that value (an address the lowering clamps to its view
//! and has already masked or shifted into range), a `UMax(a + b, a)` whose sum cannot wrap
//! gives the sum, `a + b < a` that cannot wrap is false, an `and` that clears no bit its
//! value can have gives the value, and two integer casts in a row become one. Exact: each
//! gives the value the instruction computes for every input. Port of skuza-oss/vodka v0.8.1
//! (da4549a) `emit/bitcode/opt.rs` (`simplify_integer`, `share_view_shift_bounds`), GPL-3.0.

use super::super::{Bin, Cast, Module, Op, V, pred};

impl Module {
    /// The sum in UMax(sum, term) is already at least term if it cannot wrap.
    pub(super) fn nonwrapping_max_sum(&self, op: &Op) -> Option<V> {
        let (a, b) = self.binary_i32_operands(op, 39)?;
        for (sum, term) in [(a, b), (b, a)] {
            if let Some(&Op::Bin(Bin::Add, x, y)) = self.op_of(sum)
                && (term == x || term == y)
                && self.add_cannot_wrap(x, y, 32, 8)
            {
                return Some(sum);
            }
        }
        None
    }

    /// Folds integer address operations and composes casts without changing width or signedness.
    pub(super) fn simplify_integer(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let inst = &self.insts[i as usize];
        match inst.op {
            Op::Cmp(pred::IULT, sum, base) => {
                let &Op::Bin(Bin::Add, a, b) = self.op_of(sum)? else {
                    return None;
                };
                let bits = self.int_bits(self.type_of(sum))?;
                if (base == a || base == b) && self.add_cannot_wrap(a, b, bits, 8) {
                    return Some(self.bool(false));
                }
                None
            }
            Op::Call(..) => {
                if let Some(sum) = self.nonwrapping_max_sum(&inst.op) {
                    return Some(sum);
                }
                let (x, limit) = self.umin_limit(&inst.op)?;
                if self.unsigned_max(x, 32, 6) <= limit {
                    return Some(x);
                }
                if self.int_k(x).is_some() {
                    return Some(self.k(inst.ty, 32, limit));
                }
                // If the outer clamp is tighter, apply it directly to the input.
                if let V::Inst(inner) = x
                    && let Some((input, _)) = self.umin_limit(&self.insts[inner as usize].op)
                    && let Op::Call(_, args) = &mut self.insts[i as usize].op
                {
                    for arg in &mut args[1..] {
                        if *arg == x {
                            *arg = input;
                        }
                    }
                    *changed = true;
                }
                None
            }
            Op::Bin(Bin::And, a, b) => {
                let (x, bits, k) = self
                    .int_k(b)
                    .map(|(w, k)| (a, w, k))
                    .or_else(|| self.int_k(a).map(|(w, k)| (b, w, k)))?;
                let max = self.unsigned_max(x, bits, 6);
                let possible = u64::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
                let cleared = possible & !k;
                let count = u64::BITS - cleared.leading_zeros();
                self.low_bits_zero(x, count, 4).then_some(x)
            }
            Op::Cast(outer @ (Cast::Trunc | Cast::ZExt | Cast::SExt), V::Inst(inner)) => {
                let Op::Cast(extension @ (Cast::ZExt | Cast::SExt), x) =
                    self.insts[inner as usize].op
                else {
                    return None;
                };
                let cast = match outer {
                    Cast::Trunc => {
                        let to = self.int_bits(inst.ty)?;
                        let from = self.int_bits(self.type_of(x))?;
                        match to.cmp(&from) {
                            std::cmp::Ordering::Less => Cast::Trunc,
                            std::cmp::Ordering::Equal => return Some(x),
                            std::cmp::Ordering::Greater => extension,
                        }
                    }
                    Cast::SExt => extension,
                    Cast::ZExt if extension == Cast::ZExt => Cast::ZExt,
                    _ => return None,
                };
                self.insts[i as usize].op = Op::Cast(cast, x);
                *changed = true;
                None
            }
            _ => None,
        }
    }

    /// Share the remaining address range across reads of the same shifted view.
    /// For shift <= L <= INT_MAX, min(max(off, off + shift), L) is exactly
    /// min(off, L - shift) + shift. If off <= L the sum cannot wrap, and
    /// otherwise both forms return L, even when the original sum wrapped.
    /// Preserve each lane's own offset arithmetic and the Blackwell clamp. Returns whether
    /// a read changed (a round of [`Self::merge`] then shares the bounds).
    pub(super) fn share_view_shift_bounds(&mut self) -> bool {
        let mut uses = None;
        let mut changed = false;
        for blk in &self.blocks {
            for &id in &blk.body {
                let op = &self.insts[id as usize].op;
                let Some((V::Inst(max), limit @ 0x7fff_ffc0)) = self.umin_limit(op) else {
                    continue;
                };
                let Some((a, b)) = self.binary_i32_operands(&self.insts[max as usize].op, 39)
                else {
                    continue;
                };
                for (sum, off) in [(a, b), (b, a)] {
                    let V::Inst(add) = sum else { continue };
                    let Op::Bin(Bin::Add, x, y) = self.insts[add as usize].op else {
                        continue;
                    };
                    let shift = if off == x {
                        y
                    } else if off == y {
                        x
                    } else {
                        continue;
                    };
                    if !matches!(shift, V::Inst(_)) || self.unsigned_max(shift, 32, 6) > limit {
                        continue;
                    }
                    let counts = uses.get_or_insert_with(|| self.instruction_uses());
                    if counts[add as usize] != 1 || counts[max as usize] != 1 {
                        continue;
                    }
                    let Op::Call(f, args) = &self.insts[id as usize].op else {
                        unreachable!()
                    };
                    let bound = if args[1] == V::Inst(max) {
                        args[2]
                    } else {
                        args[1]
                    };
                    let clamp = Op::Call(*f, vec![args[0], off, sum]);
                    self.insts[add as usize].op = Op::Bin(Bin::Sub, bound, shift);
                    self.insts[max as usize].op = clamp;
                    self.insts[id as usize].op = Op::Bin(Bin::Add, V::Inst(max), shift);
                    changed = true;
                    break;
                }
            }
        }
        changed
    }

}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Cast, Module, Op, Term, V};
    use super::super::{Extra, INT_RANGE, MODULE};

    /// `main`: `x` read from a buffer, `f(x)` stored; the stored value after the clean-up with
    /// and without the port.
    fn stored(mut f: impl FnMut(&mut Module, usize, V) -> V) -> [V; 2] {
        [0, INT_RANGE].map(move |ports| {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
            let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let b = m.new_block();
            let zero = m.i32(0);
            let x = m.call(b, reads, vec![zero, zero]);
            let y = f(&mut m, b, x);
            let store = m.call(b, writes, vec![zero, y]);
            m.terminate(b, Term::Ret);
            m.optimise(MODULE, &Extra { passes: ports, ..Extra::default() });
            let V::Inst(s) = store else { unreachable!() };
            let Op::Call(_, args) = &m.insts[s as usize].op else { unreachable!() };
            args[1]
        })
    }

    fn umin(m: &mut Module, b: usize, x: V, k: u32) -> V {
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![i32t; 3]);
        let f = m.function("dx.op.binary.i32", fty, Some(Attr::ReadNone), false);
        let (code, k) = (m.i32(40), m.i32(k));
        m.call(b, f, vec![code, x, k])
    }

    #[test]
    fn a_clamp_the_value_cannot_reach_leaves() {
        let mut masked = None;
        let [off, on] = stored(|m, b, x| {
            // (a product: the clean-up's own bounds do not follow one)
            let (k, four) = (m.i32(0xff0), m.i32(4));
            let a = m.bin(b, Bin::And, x, k);
            let a = m.bin(b, Bin::Mul, a, four);
            masked = Some(a);
            umin(m, b, a, 0x7fff_ffc0)
        });
        assert_ne!(off, masked.unwrap(), "the clamp stays without the port");
        assert_eq!(on, masked.unwrap());
        // A clamp the value can pass stays.
        let [off, on] = stored(|m, b, x| umin(m, b, x, 0x7fff_ffc0));
        assert!(matches!((off, on), (V::Inst(_), V::Inst(_))));
    }

    #[test]
    fn a_mask_that_clears_nothing_and_a_cast_chain_leave() {
        let mut shifted = None;
        let [_, on] = stored(|m, b, x| {
            let four = m.i32(4);
            let s = m.bin(b, Bin::Shl, x, four);
            shifted = Some(s);
            let k = m.i32(0xffff_fff0);
            m.bin(b, Bin::And, s, k)
        });
        assert_eq!(on, shifted.unwrap(), "x << 4 has its low four bits clear already");
        // A narrowing of a widening, to a type of its own: one narrowing.
        for (ports, composed) in [(0, false), (INT_RANGE, true)] {
            let mut m = Module::default();
            let (i16t, i32t, i64t) = (m.int(16), m.int(32), m.int(64));
            let void = m.void();
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
            let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let b = m.new_block();
            let zero = m.i32(0);
            let x = m.call(b, reads, vec![zero, zero]);
            let wide = m.cast(b, Cast::ZExt, x, i64t);
            let narrow = m.cast(b, Cast::Trunc, wide, i16t);
            let back = m.cast(b, Cast::ZExt, narrow, i32t);
            m.call(b, writes, vec![zero, back]);
            m.terminate(b, Term::Ret);
            m.optimise(MODULE, &Extra { passes: ports, ..Extra::default() });
            let V::Inst(t) = narrow else { unreachable!() };
            assert_eq!(matches!(m.insts[t as usize].op, Op::Cast(Cast::Trunc, v) if v == x), composed);
        }
    }
}
