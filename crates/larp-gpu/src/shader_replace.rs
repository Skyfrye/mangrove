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
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    USER_GROUP_BASE, UserData,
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
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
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

/// [`tags_for`] the process's switches.
fn variant_tags() -> &'static [&'static str] {
    let (mean, tile) = lamp_switches();
    tags_for(mean, tile)
}

/// The plain name and the tag of a variant's name (`<hash>.<stage>.dxil.<tag>`, a tag of
/// [`tags_for`]'s; any other name is no variant).
fn variant_of(name: &str) -> Option<(&str, &str)> {
    let at = name.find(".dxil.")?;
    let tag = &name[at + ".dxil.".len()..];
    tags_for(true, true).contains(&tag).then(|| (&name[..at + ".dxil".len()], tag))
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
    Ok(pick(all_entries(source)?, variant_tags()).0)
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
        entries.retain(|e| !skipped_by(&e.name, skip_list()));
        // The leaf variants in use are part of the set ([`sun_leaf_alpha`]); off, nothing is.
        if let (true, Ok(source)) = (sun_leaf_alpha(), &source) {
            overlay(&mut entries, leaf_entries(source));
        }
        digest_of(&entries)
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
    // The carried set with its variants settled as the folder's were ([`pick`]).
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
    let (entries, variants) = pick(all_entries(source)?, variant_tags());
    let (mean, tile) = lamp_switches();
    tracing::info!(
        mean,
        tile,
        variants,
        "lamp shadow atlas filters (LARP_LAMP_MEAN: the mean of nine for the sum; LARP_LAMP_TILE: reads kept to \
         the lane's own tile; both off unless set): {variants} replacement shaders taken in their variant form"
    );
    if let Source::Folder { dir, named: true } = source {
        against_carried(dir, &entries);
    }
    // `LARP_SHADER_REPLACE_SKIP` ([`skip_list`]): those replacements' files are not read.
    let list = skip_list();
    let (left_out, mut entries): (Vec<Entry>, Vec<Entry>) = entries.into_iter().partition(|e| skipped_by(&e.name, list));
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
        } else if !left_out.iter().any(|e| skipped_by(&e.name, std::slice::from_ref(s))) {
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
                Ok((views, heap)) => {
                    let file = files.get_mut(&key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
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
/// ([`View`]); and a line `heap` for a replacement that also picks
/// structures from the view heap. Whether it has that line.
fn views(e: &Entry) -> Result<(Vec<View>, bool), String> {
    let text = e.text()?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad =
            |what: &str| format!("line {}: {what} (a line is `<k> <root parameter> <dword>` [positions])", n + 1);
        let mut words: Vec<&str> = line.split_whitespace().collect();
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
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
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
        interface: None,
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
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), immediate samplers
/// at `s<n> space0`. A structure binds only at a host structure's slot
/// (`t<SLOT_RTAS + k>`), and nothing else does.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs)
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
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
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
    let with = match with_views(host, &file.views) {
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
        (unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))).then_some(b)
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
    // The replacement's own code says how it reads its views: no place is
    // shown an unsigned twin for it (`crate::halves`).
    host.half_views.clear();
    host.half_accesses = 0;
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
    Some(&file.path)
}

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
}
