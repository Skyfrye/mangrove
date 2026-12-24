//! `LARP_WAVE_UNIFORM_OPT` (off by default; set to anything but `0`, `off`, `false` or `no`):
//! the wave-uniformity facts ([`Module::wave_uniformity`], loop-aware) put to use over the final
//! code of a program:
//! - `waveReadLaneFirst` of a value every lane of the wave has the one value of is the value;
//! - `nonUniformIndex` is cleared on a heap or binding handle whose index is wave-uniform
//!   (kept on a handle that feeds `getDimensions` unless the host is NVIDIA's);
//! - in a program that is no pixel program, a broadcast (`waveReadLaneAt`, `waveAnyTrue`,
//!   `waveAllTrue`, `waveActiveBit` and `waveActiveOp` with an and/or/min/max kind) of a
//!   wave-uniform value is the value, and `waveActiveAllEqual` of one is true;
//! - in a pixel program, the select of a helper-lane test between a value and its first-lane
//!   read is the value, where the value is uniform among the lanes that are no helpers.
//!
//! Exact. Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs`
//! (`fold_uniform_wave_reads`, `wave_uniformity_impl`), GPL-3.0; vodka runs it in the merging
//! rounds and with the weaker (loop-blind) facts unless the switch is off, here it runs once
//! over the final code and only with the switch.

use super::super::{Module, Op, Term, V};
use super::{map_operands, resolve};

/// `LARP_WAVE_UNIFORM_OPT`: see the module's doc.
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_WAVE_UNIFORM_OPT"))
}

impl Module {
    /// The folds of the module's doc, with the facts of [`Self::wave_uniformity`]; `pixel` for a
    /// pixel program, `nvidia` for an NVIDIA host. Returns whether anything changed (dead values
    /// are left to the caller's clean-up).
    pub(crate) fn fold_uniform_wave_reads(&mut self, pixel: bool, nvidia: bool) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let facts = self.wave_uniformity_impl(false);
        let active_facts = pixel.then(|| self.wave_uniformity_impl(true));
        // Keep `nonUniformIndex = true` on handles that feed `dx.op.getDimensions` (directly or
        // through `annotateHandle`) off NVIDIA, as vodka does for the AMD driver compiler.
        let mut keep_nu = vec![false; self.insts.len()];
        if !nvidia {
            for blk in &self.blocks {
                for &id in &blk.body {
                    let Op::Call(f, args) = &self.insts[id as usize].op else { continue };
                    if self.funcs[*f as usize].name != "dx.op.getDimensions" {
                        continue;
                    }
                    let Some(&V::Inst(mut h)) = args.get(1) else { continue };
                    keep_nu[h as usize] = true;
                    if let Op::Call(af, aargs) = &self.insts[h as usize].op
                        && self.funcs[*af as usize].name == "dx.op.annotateHandle"
                        && let Some(&V::Inst(inner)) = aargs.get(1)
                    {
                        h = inner;
                        keep_nu[h as usize] = true;
                    }
                }
            }
        }
        let folds_broadcasts = !pixel;
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut clear_nu: Vec<usize> = Vec::new();
        let mut all_equal: Vec<usize> = Vec::new();
        let mut any_repl = false;
        for (id, inst) in self.insts.iter().enumerate() {
            let here = facts.block_of[id];
            if here == usize::MAX {
                continue;
            }
            if let Some(af) = &active_facts
                && let Op::Select(c, t, f) = inst.op
            {
                if self.is_helper_lane(c) && self.wave_rlf_arg(f) == Some(t) && af.at(t, here) {
                    repl[id] = Some(t);
                    any_repl = true;
                    continue;
                }
                if self.bool_not(c).is_some_and(|nc| self.is_helper_lane(nc))
                    && self.wave_rlf_arg(t) == Some(f)
                    && af.at(f, here)
                {
                    repl[id] = Some(f);
                    any_repl = true;
                    continue;
                }
            }
            let Op::Call(f, args) = &inst.op else { continue };
            let is_u = |v: V| facts.at(v, here);
            let code = args.first().and_then(|&op| self.int_k(op)).map(|(_, k)| k);
            let lit = |n: usize| args.get(n).and_then(|&v| self.int_k(v)).map(|(_, k)| k);
            let name = self.funcs[*f as usize].name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or("");
            if short.starts_with("waveReadLaneFirst.")
                && code == Some(118)
                && let Some(&arg) = args.get(1)
                && is_u(arg)
            {
                repl[id] = Some(arg);
                any_repl = true;
            } else if short == "createHandleFromHeap"
                && !keep_nu[id]
                && let Some(&idx) = args.get(1)
                && let Some(&nu) = args.get(3)
                && self.int_k(nu) == Some((1, 1))
                && is_u(idx)
            {
                clear_nu.push(id);
            } else if short == "createHandleFromBinding"
                && !keep_nu[id]
                && let Some(&idx) = args.get(2)
                && let Some(&nu) = args.get(3)
                && self.int_k(nu) == Some((1, 1))
                && is_u(idx)
            {
                clear_nu.push(id);
            } else if folds_broadcasts
                && let Some(&arg) = args.get(1)
                && is_u(arg)
            {
                let same = match (short.split('.').next().unwrap_or(""), code) {
                    ("waveReadLaneAt", Some(117)) => args.len() == 3,
                    ("waveAnyTrue", Some(113)) | ("waveAllTrue", Some(114)) => args.len() == 2,
                    ("waveActiveBit", Some(120)) => args.len() == 3 && matches!(lit(2), Some(0 | 1)),
                    ("waveActiveOp", Some(119)) => args.len() == 4 && matches!(lit(2), Some(2 | 3)),
                    _ => false,
                };
                if same && self.type_of(arg) == inst.ty {
                    repl[id] = Some(arg);
                    any_repl = true;
                } else if short.starts_with("waveActiveAllEqual.") && code == Some(115) && args.len() == 2 {
                    all_equal.push(id);
                }
            }
        }
        if !all_equal.is_empty() {
            let yes = self.bool(true);
            for id in all_equal {
                if self.insts[id].ty == self.type_of(yes) {
                    repl[id] = Some(yes);
                    any_repl = true;
                }
            }
        }
        if !any_repl && clear_nu.is_empty() {
            return false;
        }
        if !clear_nu.is_empty() {
            let f_false = self.bool(false);
            for id in clear_nu {
                // Operand 3 of `createHandleFromHeap` and of `createHandleFromBinding`.
                if let Op::Call(_, args) = &mut self.insts[id].op {
                    args[3] = f_false;
                }
            }
        }
        if any_repl {
            for inst in &mut self.insts {
                map_operands(&mut inst.op, |v| resolve(&repl, v));
            }
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
        }
        true
    }

    /// What nothing reads leaves, with the functions and tables it leaves unused, after
    /// [`Self::fold_uniform_wave_reads`].
    pub(crate) fn clean_after_fold(&mut self) {
        let effects = self.effects();
        self.drop_dead_insts(&effects);
        self.drop_unused_functions();
        self.drop_unused_tables();
    }
}
