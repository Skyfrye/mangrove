//! Typed buffer accesses that move 16-bit halves.
//!
//! On the console a typed buffer access converts by its view's format, and
//! `_d16` only packs two 16-bit results a register: through a 16-bit
//! integer view (the title keeps the face network's tensors in
//! `R16G16B16A16_UINT` and `R16_UINT` buffers) each channel's 16 bits move
//! as they are, and the code reads them as halves. A format load of whole
//! dwords whose result the code reads only as one half float likewise
//! reads a 16-bit integer view (the head program's reads of the network's
//! output): through a float view it would get a converted float, which the
//! code does not take apart. Such accesses are lowered as unsigned integer
//! accesses through an unsigned handle, and the place their descriptor is
//! loaded from is named for the host ([`super::super::HostShader::half_views`]),
//! which shows a 16-bit float or signed view there as its unsigned twin.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::{Fields, Inst, Lower, Operand, Program, Reg, Role, RootType, Source};
use crate::ir::{NONE, Value};

/// Who reads each value, found once for [`Lower::places_read_as_halves`] in
/// place of a scan of the whole program per value
/// ([`Lower::read_only_as_halves`]). Values are dense (`ir::rename` numbers
/// them from 0); value `v`'s entries are `insts[inst_at[v]..inst_at[v + 1]]`
/// and `phis[phi_at[v]..phi_at[v + 1]]`.
struct Readers {
    /// The instructions reading a value, as (block, index) in program
    /// order, once per register read (so one instruction's entries for a
    /// value stand together).
    inst_at: Vec<u32>,
    insts: Vec<(u32, u32)>,
    /// The phis taking a value, by their values.
    phi_at: Vec<u32>,
    phis: Vec<Value>,
    /// Per value, once asked: how its readers read it (see [`Readers::own`]).
    own: Vec<Option<Option<bool>>>,
}

impl Readers {
    /// The index of `p`; `None` where its values are too sparse for one.
    fn of(p: &Program) -> Option<Readers> {
        let (mut n, mut count) = (0usize, 0usize);
        for blk in &p.blocks {
            let args = blk.phis.iter().flat_map(|phi| &phi.args);
            let reads = blk.insts.iter().flat_map(|i| i.reads.iter().map(|r| &r.1));
            for &v in args.chain(reads) {
                count += 1;
                if v != NONE {
                    n = n.max(v.0 as usize + 1);
                }
            }
        }
        if n > 4 * count + 4096 {
            return None;
        }
        let (mut inst_at, mut phi_at) = (vec![0u32; n + 1], vec![0u32; n + 1]);
        for blk in &p.blocks {
            for &v in blk.phis.iter().flat_map(|phi| &phi.args) {
                if v != NONE {
                    phi_at[v.0 as usize + 1] += 1;
                }
            }
            for &(_, v) in blk.insts.iter().flat_map(|i| &i.reads) {
                if v != NONE {
                    inst_at[v.0 as usize + 1] += 1;
                }
            }
        }
        for k in 0..n {
            inst_at[k + 1] += inst_at[k];
            phi_at[k + 1] += phi_at[k];
        }
        let mut insts = vec![(0, 0); inst_at[n] as usize];
        let mut phis = vec![Value(0); phi_at[n] as usize];
        let (mut next_inst, mut next_phi) = (inst_at.clone(), phi_at.clone());
        for (b, blk) in p.blocks.iter().enumerate() {
            for phi in &blk.phis {
                for &v in phi.args.iter().filter(|&&v| v != NONE) {
                    let at = &mut next_phi[v.0 as usize];
                    phis[*at as usize] = phi.value;
                    *at += 1;
                }
            }
            for (k, i) in blk.insts.iter().enumerate() {
                for &(_, v) in i.reads.iter().filter(|r| r.1 != NONE) {
                    let at = &mut next_inst[v.0 as usize];
                    insts[*at as usize] = (b as u32, k as u32);
                    *at += 1;
                }
            }
        }
        Some(Readers {
            inst_at,
            insts,
            phi_at,
            phis,
            own: vec![None; n],
        })
    }

    /// How the instructions reading `value` read it ([`Lower::read_as_half`]
    /// over them): `None` when none reads it as an operand, `Some(false)`
    /// when one reads it other than as one half float.
    fn own(&mut self, l: &Lower, value: Value) -> Option<bool> {
        let v = value.0 as usize;
        if v >= self.own.len() {
            return None;
        }
        if let Some(own) = self.own[v] {
            return own;
        }
        let blocks = &l.x.p.blocks;
        let mut own = None;
        let mut last = None;
        for &(b, k) in &self.insts[self.inst_at[v] as usize..self.inst_at[v + 1] as usize] {
            if last.replace((b, k)) == Some((b, k)) {
                continue;
            }
            match l.read_as_half(&blocks[b as usize].insts[k as usize], value) {
                None => {}
                Some(true) => own = Some(true),
                Some(false) => {
                    own = Some(false);
                    break;
                }
            }
        }
        self.own[v] = Some(own);
        own
    }

    /// The values of the phis taking `value`.
    fn phis(&self, value: Value) -> &[Value] {
        let v = value.0 as usize;
        if v + 1 >= self.phi_at.len() {
            return &[];
        }
        &self.phis[self.phi_at[v] as usize..self.phi_at[v + 1] as usize]
    }
}

impl<'a> Lower<'a> {
    /// The table descriptor `src` is, as (root parameter, dword in the
    /// table), when the code loads it from a fixed place in a table: the
    /// load's own place (the traced offset plus the first dword read), not
    /// the start of the range its used-resource entry describes. `None` for
    /// a descriptor picked at run time, built in the code, or chosen by
    /// control flow.
    pub(super) fn table_place(&self, src: &Source) -> Option<(u8, u32)> {
        let Source::Loaded { load, first } = src else {
            return None;
        };
        let a = self.scalar.get(load)?;
        let rp = self.x.native.layout.get(a.param)?;
        (rp.root == RootType::Table && a.dynamic.is_none())
            .then(|| (rp.slot, a.offset / 4 + u32::from(*first)))
    }

    /// Whether every use of `value`, a typed buffer load's result, reads
    /// one 16-bit half of it as a half float: a `v_cvt_f32_f16` source, or
    /// a `v_fma_mix*` source whose `op_sel_hi` bit is set. A use is a read
    /// as an operand ([`crate::ir::operand_reads`]: a later write of the
    /// register under EXEC reads the old value only to keep it in the lanes
    /// it leaves alone); a phi carries the value on, and its own uses
    /// count. False without a use.
    pub(super) fn read_only_as_halves(&self, value: Value) -> bool {
        let p = self.x.p;
        let mut used = false;
        let mut seen = HashSet::from([value]);
        let mut todo = vec![value];
        while let Some(value) = todo.pop() {
            for b in &p.blocks {
                for phi in b.phis.iter().filter(|phi| phi.args.contains(&value)) {
                    if seen.insert(phi.value) {
                        todo.push(phi.value);
                    }
                }
                for i in &b.insts {
                    match self.read_as_half(i, value) {
                        None => {}
                        Some(true) => used = true,
                        Some(false) => return false,
                    }
                }
            }
        }
        used
    }

    /// [`Self::read_only_as_halves`] through `readers`, which answers it the
    /// same: false if a value `value` flows into (itself, and through phis)
    /// has a use other than a half read, else whether one has a use; the
    /// order the uses are visited in does not matter.
    fn read_only_as_halves_in(&self, value: Value, readers: &mut Readers) -> bool {
        if value == NONE {
            return self.read_only_as_halves(value);
        }
        let mut used = false;
        let mut seen = HashSet::from([value]);
        let mut todo = vec![value];
        while let Some(value) = todo.pop() {
            match readers.own(self, value) {
                None => {}
                Some(true) => used = true,
                Some(false) => return false,
            }
            for &phi in readers.phis(value) {
                if seen.insert(phi) {
                    todo.push(phi);
                }
            }
        }
        used
    }

    /// How `i` reads `value` as an operand ([`Self::read_only_as_halves`]):
    /// `None` when it does not, else whether only as one half float.
    fn read_as_half(&self, i: &Inst, value: Value) -> Option<bool> {
        if !i.reads.iter().any(|r| r.1 == value) {
            return None;
        }
        let operands = crate::ir::operand_reads(self.x.p, i);
        let regs: Vec<Reg> = i
            .reads
            .iter()
            .filter(|r| r.1 == value && operands.contains(&r.0))
            .map(|r| r.0)
            .collect();
        if regs.is_empty() {
            return None;
        }
        let Fields::Valu(v) = &i.fields else {
            return Some(false);
        };
        Some(match i.name() {
            "v_cvt_f32_f16" => true,
            "v_fma_mix_f32" | "v_fma_mixlo_f16" | "v_fma_mixhi_f16" => {
                let whole = v.src.iter().enumerate().any(|(k, op)| {
                    matches!(*op, Operand::Vector { reg, .. } if regs.contains(&Reg::V(reg)))
                        && v.opsel_hi >> k & 1 == 0
                });
                !whole
            }
            _ => false,
        })
    }

    /// Whether `inst` is a format load of whole dwords (not d16) whose
    /// every channel is read only as halves ([`Self::read_only_as_halves`]).
    /// Not a `tbuffer` load: its format is the instruction's, not the
    /// view's, and it is lowered as a raw read with that format's
    /// conversion.
    pub(super) fn format_load_read_as_halves(&self, inst: &Inst) -> bool {
        self.format_load_read_as_halves_by(inst, |v| self.read_only_as_halves(v))
    }

    /// [`Self::format_load_read_as_halves`], asking `halves` of each channel's value.
    fn format_load_read_as_halves_by(
        &self,
        inst: &Inst,
        mut halves: impl FnMut(Value) -> bool,
    ) -> bool {
        let Fields::Buffer {
            data: Some(Operand::Vector { reg, .. }),
            ..
        } = inst.fields
        else {
            return false;
        };
        let count = match inst.name().strip_prefix("buffer_load_format_") {
            Some("x") => 1,
            Some("xy") => 2,
            Some("xyz") => 3,
            Some("xyzw") => 4,
            _ => return false,
        };
        // (a channel past v255, which only malformed code names: not halves)
        (0..count).all(|k| {
            reg.checked_add(k)
                .and_then(|r| inst.write(Reg::V(r)))
                .is_some_and(&mut halves)
        })
    }

    /// Whether `inst` moves 16-bit halves through its view: a d16 typed
    /// buffer access, or a format load read only as halves.
    pub(super) fn moves_halves(&self, inst: &Inst) -> bool {
        let name = inst.name();
        (name.starts_with("buffer_") && name.contains("_format_d16_"))
            || self.format_load_read_as_halves(inst)
    }

    /// [`Self::moves_halves`] through `readers`, built when a format load
    /// first asks (`None` inside: the program's values are too sparse for
    /// it, and each is found by a scan).
    fn moves_halves_in(&self, inst: &Inst, readers: &mut Option<Option<Readers>>) -> bool {
        let name = inst.name();
        (name.starts_with("buffer_") && name.contains("_format_d16_"))
            || self.format_load_read_as_halves_by(inst, |v| {
                match readers.get_or_insert_with(|| Readers::of(self.x.p)) {
                    Some(r) => self.read_only_as_halves_in(v, r),
                    None => self.read_only_as_halves(v),
                }
            })
    }

    /// The table places ([`Self::table_place`]) every access through which
    /// moves halves ([`Self::moves_halves`]). A place the program reaches
    /// otherwise too is left out (a format load of numbers beside one of
    /// halves, a raw or scalar load, a descriptor chosen by control flow),
    /// and so is every place of a table the program also picks from at run
    /// time: what the program makes of such a view is not halves alone.
    pub(super) fn places_read_as_halves(&self) -> BTreeSet<(u8, u32)> {
        let mut halves = BTreeSet::new();
        let mut other = BTreeSet::new();
        let mut picked = HashSet::new();
        // [`Self::moves_halves`] by site (several descriptors can name one),
        // through one index of the program's reads.
        let mut moves: HashMap<(usize, usize), bool> = HashMap::new();
        let mut readers = None;
        for d in &self.x.res.descriptors {
            if d.role == Role::Sampler {
                continue;
            }
            let inst = self
                .x
                .p
                .blocks
                .get(d.site.0)
                .and_then(|b| b.insts.get(d.site.1));
            let half = matches!(d.source, Source::Loaded { .. })
                && inst.is_some_and(|i| {
                    *moves
                        .entry(d.site)
                        .or_insert_with(|| self.moves_halves_in(i, &mut readers))
                });
            for leaf in d.source.leaves() {
                let Source::Loaded { load, .. } = leaf else {
                    continue;
                };
                let Some(a) = self.scalar.get(load) else {
                    continue;
                };
                if a.dynamic.is_some() {
                    if let Some(rp) = self.x.native.layout.get(a.param)
                        && rp.root == RootType::Table
                    {
                        picked.insert(rp.slot);
                    }
                } else if let Some(place) = self.table_place(leaf) {
                    if half {
                        halves.insert(place);
                    } else {
                        other.insert(place);
                    }
                }
            }
        }
        halves.retain(|p| !other.contains(p) && !picked.contains(&p.0));
        halves
    }

    /// The place `src`, read by `inst`, moves halves through, if it is one
    /// of [`Self::places_read_as_halves`] and `inst` moves halves.
    pub(super) fn half_place(&self, src: &Source, inst: &Inst) -> Option<(u8, u32)> {
        self.table_place(src)
            .filter(|p| self.halves_only.contains(p) && self.moves_halves(inst))
    }
}
