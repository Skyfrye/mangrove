//! Bindings promoted out of a stage's tables (`LARP_PROMOTE_BINDINGS` with
//! `LARP_UNIFIED_ABI_PLANNER`, both off by default; [`super::super::abi`]):
//! the views, UAVs and sampler tables the code reads at fixed places of its
//! descriptor tables become root descriptor tables of their own
//! ([`super::super::Promoted`]), chosen by the planner under the stage's share of
//! the root signature, and each use whose handle is the one the plan names
//! takes the binding's handle in place of the heap's.
//!
//! [`lower`] first lowers the program as before; with the switches on it lowers
//! it again with a plan under the DWORDs that lowering left of the stage's cap
//! ([`stage_cap`]), and keeps the promoted lowering only if its root
//! parameters fit ([`root_dwords`]: the cap with `LARP_ROOT_BUDGET_GUARD=1`,
//! else a whole signature's 64 DWORDs) and its UAVs eight registers: else
//! once more with a smaller budget, then the plain one. A promoted lowering
//! that fails leaves the plain one: promotion never makes a program fail.
//! Candidates are weighed by stage with `LARP_STAGE_WEIGHTS=1` only.
//!
//! A promoted view or UAV reads the descriptor its heap handle would: the host
//! binds a table of one descriptor at the slot the stage's lists hold for the
//! entry, and the entry is made one the program takes as a view's slot alone
//! (`Lower::note_slot`, as for the heap handle of the same properties). Uses
//! with other properties, or through phis, selects and lanes, keep the heap.
//!
//! Raw buffers (`LARP_PROMOTE_TABLE_SRVS`) take the registers before the other
//! views, and read the bytes their host view begins early by from the host's
//! user-data dword (`USER_PROMOTED_SRV_SHIFTS`) instead of the heap's table of
//! shifts. Root CBVs and constant-offset root SRVs (`LARP_PROMOTE_CBVS`,
//! `LARP_PROMOTE_SRVS`) are the table constant views and buffer views read as
//! root constant buffers (`Lower::table_cbv`), the plan choosing which.
//!
//! Port of skuza-oss/vodka v0.8.1 (da4549a) `crates/larp-shader/src/emit/lower.rs`
//! (`plan_unified`, `table_srv_candidates`, `table_uav_candidates`,
//! `cbv_candidates`, `const_srv_candidates`, `sampler_candidates`,
//! `sampler_place`, `joined_entry`, the promoted handles of `handle` and shifts
//! of `view_shift`, and the root budget guard of `lower_with_limits`), GPL-3.0.
//! Left out: vodka's bundles and raw table UAVs (see `abi`), the sampler heap by
//! constant offset, and its integer image loads (images here are read as
//! floats).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use super::super::abi::{self, Candidate, Kind, Place};
use super::super::Promoted;
use super::{Bin, Fields, HwStage, Inst, Lower, Lowered, NULL, Operand, ResourceType, RootType, Source, V};
use crate::ShaderError;

/// The image operations that sample (or gather) through a view, as
/// `Lower::image` lowers them; `image_get_lod`, `image_sample_c` and
/// `image_sample_c_cl` in pixel programs only.
const SAMPLES: &[&str] = &[
    "image_sample",
    "image_sample_o",
    "image_sample_cl",
    "image_sample_lz",
    "image_sample_l",
    "image_sample_lz_o",
    "image_sample_b",
    "image_sample_b_cl",
    "image_sample_c_lz",
    "image_sample_d",
    "image_sample_d_cl",
    "image_get_lod",
    "image_sample_c",
    "image_sample_c_cl",
    "image_gather4",
    "image_gather4_lz",
    "image_gather4_lz_o",
    "image_gather4_l",
    "image_gather4_l_o",
];

/// UAV registers a stage may bind without the 64-UAV feature.
const UAV_REGISTERS: usize = 8;

/// The DWORDs of a whole root signature.
const SIGNATURE_DWORDS: u32 = 64;

/// The most sampler registers the promoted sampler tables of a stage take.
const SAMPLER_REGISTERS: u32 = 128;

/// The most samplers one promoted sampler table holds.
const TABLE_SAMPLERS: u32 = 64;

thread_local! {
    /// The promoted lowering [`lower`] is making: the DWORDs its plan may
    /// spend and the UAV registers the plain lowering left free.
    static ATTEMPT: Cell<Option<(u32, usize)>> = const { Cell::new(None) };
}

/// What the plan promotes, by place, as the lowering reads it.
#[derive(Default)]
pub(super) struct Promo {
    /// Views by (root parameter, entry): register, shape, second property
    /// word.
    views: BTreeMap<Place, (u8, u32, u32)>,
    /// UAVs, likewise (the shape without the UAV bit).
    uavs: BTreeMap<Place, (u8, u32, u32)>,
    /// Samplers by (root parameter, sampler of the table): register,
    /// comparison.
    samplers: BTreeMap<Place, (u8, bool)>,
    /// Sampler tables: first register, root parameter, first sampler, count.
    sampler_tables: Vec<(u8, u8, u32, u8)>,
    /// The raw buffers among `views` (`LARP_PROMOTE_TABLE_SRVS`): registers
    /// `0..raw`.
    raw: u8,
    /// The table constant views (`LARP_PROMOTE_CBVS`) and the buffer views
    /// read at fixed offsets (`LARP_PROMOTE_SRVS`) the plan reads as root
    /// constant buffers, by (root parameter, dword of the table); None for a
    /// kind the plan does not choose (the first the code reads take those,
    /// `Lower::table_cbv`).
    cbvs: Option<BTreeSet<(u8, u32)>>,
    srvs: Option<BTreeSet<(u8, u32)>>,
}

/// The most table constant views a stage reads as root constant buffers: a
/// nibble each of `super::super::shader::USER_CBV_BIAS`.
pub(super) const TABLE_CBVS: usize = 8;

/// A stage's share of the 64 root-signature DWORDs (vodka's `stage_root_cap`):
/// a compute stage's whole signature less a margin, a pixel stage's 36 and a
/// vertex or mesh stage's 28 of a pipeline's. None: nothing is promoted.
fn stage_cap(stage: HwStage) -> Option<u32> {
    match stage {
        HwStage::Cs => Some(64 - 4),
        HwStage::Ps => Some(36),
        HwStage::Vs | HwStage::Ms => Some(28),
        _ => None,
    }
}

/// The root-signature DWORDs a stage of `l` takes in the host's pipeline (as
/// `larp-gpu`'s `pipeline::host` lays it out) at most: its user data, two a
/// root view (one for the lists' table, [`super::super::SLOT_TABLES`]; a root UAV
/// counted at two, though the host makes most a table), two a table constant
/// view, one a promoted table.
pub(super) fn root_dwords(l: &Lowered) -> u32 {
    let user = l.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0).next_multiple_of(4);
    let srvs: u32 = l.root_srvs.iter().map(|&s| if s == super::super::SLOT_TABLES { 1 } else { 2 }).sum();
    user + srvs
        + 2 * (l.root_cbvs.len() + l.root_uavs.len() + l.table_cbvs.len()) as u32
        + l.promoted.dwords()
}

/// [`super::lower`] of the program by `plain`, with bindings promoted where
/// the switches ask and the promoted lowering fits (the module notes).
pub(super) fn lower(stage: HwStage, plain: impl Fn() -> Result<Lowered, ShaderError>) -> Result<Lowered, ShaderError> {
    let first = plain()?;
    if !(abi::promote_bindings() && abi::unified()) {
        return Ok(first);
    }
    let Some(cap) = stage_cap(stage) else {
        return Ok(first);
    };
    // (with `LARP_PROMOTE_CBVS` the plan chooses the table constant views read as root
    // constant buffers: the plain lowering's are its to give)
    let given = if abi::promote_cbvs() { 2 * first.table_cbvs.len() as u32 } else { 0 };
    let fixed = root_dwords(&first).saturating_sub(given);
    let uav_room = UAV_REGISTERS.saturating_sub(first.root_uavs.len());
    let mut shrink = 0;
    for _ in 0..3 {
        let budget = cap.saturating_sub(fixed + shrink);
        if budget == 0 {
            break;
        }
        let made = {
            struct Restore(Option<(u32, usize)>);
            impl Drop for Restore {
                fn drop(&mut self) {
                    ATTEMPT.set(self.0);
                }
            }
            let _restore = Restore(ATTEMPT.replace(Some((budget, uav_room))));
            plain()
        };
        let Ok(l) = made else {
            break;
        };
        if l.promoted.is_empty() && l.table_cbvs == first.table_cbvs {
            break;
        }
        let dwords = root_dwords(&l);
        // (the stage's share with `LARP_ROOT_BUDGET_GUARD`, else a whole signature's)
        let most = if abi::root_budget_guard() { cap } else { SIGNATURE_DWORDS };
        if dwords <= most && l.root_uavs.len() + l.promoted.uavs.len() <= UAV_REGISTERS {
            return Ok(l);
        }
        shrink += dwords.saturating_sub(most).max(1);
    }
    Ok(first)
}

impl<'a> Lower<'a> {
    /// The plan of the promoted lowering [`lower`] is making, if it is
    /// making one: kept for [`Self::promoted_handle`].
    pub(super) fn plan_promotions(&mut self) {
        let Some((budget, uav_room)) = ATTEMPT.get() else {
            return;
        };
        let stage = self.x.native.stage;
        let depth = abi::loop_depths(&self.x.p.blocks);
        // Texture and typed-buffer UAVs: compute and pixel stages (elsewhere a
        // UAV needs a feature the code does not declare), not rasterizer-ordered
        // ones, and with the title's root UAVs at most eight registers.
        let uavs = if abi::promote_table_uavs() && matches!(stage, HwStage::Cs | HwStage::Ps) && !self.s.ordered_views {
            uav_room.min(abi::MOST_UAVS)
        } else {
            0
        };
        // Table SRVs (`LARP_PROMOTE_TABLE_SRVS`): raw buffers (not in a program whose scalar
        // reads keep their views' bounds, `by_hash::BOUNDED_SCALAR_READS`), textures and typed
        // buffers.
        let bounded = super::super::by_hash::current_lowering().bounded_scalar_reads;
        let (raw, tex) = abi::table_srvs(stage, super::super::by_hash::current_hash());
        let raw = raw && !bounded;
        let mut candidates: Vec<Candidate> = self
            .table_candidates(&depth, uavs > 0, raw)
            .into_iter()
            .filter(|(_, (_, kind))| match kind {
                Kind::View { .. } => tex,
                Kind::Raw => raw,
                _ => true,
            })
            .map(|(place, (weight, kind))| Candidate { place, kind, weight })
            .collect();
        // Table constant views (`LARP_PROMOTE_CBVS`, a read four times) and buffer views
        // (`LARP_PROMOTE_SRVS`, three times) read at fixed offsets, as root views.
        let (cbvs_on, srvs_on) = (abi::promote_cbvs(), abi::promote_srvs());
        if cbvs_on || srvs_on {
            let (cbvs, srvs) = self.constant_candidates(&depth);
            if cbvs_on {
                candidates.extend(cbvs.into_iter().map(|(place, w)| Candidate { place, kind: Kind::Cbv, weight: w.saturating_mul(4) }));
            }
            if srvs_on {
                let bound = abi::bounded_root_bytes();
                for (place, (w, end)) in srvs {
                    // (`LARP_BOUNDED_ROOT_BYTES`: a raw table SRV, with its view's bounds, if it is one)
                    if raw && bound > 0 && end >= bound {
                        continue;
                    }
                    candidates.retain(|c| !(c.place == place && c.kind == Kind::Raw));
                    candidates.push(Candidate { place, kind: Kind::ConstRaw { max_bytes: end }, weight: w.saturating_mul(3) });
                }
            }
        }
        // Sampler tables: one candidate a table, from its first named sampler
        // to its last.
        let sampler_tables = if abi::promote_samplers() { self.sampler_candidates(&depth) } else { BTreeMap::new() };
        for (&slot, samplers) in &sampler_tables {
            let kept: Vec<(u32, u64)> = samplers.iter().filter(|(_, v)| v.1.is_some()).map(|(&k, v)| (k, v.0)).collect();
            let (Some(&(first, _)), Some(&(last, _))) = (kept.first(), kept.last()) else {
                continue;
            };
            let count = last - first + 1;
            if count > TABLE_SAMPLERS {
                continue;
            }
            let weight = kept.iter().fold(0u64, |a, k| a.saturating_add(k.1));
            candidates.push(Candidate { place: (slot, first), kind: Kind::Samplers { count: count as u8 }, weight });
        }
        // (vodka's `LARP_STAGE_WEIGHTS`, on there by default)
        if abi::stage_weights() {
            for c in &mut candidates {
                c.weight = c.weight.saturating_mul(abi::stage_weight(stage, c.kind));
            }
        }
        let plan = abi::plan(
            &candidates,
            abi::Limits {
                budget,
                bundle: abi::Bundle::Off,
                raw_views: if raw || srvs_on { abi::RAW_VIEWS } else { 0 },
                raw_tables: raw,
                allow_bundle_raw: false,
                uavs,
                uav_tables_each: true,
            },
        );
        debug_assert!(plan.dwords() <= budget);
        // Raw buffers first (`t<n>` reads its shift from field n of
        // `USER_PROMOTED_SRV_SHIFTS`), then the other views.
        for (n, &place) in plan.raw_tables.iter().enumerate() {
            self.promo.views.insert(place, (n as u8, 11, 0));
        }
        self.promo.raw = plan.raw_tables.len() as u8;
        for (n, &(place, shape, props1)) in plan.views.iter().enumerate() {
            self.promo.views.insert(place, ((plan.raw_tables.len() + n) as u8, u32::from(shape), props1));
        }
        // Root views as table root constant buffers, eight at most (constant views first).
        let dword = |&(slot, entry): &Place| (slot, entry * 8);
        let cbvs: Vec<(u8, u32)> = plan.cbvs.iter().map(dword).take(TABLE_CBVS).collect();
        let srvs: Vec<(u8, u32)> = plan.root_srvs.iter().map(|(p, _)| dword(p)).take(TABLE_CBVS - cbvs.len()).collect();
        if cbvs_on {
            self.promo.cbvs = Some(cbvs.into_iter().collect());
        }
        if srvs_on {
            self.promo.srvs = Some(srvs.into_iter().collect());
        }
        for (n, &(place, shape, props1)) in plan.uavs.iter().enumerate() {
            self.promo.uavs.insert(place, (n as u8, u32::from(shape), props1));
        }
        let mut s_reg = 0u32;
        for &((slot, first), count) in &plan.samplers {
            if s_reg + u32::from(count) > SAMPLER_REGISTERS {
                break;
            }
            for (&k, &(_, cmp)) in &sampler_tables[&slot] {
                if let Some(cmp) = cmp
                    && k >= first
                    && k - first < u32::from(count)
                {
                    self.promo.samplers.insert((slot, k), ((s_reg + k - first) as u8, cmp));
                }
            }
            self.promo.sampler_tables.push((s_reg as u8, slot, first, count));
            s_reg += u32::from(count);
        }
    }

    /// The handle of the binding `src` is promoted to, for a use with
    /// `props`: a view's or UAV's when the plan names its place with these
    /// properties, a sampler's when it names the sampler with this kind of
    /// comparison. None: the heap's.
    pub(super) fn promoted_handle(&mut self, src: &Source, sampler: bool, props: (u32, u32)) -> Option<V> {
        let promo = &self.promo;
        if promo.views.is_empty() && promo.uavs.is_empty() && promo.samplers.is_empty() {
            return None;
        }
        // A sampler or texture view picked among loads of one place (`LARP_JOINED_TABLES`):
        // that place's binding.
        if !matches!(src, Source::Loaded { .. }) {
            let texture = matches!(props.0, 1 | 2 | 4..=7 | 9);
            let entry = self.joined_entry(src, sampler).filter(|_| sampler || texture)?;
            return self.promoted_handle(entry, sampler, props);
        }
        if sampler {
            let &(reg, cmp) = self.promo.samplers.get(&self.sampler_place(src)?)?;
            return (cmp == (props.0 & 0x8000 != 0)).then(|| self.s.table_sampler_handle(reg, cmp));
        }
        let place = self.fixed_entry(src)?;
        if props.0 & 0x1000 != 0 {
            let &(reg, shape, props1) = self.promo.uavs.get(&place)?;
            if (props.0 & !0x1000, props.1) != (shape, props1) {
                return None;
            }
            self.note_slot(src);
            Some(self.s.table_uav_handle(reg, props))
        } else {
            let &(reg, shape, props1) = self.promo.views.get(&place)?;
            if props != (shape, props1) {
                return None;
            }
            self.note_slot(src);
            Some(self.s.table_srv_handle(reg, props))
        }
    }

    /// The promoted bindings the lowering made, for the host: those whose
    /// registers the module declares.
    pub(super) fn promoted_lists(&self) -> Promoted {
        let mut out = Promoted::default();
        for (&(slot, entry), &(reg, ..)) in &self.promo.views {
            if self.s.table_srvs.iter().any(|r| r.0 == reg) {
                out.views.push((reg, slot, entry));
            }
        }
        for (&(slot, entry), &(reg, ..)) in &self.promo.uavs {
            if self.s.table_uavs.iter().any(|r| r.0 == reg) {
                out.uavs.push((reg, slot, entry));
            }
        }
        if !out.views.is_empty() {
            out.raw_views = self.promo.raw;
        }
        out.views.sort_unstable();
        out.uavs.sort_unstable();
        for &(reg, slot, first, count) in &self.promo.sampler_tables {
            if self.s.table_samplers.iter().any(|r| r.0 >= reg && u32::from(r.0) < u32::from(reg) + u32::from(count)) {
                out.samplers.push((reg, slot, first, count));
            }
        }
        out
    }

    /// The table entry `src` names, as (root parameter, entry), when the code
    /// loads it from a fixed place of a table with nothing added to the
    /// table's address (no offset register, not a waterfall loop's load) and
    /// the title's description of the program names that entry itself (so the
    /// host's plan of the table has it: `pipeline::host::Plan`).
    fn fixed_entry(&self, src: &Source) -> Option<Place> {
        let Source::Loaded { load, .. } = src else {
            return None;
        };
        if self.x.res.waterfall.loads.contains(load) {
            return None;
        }
        let Fields::Smem { soffset: Operand::Scalar { code: NULL, .. }, .. } = &self.x.p.blocks[load.0].insts[load.1].fields
        else {
            return None;
        };
        let (slot, dword) = self.table_place(src)?;
        let used = self.used_kind(src)?;
        (dword % 8 == 0 && used.table_offset_dwords == dword && used.slot == slot).then_some((slot, dword / 8))
    }

    /// `LARP_JOINED_TABLES` ([`abi::joined_tables`]): the first of the loads
    /// a select or a phi `src` picks among, when every one of them reads the
    /// same fixed place of the same table, with nothing added to the table's
    /// address, not by a waterfall loop: a sampler's place
    /// ([`Self::sampler_place`]), or a view's entry the title names as a
    /// view. None for any other source (the choice stays the heap's).
    pub(super) fn joined_entry<'s>(&self, src: &'s Source, sampler: bool) -> Option<&'s Source> {
        let (Source::Select { args, .. } | Source::Phi { args, .. }) = src else {
            return None;
        };
        if !abi::joined_tables() {
            return None;
        }
        let place = |arm: &Source| {
            let Source::Loaded { load, .. } = arm else {
                return None;
            };
            let a = self.scalar.get(load)?;
            let Fields::Smem { soffset: Operand::Scalar { code: NULL, .. }, .. } = &self.x.p.blocks[load.0].insts[load.1].fields
            else {
                return None;
            };
            if self.x.res.waterfall.loads.contains(load) || a.offset % 4 != 0 {
                return None;
            }
            let (slot, dword) = self.table_place(arm)?;
            if sampler {
                self.sampler_place(arm)?;
            } else if dword % 8 != 0 || self.used_kind(arm)?.kind != ResourceType::Srv {
                return None;
            }
            Some((a.param, slot, dword))
        };
        let first = args.first()?;
        let key = place(first)?;
        args[1..].iter().all(|arm| place(arm) == Some(key)).then_some(first)
    }

    /// The sampler `src` is, as (root parameter, sampler of the table), when
    /// the code loads it from a fixed place of a sampler table with nothing
    /// added to the table's address and the title names that sampler: sampler
    /// `k` is the sixteen bytes at `16 * k`, and its heap index the table's
    /// own plus `k` (`Lower::heap_slot`).
    fn sampler_place(&self, src: &Source) -> Option<Place> {
        let Source::Loaded { load, .. } = src else {
            return None;
        };
        if self.x.res.waterfall.loads.contains(load) {
            return None;
        }
        let Fields::Smem { soffset: Operand::Scalar { code: NULL, .. }, .. } = &self.x.p.blocks[load.0].insts[load.1].fields
        else {
            return None;
        };
        let (slot, dword) = self.table_place(src)?;
        let used = self.used_kind(src)?;
        (dword % 4 == 0 && used.kind == ResourceType::Sampler && used.table_offset_dwords == dword && used.slot == slot)
            .then_some((slot, dword / 4))
    }

    /// What a use of `src` by `inst` would be promoted as, with the
    /// properties `Lower::image` and `Lower::buffer` give its handle: a
    /// texture or typed buffer read (sampled, loaded, measured), or with
    /// `uavs` one written or read through unordered access. None for every
    /// other use (raw buffers, atomics, constants).
    fn promotable(&self, src: &Source, inst: &Inst, uavs: bool, raw: bool) -> Option<Kind> {
        let used = self.used_kind(src)?;
        let name = inst.name();
        match &inst.fields {
            // A raw buffer (`LARP_PROMOTE_TABLE_SRVS`), read by scalar loads, or by untyped
            // vector loads at bytes (a structured buffer's elements on four bytes): read
            // through a raw handle, at the bytes its view begins early by (`Lower::view_shift`).
            Fields::Smem { .. } if raw && used.kind == ResourceType::Srv && name.starts_with("s_buffer_load_dword") => {
                Some(Kind::Raw)
            }
            Fields::Buffer { idxen, format: None, lds: false, tfe: false, .. }
                if raw
                    && used.kind == ResourceType::Srv
                    && name.starts_with("buffer_load_")
                    && !name.contains("_format_")
                    && (!*idxen || used.stride == 1 || used.stride >= 4 && used.stride.is_multiple_of(4)) =>
            {
                Some(Kind::Raw)
            }
            Fields::Image { dim, dmask, tfe, lwe, .. } if !*tfe && !*lwe && !name.starts_with("image_atomic_") => {
                let store = name == "image_store";
                let uav = store || used.kind == ResourceType::Uav;
                let shape: u8 = match dim {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    3 if name.starts_with("image_sample") || name.starts_with("image_gather") || name == "image_get_resinfo" => 5,
                    4 => 6,
                    5 => super::array_kind(name, inst.machine.offset),
                    _ => return None,
                };
                let pixel_only = matches!(name, "image_get_lod" | "image_sample_c" | "image_sample_c_cl");
                let sample = SAMPLES.contains(&name) && (self.s.pixel || !pixel_only);
                let load = matches!(name, "image_load" | "image_load_mip");
                let sizes = name == "image_get_resinfo";
                if uav {
                    (uavs
                        && used.kind == ResourceType::Uav
                        && matches!(shape, 1 | 2 | 4 | 6 | 7)
                        && (load || sizes || store && *dmask == 0xF))
                        .then_some(Kind::Uav { shape, props1: 0x409 })
                } else {
                    (used.kind == ResourceType::Srv && (sample || load || sizes)).then_some(Kind::View { shape, props1: 0x409 })
                }
            }
            // A typed buffer through a format view (not a typed-format load,
            // which reads raw), at its element alone: four floats.
            Fields::Buffer { offen, offset, format: None, lds: false, tfe: false, .. } if !*offen && *offset == 0 => {
                let store = name.starts_with("buffer_store_format_");
                let load = name.starts_with("buffer_load_format_");
                match used.kind {
                    ResourceType::Srv if load => Some(Kind::View { shape: 10, props1: 0x409 }),
                    ResourceType::Uav if uavs && (load || store) => Some(Kind::Uav { shape: 10, props1: 0x409 }),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The table places every use of which is one kind of promotable use
    /// ([`Self::promotable`]) at a fixed entry ([`Self::fixed_entry`]): their
    /// uses, each weighted by its loop depth, and that kind. Not a place
    /// whose buffer moves halves (`Self::places_read_as_halves`), not one
    /// whose descriptor is read as numbers, not one with any other use. In
    /// place order.
    fn table_candidates(&self, depth: &[u32], uavs: bool, raw: bool) -> Vec<(Place, (u64, Kind))> {
        let entry = |(slot, dword): (u8, u32)| (dword % 8 == 0).then_some((slot, dword / 8));
        let mut stats: BTreeMap<Place, (u64, Kind)> = BTreeMap::new();
        let mut banned: BTreeSet<Place> = self.halves_only.iter().filter_map(|&p| entry(p)).collect();
        for &load in self.scalar.keys() {
            if self.read_as_numbers(load, &self.x.p.blocks[load.0].insts[load.1]) {
                for first in (0u8..16).step_by(4) {
                    if let Some(place) = self.table_place(&Source::Loaded { load, first }).and_then(entry) {
                        banned.insert(place);
                    }
                }
            }
        }
        for (b, block) in self.x.p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let Some(&src) = self.descriptors.get(&((b, i), false)) else {
                    continue;
                };
                // (a texture picked among loads of one place: that place, `LARP_JOINED_TABLES`)
                let src = match &inst.fields {
                    Fields::Image { .. } => self.joined_entry(src, false).unwrap_or(src),
                    _ => src,
                };
                let found = self.promotable(src, inst, uavs, raw).zip(self.fixed_entry(src));
                let Some((kind, place)) = found else {
                    for leaf in src.leaves() {
                        if let Some(place) = self.table_place(leaf).and_then(entry) {
                            banned.insert(place);
                        }
                    }
                    continue;
                };
                let weight = abi::use_weight(depth.get(b).copied().unwrap_or(0));
                match stats.get_mut(&place) {
                    Some((score, k)) if *k == kind => *score = score.saturating_add(weight),
                    Some(_) => {
                        banned.insert(place);
                    }
                    None => {
                        stats.insert(place, (weight, kind));
                    }
                }
            }
        }
        stats.into_iter().filter(|(place, _)| !banned.contains(place)).collect()
    }

    /// The table samplers the code names at fixed places ([`Self::sampler_place`]),
    /// by table: each sampler's uses (weighted by loop depth) and whether they
    /// compare; `None` for one used both ways (a sampler register is one kind:
    /// it stays in the heap).
    fn sampler_candidates(&self, depth: &[u32]) -> BTreeMap<u8, BTreeMap<u32, (u64, Option<bool>)>> {
        let mut tables: BTreeMap<u8, BTreeMap<u32, (u64, Option<bool>)>> = BTreeMap::new();
        for (b, block) in self.x.p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let Some(&src) = self.descriptors.get(&((b, i), true)) else {
                    continue;
                };
                let src = self.joined_entry(src, true).unwrap_or(src);
                let Some((slot, k)) = self.sampler_place(src) else {
                    continue;
                };
                let cmp = matches!(inst.name(), "image_sample_c" | "image_sample_c_cl" | "image_sample_c_lz");
                let e = tables.entry(slot).or_default().entry(k).or_insert((0, Some(cmp)));
                e.0 = e.0.saturating_add(abi::use_weight(depth.get(b).copied().unwrap_or(0)));
                if e.1 != Some(cmp) {
                    e.1 = None;
                }
            }
        }
        tables
    }

    /// The table constant views (first) and buffer views (second) the code
    /// reads with scalar loads at offsets fixed in it, through a table alone
    /// and not by a waterfall loop, up to [`TABLE_CBV_END`] (the reads
    /// [`Self::table_cbv`] makes through root constant buffers), by (root
    /// parameter, entry): those reads, each weighted by its loop depth, and of
    /// a buffer view the end of the bytes read. Reads at offsets the code
    /// computes are not counted (they keep the table's bytes where they lie).
    /// Port of skuza-oss/vodka v0.8.1 (da4549a) `cbv_candidates` and
    /// `const_srv_candidates`, GPL-3.0.
    ///
    /// [`TABLE_CBV_END`]: super::super::shader::TABLE_CBV_END
    #[allow(clippy::type_complexity)]
    fn constant_candidates(&self, depth: &[u32]) -> (BTreeMap<Place, u64>, BTreeMap<Place, (u64, u32)>) {
        let mut cbvs: BTreeMap<Place, u64> = BTreeMap::new();
        let mut srvs: BTreeMap<Place, (u64, u32)> = BTreeMap::new();
        for (b, block) in self.x.p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let Fields::Smem { offset, soffset: Operand::Scalar { code: NULL, .. }, .. } = &inst.fields else {
                    continue;
                };
                let count = match inst.name().strip_prefix("s_buffer_load_dword") {
                    Some("") => 1,
                    Some("x2") => 2,
                    Some("x4") => 4,
                    Some("x8") => 8,
                    Some("x16") => 16,
                    _ => continue,
                };
                let Some(&src) = self.descriptors.get(&((b, i), false)) else {
                    continue;
                };
                let Source::Loaded { load, .. } = src else {
                    continue;
                };
                if self.x.res.waterfall.loads.contains(load) || !self.through_tables(src, true) {
                    continue;
                }
                let Some((slot, dword)) = self.table_place(src).filter(|p| p.1 % 8 == 0) else {
                    continue;
                };
                let end = (*offset as u32).checked_add(4 * count).filter(|&e| e <= super::super::shader::TABLE_CBV_END);
                let (Some(end), Some(used)) = (end, self.used_kind(src)) else {
                    continue;
                };
                let w = abi::use_weight(depth.get(b).copied().unwrap_or(0));
                let place = (slot, dword / 8);
                match used.kind {
                    ResourceType::Cbv => {
                        let e = cbvs.entry(place).or_insert(0);
                        *e = e.saturating_add(w);
                    }
                    ResourceType::Srv => {
                        let e = srvs.entry(place).or_insert((0, 0));
                        e.0 = e.0.saturating_add(w);
                        e.1 = e.1.max(end);
                    }
                    _ => {}
                }
            }
        }
        (cbvs, srvs)
    }

    /// Whether the plan reads the table's constant view (`srv`: buffer view)
    /// `src` names as a root constant buffer (`LARP_PROMOTE_CBVS`,
    /// `LARP_PROMOTE_SRVS`), for [`Self::table_cbv`]; None where the plan
    /// does not choose that kind (the switches of before decide).
    pub(super) fn planned_table_cbv(&self, src: &Source, srv: bool) -> Option<bool> {
        let set = if srv { self.promo.srvs.as_ref() } else { self.promo.cbvs.as_ref() }?;
        Some(self.table_place(src).is_some_and(|p| set.contains(&p)))
    }

    /// The bytes the host's raw view of the raw buffer `src` names begins
    /// before the console's view, where the plan promotes it to a raw table
    /// SRV (`LARP_PROMOTE_TABLE_SRVS`): its field of the user-data dword
    /// [`USER_PROMOTED_SRV_SHIFTS`] (the shift over four, two bits at `2n` for
    /// `t<n>`), in the current block. Its handle is the promoted one, made
    /// here if no read made it yet (the register is declared, and the host
    /// fills its field). None for anything else ([`Self::view_shift`]'s).
    ///
    /// [`USER_PROMOTED_SRV_SHIFTS`]: super::super::shader::USER_PROMOTED_SRV_SHIFTS
    pub(super) fn promoted_shift(&mut self, src: &Source) -> Option<V> {
        if self.promo.raw == 0 {
            return None;
        }
        let place = self.fixed_entry(src)?;
        let &(reg, 11, 0) = self.promo.views.get(&place)? else {
            return None;
        };
        self.promoted_handle(src, false, (11, 0))?;
        let packed = self.host_word(RootType::Other(super::super::shader::USER_PROMOTED_SRV_SHIFTS), 0, 0);
        let c = self.cur;
        let twelve = self.s.m.i32(12);
        Some(match reg {
            0 => {
                let three = self.s.m.i32(3);
                let two = self.s.m.i32(2);
                let low = self.s.m.bin(c, Bin::And, packed, three);
                self.s.m.bin(c, Bin::Shl, low, two)
            }
            1 => self.s.m.bin(c, Bin::And, packed, twelve),
            n => {
                let by = self.s.m.i32(2 * u32::from(n) - 2);
                let moved = self.s.m.bin(c, Bin::LShr, packed, by);
                self.s.m.bin(c, Bin::And, moved, twelve)
            }
        })
    }
}
