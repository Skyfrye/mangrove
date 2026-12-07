//! The title's one-time passes always get their pipelines
//! (`LARP_ONE_TIME_PASSES`, on; `=0` as before).
//!
//! Some passes run once, or once for each character, and what they draw is
//! read from then on: the lookup tables the lighting reads, integrated when
//! the title sets up its renderer (`PS_IntegrateEnvBRDF` and its `_Beckmann`
//! and `_ThinFilm` forms, `PS_IridescenceSpectralIntegration`,
//! `PS_AreaLightIlluminance`, `PS_AnisotropicPhaseFunction`), and a
//! character's decorations, blended and baked into its skin when it is made
//! (`PS_DecorationBlend_*`, `PS_BakeDecorations_*`). Such a draw skipped
//! while its pipeline is being made (`LARP_PIPELINE_SKIP`) is not drawn
//! again: the table stays empty (skin black, interiors crushed to black) or
//! the character goes without its decorations for as long as it lives.
//!
//! With this on, a pipeline holding one of these pixel programs counts as
//! lasting (`Pending::lasting` in `crate::pipeline::make`), as the culling
//! chain's do (`crate::cullfirst`): it is never skipped, and is waited for
//! as dispatches are. Four forms of the decoration passes were lasting
//! already, by hash (`crate::draw::BAKE_PIXEL_SHADERS`); by name every form
//! is found (a listing of the title's programs has ten forms of the
//! decoration passes, and the six tables).
//!
//! From larp-amd fea84bb0 (gamingwithhomie, gamingwithhomie/larp c048b3a,
//! issue #335), which adds eight of these programs to the bake's hash list.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// Whether the program named `name` (`group:Name_hash`) is one of the
/// one-time passes.
fn one_time(name: &str) -> bool {
    let n = crate::cullfirst::bare(name);
    [
        "PS_DecorationBlend",
        "PS_BakeDecorations",
        "PS_IntegrateEnvBRDF",
    ]
    .iter()
    .any(|p| n.starts_with(p))
        || [
            "PS_IridescenceSpectralIntegration",
            "PS_AreaLightIlluminance",
            "PS_AnisotropicPhaseFunction",
        ]
        .contains(&n)
}

/// Programs found so far, said one by one up to [`SAID`].
static FOUND: AtomicU32 = AtomicU32::new(0);
const SAID: u32 = 32;

/// Whether a `stage` shader with `container` (logged as `hash`) is one of
/// the one-time passes: pixel programs only. Read once per container, when
/// the title first passes it (`crate::pipeline`).
pub(crate) fn of_container(stage: &str, container: &[u8], hash: &str) -> bool {
    if stage != "pixel" {
        return false;
    }
    let Some(name) = crate::cullfirst::program_name(container).filter(|n| one_time(n)) else {
        return false;
    };
    let n = FOUND.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= SAID {
        tracing::info!(
            n,
            hash,
            name,
            "one-time pass: a program of one (LARP_ONE_TIME_PASSES: never skipped, waited for)"
        );
    }
    true
}

/// `LARP_ONE_TIME_PASSES` (on; `=0` off).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_ONE_TIME_PASSES").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "one-time passes: pipelines of the lighting's lookup tables and the characters' decoration bake are \
             never skipped and are waited for as dispatches are (LARP_ONE_TIME_PASSES=0: as other draws)"
        );
        on
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_passes_are_known_by_name() {
        for n in [
            "PS_DecorationBlend_0011_ff00f5de",
            "PS_DecorationBlend_0000_ff00f5de",
            "PS_DecorationBlend_1011_ff00f5de",
            "PS_BakeDecorations_1010_b1e4d949",
            "PS_IntegrateEnvBRDF_e4d137db",
            "PS_IntegrateEnvBRDF_Beckmann_e4d137db",
            "PS_IntegrateEnvBRDF_ThinFilm_e4d137db",
            "PS_IridescenceSpectralIntegration_e4d137db",
            "PS_AreaLightIlluminance_e4d137db",
            "g:PS_AnisotropicPhaseFunction_e4d137db",
        ] {
            assert!(one_time(n), "{n}");
        }
        for n in [
            "VS_screenTransformS_e4d137db",
            "PS_AreaLight_0123abcd",
            "PS_Tonemap_0123abcd",
            "CS_IntegrateEnvBRDF_0123abcd",
            "PS_DownsampleMinDepth",
        ] {
            assert!(!one_time(n), "{n}");
        }
    }

    #[test]
    fn only_pixel_programs_count() {
        let c = b"\0PS_IntegrateEnvBRDF_e4d137db_Wrapped\0";
        assert!(of_container("pixel", c, "t"));
        assert!(!of_container("vertex", c, "t"));
        assert!(!of_container("compute", c, "t"));
        assert!(!of_container(
            "pixel",
            b"\0PS_Tonemap_0123abcd_Wrapped\0",
            "t"
        ));
    }
}
