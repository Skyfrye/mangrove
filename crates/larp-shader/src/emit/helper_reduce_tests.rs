//! `LARP_HELPER_REDUCE` (`lower::helper_reduce`): a pixel program's helper lane takes its own
//! value from a wave reduction. The program and the test are funk-larp d996b820's
//! (`a_pixel_helper_lane_leaves_a_wave_minimum_waterfall`), on this tree's fixture.

use super::{lower, validator};
use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
}

const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop2(op: u8, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
    (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
    [
        0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
        (src2 as u32 & 0x1FF) << 18 | (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
    ]
}

const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

/// The compiler's "next distinct value" waterfall over a wave minimum, as in the clustered
/// light walk of `4af5fbd951bb410a`: each lane has `v1` items; a lane with items left offers
/// its next index (`v6`), one that is done offers the identity; the whole-wave section takes
/// the minimum over the live lanes (`s[44:45]`, EXEC before whole-quad mode), the loop leaves
/// once that is the identity, and the lanes whose index it is advance. On the host a helper
/// lane is left out of the wave operation and has no defined result: alone in the loop it
/// never matches and never sees the identity.
fn waterfall_min() -> Vec<u32> {
    let mut words = vec![
        0xBEAC_047E,          // s_mov_b64 s[44:45], exec  (the live lanes)
        0xBEFE_0A7E,          // s_wqm_b64 exec, exec      (helpers join)
        vop1(0x001, 6, 128),  // v_mov_b32 v6, 0           (this lane's next item)
        vop1(0x001, 10, 129), // v_mov_b32 v10, 1
    ];
    let head = words.len();
    words.extend([
        0x7C00_0000 | 0xC4 << 17 | 6 << 9 | 257, // v_cmp_gt_u32 vcc, v1, v6: items left
        vop2(0x01, 7, 6, 0xC1),                  // v_cndmask_b32 v7, -1, v6, vcc
        0xBE80_25C1,                             // s_or_saveexec_b64 s[0:1], -1
        0x8782_002C,                             // s_and_b64 s[2:3], s[44:45], s[0:1]
    ]);
    words.extend(vop3(0x101, 5, 0xC1, 256 + 7, 2)); // v_cndmask_b32 v5, -1, v7, s[2:3]
    // v_min_u32 v5, v5, v5 dpp8:[1,0,3,2,5,4,7,6] / [2,2,0,0,6,6,4,4] / [4,4,4,4,0,0,0,0]
    for sel in [[1, 0, 3, 2, 5, 4, 7, 6], [2, 2, 0, 0, 6, 6, 4, 4], [4, 4, 4, 4, 0, 0, 0, 0]] {
        let sel = sel.iter().enumerate().fold(0u32, |a, (i, &l)| a | l << (3 * i));
        words.extend([vop2(0x13, 5, 5, 0xE9), sel << 8 | 5]);
    }
    // v_min_u32 v5, v5, v5 row_mirror bound_ctrl:1
    words.extend([vop2(0x13, 5, 5, 0xFA), 0xF << 28 | 0xF << 24 | 1 << 19 | 0x140 << 8 | 5]);
    words.extend(vop3(0x378, 8, 256 + 5, 128, 128)); // v_permlanex16_b32 v8, v5, 0, 0
    words.push(vop2(0x13, 5, 5, 256 + 8)); // v_min_u32 v5, v8, v5
    words.extend(vop3(0x360, 2, 256 + 5, 128 + 32, 0)); // v_readlane_b32 s2, v5, 32
    words.push(vop2(0x13, 5, 5, 2)); // v_min_u32 v5, s2, v5
    words.extend(vop3(0x360, 2, 256 + 5, 128, 0)); // v_readlane_b32 s2, v5, 0
    words.extend([
        0xBEFE_0400,                              // s_mov_b64 exec, s[0:1]
        0xBF00_0000 | 0x06 << 16 | 0xC1 << 8 | 2, // s_cmp_eq_u32 s2, -1
    ]);
    let exit_branch = words.len();
    words.extend([
        0xBF85_0000,                           // s_cbranch_scc1 out (patched below)
        0x7C00_0000 | 0xC2 << 17 | 7 << 9 | 2, // v_cmp_eq_u32 vcc, s2, v7: this lane's item
        vop2(0x01, 9, 10, 128),                // v_cndmask_b32 v9, 0, v10, vcc
        vop2(0x25, 6, 9, 256 + 6),             // v_add_nc_u32 v6, v6, v9
    ]);
    let back = head as i32 - (words.len() as i32 + 1);
    words.push(0xBF82_0000 | u32::from(back as u16)); // s_branch head
    words[exit_branch] |= (words.len() - exit_branch - 1) as u32;
    words.push(vop1(0x001, 0, 256 + 6)); // v_mov_b32 v0, v6 (stored)
    words
}

/// The waterfall in the fixture of `buffer_tests` (4 dwords of root constants in `s0..s3`
/// copied to `v1..v4`, a raw buffer from a table in `s[8:11]`, `v0` stored to it), as a
/// program of `stage` with a console wave of 64: its DXIL.
fn waterfall_dxil(stage: HwStage) -> Vec<u8> {
    body_dxil(stage, waterfall_min(), &WATERFALL)
}

/// What a console waterfall loop's body is told by ([`body_dxil`]'s `holds`).
const WATERFALL: [&str; 4] = ["s_or_saveexec_b64", "v_permlanex16_b32", "v_readlane_b32", "s_branch"];

/// `body` (which leaves what it stores in `v0`) in the fixture of [`waterfall_dxil`]; the
/// program must hold the instructions of `holds`.
fn body_dxil(stage: HwStage, body: Vec<u32>, holds: &[&str]) -> Vec<u8> {
    let mut words = vec![s_mov_b32(5, 0x80)];
    words.extend_from_slice(&s_load_dwordx4(8, 4));
    for i in 0..4u8 {
        words.push(vop1(0x001, i + 1, u16::from(i)));
    }
    words.extend(body);
    words.extend_from_slice(&buffer_store_dword(0, 8, 0));
    words.push(S_ENDPGM);
    let native = NativeProgram {
        stage,
        wave64: true,
        vgprs: 16,
        layout: vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
        ],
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
        io: if stage == HwStage::Ps {
            StageIo::Ps { inputs: vec![], input_addr: 0, db_shader_control: 0, cb_shader_mask: 0, patches: vec![] }
        } else {
            StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [1, 1, 1] })
        },
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    for name in holds {
        assert!(p.blocks.iter().flat_map(|b| &b.insts).any(|i| i.name() == *name), "{name}");
    }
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
        v.validate(&mut copy).expect("waterfall DXIL");
    }
    dxil
}

#[test]
fn a_pixel_helper_lane_leaves_a_wave_minimum_waterfall() {
    let of = |stage, on| lower::with_helper_reduce(on, || waterfall_dxil(stage));
    // a pixel program: with the switch, the helper lane's select is added and nothing goes
    let (off, on) = (of(HwStage::Ps, false), of(HwStage::Ps, true));
    assert_ne!(off, on, "a helper lane's minimum is its own operand");
    assert!(on.len() >= off.len(), "{} against {}", on.len(), off.len());
    // a compute program has no helper lanes: its reduction stays as it was
    assert_eq!(of(HwStage::Cs, false), of(HwStage::Cs, true));
    // and without the switch the translation is the one before it (the same in two runs)
    assert_eq!(off, of(HwStage::Ps, false));
}

/// The waterfall with its minimum also read as data after the loop (`v_mov_b32 v5, s2`, then
/// a quad read of it into `v0`): the minimum has a third reader.
fn waterfall_min_read_as_data() -> Vec<u32> {
    let mut words = waterfall_min();
    words.pop(); // v_mov_b32 v0, v6
    words.extend([
        vop1(0x001, 5, 2),    // v_mov_b32 v5, s2
        vop1(0x001, 0, 0xFA), // v_mov_b32 v0, v5 quad_perm:[1,0,3,2]
        0xF << 28 | 0xF << 24 | 0xB1 << 8 | 5,
    ]);
    words
}

#[test]
fn a_pixel_helper_lane_leaves_a_waterfall_with_the_waterfall_switch_alone() {
    // larpcity/larp 196630ef (#221): `LARP_HELPER_WATERFALL` gives a helper lane its own operand
    // in the "next distinct value" loop, as `LARP_HELPER_REDUCE` does for every reduction.
    let of = |stage, body: fn() -> Vec<u32>, on| {
        lower::with_helper_reduce(false, || lower::with_helper_waterfall(on, || body_dxil(stage, body(), &WATERFALL[..3])))
    };
    let (off, on) = (of(HwStage::Ps, waterfall_min, false), of(HwStage::Ps, waterfall_min, true));
    assert_ne!(off, on, "a helper lane's waterfall minimum is its own operand");
    // the same as every reduction's (`LARP_HELPER_REDUCE`) in this program, whose one reduction it is
    let every = lower::with_helper_reduce(true, || lower::with_helper_waterfall(false, || waterfall_dxil(HwStage::Ps)));
    assert_eq!(on, every);
    // a compute program has no helper lanes
    assert_eq!(of(HwStage::Cs, waterfall_min, false), of(HwStage::Cs, waterfall_min, true));
    // and without the switch the translation is the one before it
    assert_eq!(off, lower::with_helper_reduce(false, || waterfall_dxil(HwStage::Ps)));
}

#[test]
fn a_waterfall_minimum_read_as_data_keeps_its_wave_result() {
    // The minimum is read after the loop too (by a quad read): quad reads and derivatives must
    // see the wave's result, so nothing changes.
    let of = |on| {
        lower::with_helper_reduce(false, || {
            lower::with_helper_waterfall(on, || body_dxil(HwStage::Ps, waterfall_min_read_as_data(), &WATERFALL))
        })
    };
    assert_eq!(of(false), of(true));
}

/// The title's noise (`v5 = fract(52.982918 * v1)`), then `rest`, which leaves its result in `v0`.
fn noise_then(rest: &[u32]) -> Vec<u32> {
    let mut words = vec![vop2(0x07, 5, 1, 0xFF), lower::NOISE_FACTOR, vop1(0x20, 5, 256 + 5)];
    words.extend(rest);
    words
}

#[test]
fn the_noise_a_pixel_is_dropped_by_is_narrowed_and_no_other() {
    let of = |stage, rest: &[u32], on| lower::with_noise_narrow(on, || body_dxil(stage, noise_then(rest), &["v_fract_f32"]));
    let compare = 0x7C00_0000 | 0x04 << 17 | 2 << 9 | (256 + 5); // v_cmp_gt_f32 vcc, v5, v2
    let only_compared = [compare, vop2(0x01, 0, 3, 128)]; // v_cndmask_b32 v0, 0, v3, vcc
    let also_a_number = [compare, vop2(0x01, 0, 3, 256 + 5)]; // v_cndmask_b32 v0, v5, v3, vcc
    assert_ne!(of(HwStage::Ps, &only_compared, false), of(HwStage::Ps, &only_compared, true));
    assert_eq!(of(HwStage::Ps, &also_a_number, false), of(HwStage::Ps, &also_a_number, true));
    assert_eq!(of(HwStage::Cs, &only_compared, false), of(HwStage::Cs, &only_compared, true));
}
