//! `LARP_NEXTGEN_CODEGEN` (off unless its variable is set, to anything but `0`, `off`,
//! `false` or `no`; vodka runs it unless told not to), as far as it is ported: the exact
//! strength reductions of vodka's `simplify_nextgen_idioms` (`select(c, a, a)`, a test of a
//! select of two constants against zero, repeated saturates, `min(a, a)` and nested `umin` or
//! `umax` with constants). They run with `LARP_SHADER_OPT`'s `FAST_FP` bit 512, as in vodka
//! (where that pass is behind its `fast_fp`).
//!
//! Not ported, each needing a piece of vodka this tree has not: the strengthened float
//! finiteness bounds (vodka's `bounded` analysis, 400 lines, which the legacy-multiply
//! passes also use), the aligned 16-byte tagged-heap raw load widening (the descriptor-heap
//! addresses of its `LARP_BINDLESS_WIDE`) and the zero-factor fused multiply-add rule (needs
//! the bounds). Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs`, GPL-3.0.

use super::super::{Module, Op, V, pred};

/// `LARP_NEXTGEN_CODEGEN` (off by default): see the module's doc.
pub(crate) fn nextgen_codegen_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_NEXTGEN_CODEGEN"))
}

impl Module {
    /// `LARP_NEXTGEN_CODEGEN`'s exact strength reductions: see the module's doc.
    pub(super) fn simplify_nextgen_idioms(&mut self) -> bool {
        let reached = self.reached();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any = false;
        let mut mutated = false;
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            for pos in 0..self.blocks[b].body.len() {
                let id = self.blocks[b].body[pos];
                let op = self.insts[id as usize].op.clone();
                match op {
                    Op::Select(_, a, b) if a == b => {
                        repl[id as usize] = Some(a);
                        any = true;
                    }
                    Op::Cmp(pred::NE, x, y) => {
                        let sel = if self.int_k(y).is_some_and(|(_, k)| k == 0) {
                            Some(x)
                        } else if self.int_k(x).is_some_and(|(_, k)| k == 0) {
                            Some(y)
                        } else {
                            None
                        };
                        if let Some(s) = sel
                            && let Some(&Op::Select(c, t, f)) = self.op_of(s)
                            && self.int_k(t).is_some_and(|(_, k)| k != 0)
                            && self.int_k(f).is_some_and(|(_, k)| k == 0)
                        {
                            repl[id as usize] = Some(c);
                            any = true;
                        }
                    }
                    Op::Cmp(pred::EQ, x, y) => {
                        let sel = if self.int_k(y).is_some_and(|(_, k)| k == 0) {
                            Some(x)
                        } else if self.int_k(x).is_some_and(|(_, k)| k == 0) {
                            Some(y)
                        } else {
                            None
                        };
                        if let Some(s) = sel
                            && let Some(&Op::Select(c, t, f)) = self.op_of(s)
                            && self.int_k(t).is_some_and(|(_, k)| k == 0)
                            && self.int_k(f).is_some_and(|(_, k)| k != 0)
                        {
                            repl[id as usize] = Some(c);
                            any = true;
                        }
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs[f as usize].name.as_str();
                        let code = args.first().and_then(|&v| self.int_k(v)).map(|(_, k)| k);
                        match (name, code, args.as_slice()) {
                            ("dx.op.unary.f32", Some(7), [_, inner]) => {
                                if self.unary_arg(*inner, "dx.op.unary.f32", 7).is_some() {
                                    repl[id as usize] = Some(*inner);
                                    any = true;
                                }
                            }
                            ("dx.op.unary.f32", Some(6), [_, inner]) => {
                                if self.unary_arg(*inner, "dx.op.unary.f32", 6).is_some()
                                    || self.unary_arg(*inner, "dx.op.unary.f32", 7).is_some()
                                {
                                    repl[id as usize] = Some(*inner);
                                    any = true;
                                }
                            }
                            ("dx.op.binary.f32", Some(35 | 36), [_, a, b]) if a == b => {
                                repl[id as usize] = Some(*a);
                                any = true;
                            }
                            ("dx.op.binary.i32", Some(op_k @ (39 | 40)), [_, a, b]) => {
                                let pair = if let Some((32, c2)) = self.int_k(*b) {
                                    Some((*a, c2 as u32))
                                } else if let Some((32, c2)) = self.int_k(*a) {
                                    Some((*b, c2 as u32))
                                } else {
                                    None
                                };
                                if let Some((inner, c2)) = pair
                                    && let Some((ia, ib)) =
                                        self.op_of(inner).and_then(|o| self.binary_i32_operands(o, op_k as i64))
                                {
                                    let inner_pair = if let Some((32, c1)) = self.int_k(ib) {
                                        Some((ia, c1 as u32))
                                    } else if let Some((32, c1)) = self.int_k(ia) {
                                        Some((ib, c1 as u32))
                                    } else {
                                        None
                                    };
                                    if let Some((x, c1)) = inner_pair {
                                        let combined = if op_k == 40 { c1.min(c2) } else { c1.max(c2) };
                                        if combined == c1 {
                                            repl[id as usize] = Some(inner);
                                            any = true;
                                        } else {
                                            let c_val = self.i32(combined);
                                            if let Op::Call(_, ref mut cargs) = self.insts[id as usize].op {
                                                cargs[1] = x;
                                                cargs[2] = c_val;
                                                mutated = true;
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        if any {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.rewrite_values(&repl);
        }
        any || mutated
    }
}
