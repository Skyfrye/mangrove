//! A DXIL vertex, pixel, compute or mesh shader under construction: the module,
//! the `dx.op` declarations it calls, its signatures and bound resources,
//! and the metadata and container that wrap it up (SM 6.6, validator 1.6).

use super::bitcode::{Attr, Md, Module, Ty, V};
use super::container::{self, Binding, Psv, SigElement};
use super::lower::group_threads;

/// Where the shader reads its user data: `b0` in this space.
pub const USER_DATA_SPACE: u32 = 0;
/// Where immediate samplers are bound: `s<n>` in this space.
pub const SAMPLER_SPACE: u32 = 0;
/// Where root CBVs and SRVs are bound: `b<root parameter index>` and
/// `t<root parameter index>` in this space.
pub const ROOT_CBV_SPACE: u32 = 1;

/// The root SRV `t<SLOT_STRIDES>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads buffers through descriptors it picks from the view heap at an
/// index it computes (SM 6.6 dynamic resources): a raw buffer of
/// [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the bytes per
/// element of the buffer view at heap slot `i` (0: none or not a buffer).
/// The console's descriptor holds that stride and its hardware multiplies
/// the element index by it; the program's code does not say it, and the
/// used-resource list only names what tables hold. A shader that has this
/// root SRV also tells the host that the buffer views of the whole heap
/// must be ready when it runs, not only those its tables name. The dword's
/// top bits say more of a typed buffer view ([`VIEW_INTEGER`],
/// [`VIEW_SIGNED`]): a reader of the stride takes [`VIEW_STRIDE_BITS`].
pub const SLOT_STRIDES: u8 = 255;
/// Dwords of the [`SLOT_STRIDES`] buffer: heap indices are clamped to it.
pub const SLOT_STRIDES_COUNT: u32 = 1 << 21;
/// The bits of a [`SLOT_STRIDES`] dword that hold the stride.
pub const VIEW_STRIDE_BITS: u32 = (1 << 30) - 1;
/// In a [`SLOT_STRIDES`] dword: a typed buffer view of an integer format
/// (`UINT` or `SINT`), whose 16-bit typed accesses (`_d16`) move the
/// channels' low 16 bits, not halves converted to and from floats (the
/// face network keeps its tensors in `R16G16B16A16_UINT` and `R16_UINT`
/// views). After VIctory 4243a96a (by cool_fox 9a6c829d6).
pub const VIEW_INTEGER: u32 = 1 << 31;
/// With [`VIEW_INTEGER`]: a signed (`SINT`) format.
pub const VIEW_SIGNED: u32 = 1 << 30;

/// The root SRV `t<SLOT_SHIFTS>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads a buffer through a descriptor from a table or the view heap: a raw
/// buffer of [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the
/// bytes (0, 4, 8 or 12) by which the raw view at host view heap slot `i`
/// begins before the console's view it was made from (0 for any other
/// kind of view). D3D12 requires a raw view to begin on 16 bytes; the
/// console's untyped views (structured and raw) begin on any dword (the
/// instance culling's index lists), so the host makes each from
/// the 16 bytes at or below its start. The shader adds the dword to every
/// byte offset through such a view, except where the sum passes 2^32 (an
/// offset the console finds outside the view stays outside it), and takes
/// it from the bytes a size query reports. Root views have their own
/// dword for it ([`USER_VIEW_BIAS`]).
pub const SLOT_SHIFTS: u8 = 253;

/// `t<SLOT_TABLES>` in [`ROOT_CBV_SPACE`] is a raw buffer of host view
/// slots the host binds for the stage: a view table's user-data dword is
/// the byte offset of the table's list there times 8, and the descriptor at
/// byte `b` of the table (its address as the console code computes it) is
/// the view at the heap slot in dword `b / 32` of the list. A stage that
/// reads a view table's descriptor lists the slot in
/// [`super::HostShader::root_srvs`]. Sampler tables are not read through
/// lists.
///
/// The dword of a constant view says where its constants lie, and the
/// shader reads them as raw bytes: with [`CONSTANTS_IN_HEAP`] set, at the
/// offset in its low 28 bits, in units of 16 bytes, of the raw view at
/// heap slot [`heap_view_slot`]; otherwise at byte 0 of the raw view at the
/// heap slot the dword names.
///
/// The dword of a buffer view may say the same of the view's bytes
/// ([`BYTES_IN_HEAP`]), except where the shader takes the dword as a slot
/// alone ([`super::HostShader::slot_views`]): the host then makes no view
/// of them.
pub const SLOT_TABLES: u8 = 252;

/// The bit of a constant view's dword in a table's list ([`SLOT_TABLES`])
/// that says its constants lie in title memory the card reads in place.
pub const CONSTANTS_IN_HEAP: u32 = 1 << 31;

/// The bit of a buffer view's dword in a table's list ([`SLOT_TABLES`])
/// that says its bytes lie in title memory the card reads in place, in the
/// form of [`CONSTANTS_IN_HEAP`]: the view's first byte is at the offset in
/// the dword's low 28 bits, in units of 16 bytes, of the raw view at heap
/// slot [`heap_view_slot`]. The view has no end there: a read past its
/// bytes reads what lies after them in the title's memory. At no entry of
/// [`super::HostShader::slot_views`].
pub const BYTES_IN_HEAP: u32 = CONSTANTS_IN_HEAP;

/// The most bytes the view at [`heap_view_slot`] may show: a list's dword
/// names an offset in 28 bits of 16 bytes ([`CONSTANTS_IN_HEAP`]), and the
/// translation keeps the byte offset of every raw load below 2^31 - 64.
pub const CONSTANTS_REACH: u64 = 0x7fff_0000;

/// The view-heap slot of the raw view of the title memory the card reads
/// in place (the title's graphics heap), which a table's constants are
/// read through by offset ([`CONSTANTS_IN_HEAP`]): the first slot past the
/// null slot that ends the title's slots ([`view_title_limit`]), the same
/// in every shader translated under one limit. The host makes the view
/// there once and never again.
pub fn heap_view_slot() -> u32 {
    view_title_limit() + 1
}

/// Entries of the loop report's buffer ([`loop_report_slot`]), a power of
/// two; an entry is four dwords.
pub const LOOP_REPORT_ENTRIES: u32 = 1 << 16;

/// The view-heap slot of the loop report's buffer ([`super::loop_report`]):
/// the slot after [`heap_view_slot`], the same in every shader translated
/// under one limit. The host shows the buffer there, writable; where it
/// does not, the slot is null and the stores do nothing.
pub fn loop_report_slot() -> u32 {
    heap_view_slot() + 1
}

/// What the loop at console offset `offset` of program `hash` stores when a
/// lane of it is stopped by the iteration limit: the entry it stores to,
/// and the entry's dwords (the hash's halves, the offset, and the three
/// exclusive-ored with a mark, by which [`loop_report_read`] tells an entry
/// two programs wrote at once from a whole one).
pub fn loop_report_entry(hash: u64, offset: u32) -> (u32, [u32; 4]) {
    let (hi, lo) = ((hash >> 32) as u32, hash as u32);
    let entry = (lo ^ offset.wrapping_mul(0x9e37_79b1)) & (LOOP_REPORT_ENTRIES - 1);
    (entry, [hi, lo, offset, hi ^ lo ^ offset ^ LOOP_REPORT_MARK])
}

const LOOP_REPORT_MARK: u32 = 0x4c4f_4f50;

/// The program and loop offset of a loop report entry, if it is whole
/// ([`loop_report_entry`]).
pub fn loop_report_read(d: [u32; 4]) -> Option<(u64, u32)> {
    (d[3] == d[0] ^ d[1] ^ d[2] ^ LOOP_REPORT_MARK).then(|| (u64::from(d[0]) << 32 | u64::from(d[1]), d[2]))
}

/// Title memory by address (`resource::MEMORY`): console code reads and
/// writes through raw 40-bit addresses it takes from root constants,
/// descriptors and other memory (the ray-tracing structure builder and the
/// programs that walk its structures). The host keeps copies of the title
/// memory shaders use; a shader with such an access finds the copy by the
/// address:
///
/// - the root SRV `t<SLOT_MEMORY>` in [`ROOT_CBV_SPACE`] is a directory of
///   [`MEMORY_PAGES`] entries of two dwords, one per 64 KiB of title
///   address space: the number of the host copy holding that page (0: none
///   yet) and the page's byte offset in that copy;
/// - copy `n` is the raw buffer view at view-heap slot `base + n`, `base`
///   the user-data dword of kind [`USER_MEMORY_BASE`]; slot `base` itself
///   reads zeros and drops writes;
/// - the root UAV `u<SLOT_FAULTS>` takes the page numbers of accesses that
///   found no copy ([`MEMORY_FAULTS`] dwords, dword 0 a sink), which the
///   host reads afterwards to make those copies for the frames to come.
pub const SLOT_MEMORY: u8 = 254;
/// See [`SLOT_MEMORY`].
pub const SLOT_FAULTS: u8 = 253;
/// Entries of the [`SLOT_MEMORY`] directory: title addresses below 128 GiB.
pub const MEMORY_PAGES: u32 = 1 << 21;
/// Dwords of the [`SLOT_FAULTS`] buffer.
pub const MEMORY_FAULTS: u32 = 4096;
/// `RootType::Other` code of a user-data dword the host computes: the view
/// heap slot of the memory copies' views ([`SLOT_MEMORY`]).
pub const USER_MEMORY_BASE: u32 = 0x100;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address of the buffer view at dword `dword` of the
/// descriptor table of root parameter `slot`; [`USER_VIEW_ADDRESS`] + 1:
/// its bits from 32 up. (Console code reads the address out of a buffer
/// descriptor and uses it as a pointer.)
pub const USER_VIEW_ADDRESS: u32 = 0x101;
/// `RootType::Other` code of a user-data dword the host computes: the
/// bytes (0 to 15) by which the raw view the host binds for the root view
/// of root parameter `slot` begins before the title's address. A raw view
/// begins on 16 bytes of its host buffer; the console's root views begin
/// anywhere (the structure builder's counters sit at addresses ending in
/// 4 and c). The shader adds the dword to every byte offset through that
/// view. Asked for every root UAV, and for the root SRVs of programs with
/// a spilled user-data table.
pub const USER_VIEW_BIAS: u32 = 0x103;
/// `RootType::Other` code of a user-data dword the host sets: the number of
/// the first thread group in x. The console dispatches any number of groups
/// in one dimension; the host at most 65,535, so a larger dispatch runs in
/// parts, each with the groups before it here. Asked for by compute programs
/// that are told the x number alone (the one-dimensional ones).
pub const USER_GROUP_BASE: u32 = 0x104;
/// `RootType::Other` code of a user-data dword the host sets: the pixels of
/// a 2 x 2 quad the draw enables (the title's quad sample mask), bit
/// `(x & 1) | (y & 1) << 1` for the pixel at window position (x, y). Asked
/// for by the quad mask variant of a pixel program
/// (`super::translate_quad_masked`) and by the pixel stage a pipeline
/// without one gets in its variant (`super::quad_mask_ps`).
/// (`sites::USER_RTAS` takes 0x105 to 0x108.)
pub const USER_QUAD_MASK: u32 = 0x109;
/// `RootType::Other` code of a user-data dword the host sets to 0. On NVIDIA,
/// every other user-data read of a graphics stage adds it to its row
/// (`lower.rs` `user_at`, `user_zero_wanted`) so the driver cannot fold a
/// stale constant row in mesh/pixel pipelines (larpcity/larp #2811 / #433).
pub const USER_ZERO: u32 = 0x10a;
/// `RootType::Other` code of a user-data dword the host sets: for the table
/// constant view read as root constant buffer `b<n>` of [`TABLE_CBV_SPACE`]
/// (`Shader::table_cbv_handle`), bits `4n..4n + 4` are the rows of 16 bytes
/// by which the address the host binds begins before the view's. The host
/// binds a constant buffer on 256 bytes; a console constant view begins on
/// 16.
pub const USER_CBV_BIAS: u32 = 0x10b;
/// `RootType::Other` code of a user-data dword the host sets: for the raw
/// buffer promoted out of a table to `t<n>` of [`PROMOTED_TABLE_SRV_SPACE`]
/// (`LARP_PROMOTE_TABLE_SRVS`, registers `0..` before the other views), bits
/// `2n..2n + 2` are the bytes by which the host's raw view begins before the
/// console's view, over 4 (the slot's entry in [`SLOT_SHIFTS`]). vodka's
/// `USER_PROMOTED_SRV_SHIFTS` (0x10b there, taken here by [`USER_CBV_BIAS`];
/// raw table `t<n>` there at field `15 - n`). Port of skuza-oss/vodka v0.8.1
/// (da4549a), GPL-3.0.
pub const USER_PROMOTED_SRV_SHIFTS: u32 = 0x10c;
/// Register space of the table constant views a program reads as root
/// constant buffers (`LARP_TABLE_CBV`): `b<n>`, n in the order the program
/// first reads them ([`super::HostShader::table_cbvs`]).
pub const TABLE_CBV_SPACE: u32 = 2;
/// The end of the bytes a table constant view read as a root constant
/// buffer may be read to: its 64 KiB less the 15 rows its bias may add.
pub const TABLE_CBV_END: u32 = 65536 - 15 * 16;
/// Register space of the bindings promoted out of a stage's tables
/// (`LARP_PROMOTE_BINDINGS`, [`super::abi`]): views `t<n>`, UAVs `u<n>` and
/// samplers `s<n>`, each a root descriptor table of its own
/// ([`super::HostShader::promoted_table_srvs`], `promoted_table_uavs`,
/// `promoted_samplers`). The same number as [`TABLE_CBV_SPACE`], whose
/// registers are `b<n>`: no register is in both. Port of skuza-oss/vodka v0.8.1
/// (da4549a) `emit/shader.rs`, GPL-3.0.
pub const PROMOTED_TABLE_SRV_SPACE: u32 = 2;
/// vodka's first register of promoted root CBVs (`b<128 + n>` in
/// [`ROOT_CBV_SPACE`]) and of promoted root SRVs (`t<128 + n>`): kept for its
/// numbering, unused here (`LARP_PROMOTE_CBVS` and `LARP_PROMOTE_SRVS` read
/// both kinds as this tree's table constant views read as root constant
/// buffers, [`TABLE_CBV_SPACE`]: a root SRV reads without bounds checks).
pub const PROMOTED_CBV_BASE: u8 = 128;
/// See [`PROMOTED_CBV_BASE`].
pub const PROMOTED_SRV_BASE: u8 = 128;

/// `ShaderFlags` bits (metadata) and their `SFI0` feature bits.
pub(crate) mod flags {
    pub const RAW_BUFFERS: u64 = 1 << 4;
    pub const DOUBLES: u64 = 1 << 2;
    /// ForceEarlyDepthStencil (no `SFI0` bit).
    pub const EARLY_DEPTH: u64 = 1 << 3;
    pub const STENCIL_REF: u64 = 1 << 11;
    pub const TYPED_UAV_LOADS: u64 = 1 << 13;
    pub const WAVE_OPS: u64 = 1 << 19;
    pub const BARYCENTRICS: u64 = 1 << 22;
    /// Native 16-bit types (`half`, `i16`): DXIL requires both `NativeLowPrecision`
    /// (`1 << 23`) and `MinPrecision` (`1 << 5`) in `ShaderFlags`, and `0x40000` in `SFI0`.
    pub const NATIVE_16BIT_OPS: u64 = (1 << 23) | (1 << 5);
    pub const INT64: u64 = 1 << 20;
    pub const ATOMIC_TYPED64: u64 = 1 << 27;
    pub const ATOMIC_HEAP64: u64 = 1 << 32;
    /// Inline ray queries (`crate::emit::sites`).
    pub const RAYTRACING_TIER_1_1: u64 = 1 << 25;
    /// Rasterizer-ordered views (`Shader::ordered_views`).
    pub const ROVS: u64 = 1 << 18;
    pub const RESOURCE_HEAP: u64 = 1 << 30;
    pub const SAMPLER_HEAP: u64 = 1 << 31;
}

pub(crate) struct Types {
    pub void: Ty,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub handle: Ty,
    pub props: Ty,
    pub bind: Ty,
    pub cbuf_ret: Ty,
    pub res_ret: Ty,
}

/// Whether bit `n` of `cmp_samplers` is set (none from 64 on).
fn comparison(cmp_samplers: u64, n: u32) -> bool {
    cmp_samplers.checked_shr(n).unwrap_or(0) & 1 != 0
}

/// The rows a signature element may take: `PSV0` keeps a row, and a count
/// of rows (the last row plus one), in a byte, which from row 255 on would
/// wrap and name rows the program does not write.
const SIGNATURE_ROWS: u32 = 255;

/// The elements a signature may have: `PSV0` keeps their number in a byte.
const SIGNATURE_ELEMENTS: usize = 255;

/// What a mesh shader declares beyond its thread-group size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mesh {
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
}

/// Which outputs a mesh program's variant keeps (`super::translate_mesh_trimmed`,
/// `LARP_MESH_DEPTH_TRIM`): always what the rasterizer reads (position, clip and cull
/// distances, target and viewport index, shading rate, cull primitive), and of the others
/// those whose row is named here. The writes of the rest leave the program, with the code
/// that only they read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputKeep {
    /// Bit `r`: the per-vertex outputs of row `r` stay (rows a pixel program reads).
    pub rows: u32,
    /// The same for the per-primitive outputs.
    pub prim_rows: u32,
    /// The rows kept are numbered anew from 0, in their order, in each signature: only for
    /// a pipeline in which no later stage reads them by row.
    pub pack_rows: bool,
}

impl OutputKeep {
    /// What a pipeline without a pixel stage needs: nothing but what the rasterizer reads.
    pub const RASTERIZER: OutputKeep = OutputKeep { rows: 0, prim_rows: 0, pack_rows: true };

    fn keeps(&self, e: &SigElement, primitive: bool) -> bool {
        let rows = if primitive { self.prim_rows } else { self.rows };
        // Position, target and viewport index, clip and cull distance, shading rate, cull
        // primitive.
        matches!(e.kind, 3 | 4 | 5 | 6 | 7 | 29 | 30) || e.row.is_some_and(|r| r < 32 && rows >> r & 1 != 0)
    }
}

/// What a geometry shader declares: triangles in, triangle strips out on
/// stream 0, one instance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub max_vertices: u32,
}

/// The null slot every host view heap keeps at its end (0: no limit). Shaders translated while
/// it is set read that slot for any view index at or past it. A read past a heap's end is
/// undefined: a host that caps its heap (NVIDIA at 1 000 000 views; a retail game's heap is
/// larger) hung its GPU (GPU-based validation: "descriptor heap index out of bounds"), and AMD
/// RDNA3 took a page fault and removed the device.
static VIEW_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`VIEW_LIMIT`]: `null_slot` is the last slot of the host's view heap, kept null.
pub fn set_view_heap_limit(null_slot: u32) {
    VIEW_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`VIEW_LIMIT`]: the null slot shaders translated now clamp view indices to (0: none).
pub fn view_heap_limit() -> u32 {
    VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The end of the title's slots in the host's view heap, itself a null
/// slot (0: none). The host's own regions lie past it,
/// so an index a program computes into the heap (root type `ResourceHeap`)
/// is clamped to it; indices read from a table's list are not.
static TITLE_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`TITLE_LIMIT`].
pub fn set_view_title_limit(null_slot: u32) {
    TITLE_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`TITLE_LIMIT`].
pub fn view_title_limit() -> u32 {
    TITLE_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Shader {
    pub m: Module,
    pub t: Types,
    pub pixel: bool,
    /// The quad-masked variant of a pixel program (`super::translate_quad_masked`).
    pub quad_mask: bool,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    /// A mesh shader's per-primitive outputs.
    pub prims: Vec<SigElement>,
    /// A mesh shader (`threads` is its thread-group size).
    pub mesh: Option<Mesh>,
    /// A mesh shader's variant: the outputs that stay ([`OutputKeep`]). None: all, as ever.
    pub keep_outputs: Option<OutputKeep>,
    /// A mesh program being lowered as its vertex form (`LARP_MESHVS`,
    /// [`Shader::begin_vertex_form`]): [`Shader::op`] leaves markers for the lane, the group
    /// and the first-lane reads, and [`Shader::end_vertex_form`] ends it. False for every
    /// other shader, the mesh form of the same program included.
    pub vertex_form: bool,
    /// A vertex form's early exit ([`super::bitcode::twice::Passes::early`]).
    pub(super) count_exit: Option<V>,
    /// The copies of a vertex form's body get one instruction for each value they share
    /// after the clean-up (`LARP_MESHVS_HOIST`, [`super::bitcode::opt`] `hoist_shared`):
    /// set by [`Shader::end_vertex_form`] when the switch is on.
    pub hoist_copies: bool,
    /// A geometry shader (the rectangle stage, `rect.rs`); `pixel` is false.
    pub geometry: Option<Geometry>,
    /// Dwords of user data the shader reads (0: no user-data buffer).
    pub user_data: u32,
    /// Immediate samplers, bound as `s0..` in [`SAMPLER_SPACE`].
    pub samplers: u32,
    /// Bit n: immediate sampler n is a comparison sampler.
    pub cmp_samplers: u64,
    /// Root CBVs read, by root parameter index, with their handles.
    pub root_cbvs: Vec<(u8, V)>,
    /// Table constant views read as root constant buffers: (root parameter,
    /// dword in its table), the handle of `b<index>` in [`TABLE_CBV_SPACE`],
    /// and the end of the bytes read.
    pub table_cbvs: Vec<((u8, u32), V, u32)>,
    /// Root SRVs (raw buffers) read, likewise.
    pub root_srvs: Vec<(u8, V)>,
    /// Root UAVs (raw buffers) read or written, likewise.
    pub root_uavs: Vec<(u8, V)>,
    /// Views promoted out of their tables (`LARP_PROMOTE_BINDINGS`), `t<n>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`]: register, shape, component type, handle.
    pub table_srvs: Vec<(u8, u8, u8, V)>,
    /// Promoted table samplers, `s<n>` there: register, comparison, handle.
    pub table_samplers: Vec<(u8, bool, V)>,
    /// Promoted table UAVs, `u<n>` there: register, shape, component type,
    /// handle.
    pub table_uavs: Vec<(u8, u8, u8, V)>,
    pub flags: u64,
    /// Every UAV heap handle is rasterizer ordered (`by_hash::ORDERED_VIEWS`).
    pub ordered_views: bool,
    /// Every UAV globally coherent (`lower::coherent_views_enabled`, `LARP_COHERENT_VIEWS`).
    pub coherent_views: bool,
    /// A compute shader with this thread-group size.
    pub threads: Option<[u32; 3]>,
    /// The wave size a compute shader requires (`WaveSize`).
    pub wave_size: Option<u32>,
    /// Thread-group shared memory, in dwords.
    pub lds_dwords: u32,
    lds: Option<V>,
    main: V,
    pub entry: usize,
}

impl Shader {
    /// Tells [`super::bitcode::lanes`] what the lanes of this finished mesh module share
    /// ([`super::mesh_lane_class`], which alone asks): the module's class
    /// ([`Module::lane_levels`]), or what its declarations have that no vertex form can have.
    fn note_lanes(&self, mesh: Mesh, wave_bits: u32) {
        use super::bitcode::lanes::{self, LaneClass, MeshCounts};
        let found = self.m.lane_levels(wave_bits);
        let declared = if mesh.topology != 2 {
            Some("a topology other than triangles")
        } else if !self.prims.is_empty() {
            Some("per-primitive outputs")
        } else if !self.outputs.iter().any(|o| o.kind == 3) {
            Some("no SV_Position output")
        } else {
            None
        };
        let class = match (found.class, declared) {
            (LaneClass::No(why), _) | (_, Some(why)) => LaneClass::No(why),
            (class, None) => class,
        };
        let lane = |guarded: bool| {
            let own = |r: &&lanes::FirstRead| r.level == lanes::LaneLevel::Lane && (r.guarded || !guarded);
            found.reads.iter().filter(own).count() as u32
        };
        let counts = MeshCounts {
            max_vertices: mesh.max_vertices,
            max_primitives: mesh.max_primitives,
            threads: self.threads.map_or(0, |t| group_threads(t).unwrap_or(0)),
            wave: 1 << wave_bits,
            reads: found.reads.len() as u32,
            lane_reads: lane(false),
            guarded_reads: lane(true),
            loop_reads: found
                .reads
                .iter()
                .filter(|r| r.level == lanes::LaneLevel::Lane && !r.guarded && r.looped)
                .count() as u32,
        };
        lanes::found(class, counts);
    }

    /// Whether a compute shader's thread group is declared as one row (see
    /// [`Shader::host_threads`]).
    pub fn flat_group(&self) -> bool {
        match (self.threads, self.wave_size, self.mesh) {
            (Some(t), Some(wave), None) => {
                wave != 0 && t[0] % wave != 0 && group_threads(t).is_some_and(|n| n % wave == 0)
            }
            _ => false,
        }
    }

    /// The thread group the DXIL declares: the console's, except that a
    /// compute shader requiring a wave size its group's width is not a
    /// multiple of (8x4 threads in waves of 32) declares the same threads
    /// in one row, and takes each thread's place in the console's group
    /// from its flat index.
    ///
    /// Such a shader takes a host wave to hold a wave-aligned run of the
    /// group's flat thread indices (`Lower::thread_id`). D3D12 drivers form
    /// waves that way. Vulkan promises full subgroups only to a compute
    /// shader whose group width is a multiple of the subgroup size, and
    /// vkd3d-proton asks for them only then (`state.c`: `cs_workgroup_size[0]
    /// % subgroup_size_alignment`); otherwise the lanes of a wave are the
    /// driver's choice, two threads can take the same place in the group,
    /// and the title's ray-tracing programs, which keep a stack per thread
    /// in shared memory, never finish (seen
    /// under Proton on an NVIDIA GPU: the submission stood on
    /// the card until the title's watchdog ended the run).
    pub fn host_threads(&self) -> Option<[u32; 3]> {
        let t = self.threads?;
        Some(match group_threads(t) {
            Some(n) if self.flat_group() => [n, 1, 1],
            _ => t,
        })
    }

    pub fn new(pixel: bool) -> Self {
        let mut m = Module::default();
        m.set_pixel_stage(pixel);
        let void = m.void();
        let i1 = m.int(1);
        let i8 = m.int(8);
        let i32 = m.int(32);
        let f32 = m.float();
        let i8p = m.ptr(i8);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32, i32]);
        let bind = m.named_struct("dx.types.ResBind", vec![i32, i32, i32, i8]);
        let cbuf_ret = m.named_struct("dx.types.CBufRet.i32", vec![i32, i32, i32, i32]);
        let res_ret = m.named_struct("dx.types.ResRet.f32", vec![f32, f32, f32, f32, i32]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let main = m.function("main", main_ty, None, true);
        let entry = m.new_block();
        Shader {
            m,
            t: Types {
                void,
                i1,
                i32,
                f32,
                handle,
                props,
                bind,
                cbuf_ret,
                res_ret,
            },
            pixel,
            quad_mask: false,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh: None,
            keep_outputs: None,
            vertex_form: false,
            count_exit: None,
            hoist_copies: false,
            geometry: None,
            user_data: 0,
            samplers: 0,
            cmp_samplers: 0,
            root_cbvs: Vec::new(),
            table_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            table_srvs: Vec::new(),
            table_samplers: Vec::new(),
            table_uavs: Vec::new(),
            flags: 0,
            ordered_views: false,
            coherent_views: false,
            threads: None,
            wave_size: None,
            lds_dwords: 0,
            lds: None,
            main,
            entry,
        }
    }

    /// A compute shader written for waves of 64 lanes, rewritten for host waves of 32 whose
    /// threads each carry console lanes `n` and `n + 32` ([`super::bitcode`]'s lane pairs): it
    /// then requires waves of 32 and declares half the console's threads, in one row (a
    /// width that is a multiple of the wave size, so the host fills its waves). A group of
    /// several console waves gets one dword of group memory, from which its host waves take
    /// their console wave's number behind a group barrier of `mode` in the entry block.
    pub fn pair_lanes(&mut self, mode: u32) -> Result<(), &'static str> {
        let threads = self.threads.and_then(group_threads);
        let group = match (threads, self.wave_size, self.mesh) {
            (Some(g), Some(64), None) if g % 64 == 0 && self.lds_dwords == 0 && self.lds.is_none() => g,
            _ => return Err("lane pairs: not a compute program of whole 64-lane waves without group memory"),
        };
        let counter = if group > 64 {
            self.lds_dwords = 1;
            Some((self.lds(), 0, mode))
        } else {
            None
        };
        self.m.pair_lanes(counter)?;
        self.threads = Some([group / 2, 1, 1]);
        self.wave_size = Some(32);
        self.flags |= flags::WAVE_OPS;
        Ok(())
    }

    /// Whether the thread-group shared memory was asked for ([`Shader::lds`]).
    pub fn has_lds(&self) -> bool {
        self.lds.is_some()
    }

    /// Mesh: the vertices a primitive may name: the declared count, and no more than the
    /// lanes (lane n writes vertex n alone).
    pub fn written_vertices(&self) -> Option<u32> {
        self.mesh.map(|m| m.max_vertices.min(self.threads.map_or(u32::MAX, |t| t[0])))
    }

    /// The thread-group shared memory: `[lds_dwords x i32]` in address
    /// space 3.
    pub fn lds(&mut self) -> V {
        if let Some(g) = self.lds {
            return g;
        }
        let arr = self.m.array(self.lds_dwords, self.t.i32);
        let g = self.m.global("lds", arr, 3);
        self.lds = Some(g);
        g
    }

    /// Calls `dx.op.<name>` (class and overload) with `opcode` and `args`.
    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        // A buffer offset or element index stays below 2 GiB of bytes.
        // Offsets the title computes from data wrap to near 2^32 (a record
        // before the first, `(x - 1) * stride`); the console reads zeros
        // there and so does a host that bounds the access, but NVIDIA's
        // card under vkd3d-proton adds such an offset to the buffer's
        // address without bounding it: an MMU fault on memory that is no
        // buffer's, a submission that never ends, and the title's watchdog
        // (its breadcrumbs named a different program every run; the base
        // project's pull requests 526 and 542 measured the same on an RTX
        // 5090). Clamped, the access is still past every host buffer, which
        // is bounded as before.
        let bounded: Vec<V>;
        let args = match opcode {
            // rawBufferLoad, rawBufferStore: bytes. bufferLoad, bufferStore:
            // elements of at most 16 bytes. atomicCompareExchange, atomicBinOp:
            // the first coordinate.
            139 | 140 | 68 | 69 | 79 | 78 => {
                let at = if opcode == 78 { 2 } else { 1 };
                let most = if matches!(opcode, 68 | 69) { 0x07ff_ffff } else { 0x7fff_ffc0 };
                let i32t = self.t.i32;
                if args.len() > at
                    && self.m.type_of(args[at]) == i32t
                    && !self.m.int_value(args[at]).is_some_and(|v| (v as u32) <= most)
                {
                    let last = self.m.i32(most);
                    let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[args[at], last]);
                    let mut all = args.to_vec();
                    all[at] = v;
                    bounded = all;
                    &bounded[..]
                } else {
                    args
                }
            }
            _ => args,
        };
        if self.vertex_form
            && let Some(v) = self.vertex_form_op(block, opcode, args)
        {
            return v;
        }
        let f = self.m.dx_op(name, attr, ret, self.t.i32, args);
        let mut all = Vec::with_capacity(args.len() + 1);
        all.push(self.m.i32(opcode));
        all.extend_from_slice(args);
        self.m.call(block, f, all)
    }

    /// The handle of the user-data constant buffer, made in the entry block.
    pub fn user_data_handle(&mut self) -> V {
        let bind = [
            self.m.i32(0),
            self.m.i32(0),
            self.m.i32(USER_DATA_SPACE),
            self.m.i8(2), // CBV
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let block = self.entry;
        let (i, f) = (self.m.i32(0), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        // The size is known in `try_finish`, which fixes this placeholder.
        self.annotate(block, h, 13, u32::MAX)
    }

    /// The handle of the root CBV of root parameter `slot`, made in the
    /// entry block.
    pub fn root_cbv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_cbvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.root_cbvs.push((slot, h));
        h
    }

    /// The register and handle of the root constant buffer the table
    /// constant view at `place` (root parameter, dword in its table) is
    /// read through, made in the entry block, its end of bytes read taken
    /// up to `end`; None for a new place past `most` of them.
    pub fn table_cbv_handle(&mut self, place: (u8, u32), end: u32, most: usize) -> Option<(u32, V)> {
        if let Some(n) = self.table_cbvs.iter().position(|r| r.0 == place) {
            let r = &mut self.table_cbvs[n];
            r.2 = r.2.max(end);
            return Some((n as u32, r.1));
        }
        if self.table_cbvs.len() >= most {
            return None;
        }
        let n = self.table_cbvs.len() as u32;
        let r = self.m.i32(n);
        let bind = [r, r, self.m.i32(TABLE_CBV_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.table_cbvs.push((place, h, end));
        Some((n, h))
    }

    /// The handle of the root SRV (a raw buffer) of root parameter `slot`.
    pub fn root_srv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_srvs.push((slot, h));
        h
    }

    /// The handle of the host ray-tracing structure `t<slot>` in [`ROOT_CBV_SPACE`]
    /// (`crate::emit::sites::SLOT_RTAS`), made in the entry block.
    pub fn rtas_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        // (shape 16: a ray-tracing structure)
        let h = self.annotate(block, h, 16, 0);
        self.flags |= flags::RAW_BUFFERS | flags::RAYTRACING_TIER_1_1;
        self.root_srvs.push((slot, h));
        h
    }

    /// The handle of the root UAV (a raw buffer) of root parameter `slot`:
    /// `u<slot>` in [`ROOT_CBV_SPACE`].
    pub fn root_uav_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_uavs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_uavs.push((slot, h));
        h
    }

    /// The handle of the view promoted to `t<reg>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`] (a root descriptor table of its own),
    /// annotated with `props` (a texture's or typed buffer's), made in the
    /// entry block. Port of skuza-oss/vodka v0.8.1 `Shader::table_srv_handle`,
    /// GPL-3.0.
    pub fn table_srv_handle(&mut self, reg: u8, props: (u32, u32)) -> V {
        let shape = (props.0 & 0xFF) as u8;
        let comp_type = (props.1 & 0xFF) as u8;
        if let Some(&(.., h)) = self.table_srvs.iter().find(|r| r.0 == reg && r.1 == shape && r.2 == comp_type) {
            return h;
        }
        let h = self.table_binding(reg, 0);
        let h = self.annotate(self.entry, h, props.0, props.1);
        if shape == 11 {
            self.flags |= flags::RAW_BUFFERS;
        }
        self.table_srvs.push((reg, shape, comp_type, h));
        h
    }

    /// The handle of the promoted table sampler `s<reg>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`], a comparison sampler with `cmp`.
    pub fn table_sampler_handle(&mut self, reg: u8, cmp: bool) -> V {
        if let Some(&(.., h)) = self.table_samplers.iter().find(|r| r.0 == reg && r.1 == cmp) {
            return h;
        }
        let h = self.table_binding(reg, 3);
        let h = self.annotate(self.entry, h, 14 | if cmp { 0x8000 } else { 0 }, 0);
        self.table_samplers.push((reg, cmp, h));
        h
    }

    /// The handle of the promoted table UAV `u<reg>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`], annotated with `props` (the UAV bit
    /// set).
    pub fn table_uav_handle(&mut self, reg: u8, props: (u32, u32)) -> V {
        let shape = (props.0 & 0xFF) as u8;
        let comp_type = (props.1 & 0xFF) as u8;
        if let Some(&(.., h)) = self.table_uavs.iter().find(|r| r.0 == reg && r.1 == shape && r.2 == comp_type) {
            return h;
        }
        let h = self.table_binding(reg, 1);
        let h = self.annotate(self.entry, h, props.0 | 0x1000, props.1);
        self.table_uavs.push((reg, shape, comp_type, h));
        h
    }

    /// `createHandleFromBinding` of register `reg` of `class` (0 SRV, 1 UAV,
    /// 3 sampler) in [`PROMOTED_TABLE_SRV_SPACE`], in the entry block.
    fn table_binding(&mut self, reg: u8, class: u8) -> V {
        let r = self.m.i32(u32::from(reg));
        let bind = [r, r, self.m.i32(PROMOTED_TABLE_SRV_SPACE), self.m.i8(class)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        self.op(block, "createHandleFromBinding", Attr::ReadNone, self.t.handle, 217, &[bind, r, f])
    }

    /// The handle of immediate sampler `n` (a comparison sampler when its
    /// bit in `cmp_samplers` is set).
    pub fn sampler_handle(&mut self, block: usize, n: u32) -> V {
        let bind = [
            self.m.i32(n),
            self.m.i32(n),
            self.m.i32(SAMPLER_SPACE),
            self.m.i8(3), // sampler
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let (i, f) = (self.m.i32(n), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        let cmp = if comparison(self.cmp_samplers, n) {
            0x8000
        } else {
            0
        };
        self.annotate(block, h, 14 | cmp, 0)
    }

    /// The undefined pointer to the HLSL class a promoted texture or typed
    /// buffer view of `shape` is declared with (`RW` for a UAV), of four
    /// unsigned integers for component type 5 and four floats otherwise; and
    /// the component type its metadata names. As the HLSL compiler declares
    /// them (vodka's `try_finish`).
    fn typed_view_type(&mut self, shape: u8, comp_type: u8, uav: bool) -> (V, u32) {
        let uint = comp_type == 5;
        let elem = if uint { self.t.i32 } else { self.t.f32 };
        let vec4 = self.m.vector(4, elem);
        let class = match shape {
            1 => "Texture1D",
            2 => "Texture2D",
            4 => "Texture3D",
            5 => "TextureCube",
            6 => "Texture1DArray",
            7 => "Texture2DArray",
            9 => "TextureCubeArray",
            _ => "Buffer",
        };
        let name = format!(
            "class.{}{class}<vector<{}, 4> >",
            if uav { "RW" } else { "" },
            if uint { "uint" } else { "float" }
        );
        let ty = self.m.named_struct(&name, vec![vec4]);
        let p = self.m.ptr(ty);
        (self.m.undef(p), if uint { 5 } else { 9 })
    }

    pub fn annotate(&mut self, block: usize, h: V, props0: u32, props1: u32) -> V {
        let p = [self.m.i32(props0), self.m.i32(props1)];
        let p = self.m.aggregate(self.t.props, &p);
        self.op(
            block,
            "annotateHandle",
            Attr::ReadNone,
            self.t.handle,
            216,
            &[h, p],
        )
    }

    /// A descriptor heap handle, annotated with `props`; `nonuniform` when
    /// the index may differ between lanes (`NonUniformResourceIndex`).
    pub fn heap_handle(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
    ) -> V {
        // `LARP_HEAP_NONUNIFORM` (off by default): chosen programs' handles take a non-uniform
        // index whatever its kind.
        let nonuniform = super::nonuniform::for_index(index, nonuniform);
        // On AMD hosts (`LARP_HEAP_FIRST_LANE`) a pixel program's uniform index that is not a
        // constant is read from the first lane before the clamp below: amdxc64 could otherwise
        // make an address outside the view heap of it and lose the device (larp #151, #636).
        // Port of vodka ad61e45 (from larp-amd 5d7f95f), GPL-3.0.
        let index = if self.pixel
            && !nonuniform
            && !matches!(index, V::Const(_))
            && !super::lower::in_lane_pairs()
            && super::lower::heap_first_lane_enabled()
        {
            self.flags |= flags::WAVE_OPS;
            let i32t = self.t.i32;
            self.op(block, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[index])
        } else {
            index
        };
        // a view index past the host heap (`set_view_heap_limit`) reads its null slot instead
        let limit = VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
        // (as `dx.op.binary` UMin: a compare and select emitted here made the bitcode invalid)
        let index = if !sampler && limit != 0 {
            let null = self.m.i32(limit);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, null]);
            v
        } else if sampler {
            // A sampler heap has at most 2,048 samplers on any host: an
            // index past that (a number read from memory the host has not
            // got yet) stays inside the largest heap there is.
            // shortcut: not the bound heap's own count, which a title
            // heap smaller than 2,048 would need.
            let last = self.m.i32(2047);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
            v
        } else {
            index
        };
        self.flags |= if sampler {
            flags::SAMPLER_HEAP
        } else {
            flags::RESOURCE_HEAP
        };
        let (s, n) = (self.m.bool(sampler), self.m.bool(nonuniform));
        let h = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[index, s, n],
        );
        // a UAV (bit 12) of a program of ordered views: rasterizer ordered (bit 13)
        let props0 = if self.ordered_views && props.0 & 0x1000 != 0 {
            self.flags |= flags::ROVS;
            props.0 | 0x2000
        } else {
            props.0
        };
        // (`LARP_COHERENT_VIEWS`, bit 14: globally coherent)
        let props0 = if self.coherent_views && props0 & 0x1000 != 0 { props0 | 0x4000 } else { props0 };
        self.annotate(block, h, props0, props.1)
    }

    /// Stores, in `block`, the loop report's entry of the loop at console
    /// offset `offset` of program `hash` ([`loop_report_entry`]) through the
    /// view at [`loop_report_slot`]. Every lane that gets here stores the
    /// same dwords.
    pub fn report_loop(&mut self, block: usize, hash: u64, offset: u32) {
        let (entry, d) = loop_report_entry(hash, offset);
        let slot = self.m.i32(loop_report_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let h = self.op(block, "createHandleFromHeap", Attr::ReadNone, self.t.handle, 218, &[slot, s, n]);
        // (a raw buffer, writable)
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        let at = self.m.i32(entry * 16);
        let undef = self.m.undef(self.t.i32);
        let [d0, d1, d2, d3] = d.map(|x| self.m.i32(x));
        let (all, align) = (self.m.i8(15), self.m.i32(4));
        let void = self.t.void;
        self.op(block, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[h, at, undef, d0, d1, d2, d3, all, align]);
    }

    /// Kills the pixel in `block` when its bit of `mask` (a [`USER_QUAD_MASK`]
    /// dword) is clear: bit `(x & 1) | (y & 1) << 1` of its window position,
    /// read from input element `position` (`SV_Position`, the pixel's
    /// centre). A killed pixel goes on as a helper of its quad: it writes no
    /// target, no depth or stencil and stores nothing.
    pub fn kill_by_quad_mask(&mut self, block: usize, position: usize, mask: V) {
        use super::bitcode::{Bin, Cast, pred};
        self.inputs[position].usage |= 0b11;
        let one = self.m.i32(1);
        let parity = |s: &mut Self, col: u8| {
            let args = [s.m.i32(position as u32), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
            let f = s.op(block, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
            let i = s.m.cast(block, Cast::FpToUi, f, s.t.i32);
            s.m.bin(block, Bin::And, i, one)
        };
        let x = parity(self, 0);
        let y = parity(self, 1);
        let y = self.m.bin(block, Bin::Shl, y, one);
        let bit = self.m.bin(block, Bin::Or, x, y);
        let shifted = self.m.bin(block, Bin::LShr, mask, bit);
        let keep = self.m.bin(block, Bin::And, shifted, one);
        let zero = self.m.i32(0);
        let kill = self.m.cmp(block, pred::EQ, keep, zero);
        self.op(block, "discard", Attr::NoUnwind, self.t.void, 82, &[kill]);
    }

    /// The finished container, or why the program cannot be one: what the
    /// console's container gave that a host container cannot declare, or a
    /// module [`Module::write`] refuses. Checked before anything is made, so a
    /// program none of that applies to is finished as before. Refused:
    /// - user data or a mesh program's group memory of 4 GiB or more (their
    ///   byte counts overflowed);
    /// - a signature element of eight channels (or one starting past the
    ///   eighth): its channel mask overflowed a byte. Exactly those: an
    ///   element past its row's fourth channel (masks such as 0x1F, 0x30 or
    ///   0xF0, which no valid DXBC signature has) is finished as before;
    /// - a signature row of 255 or more, or more than 255 elements in one
    ///   signature: `PSV0` keeps rows, row counts and element counts in
    ///   bytes, which would wrap (and row counts past 2^30 overflowed, and
    ///   the view-id tables grow as their square). No valid DXBC signature
    ///   has a register past 31.
    pub fn try_finish(mut self) -> Result<Vec<u8>, &'static str> {
        let ud_size = self
            .user_data
            .checked_mul(4)
            .and_then(|n| n.checked_next_multiple_of(16))
            .ok_or("user data too large to declare")?;
        let mesh_shared = match self.mesh {
            Some(_) => Some(
                self.lds_dwords
                    .checked_mul(4)
                    .ok_or("a mesh program's group memory too large to declare")?,
            ),
            None => None,
        };
        for e in self.inputs.iter().chain(&self.outputs).chain(&self.prims) {
            if e.cols > 7 || e.col > 7 {
                return Err("a signature element of eight channels");
            }
            if e.row.is_some_and(|r| r >= SIGNATURE_ROWS) {
                return Err("a signature row past those PSV0 can name");
            }
        }
        if [&self.inputs, &self.outputs, &self.prims]
            .iter()
            .any(|els| els.len() > SIGNATURE_ELEMENTS)
        {
            return Err("more signature elements than PSV0 can count");
        }
        self.fix_user_data_size(ud_size);
        // With `LARP_LOOP_ONE_EXIT=1`, a loop stopped by its iteration
        // limit leaves through its own exit (a pixel shader's lane discards
        // instead, as without it), so the lanes meet after the loop.
        if !self.pixel && super::loop_one_exit() {
            self.m.one_loop_exit();
        }
        // The clean-up, before anything is declared about the code: a
        // feature whose last use it removed must not be declared (the
        // validator compares the flags with what the code uses).
        // Phase 4's passes (`emit::phase4`, each off unless its switch is
        // set) add no feature use.
        let passes = super::shader_opt() & super::bitcode::opt::MODULE;
        let mut extra = super::phase4::Phase4::of(super::by_hash::current_hash()).extra(passes);
        // The vodka ports `LARP_SHADER_OPT` names by vodka's bits (none by default).
        extra.passes |= super::bitcode::opt::ports_with(passes, super::shader_opt_ports());
        // The program's clean-up profile (`LARP_SHADER_PROFILES`, none by default).
        let passes = super::by_hash::profiled(passes, &mut extra);
        let cleaned = passes != 0 || extra.passes != 0;
        if cleaned {
            self.m.optimise(passes, &extra);
            // `LARP_MESHVS_HOIST`: what the vertex form's copies share, computed once, and the
            // clean-up again. (A second round found nothing more in the nine heaviest class B
            // programs, 12-17.)
            let full = super::bitcode::opt::DEAD | super::bitcode::opt::FOLD | super::bitcode::opt::REUSE;
            if self.hoist_copies && passes & full == full {
                let t = std::time::Instant::now();
                let done = self.m.hoist_shared();
                let hoisted = t.elapsed();
                if done.merged != 0 {
                    self.m.optimise(passes, &extra);
                }
                // (`LARP_MESHVS_HOIST_TRACE=1`: what it did and its times, to stderr; the
                // output does not depend on it)
                if std::env::var_os("LARP_MESHVS_HOIST_TRACE").is_some() {
                    eprintln!(
                        "meshvs hoist: merged {} moved {} in {:.1} ms, clean-up {:.1} ms",
                        done.merged,
                        done.moved,
                        hoisted.as_secs_f64() * 1e3,
                        (t.elapsed() - hoisted).as_secs_f64() * 1e3
                    );
                }
            }
            // The vertex form's copies (`LARP_MESHVS_TRIM`): tests of the primitive count the
            // early exit settled, and loops left with nothing but their counting; then what
            // only they read and the branches around them.
            if super::vertex_form::trim() {
                loop {
                    let mut changed = self.count_exit.is_some_and(|past| self.m.settle_known_count(past));
                    changed |= self.m.drop_empty_loops() != 0;
                    if !changed {
                        break;
                    }
                    self.m.optimise(passes, &super::bitcode::opt::Extra::default());
                }
            }
            // vodka's lighting gates (`LARP_SHADER_OPT` bit 32768), in a compute program.
            if extra.passes & super::bitcode::opt::LIGHT_GATES != 0
                && self.threads.is_some()
                && self.mesh.is_none()
                && !self.pixel
            {
                self.m.guard_material_work();
            }
            // vodka's pixel gates on wave-uniform conditions (`LARP_PIXEL_WAVE_SKIP`).
            if self.pixel && super::bitcode::opt::pixel_wave_skip_enabled() {
                self.m.guard_pixel_material_work();
            }
            // vodka's wave-uniform folds (`LARP_WAVE_UNIFORM_OPT`), over the final code.
            if super::bitcode::opt::wave_uniform_opt_enabled()
                && self.m.fold_uniform_wave_reads(self.pixel, crate::emit::lower::host_nvidia())
            {
                self.m.clean_after_fold();
            }
            if super::stats_on() {
                super::note_stats(self.m.stats());
            }
        }
        // A mesh program's variant (`keep_outputs`; none without its switch): after the
        // clean-up, which then is the full program's, and before the features are told.
        let trimmed = self.trim_outputs()?;
        if cleaned || trimmed {
            let used = self.m.usage();
            for (flag, used) in [
                (flags::WAVE_OPS, used.wave_ops),
                (flags::INT64, used.int64),
                (flags::NATIVE_16BIT_OPS, used.native_16bit),
                (flags::TYPED_UAV_LOADS, used.typed_uav_loads),
                (flags::RESOURCE_HEAP, used.heap_views),
                (flags::SAMPLER_HEAP, used.heap_samplers),
                (flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64, used.atomic64),
            ] {
                if !used {
                    self.flags &= !flag;
                }
            }
            // (a vodka port's wave operations: the lighting gates' votes in a program that had none)
            if extra.passes & super::bitcode::opt::PORTS != 0 && used.wave_ops {
                self.flags |= flags::WAVE_OPS;
            }
            // `LARP_EARLY_DEPTH_RECOVER` (off by default): a pixel program the clean-up left
            // with no discard, store to a view or depth export takes its tests first.
            if super::bitcode::opt::early_depth_recover_enabled() && self.can_recover_early_depth() {
                self.flags |= flags::EARLY_DEPTH;
            }
        }
        let mut resources = None;
        let mut bindings = Vec::new();
        let i32c = |s: &mut Self, v: u32| {
            let c = s.m.i32(v);
            s.m.md_value(c)
        };
        if self.user_data > 0
            || self.samplers > 0
            || !self.root_cbvs.is_empty()
            || !self.table_cbvs.is_empty()
            || !self.root_srvs.is_empty()
            || !self.root_uavs.is_empty()
            || !self.table_srvs.is_empty()
            || !self.table_samplers.is_empty()
            || !self.table_uavs.is_empty()
        {
            let empty = self.m.md_str("");
            let mut cbvs = None;
            let mut cbv_list = Vec::new();
            if self.user_data > 0 {
                let arr = self.m.array(self.user_data.next_multiple_of(4), self.t.i32);
                let ty = self.m.named_struct("UserData", vec![arr]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let ops = vec![
                    Some(i32c(&mut self, 0)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, USER_DATA_SPACE)),
                    Some(i32c(&mut self, 0)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, ud_size)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: USER_DATA_SPACE,
                    register: 0,
                    dxil_kind: 13,
                });
            }
            let blob = self.m.array(16384, self.t.i32);
            let ty = self.m.named_struct("RootCbv", vec![blob]);
            let p = self.m.ptr(ty);
            let u = self.m.undef(p);
            for (slot, _) in self.root_cbvs.clone() {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, ROOT_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: ROOT_CBV_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            for n in 0..self.table_cbvs.len() as u32 {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, TABLE_CBV_SPACE)),
                    Some(i32c(&mut self, n)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: TABLE_CBV_SPACE,
                    register: n,
                    dxil_kind: 13,
                });
            }
            if !cbv_list.is_empty() {
                cbvs = Some(self.m.md_node(cbv_list));
            }
            let mut srvs = None;
            if !self.root_srvs.is_empty() || !self.table_srvs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_srvs.clone().into_iter().enumerate() {
                    // A host ray-tracing structure (`crate::emit::sites`): shape 16, its element
                    // type (tag 0) i32 (4), as the HLSL compiler declares one.
                    let rtas = super::sites::is_rtas_slot(slot);
                    let (u, shape, extra) = if rtas {
                        let ty = self.m.named_struct("struct.RaytracingAccelerationStructure", vec![self.t.i32]);
                        let p = self.m.ptr(ty);
                        let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, 4))];
                        (self.m.undef(p), 16, Some(self.m.md_node(extra)))
                    } else {
                        (u, 11, None)
                    };
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, shape)),
                        Some(i32c(&mut self, 0)),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 4,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: shape,
                    });
                }
                // The promoted views (after the root SRVs: their ids are
                // the list's next).
                for (reg, shape, comp_type, _) in self.table_srvs.clone() {
                    let id = list.len() as u32;
                    // (a raw buffer, `LARP_PROMOTE_TABLE_SRVS`: no element type, as a root SRV)
                    let (v, extra) = if shape == 11 {
                        (u, None)
                    } else {
                        let (v, extra) = self.typed_view_type(shape, comp_type, false);
                        let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, extra))];
                        (v, Some(self.m.md_node(extra)))
                    };
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(v)),
                        Some(empty),
                        Some(i32c(&mut self, PROMOTED_TABLE_SRV_SPACE)),
                        Some(i32c(&mut self, u32::from(reg))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(shape))),
                        Some(i32c(&mut self, 0)),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        // (PSV0's raw SRV for a raw buffer, else a typed one)
                        kind: if shape == 11 { 4 } else { 3 },
                        space: PROMOTED_TABLE_SRV_SPACE,
                        register: u32::from(reg),
                        dxil_kind: u32::from(shape),
                    });
                }
                srvs = Some(self.m.md_node(list));
            }
            let mut uavs = None;
            if !self.root_uavs.is_empty() || !self.table_uavs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let no = self.m.bool(false);
                let no = self.m.md_value(no);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_uavs.clone().into_iter().enumerate() {
                    // Id, variable, name, space, lower bound, range size,
                    // shape (11: raw buffer), globally coherent, counter,
                    // rasterizer ordered, no extra properties.
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 11)),
                        Some(no),
                        Some(no),
                        Some(no),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 7,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: 11,
                    });
                }
                // The promoted UAVs (after the root UAVs).
                for (reg, shape, comp_type, _) in self.table_uavs.clone() {
                    let id = list.len() as u32;
                    let (u, extra) = self.typed_view_type(shape, comp_type, true);
                    let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, extra))];
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, PROMOTED_TABLE_SRV_SPACE)),
                        Some(i32c(&mut self, u32::from(reg))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(shape))),
                        Some(no),
                        Some(no),
                        Some(no),
                        Some(self.m.md_node(extra)),
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 6,
                        space: PROMOTED_TABLE_SRV_SPACE,
                        register: u32::from(reg),
                        dxil_kind: u32::from(shape),
                    });
                }
                uavs = Some(self.m.md_node(list));
            }
            let mut samplers = None;
            if self.samplers > 0 || !self.table_samplers.is_empty() {
                let ty = self.m.named_struct("struct.SamplerState", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for n in 0..self.samplers {
                    let kind = u32::from(comparison(self.cmp_samplers, n));
                    let ops = vec![
                        Some(i32c(&mut self, n)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, SAMPLER_SPACE)),
                        Some(i32c(&mut self, n)),
                        Some(i32c(&mut self, 1)),
                        // Sampler kind: 1 comparison.
                        Some(i32c(&mut self, kind)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: SAMPLER_SPACE,
                        register: n,
                        dxil_kind: 14,
                    });
                }
                // The promoted table samplers, a register once (a register
                // is one kind of sampler: the lowering promotes none used
                // both ways).
                let mut declared: Vec<u8> = Vec::new();
                for (reg, cmp, _) in self.table_samplers.clone() {
                    if declared.contains(&reg) {
                        continue;
                    }
                    declared.push(reg);
                    let id = list.len() as u32;
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, PROMOTED_TABLE_SRV_SPACE)),
                        Some(i32c(&mut self, u32::from(reg))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(cmp))),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: PROMOTED_TABLE_SRV_SPACE,
                        register: u32::from(reg),
                        dxil_kind: 14,
                    });
                }
                samplers = Some(self.m.md_node(list));
            }
            resources = Some(self.m.md_node(vec![srvs, uavs, cbvs, samplers]));
            // PSV0 lists them as the module does: CBVs, samplers, SRVs, UAVs.
            bindings.sort_by_key(|b| match b.kind {
                2 => 0,
                1 => 1,
                6 | 7 => 3,
                _ => 2,
            });
        }
        if let Some(r) = resources {
            self.m.named_md("dx.resources", vec![r]);
        }

        let graphics = self.threads.is_none() || self.mesh.is_some();
        let mut view_id_deps: Option<Vec<u128>> = None;
        if graphics {
            // every output is declared to depend on every input, unless `LARP_EXACT_VIEW_ID`
            // finds the exact sets (a vertex or pixel program). Drivers read this state.
            let scalars = |els: &[SigElement]| {
                els.iter()
                    .filter_map(|e| e.row.map(|r| r * 4 + u32::from(e.col + e.cols)))
                    .max()
                    .unwrap_or(0)
            };
            let (ni, no) = (scalars(&self.inputs), scalars(&self.outputs));
            if self.mesh.is_none() && self.geometry.is_none() {
                view_id_deps = self.m.view_id_deps(&self.inputs, &self.outputs, ni, no);
            }
            let mut view = vec![ni, no];
            // Mesh shaders have no inputs: then the primitive outputs' count.
            if self.mesh.is_some() {
                view.push(scalars(&self.prims));
            }
            for i in 0..ni {
                for k in 0..no.div_ceil(32) {
                    let word = match view_id_deps.as_deref() {
                        Some(deps) => ((deps[i as usize] >> (32 * k)) & u128::from(u32::MAX)) as u32,
                        None => {
                            let bits = (no - 32 * k).min(32);
                            if bits == 32 { u32::MAX } else { (1 << bits) - 1 }
                        }
                    };
                    view.push(word);
                }
            }
            // A geometry shader lists four streams: the other three have
            // no outputs.
            if self.geometry.is_some() {
                view.extend([0, 0, 0]);
            }
            let arr = self.m.array(view.len() as u32, self.t.i32);
            let elems: Vec<V> = view.iter().map(|&v| self.m.i32(v)).collect();
            let arr = self.m.aggregate(arr, &elems);
            let arr = self.m.md_value(arr);
            let view_node = self.m.md_node(vec![Some(arr)]);
            self.m.named_md("dx.viewIdState", vec![view_node]);
        }

        let sigs = if graphics {
            let ins = self.signature_md(self.inputs.clone());
            let outs = self.signature_md(self.outputs.clone());
            let prims = self.signature_md(self.prims.clone());
            Some(self.m.md_node(vec![ins, outs, prims]))
        } else {
            None
        };
        // A pixel shader with an SV_StencilRef output (as DXC collects it).
        if self.pixel && self.outputs.iter().any(|o| o.kind == 20) {
            self.flags |= flags::STENCIL_REF;
        }
        // Entry properties: shader flags (tag 0), geometry state (1),
        // thread-group size (4), wave size (11).
        let mut props = Vec::new();
        if self.flags != 0 {
            props.push(i32c(&mut self, 0));
            let i64t = self.m.int(64);
            let f = self.m.int_const(i64t, self.flags as i64);
            props.push(self.m.md_value(f));
        }
        if let Some(g) = self.geometry {
            // Input primitive (3: triangles), maximum vertices, stream
            // mask, output topology (5: triangle strips), instances.
            props.push(i32c(&mut self, 1));
            let state = [3, g.max_vertices, 1, 5, 1].map(|n| Some(i32c(&mut self, n)));
            props.push(self.m.md_node(state.to_vec()));
        }
        if let Some(threads) = self.host_threads() {
            let t = threads.map(|n| Some(i32c(&mut self, n)));
            let t = self.m.md_node(t.to_vec());
            match self.mesh {
                // Mesh state (tag 9): threads, maximum vertices and
                // primitives, topology, payload bytes.
                Some(mesh) => {
                    props.push(i32c(&mut self, 9));
                    let state = [
                        mesh.max_vertices,
                        mesh.max_primitives,
                        mesh.topology.into(),
                        0,
                    ]
                    .map(|n| Some(i32c(&mut self, n)));
                    let mut node = vec![Some(t)];
                    node.extend(state);
                    props.push(self.m.md_node(node));
                }
                None => {
                    props.push(i32c(&mut self, 4));
                    props.push(t);
                }
            }
        }
        if let Some(n) = self.wave_size {
            props.push(i32c(&mut self, 11));
            let n = Some(i32c(&mut self, n));
            props.push(self.m.md_node(vec![n]));
        }
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.m.md_str("main");
        let entry = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, resources, props]);

        let ident = self.m.md_str("larp");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let one = i32c(&mut self, 1);
        let six = i32c(&mut self, 6);
        let version = self.m.md_node(vec![Some(one), Some(six)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        // Program kinds: 0 pixel, 1 vertex, 2 geometry, 5 compute, 13 mesh.
        let (name, kind) = match (self.threads, self.pixel) {
            _ if self.mesh.is_some() => ("ms", 13u32),
            _ if self.geometry.is_some() => ("gs", 2),
            (Some(_), _) => ("cs", 5u32),
            (None, true) => ("ps", 0),
            (None, false) => ("vs", 1),
        };
        let name = self.m.md_str(name);
        let sm = self.m.md_node(vec![Some(name), Some(six), Some(six)]);
        self.m.named_md("dx.shaderModel", vec![sm]);
        self.m.named_md("dx.entryPoints", vec![entry]);

        // dxil-spirv's structurizer (vkd3d-proton v3.1-83 and later) takes
        // the module as the lowering made it, once every loop has one latch.
        // (`LARP_JOIN_EDGES=1`: empty join edges bypassed first)
        if Module::join_edges_enabled() {
            self.m.skip_empty_edges();
        }
        self.m.single_latches();
        // `LARP_SHADER_FAST_FLAGS`, for a listed program: on the module as it is written.
        if super::by_hash::current_lowering().fast_flags {
            self.mark_fast();
        } else if super::lower::port_fast_fp() {
            // (vodka's FAST_FP: the same flags on every program, not logged)
            let colours = self.colour_outputs();
            self.m.mark_fast(&colours);
        }
        // Count mode of `LARP_MESHVS` ([`super::mesh_lane_class`]): what the lanes of this mesh
        // module share. Asked for by that function alone; the module is not changed.
        if let Some(wave_bits) = super::bitcode::lanes::wanted()
            && let Some(mesh) = self.mesh
        {
            self.note_lanes(mesh, wave_bits);
        }
        super::bitcode::lanes::note_loops(&self.m, kind);
        let bitcode = self.m.write()?;
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((kind << 16 | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend(&bitcode);

        let mut features = 0u64;
        if self.flags & flags::DOUBLES != 0 {
            features |= 0x1;
        }
        if self.flags & flags::STENCIL_REF != 0 {
            features |= 0x200;
        }
        if self.flags & flags::TYPED_UAV_LOADS != 0 {
            features |= 0x800;
        }
        if self.flags & flags::ROVS != 0 {
            features |= 0x1000;
        }
        if self.flags & flags::WAVE_OPS != 0 {
            features |= 0x4000;
        }
        if self.flags & flags::INT64 != 0 {
            features |= 0x8000;
        }
        if self.flags & flags::BARYCENTRICS != 0 {
            features |= 0x2_0000;
        }
        if self.flags & flags::NATIVE_16BIT_OPS != 0 {
            features |= 0x4_0000;
        }
        if self.flags & flags::RESOURCE_HEAP != 0 {
            features |= 0x200_0000;
        }
        if self.flags & flags::SAMPLER_HEAP != 0 {
            features |= 0x400_0000;
        }
        if self.flags & flags::ATOMIC_TYPED64 != 0 {
            features |= 0x40_0000;
        }
        if self.flags & flags::ATOMIC_HEAP64 != 0 {
            features |= 0x1000_0000;
        }
        if self.flags & flags::RAYTRACING_TIER_1_1 != 0 {
            features |= 0x10_0000;
        }
        let sfi0 = features.to_le_bytes();
        let isg1 = container::signature(&self.inputs, true);
        let osg1 = container::signature(&self.outputs, false);
        let flag = if self.pixel {
            self.outputs.iter().any(|o| (17..=19).contains(&o.kind))
        } else {
            self.outputs.iter().any(|o| o.kind == 3)
        };
        let psv0 = container::psv(&Psv {
            stage: kind as u8,
            flag: flag && self.threads.is_none(),
            inputs: &self.inputs,
            outputs: &self.outputs,
            prims: &self.prims,
            mesh: self.mesh.zip(mesh_shared),
            geometry: self.geometry.map(|g| g.max_vertices),
            bindings: &bindings,
            threads: self.host_threads().unwrap_or_default(),
            wave_size: self.wave_size,
            deps: view_id_deps.as_deref(),
        });
        let hash = [0u8; 20];
        let psg1 = container::signature(&self.prims, false);
        let mut parts: Vec<(&[u8; 4], &[u8])> =
            vec![(b"SFI0", &sfi0), (b"ISG1", &isg1), (b"OSG1", &osg1)];
        if self.mesh.is_some() {
            parts.push((b"PSG1", &psg1));
        }
        parts.extend([(b"PSV0", &psv0[..]), (b"HASH", &hash), (b"DXIL", &dxil)]);
        Ok(container::build(&parts))
    }

    /// A mesh program's variant ([`Shader::keep_outputs`]): the outputs not kept leave the
    /// signatures, their writes leave the code, and with them what only they read
    /// (`Module::trim_output_stores`: removal alone, so the kept outputs' code is the full
    /// program's). Whether anything left. Nothing is touched without a variant asked for, or
    /// where every output is kept.
    fn trim_outputs(&mut self) -> Result<bool, &'static str> {
        let Some(keep) = self.keep_outputs else {
            return Ok(false);
        };
        if self.mesh.is_none() {
            return Ok(false);
        }
        let numbers = |els: &[SigElement], primitive: bool| -> Vec<Option<u32>> {
            let mut next = 0;
            els.iter()
                .map(|e| {
                    keep.keeps(e, primitive).then(|| {
                        next += 1;
                        next - 1
                    })
                })
                .collect()
        };
        let (vertex, primitive) = (numbers(&self.outputs, false), numbers(&self.prims, true));
        if vertex.iter().chain(&primitive).all(|n| n.is_some()) {
            return Ok(false);
        }
        self.m.trim_output_stores(&vertex, &primitive)?;
        for (els, kept) in [(&mut self.outputs, &vertex), (&mut self.prims, &primitive)] {
            let mut at = 0;
            els.retain(|_| {
                at += 1;
                kept[at - 1].is_some()
            });
            if keep.pack_rows {
                let mut rows: Vec<u32> = els.iter().filter_map(|e| e.row).collect();
                rows.sort_unstable();
                rows.dedup();
                for e in els.iter_mut() {
                    if let Some(r) = &mut e.row {
                        *r = rows.iter().position(|x| x == r).expect("its own row") as u32;
                    }
                }
            }
        }
        Ok(true)
    }

    /// The user-data buffer's annotation carries its size, known only now.
    fn fix_user_data_size(&mut self, size: u32) {
        let old = [self.m.i32(13), self.m.i32(u32::MAX)];
        let old = self.m.aggregate(self.t.props, &old);
        let new = [self.m.i32(13), self.m.i32(size)];
        let new = self.m.aggregate(self.t.props, &new);
        self.m.replace_const(old, new);
    }

    /// The outputs a flagged value may reach ([`Self::mark_fast`]): a pixel program's
    /// floating-point render targets.
    fn colour_outputs(&self) -> Vec<u32> {
        let pixel = self.pixel && self.mesh.is_none() && self.geometry.is_none() && self.threads.is_none();
        self.outputs
            .iter()
            .enumerate()
            .filter(|(_, e)| pixel && e.kind == 16 && e.comp == 9)
            .map(|(id, _)| id as u32)
            .collect()
    }

    /// `LARP_SHADER_FAST_FLAGS`: marks the module's floating-point arithmetic that reaches no
    /// decision (`bitcode::fast`) and says how much in the log. Only a pixel program's
    /// floating-point render targets (kind 16, component type 9) are outputs a flagged value
    /// may reach: a mesh, vertex or geometry program's outputs are positions or what the next
    /// stage reads, and a compute program has none.
    fn mark_fast(&mut self) {
        let colours = self.colour_outputs();
        let n = self.m.mark_fast(&colours);
        eprintln!(
            "FAST-FLAGS {:016x}: {} of {} float operations flagged ({} more held by multiply guards)",
            super::by_hash::current_hash(),
            n.flagged,
            n.float_ops,
            n.held_by_guards
        );
    }

    /// Whether a pixel program, as the clean-up left it, can take its depth and stencil tests
    /// before it (`LARP_EARLY_DEPTH_RECOVER`): no quad mask, no discard, no write to a view, no
    /// raster-ordered view, and no depth, coverage or stencil export.
    fn can_recover_early_depth(&self) -> bool {
        if !self.pixel || self.quad_mask || self.outputs.iter().any(|o| matches!(o.kind, 14 | 17 | 18 | 19 | 20)) {
            return false;
        }
        let (discard, writes, rovs) = self.m.early_depth_blockers();
        !discard && !writes && !rovs
    }

    fn signature_md(&mut self, elements: Vec<SigElement>) -> Option<Md> {
        if elements.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        for (id, e) in elements.iter().enumerate() {
            let c32 = |s: &mut Self, v: u32| {
                let c = s.m.i32(v);
                Some(s.m.md_value(c))
            };
            let c8 = |s: &mut Self, v: u8| {
                let c = s.m.i8(v);
                Some(s.m.md_value(c))
            };
            let idx = c32(self, e.index);
            let indices = Some(self.m.md_node(vec![idx]));
            let usage = if e.usage != 0 {
                let (tag, mask) = (c32(self, 3), c32(self, u32::from(e.usage)));
                Some(self.m.md_node(vec![tag, mask]))
            } else {
                None
            };
            let ops = vec![
                c32(self, id as u32),
                Some(self.m.md_str(&e.name)),
                c8(self, e.comp),
                c8(self, e.kind),
                indices,
                c8(self, e.interp),
                c32(self, 1),
                c8(self, e.cols),
                c32(self, e.row.unwrap_or(u32::MAX)),
                c8(self, if e.row.is_some() { e.col } else { u8::MAX }),
                usage,
            ];
            list.push(Some(self.m.md_node(ops)));
        }
        Some(self.m.md_node(list))
    }
}

/// A mesh program made by hand for the tests of the variant that keeps only some outputs
/// ([`Shader::keep_outputs`]): three lanes, a vertex each. Vertex outputs: `TEXCOORD0`
/// (element 0, row 0, two channels) and the position (element 1, row 1); a per-primitive
/// `TEXCOORD1` (row 0). The position is computed from the first user-data row and the lane,
/// the others from the second row. Returns it unfinished, with the values that only the
/// position reads and those that only the other outputs read.
#[cfg(test)]
pub(crate) fn sample_mesh() -> (Shader, Vec<V>, Vec<V>) {
    use super::bitcode::{Bin, Cast, Term};
    let mut s = Shader::new(false);
    s.threads = Some([3, 1, 1]);
    s.mesh = Some(Mesh { max_vertices: 3, max_primitives: 1, topology: 2 });
    let el = |name: &str, index: u32, kind: u8, row: u32, cols: u8, interp: u8| SigElement {
        name: name.into(),
        index,
        kind,
        comp: 9,
        interp,
        row: Some(row),
        col: 0,
        cols,
        usage: (1 << cols) - 1,
        half: false,
    };
    s.outputs = vec![el("TEXCOORD", 0, 0, 0, 2, 2), el("SV_Position", 0, 3, 1, 4, 4)];
    s.prims = vec![el("TEXCOORD", 1, 0, 0, 1, 1)];
    s.user_data = 8;
    let ud = s.user_data_handle();
    let (e, void, i32t, f32t) = (s.entry, s.t.void, s.t.i32, s.t.f32);
    let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![f32t; 4]);
    let (k0, k1, k2, k3) = (s.m.i32(0), s.m.i32(1), s.m.i32(2), s.m.i32(3));
    s.op(e, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[k3, k1]);
    let flat = s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
    let lane = s.m.cast(e, Cast::UiToFp, flat, f32t);
    // (the other outputs' code first, between the position's: the order must stay)
    let row1 = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, k1]);
    let row0 = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, k0]);
    let a = s.m.extract(e, row0, 0);
    let c = s.m.extract(e, row1, 0);
    let b = s.m.extract(e, row0, 1);
    let u = s.m.bin(e, Bin::Mul, c, lane);
    let x = s.m.bin(e, Bin::Mul, a, lane);
    let v = s.m.bin(e, Bin::Add, u, u);
    let y = s.m.bin(e, Bin::Add, x, b);
    let store = |s: &mut Shader, name: &str, opcode: u32, id: V, col: u8, value: V| {
        let col = s.m.i8(col);
        s.op(e, name, Attr::NoUnwind, void, opcode, &[id, k0, col, value, flat]);
    };
    store(&mut s, "storeVertexOutput.f32", 171, k0, 0, u);
    for (col, value) in [x, y, a, b].into_iter().enumerate() {
        store(&mut s, "storeVertexOutput.f32", 171, k1, col as u8, value);
    }
    store(&mut s, "storeVertexOutput.f32", 171, k0, 1, v);
    store(&mut s, "storePrimitiveOutput.f32", 172, k0, 0, v);
    s.op(e, "emitIndices", Attr::NoUnwind, void, 169, &[k0, k0, k1, k2]);
    s.m.terminate(e, Term::Ret);
    (s, vec![row0, a, b, x, y, lane, flat], vec![row1, c, u, v])
}

#[cfg(test)]
mod tests {
    use super::super::bitcode::Term;
    use super::*;

    /// The vertex and primitive signatures of a finished mesh program.
    fn mesh_signatures(container: &[u8]) -> (Vec<SigElement>, Vec<SigElement>) {
        use crate::{Container, FourCC};
        let c = Container::parse(container).expect("a container");
        let of = |part| super::super::signature(c.part(part).expect("the part").data).expect("a signature");
        (of(FourCC::OSG1), of(FourCC::PSG1))
    }

    /// `LARP_MESH_DEPTH_TRIM`: the variant for a pipeline without a pixel stage keeps the
    /// position and loses the texture coordinates, per vertex and per primitive; its code is
    /// smaller, and the validator takes it wherever it takes the full program.
    #[test]
    fn a_mesh_variant_for_the_rasterizer_keeps_the_position_alone() {
        let full = sample_mesh().0.try_finish().expect("the full program");
        let (mut s, ..) = sample_mesh();
        s.keep_outputs = Some(OutputKeep::RASTERIZER);
        let variant = s.try_finish().expect("the variant");
        let (vertex, prims) = mesh_signatures(&full);
        assert_eq!(vertex.iter().map(|e| (e.kind, e.row, e.cols)).collect::<Vec<_>>(), [(0, Some(0), 2), (3, Some(1), 4)]);
        assert_eq!(prims.len(), 1);
        let (vertex, prims) = mesh_signatures(&variant);
        // (the position alone, in the first row now)
        assert_eq!(vertex.iter().map(|e| (e.kind, e.row, e.cols)).collect::<Vec<_>>(), [(3, Some(0), 4)]);
        assert!(prims.is_empty());
        assert!(variant.len() < full.len(), "{} against {}", variant.len(), full.len());
        if let Ok(mut v) = super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref()) {
            let (mut full, mut variant) = (full, variant);
            if let Err(e) = v.validate(&mut full) {
                println!("the validator refuses the sample itself, the variant is not asked: {e}");
                return;
            }
            v.validate(&mut variant).expect("the variant validates as the full program does");
        }
    }

    /// `LARP_MESH_DEPTH_TRIM` over real programs: every mesh program of a folder of
    /// containers (`LARP_TEST_CONTAINERS`) translated as ever and as the variant for a
    /// pipeline without a pixel stage. The variant translates where the program does, binds
    /// what it binds, keeps the position's element as it was, passes the validator, and
    /// leaves the next plain translation as it was. `LARP_MESH_TRIM_LIST` names a file of
    /// hashes counted apart (the programs of pipelines without a pixel stage);
    /// `LARP_MESH_TRIM_SAVE` a folder that gets both forms of those, for their listings.
    #[test]
    #[ignore = "requires LARP_TEST_CONTAINERS pointing at .cdxil shader containers"]
    fn mesh_variants_on_containers() {
        use super::super::{OutputKeep, translate, translate_mesh_trimmed};
        use crate::{Container, FourCC, HwStage};
        let dir = std::env::var("LARP_TEST_CONTAINERS").expect("set LARP_TEST_CONTAINERS");
        let listed: Vec<String> = std::env::var("LARP_MESH_TRIM_LIST")
            .ok()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| t.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect())
            .unwrap_or_default();
        let save = std::env::var_os("LARP_MESH_TRIM_SAVE").map(std::path::PathBuf::from);
        super::super::set_host_max_wave(32);
        super::super::set_host_nvidia(true);
        let mut val = super::super::validator::Validator::load(super::super::validator::Validator::default_path().as_deref())
            .expect("load dxil.dll");
        let mut files: Vec<_> = std::fs::read_dir(&dir).expect("the folder").flatten().map(|e| e.path()).collect();
        files.sort();
        // [all, listed]: programs, variants that differ, components per vertex before and
        // after, code bytes before and after.
        let mut sums = [[0u64; 6]; 2];
        let mut failed = Vec::new();
        for path in files {
            if path.extension().is_none_or(|x| x != "cdxil") {
                continue;
            }
            let hash = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_owned();
            let bytes = std::fs::read(&path).unwrap();
            let is_mesh = Container::parse(&bytes)
                .ok()
                .and_then(|c| c.part(FourCC::DXIL).and_then(|p| crate::native_programs(p.data).ok()))
                .is_some_and(|ps| ps.iter().any(|p| p.stage == HwStage::Ms));
            if !is_mesh {
                continue;
            }
            let full = translate(&bytes);
            let variant = translate_mesh_trimmed(&bytes, OutputKeep::RASTERIZER);
            let again = translate(&bytes);
            assert!(full == again, "{hash}: the plain translation after the variant's differs");
            let (full, variant) = match (full, variant) {
                (Ok(f), Ok(v)) => (f, v),
                (Err(_), Err(_)) => continue,
                (f, v) => {
                    failed.push(format!("{hash}: full {:?}, variant {:?}", f.err(), v.err()));
                    continue;
                }
            };
            let mut same_binds = variant.clone();
            same_binds.dxil.clone_from(&full.dxil);
            assert!(same_binds == full, "{hash}: the variant binds other than the program");
            let (fv, fp) = mesh_signatures(&full.dxil);
            let (vv, vp) = mesh_signatures(&variant.dxil);
            let cols = |els: &[SigElement]| els.iter().map(|e| u64::from(e.cols)).sum::<u64>();
            // What the rasterizer reads stays, element for element (but for its row).
            let raster = |els: &[SigElement]| -> Vec<(u8, u32, u8, u8, u8, u8)> {
                els.iter()
                    .filter(|e| matches!(e.kind, 3 | 4 | 5 | 6 | 7 | 29 | 30))
                    .map(|e| (e.kind, e.index, e.comp, e.col, e.cols, e.usage))
                    .collect()
            };
            assert_eq!(raster(&fv), raster(&vv), "{hash}");
            assert_eq!(raster(&fp), raster(&vp), "{hash}");
            assert!(vv.iter().chain(&vp).all(|e| matches!(e.kind, 3 | 4 | 5 | 6 | 7 | 29 | 30)), "{hash}");
            let differs = variant.dxil != full.dxil;
            assert_eq!(differs, cols(&fv) + cols(&fp) != cols(&vv) + cols(&vp), "{hash}");
            let mut checked = variant.dxil.clone();
            if let Err(e) = val.validate(&mut checked) {
                let mut f = full.dxil.clone();
                if val.validate(&mut f).is_ok() {
                    failed.push(format!("{hash}: the validator refuses the variant alone: {e}"));
                }
            }
            let is_listed = listed.contains(&hash);
            for k in 0..=usize::from(is_listed) {
                let s = &mut sums[k];
                s[0] += 1;
                s[1] += u64::from(differs);
                s[2] += cols(&fv);
                s[3] += cols(&vv);
                s[4] += full.dxil.len() as u64;
                s[5] += variant.dxil.len() as u64;
            }
            if is_listed && let Some(dir) = &save {
                let _ = std::fs::create_dir_all(dir);
                let _ = std::fs::write(dir.join(format!("{hash}.full.dxil")), &full.dxil);
                let _ = std::fs::write(dir.join(format!("{hash}.depth.dxil")), &variant.dxil);
            }
        }
        for (what, s) in ["all mesh programs", "those listed"].into_iter().zip(sums) {
            let n = s[0].max(1) as f64;
            println!(
                "{what}: {} translated, {} variants differ, components per vertex {:.2} -> {:.2}, code bytes {} -> {} ({:+.1} %)",
                s[0],
                s[1],
                s[2] as f64 / n,
                s[3] as f64 / n,
                s[4],
                s[5],
                100.0 * (s[5] as f64 - s[4] as f64) / (s[4].max(1) as f64),
            );
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// Rows a pixel program is to read stay where they are; an output of a row not named
    /// leaves.
    #[test]
    fn a_mesh_variant_keeps_the_rows_named() {
        let (mut s, ..) = sample_mesh();
        s.keep_outputs = Some(OutputKeep { rows: 0, prim_rows: 1, pack_rows: false });
        let (vertex, prims) = mesh_signatures(&s.try_finish().expect("the variant"));
        assert_eq!(vertex.iter().map(|e| (e.kind, e.row)).collect::<Vec<_>>(), [(3, Some(1))]);
        assert_eq!(prims.iter().map(|e| (e.kind, e.row)).collect::<Vec<_>>(), [(0, Some(0))]);
    }

    /// Without a variant asked for the program is finished as ever, and so is a variant
    /// that keeps every output, and a program that is no mesh program: the same bytes.
    #[test]
    fn a_program_all_of_whose_outputs_stay_is_finished_to_the_same_bytes() {
        let full = sample_mesh().0.try_finish().expect("the full program");
        assert_eq!(sample_mesh().0.try_finish().expect("again"), full);
        let (mut s, ..) = sample_mesh();
        s.keep_outputs = Some(OutputKeep { rows: 1, prim_rows: 1, pack_rows: true });
        assert!(s.try_finish().expect("every output kept") == full, "a variant that keeps all differs");
        let vertex = || {
            let mut s = Shader::new(false);
            s.outputs = vec![element(0, 0, 0, 4)];
            s.m.terminate(s.entry, Term::Ret);
            s
        };
        let mut s = vertex();
        s.keep_outputs = Some(OutputKeep::RASTERIZER);
        assert!(s.try_finish().expect("a vertex program") == vertex().try_finish().expect("a vertex program"));
    }

    /// An output `TEXCOORD<index>`: float channels `col..col + cols` of
    /// `row`, all written.
    fn element(index: u32, row: u32, col: u8, cols: u8) -> SigElement {
        let mut e = SigElement {
            name: "TEXCOORD".into(),
            index,
            kind: 0,
            comp: 9,
            interp: 2,
            row: Some(row),
            col,
            cols,
            usage: 0,
            half: false,
        };
        e.usage = e.every_channel();
        e
    }

    /// A vertex program that returns at once, with `outputs`, finished.
    fn finished(outputs: Vec<SigElement>) -> Result<Vec<u8>, &'static str> {
        let mut s = Shader::new(false);
        s.outputs = outputs;
        s.m.terminate(s.entry, Term::Ret);
        s.try_finish()
    }

    /// A size of 0 is a group of no threads in any order of the sizes; a
    /// product past a `u32` is none.
    #[test]
    fn a_group_with_a_size_of_zero_has_no_threads() {
        for t in [
            [3, 0x6000_0000, 0],
            [3, 0, 0x6000_0000],
            [0, 0x6000_0000, 3],
            [0, 0, 0],
        ] {
            assert_eq!(group_threads(t), Some(0), "{t:x?}");
        }
        assert_eq!(group_threads([3, 0x6000_0000, 1]), None);
        assert_eq!(group_threads([0x1_0000, 0x1_0000, 1]), None);
        assert_eq!(group_threads([64, 2, 1]), Some(128));
        assert_eq!(group_threads([0x1_0000, 0xFFFF, 1]), Some(0xFFFF_0000));
    }

    /// `PSV0` counts a signature's elements in a byte: 255 are finished,
    /// 256 refused.
    #[test]
    fn a_signature_of_256_elements_is_refused() {
        let elements = |n: u32| {
            (0..n)
                .map(|k| element(k, k / 4, (k % 4) as u8, 1))
                .collect()
        };
        let bytes = finished(elements(255)).expect("255 elements");
        assert!(bytes.starts_with(b"DXBC"));
        assert_eq!(
            finished(elements(256)),
            Err("more signature elements than PSV0 can count")
        );
    }

    /// And its rows in a byte: row 254 is finished (255 rows), row 255
    /// refused.
    #[test]
    fn a_signature_row_of_255_is_refused() {
        let bytes = finished(vec![element(0, 254, 0, 4)]).expect("row 254");
        assert!(bytes.starts_with(b"DXBC"));
        assert_eq!(
            finished(vec![element(0, 255, 0, 4)]),
            Err("a signature row past those PSV0 can name")
        );
    }

    /// Channels past a row's fourth (masks 0x1F, 0x30, 0xF0) are finished;
    /// eight channels (0xFF) are refused.
    #[test]
    fn eight_channels_are_refused_and_fewer_past_the_fourth_finished() {
        for (col, cols) in [(0, 5), (4, 2), (4, 4), (7, 1)] {
            let bytes = finished(vec![element(0, 0, col, cols)])
                .unwrap_or_else(|e| panic!("channels {col}..{}: {e}", col + cols));
            assert!(bytes.starts_with(b"DXBC"), "channels {col}..{}", col + cols);
        }
        assert_eq!(
            finished(vec![element(0, 0, 0, 8)]),
            Err("a signature element of eight channels")
        );
    }
}
