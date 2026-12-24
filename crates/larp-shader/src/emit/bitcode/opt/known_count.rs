//! `LARP_MESHVS_TRIM` with `LARP_MESHVS_EARLY` (the vertex form of mesh programs, off by
//! default): behind the exit of the vertices past the group's primitive count
//! ([`super::super::twice`]) every "is this lane below the primitive count" is settled for the
//! vertex's own primitive lane.
//!
//! The title's compiler lets one register hold a vertex's value first and the primitive's word
//! after, so the word's join takes the vertex's value from the lanes past the count: lanes that
//! export no primitive. The primitive pass computed that value all the same, in the terrain's
//! and many of the props' programs nearly the whole vertex. With the test settled the join has
//! one way in, and the clean-up takes the vertex's work out of the primitive pass.

use super::super::{Cast, Module, Op, Term, V, map_operands, pred, successors};

/// The lanes of a group: a vertex form has at most three vertices for each.
const LANES: u32 = 128;

impl Module {
    /// `past`: the exit's condition, `thread >= count` ([`super::super::twice::Passes::early`]).
    /// In the code only a vertex that did not leave there reaches, compares of the count with
    /// a value that is the thread for each of the [`LANES`] become constants. Returns whether
    /// one did. Nothing is done where the clean-up left another form of the exit.
    pub(crate) fn settle_known_count(&mut self, past: V) -> bool {
        let V::Inst(at) = past else { return false };
        let Op::Cmp(pred::IUGE, thread, count) = self.insts[at as usize].op else { return false };
        let Some((end, on)) = self.blocks.iter().enumerate().find_map(|(b, blk)| match blk.term {
            Some(Term::CondBr(c, x, y)) if c == past && x != y => Some((b, y)),
            _ => None,
        }) else {
            return false;
        };
        // The blocks every way to which goes from `end` on to `on`.
        let mut region = self.reached();
        if !region[end] {
            return false;
        }
        let mut seen = vec![false; self.blocks.len()];
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !(b == end && s == on) && !std::mem::replace(&mut seen[s], true) {
                    stack.push(s);
                }
            }
        }
        for (r, s) in region.iter_mut().zip(&seen) {
            *r &= !s;
        }
        // The compares it settles, wherever they stand, and what they are there.
        let mut settled: Vec<(V, bool)> = Vec::new();
        for (i, inst) in self.insts.iter().enumerate() {
            let Op::Cmp(p, a, b) = inst.op else { continue };
            let (lane, below) = match p {
                pred::IUGT if a == count => (b, true),
                pred::IULE if a == count => (b, false),
                pred::IULT if b == count => (a, true),
                pred::IUGE if b == count => (a, false),
                _ => continue,
            };
            if (0..LANES).all(|t| self.lane_value(lane, thread, t, 0) == Some(t)) {
                settled.push((V::Inst(i as u32), below));
            }
        }
        if settled.is_empty() {
            return false;
        }
        let consts = [self.bool(false), self.bool(true)];
        let mut changed = false;
        let mut put = |v: &mut V| {
            if let Some(&(_, x)) = settled.iter().find(|s| s.0 == *v) {
                *v = consts[usize::from(x)];
                changed = true;
            }
        };
        let (blocks, insts) = (&mut self.blocks, &mut self.insts);
        for blk in blocks.iter_mut().zip(&region).filter(|x| *x.1).map(|x| x.0) {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, &mut put);
            }
            if let Some(Term::CondBr(c, ..)) = &mut blk.term {
                put(c);
            }
        }
        changed
    }

    /// The value of `v`, integer arithmetic over `thread` and constants alone, where the
    /// thread is `t`; `None` for anything else.
    fn lane_value(&self, v: V, thread: V, t: u32, depth: u32) -> Option<u32> {
        if v == thread {
            return Some(t);
        }
        if depth > 16 {
            return None;
        }
        if let Some((bits, x)) = self.int_k(v) {
            return (bits == 32).then_some(x as u32);
        }
        let V::Inst(i) = v else { return None };
        let inst = &self.insts[i as usize];
        if self.int_bits(inst.ty) != Some(32) {
            return None;
        }
        let get = |v: V| self.lane_value(v, thread, t, depth + 1);
        use super::super::Bin;
        match &inst.op {
            Op::Bin(op, a, b) => {
                let (a, b) = (get(*a)?, get(*b)?);
                Some(match op {
                    Bin::Add => a.wrapping_add(b),
                    Bin::Sub => a.wrapping_sub(b),
                    Bin::Mul => a.wrapping_mul(b),
                    Bin::And => a & b,
                    Bin::Or => a | b,
                    Bin::Xor => a ^ b,
                    Bin::Shl if b < 32 => a << b,
                    Bin::LShr if b < 32 => a >> b,
                    _ => return None,
                })
            }
            Op::Cast(Cast::Bitcast, x) => get(*x),
            // `dx.op.tertiary` 52, `Ubfe(width, offset, value)`; `dx.op.binary` 40, `UMin`
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let code = args.first().and_then(|&c| self.int_k(c)).map(|c| c.1);
                match (name, code, args.len()) {
                    ("dx.op.tertiary.i32", Some(52), 4) => {
                        let (width, offset, x) = (get(args[1])? & 31, get(args[2])? & 31, get(args[3])?);
                        Some(if width == 0 { 0 } else { x >> offset & ((1 << width) - 1) })
                    }
                    ("dx.op.binary.i32", Some(40), 3) => Some(get(args[1])?.min(get(args[2])?)),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V, pred};
    use super::super::{ALL, Extra};

    fn call(m: &mut Module, block: usize, name: &str, attr: Attr, args: &[V]) -> V {
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![i32t; args.len()]);
        m.ptr(fty);
        let f = m.function(name, fty, Some(attr), false);
        m.call(block, f, args.to_vec())
    }

    /// The exit, then the title's shape: the vertex's work and the word in one register. The
    /// lane is `lane(thread)`. Returns the module and the exit's condition.
    fn leftover(lane: &dyn Fn(&mut Module, usize, V) -> V) -> (Module, V) {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let entry = m.new_block();
        let i32t = m.int(32);
        let (nan, on, work, after, prim, join) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let (zero, one, three) = (m.i32(0), m.i32(1), m.i32(3));
        let id = call(&mut m, entry, "dx.op.loadInput.i32", Attr::ReadNone, &[zero]);
        let thread = m.bin(entry, Bin::UDiv, id, three);
        let (n, vertices) = (
            call(&mut m, entry, "dx.op.count.i32", Attr::ReadOnly, &[zero]),
            call(&mut m, entry, "dx.op.count.i32", Attr::ReadOnly, &[one]),
        );
        let past = m.cmp(entry, pred::IUGE, thread, n);
        m.terminate(entry, Term::CondBr(past, nan, on));
        call(&mut m, nan, "dx.op.storeOutput.i32", Attr::NoUnwind, &[zero]);
        m.terminate(nan, Term::Ret);
        let lane = lane(&mut m, on, thread);
        let of_vertex = m.cmp(on, pred::IULT, lane, vertices);
        m.terminate(on, Term::CondBr(of_vertex, work, after));
        let x = call(&mut m, work, "dx.op.vertexWork.i32", Attr::ReadOnly, &[lane]);
        m.terminate(work, Term::Br(after));
        let old = m.phi(after, i32t);
        m.set_phi(old, vec![(zero, on), (x, work)]);
        let of_prim = m.cmp(after, pred::IUGT, n, lane);
        m.terminate(after, Term::CondBr(of_prim, prim, join));
        let w = call(&mut m, prim, "dx.op.word.i32", Attr::ReadOnly, &[lane]);
        m.terminate(prim, Term::Br(join));
        let register = m.phi(join, i32t);
        m.set_phi(register, vec![(old, after), (w, prim)]);
        call(&mut m, join, "dx.op.storeOutput.i32", Attr::NoUnwind, &[register]);
        m.terminate(join, Term::Ret);
        (m, past)
    }

    /// The title's lane: the wave's place in the group and the lane in the wave.
    fn title_lane(m: &mut Module, b: usize, t: V) -> V {
        let (six, low) = (m.i32(6), m.i32(63));
        let wave = m.bin(b, Bin::LShr, t, six);
        let base = m.bin(b, Bin::Shl, wave, six);
        let lane = m.bin(b, Bin::And, t, low);
        m.bin(b, Bin::Add, base, lane)
    }

    fn has(m: &Module, name: &str) -> bool {
        let reached = m.reached();
        (0..m.blocks.len())
            .filter(|&b| reached[b])
            .flat_map(|b| &m.blocks[b].body)
            .any(|&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.contains(name)))
    }

    #[test]
    fn the_vertex_work_of_a_leftover_register_goes() {
        let (mut m, past) = leftover(&title_lane);
        m.optimise(ALL, &Extra::default());
        assert!(has(&m, "vertexWork"), "the clean-up alone keeps it");
        assert!(m.settle_known_count(past));
        m.optimise(ALL, &Extra::default());
        m.check_blocks().unwrap();
        m.write().expect("bitcode");
        assert!(!has(&m, "vertexWork") && has(&m, "word"));
        // The exit's own test stays: the count is still asked.
        assert!(has(&m, "count"));
        let stores = m.reached().iter().enumerate().filter(|x| *x.1).count();
        assert!(stores >= 2, "the vertices past the count still leave");
        assert!(!m.settle_known_count(past));
    }

    #[test]
    fn a_lane_that_is_not_the_thread_settles_nothing() {
        // One lane further on: for the last primitive the test is another one.
        let further = |m: &mut Module, b: usize, t: V| {
            let one = m.i32(1);
            m.bin(b, Bin::Add, t, one)
        };
        // The same for every lane but the last of the group.
        let folded = |m: &mut Module, b: usize, t: V| {
            let most = m.i32(126);
            let c = m.cmp(b, pred::IULT, t, most);
            m.select(b, c, t, most)
        };
        // A lane read from memory.
        let read = |m: &mut Module, b: usize, t: V| call(m, b, "dx.op.laneOf.i32", Attr::ReadOnly, &[t]);
        for lane in [&further as &dyn Fn(&mut Module, usize, V) -> V, &folded, &read] {
            let (mut m, past) = leftover(lane);
            m.optimise(ALL, &Extra::default());
            let before = m.write().unwrap();
            assert!(!m.settle_known_count(past));
            assert_eq!(m.write().unwrap(), before);
        }
    }

    #[test]
    fn a_test_the_other_vertices_reach_too_stays() {
        // The compare stands before the exit and is read on both of its sides.
        let (mut m, past) = leftover(&title_lane);
        let V::Inst(at) = past else { panic!() };
        let Op::Cmp(_, thread, n) = m.insts[at as usize].op else { panic!() };
        let lane = title_lane(&mut m, 0, thread);
        let below = m.cmp(0, pred::IULT, lane, n);
        let (one, two) = (m.i32(1), m.i32(2));
        let says = |m: &mut Module, b: usize| {
            let v = m.select(b, below, one, two);
            call(m, b, "dx.op.storeOutput.i32", Attr::NoUnwind, &[v]);
            v
        };
        let (in_nan, in_on) = (says(&mut m, 1), says(&mut m, 2));
        assert!(m.settle_known_count(past));
        let of = |v: V| {
            let V::Inst(i) = v else { panic!() };
            let Op::Select(c, ..) = m.insts[i as usize].op else { panic!() };
            c
        };
        assert_eq!(of(in_nan), below, "a vertex that leaves is past the count");
        assert_ne!(of(in_on), below);
    }
}
