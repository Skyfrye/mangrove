//! Our own compiled shaders in place of the translator's output, chosen by
//! the title program's hash (the binding contract: `shaders/replace/README.md`).
//!
//! The replacements come from ([`source`]), in turn:
//! - the folder `LARP_SHADER_REPLACE=<folder>` names (`0` or `off`: none at
//!   all), for the harness and development runs;
//! - else the set the program carries ([`set_embedded`]): what its build
//!   compiled from `shaders/replace` (`apps/larp/build.rs`), so a program
//!   needs no folder beside it and never runs another build's;
//! - else (a program built without the sources) the first that exists of
//!   `shader-replace` in the executable's folder, `bin\shader-replace` in
//!   it (a distribution's layout) and `..\..\shader-replace` from it (the
//!   build tree: the executable is `target\<target>\<profile>\larp.exe`,
//!   and the build compiles the replacements into `target\shader-replace`).
//!
//! `larp run` and `translate` stop at their start, with the folders they
//! looked for, when there is none or it cannot be read ([`open`]): the
//! programs the layer runs are those with their replacements. One line says
//! which source was read and how many files it had. A folder named while the
//! program carries a set of its own is told against that set (a line when
//! they differ: a folder of another build, or of a diagnostics build).
//!
//! `LARP_SHADER_REPLACE_SKIP=<hash>[.<stage>],...` leaves the named replacements of the
//! source out, one by one, and keeps the rest ([`skip_list`]).
//!
//! Variants. A source may also hold `<hash>.<stage>.dxil.<tag>`: the same program built
//! another way (`apps/larp/build.rs`, `VARIANTS`). [`variant_tags`] says which tags the
//! switches ask for; the first asked tag a program has takes the place of its plain
//! `.dxil`, under the plain name, and every other variant is dropped before anything
//! else reads the set ([`pick`]). With no switch set the set is the plain files, the
//! same names and bytes, so the digest and the log are those of a source without variants.
//! The tags: `lamp-mean` (`LARP_LAMP_MEAN=1`), `lamp-tile` (`LARP_LAMP_TILE=1`) and
//! `lamp-mean-tile` (both), of the lamp shadow atlas' filters b1eb5db361c10621 and
//! c07823591d4c66c0 (their heads say what each changes). Both are off unless set: each
//! departs from the console code and changes the picture.
//! `hair-vbuffer`, `deferred-textured`, `dof-composite` (each its own `LARP_REPLACE_*` switch, or
//! `LARP_REPLACE_EXTRA=1` for the three): hand-written pixel replacements with no plain form
//! ([`EXTRA_VARIANTS`]).
//! `VODKA_VARIANTS` (each its own `LARP_REPLACE_*` switch, or `LARP_REPLACE_VODKA=1` for all 13):
//! hand-written shader replacements ported from skuza-oss/vodka v0.8.1 (da4549a), GPL-3.0, with no
//! plain form (off unless switched on).
//! `raybin-match` (`LARP_RAYBIN_MATCH=1`, off unless set): the ray binning program's two per-bin
//! count loops are one WaveMatch each ([`EXTRA_VARIANTS`]).
//! `rt-walk-cap` (`LARP_RT_WALK_CAP=1`, off unless set): the six GI probe gathers' candidate
//! walks stop after 4096 candidates ([`WALK_CAP_TAG`]).
//! `bound` (`LARP_REPLACE_BOUND=1`, off unless set): skuza-oss/vodka v0.8.1's versions of four
//! computes with vodka's binding layouts, root constant views, root raw views and one-view tables
//! of table entries in place of the table lists ([`BOUND_TAG`], [`Bound`]). The switch wins over
//! `LARP_SHADER_REPLACE_SKIP` for those four.
//!
//! `LARP_SUN_LEAF_ALPHA=1` puts the leaf variants in the place of the sun shadow programs'
//! containers ([`sun_leaf_alpha`], [`overlay`]): off unless set, and then the set in use is
//! the one build 49 had, file for file.
//!
//! A source holds `<hash>.<stage>.dxil`: the 16 hex digits the layer
//! prints for a program, and `vertex`, `pixel`, `compute` or `mesh`. Only
//! the code is replaced: the translation still runs (or comes from the
//! shader cache, which therefore never holds a replacement) and its
//! [`HostShader`] is kept, its `dxil` swapped for the file's bytes. So a
//! replacement binds a subset of what the translation binds; that is
//! checked against the container's `PSV0` at the program's first use.
//!
//! The source is read once per process, at [`open`]; every file is checked
//! then and a file that is not a usable container is refused with one
//! line, the same for a folder's file and a carried one. A refused file,
//! or a replacement whose bindings the host does not declare, leaves the
//! translation in place.
//!
//! Beside a container, `<hash>.<stage>.views` declares the structure views
//! the replacement traces with ray queries ([`View`]): what the translation
//! of a program in `sites::TABLE` declares when its walk is substituted, for
//! a program whose walk is not. [`apply`] adds them to the translation's
//! interface. A view declared with `positions` also has its top level's
//! instance array and the pool of the triangles' positions (`crate::rt`) and
//! the counters (`u252`) bound, for the replacement's position reads. A
//! `heap` line says the replacement also traces structures it picks from the
//! view heap by index, which the layer shows in their slots (`crate::rt`
//! "heap slots").
//!
//! A program that does not translate has no interface to take. Its
//! replacement comes with `<hash>.<stage>.interface` ([`Interface`]): the
//! interface is made from the console's layout and that file
//! ([`without_translation`]).

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use larp_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, is_rtas_slot};
use larp_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, TABLE_CBV_SPACE,
    USER_DATA_SPACE, USER_GROUP_BASE, UserData,
};
use larp_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw,
    /// structured), 6 to 9 UAV (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// Whether the resource is a `RaytracingAccelerationStructure` (DXIL
    /// resource kind 16, in the records of `PSV0` version 1 and later; a raw
    /// SRV by its type).
    structure: bool,
    /// Its DXIL resource kind (1 a 1D texture, 2 a 2D one, 10 a typed buffer,
    /// 11 a raw one, ...), in the records of `PSV0` version 1 and later.
    resource_kind: Option<u32>,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_RTAS + k> space1` is the one the title's view names that begins
/// at dword `dword` of the descriptor table at root parameter `slot`, as the
/// translation of a substituted walk declares it (`emit::sites`: root SRV
/// `SLOT_RTAS + k` and a user-data dword of kind `USER_RTAS + k` naming the
/// table and dword, which the shader does not read).
///
/// With `positions` (the word after the dword): also the root UAVs
/// `u<SLOT_INSTANCES + k> space1`, the instance array of that top level,
/// `u<SLOT_POOL> space1`, the pool of the bottom levels' copies of their
/// triangles' positions, and `u<SLOT_RT_COUNTS> space1`, the counters the
/// replacement adds to (`crate::rt::POSITION_COUNTS_AT`), all read only but
/// the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// A usable file of the source.
struct File {
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Vec<u8>,
    /// Whether the file's digest was wrong (zero: compiled without
    /// validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    /// The structure views its `.views` file declares (none without one).
    views: Vec<View>,
    /// Its `.views` file has a `heap` line: it picks structures from the view heap.
    heap: bool,
    /// Its `.views` file's `user <index> group-base` line: user-data dword
    /// `index` is the number of its first thread group in x
    /// (`USER_GROUP_BASE`), which a dispatch in parts sets (`crate::indirect`
    /// `OVER_MORE`); for a translated program whose translation has none (a
    /// two-dimensional one).
    group_base: Option<u32>,
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
    /// The binding layout of a bound form (`<hash>.<stage>.dxil.bound`, [`BOUND_TAG`]): what it
    /// binds in place of the translation's table lists.
    bound: Option<&'static Bound>,
}

/// The usable files of the source, or why it was not read.
static SET: OnceLock<Result<HashMap<(String, &'static str), File>, String>> = OnceLock::new();

/// The replacements the program carries (`apps/larp/build.rs`): file names and contents.
static EMBEDDED: OnceLock<&'static [(&'static str, &'static [u8])]> = OnceLock::new();

/// Gives the layer the replacement shaders the program carries: each file its build made
/// (`<hash>.<stage>.dxil`, `.views`, `.interface`) by name. Called by the program at its
/// start, before [`open`] and [`digest`]; a later call is ignored. An empty set is none.
pub fn set_embedded(files: &'static [(&'static str, &'static [u8])]) {
    let _ = EMBEDDED.set(files);
}

/// The program's carried set, when it has one.
fn embedded() -> Option<&'static [(&'static str, &'static [u8])]> {
    EMBEDDED.get().copied().filter(|files| !files.is_empty())
}

/// The leaf variants the program carries (`apps/larp/build.rs`): the sun shadow programs
/// compiled with the alpha test of `shaders/replace/sun_leaf_alpha.hlsli`, by the name of
/// the container each takes the place of.
static EMBEDDED_LEAF: OnceLock<&'static [(&'static str, &'static [u8])]> = OnceLock::new();

/// Gives the layer the leaf variants the program carries. Called beside [`set_embedded`];
/// a later call is ignored. They are used only with [`sun_leaf_alpha`].
pub fn set_embedded_leaf(files: &'static [(&'static str, &'static [u8])]) {
    let _ = EMBEDDED_LEAF.set(files);
}

/// `LARP_SUN_LEAF_ALPHA=1` (or `on`, `true`), read once: the sun's ray-traced shadows test a
/// see-through triangle's own texture (`shaders/replace/sun_leaf_alpha.hlsli`, ported from
/// zeldapkmn/larp), so leaves and gratings shadow by their cut-out and not as whole
/// triangles. Off unless set: it departs from the console's shadows (it also adds shadow
/// the console's sun code does not cast), and off the set in use, its digest and so the
/// pipelines' names are what they were without the variants.
fn sun_leaf_alpha() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(std::env::var("LARP_SUN_LEAF_ALPHA").ok().as_deref()))
}

/// Whether a switch's text turns it on: `1`, `on` or `true`; anything else, or unset, is off.
fn switch_on(text: Option<&str>) -> bool {
    text.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
}

/// The folder of a set's leaf variants: `leaf` in a folder source (the build writes them to
/// `target\shader-replace\leaf`; a source's own folders are not its files), and the name
/// a carried variant is shown under.
const LEAF: &str = "leaf";

/// The leaf variants that go with `source`: the carried ones for the carried set, the files
/// of `leaf` in a folder (none when it has no such folder).
fn leaf_entries(source: &Source) -> Vec<Entry> {
    match source {
        Source::Embedded(_) => EMBEDDED_LEAF
            .get()
            .copied()
            .unwrap_or_default()
            .iter()
            .map(|&(name, bytes)| Entry {
                name: name.to_owned(),
                path: Path::new(BUILT_IN).join(LEAF).join(name),
                bytes: Ok(Cow::Borrowed(bytes)),
            })
            .collect(),
        Source::Folder { dir, .. } => {
            entries(&Source::Folder { dir: dir.join(LEAF), named: false }).unwrap_or_default()
        }
    }
}

/// Puts each of `variants` in the place of the file of `entries` with its name (its bytes
/// and where it is said to be); a variant with no such file (left out by the skip list, or
/// not in the source) is not used, and no file is added. The number put in place.
fn overlay(entries: &mut [Entry], variants: Vec<Entry>) -> usize {
    let mut placed = 0;
    for v in variants {
        if let Some(e) = entries.iter_mut().find(|e| e.name == v.name) {
            e.path = v.path;
            e.bytes = v.bytes;
            placed += 1;
        }
    }
    placed
}

/// Where the replacements come from ([`source`]).
enum Source {
    /// A folder: `LARP_SHADER_REPLACE`'s (`named`), or one found beside the executable.
    Folder { dir: PathBuf, named: bool },
    /// The set the program carries ([`set_embedded`]).
    Embedded(&'static [(&'static str, &'static [u8])]),
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Folder { dir, named: true } => write!(f, "the folder {} (LARP_SHADER_REPLACE)", dir.display()),
            Source::Folder { dir, named: false } => write!(f, "the folder {} (found beside the program)", dir.display()),
            Source::Embedded(_) => f.write_str("the program's own set (built in)"),
        }
    }
}

/// Where a carried file is said to be, in the log: `[built in]\<name>`.
const BUILT_IN: &str = "[built in]";

/// A file of a source: its name, where it is (for the log) and its bytes, or why they could
/// not be read.
struct Entry {
    name: String,
    path: PathBuf,
    bytes: Result<Cow<'static, [u8]>, String>,
}

impl Entry {
    fn extension(&self) -> Option<&str> {
        Path::new(&self.name).extension().and_then(|e| e.to_str())
    }

    /// Its bytes as text (a `.views` or `.interface` file).
    fn text(&self) -> Result<&str, String> {
        let bytes = self.bytes.as_deref().map_err(|why| why.to_owned())?;
        std::str::from_utf8(bytes).map_err(|e| format!("unreadable: {e}"))
    }
}

/// A switch of the process's, by the rule of [`switch_on`] (`1`, `on` or `true`; the same rule as
/// `LARP_SUN_LEAF_ALPHA`, so that `no` or a mistyped value does not turn a filter on).
fn env_on(name: &str) -> bool {
    switch_on(std::env::var(name).ok().as_deref())
}

/// The variant tags asked for, most wanted first (the module's comment, "Variants"), for
/// `LARP_LAMP_MEAN` as `mean` and `LARP_LAMP_TILE` as `tile`. None with both off.
fn tags_for(mean: bool, tile: bool) -> &'static [&'static str] {
    match (mean, tile) {
        (true, true) => &["lamp-mean-tile", "lamp-mean", "lamp-tile"],
        (true, false) => &["lamp-mean"],
        (false, true) => &["lamp-tile"],
        (false, false) => &[],
    }
}

/// `LARP_LAMP_MEAN` and `LARP_LAMP_TILE`, read once.
fn lamp_switches() -> (bool, bool) {
    static ASKED: OnceLock<(bool, bool)> = OnceLock::new();
    *ASKED.get_or_init(|| (env_on("LARP_LAMP_MEAN"), env_on("LARP_LAMP_TILE")))
}

/// The tag of the water volume's column variant: `submerged-columns` of 926c46bab3b86bd6 (the
/// submerged volume's transmission), taken with `LARP_SUBMERGED_COLUMNS=1` (off unless set). Its
/// source's head says what it changes: each volume column written once a frame, by the group that
/// owns it, in place of the column under the group's depth-vote winner (larp-more-better #90 via
/// recompdev/tequila 57a9b9c, GPL-3.0-or-later).
const COLUMNS_TAG: &str = "submerged-columns";

/// The tag of the GI probe gathers' capped candidate walks: `rt-walk-cap` of 3592426e3e9142d8,
/// 36f04a4ed0ad1d9b, 3d121c93c7f9a057, a74a0746279f960d, aeb93e0888250bd3 and b58eb3ca6ee46427,
/// taken with `LARP_RT_WALK_CAP=1` (off unless set). Each walk stops after 4096 candidates in place
/// of the title's 2^32 - 1, so a broken or huge structure cannot keep the card past the driver's
/// timeout; a ray with more candidates ends as the title's stop ends it (ka1qux/clancy-larp
/// 8dbcd461 capped one of them; GPL-3.0).
const WALK_CAP_TAG: &str = "rt-walk-cap";

/// The variants chosen one switch each, beyond the lamp, column and walk-cap ones: (tag, switch).
/// Each is off unless its switch is set; a program has at most one of them (the cap's rule).
/// - `raybin-match` (`LARP_RAYBIN_MATCH=1`): 6d7fe7745ab9c6d8's two per-bin count loops as one
///   WaveMatch each (cixxwastaken/larp-rtx b5e183f85c, after clancy-larp 4ff0c31a, GPL-3.0).
/// - `hair-vbuffer`, `deferred-textured`, `dof-composite` (`LARP_REPLACE_HAIR_VBUFFER`,
///   `LARP_REPLACE_DEFERRED_TEXTURED`, `LARP_REPLACE_DOF_COMPOSITE`, or all three by `LARP_REPLACE_EXTRA`):
///   hand-written pixel replacements of 2d0cace65bc05bb2, 43e24028d4a1faef and 456f02b52910aabc; no plain
///   source, so without the switch the translation runs (kaix777/kaixabank 5319211ef3, GPL-3.0).
const EXTRA_VARIANTS: [(&str, &str); 4] = [
    ("raybin-match", "LARP_RAYBIN_MATCH"),
    ("hair-vbuffer", "LARP_REPLACE_HAIR_VBUFFER"),
    ("deferred-textured", "LARP_REPLACE_DEFERRED_TEXTURED"),
    ("dof-composite", "LARP_REPLACE_DOF_COMPOSITE"),
];

/// Hand-written replacement variants ported from skuza-oss/vodka v0.8.1 (`da4549a`), GPL-3.0:
/// `(tag, env_switch)`. None has a plain `.dxil` form, so without its own `LARP_REPLACE_*` switch
/// (or `LARP_REPLACE_VODKA=1` for all of them) the translation runs.
const VODKA_VARIANTS: &[(&str, &str)] = &[
    ("formula-op", "LARP_REPLACE_FORMULA_OP"),
    ("vol-froxel-16", "LARP_REPLACE_VOL_FROXEL_16"),
    ("water-trans-tiled", "LARP_REPLACE_WATER_TRANS_TILED"),
    ("deferred-stdnc", "LARP_REPLACE_DEFERRED_STDNC"),
    ("foliage-gbuffer", "LARP_REPLACE_FOLIAGE_GBUFFER"),
    ("foliage-skin-gbuffer", "LARP_REPLACE_FOLIAGE_SKIN_GBUFFER"),
    ("ped-mesh-decal", "LARP_REPLACE_PED_MESH_DECAL"),
    ("ped-mesh-tangent", "LARP_REPLACE_PED_MESH_TANGENT"),
    ("tiled-light-1d7b", "LARP_REPLACE_TILED_LIGHT_1D7B"),
    ("tiled-light-23f7", "LARP_REPLACE_TILED_LIGHT_23F7"),
    ("tiled-light-25eb", "LARP_REPLACE_TILED_LIGHT_25EB"),
    ("tiled-light-72c7", "LARP_REPLACE_TILED_LIGHT_72C7"),
    ("dof-tile-vs", "LARP_REPLACE_DOF_TILE_VS"),
];

/// The tag of the bound forms: skuza-oss/vodka v0.8.1's (da4549a, GPL-3.0) versions of four computes,
/// taken with `LARP_REPLACE_BOUND=1` (off unless set). Each binds by vodka's layout ([`Bound`],
/// [`BOUND_LAYOUTS`]) in place of the table lists our hand versions read: the tables' constant views
/// as root constant views, their constant-offset raw buffers as root raw views, their other views
/// and UAVs as one-view tables. Their sources are `shaders/replace/bound/<hash>.compute.hlsli`,
/// which the plain sources include under `LARP_REPLACE_BOUND` (`apps/larp/build.rs`, `VARIANTS`).
/// `LARP_SHADER_REPLACE_SKIP` does not leave them out: the switch asks for them by name
/// ([`is_bound`]).
const BOUND_TAG: &str = "bound";

/// The programs with a bound form and their binding layouts, compiled in: (hash, stage, name,
/// vodka's `.cbvs`, `.srvs`, `.tsrvs`, `.tuavs`), from `shaders/replace/bound/` (skuza-oss/vodka
/// v0.8.1, da4549a, GPL-3.0).
const BOUND_LAYOUTS: [(&str, &str, &str, [&str; 4]); 4] = [
    (
        "f0c91b4d2578f5bf",
        "compute",
        "CS_GenerateMaterialMasks",
        [
            include_str!("../../../shaders/replace/bound/f0c91b4d2578f5bf.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/f0c91b4d2578f5bf.compute.srvs"),
            include_str!("../../../shaders/replace/bound/f0c91b4d2578f5bf.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/f0c91b4d2578f5bf.compute.tuavs"),
        ],
    ),
    (
        "2dc364df5d3278b8",
        "compute",
        "CS_FinalGather_0_1_1_0",
        [
            include_str!("../../../shaders/replace/bound/2dc364df5d3278b8.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/2dc364df5d3278b8.compute.srvs"),
            include_str!("../../../shaders/replace/bound/2dc364df5d3278b8.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/2dc364df5d3278b8.compute.tuavs"),
        ],
    ),
    (
        "940c2635dc1312f4",
        "compute",
        "CS_FinalGather_1_1_1_0",
        [
            include_str!("../../../shaders/replace/bound/940c2635dc1312f4.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/940c2635dc1312f4.compute.srvs"),
            include_str!("../../../shaders/replace/bound/940c2635dc1312f4.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/940c2635dc1312f4.compute.tuavs"),
        ],
    ),
    (
        "34fb51b8a0312e82",
        "compute",
        "ScreenProbes_Temporal",
        [
            include_str!("../../../shaders/replace/bound/34fb51b8a0312e82.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/34fb51b8a0312e82.compute.srvs"),
            include_str!("../../../shaders/replace/bound/34fb51b8a0312e82.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/34fb51b8a0312e82.compute.tuavs"),
        ],
    ),
];

/// More bound forms, ours (`LARP_REPLACE_BOUND_MORE`, off unless set, independent of
/// `LARP_REPLACE_BOUND`): the tester-profile translations of the next heaviest computes, decompiled and
/// rebound by vodka's layout ([`Bound`]), the same arithmetic in the same order: the tables' constant
/// views as root constant views read at fixed rows (no bias rows), their raw buffers read at fixed
/// offsets as root raw views, their views and UAVs as one-view tables; the rest of what they read stays
/// on the table lists. Named `<hash>.compute.dxil.bound` as vodka's ([`BOUND_TAG`]); which switch
/// takes a bound form is by its program ([`bound_asked`]). Sources `shaders/replace/bound/`
/// (`apps/larp/build.rs`, `VARIANTS`); made by `victory-local/shaders-bound3/ll2bound.py`.
const BOUND_MORE_LAYOUTS: [(&str, &str, &str, [&str; 4]); BOUND_MORE] = [
    (
        "8bbcbda6008eaa37",
        "compute",
        "Gather_Classified_2",
        [
            include_str!("../../../shaders/replace/bound/8bbcbda6008eaa37.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/8bbcbda6008eaa37.compute.srvs"),
            include_str!("../../../shaders/replace/bound/8bbcbda6008eaa37.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/8bbcbda6008eaa37.compute.tuavs"),
        ],
    ),
    (
        "776d835da5ffa646",
        "compute",
        "Gather_Classified_18",
        [
            include_str!("../../../shaders/replace/bound/776d835da5ffa646.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/776d835da5ffa646.compute.srvs"),
            include_str!("../../../shaders/replace/bound/776d835da5ffa646.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/776d835da5ffa646.compute.tuavs"),
        ],
    ),
    (
        "577248728544d74b",
        "compute",
        "the fog's apply",
        [
            include_str!("../../../shaders/replace/bound/577248728544d74b.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/577248728544d74b.compute.srvs"),
            include_str!("../../../shaders/replace/bound/577248728544d74b.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/577248728544d74b.compute.tuavs"),
        ],
    ),
    (
        "be6ce5d849d51127",
        "compute",
        "CS_ShadowRenderTiledCascadesCB",
        [
            include_str!("../../../shaders/replace/bound/be6ce5d849d51127.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/be6ce5d849d51127.compute.srvs"),
            include_str!("../../../shaders/replace/bound/be6ce5d849d51127.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/be6ce5d849d51127.compute.tuavs"),
        ],
    ),
];

/// How many programs [`BOUND_MORE_LAYOUTS`] has.
const BOUND_MORE: usize = 4;

/// Those of [`BOUND_MORE_LAYOUTS`] `LARP_REPLACE_BOUND_MORE=1` leaves out, taken only when the switch names
/// them ([`more_named`]): not compared with their translations (be6c's translation and both our forms of it
/// end the shader-diff harness' WARP worker while they run).
const BOUND_MORE_NAMED_ONLY: &[&str] = &["be6ce5d849d51127"];

/// Bound4 batch 1 (`LARP_REPLACE_BOUND4=all|1|hash,hash`, off unless set, independent of
/// `LARP_REPLACE_BOUND` and `LARP_REPLACE_BOUND_MORE`): the next heaviest unbound compute
/// shaders, mechanically decompiled from their tester-profile translations and rebound by
/// vodka's layout ([`Bound`]), each proven 0-ULP bit-exact on WARP across 4 seeds (wave-32
/// emulated for `731a39171b568298`).
const BOUND4: usize = 53;

const BOUND4_LAYOUTS: [(&str, &str, &str, [&str; 4]); BOUND4] = [
    (
        "2f03a2df10503cef",
        "compute",
        "CS_DepthProcessingHBO",
        [
            include_str!("../../../shaders/replace/bound/2f03a2df10503cef.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/2f03a2df10503cef.compute.srvs"),
            include_str!("../../../shaders/replace/bound/2f03a2df10503cef.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/2f03a2df10503cef.compute.tuavs"),
        ],
    ),
    (
        "bad01f53f53248e5",
        "compute",
        "CS_MaterialTilesInitial",
        [
            include_str!("../../../shaders/replace/bound/bad01f53f53248e5.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/bad01f53f53248e5.compute.srvs"),
            include_str!("../../../shaders/replace/bound/bad01f53f53248e5.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/bad01f53f53248e5.compute.tuavs"),
        ],
    ),
    (
        "731a39171b568298",
        "compute",
        "CS_IndirectApplyDiffusionInScattering_HeatHaze",
        [
            include_str!("../../../shaders/replace/bound/731a39171b568298.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/731a39171b568298.compute.srvs"),
            include_str!("../../../shaders/replace/bound/731a39171b568298.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/731a39171b568298.compute.tuavs"),
        ],
    ),
    (
        "fd46520032208bed",
        "compute",
        "CS_ComputeLuminanceBilateralGrid",
        [
            include_str!("../../../shaders/replace/bound/fd46520032208bed.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/fd46520032208bed.compute.srvs"),
            include_str!("../../../shaders/replace/bound/fd46520032208bed.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/fd46520032208bed.compute.tuavs"),
        ],
    ),
    (
        "117143a278e9a631",
        "compute",
        "CS_ScreenSpaceBentConesCheckerboard",
        [
            include_str!("../../../shaders/replace/bound/117143a278e9a631.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/117143a278e9a631.compute.srvs"),
            include_str!("../../../shaders/replace/bound/117143a278e9a631.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/117143a278e9a631.compute.tuavs"),
        ],
    ),
    (
        "71883e40620a567a",
        "compute",
        "CS_TemporalResolve2_Opaque_FrameStatistics",
        [
            include_str!("../../../shaders/replace/bound/71883e40620a567a.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/71883e40620a567a.compute.srvs"),
            include_str!("../../../shaders/replace/bound/71883e40620a567a.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/71883e40620a567a.compute.tuavs"),
        ],
    ),
    (
        "9938c251a313fe28",
        "compute",
        "CS_SkyRadianceCache",
        [
            include_str!("../../../shaders/replace/bound/9938c251a313fe28.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/9938c251a313fe28.compute.srvs"),
            include_str!("../../../shaders/replace/bound/9938c251a313fe28.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/9938c251a313fe28.compute.tuavs"),
        ],
    ),
    (
        "cabb87599722e59a",
        "compute",
        "cabb87599722e59a",
        [
            include_str!("../../../shaders/replace/bound/cabb87599722e59a.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/cabb87599722e59a.compute.srvs"),
            include_str!("../../../shaders/replace/bound/cabb87599722e59a.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/cabb87599722e59a.compute.tuavs"),
        ],
    ),
    (
        "cb6adcc6da2613ff",
        "compute",
        "CS_ScreenProbes_EvaluateRayRequests_RayBinning",
        [
            include_str!("../../../shaders/replace/bound/cb6adcc6da2613ff.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/cb6adcc6da2613ff.compute.srvs"),
            include_str!("../../../shaders/replace/bound/cb6adcc6da2613ff.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/cb6adcc6da2613ff.compute.tuavs"),
        ],
    ),
    (
        "5cf00dc39042edaf",
        "compute",
        "CS_GenerateShadowMasks_Checkerboard_NoHair",
        [
            include_str!("../../../shaders/replace/bound/5cf00dc39042edaf.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/5cf00dc39042edaf.compute.srvs"),
            include_str!("../../../shaders/replace/bound/5cf00dc39042edaf.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/5cf00dc39042edaf.compute.tuavs"),
        ],
    ),
    (
        "ddff4833d895caf0",
        "compute",
        "CS_InverseFFT_X",
        [
            include_str!("../../../shaders/replace/bound/ddff4833d895caf0.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/ddff4833d895caf0.compute.srvs"),
            include_str!("../../../shaders/replace/bound/ddff4833d895caf0.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/ddff4833d895caf0.compute.tuavs"),
        ],
    ),
    (
        "0c028454b58543f0",
        "compute",
        "CS_ShadowUnifiedClearRaster",
        [
            include_str!("../../../shaders/replace/bound/0c028454b58543f0.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/0c028454b58543f0.compute.srvs"),
            include_str!("../../../shaders/replace/bound/0c028454b58543f0.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/0c028454b58543f0.compute.tuavs"),
        ],
    ),
    (
        "68029c67dca01425",
        "compute",
        "CS_GenerateDiffusionMask",
        [
            include_str!("../../../shaders/replace/bound/68029c67dca01425.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/68029c67dca01425.compute.srvs"),
            include_str!("../../../shaders/replace/bound/68029c67dca01425.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/68029c67dca01425.compute.tuavs"),
        ],
    ),
    (
        "8dd8d739047fe557",
        "compute",
        "CS_GenerateShaderBinOffsets",
        [
            include_str!("../../../shaders/replace/bound/8dd8d739047fe557.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/8dd8d739047fe557.compute.srvs"),
            include_str!("../../../shaders/replace/bound/8dd8d739047fe557.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/8dd8d739047fe557.compute.tuavs"),
        ],
    ),
    (
        "f1eff11f31566a6e",
        "compute",
        "CS_GpuSorting_Sort",
        [
            include_str!("../../../shaders/replace/bound/f1eff11f31566a6e.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/f1eff11f31566a6e.compute.srvs"),
            include_str!("../../../shaders/replace/bound/f1eff11f31566a6e.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/f1eff11f31566a6e.compute.tuavs"),
        ],
    ),
    (
        "2dc602192abf6288",
        "compute",
        "CS_InitDepthPyramid3x3",
        [
            include_str!("../../../shaders/replace/bound/2dc602192abf6288.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/2dc602192abf6288.compute.srvs"),
            include_str!("../../../shaders/replace/bound/2dc602192abf6288.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/2dc602192abf6288.compute.tuavs"),
        ],
    ),
    (
        "cf7a9d328289d2a8",
        "compute",
        "CS_SkyRadianceCache_Camera_Gather",
        [
            include_str!("../../../shaders/replace/bound/cf7a9d328289d2a8.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/cf7a9d328289d2a8.compute.srvs"),
            include_str!("../../../shaders/replace/bound/cf7a9d328289d2a8.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/cf7a9d328289d2a8.compute.tuavs"),
        ],
    ),
    (
        "ceb5eb68cd99cb07",
        "compute",
        "CS_MinTimestepReduce",
        [
            include_str!("../../../shaders/replace/bound/ceb5eb68cd99cb07.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/ceb5eb68cd99cb07.compute.srvs"),
            include_str!("../../../shaders/replace/bound/ceb5eb68cd99cb07.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/ceb5eb68cd99cb07.compute.tuavs"),
        ],
    ),
    (
        "11276d0c8bbe180a",
        "compute",
        "CS_RayPrePass_Water_SSR",
        [
            include_str!("../../../shaders/replace/bound/11276d0c8bbe180a.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/11276d0c8bbe180a.compute.srvs"),
            include_str!("../../../shaders/replace/bound/11276d0c8bbe180a.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/11276d0c8bbe180a.compute.tuavs"),
        ],
    ),
    (
        "4a1a6cda9de2974b",
        "compute",
        "CS_Primary_ShadeCopy",
        [
            include_str!("../../../shaders/replace/bound/4a1a6cda9de2974b.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/4a1a6cda9de2974b.compute.srvs"),
            include_str!("../../../shaders/replace/bound/4a1a6cda9de2974b.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/4a1a6cda9de2974b.compute.tuavs"),
        ],
    ),
    (
        "93cbd0fbe56c13e3",
        "compute",
        "CS_BloomDownsampleKaris",
        [
            include_str!("../../../shaders/replace/bound/93cbd0fbe56c13e3.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/93cbd0fbe56c13e3.compute.srvs"),
            include_str!("../../../shaders/replace/bound/93cbd0fbe56c13e3.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/93cbd0fbe56c13e3.compute.tuavs"),
        ],
    ),
    (
        "565cc0b38920b229",
        "compute",
        "CS_2GBufFixupAndClearTemp",
        [
            include_str!("../../../shaders/replace/bound/565cc0b38920b229.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/565cc0b38920b229.compute.srvs"),
            include_str!("../../../shaders/replace/bound/565cc0b38920b229.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/565cc0b38920b229.compute.tuavs"),
        ],
    ),
    (
        "2da4beb386509b77",
        "compute",
        "CS_AlphTransmissionPrefilterMip",
        [
            include_str!("../../../shaders/replace/bound/2da4beb386509b77.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/2da4beb386509b77.compute.srvs"),
            include_str!("../../../shaders/replace/bound/2da4beb386509b77.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/2da4beb386509b77.compute.tuavs"),
        ],
    ),
    (
        "11bbed94ee7a3243",
        "compute",
        "CS_ReconstructSurfaces",
        [
            include_str!("../../../shaders/replace/bound/11bbed94ee7a3243.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/11bbed94ee7a3243.compute.srvs"),
            include_str!("../../../shaders/replace/bound/11bbed94ee7a3243.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/11bbed94ee7a3243.compute.tuavs"),
        ],
    ),
    (
        "0e90505eff274aa4",
        "compute",
        "CS_ProjDecalClassify",
        [
            include_str!("../../../shaders/replace/bound/0e90505eff274aa4.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/0e90505eff274aa4.compute.srvs"),
            include_str!("../../../shaders/replace/bound/0e90505eff274aa4.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/0e90505eff274aa4.compute.tuavs"),
        ],
    ),
    (
        "4e65e4280be47b4b",
        "compute",
        "CS_DownsampleFarDistanceTargetDepth",
        [
            include_str!("../../../shaders/replace/bound/4e65e4280be47b4b.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/4e65e4280be47b4b.compute.srvs"),
            include_str!("../../../shaders/replace/bound/4e65e4280be47b4b.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/4e65e4280be47b4b.compute.tuavs"),
        ],
    ),
    (
        "6697dff15287e544",
        "compute",
        "CS_GatherRaymarchedLocalLightsClassified16",
        [
            include_str!("../../../shaders/replace/bound/6697dff15287e544.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/6697dff15287e544.compute.srvs"),
            include_str!("../../../shaders/replace/bound/6697dff15287e544.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/6697dff15287e544.compute.tuavs"),
        ],
    ),
    (
        "3cf39f4495b908d0",
        "compute",
        "3cf39f4495b908d0",
        [
            include_str!("../../../shaders/replace/bound/3cf39f4495b908d0.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/3cf39f4495b908d0.compute.srvs"),
            include_str!("../../../shaders/replace/bound/3cf39f4495b908d0.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/3cf39f4495b908d0.compute.tuavs"),
        ],
    ),
    (
        "7168dd781ca7efb9",
        "compute",
        "CS_RayPrePass_Opaque_SSR",
        [
            include_str!("../../../shaders/replace/bound/7168dd781ca7efb9.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/7168dd781ca7efb9.compute.srvs"),
            include_str!("../../../shaders/replace/bound/7168dd781ca7efb9.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/7168dd781ca7efb9.compute.tuavs"),
        ],
    ),
    (
        "5c6224a6bc3a4066",
        "compute",
        "CS_AlphaTransmissionDepthTileGenerationMip1",
        [
            include_str!("../../../shaders/replace/bound/5c6224a6bc3a4066.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/5c6224a6bc3a4066.compute.srvs"),
            include_str!("../../../shaders/replace/bound/5c6224a6bc3a4066.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/5c6224a6bc3a4066.compute.tuavs"),
        ],
    ),
    (
        "84cab312955c0693",
        "compute",
        "CS_BloomDownsampleKarisWithOpticalMask",
        [
            include_str!("../../../shaders/replace/bound/84cab312955c0693.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/84cab312955c0693.compute.srvs"),
            include_str!("../../../shaders/replace/bound/84cab312955c0693.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/84cab312955c0693.compute.tuavs"),
        ],
    ),
    (
        "f8425d3c03df62a0",
        "compute",
        "CS_MatMulAlignedOperation",
        [
            include_str!("../../../shaders/replace/bound/f8425d3c03df62a0.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/f8425d3c03df62a0.compute.srvs"),
            include_str!("../../../shaders/replace/bound/f8425d3c03df62a0.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/f8425d3c03df62a0.compute.tuavs"),
        ],
    ),
    (
        "66d8f8f6a74feddb",
        "compute",
        "CS_ScreenProbes_GenerateRayBins",
        [
            include_str!("../../../shaders/replace/bound/66d8f8f6a74feddb.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/66d8f8f6a74feddb.compute.srvs"),
            include_str!("../../../shaders/replace/bound/66d8f8f6a74feddb.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/66d8f8f6a74feddb.compute.tuavs"),
        ],
    ),
    (
        "e6d8226a6870f577",
        "compute",
        "CS_CacheScreenSpaceRadiance",
        [
            include_str!("../../../shaders/replace/bound/e6d8226a6870f577.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/e6d8226a6870f577.compute.srvs"),
            include_str!("../../../shaders/replace/bound/e6d8226a6870f577.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/e6d8226a6870f577.compute.tuavs"),
        ],
    ),
    (
        "c7feccae4e01e454",
        "compute",
        "CS_Gather_Classified_0",
        [
            include_str!("../../../shaders/replace/bound/c7feccae4e01e454.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/c7feccae4e01e454.compute.srvs"),
            include_str!("../../../shaders/replace/bound/c7feccae4e01e454.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/c7feccae4e01e454.compute.tuavs"),
        ],
    ),
    (
        "f1bebc473f4923fc",
        "compute",
        "CS_IntegrateDiffusion",
        [
            include_str!("../../../shaders/replace/bound/f1bebc473f4923fc.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/f1bebc473f4923fc.compute.srvs"),
            include_str!("../../../shaders/replace/bound/f1bebc473f4923fc.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/f1bebc473f4923fc.compute.tuavs"),
        ],
    ),
    (
        "f64bac83df2ea939",
        "compute",
        "CS_CompositeSimDataIntoOutputTexture0110",
        [
            include_str!("../../../shaders/replace/bound/f64bac83df2ea939.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/f64bac83df2ea939.compute.srvs"),
            include_str!("../../../shaders/replace/bound/f64bac83df2ea939.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/f64bac83df2ea939.compute.tuavs"),
        ],
    ),
    (
        "51e19585b4753814",
        "compute",
        "CS_MotionBlurDownSampleWithVBD",
        [
            include_str!("../../../shaders/replace/bound/51e19585b4753814.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/51e19585b4753814.compute.srvs"),
            include_str!("../../../shaders/replace/bound/51e19585b4753814.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/51e19585b4753814.compute.tuavs"),
        ],
    ),
    (
        "3d002bca51069e01",
        "compute",
        "CS_AlphaTransmissionBlurGaussianX",
        [
            include_str!("../../../shaders/replace/bound/3d002bca51069e01.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/3d002bca51069e01.compute.srvs"),
            include_str!("../../../shaders/replace/bound/3d002bca51069e01.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/3d002bca51069e01.compute.tuavs"),
        ],
    ),
    (
        "04be1ad677ff1627",
        "compute",
        "CS_GenerateDiffusionHierarchy_Upscale",
        [
            include_str!("../../../shaders/replace/bound/04be1ad677ff1627.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/04be1ad677ff1627.compute.srvs"),
            include_str!("../../../shaders/replace/bound/04be1ad677ff1627.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/04be1ad677ff1627.compute.tuavs"),
        ],
    ),
    (
        "17e736204a05a105",
        "compute",
        "CS_ScreenProbes_PrefilterRadianceMips",
        [
            include_str!("../../../shaders/replace/bound/17e736204a05a105.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/17e736204a05a105.compute.srvs"),
            include_str!("../../../shaders/replace/bound/17e736204a05a105.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/17e736204a05a105.compute.tuavs"),
        ],
    ),
    (
        "754e38ca2378a43e",
        "compute",
        "CS_Texture2DMipmap4_RG",
        [
            include_str!("../../../shaders/replace/bound/754e38ca2378a43e.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/754e38ca2378a43e.compute.srvs"),
            include_str!("../../../shaders/replace/bound/754e38ca2378a43e.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/754e38ca2378a43e.compute.tuavs"),
        ],
    ),
    (
        "63381c3250b287fa",
        "compute",
        "CS_SpatialFilter_Std",
        [
            include_str!("../../../shaders/replace/bound/63381c3250b287fa.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/63381c3250b287fa.compute.srvs"),
            include_str!("../../../shaders/replace/bound/63381c3250b287fa.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/63381c3250b287fa.compute.tuavs"),
        ],
    ),
    (
        "d3e5b737ea7cc150",
        "compute",
        "CS_ClusterLightsWorldSpace",
        [
            include_str!("../../../shaders/replace/bound/d3e5b737ea7cc150.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/d3e5b737ea7cc150.compute.srvs"),
            include_str!("../../../shaders/replace/bound/d3e5b737ea7cc150.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/d3e5b737ea7cc150.compute.tuavs"),
        ],
    ),
    (
        "cad2edef5ecea3ba",
        "compute",
        "CS_Transmission",
        [
            include_str!("../../../shaders/replace/bound/cad2edef5ecea3ba.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/cad2edef5ecea3ba.compute.srvs"),
            include_str!("../../../shaders/replace/bound/cad2edef5ecea3ba.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/cad2edef5ecea3ba.compute.tuavs"),
        ],
    ),
    (
        "b233a46eb9e0afed",
        "compute",
        "CS_CombineFacingCountWithConstantNearPlaneContribution_NotSubmerged_884c9fcd_Wra",
        [
            include_str!("../../../shaders/replace/bound/b233a46eb9e0afed.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/b233a46eb9e0afed.compute.srvs"),
            include_str!("../../../shaders/replace/bound/b233a46eb9e0afed.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/b233a46eb9e0afed.compute.tuavs"),
        ],
    ),
    (
        "03e3e26783a5799b",
        "compute",
        "CS_RayBudgeting_Cull_RayBinning",
        [
            include_str!("../../../shaders/replace/bound/03e3e26783a5799b.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/03e3e26783a5799b.compute.srvs"),
            include_str!("../../../shaders/replace/bound/03e3e26783a5799b.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/03e3e26783a5799b.compute.tuavs"),
        ],
    ),
    (
        "f753697c1c03772b",
        "compute",
        "CS_AlphaTransmissionBlurGaussianY",
        [
            include_str!("../../../shaders/replace/bound/f753697c1c03772b.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/f753697c1c03772b.compute.srvs"),
            include_str!("../../../shaders/replace/bound/f753697c1c03772b.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/f753697c1c03772b.compute.tuavs"),
        ],
    ),
    (
        "5d113aa6830760b6",
        "compute",
        "CS_ClassifyWeatheringTiles",
        [
            include_str!("../../../shaders/replace/bound/5d113aa6830760b6.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/5d113aa6830760b6.compute.srvs"),
            include_str!("../../../shaders/replace/bound/5d113aa6830760b6.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/5d113aa6830760b6.compute.tuavs"),
        ],
    ),
    (
        "a929109552ce1e84",
        "compute",
        "CS_WaterTransmittanceOpticalDepthProcessing",
        [
            include_str!("../../../shaders/replace/bound/a929109552ce1e84.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/a929109552ce1e84.compute.srvs"),
            include_str!("../../../shaders/replace/bound/a929109552ce1e84.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/a929109552ce1e84.compute.tuavs"),
        ],
    ),
    (
        "cfd83392ec9ae408",
        "compute",
        "CS_Primary_GatherCopy",
        [
            include_str!("../../../shaders/replace/bound/cfd83392ec9ae408.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/cfd83392ec9ae408.compute.srvs"),
            include_str!("../../../shaders/replace/bound/cfd83392ec9ae408.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/cfd83392ec9ae408.compute.tuavs"),
        ],
    ),
    (
        "2666062bd7f4c95d",
        "compute",
        "CS_ScatterOperation",
        [
            include_str!("../../../shaders/replace/bound/2666062bd7f4c95d.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/2666062bd7f4c95d.compute.srvs"),
            include_str!("../../../shaders/replace/bound/2666062bd7f4c95d.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/2666062bd7f4c95d.compute.tuavs"),
        ],
    ),
    (
        "5741294cf872ffb9",
        "compute",
        "CS_ShadowRevealTilesInitial",
        [
            include_str!("../../../shaders/replace/bound/5741294cf872ffb9.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/5741294cf872ffb9.compute.srvs"),
            include_str!("../../../shaders/replace/bound/5741294cf872ffb9.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/5741294cf872ffb9.compute.tuavs"),
        ],
    ),
];

/// Bound4 batch 2 (`LARP_REPLACE_BOUND4_CARD=all|1|hash,hash`, off unless set, independent of
/// `LARP_REPLACE_BOUND`, `LARP_REPLACE_BOUND_MORE` and `LARP_REPLACE_BOUND4`): heavy compute
/// shaders WARP could not run (or blocked by multi-exit loops / double ops), proven 0-ULP
/// bit-exact across 4 seeds on the real RTX 5080 (single-dispatch) or WARP (`6f22`, `0a5e`).
/// `be6ce5d849d51127` (also proven 0-ULP across 4 seeds on the RTX 5080) lives in
/// [`BOUND_MORE_LAYOUTS`] and is enabled alongside these 13 by `LARP_REPLACE_BOUND4_CARD`.
const BOUND4_CARD: usize = 13;

const BOUND4_CARD_LAYOUTS: [(&str, &str, &str, [&str; 4]); BOUND4_CARD] = [
    (
        "6f225b641c5b0708",
        "compute",
        "CS_TransmissionVolumetrics_Tiled_LocalLights",
        [
            include_str!("../../../shaders/replace/bound/6f225b641c5b0708.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/6f225b641c5b0708.compute.srvs"),
            include_str!("../../../shaders/replace/bound/6f225b641c5b0708.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/6f225b641c5b0708.compute.tuavs"),
        ],
    ),
    (
        "982f3cccd5c04294",
        "compute",
        "CS_ReconstructRaymarchClassifiedNoAlpha",
        [
            include_str!("../../../shaders/replace/bound/982f3cccd5c04294.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/982f3cccd5c04294.compute.srvs"),
            include_str!("../../../shaders/replace/bound/982f3cccd5c04294.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/982f3cccd5c04294.compute.tuavs"),
        ],
    ),
    (
        "c89f7bd38af4f529",
        "compute",
        "CS_SceneColorTemporalResolveDualOutputDOFAware",
        [
            include_str!("../../../shaders/replace/bound/c89f7bd38af4f529.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/c89f7bd38af4f529.compute.srvs"),
            include_str!("../../../shaders/replace/bound/c89f7bd38af4f529.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/c89f7bd38af4f529.compute.tuavs"),
        ],
    ),
    (
        "488b12f581b37bfc",
        "compute",
        "CS_Disocclusion",
        [
            include_str!("../../../shaders/replace/bound/488b12f581b37bfc.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/488b12f581b37bfc.compute.srvs"),
            include_str!("../../../shaders/replace/bound/488b12f581b37bfc.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/488b12f581b37bfc.compute.tuavs"),
        ],
    ),
    (
        "922e1d0ee1e19a85",
        "compute",
        "CS_ShadowRenderTiledCascadesAlphaCB",
        [
            include_str!("../../../shaders/replace/bound/922e1d0ee1e19a85.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/922e1d0ee1e19a85.compute.srvs"),
            include_str!("../../../shaders/replace/bound/922e1d0ee1e19a85.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/922e1d0ee1e19a85.compute.tuavs"),
        ],
    ),
    (
        "9a33a94e28209a2f",
        "compute",
        "CS_TemporalResolve2_Water",
        [
            include_str!("../../../shaders/replace/bound/9a33a94e28209a2f.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/9a33a94e28209a2f.compute.srvs"),
            include_str!("../../../shaders/replace/bound/9a33a94e28209a2f.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/9a33a94e28209a2f.compute.tuavs"),
        ],
    ),
    (
        "804b342cb4b9d1e9",
        "compute",
        "CS_ShadowRenderTiledMiscCB",
        [
            include_str!("../../../shaders/replace/bound/804b342cb4b9d1e9.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/804b342cb4b9d1e9.compute.srvs"),
            include_str!("../../../shaders/replace/bound/804b342cb4b9d1e9.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/804b342cb4b9d1e9.compute.tuavs"),
        ],
    ),
    (
        "0a5ecfee6b79e13b",
        "compute",
        "CS_GenerateShadowMasks_HairOnly",
        [
            include_str!("../../../shaders/replace/bound/0a5ecfee6b79e13b.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/0a5ecfee6b79e13b.compute.srvs"),
            include_str!("../../../shaders/replace/bound/0a5ecfee6b79e13b.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/0a5ecfee6b79e13b.compute.tuavs"),
        ],
    ),
    (
        "ffdb43445541c981",
        "compute",
        "CS_ScreenProbes_GenerateShaderBins",
        [
            include_str!("../../../shaders/replace/bound/ffdb43445541c981.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/ffdb43445541c981.compute.srvs"),
            include_str!("../../../shaders/replace/bound/ffdb43445541c981.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/ffdb43445541c981.compute.tuavs"),
        ],
    ),
    (
        "2809db6c31de483d",
        "compute",
        "CS_GenerateRayBinOffsets",
        [
            include_str!("../../../shaders/replace/bound/2809db6c31de483d.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/2809db6c31de483d.compute.srvs"),
            include_str!("../../../shaders/replace/bound/2809db6c31de483d.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/2809db6c31de483d.compute.tuavs"),
        ],
    ),
    (
        "9d1d228b02e56a96",
        "compute",
        "CS_GenerateRayBinOffsets",
        [
            include_str!("../../../shaders/replace/bound/9d1d228b02e56a96.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/9d1d228b02e56a96.compute.srvs"),
            include_str!("../../../shaders/replace/bound/9d1d228b02e56a96.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/9d1d228b02e56a96.compute.tuavs"),
        ],
    ),
    (
        "00167d58cc5a78d7",
        "compute",
        "CS_CopyLatestWindFieldForRenderingWithSmooth",
        [
            include_str!("../../../shaders/replace/bound/00167d58cc5a78d7.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/00167d58cc5a78d7.compute.srvs"),
            include_str!("../../../shaders/replace/bound/00167d58cc5a78d7.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/00167d58cc5a78d7.compute.tuavs"),
        ],
    ),
    (
        "ef05293f6107fc99",
        "compute",
        "CS_DensityShadowMapCheckerboard",
        [
            include_str!("../../../shaders/replace/bound/ef05293f6107fc99.compute.cbvs"),
            include_str!("../../../shaders/replace/bound/ef05293f6107fc99.compute.srvs"),
            include_str!("../../../shaders/replace/bound/ef05293f6107fc99.compute.tsrvs"),
            include_str!("../../../shaders/replace/bound/ef05293f6107fc99.compute.tuavs"),
        ],
    ),
];

/// Every bound form's program and layout: vodka's ([`BOUND_LAYOUTS`]), bound3
/// ([`BOUND_MORE_LAYOUTS`]), bound4 batch 1 ([`BOUND4_LAYOUTS`]), then bound4 batch 2
/// ([`BOUND4_CARD_LAYOUTS`]); [`bound_index`] counts in this order.
fn all_bound_layouts() -> impl Iterator<Item = &'static (&'static str, &'static str, &'static str, [&'static str; 4])> {
    BOUND_LAYOUTS
        .iter()
        .chain(BOUND_MORE_LAYOUTS.iter())
        .chain(BOUND4_LAYOUTS.iter())
        .chain(BOUND4_CARD_LAYOUTS.iter())
}

/// `LARP_REPLACE_BOUND`, read once ([`BOUND_TAG`]).
fn bound_switch() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| env_on("LARP_REPLACE_BOUND"))
}

/// The programs of [`BOUND_MORE_LAYOUTS`] `LARP_REPLACE_BOUND_MORE` asks for, read once
/// ([`more_named`]).
fn bound_more() -> &'static [String] {
    static ASKED: OnceLock<Vec<String>> = OnceLock::new();
    ASKED.get_or_init(|| more_named(std::env::var("LARP_REPLACE_BOUND_MORE").ok().as_deref()))
}

/// The programs of [`BOUND4_LAYOUTS`] `LARP_REPLACE_BOUND4` asks for, read once ([`bound4_named`]).
fn bound4() -> &'static [String] {
    static ASKED: OnceLock<Vec<String>> = OnceLock::new();
    ASKED.get_or_init(|| bound4_named(std::env::var("LARP_REPLACE_BOUND4").ok().as_deref()))
}

/// The programs of [`BOUND4_LAYOUTS`] a value of `LARP_REPLACE_BOUND4` asks for: every one for
/// `all` / `1` / `on` / `true`; else those it names, by hash or its first four or more hex digits,
/// separated by commas or spaces (`2f03,ddff`); none unset, `0`, `off`, or anything else.
fn bound4_named(text: Option<&str>) -> Vec<String> {
    if switch_on(text) || text.is_some_and(|v| v.trim().eq_ignore_ascii_case("all")) {
        return BOUND4_LAYOUTS.iter().map(|l| l.0.to_owned()).collect();
    }
    let names: Vec<String> = text
        .unwrap_or_default()
        .split([',', ' '])
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| p.len() >= 4 && p.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    BOUND4_LAYOUTS.iter().filter(|l| names.iter().any(|n| l.0.starts_with(n.as_str()))).map(|l| l.0.to_owned()).collect()
}

/// Whether `LARP_REPLACE_BOUND4` asks for any of batch 1's bound forms ([`bound4`]).
fn bound4_switch() -> bool {
    !bound4().is_empty()
}

/// The programs of batch 2 (`be6ce5d849d51127` + [`BOUND4_CARD_LAYOUTS`]) `LARP_REPLACE_BOUND4_CARD`
/// asks for, read once ([`bound4_card_named`]).
fn bound4_card() -> &'static [String] {
    static ASKED: OnceLock<Vec<String>> = OnceLock::new();
    ASKED.get_or_init(|| bound4_card_named(std::env::var("LARP_REPLACE_BOUND4_CARD").ok().as_deref()))
}

/// The programs of batch 2 (`be6ce5d849d51127` + [`BOUND4_CARD_LAYOUTS`]) a value of
/// `LARP_REPLACE_BOUND4_CARD` asks for: all 14 for `all` / `1` / `on` / `true`; else those it names
/// by hash or its first four or more hex digits, separated by commas or spaces (`be6c,6f22`); none
/// unset, `0`, `off`, or anything else.
fn bound4_card_named(text: Option<&str>) -> Vec<String> {
    let all = || {
        std::iter::once("be6ce5d849d51127").chain(BOUND4_CARD_LAYOUTS.iter().map(|l| l.0))
    };
    if switch_on(text) || text.is_some_and(|v| v.trim().eq_ignore_ascii_case("all")) {
        return all().map(str::to_owned).collect();
    }
    let names: Vec<String> = text
        .unwrap_or_default()
        .split([',', ' '])
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| p.len() >= 4 && p.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    all().filter(|h| names.iter().any(|n| h.starts_with(n.as_str()))).map(str::to_owned).collect()
}

/// Whether `LARP_REPLACE_BOUND4_CARD` asks for any of batch 2's bound forms ([`bound4_card`]).
fn bound4_card_switch() -> bool {
    !bound4_card().is_empty()
}

/// The programs of [`BOUND_MORE_LAYOUTS`] a value of `LARP_REPLACE_BOUND_MORE` asks for: every one but
/// [`BOUND_MORE_NAMED_ONLY`] for `1` (`on`, `true`); else those it names, by hash or its first four or
/// more digits, apart by commas (`8bbc,5772`); none unset, `0` or anything else.
fn more_named(text: Option<&str>) -> Vec<String> {
    if switch_on(text) {
        return BOUND_MORE_LAYOUTS.iter().filter(|l| !BOUND_MORE_NAMED_ONLY.contains(&l.0)).map(|l| l.0.to_owned()).collect();
    }
    let names: Vec<String> = text
        .unwrap_or_default()
        .split([',', ' '])
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| p.len() >= 4 && p.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    BOUND_MORE_LAYOUTS.iter().filter(|l| names.iter().any(|n| l.0.starts_with(n.as_str()))).map(|l| l.0.to_owned()).collect()
}

/// Whether `LARP_REPLACE_BOUND_MORE` asks for any of our bound forms ([`bound_more`]).
fn bound_more_switch() -> bool {
    !bound_more().is_empty()
}

/// Whether the switches ask for program `hash`'s bound form: batch 2 ([`BOUND4_CARD_LAYOUTS`] +
/// `be6ce5d849d51127`) when `b4_card` names it, batch 1 ([`BOUND4_LAYOUTS`]) when `b4` names it,
/// bound3 ([`BOUND_MORE_LAYOUTS`]) when `more` names it, every other one by `LARP_REPLACE_BOUND`.
fn bound_asked(hash: &str, bound: bool, more: &[String], b4: &[String], b4_card: &[String]) -> bool {
    if hash == "be6ce5d849d51127" {
        more.iter().any(|m| m == hash) || b4_card.iter().any(|m| m == hash)
    } else if BOUND4_CARD_LAYOUTS.iter().any(|l| l.0 == hash) {
        b4_card.iter().any(|m| m == hash)
    } else if BOUND4_LAYOUTS.iter().any(|l| l.0 == hash) {
        b4.iter().any(|m| m == hash)
    } else if BOUND_MORE_LAYOUTS.iter().any(|l| l.0 == hash) {
        more.iter().any(|m| m == hash)
    } else {
        bound
    }
}

/// `entries` without the bound forms ([`is_bound`]) the switches do not ask for ([`bound_asked`]),
/// before the variants are settled: such a program keeps its plain file, or its translation.
fn asked_bound(mut entries: Vec<Entry>, bound: bool, more: &[String], b4: &[String], b4_card: &[String]) -> Vec<Entry> {
    entries.retain(|e| {
        !is_bound(e) || key(&e.name, ".dxil.bound").is_some_and(|(hash, _, _)| bound_asked(&hash, bound, more, b4, b4_card))
    });
    entries
}

/// The end of the name of a sun pass' other form, beside the file it stands for: where the title fades from
/// one level of detail to the next it draws both into alternate pixels, and the surface nearer the sun
/// shades the other one's: a grid of dots plain DLSS leaves standing (the girder of an overpass). This form
/// takes the two as one surface (`LARP_SUN_ONE_SURFACE`, off by default).
const ONE_SURFACE_END: &str = ".onesurface";

/// The end of the name of a form with thread groups twice as high as its program's (8x8 for 8x4), two
/// waves of 32 in a group: `crate::draw` dispatches half the rows of groups ([`group_rows`]). The probe
/// history of the ray-traced light, second PC 12-23: 0.305 to 0.253 ms on the street, 0.273 to 0.225 at
/// the water, two runs each (`LARP_HIGH_GROUPS`, off by default).
const HIGH_GROUPS_END: &str = ".highgroups";

/// The forms asked for by a switch each (read once), in the place of the plain ones: `LARP_SUN_ONE_SURFACE`
/// for [`ONE_SURFACE_END`], `LARP_HIGH_GROUPS` for [`HIGH_GROUPS_END`].
fn forms_switch() -> [bool; 2] {
    static ASKED: OnceLock<[bool; 2]> = OnceLock::new();
    *ASKED.get_or_init(|| [env_on("LARP_SUN_ONE_SURFACE"), env_on("LARP_HIGH_GROUPS")])
}

/// The ends of the names of such forms, in the order of [`forms_switch`]. A file has one of them at most.
const FORM_ENDS: [&str; 2] = [ONE_SURFACE_END, HIGH_GROUPS_END];

/// [`one_form`] for each of [`FORM_ENDS`].
fn forms_taken(entries: Vec<Entry>, on: [bool; 2]) -> Vec<Entry> {
    FORM_ENDS.iter().zip(on).fold(entries, |e, (end, on)| one_form(e, end, on))
}

/// `entries` without the forms whose names end in `end`; with `on` each one's bytes in the place of the file
/// it stands for (`<hash>.<stage>.dxil`, or its bound form).
fn one_form(mut entries: Vec<Entry>, end: &str, on: bool) -> Vec<Entry> {
    let mut forms = Vec::new();
    entries.retain_mut(|e| {
        let Some(plain) = e.name.strip_suffix(end).filter(|n| n.contains(".dxil")) else { return true };
        forms.push(Entry { name: plain.to_owned(), path: e.path.with_extension(""), bytes: std::mem::replace(&mut e.bytes, Err(String::new())) });
        false
    });
    if on {
        overlay(&mut entries, forms);
    }
    entries
}

/// [`forms_taken`] for the set the program carries.
fn forms_taken_carried(set: &[(&'static str, &'static [u8])], on: [bool; 2]) -> Vec<(&'static str, &'static [u8])> {
    let form = |name: &str| {
        let asked = FORM_ENDS.iter().zip(on).filter(|f| f.1).map(|f| *f.0);
        asked.flat_map(|end| set.iter().filter(move |f| f.0.strip_suffix(end) == Some(name))).next()
    };
    set.iter()
        .filter(|c| !FORM_ENDS.iter().any(|end| c.0.ends_with(end)))
        .map(|c| (c.0, form(c.0).map_or(c.1, |f| f.1)))
        .collect()
}

/// How many of the title's rows of groups (`console`: its program's group size) one group of `dxil` holds,
/// for the forms of [`HIGH_GROUPS_END`]: read of the container itself, so that the rows are only dispatched
/// halved where such a form is what runs. 1 for every other program.
pub(crate) fn group_rows(dxil: &[u8], console: Option<[u32; 3]>) -> u32 {
    if !forms_switch()[1] {
        return 1;
    }
    rows_of(group_size(dxil), console)
}

/// [`group_rows`] of a program whose groups are `own`.
fn rows_of(own: Option<[u32; 3]>, console: Option<[u32; 3]>) -> u32 {
    match (own, console) {
        (Some([x, y, z]), Some([cx, cy, cz])) if x == cx && z == cz && cy > 0 && y == 2 * cy => 2,
        _ => 1,
    }
}

/// A compute container's thread group size, as its `PSV0` gives it (runtime info version 2, 48 bytes, and
/// later: the last three words of that version).
fn group_size(dxil: &[u8]) -> Option<[u32; 3]> {
    let c = Container::parse(dxil).ok()?;
    let psv = c.part(FourCC::PSV0)?.data;
    let word = |at: usize| Some(u32::from_le_bytes(psv.get(at..at + 4)?.try_into().ok()?));
    if word(0)? < 48 {
        return None;
    }
    Some([word(40)?, word(44)?, word(48)?])
}

/// Whether `e` is a bound form ([`BOUND_TAG`]): a file named `<hash>.<stage>.dxil.bound`, taken under
/// its plain name ([`pick`] keeps the path it was read from).
fn is_bound(e: &Entry) -> bool {
    e.path.extension().is_some_and(|x| x == BOUND_TAG)
}

/// A bound form's binding layout: what its program binds in place of the translation's table lists,
/// each from an entry (a descriptor of 8 dwords) of a table the title binds at a root parameter. Port
/// of skuza-oss/vodka v0.8.1 (da4549a) `File::cbvs`, `srvs`, `srv_shift_dword`, `tsrvs`, `tuavs`
/// and their checks, GPL-3.0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bound {
    /// Root constant views `b<register> space1` (vodka's `.cbvs`): (register, root parameter of the
    /// table, entry). The host binds each at its view's first byte, on 256 bytes (the program adds
    /// no bias).
    pub(crate) cbvs: Vec<(u8, u8, u32)>,
    /// Root raw views `t<register> space1` (`.srvs`): (register, root parameter, entry, the bytes
    /// the program reads of it at most). The host binds each on 16 bytes at or before its view, the
    /// bytes it begins early by in field `register - 128` of the shifts' dword.
    pub(crate) srvs: Vec<(u8, u8, u32, u32)>,
    /// The user-data dword of the raw views' shifts (`USER_PROMOTED_SRV_SHIFTS`): two bits a view,
    /// the bytes it begins early by over 4.
    pub(crate) shift: u32,
    /// One-view tables of views `t<register> space2` (`.tsrvs`): (register, root parameter, entry,
    /// shape: DXIL's resource kind, `| 0x80` for an unsigned one). The raw buffers among them are
    /// registers `0..` and read their shifts in field `15 - register`.
    pub(crate) tsrvs: Vec<(u8, u8, u32, u8)>,
    /// One-view tables of UAVs `u<register> space2` (`.tuavs`), likewise.
    pub(crate) tuavs: Vec<(u8, u8, u32, u8)>,
}

/// DXIL's resource kind of a raw buffer: the shape of a raw view in a [`Bound`] layout.
const SHAPE_RAW: u8 = 11;

/// The most one-view tables of UAVs a [`Bound`] layout declares (vodka's `MOST_TABLE_UAVS`).
const MOST_TABLE_UAVS: usize = 16;

impl Bound {
    /// The layout vodka's four files declare, checked: the raw views' and the raw buffers' shifts in
    /// one dword, fields apart, and the raw buffers registers `0..` (where the host's promoted views
    /// keep them, `pipeline::host`).
    fn of([cbvs, srvs, tsrvs, tuavs]: [&str; 4]) -> Result<Bound, String> {
        let cbvs = cbvs_of(cbvs).map_err(|why| format!(".cbvs: {why}"))?;
        let (shift, srvs) = srvs_of(srvs).map_err(|why| format!(".srvs: {why}"))?;
        let (table_shift, tsrvs) = tsrvs_of(tsrvs).map_err(|why| format!(".tsrvs: {why}"))?;
        let tuavs = tuavs_of(tuavs).map_err(|why| format!(".tuavs: {why}"))?;
        if table_shift.is_some_and(|t| t != shift) {
            return Err(format!(".srvs and .tsrvs disagree on the shifts' dword ({shift} and {})", table_shift.unwrap_or(0)));
        }
        let mut raw: Vec<u8> = tsrvs.iter().filter(|t| t.3 == SHAPE_RAW).map(|t| t.0).collect();
        raw.sort_unstable();
        if raw.iter().enumerate().any(|(n, &t)| usize::from(t) != n) {
            return Err(format!("raw table views at t{raw:?} space2, not registers 0 on"));
        }
        for &t in &raw {
            let root = larp_shader::emit::PROMOTED_SRV_BASE + (15 - t);
            if srvs.iter().any(|s| s.0 == root) {
                return Err(format!("t{root} space1 and raw t{t} space2 take the same shift bits"));
            }
        }
        Ok(Bound { cbvs, srvs, shift, tsrvs, tuavs })
    }

    /// Like [`Bound::of`], but permits any individual section (`.cbvs`, `.srvs`, `.tsrvs`, `.tuavs`)
    /// to be empty as long as the layout binds at least one resource overall. Used for [`BOUND4_LAYOUTS`]
    /// where smaller computes may have no root CBVs, no root SRVs, no table views, or no table UAVs.
    fn of_any([cbvs, srvs, tsrvs, tuavs]: [&str; 4]) -> Result<Bound, String> {
        let cbvs = cbvs_of_opt(cbvs, true).map_err(|why| format!(".cbvs: {why}"))?;
        let (shift, srvs) = srvs_of_opt(srvs, true).map_err(|why| format!(".srvs: {why}"))?;
        let (table_shift, tsrvs) = tsrvs_of_opt(tsrvs, true).map_err(|why| format!(".tsrvs: {why}"))?;
        let tuavs = tuavs_of_opt(tuavs, true).map_err(|why| format!(".tuavs: {why}"))?;
        if cbvs.is_empty() && srvs.is_empty() && tsrvs.is_empty() && tuavs.is_empty() {
            return Err("it declares no bound resources".to_owned());
        }
        if table_shift.is_some_and(|t| t != shift) {
            return Err(format!(".srvs and .tsrvs disagree on the shifts' dword ({shift} and {})", table_shift.unwrap_or(0)));
        }
        let mut raw: Vec<u8> = tsrvs.iter().filter(|t| t.3 == SHAPE_RAW).map(|t| t.0).collect();
        raw.sort_unstable();
        if raw.iter().enumerate().any(|(n, &t)| usize::from(t) != n) {
            return Err(format!("raw table views at t{raw:?} space2, not registers 0 on"));
        }
        for &t in &raw {
            let root = larp_shader::emit::PROMOTED_SRV_BASE + (15 - t);
            if srvs.iter().any(|s| s.0 == root) {
                return Err(format!("t{root} space1 and raw t{t} space2 take the same shift bits"));
            }
        }
        Ok(Bound { cbvs, srvs, shift, tsrvs, tuavs })
    }

    /// The raw buffers among the one-view tables of views: registers `0..raw_views`.
    pub(crate) fn raw_views(&self) -> u8 {
        self.tsrvs.iter().filter(|t| t.3 == SHAPE_RAW).count() as u8
    }

    /// The views and UAVs as the host binds promoted ones (`HostShader::promoted`).
    fn promoted(&self) -> larp_shader::emit::Promoted {
        let mut views: Vec<_> = self.tsrvs.iter().map(|&(t, slot, entry, _)| (t, slot, entry)).collect();
        let mut uavs: Vec<_> = self.tuavs.iter().map(|&(u, slot, entry, _)| (u, slot, entry)).collect();
        views.sort_unstable();
        uavs.sort_unstable();
        let raw_views = if views.is_empty() { 0 } else { self.raw_views() };
        larp_shader::emit::Promoted { views, uavs, samplers: Vec::new(), raw_views }
    }

    /// Whether the container's `bindings` are this layout's, register for register (vodka's
    /// `missing_promotion` and its check of registers the layout declares that the program does not
    /// bind): every root constant view from `b128` and raw view from `t128` in space1 and every view
    /// and UAV in space2 is the layout's, of its shape (by resource kind where the record has it;
    /// `PSV0` does not tell an unsigned view), and the program binds every one the layout declares.
    fn matches(&self, bindings: &[Binding]) -> Result<(), String> {
        use larp_shader::emit::{PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, PROMOTED_TABLE_SRV_SPACE};
        let shaped = |b: &Binding, shape: u8| {
            let kind = u32::from(shape & 0x7f);
            (b.kind == 4) == (kind == u32::from(SHAPE_RAW)) && b.resource_kind.is_none_or(|k| k == kind)
        };
        for b in bindings {
            let regs = b.lower..=b.upper;
            let all = |has: &dyn Fn(u32) -> bool| b.upper >= b.lower && b.upper - b.lower < 256 && regs.clone().all(has);
            let ok = match (b.space, b.kind) {
                (ROOT_CBV_SPACE, 2) if b.upper >= u32::from(PROMOTED_CBV_BASE) => {
                    all(&|r| self.cbvs.iter().any(|c| u32::from(c.0) == r))
                }
                (ROOT_CBV_SPACE, 4) if !b.structure && b.upper >= u32::from(PROMOTED_SRV_BASE) && b.lower < u32::from(SLOT_RTAS) => {
                    all(&|r| self.srvs.iter().any(|s| u32::from(s.0) == r))
                }
                (PROMOTED_TABLE_SRV_SPACE, 3 | 4) => all(&|r| self.tsrvs.iter().any(|t| u32::from(t.0) == r && shaped(b, t.3))),
                (PROMOTED_TABLE_SRV_SPACE, 6) => all(&|r| self.tuavs.iter().any(|u| u32::from(u.0) == r && shaped(b, u.3))),
                (PROMOTED_TABLE_SRV_SPACE, 5 | 7..=9) => false,
                _ => true,
            };
            if !ok {
                return Err(format!("it binds {b}, which its binding layout does not declare so"));
            }
        }
        let binds = |kind: &[u32], space: u32, r: u8| {
            bindings.iter().any(|b| kind.contains(&b.kind) && b.space == space && (b.lower..=b.upper).contains(&u32::from(r)))
        };
        let declared_unbound = self
            .cbvs
            .iter()
            .map(|c| (c.0, 'b', !binds(&[2], ROOT_CBV_SPACE, c.0), 1))
            .chain(self.srvs.iter().map(|s| (s.0, 't', !binds(&[4], ROOT_CBV_SPACE, s.0), 1)))
            .chain(self.tsrvs.iter().map(|t| (t.0, 't', !binds(&[3, 4], PROMOTED_TABLE_SRV_SPACE, t.0), 2)))
            .chain(self.tuavs.iter().map(|u| (u.0, 'u', !binds(&[6], PROMOTED_TABLE_SRV_SPACE, u.0), 2)))
            .find(|d| d.2);
        if let Some((r, class, _, space)) = declared_unbound {
            return Err(format!("its binding layout declares {class}{r} space{space}, which it does not bind"));
        }
        Ok(())
    }

    /// The layout for the log: `b<r>=<root parameter>/<entry>`, `t<r>=<root parameter>/<entry>/<bytes>`,
    /// and the tables' views and UAVs `t<r>s2=<root parameter>/<entry>` and `u<r>s2=...`.
    fn text(&self) -> String {
        let cbvs = self.cbvs.iter().map(|c| format!("b{}={}/{}", c.0, c.1, c.2));
        let srvs = self.srvs.iter().map(|s| format!("t{}={}/{}/{}", s.0, s.1, s.2, s.3));
        let tsrvs = self.tsrvs.iter().map(|t| format!("t{}s2={}/{}{}", t.0, t.1, t.2, if t.3 == SHAPE_RAW { "/raw" } else { "" }));
        let tuavs = self.tuavs.iter().map(|u| format!("u{}s2={}/{}", u.0, u.1, u.2));
        let all: Vec<String> = cbvs.chain(srvs).chain(tsrvs).chain(tuavs).collect();
        format!("shifts in dword {}: {}", self.shift, all.join(" "))
    }
}

/// The binding layout of program `hash` of `stage`'s bound form, parsed once; None for a program
/// without one ([`BOUND_LAYOUTS`]).
fn bound_layout(hash: &str, stage: &str) -> Option<&'static Result<Bound, String>> {
    static LAYOUTS: OnceLock<Vec<Result<Bound, String>>> = OnceLock::new();
    let layouts = LAYOUTS.get_or_init(|| {
        BOUND_LAYOUTS
            .iter()
            .chain(BOUND_MORE_LAYOUTS.iter())
            .map(|l| Bound::of(l.3))
            .chain(BOUND4_LAYOUTS.iter().map(|l| Bound::of_any(l.3)))
            .chain(BOUND4_CARD_LAYOUTS.iter().map(|l| Bound::of_any(l.3)))
            .collect()
    });
    all_bound_layouts().position(|l| l.0 == hash && l.1 == stage).map(|i| &layouts[i])
}

/// Root constant views a `.cbvs` file declares: `<b_reg> <table_slot> <entry>` a line, decimal (`#`
/// begins a comment), `b_reg` at least `PROMOTED_CBV_BASE` and each at most once. Port of skuza-oss/vodka
/// v0.8.1 (da4549a) `cbvs_of`, GPL-3.0.
fn cbvs_of(text: &str) -> Result<Vec<(u8, u8, u32)>, String> {
    cbvs_of_opt(text, false)
}

fn cbvs_of_opt(text: &str, allow_empty: bool) -> Result<Vec<(u8, u8, u32)>, String> {
    let mut out: Vec<(u8, u8, u32)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what} (expected `<b_reg> <table_slot> <entry>`)", n + 1);
        let words: Vec<u32> =
            line.split_whitespace().map(str::parse).collect::<Result<_, _>>().map_err(|_| bad("not three decimal numbers"))?;
        let &[b_reg, slot, entry] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        let b_reg = u8::try_from(b_reg)
            .ok()
            .filter(|&r| r >= larp_shader::emit::PROMOTED_CBV_BASE)
            .ok_or_else(|| bad("b_reg out of promoted CBV range"))?;
        let slot = u8::try_from(slot).map_err(|_| bad("root parameter slot out of range"))?;
        if out.iter().any(|&(r, _, _)| r == b_reg) {
            return Err(bad(&format!("root CBV b{b_reg} declared twice")));
        }
        out.push((b_reg, slot, entry));
    }
    if out.is_empty() && !allow_empty {
        return Err("it declares no root CBV".to_owned());
    }
    Ok(out)
}

/// Root raw views a `.srvs` file declares: `shift <user_data_dword>` once (the dword of the views'
/// shifts), and `<t_reg> <table_slot> <entry> <max_bytes>` a line, `t_reg` in `PROMOTED_SRV_BASE..
/// PROMOTED_SRV_BASE + 16`, `max_bytes` in `16..=65536`. Port of skuza-oss/vodka v0.8.1 (da4549a)
/// `srvs_of`, GPL-3.0.
fn srvs_of(text: &str) -> Result<(u32, Vec<(u8, u8, u32, u32)>), String> {
    srvs_of_opt(text, false)
}

fn srvs_of_opt(text: &str, allow_empty: bool) -> Result<(u32, Vec<(u8, u8, u32, u32)>), String> {
    let mut shift_dword: Option<u32> = None;
    let mut out: Vec<(u8, u8, u32, u32)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| {
            format!("line {}: {what} (expected `shift <dword>` or `<t_reg> <table_slot> <entry> <max_bytes>`)", n + 1)
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let ["shift", dw] = parts.as_slice() {
            let dw: u32 = dw.parse().map_err(|_| bad("shift dword not a decimal number"))?;
            if dw >= 32 {
                return Err(bad("shift dword out of range (< 32)"));
            }
            if shift_dword.replace(dw).is_some() {
                return Err(bad("shift dword declared twice"));
            }
            continue;
        }
        let words: Vec<u32> =
            parts.into_iter().map(str::parse).collect::<Result<_, _>>().map_err(|_| bad("not four decimal numbers"))?;
        let &[t_reg, slot, entry, max_bytes] = words.as_slice() else {
            return Err(bad("not four numbers"));
        };
        let base = larp_shader::emit::PROMOTED_SRV_BASE;
        let t_reg = u8::try_from(t_reg)
            .ok()
            .filter(|&r| r >= base && r < base + 16 && r < SLOT_RTAS)
            .ok_or_else(|| bad("t_reg out of promoted SRV range"))?;
        let slot = u8::try_from(slot).map_err(|_| bad("root parameter slot out of range"))?;
        if !(16..=0x1_0000).contains(&max_bytes) {
            return Err(bad("max_bytes out of range (16..=65536)"));
        }
        if out.iter().any(|&(r, _, _, _)| r == t_reg) {
            return Err(bad(&format!("root SRV t{t_reg} declared twice")));
        }
        out.push((t_reg, slot, entry, max_bytes));
    }
    if out.is_empty() && !allow_empty {
        return Err("it declares no root SRV".to_owned());
    }
    let shift = match shift_dword {
        Some(s) => s,
        None if allow_empty && out.is_empty() => 0,
        None => return Err("missing `shift <dword>` line".to_owned()),
    };
    Ok((shift, out))
}

/// The shape a `.tsrvs` or `.tuavs` file names: DXIL's resource kind, `| 0x80` for an unsigned view.
/// A typed buffer UAV too (not in vodka's: ours, `LARP_REPLACE_BOUND_MORE`; the translations promote
/// them as they do texture UAVs, `larp_shader::emit::promote`).
fn shape_of(name: &str, uav: bool) -> Option<u8> {
    Some(match name {
        "raw" if !uav => SHAPE_RAW,
        "buf" => 10,
        "bufu" => 10 | 0x80,
        "tex1d" => 1,
        "tex1du" => 1 | 0x80,
        "tex2d" => 2,
        "tex2du" => 2 | 0x80,
        "tex3d" => 4,
        "tex3du" => 4 | 0x80,
        "texcube" if !uav => 5,
        "tex1darray" => 6,
        "tex2darray" => 7,
        "tex2darrayu" => 7 | 0x80,
        _ => return None,
    })
}

/// One-view tables of views a `.tsrvs` file declares (space2): an optional `shift <dword>`, and
/// `<t_reg> <table_slot> <entry> <shape>` a line, a raw one's `t_reg` below 16. Port of skuza-oss/vodka
/// v0.8.1 (da4549a) `tsrvs_of`, GPL-3.0.
fn tsrvs_of(text: &str) -> Result<(Option<u32>, Vec<(u8, u8, u32, u8)>), String> {
    tsrvs_of_opt(text, false)
}

fn tsrvs_of_opt(text: &str, allow_empty: bool) -> Result<(Option<u32>, Vec<(u8, u8, u32, u8)>), String> {
    let mut shift_dword: Option<u32> = None;
    let mut out: Vec<(u8, u8, u32, u8)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| {
            format!("line {}: {what} (expected `shift <dword>` or `<t_reg> <table_slot> <entry> <shape>`)", n + 1)
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let ["shift", dw] = parts.as_slice() {
            let dw: u32 = dw.parse().map_err(|_| bad("shift dword not a decimal number"))?;
            if dw >= 32 {
                return Err(bad("shift dword out of range (< 32)"));
            }
            if shift_dword.replace(dw).is_some() {
                return Err(bad("shift dword declared twice"));
            }
            continue;
        }
        let &[t_s, slot_s, entry_s, shape_s] = parts.as_slice() else {
            return Err(bad("expected four tokens"));
        };
        let t_reg: u8 = t_s.parse().map_err(|_| bad("t_reg out of range"))?;
        let slot: u8 = slot_s.parse().map_err(|_| bad("root parameter slot out of range"))?;
        let entry: u32 = entry_s.parse().map_err(|_| bad("entry index out of range"))?;
        let shape = shape_of(shape_s, false).ok_or_else(|| bad("unknown SRV shape"))?;
        if shape == SHAPE_RAW && t_reg >= 16 {
            return Err(bad("raw table SRV t_reg must be < 16"));
        }
        if out.iter().any(|&(r, _, _, _)| r == t_reg) {
            return Err(bad(&format!("table SRV t{t_reg} space2 declared twice")));
        }
        out.push((t_reg, slot, entry, shape));
    }
    if out.is_empty() && !allow_empty {
        return Err("it declares no table SRV".to_owned());
    }
    Ok((shift_dword, out))
}

/// One-view tables of texture (and typed buffer) UAVs a `.tuavs` file declares (space2): `<u_reg> <table_slot> <entry>
/// <shape>` a line, at most [`MOST_TABLE_UAVS`]. Port of skuza-oss/vodka v0.8.1 (da4549a) `tuavs_of`,
/// GPL-3.0.
fn tuavs_of(text: &str) -> Result<Vec<(u8, u8, u32, u8)>, String> {
    tuavs_of_opt(text, false)
}

fn tuavs_of_opt(text: &str, allow_empty: bool) -> Result<Vec<(u8, u8, u32, u8)>, String> {
    let mut out: Vec<(u8, u8, u32, u8)> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what} (expected `<u_reg> <table_slot> <entry> <shape>`)", n + 1);
        let parts: Vec<&str> = line.split_whitespace().collect();
        let &[u_s, slot_s, entry_s, shape_s] = parts.as_slice() else {
            return Err(bad("expected four tokens"));
        };
        let u_reg: u8 = u_s.parse().map_err(|_| bad("u_reg out of range"))?;
        let slot: u8 = slot_s.parse().map_err(|_| bad("root parameter slot out of range"))?;
        let entry: u32 = entry_s.parse().map_err(|_| bad("entry index out of range"))?;
        let shape = shape_of(shape_s, true).ok_or_else(|| bad("unknown UAV shape"))?;
        if out.iter().any(|&(r, _, _, _)| r == u_reg) {
            return Err(bad(&format!("table UAV u{u_reg} space2 declared twice")));
        }
        out.push((u_reg, slot, entry, shape));
    }
    if out.is_empty() && !allow_empty {
        return Err("it declares no table UAV".to_owned());
    }
    if out.len() > MOST_TABLE_UAVS {
        return Err(format!("it declares {} table UAVs, more than {MOST_TABLE_UAVS}", out.len()));
    }
    Ok(out)
}

/// [`tags_for`] the lamp switches, then [`COLUMNS_TAG`] when `columns` and [`WALK_CAP_TAG`] when
/// `walk_cap` (no program has two kinds).
fn tags_with(mean: bool, tile: bool, columns: bool, walk_cap: bool) -> Vec<&'static str> {
    let mut tags = tags_for(mean, tile).to_vec();
    if columns {
        tags.push(COLUMNS_TAG);
    }
    if walk_cap {
        tags.push(WALK_CAP_TAG);
    }
    tags
}

/// The variant of the four shadow-ray programs that do not translate (002e93a6cc2aa355, 0e64f14fae060d04,
/// 96ccb14ef981fd85, dbdbf36298727135: `CS_TraceShadowRays_*` and `TraceShadowRays_FullAdaptive`) without ray
/// queries: under software ray tracing (`LARP_SOFT_RT` set when the files are read: the launcher sets it for a card
/// without DXR tier 1.1, `autoset.rs`) each ray misses, and their structure views are not bound ([`NO_QUERY_PROGRAMS`]).
/// With the plain files such a card refused their pipelines (the query) and their translation does not exist, so
/// the four passes were dropped every frame and the shadow masks they write left as they were (the GTX 1660 Ti
/// tester, build 61, 12-20).
const NO_QUERY_TAG: &str = "no-query";

/// The programs with a [`NO_QUERY_TAG`] variant.
const NO_QUERY_PROGRAMS: [&str; 4] = ["002e93a6cc2aa355", "0e64f14fae060d04", "96ccb14ef981fd85", "dbdbf36298727135"];

/// Whether program `hash` runs its [`NO_QUERY_TAG`] variant (chosen when the files are read).
fn no_query(hash: &str) -> bool {
    NO_QUERY_PROGRAMS.contains(&hash) && variant_tags().contains(&NO_QUERY_TAG)
}

/// `LARP_RT_WALK_CAP`, read once ([`WALK_CAP_TAG`]).
fn walk_cap_switch() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| env_on("LARP_RT_WALK_CAP"))
}

/// `LARP_SUBMERGED_COLUMNS`, read once ([`COLUMNS_TAG`]).
fn columns_switch() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| env_on("LARP_SUBMERGED_COLUMNS"))
}

/// [`tags_with`] the process's switches.
fn variant_tags() -> &'static [&'static str] {
    static TAGS: OnceLock<Vec<&'static str>> = OnceLock::new();
    TAGS.get_or_init(|| {
        let (mean, tile) = lamp_switches();
        let mut tags = tags_with(mean, tile, columns_switch(), walk_cap_switch());
        let all = env_on("LARP_REPLACE_EXTRA");
        tags.extend(EXTRA_VARIANTS.iter().enumerate().filter(|&(i, (_, switch))| (all && i > 0) || env_on(switch)).map(|(_, (tag, _))| *tag));
        let vodka_all = env_on("LARP_REPLACE_VODKA");
        tags.extend(VODKA_VARIANTS.iter().filter(|(_, switch)| vodka_all || env_on(switch)).map(|(tag, _)| *tag));
        if larp_shader::emit::sites::soft_rt() {
            tags.push(NO_QUERY_TAG);
        }
        if bound_switch() || bound_more_switch() || bound4_switch() || bound4_card_switch() {
            tags.push(BOUND_TAG);
        }
        tags
    })
}

/// The plain name and the tag of a variant's name (`<hash>.<stage>.dxil.<tag>`, a tag of
/// [`tags_with`]'s, [`EXTRA_VARIANTS`] or [`VODKA_VARIANTS`]; any other name is no variant).
fn variant_of(name: &str) -> Option<(&str, &str)> {
    let at = name.find(".dxil.")?;
    let tag = &name[at + ".dxil.".len()..];
    (tags_with(true, true, true, true).contains(&tag)
        || EXTRA_VARIANTS.iter().any(|(t, _)| *t == tag)
        || VODKA_VARIANTS.iter().any(|(t, _)| *t == tag)
        || tag == NO_QUERY_TAG
        || tag == BOUND_TAG)
        .then(|| (&name[..at + ".dxil".len()], tag))
}

/// `names` with the variants settled for `tags`: for each name, `None` to drop it (a
/// variant not chosen, or a plain file whose variant is), else the name it goes by (a
/// chosen variant goes by its plain name). A program's chosen variant is that of the first
/// of `tags` it has.
fn settle(names: &[&str], tags: &[&str]) -> Vec<Option<String>> {
    let chosen = |plain: &str| tags.iter().map(|t| format!("{plain}.{t}")).find(|v| names.contains(&v.as_str()));
    names
        .iter()
        .map(|&name| match variant_of(name) {
            Some((plain, _)) => (chosen(plain).as_deref() == Some(name)).then(|| plain.to_owned()),
            None => chosen(name).is_none().then(|| name.to_owned()),
        })
        .collect()
}

/// `entries` with the variants settled for `tags` ([`settle`]), by name; and how many
/// variants took a plain file's place.
fn pick(entries: Vec<Entry>, tags: &[&str]) -> (Vec<Entry>, usize) {
    let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
    let settled = settle(&names.iter().map(String::as_str).collect::<Vec<_>>(), tags);
    let mut taken = 0;
    let mut picked: Vec<Entry> = entries
        .into_iter()
        .zip(settled)
        .filter_map(|(mut e, name)| {
            let name = name?;
            taken += usize::from(name != e.name);
            e.name = name;
            Some(e)
        })
        .collect();
    picked.sort_by(|a, b| a.name.cmp(&b.name));
    (picked, taken)
}

/// The files of `source`, by name, with its variants settled ([`pick`]).
fn entries(source: &Source) -> Result<Vec<Entry>, String> {
    Ok(pick(asked_bound(forms_taken(all_entries(source)?, forms_switch()), bound_switch(), bound_more(), bound4(), bound4_card()), variant_tags()).0)
}

/// Every file of `source`, by name: a folder's files (not its folders), or the carried set.
fn all_entries(source: &Source) -> Result<Vec<Entry>, String> {
    let mut entries: Vec<Entry> = match source {
        Source::Embedded(files) => files
            .iter()
            .map(|&(name, bytes)| Entry {
                name: name.to_owned(),
                path: Path::new(BUILT_IN).join(name),
                bytes: Ok(Cow::Borrowed(bytes)),
            })
            .collect(),
        Source::Folder { dir, .. } => std::fs::read_dir(dir)
            .map_err(|e| format!("the replacement shaders' folder {} cannot be read: {e}", dir.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .map(|path| Entry {
                name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                bytes: std::fs::read(&path).map(Cow::Owned).map_err(|e| format!("unreadable: {e}")),
                path,
            })
            .collect(),
    };
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// Programs replaced; files refused (when the folder was read, or at a
/// program's first use); files whose program does not translate.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
/// Programs replaced without a translation (an interface from the layout and the file).
static WITHOUT: AtomicU64 = AtomicU64::new(0);

/// The programs whose replacement in use picks structures from the view heap, by hash.
static HEAP: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> group-base`: user-data dword `index` is the number of the first thread
///   group in x (`USER_GROUP_BASE`), which a dispatch in parts sets;
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the stride table of the view heap's
///   buffer views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex (a comparison sampler with `compare`), `n` from 0
///   without gaps.
///
/// The rest of the interface is the console layout's (see [`without_translation`]).
#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

/// The usable file for program `hash` of `stage`.
fn file(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    let file = files().get(&(hash.to_owned(), stage))?;
    // Software ray tracing a card without DXR tier 1.1 gives (`LARP_SOFT_RT` unset,
    // `larp_shader::emit::sites::soft_rt`): known once the layer's device is made, after the
    // files were read ([`open`] leaves these out for the switch itself), so left out here: a
    // replacement that traces with hardware ray queries, which the card cannot make.
    if (!file.views.is_empty() || file.heap) && file.interface.is_none() && larp_shader::emit::sites::soft_rt() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                hash,
                "software ray tracing (LARP_SOFT_RT, or a card without DXR tier 1.1): replacement shaders that trace \
                 with hardware ray queries are left out, their translations run (the first said)"
            );
        });
        return None;
    }
    Some(file)
}

/// Reads the source, once. Called at the start of `larp run` and
/// `translate`, before any program is translated; each stops on the error,
/// which names the folders looked for.
pub fn open() -> Result<(), String> {
    SET.get_or_init(|| {
        if switched_off() {
            tracing::info!("shader replacements: off (LARP_SHADER_REPLACE=0), every shader is the translation's");
            return Ok(HashMap::new());
        }
        source().and_then(|source| read(&source))
    })
    .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// `LARP_SHADER_REPLACE=0` (or `off`): no replacement is read and every
/// shader is the translation's, to tell a fault that goes with a
/// replacement from one that does not without moving the folder.
fn switched_off() -> bool {
    std::env::var("LARP_SHADER_REPLACE").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "none"))
}

/// `LARP_SHADER_REPLACE_SKIP=<hash>[.<stage>],...`: the replacements left out, every file
/// of each (its `.dxil`, `.views`, `.interface`), so those programs run the translation and
/// the rest of the set stays: to tell a fault or a cost that goes with one replacement
/// without moving files. A hash is the 16 hex digits the layer prints; with a stage
/// (`vertex`, `pixel`, `compute`, `mesh`) only that one. Unset or empty: none left out.
/// The set in use is digested without them, as if the files were not there ([`digest`]).
fn skip_list() -> &'static [String] {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    LIST.get_or_init(|| parse_skip(&std::env::var("LARP_SHADER_REPLACE_SKIP").unwrap_or_default()))
}

/// [`skip_list`]'s entries in `text`: comma (or space) separated, lower-cased, empty ones dropped.
fn parse_skip(text: &str) -> Vec<String> {
    text.split([',', ' ', ';']).map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
}

/// Whether the file `name` (`<hash>.<stage>.<extension>`) is one of a replacement `list` leaves out.
fn skipped_by(name: &str, list: &[String]) -> bool {
    list.iter().any(|s| name.strip_prefix(s.as_str()).is_some_and(|rest| rest.starts_with('.')))
}

/// The usable files, read by [`open`] at the start.
fn files() -> &'static HashMap<(String, &'static str), File> {
    SET.get().and_then(|f| f.as_ref().ok()).expect("shader_replace::open succeeded at the start")
}

/// A digest of the replacements in use: the source's files, by name and
/// content (none when switched off or not found). The same for a set of
/// files whether a folder holds it or the program carries it. Part of what
/// the names of the pipelines' blobs follow from (`pipeline::names`).
pub(crate) fn digest() -> [u8; 32] {
    static DIGEST: OnceLock<[u8; 32]> = OnceLock::new();
    *DIGEST.get_or_init(|| {
        if switched_off() {
            let mut h = blake3::Hasher::new();
            h.update(b"off");
            return *h.finalize().as_bytes();
        }
        let source = source();
        let mut entries = source.as_ref().map_err(Clone::clone).and_then(entries).unwrap_or_default();
        entries.retain(|e| !skipped_by(&e.name, skip_list()) || is_bound(e));
        // The leaf variants in use are part of the set ([`sun_leaf_alpha`]); off, nothing is.
        if let (true, Ok(source)) = (sun_leaf_alpha(), &source) {
            overlay(&mut entries, leaf_entries(source));
        }
        let digest = digest_of(&entries);
        // And with the bound forms (`LARP_REPLACE_BOUND`, `LARP_REPLACE_BOUND_MORE`, `LARP_REPLACE_BOUND4`,
        // `LARP_REPLACE_BOUND4_CARD`), their binding layouts; off, nothing more.
        if !bound_switch() && !bound_more_switch() && !bound4_switch() && !bound4_card_switch() {
            return digest;
        }
        let mut h = blake3::Hasher::new();
        h.update(&digest);
        let asked = all_bound_layouts().filter(|l| bound_asked(l.0, bound_switch(), bound_more(), bound4(), bound4_card()));
        for (hash, stage, _, texts) in asked {
            for text in [*hash, *stage].iter().chain(texts) {
                h.update(&(text.len() as u64).to_le_bytes());
                h.update(text.as_bytes());
            }
        }
        *h.finalize().as_bytes()
    })
}

/// [`digest`] of a source's files: each one's name (length, bytes) and the
/// BLAKE3 of its contents (of none when unreadable), in name order.
fn digest_of(entries: &[Entry]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    for e in entries {
        let bytes = e.bytes.as_deref().unwrap_or_default();
        h.update(&(e.name.len() as u64).to_le_bytes());
        h.update(e.name.as_bytes());
        h.update(blake3::hash(bytes).as_bytes());
    }
    *h.finalize().as_bytes()
}

/// The replacements' source (the module's comment): `LARP_SHADER_REPLACE`'s
/// folder when set (and not [`switched_off`]), else the program's carried
/// set, else the first that exists of `<executable's folder>\shader-replace`,
/// `<executable's folder>\bin\shader-replace` and
/// `<executable's folder>\..\..\shader-replace`.
fn source() -> Result<Source, String> {
    if let Some(dir) = std::env::var_os("LARP_SHADER_REPLACE") {
        return Ok(Source::Folder { dir: PathBuf::from(dir), named: true });
    }
    if let Some(files) = embedded() {
        return Ok(Source::Embedded(files));
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("no replacement shaders: the executable's folder is not known ({e})"))?;
    let at = exe.parent().unwrap_or(Path::new("."));
    let looked: Vec<PathBuf> =
        [Some(at.to_path_buf()), Some(at.join("bin")), at.parent().and_then(Path::parent).map(Path::to_path_buf)]
            .into_iter()
            .flatten()
            .map(|d| d.join("shader-replace"))
            .collect();
    match looked.iter().find(|d| d.is_dir()) {
        Some(dir) => Ok(Source::Folder { dir: dir.clone(), named: false }),
        None => {
            let looked: Vec<String> = looked.iter().map(|d| d.display().to_string()).collect();
            Err(format!(
                "no replacement shaders: the program carries none, and none of these folders exists: {} \
                 (LARP_SHADER_REPLACE=<folder> names another)",
                looked.join(", ")
            ))
        }
    }
}

/// A folder's files against the set the program carries, by name: those whose bytes differ,
/// those the folder lacks, and those the set lacks.
#[derive(Debug, Default, PartialEq)]
struct Unlike<'a> {
    differ: Vec<&'a str>,
    missing: Vec<&'a str>,
    extra: Vec<&'a str>,
}

fn unlike<'a>(carried: &'a [(&'static str, &'static [u8])], entries: &'a [Entry]) -> Unlike<'a> {
    let mut found = Unlike::default();
    for &(name, bytes) in carried {
        match entries.iter().find(|e| e.name == name) {
            Some(e) if e.bytes.as_deref().ok() != Some(bytes) => found.differ.push(name),
            Some(_) => {}
            None => found.missing.push(name),
        }
    }
    found.extra =
        entries.iter().map(|e| e.name.as_str()).filter(|name| !carried.iter().any(|c| c.0 == *name)).collect();
    found
}

/// A folder named while the program carries a set of its own, against that set: a line for
/// each file that is not the set's, and one in all (the folder's files are used). A folder
/// of another build, or of a diagnostics build (other defines), runs programs that need not
/// agree with this build's translations.
fn against_carried(dir: &Path, entries: &[Entry]) {
    let Some(carried) = embedded() else {
        return;
    };
    // The carried set with the forms of [`FORM_ENDS`] taken as the folder's were ([`forms_taken`]), then its
    // variants settled ([`pick`]).
    let carried = forms_taken_carried(carried, forms_switch());
    let names: Vec<&str> = carried.iter().map(|c| c.0).collect();
    let settled = settle(&names, variant_tags());
    let carried: Vec<(&'static str, &'static [u8])> = carried
        .iter()
        .zip(&settled)
        .filter_map(|(c, name)| {
            let name = name.as_deref()?;
            carried.iter().find(|p| p.0 == name).map(|plain| (plain.0, c.1))
        })
        .collect();
    let carried = carried.as_slice();
    let found = unlike(carried, entries);
    if found == Unlike::default() {
        tracing::info!(folder = %dir.display(), "shader replacements: the folder is the program's own set");
        return;
    }
    for &name in &found.differ {
        let ours = carried.iter().find(|c| c.0 == name).map_or(0, |c| c.1.len());
        let theirs = entries.iter().find(|e| e.name == name).and_then(|e| e.bytes.as_deref().ok());
        let theirs = theirs.map_or(0, <[u8]>::len);
        tracing::warn!(
            file = %dir.join(name).display(),
            "shader replacement of another build: the program carries it as {ours} bytes, the folder's is {theirs} \
             bytes of other content; the folder's is used"
        );
    }
    for &name in &found.missing {
        tracing::warn!(
            folder = %dir.display(),
            "shader replacement missing: the program carries {name}, the folder has none"
        );
    }
    for &name in &found.extra {
        tracing::warn!(file = %dir.join(name).display(), "shader replacement the program does not carry; it is used");
    }
    tracing::warn!(
        folder = %dir.display(),
        differ = found.differ.len(),
        missing = found.missing.len(),
        extra = found.extra.len(),
        "shader replacements: the folder is not the set this program carries ({} files differ, {} missing, {} \
         not in the set; each named above); the folder's are used",
        found.differ.len(),
        found.missing.len(),
        found.extra.len(),
    );
}

fn read(source: &Source) -> Result<HashMap<(String, &'static str), File>, String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let (entries, variants) = pick(asked_bound(forms_taken(all_entries(source)?, forms_switch()), bound_switch(), bound_more(), bound4(), bound4_card()), variant_tags());
    let (mean, tile) = lamp_switches();
    tracing::info!(
        columns = columns_switch(),
        "water volume columns (LARP_SUBMERGED_COLUMNS, off unless set): each column of 926c46bab3b86bd6's volume \
         written by the group that owns it"
    );
    tracing::info!(
        mean,
        tile,
        variants,
        tags = ?variant_tags(),
        "replacement variants (LARP_LAMP_MEAN: lamp filters' mean of nine for the sum; LARP_LAMP_TILE: their reads \
         kept to the lane's own tile; LARP_SUBMERGED_COLUMNS; LARP_RT_WALK_CAP: GI gathers' walks stopped at 4096; \
         each off unless set): {variants} replacement shaders taken in their variant form"
    );
    if let Source::Folder { dir, named: true } = source {
        against_carried(dir, &entries);
    }
    // `LARP_SHADER_REPLACE_SKIP` ([`skip_list`]): those replacements' files are not read; a bound
    // form (`LARP_REPLACE_BOUND`, [`is_bound`]) is, the switch asking for it by name.
    let list = skip_list();
    let (left_out, mut entries): (Vec<Entry>, Vec<Entry>) =
        entries.into_iter().partition(|e| skipped_by(&e.name, list) && !is_bound(e));
    for e in entries.iter().filter(|e| is_bound(e) && skipped_by(&e.name, list)) {
        tracing::info!(
            file = %e.path.display(),
            "LARP_SHADER_REPLACE_SKIP names this program, whose bound form LARP_REPLACE_BOUND asks for: the switch \
             wins over the skip list, the bound form is used"
        );
    }
    // `LARP_SUN_LEAF_ALPHA` ([`sun_leaf_alpha`]): the leaf variants take their programs' places.
    if sun_leaf_alpha() {
        let variants = leaf_entries(source);
        let found = variants.len();
        let placed = overlay(&mut entries, variants);
        tracing::info!(
            placed,
            found,
            "sun leaf alpha test: on (LARP_SUN_LEAF_ALPHA): the sun shadow programs' leaf variants are in use; not \
             the console's shadows"
        );
    } else {
        tracing::info!("sun leaf alpha test: off (LARP_SUN_LEAF_ALPHA=1 turns it on): the console's sun shadows");
    }
    for e in &left_out {
        tracing::info!(file = %e.path.display(), "shader replacement left out (LARP_SHADER_REPLACE_SKIP); the translation is used");
    }
    for s in list {
        let (hash, stage) = s.split_once('.').unwrap_or((s.as_str(), ""));
        let named = hash.len() == 16
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && (stage.is_empty() || STAGES.iter().any(|st| st.0 == stage));
        if !named {
            tracing::warn!(entry = %s, "LARP_SHADER_REPLACE_SKIP: not <16 hex digits>[.<vertex|pixel|compute|mesh>]");
        } else if !left_out
            .iter()
            .chain(entries.iter().filter(|e| is_bound(e)))
            .any(|e| skipped_by(&e.name, std::slice::from_ref(s)))
        {
            tracing::warn!(entry = %s, "LARP_SHADER_REPLACE_SKIP: the source has no replacement by that name");
        }
    }
    let (declarations, rest): (Vec<&Entry>, Vec<&Entry>) =
        entries.iter().partition(|e| e.extension() == Some("views"));
    let (interfaces, containers): (Vec<&Entry>, Vec<&Entry>) =
        rest.into_iter().partition(|e| e.extension() == Some("interface"));
    for e in containers {
        match load(e) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %e.path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for e in declarations {
        let name = e.name.as_str();
        let declared = key(name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(hash, stage, _)| {
            let key = (hash, stage);
            if !files.contains_key(&key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    key.0, key.1
                ));
            }
            let views = views(e);
            match views {
                Ok((views, heap, group_base)) => {
                    let no_structures = no_query(&key.0);
                    let file = files.get_mut(&key).expect("checked above");
                    // Its no-query variant traces nothing: no structure view to bind.
                    file.views = if no_structures { Vec::new() } else { views };
                    file.heap = heap && !no_structures;
                    file.group_base = group_base;
                    Ok(())
                }
                Err(why) => {
                    // The container was written to trace these views: without them it is not used.
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    Err(format!("{why}; the replacement {name} beside it is not used"))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %e.path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for e in interfaces {
        let name = e.name.as_str();
        let declared = key(name, ".interface")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let interface = interface_of(e.text()?)?;
                files.get_mut(&key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %e.path.display(), "shader replacement interface refused: {why}");
        }
    }
    // `LARP_SOFT_RT` (`larp_shader::emit::sites::soft_rt`): a replacement that declares
    // structure views, or picks them from the view heap, traces them with hardware ray queries,
    // which a card without DXR tier 1.1 cannot make; the translation (its walks kept) runs in
    // its place. The others stay, and so does one with an interface: its program does not
    // translate (five of the title's trace programs, with or without the switch, `sites`'
    // corpus test), so without it the dispatch would be dropped and its output left unwritten;
    // with it the dispatch traces the empty top level and misses (`crate::rt`, no host structure
    // is built in this mode), where the card can make it. (Ported from
    // DelusionalWizard/Delusion d81f6c1, LARP-no-rtx-fix, whose package emptied the whole folder
    // and whose port left out every replacement with views.)
    if larp_shader::emit::sites::soft_rt() {
        let before = files.len();
        files.retain(|_, f| (f.views.is_empty() && !f.heap) || f.interface.is_some());
        tracing::info!(
            left_out = before - files.len(),
            kept = files.len(),
            "LARP_SOFT_RT: replacement shaders that trace with hardware ray queries are left out"
        );
    }
    if bound_switch() {
        let (found, missing): (Vec<_>, Vec<_>) = BOUND_LAYOUTS
            .iter()
            .partition(|l| files.get(&(l.0.to_owned(), l.1)).is_some_and(|f| f.bound.is_some()));
        let names = |v: &[&(&str, &str, &str, [&str; 4])]| {
            v.iter().map(|l| format!("{} ({})", l.0, l.2)).collect::<Vec<_>>().join(", ")
        };
        if missing.is_empty() {
            tracing::info!(
                bound = %names(&found),
                "LARP_REPLACE_BOUND: on: {} of {} programs run vodka's bound forms (root constant views, root raw views and \
                 one-view tables of their table entries)",
                found.len(),
                BOUND_LAYOUTS.len()
            );
        } else {
            tracing::warn!(
                bound = %names(&found),
                missing = %names(&missing),
                "LARP_REPLACE_BOUND: on, but {} of {} programs have no usable bound form in {source} (no \
                 <hash>.compute.dxil.bound, or refused above): those run as without the switch",
                missing.len(),
                BOUND_LAYOUTS.len()
            );
        }
    }
    if bound_more_switch() {
        let (found, missing): (Vec<_>, Vec<_>) = BOUND_MORE_LAYOUTS
            .iter()
            .filter(|l| bound_asked(l.0, false, bound_more(), &[], &[]))
            .partition(|l| files.get(&(l.0.to_owned(), l.1)).is_some_and(|f| f.bound.is_some()));
        let names = |v: &[&(&str, &str, &str, [&str; 4])]| {
            v.iter().map(|l| format!("{} ({})", l.0, l.2)).collect::<Vec<_>>().join(", ")
        };
        if missing.is_empty() {
            tracing::info!(
                bound = %names(&found),
                "LARP_REPLACE_BOUND_MORE: on: {} of {} programs run our bound forms (their translations rebound: root \
                 constant views, root raw views and one-view tables of their table entries)",
                found.len(),
                found.len() + missing.len()
            );
        } else {
            tracing::warn!(
                bound = %names(&found),
                missing = %names(&missing),
                "LARP_REPLACE_BOUND_MORE: on, but {} of {} programs have no usable bound form in {source} (no \
                 <hash>.compute.dxil.bound, or refused above): those run their translations",
                missing.len(),
                found.len() + missing.len()
            );
        }
    }
    if bound4_switch() {
        let (found, missing): (Vec<_>, Vec<_>) = BOUND4_LAYOUTS
            .iter()
            .filter(|l| bound_asked(l.0, false, &[], bound4(), &[]))
            .partition(|l| files.get(&(l.0.to_owned(), l.1)).is_some_and(|f| f.bound.is_some()));
        let names = |v: &[&(&str, &str, &str, [&str; 4])]| {
            v.iter().map(|l| format!("{} ({})", l.0, l.2)).collect::<Vec<_>>().join(", ")
        };
        if missing.is_empty() {
            tracing::info!(
                bound = %names(&found),
                "LARP_REPLACE_BOUND4: on: {} of {} batch-1 compute programs run bound forms",
                found.len(),
                found.len() + missing.len()
            );
        } else {
            tracing::warn!(
                bound = %names(&found),
                missing = %names(&missing),
                "LARP_REPLACE_BOUND4: on, but {} of {} programs have no usable bound form in {source} (no \
                 <hash>.compute.dxil.bound, or refused above): those run their translations",
                missing.len(),
                found.len() + missing.len()
            );
        }
    }
    if bound4_card_switch() {
        let (found, missing): (Vec<_>, Vec<_>) = all_bound_layouts()
            .filter(|l| bound_asked(l.0, false, &[], &[], bound4_card()))
            .partition(|l| files.get(&(l.0.to_owned(), l.1)).is_some_and(|f| f.bound.is_some()));
        let names = |v: &[&(&str, &str, &str, [&str; 4])]| {
            v.iter().map(|l| format!("{} ({})", l.0, l.2)).collect::<Vec<_>>().join(", ")
        };
        if missing.is_empty() {
            tracing::info!(
                bound = %names(&found),
                "LARP_REPLACE_BOUND4_CARD: on: {} of {} batch-2 compute programs run bound forms",
                found.len(),
                found.len() + missing.len()
            );
        } else {
            tracing::warn!(
                bound = %names(&found),
                missing = %names(&missing),
                "LARP_REPLACE_BOUND4_CARD: on, but {} of {} programs have no usable bound form in {source} (no \
                 <hash>.compute.dxil.bound, or refused above): those run their translations",
                missing.len(),
                found.len() + missing.len()
            );
        }
    }
    REFUSED.fetch_add(refused, Relaxed);
    let built_in = matches!(source, Source::Embedded(_));
    tracing::info!(
        files = entries.len(),
        built_in,
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        refused,
        "shader replacements: {} files read from {source}",
        entries.len()
    );
    Ok(files)
}

/// The (hash, stage name, stage) a file of a source is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(hash, _)| hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .and_then(|(hash, stage)| STAGES.iter().find(|s| s.0 == stage).map(|s| (hash.to_owned(), s.0, s.1)))
}

/// The structure views a `.views` file declares: one per line, `<k> <root
/// parameter> <dword>` (decimal; `#` begins a comment), `k` below
/// `RTAS_VIEWS` and each at most once, the dword a multiple of 8 (a view
/// descriptor is 32 bytes), optionally followed by the word `positions`
/// ([`View`]); a line `heap` for a replacement that also picks
/// structures from the view heap; and a line `user <index> group-base` for
/// one that adds user-data dword `index` to its group's x ([`File`]
/// `group_base`). Whether it has the `heap` line, and the group base's dword.
fn views(e: &Entry) -> Result<(Vec<View>, bool, Option<u32>), String> {
    views_of(&e.text()?)
}

/// [`views`] of a file's text.
fn views_of(text: &str) -> Result<(Vec<View>, bool, Option<u32>), String> {
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    let mut group_base: Option<u32> = None;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad = |what: &str| {
            format!(
                "line {}: {what} (a line is `<k> <root parameter> <dword>` [positions], `heap` or `user <index> \
                 group-base`)",
                n + 1
            )
        };
        let mut words: Vec<&str> = line.split_whitespace().collect();
        if let ["user", index, "group-base"] = words.as_slice() {
            let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
            if group_base.replace(index).is_some() {
                return Err(bad("the group base declared twice"));
            }
            continue;
        }
        let positions = words.len() == 4 && words[3] == "positions";
        if positions {
            words.pop();
        }
        let words: Vec<u32> = words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!("structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    if views.is_empty() && group_base.is_none() {
        return Err("it declares no structure view nor group base".to_owned());
    }
    Ok((views, heap, group_base))
}

/// Adds the group base a `.views` file declares ([`File`] `group_base`) to
/// `user_data`: kept where the translation has it at the same dword; refused
/// where the translation has it elsewhere or uses the dword for another word.
fn with_group_base(user_data: &mut Vec<UserData>, group_base: Option<u32>) -> Result<(), String> {
    let Some(index) = group_base else {
        return Ok(());
    };
    let root = RootType::Other(USER_GROUP_BASE);
    if let Some(u) = user_data.iter().find(|u| u.root == root) {
        return if u.index == index {
            Ok(())
        } else {
            Err(format!("its .views file has the group base at user-data dword {index}, the translation at {}", u.index))
        };
    }
    if user_data.iter().any(|u| u.index == index) {
        return Err(format!("its .views file's group base at user-data dword {index} is a word of the translation's"));
    }
    user_data.push(UserData { index, slot: 0, root, dword: 0 });
    user_data.sort_by_key(|u| u.index);
    Ok(())
}

/// The immediate samplers an `.interface` file's text declares, as [`without_translation`]
/// takes them: the console's four words and whether it compares. For the static samplers'
/// list (`pipeline::samplers`), which must hold every one.
#[cfg(test)]
pub(crate) fn interface_samplers(text: &str) -> Result<Vec<([u32; 4], bool)>, String> {
    interface_of(text).map(|f| f.samplers)
}

/// What an `.interface` file's text declares ([`Interface`]).
fn interface_of(text: &str) -> Result<Interface, String> {
    let mut f = Interface::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(f)
}

/// A file of a source: its key (hash, stage) and contents, or why it is
/// refused.
fn load(e: &Entry) -> Result<((String, &'static str), File), String> {
    let Some((hash, stage, kind)) = key(&e.name, ".dxil") else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let mut bytes = e.bytes.as_deref().map_err(|why| why.to_owned())?.to_vec();
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    if c.size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), c.size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let digest = larp_shader::emit::container_digest(&bytes);
    let digest_set = bytes[4..20] != digest;
    if digest_set {
        bytes[4..20].copy_from_slice(&digest);
    }
    let file = File {
        path: e.path.clone(),
        bytes,
        digest_set,
        bindings,
        views: Vec::new(),
        heap: false,
        group_base: None,
        interface: None,
        bound: None,
    };
    let file = if is_bound(e) {
        let layout = bound_layout(&hash, stage).ok_or("a bound form of a program with no binding layout")?;
        let layout = layout.as_ref().map_err(|why| format!("its binding layout is refused ({why})"))?;
        layout.matches(&file.bindings)?;
        File { bound: Some(layout), ..file }
    } else {
        file
    };
    Ok(((hash, stage), file))
}

/// The resources a container binds by register (`PSV0`: the runtime
/// info's size and the info, the resource count, the record size, the
/// records, each starting type, space, lower and upper register, from
/// version 1 (24-byte records) then the resource kind and flags).
fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
                resource_kind: if stride >= 24 { Some(word(at + 16)?) } else { None },
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), the tables'
/// constant views the translation reads as root constant buffers at
/// `b<n> space2` (`HostShader::table_cbvs`, `LARP_TABLE_CBV`), immediate
/// samplers at `s<n> space0`. A structure binds only at a host structure's
/// slot (`t<SLOT_RTAS + k>`), and nothing else does.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0)
                || root(&host.root_cbvs)
                || (b.space == TABLE_CBV_SPACE && (register as usize) < host.table_cbvs.len())
        }
        4 => root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_rtas_slot) == b.structure,
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_rtas_slot(s));
    let table_cbvs = host
        .table_cbvs
        .iter()
        .enumerate()
        .map(|(n, (slot, dword, end))| format!("b{n}={slot}/{dword}/{end}"))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0; table \
         constant views b space2 [register=root parameter/dword/end {table_cbvs}]",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

/// The declared structure views, for the log: `t<slot>=<root parameter>/<dword>`, and
/// `+positions` for one declared with them.
fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |v: &View| {
        if v.positions {
            format!("+positions(u{},u{})", crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL)
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|v| format!("t{}={}/{}{}", SLOT_RTAS + v.k, v.slot, v.dword, positions(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a container binds the positions' pool (`u<SLOT_POOL> space1`).
fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|b| {
        b.kind == 7 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(crate::rt::SLOT_POOL))
    })
}

/// vkd3d-proton's hash of a shader (`vkd3d_shader_hash`, FNV-1 over the
/// bytes): the name of its dumps (`VKD3D_SHADER_DUMP_PATH`).
fn fnv1(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b))
}

/// `host` with the structure views `views` declared as the translation of a
/// substituted walk declares them (`emit::sites`): root SRV `SLOT_RTAS + k`,
/// and a user-data dword of kind `USER_RTAS + k` naming the view's table and
/// dword, at the first dword after the translation's last (so the root
/// constants, `user_data_dwords`, cover it). A view the translation already
/// declares must be declared at the same place; why not otherwise.
fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    let mut with = host.clone();
    for v in views {
        let root = RootType::Other(USER_RTAS + u32::from(v.k));
        if let Some(u) = host.user_data.iter().find(|u| u.root == root) {
            if (u.slot, u.dword) != (v.slot, v.dword) {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter {} \
                     dword {}",
                    v.k, v.slot, v.dword, u.slot, u.dword
                ));
            }
        } else {
            let index = with.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
            with.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        }
        let slot = SLOT_RTAS + v.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if v.positions {
            for slot in [crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

/// Whether there is a usable replacement for program `hash` of `stage`.
pub fn has(hash: &str, stage: &str) -> bool {
    file(hash, stage).is_some()
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a
/// usable one, in place of `host`'s code, with the structure views it
/// declares added to the interface. The file's path when it did.
///
/// Not for a program whose translation holds constants
/// (`larp_shader::emit::holds_constants`: `LARP_SHADER_CONSTANT_OF`, or the
/// layer's own, such as `rr`'s hold of a denoiser's history): the
/// replacement reads the title's buffer as it is, so the hold would be
/// logged and not take effect. Such a program runs as translated.
pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    apply_to(hash, stage, host, true)
}

/// [`apply`] for a program that does not translate (`host` from
/// [`without_translation`]): its replacement is used even where its constants
/// are held, as there is no translation to take the hold; refusing it would
/// drop the program's draws or dispatches. The log says the hold does not take
/// effect.
pub fn apply_without_translation(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    apply_to(hash, stage, host, false)
}

fn apply_to(hash: &str, stage: &str, host: &mut HostShader, translated: bool) -> Option<&'static Path> {
    let file = file(hash, stage)?;
    if u64::from_str_radix(hash, 16).is_ok_and(larp_shader::emit::holds_constants) {
        if translated {
            tracing::info!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement not used: constants of this program are held, which only its translation \
                 takes; the translation is used"
            );
            return None;
        }
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement used although constants of this program are held: it does not translate, so \
             the hold does not take effect"
        );
    }
    let with = match with_views(host, &file.views).and_then(|mut with| {
        with_group_base(&mut with.user_data, file.group_base)?;
        if let Some(bound) = file.bound {
            with_bound(&mut with, bound, &file.bindings)?;
        }
        Ok(with)
    }) {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    let undeclared = file.bindings.iter().find_map(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        (unbounded || (b.lower..=b.upper).any(|r| !declared_with(&with, file.bound, b, r))).then_some(b)
    });
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    *host = with;
    host.dxil = file.bytes.clone();
    // The file binds nothing promoted out of a table (`LARP_PROMOTE_BINDINGS`: the program
    // of a replacement is translated without, `pipeline::Shader::translated`): no table of
    // the translation's is declared for it. A bound form binds its layout's views and UAVs
    // as promoted ones are bound (its root views are the stage's, `pipeline::host`).
    host.promoted = file.bound.map(Bound::promoted).unwrap_or_default();
    // The replacement's own code says how it reads its views: no place is
    // shown an unsigned twin for it (`crate::halves`), unless it is written
    // to read the translation's twins ([`KEEPS_HALVES`]).
    if !KEEPS_HALVES.contains(&hash) {
        host.half_views.clear();
        host.half_accesses = 0;
    }
    // And it takes every entry of its tables as a view's slot alone: none
    // is named by its bytes' place for it
    // (`larp_shader::emit::BYTES_IN_HEAP`).
    host.slot_views = host
        .user_data
        .iter()
        .filter(|u| u.root == RootType::Table)
        .map(|u| (u.slot, larp_shader::emit::EVERY_ENTRY))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // (nor are the translation's meetings its)
    host.lds_meetings = [0; 2];
    REPLACED.fetch_add(1, Relaxed);
    if file.heap {
        let mut heap = HEAP.lock().unwrap_or_else(|e| e.into_inner());
        if !heap.iter().any(|h| h == hash) {
            heap.push(hash.to_owned());
        }
    }
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = file.bytes.len(),
        blake3 = %&blake3::hash(&file.bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(&file.bytes)),
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(file) { "read" } else { "not read" },
        interface = %interface(host),
        "shader replaced"
    );
    if let Some(bound) = file.bound {
        tracing::info!(
            hash,
            stage,
            layout = %bound.text(),
            "shader replaced by its bound form (LARP_REPLACE_BOUND, skuza-oss/vodka v0.8.1's program and binding layout)"
        );
    }
    Some(&file.path)
}

/// `with`, a translation's interface, made a bound form's ([`Bound`]): without the translation's own
/// table lists and view shifts (`SLOT_TABLES`, `SLOT_SHIFTS`) and its tables' constant views read as root
/// constant buffers (`table_cbvs`, and their bias dword) where the file binds none of them, and with the
/// layout's shifts dword (`USER_PROMOTED_SRV_SHIFTS`). Why not where that dword is the translation's
/// (vodka's `apply` for its promotion declarations, skuza-oss/vodka v0.8.1, da4549a, GPL-3.0).
fn with_bound(with: &mut HostShader, bound: &Bound, bindings: &[Binding]) -> Result<(), String> {
    use larp_shader::emit::{USER_CBV_BIAS, USER_PROMOTED_SRV_SHIFTS};
    let binds = |kind: u32, space: u32, r: u32| bindings.iter().any(|b| b.kind == kind && b.space == space && (b.lower..=b.upper).contains(&r));
    for slot in [SLOT_TABLES, SLOT_SHIFTS] {
        if !binds(4, ROOT_CBV_SPACE, u32::from(slot)) {
            with.root_srvs.retain(|&s| s != slot);
        }
    }
    if !bindings.iter().any(|b| b.kind == 2 && b.space == TABLE_CBV_SPACE) {
        with.table_cbvs.clear();
        with.user_data.retain(|u| u.root != RootType::Other(USER_CBV_BIAS));
    }
    with.user_data.retain(|u| u.root != RootType::Other(USER_PROMOTED_SRV_SHIFTS));
    if !bound.srvs.is_empty() || bound.raw_views() > 0 {
        if let Some(u) = with.user_data.iter().find(|u| u.index == bound.shift) {
            return Err(format!(
                "its raw views' shifts are user-data dword {}, the translation's {:?} of root parameter {} there",
                bound.shift, u.root, u.slot
            ));
        }
        with.user_data.push(UserData { index: bound.shift, slot: 0, root: RootType::Other(USER_PROMOTED_SRV_SHIFTS), dword: 0 });
    }
    Ok(())
}

/// [`declared`], and for a bound form what its layout adds ([`Bound`]): root constant views from
/// `b128` and raw views from `t128` in space1 at the layout's registers, and one-view tables of views
/// and UAVs in space2, each of the layout's shape.
fn declared_with(host: &HostShader, bound: Option<&Bound>, b: &Binding, register: u32) -> bool {
    use larp_shader::emit::{PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, PROMOTED_TABLE_SRV_SPACE};
    let Some(bound) = bound else {
        return declared(host, b, register);
    };
    let at = |r: u8| u32::from(r) == register;
    match (b.space, b.kind) {
        (ROOT_CBV_SPACE, 2) if register >= u32::from(PROMOTED_CBV_BASE) => bound.cbvs.iter().any(|c| at(c.0)),
        (ROOT_CBV_SPACE, 4) if !b.structure && (u32::from(PROMOTED_SRV_BASE)..u32::from(SLOT_RTAS)).contains(&register) => {
            bound.srvs.iter().any(|s| at(s.0))
        }
        (PROMOTED_TABLE_SRV_SPACE, 3 | 4) => bound.tsrvs.iter().any(|t| at(t.0) && (b.kind == 4) == (t.3 == SHAPE_RAW)),
        (PROMOTED_TABLE_SRV_SPACE, 6) => bound.tuavs.iter().any(|u| at(u.0)),
        _ => declared(host, b, register),
    }
}

/// The binding layout of the bound form program `hash` of `stage` runs, if the replacement in use is one
/// ([`BOUND_TAG`]): for `pipeline::host` and `crate::draw`, which bind its root views. Asked after
/// [`apply`] put it in place.
pub(crate) fn bound(hash: &str, stage: &str) -> Option<&'static Bound> {
    file(hash, stage)?.bound
}

/// The place of program `hash` among the bound forms ([`BOUND_LAYOUTS`]), for [`bound_bind`].
pub(crate) fn bound_index(hash: &str) -> Option<u8> {
    all_bound_layouts().position(|l| l.0 == hash).map(|i| i as u8)
}

/// Binds of each bound form since the last line ([`bound_bind`]), by [`bound_index`].
static BOUND_BINDS: [AtomicU64; BOUND_LAYOUTS.len() + BOUND_MORE + BOUND4 + BOUND4_CARD] =
    [const { AtomicU64::new(0) }; BOUND_LAYOUTS.len() + BOUND_MORE + BOUND4 + BOUND4_CARD];

/// When [`bound_bind`]'s next line is due, in milliseconds from its first bind.
static BOUND_NEXT: AtomicU64 = AtomicU64::new(0);

/// A dispatch or draw of the bound form at `index` ([`bound_index`]) is bound (`crate::draw`). The
/// first, then one a minute while any is bound: a line with each bound form's binds since the last
/// (none for one whose pipelines were made without it, the host having refused them with it).
pub(crate) fn bound_bind(index: u8) {
    if let Some(n) = BOUND_BINDS.get(usize::from(index)) {
        n.fetch_add(1, Relaxed);
    }
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let next = BOUND_NEXT.load(Relaxed);
    if now < next || BOUND_NEXT.compare_exchange(next, now + 60_000, Relaxed, Relaxed).is_err() {
        return;
    }
    let binds = all_bound_layouts()
        .zip(&BOUND_BINDS)
        .enumerate()
        .filter_map(|(i, (l, n))| {
            let c = n.swap(0, Relaxed);
            (c > 0 || i < BOUND_LAYOUTS.len() + BOUND_MORE).then(|| format!("{} ({}) {c}", l.0, l.2))
        })
        .collect::<Vec<_>>()
        .join(", ");
    tracing::info!(%binds, "LARP_REPLACE_BOUND: binds of the bound forms since the last line (one a minute)");
}

/// The programs whose replacement moves 16-bit halves through the same table places as their
/// translation, as unsigned integers (`RWBuffer<uint>`, `RWBuffer<uint4>`): they keep the
/// translation's `half_views`, so a 16-bit float or signed view there is shown to them as its
/// unsigned twin (`crate::halves`), as to the translation. `0aa7934094794dbf`: CS_FormulaOperation
/// (`LARP_REPLACE_FORMULA_OP`), table 0 entries 0 to 6.
const KEEPS_HALVES: &[&str] = &["0aa7934094794dbf"];

/// Program `hash` of `stage` does not translate: said if the folder has a
/// replacement for it, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else {
        return;
    };
    if file.interface.is_some() {
        // Its interface from the layout was refused: said there.
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

/// For program `hash` of `stage`, which does not translate, the interface
/// its replacement's `.interface` file asks for, if the folder has both: what
/// [`apply`] then puts the replacement in. Made from the console layout
/// `native`, as the translation binds the same parameters:
/// - user data for each `Constants` and `Table` parameter: dword `d` of the
///   parameter at index `user_data + d` (a parameter's ranges share it);
/// - the table lists `t<SLOT_TABLES>` when a table holds views;
/// - root descriptors (`Descriptor` parameters) as root views `b`, `t` or
///   `u<root parameter> space1` by the kind the used-resource list gives (a
///   root UAV gets no bias dword: the replacement reads it from its start);
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused (its parameters'
/// dwords are not where the layout says), as is a layout parameter of another
/// kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let f = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if larp_shader::spill::is_spilled(native) {
        return refuse("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
        dxil: Vec::new(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        table_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        promoted: Default::default(),
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return refuse(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return refuse(format!("a layout parameter of kind {n}")),
        }
    }
    let views_in_tables =
        native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    // The bytes each raw buffer view of the heap begins early by, as the
    // translation binds them for a program that reads views from tables or
    // the heap.
    if views_in_tables || f.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = f.group_base {
        if host.user_data.iter().any(|u| u.index == index) {
            return refuse(format!("user-data dword {index} is the layout's and the group base's"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let mut s = StaticSampler::from_words(words);
        if compare {
            // (with LARP_CMP_SAMPLER_FIX=1 the comparison reduction in place of the sampler's own)
            s.filter = larp_shader::emit::compared_filter(s.filter);
        }
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

/// Whether the replacement in use for program `hash` picks structures from
/// the view heap (its `.views` file's `heap` line).
pub fn heap_structures(hash: &str) -> bool {
    HEAP.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|h| h == hash)
}

/// Programs replaced, files refused and files for programs that do not
/// translate (and have no interface of their own), since the start.
pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), UNTRANSLATED.load(Relaxed)]
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn views_files_take_a_group_base() {
        let (views, heap, base) = super::views_of("user 8 group-base # 2D split\n").expect("a group base alone");
        assert!(views.is_empty() && !heap);
        assert_eq!(base, Some(8));
        assert!(super::views_of("user 8 group-base\nuser 9 group-base\n").is_err());
        assert!(super::views_of("user x group-base\n").is_err());
        assert!(super::views_of("# nothing\n").is_err());
        let mut user = vec![larp_shader::emit::UserData { index: 4, slot: 0, root: larp_shader::RootType::Table, dword: 0 }];
        super::with_group_base(&mut user, Some(8)).expect("dword 8 free");
        assert_eq!(user.iter().map(|u| u.index).collect::<Vec<_>>(), vec![4, 8]);
        super::with_group_base(&mut user, Some(8)).expect("the same again");
        assert!(super::with_group_base(&mut user, Some(9)).is_err());
        let mut taken = vec![larp_shader::emit::UserData { index: 8, slot: 0, root: larp_shader::RootType::Table, dword: 0 }];
        assert!(super::with_group_base(&mut taken, Some(8)).is_err());
    }

    use super::*;

    /// A set of files: a container that does not parse, a declaration and an interface
    /// beside it, and a misnamed file.
    static SET: [(&str, &[u8]); 4] = [
        ("0123456789abcdef.compute.dxil", b"DXBC not a container"),
        ("0123456789abcdef.compute.interface", b"strides\nuser 7 group-base\n"),
        ("0123456789abcdef.compute.views", b"0 3 8 positions\n"),
        ("readme.txt", b"not a replacement"),
    ];

    /// A folder of its own under the temporary folder with `files` in it.
    fn folder_with(files: &[(&str, &[u8])], tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-shader-replace-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Written out of order: the source sorts them by name.
        for (name, bytes) in files.iter().rev() {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        dir
    }

    /// The same files give the same digest from a folder as from the program (so the
    /// pipelines' names, and the caches, stay those of the folder), in the same order.
    #[test]
    fn a_set_digests_the_same_from_a_folder_and_from_the_program() {
        let dir = folder_with(&SET, "digest");
        let folder = entries(&Source::Folder { dir: dir.clone(), named: true }).unwrap();
        let carried = entries(&Source::Embedded(&SET)).unwrap();
        let names = |e: &[Entry]| e.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&folder), names(&carried));
        assert_eq!(names(&carried), SET.iter().map(|f| f.0.to_owned()).collect::<Vec<_>>());
        assert_eq!(digest_of(&folder), digest_of(&carried));
        // Another set, another digest.
        assert_ne!(digest_of(&carried), digest_of(&carried[1..]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The variants of a set, as the build makes them for the lamp atlas' two filters.
    static VARIED: [(&str, &[u8]); 7] = [
        ("b1eb5db361c10621.compute.dxil", b"plain b"),
        ("b1eb5db361c10621.compute.dxil.lamp-mean", b"mean b"),
        ("c07823591d4c66c0.compute.dxil", b"plain c"),
        ("c07823591d4c66c0.compute.dxil.lamp-mean", b"mean c"),
        ("c07823591d4c66c0.compute.dxil.lamp-mean-tile", b"both c"),
        ("c07823591d4c66c0.compute.dxil.lamp-tile", b"tile c"),
        ("c07823591d4c66c0.compute.views", b"0 3 8\n"),
    ];

    fn picked(mean: bool, tile: bool) -> Vec<(String, Vec<u8>)> {
        let all = all_entries(&Source::Embedded(&VARIED)).unwrap();
        let (set, _) = pick(all, tags_for(mean, tile));
        set.into_iter().map(|e| (e.name, e.bytes.unwrap().into_owned())).collect()
    }

    /// With both switches off the set is the plain files only: the names, bytes and digest
    /// of the same source without any variant in it (build 49's set and cache keys).
    #[test]
    fn variants_are_not_there_with_the_switches_off() {
        let plain: Vec<(&str, &[u8])> = VARIED.iter().copied().filter(|f| variant_of(f.0).is_none()).collect();
        let off = picked(false, false);
        assert_eq!(off.iter().map(|f| (f.0.as_str(), f.1.as_slice())).collect::<Vec<_>>(), plain);
        let (set, taken) = pick(all_entries(&Source::Embedded(&VARIED)).unwrap(), tags_for(false, false));
        assert_eq!(taken, 0);
        let plain: &'static [(&'static str, &'static [u8])] = Vec::leak(plain);
        assert_eq!(digest_of(&set), digest_of(&all_entries(&Source::Embedded(plain)).unwrap()));
    }

    /// A switch puts its variant under the plain name, drops the rest and changes the digest;
    /// a program without the asked variant keeps its plain file.
    #[test]
    fn a_switch_takes_its_variant_under_the_plain_name() {
        let bytes = |set: &[(String, Vec<u8>)], name: &str| {
            String::from_utf8(set.iter().find(|f| f.0 == name).unwrap().1.clone()).unwrap()
        };
        let (b, c) = ("b1eb5db361c10621.compute.dxil", "c07823591d4c66c0.compute.dxil");
        for (mean, tile, want_b, want_c, taken) in [
            (true, false, "mean b", "mean c", 2),
            (false, true, "plain b", "tile c", 1),
            (true, true, "mean b", "both c", 2),
        ] {
            let set = picked(mean, tile);
            assert_eq!(set.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), [b, c, "c07823591d4c66c0.compute.views"]);
            assert_eq!((bytes(&set, b), bytes(&set, c)), (want_b.to_owned(), want_c.to_owned()));
            let all = all_entries(&Source::Embedded(&VARIED)).unwrap();
            let (on, n) = pick(all, tags_for(mean, tile));
            assert_eq!(n, taken);
            let off = pick(all_entries(&Source::Embedded(&VARIED)).unwrap(), tags_for(false, false)).0;
            assert_ne!(digest_of(&on), digest_of(&off));
        }
    }

    /// The water volume's column variant: a name of its own, taken only with its switch, and
    /// beside the lamp variants without touching theirs.
    #[test]
    fn the_columns_variant_is_taken_only_when_asked() {
        static SET: [(&str, &[u8]); 4] = [
            ("926c46bab3b86bd6.compute.dxil", b"plain w"),
            ("926c46bab3b86bd6.compute.dxil.submerged-columns", b"columns w"),
            ("b1eb5db361c10621.compute.dxil", b"plain b"),
            ("b1eb5db361c10621.compute.dxil.lamp-mean", b"mean b"),
        ];
        assert_eq!(variant_of(SET[1].0), Some(("926c46bab3b86bd6.compute.dxil", COLUMNS_TAG)));
        assert_eq!(variant_of("926c46bab3b86bd6.compute.dxil.other"), None);
        assert!(tags_with(false, false, false, false).is_empty());
        let got = |mean, columns| {
            let (set, taken) = pick(all_entries(&Source::Embedded(&SET)).unwrap(), &tags_with(mean, false, columns, false));
            let set: Vec<(String, String)> =
                set.into_iter().map(|e| (e.name, String::from_utf8(e.bytes.unwrap().into_owned()).unwrap())).collect();
            (set, taken)
        };
        let w = "926c46bab3b86bd6.compute.dxil";
        let b = "b1eb5db361c10621.compute.dxil";
        let pair = |x: &str, y: &str| vec![(w.to_owned(), x.to_owned()), (b.to_owned(), y.to_owned())];
        assert_eq!(got(false, false), (pair("plain w", "plain b"), 0));
        assert_eq!(got(false, true), (pair("columns w", "plain b"), 1));
        assert_eq!(got(true, false), (pair("plain w", "mean b"), 1));
        assert_eq!(got(true, true), (pair("columns w", "mean b"), 2));
    }

    /// The water volume's source holds the change only under its define: without it, the
    /// console's one column a group (the file a tree without the port compiles).
    #[test]
    fn the_columns_source_keeps_the_old_form_without_its_define() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let text = std::fs::read_to_string(root.join("shaders/replace/926c46bab3b86bd6.compute.hlsl"))
            .unwrap()
            .replace("\r\n", "\n");
        let (mut plain, mut keep) = (Vec::new(), None::<bool>);
        for line in text.lines() {
            if line == "#ifdef LARP_SUBMERGED_COLUMNS" {
                keep = Some(false);
            } else if line == "#else" && keep.is_some() {
                keep = Some(true);
            } else if line == "#endif" && keep.is_some() {
                keep = None;
            } else if keep != Some(false) {
                plain.push(line);
            }
        }
        let plain = plain.join("\n");
        assert!(!plain.contains("cellBegin"));
        assert!(plain.contains("v120[uint3(fx, fy, uint(z))]"));
        assert_eq!(text.matches("#ifdef LARP_SUBMERGED_COLUMNS").count(), 3);
    }

    /// The six GI probe gathers hold the capped walk only under `LARP_RT_WALK_CAP`: without it,
    /// each keeps the title's stop at 2^32 - 1; with it, the stop is at 4096. The variant is taken
    /// only when asked.
    #[test]
    fn the_walk_cap_is_only_under_its_define() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        for (hash, site) in [
            ("3592426e3e9142d8", "site7"),
            ("36f04a4ed0ad1d9b", "site4"),
            ("3d121c93c7f9a057", "site2"),
            ("a74a0746279f960d", "site3"),
            ("aeb93e0888250bd3", "site3"),
            ("b58eb3ca6ee46427", "site7"),
        ] {
            let text = std::fs::read_to_string(root.join(format!("shaders/replace/{hash}.compute.hlsl")))
                .unwrap()
                .replace("\r\n", "\n");
            let (mut plain, mut capped, mut keep) = (Vec::new(), Vec::new(), None::<bool>);
            for line in text.lines() {
                if line == "#ifdef LARP_RT_WALK_CAP" {
                    keep = Some(false);
                } else if line == "#else" && keep.is_some() {
                    keep = Some(true);
                } else if line == "#endif" && keep.is_some() {
                    keep = None;
                } else {
                    if keep != Some(false) {
                        plain.push(line.trim());
                    }
                    if keep != Some(true) {
                        capped.push(line.trim());
                    }
                }
            }
            let stop = format!("if ({site}_count == 4294967295u)");
            let cap = format!("if ({site}_count >= 4096u)");
            assert!(plain.contains(&stop.as_str()) && !plain.contains(&cap.as_str()), "{hash}");
            assert!(capped.contains(&cap.as_str()) && !capped.contains(&stop.as_str()), "{hash}");
            assert_eq!(text.matches("#ifdef LARP_RT_WALK_CAP").count(), 1, "{hash}");
        }
        let name = "3592426e3e9142d8.compute.dxil.rt-walk-cap";
        assert_eq!(variant_of(name), Some(("3592426e3e9142d8.compute.dxil", WALK_CAP_TAG)));
        assert!(!tags_with(true, true, true, false).contains(&WALK_CAP_TAG));
        assert!(tags_with(false, false, false, true).contains(&WALK_CAP_TAG));
    }

    /// The ray binning program holds the WaveMatch counts only under `LARP_RAYBIN_MATCH`: its plain
    /// text keeps the console's two waterfall loops, the variant has none.
    #[test]
    fn the_raybin_match_is_only_under_its_define() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let text = std::fs::read_to_string(root.join("shaders/replace/6d7fe7745ab9c6d8.compute.hlsl"))
            .unwrap()
            .replace("\r\n", "\n");
        assert_eq!(text.matches("#ifdef LARP_RAYBIN_MATCH").count(), 1);
        let (mut plain, mut matched, mut keep) = (Vec::new(), Vec::new(), None::<bool>);
        for line in text.lines() {
            if line == "#ifdef LARP_RAYBIN_MATCH" {
                keep = Some(false);
            } else if line == "#else" && keep == Some(false) {
                keep = Some(true);
            } else if line == "#endif" && keep.is_some() {
                keep = None;
            } else {
                if keep != Some(false) {
                    plain.push(line);
                }
                if keep != Some(true) {
                    matched.push(line);
                }
            }
        }
        let (plain, matched) = (plain.join("\n"), matched.join("\n"));
        assert!(!plain.contains("WaveMatch") && plain.contains("_29461 = 0u != _29459;"));
        assert!(matched.contains("WaveMatch(_29451)") && matched.contains("WaveMatch(_29450)"));
        assert!(!matched.contains("_29461 = 0u != _29459;"));
        let name = "6d7fe7745ab9c6d8.compute.dxil.raybin-match";
        assert_eq!(variant_of(name), Some(("6d7fe7745ab9c6d8.compute.dxil", "raybin-match")));
        assert!(!tags_with(true, true, true, true).contains(&"raybin-match"));
    }

    /// The four shadow-ray programs' no-query variant: a variant name, chosen for its plain file with the tag, made
    /// by the build for each of the four, and its source traces no query under the define.
    #[test]
    fn the_shadow_rays_no_query_variant_is_made_and_settled() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap().replace("\r\n", "\n");
        let build = read("apps/larp/build.rs");
        for hash in NO_QUERY_PROGRAMS {
            let row = format!(r#"("{hash}.compute", "no-query", &["-DLARP_NO_RAY_QUERY"])"#);
            assert!(build.contains(&row), "{row}");
            let plain = format!("{hash}.compute.dxil");
            let variant = format!("{plain}.{NO_QUERY_TAG}");
            assert_eq!(variant_of(&variant), Some((plain.as_str(), NO_QUERY_TAG)));
            let names = [plain.as_str(), variant.as_str()];
            assert_eq!(settle(&names, &[NO_QUERY_TAG]), [None, Some(plain.clone())]);
            assert_eq!(settle(&names, &[]), [Some(plain.clone()), None]);
        }
        // The query sits between the define's #else and its #endif, the miss before them.
        let h = read("shaders/replace/trace_shadow_rays.hlsli");
        let (at, query) = (h.find("#ifdef LARP_NO_RAY_QUERY").unwrap(), h.find("RayQuery<").unwrap());
        let (otherwise, end) = (h[at..].find("#else").unwrap() + at, h[at..].find("#endif").unwrap() + at);
        assert!(h[at..otherwise].contains("return h;") && otherwise < query && query < end);
        assert_eq!(h.matches("RayQuery<").count(), 1);
    }

    /// The two lamp filters' sources hold each change only under its define, and the build
    /// compiles them a second time (the files the tests above stand for).
    #[test]
    fn the_lamp_filters_keep_the_old_form_without_their_defines() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap().replace("\r\n", "\n");
        // What is left of a source with every `#ifdef X .. #else .. #endif` of `on` taken
        // and every other one's `#else` side kept.
        let form = |text: &str, on: &[&str]| {
            let (mut out, mut keep) = (Vec::new(), None::<bool>);
            for line in text.lines() {
                if let Some(name) = line.strip_prefix("#ifdef LARP_LAMP_") {
                    keep = Some(on.contains(&name.trim()));
                } else if line == "#else" && keep.is_some() {
                    keep = keep.map(|k| !k);
                } else if line == "#endif" && keep.is_some() {
                    keep = None;
                } else if keep != Some(false) {
                    out.push(line);
                }
            }
            out.join("\n")
        };
        let c = read("shaders/replace/c07823591d4c66c0.compute.hlsl");
        let b = read("shaders/replace/b1eb5db361c10621.compute.hlsl");
        for (text, sum, mean) in [
            (&c, "uint _5351 = _4915 ? asuint(_5349) : _4854;", "0.111111111938953399658203125f * _5349"),
            (&b, "uint _5349 = _4913 ? asuint(_5347) : _4852;", "0.111111111938953399658203125f * _5347"),
        ] {
            let (old, new) = (form(text, &[]), form(text, &["MEAN", "TILE"]));
            assert!(old.contains(sum) && !old.contains(mean), "the old form stores the sum");
            assert!(new.contains(mean) && !new.contains(sum), "the new form stores the mean");
        }
        let (old, new) = (form(&c, &[]), form(&c, &["TILE"]));
        let (low, high) = ("(_4933 < (_73 & 4u)) ? (_73 & 4u) : _4933", "(_4992 > (_73 | 3u)) ? (_73 | 3u) : _4992");
        assert!(!old.contains(low) && !old.contains(high) && !old.contains("0.111111111938953399658203125f * _5349"));
        assert!(new.contains(low) && new.contains(high) && new.contains("asuint(_5349) : _4854"));
        assert!(!form(&b, &["TILE"]).contains("_73 & 4u"), "one 8 x 8 tile a group: no tile clamp");
        let build = read("apps/larp/build.rs");
        for row in [
            r#"("b1eb5db361c10621.compute", "lamp-mean", &["-DLARP_LAMP_MEAN"])"#,
            r#"("c07823591d4c66c0.compute", "lamp-mean", &["-DLARP_LAMP_MEAN"])"#,
            r#"("c07823591d4c66c0.compute", "lamp-tile", &["-DLARP_LAMP_TILE"])"#,
            r#"("c07823591d4c66c0.compute", "lamp-mean-tile", &["-DLARP_LAMP_MEAN", "-DLARP_LAMP_TILE"])"#,
        ] {
            assert!(build.contains(row), "{row}");
        }
    }

    /// The own-tile clamp of c07823591d4c66c0, as numbers: the console's column clamp(v0 + dx, 0, 7)
    /// leaves the lane's tile (columns v0 & 4 .. v0 | 3) for four of its eight columns, the
    /// new one for none, and they agree wherever the console's stays in the tile.
    #[test]
    fn the_tile_clamp_keeps_each_read_in_the_lanes_own_tile() {
        let console = |v0: i32, dx: i32| (v0 + dx).clamp(0, 7);
        let ours = |v0: i32, dx: i32| console(v0, dx).clamp(v0 & 4, v0 | 3);
        let mut left = Vec::new();
        for v0 in 0..8 {
            for dx in [-2, 2] {
                let (c, o) = (console(v0, dx), ours(v0, dx));
                assert_eq!(o & 4, v0 & 4, "v0 {v0} dx {dx}");
                if c & 4 == v0 & 4 {
                    assert_eq!(c, o);
                } else {
                    left.push((v0, dx));
                }
            }
        }
        assert_eq!(left, [(2, 2), (3, 2), (4, -2), (5, -2)]);
        // And the store: nine values of 0..1 as a sum run over the 6 bits, as a mean never.
        let byte = |v: f32| ((63.0 * v + 0.5) as u32) << 2;
        assert!(byte(9.0) > 255 && byte(9.0 / 9.0) == 252);
    }

    /// A carried set is checked as a folder's is: here every file is refused, from either.
    #[test]
    fn a_set_is_refused_the_same_from_a_folder_and_from_the_program() {
        let dir = folder_with(&SET, "refused");
        let folder = read(&Source::Folder { dir: dir.clone(), named: false }).unwrap();
        let carried = read(&Source::Embedded(&SET)).unwrap();
        assert!(folder.is_empty());
        assert!(carried.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder is told against the carried set file by file.
    #[test]
    fn a_folder_is_told_against_the_carried_set() {
        let same = entries(&Source::Embedded(&SET)).unwrap();
        assert_eq!(unlike(&SET, &same), Unlike::default());
        static OTHER: [(&str, &[u8]); 2] = [
            ("0123456789abcdef.compute.dxil", b"DXBC another build"),
            ("fedcba9876543210.pixel.dxil", b"DXBC not carried"),
        ];
        let other = entries(&Source::Embedded(&OTHER)).unwrap();
        let found = unlike(&SET, &other);
        assert_eq!(found.differ, ["0123456789abcdef.compute.dxil"]);
        let missing = ["0123456789abcdef.compute.interface", "0123456789abcdef.compute.views", "readme.txt"];
        assert_eq!(found.missing, missing);
        assert_eq!(found.extra, ["fedcba9876543210.pixel.dxil"]);
    }

    /// `LARP_SHADER_REPLACE_SKIP` leaves out every file of a named replacement, by whole hash
    /// (and stage when given), and nothing else.
    #[test]
    fn a_skip_list_leaves_out_whole_replacements() {
        assert!(parse_skip("").is_empty());
        let list = parse_skip(" 0123456789ABCDEF , fedcba9876543210.pixel,,");
        assert_eq!(list, ["0123456789abcdef", "fedcba9876543210.pixel"]);
        assert!(skipped_by("0123456789abcdef.compute.dxil", &list));
        assert!(skipped_by("0123456789abcdef.compute.views", &list));
        assert!(skipped_by("0123456789abcdef.compute.interface", &list));
        assert!(skipped_by("fedcba9876543210.pixel.dxil", &list));
        assert!(!skipped_by("fedcba9876543210.vertex.dxil", &list));
        assert!(!skipped_by("0123456789abcdef0.compute.dxil", &list));
        assert!(!skipped_by("123456789abcdef0.compute.dxil", &list));
        // The digest of a set with one left out is that of the set without its files.
        let carried = entries(&Source::Embedded(&SET)).unwrap();
        let mut kept = entries(&Source::Embedded(&SET)).unwrap();
        kept.retain(|e| !skipped_by(&e.name, &list));
        assert_eq!(kept.len(), 1);
        assert_eq!(digest_of(&kept), digest_of(&entries(&Source::Embedded(&SET[3..])).unwrap()));
        assert_ne!(digest_of(&kept), digest_of(&carried));
    }

    /// `LARP_SUN_LEAF_ALPHA`: off unless it says on.
    #[test]
    fn the_leaf_switch_is_off_unless_set_on() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("no"), Some("2")] {
            assert!(!switch_on(off), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true"] {
            assert!(switch_on(Some(on)), "{on:?}");
        }
    }

    /// The leaf variants take the place of the files they are named for and of no other,
    /// and add none: the set's names stay, its digest changes, and a variant whose file is
    /// not in the set (left out, or of another build) is not used.
    #[test]
    fn leaf_variants_take_their_files_places_only() {
        static LEAF_SET: [(&str, &[u8]); 2] = [
            ("0123456789abcdef.compute.dxil", b"DXBC the leaf variant"),
            ("fedcba9876543210.compute.dxil", b"DXBC of no file in the set"),
        ];
        let variants = || entries(&Source::Embedded(&LEAF_SET)).unwrap();
        let plain = entries(&Source::Embedded(&SET)).unwrap();
        let mut with = entries(&Source::Embedded(&SET)).unwrap();
        assert_eq!(overlay(&mut with, variants()), 1);
        let names = |e: &[Entry]| e.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&with), names(&plain));
        assert_eq!(with[0].bytes.as_deref().ok(), Some(LEAF_SET[0].1));
        for (a, b) in with[1..].iter().zip(&plain[1..]) {
            assert_eq!(a.bytes.as_deref().ok(), b.bytes.as_deref().ok());
            assert_eq!(a.path, b.path);
        }
        assert_ne!(digest_of(&with), digest_of(&plain));
        // Without the switch nothing is put in place, so the digest is the plain set's.
        assert_eq!(digest_of(&entries(&Source::Embedded(&SET)).unwrap()), digest_of(&plain));
        // A replacement left out by the skip list stays left out.
        let mut kept = entries(&Source::Embedded(&SET)).unwrap();
        kept.retain(|e| !skipped_by(&e.name, &parse_skip("0123456789abcdef")));
        let before = digest_of(&kept);
        assert_eq!(overlay(&mut kept, variants()), 0);
        assert_eq!(digest_of(&kept), before);
    }

    /// A folder's leaf variants are the files of its `leaf` folder, which the set itself
    /// does not read: the folder's own files, and its digest, are the same with and without it.
    #[test]
    fn a_folders_leaf_variants_are_beside_its_set_not_in_it() {
        let dir = folder_with(&SET, "leaf");
        let source = Source::Folder { dir: dir.clone(), named: true };
        let plain = digest_of(&entries(&source).unwrap());
        assert!(leaf_entries(&source).is_empty());
        std::fs::create_dir_all(dir.join(LEAF)).unwrap();
        std::fs::write(dir.join(LEAF).join(SET[0].0), b"DXBC the leaf variant").unwrap();
        let mut with = entries(&source).unwrap();
        assert_eq!(with.len(), SET.len());
        assert_eq!(digest_of(&with), plain);
        let variants = leaf_entries(&source);
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0].path, dir.join(LEAF).join(SET[0].0));
        assert_eq!(overlay(&mut with, variants), 1);
        assert_eq!(with[0].bytes.as_deref().ok(), Some(&b"DXBC the leaf variant"[..]));
        assert_ne!(digest_of(&with), plain);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The twenty sun shadow programs reach the test only through the `SUN_LEAF_*` words of
    /// `sun_leaf_alpha.hlsli`, which are empty without the define: so each candidate body
    /// takes the two arguments, makes the one decision through `SUN_LEAF_COMMITS`, and is
    /// called with the face note and the two arguments, as many times as it is defined.
    #[test]
    fn the_sun_shadow_programs_reach_the_leaf_test_through_the_switch_words() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let include = std::fs::read_to_string(dir.join("sun_leaf_alpha.hlsli")).unwrap();
        // Everything the include adds to a program is inside the define; outside it, only the words.
        let (_, rest) = include.split_once("#ifdef LARP_SUN_LEAF_ALPHA\n").unwrap();
        let (inside, outside) = rest.split_once("\n#else\n").unwrap();
        assert!(inside.contains("bool sun_alpha_commits("));
        let code: Vec<&str> =
            outside.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//")).collect();
        assert_eq!(
            code,
            [
                "#define SUN_LEAF_PARAMS",
                "#define SUN_LEAF_FRONT(q)",
                "#define SUN_LEAF_ARGS(q)",
                "#define SUN_LEAF_COMMITS(whole, records, at, s) whole",
                "#endif",
                "#endif"
            ]
        );
        let (mut programs, mut sites) = (0, 0);
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("hlsl") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            if !text.contains("#include \"sun_leaf_alpha.hlsli\"") {
                assert!(!text.contains("SUN_LEAF_"), "{}", path.display());
                continue;
            }
            programs += 1;
            let count = |what: &str| text.matches(what).count();
            let bodies = text.lines().filter(|l| l.starts_with("bool site") && l.contains("_commits(")).count();
            assert!(bodies > 0, "{}", path.display());
            assert_eq!(count("uint cand_geometry, SUN_LEAF_PARAMS "), bodies, "{}", path.display());
            assert_eq!(count(" = SUN_LEAF_COMMITS(("), bodies, "{}", path.display());
            assert_eq!(count("&& SUN_LEAF_FRONT(rq_type_"), bodies, "{}", path.display());
            assert_eq!(count(".CandidateGeometryIndex(), SUN_LEAF_ARGS(rq_type_"), bodies, "{}", path.display());
            assert_eq!(count("_commits(rq_type_"), bodies, "{}", path.display());
            // Nothing of the test is written out: a program compiled without the define has none of it.
            for word in ["sun_alpha_commits", "sun_note_front", "cand_primitive", "cand_bary"] {
                assert_eq!(count(word), 0, "{}: {word}", path.display());
            }
            sites += bodies;
        }
        assert_eq!((programs, sites), (20, 256));
    }

    /// A folder's file is shown at its path, a carried one under `[built in]`.
    #[test]
    fn a_carried_file_is_shown_built_in() {
        let carried = entries(&Source::Embedded(&SET[..1])).unwrap();
        assert_eq!(carried[0].path, Path::new(BUILT_IN).join(SET[0].0));
        assert_eq!(carried[0].bytes.as_deref().ok(), Some(SET[0].1));
    }

    /// The interface's text is read the same from either source.
    #[test]
    fn an_interface_is_read_from_text() {
        let f = interface_of("strides # t255\nuser 7 group-base\nsampler 0 0 00c00000 18500000 0\n").unwrap();
        assert!(f.strides);
        assert_eq!(f.group_base, Some(7));
        assert_eq!(f.samplers, [([0, 0x00c0_0000, 0x1850_0000, 0], false)]);
        let bytes = Entry { name: "x".into(), path: PathBuf::new(), bytes: Ok(Cow::Borrowed(&[0xff, 0xfe])) };
        assert!(bytes.text().unwrap_err().starts_with("unreadable"));
    }

    /// All 13 VODKA variant-only shaders stay completely excluded when switches are unset,
    /// promote individually under their own tag, and all 13 promote together under
    /// `LARP_REPLACE_VODKA`.
    #[test]
    fn vodka_variants_are_off_by_default_and_gated_individually() {
        const EXPECTED: [(&str, &str, &str); 13] = [
            ("0aa7934094794dbf.compute", "formula-op", "LARP_REPLACE_FORMULA_OP"),
            ("6697dff15287e544.compute", "vol-froxel-16", "LARP_REPLACE_VOL_FROXEL_16"),
            ("6f225b641c5b0708.compute", "water-trans-tiled", "LARP_REPLACE_WATER_TRANS_TILED"),
            ("43fc2af1f70920f1.pixel", "deferred-stdnc", "LARP_REPLACE_DEFERRED_STDNC"),
            ("64ea0f3428db6a24.pixel", "foliage-gbuffer", "LARP_REPLACE_FOLIAGE_GBUFFER"),
            ("6539386abadf88c7.pixel", "foliage-skin-gbuffer", "LARP_REPLACE_FOLIAGE_SKIN_GBUFFER"),
            ("5bd95fdec765c0d6.mesh", "ped-mesh-decal", "LARP_REPLACE_PED_MESH_DECAL"),
            ("f841ad74ec6e7367.mesh", "ped-mesh-tangent", "LARP_REPLACE_PED_MESH_TANGENT"),
            ("1d7b30217b395cd8.vertex", "tiled-light-1d7b", "LARP_REPLACE_TILED_LIGHT_1D7B"),
            ("23f70fe3863757dc.vertex", "tiled-light-23f7", "LARP_REPLACE_TILED_LIGHT_23F7"),
            ("25ebc92075b62822.vertex", "tiled-light-25eb", "LARP_REPLACE_TILED_LIGHT_25EB"),
            ("72c739b61097456d.vertex", "tiled-light-72c7", "LARP_REPLACE_TILED_LIGHT_72C7"),
            ("e732a8b4bea4c0dd.vertex", "dof-tile-vs", "LARP_REPLACE_DOF_TILE_VS"),
        ];
        assert_eq!(VODKA_VARIANTS.len(), EXPECTED.len());
        let make_entries = || -> Vec<Entry> {
            EXPECTED
                .iter()
                .map(|&(stem, tag, _)| {
                    let name = format!("{stem}.dxil.{tag}");
                    Entry {
                        path: Path::new(BUILT_IN).join(&name),
                        name,
                        bytes: Ok(Cow::Borrowed(b"DXBC")),
                    }
                })
                .collect()
        };
        // Off by default: none of the 13 variant-only shaders is loaded.
        let (off, taken_off) = pick(make_entries(), &[]);
        assert!(off.is_empty());
        assert_eq!(taken_off, 0);

        // Each individual switch loads only its own shader under the plain `.dxil` name.
        for &(stem, tag, switch) in &EXPECTED {
            assert!(VODKA_VARIANTS.contains(&(tag, switch)), "missing ({tag}, {switch})");
            let full = format!("{stem}.dxil.{tag}");
            let plain = format!("{stem}.dxil");
            assert_eq!(variant_of(&full), Some((plain.as_str(), tag)));
            let (one, taken) = pick(make_entries(), &[tag]);
            assert_eq!(taken, 1);
            assert_eq!(one.len(), 1);
            assert_eq!(one[0].name, plain);
        }

        // All 13 tags together (as `LARP_REPLACE_VODKA=1` provides) load all 13.
        let all_tags: Vec<&str> = VODKA_VARIANTS.iter().map(|&(t, _)| t).collect();
        let (all, taken_all) = pick(make_entries(), &all_tags);
        assert_eq!(taken_all, 13);
        assert_eq!(all.len(), 13);

        // build.rs keeps every one of the 13 in VARIANT_ONLY and VARIANTS.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let build = std::fs::read_to_string(root.join("apps/larp/build.rs")).unwrap();
        for &(stem, tag, switch) in &EXPECTED {
            assert!(build.contains(&format!("\"{stem}\",")), "VARIANT_ONLY missing {stem}");
            assert!(
                build.contains(&format!("(\"{stem}\", \"{tag}\", &[\"-D{switch}\"])")),
                "VARIANTS missing {stem}"
            );
        }
    }

    /// A binding as `PSV0` lists it, for the bound forms' tests: one register.
    fn binding(kind: u32, space: u32, register: u32, resource_kind: u32) -> Binding {
        Binding { kind, space, lower: register, upper: register, structure: false, resource_kind: Some(resource_kind) }
    }

    /// What vodka's compiled bound form of `layout` binds, register for register (DXIL resource kinds: 2 a
    /// 2D texture, 10 a typed buffer, 11 a raw one, 13 a constant buffer).
    fn bindings_of(layout: &Bound) -> Vec<Binding> {
        let mut out = vec![binding(2, USER_DATA_SPACE, 0, 13)];
        out.extend(layout.cbvs.iter().map(|c| binding(2, ROOT_CBV_SPACE, u32::from(c.0), 13)));
        out.extend(layout.srvs.iter().map(|s| binding(4, ROOT_CBV_SPACE, u32::from(s.0), 11)));
        out.extend(layout.tsrvs.iter().map(|t| {
            let kind = if t.3 == SHAPE_RAW { 4 } else { 3 };
            binding(kind, larp_shader::emit::PROMOTED_TABLE_SRV_SPACE, u32::from(t.0), u32::from(t.3 & 0x7f))
        }));
        out.extend(layout.tuavs.iter().map(|u| binding(6, larp_shader::emit::PROMOTED_TABLE_SRV_SPACE, u32::from(u.0), u32::from(u.3 & 0x7f))));
        out
    }

    /// The four layouts vodka ships read as it declares them: the counts of each kind, the shifts in dword 7,
    /// the raw table views registers 0 on, and their views and UAVs as the host binds promoted ones.
    #[test]
    fn the_bound_layouts_read_as_vodka_declares_them() {
        // (hash, root CBVs, root raw views, table views of which raw, table UAVs)
        let want = [
            ("f0c91b4d2578f5bf", 5, 3, 20, 4, 7),
            ("2dc364df5d3278b8", 3, 4, 18, 2, 6),
            ("940c2635dc1312f4", 3, 4, 24, 3, 6),
            ("34fb51b8a0312e82", 4, 3, 20, 0, 11),
        ];
        for (hash, cbvs, srvs, tsrvs, raw, tuavs) in want {
            let layout = bound_layout(hash, "compute").expect("a layout").as_ref().expect("a layout that reads");
            assert_eq!(
                (layout.cbvs.len(), layout.srvs.len(), layout.tsrvs.len(), layout.raw_views(), layout.tuavs.len()),
                (cbvs, srvs, tsrvs, raw, tuavs),
                "{hash}"
            );
            assert_eq!(layout.shift, 7, "{hash}");
            assert!(layout.cbvs.iter().all(|c| c.0 >= 128) && layout.srvs.iter().all(|s| (128..144).contains(&s.0)));
            let promoted = layout.promoted();
            assert_eq!(promoted.raw_views, raw, "{hash}");
            assert_eq!(promoted.views.len(), tsrvs);
            assert!(promoted.views.windows(2).all(|w| w[0] < w[1]) && promoted.uavs.windows(2).all(|w| w[0] < w[1]));
            assert!(promoted.views.iter().take(usize::from(raw)).all(|v| layout.tsrvs.iter().any(|t| t.0 == v.0 && t.3 == SHAPE_RAW)));
            assert!(promoted.samplers.is_empty());
            // Its bindings match it; a register more or less, or another shape, does not.
            let bindings = bindings_of(layout);
            layout.matches(&bindings).unwrap_or_else(|why| panic!("{hash}: {why}"));
            assert!(layout.matches(&bindings[..bindings.len() - 1]).is_err(), "{hash}: a UAV the layout declares unbound");
            let mut more = bindings.clone();
            more.push(binding(2, ROOT_CBV_SPACE, 140, 13));
            assert!(layout.matches(&more).is_err(), "{hash}: a root CBV the layout does not declare");
            let mut other = bindings.clone();
            let typed = other.iter().position(|b| b.kind == 3).unwrap();
            other[typed].resource_kind = Some(7);
            assert!(layout.matches(&other).is_err(), "{hash}: a 2D array view where the layout declares a 2D one");
        }
        assert!(bound_layout("f0c91b4d2578f5bf", "pixel").is_none());
        assert!(bound_layout("0123456789abcdef", "compute").is_none());
        assert_eq!(bound_index("940c2635dc1312f4"), Some(2));
        assert_eq!(bound_index("0123456789abcdef"), None);
    }

    /// The layout files' parsers refuse what vodka's do: registers out of range or twice, shapes unknown to the
    /// kind, a root raw view without the shifts' dword, more than 16 UAVs; and the checks of the whole: shifts
    /// in two dwords, raw table views not from register 0, a raw view and a raw buffer in the same field.
    #[test]
    fn malformed_bound_layouts_are_refused() {
        assert_eq!(cbvs_of("# c\n128 1 18 # x\n\n129 0 123\n").unwrap(), vec![(128, 1, 18), (129, 0, 123)]);
        for bad in ["", "# only\n", "127 0 1\n", "128 0 1\n128 1 2\n", "128 0\n", "128 0 x\n", "128 300 1\n"] {
            assert!(cbvs_of(bad).is_err(), "{bad:?}");
        }
        assert_eq!(srvs_of("shift 7\n128 1 0 96\n").unwrap(), (7, vec![(128, 1, 0, 96)]));
        for bad in [
            "128 1 0 96\n",
            "shift 7\nshift 7\n128 1 0 96\n",
            "shift 32\n128 1 0 96\n",
            "shift 7\n",
            "shift 7\n144 1 0 96\n",
            "shift 7\n127 1 0 96\n",
            "shift 7\n128 1 0 8\n",
            "shift 7\n128 1 0 65537\n",
            "shift 7\n128 1 0 96\n128 0 1 16\n",
        ] {
            assert!(srvs_of(bad).is_err(), "{bad:?}");
        }
        assert_eq!(tsrvs_of("0 0 31 raw\n4 0 7 tex2d\n17 0 13 buf\n").unwrap(), (None, vec![(0, 0, 31, 11), (4, 0, 7, 2), (17, 0, 13, 10)]));
        assert_eq!(tsrvs_of("shift 7\n1 0 2 tex2du\n").unwrap(), (Some(7), vec![(1, 0, 2, 2 | 0x80)]));
        for bad in ["", "16 0 1 raw\n", "0 0 1 cube\n", "0 0 1 tex2d\n0 0 2 tex2d\n", "0 0 1\n"] {
            assert!(tsrvs_of(bad).is_err(), "{bad:?}");
        }
        assert_eq!(tuavs_of("0 1 11 tex2d\n").unwrap(), vec![(0, 1, 11, 2)]);
        // a typed buffer UAV (ours, not vodka's)
        assert_eq!(tuavs_of("0 0 60 buf\n1 0 61 bufu\n").unwrap(), vec![(0, 0, 60, 10), (1, 0, 61, 10 | 0x80)]);
        let seventeen: String = (0..17).map(|u| format!("{u} 1 {u} tex2d\n")).collect();
        for bad in ["", "0 1 1 raw\n", "0 1 1 texcube\n", "0 1 1 tex2d\n0 1 2 tex2d\n", seventeen.as_str()] {
            assert!(tuavs_of(bad).is_err(), "{bad:?}");
        }
        let srvs = "shift 7\n128 1 0 96\n";
        let uavs = "0 1 1 tex2d\n";
        assert!(Bound::of(["128 0 1\n", srvs, "0 0 1 raw\n1 0 2 tex2d\n", uavs]).is_ok());
        assert!(Bound::of(["128 0 1\n", srvs, "shift 6\n0 0 1 raw\n", uavs]).is_err(), "shifts in two dwords");
        assert!(Bound::of(["128 0 1\n", srvs, "1 0 1 raw\n", uavs]).is_err(), "a raw table view at t1 without t0");
        assert!(Bound::of(["128 0 1\n", "shift 7\n143 1 0 96\n", "0 0 1 raw\n", uavs]).is_err(), "field 15 twice");
    }

    /// The one-surface forms of the sun passes never show up under their own names; with the switch their bytes
    /// stand in the place of the plain file and of the bound one.
    #[test]
    fn one_surface_forms_take_the_place_of_their_files_only_when_asked() {
        static SET: [(&str, &[u8]); 5] = [
            ("191ecaed66eea3b1.compute.dxil", b"plain"),
            ("191ecaed66eea3b1.compute.dxil.onesurface", b"one"),
            ("be6ce5d849d51127.compute.dxil", b"plain b"),
            ("be6ce5d849d51127.compute.dxil.bound", b"bound"),
            ("be6ce5d849d51127.compute.dxil.bound.onesurface", b"bound one"),
        ];
        let take = |on: bool| -> Vec<(String, Vec<u8>)> {
            forms_taken(all_entries(&Source::Embedded(&SET)).unwrap(), [on, false]).into_iter().map(|e| (e.name, e.bytes.unwrap().into_owned())).collect()
        };
        let own = |set: [(&str, &[u8]); 3]| set.map(|(n, b)| (n.to_owned(), b.to_vec())).to_vec();
        assert_eq!(take(false), own([SET[0], SET[2], SET[3]]));
        assert_eq!(take(true), own([(SET[0].0, b"one"), SET[2], (SET[3].0, b"bound one")]));
        // The set the program carries is held against a folder's in the same form.
        for on in [false, true] {
            let carried: Vec<_> = forms_taken_carried(&SET, [on, false]).into_iter().map(|(n, b)| (n.to_owned(), b.to_vec())).collect();
            assert_eq!(carried, take(on));
        }
    }

    /// A form with higher groups stands in the place of the bound one with its own switch only, beside the
    /// one-surface forms; and the rows are halved for a program whose groups are twice the title's alone.
    #[test]
    fn higher_groups_are_taken_with_their_switch_and_halve_the_rows() {
        static SET: [(&str, &[u8]); 4] = [
            ("34fb51b8a0312e82.compute.dxil.bound", b"bound"),
            ("34fb51b8a0312e82.compute.dxil.bound.highgroups", b"high"),
            ("191ecaed66eea3b1.compute.dxil", b"plain"),
            ("191ecaed66eea3b1.compute.dxil.onesurface", b"one"),
        ];
        for on in [[false, false], [true, false], [false, true], [true, true]] {
            let folder: Vec<_> =
                forms_taken(all_entries(&Source::Embedded(&SET)).unwrap(), on).into_iter().map(|e| (e.name, e.bytes.unwrap().into_owned())).collect();
            let want = [
                (SET[2].0.to_owned(), if on[0] { b"one".to_vec() } else { b"plain".to_vec() }),
                (SET[0].0.to_owned(), if on[1] { b"high".to_vec() } else { b"bound".to_vec() }),
            ];
            let mut folder_sorted = folder.clone();
            folder_sorted.sort();
            assert_eq!(folder_sorted, want, "{on:?}");
            let mut carried: Vec<_> = forms_taken_carried(&SET, on).into_iter().map(|(n, b)| (n.to_owned(), b.to_vec())).collect();
            carried.sort();
            assert_eq!(carried, want, "{on:?}");
        }
        let (title, high) = (Some([8, 4, 1]), Some([8, 8, 1]));
        assert_eq!(rows_of(high, title), 2);
        for (own, console) in [(title, title), (None, title), (high, None), (Some([16, 8, 1]), title), (Some([8, 16, 1]), title), (title, high)] {
            assert_eq!(rows_of(own, console), 1, "{own:?} for {console:?}");
        }
    }

    /// The bound forms are variants under the tag `bound`, taken only with the switch's tag, under the plain
    /// name (the path they were read from kept), and `LARP_SHADER_REPLACE_SKIP` does not leave them out.
    #[test]
    fn bound_forms_are_taken_with_their_tag_and_win_over_the_skip_list() {
        static SET: [(&str, &[u8]); 3] = [
            ("2dc364df5d3278b8.compute.dxil", b"plain"),
            ("2dc364df5d3278b8.compute.dxil.bound", b"bound"),
            ("f0c91b4d2578f5bf.compute.dxil", b"plain f"),
        ];
        assert_eq!(variant_of(SET[1].0), Some(("2dc364df5d3278b8.compute.dxil", BOUND_TAG)));
        let (off, taken) = pick(all_entries(&Source::Embedded(&SET)).unwrap(), &[]);
        assert_eq!(taken, 0);
        assert_eq!(off.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), [SET[0].0, SET[2].0]);
        assert!(off.iter().all(|e| !is_bound(e)));
        let (on, taken) = pick(all_entries(&Source::Embedded(&SET)).unwrap(), &[BOUND_TAG]);
        assert_eq!(taken, 1);
        assert_eq!(on.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), [SET[0].0, SET[2].0]);
        assert_eq!(on[0].bytes.as_deref().unwrap(), b"bound");
        assert!(is_bound(&on[0]) && !is_bound(&on[1]));
        // The tester profile's skip list names 2dc364df5d3278b8 and f0c91b4d2578f5bf here: the bound form stays.
        let list = parse_skip("2dc364df5d3278b8,f0c91b4d2578f5bf");
        let kept: Vec<&str> = on.iter().filter(|e| !(skipped_by(&e.name, &list) && !is_bound(e))).map(|e| e.name.as_str()).collect();
        assert_eq!(kept, [SET[0].0]);
        let kept_off: Vec<&str> = off.iter().filter(|e| !(skipped_by(&e.name, &list) && !is_bound(e))).map(|e| e.name.as_str()).collect();
        assert!(kept_off.is_empty());
        // And a folder's bound form is one by its file name too.
        let dir = folder_with(&SET, "bound");
        let (folder, _) = pick(all_entries(&Source::Folder { dir: dir.clone(), named: true }).unwrap(), &[BOUND_TAG]);
        assert!(is_bound(&folder[0]) && !is_bound(&folder[1]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A translation's interface made a bound form's: its table lists, view shifts, table constant views and their
    /// bias dword go where the form binds none; the shifts' dword comes in; where that dword is the
    /// translation's, the form is refused. What the layout adds is declared, of its shape; nothing else more.
    #[test]
    fn a_bound_form_takes_the_translations_interface_less_its_lists() {
        use larp_shader::emit::{SLOT_MEMORY, USER_CBV_BIAS, USER_PROMOTED_SRV_SHIFTS};
        let user = |index, slot, root| UserData { index, slot, root, dword: 0 };
        let translation = HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: vec![
                user(4, 0, RootType::Table),
                user(5, 1, RootType::Table),
                user(6, 0, RootType::Other(USER_GROUP_BASE)),
                user(7, 0, RootType::Other(USER_CBV_BIAS)),
            ],
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            table_cbvs: vec![(1, 24, 96), (0, 984, 2048)],
            root_srvs: vec![SLOT_TABLES, SLOT_SHIFTS, SLOT_MEMORY],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted: Default::default(),
        };
        let layout = bound_layout("2dc364df5d3278b8", "compute").unwrap().as_ref().unwrap();
        let bindings = bindings_of(layout);
        let mut with = translation.clone();
        with_bound(&mut with, layout, &bindings).expect("dword 7 is the bias dword, which goes");
        assert_eq!(with.root_srvs, [SLOT_MEMORY]);
        assert!(with.table_cbvs.is_empty());
        assert!(!with.user_data.iter().any(|u| u.root == RootType::Other(USER_CBV_BIAS)));
        assert!(with.user_data.iter().any(|u| u.index == 7 && u.root == RootType::Other(USER_PROMOTED_SRV_SHIFTS)));
        assert_eq!(with.user_data_dwords(), 8);
        for b in &bindings {
            assert!(declared_with(&with, Some(layout), b, b.lower), "{b}");
        }
        // Without the layout, its registers are not the translation's.
        assert!(bindings.iter().any(|b| !declared_with(&with, None, b, b.lower)));
        // A raw view where the layout has a typed one, a UAV it does not declare: not declared.
        let t = layout.tsrvs.iter().find(|t| t.3 != SHAPE_RAW).unwrap();
        assert!(!declared_with(&with, Some(layout), &binding(4, larp_shader::emit::PROMOTED_TABLE_SRV_SPACE, u32::from(t.0), 11), u32::from(t.0)));
        assert!(!declared_with(&with, Some(layout), &binding(6, larp_shader::emit::PROMOTED_TABLE_SRV_SPACE, 15, 2), 15));
        // A form that binds the lists keeps them.
        let mut lists = bindings.clone();
        lists.push(binding(4, ROOT_CBV_SPACE, u32::from(SLOT_TABLES), 11));
        let mut kept = translation.clone();
        with_bound(&mut kept, layout, &lists).unwrap();
        assert_eq!(kept.root_srvs, [SLOT_TABLES, SLOT_MEMORY]);
        // Dword 7 the translation's table: refused.
        let mut taken = translation.clone();
        taken.user_data[3] = user(7, 2, RootType::Table);
        assert!(with_bound(&mut taken, layout, &bindings).is_err());
    }

    /// The bound forms' sources: each plain source includes vodka's under `LARP_REPLACE_BOUND`, its layout files
    /// beside it, and build.rs compiles it once more under that define with the tag `bound`.
    #[test]
    fn the_bound_forms_are_built_from_their_sources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let build = std::fs::read_to_string(root.join("apps/larp/build.rs")).unwrap();
        for (hash, stage, _, _) in BOUND_LAYOUTS {
            let stem = format!("{hash}.{stage}");
            assert!(build.contains(&format!("(\"{stem}\", \"{BOUND_TAG}\", &[\"-DLARP_REPLACE_BOUND\"])")), "VARIANTS missing {stem}");
            let plain = std::fs::read_to_string(root.join(format!("shaders/replace/{stem}.hlsl"))).unwrap();
            assert!(plain.starts_with("#ifdef LARP_REPLACE_BOUND\n"), "{stem}");
            assert!(plain.contains(&format!("#include \"bound/{stem}.hlsli\"\n#else\n")), "{stem}");
            assert!(plain.trim_end().ends_with("#endif // LARP_REPLACE_BOUND"), "{stem}");
            let bound = std::fs::read_to_string(root.join(format!("shaders/replace/bound/{stem}.hlsli"))).unwrap();
            assert!(bound.starts_with("// Port of skuza-oss/vodka v0.8.1 (da4549a), GPL-3.0"), "{stem}");
        }
    }

    /// Our bound forms' sources (`LARP_REPLACE_BOUND_MORE`): each a source with no plain form that includes ours
    /// under that define, compiled only as its `bound` variant, with layout files that read and keep within the
    /// root signature beside a program's own user data.
    #[test]
    fn our_bound_forms_are_built_from_their_sources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let build = std::fs::read_to_string(root.join("apps/larp/build.rs")).unwrap();
        for (hash, stage, _, _) in BOUND_MORE_LAYOUTS {
            let stem = format!("{hash}.{stage}");
            assert!(build.contains(&format!("(\"{stem}\", \"{BOUND_TAG}\", &[\"-DLARP_REPLACE_BOUND_MORE\"])")), "VARIANTS missing {stem}");
            assert!(build.contains(&format!("    \"{stem}\",\n")), "VARIANT_ONLY missing {stem}");
            let plain = std::fs::read_to_string(root.join(format!("shaders/replace/{stem}.hlsl"))).unwrap();
            assert!(plain.contains(&format!("#ifdef LARP_REPLACE_BOUND_MORE\n#include \"bound/{stem}.hlsli\"\n#endif")), "{stem}");
            let bound = std::fs::read_to_string(root.join(format!("shaders/replace/bound/{stem}.hlsli"))).unwrap();
            assert!(bound.starts_with(&format!("// {hash}, compute: our bound form (LARP_REPLACE_BOUND_MORE")), "{stem}");
            assert!(bound.contains("skuza-oss/vodka v0.8.1, GPL-3.0"), "{stem}");
            let layout = bound_layout(hash, stage).expect("a layout").as_ref().expect("a layout that reads");
            assert!(layout.cbvs.iter().all(|c| c.0 >= 128) && layout.srvs.iter().all(|s| (128..144).contains(&s.0)), "{stem}");
            assert_eq!(layout.raw_views(), 0, "{stem}");
            // 64 dwords at most with their 8 user dwords (the bias dword gone, the shifts in dword 0) and the
            // lists' table (`pipeline::host`; past 64 the translation would run)
            assert_eq!(layout.shift, 0, "{stem}");
            let dwords = 8 + 2 * (layout.cbvs.len() + layout.srvs.len()) + layout.tsrvs.len() + layout.tuavs.len() + 1;
            assert!(dwords <= 64, "{stem}: {dwords}");
            assert!(bound_index(hash).is_some_and(|i| usize::from(i) >= BOUND_LAYOUTS.len()), "{stem}");
        }
        // vodka's keep their places
        assert_eq!(bound_index("940c2635dc1312f4"), Some(2));
    }

    /// `LARP_REPLACE_BOUND_MORE` asks for all of ours, or those it names by their hashes' heads; and either
    /// switch takes only its own bound forms, the other set's programs keeping their plain files.
    #[test]
    fn the_more_switch_takes_ours_alone() {
        let all: Vec<String> = BOUND_MORE_LAYOUTS.iter().map(|l| l.0.to_owned()).collect();
        assert_eq!(more_named(Some("1")), ["8bbcbda6008eaa37", "776d835da5ffa646", "577248728544d74b"]);
        assert_eq!(more_named(Some(" on ")), more_named(Some("1")));
        // be6c only by name
        assert_eq!(more_named(Some("be6c")), ["be6ce5d849d51127"]);
        assert_eq!(more_named(Some("8bbc,776d,5772,be6c")), all);
        assert!(more_named(None).is_empty() && more_named(Some("0")).is_empty() && more_named(Some("off")).is_empty());
        assert_eq!(more_named(Some("8bbc,5772")), ["8bbcbda6008eaa37", "577248728544d74b"]);
        assert_eq!(more_named(Some("8BBCbda6008eaa37")), ["8bbcbda6008eaa37"]);
        assert!(more_named(Some("8bb,f0c9,zzzz")).is_empty(), "too short, vodka's, not hex");
        let entry = |name: &str| Entry { name: name.to_owned(), path: Path::new(BUILT_IN).join(name), bytes: Ok(Cow::Borrowed(&[])) };
        let set = || {
            vec![
                entry("940c2635dc1312f4.compute.dxil"),
                entry("940c2635dc1312f4.compute.dxil.bound"),
                entry("8bbcbda6008eaa37.compute.dxil.bound"),
                entry("577248728544d74b.compute.dxil.bound"),
            ]
        };
        let names = |bound: bool, more: &[String]| -> Vec<String> {
            pick(asked_bound(set(), bound, more, &[], &[]), &[BOUND_TAG]).0.iter().map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned()).collect()
        };
        // ours alone, one named: vodka's plain file stays, the other of ours runs its translation
        assert_eq!(names(false, &more_named(Some("8bbc"))), ["8bbcbda6008eaa37.compute.dxil.bound", "940c2635dc1312f4.compute.dxil"]);
        // vodka's alone: none of ours
        assert_eq!(names(true, &[]), ["940c2635dc1312f4.compute.dxil.bound"]);
        // both
        assert_eq!(
            names(true, &more_named(Some("1"))),
            ["577248728544d74b.compute.dxil.bound", "8bbcbda6008eaa37.compute.dxil.bound", "940c2635dc1312f4.compute.dxil.bound"]
        );
    }

    /// Bound4 batch 1 sources (`LARP_REPLACE_BOUND4`): each is in `build.rs` `VARIANT_ONLY` and `VARIANTS`,
    /// includes its `bound/<stem>.hlsli` under `LARP_REPLACE_BOUND4`, has valid layout files that fit in the
    /// 64-dword root signature, and keeps `bound_index` after `BOUND_LAYOUTS` and `BOUND_MORE_LAYOUTS`.
    #[test]
    fn bound4_forms_are_built_from_their_sources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let build = std::fs::read_to_string(root.join("apps/larp/build.rs")).unwrap();
        assert_eq!(BOUND4_LAYOUTS.len(), BOUND4);
        for (hash, stage, _, _) in BOUND4_LAYOUTS {
            let stem = format!("{hash}.{stage}");
            assert!(
                build.contains(&format!("(\"{stem}\", \"{BOUND_TAG}\", &[\"-DLARP_REPLACE_BOUND4\"])")),
                "VARIANTS missing {stem}"
            );
            assert!(build.contains(&format!("    \"{stem}\",\n")), "VARIANT_ONLY missing {stem}");
            let plain = std::fs::read_to_string(root.join(format!("shaders/replace/{stem}.hlsl"))).unwrap();
            assert!(
                plain.contains(&format!("#ifdef LARP_REPLACE_BOUND4\n#include \"bound/{stem}.hlsli\"\n")),
                "{stem}"
            );
            let bound = std::fs::read_to_string(root.join(format!("shaders/replace/bound/{stem}.hlsli"))).unwrap();
            assert!(bound.starts_with(&format!("// {hash}, compute: our bound form (LARP_REPLACE_BOUND4")), "{stem}");
            assert!(bound.contains("skuza-oss/vodka v0.8.1, GPL-3.0"), "{stem}");
            let layout = bound_layout(hash, stage).expect("a layout").as_ref().expect("a layout that reads");
            assert!(layout.cbvs.iter().all(|c| c.0 >= 128) && layout.srvs.iter().all(|s| (128..144).contains(&s.0)), "{stem}");
            assert_eq!(layout.raw_views(), 0, "{stem}");
            assert!(layout.shift < 32, "{stem}: shift {}", layout.shift);
            let dwords = 8 + 2 * (layout.cbvs.len() + layout.srvs.len()) + layout.tsrvs.len() + layout.tuavs.len() + 1;
            assert!(dwords <= 64, "{stem}: {dwords}");
            assert!(
                bound_index(hash).is_some_and(|i| usize::from(i) >= BOUND_LAYOUTS.len() + BOUND_MORE),
                "{stem}"
            );
            let bindings = bindings_of(layout);
            layout.matches(&bindings).unwrap_or_else(|why| panic!("{stem}: {why}"));
        }
        // vodka's and bound3's keep their places
        assert_eq!(bound_index("940c2635dc1312f4"), Some(2));
        assert_eq!(bound_index("8bbcbda6008eaa37"), Some(4));
    }

    /// `LARP_REPLACE_BOUND4` is off by default, accepts `all`/`1`/`on`/`true` or comma/space-separated hash
    /// prefixes, and stays completely independent of `LARP_REPLACE_BOUND` and `LARP_REPLACE_BOUND_MORE`.
    #[test]
    fn the_bound4_switch_takes_batch1_alone() {
        let all: Vec<String> = BOUND4_LAYOUTS.iter().map(|l| l.0.to_owned()).collect();
        assert!(bound4_named(None).is_empty());
        assert!(bound4_named(Some("0")).is_empty());
        assert!(bound4_named(Some("off")).is_empty());
        assert_eq!(bound4_named(Some("all")), all);
        assert_eq!(bound4_named(Some(" ALL ")), all);
        assert_eq!(bound4_named(Some("1")), all);
        assert_eq!(bound4_named(Some("on")), all);
        assert_eq!(bound4_named(Some("true")), all);
        assert_eq!(
            bound4_named(Some("2f03,731a ddff")),
            ["2f03a2df10503cef", "731a39171b568298", "ddff4833d895caf0"]
        );
        assert_eq!(bound4_named(Some("731A39171B568298")), ["731a39171b568298"]);
        assert!(bound4_named(Some("2f0,8bbc,f0c9,zzzz")).is_empty(), "too short, bound3, vodka, not hex");

        let entry = |name: &str| Entry { name: name.to_owned(), path: Path::new(BUILT_IN).join(name), bytes: Ok(Cow::Borrowed(&[])) };
        let set = || {
            vec![
                entry("940c2635dc1312f4.compute.dxil"),
                entry("940c2635dc1312f4.compute.dxil.bound"),
                entry("8bbcbda6008eaa37.compute.dxil.bound"),
                entry("2f03a2df10503cef.compute.dxil.bound"),
                entry("731a39171b568298.compute.dxil.bound"),
            ]
        };
        let names = |bound: bool, more: &[String], b4: &[String]| -> Vec<String> {
            let tags: &[&str] = if bound || !more.is_empty() || !b4.is_empty() { &[BOUND_TAG] } else { &[] };
            pick(asked_bound(set(), bound, more, b4, &[]), tags)
                .0
                .iter()
                .map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        // Off by default: only plain files remain, zero bound forms.
        assert_eq!(names(false, &[], &[]), ["940c2635dc1312f4.compute.dxil"]);
        // Batch 1 subset only: vodka plain stays, bound3 stays off, only selected batch 1 loads.
        assert_eq!(
            names(false, &[], &bound4_named(Some("731a"))),
            ["731a39171b568298.compute.dxil.bound", "940c2635dc1312f4.compute.dxil"]
        );
        // Vodka + bound3 on, batch 1 off: none of batch 1 loads.
        assert_eq!(
            names(true, &more_named(Some("8bbc")), &[]),
            ["8bbcbda6008eaa37.compute.dxil.bound", "940c2635dc1312f4.compute.dxil.bound"]
        );
    }

    /// Bound4 batch 2 sources (`LARP_REPLACE_BOUND4_CARD`): each of the 13 new entries is in `build.rs`
    /// `VARIANT_ONLY` and `VARIANTS`, includes `bound/<stem>.hlsli` under `LARP_REPLACE_BOUND4_CARD`, has
    /// valid layout files, and keeps `bound_index` after `BOUND4_LAYOUTS`.
    #[test]
    fn bound4_card_forms_are_built_from_their_sources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let build = std::fs::read_to_string(root.join("apps/larp/build.rs")).unwrap();
        assert_eq!(BOUND4_CARD_LAYOUTS.len(), BOUND4_CARD);
        for (hash, stage, _, _) in BOUND4_CARD_LAYOUTS {
            let stem = format!("{hash}.{stage}");
            assert!(
                build.contains(&format!("(\"{stem}\", \"{BOUND_TAG}\", &[\"-DLARP_REPLACE_BOUND4_CARD\"])")),
                "VARIANTS missing {stem}"
            );
            assert!(build.contains(&format!("    \"{stem}\",\n")), "VARIANT_ONLY missing {stem}");
            let plain = std::fs::read_to_string(root.join(format!("shaders/replace/{stem}.hlsl"))).unwrap();
            assert!(
                plain.contains(&format!("#ifdef LARP_REPLACE_BOUND4_CARD\n#include \"bound/{stem}.hlsli\"\n")),
                "{stem}"
            );
            let bound = std::fs::read_to_string(root.join(format!("shaders/replace/bound/{stem}.hlsli"))).unwrap();
            assert!(bound.starts_with(&format!("// {hash}, compute: our bound form (LARP_REPLACE_BOUND4_CARD")), "{stem}");
            let layout = bound_layout(hash, stage).expect("a layout").as_ref().expect("a layout that reads");
            assert!(layout.cbvs.iter().all(|c| c.0 >= 128) && layout.srvs.iter().all(|s| (128..144).contains(&s.0)), "{stem}");
            assert_eq!(layout.raw_views(), 0, "{stem}");
            assert!(layout.shift < 32, "{stem}: shift {}", layout.shift);
            assert!(
                bound_index(hash).is_some_and(|i| usize::from(i) >= BOUND_LAYOUTS.len() + BOUND_MORE + BOUND4),
                "{stem}"
            );
            let bindings = bindings_of(layout);
            layout.matches(&bindings).unwrap_or_else(|why| panic!("{stem}: {why}"));
        }
    }

    /// `LARP_REPLACE_BOUND4_CARD` is off by default, enables `be6ce5d849d51127` + all 13 new batch 2
    /// computes (14 total) on `all`/`1`/`on`/`true` or by 4+ hex prefix, and stays independent of
    /// `LARP_REPLACE_BOUND`, `LARP_REPLACE_BOUND_MORE` and `LARP_REPLACE_BOUND4`.
    #[test]
    fn the_bound4_card_switch_takes_batch2_alone() {
        assert!(bound4_card_named(None).is_empty());
        assert!(bound4_card_named(Some("0")).is_empty());
        assert!(bound4_card_named(Some("off")).is_empty());
        let all = bound4_card_named(Some("all"));
        assert_eq!(all.len(), BOUND4_CARD + 1);
        assert_eq!(all[0], "be6ce5d849d51127");
        assert_eq!(bound4_card_named(Some("1")), all);
        assert_eq!(bound4_card_named(Some("be6c,6f22 9a33")), ["be6ce5d849d51127", "6f225b641c5b0708", "9a33a94e28209a2f"]);
        assert!(bound4_card_named(Some("2f03,8bbc,f0c9,zzzz")).is_empty());
        let entry = |name: &str| Entry { name: name.to_owned(), path: Path::new(BUILT_IN).join(name), bytes: Ok(Cow::Borrowed(&[])) };
        let set = || {
            vec![
                entry("be6ce5d849d51127.compute.dxil.bound"),
                entry("6f225b641c5b0708.compute.dxil.bound"),
                entry("2f03a2df10503cef.compute.dxil.bound"),
                entry("8bbcbda6008eaa37.compute.dxil.bound"),
            ]
        };
        let names = |more: &[String], b4: &[String], b2: &[String]| -> Vec<String> {
            let tags: &[&str] = if !more.is_empty() || !b4.is_empty() || !b2.is_empty() { &[BOUND_TAG] } else { &[] };
            pick(asked_bound(set(), false, more, b4, b2), tags)
                .0
                .iter()
                .map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert!(names(&[], &[], &[]).is_empty());
        assert_eq!(
            names(&[], &[], &bound4_card_named(Some("be6c,6f22"))),
            ["6f225b641c5b0708.compute.dxil.bound", "be6ce5d849d51127.compute.dxil.bound"]
        );
        // LARP_REPLACE_BOUND_MORE=1 still leaves be6c out when LARP_REPLACE_BOUND4_CARD is off
        assert_eq!(names(&more_named(Some("1")), &[], &[]), ["8bbcbda6008eaa37.compute.dxil.bound"]);
    }
}
