//! `LARP_WAVE32_INTRINSICS` (off by default; set to anything but `0`, `off`, `false` or `no`):
//! wave votes spelled as the native operations on a host with 32 lanes to a wave, in the
//! merging's walk, without the rest of [`super::IDIOMS`]:
//! - a Wave32 ballot's word against zero as `WaveActiveAnyTrue` (not equal) or, of a negated
//!   condition, `WaveActiveAllTrue` (equal);
//! - `WaveAnyTrue` and `WaveAllTrue` of a constant as that constant;
//! - a word of a ballot of `false` as 0, and a word of a ballot past the host's lanes (1 and
//!   up of 32, 2 and up of 64) as 0.
//!
//! Exact. The first two are also done by `IDIOMS` (`idioms.rs`), which takes them first.
//! Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs` `wave32_intrinsics` and its
//! folds in `fold_idiom` and `simplify`, GPL-3.0; vodka's `quadReadLaneAt`/`quadOp` and `.f32`
//! lane-read folds under the same switch are `IDIOMS`' here.

use super::super::{Attr, Module, Op, V, pred};

/// `LARP_WAVE32_INTRINSICS`: see the module's doc.
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_WAVE32_INTRINSICS"))
}

impl Module {
    /// The value instruction `i` is known to have, or `i` respelled as a native vote (`changed`
    /// says so).
    pub(super) fn fold_wave32(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let v = V::Inst(i);
        match self.insts[i as usize].op {
            Op::Cmp(p @ (pred::NE | pred::EQ), a, b) if crate::emit::lower::host_uses_wave32() => {
                let word = if self.int_k(b) == Some((32, 0)) {
                    a
                } else if self.int_k(a) == Some((32, 0)) {
                    b
                } else {
                    return None;
                };
                let &Op::Extract(ballot, 0) = self.op_of(word)? else { return None };
                let &[op, cond] = self.call_args(ballot, "dx.op.waveActiveBallot")? else { return None };
                if self.int_value(op) != Some(116) {
                    return None;
                }
                let i1t = self.int(1);
                if p == pred::NE {
                    self.insts[i as usize].op = self.dx_call("waveAnyTrue", Attr::NoUnwind, i1t, 113, &[cond]);
                } else {
                    let inner = self.bool_not(cond)?;
                    self.insts[i as usize].op = self.dx_call("waveAllTrue", Attr::NoUnwind, i1t, 114, &[inner]);
                }
                *changed = true;
                None
            }
            Op::Call(..) => {
                for (name, code) in [("dx.op.waveAnyTrue", 113), ("dx.op.waveAllTrue", 114)] {
                    if let Some(&[op, cond]) = self.call_args(v, name)
                        && self.int_value(op) == Some(code)
                        && let Some((1, k)) = self.int_k(cond)
                    {
                        return Some(self.bool(k != 0));
                    }
                }
                None
            }
            Op::Extract(V::Inst(ballot), idx) => {
                let ty = self.insts[i as usize].ty;
                let args = self.call_args(V::Inst(ballot), "dx.op.waveActiveBallot")?;
                let false_cond = args.get(1).and_then(|&c| self.int_k(c)) == Some((1, 0));
                let past = (crate::emit::lower::host_uses_wave32() && idx >= 1)
                    || (crate::emit::lower::host_uses_wave64() && idx >= 2);
                (false_cond || past).then(|| self.k(ty, 32, 0))
            }
            _ => None,
        }
    }
}
