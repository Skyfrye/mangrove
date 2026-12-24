//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

/// The translator's own sources, by which translations kept on disk tell
/// whether this translator made them (`larp-gpu` `shader_cache`): a
/// rebuild that changed no file here keeps them (the fork larp-amd,
/// 4436f8f1). Every source file of the crate but the data files of the
/// rules by hash (`emit/by_hash/*.rs` and `emit/sites/table.rs`, the
/// tables read by the code of `emit::by_hash` and `emit::sites`): each
/// translation is kept by what of them applies to its program instead
/// ([`emit::rules_for`]).
pub fn sources() -> &'static [&'static str] {
    &[
        include_str!("bvh.rs"),
        include_str!("dxbc.rs"),
        include_str!("dxil.rs"),
        include_str!("emit/abi.rs"),
        include_str!("emit/alike.rs"),
        include_str!("emit/bitcode.rs"),
        include_str!("emit/bitcode/fast.rs"),
        include_str!("emit/bitcode/lane_loop.rs"),
        include_str!("emit/bitcode/lanes.rs"),
        include_str!("emit/bitcode/opt.rs"),
        include_str!("emit/bitcode/opt/bindless.rs"),
        include_str!("emit/bitcode/opt/dom_loads.rs"),
        include_str!("emit/bitcode/opt/early_depth.rs"),
        include_str!("emit/bitcode/opt/empty_loops.rs"),
        include_str!("emit/bitcode/opt/exec.rs"),
        include_str!("emit/bitcode/opt/guarded.rs"),
        include_str!("emit/bitcode/opt/guards.rs"),
        include_str!("emit/bitcode/opt/half.rs"),
        include_str!("emit/bitcode/opt/idioms.rs"),
        include_str!("emit/bitcode/opt/inputs.rs"),
        include_str!("emit/bitcode/opt/int_range.rs"),
        include_str!("emit/bitcode/opt/known_count.rs"),
        include_str!("emit/bitcode/opt/nextgen.rs"),
        include_str!("emit/bitcode/opt/ping_pong.rs"),
        include_str!("emit/bitcode/opt/pressure.rs"),
        include_str!("emit/bitcode/opt/quad_fold.rs"),
        include_str!("emit/bitcode/opt/reads.rs"),
        include_str!("emit/bitcode/opt/view_id.rs"),
        include_str!("emit/bitcode/opt/vodka.rs"),
        include_str!("emit/bitcode/opt/wave32.rs"),
        include_str!("emit/bitcode/opt/wave_uniform.rs"),
        include_str!("emit/bitcode/opt/wide.rs"),
        include_str!("emit/bitcode/pairs.rs"),
        include_str!("emit/bitcode/probe.rs"),
        include_str!("emit/bitcode/rect_vs.rs"),
        include_str!("emit/bitcode/twice.rs"),
        include_str!("emit/buffer_tests.rs"),
        include_str!("emit/by_hash.rs"),
        include_str!("emit/container.rs"),
        include_str!("emit/counted.rs"),
        include_str!("emit/fma_split.rs"),
        include_str!("emit/halves.rs"),
        include_str!("emit/host.rs"),
        include_str!("emit/intersect.rs"),
        include_str!("emit/lower.rs"),
        include_str!("emit/made.rs"),
        include_str!("emit/nonuniform.rs"),
        include_str!("emit/mod.rs"),
        include_str!("emit/own_bits.rs"),
        include_str!("emit/phase4.rs"),
        include_str!("emit/postfx.rs"),
        include_str!("emit/probe.rs"),
        include_str!("emit/promote.rs"),
        include_str!("emit/rect.rs"),
        include_str!("emit/rayquery.rs"),
        include_str!("emit/reuse.rs"),
        include_str!("emit/sampler.rs"),
        include_str!("emit/shader.rs"),
        include_str!("emit/sites.rs"),
        include_str!("emit/threading.rs"),
        include_str!("emit/validator.rs"),
        include_str!("emit/vertex_form.rs"),
        include_str!("emit/wave.rs"),
        include_str!("gfx10/fields.rs"),
        include_str!("gfx10/mod.rs"),
        include_str!("gfx10/opcodes.rs"),
        include_str!("gfx10/sp3.rs"),
        include_str!("io.rs"),
        include_str!("ir.rs"),
        include_str!("lib.rs"),
        include_str!("native.rs"),
        include_str!("resource.rs"),
        include_str!("spill.rs"),
        include_str!("structure.rs"),
    ]
}

/// The switches the translation of a shader reads (`LARP_...`): part of
/// what a kept translation was made with. The screen effect options
/// (`LARP_HEAT_HAZE` and its `heat_haze` settings row) are not among them:
/// the translator reads none of them, `larp-gpu`'s `shader_cache` takes them
/// from the settings and keys only the programs they change
/// ([`emit::with_postfx_strips`]).
pub const SWITCHES: &[&str] = &[
    "LARP_LOOP_ONE_EXIT",
    "LARP_LOOP_REPORT",
    "LARP_MESH_EDGE_FLAGS",
    "LARP_MESHVS_HOIST",
    "LARP_MESHVS_ONE_COMPANION",
    "LARP_SHADER_ADDR_FUSE",
    "LARP_SHADER_BUFFER_FORMATS",
    "LARP_SHADER_EDGE_BLOCKS",
    "LARP_SHADER_F16_NARROW",
    "LARP_SHADER_GUARD_RUNS",
    "LARP_SHADER_LEGACY_MUL",
    "LARP_SHADER_LICM",
    "LARP_SHADER_LOOP_LIMIT",
    "LARP_SHADER_OPT",
    "LARP_SHADER_PAGE_SPLIT",
    "LARP_SHADER_RAW_OPT",
    "LARP_SHADER_ROUNDED_POINT",
    "LARP_SHADER_SHIFT_OPT",
    "LARP_SHADER_SLOW_MASK",
    "LARP_SIZE_VIEW_OWN",
    "LARP_SOFT_RT",
    "LARP_TABLE_CBV",
    "LARP_TABLE_SRV_CBV",
    "LARP_HANDLE_HOIST",
    "LARP_SHADER_PLAIN_MINMAX",
    "LARP_HEAP_FIRST_LANE",
    "LARP_NO_LIVE_QUADS",
    "LARP_USER_ZERO",
    "LARP_WAVE_WIDE_RULES",
    "LARP_SHADER_UNIFORM_ACC",
    "LARP_REMATERIALIZE",
    "LARP_SCHED_LOADS",
    "LARP_WAVE32_INTRINSICS",
    "LARP_PIXEL_WAVE_SKIP",
    "LARP_LOWER_IDIOMS",
    // Promoted bindings (`emit::abi`, port of skuza-oss/vodka; all off by default).
    "LARP_PROMOTE_BINDINGS",
    "LARP_UNIFIED_ABI_PLANNER",
    "LARP_PROMOTE_SAMPLERS",
    "LARP_PROMOTE_TABLE_UAVS",
    "LARP_STAGE_WEIGHTS",
    "LARP_ROOT_BUDGET_GUARD",
    "LARP_JOINED_TABLES",
    "LARP_PROMOTE_TABLE_SRVS",
    "LARP_PROMOTE_CBVS",
    "LARP_PROMOTE_SRVS",
    "LARP_BOUNDED_ROOT_BYTES",
    "LARP_SHADER_PROFILES",
    "LARP_WAVE_UNIFORM_OPT",
    "LARP_PAIRED_SHADOWS",
    "LARP_HEAP_NONUNIFORM",
    "LARP_UNIFORM_FIRST_LANE",
    "LARP_JOIN_EDGES",
    "LARP_COHERENT_VIEWS",
    "LARP_BVH_FENCES",
    "LARP_F16_NATIVE",
    "LARP_RQ_COMMITTED_GUARD",
    "LARP_EXEC_CLEANUP",
    "LARP_EXEC_EDGES",
    "LARP_GFX_REG_OPT",
    "LARP_NEXTGEN_CODEGEN",
    "LARP_INPUT_CASTS",
    "LARP_LOCAL_INPUTS",
    "LARP_LOCAL_LANE_READS",
    "LARP_FORWARD_RAW_LANES",
    "LARP_HALF_INDEX",
    "LARP_MATERIAL_READS",
    "LARP_EXACT_VIEW_ID",
    "LARP_EARLY_DEPTH_RECOVER",
    "LARP_MESH_THREAD_BOUNDS",
    "LARP_HOST_FLOAT",
    "LARP_CLASS_CONE_MUL",
    "LARP_BINDLESS_WIDE",
    "LARP_PINGPONG_EXCHANGE",
];

/// Which translator this is: the BLAKE3 of [`sources`] (each text's length,
/// then the text), in hex.
pub fn sources_digest() -> &'static str {
    static DIGEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DIGEST.get_or_init(|| {
        let mut hash = blake3::Hasher::new();
        for source in sources() {
            hash.update(&(source.len() as u64).to_le_bytes());
            hash.update(source.as_bytes());
        }
        hash.finalize().to_hex().to_string()
    })
}

/// The output versions: what full runs of the corpus found translators'
/// output to be (`output-digests.txt`, written by `larp corpus
/// check-version`; [`output_versions`] reads it).
pub const OUTPUT_DIGESTS: &str = include_str!("../output-digests.txt");

/// A line of [`OUTPUT_DIGESTS`]: the translator whose [`sources_digest`] is
/// `sources` translated the whole corpus to these digests (`larp corpus
/// digest` of a run with the host settings of NVIDIA, `nv`, and of AMD,
/// `amd`, every switch of [`SWITCHES`] unset). `version` numbers the
/// outputs: lines with the same digests have the same version, a new output
/// the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputVersion {
    pub version: u32,
    pub nv: String,
    pub amd: String,
    pub sources: String,
}

/// The lines of an `output-digests.txt`: `<version> nv=<digest> amd=<digest>
/// sources=<digest>`, digests in lowercase hex (32 digits for the outputs,
/// 64 for the sources). Blank lines, `#` comments and malformed lines are
/// left out.
pub fn output_versions(text: &str) -> Vec<OutputVersion> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let mut words = line.split_whitespace();
            let version = words.next()?.parse().ok()?;
            let mut field = |name: &str, digits: usize| -> Option<String> {
                let value = words.next()?.strip_prefix(name)?.strip_prefix('=')?;
                let hex = value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
                (value.len() == digits && hex).then(|| value.to_owned())
            };
            let nv = field("nv", 32)?;
            let amd = field("amd", 32)?;
            let sources = field("sources", 64)?;
            words.next().is_none().then_some(OutputVersion { version, nv, amd, sources })
        })
        .collect()
}

/// This translator's output version, if a full run of the corpus checked it:
/// the line of [`OUTPUT_DIGESTS`] that names its [`sources_digest`]. The
/// shader cache (`larp-gpu` `shader_cache`) keeps translations by that
/// line's digests, so a rebuild that changes no translation keeps every one
/// it cached; a translator not named there keeps them by its sources, as
/// before (any change of its text translates everything again).
pub fn output_version() -> Option<&'static OutputVersion> {
    static VERSION: std::sync::OnceLock<Option<OutputVersion>> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            let mine = sources_digest();
            output_versions(OUTPUT_DIGESTS).into_iter().find(|v| v.sources == mine)
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every line of `output-digests.txt` that is not blank or a comment is
    /// a version line, each translator is named once, and lines have the
    /// same version exactly when they have the same digests, numbered from
    /// 1 in the order the outputs first appear.
    #[test]
    fn the_output_digests_are_well_formed() {
        let written = OUTPUT_DIGESTS
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .count();
        let lines = output_versions(OUTPUT_DIGESTS);
        assert_eq!(lines.len(), written, "a malformed line in output-digests.txt");
        let mut seen: Vec<(&str, &str, u32)> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            assert!(
                lines[..i].iter().all(|o| o.sources != l.sources),
                "translator {} named twice",
                l.sources
            );
            match seen.iter().find(|s| (s.0, s.1) == (l.nv.as_str(), l.amd.as_str())) {
                Some(s) => assert_eq!(s.2, l.version, "the same output under two versions"),
                None => {
                    assert_eq!(l.version as usize, seen.len() + 1, "versions are numbered in order");
                    seen.push((&l.nv, &l.amd, l.version));
                }
            }
        }
    }

    #[test]
    fn output_version_lines_are_read() {
        let nv = "0123456789abcdef0123456789abcdef";
        let amd = "fedcba9876543210fedcba9876543210";
        let src = "ab".repeat(32);
        let text = format!(
            "# a comment\n\n1 nv={nv} amd={amd} sources={src}\n  2 nv={amd} amd={nv} sources={src}  \n\
             3 nv={nv} amd={amd}\n4 nv={nv} amd={amd} sources={src} more\n5 nv={} amd={amd} sources={src}\n\
             x nv={nv} amd={amd} sources={src}\n6 amd={amd} nv={nv} sources={src}\n",
            nv.to_uppercase()
        );
        let lines = output_versions(&text);
        let line = |version: u32, nv: &str, amd: &str| OutputVersion {
            version,
            nv: nv.into(),
            amd: amd.into(),
            sources: src.clone(),
        };
        assert_eq!(lines, [line(1, nv, amd), line(2, amd, nv)]);
    }

    #[test]
    fn the_sources_digest_is_hex_and_steady() {
        let d = sources_digest();
        assert_eq!(d.len(), 64);
        assert!(d.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(d, sources_digest());
    }
}
