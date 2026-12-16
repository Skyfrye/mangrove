//! Fast-math flags on floating-point arithmetic that reaches no decision
//! (`LARP_SHADER_FAST_FLAGS=1`, for the programs of
//! `by_hash::FAST_FLAGS` only; off by default).
//!
//! Without flags the host driver's compiler must keep every floating-point
//! operation as written: it may not reorder a sum or merge a multiply and
//! an add where the console's compiler did. A flagged operation may come
//! out different in its last bit, so a flag is written only where that bit
//! can be seen as a colour and nowhere else.
//!
//! An operation gets NO flag when its value can reach, through any chain
//! of uses in the program:
//!
//! - a compare (either side), a select's condition, a branch's condition
//!   (so every loop exit and every kill made of a compare);
//! - a conversion to an integer (`fptoui`, `fptosi`), and a rounding call
//!   (round, floor, ceil, trunc), whose result steps;
//! - an address or an index: a pointer or index of `getelementptr`, a
//!   load's pointer, anything stored to memory, any atomic's operand;
//! - any call's argument, but for the continuous floating-point `dx.op`
//!   calls listed in [`PURE`] (which pass the question on to their own
//!   result) and the value of a pixel program's store to a floating-point
//!   render target. So a discard, a sample's or load's coordinates, a
//!   buffer or texture store, a vertex or mesh stage's every output
//!   (position and all the next stage reads) and a pixel program's depth,
//!   coverage and stencil outputs all keep their arithmetic exact.
//!
//! The product inside a multiply guard (`lower.rs` `legacy_mul`: product,
//! each factor compared with zero, a select) gets no flag either: a product
//! that is a select's arm stays as written, so the guard keeps its exact
//! form and no compiler may reason the select away from the product's
//! flags. The guard's factors feed its compares, so whatever computes
//! them is already out by the first rule.

use super::{Bin, Cast, Module, Op, Term, TypeDef, V, for_each_operand, pred};

/// The flags written: `fast`, as LLVM 3.7 writes it (unsafe algebra, no
/// NaNs, no infinities, no signed zeros, reciprocals allowed). It is what
/// DXC writes on every floating-point operation of a program compiled
/// without `/Gis`.
pub(super) const FAST: u64 = 0b1_1111;

/// The `dx.op` opcodes that are continuous floating-point functions of
/// their arguments with no other effect: an argument reaches a decision
/// only through the call's result. FAbs 6, Saturate 7; Cos 12 to Rsqrt 25;
/// FMax 35, FMin 36; FMad 46, Fma 47; Dot2 54 to Dot4 56;
/// LegacyF32ToF16 130, LegacyF16ToF32 131. The tests for NaN and the like
/// (8 to 11) give a condition, the rounding calls (26 to 29) step, and
/// the integer ones are no business of a floating-point value: all of
/// those count as decisions.
fn pure(opcode: i64) -> bool {
    matches!(opcode, 6 | 7 | 12..=25 | 35 | 36 | 46 | 47 | 54..=56 | 130 | 131)
}

/// What [`Module::mark_fast`] found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FastCount {
    /// Floating-point add, subtract, multiply and divide in the module.
    pub float_ops: u32,
    /// Those that got the flag.
    pub flagged: u32,
    /// Those that would get it as well if a multiply guard's compares of
    /// a factor with zero did not count as compares (not written: a count
    /// of what the guards hold back).
    pub held_by_guards: u32,
}

impl Module {
    /// Marks the floating-point arithmetic that reaches no decision (the
    /// module's notes) for [`Module::write`] to flag `fast`. `colours`:
    /// the output signature elements (by their number, the first argument
    /// of `storeOutput`) that are floating-point render targets of a pixel
    /// program; empty for every other kind of program. To be called on the
    /// finished module, straight before it is written.
    pub(crate) fn mark_fast(&mut self, colours: &[u32]) -> FastCount {
        let exact = self.reaches_decision(colours, false);
        let lenient = self.reaches_decision(colours, true);
        // (a product that is a select's arm: the guard's)
        let mut arm = vec![false; self.insts.len()];
        for inst in &self.insts {
            if let Op::Select(_, t, f) = inst.op {
                for v in [t, f] {
                    if let V::Inst(i) = v {
                        arm[i as usize] = true;
                    }
                }
            }
        }
        let mut count = FastCount::default();
        let mut fast = vec![false; self.insts.len()];
        for b in &self.blocks {
            for &i in &b.body {
                let inst = &self.insts[i as usize];
                let Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::SDiv, ..) = inst.op else {
                    continue;
                };
                let float = matches!(
                    self.types[inst.ty.0 as usize],
                    TypeDef::Half | TypeDef::Float | TypeDef::Double
                );
                if !float {
                    continue;
                }
                count.float_ops += 1;
                if arm[i as usize] {
                    continue;
                }
                if !exact[i as usize] {
                    fast[i as usize] = true;
                    count.flagged += 1;
                } else if !lenient[i as usize] {
                    count.held_by_guards += 1;
                }
            }
        }
        self.fast = fast;
        count
    }

    /// Per instruction: whether its value can reach a decision (the
    /// module's notes). With `past_guards`, a compare of a value with the
    /// constant 0.0 for equality (a multiply guard's) is not one: for
    /// [`FastCount::held_by_guards`] only.
    fn reaches_decision(&self, colours: &[u32], past_guards: bool) -> Vec<bool> {
        fn mark(v: V, reach: &mut [bool], work: &mut Vec<u32>) {
            if let V::Inst(i) = v
                && !reach[i as usize]
            {
                reach[i as usize] = true;
                work.push(i);
            }
        }
        let guard = |op: &Op| {
            past_guards
                && matches!(op, Op::Cmp(p, _, zero) if *p == pred::OEQ && self.float_bits(*zero) == Some(0))
        };
        let mut reach = vec![false; self.insts.len()];
        let mut work = Vec::new();
        for b in &self.blocks {
            if let Some(Term::CondBr(c, ..)) = b.term {
                mark(c, &mut reach, &mut work);
            }
            for &i in b.phis.iter().chain(&b.body) {
                let op = &self.insts[i as usize].op;
                match op {
                    // (what these read reaches a decision when they do)
                    Op::Bin(..) | Op::Extract(..) | Op::Phi(_) => {}
                    Op::Cast(Cast::FpToUi | Cast::FpToSi, v) => mark(*v, &mut reach, &mut work),
                    Op::Cast(..) => {}
                    Op::Select(c, ..) => mark(*c, &mut reach, &mut work),
                    Op::Cmp(..) if guard(op) => {}
                    Op::Call(f, args) if self.passes_on(*f, args) => {}
                    Op::Call(f, args) if self.stores_colour(*f, args, colours) => {
                        for &a in &args[..4] {
                            mark(a, &mut reach, &mut work);
                        }
                    }
                    Op::Cmp(..)
                    | Op::Call(..)
                    | Op::Gep(..)
                    | Op::Load(_)
                    | Op::Store(..)
                    | Op::AtomicRmw(..)
                    | Op::CmpXchg(..) => for_each_operand(op, |v| mark(v, &mut reach, &mut work)),
                }
            }
        }
        while let Some(i) = work.pop() {
            let op = &self.insts[i as usize].op;
            if !guard(op) {
                for_each_operand(op, |v| mark(v, &mut reach, &mut work));
            }
        }
        reach
    }

    /// The `dx.op` opcode a call of `f` with `args` names.
    fn dx_opcode(&self, f: u32, args: &[V]) -> Option<i64> {
        if !self.funcs[f as usize].name.starts_with("dx.op.") {
            return None;
        }
        self.int_value(*args.first()?)
    }

    /// A call of one of the [`pure`] functions.
    fn passes_on(&self, f: u32, args: &[V]) -> bool {
        self.dx_opcode(f, args).is_some_and(pure)
    }

    /// A `storeOutput` (opcode 5: element, row, column, value) to one of
    /// `colours`.
    fn stores_colour(&self, f: u32, args: &[V], colours: &[u32]) -> bool {
        self.dx_opcode(f, args) == Some(5)
            && args.len() == 5
            && self
                .int_value(args[1])
                .is_some_and(|id| u32::try_from(id).is_ok_and(|id| colours.contains(&id)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, Cast, Term, V, pred};
    use super::FastCount;
    use crate::emit::by_hash::{Lowering, enter_lowering};
    use crate::emit::container::SigElement;
    use crate::emit::shader::Shader;

    fn element(name: &str, kind: u8, row: Option<u32>) -> SigElement {
        SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp: if kind == 0 { 2 } else { 0 },
            row,
            col: 0,
            cols: 4,
            usage: 1,
            half: false,
        }
    }

    /// A pixel program with one input, target 0 (output 0) and depth (output 1).
    fn pixel() -> Shader {
        let mut s = Shader::new(true);
        s.inputs = vec![element("TEXCOORD", 0, Some(0))];
        s.outputs = vec![element("SV_Target", 16, Some(0)), element("SV_Depth", 17, None)];
        s
    }

    /// Channel `col` of the input: a value the program does not compute.
    fn input(s: &mut Shader, col: u8) -> V {
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
        s.op(s.entry, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args)
    }

    fn output(s: &mut Shader, id: u32, v: V) {
        let args = [s.m.i32(id), s.m.i32(0), s.m.i8(0), v];
        s.op(s.entry, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
    }

    fn unary(s: &mut Shader, name: &str, opcode: u32, v: V) -> V {
        s.op(s.entry, name, Attr::ReadNone, s.t.f32, opcode, &[v])
    }

    fn fast(s: &Shader, v: V) -> bool {
        let V::Inst(i) = v else { unreachable!() };
        s.m.fast[i as usize]
    }

    /// Arithmetic that only a colour sees is flagged, each of the four operations, through a
    /// continuous call and a bitcast pair as the lowering leaves them.
    #[test]
    fn what_only_a_colour_sees_is_flagged() {
        let mut s = pixel();
        let b = s.entry;
        let (x, y) = (input(&mut s, 0), input(&mut s, 1));
        let sum = s.m.bin(b, Bin::Add, x, y);
        let diff = s.m.bin(b, Bin::Sub, sum, y);
        let prod = s.m.bin(b, Bin::Mul, diff, x);
        let quot = s.m.bin(b, Bin::SDiv, prod, y);
        let root = unary(&mut s, "unary.f32", 24, quot);
        let bits = s.m.cast(b, Cast::Bitcast, root, s.t.i32);
        let back = s.m.cast(b, Cast::Bitcast, bits, s.t.f32);
        output(&mut s, 0, back);
        let n = s.m.mark_fast(&[0]);
        assert_eq!(n, FastCount { float_ops: 4, flagged: 4, held_by_guards: 0 });
        for v in [sum, diff, prod, quot] {
            assert!(fast(&s, v));
        }
    }

    /// The same arithmetic into depth, or with no colour named (a vertex or mesh program's
    /// position and the rest of its outputs, a compute program), is not.
    #[test]
    fn what_depth_or_a_position_sees_is_not() {
        for (to, colours) in [(1, &[0][..]), (0, &[][..])] {
            let mut s = pixel();
            let b = s.entry;
            let (x, y) = (input(&mut s, 0), input(&mut s, 1));
            let sum = s.m.bin(b, Bin::Add, x, y);
            let prod = s.m.bin(b, Bin::Mul, sum, x);
            output(&mut s, to, prod);
            let n = s.m.mark_fast(colours);
            assert_eq!(n, FastCount { float_ops: 2, flagged: 0, held_by_guards: 0 });
            assert!(!fast(&s, sum) && !fast(&s, prod));
        }
    }

    /// A value that also reaches a compare, a select's condition, a branch (a loop's exit), a
    /// kill, a conversion to an integer, an index, a rounding call or a sample's coordinate
    /// keeps its whole chain exact, though the colour sees it too. The integer arithmetic is
    /// never flagged.
    #[test]
    fn what_reaches_a_decision_is_not() {
        let decisions: [(&str, fn(&mut Shader, V)); 7] = [
            ("compare and select", |s, v| {
                let b = s.entry;
                let zero = s.m.f32(0);
                let c = s.m.cmp(b, pred::OEQ, zero, v);
                let pick = s.m.select(b, c, zero, v);
                output(s, 0, pick);
            }),
            ("branch", |s, v| {
                let b = s.entry;
                let half = s.m.f32(0.5f32.to_bits());
                let c = s.m.cmp(b, pred::OEQ, v, half);
                let (t, f) = (s.m.new_block(), s.m.new_block());
                s.m.terminate(b, Term::CondBr(c, t, f));
                s.m.terminate(t, Term::Ret);
                s.entry = f;
            }),
            ("kill", |s, v| {
                let b = s.entry;
                let half = s.m.f32(0.5f32.to_bits());
                let c = s.m.cmp(b, pred::OEQ, v, half);
                s.op(b, "discard", Attr::NoUnwind, s.t.void, 82, &[c]);
            }),
            ("conversion and index", |s, v| {
                let b = s.entry;
                let n = s.m.cast(b, Cast::FpToUi, v, s.t.i32);
                let one = s.m.i32(1);
                let i = s.m.bin(b, Bin::Add, n, one);
                let f = s.m.cast(b, Cast::UiToFp, i, s.t.f32);
                output(s, 0, f);
                let V::Inst(i) = i else { unreachable!() };
                s.m.mark_fast(&[0]);
                assert!(!s.m.fast[i as usize], "an integer add");
            }),
            ("rounding", |s, v| {
                let r = unary(s, "unary.f32", 27, v);
                output(s, 0, r);
            }),
            ("coordinate", |s, v| {
                // (any call that is not one of the continuous ones)
                let r = unary(s, "sampleLike.f32", 60, v);
                output(s, 0, r);
            }),
            ("store", |s, v| {
                let b = s.entry;
                let cell = s.m.global("cell", s.t.f32, 3);
                s.m.store(b, cell, v);
            }),
        ];
        for (what, decide) in decisions {
            let mut s = pixel();
            let b = s.entry;
            let (x, y) = (input(&mut s, 0), input(&mut s, 1));
            let sum = s.m.bin(b, Bin::Add, x, y);
            let prod = s.m.bin(b, Bin::Mul, sum, x);
            // (the colour sees it as well, and something only the colour sees)
            let only = s.m.bin(b, Bin::Sub, prod, y);
            output(&mut s, 0, only);
            decide(&mut s, prod);
            let n = s.m.mark_fast(&[0]);
            assert!(!fast(&s, sum) && !fast(&s, prod), "{what}");
            assert!(fast(&s, only), "{what}");
            assert_eq!((n.float_ops, n.flagged), (3, 1), "{what}");
        }
    }

    /// A multiply guard as `legacy_mul` writes it: the product and what computes its factors
    /// stay exact, what follows the select is flagged, and the count says what the guard held.
    #[test]
    fn a_multiply_guard_keeps_its_form() {
        let mut s = pixel();
        let b = s.entry;
        let (x, y) = (input(&mut s, 0), input(&mut s, 1));
        let factor = s.m.bin(b, Bin::Add, x, y);
        let m = s.m.bin(b, Bin::Mul, factor, y);
        let zero = s.m.f32(0);
        let az = s.m.cmp(b, pred::OEQ, factor, zero);
        let bz = s.m.cmp(b, pred::OEQ, y, zero);
        let z = s.m.bin(b, Bin::Or, az, bz);
        let guarded = s.m.select(b, z, zero, m);
        let after = s.m.bin(b, Bin::Add, guarded, x);
        output(&mut s, 0, after);
        let n = s.m.mark_fast(&[0]);
        assert!(!fast(&s, m), "the guarded product");
        assert!(!fast(&s, factor), "a factor the guard compares");
        assert!(fast(&s, after));
        assert_eq!(n, FastCount { float_ops: 3, flagged: 1, held_by_guards: 1 });
    }

    fn finished(pixel_stage: bool, on: bool) -> Vec<u8> {
        let _l = enter_lowering(Lowering { fast_flags: on, ..Lowering::default() });
        let mut s = pixel();
        s.pixel = pixel_stage;
        if !pixel_stage {
            s.outputs = vec![element("TEXCOORD", 0, Some(0)), element("SV_Position", 3, Some(1))];
        }
        let b = s.entry;
        let (x, y) = (input(&mut s, 0), input(&mut s, 1));
        let sum = s.m.bin(b, Bin::Add, x, y);
        let prod = s.m.bin(b, Bin::Mul, sum, x);
        output(&mut s, 0, prod);
        // (and a chain into the other output that must stay exact)
        let exact = s.m.bin(b, Bin::Sub, x, y);
        output(&mut s, 1, exact);
        s.m.terminate(b, Term::Ret);
        s.try_finish().expect("a whole program")
    }

    /// The finished program: without the program's lowering detail the bytes are the same as
    /// ever, run after run; with it a pixel program's differ (two flagged operations: two
    /// records one operand longer) and a vertex program's do not (nothing to flag).
    #[test]
    fn only_a_listed_pixel_program_changes() {
        let off = finished(true, false);
        let on = finished(true, true);
        assert_ne!(off, on);
        assert_eq!(off, finished(true, false), "off after on: as before");
        assert_eq!(on, finished(true, true));
        assert_eq!(finished(false, false), finished(false, true));
    }
}
