//! [`super::DOM_LOADS`]: a raw view read (an SRV's) gives the value of the same read (same
//! handle, address, mask and alignment) in a block above it in the dominator tree when no write
//! lies between them: the merging's walk keeps the reads by memory region, a region beginning
//! at the entry, after each write, and at each block whose predecessors leave it in different
//! regions (a loop's header: its back edge is not yet walked). Port of skuza-oss/vodka v0.8.1
//! (da4549a) `emit/bitcode/opt.rs` (`memory_regions` and the `Key::BufferRead` reads of
//! `merge`), GPL-3.0.

use super::super::Module;
use super::{Effect, Tree};

impl Module {
    // A block inherits its predecessors' last memory definition only when
    // they all agree. An unvisited back edge starts a new region at the
    // header. A write anywhere on a branch (including a barrier or atomic)
    // therefore cuts reuse through the join. Block and instruction IDs use
    // disjoint ranges.
    pub(super) fn memory_regions(&self, tree: &Tree, effects: &[Effect]) -> Vec<usize> {
        let n = self.blocks.len();
        let mut entry: Vec<_> = (0..n).collect();
        let mut exit = vec![None; n];
        for &b in &tree.order {
            if let Some((&p, rest)) = tree.preds[b].split_first()
                && let Some(region) = exit[p]
                && rest.iter().all(|&p| exit[p] == Some(region))
            {
                entry[b] = region;
            }
            exit[b] = Some(
                self.blocks[b]
                    .body
                    .iter()
                    .rev()
                    .find(|&&i| self.class(effects, i) == Effect::Writes)
                    .map_or(entry[b], |&i| n + i as usize),
            );
        }
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Module, Op, Term, V, pred};
    use super::super::{DOM_LOADS, Extra, MODULE};

    /// A raw view read in the entry and again in a block it branches to: one read with the
    /// port, two without it or with a store after the first.
    #[test]
    fn a_read_below_the_same_read_with_no_write_between_is_that_read() {
        for (ports, store_between, one) in [(0, false, false), (DOM_LOADS, false, true), (DOM_LOADS, true, false)] {
            let mut m = Module::default();
            let (i8t, i32t, void) = (m.int(8), m.int(32), m.void());
            let props_t = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
            let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
            let aty = m.func_ty(i32t, vec![i32t, i32t, props_t]);
            let annotate = m.function("dx.op.annotateHandle", aty, Some(Attr::ReadNone), false);
            let lty = m.func_ty(i32t, vec![i32t, i32t, i32t, i32t, i8t, i32t]);
            let raw = m.function("dx.op.rawBufferLoad.i32", lty, Some(Attr::ReadOnly), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let (entry, below, done) = (m.new_block(), m.new_block(), m.new_block());
            let (zero, four, eleven) = (m.i32(0), m.i32(4), m.i32(11));
            let props = m.aggregate(props_t, &[eleven, zero]);
            let (iu, mask) = (m.undef(i32t), m.i8(1));
            let at = m.call(entry, reads, vec![zero, zero]);
            let code = m.i32(216);
            let h = m.call(entry, annotate, vec![code, at, props]);
            let code = m.i32(139);
            let first = m.call(entry, raw, vec![code, h, at, iu, mask, four]);
            if store_between {
                m.call(entry, writes, vec![four, zero]);
            }
            let c = m.cmp(entry, pred::SLT, at, zero);
            m.terminate(entry, Term::CondBr(c, below, done));
            let second = m.call(below, raw, vec![code, h, at, iu, mask, four]);
            let store = m.call(below, writes, vec![four, second]);
            m.call(below, writes, vec![zero, first]);
            m.terminate(below, Term::Br(done));
            m.terminate(done, Term::Ret);
            m.optimise(MODULE, &Extra { passes: ports, ..Extra::default() });
            let V::Inst(s) = store else { unreachable!() };
            let Op::Call(_, args) = &m.insts[s as usize].op else { unreachable!() };
            assert_eq!(args[1] == first, one, "ports {ports:#x}, store between {store_between}");
        }
    }
}
