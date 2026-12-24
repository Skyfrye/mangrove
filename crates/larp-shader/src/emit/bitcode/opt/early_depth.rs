//! `LARP_EARLY_DEPTH_RECOVER` (off unless its variable is set, to anything but `0`, `off`,
//! `false` or `no`; vodka runs it unless told not to): a pixel program that, after the
//! clean-up, has no discard, no write to a view, no raster-ordered view and exports no depth,
//! coverage or stencil value is declared to take its depth test before it
//! (`ForceEarlyDepthStencil`), also where the console's `DB_SHADER_CONTROL` did not say so.
//! The test is the same pixels' test; only where the host makes it differs (`Shader::finish`,
//! which asks [`Module::early_depth_blockers`]). Port of skuza-oss/vodka v0.8.1 (da4549a)
//! `emit/shader.rs` `can_recover_early_depth`, GPL-3.0.

use super::super::{Const, Module, Op, V};

/// `LARP_EARLY_DEPTH_RECOVER` (off by default): see the module's doc.
pub(crate) fn early_depth_recover_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_EARLY_DEPTH_RECOVER"))
}

impl Module {
    /// Whether the reached code holds a discard, a write to a view or an atomic (also a
    /// counter update), or a raster-ordered view's handle: `(discard, uav_writes, rovs)`.
    pub(crate) fn early_depth_blockers(&self) -> (bool, bool, bool) {
        let reached = self.reached();
        let (mut discard, mut writes, mut rovs) = (false, false, false);
        let kinds: Vec<u8> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                if name == "discard" {
                    1
                } else if name == "annotateHandle" {
                    2
                } else if name.starts_with("rawBufferStore")
                    || name.starts_with("bufferStore")
                    || name.starts_with("textureStore")
                    || name.starts_with("atomic")
                    || name == "bufferUpdateCounter"
                {
                    3
                } else {
                    0
                }
            })
            .collect();
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let Op::Call(f, args) = &self.insts[i as usize].op else {
                    continue;
                };
                match kinds[*f as usize] {
                    1 => discard = true,
                    3 => writes = true,
                    2 => {
                        if let Some(&V::Const(props)) = args.get(2)
                            && let Const::Aggregate(fields) = &self.consts[props as usize].1
                            && let Some(Const::Int(kind)) = fields.first().map(|&k| &self.consts[k as usize].1)
                        {
                            rovs |= *kind & 0x2000 != 0;
                        }
                    }
                    _ => {}
                }
            }
        }
        (discard, writes, rovs)
    }
}
