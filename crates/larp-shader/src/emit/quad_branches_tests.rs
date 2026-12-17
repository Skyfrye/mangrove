//! `LARP_QUAD_BRANCHES` (`lower::quad_branches`): a pixel program's per-lane branches around
//! its samples with implicit derivatives taken by each quad together. The programs and the
//! tests are zeldapkmn/larp d4a104da's (`a_sample_behind_a_lane_branch_has_its_whole_quad`,
//! `..._nested_lane_branches_...`), on this tree's fixture.

use std::collections::HashSet;

use super::container::SigElement;
use super::{lower, validator};
use crate::native::{HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

/// `s_load_dwordx4` (`op` 2) or `s_load_dwordx8` (`op` 3) of `s[dst..]` from the address in
/// `s[base:base+1]`.
const fn s_load(op: u32, dst: u8, base: u8) -> [u32; 2] {
    [0x3D << 26 | op << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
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

const fn vopc(op: u32, vsrc1: u32, src0: u32) -> u32 {
    0x7C00_0000 | op << 17 | vsrc1 << 9 | src0
}

/// The start both programs share: the texture's descriptor (`s[16:23]`, from the address in
/// `s[0:1]`) and the sampler's (`s[24:27]`, from `s[2:3]`), the lane's number in `v4` and as a
/// float in `v5`, and `v8..v11` (what is exported) zero.
fn start() -> Vec<u32> {
    let mut words = vec![s_mov_b32(1, 0x80), s_mov_b32(3, 0x80)];
    words.extend_from_slice(&s_load(3, 16, 0));
    words.extend_from_slice(&s_load(2, 24, 2));
    // v_mbcnt_lo_u32_b32 v4, -1, 0; v_cvt_f32_u32 v5, v4; v8..v11 = 0
    words.extend_from_slice(&vop3(0x365, 4, 193, 128, 128));
    words.push(vop1(0x006, 5, 256 + 4));
    for r in 8..12 {
        words.push(vop1(0x001, r, 128));
    }
    words
}

/// The coordinates (x: half the lane's number, y: 0.5) and the sample with implicit
/// derivatives into `v8..v11`.
fn sample() -> [u32; 4] {
    [
        // v_mul_f32 v6, 0.5, v5; v_mov_b32 v7, 0.5
        vop2(0x08, 6, 5, 240),
        vop1(0x001, 7, 240),
        // image_sample v[8:11], v[6:7], s[16:23], s[24:27] dmask:0xf dim:2D
        0x3C << 26 | 0x20 << 18 | 0xF << 8 | 1 << 3,
        (24 >> 2) << 21 | (16 >> 2) << 16 | 8 << 8 | 6,
    ]
}

/// `s_or_b32 exec_lo, exec_lo, s<saved>`: the end of a branch.
const fn rejoin(saved: u32) -> u32 {
    0x8000_0000 | 0x10 << 23 | 126 << 16 | saved << 8 | 126
}

/// A pixel program (a console wave of 32) that samples a 2D texture behind a branch on its
/// lane's number: lanes 0 and 1 (the top row of the first quad) take it, lanes 2 and 3 do not.
/// It exports v8..v11 (zero where it did not sample).
fn behind_one_branch() -> Vec<u32> {
    let mut words = start();
    // v_cmp_gt_u32 vcc_lo, 2, v4; s_and_saveexec_b32 s28, vcc_lo; s_cbranch_execz +4
    words.push(vopc(0xC4, 4, 130));
    words.push(0xBE80_0000 | 28 << 16 | 0x3C << 8 | 106);
    words.push(0xBF88_0000 | 4);
    words.extend(sample());
    words.push(rejoin(28));
    // exp mrt0 v8, v9, v10, v11 done vm; s_endpgm
    words.extend_from_slice(&[0xF800_180F, 0x0B0A_0908, S_ENDPGM]);
    words
}

/// [`behind_one_branch`] with the branch inside another: lanes 0..2 take the outer one (on
/// lane < 3), lanes 0 and 1 the inner one (on lane < 2), where it samples.
fn behind_nested_branches() -> Vec<u32> {
    let mut words = start();
    // outer: v_cmp_gt_u32 vcc_lo, 3, v4; s_and_saveexec_b32 s29, vcc_lo; s_cbranch_execz +9
    words.push(vopc(0xC4, 4, 131));
    words.push(0xBE80_0000 | 29 << 16 | 0x3C << 8 | 106);
    words.push(0xBF88_0000 | 9);
    // inner: v_cmp_gt_u32 vcc_lo, 2, v4; s_and_saveexec_b32 s28, vcc_lo; s_cbranch_execz +4
    words.push(vopc(0xC4, 4, 130));
    words.push(0xBE80_0000 | 28 << 16 | 0x3C << 8 | 106);
    words.push(0xBF88_0000 | 4);
    words.extend(sample());
    words.push(rejoin(28));
    words.push(rejoin(29));
    words.extend_from_slice(&[0xF800_180F, 0x0B0A_0908, S_ENDPGM]);
    words
}

fn native(words: &[u32]) -> NativeProgram {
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
    NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 16,
        layout: vec![table(0, 0), table(2, 1)],
        used: vec![used(ResourceType::Srv, 8, 0, 0), used(ResourceType::Sampler, 4, 2, 1)],
        io: StageIo::Ps { inputs: Vec::new(), input_addr: 0, db_shader_control: 0, cb_shader_mask: 0xF, patches: Vec::new() },
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// The program lowered with the structure `st`, the branches `quad` taken by the quad: its
/// DXIL (checked by the validator where there is one) and the branches the quad took.
fn lower_ps(p: &ir::Program, native: &NativeProgram, st: &structure::Structured, quad: &HashSet<usize>) -> (Vec<u8>, u32) {
    let res = resource::track(p, &native.layout, native.stage, Some(st)).expect("resource::track");
    let stage_io = io::raise(p, native).expect("io::raise");
    let target = SigElement {
        name: "SV_Target".into(),
        index: 0,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 15,
        half: false,
    };
    lower::take_quad_wide();
    let dxil = lower::with_quad_form(quad, || {
        lower::lower(&lower::Parts {
            native,
            p,
            st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: vec![target],
            prims: Vec::new(),
            mesh_stride: 0,
        })
    })
    .expect("lower")
    .dxil;
    let taken = lower::take_quad_wide();
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = dxil.clone();
        v.validate(&mut copy).expect("valid DXIL");
    }
    (dxil, taken)
}

fn sample_block(p: &ir::Program) -> usize {
    p.blocks.iter().position(|b| b.insts.iter().any(|i| i.name() == "image_sample")).expect("the sample")
}

#[test]
fn a_sample_behind_a_lane_branch_has_its_whole_quad() {
    // The console's sampler takes the derivatives from the quad's four lanes; a branch that
    // leaves some of them out brings them back for the sample (whole-quad mode). As a branch
    // on each lane's own bit, the lanes left out are not there, and the host's derivatives
    // read lanes that do not run: another level (2×2 specks on the title's road, whose layers
    // it samples behind branches on their weights).
    let words = behind_one_branch();
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let at = sample_block(&p);
    let per_lane = structure::structure(&p).expect("structure");
    assert!(!lower::quad_blocks(&per_lane).expect("quad_blocks")[at], "per lane, the quad is apart at the sample");
    let branches = lower::branches_apart_quads(&p, &per_lane).expect("branches");
    assert_eq!(branches.len(), 1, "one branch keeps the quad apart: {branches:?}");
    let (together, wide) = super::quads_together(&p, &per_lane).expect("taken by the quad");
    assert_eq!(wide.len(), 1);
    assert!(lower::quad_blocks(&together).expect("quad_blocks")[at], "taken by the quad, the quad is whole at the sample");
    // The quad decides with quad reads of each lane's bit; the sample is still made, with
    // implicit derivatives, now where the whole quad is.
    let (quad, taken) = lower_ps(&p, &native, &together, &wide);
    assert_eq!(taken, 1, "one branch taken by the quad");
    // Per lane (as before): no branch taken by the quad, another program.
    let (lane, taken) = lower_ps(&p, &native, &per_lane, &HashSet::new());
    assert_eq!(taken, 0);
    assert_ne!(quad, lane);
    // and the per-lane lowering is the one it was (the same in two runs)
    assert_eq!(lane, lower_ps(&p, &native, &per_lane, &HashSet::new()).0);
}

#[test]
fn a_sample_behind_nested_lane_branches_has_its_whole_quad() {
    // Both branches keep the quad apart at the sample; both are taken by the quad, the outer
    // one bringing the inner one's quad there whole.
    let words = behind_nested_branches();
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let at = sample_block(&p);
    let per_lane = structure::structure(&p).expect("structure");
    assert!(!lower::quad_blocks(&per_lane).expect("quad_blocks")[at]);
    let (together, wide) = super::quads_together(&p, &per_lane).expect("taken by the quad");
    assert_eq!(wide.len(), 2, "both branches: {wide:?}");
    assert!(lower::quad_blocks(&together).expect("quad_blocks")[at]);
    let (_, taken) = lower_ps(&p, &native, &together, &wide);
    assert_eq!(taken, 2, "two branches taken by the quad");
}

#[test]
fn a_program_without_such_a_branch_has_no_quad_form() {
    // The sample outside any branch: nothing to take by the quad, the program as it was.
    let mut words = start();
    words.extend(sample());
    words.extend_from_slice(&[0xF800_180F, 0x0B0A_0908, S_ENDPGM]);
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let per_lane = structure::structure(&p).expect("structure");
    assert_eq!(lower::branches_apart_quads(&p, &per_lane), Some(Vec::new()));
    assert!(super::quads_together(&p, &per_lane).is_none());
}

#[test]
fn the_switch_is_off_by_default() {
    assert!(lower::with_quad_branches(false, || !lower::quad_branches()));
    assert!(lower::with_quad_branches(true, lower::quad_branches));
    if std::env::var_os("LARP_QUAD_BRANCHES").is_none() {
        assert!(!lower::quad_branches());
    }
}
