//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`]): a stretch of the program's GFX10 code is swapped for other
//!   GFX10 code before the program is decoded (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::patched_code`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds.
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], [`IDLE_LDS_READS`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`ROUNDED_POINT_SAMPLES`], [`STRIPPED_GONE`]): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`], [`idle_lds_reads`],
//!   [`lowering`], [`stripped_gone`]: the lists' analyses are general, the lists say for which
//!   programs they are on). The key is the hash a program is known by ([`hash`]): the first 16 hex digits of the BLAKE3 of
//!   its container, which the saved shaders, the logs and the crash reports name it with.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

use crate::dxbc::{Container, FourCC};
use crate::ir::Reg;

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table.
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

const S_NOP: u32 = 0xBF80_0000;

/// The rules of [`CODE`] (and [`GI_ULTRA`]) for a program's GFX10 code as stored, on this
/// host, in the tables' order: a program may have several, each a stretch of its own.
fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    code_rules_for(code.len(), code_key(code))
}

fn code_rules_for(len: usize, fnv: u64) -> impl Iterator<Item = &'static Code> {
    let gi = gi_ultra_rules();
    CODE.iter()
        .filter(move |r| !(gi && (r.len, r.fnv, r.from) == ALPHA_SPARSE))
        .chain(GI_ULTRA.iter().filter(move |_| gi))
        .filter(|r| r.every_host || super::host_uses_wave32())
        .filter(move |r| r.len == len && r.fnv == fnv)
}

/// The reflections at `global_illumination_quality` ultra, traced at the screen's resolution
/// (the console traces them at half only): the temporal resolves' cache of texels in LDS made
/// to hold what a group then reads, and the spatial filters' stores and tiles made to cover the
/// screen. Without them, dark lines every 8 pixels and the right and lower halves of the
/// screen never filtered. Port of vodka ad61e45 (VODKA #902, from larpcity larp #5225),
/// GPL-3.0; the comments with the entries say how.
const GI_ULTRA: &[Code] = include!("by_hash/gi_ultra.rs");

/// `LARP_GI_ULTRA_RULES=0`: leaves out [`GI_ULTRA`] and [`LDS_BYTES`], and takes this layer's
/// earlier rule for TemporalResolve1_Alpha again ([`ALPHA_SPARSE`]). On by default. The filters'
/// rule runs a group over up to four passes of its tile (a loop the title's code lacks).
/// Not one of [`crate::SWITCHES`]: the entries, in or out, are in the programs' own keys
/// ([`rules_for`]), and no other program's translation reads them.
fn gi_ultra_rules() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_GI_ULTRA_RULES").map_or(true, |v| v.trim() != "0"))
}

/// (length, FNV-1a, start) of the [`CODE`] rule that took TemporalResolve1_Alpha
/// (34992f2b65a789a5) to its sparse case at full resolution, so that its 8 x 8 cache held what
/// a group read: [`GI_ULTRA`] widens the cache instead, and the full-resolution samples stay.
const ALPHA_SPARSE: (usize, u64, usize) = (9728, 0x4a91_3b36_d8c4_f41d, 0x170);

/// Shared memory required by replacement code on every host, keyed by the same
/// (length, FNV-1a) as [`CODE`]: the allocation in bytes. Port of vodka ad61e45, GPL-3.0.
const LDS_BYTES: &[(usize, u64, u32)] = include!("by_hash/lds_bytes.rs");

fn lds_rule(len: usize, fnv: u64) -> Option<u32> {
    if !gi_ultra_rules() {
        return None;
    }
    LDS_BYTES.iter().find(|e| e.0 == len && e.1 == fnv).map(|e| e.2)
}

/// Whether a rule keyed by a program's code as stored applies to it on this host ([`CODE`],
/// [`GI_ULTRA`], [`LDS_BYTES`]): `super::postfx` leaves such a program as it is.
pub(super) fn code_ruled(code: &[u8]) -> bool {
    code_rules(code).next().is_some() || lds_rule(code.len(), code_key(code)).is_some()
}

/// The LDS bytes a compute program is given: the header's, or [`LDS_BYTES`]' for its code
/// as stored. Only codes of a listed length are hashed.
pub(super) fn lds_bytes(code: &[u8], cs: &crate::native::ComputeIo) -> u32 {
    if !LDS_BYTES.iter().any(|e| e.0 == code.len()) {
        return cs.lds_bytes();
    }
    lds_rule(code.len(), code_key(code)).unwrap_or_else(|| cs.lds_bytes())
}

/// `code` (a program's GFX10 code as stored) with what [`CODE`] replaces in that program on
/// this host.
pub(crate) fn replace_code(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    for rule in rules {
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead (`Lower::live_edges`), so a
    /// value without a host form there stops nothing. The entry's comment says why no lane
    /// that comes that way reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c`.
pub(super) fn rules(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { unread: &[] }) };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form. For a program whose wave is its unit of work (a tile, a probe):
    /// each half-wave on its own would compute half-tile results.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`lane_pairs` in the parent module). A host wave then is a whole console
    /// wave and gives the wave-wide values itself: no group barrier, no group memory but the
    /// dword the host waves count themselves with. The entry's comment names the wave-wide
    /// values and why each half-wave's own would be wrong.
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it. The
    /// per-lane branches around its wave-wide values are taken by the whole console wave
    /// (`widen` in the parent module, on the program with every skip left in), and the two
    /// host waves exchange those values through group memory. The entry's comment names the
    /// wave-wide values and why each half-wave's own would be wrong.
    ///
    /// Unlike [`Rule::WaveWide`] it is tried after the exact forms, with the resources
    /// (waterfall proofs) tracked on the per-lane form of the program and with the lowering's
    /// rules for console branches (`lower::with_console_branches`: lane loops kept whole in
    /// their regions, values made of scalars read without an exchange).
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form – and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no
    /// exchange. For a program whose wave is its unit of work: each half-wave on its own would
    /// compute half-wave results.
    ///
    /// Not `emit`'s own wave-wide form, which starts from the program with its skips left
    /// out: there a wave with no lane in EXEC walks into loops the console never enters with
    /// EXEC empty, and a loop left by a VCC test (`s_cbranch_vccz` back while no lane's compare
    /// holds) never ends, since no lane's compare can hold. It runs to the iteration limit
    /// with every group barrier inside it, which is what stood on the card in four runs
    /// (`ptfx_CS_lightAtlas_Sprite`, 0x3898..0x612c, entered with the skip at 0x377c gone).
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    /// Each host wave counts its own lanes and reserves its own slots with its own atomic add:
    /// no group barrier and no group memory but the dword the host waves count themselves with.
    /// For a program whose first form translates, with the two host waves exchanging lane masks
    /// and the reservation's base through group memory, and loses one host wave's slots on a
    /// host: the entry's comment says what was seen.
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Programs whose LDS reads stay inside the group's memory in the lanes outside EXEC
/// (`lower::with_idle_lds_reads`). Each of them runs on a host of 32-lane waves in a form that
/// leaves skips or early-outs out, so that every lane walks to the group barriers its LDS
/// accesses need; the lanes the console keeps out of a region then stand at its `ds_read`s
/// with whatever their address registers last held (the places of each program with its
/// entries).
// The same holds for every program that reads LDS under a guard; the rule is by hash only so
// that the other programs' translations stay as they are.
const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

/// Whether the program in `c` is one of [`IDLE_LDS_READS`].
pub(super) fn idle_lds_reads(c: &Container) -> bool {
    idle_lds_reads_of(hash(c))
}

/// `LARP_WAVE_WIDE_RULES=1` (OFF by default; GPU-hang risk — requires explicit
/// user approval before running): enables larpcity/larp #1691's 9 WaveWide /
/// WaveWideMade rules, 4 IDLE_LDS_READS entries, and maker-aware widening in
/// `alike::branches_around`.
pub(super) fn wave_wide_rules_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_WAVE_WIDE_RULES").ok().as_deref() == Some("1"))
}

/// The 9 hashes added by larpcity/larp #1691 (`3782be1`) in `WHOLE`.
const WHOLE_1691: &[u64] = &[
    0xbc76_c37f_9fa3_672b, // CS_GenerateShadowMasks
    0x12b0_005a_30bc_18a9, // CS_GenerateShadowMasks_Raytraced
    0x40bc_5fd0_52ac_fdf4, // CS_DeferredFallback_Fallback
    0xf8f7_1293_0c60_6707, // CS_DeferredFallback_BVH
    0x294e_7cdd_91eb_d1f1, // CS_DeferredFallback_Voxels
    0xb271_1644_ca55_66cc, // CS_Gather
    0x0903_8027_4598_5664, // CS_Gather_Reference
    0xa893_b565_f109_94b2, // CS_ResolveVBuffer_Voxels
    0x55d2_bce9_1ec9_abcc, // CS_ClusterLightsWorldSpaceIntensityBased
];

/// The 4 hashes added by larpcity/larp #1691 (`3782be1`) in `IDLE_LDS_READS`.
const IDLE_LDS_READS_1691: &[u64] = &[
    0xbc76_c37f_9fa3_672b, // CS_GenerateShadowMasks
    0x12b0_005a_30bc_18a9, // CS_GenerateShadowMasks_Raytraced
    0x5dc3_b259_8662_2949, // CS_TV_Tiled
    0x6f22_5b64_1c5b_0708, // TV_Tiled_LocalLights
];

fn idle_lds_reads_of(h: u64) -> bool {
    if !wave_wide_rules_on() && IDLE_LDS_READS_1691.contains(&h) {
        return false;
    }
    IDLE_LDS_READS.contains(&h)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`. A first-lane read of a value alike in every lane is then the
/// lane's own value (no exchange), and a branch on such values is one the wave takes
/// together (the two host waves can meet behind it).
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number): one host wave
/// holds all of them, and the halves meet before and after the region.
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`): the
/// count is the host view's size over the stride of the program's used-resource entry, as for
/// a view an instruction uses.
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is made
/// with each at the same place and coordinates, and each channel is taken from the sample of the
/// edge the wave came into the join by. The host has no sampler handle that control flow picks
/// (neither a phi nor a select of handles), so the program does not translate otherwise. What
/// the console code does, and the places of each program: with the entries.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`): between two of the console's `s_barrier`s, every LDS dword that
/// one lane writes and another lane reads is touched only by atomics, or by one lane alone. The
/// two host waves of a console wave then keep every order the program relies on without the
/// group barriers a console wave split in two otherwise gets before its LDS accesses
/// (`lower::lds_meetings`), and the wave-wide values are the allocation idiom's, whose
/// reservation may be an atomic add on a counter in LDS (`lower::wave_local`), shared by the
/// whole group as a buffer counter is by every group. These programs' local waves reserve no
/// exchange dwords. (The host waves' own count, `wave_base`, keeps its barrier in the prologue.)
///
/// The number is the LDS the program's own arrays take, in dwords (the console allocates in
/// 512-byte steps): the dword the host waves count themselves with (`wave_base`) goes after it,
/// inside the 32 KiB a host group may have. Every form of the program gets its LDS cut to that
/// number, so the program must not reach past it: say in the entry what bounds its addresses.
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered views are all rasterizer ordered on the console (its
/// primitive-ordered section, which waits for the earlier overlapping waves before it reads
/// and writes them): every UAV handle of the program is declared rasterizer ordered
/// (`Shader::heap_handle`). What in the console code shows which views the section orders:
/// with the entries.
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add. What the program adds and what
/// the driver refuses: with the entries.
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// Programs whose scalar buffer reads (`s_buffer_load_dword*`) of a table's SRV at an offset
/// the code computes must stop at the title's view (`Lower::smem`), with
/// `LARP_MAKEUP_MIRROR_FIX=1` ([`super::makeup_mirror_fix`]): each such entry is taken as a
/// slot alone (`HostShader::slot_views`), so the host binds a raw view with the title's
/// bounds and D3D12 gives zero past it, as the console's range check does. Elsewhere the
/// entry may be served from the whole-heap view (`BYTES_IN_HEAP`), which keeps the view's
/// start but not its end. What the program reads past its view: with the entries.
const BOUNDED_SCALAR_READS: &[u64] = include!("by_hash/bounded_scalar_reads.rs");

/// Programs whose point samples through an immediate sampler that rounds (truncation bit clear)
/// move their coordinates up by 1/512 of a texel, half the 1/256 grid read back on PC RDNA2 (the
/// console's own is not measured), so the host reads the texel that grid rounds to at an edge
/// (`lower`, `point_rounds`). Each entry's comment says which samples read at texel edges and
/// what reading the texel before them breaks.
///
/// Ported from larpcity/larp #4426 (659cc5b1; commits 332aebdd and ac74f011 by aptenstudio):
/// the idea and the program's hash.
const ROUNDED_POINT_SAMPLES: &[u64] = include!("by_hash/rounded_point_samples.rs");

/// The heavy programs whose floating-point arithmetic that reaches no decision is written with
/// the `fast` flags under `LARP_SHADER_FAST_FLAGS=1` ([`super::fast_flags`];
/// `bitcode::fast` says which operations): the driver's compiler may then reorder and merge
/// them as the console's did. Off by default: a flagged operation may differ in its last bit,
/// so each host vendor needs picture pairs first. The list is the 40 programs with the most
/// card time in the two captures of the translator study (2026-12-15), less those a hand
/// replacement runs for; the entries name them.
const FAST_FLAGS: &[u64] = include!("by_hash/fast_flags.rs");

/// The programs whose multiplies where a zero factor gives zero are the plain product under
/// `LARP_SHADER_PLAIN_MUL=1` ([`super::plain_mul`]; `lower.rs` `legacy_mul`). NOT bit-exact:
/// a plain product differs from the console's where one factor is zero and the other an
/// infinity or a NaN (a NaN in place of zero). Off unless set. Programs whose output a later
/// frame reads again are left out by name, so a NaN cannot start in one of them. Sorted.
const PLAIN_MUL: &[u64] = include!("by_hash/plain_mul.rs");

/// Stateless evaluators, resolves and spatial filters moved out of the conservative keep-list
/// under `LARP_SHADER_PLAIN_MUL=2` (or `trim`): added on top of [`PLAIN_MUL`]. Sorted.
const PLAIN_MUL_TRIM: &[u64] = include!("by_hash/plain_mul_trim.rs");

/// Genuine temporal-history accumulators, persistent caches, exposure/luma/bloom, sky/cloud
/// caches, simulations, feedback and LUT programs kept guarded under `=1` and `=2`/`trim`;
/// enabled only under `LARP_SHADER_PLAIN_MUL=3` (or `all`) for ceiling comparison. Sorted.
const PLAIN_MUL_KEEP: &[u64] = include!("by_hash/plain_mul_keep.rs");

fn plain_mul_of(h: u64, mode: super::PlainMul) -> bool {
    match mode {
        super::PlainMul::Off => false,
        super::PlainMul::Base => PLAIN_MUL.binary_search(&h).is_ok(),
        super::PlainMul::Trim => {
            PLAIN_MUL.binary_search(&h).is_ok() || PLAIN_MUL_TRIM.binary_search(&h).is_ok()
        }
        super::PlainMul::All => {
            PLAIN_MUL.binary_search(&h).is_ok()
                || PLAIN_MUL_TRIM.binary_search(&h).is_ok()
                || PLAIN_MUL_KEEP.binary_search(&h).is_ok()
        }
    }
}

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// [`ROUNDED_POINT_SAMPLES`].
    pub rounded_points: bool,
    /// [`FAST_FLAGS`], with its switch on.
    pub fast_flags: bool,
    /// [`PLAIN_MUL`], with its switch on.
    pub plain_mul: bool,
    /// [`BOUNDED_SCALAR_READS`], with its switch on.
    pub bounded_scalar_reads: bool,
}

/// The lowering details of the program in `c`.
pub(super) fn lowering(c: &Container) -> Lowering {
    lowering_of(hash(c))
}

fn lowering_of(h: u64) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        rounded_points: ROUNDED_POINT_SAMPLES.contains(&h) && super::rounded_point(),
        fast_flags: super::fast_flags() && FAST_FLAGS.contains(&h),
        plain_mul: plain_mul_of(h, super::plain_mul()),
        bounded_scalar_reads: super::makeup_mirror_fix() && BOUNDED_SCALAR_READS.contains(&h),
    }
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            rounded_points: false,
            fast_flags: false,
            plain_mul: false,
            bounded_scalar_reads: false,
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`, alone or under
/// the wave-wide branches) keep each `s_cbranch_execz` they leave out as a mark, and keep a wave
/// that has no lane left there from what the console does not run behind it (`ir::gone_on`,
/// `lower::Lower::gone`): at an early-out it ends; behind a skip it loads and stores nothing and
/// leaves every loop at its next test. What in the console code asks for it: with the entries.
///
/// Keyed by hash so that no other program reaches the code: CS_ClusterLightsWorldSpace
/// (d3e5b737ea7cc150), whose APPROXIMATE local-waves form also leaves early-outs out, chose
/// another form with it and stays as it was.
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Whether the program in `c` is one of [`STRIPPED_GONE`].
pub(super) fn stripped_gone(c: &Container) -> bool {
    stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
}

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The rule for the program in `c`, if it has one.
pub(super) fn rule(c: &Container) -> Option<Rule> {
    rule_of(hash(c))
}

/// `LARP_CLASSIFIER_WAVE_WIDE=0`: leaves out the [`WHOLE`] entry of
/// CS_RTConstantCostShadowsTileClassificationNormalCones ([`CLASSIFIER`]), which is in by default,
/// so the program falls back to the approximate local-waves form it took before (16 px bands in
/// local-light shadows at `rt_local_shadows` high and ultra). For a GPU that hangs in that pass.
/// Not one of [`crate::SWITCHES`]: the entry, in or out, is in the program's own key
/// ([`rules_for`]), and no other program's translation reads it.
fn classifier_wave_wide() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_CLASSIFIER_WAVE_WIDE").map_or(true, |v| v.trim() != "0"))
}

/// CS_RTConstantCostShadowsTileClassificationNormalCones, of [`classifier_wave_wide`].
const CLASSIFIER: u64 = 0x2620_6188_6907_2a85;

/// `LARP_SHADOW_RAYS_WAVE_WIDE=0`: leaves out the [`WHOLE`] entry of
/// CS_TraceShadowRays_ScreenSpaceOnlyFullRes ([`SHADOW_RAYS`]), in by default (vodka ad61e45):
/// the program then takes its half-wave form again (grainy columns and square blocks in RT
/// local shadows). For a GPU that hangs in that pass: the whole form exchanges between the two
/// host waves at group barriers. Not one of [`crate::SWITCHES`]: the entry, in or out, is in
/// the program's own key ([`rules_for`]).
fn shadow_rays_wave_wide() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SHADOW_RAYS_WAVE_WIDE").map_or(true, |v| v.trim() != "0"))
}

/// CS_TraceShadowRays_ScreenSpaceOnlyFullRes, of [`shadow_rays_wave_wide`].
const SHADOW_RAYS: u64 = 0xeb9a_057a_81d1_8c42;

/// `LARP_SSR_WAVE_WIDE` (on; `=0` off): the screen-space reflections' ray pre-passes
/// ([`SSR_PRE_PASSES`]) run whole, as the console runs them, instead of stripped (their 4x4
/// squares in reflections on car paint and glass). On by default since 2026-12-12: no hang in
/// 620 s on the user's save (runs ssr1, ssr2; RTX 5080), frame time unchanged; `=0` for a GPU
/// that hangs in that pass. Not one of
/// [`crate::SWITCHES`]: the entry, in or out, is in those programs' own keys ([`rules_for`]).
fn ssr_wave_wide() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SSR_WAVE_WIDE").map_or(true, |v| v.trim() != "0"))
}

/// CS_RayPrePass_Opaque_SSR and CS_RayPrePass_Alpha, of [`ssr_wave_wide`].
const SSR_PRE_PASSES: [u64; 2] = [0x7168_dd78_1ca7_efb9, 0xd2b1_69b8_2f67_ec5b];

fn rule_of(h: u64) -> Option<Rule> {
    if !wave_wide_rules_on() && WHOLE_1691.contains(&h) {
        return None;
    }
    if h == CLASSIFIER && !classifier_wave_wide() {
        return None;
    }
    if h == SHADOW_RAYS && !shadow_rays_wave_wide() {
        return None;
    }
    if SSR_PRE_PASSES.contains(&h) && !ssr_wave_wide() {
        return None;
    }
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

/// The rules by hash that apply to the program in `container`, as one digest of their values
/// (not of their source text, so that a comment or the order of a table's entries changes
/// nothing): what each lookup above gives for it, the same lookups [`super::translate`]
/// consults, and the [`super::sites`] entry ([`super::sites::feed`]), each in a canonical
/// encoding behind a tag of its own; [`NO_RULES`] when none applies. The shader cache keys
/// each translation on it (`larp-gpu` `shader_cache`), and the tables' data files
/// (`by_hash/`, `sites/`) are not among the translator's sources ([`crate::sources`]): an
/// entry edited, added or removed changes the key of the programs it applies to and of no
/// other. What an entry's fields mean is this file's and the lowering's code, which are.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let h = hash(&c);
    let mut f = Feed(blake3::Hasher::new());
    // [`CODE`] and [`GI_ULTRA`], by the code of the program `translate` builds from
    // (`NativeProgram::patched_code`), on this host, and [`LDS_BYTES`] by the same code
    let mut any = super::translated_program(&c).is_ok_and(|p| feed_code(&mut f, p.code.len(), code_key(&p.code)));
    // [`TABLE`], by the code's key
    let r = rules(&c);
    if r != Rules::default() {
        let Rules { unread } = r;
        f.u64(2);
        f.list(unread, |f, u| {
            let Unread { join, from, regs } = u;
            f.usize(*join);
            f.usize(*from);
            f.list(regs, |f, &r| f.reg(r));
        });
        any = true;
    }
    // [`WHOLE`]
    if let Some(rule) = rule_of(h) {
        f.u64(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists
    let l = lowering_of(h);
    if l != Lowering::default() {
        let Lowering {
            alike,
            halves,
            batch,
            counted,
            chosen_samplers,
            own_barriers,
            ordered_views,
            exchanged_adds,
            rounded_points,
            fast_flags,
            plain_mul,
            bounded_scalar_reads,
        } = l;
        f.u64(4);
        for on in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(on);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        // (only when on, with its own marker: the keys of the programs on the other lists
        // stay as they were)
        if rounded_points {
            f.u64(10);
        }
        // (likewise; tag 14: 11 is [`LDS_BYTES`]', 12 the clean-up levels', 13 the mesh
        // counts'; with the translator's sources, as those two, since its output version is
        // checked with every switch unset)
        if fast_flags {
            f.u64(14);
            f.0.update(crate::sources_digest().as_bytes());
        }
        // (likewise, tag 17: a program of [`PLAIN_MUL`] with its switch on)
        if plain_mul {
            f.u64(17);
            f.0.update(crate::sources_digest().as_bytes());
        }
        // (likewise, tag 18: a program of [`BOUNDED_SCALAR_READS`] with its switch on)
        if bounded_scalar_reads {
            f.u64(18);
            f.0.update(crate::sources_digest().as_bytes());
        }
        any = true;
    }
    if idle_lds_reads_of(h) {
        f.u64(5);
        any = true;
    }
    if stripped_gone_of(h) {
        f.u64(6);
        any = true;
    }
    // (tag 7)
    any |= super::sites::feed(h, &mut f);
    // the constants the user holds for this program (`LARP_SHADER_CONSTANT_OF`)
    let held: Vec<_> = super::program_constants_of(h).collect();
    if !held.is_empty() {
        f.u64(8);
        f.list(&held, |f, c| {
            let super::ProgramConstant { slot, dword, byte, value } = *c;
            f.u8(slot);
            f.u32(dword);
            f.u32(byte);
            f.u32(value);
        });
        any = true;
    }
    // the literals the user holds for this program (`LARP_SHADER_LITERAL_OF`)
    let literals: Vec<_> = super::program_literals_of(h).collect();
    if !literals.is_empty() {
        f.u64(9);
        f.list(&literals, |f, &(from, to)| {
            f.u32(from);
            f.u32(to);
        });
        any = true;
    }
    // the clean-up levels of a program `LARP_SHADER_EXACT_HEAVY` names (`phase4::exact_heavy`):
    // only with the switch on and for those programs, so every other key stays as it was
    if let Some(levels) = super::phase4::exact_heavy_levels(h) {
        let super::phase4::Phase4 { edge_blocks, guard_runs, shift_opt, addr_fuse, legacy_mul, licm } = levels;
        f.u64(12);
        for level in [edge_blocks, guard_runs, shift_opt, addr_fuse, legacy_mul, licm] {
            f.u8(level);
        }
        // and the translator's sources: the shader cache may know the translator by its
        // output with every switch unset (`crate::output_version`), which a change to one
        // of these passes leaves as it was
        f.0.update(crate::sources_digest().as_bytes());
        any = true;
    }
    if super::mesh_own_counts() {
        any |= feed_mesh_own_counts(&mut f, super::translated_program(&c).is_ok_and(|p| p.stage == crate::native::HwStage::Ms));
    }
    if super::helper_reduce() {
        any |= feed_helper_reduce(&mut f, super::translated_program(&c).is_ok_and(|p| p.stage == crate::native::HwStage::Ps));
    }
    if super::gather_border() {
        // every program: which ones gather at a level is known only once lowered
        any |= feed_marker(&mut f, 22, true);
    }
    if super::helper_waterfall() {
        any |= feed_marker(&mut f, 21, super::translated_program(&c).is_ok_and(|p| p.stage == crate::native::HwStage::Ps));
    }
    if super::quad_branches() {
        any |= feed_quad_branches(&mut f, super::translated_program(&c).is_ok_and(|p| p.stage == crate::native::HwStage::Ps));
    }
    if super::makeup_mirror_fix() {
        any |= feed_compact_exports(&mut f, super::translated_program(&c).is_ok_and(|p| super::lower::exports_may_compact(&p.io)));
    }
    if any { *f.0.finalize().as_bytes() } else { NO_RULES }
}

/// [`rules_for`]'s part of the export routing of `LARP_MAKEUP_MIRROR_FIX`
/// (`lower::color_outputs`), asked only when it is on: its own marker, for the pixel programs
/// whose routing it can change (`lower::exports_may_compact`), so every other key, and every
/// key with it off, stays as it was. Whether anything was fed.
fn feed_compact_exports(f: &mut Feed, may_compact: bool) -> bool {
    if may_compact {
        // 19: 18 is the bounded scalar reads' (the same switch)
        f.u64(19);
        // and, as for tags 12 to 18, the translator's sources
        f.0.update(crate::sources_digest().as_bytes());
    }
    may_compact
}

#[cfg(test)]
mod makeup_mirror_tests {
    use super::*;

    /// The decoration blur's two programs, and no other, read their table's SRV with bounds,
    /// and only with the switch on.
    #[test]
    fn bounded_scalar_reads_name_the_decoration_blur_only_and_follow_the_switch() {
        let on = |v| crate::emit::MAKEUP_MIRROR_FIX_FOR_TEST.with(|c| c.set(v));
        on(Some(true));
        for h in [0xfd67_a8f1_ed9d_bd52, 0x99c7_7b68_6a2d_332c] {
            let only = Lowering { bounded_scalar_reads: true, ..Lowering::default() };
            assert_eq!(lowering_of(h), only, "{h:016x}");
        }
        assert!(!lowering_of(0xfd67_a8f1_ed9d_bd53).bounded_scalar_reads);
        on(Some(false));
        for &h in BOUNDED_SCALAR_READS {
            assert_eq!(lowering_of(h), Lowering::default(), "{h:016x}: switch off");
        }
        on(None);
        assert_eq!(BOUNDED_SCALAR_READS.len(), 2);
    }

    /// The export routing is in the key of the programs it can change, and of no other.
    #[test]
    fn compact_exports_are_in_the_key_only_where_they_can_apply() {
        let key = |may| {
            let mut f = Feed(blake3::Hasher::new());
            let any = feed_compact_exports(&mut f, may);
            (any, *f.0.finalize().as_bytes())
        };
        let (any, off) = key(false);
        assert!(!any);
        assert_eq!(off, *blake3::Hasher::new().finalize().as_bytes(), "nothing fed");
        let (any, on) = key(true);
        assert!(any);
        assert_ne!(on, off);
    }
}

/// [`rules_for`]'s part of `LARP_HELPER_REDUCE` (`lower::helper_reduce`), asked only when it
/// is on: its own marker, for pixel programs alone, so every other key, and every key with it
/// off, stays as it was. Whether anything was fed.
fn feed_helper_reduce(f: &mut Feed, pixel: bool) -> bool {
    if pixel {
        // 15: 14 is the fast flags' (`LARP_SHADER_FAST_FLAGS`)
        f.u64(15);
        // and, as for tags 12 to 14, the translator's sources: its output version is checked
        // with every switch unset, so a change to this lowering alone would leave it as it was
        f.0.update(crate::sources_digest().as_bytes());
    }
    pixel
}

/// [`rules_for`]'s part of `LARP_QUAD_BRANCHES` (`lower::quad_branches`), asked only when it
/// is on: its own marker, for pixel programs alone, so every other key, and every key with it
/// off, stays as it was. Whether anything was fed.
fn feed_quad_branches(f: &mut Feed, pixel: bool) -> bool {
    // 20: 19 is the compact exports' (`LARP_MAKEUP_MIRROR_FIX`)
    feed_marker(f, 20, pixel)
}

/// A switch's own marker `tag` (and, as for tags 12 to 19, the translator's sources: its
/// output version is checked with every switch unset) where `fed`. Tags: 20
/// `LARP_QUAD_BRANCHES`, 21 `LARP_HELPER_WATERFALL`, 22 `LARP_GATHER_BORDER`. Whether anything was fed.
fn feed_marker(f: &mut Feed, tag: u64, fed: bool) -> bool {
    if fed {
        f.u64(tag);
        f.0.update(crate::sources_digest().as_bytes());
    }
    fed
}

#[cfg(test)]
mod helper_reduce_tests {
    use super::{Feed, feed_helper_reduce, feed_mesh_own_counts};

    /// The switch's marker is fed for a pixel program and for no other, and is not the mesh
    /// counts' marker.
    #[test]
    fn the_marker_is_for_pixel_programs_alone() {
        let digest = |pixel: Option<bool>| {
            let mut f = Feed(blake3::Hasher::new());
            let fed = pixel.is_some_and(|p| feed_helper_reduce(&mut f, p));
            (fed, *f.0.finalize().as_bytes())
        };
        let (off, other, pixel) = (digest(None), digest(Some(false)), digest(Some(true)));
        assert!(!off.0 && !other.0 && pixel.0);
        assert_eq!(off.1, other.1);
        assert_ne!(off.1, pixel.1);
        // `LARP_QUAD_BRANCHES`' marker is a pixel program's too, and not this one
        let mut quad = Feed(blake3::Hasher::new());
        assert!(super::feed_quad_branches(&mut quad, true));
        assert_ne!(*quad.0.finalize().as_bytes(), pixel.1);
        let mut mesh = Feed(blake3::Hasher::new());
        feed_mesh_own_counts(&mut mesh, true);
        assert_ne!(*mesh.0.finalize().as_bytes(), pixel.1);
    }
}

/// [`rules_for`]'s part of `LARP_MESH_OWN_COUNTS` (`lower::mesh_own_counts`), asked only when
/// it is on: its own marker, for mesh programs alone, so every other key, and every key with
/// it off, stays as it was. Whether anything was fed.
fn feed_mesh_own_counts(f: &mut Feed, mesh: bool) -> bool {
    if mesh {
        // 13: 12 is the clean-up levels' (`LARP_SHADER_EXACT_HEAVY`)
        f.u64(13);
        // and, as there, the translator's sources: its output version is checked with every
        // switch unset, so a change to this lowering alone would leave it as it was
        f.0.update(crate::sources_digest().as_bytes());
    }
    mesh
}

#[cfg(test)]
mod mesh_own_counts_tests {
    use super::{Feed, feed_mesh_own_counts};

    /// The switch's marker is fed for a mesh program and for no other, and is no other tag's.
    #[test]
    fn the_marker_is_for_mesh_programs_alone() {
        let digest = |mesh: Option<bool>| {
            let mut f = Feed(blake3::Hasher::new());
            let fed = mesh.is_some_and(|m| feed_mesh_own_counts(&mut f, m));
            (fed, *f.0.finalize().as_bytes())
        };
        let (off, other, mesh) = (digest(None), digest(Some(false)), digest(Some(true)));
        assert!(!off.0 && !other.0 && mesh.0);
        assert_eq!(off.1, other.1);
        assert_ne!(off.1, mesh.1);
    }
}

/// [`rules_for`]'s part of the code rules for a program's code as stored (`len`, `fnv`):
/// whether there is any.
fn feed_code(f: &mut Feed, len: usize, fnv: u64) -> bool {
    let mut any = false;
    for rule in code_rules_for(len, fnv) {
        let Code { len, fnv, from, to, words, every_host } = rule;
        f.u64(1);
        f.usize(*len);
        f.u64(*fnv);
        f.usize(*from);
        f.usize(*to);
        f.list(words, |f, &w| f.u32(w));
        f.bool(*every_host);
        any = true;
    }
    // [`LDS_BYTES`], by the same code (tag 11: 10 is the lowering lists')
    if let Some(bytes) = lds_rule(len, fnv) {
        f.u64(11);
        f.u32(bytes);
        any = true;
    }
    any
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u8(n);
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }
}

#[cfg(test)]
mod reflection_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// The sun shadow's min/max mip program gets the move in its lowering details only with the
    /// switch on, and a program the list does not name never does.
    #[test]
    fn rounded_point_samples_reach_the_lowering() {
        assert!(!ROUNDED_POINT_SAMPLES.is_empty());
        let on = |v| crate::emit::ROUNDED_POINT_FOR_TEST.with(|c| c.set(v));
        on(Some(true));
        for &h in ROUNDED_POINT_SAMPLES {
            assert!(lowering_of(h).rounded_points, "{h:016x}");
        }
        assert!(!lowering_of(0).rounded_points);
        on(Some(false));
        for &h in ROUNDED_POINT_SAMPLES {
            assert!(!lowering_of(h).rounded_points, "{h:016x}: switch off");
        }
        on(None);
    }

    /// The heavy programs get the flags in their lowering details only with the switch on (and
    /// are then the only ones whose rules, and so whose cache keys, differ); with it off a
    /// listed program's details are what they were, and a program the list does not name never
    /// gets them.
    #[test]
    fn fast_flags_reach_the_lowering_of_the_listed_programs_only() {
        assert_eq!(FAST_FLAGS.len(), 40);
        let on = |v| crate::emit::FAST_FLAGS_FOR_TEST.with(|c| c.set(v));
        on(Some(false));
        let before: Vec<Lowering> = FAST_FLAGS.iter().map(|&h| lowering_of(h)).collect();
        assert!(before.iter().all(|l| !l.fast_flags));
        on(Some(true));
        for (&h, was) in FAST_FLAGS.iter().zip(&before) {
            assert_eq!(lowering_of(h), Lowering { fast_flags: true, ..*was }, "{h:016x}");
        }
        assert!(!lowering_of(0).fast_flags);
        for &h in ROUNDED_POINT_SAMPLES.iter().chain(ALIKE) {
            assert!(!lowering_of(h).fast_flags, "{h:016x} is not listed");
        }
        on(None);
        assert!(!crate::emit::fast_flags(), "off unless the environment sets it");
    }

    /// Each program once per table: of a hash [`TABLE`], [`WHOLE`] or [`OWN_BARRIERS`] names
    /// twice only the first entry would be read, and a list that names one twice holds a copy
    /// meant for another program. ([`CODE`] may hold several stretches of one program's code.)
    /// The tables are grouped by program family, not sorted; lookups and [`rules_for`] do not
    /// depend on the order.
    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 18] = [
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("BOUNDED_SCALAR_READS", BOUNDED_SCALAR_READS.to_vec()),
            ("ROUNDED_POINT_SAMPLES", ROUNDED_POINT_SAMPLES.to_vec()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
            ("FAST_FLAGS", FAST_FLAGS.to_vec()),
            ("PLAIN_MUL", PLAIN_MUL.to_vec()),
            ("PLAIN_MUL_TRIM", PLAIN_MUL_TRIM.to_vec()),
            ("PLAIN_MUL_KEEP", PLAIN_MUL_KEEP.to_vec()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    #[test]
    fn ssr_pre_passes_run_whole_by_default() {
        assert!(ssr_wave_wide());
        for h in SSR_PRE_PASSES {
            assert!(WHOLE.iter().any(|e| e.0 == h && e.1 == Rule::WaveWide));
            assert_eq!(rule_of(h), Some(Rule::WaveWide), "{h:016x} runs whole by default");
        }
    }

    #[test]
    fn wave_wide_1691_rules_are_off_by_default() {
        assert!(!wave_wide_rules_on());
        for &h in WHOLE_1691 {
            assert_eq!(rule_of(h), None, "1691 WHOLE entry {h:016x} must be off by default");
        }
        for &h in IDLE_LDS_READS_1691 {
            assert!(
                !idle_lds_reads_of(h),
                "1691 IDLE_LDS_READS entry {h:016x} must be off by default"
            );
        }
    }

    #[test]
    fn plain_mul_levels_and_base_774() {
        use crate::emit::{PLAIN_MUL_FOR_TEST, PlainMul, parse_plain_mul};

        // Env parsing for all documented forms and fallback to Off.
        assert_eq!(parse_plain_mul(None), PlainMul::Off);
        assert_eq!(parse_plain_mul(Some("")), PlainMul::Off);
        assert_eq!(parse_plain_mul(Some("0")), PlainMul::Off);
        assert_eq!(parse_plain_mul(Some("1")), PlainMul::Base);
        assert_eq!(parse_plain_mul(Some(" 2 ")), PlainMul::Trim);
        assert_eq!(parse_plain_mul(Some("trim")), PlainMul::Trim);
        assert_eq!(parse_plain_mul(Some("TRIM")), PlainMul::Trim);
        assert_eq!(parse_plain_mul(Some("3")), PlainMul::All);
        assert_eq!(parse_plain_mul(Some("all")), PlainMul::All);
        assert_eq!(parse_plain_mul(Some("ALL")), PlainMul::All);
        assert_eq!(parse_plain_mul(Some("other")), PlainMul::Off);

        // Exact sizes, strict sort (required by binary_search), and pairwise disjointness.
        assert_eq!(PLAIN_MUL.len(), 774, "level 1 must stay the original 774 programs");
        assert_eq!(PLAIN_MUL.len() + PLAIN_MUL_TRIM.len() + PLAIN_MUL_KEEP.len(), 1000);
        for (name, slice) in [
            ("PLAIN_MUL", PLAIN_MUL),
            ("PLAIN_MUL_TRIM", PLAIN_MUL_TRIM),
            ("PLAIN_MUL_KEEP", PLAIN_MUL_KEEP),
        ] {
            assert!(slice.windows(2).all(|w| w[0] < w[1]), "{name} must be strictly sorted");
        }
        for &h in PLAIN_MUL_TRIM {
            assert!(PLAIN_MUL.binary_search(&h).is_err(), "{h:016x} in both PLAIN_MUL and TRIM");
            assert!(PLAIN_MUL_KEEP.binary_search(&h).is_err(), "{h:016x} in both TRIM and KEEP");
        }
        for &h in PLAIN_MUL_KEEP {
            assert!(PLAIN_MUL.binary_search(&h).is_err(), "{h:016x} in both PLAIN_MUL and KEEP");
        }

        // Key stateless evaluators moved into level 2 (Trim), while genuine temporal/exposure
        // shaders stay in Keep until level 3 (All).
        for &h in &[
            0x87e1_b24c_2ba5_f304u64, // PS_ResolveWaterSurface
            0x2de5_53a0_8b3f_5873,    // PS_ResolveDeferred_0
            0x982f_3ccc_d5c0_4294,    // CS_ReconstructRaymarchClassifiedNoAlpha
            0x5a51_983c_7d66_607b,    // CS_IrradianceCache_ShadeVerify
            0xa53a_7977_fe76_2268,    // CS_IrradianceCache_Shade
            0x2fe0_7814_6e70_45ff,    // CS_Primary_Shade
            0xba8d_7e91_86d1_3c60,    // CS_Primary_ShadeVerify
            0x8cb2_7ccf_2d50_c606,    // CS_ScreenProbes_RadianceSpatialFilter
            0xa5dc_db5a_b74b_eaeb,    // CS_RaytracingResolve_*
        ] {
            assert!(PLAIN_MUL_TRIM.binary_search(&h).is_ok(), "{h:016x} expected in PLAIN_MUL_TRIM");
        }
        for &h in &[
            0x34fb_51b8_a031_2e82u64, // CS_ScreenProbes_TemporalResolve_ReflectiveCaustics
            0x7188_3e40_620a_567a,    // CS_TemporalResolve2_Opaque_FrameStatistics
            0x00fa_e014_69d3_945d,    // PS_CalculateExposure
        ] {
            assert!(PLAIN_MUL_KEEP.binary_search(&h).is_ok(), "{h:016x} expected in PLAIN_MUL_KEEP");
        }

        let set = |m| PLAIN_MUL_FOR_TEST.with(|c| c.set(m));

        // Level 0 (Off): none enabled.
        set(Some(PlainMul::Off));
        assert!(PLAIN_MUL.iter().all(|&h| !lowering_of(h).plain_mul));
        assert!(PLAIN_MUL_TRIM.iter().all(|&h| !lowering_of(h).plain_mul));
        assert!(PLAIN_MUL_KEEP.iter().all(|&h| !lowering_of(h).plain_mul));

        // Level 1 (Base): exact original 774 only.
        set(Some(PlainMul::Base));
        assert!(PLAIN_MUL.iter().all(|&h| lowering_of(h).plain_mul));
        assert!(PLAIN_MUL_TRIM.iter().all(|&h| !lowering_of(h).plain_mul));
        assert!(PLAIN_MUL_KEEP.iter().all(|&h| !lowering_of(h).plain_mul));
        assert!(!lowering_of(0).plain_mul);

        // Level 2 (Trim): Base + Trim; Keep still guarded.
        set(Some(PlainMul::Trim));
        assert!(PLAIN_MUL.iter().all(|&h| lowering_of(h).plain_mul));
        assert!(PLAIN_MUL_TRIM.iter().all(|&h| lowering_of(h).plain_mul));
        assert!(PLAIN_MUL_KEEP.iter().all(|&h| !lowering_of(h).plain_mul));
        assert!(!lowering_of(0).plain_mul);

        // Level 3 (All): all 1,000 enabled; unlisted still off.
        set(Some(PlainMul::All));
        assert!(PLAIN_MUL.iter().all(|&h| lowering_of(h).plain_mul));
        assert!(PLAIN_MUL_TRIM.iter().all(|&h| lowering_of(h).plain_mul));
        assert!(PLAIN_MUL_KEEP.iter().all(|&h| lowering_of(h).plain_mul));
        assert!(!lowering_of(0).plain_mul);

        set(None);
        assert_eq!(crate::emit::plain_mul(), PlainMul::Off, "off by default");
    }
}
