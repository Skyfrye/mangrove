//! `LARP_MESHVS_TRIM` (the vertex form of mesh programs, off by default): loops that only count
//! go. Each pass of a vertex form ([`super::super::twice`]) is a copy of the whole program with
//! what its result does not need taken out; [`Module::drop_dead_insts`] keeps every branch
//! condition, so of a loop whose sums went there stays the counting to the console's bound, and
//! with it the reads of the bound and every branch around the loop. The foliage's and the ropes'
//! wind loops are left so in the primitive pass and in the companions.
//!
//! A loop goes when nothing in it has an effect, no value of it is read behind it, and all its
//! ways out lead to one block with one state: the ways into it then lead to that block. The loop
//! ends in the title's program, or by its iteration limit in ours, so nothing waits for it.

use super::super::{Module, Op, Term, V, for_each_operand, successors};
use super::Effect;

/// Every side of `t` that leads to `from` leads to `to`.
fn lead(t: Option<Term>, from: usize, to: usize) -> Option<Term> {
    let at = |b: usize| if b == from { to } else { b };
    t.map(|t| match t {
        Term::Br(b) => Term::Br(at(b)),
        Term::CondBr(c, x, y) => Term::CondBr(c, at(x), at(y)),
        Term::Ret => Term::Ret,
    })
}

impl Module {
    /// Takes out the loops of the file's head, inner ones first. Returns how many went. What
    /// only they read is left to the clean-up.
    pub(crate) fn drop_empty_loops(&mut self) -> usize {
        let effects = self.effects();
        let mut gone = 0;
        loop {
            let mut loops = self.natural_loops();
            loops.sort_by_key(|l| l.1.iter().filter(|&&x| x).count());
            // (a loop taken out changes the others' blocks: found anew)
            if !loops.iter().any(|(header, inside)| self.drop_loop(&effects, *header, inside)) {
                return gone;
            }
            gone += 1;
        }
    }

    /// Takes the loop of blocks `inside`, entered at `header`, out if it does nothing.
    fn drop_loop(&mut self, effects: &[Effect], header: usize, inside: &[bool]) -> bool {
        if header == 0 {
            return false;
        }
        let within = |b: usize| inside.get(b).copied().unwrap_or(false);
        let reached = self.reached();
        let mut defined = vec![false; self.insts.len()];
        let mut exit = None;
        for (b, blk) in self.blocks.iter().enumerate().filter(|(b, _)| within(*b)) {
            debug_assert!(reached[b]);
            for &i in blk.phis.iter().chain(&blk.body) {
                if self.has_effect(effects, i) {
                    return false;
                }
                defined[i as usize] = true;
            }
            if matches!(blk.term, None | Some(Term::Ret)) {
                return false;
            }
            for &s in successors(blk.term).iter().filter(|&&s| !within(s)) {
                if *exit.get_or_insert(s) != s {
                    return false;
                }
            }
        }
        let Some(exit) = exit else { return false };
        let of_loop = |v: V| matches!(v, V::Inst(i) if defined[i as usize]);
        for (b, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b] && !within(*b)) {
            // (entered at the header alone)
            if successors(blk.term).iter().any(|&s| within(s) && s != header) {
                return false;
            }
            if matches!(blk.term, Some(Term::CondBr(c, ..)) if of_loop(c)) {
                return false;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                let mut reads = false;
                for_each_operand(&self.insts[i as usize].op, |v| reads |= of_loop(v));
                if reads {
                    return false;
                }
            }
            debug_assert!(b != header);
        }
        // What each join of the exit takes from the loop: one value, whichever way out.
        let mut taken = Vec::with_capacity(self.blocks[exit].phis.len());
        for &p in &self.blocks[exit].phis {
            let Op::Phi(incoming) = &self.insts[p as usize].op else { return false };
            let mut from_loop = incoming.iter().filter(|x| within(x.1)).map(|x| x.0);
            let Some(v) = from_loop.next() else { return false };
            if from_loop.any(|x| x != v) {
                return false;
            }
            taken.push((p, v));
        }
        // One new block in the loop's place: the exit may have one of the ways in already.
        let place = self.new_block();
        self.terminate(place, Term::Br(exit));
        for b in 0..place {
            if reached[b] && !within(b) {
                self.blocks[b].term = lead(self.blocks[b].term, header, place);
            }
        }
        for (p, v) in taken {
            if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                incoming.retain(|x| !within(x.1));
                incoming.push((v, place));
            }
        }
        for b in (0..place).filter(|&b| within(b)) {
            let blk = &mut self.blocks[b];
            blk.phis.clear();
            blk.body.clear();
            blk.term = Some(Term::Ret);
        }
        self.limited.retain(|&b| !within(b));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V, pred};
    use super::super::{ALL, Extra};

    fn module() -> Module {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        m.new_block();
        m
    }

    fn call(m: &mut Module, block: usize, name: &str, attr: Attr, args: &[V]) -> V {
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![i32t; args.len()]);
        m.ptr(fty);
        let f = m.function(name, fty, Some(attr), false);
        m.call(block, f, args.to_vec())
    }

    fn read(m: &mut Module, block: usize, at: u32) -> V {
        let at = m.i32(at);
        call(m, block, "dx.op.bufferLoad.i32", Attr::ReadOnly, &[at])
    }

    fn write(m: &mut Module, block: usize, v: V) {
        call(m, block, "dx.op.bufferStore.i32", Attr::NoUnwind, &[v]);
    }

    /// The wind loop's shape: a bound read, a loop over it that sums, a store behind. `uses`:
    /// 0 the sum is not stored, 1 it is, 2 the loop itself writes. Returns the exit block.
    fn counting(m: &mut Module, uses: u32) -> usize {
        let i32t = m.int(32);
        let (pre, head, exit) = (m.new_block(), m.new_block(), m.new_block());
        let n = read(m, 0, 4);
        let (zero, one, most) = (m.i32(0), m.i32(1), m.i32(256));
        let none = m.cmp(0, pred::EQ, n, zero);
        m.terminate(0, Term::CondBr(none, exit, pre));
        m.terminate(pre, Term::Br(head));
        let (i, rounds, sum) = (m.phi(head, i32t), m.phi(head, i32t), m.phi(head, i32t));
        let next = m.bin(head, Bin::Add, i, one);
        let more = m.bin(head, Bin::Add, sum, i);
        let done = m.cmp(head, pred::IUGE, next, n);
        let round = m.bin(head, Bin::Add, rounds, one);
        let limit = m.cmp(head, pred::IUGE, round, most);
        let out = m.bin(head, Bin::Or, done, limit);
        if uses == 2 {
            write(m, head, i);
        }
        m.set_phi(i, vec![(zero, pre), (next, head)]);
        m.set_phi(rounds, vec![(zero, pre), (round, head)]);
        m.set_phi(sum, vec![(zero, pre), (more, head)]);
        m.terminate(head, Term::CondBr(out, exit, head));
        let got = m.phi(exit, i32t);
        m.set_phi(got, vec![(one, 0), (if uses == 1 { more } else { zero }, head)]);
        write(m, exit, got);
        m.terminate(exit, Term::Ret);
        exit
    }

    fn calls(m: &Module, name: &str) -> usize {
        let reached = m.reached();
        (0..m.blocks.len())
            .filter(|&b| reached[b])
            .flat_map(|b| &m.blocks[b].body)
            .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.contains(name)))
            .count()
    }

    #[test]
    fn a_loop_that_only_counts_goes_and_its_join_keeps_its_value() {
        let mut m = module();
        let exit = counting(&mut m, 0);
        m.optimise(ALL, &Extra::default());
        assert_eq!(m.natural_loops().len(), 1, "the clean-up alone keeps the counting");
        assert_eq!(m.drop_empty_loops(), 1);
        m.check_blocks().unwrap();
        assert!(m.natural_loops().is_empty());
        // The join still tells the way without the loop (1) from the way with it (0).
        let p = m.blocks[exit].phis[0];
        let Op::Phi(incoming) = &m.insts[p as usize].op else { panic!("no join") };
        let mut values: Vec<u64> = incoming.iter().map(|x| m.int_k(x.0).unwrap().1).collect();
        values.sort_unstable();
        assert_eq!(values, [0, 1]);
        m.optimise(ALL, &Extra::default());
        m.check_blocks().unwrap();
        m.write().expect("bitcode");
        assert_eq!((calls(&m, "bufferLoad"), calls(&m, "bufferStore")), (1, 1));
        assert_eq!(m.drop_empty_loops(), 0);
    }

    #[test]
    fn a_loop_that_gives_a_value_or_writes_stays() {
        for uses in [1, 2] {
            let mut m = module();
            counting(&mut m, uses);
            m.optimise(ALL, &Extra::default());
            let before = m.write().unwrap();
            assert_eq!(m.drop_empty_loops(), 0, "{uses}");
            assert_eq!(m.write().unwrap(), before, "{uses}");
        }
    }

    #[test]
    fn a_loop_with_two_ways_out_stays_and_a_loop_in_a_loop_goes_with_it() {
        // Out of the loop to the end of the program or on to a store.
        let mut m = module();
        let i32t = m.int(32);
        let (head, latch, end, on) = (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        m.terminate(0, Term::Br(head));
        let (zero, one, most) = (m.i32(0), m.i32(1), m.i32(9));
        let i = m.phi(head, i32t);
        let next = m.bin(head, Bin::Add, i, one);
        let n = read(&mut m, head, 0);
        let c = m.cmp(head, pred::EQ, next, n);
        m.terminate(head, Term::CondBr(c, on, latch));
        let d = m.cmp(latch, pred::IUGE, next, most);
        m.terminate(latch, Term::CondBr(d, end, head));
        m.set_phi(i, vec![(zero, 0), (next, latch)]);
        m.terminate(end, Term::Ret);
        write(&mut m, on, one);
        m.terminate(on, Term::Ret);
        assert_eq!(m.drop_empty_loops(), 0);
        // Two loops, one in the other, nothing kept of either.
        let mut m = module();
        let i32t = m.int(32);
        let (outer, inner, latch, on) = (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        m.terminate(0, Term::Br(outer));
        let (zero, one, most) = (m.i32(0), m.i32(1), m.i32(9));
        let i = m.phi(outer, i32t);
        m.terminate(outer, Term::Br(inner));
        let j = m.phi(inner, i32t);
        let j1 = m.bin(inner, Bin::Add, j, one);
        let c = m.cmp(inner, pred::IUGE, j1, most);
        m.terminate(inner, Term::CondBr(c, latch, inner));
        m.set_phi(j, vec![(i, outer), (j1, inner)]);
        let i1 = m.bin(latch, Bin::Add, i, one);
        let d = m.cmp(latch, pred::IUGE, i1, most);
        m.terminate(latch, Term::CondBr(d, on, outer));
        m.set_phi(i, vec![(zero, 0), (i1, latch)]);
        write(&mut m, on, one);
        m.terminate(on, Term::Ret);
        assert_eq!(m.drop_empty_loops(), 2);
        m.check_blocks().unwrap();
        m.optimise(ALL, &Extra::default());
        m.write().expect("bitcode");
        assert_eq!(calls(&m, "bufferStore"), 1);
    }
}
