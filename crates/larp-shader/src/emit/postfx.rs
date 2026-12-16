// SPDX-License-Identifier: GPL-3.0-or-later
//! Ported from Project Kovak (`engine/translation/src/emit/postfx.rs`, GPL-3.0-or-later,
//! github.com/wagnur/Project-Kovak, commit 6d3e3fd, version 0.8.0; licenses/PROJECT-KOVAK-GPL-3.0.txt).
//! Its own header gives the chain: Kovak ported the file from Darner
//! (`crates/darner-shader/src/emit/postfx.rs`, GPL-3.0, TrustNo1, git.gtahub.st/trustno1/Darner,
//! release v2026.12.04.01), and Darner ported it from VIda (`victory-shader`'s `emit`). The heat
//! haze matchers are Kovak's, shape for shape and constant for constant. Its other strips
//! (vignette, dark screen edges, depth of field) are not ported; [`Strips`] has room for them.
//! As in Kovak, a program a code rule by hash applies to ([`super::by_hash`]) is left as it is
//! (the rule is keyed by the code as stored, which a strip would change), and the strips are put
//! back when the translation unwinds. Ours: a translation with a strip takes nothing from
//! [`super::reuse`]'s memo and leaves nothing there ([`asked`]).
//!
//! The screen effects left out at the settings' request (each kept unless asked): heat haze
//! (`heat_haze`, `LARP_HEAT_HAZE=0`: takes the built-in zero-heat-haze skip path in
//! `PS_EarlyComposite_HeatHaze_*` and `CS_*ApplyDiffusionInScattering_HeatHaze` while keeping
//! atmospheric in-scattering intact). `larp-gpu`'s `shader_cache` takes them from the settings
//! and sets them around each translation ([`with_postfx_strips`]).
//!
//! The console code is patched before translation, and only where a program has exactly the
//! shape looked for; any other is left as it is. With no strip asked nothing here reads the
//! program: every translation is as it was.

use super::Container;
use crate::dxbc::FourCC;
use crate::gfx10::{self, Fields, Operand};
use crate::native::{HwStage, NativeProgram};

/// Which effects a translation leaves out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Strips {
    pub heat_haze: bool,
}

impl Strips {
    pub fn any(self) -> bool {
        self != Strips::default()
    }
}

thread_local! {
    /// What this thread's translations leave out.
    static STRIPS: std::cell::Cell<Strips> = const { std::cell::Cell::new(Strips { heat_haze: false }) };
}

/// Runs `f` with `strips` left out of what it translates. The strips before
/// are put back when `f` returns or unwinds.
pub fn with_postfx_strips<R>(strips: Strips, f: impl FnOnce() -> R) -> R {
    struct Restore(Strips);
    impl Drop for Restore {
        fn drop(&mut self) {
            STRIPS.set(self.0);
        }
    }
    let _restore = Restore(STRIPS.replace(strips));
    f()
}

/// Whether this thread's translations leave anything out ([`with_postfx_strips`]): such a
/// translation makes its own analysis ([`super::reuse`]'s memo is kept by the container alone).
pub(super) fn asked() -> bool {
    STRIPS.get().any()
}

/// Heat haze (`LARP_HEAT_HAZE=0`) in `PS_EarlyComposite_HeatHaze_*`: the
/// four early-composite variants (`Simple`, `Double`, and their `Downsample`
/// counterparts) test the heat-haze intensity constants at CB offset `0x118`,
/// preload the undistorted `(uv.x, uv.y)` into the export VGPRs, and guard
/// the entire 8-sample spherical-noise UV distortion block with
/// `s_cbranch_vccnz +rel16`. Turning that conditional branch into an
/// unconditional `s_branch +rel16` takes the shader's own built-in no-haze
/// fast path, exporting clean undistorted UVs while leaving the rest of the
/// early composite intact.
fn early_composite_heat_haze_branch(native: &NativeProgram) -> Option<(usize, u32)> {
    if native.stage != HwStage::Ps {
        return None;
    }
    let insns = gfx10::decode(&native.code).ok()?;
    insns.windows(11).find_map(|w| {
        let [load, wait, or, cmp, csel, mov_f, vcmp, mov_y, mov_x, andn2, branch] = w else {
            return None;
        };
        if load.name() != Some("s_buffer_load_dwordx2")
            || wait.name() != Some("s_waitcnt")
            || or.name() != Some("s_or_b32")
            || cmp.name() != Some("s_cmp_lg_u32")
            || csel.name() != Some("s_cselect_b32")
            || mov_f.name() != Some("v_mov_b32")
            || vcmp.name() != Some("v_cmp_eq_u32")
            || mov_y.name() != Some("v_mov_b32")
            || mov_x.name() != Some("v_mov_b32")
            || andn2.name() != Some("s_andn2_b64")
            || branch.name() != Some("s_cbranch_vccnz")
        {
            return None;
        }
        let Fields::Smem {
            data: Some(Operand::Scalar { dwords: 2, .. }),
            offset: 0x118,
            ..
        } = load.fields(native.wave64)
        else {
            return None;
        };
        let &[word] = branch.words.as_slice() else {
            return None;
        };
        let rel = word & 0xffff;
        if word >> 16 != 0xbf87 || rel == 0 || rel >= 0x8000 {
            return None;
        }
        Some((branch.offset, 0xbf82_0000 | rel))
    })
}

/// Heat haze (`LARP_HEAT_HAZE=0`) in `CS_ApplyDiffusionInScattering_HeatHaze`
/// and `CS_IndirectApplyDiffusionInScattering_HeatHaze`: both compute shaders
/// split lanes into a "no heat haze" `if` branch (`v_mov_b32 v<h>, 0;
/// s_waitcnt vmcnt(0)`) and a heat-haze `else` branch (`s_andn2_b64 exec,
/// s[save], exec; s_cbranch_execz +rel`) containing the 6-sample spherical
/// noise distortion guarded by the `1e-5` (`0x3727c5ac`) amplitude threshold,
/// followed by the atmospheric sky/in-scattering pass. Making every active
/// lane take the `if` branch (`s_and_saveexec_b64 s[d:d+1], vcc` ->
/// `s_mov_b64 s[d:d+1], exec`, or `v_cmpx_eq_u32 exec, 0, v<m>` -> `s_nop`)
/// zeros the haze factor, skips the entire heat-haze distortion & motion
/// perturbation block, preserves `vcc`, and leaves sky/atmosphere scattering
/// untouched.
fn scattering_heat_haze_guard(native: &NativeProgram) -> Option<(usize, u32)> {
    const THRESHOLD: u32 = 0x3727_c5ac; // 1e-5f heat-haze amplitude threshold
    const NOP: u32 = 0xbf80_0000;
    if native.stage != HwStage::Cs {
        return None;
    }
    let insns = gfx10::decode(&native.code).ok()?;
    let has_threshold = insns
        .iter()
        .any(|i| i.name() == Some("v_cmpx_lt_f32") && matches!(i.words.as_slice(), [_, THRESHOLD]));
    if !has_threshold {
        return None;
    }
    insns.windows(6).find_map(|w| {
        let [guard, skip_if, zero, wait, flip, skip_else] = w else {
            return None;
        };
        if skip_if.name() != Some("s_cbranch_execz")
            || skip_if.words.first().copied() != Some(0xbf88_0002)
            || zero.name() != Some("v_mov_b32")
            || !matches!(zero.words.as_slice(), &[z] if z & 0xfe01_ffff == 0x7e00_0280)
            || wait.name() != Some("s_waitcnt")
            || flip.name() != Some("s_andn2_b64")
            || skip_else.name() != Some("s_cbranch_execz")
        {
            return None;
        }
        let &[else_w] = skip_else.words.as_slice() else {
            return None;
        };
        let rel = else_w & 0xffff;
        if else_w >> 16 != 0xbf88 || rel < 0x100 || rel >= 0x8000 {
            return None;
        }
        let &[gw] = guard.words.as_slice() else {
            return None;
        };
        if guard.name() == Some("s_and_saveexec_b64") && gw & 0xff80_ffff == 0xbe80_246a {
            let sdst = (gw >> 16) & 0x7f;
            // s_mov_b64 s[sdst:sdst+1], exec (preserves vcc and keeps all active lanes in `if`)
            return Some((guard.offset, 0xbe80_047e | (sdst << 16)));
        }
        if guard.name() == Some("v_cmpx_eq_u32") && gw & 0xfffe_00ff == 0x7da4_0080 {
            // exec already equals the saved mask (from the prior s_mov_b64 s[save], exec)
            return Some((guard.offset, NOP));
        }
        None
    })
}

/// Heat haze patch for either early-composite pixel shaders or atmospheric
/// scattering compute shaders.
fn heat_haze_patch(native: &NativeProgram) -> Option<(usize, u32)> {
    early_composite_heat_haze_branch(native).or_else(|| scattering_heat_haze_guard(native))
}

/// Whether a code rule by hash applies to `native` on this host
/// ([`super::by_hash`]): such a program is left as it is, as the rule is
/// keyed by the code as stored, which a strip would change.
fn ruled(native: &NativeProgram) -> bool {
    super::by_hash::code_ruled(&native.code)
}

/// Every word `strips` changes in `native`: byte offset and replacement.
/// All are found in the program as it was.
fn patches(native: &NativeProgram, strips: Strips) -> Vec<(usize, u32)> {
    let mut out = Vec::new();
    if !strips.any() || ruled(native) {
        return out;
    }
    if strips.heat_haze {
        out.extend(heat_haze_patch(native));
    }
    out
}

/// Patches `native` with what [`with_postfx_strips`] asks.
pub(super) fn apply(native: &mut NativeProgram) {
    let found = patches(native, STRIPS.get());
    for &(at, word) in &found {
        native.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
}

/// Which of `asked` change something in the program of `container`: for heat haze, the early
/// composites and the two in-scattering compute programs that carry it.
pub fn postfx_strips_for(container: &[u8], asked: Strips) -> Strips {
    let none = Strips::default();
    // (cheap tests first: this is asked of every shader while an effect is left out)
    let heat_haze = asked.heat_haze && container.len() <= 16_384 && container.windows(8).any(|w| w == b"HeatHaze");
    if !asked.any() || !heat_haze {
        return none;
    }
    let Ok(c) = Container::parse(container) else {
        return none;
    };
    let Some(dxil) = c.part(FourCC::DXIL) else {
        return none;
    };
    let Ok(programs) = crate::native_programs(dxil.data) else {
        return none;
    };
    // (a program a code rule applies to is left as it is: [`patches`])
    let has = |find: &dyn Fn(&NativeProgram) -> bool| programs.iter().filter(|p| !ruled(p)).any(find);
    Strips { heat_haze: heat_haze && has(&|p| heat_haze_patch(p).is_some()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Hand-written programs of the shapes looked for.
    const ENDPGM: u32 = 0xbf81_0000;
    const NOP: u32 = 0xbf80_0000;
    const WAIT: u32 = 0xbf8c_0000;
    const HEAT_HAZE: Strips = Strips { heat_haze: true };
    const ALL: Strips = Strips { heat_haze: true };

    fn program(stage: HwStage, words: &[u32]) -> NativeProgram {
        NativeProgram {
            stage,
            wave64: true,
            vgprs: 64,
            layout: Vec::new(),
            used: Vec::new(),
            io: Default::default(),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    fn padded(stage: HwStage, head: &[u32], skip: usize) -> NativeProgram {
        let mut words = head.to_vec();
        words.resize(words.len() + skip, NOP);
        words.push(ENDPGM);
        program(stage, &words)
    }

    /// EarlyComposite_HeatHaze guard: s_buffer_load_dwordx2 @ 0x118 -> s_cbranch_vccnz +0x12a.
    fn early_composite() -> NativeProgram {
        padded(
            HwStage::Ps,
            &[
                0xf424_0016,
                0xfa00_0118, // s_buffer_load_dwordx2 s[0:1], s[44:47], 0x118
                WAIT,
                0x8800_0100, // s_or_b32 s0, s0, s1
                0xbf07_8000, // s_cmp_lg_u32 s0, 0
                0x8500_80c1, // s_cselect_b32 s0, -1, 0
                0x7e0a_0200, // v_mov_b32 v5, s0
                0x7d84_0ac1, // v_cmp_eq_u32 vcc, -1, v5
                0x7e0a_0302, // v_mov_b32 v5, v2
                0x7e0e_0300, // v_mov_b32 v7, v0
                0x8aea_6a7e, // s_andn2_b64 vcc, exec, vcc
                0xbf87_012a, // s_cbranch_vccnz +0x12a
            ],
            0x12a,
        )
    }

    /// CS_ApplyDiffusionInScattering_HeatHaze guard: s_and_saveexec_b64 s[74:75], vcc.
    fn scattering_direct() -> NativeProgram {
        padded(
            HwStage::Cs,
            &[
                0xbeca_246a, // s_and_saveexec_b64 s[74:75], vcc
                0xbf88_0002, // s_cbranch_execz +2
                0x7e12_0280, // v_mov_b32 v9, 0
                0xbf8c_3f70, // s_waitcnt vmcnt(0)
                0x8afe_7e4a, // s_andn2_b64 exec, s[74:75], exec
                0xbf88_015e, // s_cbranch_execz +0x15e
                0x7c22_24ff,
                0x3727_c5ac, // v_cmpx_lt_f32 exec, 1e-5, v18
            ],
            0x15e,
        )
    }

    /// CS_IndirectApplyDiffusionInScattering_HeatHaze guard: v_cmpx_eq_u32 exec, 0, v8.
    fn scattering_indirect() -> NativeProgram {
        padded(
            HwStage::Cs,
            &[
                0x7da4_1080, // v_cmpx_eq_u32 exec, 0, v8
                0xbf88_0002, // s_cbranch_execz +2
                0x7e14_0280, // v_mov_b32 v10, 0
                0xbf8c_3f70, // s_waitcnt vmcnt(0)
                0x8afe_7e4a, // s_andn2_b64 exec, s[74:75], exec
                0xbf88_015d, // s_cbranch_execz +0x15d
                0x7c22_26ff,
                0x3727_c5ac, // v_cmpx_lt_f32 exec, 1e-5, v19
            ],
            0x15d,
        )
    }

    fn names(p: &NativeProgram, at: &[(usize, u32)]) -> Vec<&'static str> {
        let insns = gfx10::decode(&p.code).unwrap();
        at.iter().map(|&(a, _)| insns.iter().find(|i| i.offset == a).unwrap().name().unwrap()).collect()
    }

    #[test]
    fn nothing_is_stripped_from_what_is_no_container() {
        assert_eq!(postfx_strips_for(b"HeatHaze", ALL), Strips::default());
        assert_eq!(postfx_strips_for(b"PS_EarlyComposite_HeatHaze_Simple", ALL), Strips::default());
    }

    #[test]
    fn nothing_changes_without_a_strip() {
        for mut p in [early_composite(), scattering_direct(), scattering_indirect()] {
            let original = p.code.clone();
            assert!(patches(&p, Strips::default()).is_empty());
            // Neither outside any scope (this thread's default) nor inside one that asks nothing.
            assert!(!asked());
            apply(&mut p);
            with_postfx_strips(Strips::default(), || {
                assert!(!asked());
                apply(&mut p);
            });
            assert_eq!(p.code, original);
        }
        let none = Strips::default();
        assert_eq!(postfx_strips_for(b"Composite HeatHaze", none), none);
    }

    #[test]
    fn each_strip_patches_only_its_own_shape() {
        // The same programs, a stage they do not run at: nothing.
        let mut cs_composite = early_composite();
        cs_composite.stage = HwStage::Cs;
        let mut ps_direct = scattering_direct();
        ps_direct.stage = HwStage::Ps;
        let mut vs_indirect = scattering_indirect();
        vs_indirect.stage = HwStage::Vs;
        for p in [cs_composite, ps_direct, vs_indirect] {
            assert!(patches(&p, ALL).is_empty());
        }
        // A scattering guard without the amplitude threshold after it: nothing.
        let mut words: Vec<u32> = scattering_direct().code.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        words[7] = 0x3f80_0000;
        assert!(patches(&program(HwStage::Cs, &words), ALL).is_empty());
        // An early composite whose load is not of the heat haze constants: nothing.
        let mut words: Vec<u32> = early_composite().code.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        words[1] = 0xfa00_0110;
        assert!(patches(&program(HwStage::Ps, &words), ALL).is_empty());
    }

    #[test]
    fn the_strips_are_put_back() {
        let mut p = early_composite();
        let original = p.code.clone();
        with_postfx_strips(ALL, || {
            assert_eq!(STRIPS.get(), ALL);
            assert!(asked());
            apply(&mut p);
        });
        assert_eq!(p.code.chunks(4).zip(original.chunks(4)).filter(|(a, b)| a != b).count(), 1);
        assert_eq!(STRIPS.get(), Strips::default());
        // Put back when the translation unwinds too.
        let unwound =
            std::panic::catch_unwind(|| with_postfx_strips(ALL, || -> usize { panic!("a translation that panics") }));
        assert!(unwound.is_err());
        assert_eq!(STRIPS.get(), Strips::default());
        // And nested: the outer strips again after the inner scope.
        with_postfx_strips(HEAT_HAZE, || {
            with_postfx_strips(Strips::default(), || assert_eq!(STRIPS.get(), Strips::default()));
            assert_eq!(STRIPS.get(), HEAT_HAZE);
        });
    }

    #[test]
    fn heat_haze_guards_skip_only_when_asked() {
        let mut ps = early_composite();
        assert!(patches(&ps, Strips { heat_haze: false }).is_empty());
        let found = patches(&ps, HEAT_HAZE);
        assert_eq!(found, [(44, 0xbf82_012a)]);
        with_postfx_strips(HEAT_HAZE, || apply(&mut ps));
        assert_eq!(names(&ps, &found), ["s_branch"]);

        // s_and_saveexec_b64 s[74:75], vcc -> s_mov_b64 s[74:75], exec.
        let mut cs_direct = scattering_direct();
        assert!(patches(&cs_direct, Strips { heat_haze: false }).is_empty());
        let found = patches(&cs_direct, HEAT_HAZE);
        assert_eq!(found, [(0, 0xbeca_047e)]);
        with_postfx_strips(HEAT_HAZE, || apply(&mut cs_direct));
        assert_eq!(names(&cs_direct, &found), ["s_mov_b64"]);

        // v_cmpx_eq_u32 exec, 0, v8 -> s_nop.
        let mut cs_indirect = scattering_indirect();
        assert!(patches(&cs_indirect, Strips { heat_haze: false }).is_empty());
        let found = patches(&cs_indirect, HEAT_HAZE);
        assert_eq!(found, [(0, NOP)]);
        with_postfx_strips(HEAT_HAZE, || apply(&mut cs_indirect));
        assert_eq!(names(&cs_indirect, &found), ["s_nop"]);
    }

    /// The six programs of the game build the strip is for, by the hash a program is known by.
    const PATCHED: [&str; 6] = [
        "1965252b040ab7a1", // PS_EarlyComposite_HeatHaze_Simple_Downsample
        "2c2075d881142585", // CS_ApplyDiffusionInScattering_HeatHaze
        "2ec90dde3a54bd61", // PS_EarlyComposite_HeatHaze_Double
        "6866a329e6c04b06", // PS_EarlyComposite_HeatHaze_Double_Downsample
        "731a39171b568298", // CS_IndirectApplyDiffusionInScattering_HeatHaze
        "82d44f765c54eb89", // PS_EarlyComposite_HeatHaze_Simple
    ];

    /// The whole corpus: the matchers find the six programs and no other (asked of every
    /// program of every container, whatever its name or size), one word each; the cheap gate
    /// ([`postfx_strips_for`]) names the same six; each of the six translates with and without
    /// the strip, as three hosts take them (the console's waves, NVIDIA's waves of 32, AMD), to DXIL the validator takes; without
    /// the strip, inside a scope that asks nothing and outside any, to the same bytes.
    #[test]
    #[ignore = "requires LARP_TEST_CONTAINERS pointing at .cdxil shader containers"]
    fn heat_haze_containers_match_and_validate_with_dxil() {
        let dir = std::env::var("LARP_TEST_CONTAINERS").expect("set LARP_TEST_CONTAINERS");
        let path = super::super::validator::Validator::default_path().expect("dxil.dll not found");
        let mut validator = super::super::validator::Validator::load(Some(&path)).expect("load dxil.dll");
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "cdxil"))
            .collect();
        entries.sort_by_key(|e| e.file_name());
        let (mut containers, mut programs, mut named) = (0usize, 0usize, 0usize);
        let mut matched: Vec<String> = Vec::new();
        let mut gated: Vec<String> = Vec::new();
        for entry in &entries {
            let name = entry.file_name().to_string_lossy().trim_end_matches(".cdxil").to_owned();
            let bytes = std::fs::read(entry.path()).expect("read container");
            containers += 1;
            named += usize::from(bytes.windows(8).any(|w| w == b"HeatHaze"));
            if postfx_strips_for(&bytes, HEAT_HAZE).heat_haze {
                gated.push(name.clone());
            }
            // (the matchers themselves, without the gate's name and size tests)
            let Ok(c) = Container::parse(&bytes) else { continue };
            let Some(dxil) = c.part(FourCC::DXIL) else { continue };
            let Ok(all) = crate::native_programs(dxil.data) else { continue };
            for p in &all {
                programs += 1;
                let found = patches(p, HEAT_HAZE);
                if heat_haze_patch(p).is_some() || !found.is_empty() {
                    assert_eq!(found.len(), 1, "{name}: one word");
                    let (at, word) = found[0];
                    let was = u32::from_le_bytes(p.code[at..at + 4].try_into().unwrap());
                    let mut q = p.clone();
                    with_postfx_strips(HEAT_HAZE, || apply(&mut q));
                    let words = q.code.chunks(4).zip(p.code.chunks(4)).filter(|(a, b)| a != b).count();
                    assert_eq!(words, 1, "{name}: one word changed");
                    eprintln!(
                        "MATCHED {name} {:?} wave64={} at {at:#x}: {was:08x} ({}) -> {word:08x} ({}); rules by hash: {}",
                        p.stage,
                        p.wave64,
                        names(p, &found)[0],
                        names(&q, &found)[0],
                        super::super::rules_for(&bytes) != super::super::by_hash::NO_RULES
                    );
                    matched.push(name.clone());
                }
            }
        }
        eprintln!("{containers} containers, {programs} programs, {named} name HeatHaze, {} matched", matched.len());
        assert_eq!(matched, PATCHED, "the programs the matchers find");
        assert_eq!(gated, PATCHED, "the programs the gate names");
        let was = (super::super::host_uses_wave32(), super::super::host_nvidia(), super::super::host_is_amd());
        // (the console's waves; an NVIDIA card's waves of 32; an AMD card)
        for (wave, nvidia, amd) in [(0u32, false, false), (32, true, false), (0, false, true)] {
            super::super::set_host_max_wave(wave);
            super::super::set_host_nvidia(nvidia);
            super::super::set_host_amd(amd);
            for name in PATCHED {
                let bytes = std::fs::read(std::path::Path::new(&dir).join(format!("{name}.cdxil"))).unwrap();
                super::super::clear_reuse();
                let mut base = super::super::translate(&bytes).expect("baseline translate");
                let none =
                    with_postfx_strips(Strips::default(), || super::super::translate(&bytes).expect("translate"));
                assert_eq!(base.dxil, none.dxil, "{name}: a scope that asks nothing changes nothing");
                let mut patched =
                    with_postfx_strips(HEAT_HAZE, || super::super::translate(&bytes).expect("patched translate"));
                assert_ne!(base.dxil, patched.dxil, "{name}: patch did not change DXIL");
                let again = super::super::translate(&bytes).expect("translate");
                assert_eq!(base.dxil, again.dxil, "{name}: the strip leaves nothing behind");
                let mut quad = with_postfx_strips(HEAT_HAZE, || {
                    super::super::translate_quad_masked(&bytes).expect("patched quad mask translate")
                });
                validator.validate(&mut base.dxil).unwrap_or_else(|e| panic!("{name}: base: {e}"));
                validator.validate(&mut patched.dxil).unwrap_or_else(|e| panic!("{name}: patched: {e}"));
                validator.validate(&mut quad.dxil).unwrap_or_else(|e| panic!("{name}: patched quad mask: {e}"));
                eprintln!(
                    "VALIDATED {name} host max wave {wave} nvidia={nvidia} amd={amd}: base={}B -> patched={}B (dxil.dll OK, both forms)",
                    base.dxil.len(),
                    patched.dxil.len()
                );
            }
        }
        super::super::set_host_max_wave(if was.0 { 32 } else { 0 });
        super::super::set_host_nvidia(was.1);
        super::super::set_host_amd(was.2);
    }
}
