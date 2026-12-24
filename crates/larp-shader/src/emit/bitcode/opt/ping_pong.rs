//! `LARP_PINGPONG_EXCHANGE` (off by default): a console wave of 64 run as two host waves of
//! 32 swaps its lanes' values through LDS dwords, each swap two group barriers (one after the
//! stores, one so that the dwords are written again only after every thread read them).
//! With the switch the exchanges alternate between two banks of dwords, which drops every
//! second barrier (`ping_pong_exchanges`: the bank is a value that flips after each exchange
//! and joins where the paths meet), and exchanges of one block that are independent share a
//! barrier (`coalesce_exchanges`, up to four pairs of dwords in a bank). The group's LDS grows
//! by the second bank (16, 8 or no dwords a console wave; none past 8000 dwords).
//!
//! vodka turned it off by default after reflections ghosted on NVIDIA Wave32 and
//! `CS_IrradianceCache_Shade` slowed (skuza-oss/vodka #2835): the first thing to check in
//! game. Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode.rs` and `emit/lower.rs`
//! (`ping_pong_exchange_enabled`, `exchange_bank_base`, `exchange_bank_pairs`, the
//! `*_bank_stride` and `*_trailing_syncs` of the exchanges, the lane-read batches and the
//! gone-wave answers), GPL-3.0. Not ported: its `exchange_halves_other` and
//! `exchange_halves_2` (callers this tree does not have).

use super::super::{Attr, Bin, Inst, Module, Op, Term, V};
use std::collections::{HashMap, HashSet};

/// One Wave64-on-Wave32 LDS half-wave exchange site, made by `exchange_halves`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExchangeSite {
    pub block: usize,
    pub bank_add: u32,
    pub stores: [u32; 2],
    pub store_count: u8,
    pub raw_sync: u32,
    pub trailing_sync: u32,
    pub pairs: u8,
}

/// `LARP_PINGPONG_EXCHANGE=1`, `on` or `true` (off for anything else, as vodka's).
pub(crate) fn ping_pong_exchange_from_env(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true"))
}

/// Whether the exchanges are ping-ponged: `LARP_PINGPONG_EXCHANGE`.
pub(crate) fn ping_pong_exchange_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| ping_pong_exchange_from_env(std::env::var("LARP_PINGPONG_EXCHANGE").ok().as_deref()))
}

impl Module {
    /// Coalesces consecutive independent same-block Wave64 half-wave exchanges
    /// into a single `dx.op.barrier(80, 9)` by placing each merged exchange into
    /// a disjoint 2-dword pair slice (`+2`, `+4`, `+6`) of the anchor's ping-pong
    /// bank and hoisting its independent pure/wave pre-barrier slice above the
    /// anchor's barrier.
    pub(crate) fn coalesce_exchanges(
        &mut self,
        max_pairs: u8,
        sites: &[ExchangeSite],
        bank_adds: &mut HashSet<u32>,
        trailing_syncs: &mut HashSet<u32>,
    ) {
        if max_pairs < 2 || sites.len() < 2 {
            return;
        }
        let mut by_block: HashMap<usize, Vec<ExchangeSite>> = HashMap::new();
        for &site in sites {
            by_block.entry(site.block).or_default().push(site);
        }
        let mut block_ids: Vec<usize> = by_block.keys().copied().collect();
        block_ids.sort_unstable();
        for b in block_ids {
            let block_sites = &by_block[&b];
            if block_sites.len() < 2 {
                continue;
            }
            let mut anchor = block_sites[0];
            let mut used_pairs = anchor.pairs;
            for &cand in &block_sites[1..] {
                if used_pairs.saturating_add(cand.pairs) > max_pairs {
                    anchor = cand;
                    used_pairs = cand.pairs;
                    continue;
                }
                let body = &self.blocks[b].body;
                let Some(sync_pos) = body.iter().position(|&id| id == anchor.raw_sync) else {
                    anchor = cand;
                    used_pairs = cand.pairs;
                    continue;
                };
                let Some(cand_sync_pos) = body.iter().position(|&id| id == cand.raw_sync) else {
                    anchor = cand;
                    used_pairs = cand.pairs;
                    continue;
                };
                if cand_sync_pos <= sync_pos {
                    anchor = cand;
                    used_pairs = cand.pairs;
                    continue;
                }
                let post = &body[sync_pos + 1..cand_sync_pos];
                let cand_stores = &cand.stores[..usize::from(cand.store_count)];
                let mut blocked = false;
                for &id in post {
                    if trailing_syncs.contains(&id) || cand_stores.contains(&id) {
                        continue;
                    }
                    match &self.insts[id as usize].op {
                        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {
                            blocked = true;
                            break;
                        }
                        Op::Call(f, _) => {
                            if let Some(code) = self.dx_code(id) {
                                let ok = matches!(
                                    code,
                                    1..=46
                                        | 59
                                        | 68
                                        | 82..=102
                                        | 111..=122
                                        | 131
                                        | 132
                                        | 139
                                        | 216..=218
                                );
                                if !ok {
                                    blocked = true;
                                    break;
                                }
                            } else if !matches!(self.funcs[*f as usize].attr, Some(Attr::ReadNone | Attr::ReadOnly)) {
                                blocked = true;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                if blocked {
                    anchor = cand;
                    used_pairs = cand.pairs;
                    continue;
                }
                let mut pos_in_post: HashMap<u32, usize> = HashMap::with_capacity(post.len());
                for (i, &id) in post.iter().enumerate() {
                    pos_in_post.insert(id, i);
                }
                let mut need = vec![false; post.len()];
                let mut ok = true;
                for &st in cand_stores {
                    if let Some(&idx) = pos_in_post.get(&st) {
                        need[idx] = true;
                    } else {
                        ok = false;
                    }
                }
                if let Some(&idx) = pos_in_post.get(&cand.bank_add) {
                    need[idx] = true;
                } else {
                    ok = false;
                }
                if ok {
                    for i in (0..post.len()).rev() {
                        if !need[i] {
                            continue;
                        }
                        let id = post[i];
                        let is_cand_store = cand_stores.contains(&id);
                        let is_cand_bank = id == cand.bank_add;
                        let hoistable = is_cand_store
                            || is_cand_bank
                            || match &self.insts[id as usize].op {
                                Op::Bin(..)
                                | Op::Cast(..)
                                | Op::Cmp(..)
                                | Op::Select(..)
                                | Op::Extract(..)
                                | Op::Gep(..) => true,
                                Op::Load(..) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) | Op::Phi(..) => {
                                    false
                                }
                                Op::Call(f, _) => {
                                    // ReadOnly loads may observe writes ordered by the anchor barrier.
                                    matches!(self.funcs[*f as usize].attr, Some(Attr::ReadNone))
                                        || self.dx_code(id).is_some_and(|code| {
                                            matches!(code, 1..=46 | 59 | 82..=102 | 111..=122 | 131 | 132 | 216..=218)
                                        })
                                }
                            };
                        if !hoistable {
                            ok = false;
                            break;
                        }
                        if is_cand_bank {
                            continue;
                        }
                        let mark_v = |v: V, need: &mut [bool]| {
                            if let V::Inst(op_id) = v
                                && let Some(&p) = pos_in_post.get(&op_id)
                            {
                                need[p] = true;
                            }
                        };
                        match &self.insts[id as usize].op {
                            Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) => {
                                mark_v(*a, &mut need);
                                mark_v(*b, &mut need);
                            }
                            Op::Cast(_, a) | Op::Extract(a, _) => mark_v(*a, &mut need),
                            Op::Select(a, b, c) => {
                                mark_v(*a, &mut need);
                                mark_v(*b, &mut need);
                                mark_v(*c, &mut need);
                            }
                            Op::Gep(_, ptr, idxs) => {
                                mark_v(*ptr, &mut need);
                                for &idx in idxs {
                                    mark_v(idx, &mut need);
                                }
                            }
                            Op::Call(_, args) => {
                                for &arg in args {
                                    mark_v(arg, &mut need);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !ok {
                    anchor = cand;
                    used_pairs = cand.pairs;
                    continue;
                }
                let offset_const = self.i32(u32::from(used_pairs) * 2);
                self.insts[cand.bank_add as usize].op =
                    Op::Bin(Bin::Add, V::Inst(anchor.bank_add), offset_const);
                bank_adds.remove(&cand.bank_add);
                trailing_syncs.insert(cand.trailing_sync);

                let old_body = std::mem::take(&mut self.blocks[b].body);
                let mut new_body = Vec::with_capacity(old_body.len());
                new_body.extend_from_slice(&old_body[..sync_pos]);
                for (i, &id) in old_body[sync_pos + 1..cand_sync_pos].iter().enumerate() {
                    if need[i] {
                        new_body.push(id);
                    }
                }
                new_body.push(old_body[sync_pos]);
                for (i, &id) in old_body[sync_pos + 1..cand_sync_pos].iter().enumerate() {
                    if !need[i] {
                        new_body.push(id);
                    }
                }
                new_body.extend_from_slice(&old_body[cand_sync_pos + 1..]);
                self.blocks[b].body = new_body;
                used_pairs += cand.pairs;
            }
        }
    }

    /// Rewrites Wave64-on-Wave32 LDS exchange sites to alternate between two
    /// disjoint banks (`0` and `stride`) and drops every trailing WAR barrier.
    pub(crate) fn ping_pong_exchanges(
        &mut self,
        stride: u32,
        bank_adds: &HashSet<u32>,
        trailing_syncs: &HashSet<u32>,
    ) {
        if stride == 0 || bank_adds.is_empty() {
            return;
        }
        let tree = self.dominator_tree();
        let (rpo, preds) = (&tree.order, &tree.preds);
        if rpo.is_empty() || !preds[0].is_empty() {
            return;
        }
        let n = self.blocks.len();
        let i32t = self.int(32);
        let zero = self.i32(0);
        let k_stride = self.i32(stride);

        let mut in_val: Vec<Option<V>> = vec![None; n];
        let mut out_val: Vec<Option<V>> = vec![None; n];
        let mut phi_blocks: Vec<usize> = Vec::new();
        for &b in rpo {
            if b == 0 {
                in_val[b] = Some(zero);
            } else if preds[b].len() > 1 || (preds[b].len() == 1 && preds[b][0] == b) {
                let p = self.phi(b, i32t);
                in_val[b] = Some(p);
                phi_blocks.push(b);
            }
        }

        for &b in rpo {
            let mut cur_p = match in_val[b] {
                Some(v) => v,
                None => out_val[preds[b][0]].expect("single predecessor precedes block in RPO"),
            };
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(body.len());
            for id in body {
                if trailing_syncs.contains(&id) {
                    continue;
                }
                if bank_adds.contains(&id) {
                    if let Op::Bin(Bin::Add, pair, _) = self.insts[id as usize].op {
                        self.insts[id as usize].op = Op::Bin(Bin::Add, pair, cur_p);
                    }
                    new_body.push(id);
                    let next_id = self.insts.len() as u32;
                    self.insts.push(Inst {
                        ty: i32t,
                        op: Op::Bin(Bin::Xor, cur_p, k_stride),
                    });
                    new_body.push(next_id);
                    cur_p = V::Inst(next_id);
                } else {
                    new_body.push(id);
                }
            }
            self.blocks[b].body = new_body;
            out_val[b] = Some(cur_p);
        }

        for b in phi_blocks {
            let phi = in_val[b].expect("phi");
            let incoming: Vec<(V, usize)> = preds[b]
                .iter()
                .map(|&p| (out_val[p].expect("reachable predecessor"), p))
                .collect();
            self.set_phi(phi, incoming);
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;

    #[test]
    fn default_off_and_opt_in() {
        assert!(!ping_pong_exchange_from_env(None));
        for off in ["0", "off", "false", "", "2"] {
            assert!(!ping_pong_exchange_from_env(Some(off)), "{off}");
        }
        for on in ["1", " 1 ", "on", "TRUE"] {
            assert!(ping_pong_exchange_from_env(Some(on)), "{on}");
        }
    }

    /// With the variable unset, the translator itself leaves ping-pong off.
    #[test]
    fn translator_default_is_off_when_unset() {
        if std::env::var_os("LARP_PINGPONG_EXCHANGE").is_some() {
            return;
        }
        assert!(!ping_pong_exchange_enabled());
    }

    /// One exchange of `value` in block `b`: the bank add, the store, the barrier, a load, the trailing barrier.
    fn exchange(s: &mut Shader, b: usize, value: V) -> ExchangeSite {
        let (zero, mode, lds) = (s.m.i32(0), s.m.i32(9), s.lds());
        let base = s.m.bin(b, Bin::Add, zero, zero);
        let ptr = s.m.element(b, lds, base);
        let store = s.m.store_id(b, ptr, value);
        let sync = s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[mode]);
        s.m.load(b, ptr);
        let trail = s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[mode]);
        let (V::Inst(bank_add), V::Inst(store), V::Inst(raw_sync), V::Inst(trailing_sync)) = (base, store, sync, trail)
        else {
            unreachable!()
        };
        ExchangeSite { block: b, bank_add, stores: [store, 0], store_count: 1, raw_sync, trailing_sync, pairs: 1 }
    }

    #[test]
    fn two_exchanges_alternate_banks_and_lose_their_trailing_barriers() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let zero = s.m.i32(0);
        let first = exchange(&mut s, b, zero);
        let second = exchange(&mut s, b, zero);
        let adds = HashSet::from([first.bank_add, second.bank_add]);
        let trailing = HashSet::from([first.trailing_sync, second.trailing_sync]);
        s.m.ping_pong_exchanges(8, &adds, &trailing);
        let body = &s.m.blocks[b].body;
        assert!(!body.contains(&first.trailing_sync) && !body.contains(&second.trailing_sync));
        assert!(body.contains(&first.raw_sync) && body.contains(&second.raw_sync));
        // the first takes bank 0 (the entry's value), the second the bank the first flipped to
        let bank = |s: &Shader, site: &ExchangeSite| match s.m.insts[site.bank_add as usize].op {
            Op::Bin(Bin::Add, _, bank) => bank,
            _ => unreachable!(),
        };
        assert_eq!(bank(&s, &first), zero);
        assert_ne!(bank(&s, &second), zero);
    }

    #[test]
    fn coalescing_keeps_a_read_only_buffer_load_after_the_barrier() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let zero = s.m.i32(0);
        let anchor = exchange(&mut s, b, zero);
        let handle = s.m.undef(s.t.handle);
        let offset = s.m.undef(s.t.i32);
        let ret = s.m.named_struct("dx.types.ResRet.i32", vec![s.t.i32; 5]);
        let load = s.op(b, "bufferLoad.i32", Attr::ReadOnly, ret, 68, &[handle, zero, offset]);
        let value = s.m.extract(b, load, 0);
        let candidate = exchange(&mut s, b, value);
        let sites = [anchor, candidate];
        let mut banks = HashSet::from(sites.map(|site| site.bank_add));
        let mut trailing = HashSet::from(sites.map(|site| site.trailing_sync));
        let before = s.m.blocks[b].body.clone();
        s.m.coalesce_exchanges(2, &sites, &mut banks, &mut trailing);
        assert_eq!(s.m.blocks[b].body, before);
        assert!(banks.contains(&candidate.bank_add));
    }
}
