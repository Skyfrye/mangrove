//! The drain diet's glue: what a command of the title's touches, worked
//! out from what the title set on its list.
//!
//! - [`ProgramClass`]: what a host pipeline's programs can reach, worked out
//!   once when the pipeline is made ([`class_made`]).
//! - [`Shadow`]: the pipeline, the compute and graphics roots and the
//!   targets the title set on a list, and the layout its last barrier entry
//!   gave each texture. Fed by the title's entry points in the title's
//!   order, so it is the same in both recording ways. It reads neither
//!   `crate::draw::State` nor `Prime`.
//! - [`compute_accs`]: the accesses of a dispatch. [`draw_accs`]: those of
//!   a draw, from a part worked out once per pipeline ([`draw_part`]), the
//!   targets' part worked out once per target set, and, only for a program
//!   with unordered views, those views. [`copy_accs`], [`clear_accs`]:
//!   those of the title's copies, resolves and clears.
//!
//! Where a program reaches only the views its tables name at places fixed
//! in its code and its root views, the accesses are exact. Everything else
//! is a class of memory (`Shader`, `All`): more than the program touches,
//! never less.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::Kind;
use super::model::{Acc, BLIND, Res, Tex};
use crate::pipeline::Translated;

/// What a program can read beyond its exact views.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Reads {
    /// Only the views its tables name and its root views.
    Exact,
    /// Any buffer and any texture in a readable layout. (No rule gives it
    /// yet: for programs shown to pick buffers only.)
    #[allow(dead_code)]
    Readable,
    /// All a shader can reach: it picks views from the heap.
    Shader,
    /// Everything: title memory by address, or code that is not known.
    All,
}

/// What a program can write.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Writes {
    None,
    /// Only its unordered views.
    Exact,
    /// Any view a shader can write.
    Shader,
    All,
}

impl Reads {
    pub(crate) const COUNT: usize = 4;
    pub(crate) const NAMES: [&'static str; 4] = ["exact", "readable", "shader", "all"];
}

impl Writes {
    pub(crate) const COUNT: usize = 4;
    pub(crate) const NAMES: [&'static str; 4] = ["none", "exact", "shader", "all"];
}

/// Where a program's code takes its view descriptors from, beyond what its
/// used-resource list says ([`places`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Places {
    /// Every view is a root view, or lies in a table at a place fixed in
    /// the code: the used-resource list names all it can reach.
    Fixed,
    /// A view comes from a table at a place the code computes (an offset,
    /// a lane's own entry), from the view heap, or from title memory.
    Picked,
    /// The code could not be read.
    Unknown,
}

/// Where the program of `container` takes its view descriptors from.
///
/// The used-resource list names a table's entries, not how the code reaches
/// them: a program may load a descriptor at an offset it computes, and the
/// host gives it the whole table's list. The translator's own tracing tells
/// (`larp_shader::resource::track`, as `Lower::note_slot` reads it): a
/// descriptor loaded through a table is fixed when its load has no computed
/// term and is no waterfall load.
pub(crate) fn places(container: &[u8]) -> Places {
    match odd_place(container) {
        Ok(None) => Places::Fixed,
        Ok(Some(_)) => Places::Picked,
        Err(()) => Places::Unknown,
    }
}

/// The first view of the program of `container` that is not at a fixed
/// place, by a word that says why; none: all are fixed. `Err`: the code
/// could not be read.
pub(crate) fn odd_place(container: &[u8]) -> Result<Option<&'static str>, ()> {
    use larp_shader::{Container, FourCC, HwStage};
    // (The quad mask stage the layer makes: no program of the title's, no
    // view.)
    if container.is_empty() {
        return Ok(None);
    }
    let c = Container::parse(container).map_err(|_| ())?;
    let part = c.part(FourCC::DXIL).ok_or(())?;
    let programs = larp_shader::native_programs(part.data).map_err(|_| ())?;
    let native = programs
        .iter()
        .find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))
        .ok_or(())?;
    let p = larp_shader::spill::build(native).map_err(|_| ())?;
    let st = larp_shader::structure::structure(&p);
    let res = larp_shader::resource::track(&p, &native.layout, native.stage, st.as_ref().ok()).map_err(|_| ())?;
    odd_place_of(&res, &native.layout)
}

/// [`places`] of a program's traced resources and root layout.
pub(crate) fn places_of(res: &larp_shader::resource::Resources, layout: &[larp_shader::RootParam]) -> Places {
    match odd_place_of(res, layout) {
        Ok(None) => Places::Fixed,
        Ok(Some(_)) => Places::Picked,
        Err(()) => Places::Unknown,
    }
}

/// [`odd_place`] of a program's traced resources and root layout.
fn odd_place_of(
    res: &larp_shader::resource::Resources,
    layout: &[larp_shader::RootParam],
) -> Result<Option<&'static str>, ()> {
    use larp_shader::RootType;
    use larp_shader::resource::{MEMORY, Role, Source};
    let address = |load: &larp_shader::resource::Site| res.scalar.iter().find(|s| s.0 == *load).map(|s| s.1);
    for d in res.descriptors.iter().filter(|d| d.role == Role::Resource) {
        for leaf in d.source.leaves() {
            let odd = match leaf {
                Source::Loaded { load, .. } | Source::Fetched { load, .. } => {
                    let a = address(load).ok_or(())?;
                    match layout.get(a.param).map(|p| p.root) {
                        Some(RootType::Table) if !matches!(leaf, Source::Loaded { .. }) => Some("fetched from a table"),
                        Some(RootType::Table) if a.dynamic.is_some() => Some("a table at a computed offset"),
                        Some(RootType::Table) if res.waterfall.loads.contains(load) => Some("a table, each lane its own"),
                        Some(RootType::Table) => None,
                        Some(RootType::ResourceHeap) => Some("the view heap"),
                        // A root view, or the code's own table.
                        Some(_) => None,
                        None => (a.param == MEMORY).then_some("title memory"),
                    }
                }
                Source::Built { address, .. } => (address.param == MEMORY).then_some("built from title memory"),
                Source::Constant(_) => None,
                // (`leaves` gives no source that picks from others.)
                _ => Some("a source not known"),
            };
            if odd.is_some() {
                return Ok(odd);
            }
        }
    }
    Ok(None)
}

/// What the host pipeline says of a stage beyond its translation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StageFacts {
    /// The stage runs its translation without its replacement.
    pub(crate) fallback: bool,
    /// Its replacement picks structures from the view heap.
    pub(crate) heap_structures: bool,
    /// It walks structures by the sites table.
    pub(crate) walks_listed: bool,
    pub(crate) places: Places,
}

impl StageFacts {
    #[cfg(test)]
    pub(crate) const PLAIN: StageFacts =
        StageFacts { fallback: false, heap_structures: false, walks_listed: false, places: Places::Fixed };
}

/// What a stage's program can read and write. The rows, the first that
/// holds deciding each side:
///
/// | The program | Reads | Writes |
/// |---|---|---|
/// | is replaced, runs a fallback translation, picks or walks structures, or its code could not be read | `All` | `All` |
/// | reads title memory by address | `All` | as below |
/// | stores by address | as below | `All` |
/// | picks views (the heap's stride table, a view at a place its code computes, a view picked by a root constant, a used resource of a kind not known) | `Shader` | `Shader` if it stores, else `None` |
/// | none of these: tables at fixed places and root views | `Exact` | `Exact` if it stores, else `None` |
pub(crate) fn stage_levels(t: &Translated, facts: StageFacts) -> (Reads, Writes) {
    use larp_shader::emit::{SLOT_MEMORY, SLOT_STRIDES};
    use larp_shader::{ResourceType, RootType};
    if t.replaced
        || facts.fallback
        || facts.heap_structures
        || facts.walks_listed
        || facts.places == Places::Unknown
    {
        return (Reads::All, Writes::All);
    }
    let stores = t.stores || t.stores_images;
    let odd = t.used.iter().any(|u| {
        matches!(u.kind, ResourceType::Other(_))
            || !matches!(
                u.root,
                RootType::Table
                    | RootType::Descriptor
                    | RootType::Constants
                    | RootType::ImmediateSampler
                    | RootType::SamplerHeap
            )
    });
    let picks = t.host.root_srvs.contains(&SLOT_STRIDES)
        || facts.places == Places::Picked
        || !t.host.root_indexed_views.is_empty()
        || odd;
    let mut reads = if picks { Reads::Shader } else { Reads::Exact };
    let mut writes = match (stores, picks) {
        (false, _) => Writes::None,
        (true, true) => Writes::Shader,
        (true, false) => Writes::Exact,
    };
    if t.host.root_srvs.contains(&SLOT_MEMORY) {
        reads = Reads::All;
    }
    if t.stores_by_address {
        writes = Writes::All;
    }
    (reads, writes)
}

/// One view a program reaches through a table, at a place fixed in its code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct ViewUse {
    /// The title's root parameter of the table, and the view's dword in it.
    pub(crate) slot: u8,
    pub(crate) dword: u32,
    pub(crate) unordered: bool,
    /// Whether its stage can store to buffers, and to textures.
    pub(crate) stores: bool,
    pub(crate) stores_images: bool,
}

/// One root view a program reads or writes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct RootUse {
    pub(crate) slot: u8,
    pub(crate) unordered: bool,
    pub(crate) stores: bool,
}

/// What a host pipeline's programs can reach, worked out once when it is
/// made.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ProgramClass {
    pub(crate) reads: Reads,
    pub(crate) writes: Writes,
    pub(crate) views: Vec<ViewUse>,
    pub(crate) roots: Vec<RootUse>,
    /// An indirect dispatch of it is clamped by the layer
    /// (`crate::indirect::bounded` says no).
    pub(crate) clamped: bool,
    /// Its name's number ([`name`]).
    pub(crate) who: u32,
    /// The fallback table keeps it blind (`super::kept`).
    pub(crate) kept: bool,
}

/// The class of a pipeline whose stages are `stages`: each stage's
/// translation and facts.
pub(crate) fn class_of<'a>(stages: impl Iterator<Item = (&'a Translated, StageFacts)>) -> ProgramClass {
    use larp_shader::emit::sites::SLOT_RTAS;
    use larp_shader::{ResourceType, RootType};
    let mut class = ProgramClass {
        reads: Reads::Exact,
        writes: Writes::None,
        views: Vec::new(),
        roots: Vec::new(),
        clamped: false,
        who: super::track::NOBODY,
        kept: false,
    };
    for (t, facts) in stages {
        let (reads, writes) = stage_levels(t, facts);
        class.reads = class.reads.max(reads);
        class.writes = class.writes.max(writes);
        for u in t.used.iter().filter(|u| u.root == RootType::Table) {
            let unordered = match u.kind {
                ResourceType::Srv | ResourceType::Cbv => false,
                ResourceType::Uav => true,
                ResourceType::Sampler | ResourceType::Other(_) => continue,
            };
            let view = ViewUse {
                slot: u.slot,
                dword: u.table_offset_dwords,
                unordered,
                stores: t.stores,
                stores_images: t.stores_images,
            };
            match class.views.iter_mut().find(|v| (v.slot, v.dword) == (view.slot, view.dword)) {
                Some(v) => {
                    v.unordered |= view.unordered;
                    v.stores |= view.stores;
                    v.stores_images |= view.stores_images;
                }
                None => class.views.push(view),
            }
        }
        // (The layer's own root views lie from the structures' slots up.)
        let title = |slots: &'a [u8]| slots.iter().copied().filter(|&s| s < SLOT_RTAS);
        let roots = title(&t.host.root_cbvs)
            .chain(title(&t.host.root_srvs))
            .map(|slot| RootUse { slot, unordered: false, stores: false })
            .chain(title(&t.host.root_uavs).map(|slot| RootUse { slot, unordered: true, stores: t.stores }));
        for root in roots {
            match class.roots.iter_mut().find(|r| r.slot == root.slot) {
                Some(r) => {
                    r.unordered |= root.unordered;
                    r.stores |= root.stores;
                }
                None => class.roots.push(root),
            }
        }
    }
    class
}

/// The pipelines made, by their reads and their writes; compute pipelines
/// first, then the others. And the stages by their [`Places`].
static MADE: [[AtomicU64; Reads::COUNT + Writes::COUNT]; 2] =
    [const { [const { AtomicU64::new(0) }; Reads::COUNT + Writes::COUNT] }; 2];
static PLACES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The class of a host pipeline just made from `stages`, named `name`
/// (as the census names its programs); `clamped`: an indirect dispatch of
/// it is clamped. None, and nothing looked at, with the switch unset.
pub(crate) fn class_made(
    stages: &[crate::pipeline::host::Stage],
    compute: bool,
    name: impl FnOnce() -> String,
) -> Option<Box<ProgramClass>> {
    if !super::on() {
        return None;
    }
    let facts: Vec<StageFacts> = stages
        .iter()
        .map(|s| StageFacts {
            fallback: s.fallback,
            heap_structures: s.heap_structures,
            walks_listed: s.walks_listed,
            places: places_known(&s.shader),
        })
        .collect();
    let mut class = class_of(stages.iter().zip(&facts).map(|(s, f)| (s.translated(), *f)));
    class.clamped =
        compute && stages.first().is_some_and(|s| crate::indirect::bounded(s.shader.hash.as_str()).is_none());
    let name = name();
    class.kept = super::kept(&name);
    class.who = name_id(name);
    count_made(&class, compute);
    Some(Box::new(class))
}

fn count_made(class: &ProgramClass, compute: bool) {
    let made = &MADE[usize::from(!compute)];
    made[class.reads as usize].fetch_add(1, Relaxed);
    made[Reads::COUNT + class.writes as usize].fetch_add(1, Relaxed);
}

/// [`places`] of a shader, worked out once per program.
fn places_known(shader: &crate::pipeline::Shader) -> Places {
    static KNOWN: Mutex<Option<HashMap<String, Places>>> = Mutex::new(None);
    let known = |map: &mut Option<HashMap<String, Places>>| map.get_or_insert_with(HashMap::new).get(&shader.hash).copied();
    if let Some(places) = known(&mut KNOWN.lock().unwrap_or_else(|e| e.into_inner())) {
        return places;
    }
    // (Not under the lock: the tracing takes a while.)
    let places = places(shader.container());
    let mut map = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if map.get_or_insert_with(HashMap::new).insert(shader.hash.clone(), places).is_none() {
        PLACES[places as usize].fetch_add(1, Relaxed);
    }
    places
}

/// The line of the classes of the pipelines made since the start.
pub(crate) fn classes_line() -> String {
    classes_text(&MADE.each_ref().map(|made| made.each_ref().map(|a| a.load(Relaxed))), PLACES.each_ref().map(|a| a.load(Relaxed)))
}

/// [`classes_line`] of the pipelines made by reads then writes (compute,
/// then the others) and of the programs by their [`Places`].
fn classes_text(made: &[[u64; Reads::COUNT + Writes::COUNT]; 2], places: [u64; 3]) -> String {
    let side = |n: &[u64]| {
        let list = |names: &[&str], n: &[u64]| {
            names.iter().zip(n).map(|(name, n)| format!("{name} {n}")).collect::<Vec<_>>().join(", ")
        };
        format!(
            "{}: {}; writes {}",
            n[..Reads::COUNT].iter().sum::<u64>(),
            list(&Reads::NAMES, &n[..Reads::COUNT]),
            list(&Writes::NAMES, &n[Reads::COUNT..])
        )
    };
    format!(
        "drain diet classes: compute pipelines made {}; other pipelines made {}; programs whose views lie at fixed \
         places {}, picked {}, not read {}",
        side(&made[0]),
        side(&made[1]),
        places[0],
        places[1],
        places[2],
    )
}

/// The names of the programs, by their number. The first are the kinds of
/// command ([`Kind`]): a command with no program known (a copy, a clear, a
/// draw whose pipeline is not made) goes by its kind.
fn names() -> &'static Mutex<(Vec<String>, HashMap<String, u32>)> {
    static NAMES: OnceLock<Mutex<(Vec<String>, HashMap<String, u32>)>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let kinds: Vec<String> = Kind::NAMES.iter().map(|k| format!("({k})")).collect();
        Mutex::new((kinds, HashMap::new()))
    })
}

/// The number of the program name `name` (one per name).
pub(crate) fn name_id(name: String) -> u32 {
    let mut names = names().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = names.1.get(&name) {
        return id;
    }
    let id = names.0.len() as u32;
    names.0.push(name.clone());
    names.1.insert(name, id);
    id
}

/// The name of number `who`.
pub(crate) fn name(who: u32) -> String {
    if who == super::track::NOBODY {
        return "(before the list, or the layer)".to_owned();
    }
    let names = names().lock().unwrap_or_else(|e| e.into_inner());
    names.0.get(who as usize).cloned().unwrap_or_else(|| format!("(program {who})"))
}

/// A compute root argument as the title set it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Root {
    #[default]
    None,
    /// A table's first descriptor (an address in a heap).
    Table(u64),
    /// A root view's address, and the size the engine stored for it (0:
    /// none).
    View(u64, u64),
}

/// A hasher of texture objects' addresses: they are aligned, so the bits
/// above the low ones tell them apart.
#[derive(Default, Clone, Copy)]
pub(crate) struct ByAddress(u64);

impl std::hash::Hasher for ByAddress {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    fn write_usize(&mut self, n: usize) {
        self.0 = (n as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

type Layouts = HashMap<usize, bool, std::hash::BuildHasherDefault<ByAddress>>;

/// The targets the title set on a list.
#[derive(Default)]
struct Targets {
    /// The title textures bound as colour targets and as depth.
    textures: Vec<usize>,
    /// One write of each as a target; of everything where a handle had no
    /// view recorded behind it. Worked out once per set.
    accs: Vec<Acc>,
    /// Which set of the list's this is, counted on over its resets too.
    serial: usize,
}

/// What the title has set on a list since its reset: the pipeline, the
/// compute and the graphics roots, the targets, and what its last barrier
/// entry said of each texture.
#[derive(Default)]
pub(crate) struct Shadow {
    /// The title's pipeline object (0: none).
    pub(crate) pipeline: usize,
    /// Which setting of the pipeline this is, counted on over the resets.
    pipeline_serial: usize,
    roots: Vec<Root>,
    graphics: Vec<Root>,
    targets: Targets,
    /// Per title texture: whether the last entry for it in this list took
    /// it to an unordered-access layout.
    layouts: Layouts,
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    // (A root signature has at most 64 dwords: no parameter past that.)
    let slot = slot as usize;
    if slot >= 256 {
        return;
    }
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

impl Shadow {
    /// The list is reset with `pipeline`.
    pub(crate) fn reset(&mut self, pipeline: usize) {
        self.set_pipeline(pipeline);
        self.roots.clear();
        self.graphics.clear();
        self.set_targets(&[], false);
        self.layouts.clear();
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: usize) {
        self.pipeline = pipeline;
        self.pipeline_serial += 1;
    }

    /// The title set compute table `slot` to `handle`.
    pub(crate) fn set_table(&mut self, slot: u32, handle: u64) {
        set(&mut self.roots, slot, Root::Table(handle));
    }

    /// The title set compute root view `slot` to `address`, of `size`
    /// bytes if the engine said (else 0).
    pub(crate) fn set_view(&mut self, slot: u32, address: u64, size: u64) {
        set(&mut self.roots, slot, Root::View(address, size));
    }

    pub(crate) fn root(&self, slot: u8) -> Root {
        self.roots.get(usize::from(slot)).copied().unwrap_or_default()
    }

    /// The title set graphics table `slot` to `handle`.
    pub(crate) fn set_graphics_table(&mut self, slot: u32, handle: u64) {
        set(&mut self.graphics, slot, Root::Table(handle));
    }

    /// The title set graphics root view `slot` to `address`, of `size`
    /// bytes if the engine said (else 0).
    pub(crate) fn set_graphics_view(&mut self, slot: u32, address: u64, size: u64) {
        set(&mut self.graphics, slot, Root::View(address, size));
    }

    pub(crate) fn graphics_root(&self, slot: u8) -> Root {
        self.graphics.get(usize::from(slot)).copied().unwrap_or_default()
    }

    /// The title set its targets: the title textures of the colour views
    /// and of the depth view are `textures`; `unknown`: a handle had no
    /// view recorded behind it, so what is drawn into is not known. The
    /// draws' writes of them are worked out here, once.
    pub(crate) fn set_targets(&mut self, textures: &[usize], unknown: bool) {
        let t = &mut self.targets;
        t.serial += 1;
        t.textures.clear();
        t.accs.clear();
        for &texture in textures {
            if texture != 0 && !t.textures.contains(&texture) {
                t.textures.push(texture);
                t.accs.push(Acc::write(Res::Texture(texture, Tex::Target)));
            }
        }
        if unknown {
            t.accs.clear();
            t.accs.push(Acc::write(Res::All));
        }
    }

    /// Whether title texture `resource` is bound as a target.
    pub(crate) fn is_target(&self, resource: usize) -> bool {
        self.targets.textures.contains(&resource)
    }

    /// The writes of a draw into the targets set.
    pub(crate) fn target_accs(&self) -> &[Acc] {
        &self.targets.accs
    }

    /// What names the pipeline setting and the target set to the tracker
    /// (`track::Tag`, with the pipeline's class).
    pub(crate) fn serials(&self) -> (usize, usize) {
        (self.pipeline_serial, self.targets.serial)
    }

    /// The title's entry for texture `resource` says the layout after is
    /// an unordered-access one (or not).
    pub(crate) fn stated(&mut self, resource: usize, unordered: bool) {
        self.layouts.insert(resource, unordered);
    }

    /// The layout a texture is used in through an unordered view:
    /// `Unordered` only when the title's last entry for it in this list
    /// says so.
    pub(crate) fn layout(&self, resource: usize) -> Tex {
        if self.layouts.get(&resource).copied().unwrap_or(false) { Tex::Unordered } else { Tex::Plain }
    }

    /// Nothing was set since the list was made or reset.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.pipeline == 0
            && self.roots.is_empty()
            && self.graphics.is_empty()
            && self.targets.accs.is_empty()
            && self.layouts.is_empty()
    }
}

/// What a view is of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Seen {
    /// A null view: no memory.
    Nothing,
    /// Title memory: first byte, and the byte after its last.
    Range(u64, u64),
    /// A title texture, by its object.
    Texture(usize),
    /// A texture the title placed in memory: which object the host shows
    /// there is not asked (the asking makes it).
    Placed,
    /// No view is recorded there, or its resource is gone.
    Unknown,
}

/// The title's views and buffers, as the glue asks for them.
pub(crate) trait World {
    /// What the view recorded at `handle` is of, and its counter's memory.
    fn view(&self, handle: u64) -> (Seen, Option<(u64, u64)>);
    /// The title buffer holding `address`: its start and length.
    fn extent(&self, address: u64) -> Option<(u64, u64)>;
}

/// The title's views and buffers as the layer knows them
/// (`crate::descriptor`, `crate::resource`, `crate::shadow`); the steps are
/// those of the diagnostics' `State::view_keys` in `crate::draw`.
pub(crate) struct Title;

impl World for Title {
    fn view(&self, handle: u64) -> (Seen, Option<(u64, u64)>) {
        use crate::descriptor::View;
        let Some(view) = crate::descriptor::view(handle) else {
            return (Seen::Unknown, None);
        };
        let whole = |r: usize| {
            crate::resource::buffer_bytes(r as crate::object::This)
                .map(|(base, size)| (base as u64, (base as u64).saturating_add(size.max(1))))
        };
        let counter = match &view {
            View::Unordered(_, counter, _) if *counter != 0 => whole(*counter),
            _ => None,
        };
        let seen = match &view {
            View::Constant(address, size) => Seen::Range(*address, address.saturating_add(u64::from(*size).max(1))),
            View::Sampler(_) | View::ConsoleSampler(_) => Seen::Unknown,
            View::Shader(0, _) | View::Unordered(0, _, _) => Seen::Nothing,
            _ => match (crate::descriptor::host::buffer_range(&view), &view) {
                (Some((at, len)), _) => Seen::Range(at, at.saturating_add(len.max(1))),
                (None, View::Shader(r, _) | View::Unordered(r, _, _)) => match whole(*r) {
                    Some((from, to)) => Seen::Range(from, to),
                    None => Seen::Texture(*r),
                },
                (None, _) => Seen::Placed,
            },
        };
        (seen, counter)
    }

    fn extent(&self, address: u64) -> Option<(u64, u64)> {
        crate::shadow::extent(address)
    }
}

/// What working out a command's accesses met, for the coverage line.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Met {
    /// Views that could not be resolved (each became `All`).
    pub(crate) unresolved: u32,
    /// Views of textures placed in memory (each became `Shader`).
    pub(crate) placed: u32,
}

/// The accesses of a dispatch of the pipeline whose class is `class` (none:
/// no host pipeline yet) with the roots of `shadow`, into `accs` (emptied
/// first).
///
/// - No class, or a program that reads and writes everything: blind.
/// - A side that is a class of memory is one access of that class.
/// - A side that is exact: each view the program names in a table and each
///   root view, resolved through `world`. A buffer view is its range of
///   title memory, a texture view its texture, `Unordered` only when the
///   title's last entry for it in this list says an unordered-access
///   layout, else `Plain`. An unordered view is written when its stage
///   stores to that kind of memory (buffers, textures), else read.
/// - A root view is the title buffer that holds its address (the host
///   binds it on that buffer's copy), with its own size if that reaches
///   further. Not in a buffer and without a size: `Readable` when read,
///   `All` when written.
/// - A view that cannot be resolved (no table set, no record, a resource
///   gone): `All`. A view of a texture placed in memory: `Shader`.
pub(crate) fn compute_accs(
    shadow: &Shadow,
    class: Option<&ProgramClass>,
    world: &impl World,
    accs: &mut Vec<Acc>,
) -> Met {
    accs.clear();
    let mut met = Met::default();
    let Some(class) = class.filter(|c| !(c.reads == Reads::All && c.writes == Writes::All)) else {
        accs.extend_from_slice(&BLIND);
        return met;
    };
    match class.reads {
        Reads::Exact => {}
        Reads::Readable => accs.push(Acc::read(Res::Readable)),
        Reads::Shader => accs.push(Acc::read(Res::Shader)),
        Reads::All => accs.push(Acc::read(Res::All)),
    }
    match class.writes {
        Writes::None | Writes::Exact => {}
        Writes::Shader => accs.push(Acc::write(Res::Shader)),
        Writes::All => accs.push(Acc::write(Res::All)),
    }
    let (reads, writes) = (class.reads == Reads::Exact, class.writes == Writes::Exact);
    if !reads && !writes {
        return met;
    }
    // An access of one view: kept if its side is exact (the other side's
    // class holds it already).
    let push = |accs: &mut Vec<Acc>, res: Res, write: bool| {
        if if write { writes } else { reads } {
            let acc = Acc { res, write };
            if !accs.contains(&acc) {
                accs.push(acc);
            }
        }
    };
    for v in &class.views {
        let any = v.stores || v.stores_images;
        let (seen, counter) = match shadow.root(v.slot) {
            Root::Table(table) => world.view(table.wrapping_add(u64::from(v.dword) * 4)),
            _ => (Seen::Unknown, None),
        };
        match seen {
            Seen::Nothing => {}
            Seen::Range(from, to) => push(accs, Res::Range(from, to), v.unordered && v.stores),
            Seen::Texture(resource) => {
                push(accs, Res::Texture(resource, shadow.layout(resource)), v.unordered && v.stores_images)
            }
            Seen::Placed => {
                met.placed += 1;
                push(accs, Res::Shader, v.unordered && any);
            }
            Seen::Unknown => {
                met.unresolved += 1;
                push(accs, Res::All, v.unordered && any);
            }
        }
        // (Counted up by the view's use, whatever the code shows of
        // stores; a write of a class of memory holds it already.)
        if let Some((from, to)) = counter
            && class.writes <= Writes::Exact
        {
            let acc = Acc::write(Res::Range(from, to));
            if !accs.contains(&acc) {
                accs.push(acc);
            }
        }
    }
    for r in &class.roots {
        let write = r.unordered && r.stores;
        match root_seen(shadow.root(r.slot), world) {
            RootSeen::Null => {}
            RootSeen::Range(from, to) => push(accs, Res::Range(from, to), write),
            RootSeen::NotSet => {
                met.unresolved += 1;
                push(accs, Res::All, write);
            }
            RootSeen::Unsized => {
                met.unresolved += 1;
                push(accs, if write { Res::All } else { Res::Readable }, write);
            }
        }
    }
    met
}

/// What a root view the title set reaches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RootSeen {
    /// No root view is set there.
    NotSet,
    /// An address in the null page: no memory.
    Null,
    /// The title buffer that holds its address, with its own size where
    /// that reaches further.
    Range(u64, u64),
    /// In no title buffer, and the engine gave no size.
    Unsized,
}

fn root_seen(root: Root, world: &impl World) -> RootSeen {
    let Root::View(address, size) = root else {
        return RootSeen::NotSet;
    };
    if crate::shadow::in_null_page(address) {
        return RootSeen::Null;
    }
    let own = (size > 0).then(|| (address, address.saturating_add(size)));
    let range = match (world.extent(address), own) {
        (Some((start, len)), Some((from, to))) => Some((start.min(from), start.saturating_add(len).max(to))),
        (Some((start, len)), None) => Some((start, start.saturating_add(len))),
        (None, own) => own,
    };
    range.map_or(RootSeen::Unsized, |(from, to)| RootSeen::Range(from, to))
}

/// The part of a draw's accesses that its pipeline alone decides, worked
/// out once per pipeline set ([`draw_part`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct DrawPart {
    accs: [Acc; 2],
    len: u8,
    /// Everything, read and written: the targets are in it.
    pub(crate) blind: bool,
    /// The program has unordered views whose accesses are exact: they are
    /// resolved at each draw ([`draw_accs`]).
    pub(crate) per_draw: bool,
}

impl DrawPart {
    pub(crate) fn accs(&self) -> &[Acc] {
        &self.accs[..usize::from(self.len)]
    }
}

/// The part of the accesses of a draw (a mesh draw, an indirect execution
/// of draws) that the pipeline's class decides (none: no host pipeline
/// yet, blind).
///
/// - Reads: every buffer and every texture in a readable layout
///   (`Readable`) for a program whose views all lie at fixed places: its
///   vertex and index buffers, its root views and its tables' views are
///   among them, and none is resolved (the what-if S4). `Shader` for one
///   that picks views, `All` for one that reads title memory by address.
/// - Writes beside the targets: none, its unordered views (exact, at each
///   draw), `Shader`, or `All` for one that stores by address.
/// - A program that reads and writes everything: blind.
pub(crate) fn draw_part(class: Option<&ProgramClass>) -> DrawPart {
    let Some(class) = class.filter(|c| !(c.reads == Reads::All && c.writes == Writes::All)) else {
        return DrawPart { accs: BLIND, len: 2, blind: true, per_draw: false };
    };
    let mut part = DrawPart { accs: BLIND, len: 0, blind: false, per_draw: false };
    let mut push = |acc| {
        part.accs[usize::from(part.len)] = acc;
        part.len += 1;
    };
    push(Acc::read(match class.reads {
        Reads::Exact | Reads::Readable => Res::Readable,
        Reads::Shader => Res::Shader,
        Reads::All => Res::All,
    }));
    match class.writes {
        Writes::None | Writes::Exact => {}
        Writes::Shader => push(Acc::write(Res::Shader)),
        Writes::All => push(Acc::write(Res::All)),
    }
    // An unordered view is looked at where its side is not a class of
    // memory that holds it already: written with exact writes, or read by
    // a program whose reads are `Readable` (which no texture in an
    // unordered-access layout is among).
    let unordered = class.views.iter().any(|v| v.unordered) || class.roots.iter().any(|r| r.unordered);
    part.per_draw = unordered && (class.writes == Writes::Exact || class.reads <= Reads::Readable);
    part
}

/// The accesses of a draw of the pipeline whose class is `class` and whose
/// part is `part` ([`draw_part`] of it), with the graphics roots and the
/// targets of `shadow`, into `accs` (emptied first): the pipeline's part,
/// its unordered views where they are exact, and one write of each bound
/// target as a target (of everything where a target is not known).
///
/// An unordered view is resolved as a dispatch's is ([`compute_accs`]):
/// a buffer view its range, a texture view its texture in the layout the
/// title's last entry says, a view that cannot be resolved everything, a
/// placed texture `Shader`; written when its stage stores to that kind of
/// memory, else read. A buffer that is only read is among `Readable`
/// already. A view's counter is written.
pub(crate) fn draw_accs(
    shadow: &Shadow,
    part: &DrawPart,
    class: Option<&ProgramClass>,
    world: &impl World,
    accs: &mut Vec<Acc>,
) -> Met {
    accs.clear();
    accs.extend_from_slice(part.accs());
    let mut met = Met::default();
    if part.blind {
        return met;
    }
    if let Some(class) = class.filter(|_| part.per_draw) {
        draw_views(shadow, class, world, accs, &mut met);
    }
    accs.extend_from_slice(shadow.target_accs());
    met
}

/// The exact accesses of the unordered views of a draw ([`draw_accs`]).
fn draw_views(shadow: &Shadow, class: &ProgramClass, world: &impl World, accs: &mut Vec<Acc>, met: &mut Met) {
    let (reads, writes) = (class.reads <= Reads::Readable, class.writes == Writes::Exact);
    let push = |accs: &mut Vec<Acc>, res: Res, write: bool| {
        // (A side that is a class of memory holds the view already.)
        let wanted = if write { writes } else { reads && !matches!(res, Res::Range(..)) };
        let acc = Acc { res, write };
        if wanted && !accs.contains(&acc) {
            accs.push(acc);
        }
    };
    for v in class.views.iter().filter(|v| v.unordered) {
        let any = v.stores || v.stores_images;
        let (seen, counter) = match shadow.graphics_root(v.slot) {
            Root::Table(table) => world.view(table.wrapping_add(u64::from(v.dword) * 4)),
            _ => (Seen::Unknown, None),
        };
        match seen {
            Seen::Nothing => {}
            Seen::Range(from, to) => push(accs, Res::Range(from, to), v.stores),
            Seen::Texture(resource) => push(accs, Res::Texture(resource, shadow.layout(resource)), v.stores_images),
            Seen::Placed => {
                met.placed += 1;
                push(accs, Res::Shader, any);
            }
            Seen::Unknown => {
                met.unresolved += 1;
                push(accs, Res::All, any);
            }
        }
        if let Some((from, to)) = counter
            && class.writes <= Writes::Exact
        {
            let acc = Acc::write(Res::Range(from, to));
            if !accs.contains(&acc) {
                accs.push(acc);
            }
        }
    }
    for r in class.roots.iter().filter(|r| r.unordered && r.stores) {
        match root_seen(shadow.graphics_root(r.slot), world) {
            RootSeen::Null => {}
            RootSeen::Range(from, to) => push(accs, Res::Range(from, to), true),
            RootSeen::NotSet | RootSeen::Unsized => {
                met.unresolved += 1;
                push(accs, Res::All, true);
            }
        }
    }
}

/// One side of a copy of the title's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Side {
    /// Title memory: first byte, and the byte after its last.
    Range(u64, u64),
    /// A title texture, by its object.
    Texture(usize),
    /// No object, or one that is no resource of the title's.
    Unknown,
}

/// The side of a copy that is `part` (offset and length) of the title
/// buffer of `size` bytes at `base`; the whole buffer when no part is
/// given or the part is not inside it.
pub(crate) fn buffer_side(base: u64, size: u64, part: Option<(u64, u64)>) -> Side {
    match part {
        Some((offset, len)) if len > 0 && offset.checked_add(len).is_some_and(|end| end <= size) => {
            Side::Range(base.saturating_add(offset), base.saturating_add(offset + len))
        }
        _ => Side::Range(base, base.saturating_add(size.max(1))),
    }
}

/// The accesses of a copy or a resolve of the title's from `src` to `dst`,
/// into `accs` (emptied first): the destination written, the source read,
/// both exact; a texture in a plain layout (a copy's and a resolve's
/// layouts are ones no target and no unordered view is used in). A side
/// that is not known: blind.
pub(crate) fn copy_accs(dst: Side, src: Side, accs: &mut Vec<Acc>) {
    accs.clear();
    let res = |side| match side {
        Side::Range(from, to) => Some(Res::Range(from, to)),
        Side::Texture(resource) => Some(Res::Texture(resource, Tex::Plain)),
        Side::Unknown => None,
    };
    match (res(dst), res(src)) {
        (Some(dst), Some(src)) => accs.extend_from_slice(&[Acc::write(dst), Acc::read(src)]),
        _ => accs.extend_from_slice(&BLIND),
    }
}

/// The access of a clear of the title's of title texture `resource`, into
/// `accs` (emptied first): one write, as a target when the texture is
/// bound as one, else in a plain layout (which every reader meets).
pub(crate) fn clear_accs(shadow: &Shadow, resource: usize, accs: &mut Vec<Acc>) {
    accs.clear();
    let tex = if shadow.is_target(resource) { Tex::Target } else { Tex::Plain };
    accs.push(Acc::write(Res::Texture(resource, tex)));
}

/// The record and the counter of an indirect execution.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Record {
    /// The record's address in title memory, and its bytes (stride times
    /// the most executions).
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    /// The counter's address (4 bytes), if the execution has one.
    pub(crate) counter: Option<u64>,
}

/// The accesses of an indirect dispatch: its pipeline's ([`compute_accs`]),
/// then exact reads of the record and of the counter. Where they begin in
/// `accs`.
pub(crate) fn indirect_accs(
    shadow: &Shadow,
    class: Option<&ProgramClass>,
    record: Record,
    world: &impl World,
    accs: &mut Vec<Acc>,
) -> (Met, usize) {
    let met = compute_accs(shadow, class, world, accs);
    (met, record_accs(record, accs))
}

/// Adds the exact reads of an indirect execution's record and counter to
/// `accs`: where they begin.
pub(crate) fn record_accs(record: Record, accs: &mut Vec<Acc>) -> usize {
    let from = accs.len();
    accs.push(Acc::read(Res::Range(record.address, record.address.saturating_add(record.bytes.max(1)))));
    if let Some(counter) = record.counter {
        accs.push(Acc::read(Res::Range(counter, counter.saturating_add(4))));
    }
    from
}

/// The class of the title's pipeline `pipeline` if its host pipeline is
/// made (not asked for: an ask queues it and may wait).
pub(crate) fn class_now<'a>(pipeline: usize) -> Option<&'a ProgramClass> {
    crate::pipeline::host_pipeline_made(pipeline as crate::object::This)?.dd.as_deref()
}

#[cfg(test)]
mod tests;
