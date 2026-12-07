//! The title's culling on the card always gets its pipelines
//! (`LARP_CULL_FIRST`, on; `=0` as before).
//!
//! Each frame the title builds a depth pyramid (`CS_InitDepthPyramid3x3`,
//! `CS_DepthPyramid2`/`4`, `PS_DownsampleMinDepth`), resets its counts
//! (`CS_InitBatchCullDispatchArgs`, `CS_BatchCullInitArgs`,
//! `CS_InitTotalCulledMeshlets`, `CS_ClearCulledMeshletOffsets`,
//! `CS_AllocBatchCSCullOutput`) and culls (`CS_BatchCullMeshlets` and its
//! forms, `CS_Prop_`/`Tree_`/`Grass_`/`Slod_`/`Simple_BatchCull`,
//! `CS_Visibility`, `CS_CullMaskPass`) into the counts its indirect mesh
//! dispatches read. One of them dropped leaves those draws with another
//! frame's counts: trees and objects flicker in and out.
//!
//! The compute passes are already waited for (`Pending::lasting` in
//! `crate::pipeline::make`), but the pyramid's pixel pass was not: in the
//! world a draw whose pipeline is not made is skipped while a worker makes
//! it (`LARP_PIPELINE_SKIP`). With this on, a pipeline holding one of these
//! programs counts as lasting: it is never skipped, and is waited for as
//! dispatches are.
//!
//! Ported from DelusionFix 0c140ef (`cullfirst.rs`, DelusionalWizard), which
//! took it from DILIH 1.1 (`DILIH_CULL_FIRST`); the same idea as
//! SousaTrashBin d15688bb and gamingwithhomie/larp PR #764.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// The program name a shader container carries (`group:Name_hash`, ending
/// in `_Wrapped` in the container).
pub(crate) fn program_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let at = container.windows(END.len()).position(|w| w == END)?;
    let start = container[..at]
        .iter()
        .rposition(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b':'))
        .map_or(0, |i| i + 1);
    (at - start >= 4).then(|| std::str::from_utf8(&container[start..at]).ok()).flatten()
}

/// A program name without its group (`group:`) and its hash suffix
/// (`_445ed429`).
pub(crate) fn bare(name: &str) -> &str {
    let name = name.rsplit(':').next().unwrap_or(name);
    match name.rsplit_once('_') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_hexdigit()) => head,
        _ => name,
    }
}

/// Whether the program named `name` builds the depth pyramid, resets the
/// culling's counts or culls.
fn in_chain(name: &str) -> bool {
    let n = bare(name);
    [
        "DepthPyramid",
        "DownsampleMinDepth",
        "HiZ",
        "Hiz",
        "BatchCull",
        "CullMeshlets",
        "CulledMeshlet",
        "BatchCSCull",
        "BatchNoCull",
        "CullMaskPass",
    ]
    .iter()
    .any(|part| n.contains(part))
        || n == "CS_Visibility"
}

/// Programs found in the chain so far, said one by one up to [`SAID`].
static FOUND: AtomicU32 = AtomicU32::new(0);
const SAID: u32 = 48;

/// Whether a `stage` shader with `container` (logged as `hash`) is part of
/// the culling chain: compute and pixel programs only. Read once per
/// container, when the title first passes it (`crate::pipeline`).
pub(crate) fn of_container(stage: &str, container: &[u8], hash: &str) -> bool {
    if !matches!(stage, "compute" | "pixel") {
        return false;
    }
    let Some(name) = program_name(container).filter(|n| in_chain(n)) else {
        return false;
    };
    let n = FOUND.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= SAID {
        tracing::info!(n, stage, hash, name, "culling chain: a program of it (LARP_CULL_FIRST: never skipped, waited for)");
    }
    true
}

/// `LARP_CULL_FIRST` (on; `=0` off).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_CULL_FIRST").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "culling: pipelines of the title's culling chain (depth pyramid, count resets, culls) are never skipped and \
             are waited for as dispatches are (LARP_CULL_FIRST=0: as other draws)"
        );
        on
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_read_from_the_container() {
        assert_eq!(
            program_name(b"\0\x01billboard_nobump:CS_RaytracingResolve_a56bfb9c_Wrapped\0"),
            Some("billboard_nobump:CS_RaytracingResolve_a56bfb9c")
        );
        assert_eq!(program_name(b"nothing here"), None);
        assert_eq!(program_name(b"\0ab_Wrapped"), None);
    }

    #[test]
    fn the_chain_is_known_by_name() {
        for n in [
            "g:CS_InitDepthPyramid3x3_0123abcd",
            "CS_DepthPyramid4",
            "PS_DownsampleMinDepth",
            "CS_InitBatchCullDispatchArgs",
            "CS_BatchCullInitArgs",
            "CS_InitTotalCulledMeshlets",
            "CS_ClearCulledMeshletOffsets",
            "CS_AllocBatchCSCullOutput",
            "x:CS_BatchCullMeshlets_Prev_deadbeef",
            "CS_Tree_BatchCull",
            "CS_Visibility",
            "g:CS_Visibility_0123abcd",
            "CS_CullMaskPass",
        ] {
            assert!(in_chain(n), "{n}");
        }
        for n in ["CS_LodBlend", "CS_RaytracingResolve", "PS_Visibility2", "CS_Tonemap_0123abcd", "CS_VisibilityBuffer"] {
            assert!(!in_chain(n), "{n}");
        }
    }

    #[test]
    fn only_compute_and_pixel_programs_count() {
        let c = b"\0a:PS_DownsampleMinDepth_0123abcd_Wrapped\0";
        assert!(of_container("pixel", c, "t"));
        assert!(of_container("compute", b"a:CS_Tree_BatchCull_0123abcd_Wrapped", "t"));
        assert!(!of_container("vertex", c, "t"));
        assert!(!of_container("pixel", b"a:PS_Tonemap_0123abcd_Wrapped", "t"));
    }
}
