//! [`Module::hoist_shared`]: one value for what several copies of a program body compute
//! apart (`LARP_MESHVS_HOIST`, the vertex form of a mesh program).
//!
//! The vertex form runs the program's body up to four times in a row
//! ([`super::super::twice`]), each copy at its own lane. What a copy computes from values that
//! are not the lane's (user data, the table lists, the views they name, what those views
//! hold at an address that is not the lane's) is the same in every copy, but [`Module::merge`]
//! keeps each copy's own: it merges a value only into one computed on every way to it, and
//! each copy computes its share under the console program's own branches.
//!
//! This pass walks the blocks with dominators first and gives each value one instruction:
//! a value met again in a block its first instruction does not dominate is computed once, at
//! the end of the nearest block that dominates both. That block can run where neither did,
//! so only what may run anywhere moves there ([`Module::may_speculate`]): arithmetic (not a
//! division by a value that may be 0), handles, user-data reads at a fixed row, and reads
//! through views that bound every access: the table lists' view, the host's shift and stride
//! tables at a bounded index, and heap views named by a table list or a constant. Reads
//! through the title's root views (no bounds) never move.
//!
//! The same values, computed fewer times: the outputs do not change. Run only where the
//! module stores nothing (a vertex form stores nothing: `vertex_form.rs` refuses stores).

use super::super::{Cast, Const, Module, Op, V, for_each_operand};
use super::{Effect, carry_kind, kinds_apart, resolve};
use crate::emit::shader::{
    ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_STRIDES_COUNT, SLOT_TABLES, TABLE_CBV_END, TABLE_CBV_SPACE, USER_DATA_SPACE,
};
use std::collections::HashMap;

/// An instruction's value, by what it is made of (its operands as they stand after the
/// merges so far): [`super::Key`] with the slices owned, as the walk changes instructions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Value {
    tag: u8,
    code: u32,
    ty: u32,
    operands: Vec<V>,
}

/// What the pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Hoisted {
    /// Instructions that now read another's value.
    pub merged: usize,
    /// Instructions moved up to a block above both.
    pub moved: usize,
}

impl Module {
    /// The handle a read goes through, if it is a call of a `dx.op` read.
    fn call_named(&self, v: V, name: &str) -> Option<&[V]> {
        let V::Inst(a) = v else { return None };
        let Op::Call(f, args) = &self.insts[a as usize].op else { return None };
        self.funcs[*f as usize].name.starts_with(name).then_some(&args[..])
    }

    /// The (slot, space, class) of a handle made from a binding (`annotateHandle` of
    /// `createHandleFromBinding`).
    fn bound_slot(&self, handle: V) -> Option<(u64, u64, u64)> {
        let made = self.call_named(handle, "dx.op.annotateHandle").and_then(|a| a.get(1).copied())?;
        let made = self.call_named(made, "dx.op.createHandleFromBinding")?;
        let V::Const(bind) = *made.get(1)? else { return None };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else { return None };
        let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
            Const::Int(x) => Some(x as u64 & 0xffff_ffff),
            _ => None,
        };
        Some((field(0)?, field(2)?, field(3)?))
    }

    /// Whether `v` is a dword of the table lists (`t<SLOT_TABLES>`, a bounded view the host
    /// fills with valid slots for the draw), as an integer, clamped or not, or a choice
    /// between such a dword and a constant (the slot of the title memory's view, for a view
    /// whose bytes lie there: `shader.rs` `BYTES_IN_HEAP`).
    fn from_table_list(&self, v: V) -> bool {
        self.from_table_list_at(v, 6)
    }

    fn from_table_list_at(&self, mut v: V, depth: u32) -> bool {
        for _ in 0..depth {
            let V::Inst(i) = v else { return false };
            match &self.insts[i as usize].op {
                Op::Select(_, t, f) => {
                    let side = |x: V| self.int_k(x).is_some() || self.from_table_list_at(x, depth - 1);
                    return side(*t) && side(*f);
                }
                Op::Call(f, args) if self.is_dx_umin(*f, args).is_some() => {
                    let (a, b) = self.is_dx_umin(*f, args).unwrap();
                    v = if self.int_k(b).is_some() { a } else if self.int_k(a).is_some() { b } else { return false };
                }
                Op::Cast(Cast::Bitcast, x) => v = *x,
                Op::Extract(r, _) => {
                    return self
                        .call_named(*r, "dx.op.rawBufferLoad")
                        .and_then(|a| a.get(1).copied())
                        .and_then(|h| self.bound_slot(h))
                        .is_some_and(|(slot, space, class)| {
                            slot == u64::from(SLOT_TABLES) && space == u64::from(ROOT_CBV_SPACE) && class == 0
                        });
                }
                _ => return false,
            }
        }
        false
    }

    /// Whether a read through `handle` at any address is safe to run where the program
    /// would not: a view that bounds its accesses, of a slot that holds a valid view.
    fn bounded_view(&self, handle: V, offset: Option<(V, u32)>) -> bool {
        if let Some((slot, space, class)) = self.bound_slot(handle) {
            if space != u64::from(ROOT_CBV_SPACE) || class != 0 {
                return false;
            }
            if slot == u64::from(SLOT_TABLES) {
                // a one-view table (`larp-gpu` `pipeline::host`): the view bounds it
                return true;
            }
            if slot == u64::from(SLOT_SHIFTS) || slot == u64::from(SLOT_STRIDES) {
                // root views of SLOT_STRIDES_COUNT dwords: only below that
                return offset.is_some_and(|(o, bytes)| {
                    u64::from(self.u32_upper_bound(o, 8)) + u64::from(bytes) <= 4 * u64::from(SLOT_STRIDES_COUNT)
                });
            }
            return false;
        }
        let Some(made) = self.call_named(handle, "dx.op.annotateHandle").and_then(|a| a.get(1).copied()) else {
            return false;
        };
        let Some(heap) = self.call_named(made, "dx.op.createHandleFromHeap") else { return false };
        let (Some(&index), Some(&sampler)) = (heap.get(1), heap.get(2)) else { return false };
        if self.int_k(sampler).is_some_and(|(_, s)| s != 0) {
            // a sampler holds no memory
            return true;
        }
        self.int_k(index).is_some() || self.from_table_list(index)
    }

    /// Whether instruction `i` may run where the program would not run it.
    fn may_speculate(&self, effects: &[Effect], i: u32) -> bool {
        let inst = &self.insts[i as usize];
        match &inst.op {
            Op::Bin(op, _, d) => {
                !(matches!(op, super::Bin::UDiv | super::Bin::SDiv | super::Bin::URem)
                    && self.int_bits(inst.ty).is_some()
                    && !self.int_k(*d).is_some_and(|(_, k)| k != 0))
            }
            Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let Some(op) = name.strip_prefix("dx.op.") else { return false };
                if op.starts_with("cbufferLoadLegacy") {
                    // A fixed row of the user data (`b0` of USER_DATA_SPACE), or of a table's
                    // constant view read as a root constant buffer below the end the host
                    // keeps readable (TABLE_CBV_SPACE, `shader.rs` TABLE_CBV_END). Not the
                    // title's root constant views.
                    let Some(row) = args.get(2).and_then(|&r| self.int_k(r)).map(|(_, k)| k) else { return false };
                    return match args.get(1).and_then(|&h| self.bound_slot(h)) {
                        Some((_, space, 2)) if space == u64::from(USER_DATA_SPACE) => true,
                        Some((_, space, 2)) if space == u64::from(TABLE_CBV_SPACE) => (row + 1) * 16 <= u64::from(TABLE_CBV_END),
                        _ => false,
                    };
                }
                match effects[*f as usize] {
                    Effect::Pure => {
                        // (`effect`: ReadNone, and the reads that cannot change, of which only
                        // the constant views and sizes; sizes are safe anywhere)
                        self.funcs[*f as usize].attr == Some(super::super::Attr::ReadNone) || op.starts_with("getDimensions")
                    }
                    Effect::Reads => {
                        let handle = args.get(1).copied();
                        if op.starts_with("rawBufferLoad") || op.starts_with("bufferLoad") {
                            // (opcode, handle, index, element offset, mask, ...): the bytes read
                            let bytes = args.get(4).and_then(|&m| self.int_k(m)).map_or(16, |(_, m)| 4 * (64 - (m & 15).leading_zeros()));
                            handle.is_some_and(|h| self.bounded_view(h, args.get(2).map(|&o| (o, bytes))))
                        } else if op.starts_with("textureLoad") {
                            handle.is_some_and(|h| self.bounded_view(h, None))
                        } else if op.starts_with("sampleLevel") {
                            handle.is_some_and(|h| self.bounded_view(h, None))
                                && args.get(2).is_some_and(|&s| self.bounded_view(s, None) || self.bound_slot(s).is_some())
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The value instruction `i` computes, if it is one the pass merges: no effect, no
    /// lanes, and for a read one that no store of the module can change.
    fn value_of(&self, effects: &[Effect], i: u32) -> Option<Value> {
        let inst = &self.insts[i as usize];
        let (tag, code, operands) = match &inst.op {
            Op::Bin(op, a, b) => {
                let commutes = matches!(op, super::Bin::Add | super::Bin::Mul | super::Bin::And | super::Bin::Or | super::Bin::Xor)
                    && self.int_bits(inst.ty).is_some();
                let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
                (0, *op as u32, vec![a, b])
            }
            Op::Cast(op, v) => (1, *op as u32, vec![*v]),
            Op::Cmp(p, a, b) => (2, u32::from(*p), vec![*a, *b]),
            Op::Select(c, t, f) => (3, 0, vec![*c, *t, *f]),
            Op::Extract(a, n) => (4, *n, vec![*a]),
            Op::Call(f, args) => match effects[*f as usize] {
                Effect::Pure | Effect::Reads => (5, *f, args.clone()),
                _ => return None,
            },
            _ => return None,
        };
        Some(Value { tag, code, ty: inst.ty.0, operands })
    }

    /// Whether the module stores to memory or writes a texture (then a read may not move).
    fn writes_memory(&self) -> bool {
        self.stores_to_buffers()
            || self.blocks.iter().flat_map(|b| &b.body).any(|&i| match &self.insts[i as usize].op {
                Op::Call(f, _) => {
                    let name = self.funcs[*f as usize].name.as_str();
                    name.starts_with("dx.op.textureStore") || name.starts_with("dx.op.atomic")
                }
                Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                _ => false,
            })
    }

    /// `LARP_MESHVS_HOIST`: see the file's head. Returns what changed; nothing where the
    /// module writes memory.
    pub(crate) fn hoist_shared(&mut self) -> Hoisted {
        let mut done = Hoisted::default();
        if self.blocks.is_empty() || self.writes_memory() {
            return done;
        }
        let effects = self.effects();
        let mut index_kinds = self.heap_index_kinds();
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let mut idom = vec![usize::MAX; n];
        let mut depth = vec![0u32; n];
        idom[0] = 0;
        for &b in &tree.order {
            for &c in &tree.children[b] {
                idom[c] = b;
                depth[c] = depth[b] + 1;
            }
        }
        let nearest = |mut a: usize, mut b: usize| {
            while a != b {
                if depth[a] >= depth[b] {
                    a = idom[a];
                } else {
                    b = idom[b];
                }
            }
            a
        };
        let dominates = |a: usize, mut b: usize| {
            while depth[b] > depth[a] {
                b = idom[b];
            }
            a == b
        };
        // Blocks some way from which leads back to them (a value moved into one would run
        // each round).
        let mut looping: Vec<Option<bool>> = vec![None; n];
        let mut home = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                home[i as usize] = b;
            }
        }
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        // By value: the instructions kept for it so far (each in a block the others' do not
        // dominate, or that could not move).
        let mut first: HashMap<Value, Vec<u32>> = HashMap::new();
        for &b in &tree.order {
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                map_operands_resolved(&mut self.insts[i as usize].op, &repl);
                let Some(value) = self.value_of(&effects, i) else {
                    kept.push(i);
                    continue;
                };
                let candidates = first.entry(value).or_default();
                // One on every way here: that one, as the clean-up's REUSE would.
                let mut into = candidates
                    .iter()
                    .copied()
                    .find(|&l| dominates(home[l as usize], b) && !kinds_apart(&index_kinds, i, V::Inst(l)));
                if into.is_none() {
                    // Else one that may move up to a block above both.
                    for &l in candidates.iter() {
                        if kinds_apart(&index_kinds, i, V::Inst(l)) || !self.may_speculate(&effects, l) {
                            continue;
                        }
                        let at = home[l as usize];
                        let to = nearest(at, b);
                        let mut there = true;
                        for_each_operand(&self.insts[l as usize].op, |v| {
                            if let V::Inst(k) = v
                                && home[k as usize] != usize::MAX
                                && !dominates(home[k as usize], to)
                            {
                                there = false;
                            }
                        });
                        if !there {
                            continue;
                        }
                        let mut in_loop = |x: usize| *looping[x].get_or_insert_with(|| self.in_loop(x));
                        if in_loop(to) && !(in_loop(at) && in_loop(b)) {
                            continue;
                        }
                        // (`to` dominates `b` strictly, so the walk has left it: its body is
                        // final, and the value goes at its end)
                        self.blocks[to].body.push(l);
                        home[l as usize] = to;
                        done.moved += 1;
                        into = Some(l);
                        break;
                    }
                }
                match into {
                    Some(l) => {
                        carry_kind(&mut index_kinds, i, V::Inst(l));
                        repl[i as usize] = Some(V::Inst(l));
                        done.merged += 1;
                    }
                    None => {
                        candidates.push(i);
                        kept.push(i);
                    }
                }
            }
            self.blocks[b].body = kept;
        }
        if done.merged == 0 {
            return done;
        }
        // Each instruction stays in its home alone (one moved up is still listed where it was).
        for b in 0..n {
            let mut body = std::mem::take(&mut self.blocks[b].body);
            body.retain(|&i| home[i as usize] == b);
            self.blocks[b].body = body;
        }
        for b in 0..n {
            if let Some(super::super::Term::CondBr(c, t, f)) = self.blocks[b].term {
                self.blocks[b].term = Some(super::super::Term::CondBr(resolve(&repl, c), t, f));
            }
            for k in 0..self.blocks[b].phis.len() + self.blocks[b].body.len() {
                let joins = self.blocks[b].phis.len();
                let i = if k < joins { self.blocks[b].phis[k] } else { self.blocks[b].body[k - joins] };
                map_operands_resolved(&mut self.insts[i as usize].op, &repl);
            }
        }
        #[cfg(debug_assertions)]
        if let Err(e) = self.check_blocks() {
            panic!("hoist_shared left a broken module: {e}");
        }
        done
    }
}

fn map_operands_resolved(op: &mut Op, repl: &[Option<V>]) {
    super::map_operands(op, |v| resolve(repl, v));
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Cast, Module, Op, Term, V, pred};
    use crate::emit::shader::{SLOT_TABLES, Shader};

    /// The calls of `name` in the blocks the entry reaches, by block.
    fn sites(m: &Module, name: &str) -> Vec<usize> {
        let reached = m.reached();
        let mut at = Vec::new();
        for (b, blk) in m.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in &blk.body {
                if let Op::Call(f, _) = &m.insts[i as usize].op
                    && m.funcs[*f as usize].name.starts_with(name)
                {
                    at.push(b);
                }
            }
        }
        at
    }

    /// Two sides of a branch on an input each read a table list's dword at one offset, a
    /// heap view named by it, and (`title`) a title root view at that offset: the first two
    /// become one read each, above the branch; the title view's stay two, on their sides.
    #[test]
    fn shared_reads_through_bounded_views_move_above_a_branch() {
        let mut s = Shader::new(false);
        let (e, i32t, f32t, res) = (s.entry, s.t.i32, s.t.f32, s.t.res_ret);
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(0), s.m.undef(i32t)];
        let input = s.op(e, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
        let zero = s.m.i32(0);
        let test = s.m.cmp(e, pred::EQ, input, zero);
        let (left, right, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        s.m.terminate(e, Term::CondBr(test, left, right));
        let tables = s.root_srv_handle(SLOT_TABLES);
        let title = s.root_srv_handle(3);
        let mut sums = Vec::new();
        for b in [left, right] {
            let read = |s: &mut Shader, h: V, at: u32| {
                let (at, iu, mask, align) = (s.m.i32(at), s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
                let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[h, at, iu, mask, align]);
                let f = s.m.extract(b, r, 0);
                s.m.cast(b, Cast::Bitcast, f, i32t)
            };
            let slot = read(&mut s, tables, 8);
            let view = s.heap_handle(b, slot, false, false, (11, 0));
            let x = read(&mut s, view, 16);
            let y = read(&mut s, title, 16);
            let sum = s.m.bin(b, Bin::Add, x, y);
            s.m.terminate(b, Term::Br(join));
            sums.push((sum, b));
        }
        let phi = s.m.phi(join, i32t);
        s.m.set_phi(phi, sums);
        let f = s.m.cast(join, Cast::Bitcast, phi, f32t);
        let out = [s.m.i32(0), s.m.i32(0), s.m.i8(0), f];
        s.op(join, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &out);
        s.m.terminate(join, Term::Ret);

        let before = sites(&s.m, "dx.op.rawBufferLoad");
        assert_eq!(before.len(), 6);
        let done = s.m.hoist_shared();
        assert!(done.merged > 0 && done.moved > 0, "{done:?}");
        let after = sites(&s.m, "dx.op.rawBufferLoad");
        // one table read and one heap read in the entry; the title's on each side
        assert_eq!(after.iter().filter(|&&b| b == e).count(), 2, "{after:?}");
        assert_eq!(after.iter().filter(|&&b| b == left).count(), 1, "{after:?}");
        assert_eq!(after.iter().filter(|&&b| b == right).count(), 1, "{after:?}");
        assert_eq!(sites(&s.m, "dx.op.createHandleFromHeap"), vec![e]);
        // A second time: nothing more.
        assert_eq!(s.m.hoist_shared().merged, 0);
    }

    /// A division by a value that may be 0 stays where it was; the same one by a constant
    /// moves.
    #[test]
    fn a_division_by_a_variable_does_not_move() {
        let mut s = Shader::new(false);
        let (e, i32t) = (s.entry, s.t.i32);
        let args = [s.m.i32(0), s.m.i32(0), s.m.i8(0), s.m.undef(i32t)];
        let a = s.op(e, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
        let args = [s.m.i32(1), s.m.i32(0), s.m.i8(0), s.m.undef(i32t)];
        let d = s.op(e, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
        let zero = s.m.i32(0);
        let test = s.m.cmp(e, pred::NE, d, zero);
        let (left, right, join) = (s.m.new_block(), s.m.new_block(), s.m.new_block());
        s.m.terminate(e, Term::CondBr(test, left, right));
        let seven = s.m.i32(7);
        let mut outs = Vec::new();
        for b in [left, right] {
            let q = s.m.bin(b, Bin::UDiv, a, d);
            let k = s.m.bin(b, Bin::UDiv, a, seven);
            let sum = s.m.bin(b, Bin::Add, q, k);
            s.m.terminate(b, Term::Br(join));
            outs.push((sum, b));
        }
        let phi = s.m.phi(join, i32t);
        s.m.set_phi(phi, outs);
        s.m.terminate(join, Term::Ret);
        let done = s.m.hoist_shared();
        // the division by 7 moved and merged; the division by `d` did not
        assert_eq!(done, super::Hoisted { merged: 1, moved: 1 });
        let divides: Vec<(usize, bool)> = (0..s.m.blocks.len())
            .flat_map(|b| s.m.blocks[b].body.iter().map(move |&i| (b, i)))
            .filter_map(|(b, i)| match s.m.insts[i as usize].op {
                Op::Bin(Bin::UDiv, _, y) => Some((b, y == d)),
                _ => None,
            })
            .collect();
        assert_eq!(divides, vec![(e, false), (left, true), (right, true)]);
    }
}
