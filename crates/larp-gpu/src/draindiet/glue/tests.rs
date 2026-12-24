//! The glue's rules: a program's class from its translation, where its
//! views lie, and a dispatch's accesses from made-up tables and views.

use std::collections::HashMap;

use larp_shader::emit::sites::SLOT_RTAS;
use larp_shader::emit::{HostShader, SLOT_MEMORY, SLOT_STRIDES};
use larp_shader::resource::{Address, Descriptor, MEMORY, Resources, Role, Source};
use larp_shader::{HwStage, ResourceType, RootParam, RootType, UsedResource};

use super::*;
use crate::draindiet::model::{Acc, BLIND, Res, Tex};

/// A compute program that reads nothing and stores nothing, with the
/// layer's root views `root_srvs`.
fn translated(root_srvs: &[u8]) -> Translated {
    Translated {
        host: HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            table_cbvs: Vec::new(),
            root_srvs: root_srvs.to_vec(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted: Default::default(),
        },
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        threads: None,
        replaced: false,
        bound: None,
    }
}

fn used(kind: ResourceType, root: RootType, slot: u8, dword: u32) -> UsedResource {
    UsedResource { kind, root, table_offset_dwords: dword, lower_bound: 0, stride: 0, dwords: 8, user_data: 0, slot }
}

const PLAIN: StageFacts = StageFacts::PLAIN;

#[test]
fn a_program_of_tables_and_root_views_is_exact() {
    // It stores nothing: no writes.
    let mut t = translated(&[]);
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Exact, Writes::None));
    // It stores to buffers, or to textures: exact writes.
    t.stores = true;
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Exact, Writes::Exact));
    (t.stores, t.stores_images) = (false, true);
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Exact, Writes::Exact));
    // The layer's other root views change nothing (the tables' lists, the
    // structures').
    let mut t = translated(&[larp_shader::emit::SLOT_TABLES, SLOT_RTAS, 3]);
    t.used = vec![
        used(ResourceType::Srv, RootType::Table, 1, 0),
        used(ResourceType::Uav, RootType::Table, 1, 8),
        used(ResourceType::Cbv, RootType::Descriptor, 3, 0),
        used(ResourceType::Sampler, RootType::SamplerHeap, 4, 0),
        used(ResourceType::Sampler, RootType::ImmediateSampler, 5, 0),
    ];
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Exact, Writes::None));
}

#[test]
fn a_program_that_is_not_the_translation_of_known_code_reads_and_writes_everything() {
    let all = (Reads::All, Writes::All);
    // (Each alone, in a program that stores nothing.)
    let mut t = translated(&[]);
    t.replaced = true;
    assert_eq!(stage_levels(&t, PLAIN), all);
    let t = translated(&[]);
    assert_eq!(stage_levels(&t, StageFacts { fallback: true, ..PLAIN }), all);
    assert_eq!(stage_levels(&t, StageFacts { heap_structures: true, ..PLAIN }), all);
    assert_eq!(stage_levels(&t, StageFacts { walks_listed: true, ..PLAIN }), all);
    assert_eq!(stage_levels(&t, StageFacts { places: Places::Unknown, ..PLAIN }), all);
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Exact, Writes::None));
}

#[test]
fn a_program_that_reads_title_memory_by_address_reads_everything() {
    let mut t = translated(&[SLOT_MEMORY]);
    assert_eq!(stage_levels(&t, PLAIN), (Reads::All, Writes::None));
    // Its writes are its own matter.
    t.stores = true;
    assert_eq!(stage_levels(&t, PLAIN), (Reads::All, Writes::Exact));
    // Also when it picks views.
    let mut t = translated(&[SLOT_MEMORY, SLOT_STRIDES]);
    t.stores_images = true;
    assert_eq!(stage_levels(&t, PLAIN), (Reads::All, Writes::Shader));
}

#[test]
fn a_program_that_stores_by_address_writes_everything() {
    let mut t = translated(&[]);
    (t.stores, t.stores_by_address) = (true, true);
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Exact, Writes::All));
    // (Code not known says so of every store: all of it.)
    t.stores_images = true;
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Exact, Writes::All));
    let mut t = translated(&[SLOT_STRIDES]);
    t.stores_by_address = true;
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Shader, Writes::All));
}

#[test]
fn a_program_that_picks_views_reads_all_a_shader_can_reach() {
    // The heap's stride table among its root views: it picks buffers from
    // the heap by an index.
    let mut t = translated(&[SLOT_STRIDES]);
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Shader, Writes::None));
    t.stores = true;
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Shader, Writes::Shader));
    (t.stores, t.stores_images) = (false, true);
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Shader, Writes::Shader));
    // A view at a place its code computes.
    let mut t = translated(&[]);
    let picked = StageFacts { places: Places::Picked, ..PLAIN };
    assert_eq!(stage_levels(&t, picked), (Reads::Shader, Writes::None));
    t.stores = true;
    assert_eq!(stage_levels(&t, picked), (Reads::Shader, Writes::Shader));
    // A view picked by a root constant.
    let mut t = translated(&[]);
    t.host.root_indexed_views.push(larp_shader::resource::RootIndexedView {
        table_slot: 1,
        constant_slot: 2,
        constant_dword: 0,
        byte_offset: 0,
        shift: 5,
    });
    assert_eq!(stage_levels(&t, PLAIN), (Reads::Shader, Writes::None));
    // A used resource through the heap itself, or of a kind not known.
    for odd in [
        used(ResourceType::Srv, RootType::ResourceHeap, 0, 0),
        used(ResourceType::Other(9), RootType::Table, 0, 0),
        used(ResourceType::Srv, RootType::Other(7), 0, 0),
    ] {
        let mut t = translated(&[]);
        t.used.push(odd);
        t.stores = true;
        assert_eq!(stage_levels(&t, PLAIN), (Reads::Shader, Writes::Shader), "{odd:?}");
    }
}

#[test]
fn a_pipeline_is_classed_by_the_most_any_stage_can_reach_and_lists_its_views() {
    let mut vertex = translated(&[2, SLOT_RTAS + 1]);
    vertex.host.root_cbvs = vec![0];
    vertex.used = vec![used(ResourceType::Srv, RootType::Table, 1, 0), used(ResourceType::Sampler, RootType::Table, 1, 16)];
    let mut pixel = translated(&[SLOT_STRIDES]);
    pixel.host.root_uavs = vec![6, 252];
    pixel.used = vec![
        used(ResourceType::Uav, RootType::Table, 1, 8),
        // The same place as the vertex stage's, written here.
        used(ResourceType::Uav, RootType::Table, 1, 0),
        used(ResourceType::Cbv, RootType::Table, 4, 24),
        used(ResourceType::Cbv, RootType::Descriptor, 0, 0),
    ];
    pixel.stores = true;
    let class = class_of([(&vertex, PLAIN), (&pixel, PLAIN)].into_iter());
    assert_eq!((class.reads, class.writes), (Reads::Shader, Writes::Shader));
    let view = |slot, dword, unordered, stores| ViewUse { slot, dword, unordered, stores, stores_images: false };
    assert_eq!(class.views, [view(1, 0, true, true), view(1, 8, true, true), view(4, 24, false, true)]);
    // The title's root views, not the layer's (from the structures' slots up).
    let root = |slot, unordered, stores| RootUse { slot, unordered, stores };
    assert_eq!(class.roots, [root(0, false, false), root(2, false, false), root(6, true, true)]);
    assert!(!class.clamped);
    // One stage of known tables: exact.
    let class = class_of([(&vertex, PLAIN)].into_iter());
    assert_eq!((class.reads, class.writes), (Reads::Exact, Writes::None));
    // No stage: nothing reached.
    let class = class_of(std::iter::empty());
    assert_eq!((class.reads, class.writes, class.views.len(), class.roots.len()), (Reads::Exact, Writes::None, 0, 0));
}

#[test]
fn nothing_is_classed_with_the_switch_unset() {
    let _off = crate::draindiet::force(crate::draindiet::Mode::Off);
    assert!(class_made(&[], true, || unreachable!("no name is made")).is_none());
}

/// A program's traced resources: each descriptor is loaded at `load`, whose
/// address is `address`.
fn traced(descriptors: Vec<(Role, Source)>, scalar: Vec<((usize, usize), Address)>) -> Resources {
    Resources {
        scalar,
        descriptors: descriptors.into_iter().map(|(role, source)| Descriptor { site: (9, 9), role, source }).collect(),
        ..Resources::default()
    }
}

fn param(root: RootType) -> RootParam {
    RootParam { root, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 0, slot: 0 }
}

#[test]
fn a_programs_views_lie_at_fixed_places_unless_its_code_computes_one() {
    // The layout: a table, the view heap, a root view.
    let layout = [param(RootType::Table), param(RootType::ResourceHeap), param(RootType::Descriptor)];
    let at = |param, dynamic| Address { param, offset: 32, dynamic };
    let loaded = |site| Source::Loaded { load: site, first: 0 };
    let fetched = |site| Source::Fetched { load: site, first: 0 };
    let computed = Some(larp_shader::ir::Value(7));
    // A table entry at a fixed offset, a root view, a constant: fixed.
    let res = traced(
        vec![
            (Role::Resource, loaded((0, 1))),
            (Role::Resource, loaded((0, 2))),
            (Role::Resource, Source::Constant(vec![1, 2])),
            (Role::Resource, Source::Built { address: at(2, computed), bits: 0, words: [0, 0] }),
        ],
        vec![((0, 1), at(0, None)), ((0, 2), at(2, computed))],
    );
    assert_eq!(places_of(&res, &layout), Places::Fixed);
    assert_eq!(places_of(&Resources::default(), &layout), Places::Fixed);
    // A table entry at an offset the code computes.
    let res = traced(vec![(Role::Resource, loaded((0, 1)))], vec![((0, 1), at(0, computed))]);
    assert_eq!(places_of(&res, &layout), Places::Picked);
    // (A sampler so picked is no view.)
    let res = traced(vec![(Role::Sampler, loaded((0, 1)))], vec![((0, 1), at(0, computed))]);
    assert_eq!(places_of(&res, &layout), Places::Fixed);
    // Each lane's own table entry: a waterfall load, a fetched one.
    let mut res = traced(vec![(Role::Resource, loaded((0, 1)))], vec![((0, 1), at(0, None))]);
    res.waterfall.loads.push((0, 1));
    assert_eq!(places_of(&res, &layout), Places::Picked);
    let res = traced(vec![(Role::Resource, fetched((0, 1)))], vec![((0, 1), at(0, None))]);
    assert_eq!(places_of(&res, &layout), Places::Picked);
    // A view from the heap itself, at any place.
    let res = traced(vec![(Role::Resource, loaded((0, 1)))], vec![((0, 1), at(1, None))]);
    assert_eq!(places_of(&res, &layout), Places::Picked);
    // A descriptor read out of title memory, or built around an address
    // there.
    let res = traced(vec![(Role::Resource, loaded((0, 1)))], vec![((0, 1), at(MEMORY, None))]);
    assert_eq!(places_of(&res, &layout), Places::Picked);
    let res =
        traced(vec![(Role::Resource, Source::Built { address: at(MEMORY, None), bits: 0, words: [0, 0] })], Vec::new());
    assert_eq!(places_of(&res, &layout), Places::Picked);
    // One picked source among those a choice picks from.
    let choice = Source::Phi { block: 3, args: vec![loaded((0, 1)), Source::Select { scc: larp_shader::ir::Value(1), args: vec![loaded((0, 2)), loaded((0, 3))] }] };
    let scalar = |third| vec![((0, 1), at(0, None)), ((0, 2), at(0, None)), ((0, 3), at(0, third))];
    assert_eq!(places_of(&traced(vec![(Role::Resource, choice.clone())], scalar(None)), &layout), Places::Fixed);
    assert_eq!(places_of(&traced(vec![(Role::Resource, choice)], scalar(computed)), &layout), Places::Picked);
    // A load whose address was not traced: not known.
    let res = traced(vec![(Role::Resource, loaded((0, 1)))], Vec::new());
    assert_eq!(places_of(&res, &layout), Places::Unknown);
}

#[test]
fn a_container_that_cannot_be_read_has_no_known_places_and_the_layers_own_stage_has_no_view() {
    assert_eq!(places(&[]), Places::Fixed);
    assert_eq!(places(b"not a container"), Places::Unknown);
    assert_eq!(places(&[0; 64]), Places::Unknown);
}

/// Made-up views by handle, and title buffers.
#[derive(Default)]
struct Fake {
    views: HashMap<u64, (Seen, Option<(u64, u64)>)>,
    buffers: Vec<(u64, u64)>,
}

impl World for Fake {
    fn view(&self, handle: u64) -> (Seen, Option<(u64, u64)>) {
        self.views.get(&handle).copied().unwrap_or((Seen::Unknown, None))
    }

    fn extent(&self, address: u64) -> Option<(u64, u64)> {
        self.buffers.iter().copied().find(|&(start, len)| start <= address && address < start + len)
    }
}

/// A table at this handle; its entry k lies 32 bytes after entry k - 1.
const TABLE: u64 = 0x4_0000;
const OTHER_TABLE: u64 = 0x5_0000;

fn view(slot: u8, entry: u32, unordered: bool) -> ViewUse {
    ViewUse { slot, dword: entry * 8, unordered, stores: false, stores_images: false }
}

fn class(reads: Reads, writes: Writes, views: Vec<ViewUse>, roots: Vec<RootUse>) -> ProgramClass {
    ProgramClass { reads, writes, views, roots, clamped: false, who: 40, kept: false }
}

fn accs_of(shadow: &Shadow, class: Option<&ProgramClass>, world: &Fake) -> (Vec<Acc>, Met) {
    let mut accs = vec![Acc::read(Res::All); 3];
    let met = compute_accs(shadow, class, world, &mut accs);
    (accs, met)
}

#[test]
fn a_dispatch_without_a_host_pipeline_or_of_a_program_that_reaches_everything_is_blind() {
    let (shadow, world) = (Shadow::default(), Fake::default());
    assert_eq!(accs_of(&shadow, None, &world).0, BLIND);
    let all = class(Reads::All, Writes::All, vec![view(1, 0, true)], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&all), &world), (BLIND.to_vec(), Met::default()));
}

#[test]
fn a_buffer_view_is_its_range_and_an_unordered_one_is_written_if_the_stage_stores() {
    let mut world = Fake::default();
    world.views.insert(TABLE, (Seen::Range(0x1000, 0x1400), None));
    world.views.insert(TABLE + 32, (Seen::Range(0x2000, 0x2100), None));
    world.views.insert(OTHER_TABLE + 64, (Seen::Range(0x3000, 0x3010), None));
    let mut shadow = Shadow::default();
    shadow.set_table(1, TABLE);
    shadow.set_table(4, OTHER_TABLE);
    let stores = |v: ViewUse| ViewUse { stores: true, ..v };
    let c = class(Reads::Exact, Writes::Exact, vec![view(1, 0, false), stores(view(1, 1, true)), view(4, 2, false)], Vec::new());
    let (accs, met) = accs_of(&shadow, Some(&c), &world);
    assert_eq!(
        accs,
        [
            Acc::read(Res::Range(0x1000, 0x1400)),
            Acc::write(Res::Range(0x2000, 0x2100)),
            Acc::read(Res::Range(0x3000, 0x3010)),
        ]
    );
    assert_eq!(met, Met::default());
    // A stage that stores to textures only reads its unordered buffer.
    let images = ViewUse { stores_images: true, ..view(1, 1, true) };
    let c = class(Reads::Exact, Writes::Exact, vec![images], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Range(0x2000, 0x2100))]);
    // A program that stores nothing reads its unordered view.
    let c = class(Reads::Exact, Writes::None, vec![view(1, 1, true)], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Range(0x2000, 0x2100))]);
    // The table set again: the view at the new table's place.
    shadow.set_table(1, OTHER_TABLE);
    let c = class(Reads::Exact, Writes::None, vec![view(1, 2, false)], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Range(0x3000, 0x3010))]);
    // A view named twice is one access; a null view is none.
    world.views.insert(OTHER_TABLE, (Seen::Nothing, None));
    let c = class(Reads::Exact, Writes::None, vec![view(1, 2, false), view(4, 2, false), view(1, 0, false)], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world), (vec![Acc::read(Res::Range(0x3000, 0x3010))], Met::default()));
}

#[test]
fn a_texture_view_is_unordered_only_when_the_titles_last_entry_says_so() {
    let mut world = Fake::default();
    world.views.insert(TABLE, (Seen::Texture(0x7000), None));
    world.views.insert(TABLE + 32, (Seen::Texture(0x7100), None));
    let mut shadow = Shadow::default();
    shadow.set_table(0, TABLE);
    let writes = |entry| ViewUse { stores_images: true, ..view(0, entry, true) };
    let c = class(Reads::Exact, Writes::Exact, vec![writes(0), view(0, 1, false)], Vec::new());
    let accs = |shadow: &Shadow| accs_of(shadow, Some(&c), &world).0;
    // No entry for it in this list: plain (a shader may read it with no
    // layout change).
    assert_eq!(accs(&shadow), [Acc::write(Res::Texture(0x7000, Tex::Plain)), Acc::read(Res::Texture(0x7100, Tex::Plain))]);
    // The last entry took it to an unordered-access layout.
    shadow.stated(0x7000, true);
    assert_eq!(
        accs(&shadow),
        [Acc::write(Res::Texture(0x7000, Tex::Unordered)), Acc::read(Res::Texture(0x7100, Tex::Plain))]
    );
    // What that tells the tracker: a reader of every readable texture
    // does not meet the unordered write, and meets the plain one.
    let readable = Acc::read(Res::Readable);
    assert!(!readable.conflicts(Acc::write(Res::Texture(0x7000, Tex::Unordered))));
    assert!(readable.conflicts(Acc::write(Res::Texture(0x7000, Tex::Plain))));
    // A later entry took it out again; a reset forgets all.
    shadow.stated(0x7000, false);
    assert_eq!(accs(&shadow)[0], Acc::write(Res::Texture(0x7000, Tex::Plain)));
    shadow.stated(0x7000, true);
    shadow.reset(0);
    shadow.set_table(0, TABLE);
    assert_eq!(accs(&shadow)[0], Acc::write(Res::Texture(0x7000, Tex::Plain)));
    // A stage that stores to buffers only reads its unordered texture.
    let buffers = ViewUse { stores: true, ..view(0, 0, true) };
    let c = class(Reads::Exact, Writes::Exact, vec![buffers], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Texture(0x7000, Tex::Plain))]);
}

#[test]
fn a_root_view_is_the_buffer_that_holds_it_or_its_own_size() {
    let mut world = Fake::default();
    world.buffers.push((0x10_0000, 0x1000));
    let read = |slot| RootUse { slot, unordered: false, stores: false };
    let written = |slot| RootUse { slot, unordered: true, stores: true };
    let mut shadow = Shadow::default();
    let accs = |shadow: &Shadow, roots: Vec<RootUse>| {
        accs_of(shadow, Some(&class(Reads::Exact, Writes::Exact, Vec::new(), roots)), &world)
    };
    // Without a size, in a title buffer: that buffer whole (the host
    // binds the view on the buffer's copy).
    shadow.set_view(2, 0x10_0400, 0);
    assert_eq!(accs(&shadow, vec![read(2)]), (vec![Acc::read(Res::Range(0x10_0000, 0x10_1000))], Met::default()));
    // With a size, in no buffer: its own bytes.
    shadow.set_view(3, 0x20_0000, 0x80);
    assert_eq!(accs(&shadow, vec![written(3)]).0, [Acc::write(Res::Range(0x20_0000, 0x20_0080))]);
    // With a size that reaches past its buffer: both.
    shadow.set_view(4, 0x10_0f00, 0x400);
    assert_eq!(accs(&shadow, vec![read(4)]).0, [Acc::read(Res::Range(0x10_0000, 0x10_1300))]);
    // Without a size and in no buffer: any readable memory when read,
    // everything when written. It is counted.
    shadow.set_view(5, 0x30_0000, 0);
    assert_eq!(accs(&shadow, vec![read(5)]), (vec![Acc::read(Res::Readable)], Met { unresolved: 1, placed: 0 }));
    assert_eq!(accs(&shadow, vec![written(5)]), (vec![Acc::write(Res::All)], Met { unresolved: 1, placed: 0 }));
    // An unordered root view of a program that does not store is read.
    let unstored = RootUse { stores: false, ..written(3) };
    assert_eq!(accs(&shadow, vec![unstored]).0, [Acc::read(Res::Range(0x20_0000, 0x20_0080))]);
    // A null address is a buffer of zeros: no memory of the title's.
    shadow.set_view(6, 0x40, 0);
    assert_eq!(accs(&shadow, vec![read(6), written(6)]), (Vec::new(), Met::default()));
    // A root view the title did not set, or a slot it set a table at.
    shadow.set_table(7, TABLE);
    assert_eq!(accs(&shadow, vec![read(7), read(9)]), (vec![Acc::read(Res::All)], Met { unresolved: 2, placed: 0 }));
    assert_eq!(accs(&shadow, vec![written(9)]).0, [Acc::write(Res::All)]);
}

#[test]
fn a_view_that_cannot_be_resolved_is_everything() {
    let mut world = Fake::default();
    world.views.insert(TABLE, (Seen::Range(0x1000, 0x1400), None));
    world.views.insert(TABLE + 64, (Seen::Placed, None));
    let mut shadow = Shadow::default();
    shadow.set_table(1, TABLE);
    let stores = |v: ViewUse| ViewUse { stores: true, ..v };
    // No record at the entry.
    let c = class(Reads::Exact, Writes::Exact, vec![view(1, 0, false), view(1, 1, false)], Vec::new());
    assert_eq!(
        accs_of(&shadow, Some(&c), &world),
        (vec![Acc::read(Res::Range(0x1000, 0x1400)), Acc::read(Res::All)], Met { unresolved: 1, placed: 0 })
    );
    let c = class(Reads::Exact, Writes::Exact, vec![stores(view(1, 1, true))], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::write(Res::All)]);
    // No table set at the root parameter, or a root view set there.
    let c = class(Reads::Exact, Writes::Exact, vec![view(2, 0, false)], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world), (vec![Acc::read(Res::All)], Met { unresolved: 1, placed: 0 }));
    shadow.set_view(2, 0x9000, 16);
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::All)]);
    // A texture placed in memory: which object it is is not asked, so it
    // is all a shader can reach.
    let c = class(Reads::Exact, Writes::Exact, vec![view(1, 2, false)], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world), (vec![Acc::read(Res::Shader)], Met { unresolved: 0, placed: 1 }));
    let images = ViewUse { stores_images: true, ..view(1, 2, true) };
    let c = class(Reads::Exact, Writes::Exact, vec![images], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::write(Res::Shader)]);
}

#[test]
fn a_side_that_is_a_class_of_memory_is_one_access_and_the_other_stays_exact() {
    let mut world = Fake::default();
    world.views.insert(TABLE, (Seen::Range(0x1000, 0x1400), None));
    world.views.insert(TABLE + 32, (Seen::Range(0x2000, 0x2100), None));
    let mut shadow = Shadow::default();
    shadow.set_table(1, TABLE);
    let views = || vec![view(1, 0, false), ViewUse { stores: true, ..view(1, 1, true) }];
    // Picks views: nothing is resolved.
    let c = class(Reads::Shader, Writes::Shader, views(), Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Shader), Acc::write(Res::Shader)]);
    let c = class(Reads::Shader, Writes::None, views(), Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Shader)]);
    let c = class(Reads::Readable, Writes::None, views(), Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Readable)]);
    // Reads title memory by address, writes its unordered view: the
    // write stays exact.
    let c = class(Reads::All, Writes::Exact, views(), Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::read(Res::All), Acc::write(Res::Range(0x2000, 0x2100))]);
    // Stores by address, reads its tables: the reads stay exact (its
    // unordered view is under the write of everything).
    let c = class(Reads::Exact, Writes::All, views(), Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::write(Res::All), Acc::read(Res::Range(0x1000, 0x1400))]);
}

#[test]
fn an_unordered_views_counter_is_written() {
    let mut world = Fake::default();
    world.views.insert(TABLE, (Seen::Range(0x1000, 0x1400), Some((0x8000, 0x8004))));
    let mut shadow = Shadow::default();
    shadow.set_table(1, TABLE);
    let c = class(Reads::Exact, Writes::Exact, vec![ViewUse { stores: true, ..view(1, 0, true) }], Vec::new());
    assert_eq!(
        accs_of(&shadow, Some(&c), &world).0,
        [Acc::write(Res::Range(0x1000, 0x1400)), Acc::write(Res::Range(0x8000, 0x8004))]
    );
    // Also by a program whose code shows no store.
    let c = class(Reads::Exact, Writes::None, vec![view(1, 0, true)], Vec::new());
    assert_eq!(
        accs_of(&shadow, Some(&c), &world).0,
        [Acc::read(Res::Range(0x1000, 0x1400)), Acc::write(Res::Range(0x8000, 0x8004))]
    );
    // Under a write of a class of memory already.
    let c = class(Reads::Exact, Writes::Shader, vec![view(1, 0, true)], Vec::new());
    assert_eq!(accs_of(&shadow, Some(&c), &world).0, [Acc::write(Res::Shader), Acc::read(Res::Range(0x1000, 0x1400))]);
}

#[test]
fn an_indirect_dispatch_reads_its_record_and_its_counter_after_its_pipelines_accesses() {
    let mut world = Fake::default();
    world.views.insert(TABLE, (Seen::Range(0x1000, 0x1400), None));
    let mut shadow = Shadow::default();
    shadow.set_table(1, TABLE);
    let c = class(Reads::Exact, Writes::None, vec![view(1, 0, false)], Vec::new());
    let mut accs = Vec::new();
    let record = Record { address: 0x6000, bytes: 12 * 5, counter: Some(0x6800) };
    let (met, from) = indirect_accs(&shadow, Some(&c), record, &world, &mut accs);
    assert_eq!((met, from), (Met::default(), 1));
    assert_eq!(
        accs,
        [
            Acc::read(Res::Range(0x1000, 0x1400)),
            Acc::read(Res::Range(0x6000, 0x603c)),
            Acc::read(Res::Range(0x6800, 0x6804)),
        ]
    );
    // Without a counter, and without a host pipeline: blind, then the
    // record.
    let (_, from) = indirect_accs(&shadow, None, Record { counter: None, ..record }, &world, &mut accs);
    assert_eq!(from, 2);
    assert_eq!(accs, [BLIND[0], BLIND[1], Acc::read(Res::Range(0x6000, 0x603c))]);
}

#[test]
fn the_shadow_keeps_what_the_title_set_until_the_reset() {
    let mut shadow = Shadow::default();
    assert!(shadow.is_empty());
    assert_eq!(shadow.root(3), Root::None);
    shadow.set_pipeline(0xAAA0);
    shadow.set_table(3, TABLE);
    shadow.set_view(0, 0x9000, 64);
    shadow.stated(0x7000, true);
    assert!(!shadow.is_empty());
    assert_eq!((shadow.pipeline, shadow.root(3), shadow.root(0)), (0xAAA0, Root::Table(TABLE), Root::View(0x9000, 64)));
    assert_eq!((shadow.root(1), shadow.root(200)), (Root::None, Root::None));
    // A view over a table, a table over a view.
    shadow.set_view(3, 0x9100, 0);
    shadow.set_table(0, OTHER_TABLE);
    assert_eq!((shadow.root(3), shadow.root(0)), (Root::View(0x9100, 0), Root::Table(OTHER_TABLE)));
    // A root parameter no signature has is not kept.
    shadow.set_table(100_000, TABLE);
    assert_eq!(shadow.root(255), Root::None);
    // A new pipeline keeps the roots; the reset drops everything.
    shadow.set_pipeline(0xBBB0);
    assert_eq!(shadow.root(0), Root::Table(OTHER_TABLE));
    shadow.reset(0xCCC0);
    assert_eq!((shadow.pipeline, shadow.root(0), shadow.layout(0x7000)), (0xCCC0, Root::None, Tex::Plain));
    shadow.reset(0);
    assert!(shadow.is_empty());
}

#[test]
fn the_graphics_roots_and_the_targets_are_kept_apart_from_the_dispatches_roots() {
    let mut shadow = Shadow::default();
    shadow.set_table(2, TABLE);
    shadow.set_graphics_table(2, OTHER_TABLE);
    shadow.set_graphics_view(5, 0x9000, 64);
    assert_eq!((shadow.root(2), shadow.graphics_root(2)), (Root::Table(TABLE), Root::Table(OTHER_TABLE)));
    assert_eq!((shadow.root(5), shadow.graphics_root(5)), (Root::None, Root::View(0x9000, 64)));
    assert_eq!(shadow.graphics_root(200), Root::None);
    // The targets: one write of each texture as a target, a texture
    // bound twice (and no texture) once (not at all).
    let before = shadow.serials();
    shadow.set_targets(&[0x7000, 0x7100, 0x7000, 0, 0x7200], false);
    let target = |t| Acc::write(Res::Texture(t, Tex::Target));
    assert_eq!(shadow.target_accs(), [target(0x7000), target(0x7100), target(0x7200)]);
    assert!(shadow.is_target(0x7100) && !shadow.is_target(0x7300) && !shadow.is_target(0));
    // Each set has its number, and so has each setting of the pipeline.
    assert_eq!(shadow.serials(), (before.0, before.1 + 1));
    shadow.set_targets(&[0x7000, 0x7100, 0x7200], false);
    shadow.set_pipeline(shadow.pipeline);
    assert_eq!(shadow.serials(), (before.0 + 1, before.1 + 2));
    // A handle with no view behind it: everything is written.
    shadow.set_targets(&[0x7000], true);
    assert_eq!(shadow.target_accs(), [Acc::write(Res::All)]);
    assert!(shadow.is_target(0x7000));
    // No target at all: nothing.
    shadow.set_targets(&[], false);
    assert!(shadow.target_accs().is_empty() && !shadow.is_target(0x7000));
    // The reset drops them, and the numbers go on.
    shadow.set_targets(&[0x7000], false);
    let before = shadow.serials();
    shadow.reset(0);
    assert!(shadow.is_empty());
    assert!(shadow.serials().0 > before.0 && shadow.serials().1 > before.1);
    assert_eq!(shadow.graphics_root(2), Root::None);
}

fn draw_of(shadow: &Shadow, class: Option<&ProgramClass>, world: &Fake) -> (Vec<Acc>, Met, DrawPart) {
    let part = draw_part(class);
    let mut accs = vec![Acc::read(Res::All); 3];
    let met = draw_accs(shadow, &part, class, world, &mut accs);
    (accs, met, part)
}

#[test]
fn a_draws_reads_and_writes_follow_its_pipelines_class() {
    let world = Fake::default();
    let mut shadow = Shadow::default();
    shadow.set_targets(&[0x7000, 0x7100], false);
    let targets = [Acc::write(Res::Texture(0x7000, Tex::Target)), Acc::write(Res::Texture(0x7100, Tex::Target))];
    let with = |first: &[Acc]| [first, &targets[..]].concat();
    let plain = |reads, writes| class(reads, writes, vec![view(1, 0, false)], Vec::new());
    for (reads, writes, accs) in [
        // Views at fixed places: every buffer and readable texture, none
        // resolved.
        (Reads::Exact, Writes::None, with(&[Acc::read(Res::Readable)])),
        (Reads::Readable, Writes::None, with(&[Acc::read(Res::Readable)])),
        // Views picked from the heap.
        (Reads::Shader, Writes::None, with(&[Acc::read(Res::Shader)])),
        (Reads::Shader, Writes::Shader, with(&[Acc::read(Res::Shader), Acc::write(Res::Shader)])),
        // Title memory by address, on either side.
        (Reads::All, Writes::None, with(&[Acc::read(Res::All)])),
        (Reads::Exact, Writes::All, with(&[Acc::read(Res::Readable), Acc::write(Res::All)])),
        (Reads::Shader, Writes::All, with(&[Acc::read(Res::Shader), Acc::write(Res::All)])),
        // Everything: blind, the targets are in it.
        (Reads::All, Writes::All, BLIND.to_vec()),
    ] {
        let c = plain(reads, writes);
        let (got, met, part) = draw_of(&shadow, Some(&c), &world);
        assert_eq!(got, accs, "{reads:?} {writes:?}");
        assert_eq!(met, Met::default());
        // No view is looked at for any of them.
        assert!(!part.per_draw, "{reads:?} {writes:?}");
        assert_eq!(part.blind, reads == Reads::All && writes == Writes::All);
    }
    // No host pipeline yet: blind.
    let (got, _, part) = draw_of(&shadow, None, &world);
    assert_eq!(got, BLIND);
    assert!(part.blind && !part.per_draw);
    // A target that is not known: everything is written.
    shadow.set_targets(&[0x7000], true);
    let c = plain(Reads::Exact, Writes::None);
    assert_eq!(draw_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Readable), Acc::write(Res::All)]);
    // No target: only what the program reads.
    shadow.set_targets(&[], false);
    assert_eq!(draw_of(&shadow, Some(&c), &world).0, [Acc::read(Res::Readable)]);
}

#[test]
fn a_draws_unordered_views_are_exact_where_no_class_of_memory_holds_them() {
    let mut world = Fake::default();
    world.views.insert(TABLE, (Seen::Range(0x1000, 0x1400), None));
    world.views.insert(TABLE + 32, (Seen::Range(0x2000, 0x2100), Some((0x8000, 0x8004))));
    world.views.insert(TABLE + 64, (Seen::Texture(0x7300), None));
    world.buffers.push((0x90_0000, 0x200));
    let mut shadow = Shadow::default();
    // (The dispatches' table at the same slot is another one.)
    shadow.set_table(1, OTHER_TABLE);
    shadow.set_graphics_table(1, TABLE);
    shadow.set_graphics_view(6, 0x90_0010, 0);
    shadow.set_targets(&[0x7000], false);
    let target = Acc::write(Res::Texture(0x7000, Tex::Target));
    let stores = |v: ViewUse| ViewUse { stores: true, stores_images: true, ..v };
    let views = vec![view(1, 0, false), stores(view(1, 1, true)), stores(view(1, 2, true))];
    let root = RootUse { slot: 6, unordered: true, stores: true };
    // Exact writes: the buffer view, its counter, the texture in the
    // layout the title's last entry says, the root view's buffer.
    let c = class(Reads::Exact, Writes::Exact, views.clone(), vec![root]);
    let (accs, met, part) = draw_of(&shadow, Some(&c), &world);
    assert!(part.per_draw);
    assert_eq!(
        accs,
        [
            Acc::read(Res::Readable),
            Acc::write(Res::Range(0x2000, 0x2100)),
            Acc::write(Res::Range(0x8000, 0x8004)),
            Acc::write(Res::Texture(0x7300, Tex::Plain)),
            Acc::write(Res::Range(0x90_0000, 0x90_0200)),
            target,
        ]
    );
    assert_eq!(met, Met::default());
    shadow.stated(0x7300, true);
    assert!(draw_of(&shadow, Some(&c), &world).0.contains(&Acc::write(Res::Texture(0x7300, Tex::Unordered))));
    // Under reads from the heap the writes stay exact.
    let c = class(Reads::Shader, Writes::Exact, views.clone(), Vec::new());
    let (accs, _, part) = draw_of(&shadow, Some(&c), &world);
    assert!(part.per_draw);
    assert_eq!(accs[0], Acc::read(Res::Shader));
    assert!(accs.contains(&Acc::write(Res::Range(0x2000, 0x2100))));
    // A program that stores nothing reads its unordered views: a buffer
    // is among the readable ones, a texture in an unordered-access layout
    // is not, so it is named.
    let reads: Vec<ViewUse> = views.iter().map(|v| ViewUse { stores: false, stores_images: false, ..*v }).collect();
    let c = class(Reads::Exact, Writes::None, reads.clone(), Vec::new());
    let (accs, _, part) = draw_of(&shadow, Some(&c), &world);
    assert!(part.per_draw);
    assert_eq!(
        accs,
        [
            Acc::read(Res::Readable),
            Acc::write(Res::Range(0x8000, 0x8004)),
            Acc::read(Res::Texture(0x7300, Tex::Unordered)),
            target
        ]
    );
    // A class of memory on both sides holds them all: no view is looked at.
    let c = class(Reads::Shader, Writes::Shader, views.clone(), vec![root]);
    let (accs, _, part) = draw_of(&shadow, Some(&c), &world);
    assert!(!part.per_draw);
    assert_eq!(accs, [Acc::read(Res::Shader), Acc::write(Res::Shader), target]);
    let c = class(Reads::Shader, Writes::None, reads, Vec::new());
    assert!(!draw_of(&shadow, Some(&c), &world).2.per_draw);
    // A written view that cannot be resolved (no graphics table there, a
    // root view not set): everything, and counted.
    let c = class(Reads::Exact, Writes::Exact, vec![stores(view(3, 0, true))], vec![RootUse { slot: 7, ..root }]);
    let (accs, met, _) = draw_of(&shadow, Some(&c), &world);
    assert_eq!(accs, [Acc::read(Res::Readable), Acc::write(Res::All), target]);
    assert_eq!(met.unresolved, 2);
}

#[test]
fn a_copy_writes_its_destination_and_reads_its_source() {
    // A part of a buffer, the whole buffer when the part is not inside it
    // or none is given.
    assert_eq!(buffer_side(0x1000, 0x400, Some((0x100, 0x80))), Side::Range(0x1100, 0x1180));
    assert_eq!(buffer_side(0x1000, 0x400, Some((0x380, 0x80))), Side::Range(0x1380, 0x1400));
    assert_eq!(buffer_side(0x1000, 0x400, Some((0x381, 0x80))), Side::Range(0x1000, 0x1400));
    assert_eq!(buffer_side(0x1000, 0x400, Some((u64::MAX, 2))), Side::Range(0x1000, 0x1400));
    assert_eq!(buffer_side(0x1000, 0x400, Some((0x100, 0))), Side::Range(0x1000, 0x1400));
    assert_eq!(buffer_side(0x1000, 0x400, None), Side::Range(0x1000, 0x1400));
    assert_eq!(buffer_side(0x1000, 0, None), Side::Range(0x1000, 0x1001));
    let mut accs = vec![Acc::read(Res::All); 3];
    copy_accs(Side::Range(0x1100, 0x1180), Side::Range(0x2000, 0x2080), &mut accs);
    assert_eq!(accs, [Acc::write(Res::Range(0x1100, 0x1180)), Acc::read(Res::Range(0x2000, 0x2080))]);
    // Textures in a plain layout, by their object.
    copy_accs(Side::Texture(0x7000), Side::Range(0x2000, 0x2080), &mut accs);
    assert_eq!(accs, [Acc::write(Res::Texture(0x7000, Tex::Plain)), Acc::read(Res::Range(0x2000, 0x2080))]);
    copy_accs(Side::Range(0x1100, 0x1180), Side::Texture(0x7100), &mut accs);
    assert_eq!(accs, [Acc::write(Res::Range(0x1100, 0x1180)), Acc::read(Res::Texture(0x7100, Tex::Plain))]);
    // A side that is not known: blind.
    copy_accs(Side::Unknown, Side::Texture(0x7100), &mut accs);
    assert_eq!(accs, BLIND);
    copy_accs(Side::Texture(0x7100), Side::Unknown, &mut accs);
    assert_eq!(accs, BLIND);
}

#[test]
fn a_clear_writes_its_texture_as_a_target_when_it_is_bound() {
    let mut shadow = Shadow::default();
    shadow.set_targets(&[0x7000], false);
    let mut accs = vec![Acc::read(Res::All); 3];
    clear_accs(&shadow, 0x7000, &mut accs);
    assert_eq!(accs, [Acc::write(Res::Texture(0x7000, Tex::Target))]);
    clear_accs(&shadow, 0x7100, &mut accs);
    assert_eq!(accs, [Acc::write(Res::Texture(0x7100, Tex::Plain))]);
}

#[test]
fn programs_are_numbered_once_by_name_after_the_blind_kinds() {
    let a = name_id("CS_Test[00aa] glue".to_owned());
    let b = name_id("CS_Other[00bb] glue".to_owned());
    assert_ne!(a, b);
    assert_eq!(name_id("CS_Test[00aa] glue".to_owned()), a);
    assert!(a as usize >= Kind::COUNT);
    assert_eq!(name(a), "CS_Test[00aa] glue");
    assert_eq!(name(Kind::Draw as u32), "(draws)");
    assert_eq!(name(Kind::Other as u32), "(other)");
    assert_eq!(name(crate::draindiet::track::NOBODY), "(before the list, or the layer)");
}

#[test]
fn the_classes_line_counts_pipelines_by_what_they_reach() {
    let line = classes_text(&[[5, 0, 2, 1, 3, 2, 2, 1], [9, 0, 4, 0, 13, 0, 0, 0]], [20, 6, 1]);
    assert_eq!(
        line,
        "drain diet classes: compute pipelines made 8: exact 5, readable 0, shader 2, all 1; writes none 3, exact 2, \
         shader 2, all 1; other pipelines made 13: exact 9, readable 0, shader 4, all 0; writes none 13, exact 0, \
         shader 0, all 0; programs whose views lie at fixed places 20, picked 6, not read 1"
    );
}

/// The classes of the title's programs, counted offline from saved
/// containers. By hand:
/// `LARP_DD_CONTAINERS=<folder of <hash>.<stage>.cdxil>` and optionally
/// `LARP_DD_REPLACED=<folder whose file names begin with replaced hashes>`,
/// `LARP_DD_CENSUS=<a census file: kind, calls a frame, work, names>`;
/// `cargo test -p larp-gpu --lib -- --ignored --nocapture the_classes_of_the_saved_programs`.
#[test]
#[ignore = "by hand: needs a folder of saved containers (LARP_DD_CONTAINERS)"]
fn the_classes_of_the_saved_programs() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let Some(folder) = std::env::var_os("LARP_DD_CONTAINERS") else {
        eprintln!("LARP_DD_CONTAINERS is not set: nothing counted");
        return;
    };
    let hashes_in = |name: &str| -> Vec<String> {
        std::env::var_os(name)
            .and_then(|folder| std::fs::read_dir(folder).ok())
            .map(|d| d.flatten().filter_map(|e| Some(e.file_name().to_str()?.get(..16)?.to_owned())).collect())
            .unwrap_or_default()
    };
    let replaced = hashes_in("LARP_DD_REPLACED");
    let mut files: Vec<(String, String, std::path::PathBuf)> = std::fs::read_dir(folder)
        .expect("the folder of containers")
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            let mut parts = name.split('.');
            let (hash, stage, kind) = (parts.next()?, parts.next()?, parts.next()?);
            (kind == "cdxil").then(|| (hash.to_owned(), stage.to_owned(), e.path()))
        })
        .collect();
    files.sort();
    // (hash, stage, reads, writes, places, clamped, milliseconds of the places' tracing); none:
    // it does not translate.
    type Row = (String, String, Option<(Reads, Writes, Places, bool)>, f64, &'static str);
    let next = AtomicUsize::new(0);
    let rows: std::sync::Mutex<Vec<Row>> = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                loop {
                    let Some((hash, stage, path)) = files.get(next.fetch_add(1, Relaxed)) else { break };
                    let container = std::fs::read(path).expect("a container");
                    let began = std::time::Instant::now();
                    let odd = odd_place(&container);
                    let places = match odd {
                        Ok(None) => Places::Fixed,
                        Ok(Some(_)) => Places::Picked,
                        Err(()) => Places::Unknown,
                    };
                    let ms = began.elapsed().as_secs_f64() * 1000.0;
                    let mut why = odd.ok().flatten().unwrap_or("");
                    let class = crate::pipeline::translated_uncached(&container).ok().map(|mut t| {
                        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
                            why = "the stride table";
                        }
                        t.replaced = replaced.contains(hash);
                        let facts = StageFacts {
                            fallback: false,
                            heap_structures: false,
                            walks_listed: !t.host.root_srvs.iter().any(|&s| larp_shader::emit::sites::is_rtas_slot(s))
                                && u64::from_str_radix(hash, 16).is_ok_and(larp_shader::emit::sites::listed),
                            places,
                        };
                        let (reads, writes) = stage_levels(&t, facts);
                        (reads, writes, places, crate::indirect::bounded(hash).is_none())
                    });
                    rows.lock().unwrap().push((hash.clone(), stage.clone(), class, ms, why));
                }
            });
        }
    });
    let rows = rows.into_inner().unwrap();
    let mut stages: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    stages.sort_unstable();
    stages.dedup();
    eprintln!("programs: {}; replaced {}", rows.len(), rows.iter().filter(|r| replaced.contains(&r.0)).count());
    for stage in stages {
        let of: Vec<&Row> = rows.iter().filter(|r| r.1 == stage).collect();
        let classed: Vec<_> = of.iter().filter_map(|r| r.2).collect();
        let by = |f: &dyn Fn(&(Reads, Writes, Places, bool)) -> bool| classed.iter().filter(|c| f(c)).count();
        eprintln!(
            "{stage}: {} programs, {} do not translate; reads exact {}, shader {}, all {}; writes none {}, exact {}, \
             shader {}, all {}; views at fixed places {}, picked {}, not read {}; exact both sides {}; clamped {}; \
             picked by: {}",
            of.len(),
            of.len() - classed.len(),
            by(&|c| c.0 == Reads::Exact),
            by(&|c| c.0 == Reads::Shader),
            by(&|c| c.0 == Reads::All),
            by(&|c| c.1 == Writes::None),
            by(&|c| c.1 == Writes::Exact),
            by(&|c| c.1 == Writes::Shader),
            by(&|c| c.1 == Writes::All),
            by(&|c| c.2 == Places::Fixed),
            by(&|c| c.2 == Places::Picked),
            by(&|c| c.2 == Places::Unknown),
            by(&|c| c.0 == Reads::Exact && c.1 <= Writes::Exact),
            by(&|c| c.3),
            {
                let mut whys: Vec<&str> = of.iter().map(|r| r.4).filter(|w| !w.is_empty()).collect();
                whys.sort_unstable();
                let mut text = String::new();
                for group in whys.chunk_by(|a, b| a == b) {
                    text += &format!("{} {}, ", group[0], group.len());
                }
                text
            },
        );
    }
    let mut ms: Vec<f64> = rows.iter().map(|r| r.3).collect();
    ms.sort_by(f64::total_cmp);
    eprintln!(
        "the places' tracing a program (this build): median {:.2} ms, 95th {:.2} ms, most {:.2} ms, sum {:.0} ms",
        ms[ms.len() / 2],
        ms[ms.len() * 95 / 100],
        ms[ms.len() - 1],
        ms.iter().sum::<f64>()
    );
    // The census: calls a frame by the class of the pipeline's programs.
    let Some(census) = std::env::var_os("LARP_DD_CENSUS").and_then(|f| std::fs::read_to_string(f).ok()) else {
        return;
    };
    let class_of = |hash: &str| rows.iter().find(|r| r.0 == hash).and_then(|r| r.2);
    for kind in ["compute", "mesh", "draw"] {
        // (calls a frame) by reads, by writes; exact on both sides; not found.
        let (mut reads, mut writes, mut exact, mut unknown, mut all) = ([0.0; 4], [0.0; 4], 0.0, 0.0, 0.0);
        let mut largest: Vec<(f64, String, String)> = Vec::new();
        for line in census.lines().filter(|l| !l.starts_with('#')) {
            let mut cells = line.split('\t');
            let (Some(k), Some(calls), Some(_), Some(names)) = (cells.next(), cells.next(), cells.next(), cells.next())
            else {
                continue;
            };
            if k != kind {
                continue;
            }
            let calls: f64 = calls.parse().unwrap_or(0.0);
            all += calls;
            let hashes = names.split(' ').filter_map(|n| n.rsplit_once('[')?.1.strip_suffix(']'));
            let classes: Option<Vec<_>> = hashes.map(class_of).collect();
            let Some(classes) = classes.filter(|c| !c.is_empty()) else {
                unknown += calls;
                continue;
            };
            let r = classes.iter().map(|c| c.0).max().unwrap();
            let w = classes.iter().map(|c| c.1).max().unwrap();
            reads[r as usize] += calls;
            writes[w as usize] += calls;
            if r == Reads::Exact && w <= Writes::Exact {
                exact += calls;
            }
            largest.push((calls, format!("{r:?}/{w:?}"), names.to_owned()));
        }
        eprintln!(
            "census, {kind}: {all:.0} calls a frame; reads exact {:.0}, shader {:.0}, all {:.0}; writes none {:.0}, \
             exact {:.0}, shader {:.0}, all {:.0}; exact on both sides {exact:.0}; programs not among the containers \
             {unknown:.0}",
            reads[0], reads[2], reads[3], writes[0], writes[1], writes[2], writes[3],
        );
        largest.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (calls, class, names) in largest.iter().take(if kind == "compute" { 12 } else { 4 }) {
            eprintln!("    {calls:8.1}  {class:14} {names}");
        }
    }
}
