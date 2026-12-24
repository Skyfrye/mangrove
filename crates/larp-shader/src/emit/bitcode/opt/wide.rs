//! [`super::WIDE`]: raw view reads of one address apart from constants, in one block and
//! between writes that can change a buffer (texture and output stores, stores to the
//! program's own memory and discards cannot), become one read of up to four dwords (over a
//! hole of up to two unread dwords); reads of one 16-byte row of a constant buffer at
//! computed addresses become one, and the dword of the row an address names its constant;
//! `a + (b | k)` with `k` within the low bits `a` and `b` have clear becomes `(a + b) | k`, so
//! that the reads of one base share it. vodka's `LARP_ABI_WIDE_LOADS` (on there unless turned
//! off) is on here. Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs`
//! (`widen_regions` without its descriptor-heap addresses, `fuse_cbuffer_rows`,
//! `reassociate_aligned_add_or` and what they ask), GPL-3.0. Not ported: its descriptor-heap
//! (bindless) addresses, local heap values and 176-byte interval scan loops are in `opt/bindless.rs`
//! (`LARP_BINDLESS_WIDE`, off by default).

use super::super::{Bin, Const, FxMap, Inst, Module, Op, Term, V, for_each_operand, pred};
use super::Effect;
use crate::emit::shader::CONSTANTS_REACH;
use std::collections::BTreeMap;

impl Module {
    /// Whether write `i` can change what a buffer view reads.
    fn may_change_buffers(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) => false,
            Op::Call(f, _) => {
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                let name = name.split('.').next().unwrap_or(name);
                !matches!(
                    name,
                    "textureStore"
                        | "textureStoreSample"
                        | "storeOutput"
                        | "storeVertexOutput"
                        | "storePrimitiveOutput"
                        | "emitIndices"
                        | "setMeshOutputCounts"
                        | "discard"
                )
            }
            _ => true,
        }
    }

    pub(super) fn split_wrapping_sum(&self, at: V, depth: u32, terms: &mut Vec<V>, offset: &mut u32) {
        if let Some((32, k)) = self.int_k(at) {
            *offset = offset.wrapping_add(k as u32);
            return;
        }
        if depth != 0 {
            match self.op_of(at) {
                Some(&Op::Bin(Bin::Add, a, b)) => {
                    self.split_wrapping_sum(a, depth - 1, terms, offset);
                    return self.split_wrapping_sum(b, depth - 1, terms, offset);
                }
                Some(&Op::Bin(Bin::Or, a, b)) => {
                    for (base, literal) in [(a, b), (b, a)] {
                        if let Some((32, k)) = self.int_k(literal)
                            && self.low_bits_zero(base, u64::BITS - k.leading_zeros(), 6)
                        {
                            *offset = offset.wrapping_add(k as u32);
                            return self.split_wrapping_sum(base, depth - 1, terms, offset);
                        }
                    }
                }
                _ => {}
            }
        }
        terms.push(at);
    }

    /// Split an address into shared dynamic terms and a literal displacement.
    /// Only flatten an addition after proving it cannot wrap, and an OR
    /// after proving its literal sets only bits that are zero in the base.
    pub(super) fn split_byte_address(&self, at: V, depth: u32, terms: &mut Vec<V>, offset: &mut u32) {
        if let Some((32, k)) = self.int_k(at) {
            *offset += k as u32;
            return;
        }
        if depth != 0
            && let Some(op) = self.op_of(at)
        {
            let next = depth - 1;
            if let Some((x, limit)) = self.umin_limit(op)
                && self.unsigned_max(x, 32, 8) <= limit
            {
                return self.split_byte_address(x, next, terms, offset);
            }
            if let Some(sum) = self.nonwrapping_max_sum(op) {
                return self.split_byte_address(sum, next, terms, offset);
            }
            if let Op::Select(c, _, sum) = *op
                && let Some(&Op::Cmp(pred::IULT, checked_sum, base)) = self.op_of(c)
                && sum == checked_sum
                && let Some(&Op::Bin(Bin::Add, a, b)) = self.op_of(sum)
                && (base == a || base == b)
                && self.add_cannot_wrap(a, b, 32, 8)
            {
                return self.split_byte_address(sum, next, terms, offset);
            }
            if let Op::Bin(Bin::Add, a, b) = *op
                && self.add_cannot_wrap(a, b, 32, 8)
            {
                self.split_byte_address(a, next, terms, offset);
                return self.split_byte_address(b, next, terms, offset);
            }
            if let Op::Bin(Bin::Or, a, b) = *op {
                for (base, literal) in [(a, b), (b, a)] {
                    if let Some((32, k)) = self.int_k(literal)
                        && self.low_bits_zero(base, u64::BITS - k.leading_zeros(), 6)
                    {
                        *offset += k as u32;
                        return self.split_byte_address(base, next, terms, offset);
                    }
                }
            }
        }
        terms.push(at);
    }

    fn raw_load_terms_offset(
        &self,
        v: V,
        allow_shifted: bool,
    ) -> Option<(Vec<V>, u32, bool, Option<V>, Option<u32>)> {
        if let Some(op) = self.op_of(v)
            && let Some((inner, 0x7fff_ffc0)) = self.umin_limit(op)
        {
            let mut base = inner;
            let mut shift_guard = None;
            if allow_shifted
                && let Some(inner_op) = self.op_of(inner)
                && let Some((x, y)) = self.binary_i32_operands(inner_op, 39)
            {
                for (orig, maybe_sum) in [(x, y), (y, x)] {
                    if let Some(&Op::Bin(Bin::Add, p, q)) = self.op_of(maybe_sum) {
                        let shift = if p == orig {
                            Some(q)
                        } else if q == orig {
                            Some(p)
                        } else {
                            None
                        };
                        if let Some(s) = shift
                            && self.unsigned_max(s, 32, 8) <= CONSTANTS_REACH
                        {
                            base = orig;
                            shift_guard = Some(s);
                            break;
                        }
                    }
                }
            }
            let mut terms = Vec::new();
            let mut offset = 0u32;
            self.split_byte_address(base, 6, &mut terms, &mut offset);
            let mut align_block = None;
            for t in &mut terms {
                if let Some(&Op::Bin(Bin::Add, p, q)) = self.op_of(*t) {
                    let pair = if let Some((32, k)) = self.int_k(q) {
                        Some((p, k as u32))
                    } else if let Some((32, k)) = self.int_k(p) {
                        Some((q, k as u32))
                    } else {
                        None
                    };
                    if let Some((root, k)) = pair
                        && k > 0
                        && k < 0x1000_0000
                        && k.is_multiple_of(4)
                    {
                        let a = if self.low_bits_zero(root, 4, 8) {
                            Some(16u32)
                        } else if self.low_bits_zero(root, 3, 8) {
                            Some(8u32)
                        } else {
                            None
                        };
                        if let Some(a) = a
                            && (offset == 0 || (k.is_multiple_of(a) && offset < a))
                            && let Some(new_off) = offset.checked_add(k)
                        {
                            *t = root;
                            offset = new_off;
                            align_block = Some(a);
                            break;
                        }
                    }
                }
            }
            terms.sort_unstable();
            return Some((terms, offset, true, shift_guard, align_block));
        }
        let mut terms = Vec::new();
        let mut offset = 0u32;
        self.split_byte_address(v, 6, &mut terms, &mut offset);
        if terms.len() == 1 && terms[0] == v && offset == 0 {
            return Some((terms, 0, false, None, None));
        }
        terms.sort_unstable();
        Some((terms, offset, false, None, None))
    }

    fn row_aligned_address(&self, at: V) -> Option<(Vec<V>, u32)> {
        let mut terms = Vec::new();
        let mut offset = 0u32;
        self.split_wrapping_sum(at, 6, &mut terms, &mut offset);
        if terms.is_empty() || !terms.iter().all(|&t| self.low_bits_zero(t, 4, 6)) {
            return None;
        }
        terms.sort_unstable();
        Some((terms, offset))
    }

    /// The reads of [`super::WIDE`] (vodka's `coalesce_raw_loads`, wide, without descriptor-heap
    /// addresses). `aggressive_wide`: holes and any distance also for reads at shifted or
    /// aligned-block addresses.
    pub(super) fn widen_regions(&mut self, aggressive_wide: bool, bindless: bool) -> bool {
        let wide = true;
        let base_hole = if wide { 8 } else { 4 };
        let mut repl_extract: FxMap<(u32, u32), (V, u32)> = FxMap::default();
        let mut only_extract_uses = vec![true; self.insts.len()];
        for blk in &self.blocks {
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(id) = v {
                        only_extract_uses[id as usize] = false;
                    }
                });
            }
            for &id in &blk.body {
                if matches!(self.insts[id as usize].op, Op::Extract(V::Inst(_), 0..=3)) {
                    continue;
                }
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v {
                        only_extract_uses[src as usize] = false;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(id), _, _)) = blk.term {
                only_extract_uses[id as usize] = false;
            }
        }
        let effects = self.effects();
        let i32_ty = self.int(32);
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut def_pos = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
            for (pos, &id) in blk.body.iter().enumerate() {
                def_block[id as usize] = b;
                def_pos[id as usize] = pos;
            }
        }
        let is_before = |v: V, b: usize, pos: usize| -> bool {
            let V::Inst(id) = v else {
                return true;
            };
            (id as usize) < def_block.len()
                && (def_block[id as usize] != b || def_pos[id as usize] < pos)
        };

        #[derive(Clone)]
        struct Candidate {
            pos: usize,
            inst: u32,
            handle: V,
            terms: Vec<V>,
            clamped_2gb: bool,
            shift_guard: Option<V>,
            align_block: Option<u32>,
            off: u32,
            width: u32,
            addr: V,
        }

        let mut any_changed = false;
        let num_blocks = self.blocks.len();
        for b in 0..num_blocks {
            let body_len = self.blocks[b].body.len();
            let mut region_id = 0usize;
            let mut by_key: BTreeMap<
                (usize, V, Vec<V>, bool, Option<u32>, u32, Option<V>),
                Vec<Candidate>,
            > = BTreeMap::new();
            for pos in 0..body_len {
                let id = self.blocks[b].body[pos];
                if self.class(&effects, id) == Effect::Writes {
                    if !wide || self.may_change_buffers(id) {
                        region_id += 1;
                    }
                    continue;
                }
                let Some((f, args, source)) = self.raw_srv_load(id) else {
                    continue;
                };
                if !only_extract_uses[id as usize] {
                    continue;
                }
                let [_, handle, index, elem_off, mask_v, align_v] = args else {
                    continue;
                };
                if !matches!(
                    elem_off,
                    V::Const(c) if matches!(self.consts[*c as usize].1, Const::Undef)
                ) {
                    continue;
                }
                if self.int_k(*align_v) != Some((32, 4)) {
                    continue;
                }
                let Some((8, mask_bits)) = self.int_k(*mask_v) else {
                    continue;
                };
                let width = match mask_bits {
                    1 => 1,
                    3 => 2,
                    7 => 3,
                    _ => continue,
                };
                let heap = self.call_args(source, "dx.op.createHandleFromHeap").is_some();
                let address = if heap && bindless {
                    Some(self.heap_address(*index))
                } else {
                    self.raw_load_terms_offset(*index, true)
                };
                let Some((terms, off, clamped_2gb, shift_guard, align_block)) = address else {
                    continue;
                };
                if !terms.is_empty() && off >= 0x1000_0000 {
                    continue;
                }
                let mut group_terms = terms.clone();
                if let Some(shift) = shift_guard {
                    group_terms.push(shift);
                    group_terms.sort_unstable();
                }
                by_key
                    .entry((
                        region_id,
                        *handle,
                        group_terms,
                        clamped_2gb,
                        align_block,
                        f,
                        if heap { shift_guard } else { None },
                    ))
                    .or_default()
                    .push(Candidate {
                        pos,
                        inst: id,
                        handle: *handle,
                        terms,
                        clamped_2gb,
                        shift_guard,
                        align_block,
                        off,
                        width,
                        addr: *index,
                    });
            }
            if by_key.is_empty() {
                continue;
            }
            let mut removed = vec![false; body_len];
            let mut insertions: Vec<(usize, u32)> = Vec::new();
            for (_, mut cands) in by_key {
                if cands.len() < 2 {
                    continue;
                }
                cands.sort_by_key(|c| (c.off, c.pos));
                let mut used = vec![false; cands.len()];
                for i in 0..cands.len() {
                    if used[i] {
                        continue;
                    }
                    let run_start = cands[i].off;
                    let align_block = cands[i].align_block;
                    let tight = !aggressive_wide
                        && (cands[i].shift_guard.is_some() || align_block.is_some());
                    let hole = if tight { 0 } else { base_hole };
                    let max_span = if tight { 48 } else { usize::MAX };
                    let mut run_idx = vec![i];
                    let mut cur_end = run_start.saturating_add(4 * cands[i].width);
                    let mut run_min_pos = cands[i].pos;
                    let mut run_max_pos = cands[i].pos;
                    let mut j = i + 1;
                    while j < cands.len() && cur_end - run_start < 16 {
                        if used[j] {
                            j += 1;
                            continue;
                        }
                        if cands[j].off < cur_end {
                            j += 1;
                            continue;
                        }
                        if cands[j].off > cur_end.saturating_add(hole) {
                            break;
                        }
                        let new_min_pos = run_min_pos.min(cands[j].pos);
                        let new_max_pos = run_max_pos.max(cands[j].pos);
                        if let Some(new_end) = cands[j].off.checked_add(4 * cands[j].width)
                            && (cands[j].off - run_start).is_multiple_of(4)
                            && new_end - run_start <= 16
                            && new_max_pos - new_min_pos <= max_span
                            && align_block.is_none_or(|a| run_start / a == (new_end - 1) / a)
                        {
                            cur_end = new_end;
                            run_min_pos = new_min_pos;
                            run_max_pos = new_max_pos;
                            run_idx.push(j);
                        }
                        j += 1;
                    }
                    if run_idx.len() < 2 {
                        continue;
                    }
                    let total_dwords = (cur_end - run_start) / 4;
                    let run: Vec<Candidate> = run_idx.iter().map(|&idx| cands[idx].clone()).collect();
                    let first_pos = run_min_pos;
                    let min_cand = &run[0];
                    if align_block.is_some() && !is_before(min_cand.addr, b, first_pos) {
                        continue;
                    }
                    if !is_before(min_cand.handle, b, first_pos) {
                        continue;
                    }
                    if !min_cand
                        .terms
                        .iter()
                        .all(|&t| is_before(t, b, first_pos))
                    {
                        continue;
                    }
                    if let Some(shift) = min_cand.shift_guard
                        && !is_before(shift, b, first_pos)
                    {
                        continue;
                    }
                    let wide_mask = self.i8(((1u32 << total_dwords) - 1) as u8);
                    let wide_addr = if is_before(min_cand.addr, b, first_pos) {
                        min_cand.addr
                    } else if !min_cand.terms.is_empty()
                        || min_cand.shift_guard.is_some()
                        || min_cand.clamped_2gb
                    {
                        let mut acc = if !min_cand.terms.is_empty() {
                            let mut acc = min_cand.terms[0];
                            for &t in &min_cand.terms[1..] {
                                let add_id = self.insts.len() as u32;
                                self.insts.push(Inst {
                                    ty: i32_ty,
                                    op: Op::Bin(Bin::Add, acc, t),
                                });
                                insertions.push((first_pos, add_id));
                                acc = V::Inst(add_id);
                            }
                            if min_cand.off != 0 {
                                let off_c = self.i32(min_cand.off);
                                let add_id = self.insts.len() as u32;
                                self.insts.push(Inst {
                                    ty: i32_ty,
                                    op: Op::Bin(Bin::Add, acc, off_c),
                                });
                                insertions.push((first_pos, add_id));
                                acc = V::Inst(add_id);
                            }
                            acc
                        } else {
                            self.i32(min_cand.off)
                        };
                        if let Some(shift) = min_cand.shift_guard {
                            let biased_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Bin(Bin::Add, acc, shift),
                            });
                            insertions.push((first_pos, biased_id));
                            let V::Func(bin_f) =
                                self.dx_op("binary.i32", super::super::Attr::ReadNone, i32_ty, i32_ty, &[acc, acc])
                            else {
                                unreachable!()
                            };
                            let k39 = self.i32(39);
                            let umax_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Call(bin_f, vec![k39, acc, V::Inst(biased_id)]),
                            });
                            insertions.push((first_pos, umax_id));
                            acc = V::Inst(umax_id);
                        }
                        if min_cand.clamped_2gb {
                            let V::Func(bin_f) =
                                self.dx_op("binary.i32", super::super::Attr::ReadNone, i32_ty, i32_ty, &[acc, acc])
                            else {
                                unreachable!()
                            };
                            let k40 = self.i32(40);
                            let k_limit = self.i32(0x7fff_ffc0);
                            let umin_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty: i32_ty,
                                op: Op::Call(bin_f, vec![k40, acc, k_limit]),
                            });
                            insertions.push((first_pos, umin_id));
                            acc = V::Inst(umin_id);
                        }
                        acc
                    } else {
                        continue;
                    };

                    if let Op::Call(_, ref mut args) = self.insts[min_cand.inst as usize].op {
                        args[2] = wide_addr;
                        args[4] = wide_mask;
                    }
                    if min_cand.pos != first_pos {
                        removed[min_cand.pos] = true;
                        insertions.push((first_pos, min_cand.inst));
                    }
                    let wide_v = V::Inst(min_cand.inst);
                    for c in &run {
                        let lane_base = (c.off - run_start) / 4;
                        if c.inst != min_cand.inst {
                            removed[c.pos] = true;
                        }
                        for k in 0..c.width {
                            let dst_lane = lane_base + k;
                            if !(c.inst == min_cand.inst && dst_lane == k) {
                                repl_extract.insert((c.inst, k), (wide_v, dst_lane));
                            }
                        }
                    }
                    for &idx in &run_idx {
                        used[idx] = true;
                    }
                    any_changed = true;
                }
            }
            if !removed.iter().any(|&r| r) && insertions.is_empty() {
                continue;
            }
            insertions.sort_by_key(|&(pos, _)| pos);
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len() + insertions.len());
            let mut ins_it = insertions.into_iter().peekable();
            for (pos, id) in old_body.into_iter().enumerate() {
                while let Some(&(ins_pos, ins_id)) = ins_it.peek()
                    && ins_pos == pos
                {
                    new_body.push(ins_id);
                    ins_it.next();
                }
                if !removed[pos] {
                    new_body.push(id);
                }
            }
            for (_, ins_id) in ins_it {
                new_body.push(ins_id);
            }
            self.blocks[b].body = new_body;
        }
        if !repl_extract.is_empty() {
            for inst in &mut self.insts {
                if let Op::Extract(V::Inst(src), k) = inst.op
                    && let Some(&(new_v, new_k)) = repl_extract.get(&(src, k))
                {
                    inst.op = Op::Extract(new_v, new_k);
                }
            }
        }
        any_changed
    }

    pub(super) fn fuse_cbuffer_rows(&mut self, cross_block: bool) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let is_row_read: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| f.name.starts_with("dx.op.cbufferLoadLegacy."))
            .collect();
        if !is_row_read.iter().any(|&r| r) {
            return false;
        }
        let tree = self.dominator_tree();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut seen: FxMap<(u32, V, Vec<V>, u32), Vec<(u32, usize)>> = FxMap::default();
        let mut dwords: Vec<(u32, u32)> = Vec::new();
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                match &self.insts[i as usize].op {
                    Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.tertiary.i32" => {
                        if let &[opcode, width, by, at] = args.as_slice()
                            && self.int_k(opcode) == Some((32, 52))
                            && self.int_k(width) == Some((32, 2))
                            && self.int_k(by) == Some((32, 2))
                            && let Some((_, offset)) = self.row_aligned_address(at)
                        {
                            dwords.push((i, (offset >> 2) & 3));
                        }
                    }
                    Op::Call(f, args) if is_row_read[*f as usize] => {
                        let &[_, handle, row] = args.as_slice() else {
                            continue;
                        };
                        let at = match self.op_of(row) {
                            Some(&Op::Bin(Bin::LShr, at, by)) if self.int_k(by) == Some((32, 4)) => {
                                at
                            }
                            Some(Op::Call(g, a))
                                if self.funcs[*g as usize].name == "dx.op.tertiary.i32"
                                    && a.len() == 4
                                    && self.int_k(a[0]) == Some((32, 52))
                                    && self.int_k(a[1]) == Some((32, 28))
                                    && self.int_k(a[2]) == Some((32, 4)) =>
                            {
                                a[3]
                            }
                            _ => continue,
                        };
                        let Some((terms, offset)) = self.row_aligned_address(at) else {
                            continue;
                        };
                        let reads = seen.entry((*f, handle, terms, offset >> 4)).or_default();
                        let earlier = reads.iter().find(|&&(_, at)| {
                            at == b || (cross_block && Self::dominates(&tree.idom, at, b))
                        });
                        match earlier {
                            Some(&(first, _)) => repl[i as usize] = Some(V::Inst(first)),
                            None => reads.push((i, b)),
                        }
                    }
                    &Op::Bin(Bin::And, x, y) => {
                        let (shifted, mask) =
                            if self.int_k(y).is_some() { (x, y) } else { (y, x) };
                        if self.int_k(mask) != Some((32, 3)) {
                            continue;
                        }
                        let Some(&Op::Bin(Bin::LShr, at, by)) = self.op_of(shifted) else {
                            continue;
                        };
                        if self.int_k(by) != Some((32, 2)) {
                            continue;
                        }
                        if let Some((_, offset)) = self.row_aligned_address(at) {
                            dwords.push((i, (offset >> 2) & 3));
                        }
                    }
                    _ => {}
                }
            }
        }
        for (i, dword) in dwords {
            repl[i as usize] = Some(self.i32(dword));
        }
        if repl.iter().all(Option::is_none) {
            return false;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        self.rewrite_values(&repl);
        true
    }

    /// Reassociates `add(other, or/add(base, k))` into `or(add(other, base), k)`
    /// when both `other` and `base` have all low bits covering `k` provably zero.
    pub(super) fn reassociate_aligned_add_or(&mut self) -> bool {
        let mut any_changed = false;
        let num_blocks = self.blocks.len();
        for b in 0..num_blocks {
            if self.blocks[b].body.is_empty() {
                continue;
            }
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len());
            let mut existing_adds: FxMap<(V, V), V> = FxMap::default();
            for id in old_body {
                if let Op::Bin(Bin::Add, a, rhs) = self.insts[id as usize].op
                    && self.int_bits(self.insts[id as usize].ty) == Some(32)
                {
                    let mut matched = None;
                    for (other, cand) in [(a, rhs), (rhs, a)] {
                        if self.int_k(other).is_some() {
                            continue;
                        }
                        if let Some(&Op::Bin(Bin::Or | Bin::Add, x, y)) = self.op_of(cand) {
                            let inner = self
                                .int_k(y)
                                .filter(|&(w, k)| w == 32 && k != 0)
                                .map(|(_, k)| (x, y, k))
                                .or_else(|| {
                                    self.int_k(x)
                                        .filter(|&(w, k)| w == 32 && k != 0)
                                        .map(|(_, k)| (y, x, k))
                                });
                            if let Some((base, kv, k)) = inner
                                && self.int_k(base).is_none()
                            {
                                let m = u64::BITS - k.leading_zeros();
                                if m < 32
                                    && self.low_bits_zero(other, m, 6)
                                    && self.low_bits_zero(base, m, 6)
                                {
                                    matched = Some((other, base, kv));
                                    break;
                                }
                            }
                        }
                    }
                    if let Some((other, base, kv)) = matched {
                        let key = if other <= base {
                            (other, base)
                        } else {
                            (base, other)
                        };
                        let sum_v = if let Some(&existing) = existing_adds.get(&key) {
                            existing
                        } else {
                            let ty = self.insts[id as usize].ty;
                            let sum_id = self.insts.len() as u32;
                            self.insts.push(Inst {
                                ty,
                                op: Op::Bin(Bin::Add, key.0, key.1),
                            });
                            new_body.push(sum_id);
                            let v = V::Inst(sum_id);
                            existing_adds.insert(key, v);
                            v
                        };
                        self.insts[id as usize].op = Op::Bin(Bin::Or, sum_v, kv);
                        any_changed = true;
                        new_body.push(id);
                        continue;
                    }
                    let key = if a <= rhs { (a, rhs) } else { (rhs, a) };
                    existing_adds.entry(key).or_insert(V::Inst(id));
                }
                new_body.push(id);
            }
            self.blocks[b].body = new_body;
        }
        any_changed
    }

}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V};
    use super::super::{Extra, MODULE, WIDE};

    /// `(x << 4) + ((y << 4) | 4)`: `((x << 4) + (y << 4)) | 4` with the port.
    #[test]
    fn a_sum_with_an_aligned_or_keeps_the_or_outside() {
        for (ports, outside) in [(0, false), (WIDE, true)] {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
            let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let b = m.new_block();
            let (zero, one, four) = (m.i32(0), m.i32(1), m.i32(4));
            let x = m.call(b, reads, vec![zero, zero]);
            let y = m.call(b, reads, vec![one, zero]);
            let a = m.bin(b, Bin::Shl, x, four);
            let c = m.bin(b, Bin::Shl, y, four);
            let o = m.bin(b, Bin::Or, c, four);
            let sum = m.bin(b, Bin::Add, a, o);
            let store = m.call(b, writes, vec![zero, sum]);
            m.terminate(b, Term::Ret);
            m.optimise(MODULE, &Extra { passes: ports, ..Extra::default() });
            let V::Inst(s) = store else { unreachable!() };
            let Op::Call(_, args) = &m.insts[s as usize].op else { unreachable!() };
            let V::Inst(r) = args[1] else { panic!("an instruction") };
            assert_eq!(matches!(m.insts[r as usize].op, Op::Bin(Bin::Or, _, k) if k == four), outside);
        }
    }
}
