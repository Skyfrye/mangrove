//! `LARP_MATERIAL_READS` and `LARP_FORWARD_RAW_LANES` (each off unless its variable is set, to
//! anything but `0`, `off`, `false` or `no`; vodka runs both unless told not to):
//!
//! - a texture or buffer read with explicit addressing (no derivatives, no wave membership)
//!   that a block repeats within 32 instructions of the read in its only dominating
//!   predecessor, with no write between, takes that read's result
//!   (`reuse_material_reads`);
//! - a raw view read of one dword or a few of an address a wider raw read of the same block
//!   took within 48 instructions (nothing written between) takes its lane of that read
//!   (`forward_raw_lanes`; in vodka it also needs its `LARP_ABI_WIDE_LOADS`, which is on here).
//!
//! Both give the value the same read gives. Port of skuza-oss/vodka v0.8.1 (da4549a)
//! `emit/bitcode/opt.rs` `reuse_material_reads` and `forward_raw_lanes`, GPL-3.0.

use super::super::{FxMap, Module, Op, V};
use super::Effect;

/// `LARP_MATERIAL_READS` (off by default): see the module's doc.
pub(crate) fn material_reads_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_MATERIAL_READS"))
}

/// `LARP_FORWARD_RAW_LANES` (off by default): see the module's doc.
pub(crate) fn forward_raw_lanes_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_FORWARD_RAW_LANES"))
}

impl Module {
    /// `LARP_MATERIAL_READS`: see the module's doc. Returns whether a read was replaced.
    pub(super) fn reuse_material_reads(&mut self) -> bool {
        if !self.funcs.iter().any(|f| {
            matches!(
                f.name.split('.').nth(2),
                Some("textureLoad" | "sampleLevel" | "sampleCmpLevelZero" | "bufferLoad")
            )
        }) {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let mut repl = vec![None; self.insts.len()];
        let mut seen = FxMap::default();
        let mut changed = false;
        for &b in &tree.order {
            let &[parent] = tree.preds[b].as_slice() else {
                continue;
            };
            if parent == b || tree.idom[b] != parent {
                continue;
            }
            seen.clear();
            for (dist, &id) in self.blocks[parent].body.iter().rev().take(32).enumerate() {
                if self.class(&effects, id) == Effect::Writes {
                    break;
                }
                if let Some((f, args)) = self.material_read(id) {
                    seen.entry((f, args.to_vec())).or_insert((id, dist));
                }
            }
            if seen.is_empty() {
                continue;
            }
            for (pos, &id) in self.blocks[b].body.iter().take(32).enumerate() {
                if self.class(&effects, id) == Effect::Writes {
                    break;
                }
                if let Some((f, args)) = self.material_read(id)
                    && let Some(&(first, dist)) = seen.get(&(f, args.to_vec()))
                    && dist + pos < 32
                {
                    repl[id as usize] = Some(V::Inst(first));
                    changed = true;
                }
            }
        }
        if changed {
            self.rewrite_values(&repl);
        }
        changed
    }

    /// The call, arguments and width in dwords of a raw, byte-addressed view read.
    fn raw_read_args(&self, v: V) -> Option<(u32, &[V], u32)> {
        let Op::Call(f, args) = self.op_of(v)? else {
            return None;
        };
        if !matches!(
            self.funcs[*f as usize].name.as_str(),
            "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
        ) {
            return None;
        }
        let [_, _, at, element, mask, align] = args[..] else {
            return None;
        };
        // Raw, byte-addressed loads. Structured accesses have different bounds, including the
        // stride of the individual record.
        if !self.undef_value(element)
            || self.undef_value(at)
            || !self.int_k(align).is_some_and(|(bits, k)| bits == 32 && k >= 4)
        {
            return None;
        }
        let width = match self.int_k(mask) {
            Some((8, 1)) => 1,
            Some((8, 3)) => 2,
            Some((8, 7)) => 3,
            Some((8, 15)) => 4,
            _ => return None,
        };
        Some((*f, args, width))
    }

    /// `LARP_FORWARD_RAW_LANES`: see the module's doc. Forwards overlapping scalar and short
    /// reads out of an existing vector without moving or widening either address.
    pub(super) fn forward_raw_lanes(&mut self) -> bool {
        let effects = self.effects();
        let mut lanes = FxMap::default();
        let mut forward = FxMap::default();
        for block in &self.blocks {
            lanes.clear();
            for (pos, &id) in block.body.iter().enumerate() {
                if self.class(&effects, id) == Effect::Writes {
                    lanes.clear();
                    continue;
                }
                let Some((f, args, width)) = self.raw_read_args(V::Inst(id)) else {
                    continue;
                };
                if self.raw_srv_load(id).is_none() || self.int_k(args[5]) != Some((32, 4)) {
                    continue;
                }
                let mut terms = Vec::new();
                let mut start = 0;
                self.split_byte_address(args[2], 6, &mut terms, &mut start);
                if start & 3 != 0 {
                    continue;
                }
                terms.sort_unstable();
                for lane in 0..width {
                    let Some(byte) = start.checked_add(4 * lane) else {
                        break;
                    };
                    let key = (f, args[1], terms.clone(), byte);
                    if let Some(&(prior, component, at)) = lanes.get(&key)
                        && pos - at <= 48
                    {
                        forward.insert((id, lane), (prior, component));
                    } else if width > 1 {
                        lanes.insert(key, (id, lane, pos));
                    }
                }
            }
        }
        if forward.is_empty() {
            return false;
        }
        let mut changed = false;
        for block in &self.blocks {
            for &id in &block.body {
                if let Op::Extract(V::Inst(src), component) = &mut self.insts[id as usize].op
                    && let Some(&(from, lane)) = forward.get(&(*src, *component))
                {
                    *src = from;
                    *component = lane;
                    changed = true;
                }
            }
        }
        changed
    }
}
