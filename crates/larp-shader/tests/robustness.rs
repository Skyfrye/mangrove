//! Robustness on synthetic input (no game data): every public entry point that takes a
//! container, a part or code returns (Ok or Err) without panicking or hanging, on empty input,
//! random bytes (fixed seeds), DXBC headers with garbage counts, offsets and sizes,
//! truncations at every length of small containers built here from the formats (`dxbc.rs`,
//! `dxil.rs`, `native.rs`), and hand-made native programs, sound and malformed.
//!
//! Each input runs on a thread of its own with the default 2 MiB stack and a timeout (a hang
//! fails the test). A stack overflow or an abort ends the test process, which fails it too.
//! An input that fails is kept out of the tests that must pass, in an `#[ignore]`d test of its
//! own that names where it fails (none is left).

mod support;

use std::time::Duration;

use larp_shader::{Container, DxilProgram, HwStage, emit, gfx10, native_programs};
use support::*;

/// Per input (every entry point, the translations twice): far more than a small program
/// takes in a debug build.
const TIMEOUT: Duration = Duration::from_secs(120);

/// Every public entry point that takes bytes, on `bytes`: the panics, as `<entry>: <panic>`.
fn entries(bytes: &[u8]) -> Vec<String> {
    let mut failures = Vec::new();
    let mut check = |name: &str, f: &dyn Fn()| {
        if let Err(p) = catching(f) {
            failures.push(format!("{name}: {p}"));
        }
    };
    check("Container::parse", &|| {
        if let Ok(c) = Container::parse(bytes) {
            for part in &c.parts {
                let _ = native_programs(part.data);
                let _ = DxilProgram::parse(part.data).map(|p| p.xbox_extras());
            }
        }
    });
    check("native_programs", &|| {
        let _ = native_programs(bytes).map(|ps| ps.iter().map(|p| p.patched_code()).count());
    });
    check("DxilProgram::parse", &|| {
        let _ = DxilProgram::parse(bytes).map(|p| (p.is_standard_layout(), p.xbox_extras()));
    });
    check("gfx10::decode", &|| {
        let _ = gfx10::decode(bytes);
    });
    check("container_digest", &|| {
        let _ = emit::container_digest(bytes);
    });
    check("differs_by_diagnostics", &|| {
        let _ = emit::differs_by_diagnostics(bytes);
    });
    check("live_quad_kills", &|| {
        let _ = emit::live_quad_kills(bytes);
    });
    check("lane_reads", &|| {
        let _ = emit::lane_reads(bytes);
    });
    check("quad_mask_ps", &|| {
        let _ = emit::quad_mask_ps(bytes);
    });
    check("translate", &|| {
        let _ = emit::translate(bytes);
        let _ = emit::live_quads_fell_back();
        let _ = emit::live_quads_lowered();
    });
    check("translate_quad_masked", &|| {
        let _ = emit::translate_quad_masked(bytes);
    });
    failures
}

/// Every input through [`entries`], each on a guarded thread; fails with the list of inputs
/// that panicked or hung.
fn check_inputs(what: &str, inputs: Vec<(String, Vec<u8>)>) {
    host_nv();
    let count = inputs.len();
    let started = std::time::Instant::now();
    let mut failures = Vec::new();
    for (name, bytes) in inputs {
        match guarded(STACK, TIMEOUT, move || entries(&bytes)) {
            Outcome::Done(f) => failures.extend(f.into_iter().map(|f| format!("{name}: {f}"))),
            other => failures.push(format!("{name}: {}", other.failure().unwrap_or_default())),
        }
    }
    println!("{what}: {count} inputs in {:.1} s", started.elapsed().as_secs_f64());
    assert!(failures.is_empty(), "{what}: {} failures:\n{}", failures.len(), failures.join("\n"));
}

/// `translate` and `translate_quad_masked` of one container, guarded: the two results'
/// statuses (for the tests that look at them).
fn translated(bytes: &[u8]) -> Outcome<(Translated, Translated)> {
    host_nv();
    let bytes = bytes.to_vec();
    guarded(STACK, TIMEOUT, move || {
        (Translated::of(emit::translate(&bytes)), Translated::of(emit::translate_quad_masked(&bytes)))
    })
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

// ---------------------------------------------------------------------------------------------
// The programs built here

/// A container of `programs` whose `FSSM` image `edit` changed first (the image as built,
/// and where each program's record and code lie in it).
fn with_image(
    programs: &[Native],
    isg1: &[u8],
    osg1: &[u8],
    edit: impl FnOnce(&mut Vec<u8>, &[(usize, usize)]),
) -> Vec<u8> {
    let (mut image, places) = fssm(programs);
    edit(&mut image, &places);
    let part = dxil_part(kind_of(programs[0].stage), &[(0x0d, xbch(&image))]);
    let mut parts: Vec<(&[u8; 4], &[u8])> = Vec::new();
    if !isg1.is_empty() {
        parts.push((b"ISG1", isg1));
    }
    if !osg1.is_empty() {
        parts.push((b"OSG1", osg1));
    }
    parts.push((b"DXIL", &part));
    dxbc(&parts)
}

// ---------------------------------------------------------------------------------------------
// The tests

#[test]
fn empty_input_returns() {
    check_inputs("empty", vec![("empty".into(), Vec::new())]);
}

#[test]
fn random_bytes_return() {
    let mut inputs = Vec::new();
    for seed in 0..200u64 {
        let mut rng = Rng::new(seed);
        let len = if seed < 64 { seed as usize } else { rng.below(4096) };
        inputs.push((format!("random seed {seed} len {len}"), rng.bytes(len)));
    }
    // With the DXBC magic and a size that agrees: the part table is read.
    for seed in 0..200u64 {
        let mut rng = Rng::new(1000 + seed);
        let len = 0x20 + rng.below(2048);
        let mut b = rng.bytes(len);
        b[0..4].copy_from_slice(b"DXBC");
        put32(&mut b, 0x18, len as u32);
        put32(&mut b, 0x1C, rng.below(8) as u32);
        let count = (len - 0x20) / 4;
        for i in 0..count.min(8) {
            put32(&mut b, 0x20 + 4 * i, rng.below(len) as u32);
        }
        inputs.push((format!("random DXBC seed {seed} len {len}"), b));
    }
    check_inputs("random bytes", inputs);
}

#[test]
fn dxbc_headers_return() {
    let mut inputs = Vec::new();
    let (_, sound) = minimal_containers().remove(0);
    let len = sound.len() as u32;
    // the header alone, with every count of parts and size
    for count in [0, 1, 2, 255, 256, 257, 0x7FFF_FFFF, u32::MAX] {
        for total in [0, 0x1F, 0x20, 0x24, 0x40, u32::MAX] {
            let mut b = vec![0u8; 0x40];
            b[0..4].copy_from_slice(b"DXBC");
            put32(&mut b, 0x18, total);
            put32(&mut b, 0x1C, count);
            inputs.push((format!("header count {count:#x} total {total:#x}"), b));
        }
    }
    // a sound container with its header's fields changed
    for count in [0, 2, 255, 256, 257, u32::MAX] {
        let mut b = sound.clone();
        put32(&mut b, 0x1C, count);
        inputs.push((format!("part count {count:#x}"), b));
    }
    for total in [0, 0x1F, 0x20, len - 1, len + 1, u32::MAX] {
        let mut b = sound.clone();
        put32(&mut b, 0x18, total);
        inputs.push((format!("total size {total:#x}"), b));
    }
    for offset in [0, 0x1F, 0x20, 0x24, len - 8, len - 4, len - 1, len, u32::MAX - 7, u32::MAX - 3, u32::MAX] {
        let mut b = sound.clone();
        put32(&mut b, 0x20, offset);
        inputs.push((format!("part offset {offset:#x}"), b));
    }
    let part_size = u32::from_le_bytes(sound[0x28..0x2C].try_into().unwrap());
    for size in [0, 1, 0x18, part_size - 1, part_size + 1, 0x7FFF_FFFF, u32::MAX - 7, u32::MAX] {
        let mut b = sound.clone();
        put32(&mut b, 0x28, size);
        inputs.push((format!("part size {size:#x}"), b));
    }
    // parts that overlap the header, each other, or are named twice
    let part = sound[0x24..].to_vec();
    let mut twice = dxbc(&[(b"DXIL", &part[8..]), (b"DXIL", &part[8..])]);
    put32(&mut twice, 0x24, 0x28);
    inputs.push(("the same part twice".into(), twice));
    inputs.push(("a STAT part only".into(), dxbc(&[(b"STAT", &part[8..])])));
    inputs.push(("an empty DXIL part".into(), dxbc(&[(b"DXIL", &[])])));
    inputs.push(("empty parts".into(), dxbc(&[(b"ISG1", &[]), (b"OSG1", &[]), (b"PSV0", &[]), (b"DXIL", &[])])));
    check_inputs("DXBC headers", inputs);
}

#[test]
fn truncated_containers_return() {
    let mut inputs = Vec::new();
    for (name, sound) in minimal_containers() {
        for len in 0..sound.len() {
            inputs.push((format!("{name} cut at {len}"), sound[..len].to_vec()));
            // with the header's size made to agree, so the part table is read
            if len >= 0x20 {
                let mut b = sound[..len].to_vec();
                put32(&mut b, 0x18, len as u32);
                inputs.push((format!("{name} cut at {len}, size agreeing"), b));
            }
        }
    }
    check_inputs("truncated containers", inputs);
}

#[test]
fn truncated_parts_return() {
    let mut inputs = Vec::new();
    for (name, programs, isg1, osg1) in minimal_programs() {
        let (image, places) = fssm(&programs);
        let blob = xbch(&image);
        let part = dxil_part(kind_of(programs[0].stage), &[(0x0d, blob.clone())]);
        // the DXIL part cut, the container around it sound
        for len in 0..part.len() {
            inputs.push((format!("{name} DXIL part cut at {len}"), dxbc(&[(b"DXIL", &part[..len])])));
        }
        // the XBCH blob cut, the index saying so
        for len in 0..blob.len() {
            let part = dxil_part(kind_of(programs[0].stage), &[(0x0d, blob[..len].to_vec())]);
            inputs.push((format!("{name} XBCH cut at {len}"), dxbc(&[(b"DXIL", &part)])));
        }
        // the FSSM image cut, its sizes saying so
        for len in (0..image.len()).step_by(3).chain([image.len() - 1]) {
            let mut cut = image[..len].to_vec();
            if len >= 0x10 {
                put64(&mut cut, 8, len as u64 - 0x10);
            }
            let part = dxil_part(kind_of(programs[0].stage), &[(0x0d, xbch(&cut))]);
            inputs.push((format!("{name} FSSM cut at {len}"), dxbc(&[(b"DXIL", &part)])));
        }
        // the code cut (its size in the record), every byte
        let (record, _) = places[0];
        let code_len = 4 * programs[0].code.len();
        for len in 0..code_len {
            let b = with_image(&programs, &isg1, &osg1, |img, _| put64(img, record + 8, len as u64));
            inputs.push((format!("{name} code cut at {len}"), b));
        }
    }
    check_inputs("truncated parts", inputs);
}

#[test]
fn malformed_indexes_return() {
    let mut inputs = Vec::new();
    for (name, programs, isg1, osg1) in minimal_programs() {
        let (image, _) = fssm(&programs);
        let blob = xbch(&image);
        let kind = kind_of(programs[0].stage);
        let part = dxil_part(kind, &[(0x0d, blob.clone())]);
        let wrap = |part: &[u8]| {
            let mut parts: Vec<(&[u8; 4], &[u8])> = Vec::new();
            if !isg1.is_empty() {
                parts.push((b"ISG1", &isg1));
            }
            if !osg1.is_empty() {
                parts.push((b"OSG1", &osg1));
            }
            parts.push((b"DXIL", part));
            dxbc(&parts)
        };
        let plen = part.len() as u32;
        // the program header
        for (at, values) in [
            (0x00, vec![0, 0xFFFF_0065, u32::MAX]),
            (0x04, vec![0, 1, 5, 6, plen / 4 - 1, plen / 4 + 1, u32::MAX / 4, u32::MAX]),
            (0x0C, vec![0, u32::MAX]),
            (0x10, vec![0, 15, 16, plen, u32::MAX - 8, u32::MAX]),
            (0x14, vec![0, 3, plen, u32::MAX]),
            // the XDAT index: count, then the entry's kind, offset, size
            (0x1C, vec![0, 2, 64, 65, u32::MAX]),
            (0x24, vec![0, 0x07, 0x0c, 0x0e, u32::MAX]),
            (0x28, vec![0, 0x18, plen - 1, plen, u32::MAX - 3, u32::MAX]),
            (0x2C, vec![0, 1, 0x17, 0x18, plen, u32::MAX]),
        ] {
            for v in values {
                let mut p = part.clone();
                put32(&mut p, at, v);
                inputs.push((format!("{name} DXIL {at:#x} = {v:#x}"), wrap(&p)));
            }
        }
        // two native entries (both programs read), and many
        let two = dxil_part(kind, &[(0x0d, blob.clone()), (0x0d, blob.clone())]);
        inputs.push((format!("{name} two native blobs"), wrap(&two)));
        let many: Vec<(u32, Vec<u8>)> = (0..64).map(|i| (if i % 2 == 0 { 0x0a } else { 0x0d }, blob.clone())).collect();
        inputs.push((format!("{name} 64 index entries"), wrap(&dxil_part(kind, &many))));
        // the XBCH header: version, packed and unpacked sizes
        let stream = (blob.len() - 0x18) as u64;
        let unpacked = image.len() as u64;
        for (at, values) in [
            (0x04usize, vec![2u64, 4, u64::from(u32::MAX)]),
            (0x08, vec![0, 1, stream - 1, stream + 1, u64::MAX]),
            (0x10, vec![0, 1, unpacked - 1, unpacked + 1, 16 << 20, (16 << 20) + 1, u64::MAX]),
        ] {
            for v in values {
                let mut b = blob.clone();
                if at == 0x04 {
                    put32(&mut b, at, v as u32);
                } else {
                    put64(&mut b, at, v);
                }
                inputs.push((format!("{name} XBCH {at:#x} = {v:#x}"), wrap(&dxil_part(kind, &[(0x0d, b)]))));
            }
        }
        // the zlib stream: header, block header, check value
        for (at, v) in [(0x18, 0x00u8), (0x19, 0xFF), (0x1A, 0x00), (0x1A, 0x02), (0x1A, 0x07), (0x1B, 0x00), (0x1D, 0x00)] {
            let mut b = blob.clone();
            b[at] = v;
            inputs.push((format!("{name} zlib byte {at:#x} = {v:#x}"), wrap(&dxil_part(kind, &[(0x0d, b)]))));
        }
        let mut b = blob.clone();
        let last = b.len() - 1;
        b[last] ^= 1;
        inputs.push((format!("{name} zlib check value wrong"), wrap(&dxil_part(kind, &[(0x0d, b)]))));
        // the FSSM header: magic, version, payload size, slot count, slot offsets
        let payload = image.len() as u64 - 0x10;
        for (at, values) in [
            (0x00usize, vec![0u64]),
            (0x04, vec![0x100, 0x102]),
            (0x08, vec![0, payload - 1, payload + 1, u64::MAX]),
            (0x10, vec![0, 5, 7, u64::MAX]),
        ] {
            for v in values {
                let b = with_image(&programs, &isg1, &osg1, |img, _| {
                    if at <= 0x04 {
                        put32(img, at, v as u32);
                    } else {
                        put64(img, at, v);
                    }
                });
                inputs.push((format!("{name} FSSM {at:#x} = {v:#x}"), b));
            }
        }
        for slot in (0x08..PAYLOAD_HEADER).step_by(8) {
            for v in [0, 0x54, payload - 0x54, payload - 0x53, payload, u64::MAX - 0x53, u64::MAX] {
                let b = with_image(&programs, &isg1, &osg1, |img, _| put64(img, 0x10 + slot, v));
                inputs.push((format!("{name} FSSM slot {slot:#x} = {v:#x}"), b));
            }
        }
    }
    check_inputs("malformed indexes", inputs);
}

#[test]
fn malformed_records_return() {
    let mut inputs = Vec::new();
    for (name, programs, isg1, osg1) in minimal_programs() {
        let (image, _) = fssm(&programs);
        let payload = image.len() as u64 - 0x10;
        // the record's 64-bit offsets and sizes
        for (at, values) in [
            (0x00usize, vec![0u64, 1, 3, payload - 4, payload, u64::MAX - 3, u64::MAX]),
            (0x08, vec![0, 1, 3, 8, payload, u64::MAX - 3, u64::MAX]),
            (0x28, vec![0, payload - 19, payload, u64::MAX]),
            (0x30, vec![0, payload - 19, payload, u64::MAX]),
        ] {
            for v in values {
                let b = with_image(&programs, &isg1, &osg1, |img, places| put64(img, places[0].0 + at, v));
                inputs.push((format!("{name} record {at:#x} = {v:#x}"), b));
            }
        }
        // its 32-bit fields: flags, root table counts, LDS bytes, registers
        for (at, values) in [
            (0x14usize, vec![0u32, 0x20, u32::MAX]),
            (0x38, vec![1, 2, 1000, u32::MAX]),
            (0x3c, vec![1, 2, 1000, u32::MAX]),
            // (u32::MAX: `a_mesh_program_with_huge_lds_returns`)
            (0x4c, vec![1, 0x1_0000, 0x10_0000]),
            (0x50, vec![0, 1, 255, 256, 257, 0x3FF, u32::MAX]),
        ] {
            for v in values {
                let b = with_image(&programs, &isg1, &osg1, |img, places| put32(img, places[0].0 + at, v));
                inputs.push((format!("{name} record {at:#x} = {v:#x}"), b));
            }
        }
        // every other byte of the record, flipped
        for at in 0..RECORD_SIZE {
            let b = with_image(&programs, &isg1, &osg1, |img, places| img[places[0].0 + at] ^= 0xFF);
            inputs.push((format!("{name} record byte {at:#x} flipped"), b));
        }
    }
    check_inputs("malformed records", inputs);
}

/// The stage data fields `native.rs` reads, for `stage`: offset after the record, values.
fn stage_fields(stage: HwStage) -> Vec<(usize, Vec<u32>)> {
    let counts = vec![1, 2, 32, 33, u32::MAX];
    match stage {
        HwStage::Cs => vec![
            (0x24, vec![0, 0x3E, 0x780, 0x800, 0x1FF_8000, u32::MAX]),
            (0x28, vec![0, 1, 32, 1024, 1025, u32::MAX]),
            // (products past u32::MAX: `a_huge_thread_group_returns`)
            (0x2c, vec![0, 2, 1024, 0xFFFF]),
            (0x30, vec![0, 2, 64]),
        ],
        HwStage::Ps => vec![
            (0x124, counts),
            (0x134, vec![0, 1, 0x7F, 0xFFFF, u32::MAX]),
            (0x138, vec![1, 0x10, 0x40, u32::MAX]),
            (0x148, vec![1, 2, 10, 11, u32::MAX]),
            (0x14c, vec![0, 1, 5, 6, 7, u32::MAX - 1]),
            (0x14c + 404, vec![0, 6]),
            (0x14c + 7 * 404, vec![0, 6]),
        ],
        HwStage::Vs => vec![(0xc4, counts.clone()), (0x188, counts)],
        HwStage::Ms => vec![(0x188, counts), (0x194, vec![1, u32::MAX]), (0x448, vec![0, 1, 256, 0xFFFF_FFFF]), (0x44c, vec![0, 0xFF00_0000, u32::MAX])],
        _ => Vec::new(),
    }
}

#[test]
fn malformed_stage_data_returns() {
    let mut inputs = Vec::new();
    for (name, programs, isg1, osg1) in minimal_programs() {
        let stage = programs[0].stage;
        for (at, values) in stage_fields(stage) {
            for v in values {
                let mut p = programs.clone();
                put32(&mut p[0].stage_data, at, v);
                // with entries that are all ones up to the count read
                for fill in [0x00u8, 0xFF] {
                    let mut p = p.clone();
                    // (compute: the thread-group size, `a_huge_thread_group_returns`)
                    if fill != 0 && stage != HwStage::Cs {
                        for b in p[0].stage_data[0x24..0x124.min(stage_data_len(stage))].iter_mut() {
                            *b = fill;
                        }
                    }
                    inputs.push((format!("{name} stage data {at:#x} = {v:#x}, entries {fill:#x}"), container_of(&p, &isg1, &osg1)));
                }
            }
        }
        // root tables of every root and resource type
        for kind in [0u8, 1, 3, 4, 5, 6, 7, 0xFF] {
            let mut p = programs.clone();
            let mut layout = [0u8; 20];
            layout[0] = kind;
            layout[8] = 2;
            p[0].layout = vec![layout; 3];
            let mut used = [0u8; 20];
            used[0] = kind % 5;
            used[1] = kind;
            used[16] = 8;
            p[0].used = vec![used; 3];
            inputs.push((format!("{name} root tables of type {kind:#x}"), container_of(&p, &isg1, &osg1)));
            let mut garbage = programs.clone();
            // (from 0x40 on, SGPR counts that overflow: `a_root_layout_entry_of_huge_size_returns`)
            let kind = kind.min(0x3F);
            garbage[0].layout = vec![[kind; 20]; 2];
            garbage[0].used = vec![[kind; 20]; 2];
            inputs.push((format!("{name} root tables all {kind:#x}"), container_of(&garbage, &isg1, &osg1)));
        }
        // the stage data cut short (the record at the end of the image)
        for cut in [0, 1, 0x24, 0x28, stage_data_len(stage) / 2, stage_data_len(stage).saturating_sub(1)] {
            let mut p = programs.clone();
            p[0].stage_data.truncate(cut);
            inputs.push((format!("{name} stage data cut at {cut:#x}"), container_of(&p, &isg1, &osg1)));
        }
    }
    check_inputs("malformed stage data", inputs);
}

/// Code sequences that are not sound programs.
fn malformed_code() -> Vec<(&'static str, Vec<u32>)> {
    let mut nops = vec![S_NOP; 4096];
    nops.push(S_ENDPGM);
    vec![
        ("no code", vec![]),
        ("falls off the end", vec![S_NOP]),
        ("loops forever", vec![s_branch(-1)]),
        ("loops forever after a test", vec![s_cmp_eq_u32(0x80, 0x80), s_cbranch_scc0(-2), s_branch(-3)]),
        ("branches past the end", vec![s_branch(100), S_ENDPGM]),
        ("branches before the start", vec![s_branch(-100), S_ENDPGM]),
        ("branches into a literal", vec![s_branch(1), s_mov_b32(0, 0xFF), 0xBF81_0000, S_ENDPGM]),
        ("branches to its own literal", vec![s_mov_b32(0, 0xFF), s_branch(-2), S_ENDPGM]),
        ("a literal past the end", vec![s_mov_b32(0, 0xFF)]),
        ("a two-dword instruction past the end", vec![EXP_MRT0_DONE[0]]),
        ("an unknown encoding", vec![0xFFFF_FFFF, S_ENDPGM]),
        ("a reserved FLAT segment", vec![0xDC00_C000, 0, S_ENDPGM]),
        ("an unknown SOPP opcode", vec![0xBFFF_0000, S_ENDPGM]),
        ("an unknown VOP1 opcode", vec![0x7E00_FE00, S_ENDPGM]),
        ("a conditional branch to the end", vec![s_cmp_eq_u32(0x80, 0x81), s_cbranch_scc0(0), S_ENDPGM]),
        ("two ends", vec![s_cmp_eq_u32(0x80, 0x81), s_cbranch_scc0(1), S_ENDPGM, S_ENDPGM]),
        ("an indirect jump", vec![0xBE80_2000, S_ENDPGM]),
        ("a far jump out of the code", vec![0xBE80_1F00, 0x8000_FF00, 0x0010_0000, 0x8201_8001, 0xBE80_2000, S_ENDPGM]),
        ("a call", vec![0xBB00_0001, S_ENDPGM, S_ENDPGM]),
        ("an export with no target written", vec![0xF800_0800, 0, S_ENDPGM]),
        ("exports to every target", vec![0xF800_000F, 0x0302_0100, 0xF800_08FF, 0x0302_0100, 0xF800_1F0F, 0, S_ENDPGM]),
        ("reads past its VGPRs", vec![v_mov_b32(0, 256 + 255), S_ENDPGM]),
        ("writes past its VGPRs", vec![v_mov_b32(255, 0x80), S_ENDPGM]),
        ("4096 nops", nops),
    ]
}

#[test]
fn malformed_code_returns() {
    let mut inputs = Vec::new();
    for (name, programs, isg1, osg1) in minimal_programs() {
        for (what, code) in malformed_code() {
            let mut p = programs.clone();
            p[0].code = code;
            inputs.push((format!("{name}: {what}"), container_of(&p, &isg1, &osg1)));
        }
        // code whose size is no multiple of 4
        for extra in 1..4 {
            let b = with_image(&programs, &isg1, &osg1, |img, places| {
                let size = u64::from_le_bytes(img[places[0].0 + 8..places[0].0 + 16].try_into().unwrap());
                put64(img, places[0].0 + 8, size + extra);
                img.extend([0; 4]);
                let payload = img.len() as u64 - 0x10;
                put64(img, 8, payload);
            });
            inputs.push((format!("{name}: code size + {extra}"), b));
        }
    }
    check_inputs("malformed code", inputs);
}

#[test]
fn random_code_returns() {
    let mut inputs = Vec::new();
    for (name, programs, isg1, osg1) in minimal_programs() {
        for seed in 0..40u64 {
            let mut rng = Rng::new(seed * 7919 + name.len() as u64);
            let n = 1 + rng.below(12);
            let mut code: Vec<u32> = (0..n).map(|_| rng.next_u32()).collect();
            code.push(S_ENDPGM);
            let mut p = programs.clone();
            p[0].code = code;
            inputs.push((format!("{name}: random code seed {seed}"), container_of(&p, &isg1, &osg1)));
        }
    }
    check_inputs("random code", inputs);
}

#[test]
fn random_code_decodes_or_fails() {
    // the decoder alone on many more random programs (cheap)
    let mut failures = Vec::new();
    for seed in 0..2000u64 {
        let mut rng = Rng::new(seed);
        let n = rng.below(64);
        let code: Vec<u8> = (0..n).flat_map(|_| rng.next_u32().to_le_bytes()).collect();
        if let Err(p) = catching(|| gfx10::decode(&code).map(|list| list.iter().map(|i| i.name()).count())) {
            failures.push(format!("seed {seed}: {p}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn malformed_signatures_return() {
    let mut inputs = Vec::new();
    let progs = minimal_programs();
    let (_, ps, ps_in, ps_out) = &progs[2];
    let (_, vs, _, vs_out) = &progs[3];
    let target = |mask: u8, register: u32, system_value: u32, component: u32| {
        signature(&[Sig { name: "SV_Target", index: 0, system_value, component, register, mask }])
    };
    // (0xFF: `a_signature_row_of_eight_channels_returns`)
    for mask in [0u8, 1, 3, 0x7, 0xE, 0x10, 0xF0, 0x7F] {
        inputs.push((format!("ps target mask {mask:#x}"), container_of(ps, ps_in, &target(mask, 0, 64, 3))));
    }
    for register in [1, 7, 8, 1000, u32::MAX] {
        inputs.push((format!("ps target register {register:#x}"), container_of(ps, ps_in, &target(0xF, register, 64, 3))));
    }
    for sv in [0, 1, 65, 66, 67, 70, 9, 999] {
        inputs.push((format!("ps target system value {sv}"), container_of(ps, ps_in, &target(0xF, 0, sv, 3))));
    }
    for comp in [0, 1, 2, 4, 5, 6, 7, 8, u32::MAX] {
        inputs.push((format!("ps target component type {comp}"), container_of(ps, ps_in, &target(0xF, 0, 64, comp))));
    }
    // rows of another stream, of minimum precision; a name out of bounds; fewer rows than
    // counted; no signature at all
    for (at, v) in [(8usize, 1u32), (8 + 28, 1), (8 + 4, 0xFFFF), (8 + 4, u32::MAX)] {
        let mut s = ps_out.clone();
        put32(&mut s, at, v);
        inputs.push((format!("ps output signature {at:#x} = {v:#x}"), container_of(ps, ps_in, &s)));
    }
    for count in [2u32, 3, 64] {
        let mut s = ps_out.clone();
        put32(&mut s, 0, count);
        inputs.push((format!("ps output signature count {count}"), container_of(ps, ps_in, &s)));
        let mut s = ps_in.clone();
        put32(&mut s, 0, count);
        inputs.push((format!("ps input signature count {count}"), container_of(ps, &s, ps_out)));
    }
    for base in [0u32, 4, 0x1000, u32::MAX - 31] {
        let mut s = ps_out.clone();
        put32(&mut s, 4, base);
        inputs.push((format!("ps output signature base {base:#x}"), container_of(ps, ps_in, &s)));
    }
    inputs.push(("ps without signatures".into(), container_of(ps, &[], &[])));
    inputs.push(("vs without signatures".into(), container_of(vs, &[], &[])));
    for mask in [0u8, 1, 0x7, 0xF0] {
        let pos = signature(&[Sig { name: "SV_Position", index: 0, system_value: 1, component: 3, register: 0, mask }]);
        inputs.push((format!("vs position mask {mask:#x}"), container_of(vs, &[], &pos)));
    }
    let _ = vs_out;
    // signature parts cut at every length
    for len in 0..ps_out.len() {
        inputs.push((format!("ps output signature cut at {len}"), container_of(ps, ps_in, &ps_out[..len])));
    }
    check_inputs("malformed signatures", inputs);
}

#[test]
fn minimal_programs_translate_the_same_twice() {
    // Not a promise that they translate: that whatever they give, they give it again.
    for (name, bytes) in minimal_containers() {
        let first = translated(&bytes);
        let second = translated(&bytes);
        match (&first, &second) {
            (Outcome::Done((n1, q1)), Outcome::Done((n2, q2))) => {
                println!("{name}: normal {}; quad {}", n1.short(), q1.short());
                assert_eq!(n1, n2, "{name}: normal translation differs between two runs");
                assert_eq!(q1, q2, "{name}: quad mask variant differs between two runs");
            }
            _ => panic!("{name}: {:?} / {:?}", first.failure(), second.failure()),
        }
    }
}

#[test]
fn a_huge_signature_count_returns() {
    // OSG1 claiming u32::MAX rows: `emit::signature` once reserved room for that many
    // elements before reading one, and an allocation failure aborts the process.
    let mut osg1 = signature(&[Sig { name: "SV_Position", index: 0, system_value: 1, component: 3, register: 0, mask: 0xF }]);
    put32(&mut osg1, 0, u32::MAX);
    check_inputs("a huge signature count", vec![("OSG1 of u32::MAX rows".into(), dxbc(&[(b"OSG1", &osg1)]))]);
}

// Arithmetic overflow checks of a debug build (a release build wrapped the value and went on).
// All return now. The emitter refuses eight channels and the mesh program's LDS. The lowering
// refuses a thread group of 2^32 threads or more (one with a size of 0 has no threads and is
// lowered, whatever its other sizes: where the lowering multiplies them it counts such a
// group as 0 threads, or takes a plane of it mod 2^32), and user data read at dword 16384 or
// beyond (a host word placed behind a layout entry that ends there or past it); a layout
// entry ending past 16384 that no read reaches beyond is lowered. A spilled user-data table
// (`spill.rs`) takes an entry of any size.

/// Eight channels (refused), and masks past the fourth channel that are finished as before.
#[test]
fn a_signature_row_of_eight_channels_returns() {
    let progs = minimal_programs();
    let (_, ps, ps_in, _) = &progs[2];
    let mut inputs = Vec::new();
    for mask in [0xFF, 0x1F, 0x30, 0xF0] {
        let target = signature(&[Sig { name: "SV_Target", index: 0, system_value: 64, component: 3, register: 0, mask }]);
        inputs.push((format!("ps target mask {mask:#x}"), container_of(ps, ps_in, &target)));
    }
    check_inputs("eight channels", inputs.clone());
    // What they give: bytes past the fourth channel, a refusal for eight.
    for (name, bytes) in inputs {
        let Outcome::Done((normal, quad)) = translated(&bytes) else { panic!("{name}: returned above") };
        for t in [&normal, &quad] {
            if name.ends_with("0xff") {
                assert!(t.status.starts_with("err:") && t.encoded.is_none(), "{name}: {}", t.short());
            } else {
                assert!(t.status == "ok" && t.encoded_len() > 0, "{name}: {}", t.short());
            }
        }
    }
}

#[test]
fn a_huge_thread_group_returns() {
    let mut inputs = Vec::new();
    // (a size of 0 is a group of no threads, whatever the others: in either order)
    for threads in [[64, u32::MAX, 1], [0x1_0000, 0x1_0000, 1], [u32::MAX; 3], [0x1_0000, 0x1_0000, 0], [0, 0x1_0000, 0x1_0000]] {
        let mut cs = Native::new(HwStage::Cs, &[S_ENDPGM]);
        for (k, n) in threads.into_iter().enumerate() {
            put32(&mut cs.stage_data, 0x28 + 4 * k, n);
        }
        inputs.push((format!("cs threads {threads:x?}"), container_of(&[cs], &[], &[])));
    }
    check_inputs("huge thread groups", inputs);
}

/// A compute program of `threads` (wave64 unless `wave32`, `lds` bytes of LDS) running `code`.
fn cs_of(threads: [u32; 3], wave32: bool, lds: u32, code: &[u32]) -> Vec<u8> {
    let mut cs = Native::new(HwStage::Cs, code);
    cs.wave32 = wave32;
    put32(&mut cs.stage_data, 0x24, (lds / 512) << 15);
    for (k, n) in threads.into_iter().enumerate() {
        put32(&mut cs.stage_data, 0x28 + 4 * k, n);
    }
    container_of(&[cs], &[], &[])
}

/// Thread groups of no threads whose other sizes multiply past `u32::MAX`, through the code
/// that multiplies them: the thread id of a program with console lanes (`v_mbcnt` of `v0`) in
/// host waves of the console's size and in two host waves of 32 to a console wave64; that of a
/// group declared as one row (reached once `shader.rs` counts such a group as 0 threads); and
/// `emit`'s wave-wide branches for a console wave64 on the 32-lane host, which a lane mask
/// read as data brings it to (SCC of `s_and_saveexec` joined behind its per-lane skip with a
/// scalar test's).
#[test]
fn an_empty_thread_group_of_huge_sizes_returns() {
    const HUGE: [u32; 3] = [0x1_0000, 0x1_0000, 0];
    // `v_mbcnt_lo_u32_b32 v1, -1, <src1>`; `v_mbcnt_hi_u32_b32 v1, -1, v1`
    let mbcnt_lo = |src1: u32| [0xD765_0001, 0xC1 | src1 << 9];
    const MBCNT_HI: [u32; 2] = [0xD766_0001, 0xC1 | 257 << 9];
    // `v_cmp_eq_u32 vcc, 0, v1`; `s_and_saveexec_b64 s[0:1], vcc`; `s_cbranch_execz +2`;
    // `s_cselect_b32 s6, 1, 0`; `s_or_b64 exec, exec, s[0:1]`; `ds_write_b32 v3, v2`
    const V_CMP_EQ_0_V1: u32 = 0x7C00_0000 | 0xC2 << 17 | 1 << 9 | 0x80;
    const S_AND_SAVEEXEC_VCC: u32 = 0xBE80_246A;
    const S_CBRANCH_EXECZ_2: u32 = 0xBF88_0002;
    const S_CSELECT_S6: u32 = 0x8000_0000 | 0x0A << 23 | 6 << 16 | 0x80 << 8 | 0x81;
    const S_OR_EXEC: u32 = 0x8000_0000 | 0x11 << 23 | 0x7E << 16 | 0x7E;
    const DS_WRITE_V3_V2: [u32; 2] = [0xD800_0000 | 0x0D << 18, 3 | 2 << 8];
    let mut inputs = Vec::new();
    let lane_of_v0 = [&mbcnt_lo(256)[..], &[S_ENDPGM]].concat();
    inputs.push(("cs32 v_mbcnt of v0".to_string(), cs_of(HUGE, true, 0, &lane_of_v0)));
    inputs.push(("cs64 v_mbcnt of v0".to_string(), cs_of(HUGE, false, 0, &lane_of_v0)));
    // one row: a first size no wave divides, and LDS (a wave size), no console lanes
    let row = [v_mov_b32(1, 256), S_ENDPGM];
    inputs.push(("cs32 v0 of a group as one row".to_string(), cs_of([0x1_0001, 0x1_0000, 0], true, 512, &row)));
    let mut code = [&mbcnt_lo(0x80)[..], &MBCNT_HI[..]].concat();
    code.extend([V_CMP_EQ_0_V1, S_AND_SAVEEXEC_VCC, S_CBRANCH_EXECZ_2, s_mov_b32(5, 0x87), s_cmp_eq_u32(5, 0x80)]);
    code.extend([S_CSELECT_S6, S_OR_EXEC, v_mov_b32(2, 6), v_mov_b32(3, 0x80)]);
    code.extend(DS_WRITE_V3_V2);
    code.push(S_ENDPGM);
    inputs.push(("cs64 SCC of a mask operation joined with a scalar test".to_string(), cs_of(HUGE, false, 512, &code)));
    check_inputs("empty thread groups of huge sizes", inputs);
}

/// A compute program that keeps its root parameters in a spilled user-data table
/// (`spill.rs`), with one entry at index 16 whose size reaches past `u32::MAX`, which it loads
/// a dword of.
#[test]
fn a_spilled_layout_entry_of_huge_size_returns() {
    // `s_and_b32 s1, s1, 0xff`; `s_load_dword s4, s[0:1], 0`; `v_mov_b32 v1, s4`
    let code = [0x8000_0000 | 0x0E << 23 | 1 << 16 | 0xFF << 8 | 1, 0xFF, 0xF400_0100, 0xFA00_0000, v_mov_b32(1, 4), S_ENDPGM];
    let mut inputs = Vec::new();
    for sgprs in [1, u32::MAX - 15, u32::MAX] {
        let mut cs = Native::new(HwStage::Cs, &code);
        put32(&mut cs.stage_data, 0x24, 2 << 1);
        let mut entry = [0u8; 20];
        put32(&mut entry, 8, sgprs);
        entry[16] = 16;
        cs.layout = vec![entry];
        inputs.push((format!("cs spilled entry of {sgprs:#x} dwords"), container_of(&[cs], &[], &[])));
    }
    check_inputs("huge spilled layout entries", inputs);
}

#[test]
fn a_root_layout_entry_of_huge_size_returns() {
    let progs = minimal_programs();
    let (_, ps, ps_in, ps_out) = &progs[2];
    let mut inputs = Vec::new();
    for fill in [0xFF, 0xFE, 0x40] {
        let mut ps = ps.clone();
        ps[0].layout = vec![[fill; 20]; 2];
        ps[0].used = vec![[fill; 20]; 2];
        inputs.push((format!("ps root tables all {fill:#x}"), container_of(&ps, ps_in, ps_out)));
    }
    // an entry of root constants that ends just before, at and just past a host constant
    // buffer's 16384 user-data dwords (the host's own words go after it)
    for end in [16383u32, 16384, 16385] {
        let mut ps = ps.clone();
        let mut entry = [0u8; 20];
        put32(&mut entry, 8, end - 2);
        entry[16] = 2;
        ps[0].layout = vec![entry];
        inputs.push((format!("ps root constants ending at user-data dword {end}"), container_of(&ps, ps_in, ps_out)));
    }
    check_inputs("huge root layout entries", inputs);
}

#[test]
fn a_mesh_program_with_huge_lds_returns() {
    let mut ms = Native::new(HwStage::Ms, &[S_ENDPGM]);
    ms.lds_bytes = u32::MAX;
    check_inputs("huge LDS", vec![("ms LDS bytes u32::MAX".into(), container_of(&[ms], &[], &[]))]);
}

/// `v_readfirstlane_b32 s<dst>, v<src>` (VOP1 op 2: the destination is an 8-bit field).
fn v_readfirstlane_b32(dst: u32, src: u32) -> u32 {
    0x7E00_0000 | dst << 17 | 0x02 << 9 | (256 + src)
}

/// `v_readlane_b32 s<dst>, v<src>, <lane>` and `v_writelane_b32 v<dst>, s<src>, <lane>` (VOP3
/// 0x360 / 0x361; the lane an inline constant).
fn v_readlane_b32(dst: u32, src: u32, lane: u32) -> [u32; 2] {
    [0xD760_0000 | dst, (256 + src) | (128 + lane) << 9]
}
fn v_writelane_b32(dst: u32, src: u32, lane: u32) -> [u32; 2] {
    [0xD761_0000 | dst, src | (128 + lane) << 9]
}

/// A lane read whose scalar destination is a code past the machine's 128 registers (the
/// destination field has 8 bits; mutated programs set it so), alone and in a program whose
/// other lane moves park a scalar (`ir.rs` `unspill`).
#[test]
fn a_lane_read_into_a_code_past_the_registers_returns() {
    let mut inputs = Vec::new();
    for dst in [128, 200, 242, 254, 255] {
        let mut code = vec![v_readfirstlane_b32(dst, 0)];
        code.push(S_ENDPGM);
        inputs.push((format!("cs readfirstlane into code {dst}"), cs_of([64, 1, 1], true, 0, &code)));
        let mut code = Vec::new();
        code.extend(v_writelane_b32(2, 5, 0));
        code.extend(v_readlane_b32(6, 2, 0));
        code.extend(v_readlane_b32(dst, 1, 3));
        code.push(S_ENDPGM);
        for wave32 in [true, false] {
            inputs.push((format!("cs parked s5 and readlane into code {dst} (wave32 {wave32})"), cs_of([64, 1, 1], wave32, 0, &code)));
        }
    }
    check_inputs("lane reads past the registers", inputs);
}
