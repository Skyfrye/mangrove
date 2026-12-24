//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A view
//!   table (CBV/SRV/UAV) is the byte offset of its list in
//!   `t<`[`SLOT_TABLES`]`>` times 8 (below); a sampler table is the byte
//!   offset of its first descriptor in its heap, the descriptor index times
//!   16 (the console's descriptor size). The code adds offsets in the
//!   console's units (32 bytes a view descriptor, 16 a sampler). The heap
//!   bases of dynamic resources are 0 and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`. The root signature needs
//!   `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//!   - A view descriptor loaded through a root parameter of type `Table` is
//!     the view at the heap slot the host wrote in dword (address / 32) of
//!     the raw buffer `t<`[`SLOT_TABLES`]`>` in [`ROOT_CBV_SPACE`] (listed
//!     in [`HostShader::root_srvs`]): the stage's lists of host view slots,
//!     one per view table.
//!   - A table's constant view is no descriptor of its own: the dword of
//!     its list says where its constants lie, in the raw view of the title
//!     memory the card reads in place ([`heap_view_slot`], by offset:
//!     [`CONSTANTS_IN_HEAP`]) or at the start of a raw view the host made
//!     for them, and the scalar loads of the console code read raw bytes
//!     there.
//!   - A sampler descriptor through a table, and any descriptor through the
//!     heap itself (root types `ResourceHeap`, `SamplerHeap`: an index the
//!     program computes), is at the index the console address gives: the
//!     host heaps keep the title's order for the title's own slots. A
//!     computed view index is clamped to [`view_title_limit`], the null
//!     slot that ends the title's slots in the host heap.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling: an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch**. The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.

// (vodka's kinds and bundle modes that the lowering here never asks for stay, as the planner's
// tests check them)
#[cfg_attr(not(test), allow(dead_code))]
mod abi;
mod alike;
mod bitcode;
/// Typed buffer accesses run on the host GPU (normalized codes, d16 data).
#[cfg(test)]
mod buffer_tests;
pub(crate) mod by_hash;
/// `LARP_HELPER_REDUCE`: a pixel helper lane's own value from a wave reduction.
#[cfg(test)]
mod helper_reduce_tests;
/// `LARP_QUAD_BRANCHES`: a pixel program's branches around its samples taken by the quad.
#[cfg(test)]
mod quad_branches_tests;
/// `LARP_GATHER_BORDER`: a gather at a level takes its sampler's border and level range.
#[cfg(test)]
mod gather_border_tests;
pub use by_hash::{code_key, rules_for};
pub mod sites;
mod container;
mod counted;
#[cfg(any(feature = "host", all(test, windows)))]
pub mod host;
mod lower;
pub use lower::fma_split::fma_split;
pub use lower::intersect::soft_rt_miss;
pub use bitcode::lane_loop::{Stages as LaneLoopStages, lane_loop, lane_loop_counts, lane_loop_key, lane_loop_rounds, with_lane_loop};
mod made;
mod nonuniform;
mod own_bits;
mod phase4;
mod postfx;
pub use postfx::{Strips, postfx_strips_for, with_postfx_strips};
pub mod probe;
mod rect;
/// The stages before the lowering, made once for both translations of a pixel program.
mod reuse;
pub use reuse::{ReuseCounts, clear_reuse, reuse_counts};
mod sampler;
mod shader;
mod threading;
pub mod validator;
mod vertex_form;
mod wave;

use std::cell::OnceCell;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use sampler::StaticSampler;

/// A static sampler's filter as a comparison sampler: the comparison reduction (0x80) in place
/// of its own. ORed in, a minimum reduction (0x100) would become a maximum one (0x180).
pub fn comparison_filter(filter: u32) -> u32 {
    (filter & !0x180) | 0x80
}

/// `LARP_CMP_SAMPLER_FIX=1` (read once; off by default): a comparison sampler of a replacement
/// shader takes [`comparison_filter`]'s form instead of ORing 0x80 in. Only where the filter
/// had a min/max reduction does the picture differ. (Not applied to the translator's own
/// samplers: they are part of a cached translation, whose key has no marker for it.)
pub fn cmp_sampler_fix() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_CMP_SAMPLER_FIX").is_some_and(|v| v == "1"))
}

/// The filter of a comparison sampler as the host makes it: [`comparison_filter`]'s with
/// [`cmp_sampler_fix`], else 0x80 ORed in as before.
pub fn compared_filter(filter: u32) -> u32 {
    if cmp_sampler_fix() { comparison_filter(filter) } else { filter | 0x80 }
}

#[test]
fn a_comparison_sampler_takes_the_comparison_reduction_in_place_of_its_own() {
    // Linear (0x15): plain, minimum (0x100), maximum (0x180); anisotropic (0x55).
    assert_eq!(comparison_filter(0x15), 0x95);
    assert_eq!(comparison_filter(0x115), 0x95);
    assert_eq!(comparison_filter(0x195), 0x95);
    assert_eq!(comparison_filter(0x155), 0xd5);
    assert_eq!(comparison_filter(0x95), 0x95);
    // The old form: a minimum reduction became a maximum one.
    assert_eq!(0x115 | 0x80, 0x195);
}
pub use lower::{host_nvidia, host_uses_wave32, set_host_max_wave, set_host_nvidia};
pub use lower::{mesh_own_counts, mesh_own_counts_report};
pub use lower::{gather_border, helper_reduce, helper_waterfall, noise_narrow, quad_branches};
pub use lower::{heap_first_lane_enabled, host_is_amd, host_is_rdna2, no_live_quads_enabled, set_host_amd, set_host_rdna2};
pub use rect::{rect_list_gs, translate_rect_vs};
pub use shader::{
    BYTES_IN_HEAP, CONSTANTS_IN_HEAP, CONSTANTS_REACH, MEMORY_FAULTS, MEMORY_PAGES, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES,
    SLOT_STRIDES_COUNT, SLOT_TABLES, USER_DATA_SPACE, USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_ZERO, USER_CBV_BIAS, USER_PROMOTED_SRV_SHIFTS, TABLE_CBV_SPACE, TABLE_CBV_END,
    USER_VIEW_ADDRESS, USER_VIEW_BIAS, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS, heap_view_slot, set_view_heap_limit, set_view_title_limit, view_heap_limit, view_title_limit,
};
pub use shader::{PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, PROMOTED_TABLE_SRV_SPACE};
pub use abi::{
    promote_bindings, promote_cbvs, promote_samplers, promote_srvs, promote_table_uavs, promotion_held_back, unified,
    with_promotion_disabled,
};
pub use shader::{LOOP_REPORT_ENTRIES, loop_report_read, loop_report_slot};
pub use shader::OutputKeep;

/// How many programs `LARP_SHADER_EXACT_HEAVY=1` translates with every exact clean-up pass
/// of [`phase4`] at its last level (the built-in list, or `LARP_SHADER_EXACT_HEAVY_LIST`'s);
/// 0 with the switch off, the default. Each such program's levels are part of its rules
/// ([`rules_for`]); no other program's translation or key reads the switch.
pub fn exact_heavy_programs() -> usize {
    phase4::exact_heavy_programs()
}
pub use bitcode::lanes::{LaneClass, LaneLevel, MeshCounts};
pub use vertex_form::{Classes, FirstLane, GROUP_SEMANTIC, LANE_BITS, VertexForm, VertexOptions, translate_vertex_form};

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `LARP_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`larp-gpu`'s does).
/// Whether tables' constant views read at offsets fixed in the code are read
/// as root constant buffers (`lower::Lower::table_cbv`): on unless
/// `LARP_TABLE_CBV=0`.
pub fn table_cbv() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_TABLE_CBV.get() {
        return on;
    }
    #[cfg(test)]
    return false;
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("LARP_TABLE_CBV").ok().as_deref() != Some("0"))
    }
}

/// Whether tables' buffer views read with scalar loads at offsets fixed in
/// the code are read as root constant buffers too, where the host finds
/// their bytes in the fed heap (`lower::Lower` `table_cbv` with `srv`): on
/// with [`table_cbv`] where `LARP_TABLE_SRV_CBV=1` (off by default: t22, 12-09, drew dark bars in screen rows; likely the fed copy is older than a GPU write to the buffer). The raw view's way
/// stays in the program behind a uniform branch, taken where the host binds
/// no such buffer (its bias row 15, [`TABLE_SRV_RAW`]).
pub fn table_srv_cbv() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_TABLE_SRV_CBV.get() {
        return on && table_cbv();
    }
    #[cfg(test)]
    return false;
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        table_cbv() && *ON.get_or_init(|| std::env::var("LARP_TABLE_SRV_CBV").ok().as_deref() == Some("1"))
    }
}

/// The bias row ([`USER_CBV_BIAS`]'s nibble) that tells a table's buffer
/// view read as a root constant buffer to read through its raw view: the
/// host found no bytes of it to bind.
pub const TABLE_SRV_RAW: u32 = 15;

#[cfg(test)]
thread_local! {
    /// A test's [`table_srv_cbv`] (off when unset).
    pub(crate) static TEST_TABLE_SRV_CBV: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// A test's [`table_cbv`] (off when unset).
    pub(crate) static TEST_TABLE_CBV: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn loop_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(std::env::var("LARP_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// Whether a lane stopped by the iteration limit ([`loop_limit`]) says so:
/// with the `diagnostics` feature and `LARP_LOOP_REPORT` set (not `0`),
/// the back edge that stops it stores the program's hash and the loop
/// header's console offset into the host's report buffer
/// ([`loop_report_slot`], `shader::Shader::report_loop`), and the host says
/// each loop once (`larp-gpu`'s `loopreport`). So one run names every
/// program whose loop ends at the limit and not by its own test: a
/// translation that does not end (a value two host waves do not share), or
/// a count read from data the host has not got. The store changes the
/// translation, so the switch is part of the shader cache's key
/// ([`crate::SWITCHES`]); a pixel program with it writes a view, which the
/// card may run without early depth tests.
pub fn loop_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("LARP_LOOP_REPORT").is_some_and(|v| v != "0")
    })
}

/// `LARP_SHADER_BUFFER_FORMATS=1` (larp-gh 7fbcda4, after cool_fox
/// 9a6c829d6): typed buffer views of integer formats are marked in the
/// table of strides (`shader.rs` [`VIEW_INTEGER`], [`VIEW_SIGNED`]; the host
/// sets the marks, `larp-gpu` `descriptor/host.rs`), d16 data through such a
/// view the program picks from the view heap keeps its 16 bits instead of
/// passing through halves, and UNORM/SNORM buffer codes of up to 16 bits
/// load as the float nearest their quotient. Off by default until tested.
/// With it on, the four replacements that read the table of strides must
/// be the ones built with the marks masked off. Part of the translation, so
/// the shader cache keys on it ([`crate::SWITCHES`]).
pub fn buffer_formats() -> bool {
    #[cfg(test)]
    if let Some(on) = BUFFER_FORMATS_FOR_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SHADER_BUFFER_FORMATS").is_ok_and(|v| v.trim() == "1"))
}

#[cfg(test)]
thread_local! {
    /// [`buffer_formats`] for the tests on this thread, in place of the
    /// environment's (`buffer_tests`).
    pub(crate) static BUFFER_FORMATS_FOR_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// [`raw_load_opt`] for the tests on this thread, in place of the environment's.
    pub(crate) static RAW_LOAD_OPT_FOR_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// [`rounded_point`] for the tests on this thread, in place of the environment's.
    pub(crate) static ROUNDED_POINT_FOR_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// [`makeup_mirror_fix`] for the tests on this thread, in place of the environment's.
    pub(crate) static MAKEUP_MIRROR_FIX_FOR_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// [`fast_flags`] for the tests on this thread, in place of the environment's.
    pub(crate) static FAST_FLAGS_FOR_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// [`plain_mul`] for the tests on this thread, in place of the environment's.
    pub(crate) static PLAIN_MUL_FOR_TEST: std::cell::Cell<Option<PlainMul>> = const { std::cell::Cell::new(None) };
    /// [`cube_arrays`] for the tests on this thread, in place of the environment's.
    pub(crate) static CUBE_ARRAYS_FOR_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `LARP_SHADER_RAW_OPT=0` disables raw buffer load optimizations (on by
/// default):
/// - coalescing multi-dword scalar SRV loads (`s_buffer_load_dwordx2/x4/x8/x16`)
///   into 2/3/4-component `rawBufferLoad`s instead of scalar `mask=1` loops;
/// - eliding the `u32` wrap-around `icmp ult` + `select` guard in `shifted()`
///   when the byte offset is a literal `< 0x8000_0000` (all shifts are
///   `<= CONSTANTS_REACH = 0x7fff_0000`, so `off + shift` cannot wrap);
/// - declaring 16-byte alignment (`align = 16`) on 16-byte-aligned
///   `constants_row` loads.
/// Part of the translation, so the shader cache keys on it ([`crate::SWITCHES`]).
pub(crate) fn parse_raw_load_opt(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim(), "0" | "off" | "false"))
}

/// Whether a table's descriptor at a fixed place has its handle (its list
/// word, heap index and handle) made once in the entry block rather than in
/// each block that reads it (`lower::Lower::hoisted`): on with
/// `LARP_HANDLE_HOIST=1` (off by default until tried alone: t22's bars came with it and the buffer views' constant buffers). The same reads in fewer places: the title's mesh
/// programs made about 35 handles of about 24 entries.
pub fn handle_hoist() -> bool {
    #[cfg(test)]
    return false;
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        // (not in a program whose clean-up profile keeps them where they are read,
        // `LARP_SHADER_PROFILES`)
        *ON.get_or_init(|| std::env::var("LARP_HANDLE_HOIST").ok().as_deref() == Some("1")) && by_hash::profile_hoists_handles()
    }
}

pub fn raw_load_opt() -> bool {
    #[cfg(test)]
    if let Some(on) = RAW_LOAD_OPT_FOR_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_raw_load_opt(std::env::var("LARP_SHADER_RAW_OPT").ok().as_deref()))
}

/// `LARP_SHADER_ROUNDED_POINT=1`: the sun shadow's min/max mip program
/// (`by_hash::ROUNDED_POINT_SAMPLES`) moves its rounding point samples half a
/// 1/256 step of a texel up, so NVIDIA reads the texel the console reads
/// (dark 16x16 squares with soft shadows on). Off by default until a run
/// checks the picture. Part of the translation: the shader cache keys on it
/// ([`crate::SWITCHES`]), and with it off every program translates as before.
///
/// Ported from larpcity/larp #4426 (659cc5b1; commits 332aebdd, ac74f011 by
/// aptenstudio).
pub fn rounded_point() -> bool {
    #[cfg(test)]
    if let Some(on) = ROUNDED_POINT_FOR_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SHADER_ROUNDED_POINT").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_CUBE_ARRAYS=1` (off by default): the far lamp profile read of the six point and
/// capsule light pixel programs (`by_hash::CUBE_ARRAYS`) samples a cube array. Their console
/// code reads it with the 2D array dimension, by the face coordinates and the face plus 8 times
/// the slice, while the title binds a cube array view; as a 2D array of the host the read does
/// not reach the right face (far streetlamps lose their light). Not one of [`crate::SWITCHES`]:
/// on, those six programs get keys of their own (`by_hash` tag 24); off, every key stays.
/// Ported from skuza-oss/vodka 599d6c4 (PandaChanMan, larp #1221).
pub fn cube_arrays() -> bool {
    #[cfg(test)]
    if let Some(on) = CUBE_ARRAYS_FOR_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_CUBE_ARRAYS").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_MAKEUP_MIRROR_FIX=1` (off by default; on in the tester profile): the two parts of
/// the fix for the face that turns dark, glossy and blotched at the bathroom makeup mirror.
/// Pixel exports numbered densely over the enabled render targets go to those targets' rows
/// (`lower::color_outputs`, by `CB_SHADER_MASK`), and the decoration blur's scalar reads of
/// its table's buffer view stop at the title's view (`by_hash::BOUNDED_SCALAR_READS`). Not
/// one of [`crate::SWITCHES`]: on, the programs it can change get keys of their own
/// ([`rules_for`]); off, every key stays as it was. Ported from skuza-oss/vodka cde79c7
/// (larp #3260, #3261).
pub fn makeup_mirror_fix() -> bool {
    #[cfg(test)]
    if let Some(on) = MAKEUP_MIRROR_FIX_FOR_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MAKEUP_MIRROR_FIX").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_SHADER_FAST_FLAGS=1`: the heavy programs of `by_hash::FAST_FLAGS` get the `fast`
/// flags on their floating-point add, subtract, multiply and divide that reach no decision
/// (`bitcode::fast`: no compare, no condition, no kill, no position or depth, no conversion to
/// an integer, no address or index; the multiply guards stay as they are), so the driver's
/// compiler may reorder and merge them. Off by default: a flagged operation may differ in its
/// last bit, so a picture pair on each host vendor comes first. Not one of
/// [`crate::SWITCHES`]: the entry, in or out, is in the listed programs' own keys
/// ([`rules_for`]), and no other program's translation reads it.
pub fn fast_flags() -> bool {
    #[cfg(test)]
    if let Some(on) = FAST_FLAGS_FOR_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SHADER_FAST_FLAGS").is_ok_and(|v| v.trim() == "1"))
}

/// Which programs multiply plainly under `LARP_SHADER_PLAIN_MUL` (`by_hash::plain_mul_of`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlainMul {
    /// Off (default): every program keeps the console's `0 * x = 0` guard.
    #[default]
    Off,
    /// `=1`: the original 774 heaviest non-keep-listed programs (`by_hash::PLAIN_MUL`).
    Base,
    /// `=2` or `=trim`: `Base` plus stateless evaluators, resolves and spatial filters moved out
    /// of the keep-list (`by_hash::PLAIN_MUL_TRIM`); genuine temporal/history/cache/exposure
    /// programs stay guarded.
    Trim,
    /// `=3` or `=all`: all 1,000 heaviest programs (`Base` + `Trim` + `by_hash::PLAIN_MUL_KEEP`),
    /// for ceiling comparison.
    All,
}

/// Parses `LARP_SHADER_PLAIN_MUL`: `1` -> [`PlainMul::Base`], `2`/`trim` -> [`PlainMul::Trim`],
/// `3`/`all` -> [`PlainMul::All`], anything else or unset -> [`PlainMul::Off`].
pub(crate) fn parse_plain_mul(value: Option<&str>) -> PlainMul {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1") => PlainMul::Base,
        Some("2" | "trim") => PlainMul::Trim,
        Some("3" | "all") => PlainMul::All,
        _ => PlainMul::Off,
    }
}

/// `LARP_SHADER_PLAIN_MUL`:
/// - unset / `0`: off (every program keeps the console's `0 * x = 0` guard);
/// - `1`: `by_hash::PLAIN_MUL` (774 programs, byte-identical to Build 53);
/// - `2` or `trim`: adds stateless resolves/evaluators/filters (`by_hash::PLAIN_MUL_TRIM`);
/// - `3` or `all`: all 1,000 heaviest programs (also `by_hash::PLAIN_MUL_KEEP`).
///
/// Not bit-exact (see the lists). Not one of [`crate::SWITCHES`]: whether plain multiply is on
/// for a program is in that program's own cache key (`rules_for`, tag 17), so programs whose
/// setting did not change keep their cached entries and `larp-gpu`'s `pipeline::names` hashes
/// `LARP_SHADER_PLAIN_MUL` by value.
pub fn plain_mul() -> PlainMul {
    #[cfg(test)]
    if let Some(mode) = PLAIN_MUL_FOR_TEST.with(std::cell::Cell::get) {
        return mode;
    }
    #[cfg(test)]
    return PlainMul::Off;
    #[cfg(not(test))]
    {
        static MODE: std::sync::OnceLock<PlainMul> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| parse_plain_mul(std::env::var("LARP_SHADER_PLAIN_MUL").ok().as_deref()))
    }
}

/// Whether a minimum or maximum is the plain FMin or FMax, without the patch that orders -0
/// below +0 (`lower::Lower::max_min`): on with `LARP_SHADER_PLAIN_MINMAX=1`. Off unless set:
/// DXIL leaves the order of the two zeros to the host. The RTX 5080's driver gives the
/// console's order by itself in every case of a mesh-stage card test (2026-12-16); other
/// cards are not tested.
pub fn plain_minmax() -> bool {
    #[cfg(test)]
    return false;
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("LARP_SHADER_PLAIN_MINMAX").ok().as_deref() == Some("1"))
    }
}

/// `LARP_SHADER_PAGE_SPLIT=1`: a global or scalar access of two to four
/// dwords of title memory that crosses a 64 KiB page reads (or writes) the
/// dwords past the boundary in the second page's host copy, not past the
/// end of the first one's (larp-gh 9150c78). Off by default until tested:
/// it adds a compare and a branch to every multi-dword access by address.
/// Part of the translation, so the shader cache keys on it
/// ([`crate::SWITCHES`]).
pub fn page_split() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SHADER_PAGE_SPLIT").is_ok_and(|v| v.trim() == "1"))
}

/// The clean-up passes that run over a translated program before it is
/// written (`bitcode::opt`): a set of that module's pass bits. Every pass
/// is exact, so the switch is for telling a translator fault from a
/// clean-up fault, and for measuring what the clean-up is worth.
/// `LARP_SHADER_OPT`:
/// - unset: every pass.
/// - `0`: none (the module as the lowering made it).
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 one read for one place of a buffer the program cannot change,
///   over the blocks above it.
///   Higher bits name ports of skuza-oss/vodka's passes ([`shader_opt_ports`]),
///   each off unless named.
///
/// Part of the translation: the shader cache keys on it (`larp-gpu`'s
/// does).
pub fn shader_opt() -> u32 {
    static PASSES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PASSES.get_or_init(|| parse_shader_opt(std::env::var("LARP_SHADER_OPT").ok().as_deref()))
}

/// The ports of skuza-oss/vodka's clean-up passes (v0.8.1, GPL-3.0) that `LARP_SHADER_OPT`
/// names by vodka's own bits (`bitcode::opt::PORTS`). Off by default: unset, unreadable, or a
/// number without these bits names none, and the translation is as without the ports. The
/// clean-up's ports run only with passes 1 and 2 (dead code, constants); 256 and 512 change
/// the lowering and run without them. The bits, as vodka numbers them:
/// - 128 integer bounds: address clamps and masks that change nothing, cast chains
///   (`INT_RANGE`);
/// - 256 the console's legacy multiplies (`0 * x = 0`) as the host's multiply where neither
///   factor can be an infinity or a NaN by what made it, in programs without a float class
///   check (`HOST_MUL`, `lower.rs` `legacy_mul`; not bit-exact: zeros' sign, a read infinity
///   or NaN times zero);
/// - 512 the host's own minimum, maximum, f16 narrowing, median of three and sine/cosine of
///   turns, and fast-math flags on every program (`FAST_FP`, `lower::port_fast_fp`; not
///   bit-exact);
/// - 1024 native bitfield, bit count, lane and quad read idioms, float joins (`IDIOMS`);
/// - 2048 selects whose condition every use of the result knows (`GUARDS`);
/// - 4096 adjacent raw view reads as one wider read (`WIDE`);
/// - 8192 raw view reads reused across blocks while nothing is stored (`DOM_LOADS`);
/// - 32768 (not vodka's number: there it runs under 2048) private work behind a branch on
///   a select's condition (`LIGHT_GATES`).
///
/// `LARP_SHADER_OPT=16383` runs every pass of ours and the ports vodka runs by default on
/// NVIDIA but the gates; `49151` adds them. Part of the translation as [`shader_opt`] is
/// (`LARP_SHADER_OPT` is one of [`crate::SWITCHES`]).
pub fn shader_opt_ports() -> u32 {
    #[cfg(test)]
    if let Some(ports) = PORTS_FOR_TEST.with(std::cell::Cell::get) {
        return ports;
    }
    static PORTS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PORTS.get_or_init(|| parse_shader_opt_ports(std::env::var("LARP_SHADER_OPT").ok().as_deref()))
}

#[cfg(test)]
thread_local! {
    /// [`shader_opt_ports`] for the tests on this thread, in place of the environment's.
    pub(crate) static PORTS_FOR_TEST: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// The vodka ports `LARP_SHADER_OPT`'s value names ([`shader_opt_ports`]); none when it is
/// unset or unreadable.
fn parse_shader_opt_ports(value: Option<&str>) -> u32 {
    use bitcode::opt::{DOM_LOADS, FAST_FP, GUARDS, HOST_MUL, IDIOMS, INT_RANGE, LIGHT_GATES, WIDE};
    let Some(n) = value.map(str::trim).and_then(|v| match v.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    }) else {
        return 0;
    };
    [
        (128, INT_RANGE),
        (256, HOST_MUL),
        (512, FAST_FP),
        (1024, IDIOMS),
        (2048, GUARDS),
        (4096, WIDE),
        (8192, DOM_LOADS),
        (32768, LIGHT_GATES),
    ]
    .into_iter()
    .filter(|&(bit, _)| n & bit != 0)
    .fold(0, |ports, (_, port)| ports | port)
}

#[cfg(test)]
#[test]
fn vodka_ports_are_off_unless_named() {
    use bitcode::opt::{ALL, DOM_LOADS, GUARDS, HOST_MUL, INT_RANGE, LIGHT_GATES, PORTS};
    assert_eq!(parse_shader_opt_ports(None), 0);
    assert_eq!(parse_shader_opt_ports(Some("junk")), 0);
    assert_eq!(parse_shader_opt_ports(Some("127")), 0);
    assert_eq!(parse_shader_opt_ports(Some("255")), INT_RANGE);
    assert_eq!(parse_shader_opt_ports(Some("0x2100")), DOM_LOADS | HOST_MUL);
    assert_eq!(parse_shader_opt_ports(Some("16383")), PORTS & !LIGHT_GATES);
    assert_eq!(parse_shader_opt_ports(Some("49151")), PORTS);
    assert_eq!(parse_shader_opt_ports(Some("2048")), GUARDS);
    // Ours stay as they were: the ports' bits are not among them.
    assert_eq!(parse_shader_opt(None), ALL);
    assert_eq!(parse_shader_opt(Some("16383")), ALL);
    assert_eq!(parse_shader_opt(Some("255")), ALL);
}

/// Whether a loop's iteration limit leaves a program that is no pixel
/// shader through the loop's own exit instead of returning, where the loop
/// has one (`bitcode::Module::one_loop_exit`): the lanes then come together
/// after the loop for its wave operations, as the console's do. Off unless
/// `LARP_LOOP_ONE_EXIT=1`: it changes the code of some 20% of the programs
/// (357 of 1,794 in VIctory's count), so their pipelines are made again.
///
/// Ported from VIctory (AnyXbox nb3/ports 6b383feb and ce677898,
/// `VICTORY_LOOP_ONE_EXIT`, on there), where it took away the water's
/// unlit 8x4-tile blocks in general; here the program of those blocks has
/// its own fix by hash (`by_hash/code.rs`).
///
/// Part of the translation: the shader cache keys on it
/// ([`crate::SWITCHES`]).
pub fn loop_one_exit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_LOOP_ONE_EXIT").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_SHADER_OPT`'s value; every pass when it is unset or
/// unreadable.
fn parse_shader_opt(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    parsed.map_or(bitcode::opt::ALL, |n| n & bitcode::opt::ALL)
}

/// `LARP_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    match parsed {
        Some(n) if n > 0 => n,
        _ => lower::LOOP_LIMIT,
    }
}

/// A constant a program reads that its translation holds at a value of the
/// user's ([`program_constants_of`]): the dword at `byte` of the constant
/// buffer its code finds at `dword` dwords into the table of root parameter
/// `slot` (`cbv<slot>_<dword>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProgramConstant {
    pub slot: u8,
    pub dword: u32,
    pub byte: u32,
    pub value: u32,
}

/// Constants single programs see at values of the user's
/// (`LARP_SHADER_CONSTANT_OF=<hash>:<slot>_<dword>@<byte>=<value>,...`): the 16
/// hex digits a program is known by ([`by_hash`]'s `hash`, the logs' and the
/// saved shaders' name); the constant buffer (`cbv<slot>_<dword>`, the
/// `cbv` may be left out); the byte of the dword in it; the value (decimal,
/// `0x` hex, or a float with a `.`). Held wherever the program loads that
/// dword with a scalar buffer load at a fixed offset. For settings a title
/// keeps for all its programs in one buffer that one program is to see
/// otherwise. Entries that do not parse are left out. What to hold, and
/// where, is the user's: none of it is kept here. Each held program's
/// constants are part of its rules ([`rules_for`]), so the shader cache
/// keys that program's translation on them and no other's.
///
/// Ported from VIctory (our fork, nb3/rr-raw 2a8f7503,
/// `VICTORY_SHADER_CONSTANT_OF`).
pub fn program_constants_all() -> &'static [(u64, ProgramConstant)] {
    CONSTANTS_ALL.get_or_init(|| {
        let mut all = parse_program_constants(&std::env::var("LARP_SHADER_CONSTANT_OF").unwrap_or_default());
        // The layer's after the user's: where both hold one constant, the
        // user's is found first and taken.
        all.extend(CONSTANTS_LAYER.get().into_iter().flatten().copied());
        all
    })
}

static CONSTANTS_ALL: std::sync::OnceLock<Vec<(u64, ProgramConstant)>> = std::sync::OnceLock::new();
static CONSTANTS_LAYER: std::sync::OnceLock<Vec<(u64, ProgramConstant)>> = std::sync::OnceLock::new();

/// Constants the layer itself holds for single programs, in
/// `LARP_SHADER_CONSTANT_OF`'s form, besides the user's: for a choice the
/// layer makes at the start (`larp_gpu::rr`: DLSS Ray Reconstruction takes
/// the traced light before the title's denoisers, whose history it holds
/// off). Given before the first translation, or the program's cache key and
/// its translation would not see them: `Err` once translations have read
/// the held constants, or once the layer's were given.
pub fn hold_program_constants(value: &str) -> Result<usize, &'static str> {
    if CONSTANTS_ALL.get().is_some() {
        return Err("translations have begun");
    }
    let entries = parse_program_constants(value);
    let count = entries.len();
    CONSTANTS_LAYER.set(entries).map_err(|_| "the layer's were given already")?;
    Ok(count)
}

/// `LARP_SHADER_CONSTANT_OF`'s entries ([`program_constants_all`]).
pub fn parse_program_constants(value: &str) -> Vec<(u64, ProgramConstant)> {
    let number = |s: &str| -> Option<u32> {
        let s = s.trim();
        match s.strip_prefix("0x") {
            Some(h) => u32::from_str_radix(h, 16).ok(),
            None => s.parse().ok(),
        }
    };
    value
        .split(',')
        .filter_map(|entry| {
            let (hash, rest) = entry.split_once(':')?;
            let hash = hash.trim();
            if hash.len() != 16 {
                return None;
            }
            let hash = u64::from_str_radix(hash, 16).ok()?;
            let (place, value) = rest.split_once('=')?;
            let (view, byte) = place.split_once('@')?;
            let (slot, dword) = view.trim().trim_start_matches("cbv").split_once('_')?;
            let value = value.trim();
            let value = if value.contains('.') { value.parse::<f32>().ok()?.to_bits() } else { number(value)? };
            Some((
                hash,
                ProgramConstant { slot: number(slot)?.try_into().ok()?, dword: number(dword)?, byte: number(byte)?, value },
            ))
        })
        .collect()
}

/// Whether constants are held for the program known by `hash`
/// ([`program_constants_all`]). Only its translation takes them: a program's
/// own code put in the translation's place (`larp_gpu::shader_replace`) reads
/// the title's buffer as it is, so such a program is to run as translated.
pub fn holds_constants(hash: u64) -> bool {
    program_constants_of(hash).next().is_some()
}

/// The constants held for the program known by `hash`
/// ([`program_constants_all`]).
pub(crate) fn program_constants_of(hash: u64) -> impl Iterator<Item = ProgramConstant> {
    program_constants_all().iter().filter(move |(h, _)| *h == hash).map(|(_, c)| *c)
}

/// The value held for the constant at (`slot`, `dword`, `byte`) of the
/// program being emitted on this thread, if one is.
fn translating_constant(slot: u8, dword: u32, byte: u32) -> Option<u32> {
    program_constants_of(by_hash::current_hash())
        .find(|k| (k.slot, k.dword, k.byte) == (slot, dword, byte))
        .map(|k| k.value)
}

/// Instruction literals single programs read as values of the user's
/// (`LARP_SHADER_LITERAL_OF=<hash>:<as written>=<as read>,...`): the 16 hex
/// digits a program is known by ([`by_hash`]'s `hash`), the 32-bit literal as
/// the program's code has it, and the value it is to read in its place
/// (decimal, `0x` hex, or a float with a `.`). Every literal of the program
/// equal to the first reads as the second. For a choice a title wrote into one
/// pass's code, such as a mask or a cap, that is to be changed in that pass
/// only. Entries that do not parse are left out. What to change, and where,
/// is the user's: none of it is kept here. Part of the program's rules
/// ([`rules_for`]), so only that program is translated anew.
///
/// Ported from VIctory (our fork, nb3/rr-raw, `VICTORY_SHADER_LITERAL_OF`).
pub fn program_literals_all() -> &'static [(u64, (u32, u32))] {
    static ALL: std::sync::OnceLock<Vec<(u64, (u32, u32))>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| parse_program_literals(&std::env::var("LARP_SHADER_LITERAL_OF").unwrap_or_default()))
}

/// `LARP_SHADER_LITERAL_OF`'s entries ([`program_literals_all`]).
pub fn parse_program_literals(value: &str) -> Vec<(u64, (u32, u32))> {
    let number = |s: &str| -> Option<u32> {
        let s = s.trim();
        if let Some(h) = s.strip_prefix("0x") {
            u32::from_str_radix(h, 16).ok()
        } else if s.contains('.') {
            s.parse::<f32>().ok().map(f32::to_bits)
        } else {
            s.parse().ok()
        }
    };
    value
        .split(',')
        .filter_map(|entry| {
            let (hash, rest) = entry.split_once(':')?;
            let hash = hash.trim();
            if hash.len() != 16 {
                return None;
            }
            let hash = u64::from_str_radix(hash, 16).ok()?;
            let (from, to) = rest.split_once('=')?;
            Some((hash, (number(from)?, number(to)?)))
        })
        .collect()
}

/// The literals held for the program known by `hash` ([`program_literals_all`]).
pub(crate) fn program_literals_of(hash: u64) -> impl Iterator<Item = (u32, u32)> {
    program_literals_all().iter().filter(move |(h, _)| *h == hash).map(|(_, l)| *l)
}

/// The literal `x` as the program being translated on this thread reads it.
pub(crate) fn held_literal(x: u32) -> u32 {
    if program_literals_all().is_empty() {
        return x;
    }
    program_literals_of(by_hash::current_hash()).find(|(from, _)| *from == x).map_or(x, |(_, to)| to)
}

/// Whether the program being emitted on this thread has constants held.
fn translating_constants() -> bool {
    let all = program_constants_all();
    !all.is_empty() && program_constants_of(by_hash::current_hash()).next().is_some()
}

#[cfg(test)]
mod program_constant_tests {
    use super::{ProgramConstant, parse_program_constants, parse_program_literals};

    #[test]
    fn literals_held_parse_by_program_hash() {
        let all = parse_program_literals("00112233445566AA:0x70=0, 0011223344556677:3=1.5,short:1=2,0011223344556677:x=1");
        assert_eq!(all, vec![(0x0011_2233_4455_66AA, (0x70, 0)), (0x0011_2233_4455_6677, (3, 1.5f32.to_bits()))]);
    }

    #[test]
    fn entries() {
        let all = parse_program_constants("03e3e26783a5799b:0_1032@696=0, 00000000000000AB:cbv1_8@0x10=1.5,bad,12:0_0@0=1");
        assert_eq!(
            all,
            vec![
                (0x03e3_e267_83a5_799b, ProgramConstant { slot: 0, dword: 1032, byte: 696, value: 0 }),
                (0xab, ProgramConstant { slot: 1, dword: 8, byte: 16, value: 1.5f32.to_bits() }),
            ]
        );
        assert!(parse_program_constants("").is_empty());
    }
}

/// The digest D3D12 checks in a DXBC container's header (bytes 4..20): the
/// hash of the container's bytes from 20 on, as translations carry it
/// (`container::hash`). For containers made elsewhere (shader replacement).
pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// The tables' constant views the shader reads as root constant
    /// buffers (`LARP_TABLE_CBV`), `b<n>` in [`TABLE_CBV_SPACE`] for the
    /// n-th: root parameter of the table, dword of the view in it, and the
    /// end of the bytes read. The host binds each on 256 bytes at or
    /// before the view's bytes and sets [`USER_CBV_BIAS`].
    pub table_cbvs: Vec<(u8, u32, u32)>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    /// Table descriptors (root parameter, dword in the table), in order,
    /// whose buffer the shader moves sixteen bits a channel through as
    /// unsigned integers, through an unsigned handle: every access through
    /// the place is a d16
    /// typed access (`buffer_load_format_d16_*`, `buffer_store_format_d16_*`)
    /// or a format load whose result the code reads only as halves, and the
    /// program picks nothing from that table at run time. On the console
    /// those 16 bits move as they are through a 16-bit integer view (the
    /// title's `R16G16B16A16_UINT` and `R16_UINT` buffers) and a 16-bit
    /// float one alike; an unsigned view carries them unchanged, and the
    /// host shows a 16-bit float or signed buffer view at these places as
    /// the unsigned format of the same layout.
    pub half_views: Vec<(u8, u32)>,
    /// The accesses lowered so, for the log.
    pub half_accesses: u32,
    /// A console wave64 compute program run as two host waves of 32 that meet at a group
    /// barrier around its LDS accesses (`lower::Lower::split_lds`): the meetings made, and
    /// those left out where no LDS write can lie since the halves last met
    /// (`lower::lds_left_out`). Zero for every other program.
    pub lds_meetings: [u32; 2],
    /// The tables' constant views the program reads, each one it loads from
    /// a fixed place in a table ([`SLOT_TABLES`]): root parameter, dword of
    /// the view in its table, the end of the bytes it reads there at
    /// offsets fixed in its code, and the number of its reads at offsets
    /// the code computes. For the host's diagnostics: the reads past a
    /// view's size.
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    /// The table entries (root parameter, entry) whose dword the program
    /// takes as a view's heap slot alone: it reads the view's descriptor as
    /// numbers (its size), reads or writes the view through a handle that
    /// is no raw shader view's, or (for the programs
    /// `by_hash::BOUNDED_SCALAR_READS` names, with their switch on) needs its
    /// bounds for a scalar buffer read at an offset the code computes. With
    /// [`EVERY_ENTRY`] for the entry: any entry of the table (it reaches
    /// the table for such a use at a place its code does not fix). At
    /// every other entry the host may name a buffer view's bytes where they
    /// lie in place of a view ([`BYTES_IN_HEAP`]): the program makes only
    /// raw handles of it, which take the dword either way, or none.
    pub slot_views: Vec<(u8, u32)>,
    /// The bindings moved out of the program's tables into root descriptor
    /// tables of their own (`LARP_PROMOTE_BINDINGS`; empty unless it is on).
    pub promoted: Promoted,
}

/// The entry of [`HostShader::slot_views`] that stands for every entry of
/// its table.
pub const EVERY_ENTRY: u32 = u32::MAX;

/// What a program reads of its tables through root descriptor tables of their
/// own instead of the heaps (`LARP_PROMOTE_BINDINGS`, [`abi`]): each list in
/// register order, every register in [`PROMOTED_TABLE_SRV_SPACE`]. The host
/// gives each view or UAV a table of one descriptor, at the heap slot the
/// table's entry has in the stage's lists (the slot the program would read
/// from them: the entry is one of [`HostShader::slot_views`]), and each
/// sampler table a table of `count` samplers where the host's sampler heap
/// holds the title's table from its sampler `first` on. Port of
/// skuza-oss/vodka v0.8.1 (da4549a) `HostShader::promoted_table_srvs`,
/// `promoted_table_uavs` and `promoted_samplers`, GPL-3.0 (without its root
/// CBVs and root SRVs, which are table constant views read as root constant
/// buffers here, [`HostShader::table_cbvs`], and without bundles).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Promoted {
    /// Views (textures, typed buffers): `t<register>`, root parameter of
    /// the table, entry (descriptor of 8 dwords) in it.
    pub views: Vec<(u8, u8, u32)>,
    /// UAVs (textures, typed buffers): `u<register>`, root parameter,
    /// entry.
    pub uavs: Vec<(u8, u8, u32)>,
    /// Sampler tables: first register `s<register>`, root parameter of the
    /// table, its first sampler read (of 4 dwords), and the samplers from it
    /// on that the range holds.
    pub samplers: Vec<(u8, u8, u32, u8)>,
    /// The raw buffers among `views` (`LARP_PROMOTE_TABLE_SRVS`): those of
    /// registers below it, each read at the shift the host puts in its field
    /// of the user-data dword [`USER_PROMOTED_SRV_SHIFTS`].
    pub raw_views: u8,
}

impl Promoted {
    /// Nothing promoted.
    pub fn is_empty(&self) -> bool {
        self.views.is_empty() && self.uavs.is_empty() && self.samplers.is_empty()
    }

    /// The root-signature DWORDs the promoted bindings take: a table each.
    pub fn dwords(&self) -> u32 {
        (self.views.len() + self.uavs.len() + self.samplers.len()) as u32
    }
}

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }

    /// Whether any binding is promoted out of the program's tables
    /// ([`HostShader::promoted`]).
    pub fn has_promotions(&self) -> bool {
        !self.promoted.is_empty()
    }
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer (the console's user-data index).
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    translate_as(container, reuse::Variant::Normal, reuse::on())
}

/// What the lanes of `container`'s mesh program share, for drawing it as a vertex shader
/// (`LARP_MESHVS`, count mode; [`bitcode::lanes`]): its class and its counts. The mesh form
/// is translated as [`translate`] translates it, and its finished module is read; the
/// translation itself is dropped, and none is changed by the asking. An error for a
/// container whose program is no mesh program or does not translate; a mesh program that
/// translates without a module of the lowering has no vertex form.
///
/// For the count tool and the count dump alone: nothing calls it with the switch off.
pub fn mesh_lane_class(container: &[u8]) -> Result<(LaneClass, MeshCounts), ShaderError> {
    let native = translated_program(&Container::parse(container)?)?;
    if native.stage != HwStage::Ms {
        return Err(ShaderError::Unsupported { offset: 0, what: "a program that is no mesh program" });
    }
    let wave_bits = if native.wave64 { 6 } else { 5 };
    // (without the memo of the quad mask variants: a mesh program has none)
    let (made, found) = bitcode::lanes::capture(wave_bits, || translate_as(container, reuse::Variant::Normal, false));
    made?;
    Ok(found.unwrap_or((LaneClass::No("no module of the lowering"), MeshCounts::default())))
}

/// [`translate`] or [`translate_quad_masked`] (`variant`; its switch is on already). The
/// stages before the lowering come from [`reuse`]'s memo if `reuse` and it holds them for the
/// container: none of them reads the quad mask switch, which only the lowering does.
fn translate_as(container: &[u8], variant: reuse::Variant, reuse: bool) -> Result<HostShader, ShaderError> {
    let _zone = larp_tracy::zone!("shader: translate");
    let c = Container::parse(container)?;
    let facts = Facts::of(&c);
    // the program's hash from its decoding on: its held literals ([`held_literal`]) are read there
    let _hash = by_hash::enter_hash(facts.hash);
    // (a pixel program's analysis is kept for its other translation: no other program has one)
    // (a translation that leaves a screen effect out makes its own analysis: [`postfx::asked`])
    let held = reuse::take(&c, variant, reuse && !postfx::asked()).hold(|| analyse(&c), |a| a.native.stage == HwStage::Ps);
    match held {
        reuse::Held::Owned(a) => {
            let mut a = a?;
            let sites = a.sites.take();
            translate_analysis(&c, &a.native, a.note.as_deref(), sites, &a.plain, &facts)
        }
        reuse::Held::Shared(taken) => {
            let a = taken.get()?;
            translate_analysis(&c, &a.native, a.note.as_deref(), a.sites.as_ref(), &a.plain, &facts)
        }
    }
}

/// [`translate`] of a program with its [`reuse::Analysis`]: the form with its sites substituted
/// (`sites`), then the program as built (`plain`). The sites form goes after a try that fails
/// if this translation owns it; its stages go in any case ([`Form::release`]: but those whose
/// structurisation failed, which hold little), so that one form's stages in one live-quads
/// mode are made at a time, as without the memo ([`translate_built`]). A variant that tries the
/// form again makes them again (its lowering may go otherwise).
fn translate_analysis<F: std::borrow::Borrow<Form>>(
    c: &Container,
    native: &NativeProgram,
    note: Option<&str>,
    sites: Option<F>,
    plain: &Form,
    facts: &Facts,
) -> Result<HostShader, ShaderError> {
    // (the line the sites logged as they were made: once for every translation, as before)
    if let Some(what) = note {
        sites::note(facts.hash, what);
    }
    // Host ray queries in place of listed structure walks ([`sites`]); as before if that
    // form does not translate.
    if let Some(q) = sites {
        match translate_built(c, native, q.borrow(), facts) {
            Ok(shader) => return Ok(shader),
            Err(e) => {
                q.borrow().release(true);
                q.borrow().release(false);
                sites::note(facts.hash, &format!("translated with its walks: {e}"));
            }
        }
    }
    translate_built(c, native, plain, facts)
}

/// What the stages before the lowering make of the program in `c`, up to the
/// structurisations ([`reuse::Analysis`]; those are made in its [`Form`]s when asked for).
/// The program's hash is entered ([`by_hash::enter_hash`]): its held literals are read here.
fn analyse(c: &Container) -> Result<reuse::Analysis, ShaderError> {
    let mut native = translated_program(c)?;
    // The screen effects [`with_postfx_strips`] leaves out, in the console code before anything
    // reads it: every form and try below starts from this program. Nothing with none asked.
    postfx::apply(&mut native);
    let p = crate::spill::build(&native)?;
    let (q, note) = sites::substituted_quiet(c, &native, &p);
    Ok(reuse::Analysis { native, plain: Form::new(p), sites: q.map(Form::new), note })
}

/// What the tables by hash ([`by_hash`]) say of the program in a container: each looked up
/// once per translation (every lookup hashes the container anew) and taken by every form and
/// every try of the program.
#[derive(Clone, Copy)]
struct Facts {
    /// [`by_hash::hash`].
    hash: u64,
    /// [`by_hash::rules`].
    rules: by_hash::Rules,
    /// [`by_hash::lowering`].
    lowering: by_hash::Lowering,
    /// [`by_hash::rule`].
    rule: Option<by_hash::Rule>,
    /// [`by_hash::idle_lds_reads`].
    idle_lds_reads: bool,
    /// [`by_hash::stripped_gone`].
    stripped_gone: bool,
}

impl Facts {
    fn of(c: &Container) -> Self {
        Facts {
            hash: by_hash::hash(c),
            rules: by_hash::rules(c),
            lowering: by_hash::lowering(c),
            rule: by_hash::rule(c),
            idle_lds_reads: by_hash::idle_lds_reads(c),
            stripped_gone: by_hash::stripped_gone(c),
        }
    }
}

/// A form of the program [`translate`] translates (as built, or with its sites substituted)
/// and what the stages before the lowering make of it, each made when first asked for and
/// kept for every later try of the form: [`translate_built`]'s second live-quads mode takes
/// the first one's [`io::raise`], and the quad mask variant takes what the normal
/// translation made and kept ([`reuse`]; a second translation that asks for a stage being
/// made waits for it). The stages of a try that failed go before the next try's are made,
/// but those whose structurisation failed ([`Form::release`]), and a variant that tries it
/// makes them again.
pub(super) struct Form {
    program: ir::Program,
    /// Whether [`structure::live_quad_sources`] of the program has any.
    live_sources: OnceLock<bool>,
    /// [`io::raise`], which reads no structurisation: one for both live-quads modes.
    io: OnceLock<Result<io::Io, ShaderError>>,
    /// [`Stages`] with killed lanes going on with their quad (`[0]`) and leaving at the kill
    /// (`[1]`, made inside [`structure::without_live_quads`]); each made when first asked for
    /// (a second translation that asks while it is being made waits for it), and let go by
    /// [`Form::release`].
    stages: [Mutex<Option<Arc<Stages>>>; 2],
}

/// [`structure::structure`] of a [`Form`]'s program in one live-quads mode, and
/// [`resource::track`] on it with that structurisation, if it has one.
struct Stages {
    st: Result<structure::Structured, ShaderError>,
    res: Result<resource::Resources, ShaderError>,
}

impl Stages {
    /// Roughly what they take of the heap ([`reuse::structured_bytes`]).
    fn bytes(&self) -> usize {
        self.st.as_ref().map_or(0, reuse::structured_bytes) + self.res.as_ref().map_or(0, reuse::resources_bytes)
    }
}

impl Form {
    pub(super) fn new(program: ir::Program) -> Self {
        Form {
            program,
            live_sources: OnceLock::new(),
            io: OnceLock::new(),
            stages: [Mutex::new(None), Mutex::new(None)],
        }
    }

    fn live_sources(&self) -> bool {
        *self.live_sources.get_or_init(|| !structure::live_quad_sources(&self.program).is_empty())
    }

    fn io(&self, native: &NativeProgram) -> &Result<io::Io, ShaderError> {
        self.io.get_or_init(|| io::raise(&self.program, native))
    }

    /// The stages in the live-quads mode `live`, which must be this thread's: outside
    /// [`structure::without_live_quads`] if `live`, inside it if not. (A form [`reuse`] keeps
    /// is only asked for by translations that began outside it, whose second try is made
    /// inside it; any other form, by its own translation alone, in the mode it asks in.)
    fn stages(&self, native: &NativeProgram, live: bool) -> Arc<Stages> {
        // (held while the stages are made: another translation asking waits; a panic while
        // making them leaves none, and the next one asking makes them)
        let mut slot = self.stages[usize::from(!live)].lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(slot.get_or_insert_with(|| {
            let p = &self.program;
            let st = structure::structure(p);
            let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok());
            Arc::new(Stages { st, res })
        }))
    }

    /// Lets the stages in the live-quads mode `live` go: they are freed once no translation
    /// holds them, and made again if asked for. Stages whose structurisation failed stay:
    /// they hold little, and a try made again would fail as it did.
    fn release(&self, live: bool) {
        let mut slot = self.stages[usize::from(!live)].lock().unwrap_or_else(PoisonError::into_inner);
        let gone = if slot.as_ref().is_some_and(|s| s.st.is_ok()) { slot.take() } else { None };
        drop(slot);
        drop(gone);
    }

    /// Roughly what the form takes of the heap: its program and the stages made of it
    /// ([`reuse::program_bytes`]).
    pub(super) fn bytes(&self) -> usize {
        // (stages being made are not counted yet)
        let stages = self.stages.iter().map(|slot| match slot.try_lock() {
            Ok(slot) => slot.as_ref().map_or(0, |s| s.bytes()),
            Err(std::sync::TryLockError::Poisoned(slot)) => slot.into_inner().as_ref().map_or(0, |s| s.bytes()),
            Err(std::sync::TryLockError::WouldBlock) => 0,
        });
        reuse::program_bytes(&self.program) + stages.sum::<usize>()
    }
}

/// [`translate`] of a pixel program's container, as the variant that takes the
/// quad sample mask: the program begins by killing every pixel whose bit of the
/// [`USER_QUAD_MASK`] dword is clear, and is depth-tested after it runs
/// (`lower::with_quad_mask`). Programs of other stages translate as by [`translate`].
///
/// Right after the container's [`translate`], it takes the stages before the lowering from
/// there ([`reuse`]): only the lowering may read the quad mask switch.
pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_quad_mask(|| translate_as(container, reuse::Variant::Quad, reuse::on()))
}

/// [`translate`] of a mesh program's container, as the variant that keeps only the outputs
/// `keep` names (`LARP_MESH_DEPTH_TRIM`: for a pipeline without a pixel stage,
/// [`OutputKeep::RASTERIZER`]): the full translation is made and cleaned up as ever, then
/// the writes of the other outputs leave it with the code that only they read, and the
/// outputs leave its signatures. What stays is the full translation's code, instruction for
/// instruction, and what the program binds is the full translation's. A program all of whose
/// outputs are kept, and a program of another stage, translate as by [`translate`], to the
/// same bytes.
pub fn translate_mesh_trimmed(container: &[u8], keep: OutputKeep) -> Result<HostShader, ShaderError> {
    // (not from the memo, nor into it: only pixel programs are kept there)
    lower::with_output_keep(keep, || translate_as(container, reuse::Variant::Normal, false))
}

/// The pixel stage of the quad mask variant of a pipeline that has none (depth or
/// stencil only): it reads the position the first stage writes (`first`, its
/// translation's container, at the same row of its signature), kills the pixels
/// whose bit of the [`USER_QUAD_MASK`] dword is clear and writes no target.
pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(first)?;
    let outputs = match c.part(FourCC::OSG1) {
        Some(part) => signature(part.data)?,
        None => Vec::new(),
    };
    let mut position = outputs
        .into_iter()
        .find(|e| e.kind == 3)
        .ok_or(ShaderError::Malformed("a first stage that writes no position"))?;
    position.interp = 4;
    position.usage = 0;
    let mut s = shader::Shader::new(true);
    s.inputs = vec![position];
    let b = s.entry;
    let h = s.user_data_handle();
    s.user_data = 1;
    let row = s.m.i32(0);
    let r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
    let mask = s.m.extract(b, r, 0);
    s.kill_by_quad_mask(b, 0, mask);
    s.m.terminate(b, bitcode::Term::Ret);
    // (a position the host container cannot declare is refused: an error, on which the
    // variant draws whole, as on every other)
    let dxil = s.try_finish().map_err(|what| ShaderError::Unsupported { offset: 0, what })?;
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil,
        user_data: vec![UserData { index: 0, slot: 0, root: RootType::Other(USER_QUAD_MASK), dword: 0 }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        table_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        promoted: Default::default(),
        lds_meetings: [0; 2],
    })
}

#[cfg(test)]
mod quad_mask_tests {
    use super::{ShaderError, quad_mask_ps};

    /// A host container whose output signature has one position element, in `register`.
    fn first_stage(register: u32) -> Vec<u8> {
        let mut osg1 = Vec::new();
        for w in [1, 8, 0, 40, 0, 1, 3, register] {
            osg1.extend(u32::to_le_bytes(w));
        }
        osg1.extend([0xF, 0xF, 0, 0]);
        osg1.extend(0_u32.to_le_bytes());
        osg1.extend(b"SV_Position\0");
        let at = 0x20 + 4;
        let total = at + 8 + osg1.len();
        let mut c = b"DXBC".to_vec();
        c.extend([0; 16]);
        c.extend(1_u32.to_le_bytes());
        c.extend((total as u32).to_le_bytes());
        c.extend(1_u32.to_le_bytes());
        c.extend((at as u32).to_le_bytes());
        c.extend(b"OSG1");
        c.extend((osg1.len() as u32).to_le_bytes());
        c.extend(osg1);
        c
    }

    #[test]
    fn a_position_past_the_rows_is_an_error() {
        let made = quad_mask_ps(&first_stage(0)).unwrap();
        assert!(!made.dxil.is_empty());
        let refused = quad_mask_ps(&first_stage(300));
        assert!(
            matches!(&refused, Err(ShaderError::Unsupported { what, .. })
                if *what == "a signature row past those PSV0 can name"),
            "{refused:?}"
        );
    }
}

/// The program of `c` that [`translate`] translates: its vertex, pixel, compute or mesh
/// program.
fn translated_program(c: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })
}

/// Whether [`translate`] of `container` can differ between builds with and without the
/// `diagnostics` feature: in a diagnostics build, for a program with a site with a candidate body
/// in [`sites`]' table, which such a build counts ([`sites::counted`], for no other program).
/// The translation reads the feature nowhere else but in [`loop_limit`], whose value is a setting
/// of its own. The shader cache keys on it.
pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted() && Container::parse(container).is_ok_and(|c| sites::has_bodies(by_hash::hash(&c)))
}

/// [`translate`] of the program built. A pixel program whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]) and does not translate so is translated with them
/// leaving at the kill ([`structure::without_live_quads`]), as before they went on.
///
/// The first try's stages go before the second try's are made, as without the memo, unless its
/// structurisation failed ([`Form::release`]); a variant that tries it again makes them again
/// (its lowering may go otherwise).
fn translate_built(c: &Container, native: &NativeProgram, form: &Form, facts: &Facts) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        // Whole-quad mode is a pixel program's: no other stage has a kill that goes on.
        return structure::without_live_quads(|| translate_structured(c, native, form, false, facts));
    }
    // On AMD hosts killed lanes leave at the kill at once (`LARP_NO_LIVE_QUADS`, port of vodka
    // ad61e45, GPL-3.0): the form where they go on with their quad lost the device seconds into
    // the world there (larp #353, #430). Other hosts try that form first, as before.
    if lower::no_live_quads_enabled() {
        return structure::without_live_quads(|| translate_structured(c, native, form, false, facts));
    }
    match translate_structured(c, native, form, true, facts) {
        Err(e) if form.live_sources() => {
            form.release(true);
            FELL_BACK.with(|f| f.set(Some(e)));
            structure::without_live_quads(|| translate_structured(c, native, form, false, facts))
        }
        r => r,
    }
}

/// Whether the PCI device id `device` of an AMD (`0x1002`) adapter is an RDNA 2 card (RX 6000,
/// discrete), by the ranges Linux's `amdgpu` lists for its chips: Navi 21 (`0x73A0`-`0x73BF`),
/// Navi 22 (`0x73C0`-`0x73DF`), Navi 23 (`0x73E0`-`0x73FF`) and Navi 24 (`0x7420`-`0x743F`).
/// RDNA 3 begins at `0x7440` (Navi 31). APU graphics are not counted. Port of vodka ad61e45
/// (Radeon support), GPL-3.0.
pub fn rdna2_device(device: u32) -> bool {
    matches!(device, 0x73A0..=0x73FF | 0x7420..=0x743F)
}

#[cfg(test)]
mod rdna2_tests {
    /// RX 6000 cards by their device ids, and the cards beside them that are not (vodka's test).
    #[test]
    fn rdna2_cards_are_told_by_device_id() {
        for rdna2 in [0x73A5, 0x73BF, 0x73AB, 0x73DF, 0x73FF, 0x73EF, 0x743F, 0x7422, 0x73A0, 0x7420] {
            assert!(super::rdna2_device(rdna2), "{rdna2:#06x}");
        }
        for other in [0x731F, 0x744C, 0x747E, 0x7480, 0x7550, 0x164E, 0x739F, 0x7400, 0x741F, 0x7440] {
            assert!(!super::rdna2_device(other), "{other:#06x}");
        }
    }
}

thread_local! {
    /// Why the last [`translate_built`] on this thread left its killed lanes leaving at the
    /// kill, if it did ([`live_quads_fell_back`]).
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

/// Whether the last translation on this thread fell back to killed lanes leaving at the kill,
/// with the error of the attempt that had them go on; taken once.
pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

/// The kills of the last emission on this thread ([`emit`]) whose branch a lane takes by its
/// quad ([`structure::live_quad_sources`]): those where a quad with no live lane leaves, and
/// those where every lane goes on (the kill sits where a quad's lanes may be apart).
pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

/// The kills of `container`'s pixel program whose killed lanes go on with their quad
/// ([`structure::live_quad_sources`]): mask operations whose result an `s_wqm` reads and whose
/// SCC a branch reads. Zero for any other program, and for one that does not build.
pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Ok(native) = translated_program(&c) else { return 0 };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = crate::spill::build(&native) else { return 0 };
    let sources = structure::live_quad_sources(&p);
    let read: std::collections::HashSet<_> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name().starts_with("s_cbranch_scc"))
        .filter_map(|i| i.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.write(ir::Reg::Scc).is_some_and(|s| read.contains(&s)))
        .filter(|i| i.writes.iter().any(|&(r, v)| matches!(r, ir::Reg::S(_)) && sources.contains(&v)))
        .count()
}

/// The instructions of `container`'s program that read other lanes as the console's lanes:
/// [pixel reads within a quad, compute samples with implicit derivatives, `ds_bpermute_b32` in a
/// compute wave of 64] ([`lower::lane_reads`]). Zeros for a program that does not build.
pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else { return [0; 3] };
    let Ok(native) = translated_program(&c) else { return [0; 3] };
    let Ok(p) = crate::spill::build(&native) else { return [0; 3] };
    lower::lane_reads(&p, native.stage, native.wave64)
}

/// [`translate_built`] of one structurisation: in the live-quads mode `live`, which is this
/// thread's ([`Form::stages`]).
fn translate_structured(
    c: &Container,
    native: &NativeProgram,
    form: &Form,
    live: bool,
    facts: &Facts,
) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let stages = form.stages(native, live);
    let res = stages.res.as_ref().map_err(ShaderError::clone)?;
    let io = form.io(native).as_ref().map_err(ShaderError::clone)?;
    let st = stages.st.as_ref().map_err(ShaderError::clone)?;
    // [from zeldapkmn/larp d4a104da, `LARP_QUAD_BRANCHES=1`] A pixel program whose samples with
    // implicit derivatives sit behind per-lane branches: those branches taken by each quad
    // together, as whole-quad mode brings the quad to the console's sampler. (The resources stay
    // tracked on the per-lane form, as [`widen`]'s can be: the code is the same, and a lane
    // outside EXEC in such a branch is masked off there.) The per-lane form where that does not
    // translate.
    if native.stage == HwStage::Ps
        && lower::quad_branches()
        && let Some((together, wide)) = quads_together(&form.program, st)
    {
        lower::take_quad_wide();
        let r = lower::with_quad_form(&wide, || emit_in(c, native, &form.program, &together, io, res, facts, false));
        let n = lower::take_quad_wide();
        if let Ok(shader) = r {
            QUADS_TOGETHER.with(|q| q.set(q.get() + n));
            return Ok(shader);
        }
    }
    emit_in(c, native, &form.program, st, io, res, facts, true)
}

thread_local! {
    /// [`quad_branches_taken`].
    static QUADS_TOGETHER: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The branches the translations on this thread since the last call had each quad take
/// together ([`quads_together`], `LARP_QUAD_BRANCHES=1`); taken once.
pub fn quad_branches_taken() -> u32 {
    QUADS_TOGETHER.take()
}

/// The structure of the pixel program `p` (per-lane: `st`) with its per-lane branches around
/// samples with implicit derivatives taken wave-wide ([`lower::branches_apart_quads`],
/// [`structure::structure_wide`]), widened round by round as the outer ones bring the inner
/// ones together, and those branches; the lowering takes them by the quad
/// ([`lower::with_quad_form`]). None when there is no such branch, or it cannot be made.
/// From zeldapkmn/larp d4a104da.
fn quads_together(
    p: &ir::Program,
    st: &structure::Structured,
) -> Option<(structure::Structured, std::collections::HashSet<usize>)> {
    let mut wide = std::collections::HashSet::new();
    let mut made: Option<structure::Structured> = None;
    for _ in 0..32 {
        let at = made.as_ref().unwrap_or(st);
        let more: Vec<usize> = lower::branches_apart_quads(p, at)?.into_iter().filter(|b| !wide.contains(b)).collect();
        if more.is_empty() {
            break;
        }
        wide.extend(more);
        made = Some(structure::structure_wide(p, &wide).ok()?);
    }
    made.map(|m| (m, wide))
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    emit_in(c, native, p, st, io, res, &Facts::of(c), false)
}

/// [`emit`], with the program's rules by hash looked up already. `known`: `st`, `io` and `res`
/// are what the earlier stages make of `p` on this thread (`structure(p)`, `raise(p)`,
/// `track(p, Some(st))`), as [`translate_structured`] has them; the forms that begin with
/// those take them instead of making them again ([`Known`]).
#[allow(clippy::too_many_arguments)]
fn emit_in(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
    facts: &Facts,
    known: bool,
) -> Result<HostShader, ShaderError> {
    let _zone = larp_tracy::zone!("shader: emit");
    let r = ir::with_gone(facts.stripped_gone, || {
        // (the other forms are made inside `with_gone`, which their stripping reads, by each run
        // below that tries them: [`Others`])
        let x = Emit::new(c, native, p, st, io, res, facts, known);
        match emit_forms(&x) {
            // A descriptor only measured: once more with eight-dword loads taken for 2D
            // images ([`lower::with_measured_descriptors`]).
            Err(ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {
                lower::with_measured_descriptors(|| emit_forms(&x))
            }
            r => r,
        }
    });
    match r {
        // The refusal of a form given up early ([`lower::gave_up`]): once more with every
        // form lowered to its end, for the offset where that refuses (not again in that run,
        // which gives up nowhere).
        Err(e) if lower::gave_up(&e) && !lower::slow_mask() => {
            lower::with_slow_mask(|| emit_in(c, native, p, st, io, res, facts, known))
        }
        r => r,
    }
}

/// What the earlier stages make of one program `p`, made already: `structure(p)` (in this
/// thread's live-quads mode), `io::raise(p)` and `resource::track(p, Some(st))`. A form that
/// begins with those ([`widen`]'s first round, [`lane_pairs`]) takes them instead of making
/// them again: the same functions of the same program under the same thread state.
#[derive(Clone, Copy)]
struct Known<'a> {
    st: &'a structure::Structured,
    io: &'a io::Io,
    res: &'a resource::Resources,
}

/// A lowering of a program `p` and the blocks it named ([`lower::take_needs`]), for
/// [`widen`] of `p`: its first round, which widens nothing, lowers `p` with the stages
/// [`Known`] of it, as this was made, under the same switches.
type Round<'a> = (&'a Result<(HostShader, Option<u32>), ShaderError>, &'a [usize]);

/// Another form of the program [`emit`] emits (with its early-outs or skips left out, or with
/// its edges threaded) and what the earlier stages make of it.
struct Reshaped {
    p: ir::Program,
    st: structure::Structured,
    io: io::Io,
    res: resource::Resources,
}

impl Reshaped {
    fn known(&self) -> Known<'_> {
        Known { st: &self.st, io: &self.io, res: &self.res }
    }
}

/// One [`emit`]: the program, its earlier stages and its rules by hash, and whether the
/// allocation idiom holds of it and of its other forms, each found out when first asked and
/// kept for both runs of [`emit_forms`] (the second with descriptors measured, which only the
/// lowering reads).
struct Emit<'a> {
    c: &'a Container<'a>,
    native: &'a NativeProgram,
    p: &'a ir::Program,
    st: &'a structure::Structured,
    io: &'a io::Io,
    res: &'a resource::Resources,
    facts: &'a Facts,
    /// `st`, `io` and `res` are [`Known`] of `p` ([`emit_in`]).
    known: bool,
    /// [`lower::wave_local`] holds: of `p`, of [`Others::early`] and of [`Others::skips`].
    idiom: [OnceCell<bool>; 3],
}

impl<'a> Emit<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        c: &'a Container<'a>,
        native: &'a NativeProgram,
        p: &'a ir::Program,
        st: &'a structure::Structured,
        io: &'a io::Io,
        res: &'a resource::Resources,
        facts: &'a Facts,
        known: bool,
    ) -> Self {
        Emit {
            c,
            native,
            p,
            st,
            io,
            res,
            facts,
            known,
            idiom: [OnceCell::new(), OnceCell::new(), OnceCell::new()],
        }
    }

    /// `p` with its stages, if `p` is one and they all succeed.
    fn reshaped(&self, p: Option<ir::Program>) -> Option<Reshaped> {
        let native = self.native;
        p.and_then(|p| {
            let st = structure::structure(&p).ok()?;
            let io = io::raise(&p, native).ok()?;
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).ok()?;
            Some(Reshaped { p, st, io, res })
        })
    }

    /// Whether [`lower::wave_local`] holds of form `k` (0 `p`, 1 `early`, 2 `skips`), which is
    /// `p`/`st` (it reads the program's lowering details by hash, which both runs of
    /// [`emit_forms`] enter alike).
    fn idiom(&self, k: usize, p: &ir::Program, st: &structure::Structured) -> bool {
        *self.idiom[k].get_or_init(|| lower::wave_local(p, st).is_ok())
    }
}

/// The other forms of the program that one run of [`emit_forms`] tries for a stuck program,
/// each made when first asked for ([`Emit::reshaped`]; the deep one once, where it was made
/// twice) and gone with that part of the run, as before: the run's other tries and the second
/// run do without them.
#[derive(Default)]
struct Others {
    /// [`ir::without_early_outs`].
    early: OnceCell<Option<Reshaped>>,
    /// [`ir::without_skips`].
    skips: OnceCell<Option<Reshaped>>,
    /// [`ir::without_skips`], deep.
    deep: OnceCell<Option<Reshaped>>,
}

impl Others {
    fn early(&self, x: &Emit) -> &Option<Reshaped> {
        self.early.get_or_init(|| x.reshaped(ir::without_early_outs(x.p)))
    }

    fn skips(&self, x: &Emit) -> &Option<Reshaped> {
        self.skips.get_or_init(|| x.reshaped(ir::without_skips(x.p, false)))
    }

    fn deep(&self, x: &Emit) -> &Option<Reshaped> {
        self.deep.get_or_init(|| x.reshaped(ir::without_skips(x.p, true)))
    }
}

/// [`emit`]: the forms tried.
fn emit_forms(x: &Emit) -> Result<HostShader, ShaderError> {
    let (native, p, st, io, res) = (x.native, x.p, x.st, x.io, x.res);
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    lower::take_live_quads();
    // the rules of this one program, for every form of it tried below
    let _rules = by_hash::enter(x.facts.rules);
    let _hash = by_hash::enter_hash(x.facts.hash);
    // and its lowering details by its own hash ([`by_hash::Lowering`])
    let _lowering = by_hash::enter_lowering(x.facts.lowering);
    let rule = x.facts.rule;
    // A program named in [`by_hash`]: each host wave as a wave of its own, where its wave-wide
    // values are the allocation idiom's ([`lower::wave_local`]), before the form that has the
    // two host waves exchange them.
    if rule == Some(by_hash::Rule::LocalWaves)
        && native.stage == HwStage::Cs
        && native.wave64
        && host_uses_wave32()
        && x.idiom(0, p, st)
    {
        let local = lower::with_local_waves(|| emit_program(x, p, st, io, res));
        if matches!(&local, Ok((_, wave)) if *wave != Some(64)) {
            return local.map(|(shader, _)| shader);
        }
    }
    // (the blocks this lowering names, for `widen`'s first round: no one reads them otherwise,
    // and every reader takes what was there before its own lowering)
    lower::take_needs();
    let original = emit_program(x, p, st, io, res);
    let original_needs = lower::take_needs();
    let known_p = x.known.then_some(Known { st, io, res });
    // (`widen(p)`'s first round, where it runs with no switch on as this did)
    let first: Option<Round> = x.known.then_some((&original, &original_needs[..]));
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    if stuck && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        let others = Others::default();
        let done = |r: &Result<(HostShader, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        // A program named in [`by_hash`]: as the console runs it, two console lanes to a
        // host thread ([`lane_pairs`]).
        if rule == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(x, p, known_p);
            if done(&paired) {
                return paired.map(|(shader, _)| shader);
            }
        }
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs. Where the
        // wave operations are the allocation idiom ([`lower::wave_local`],
        // [`Emit::idiom`]) that is exact. Other programs are taken the same
        // way last of all, each half-wave giving its own results
        // (approximate: a tile-wide result becomes two half-tile ones).
        //
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), and the two host
        // waves exchange there.
        if rule == Some(by_hash::Rule::WaveWide) {
            let again = widen(x, p, false, known_p, first);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), the two host waves
        // exchange there, and first-lane reads of values made of scalars need no exchange
        // ([`lower::with_made`]).
        if rule == Some(by_hash::Rule::WaveWideMade) {
            let again = lower::with_made(|| widen(x, p, false, known_p, None));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // The program in two other forms: without its early-outs, and
        // without any branch that only skips code no lane is left for.
        let forms = [others.early(x), others.skips(x)];
        for f in forms.into_iter().flatten() {
            let again = emit_program(x, &f.p, &f.st, &f.io, &f.res);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms that cost group barriers.
                // Every skip left out that the code after it cannot see
                // ([`ir::without_skips`], `deep`): most of the body is then code every
                // lane runs, where the two host waves can exchange.
                if let Some(f) = others.deep(x) {
                    let again = emit_program(x, &f.p, &f.st, &f.io, &f.res);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
                // A program named in [`by_hash`]: as the console runs it. The branches around
                // its wave-wide values are taken by the whole console wave ([`widen`], on the
                // program as it is: no skip is left out, so a wave with no lane left for a
                // region stays out of it as on the console), and the two host waves exchange
                // those values there.
                if rule == Some(by_hash::Rule::ConsoleBranches) {
                    let again = lower::with_console_branches(|| widen(x, p, true, known_p, None));
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
            }
            if exact_only {
                continue;
            }
            // The program as it is before its other forms: a host wave on
            // its own may leave at an early-out as the console's wave does,
            // so nothing is gained by leaving the early-outs out, and
            // without them the lanes and groups the console drops after a
            // few loads walk every loop on whatever their records hold
            // (CS_Prop_BatchCull and CS_Tree_BatchCull: counts and offsets
            // read from the heap, in loops nested three deep).
            if x.idiom(0, p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(x, p, st, io, res));
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
            for (k, f) in forms.into_iter().enumerate() {
                if let Some(f) = f
                    && x.idiom(1 + k, &f.p, &f.st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(x, &f.p, &f.st, &f.io, &f.res));
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
        }
        if !exact_only {
            // Last: every mask and lane read per host wave.
            for f in forms.into_iter().flatten() {
                let local = lower::with_local_waves_any(|| emit_program(x, &f.p, &f.st, &f.io, &f.res));
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
            let local = lower::with_local_waves_any(|| emit_program(x, p, st, io, res));
            if done(&local) {
                return local.map(|(shader, _)| shader);
            }
        }
        // Last of all: the per-lane branches around the places still stopped taken as the
        // console takes them, by the whole wave at once ([`widen`]), at two group barriers per
        // such branch, for a program every other form left at 64 lanes. It comes after every
        // other form because it puts group barriers inside branches and loops, and four runs
        // lost the card in a submission of two programs that had just moved to it
        // (`ptfx_CS_lightAtlas_Sprite` and `_Trail`); those programs are taken by an earlier
        // form and never get here. A program left at 64 lanes is refused by a host of 32-lane
        // waves (its pipeline fails, E_INVALIDARG on an RTX 5070), so it never runs either
        // way. On an RTX 5070 this brings `CS_Tiling_Generate_Opaque` and `CS_Visibility` to
        // 32 lanes.
        // (`widen(p)`'s first round is `original`; another base was lowered with other
        // switches or not at all)
        let bases = [
            others.deep(x).as_ref().map(|f| (&f.p, Some(f.known()), None)),
            forms[1].as_ref().map(|f| (&f.p, Some(f.known()), None)),
            forms[0].as_ref().map(|f| (&f.p, Some(f.known()), None)),
            Some((p, known_p, first)),
        ];
        if let Some((base, known, first)) = bases.into_iter().flatten().next() {
            let again = widen(x, base, false, known, first);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs): right once the wave takes that skip together ([`widen`]; the
    // lowering has named the skipped blocks).
    let original = match original {
        Err(e)
            if native.stage == HwStage::Cs
                && matches!(e, ShaderError::Unsupported { what, .. } if what == lower::LANE_MASK) =>
        {
            let held = Err(e);
            let again = widen(x, p, false, known_p, x.known.then_some((&held, &original_needs[..])));
            match again {
                Ok(_) => again,
                // (`p` lowered as above, with the same stages and switches: that refusal)
                Err(_) => held,
            }
        }
        other => other,
    };
    let original = original.map(|(shader, _)| shader);
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return original;
    }
    let edges = threading::constant_edges(p, st);
    if edges.is_empty() {
        return original;
    }
    let p = ir::thread_edges(p, &edges)?;
    let st = structure::structure(&p)?;
    let io = io::raise(&p, native)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    emit_program(x, &p, &st, &io, &res).map(|(shader, _)| shader)
}

const BARRIER_IN_WIDE_WHAT: &str = "a group barrier in a wave-wide branch in a thread group of several console waves";

/// What [`widen`] stops with where [`barrier_in_wide`] holds.
const BARRIER_IN_WIDE: ShaderError = ShaderError::Unsupported { offset: 0, what: BARRIER_IN_WIDE_WHAT };

/// Whether a group barrier (`s_barrier`) stands where a branch of `wide` would leave some
/// waves of a group out (larp #5980): in a widened branch's region, or in the branch's own
/// block when that block can be reached again from itself or its region (a loop header: a
/// wave that leaves the loop leaves the others waiting there). Fails closed: true where the
/// regions cannot be made (an indirect exit) or a walk leaves the known blocks.
fn barrier_in_wide(p: &ir::Program, st: &structure::Structured, wide: &std::collections::HashSet<usize>) -> bool {
    let barrier = |blk: &ir::Block| blk.insts.iter().any(|i| i.name() == "s_barrier");
    if wide.is_empty() || !p.blocks.iter().any(barrier) {
        return false;
    }
    let Some(regions) = lower::branch_regions(st, true) else {
        return true;
    };
    let exits_of = |b: usize, stack: &mut Vec<usize>| -> bool {
        match st.exits.get(b) {
            Some(&structure::LaneExit::Jump(t)) => stack.push(t),
            Some(&structure::LaneExit::Branch { taken, not_taken, .. }) => stack.extend([taken, not_taken]),
            Some(&structure::LaneExit::Indirect) => return true,
            _ => {}
        }
        false
    };
    // whether `target` is reached by a walk from the exits of `starts`
    let can_reach = |starts: &[usize], target: usize| -> bool {
        let mut seen = vec![false; st.exits.len()];
        let mut stack = Vec::new();
        for &from in starts {
            if exits_of(from, &mut stack) {
                return true;
            }
        }
        while let Some(u) = stack.pop() {
            if u == target || u >= seen.len() {
                return true;
            }
            if std::mem::replace(&mut seen[u], true) {
                continue;
            }
            if exits_of(u, &mut stack) {
                return true;
            }
        }
        false
    };
    regions.into_iter().filter(|(b, _)| wide.contains(b)).any(|(d, region)| {
        let in_region = |b: usize| region.get(b).copied().unwrap_or(true);
        region.iter().enumerate().any(|(blk, &inside)| inside && p.blocks.get(blk).is_some_and(barrier))
            || (p.blocks.get(d).is_some_and(barrier) && (in_region(d) || {
                let starts: Vec<usize> = (0..st.exits.len()).filter(|&b| b == d || in_region(b)).collect();
                can_reach(&starts, d)
            }))
    })
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Only where a thread group is one console
/// wave: with several, the waves of a group would decide differently and a barrier inside
/// such a branch would wait for threads that never come.
///
/// A program whose console waves are the host's (the first arm of the group check) is taken
/// wave-wide in a group of several waves too: each wave then takes a widened branch on its
/// own, as the console's waves do, and nothing has the waves meet. That holds only while no
/// group barrier stands in a widened branch's region or in a loop header it can reach again
/// ([`barrier_in_wide`]): a wave that skips the region or leaves the loop would leave the
/// others waiting. Widening then stops with [`BARRIER_IN_WIDE`] and the caller tries the
/// program's other forms (larp #5980).
///
/// `per_lane_resources`: the resources are tracked on the per-lane form of the program
/// instead of the widened one. A waterfall loop is proven on what a lane knows where it
/// enters the loop ([`resource::track`]); inside a widened branch a lane knows nothing of
/// its own EXEC bit, the proof fails, and the loop's first-lane read would be exchanged
/// between the host waves inside a loop each lane leaves on its own. The loop is the same
/// console code either way: a lane in EXEC is served on the pass that reads its own value,
/// and a lane outside EXEC (which the per-lane form does not bring there) has every
/// instruction of the loop masked off and leaves after one pass.
///
/// `known`: the earlier stages of `p`, made already. The first round widens nothing, and
/// `structure_wide(p, {})` is `structure(p)`: it takes them, and `io::raise(p)` for every
/// round (`p` does not change). `first`: that round's lowering, made already with the same
/// switches.
fn widen(
    x: &Emit,
    p: &ir::Program,
    per_lane_resources: bool,
    known: Option<Known>,
    mut first: Option<Round>,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let native = x.native;
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        crate::native::StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => {}
        crate::native::StageIo::Cs(cs) if lower::group_threads(cs.threads) == Some(64) => {}
        _ => return Err(NOT),
    }
    // (a thread group of several console waves: see above)
    let several_waves = match native.io {
        crate::native::StageIo::Cs(cs) => {
            lower::group_threads(cs.threads).is_none_or(|n| n > if native.wave64 { 64 } else { 32 })
        }
        _ => false,
    };
    let mut wide = std::collections::HashSet::new();
    let tracked_per_lane;
    let per_lane = match (per_lane_resources, known) {
        (false, _) => None,
        (true, Some(k)) => Some(k.res),
        (true, None) => {
            let st = structure::structure(p)?;
            tracked_per_lane = resource::track(p, &native.layout, native.stage, Some(&st))?;
            Some(&tracked_per_lane)
        }
    };
    // `io::raise(p)`, the same in every round: made once, after the first round's
    // structurisation (whose failure comes first)
    let raised = OnceCell::new();
    loop {
        let structured;
        let st = match known {
            Some(k) if wide.is_empty() => k.st,
            _ => {
                structured = structure::structure_wide(p, &wide)?;
                &structured
            }
        };
        let io = match known {
            Some(k) => k.io,
            None => {
                if raised.get().is_none() {
                    let _ = raised.set(io::raise(p, native)?);
                }
                raised.get().expect("raised above")
            }
        };
        let tracked;
        let res = match (per_lane, known) {
            (Some(res), _) => res,
            (None, Some(k)) if wide.is_empty() => k.res,
            (None, _) => {
                tracked = resource::track(p, &native.layout, native.stage, Some(st))?;
                &tracked
            }
        };
        if several_waves && barrier_in_wide(p, st, &wide) {
            return Err(BARRIER_IN_WIDE);
        }
        lower::take_needs();
        let (r, needs) = match first.take() {
            // (only in the first round, where `st`, `io` and `res` are `known`'s; not one
            // given up early, which named fewer blocks than its whole lowering would)
            Some((r, needs)) if !matches!(r, Err(e) if lower::gave_up(e)) => {
                (r.clone(), needs.to_vec())
            }
            _ => {
                // (each lowering to its end: the blocks it names are what is widened)
                let r = lower::with_slow_mask(|| emit_program(x, p, st, io, res));
                (r, lower::take_needs())
            }
        };
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK && !needs.is_empty())
            || matches!(&r, Ok((_, Some(64)))) && !needs.is_empty();
        if !stuck {
            // The console-wave form ([`lower::with_made`]) gives every thread the console
            // wave's scalars only if none written where some lanes run is read where the
            // others run too (a thread that skipped the writer would hold another value):
            // refused otherwise.
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(p, st);
                if escapes.is_none_or(|e| !e.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            return r;
        }
        let more: Vec<usize> = lower::branches_around_of(p, st, res, &needs)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            return r;
        }
        wide.extend(more);
    }
}

/// The bits of a corner's vertex index in a mesh primitive export. The hardware's export
/// gives each corner ten bits: a 9-bit index and above it the corner's edge flag (bits 9,
/// 19 and 29), which is no part of the index. `LARP_MESH_EDGE_FLAGS=1` reads it so;
/// without it all ten bits are taken as the index, and a primitive with an edge flag set
/// names a vertex past the declared count and is culled.
fn corner_index_mask() -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("LARP_MESH_EDGE_FLAGS").is_some_and(|v| v == "1")) {
        0x1FF
    } else {
        0x3FF
    }
}

/// A console wave64 compute program for a host of 32-lane waves, exact and without a group
/// barrier in its body: the program as the console runs it, each host thread running two
/// console lanes.
///
/// Every branch on a lane mask is taken by the whole wave ([`structure::structure_wide`]
/// with all of them), so the lanes of a wave stay together from the first instruction to the
/// last as on the console, EXEC is a guard on each vector instruction, and a scalar register
/// holds the wave's one value. Lowered as for a host of 64-lane waves, that is the console's
/// program lane for lane. [`lower::with_lane_pairs`] then gives each host thread lanes `n` and
/// `n + 32` of a console wave: a host wave of 32 holds all 64, and a ballot, a reduction, a
/// first-lane read is the console wave's without anything crossing between host waves.
///
/// For a thread group of whole console waves that uses no group memory (the console waves of
/// a group then share nothing; each is a host wave of the group's `threads / 2` host
/// threads).
///
/// `known`: the earlier stages of `p`, made already: its structurisation and I/O are taken
/// from there.
fn lane_pairs(x: &Emit, p: &ir::Program, known: Option<Known>) -> Result<(HostShader, Option<u32>), ShaderError> {
    let native = x.native;
    let structured;
    let per_lane = match known {
        Some(k) => k.st,
        None => {
            structured = structure::structure(p)?;
            &structured
        }
    };
    let wide: std::collections::HashSet<usize> =
        (0..p.blocks.len()).filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some()).collect();
    let st = structure::structure_wide(p, &wide)?;
    let raised;
    let io = match known {
        Some(k) => k.io,
        None => {
            raised = io::raise(p, native)?;
            &raised
        }
    };
    let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
    lower::take_needs();
    let r = lower::with_lane_pairs(|| emit_program(x, p, &st, io, &res));
    lower::take_needs();
    r
}

/// The translated program, and the wave size it requires of the host.
fn emit_program(
    x: &Emit,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let (c, native) = (x.c, x.native);
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    // Interpolation as the console container's PSV0 declares it, falling back
    // to DXC's defaults when no PSV0 is present; pixel inputs that are read
    // also get the mode their barycentrics say.
    let psv_modes = c
        .part(FourCC::PSV0)
        .and_then(|p| psv_interps(p.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|m| {
            let key = match e.row {
                Some(r) => (true, r, e.col, 0),
                None => (false, 0, 0, e.kind),
            };
            m.get(&key).copied().filter(|&mode| mode != 0)
        });
        e.interp = from_psv.unwrap_or(match (e.kind, e.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    let parts = lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let l = lower::with_idle_lds_reads(x.facts.idle_lds_reads, || lower::lower(&parts))?;
    let wave_size = l.wave_size;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: l
            .samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| {
                let mut s = StaticSampler::from_words(w);
                if l.cmp_samplers >> n & 1 != 0 {
                    s.filter |= 0x80;
                }
                s
            })
            .collect(),
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        table_cbvs: l.table_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        root_indexed_views: res.root_indexed_views.clone(),
        half_views: l.half_views,
        half_accesses: l.half_accesses,
        lds_meetings: l.lds_meetings,
        constant_reads: l.constant_reads,
        slot_views: l.slot_views,
        promoted: l.promoted,
    };
    Ok((shader, wave_size))
}

/// Per-element interpolation modes from a console container's `PSV0` part,
/// keyed by `(allocated, row, col, unallocated_kind)`.
fn psv_interps(
    d: &[u8],
    inputs: bool,
) -> Option<std::collections::HashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let info_sz = u32_at(d, 0).ok()? as usize;
    if info_sz < 36 || 4 + info_sz > d.len() {
        return None;
    }
    let in_el = usize::from(*d.get(4 + 28)?);
    let out_el = usize::from(*d.get(4 + 29)?);
    let mut pos = 4 + info_sz;
    let res_cnt = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if res_cnt > 0 {
        let res_sz = u32_at(d, pos).ok()? as usize;
        pos = pos.checked_add(4)?.checked_add(res_cnt.checked_mul(res_sz)?)?;
    }
    let str_len = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(str_len)?;
    let idx_cnt = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(idx_cnt.checked_mul(4)?)?;
    if pos >= d.len() {
        return Some(std::collections::HashMap::new());
    }
    let el_sz = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if el_sz < 14 {
        return None;
    }
    let (start, count) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let end = start.checked_add(count)?;
    if pos.checked_add(end.checked_mul(el_sz)?)? > d.len() {
        return None;
    }
    let mut out = std::collections::HashMap::with_capacity(count);
    for k in start..end {
        let e = &d[pos + k * el_sz..pos + (k + 1) * el_sz];
        let alloc = e[10] >> 6 & 1 != 0;
        let key = if alloc {
            (true, u32::from(e[9]), (e[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, e[11])
        };
        out.insert(key, e[13]);
    }
    Some(out)
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    // Each element takes 32 bytes of the part: a count past that is malformed
    // (the loop below says so), and must not size an allocation.
    let mut out = Vec::with_capacity(count.min(part.len() / 32));
    for i in 0..count {
        let at = base + 32 * i;
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw),
        });
    }
    Ok(out)
}

static STATS_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// What the last finished module on this thread held ([`take_stats`]).
    static LAST_STATS: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Make each finished module note what it holds ([`take_stats`]). Reads
/// the module only: no translation changes.
pub fn set_stats(on: bool) {
    STATS_ON.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn stats_on() -> bool {
    STATS_ON.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn note_stats(s: String) {
    LAST_STATS.with(|l| *l.borrow_mut() = Some(s));
}

/// The kinds of instructions in the last module this thread finished
/// (`name=count` words), once.
pub fn take_stats() -> Option<String> {
    LAST_STATS.with(|l| l.borrow_mut().take())
}

/// [`barrier_in_wide`] on programs of the console's code (larp #5980): an SCC of a mask
/// operation read after a per-lane skip, with a group barrier inside the skipped region, after
/// the join, in a loop header or after the loop.
#[cfg(test)]
mod barrier_in_wide_tests {
    use super::barrier_in_wide;
    use crate::{ir, structure};
    use std::collections::HashSet;

    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_BARRIER: u32 = 0xBF8A_0000;
    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;

    /// The per-lane skip around a mask operation whose SCC is read after the join:
    /// `v_cmp_eq_u32 vcc, 0, v0`, `s_and_saveexec` into s20, `s_cbranch_execz` over the region,
    /// in the region `s_and` of VCC and EXEC (and an `s_barrier` with `barrier`), then after
    /// the join `s_cselect_b32 s23, 1, 0`, EXEC restored and `v0 = s23`.
    fn scc_after_skip(wave64: bool, barrier: bool) -> Vec<u32> {
        let (saveexec, and, or) = if wave64 { (0x24, 0x0F, 0x11) } else { (0x3C, 0x0E, 0x10) };
        let mut body = vec![
            0x7C00_0000 | 0xC2 << 17 | 128,
            0xBE80_0000 | 20 << 16 | saveexec << 8 | VCC_LO,
            0xBF80_0000 | 8 << 16 | (1 + u32::from(barrier)),
            0x8000_0000 | and << 23 | 22 << 16 | EXEC_LO << 8 | VCC_LO,
        ];
        if barrier {
            body.push(S_BARRIER);
        }
        body.extend([
            0x8000_0000 | 0x0A << 23 | 23 << 16 | 128 << 8 | 129,
            0x8000_0000 | or << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            0x7E00_0000 | 0x001 << 9 | 23,
        ]);
        body
    }

    /// A loop that shrinks EXEC on each backedge around [`scc_after_skip`], with a barrier in
    /// its header or after it.
    fn scc_in_loop(wave64: bool, barrier_in_header: bool) -> Vec<u32> {
        let mov = if wave64 { 0x04 } else { 0x03 };
        let and = if wave64 { 0x0F } else { 0x0E };
        let inner = scc_after_skip(wave64, false);
        let mut body = vec![0xBE80_0000 | 24 << 16 | mov << 8 | EXEC_LO];
        let header = body.len();
        if barrier_in_header {
            body.push(S_BARRIER);
        }
        body.push(0xBF88_0000 | (inner.len() as u32 + 3));
        body.extend(inner);
        body.extend([0x7C00_0000 | 0xC2 << 17 | 129, 0x8000_0000 | and << 23 | EXEC_LO << 16 | EXEC_LO << 8 | VCC_LO]);
        let backedge = header as i32 - (body.len() as i32 + 1);
        body.push(0xBF82_0000 | u32::from(backedge as u16));
        body.push(0xBE80_0000 | EXEC_LO << 16 | mov << 8 | 24);
        if !barrier_in_header {
            body.push(S_BARRIER);
        }
        body
    }

    /// `body` between a descriptor load and a store, built and structured.
    fn built(body: &[u32], wave64: bool) -> (ir::Program, structure::Structured) {
        let mut words = vec![0xBE80_0000 | 5 << 16 | 0x03 << 8 | 0x80];
        words.extend([0x3D << 26 | 0x02 << 18 | 8 << 6 | (4 >> 1), 125 << 25]);
        words.extend_from_slice(body);
        words.extend([0x38 << 26 | 0x1C << 18, 0x80 << 24 | (8 >> 2) << 16]);
        words.push(S_ENDPGM);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = ir::build(&code, wave64, 8).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        (p, st)
    }

    /// Every branch of `st`, as if all were widened.
    fn every_branch(st: &structure::Structured) -> HashSet<usize> {
        (0..st.exits.len()).filter(|&b| matches!(st.exits[b], structure::LaneExit::Branch { .. })).collect()
    }

    fn barrier_block(p: &ir::Program) -> usize {
        p.blocks.iter().position(|b| b.insts.iter().any(|i| i.name() == "s_barrier")).expect("a barrier")
    }

    #[test]
    fn a_barrier_in_a_widened_region_is_found_and_one_after_the_join_is_not() {
        for wave64 in [false, true] {
            let (p, st) = built(&scc_after_skip(wave64, true), wave64);
            let wide = every_branch(&st);
            assert!(!wide.is_empty(), "the skip is a branch");
            assert!(barrier_in_wide(&p, &st, &wide), "wave64 {wave64}: barrier in the skipped region");
            assert!(!barrier_in_wide(&p, &st, &HashSet::new()), "nothing widened");

            let (p, st) = built(&scc_after_skip(wave64, false), wave64);
            assert!(!barrier_in_wide(&p, &st, &every_branch(&st)), "no barrier at all");

            let mut after = scc_after_skip(wave64, false);
            after.push(S_BARRIER);
            let (p, st) = built(&after, wave64);
            assert!(!barrier_in_wide(&p, &st, &every_branch(&st)), "wave64 {wave64}: barrier after the join");
        }
    }

    #[test]
    fn a_barrier_in_a_widened_loop_header_is_found_and_one_after_the_loop_is_not() {
        for wave64 in [false, true] {
            let (p, st) = built(&scc_in_loop(wave64, true), wave64);
            let wide = every_branch(&st);
            assert!(wide.contains(&barrier_block(&p)), "the loop header is a branch");
            assert!(barrier_in_wide(&p, &st, &wide), "wave64 {wave64}: the backedge makes the header barrier conditional");

            let (p, st) = built(&scc_in_loop(wave64, false), wave64);
            assert!(!barrier_in_wide(&p, &st, &every_branch(&st)), "wave64 {wave64}: barrier after the loop");
        }
    }

    #[test]
    fn fails_closed_on_an_indirect_exit_and_ignores_unknown_blocks() {
        let (p, mut st) = built(&scc_in_loop(false, true), false);
        let mut wide = HashSet::new();
        wide.insert(p.blocks.len() + 99);
        assert!(!barrier_in_wide(&p, &st, &wide));
        if let Some(exit) = st.exits.first_mut() {
            *exit = structure::LaneExit::Indirect;
        }
        wide.clear();
        wide.insert(0);
        assert!(barrier_in_wide(&p, &st, &wide));
    }

    /// d (barrier) -> body or q, body -> q, q -> d or the end: q post-dominates d, so it is
    /// outside d's region, yet it leads back to d.
    #[test]
    fn a_backedge_through_a_post_dominator_is_found() {
        let (base, base_st) = built(&scc_in_loop(false, true), false);
        let with = base.blocks[barrier_block(&base)].clone();
        let plain = base.blocks.iter().find(|b| !b.insts.iter().any(|i| i.name() == "s_barrier")).expect("plain").clone();
        let p = ir::Program { blocks: vec![with, plain.clone(), plain.clone(), plain], ..base.clone() };
        let when = base_st
            .exits
            .iter()
            .find_map(|e| match e {
                structure::LaneExit::Branch { when, .. } => Some(when.clone()),
                _ => None,
            })
            .expect("a branch condition");
        let mut st = base_st.clone();
        st.exits = vec![
            structure::LaneExit::Branch { when: when.clone(), taken: 1, not_taken: 2 },
            structure::LaneExit::Jump(2),
            structure::LaneExit::Branch { when, taken: 0, not_taken: 3 },
            structure::LaneExit::End,
        ];
        let regions = super::lower::branch_regions(&st, true).expect("regions");
        let (_, region0) = regions.iter().find(|(b, _)| *b == 0).expect("d's region");
        assert!(!region0[2], "q post-dominates d");
        let wide: HashSet<usize> = [0].into_iter().collect();
        assert!(barrier_in_wide(&p, &st, &wide), "q leads back to d's barrier");
        st.exits[2] = structure::LaneExit::Jump(3);
        assert!(!barrier_in_wide(&p, &st, &wide), "without the backedge d runs once");
    }
}
