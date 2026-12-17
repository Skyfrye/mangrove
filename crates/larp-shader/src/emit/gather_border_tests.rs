//! `LARP_GATHER_BORDER` (`lower::gather_border`): an `image_gather4_l` takes its immediate
//! sampler's level range and border colour. The program is larpcity/larp b824b0d2's (#171)
//! `gather4_l_honors_border_address_mode_and_clamps_mip` body, lowered on this tree's fixture
//! (its GPU half, which runs the program, is not ported: this tree's GPU tests have no texture
//! view of several levels).

use super::{lower, validator};
use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

/// `s_load_dwordx4` (`op` 2) or `s_load_dwordx8` (`op` 3) of `s[dst..]` from `s[base:base+1]`.
const fn s_load(op: u32, dst: u8, base: u8) -> [u32; 2] {
    [0x3D << 26 | op << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
}

const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn buffer_store_dword(vdata: u8, srsrc: u8) -> [u32; 2] {
    [0x38 << 26 | 0x1C << 18, 0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8]
}

/// A compute program: root constants `s0..s3` to `v1..v4` (u, v, level), the texture from the
/// table at `s[6:7]`, the immediate sampler of address word `addr` (U and V) and border type
/// `border` in `s[20:23]`, `image_gather4_l` of channel `dmask` into `v4..v7`, `v4` stored to
/// the raw buffer from the table at `s[4:5]`. Its DXIL, checked by the validator where there
/// is one.
fn gather_dxil(addr: u32, border: u32, dmask: u32) -> Vec<u8> {
    let mut words = vec![s_mov_b32(5, 0x80), s_mov_b32(7, 0x80)];
    words.extend(s_load(2, 8, 4));
    words.extend(s_load(3, 12, 6));
    for i in 0..4u8 {
        words.push(vop1(0x001, i + 1, u16::from(i)));
    }
    // min_lod 0, max_lod 12; point mip filter; the border type
    for (reg, word) in [(20, addr), (21, 12u32 << 20), (22, 1 << 26), (23, border << 30)] {
        words.extend([s_mov_b32(reg, 0xFF), word]);
    }
    // image_gather4_l v[4:7], v[1:3], s[12:19], s[20:23] dmask dim:2D; v_mov_b32 v0, v4
    words.extend([0x3C << 26 | 0x44 << 18 | dmask << 8 | 0x8, 1 | 4 << 8 | 3 << 16 | 5 << 21]);
    words.push(vop1(0x001, 0, 256 + 4));
    words.extend(buffer_store_dword(0, 8));
    words.push(S_ENDPGM);
    let table = |user_data: u8, slot: u8| RootParam {
        root: RootType::Table,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 0,
        user_data,
        slot,
    };
    let used = |kind: ResourceType, dwords: u8, user_data: u8, slot: u8| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords,
        user_data,
        slot,
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 16,
        layout: vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            table(4, 1),
            table(6, 2),
        ],
        used: vec![used(ResourceType::Uav, 4, 4, 1), used(ResourceType::Srv, 8, 6, 2)],
        io: StageIo::Cs(ComputeIo { rsrc2: 8 << 1, threads: [1, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    assert!(p.blocks.iter().flat_map(|b| &b.insts).any(|i| i.name() == "image_gather4_l"));
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let dxil = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower")
    .dxil;
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = dxil.clone();
        v.validate(&mut copy).expect("gather DXIL");
    }
    dxil
}

const BORDER: u32 = 0x36; // U and V: border
const CLAMP: u32 = 0x12; // U and V: clamp

#[test]
fn a_gather_at_a_level_follows_its_sampler_with_the_switch() {
    let of = |on, addr, border, dmask| lower::with_gather_border(on, || gather_dxil(addr, border, dmask));
    // without the switch: as before (the same in two runs, whatever the sampler)
    let off = of(false, BORDER, 0, 1);
    assert_eq!(off, of(false, BORDER, 0, 1));
    // (the immediate sampler is the host's static sampler of the same words, so its words are in
    // the DXIL with or without the switch)
    let clamp_off = of(false, CLAMP, 0, 1);
    // with it: the border colour past the edge, and the level held to the view's
    let border = of(true, BORDER, 0, 1);
    assert_ne!(border, off);
    // a clamp sampler takes the level range and the last level, no border colour
    let clamp = of(true, CLAMP, 0, 1);
    assert_ne!(clamp, clamp_off);
    // the other border colours (their words differ in the static sampler too, so only that the
    // switch changes each)
    for (border, dmask) in [(2, 1), (1, 8)] {
        assert_ne!(of(true, BORDER, border, dmask), of(false, BORDER, border, dmask));
    }
}

#[test]
fn the_switch_is_off_by_default() {
    if std::env::var_os("LARP_GATHER_BORDER").is_none() {
        assert!(!lower::gather_border());
    }
    assert!(lower::with_gather_border(true, lower::gather_border));
}
