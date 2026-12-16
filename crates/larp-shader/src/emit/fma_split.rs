// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from DropItLikeItsHot crates/larp-shader/src/emit/levers.rs (`fma_split`, `Lower::fused`
// and its test) and crates/larp-shader/src/emit/lower/valu.rs (the two call sites) (1.4.2), which
// took the change from the bandaid larp fork (GPL-3.0). Fitted to this translator: off by default,
// and in the shader cache key only when on.
//! `LARP_FMA_SPLIT=1`: the console's fused f32 multiply-adds (`v_fma_f32`, `v_fmaak_f32`,
//! `v_fmamk_f32`, `v_fmac_f32`) as a multiply then an add instead of DXIL `FMad`, which a
//! driver may or may not fuse. The source's finding: a difference of two near-equal fused
//! products (a normal rebuilt from a depth slope) came out wrong under `FMad` on NVIDIA, and
//! a tiled shadow pass (0xab5455fc6abb804f) shadowed sunlit faces in hard 16 x 16 blocks.
//! `v_mad_*`/`v_mac_*` are a multiply and an add already; f16, f64 and mixed-precision
//! multiply-adds and `v_div_fmas_f32` keep `FMad`.
//!
//! Off by default: the console fuses these, so the split rounds the product where the
//! console does not, in every translated program. Unset (or anything but `1`), every
//! translation is as it was.

use super::{Bin, Lower, V};

#[cfg(test)]
thread_local! {
    /// For tests on this thread: [`fma_split`] as if `LARP_FMA_SPLIT` turned it on
    /// (`Some(true)`) or off (`Some(false)`), whatever the environment says.
    static TEST_FMA_SPLIT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `LARP_FMA_SPLIT=1` (off by default), read once: see the module comment. Part of the
/// translation, but not one of [`crate::SWITCHES`]: the shader cache hashes every name
/// there set or not, so a name added would change every key. The cache takes it into its
/// key only when on (`larp-gpu` `shader_cache` `hash_fma_split`).
pub fn fma_split() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_FMA_SPLIT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FMA_SPLIT").is_ok_and(|v| v.trim() == "1"))
}

impl Lower<'_> {
    /// A console fused f32 multiply-add `a * b + c` (`v_fma_f32`, `v_fmaak_f32`,
    /// `v_fmamk_f32`, `v_fmac_f32`): with [`fma_split`], a multiply then an add, each
    /// rounded (no fast-math flags, so the driver keeps them apart); without, `FMad`.
    pub(super) fn fused(&mut self, a: V, b: V, c: V) -> V {
        if !fma_split() {
            return self.fmad(a, b, c);
        }
        let blk = self.cur;
        let m = self.s.m.bin(blk, Bin::Mul, a, b);
        self.s.m.bin(blk, Bin::Add, m, c)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Parts, lower};
    use super::TEST_FMA_SPLIT;
    use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    /// The DXIL of a compute program that loads its four root constants into v1..v4, runs
    /// `body` and stores v1, lowered with `LARP_FMA_SPLIT` on (`split`) or off.
    fn dxil_of(body: &[u32], split: bool) -> Vec<u8> {
        let mut words = vec![
            0xBE85_0380, // s_mov_b32 s5, 0
            0xF408_0202, // s_load_dwordx4 s[8:11], s[4:5], 0
            0xFA00_0000,
            0x7E02_0200, // v_mov_b32 v1, s0
            0x7E04_0201, // v_mov_b32 v2, s1
            0x7E06_0202, // v_mov_b32 v3, s2
            0x7E08_0203, // v_mov_b32 v4, s3
        ];
        words.extend_from_slice(body);
        words.extend([0xE070_0000, 0x8002_0100, S_ENDPGM]); // buffer_store_dword v1, off, s[8:11], 0
        let row = |root, sgprs, user_data, slot| RootParam { root, table_offset_dwords: 0, sgprs, base_register: 0, user_data, slot };
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![row(RootType::Constants, 4, 0, 0), row(RootType::Table, 1, 4, 1)],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, false, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let parts = Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        };
        let was = TEST_FMA_SPLIT.replace(Some(split));
        let lowered = lower(&parts);
        TEST_FMA_SPLIT.set(was);
        lowered.expect("lower").dxil
    }

    const FMA: [u32; 2] = [0xD54B_0001, 0x040E_0501]; // v_fma_f32 v1, v1, v2, v3
    const FMAC: [u32; 1] = [0x5602_0702]; // v_fmac_f32 v1, v2, v3
    const MAD: [u32; 2] = [0xD541_0001, 0x040E_0501]; // v_mad_f32 v1, v1, v2, v3
    const MAC: [u32; 1] = [0x3E02_0702]; // v_mac_f32 v1, v2, v3

    /// (From the source's `fused_multiply_adds_split_into_a_multiply_and_an_add`; ours has no
    /// record of the operations emitted, so the DXIL of `v_mad_f32`/`v_mac_f32`, a multiply
    /// and an add always, is the measure.)
    #[test]
    fn fused_multiply_adds_split_into_a_multiply_and_an_add() {
        for (fused, plain) in [(&FMA[..], &MAD[..]), (&FMAC[..], &MAC[..])] {
            // `v_mad_f32` and `v_mac_f32` were a multiply and an add before: the switch
            // leaves them alone.
            let pair = dxil_of(plain, false);
            assert_eq!(dxil_of(plain, true), pair, "{plain:x?}");
            // Off, the fused form is something else (`FMad`); on, exactly that pair.
            assert_ne!(dxil_of(fused, false), pair, "{fused:x?}: off");
            assert_eq!(dxil_of(fused, true), pair, "{fused:x?}: on");
        }
    }

    /// Off unless asked for: with the switch unset (as a test run has it) nothing splits.
    #[test]
    fn unset_is_off() {
        if std::env::var_os("LARP_FMA_SPLIT").is_none() {
            assert!(!super::fma_split());
        }
    }

    /// The other multiply-adds keep `FMad` with the switch on: `v_div_fmas_f32` is not one
    /// of the four split forms.
    #[test]
    fn only_the_four_fused_f32_forms_split() {
        let src = include_str!("lower.rs");
        assert_eq!(src.matches("self.fused(").count(), 2, "the call sites of `Lower::fused`");
        assert!(src.contains("\"v_fmac_f32\" => self.fused(a, bb, acc),"));
        assert!(src.contains("let tmp = self.fmad(a, bb, cc);"), "v_div_fmas_f32 keeps FMad");
    }
}
