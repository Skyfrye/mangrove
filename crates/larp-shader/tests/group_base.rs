//! The screen-probe trace passes (`ScreenProbes_TraceRays_*`) that the layer executes in
//! parts past the host's 65,535-group limit (`larp-gpu` `indirect.rs` `OVER`): the translation
//! of each takes the number of its first group (`USER_GROUP_BASE`), and takes it at user-data
//! dword 8, the word their replacements (`shaders/replace/<hash>.compute.hlsl`) add to
//! `SV_GroupID.x` (`cb0[2].x`). A program without the word would run every part from group 0.
//!
//! Reads the local corpus; passes with a note when it is not there.

mod support;

use larp_shader::RootType;
use larp_shader::emit::{self, USER_GROUP_BASE};

/// The eight forms, by hash: the one split first and the seven split after it.
const SCREEN_PROBE_TRACES: &[&str] = &[
    "f22a76fcb967ee59", // RayBinning_BVH_Mixed_ShaderBinning_WithFar
    "306e8053bb5c7b83", // RayBinning_BVH_Shared_ShaderBinning_WithFar
    "3adb6fc86da11a5b", // RayBinning_BVH_Shared_ShaderBinning
    "9ac4b1d124bf5473", // RayBinning_BVH_Mixed_ShaderBinning
    "0f9382de73901605", // BVH_Shared_ShaderBinning
    "f76abe011ea678b3", // BVH_Mixed_ShaderBinning
    "ca91c1392fd098a4", // BVH_Shared_ShaderBinning_WithFar
    "d5f6125b52723fc9", // BVH_Mixed_ShaderBinning_WithFar
];

#[test]
fn screen_probe_traces_take_a_group_base_at_dword_8() {
    let Some(dir) = support::corpus_dir() else {
        eprintln!("no corpus: skipped");
        return;
    };
    for hash in SCREEN_PROBE_TRACES {
        let path = dir.join(format!("{hash}.cdxil"));
        let Ok(bytes) = std::fs::read(&path) else {
            eprintln!("{hash}: not in the corpus, skipped");
            continue;
        };
        let host = emit::translate(&bytes).unwrap_or_else(|e| panic!("{hash}: {e:?}"));
        let base: Vec<u32> = host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Other(USER_GROUP_BASE))
            .map(|u| u.index)
            .collect();
        assert_eq!(base, vec![8], "{hash}: the group base's user-data dwords");
    }
}

/// The passes `LARP_SPLIT_MORE=1` executes in parts (`larp-gpu` `indirect.rs` `OVER_MORE`):
/// their translations take a group base (at the dword the layer writes it, `larp-gpu` `draw.rs`
/// `group_base`: 5 for the trail map, 6 for the two scattering passes).
const SPLIT_MORE: &[&str] = &[
    "0f303afc7d91c03a", // TrailMapBlitBlurCombineFade_indirect
    "1a90e86251be0059", // IndirectApplyDiffusionInScattering
    "731a39171b568298", // IndirectApplyDiffusionInScattering_HeatHaze
];

#[test]
fn split_more_passes_take_a_group_base() {
    let Some(dir) = support::corpus_dir() else {
        eprintln!("no corpus: skipped");
        return;
    };
    for hash in SPLIT_MORE {
        let Ok(bytes) = std::fs::read(dir.join(format!("{hash}.cdxil"))) else {
            eprintln!("{hash}: not in the corpus, skipped");
            continue;
        };
        let host = emit::translate(&bytes).unwrap_or_else(|e| panic!("{hash}: {e:?}"));
        let base: Vec<u32> = host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Other(USER_GROUP_BASE))
            .map(|u| u.index)
            .collect();
        eprintln!("{hash}: group base at user-data dwords {base:?}");
        assert_eq!(base.len(), 1, "{hash}: the group base's user-data dwords {base:?}");
    }
}
