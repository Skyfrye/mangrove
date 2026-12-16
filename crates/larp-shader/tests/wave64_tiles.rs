//! Replacements of console programs whose thread group is one console wave of 64 lanes (an
//! 8 x 8 tile), run on the host as two 32-lane waves (`[WaveSize(32)]`, numthreads 64): the
//! values the console takes over its 64 lanes must be the whole group's, not each host wave's.
//! In `shaders/replace/07c93bfb77fecebb.compute.hlsl` (CS_TraceShadowRays_Full) they go through
//! `tile_any` and `tile_values` (group memory, one barrier each), and every access of the tile's
//! words is console lane 0's (`tile_word_lane`).
//!
//! The text checks read the replacement (comments left out); [`console_tile_values_span_64_lanes`]
//! also reads the console program from the local corpus (`LARP_CORPUS_DIR`, else the machine's
//! folder) where it is, and passes printing `skipped: no corpus` elsewhere.

mod support;

use std::path::Path;

use larp_shader::{Container, FourCC, HwStage, native_programs};

/// The code of a replacement: its lines without the comment lines.
fn code(hash: &str) -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
    let text = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .map(|l| l.split("//").next().unwrap().to_owned())
        .collect()
}

/// The lines of `code` from the one that starts `head` to the function's closing brace (the
/// first line that is `}` alone).
fn function<'a>(code: &'a [String], head: &str) -> &'a [String] {
    let at = code
        .iter()
        .position(|l| l.starts_with(head))
        .unwrap_or_else(|| panic!("no {head}"));
    let end = at + code[at..].iter().position(|l| l == "}").unwrap();
    &code[at..=end]
}

const FULL: &str = "07c93bfb77fecebb";

#[test]
fn full_tile_values_are_the_groups() {
    let code = code(FULL);
    assert!(code.iter().any(|l| l.contains("[WaveSize(32)]")));
    assert!(code.iter().any(|l| l.contains("[numthreads(64, 1, 1)]")));
    let main = function(&code, "void comp_main()");
    // No reduction of a host wave's 32 lanes in the program: the helpers make them the group's.
    for op in [
        "WaveActiveSum",
        "WaveActiveMin",
        "WaveActiveMax",
        "WaveActiveAnyTrue",
    ] {
        let n = main.iter().filter(|l| l.contains(op)).count();
        assert_eq!(n, 0, "{FULL}: {op} in comp_main");
    }
    // The ballots left are those of the tile block, which console lane 0 alone runs.
    let block = main
        .iter()
        .position(|l| l.contains("if (0u == ((_115 << 3u) + _110))"))
        .expect("the tile block");
    for (k, l) in main.iter().enumerate() {
        if l.contains("WaveActiveBallot") || l.contains("WaveReadLaneAt(_14790") {
            assert!(
                k > block,
                "{FULL}: a ballot of every lane before the tile block: {l}"
            );
        }
    }
    // The helpers meet the two host waves.
    for head in ["bool tile_any(", "TileValues tile_values("] {
        let f = function(&code, head);
        let barriers = f
            .iter()
            .filter(|l| l.contains("GroupMemoryBarrierWithGroupSync"))
            .count();
        assert_eq!(barriers, 1, "{FULL}: {head}");
        assert!(
            f.iter().any(|l| l.contains("WaveIsFirstLane()")),
            "{FULL}: {head}"
        );
    }
    // Every access of the tile word (table 1 +672 at the tile, `_254`; the flags' view `_13697`)
    // is under tile_word_lane, so one thread makes them in its program order.
    let mut under = 0usize;
    let mut depth_at: Vec<usize> = Vec::new();
    let mut depth = 0usize;
    for l in main {
        let opens = l.matches('{').count();
        let closes = l.matches('}').count();
        if l.contains("if (tile_word_lane(_150))") {
            under += 1;
            depth_at.push(depth + 1);
        }
        let touches = (l.contains("(_254 >> 2u)") && l.contains("[uint2(_274, _275)]"))
            || l.contains("heap_rwtex2d_float(_13697)")
            || l.contains("_116 + 512u");
        if touches {
            assert!(
                !depth_at.is_empty(),
                "{FULL}: an access of the tile's words by every thread: {l}"
            );
        }
        depth = depth + opens - closes;
        while closes > 0 && depth_at.last().is_some_and(|&d| depth < d) {
            depth_at.pop();
        }
    }
    assert_eq!(
        under, 4,
        "{FULL}: the read, the clear, the flags and the +512 value"
    );
}

/// The console program reduces over its 64 lanes: each of the tile's four reductions joins the
/// two 32-lane halves (v_permlanex16, then v_readlane of lanes 32 and 0), its lanes those of the
/// EXEC at the start (s[62:63]); "some pixel needs a trace" counts the 64-bit VCC.
#[test]
fn console_tile_values_span_64_lanes() {
    let Some(dir) = support::corpus_dir() else {
        println!("skipped: no corpus");
        return;
    };
    let Ok(bytes) = std::fs::read(dir.join(format!("{FULL}.cdxil"))) else {
        println!("skipped: {FULL} not in the corpus");
        return;
    };
    let container = Container::parse(&bytes).unwrap();
    let dxil = container.part(FourCC::DXIL).unwrap();
    let program = native_programs(dxil.data)
        .unwrap()
        .into_iter()
        .find(|p| p.stage == HwStage::Cs)
        .unwrap();
    let insts = larp_shader::gfx10::decode(&program.code).unwrap();
    let at = |offset: usize| -> String {
        insts
            .iter()
            .find(|i| i.offset == offset)
            .unwrap_or_else(|| panic!("no instruction at {offset:#x}"))
            .text(true)
    };
    // The wave's EXEC at the start, kept for the tile's code.
    assert_eq!(at(0x2c), "s_mov_b64 s[62:63], exec");
    // The tile word: one load, the first lane's value.
    assert!(
        at(0x190).starts_with("v_readfirstlane_b32 s93, v7"),
        "{}",
        at(0x190)
    );
    // "Some pixel needs a trace".
    assert_eq!(at(0x7ca0), "s_and_b64 s[0:1], vcc, s[0:1]");
    assert_eq!(at(0x7ca4), "s_bcnt1_i32_b64 s0, s[0:1]");
    // The four reductions: each a v_readlane of lane 32 and of lane 0.
    let tile: Vec<String> = insts
        .iter()
        .filter(|i| (0x878c..0x89bc).contains(&i.offset))
        .map(|i| i.text(true))
        .collect();
    let lane32 = tile
        .iter()
        .filter(|t| t.starts_with("v_readlane_b32") && t.ends_with(", 32"))
        .count();
    let lane0 = tile
        .iter()
        .filter(|t| t.starts_with("v_readlane_b32") && t.ends_with(", 0"))
        .count();
    let crossings = tile
        .iter()
        .filter(|t| t.starts_with("v_permlanex16_b32"))
        .count();
    assert_eq!((lane32, lane0, crossings), (4, 4, 4), "{tile:#?}");
}

/// TraceShadowRays_Fullres (4e816e1ef600ddcf): the same tile values (least distance, "all equal",
/// two sums, the lane count of the mean) and console lane 0's v5 for its first-lane reads.
const FULLRES: &str = "4e816e1ef600ddcf";

#[test]
fn fullres_tile_values_are_the_groups() {
    let code = code(FULLRES);
    let main = function(&code, "void comp_main()");
    for op in [
        "WaveActiveSum",
        "WaveActiveMin",
        "WaveActiveMax",
        "_6088 = WaveReadLaneFirst",
        "_7156 = WaveReadLaneFirst",
    ] {
        let n = main.iter().filter(|l| l.contains(op)).count();
        assert_eq!(n, 0, "{FULLRES}: {op} in comp_main");
    }
    assert!(
        !main
            .iter()
            .any(|l| l.contains("countbits(_6306) + countbits(_6307)"))
    );
    let f = function(&code, "TileValues tile_values(");
    let barriers = f
        .iter()
        .filter(|l| l.contains("GroupMemoryBarrierWithGroupSync"))
        .count();
    assert_eq!(barriers, 1, "{FULLRES}: tile_values");
    // Each barrier of the program at the top level of comp_main (4 spaces), so all 64 threads
    // reach it.
    for l in main
        .iter()
        .filter(|l| l.contains("GroupMemoryBarrierWithGroupSync"))
    {
        assert!(
            l.starts_with("    G"),
            "{FULLRES}: a barrier inside a branch: {l}"
        );
    }
}

#[test]
fn console_fullres_tile_values_span_64_lanes() {
    let Some(dir) = support::corpus_dir() else {
        println!("skipped: no corpus");
        return;
    };
    let Ok(bytes) = std::fs::read(dir.join(format!("{FULLRES}.cdxil"))) else {
        println!("skipped: {FULLRES} not in the corpus");
        return;
    };
    let container = Container::parse(&bytes).unwrap();
    let dxil = container.part(FourCC::DXIL).unwrap();
    let program = native_programs(dxil.data)
        .unwrap()
        .into_iter()
        .find(|p| p.stage == HwStage::Cs)
        .unwrap();
    let insts = larp_shader::gfx10::decode(&program.code).unwrap();
    let text: Vec<String> = insts
        .iter()
        .filter(|i| (0x1cf4..0x1ec8).contains(&i.offset))
        .map(|i| i.text(true))
        .collect();
    let lane32 = text
        .iter()
        .filter(|t| t.starts_with("v_readlane_b32") && t.ends_with(", 32"))
        .count();
    let lane0 = text
        .iter()
        .filter(|t| t.starts_with("v_readlane_b32") && t.ends_with(", 0"))
        .count();
    assert_eq!((lane32, lane0), (3, 3), "{text:#?}");
    let start = insts.iter().find(|i| i.offset == 0x1c).unwrap().text(true);
    assert_eq!(start, "s_mov_b64 s[80:81], exec");
}
