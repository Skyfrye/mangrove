//! [`super::IDIOMS`]: what the lowering spells out in several instructions, as the one native
//! operation, in the merging's walk: a shift and mask (or two shifts) as a bitfield extract,
//! a count of bits of a mask of the low `n` bits as `n`, two clamped half-wave lane counts
//! as one `UMin`, a lane read of a value every lane has as that value, a read of the first
//! lane that has one as `WaveReadLaneFirst`, a read of a lane of the quad as a quad read or
//! operation, a Wave32 ballot tested against zero as `WaveActiveAnyTrue` /
//! `WaveActiveAllTrue`, wave votes of constants as constants. After the rounds, `i32`
//! joins and selects only of float bits, read only as floats, become `f32` ones. Exact.
//! Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs` (`fold_idiom`,
//! `uniform_inst`, `retype_float_joins` and what they ask), GPL-3.0; vodka's lowering parts
//! of its `IDIOMS` (whole-quad blocks for its quad derivative folds, the native float class
//! test) are not ported.

use super::super::{Attr, Bin, Cast, Const, MdDef, Module, Op, Ty, V, for_each_operand, pred};
use super::mask;
use crate::emit::lower::host_uses_wave32;

/// A lane read's lane as a quad's: a fixed lane of it, or one of the quad operations
/// (0 across x, 1 across y, 2 the diagonal).
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuadLanePat {
    Lane(u32),
    Across(u8),
}

impl Module {
    /// A call of `dx.op.<name>` (declared with `attr`) of opcode `code` and `args`.
    pub(super) fn dx_call(&mut self, name: &str, attr: Attr, ret: Ty, code: u32, args: &[V]) -> Op {
        let i32t = self.int(32);
        let V::Func(f) = self.dx_op(name, attr, ret, i32t, args) else { unreachable!() };
        let mut all = Vec::with_capacity(args.len() + 1);
        all.push(self.i32(code));
        all.extend_from_slice(args);
        Op::Call(f, all)
    }

    fn match_mbcnt_clamped_32(&self, v: V) -> Option<V> {
        let V::Inst(idx) = v else {
            return None;
        };
        match &self.insts[idx as usize].op {
            Op::Select(cond, t, f) => {
                let V::Inst(ci) = *cond else { return None };
                let Op::Cmp(p, x, k) = self.insts[ci as usize].op else {
                    return None;
                };
                if self.int_k(k) != Some((32, 32)) {
                    return None;
                }
                match p {
                    pred::IUGE if self.int_k(*t) == Some((32, 32)) && *f == x => Some(x),
                    pred::IULT if self.int_k(*f) == Some((32, 32)) && *t == x => Some(x),
                    _ => None,
                }
            }
            Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.binary.i32" => {
                let [op_v, a, b] = args.as_slice() else {
                    return None;
                };
                if self.int_k(*op_v) != Some((32, 40)) {
                    return None;
                }
                if self.int_k(*b) == Some((32, 32)) {
                    Some(*a)
                } else if self.int_k(*a) == Some((32, 32)) {
                    Some(*b)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn low_ones_width(&self, v: V) -> Option<V> {
        let &Op::Bin(Bin::Sub, shifted, one) = self.op_of(v)? else {
            return None;
        };
        let &Op::Bin(Bin::Shl, base, n) = self.op_of(shifted)? else {
            return None;
        };
        (self.int_k(one) == Some((32, 1)) && base == one).then_some(n)
    }

    /// The comparison of an unsigned value against 32, with the true side
    /// taken at 32 and above.
    fn at_least_32(&self, test: V) -> Option<V> {
        match *self.op_of(test)? {
            Op::Cmp(pred::IUGE, x, n) | Op::Cmp(pred::IULE, n, x)
                if self.int_k(n) == Some((32, 32)) =>
            {
                Some(x)
            }
            Op::Cmp(pred::IUGT, x, n) | Op::Cmp(pred::IULT, n, x)
                if self.int_k(n) == Some((32, 31)) =>
            {
                Some(x)
            }
            _ => None,
        }
    }

    fn countbits_clamp(&self, bits: V) -> Option<V> {
        let &Op::Select(test, full, partial) = self.op_of(bits)? else {
            return None;
        };
        let x = self.at_least_32(test)?;
        let n = self.low_ones_width(partial)?;
        if self.int_k(full) != Some((32, u32::MAX.into())) {
            return None;
        }
        if self.and_mask(n, 31) == Some(x) || (n == x && self.unsigned_max(x, 32, 6) <= 31) {
            return Some(x);
        }
        // Reuse may have narrowed (x & 63) & 31 to x & 31.
        let base = self.and_mask(x, 63)?;
        (self.and_mask(n, 31) == Some(base)).then_some(x)
    }

    fn lane_count_pair(&self, a: V, b: V) -> Option<V> {
        for (low, high) in [(a, b), (b, a)] {
            let candidate = |low, high| {
                let y = self.match_mbcnt_clamped_32(high)?;
                let &Op::Select(test, zero, sub) = self.op_of(y)? else {
                    return None;
                };
                let &Op::Bin(Bin::Sub, x, n) = self.op_of(sub)? else {
                    return None;
                };
                let clamped = self.match_mbcnt_clamped_32(low) == Some(x);
                if !clamped && !(low == x && self.unsigned_max(x, 32, 6) <= 32) {
                    return None;
                }
                let low_half = match *self.op_of(test)? {
                    Op::Cmp(pred::IULT, v, k) | Op::Cmp(pred::IUGT, k, v) => {
                        v == x && self.int_k(k) == Some((32, 32))
                    }
                    Op::Cmp(pred::IULE, v, k) | Op::Cmp(pred::IUGE, k, v) => {
                        v == x && self.int_k(k) == Some((32, 31))
                    }
                    _ => false,
                };
                (low_half && self.int_k(n) == Some((32, 32)) && self.int_k(zero) == Some((32, 0)))
                    .then_some(x)
            };
            if let Some(x) = candidate(low, high) {
                return Some(x);
            }
        }
        None
    }

    fn replace_with_umin(&mut self, i: u32, x: V, limit: u32, changed: &mut bool) -> Option<V> {
        if self.unsigned_max(x, 32, 8) <= u64::from(limit) {
            return Some(x);
        }
        let (i32t, k) = (self.int(32), self.i32(limit));
        self.insts[i as usize].op = self.dx_call("binary.i32", Attr::ReadNone, i32t, 40, &[x, k]);
        *changed = true;
        None
    }

    /// Recognise the two-instruction forms of a narrow bitfield extract.
    /// Keep the operation in the same block and preserve its i32 result.
    fn bitfield_extract(&mut self, i: u32) -> Option<(u32, u32, V, V)> {
        if self.int_bits(self.insts[i as usize].ty) != Some(32) {
            return None;
        }
        let shift = |v| match self.int_k(v) {
            Some((32, n @ 0..=31)) => Some(n as u32),
            _ => None,
        };
        match self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) => {
                let (x, bits) = self
                    .int_k(b)
                    .map(|bits| (a, bits))
                    .or_else(|| self.int_k(a).map(|bits| (b, bits)))?;
                let (32, bits) = bits else { return None };
                let width = bits.trailing_ones();
                if !(1..=31).contains(&width) || mask(width) != bits {
                    return None;
                }
                let &Op::Bin(Bin::LShr, value, offset) = self.op_of(x)? else {
                    return None;
                };
                // Unlike a plain shift, Ubfe takes its offset modulo 32.
                (self.unsigned_max(offset, 32, 6) <= 31).then_some((52, width, offset, value))
            }
            Op::Bin(right @ (Bin::LShr | Bin::AShr), x, r) => {
                let &Op::Bin(Bin::Shl, value, l) = self.op_of(x)? else {
                    return None;
                };
                let (l, r) = (shift(l)?, shift(r)?);
                if l == 0 || r < l {
                    return None;
                }
                let opcode = if right == Bin::AShr { 51 } else { 52 };
                Some((opcode, 32 - r, self.i32(r - l), value))
            }
            _ => None,
        }
    }

    fn quad_lane_pattern(&self, lane: V) -> Option<QuadLanePat> {
        let is_lane_idx = |v: V| -> bool {
            self.call_args(v, "dx.op.waveGetLaneIndex")
                .is_some_and(|a| a.first().and_then(|&op| self.int_value(op)) == Some(111))
        };
        let is_quad_base = |v: V| -> bool {
            let Some(&Op::Bin(Bin::And, a, b)) = self.op_of(v) else {
                return false;
            };
            let ok_mask = |v: V| {
                self.int_k(v).is_some_and(|(bits, k)| {
                    bits == 32 && (k == 0xFFFF_FFFC || k == 60 || k == 28)
                })
            };
            (is_lane_idx(a) && ok_mask(b)) || (is_lane_idx(b) && ok_mask(a))
        };
        if is_quad_base(lane) {
            return Some(QuadLanePat::Lane(0));
        }
        let ubfe_quad_pat = |v: V| -> Option<QuadLanePat> {
            let &[op, w, off, src] = self.call_args(v, "dx.op.tertiary.i32")? else {
                return None;
            };
            if self.int_k(op) != Some((32, 52)) || self.int_k(w) != Some((32, 2)) {
                return None;
            }
            let (_, mask_val) = self.int_k(src)?;
            let is_quad_shift = match self.op_of(off)? {
                Op::Bin(Bin::Shl, x, s) if self.int_k(*s) == Some((32, 1)) => {
                    matches!(
                        self.op_of(*x),
                        Some(&Op::Bin(Bin::And, p, q))
                            if (is_lane_idx(p) && self.int_k(q) == Some((32, 3)))
                                || (is_lane_idx(q) && self.int_k(p) == Some((32, 3)))
                    )
                }
                Op::Bin(Bin::And, x, y) => {
                    let is_lane_shl1 = |z: V| {
                        matches!(
                            self.op_of(z),
                            Some(&Op::Bin(Bin::Shl, p, s))
                                if is_lane_idx(p) && self.int_k(s) == Some((32, 1))
                        )
                    };
                    (is_lane_shl1(*x) && self.int_k(*y) == Some((32, 6)))
                        || (is_lane_shl1(*y) && self.int_k(*x) == Some((32, 6)))
                }
                _ => false,
            };
            if !is_quad_shift {
                return None;
            }
            match mask_val & 0xFF {
                177 => Some(QuadLanePat::Across(0)),
                78 => Some(QuadLanePat::Across(1)),
                27 => Some(QuadLanePat::Across(2)),
                0 => Some(QuadLanePat::Lane(0)),
                85 => Some(QuadLanePat::Lane(1)),
                170 => Some(QuadLanePat::Lane(2)),
                255 => Some(QuadLanePat::Lane(3)),
                _ => None,
            }
        };
        match self.op_of(lane)? {
            Op::Bin(Bin::Or | Bin::Add, a, b) => {
                if is_quad_base(*a) {
                    if let Some((32, k)) = self.int_k(*b)
                        && k <= 3
                    {
                        return Some(QuadLanePat::Lane(k as u32));
                    }
                    if let Some(pat) = ubfe_quad_pat(*b) {
                        return Some(pat);
                    }
                }
                if is_quad_base(*b) {
                    if let Some((32, k)) = self.int_k(*a)
                        && k <= 3
                    {
                        return Some(QuadLanePat::Lane(k as u32));
                    }
                    if let Some(pat) = ubfe_quad_pat(*a) {
                        return Some(pat);
                    }
                }
                None
            }
            Op::Bin(Bin::Xor, a, b) => {
                let k = if is_lane_idx(*a) {
                    self.int_k(*b).and_then(|(bits, k)| (bits == 32).then_some(k))
                } else if is_lane_idx(*b) {
                    self.int_k(*a).and_then(|(bits, k)| (bits == 32).then_some(k))
                } else {
                    None
                }?;
                match k {
                    1 => Some(QuadLanePat::Across(0)),
                    2 => Some(QuadLanePat::Across(1)),
                    3 => Some(QuadLanePat::Across(2)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn is_first_active_lane_wave32(&self, lane: V) -> bool {
        // (our check of waves of 32: false where the lowering pairs lanes)
        if !host_uses_wave32() {
            return false;
        }
        let is_ballot_true_lo = |v: V| -> bool {
            let Some(&Op::Extract(ballot, 0)) = self.op_of(v) else {
                return false;
            };
            let Some(&[op, cond]) = self.call_args(ballot, "dx.op.waveActiveBallot") else {
                return false;
            };
            self.int_value(op) == Some(116) && self.int_k(cond) == Some((1, 1))
        };
        let is_firstbit_lo_of_true_ballot = |v: V| -> Option<V> {
            let lo = self.unary_arg(v, "dx.op.unaryBits.i32", 32)?;
            is_ballot_true_lo(lo).then_some(lo)
        };
        if is_firstbit_lo_of_true_ballot(lane).is_some() {
            return true;
        }
        if let Some(&Op::Select(cond, a, b)) = self.op_of(lane) {
            if let Some(lo) = is_firstbit_lo_of_true_ballot(a)
                && let Some(&Op::Cmp(pred::NE, ca, cb)) = self.op_of(cond)
                && ((ca == lo && self.int_k(cb) == Some((32, 0)))
                    || (cb == lo && self.int_k(ca) == Some((32, 0))))
            {
                return true;
            }
            if let Some(lo) = is_firstbit_lo_of_true_ballot(b)
                && let Some(&Op::Cmp(pred::EQ, ca, cb)) = self.op_of(cond)
                && ((ca == lo && self.int_k(cb) == Some((32, 0)))
                    || (cb == lo && self.int_k(ca) == Some((32, 0))))
            {
                return true;
            }
        }
        false
    }

    /// [`super::IDIOMS`] for instruction `i` in the merging's walk: the value it is known to
    /// have, or `i` respelled as one native operation (`changed` says so). `uniform`: the
    /// instructions walked so far that every lane running them computes alike.
    pub(super) fn fold_idiom(&mut self, i: u32, uniform: &[bool], changed: &mut bool) -> Option<V> {
        if let Some((opcode, width, offset, value)) = self.bitfield_extract(i) {
            let (i32t, width) = (self.int(32), self.i32(width));
            self.insts[i as usize].op =
                self.dx_call("tertiary.i32", Attr::ReadNone, i32t, opcode, &[width, offset, value]);
            *changed = true;
            return None;
        }
        if let Op::Bin(Bin::Add, a, b) = self.insts[i as usize].op
            && let Some(x) = self.lane_count_pair(a, b)
        {
            return self.replace_with_umin(i, x, 64, changed);
        }
        let v = V::Inst(i);
        if let Some(bits) = self.unary_arg(v, "dx.op.unaryBits.i32", 31) {
            if let Some((32, bits)) = self.int_k(bits) {
                return Some(self.i32((bits as u32).count_ones()));
            }
            if let Some(x) = self.countbits_clamp(bits) {
                return self.replace_with_umin(i, x, 32, changed);
            }
            let n = self.low_ones_width(bits)?;
            return (self.unsigned_max(n, 32, 6) <= 31).then_some(n);
        }
        for (read_at, float) in [("dx.op.waveReadLaneAt.i32", false), ("dx.op.waveReadLaneAt.f32", true)] {
            let Some(&[opcode, x, lane]) = self.call_args(v, read_at) else { continue };
            if self.int_value(opcode) != Some(117) {
                continue;
            }
            // (any lane that runs it has the value: what it reads of a lane that does not is
            // undefined)
            if self.uniform_value(x, uniform) {
                return Some(x);
            }
            let first = self.is_first_active_lane_wave32(lane);
            let quad = if first { None } else { self.quad_lane_pattern(lane) };
            let (ret, suffix) = if float { (self.float(), "f32") } else { (self.int(32), "i32") };
            let op = if first {
                self.dx_call(&format!("waveReadLaneFirst.{suffix}"), Attr::NoUnwind, ret, 118, &[x])
            } else {
                match quad {
                    Some(QuadLanePat::Lane(k)) => {
                        let k = self.i32(k);
                        self.dx_call(&format!("quadReadLaneAt.{suffix}"), Attr::NoUnwind, ret, 122, &[x, k])
                    }
                    Some(QuadLanePat::Across(d)) => {
                        let d = self.i8(d);
                        self.dx_call(&format!("quadOp.{suffix}"), Attr::NoUnwind, ret, 123, &[x, d])
                    }
                    None => break,
                }
            };
            self.insts[i as usize].op = op;
            *changed = true;
            return None;
        }
        // A Wave32 ballot's word against zero: whether any lane (or none) has the bit.
        if let Op::Cmp(p @ (pred::NE | pred::EQ), a, b) = self.insts[i as usize].op
            && host_uses_wave32()
        {
            let word = if self.int_k(b) == Some((32, 0)) {
                Some(a)
            } else if self.int_k(a) == Some((32, 0)) {
                Some(b)
            } else {
                None
            };
            if let Some(word) = word
                && let Some(&Op::Extract(ballot, 0)) = self.op_of(word)
                && let Some(&[op, cond]) = self.call_args(ballot, "dx.op.waveActiveBallot")
                && self.int_value(op) == Some(116)
            {
                let i1t = self.int(1);
                if p == pred::NE {
                    self.insts[i as usize].op = self.dx_call("waveAnyTrue", Attr::NoUnwind, i1t, 113, &[cond]);
                    *changed = true;
                    return None;
                } else if let Some(inner) = self.bool_not(cond) {
                    self.insts[i as usize].op = self.dx_call("waveAllTrue", Attr::NoUnwind, i1t, 114, &[inner]);
                    *changed = true;
                    return None;
                }
            }
        }
        for (name, code) in [("dx.op.waveAnyTrue", 113), ("dx.op.waveAllTrue", 114)] {
            if let Some(&[op, cond]) = self.call_args(v, name)
                && self.int_value(op) == Some(code)
                && let Some((1, k)) = self.int_k(cond)
            {
                return Some(self.bool(k != 0));
            }
        }
        // A read of another lane (of the first, of one of the quad) of what every lane has.
        let read = |name: &str, code: i64| -> Option<V> {
            let args = self.call_args(v, name)?;
            (args.len() >= 2 && self.int_value(args[0]) == Some(code)).then_some(args[1])
        };
        let x = read("dx.op.waveReadLaneFirst.i32", 118)
            .or_else(|| read("dx.op.waveReadLaneFirst.f32", 118))
            .or_else(|| read("dx.op.quadReadLaneAt.i32", 122))
            .or_else(|| read("dx.op.quadReadLaneAt.f32", 122))
            .or_else(|| read("dx.op.quadOp.i32", 123))
            .or_else(|| read("dx.op.quadOp.f32", 123))?;
        self.uniform_value(x, uniform).then_some(x)
    }

    pub(super) fn uniform_value(&self, v: V, uniform: &[bool]) -> bool {
        match v {
            V::Const(c) => self.consts[c as usize].1 != Const::Undef,
            V::Inst(i) => uniform[i as usize],
            _ => false,
        }
    }

    /// Track values that agree even when lanes arrive by different paths.
    /// A join of distinct values, an input, or a lane-dependent call is unknown.
    /// `every_read`: whether every buffer read reads what the program cannot change.
    pub(super) fn uniform_inst(&self, i: u32, uniform: &[bool], every_read: bool) -> bool {
        let same = |v| self.uniform_value(v, uniform);
        match &self.insts[i as usize].op {
            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => same(*a) && same(*b),
            Op::Cast(_, a) | Op::Extract(a, _) => same(*a),
            Op::Select(c, a, b) => same(*c) && same(*a) && same(*b),
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize]
                    .name
                    .strip_prefix("dx.op.")
                    .unwrap_or("");
                match name.split_once('.').map_or(name, |(class, _)| class) {
                    "unary" => {
                        // Derivatives depend on neighbouring lanes even with readnone.
                        args.first()
                            .and_then(|&code| self.int_value(code))
                            .is_some_and(|code| matches!(code, 6..=7 | 12..=29))
                            && args.iter().copied().all(same)
                    }
                    "binary"
                    | "tertiary"
                    | "unaryBits"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16"
                    | "groupId"
                    | "createHandleFromBinding"
                    | "createHandleFromHeap"
                    | "annotateHandle"
                    | "cbufferLoadLegacy" => args.iter().copied().all(same),
                    "rawBufferLoad" | "bufferLoad" if self.fixed_read(i, every_read) => {
                        // Raw loads have an unused element offset, represented by undef.
                        args.iter().enumerate().all(|(n, &v)| same(v)
                            || (n == 3 && name.starts_with("rawBufferLoad.")
                                && matches!(v, V::Const(c) if self.consts[c as usize].1 == Const::Undef)))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// VGPRs carry float bits through chains of selects and phis, including
    /// back edges. Retype a connected set of joins together when all of its
    /// inputs are float bits and its only external uses cast back to float.
    pub(super) fn retype_float_joins(&mut self) -> bool {
        let (float, i32t) = (self.float(), self.int(32));
        let instructions = || {
            self.blocks
                .iter()
                .flat_map(|b| b.phis.iter().chain(&b.body).copied())
        };
        let joins: Vec<_> = instructions()
            .filter(|&i| {
                let inst = &self.insts[i as usize];
                inst.ty == i32t && matches!(inst.op, Op::Phi(_) | Op::Select(..))
            })
            .collect();
        if joins.is_empty() {
            return false;
        }
        let mut index = vec![None; self.insts.len()];
        for (n, &i) in joins.iter().enumerate() {
            index[i as usize] = Some(n);
        }
        let join_index = |v: V| match v {
            V::Inst(i) => index[i as usize],
            _ => None,
        };
        let mut neighbors = vec![Vec::new(); joins.len()];
        let mut blocked = vec![false; joins.len()];
        for (n, &i) in joins.iter().enumerate() {
            let mut input = |v| {
                if let Some(m) = join_index(v) {
                    if n != m {
                        neighbors[n].push(m);
                        neighbors[m].push(n);
                    }
                } else if !self.can_free_bitcast(v, i32t, float) {
                    // (our bitcast without an instruction: a float's cast, or a constant
                    // that is no signalling NaN's bits)
                    blocked[n] = true;
                }
            };
            match &self.insts[i as usize].op {
                Op::Phi(incoming) => incoming.iter().for_each(|&(v, _)| input(v)),
                &Op::Select(_, a, b) => {
                    input(a);
                    input(b);
                }
                _ => unreachable!(),
            }
        }
        let mut casts = Vec::new();
        let mut block_use = |v| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
        };
        for i in instructions() {
            let inst = &self.insts[i as usize];
            if let Op::Cast(Cast::Bitcast, v) = inst.op
                && inst.ty == float
                && let Some(n) = join_index(v)
            {
                casts.push((i, n));
            } else if index[i as usize].is_none() {
                for_each_operand(&inst.op, &mut block_use);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                block_use(v);
            }
        }
        let mut seen = vec![false; joins.len()];
        let mut convert = vec![false; joins.len()];
        let mut repl = vec![None; self.insts.len()];
        for (cast, n) in casts {
            if !seen[n] {
                let mut component = vec![n];
                seen[n] = true;
                let mut cursor = 0;
                while let Some(&m) = component.get(cursor) {
                    cursor += 1;
                    for &next in &neighbors[m] {
                        if !seen[next] {
                            seen[next] = true;
                            component.push(next);
                        }
                    }
                }
                if component.iter().all(|&m| !blocked[m]) {
                    for m in component {
                        convert[m] = true;
                    }
                }
            }
            if convert[n] {
                repl[cast as usize] = Some(V::Inst(joins[n]));
            }
        }
        for (n, &i) in joins.iter().enumerate() {
            if !convert[n] {
                continue;
            }
            let mut op = self.insts[i as usize].op.clone();
            let mut input = |v: V| {
                if join_index(v).is_some() {
                    v
                } else {
                    self.free_bitcast(v, i32t, float).expect("proved float bits")
                }
            };
            match &mut op {
                Op::Phi(incoming) => incoming.iter_mut().for_each(|(v, _)| *v = input(*v)),
                Op::Select(_, a, b) => {
                    *a = input(*a);
                    *b = input(*b);
                }
                _ => unreachable!(),
            }
            self.insts[i as usize].ty = float;
            self.insts[i as usize].op = op;
        }
        let any = convert.contains(&true);
        if any {
            self.rewrite_values(&repl);
        }
        any
    }

}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Module, Op, Term, V};
    use super::super::{Extra, IDIOMS, MODULE};

    /// `main` storing `f(x)` of a buffer read `x`, cleaned up with and without the port: the
    /// module and the stored value.
    fn stored(mut f: impl FnMut(&mut Module, usize, V) -> V) -> [(Module, V); 2] {
        [0, IDIOMS].map(move |ports| {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
            let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let b = m.new_block();
            let zero = m.i32(0);
            let x = m.call(b, reads, vec![zero, zero]);
            let y = f(&mut m, b, x);
            let store = m.call(b, writes, vec![zero, y]);
            m.terminate(b, Term::Ret);
            m.optimise(MODULE, &Extra { passes: ports, ..Extra::default() });
            let V::Inst(s) = store else { unreachable!() };
            let Op::Call(_, args) = &m.insts[s as usize].op else { unreachable!() };
            let v = args[1];
            (m, v)
        })
    }

    fn callee(m: &Module, v: V) -> Option<(&str, Vec<V>)> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &m.insts[i as usize].op else { return None };
        Some((m.funcs[*f as usize].name.as_str(), args.clone()))
    }

    #[test]
    fn a_shift_and_mask_is_a_bitfield_extract() {
        let [(off, a), (on, b)] = stored(|m, b, x| {
            let (four, k) = (m.i32(4), m.i32(0xff));
            let s = m.bin(b, Bin::LShr, x, four);
            m.bin(b, Bin::And, s, k)
        });
        assert!(callee(&off, a).is_none());
        let (name, args) = callee(&on, b).expect("a call");
        assert_eq!(name, "dx.op.tertiary.i32");
        let ks: Vec<_> = args[..3].iter().map(|&v| on.int_value(v)).collect();
        assert_eq!(ks, [Some(52), Some(8), Some(4)], "Ubfe(width 8, offset 4, x)");
    }

    #[test]
    fn a_count_of_the_low_n_bits_is_n() {
        let mut n = None;
        let [(_, a), (_, b)] = stored(|m, b, x| {
            let (one, k) = (m.i32(1), m.i32(31));
            let w = m.bin(b, Bin::And, x, k);
            n = Some(w);
            let s = m.bin(b, Bin::Shl, one, w);
            let ones = m.bin(b, Bin::Sub, s, one);
            let i32t = m.int(32);
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let count = m.function("dx.op.unaryBits.i32", fty, Some(Attr::ReadNone), false);
            let code = m.i32(31);
            m.call(b, count, vec![code, ones])
        });
        assert_ne!(a, n.unwrap());
        assert_eq!(b, n.unwrap());
    }
}
