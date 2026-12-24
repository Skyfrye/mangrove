//! [`super::LIGHT_GATES`]: in a compute program, a group of selects of one condition whose
//! taken side alone reads a costly cone of pure or read-only instructions (no derivatives,
//! wave or quad operations, stores, atomics, barriers or discards, and nothing else reads it)
//! gets the cone moved into a block of its own, run when the condition holds: a branch on the
//! condition where every lane of a wave has the same one (vodka's wave uniformity, on an NVIDIA
//! host), else on `WaveActiveAnyTrue` of it with the selects kept inside, so that a wave
//! with no lane that takes the cone skips it. Up to 16 gates a program, loops' blocks
//! included. Exact: the lanes that took the cone take the same values, the others what the
//! selects gave them. Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt/guarded.rs`
//! (adapted there from nerofrizzy/Whiskey v0.1.1) and its `wave_uniformity`, GPL-3.0; vodka
//! runs it under its `GUARDS` bit, here it has a bit of its own. Not ported: its pixel-stage
//! wave skip (`LARP_PIXEL_WAVE_SKIP`, off there too).

use super::super::{Attr, Bin, Const, FxMap, Inst, Module, Op, Term, TypeDef, V, for_each_operand, successors};
use super::Effect;

/// What [`Module::wave_uniformity`] proved: the values that are one value
/// in every lane of a host wave that computes them together, and where
/// that still holds of the lanes that read them.
pub(super) struct WaveUniform {
    /// By instruction: one value in every lane that runs the instruction
    /// at the same time.
    pub(super) uni: Vec<bool>,
    /// By instruction: its block (`usize::MAX`: in none).
    pub(super) block_of: Vec<usize>,
    /// By block: the loops (indices of `apart`) it is in.
    pub(super) loops_of: Vec<Vec<u32>>,
    /// By loop: its blocks.
    pub(super) loops: Vec<Vec<bool>>,
    /// By loop: its lanes may go round it or leave it apart (a branch in
    /// it is on a condition the lanes do not share).
    pub(super) apart: Vec<bool>,
}

impl WaveUniform {
    /// Whether a value made in block `made` is, in block `read`, the value
    /// each lane there made at the same time: not when `made` is in a loop
    /// that `read` is outside of and that the lanes may go round apart.
    pub(super) fn together(&self, made: usize, read: usize) -> bool {
        made == read
            || made == usize::MAX
            || read == usize::MAX
            || !self.loops_of[made]
                .iter()
                .any(|&l| self.apart[l as usize] && !self.loops[l as usize][read])
    }

    /// Whether `v` is one value in every lane of a wave that reads it in
    /// block `read`.
    pub(super) fn at(&self, v: V, read: usize) -> bool {
        match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(i) => self.uni[i as usize] && self.together(self.block_of[i as usize], read),
        }
    }
}

/// Weighted cost thresholds for hoisting a private dependency cone into a branch.
const UNIFORM_MIN_COST: u32 = 16;
const UNIFORM_MIN_PURE_INSTS: usize = 10;
const WAVE_SKIP_MIN_COST: u32 = 24;
const WAVE_SKIP_MIN_PURE_INSTS: usize = 18;
const MAX_GROUP_SELECTS: usize = 16;
const MAX_SCAN_BACK: usize = 192;
const MAX_GATES_PER_SHADER: usize = 16;
const MAX_BLOCKS_FOR_GATING: usize = 2048;

struct Gate {
    condition: V,
    take_true: bool,
    /// True when `condition` is per-lane and requires `dx.op.waveAnyTrue` + in-arm `Select`.
    dynamic_uniform: bool,
    start: usize,
    end: usize,
    moved: Vec<u32>,
}

#[derive(Clone, Copy)]
struct ConeStats {
    cost: u32,
    tex_ops: u32,
    mem_ops: u32,
    insts: usize,
}

/// `LARP_PIXEL_WAVE_SKIP`: see [`Module::guard_pixel_material_work`].
pub(crate) fn pixel_wave_skip_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_PIXEL_WAVE_SKIP"))
}

impl Module {
    /// [`super::LIGHT_GATES`] for a compute program: vodka's defaults (`LARP_LIGHTING_GATES`,
    /// `LARP_WAVE_FAST_SKIP` and `LARP_LOOP_LIGHTING_GATES` on, wave-uniform branches with
    /// `LARP_WAVE_UNIFORM_OPT` on an NVIDIA host). Returns whether a gate was made.
    pub(crate) fn guard_material_work(&mut self) -> bool {
        self.guard_material_work_with(crate::emit::lower::host_nvidia(), true, true)
    }

    /// The gates of a pixel program (`LARP_PIXEL_WAVE_SKIP`, off by default): only where the
    /// condition is one value in every lane of a host wave (vodka's wave uniformity, on an
    /// NVIDIA host), never `WaveActiveAnyTrue`, which leaves out the helper lanes a quad's
    /// derivatives need. Returns whether a gate was made. Port of skuza-oss/vodka v0.8.1
    /// (da4549a) `guard_material_work`'s pixel branch (its `LARP_PIXEL_WAVE_SKIP`), GPL-3.0. Its
    /// `LARP_WAVE_FAST_SKIP`, on by default there, gives a pixel program nothing: the
    /// `WaveActiveAnyTrue` skip is compute-only and without this opt-in the pixel program is left
    /// out of the gates altogether.
    pub(crate) fn guard_pixel_material_work(&mut self) -> bool {
        self.guard_material_work_with(crate::emit::lower::host_nvidia(), false, true)
    }

    pub(crate) fn guard_material_work_with(
        &mut self,
        allow_uniform: bool,
        allow_wave_skip: bool,
        allow_loops: bool,
    ) -> bool {
        if (!allow_uniform && !allow_wave_skip)
            || self.blocks.is_empty()
            || self.blocks.len() > MAX_BLOCKS_FOR_GATING
        {
            return false;
        }
        let facts = self.wave_uniformity();
        let effects = self.effects();
        let mut uses = vec![0usize; self.insts.len()];
        for block in &self.blocks {
            for &id in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(i) = v {
                        uses[i as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                uses[i as usize] += 1;
            }
        }

        let mut remaining = MAX_GATES_PER_SHADER;
        let orig_blocks = self.blocks.len();
        for b in 0..orig_blocks {
            if remaining == 0 {
                break;
            }
            if (!allow_loops && !facts.loops_of[b].is_empty()) || self.blocks[b].term.is_none() {
                continue;
            }
            let body = &self.blocks[b].body;
            let mut best: Option<(u32, Gate)> = None;
            let mut start = 0;
            while start < body.len() {
                let Op::Select(cond @ V::Inst(_), _, _) = self.insts[body[start] as usize].op else {
                    start += 1;
                    continue;
                };
                let mut end = start + 1;
                while end < body.len()
                    && end - start < MAX_GROUP_SELECTS
                    && matches!(self.insts[body[end] as usize].op, Op::Select(c, ..) if c == cond)
                {
                    end += 1;
                }
                let types_ok = body[start..end].iter().all(|&id| {
                    matches!(
                        self.types[self.insts[id as usize].ty.0 as usize],
                        TypeDef::Int(32) | TypeDef::Int(1) | TypeDef::Float
                    )
                });
                if types_ok {
                    let is_uniform = allow_uniform && facts.at(cond, b);
                    if is_uniform || allow_wave_skip {
                        let dynamic_uniform = !is_uniform;
                        for take_true in [true, false] {
                            if let Some((moved, stats)) = self.private_material_arm(
                                body,
                                start,
                                end,
                                take_true,
                                dynamic_uniform,
                                &uses,
                                &effects,
                            ) {
                                if best.as_ref().is_none_or(|(c, _)| stats.cost > *c) {
                                    best = Some((
                                        stats.cost,
                                        Gate {
                                            condition: cond,
                                            take_true,
                                            dynamic_uniform,
                                            start,
                                            end,
                                            moved,
                                        },
                                    ));
                                }
                            }
                        }
                    }
                }
                start = end;
            }
            if let Some((_, gate)) = best {
                self.split_material_arm(b, gate);
                remaining -= 1;
            }
        }
        remaining < MAX_GATES_PER_SHADER
    }

    /// Returns `(cost, is_tex, is_mem)` if `id` is a side-effect-free,
    /// derivative-free, wave-independent operation safe to move into a
    /// guarded branch arm. Returns `None` for any disallowed operation.
    fn safe_speculative_op(&self, id: u32, effects: &[Effect]) -> Option<(u32, bool, bool)> {
        if matches!(self.class(effects, id), Effect::Writes | Effect::Lanes) {
            return None;
        }
        match &self.insts[id as usize].op {
            Op::Bin(Bin::SDiv | Bin::UDiv | Bin::URem, ..) => Some((2, false, false)),
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..) => {
                Some((1, false, false))
            }
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                if self.material_read(id).is_some()
                    || name.starts_with("dx.op.textureLoad.")
                    || name.starts_with("dx.op.sampleLevel.")
                    || name.starts_with("dx.op.sampleCmpLevelZero.")
                    || name.starts_with("dx.op.textureGather.")
                    || name.starts_with("dx.op.textureGatherCmp.")
                {
                    return Some((10, true, true));
                }
                if name.starts_with("dx.op.rawBufferLoad.") || name.starts_with("dx.op.bufferLoad.")
                {
                    return Some((4, false, true));
                }
                if name.starts_with("dx.op.cbufferLoadLegacy.")
                    || name.starts_with("dx.op.cbufferLoad.")
                {
                    return Some((2, false, true));
                }
                if matches!(
                    name,
                    "dx.op.createHandleFromBinding"
                        | "dx.op.createHandleFromHeap"
                        | "dx.op.annotateHandle"
                        | "dx.op.getDimensions"
                ) {
                    return Some((1, false, false));
                }
                if matches!(
                    name,
                    "dx.op.dot2.f32"
                        | "dx.op.dot3.f32"
                        | "dx.op.dot4.f32"
                        | "dx.op.tertiary.f32"
                ) {
                    return Some((2, false, false));
                }
                if name == "dx.op.unary.f32" {
                    let code = args.first().and_then(|&v| self.int_k(v)).map(|(_, k)| k);
                    // DXIL unary.f32 opcodes 83..=86 are screen-space derivatives
                    // (DerivCoarseX/Y, DerivFineX/Y); never hoist across control flow.
                    if matches!(code, Some(83..=86)) {
                        return None;
                    }
                    let cost = if matches!(code, Some(12..=25)) { 2 } else { 1 };
                    return Some((cost, false, false));
                }
                if matches!(
                    name,
                    "dx.op.binary.f32"
                        | "dx.op.unary.i32"
                        | "dx.op.binary.i32"
                        | "dx.op.tertiary.i32"
                        | "dx.op.unaryBits.i32"
                        | "dx.op.isSpecialFloat.f32"
                        | "dx.op.legacyF16ToF32"
                        | "dx.op.legacyF32ToF16"
                        | "dx.op.makeDouble"
                        | "dx.op.splitDouble"
                ) {
                    return Some((1, false, false));
                }
                None
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn private_material_arm(
        &self,
        body: &[u32],
        start: usize,
        end: usize,
        take_true: bool,
        dynamic_uniform: bool,
        uses: &[usize],
        effects: &[Effect],
    ) -> Option<(Vec<u32>, ConeStats)> {
        let mut needed: FxMap<u32, usize> = FxMap::default();
        for &id in &body[start..end] {
            let Op::Select(_, t, f) = self.insts[id as usize].op else {
                return None;
            };
            // All results become parallel PHIs at the join. A later select in this
            // group cannot consume an earlier result in the same group.
            if [t, f]
                .iter()
                .any(|v| matches!(v, V::Inst(i) if body[start..end].contains(i)))
            {
                return None;
            }
            let chosen = if take_true { t } else { f };
            if let V::Inst(src) = chosen {
                *needed.entry(src).or_default() += 1;
            }
        }
        if needed.is_empty() {
            return None;
        }
        let mut moved = Vec::new();
        let mut cost = 0u32;
        let mut tex_ops = 0u32;
        let mut mem_ops = 0u32;
        for &id in body[..start].iter().rev().take(MAX_SCAN_BACK) {
            let Some((op_cost, is_tex, is_mem)) = self.safe_speculative_op(id, effects) else {
                // Hard fence: never move loads or expressions across stores,
                // barriers, wave ops, derivatives, or unknown calls.
                break;
            };
            // Only move instructions whose EVERY user in the entire function is
            // already inside this private arm (external uses pin the def in `b`).
            if needed.get(&id) != Some(&uses[id as usize]) {
                continue;
            }
            moved.push(id);
            cost = cost.saturating_add(op_cost);
            tex_ops += u32::from(is_tex);
            mem_ops += u32::from(is_mem);
            for_each_operand(&self.insts[id as usize].op, |v| {
                if let V::Inst(src) = v {
                    *needed.entry(src).or_default() += 1;
                }
            });
        }
        let stats = ConeStats {
            cost,
            tex_ops,
            mem_ops,
            insts: moved.len(),
        };
        let worthwhile = if dynamic_uniform {
            stats.cost >= WAVE_SKIP_MIN_COST
                && (stats.tex_ops >= 1
                    || stats.mem_ops >= 3
                    || stats.insts >= WAVE_SKIP_MIN_PURE_INSTS)
        } else {
            stats.cost >= UNIFORM_MIN_COST
                && (stats.mem_ops >= 1 || stats.insts >= UNIFORM_MIN_PURE_INSTS)
        };
        if !worthwhile {
            return None;
        }
        moved.reverse();
        Some((moved, stats))
    }

    fn split_material_arm(&mut self, b: usize, gate: Gate) {
        let arm = self.new_block();
        let join = self.new_block();
        let mut body = std::mem::take(&mut self.blocks[b].body);
        self.blocks[join].body = body.split_off(gate.end);
        let selects = body.split_off(gate.start);
        let mut moving = gate.moved.iter().copied().peekable();
        body.retain(|id| moving.next_if_eq(id).is_none());
        self.blocks[b].body = body;
        self.blocks[arm].body = gate.moved;

        // Retarget outgoing edges of `b` (including self-loops `b -> b`) so PHIs
        // in successors receive incoming edges from `join`.
        let term = self.blocks[b].term.take();
        for &succ in successors(term).iter() {
            for &phi in &self.blocks[succ].phis {
                if let Op::Phi(ref mut incoming) = self.insts[phi as usize].op {
                    for (_, pred) in incoming {
                        if *pred == b {
                            *pred = join;
                        }
                    }
                }
            }
        }
        self.blocks[join].term = term;
        self.blocks[arm].term = Some(Term::Br(join));
        // (a latch whose iteration limit the lowering noted: its branch is the join's now)
        for l in self.limited.iter_mut().filter(|l| **l == b) {
            *l = join;
        }

        if gate.dynamic_uniform {
            // Emit `pred = take_true ? cond : !cond`, `any = waveAnyTrue(pred)`,
            // `CondBr(any, arm, join)`. Inside `arm`, keep exact per-lane
            // `Select(cond, t, f)` so inactive lanes in a mixed wave still
            // produce `bypass` identically.
            let i1_ty = self.int(1);
            let i32_ty = self.int(32);
            let vote_pred = if gate.take_true {
                gate.condition
            } else {
                let true_v = self.bool(true);
                let not_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty: i1_ty,
                    op: Op::Bin(Bin::Xor, gate.condition, true_v),
                });
                self.blocks[b].body.push(not_id);
                V::Inst(not_id)
            };
            let V::Func(f_any) = self.dx_op("waveAnyTrue", Attr::NoUnwind, i1_ty, i32_ty, &[vote_pred]) else {
                unreachable!()
            };
            let op_any = self.i32(113);
            let any_id = self.insts.len() as u32;
            self.insts.push(Inst {
                ty: i1_ty,
                op: Op::Call(f_any, vec![op_any, vote_pred]),
            });
            self.blocks[b].body.push(any_id);
            self.blocks[b].term = Some(Term::CondBr(V::Inst(any_id), arm, join));

            for &id in &selects {
                let ty = self.insts[id as usize].ty;
                let Op::Select(cond, t, f) = self.insts[id as usize].op else {
                    unreachable!()
                };
                let bypass = if gate.take_true { f } else { t };
                let arm_sel_id = self.insts.len() as u32;
                self.insts.push(Inst {
                    ty,
                    op: Op::Select(cond, t, f),
                });
                self.blocks[arm].body.push(arm_sel_id);
                self.insts[id as usize].op = Op::Phi(vec![(V::Inst(arm_sel_id), arm), (bypass, b)]);
            }
        } else {
            let (yes, no) = if gate.take_true { (arm, join) } else { (join, arm) };
            self.blocks[b].term = Some(Term::CondBr(gate.condition, yes, no));
            for &id in &selects {
                let Op::Select(_, t, f) = self.insts[id as usize].op else {
                    unreachable!()
                };
                let (taken, bypass) = if gate.take_true { (t, f) } else { (f, t) };
                self.insts[id as usize].op = Op::Phi(vec![(taken, arm), (bypass, b)]);
            }
        }
        self.blocks[join].phis = selects;
    }
}

impl Module {
    /// Which values are one value in every lane of a host wave that computes them together
    /// (vodka's `wave_uniformity`, strict, without its helper-lane variant).
    pub(super) fn wave_uniformity(&self) -> WaveUniform {
        self.wave_uniformity_impl(false)
    }

    /// [`Self::wave_uniformity`], and with `active_only` (`LARP_WAVE_UNIFORM_OPT`'s pixel
    /// programs) also the select of a helper-lane test that picks the one value a lane that is
    /// no helper has, as vodka's `wave_uniformity_impl(true)`.
    pub(super) fn wave_uniformity_impl(&self, active_only: bool) -> WaveUniform {
        let strict = true;
        let ni = self.insts.len();
        let nb = self.blocks.len();
        let mut uni = vec![false; ni];
        let tree = (!self.blocks.is_empty()).then(|| self.dominator_tree());
        let mut def_block = vec![usize::MAX; ni];
        let mut block_of = vec![usize::MAX; ni];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                block_of[i as usize] = b;
            }
        }
        let mut loops: Vec<Vec<bool>> = Vec::new();
        let mut loops_of: Vec<Vec<u32>> = vec![Vec::new(); nb];
        if strict
            && let Some(tree) = &tree
        {
            let mut work = Vec::new();
            for &h in &tree.order {
                let tails: Vec<usize> = tree.preds[h]
                    .iter()
                    .copied()
                    .filter(|&p| p < nb && Self::dominates(&tree.idom, h, p))
                    .collect();
                if tails.is_empty() {
                    continue;
                }
                let mut inside = vec![false; nb];
                inside[h] = true;
                work.clear();
                for t in tails {
                    if !inside[t] {
                        inside[t] = true;
                        work.push(t);
                    }
                }
                while let Some(b) = work.pop() {
                    for &q in &tree.preds[b] {
                        if q < nb && !inside[q] {
                            inside[q] = true;
                            work.push(q);
                        }
                    }
                }
                for b in (0..nb).filter(|&b| inside[b]) {
                    loops_of[b].push(loops.len() as u32);
                }
                loops.push(inside);
            }
        }
        let mut state = WaveUniform {
            uni: Vec::new(),
            block_of,
            loops_of,
            loops,
            apart: Vec::new(),
        };
        state.apart = vec![false; state.loops.len()];
        let op_uniform = |id: u32, uni: &[bool], state: &WaveUniform| -> bool {
            let here = state.block_of[id as usize];
            let is_u_at = |v: V, read: usize| match v {
                V::Const(_) | V::Global(_) | V::Func(_) => true,
                V::Inst(i) => {
                    uni[i as usize] && (!strict || state.together(state.block_of[i as usize], read))
                }
            };
            let is_u = |v: V| is_u_at(v, here);
            match &self.insts[id as usize].op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) => is_u(*a) && is_u(*b),
                Op::Cast(_, v) | Op::Extract(v, _) => is_u(*v),
                Op::Select(c, t, f) => {
                    (is_u(*t)
                        && is_u(*f)
                        && (is_u(*c) || self.wave_rlf_arg(*t) == Some(*f) || self.wave_rlf_arg(*f) == Some(*t)))
                        || (active_only
                            && ((self.is_helper_lane(*c) && is_u(*f))
                                || (self.bool_not(*c).is_some_and(|nc| self.is_helper_lane(nc)) && is_u(*t))))
                }
                Op::Phi(incoming) => {
                    let Some(ref tree) = tree else {
                        return false;
                    };
                    let b = def_block[id as usize];
                    if b == usize::MAX || b == 0 || tree.idom[b] == usize::MAX {
                        return false;
                    }
                    if !incoming
                        .iter()
                        .all(|&(v, from)| is_u_at(v, if from < nb { from } else { here }))
                    {
                        return false;
                    }
                    let n_blocks = self.blocks.len();
                    let mut visited = vec![false; n_blocks];
                    let mut can_escape = vec![false; n_blocks];
                    let mut region = Vec::new();
                    let mut stack = Vec::new();
                    for &(_, pred) in incoming {
                        if pred >= n_blocks || tree.idom[pred] == usize::MAX {
                            return false;
                        }
                        let stop = if Self::dominates(&tree.idom, b, pred) {
                            b
                        } else {
                            tree.idom[b]
                        };
                        for &u in &region {
                            visited[u] = false;
                            can_escape[u] = false;
                        }
                        region.clear();
                        stack.clear();
                        stack.push(pred);
                        visited[pred] = true;
                        region.push(pred);
                        while let Some(x) = stack.pop() {
                            if x == stop {
                                continue;
                            }
                            if x == 0 {
                                return false;
                            }
                            for &p in &tree.preds[x] {
                                if !visited[p] {
                                    visited[p] = true;
                                    region.push(p);
                                    stack.push(p);
                                }
                            }
                        }
                        let mut changed_esc = true;
                        while changed_esc {
                            changed_esc = false;
                            for &u in &region {
                                if u == pred || u == stop || can_escape[u] {
                                    continue;
                                }
                                let escapes = successors(self.blocks[u].term).iter().any(|&s| {
                                    !visited[s]
                                        || (stop == b && s == stop)
                                        || (s != pred && s != stop && can_escape[s])
                                });
                                if escapes {
                                    can_escape[u] = true;
                                    changed_esc = true;
                                }
                            }
                        }
                        for &x in &region {
                            let Some(Term::CondBr(c, t, f)) = self.blocks[x].term else {
                                continue;
                            };
                            if is_u_at(c, x) {
                                continue;
                            }
                            if x == pred || x == stop {
                                return false;
                            }
                            if !visited[t]
                                || !visited[f]
                                || (stop == b && (t == stop || f == stop))
                                || can_escape[t]
                                || can_escape[f]
                            {
                                return false;
                            }
                        }
                    }
                    true
                }
                Op::Call(f, args) => {
                    let Some(func) = self.funcs.get(*f as usize) else {
                        return false;
                    };
                    let name = func.name.as_str();
                    let short = name.strip_prefix("dx.op.").unwrap_or(name);
                    if short.starts_with("groupId.")
                        || short.starts_with("waveReadLaneFirst.")
                        || short.starts_with("waveActiveAllEqual.")
                        || short.starts_with("waveActiveOp.")
                        || short.starts_with("waveActiveBit.")
                        || short == "waveAnyTrue"
                        || short == "waveAllTrue"
                        || short == "waveActiveBallot"
                        || short == "createHandleFromBinding"
                    {
                        true
                    } else if short.starts_with("cbufferLoadLegacy.") {
                        args.get(1).is_some_and(|&h| is_u(h))
                            && args.get(2).is_some_and(|&row| is_u(row))
                    } else if short == "createHandleFromHeap" {
                        args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0)))
                            || args.get(1).is_some_and(|&idx| is_u(idx))
                    } else if short == "annotateHandle" {
                        args.get(1).is_some_and(|&h| is_u(h))
                    } else if short.starts_with("waveReadLaneAt.") {
                        args.get(2).is_some_and(|&lane| is_u(lane))
                    } else if short.starts_with("rawBufferLoad.") {
                        self.raw_srv_load(id).is_some()
                            && args.get(1).is_some_and(|&h| is_u(h))
                            && args.get(2).is_some_and(|&idx| is_u(idx))
                            && args.get(3).is_none_or(|&off| {
                                matches!(
                                    off,
                                    V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef)
                                ) || is_u(off)
                            })
                    } else if short.starts_with("unary.")
                        || short.starts_with("unaryBits.")
                        || short.starts_with("binary.")
                        || short.starts_with("tertiary.")
                        || short.starts_with("isSpecialFloat.")
                        || short.starts_with("dot")
                    {
                        args.iter().skip(1).all(|&a| is_u(a))
                    } else if strict && (short == "waveGetLaneCount" || short == "waveAllBitCount")
                    {
                        true
                    } else if strict
                        && (short.starts_with("quaternary.")
                            || short.starts_with("legacyF16ToF32")
                            || short.starts_with("legacyF32ToF16")
                            || short == "getDimensions")
                    {
                        args.iter().skip(1).all(|&a| is_u(a))
                    } else {
                        false
                    }
                }
                _ => false,
            }
        };
        for id in 0..self.insts.len() as u32 {
            if state.block_of[id as usize] == usize::MAX {
                continue;
            }
            if matches!(
                self.insts[id as usize].op,
                Op::Bin(..)
                    | Op::Cmp(..)
                    | Op::Cast(..)
                    | Op::Extract(..)
                    | Op::Select(..)
                    | Op::Phi(..)
                    | Op::Call(..)
            ) {
                uni[id as usize] = true;
            }
        }
        loop {
            let mut changed = false;
            for (b, blk) in self.blocks.iter().enumerate() {
                if state.loops_of[b].is_empty() {
                    continue;
                }
                let Some(Term::CondBr(c, _, _)) = blk.term else {
                    continue;
                };
                let shared = match c {
                    V::Inst(i) => {
                        uni[i as usize] && state.together(state.block_of[i as usize], b)
                    }
                    _ => true,
                };
                if !shared {
                    for &l in &state.loops_of[b] {
                        if !state.apart[l as usize] {
                            state.apart[l as usize] = true;
                            changed = true;
                        }
                    }
                }
            }
            for id in 0..self.insts.len() as u32 {
                if uni[id as usize] && !op_uniform(id, &uni, &state) {
                    uni[id as usize] = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        state.uni = uni;
        state
    }

    /// Whether `v` is `dx.op.isHelperLane` (opcode 221).
    pub(super) fn is_helper_lane(&self, v: V) -> bool {
        self.call_args(v, "dx.op.isHelperLane.i1")
            .is_some_and(|a| a.first().and_then(|&op| self.int_value(op)) == Some(221))
    }

    pub(super) fn wave_rlf_arg(&self, v: V) -> Option<V> {
        let V::Inst(id) = v else { return None };
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        if self.funcs[*f as usize]
            .name
            .starts_with("dx.op.waveReadLaneFirst.")
            && args
                .first()
                .is_some_and(|&op| self.int_k(op) == Some((32, 118)))
        {
            args.get(1).copied()
        } else {
            None
        }
    }

    // Exact SRV reads only. Explicit LOD/texel addressing does not depend
    // on derivatives or wave membership.
    pub(super) fn material_read(&self, id: u32) -> Option<(u32, &[V])> {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        let op = self.funcs[*f as usize]
            .name
            .strip_prefix("dx.op.")?
            .split('.')
            .next()?;
        if !matches!(
            op,
            "textureLoad" | "sampleLevel" | "sampleCmpLevelZero" | "bufferLoad"
        ) {
            return None;
        }
        let [_, _, V::Const(props)] = self.call_args(*args.get(1)?, "dx.op.annotateHandle")? else {
            return None;
        };
        let Const::Aggregate(words) = &self.consts[*props as usize].1 else {
            return None;
        };
        // Exclude UAV/ROV/coherent properties, raw and structured buffers.
        matches!(self.int_k(V::Const(*words.first()?)), Some((32, 1..=7 | 9 | 10)))
            .then_some((*f, args))
    }

}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V, pred};

    /// `main`: `cond` of the lane index, a cone of `n` fused multiply-adds of a read `x`, and
    /// `select(cond, cone, 0)` (`cone_taken`; else the other way round) stored; `fence`: a store
    /// between the cone and the select. The module, the entry and `cond`.
    fn kit(n: usize, cone_taken: bool, fence: bool) -> (Module, usize, V) {
        let mut m = Module::default();
        let (i32t, f32t, void) = (m.int(32), m.float(), m.void());
        let lty = m.func_ty(f32t, vec![i32t, i32t]);
        let reads = m.function("dx.op.bufferLoad.f32", lty, Some(Attr::ReadOnly), false);
        let sty = m.func_ty(void, vec![i32t, i32t, f32t]);
        let writes = m.function("dx.op.bufferStore.f32", sty, Some(Attr::NoUnwind), false);
        let ity = m.func_ty(i32t, vec![i32t]);
        let lane_f = m.function("dx.op.waveGetLaneIndex", ity, Some(Attr::ReadNone), false);
        let fty = m.func_ty(f32t, vec![i32t, f32t, f32t, f32t]);
        let fma = m.function("dx.op.tertiary.f32", fty, Some(Attr::ReadNone), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let (zero, one) = (m.i32(0), m.i32(1));
        let code = m.i32(111);
        let lane = m.call(b, lane_f, vec![code]);
        let cond = m.cmp(b, pred::NE, lane, zero);
        let x = m.call(b, reads, vec![zero, zero]);
        let (onef, zerof, code) = (m.f32(1f32.to_bits()), m.f32(0), m.i32(46));
        let mut acc = x;
        for _ in 0..n {
            acc = m.call(b, fma, vec![code, acc, x, onef]);
        }
        if fence {
            m.call(b, writes, vec![one, zero, onef]);
        }
        let sel = if cone_taken { m.select(b, cond, acc, zerof) } else { m.select(b, cond, zerof, acc) };
        m.call(b, writes, vec![zero, zero, sel]);
        m.terminate(b, Term::Ret);
        (m, b, cond)
    }

    #[test]
    fn a_costly_cone_one_side_of_a_select_takes_goes_behind_a_wave_vote() {
        for cone_taken in [true, false] {
            let (mut m, b, cond) = kit(18, cone_taken, false);
            let before = m.blocks.len();
            assert!(m.guard_material_work_with(false, true, true));
            assert_eq!(m.blocks.len(), before + 2, "the cone's block and the join");
            let votes = m.blocks[b]
                .body
                .iter()
                .filter(|&&i| m.call_args(V::Inst(i), "dx.op.waveAnyTrue").is_some())
                .count();
            assert_eq!(votes, 1);
            let negated = m.blocks[b]
                .body
                .iter()
                .any(|&i| matches!(m.insts[i as usize].op, Op::Bin(Bin::Xor, c, _) if c == cond));
            assert_eq!(negated, !cone_taken, "the vote is of the side that takes the cone");
            let (arm, join) = (before, before + 1);
            let kept = m.blocks[arm]
                .body
                .iter()
                .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(c, ..) if c == cond))
                .count();
            assert_eq!(kept, 1, "the select stays inside, for waves of both");
            assert_eq!(m.blocks[join].phis.len(), 1);
        }
    }

    #[test]
    fn a_store_between_or_a_cheap_cone_leaves_the_program_as_it_was() {
        for (n, fence) in [(18, true), (4, false)] {
            let (mut m, _, _) = kit(n, true, fence);
            let before = m.blocks.len();
            assert!(!m.guard_material_work_with(false, true, true));
            assert_eq!(m.blocks.len(), before);
        }
    }
}
