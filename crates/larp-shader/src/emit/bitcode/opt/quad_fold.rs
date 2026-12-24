//! `LARP_LOWER_IDIOMS` (off by default; set to anything but `0`, `off`, `false` or `no`): the
//! parts of vodka's `IDIOMS` that are in its lowering rather than its clean-up (`lower.rs`):
//! - in a pixel program, a quad read of one lane in a block the quad's lanes all run together
//!   (`lower::quad_blocks`) marks the block ([`Module::mark_whole_quad`]); there a difference
//!   of two quad reads of one float, the fine derivative's pair (lanes 1 - 0 or 3 - 2: across x,
//!   2 - 0 or 3 - 1: across y), becomes the fine derivative of the float read at the lane of the
//!   pair (`dx.op.unary.f32` 85 and 86, then `quadReadLaneAt.f32`), the console's coarse
//!   derivative as one operation where it was two reads and a subtraction;
//! - an `f32` class test (`v_cmp_class_f32`) whose mask is a constant takes the float's bits
//!   (modifiers applied to the bits, without float arithmetic) to the shortest test of that
//!   class: `isSpecialFloat`, a compare against a constant, or one range test, in place of the
//!   test of each class (`lower::f32_class_test`).
//!
//! The folds are exact unless the host's fine derivative subtracts differently from the
//! console's pair, and the class test takes the bits as they are where the float form of a
//! modifier could change a NaN's. Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/lower.rs`
//! (`quad_read`, `compare`, `emit_float_class`, `f32_class_test`) and `emit/bitcode/opt.rs`
//! (`fold_quad_derivatives`), GPL-3.0.

use super::super::{Attr, Bin, Cast, Module, Op, TypeDef, V};
use std::collections::{HashMap, HashSet};

/// `LARP_LOWER_IDIOMS`: see the module's doc.
pub(crate) fn lower_idioms_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_LOWER_IDIOMS"))
}

impl Module {
    fn quad_float_read(&self, v: V, reads: &HashSet<V>) -> Option<(V, u64)> {
        let &Op::Cast(Cast::Bitcast, read) = self.op_of(v)? else {
            return None;
        };
        if !reads.contains(&read) {
            return None;
        }
        let &[code, x, lane] = self.call_args(read, "dx.op.quadReadLaneAt.i32")? else {
            return None;
        };
        let (32, lane) = self.int_k(lane)? else {
            return None;
        };
        (self.int_value(code) == Some(122)).then_some((x, lane))
    }

    fn quad_difference(&self, i: u32, reads: &HashSet<V>) -> Option<(V, u32, u32)> {
        let inst = &self.insts[i as usize];
        let Op::Bin(Bin::Sub, a, b) = inst.op else {
            return None;
        };
        if self.types[inst.ty.0 as usize] != TypeDef::Float {
            return None;
        }
        let (x, a) = self.quad_float_read(a, reads)?;
        let (y, b) = self.quad_float_read(b, reads)?;
        if x != y {
            return None;
        }
        let opcode = match (a, b) {
            (1, 0) | (3, 2) => 85,
            (2, 0) | (3, 1) => 86,
            _ => return None,
        };
        Some((x, opcode, b as u32))
    }

    /// Returns whether a difference became a derivative.
    pub(super) fn fold_quad_derivatives(&mut self) -> bool {
        let mut any = false;
        for block in 0..self.blocks.len() {
            if !self.whole_quad.contains(&block) {
                continue;
            }
            let mut reads = HashSet::new();
            let mut floats = HashMap::new();
            for i in std::mem::take(&mut self.blocks[block].body) {
                if let Some((x, opcode, lane)) = self.quad_difference(i, &reads) {
                    let (float, i32t) = (self.float(), self.int(32));
                    let input = *floats.entry(x).or_insert_with(|| {
                        if let Some(&Op::Cast(Cast::Bitcast, f)) = self.op_of(x)
                            && self.type_of(f) == float
                        {
                            f
                        } else {
                            self.cast(block, Cast::Bitcast, x, float)
                        }
                    });
                    // The coarse derivative may choose either row or column: take the fine
                    // difference, then from the named pair.
                    let derivative = self.dx_op("unary.f32", Attr::ReadNone, float, i32t, &[input]);
                    let code = self.i32(opcode);
                    let fine = self.call(block, derivative, vec![code, input]);
                    let lane = self.i32(lane);
                    self.insts[i as usize].op =
                        self.dx_call("quadReadLaneAt.f32", Attr::NoUnwind, float, 122, &[fine, lane]);
                    any = true;
                } else if let Op::Call(f, _) = self.insts[i as usize].op {
                    match self.funcs[f as usize].name.as_str() {
                        "dx.op.quadReadLaneAt.i32" => {
                            reads.insert(V::Inst(i));
                        }
                        "dx.op.discard" => reads.clear(),
                        _ => {}
                    }
                }
                self.blocks[block].body.push(i);
            }
        }
        any
    }
}
