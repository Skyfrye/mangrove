//! Issue #2806 (larpcity/larp): the shadow-mask atlas of the constant-cost local shadows
//! (`rt_local_shadows` high and ultra) is written and read as `round(63 v) << 2 | min(class, 3)`
//! by every program of it, so that the tiled lighting's byte / 255 reads the visibility v.
//! The translated writers' rules (`emit/by_hash/code.rs`) store v, not its sqrt, above the
//! class; the replacements (`shaders/replace`) store the same and take the sqrt back at each
//! read, and none keeps the console's `class << 6 | round(63 sqrt(v))`.
//!
//! Here, not in `src/`: `emit/by_hash.rs` is among `larp_shader::sources`, and a test added
//! to it would change the key of every kept translation. The rules are read from the text of
//! `emit/by_hash/code.rs`, whose table is the crate's own. That ties this test to the layout
//! of `code.rs`: each rule starting at `Code {`, its `fnv: 0x..,` on one line and its
//! `words: &[` list closed by `]` outside comments. A reflow of that file that breaks these
//! can fail this test without any regression in the rules.
//!
//! [`rules_match_the_title_code`] also reads the two programs from the local corpus
//! (`LARP_CORPUS_DIR`, else the machine's folder) where it is, and passes printing
//! `skipped: no corpus` elsewhere.

mod support;

use std::path::Path;

use larp_shader::{Container, FourCC, HwStage, native_programs};

/// e6ac855a4cddb16d, CS_TraceShadowRays_ScreenSpaceOnlyCheckerboard.
const CHECKERBOARD_FNV: u64 = 0x342a_9848_c7dc_1377;
const CHECKERBOARD_LEN: usize = 32896;
/// eb9a057a81d18c42, CS_TraceShadowRays_ScreenSpaceOnlyFullRes.
const FULL_RES_FNV: u64 = 0x40c3_10aa_bce1_82f4;
const FULL_RES_LEN: usize = 29632;

/// The title's words the rules replace, by program and offset: each stretch as stored.
const CHECKERBOARD_TITLE: &[(usize, &[u32])] = &[
    (
        0x6ccc,
        &[
            0x7E12_6709, // v_sqrt_f32 v9, v9
            0x4C16_0A80, // v_sub_nc_u32 v11, 0, v5
            0x8700_7E50, // s_and_b32 s0, s80, exec_lo
            0xBEA4_037E, // s_mov_b32 s36, exec_lo
            0x8727_007E, // s_and_b32 s39, exec_lo, s0
            0xD54B_0009, // v_fma_f32 v9, 63.0, v9, 0.5
            0x03C2_12FF,
            0x427C_0000,
            0x7E0A_0F09, // v_cvt_u32_f32 v5, v9
        ],
    ),
    (0x6f50, &[0x7E0C_6707]),              // v_sqrt_f32 v6, v7
    (0x6f94, &[0xD76F_0006, 0x0419_0D07]), // v_lshl_or_b32 v6, v7, 6, v6
];
const FULL_RES_TITLE: &[(usize, &[u32])] = &[(
    0x60d0,
    &[
        0x7E0A_6705, // v_sqrt_f32 v5, v5
        0x4C0C_0880, // v_sub_nc_u32 v6, 0, v4
        0xBEA4_047E, // s_mov_b64 s[36:37], exec
        0xBE86_047E, // s_mov_b64 s[6:7], exec
        0xD54B_0005, // v_fma_f32 v5, 63.0, v5, 0.5
        0x03C2_0AFF,
        0x427C_0000,
        0x7E0A_0F05, // v_cvt_u32_f32 v5, v5
    ],
)];

/// `v_lshlrev_b32 v5, 2, v5`: the value above the two bits of the class.
const SHIFT_V5: u32 = 0x340A_0A82;

/// Every rule of `code.rs` whose `fnv` is `fnv`, in table order: its `len`, `from`, `to` and
/// words.
fn rules(fnv: u64) -> Vec<(usize, usize, usize, Vec<u32>)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let hex = |s: &str| {
        u64::from_str_radix(
            s.trim().trim_start_matches("0x").replace('_', "").as_str(),
            16,
        )
        .unwrap()
    };
    let field = |rule: &str, name: &str| -> String {
        let at = rule
            .find(&format!("{name}: "))
            .unwrap_or_else(|| panic!("no {name} in a rule"));
        rule[at + name.len() + 2..]
            .split(',')
            .next()
            .unwrap()
            .trim()
            .to_owned()
    };
    let mut out = Vec::new();
    for rule in text.split("Code {").skip(1) {
        if hex(&field(rule, "fnv")) != fnv {
            continue;
        }
        let len: usize = field(rule, "len").parse().unwrap();
        let from = hex(&field(rule, "from")) as usize;
        let to = hex(&field(rule, "to")) as usize;
        let list = rule.split("words: &[").nth(1).unwrap();
        let mut words = Vec::new();
        // Up to the list's `]`, past the comments (which name registers as `s[36:37]`).
        for line in list.lines().map(|l| l.split("//").next().unwrap().trim()) {
            let (line, end) = match line.split_once(']') {
                Some((line, _)) => (line, true),
                None => (line, false),
            };
            for word in line.split(',').map(str::trim).filter(|w| !w.is_empty()) {
                words.push(hex(word) as u32);
            }
            if end {
                break;
            }
        }
        out.push((len, from, to, words));
    }
    assert!(!out.is_empty(), "no rule with fnv {fnv:#x}");
    out
}

/// `words` in SP3 syntax.
fn text(words: &[u32]) -> Vec<String> {
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let insts = larp_shader::gfx10::decode(&bytes).unwrap();
    insts[..insts.len() - 1]
        .iter()
        .map(|i| i.text(false))
        .collect()
}

/// What each rule of a program puts in place of the title's stretch `title` at `from`: the
/// same words without the `v_sqrt_f32` that makes the stored value, and for a stretch that
/// ends in `v_cvt_u32_f32 v5, ..` the shift of v5 above the class.
fn expected(title: &[u32], from: usize) -> Vec<u32> {
    match from {
        // a value of v, and v5 shifted where it is made
        0x60d0 | 0x6ccc => title[1..].iter().copied().chain([SHIFT_V5]).collect(),
        // v6 = v7 in place of v6 = sqrt(v7)
        0x6f50 => vec![0x7E0C_0307],
        // the value above the class: v_lshl_or_b32 v6, v6, 2, v7
        0x6f94 => vec![0xD76F_0006, 0x041D_0506],
        _ => panic!("no stretch at {from:#x}"),
    }
}

#[test]
fn translated_writers_store_v_above_the_class() {
    for (fnv, len, title) in [
        (CHECKERBOARD_FNV, CHECKERBOARD_LEN, CHECKERBOARD_TITLE),
        (FULL_RES_FNV, FULL_RES_LEN, FULL_RES_TITLE),
    ] {
        let rules = rules(fnv);
        assert_eq!(rules.len(), title.len(), "{fnv:#x}: one rule per stretch");
        for ((rule_len, from, to, words), &(at, title_words)) in rules.iter().zip(title) {
            assert_eq!(
                (*rule_len, *from, *to),
                (len, at, at + 4 * title_words.len()),
                "{fnv:#x} at {at:#x}"
            );
            assert_eq!(*words, expected(title_words, at), "{fnv:#x} at {at:#x}");
            // The title's stretch makes the stored value of a sqrt; the rule's of none.
            assert!(
                text(title_words)
                    .iter()
                    .any(|t| t.starts_with("v_sqrt_f32"))
                    || at == 0x6f94
            );
            assert!(
                text(words).iter().all(|t| !t.starts_with("v_sqrt_f32")),
                "{fnv:#x} at {at:#x}"
            );
        }
    }
    let full_res = &rules(FULL_RES_FNV)[0].3;
    assert_eq!(
        text(full_res),
        [
            "v_sub_nc_u32 v6, 0, v4",
            "s_mov_b64 s[36:37], exec",
            "s_mov_b64 s[6:7], exec",
            "v_fma_f32 v5, lit(0x427c0000), v5, 0.5",
            "v_cvt_u32_f32 v5, v5",
            "v_lshlrev_b32 v5, 2, v5",
        ]
    );
    let checkerboard: Vec<String> = rules(CHECKERBOARD_FNV)
        .iter()
        .flat_map(|r| text(&r.3))
        .collect();
    assert_eq!(
        checkerboard,
        [
            "v_sub_nc_u32 v11, 0, v5",
            "s_and_b32 s0, s80, exec_lo",
            "s_mov_b32 s36, exec_lo",
            "s_and_b32 s39, exec_lo, s0",
            "v_fma_f32 v9, lit(0x427c0000), v9, 0.5",
            "v_cvt_u32_f32 v5, v9",
            "v_lshlrev_b32 v5, 2, v5",
            "v_mov_b32 v6, v7",
            "v_lshl_or_b32 v6, v6, 2, v7",
        ]
    );
}

/// The replacements of the atlas's other writers and its readers.
const REPLACED: &[&str] = &[
    "96ccb14ef981fd85", // CS_TraceShadowRays_Eighth
    "0e64f14fae060d04", // CS_TraceShadowRays_Quarter
    "002e93a6cc2aa355", // CS_TraceShadowRays_Half
    "07c93bfb77fecebb", // CS_TraceShadowRays_Full
    "dbdbf36298727135", // CS_TraceShadowRays_FullAdaptive
    "b1eb5db361c10621", // CS_DenoiseShadowMaskPoissonDisc
    "c07823591d4c66c0", // CS_DenoiseShadowMaskPoissonDiscPacked
];

/// 1/63 as the replacements write it.
const INV63: &str = "0.01587301678955554962158203125f";

#[test]
fn replacements_store_v_above_the_class_and_read_it_back() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
    for hash in REPLACED {
        let text = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
        let code: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect();
        // Stores: round(63 v) << 2 | class, no sqrt.
        let stores: Vec<&&str> = code.iter().filter(|l| l.contains("mad(63.0f")).collect();
        assert!(!stores.is_empty(), "{hash}: no store");
        for l in &stores {
            assert!(
                l.contains(" << 2u) | ") && !l.contains("<< 6u"),
                "{hash}: a store not ours: {l}"
            );
            assert!(!l.contains("sqrt("), "{hash}: a store of sqrt(v): {l}");
        }
        // Reads: the value from bits 2..7 and the class from bits 0..1, sqrt(q / 63) back.
        let values = code
            .iter()
            .filter(|l| l.contains(" >> 2u) & 255u);"))
            .count();
        let scales = code
            .iter()
            .filter(|l| l.contains(&format!("= sqrt({INV63} * _")))
            .count();
        let classes = code.iter().filter(|l| l.contains(" & 3u")).count();
        assert!(values > 0, "{hash}: no read");
        assert_eq!(
            values, scales,
            "{hash}: reads {values}, sqrt of q / 63 {scales}"
        );
        assert!(
            classes >= values,
            "{hash}: reads {values}, class reads {classes}"
        );
        let unscaled = code
            .iter()
            .filter(|l| l.contains(&format!("= {INV63} * _")))
            .count();
        assert_eq!(unscaled, 0, "{hash}: a read of q / 63 taken for sqrt(v)");
        assert!(
            !code.iter().any(|l| l.contains(">> 6u) & 3u")),
            "{hash} reads the class at bit 6"
        );
        assert!(
            !code
                .iter()
                .any(|l| l.contains("= float((63u & _") && l.trim_end().ends_with("& 255u);")),
            "{hash} reads the value from bits 0..5"
        );
    }
}

/// The rules key on the title's programs as the corpus has them and replace what the table
/// says they do.
#[test]
fn rules_match_the_title_code() {
    let Some(dir) = support::corpus_dir() else {
        println!("skipped: no corpus");
        return;
    };
    for (hash, fnv, len, title) in [
        (
            "e6ac855a4cddb16d",
            CHECKERBOARD_FNV,
            CHECKERBOARD_LEN,
            CHECKERBOARD_TITLE,
        ),
        (
            "eb9a057a81d18c42",
            FULL_RES_FNV,
            FULL_RES_LEN,
            FULL_RES_TITLE,
        ),
    ] {
        let path = dir.join(format!("{hash}.cdxil"));
        let Ok(bytes) = std::fs::read(&path) else {
            println!("skipped: {hash} not in the corpus");
            continue;
        };
        let container = Container::parse(&bytes).unwrap();
        let dxil = container.part(FourCC::DXIL).unwrap();
        let program = native_programs(dxil.data)
            .unwrap()
            .into_iter()
            .find(|p| p.stage == HwStage::Cs)
            .unwrap();
        let code = &program.code;
        assert_eq!(
            (code.len(), larp_shader::emit::code_key(code)),
            (len, fnv),
            "{hash}: the rules' key"
        );
        let patched = program.patched_code();
        let words = |c: &[u8], at: usize, n: usize| -> Vec<u32> {
            c[at..at + 4 * n]
                .chunks(4)
                .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
                .collect()
        };
        for &(at, title_words) in title {
            assert_eq!(
                words(code, at, title_words.len()),
                title_words,
                "{hash} at {at:#x}: the title's"
            );
            let want = expected(title_words, at);
            assert_eq!(
                words(&patched, at, want.len()),
                want,
                "{hash} at {at:#x}: the rule's"
            );
        }
    }
}
