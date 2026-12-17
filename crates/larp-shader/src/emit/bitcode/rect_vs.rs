//! Zero-GS rectangle-list expansion inside a vertex shader's bitcode module
//! (`LARP_ZERO_GS_RECT=1`, called by `super::super::rect::Shader::end_rect_vs`).
//!
//! Wraps a `SV_VertexID`-only vertex shader body in a 1-or-3 iteration loop over the
//! three console rectangle corners `3 * rect + 0..3`:
//! - `slot = host_vid % 6` in `0..3` runs 1 iteration (`c = slot`, Triangle 0: `v0, v1, v2`).
//! - `slot` in `3..6` runs 3 iterations (`c = 0..3`), detects the 90-degree corner and
//!   computes the fourth corner `a + b - corner` (matching `rect_list_gs`), and emits
//!   Triangle 1 with matching winding (`(v2, v1, v3)` / `(v0, v2, v3)` / `(v1, v0, v3)`,
//!   or degenerate `(v0, v0, v0)` when the 3 vertices are culled or not a rectangle).

use std::collections::{BTreeMap, HashSet};

use super::{Attr, Bin, Module, Op, Term, Ty, V, for_each_operand, map_operands, pred};

/// Emits a `dx.op.<name>` call in `block` (same pattern as `vertex_form::dx`).
fn dx(m: &mut Module, block: usize, name: &str, attr: Attr, ret: Ty, opcode: u32, args: &[V]) -> V {
    let i32t = m.int(32);
    let f = m.dx_op(name, attr, ret, i32t, args);
    let mut all = Vec::with_capacity(args.len() + 1);
    all.push(m.i32(opcode));
    all.extend_from_slice(args);
    m.call(block, f, all)
}

impl Module {
    /// Rewrites `self` in place for zero-GS rectangle-list expansion.
    ///
    /// - `vid_input`: input signature ID of `SV_VertexID`
    /// - `pos_out`: output signature ID of the 4-component float `SV_Position`
    /// - `out_cols`: column count of each output signature element (all float32)
    pub(crate) fn expand_rect_vs(
        &mut self,
        vid_input: u32,
        pos_out: u32,
        out_cols: &[u8],
    ) -> Result<(), &'static str> {
        let orig_blocks = self.blocks.len();
        let mut vid_loads: Vec<u32> = Vec::new();
        let mut wave_firsts: Vec<(u32, V)> = Vec::new();
        let mut exits: Vec<usize> = Vec::new();
        let mut exit_stores: BTreeMap<usize, BTreeMap<(u32, u8), V>> = BTreeMap::new();
        let mut store_insts: HashSet<u32> = HashSet::new();

        for b in 0..orig_blocks {
            let is_ret = matches!(self.blocks[b].term, Some(Term::Ret));
            if is_ret {
                exits.push(b);
            }
            for &inst_id in &self.blocks[b].body {
                match &self.insts[inst_id as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {
                        return Err("zero-gs rect vertex shader writes memory");
                    }
                    Op::Call(f, args) => {
                        let name = self.funcs.get(*f as usize).map_or("", |f| f.name.as_str());
                        if let Some(op) = name.strip_prefix("dx.op.") {
                            let base = op.split('.').next().unwrap_or(op);
                            match base {
                                "bufferStore" | "rawBufferStore" | "textureStore" | "textureStoreSample"
                                | "bufferUpdateCounter" | "atomicBinOp" | "atomicCompareExchange"
                                | "writeSamplerFeedback" | "writeSamplerFeedbackBias"
                                | "writeSamplerFeedbackLevel" | "writeSamplerFeedbackGrad" => {
                                    return Err("zero-gs rect vertex shader writes memory");
                                }
                                "barrierByMemoryType" | "barrierByMemoryHandle" | "barrierByNodeRecordHandle" => {
                                    return Err("zero-gs rect vertex shader has a barrier");
                                }
                                "waveReadLaneFirst" => {
                                    if let Some(&arg) = args.get(1) {
                                        wave_firsts.push((inst_id, arg));
                                    } else {
                                        return Err("zero-gs rect vertex shader has malformed waveReadLaneFirst");
                                    }
                                }
                                _ if base.starts_with("wave") || base.starts_with("quad") || base == "isHelperLane" => {
                                    return Err("zero-gs rect vertex shader uses unsupported wave/quad ops");
                                }
                                "loadInput" => {
                                    if args.get(1).and_then(|&v| self.int_value(v)) == Some(i64::from(vid_input)) {
                                        vid_loads.push(inst_id);
                                    }
                                }
                                "storeOutput" => {
                                    if !is_ret {
                                        return Err("zero-gs rect vertex shader stores output outside exit block");
                                    }
                                    let Some(out_id) = args
                                        .get(1)
                                        .and_then(|&v| self.int_value(v))
                                        .and_then(|v| u32::try_from(v).ok())
                                    else {
                                        return Err("zero-gs rect vertex shader has dynamic output id");
                                    };
                                    let Some(row) = args.get(2).and_then(|&v| self.int_value(v)) else {
                                        return Err("zero-gs rect vertex shader has dynamic output row");
                                    };
                                    let Some(col) = args
                                        .get(3)
                                        .and_then(|&v| self.int_value(v))
                                        .and_then(|v| u8::try_from(v).ok())
                                    else {
                                        return Err("zero-gs rect vertex shader has dynamic output col");
                                    };
                                    let Some(&val) = args.get(4) else {
                                        return Err("zero-gs rect vertex shader has malformed storeOutput");
                                    };
                                    if row != 0
                                        || (out_id as usize) >= out_cols.len()
                                        || col >= out_cols[out_id as usize]
                                    {
                                        return Err("zero-gs rect vertex shader has out-of-range storeOutput");
                                    }
                                    exit_stores.entry(b).or_default().insert((out_id, col), val);
                                    store_insts.insert(inst_id);
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if vid_loads.is_empty() || exits.is_empty() {
            return Err("zero-gs rect vertex shader lacks SV_VertexID load or return");
        }

        // Verify no `waveReadLaneFirst` operand depends on `SV_VertexID`.
        if !wave_firsts.is_empty() {
            let mut tainted: HashSet<u32> = vid_loads.iter().copied().collect();
            loop {
                let mut changed = false;
                for (i, inst) in self.insts.iter().enumerate() {
                    let id = i as u32;
                    if tainted.contains(&id) {
                        continue;
                    }
                    let mut hit = false;
                    for_each_operand(&inst.op, |v| {
                        if let V::Inst(x) = v
                            && tainted.contains(&x)
                        {
                            hit = true;
                        }
                    });
                    if hit {
                        tainted.insert(id);
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            for &(_, arg) in &wave_firsts {
                if let V::Inst(x) = arg
                    && tainted.contains(&x)
                {
                    return Err("zero-gs rect vertex shader waveReadLaneFirst depends on SV_VertexID");
                }
            }
        }

        // Gather every output scalar `(out_id, col)` stored across exit blocks; require all 4
        // SV_Position components.
        let mut slot_set: BTreeMap<(u32, u8), usize> = BTreeMap::new();
        for stores in exit_stores.values() {
            for &key in stores.keys() {
                slot_set.entry(key).or_insert(0);
            }
        }
        for col in 0..4u8 {
            if !slot_set.contains_key(&(pos_out, col)) {
                return Err("zero-gs rect vertex shader does not store all four SV_Position components");
            }
        }
        let slots: Vec<(u32, u8)> = slot_set.keys().copied().collect();
        for (idx, &k) in slots.iter().enumerate() {
            slot_set.insert(k, idx);
        }
        let pos_x_idx = slot_set[&(pos_out, 0)];
        let pos_y_idx = slot_set[&(pos_out, 1)];
        let pos_w_idx = slot_set[&(pos_out, 3)];

        // Create wrapper blocks and move the new entry (`pre`) into block 0.
        let pre_slot = self.new_block();
        let loop_hdr = self.new_block();
        let iter_done = self.new_block();
        let finish = self.new_block();
        self.blocks.swap(0, pre_slot);
        let pre = 0usize;
        let orig_entry = pre_slot;
        let remap_blk = |b: usize| if b == 0 { orig_entry } else { b };

        let orig_block_ids: Vec<usize> = (1..orig_blocks).chain(std::iter::once(orig_entry)).collect();
        for &b in &orig_block_ids {
            let phis = self.blocks[b].phis.clone();
            for p in phis {
                if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                    for (_, from) in inc.iter_mut() {
                        *from = remap_blk(*from);
                    }
                }
            }
            if let Some(term) = self.blocks[b].term {
                self.blocks[b].term = Some(match term {
                    Term::Br(t) => Term::Br(remap_blk(t)),
                    Term::CondBr(cond, t, f) => Term::CondBr(cond, remap_blk(t), remap_blk(f)),
                    Term::Ret => Term::Ret,
                });
            }
        }
        for b in &mut self.limited {
            *b = remap_blk(*b);
        }
        let exits: Vec<usize> = exits.into_iter().map(remap_blk).collect();
        let exit_stores: BTreeMap<usize, BTreeMap<(u32, u8), V>> =
            exit_stores.into_iter().map(|(b, s)| (remap_blk(b), s)).collect();

        let void = self.void();
        let i32t = self.int(32);
        let f32t = self.float();

        // `pre` (block 0): compute rect, slot, base, fast (slot < 3), init_c, end_c.
        let load_args = [self.i32(vid_input), self.i32(0), self.i8(0), self.undef(i32t)];
        let host_vid = dx(self, pre, "loadInput.i32", Attr::ReadNone, i32t, 4, &load_args);
        let six = self.i32(6);
        let three = self.i32(3);
        let zero_i = self.i32(0);
        let one_i = self.i32(1);
        let two_i = self.i32(2);
        let rect = self.bin(pre, Bin::UDiv, host_vid, six);
        let slot = self.bin(pre, Bin::URem, host_vid, six);
        let base = self.bin(pre, Bin::Mul, rect, three);
        let fast = self.cmp(pre, pred::IULT, slot, three);
        let slot_plus_1 = self.bin(pre, Bin::Add, slot, one_i);
        let init_c = self.select(pre, fast, slot, zero_i);
        let end_c = self.select(pre, fast, slot_plus_1, three);
        self.terminate(pre, Term::Br(loop_hdr));

        // `loop_hdr`: induction variable `c`, saved corners `saved[k][0..3]`, and `cur_vid = base + c`.
        let c = self.phi(loop_hdr, i32t);
        let mut saved: Vec<[V; 3]> = Vec::with_capacity(slots.len());
        for _ in 0..slots.len() {
            saved.push([
                self.phi(loop_hdr, f32t),
                self.phi(loop_hdr, f32t),
                self.phi(loop_hdr, f32t),
            ]);
        }
        let cur_vid = self.bin(loop_hdr, Bin::Add, base, c);
        self.terminate(loop_hdr, Term::Br(orig_entry));

        // Patch original blocks: replace every `SV_VertexID` load with `cur_vid`, drop `storeOutput`,
        // and redirect `Term::Ret` to `iter_done`.
        let vid_set: HashSet<u32> = vid_loads.iter().copied().collect();
        for &b in &orig_block_ids {
            let all_insts: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for inst_id in all_insts {
                map_operands(&mut self.insts[inst_id as usize].op, |v| {
                    if let V::Inst(x) = *v
                        && vid_set.contains(&x)
                    {
                        *v = cur_vid;
                    }
                });
            }
            if let Some(Term::CondBr(cond, t, f)) = self.blocks[b].term
                && let V::Inst(x) = cond
                && vid_set.contains(&x)
            {
                self.blocks[b].term = Some(Term::CondBr(cur_vid, t, f));
            }
            self.blocks[b]
                .body
                .retain(|i| !vid_set.contains(i) && !store_insts.contains(i));
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                self.blocks[b].term = Some(Term::Br(iter_done));
            }
        }

        // `iter_done`: merge exit values, stash into `saved[k][c]`, increment `c`, loop while `< end_c`.
        let zero_f = self.f32(0);
        let mut iter_vals: Vec<V> = Vec::with_capacity(slots.len());
        for &key in &slots {
            let v = if exits.len() == 1 {
                let raw = exit_stores
                    .get(&exits[0])
                    .and_then(|m| m.get(&key).copied())
                    .unwrap_or(zero_f);
                match raw {
                    V::Inst(x) if vid_set.contains(&x) => cur_vid,
                    other => other,
                }
            } else {
                let p = self.phi(iter_done, f32t);
                let inc: Vec<(V, usize)> = exits
                    .iter()
                    .map(|&eb| {
                        let raw = exit_stores
                            .get(&eb)
                            .and_then(|m| m.get(&key).copied())
                            .unwrap_or(zero_f);
                        let fixed = match raw {
                            V::Inst(x) if vid_set.contains(&x) => cur_vid,
                            other => other,
                        };
                        (fixed, eb)
                    })
                    .collect();
                self.set_phi(p, inc);
                p
            };
            iter_vals.push(v);
        }
        let is0 = self.cmp(iter_done, pred::EQ, c, zero_i);
        let is1 = self.cmp(iter_done, pred::EQ, c, one_i);
        let is2 = self.cmp(iter_done, pred::EQ, c, two_i);
        let mut next_saved: Vec<[V; 3]> = Vec::with_capacity(slots.len());
        for k in 0..slots.len() {
            let n0 = self.select(iter_done, is0, iter_vals[k], saved[k][0]);
            let n1 = self.select(iter_done, is1, iter_vals[k], saved[k][1]);
            let n2 = self.select(iter_done, is2, iter_vals[k], saved[k][2]);
            next_saved.push([n0, n1, n2]);
        }
        let c_next = self.bin(iter_done, Bin::Add, c, one_i);
        let more = self.cmp(iter_done, pred::IULT, c_next, end_c);
        self.set_phi(c, vec![(init_c, pre), (c_next, iter_done)]);
        for k in 0..slots.len() {
            for j in 0..3 {
                self.set_phi(saved[k][j], vec![(zero_f, pre), (next_saved[k][j], iter_done)]);
            }
        }
        self.terminate(iter_done, Term::CondBr(more, loop_hdr, finish));

        // `finish`: compute rectangle corner & fourth vertex (matching `rect_list_gs`),
        // select fast-path Triangle 0 (`slot < 3`) or Triangle 1 (`slot >= 3`), and store outputs.
        let x = next_saved[pos_x_idx];
        let y = next_saved[pos_y_idx];
        let w = next_saved[pos_w_idx];
        let true_b = self.bool(true);
        let mut plain = self.cmp(finish, pred::OGT, w[0], zero_f);
        for &other in &w[1..] {
            let one_w = self.cmp(finish, pred::OEQ, other, w[0]);
            plain = self.bin(finish, Bin::And, plain, one_w);
        }
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            let sx = self.cmp(finish, pred::OEQ, x[i], x[j]);
            let sy = self.cmp(finish, pred::OEQ, y[i], y[j]);
            let together = self.bin(finish, Bin::And, sx, sy);
            let apart = self.bin(finish, Bin::Xor, together, true_b);
            plain = self.bin(finish, Bin::And, plain, apart);
        }
        let mut corner: [V; 3] = [plain; 3];
        for i in 0..3 {
            let (a, b_idx) = ((i + 1) % 3, (i + 2) % 3);
            let xa = self.cmp(finish, pred::OEQ, x[i], x[a]);
            let yb = self.cmp(finish, pred::OEQ, y[i], y[b_idx]);
            let xb = self.cmp(finish, pred::OEQ, x[i], x[b_idx]);
            let ya = self.cmp(finish, pred::OEQ, y[i], y[a]);
            let one = self.bin(finish, Bin::And, xa, yb);
            let other = self.bin(finish, Bin::And, xb, ya);
            let shares = self.bin(finish, Bin::Or, one, other);
            let mut here = self.bin(finish, Bin::And, shares, plain);
            for prev in corner.iter().take(i) {
                let earlier = self.bin(finish, Bin::Xor, *prev, true_b);
                here = self.bin(finish, Bin::And, here, earlier);
            }
            corner[i] = here;
        }
        let c01 = self.bin(finish, Bin::Or, corner[0], corner[1]);
        let any_corner = self.bin(finish, Bin::Or, c01, corner[2]);
        let is_slot3 = self.cmp(finish, pred::EQ, slot, three);
        let four_i = self.i32(4);
        let is_slot4 = self.cmp(finish, pred::EQ, slot, four_i);

        for (k, &(out_id, col)) in slots.iter().enumerate() {
            let [p0, p1, p2] = next_saved[k];
            let mut fourth = p0;
            for (ci, (a, b_v, at)) in [(p1, p2, p0), (p2, p0, p1), (p0, p1, p2)].into_iter().enumerate() {
                let sum = self.bin(finish, Bin::Add, a, b_v);
                let opposite = self.bin(finish, Bin::Sub, sum, at);
                fourth = self.select(finish, corner[ci], opposite, fourth);
            }
            // Triangle 1 (matching Triangle 0 `(v0, v1, v2)` winding):
            //   corner 0 -> (v2, v1, v3)
            //   corner 1 -> (v0, v2, v3)
            //   corner 2 -> (v1, v0, v3)
            //   none     -> (v0, v0, v0) (degenerate, 0 pixels)
            let s3_c2 = self.select(finish, corner[2], p1, p0);
            let s3_c1 = self.select(finish, corner[1], p0, s3_c2);
            let tri1_3 = self.select(finish, corner[0], p2, s3_c1);

            let s4_c2 = self.select(finish, corner[2], p0, p0);
            let s4_c1 = self.select(finish, corner[1], p2, s4_c2);
            let tri1_4 = self.select(finish, corner[0], p1, s4_c1);

            let tri1_5 = self.select(finish, any_corner, fourth, p0);

            let tri1_45 = self.select(finish, is_slot4, tri1_4, tri1_5);
            let tri1 = self.select(finish, is_slot3, tri1_3, tri1_45);
            let final_v = self.select(finish, fast, iter_vals[k], tri1);

            let args = [self.i32(out_id), self.i32(0), self.i8(col), final_v];
            dx(self, finish, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
        }
        self.terminate(finish, Term::Ret);

        #[cfg(debug_assertions)]
        if let Err(e) = self.check_blocks() {
            panic!("expand_rect_vs left a broken module: {e}");
        }
        Ok(())
    }
}
