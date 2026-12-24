//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

use larp_shader::{ResourceType, RootType, UsedResource};

use crate::askwhy::{Ask, Who};
use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;
use crate::tablefill::Described;

mod prime;
pub(crate) use prime::Prime;

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address, and the size the engine's setter stored
    /// for it right before the bind (`crate::rootsize`; 0: none).
    View(u64, u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// What a depth view does with its texture ([`depth_state`]): writes it
/// or only tests it, as the legacy state of each
/// (`crate::host::HostList::uses`).
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;

thread_local! {
    /// While a stage's tables are walked (`State::bind`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// The grid of pixels last read after a draw on this thread
    /// (`State::cells_after`): the host list, the target and the grid's
    /// first slot. The next draw there takes it as its "before".
    #[cfg(feature = "diagnostics")]
    static CELLS_READ: std::cell::Cell<(usize, usize, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    /// While a draw or dispatch is prepared (`State::bind`): the title
    /// textures its views move to unordered access, and those it reads
    /// through a view in another format that is a view of the texture
    /// itself (`crate::formatviews`).
    static CAST_USE: std::cell::RefCell<CastUse> = const {
        std::cell::RefCell::new(CastUse {
            written: Vec::new(),
            #[cfg(feature = "diagnostics")]
            read: Vec::new(),
            #[cfg(feature = "diagnostics")]
            both: false,
        })
    };
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 4] =
    ["c0a7fe77b1862e10", "0d1575a396dfe513", "b7cfd8dda91ebb6b", "280967ad158cee0b"];

// A buffer range a shader names through an unordered access view is given
// to shaders as written (snapshot before the submission, compare and write
// back after) only if that shader's code can store to buffers. The title
// binds buffers its shaders only read through such views, and every range
// declared costs a snapshot and a compare of its bytes: 3.97 GB a frame in
// 31 submissions, 0.49 s of snapshots and 0.28 s of comparing.

/// What the quad sample mask does to a draw ([`State::quad_class`]).
#[derive(Clone, Copy)]
enum Quad {
    /// Every pixel of the quad as the pipeline's own sample mask has it: drawn
    /// with the pipeline.
    Whole,
    /// Bit `(x & 1) | (y & 1) << 1` set: the pixel at window position (x, y)
    /// has a sample enabled; and whether a pixel has some of its samples but
    /// not all (drawn as if all were: the variant kills whole pixels).
    Pixels(u32, bool),
}

/// Diagnostics: the quad sample mask's counts ([`quad_report`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum QuadN {
    /// Per frame: masks set, of them not all enabled, of those put back by a
    /// pipeline set before a draw used them, and of those a draw used (of
    /// several set before one draw, the last).
    Set,
    SetOther,
    ResetUnused,
    UsedSets,
    /// Per frame: draws with a mask other than their pipeline's, by the
    /// pixels of the quad it enables (none: drawn for what their first stage
    /// stores), then 1 to 4.
    Pixels0,
    Pixels1,
    Pixels2,
    Pixels3,
    Pixels4,
    /// Per frame: of those, drawn with the variant, drawn whole, and with a
    /// pixel of only some of its samples; draws not recorded (no pixel).
    Variant,
    Whole,
    Partial,
    Skipped,
    /// Since the start: pixel programs' variants translated, of programs the
    /// console depth-tests before they run, of those storing through views;
    /// variant pipelines made, of them given a pixel stage.
    Translated,
    TranslatedFirst,
    TranslatedFirstStores,
    Made,
    MadeStage,
}

#[cfg(feature = "diagnostics")]
static QUAD: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

#[cfg(feature = "diagnostics")]
fn quad_count(n: impl Into<usize>, by: u64) {
    QUAD[n.into()].fetch_add(by, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
impl From<QuadN> for usize {
    fn from(n: QuadN) -> usize {
        n as usize
    }
}

/// Diagnostics: a pixel program's quad mask variant was translated; whether the
/// console depth-tests the program before it runs, and whether it stores.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_translated(first: bool, stores: bool) {
    quad_count(QuadN::Translated, 1);
    if first {
        quad_count(QuadN::TranslatedFirst, 1);
        if stores {
            quad_count(QuadN::TranslatedFirstStores, 1);
        }
    }
}

/// Diagnostics: a quad mask variant pipeline was made; whether it was given a
/// pixel stage.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_made(stage: bool) {
    quad_count(QuadN::Made, 1);
    if stage {
        quad_count(QuadN::MadeStage, 1);
    }
}

/// Diagnostics: each distinct quad sample mask value, the first time it is set
/// (at most 1,024 of them).
#[cfg(feature = "diagnostics")]
fn quad_value_seen(mask: u64) {
    static SEEN: std::sync::Mutex<Option<crate::host::FastSet<u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 1024 && seen.insert(mask) {
        let fields = [0, 1, 2, 3].map(|i| format!("{:#06x}", (mask >> (16 * i)) & 0xffff));
        tracing::debug!(
            frame = crate::frame::current(),
            "quad sample mask: first set: {mask:#018x} (by pixel of the quad, x even y even, x odd y even, x even y \
             odd, x odd y odd: {})",
            fields.join(" ")
        );
    }
}

/// The quad sample mask lines (diagnostics), per frame and since the start.
#[cfg(feature = "diagnostics")]
fn quad_report(frames: f64) {
    use QuadN::*;
    let take = |n: QuadN| QUAD[n as usize].swap(0, Ordering::Relaxed) as f64 / frames;
    let [set, other, reset, used] = [Set, SetOther, ResetUnused, UsedSets].map(take);
    let [p0, p1, p2, p3, p4] = [Pixels0, Pixels1, Pixels2, Pixels3, Pixels4].map(take);
    let [variant, whole, partial, skipped] = [Variant, Whole, Partial, Skipped].map(take);
    let total = |n: QuadN| QUAD[n as usize].load(Ordering::Relaxed);
    tracing::debug!(
        "  quad sample mask, per frame: {set:.1} set ({other:.1} not all enabled, {used:.1} of those used by a draw, \
         {reset:.1} put back by a pipeline set before any draw used them); draws with a mask other than their \
         pipeline's: {:.1} by the pixels of the quad enabled: 1 {p1:.1}, 2 {p2:.1}, 3 {p3:.1}, 4 (fewer samples) \
         {p4:.1}, none {p0:.1} (drawn for their stores); {variant:.1} drawn with the variant, {whole:.1} drawn whole \
         (its variant not made yet, or none), {partial:.1} with a pixel of only some of its samples enabled (drawn as \
         all of them); {skipped:.1} draws not recorded (no pixel enabled); since the start: {} pixel programs' \
         variants translated ({} of programs the console depth-tests before they run, {} of those storing through \
         views, which the variant runs for pixels the depth test rejects), {} variant pipelines made ({} given a pixel \
         stage)",
        p0 + p1 + p2 + p3 + p4,
        total(Translated),
        total(TranslatedFirst),
        total(TranslatedFirstStores),
        total(Made),
        total(MadeStage),
    );
}

/// The indirect lines (diagnostics): root views inside list blocks, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_report(frames: f64) {
    split_report(frames);
    quad_report(frames);
    let views = UPLOAD_VIEWS[0].swap(0, Ordering::Relaxed);
    let bytes = UPLOAD_VIEWS[1].swap(0, Ordering::Relaxed);
    if views > 0 {
        tracing::debug!(
            "  root views inside a block their list handed out (the list's allocation method): {:.1} a frame, {:.3} MB \
             a frame of blocks shown from the list's upload memory, no copy of title memory",
            views as f64 / frames,
            bytes as f64 / 1e6 / frames,
        );
    }
}

/// Diagnostics: an unordered access view a command binds, as
/// [`State::note_views`] tells them apart: title memory `[start, end)`, or a
/// texture by the title's resource (a placed one by its memory's address).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKey {
    Range(u64, u64),
    Texture(usize),
}

#[cfg(feature = "diagnostics")]
impl ViewKey {
    /// Whether the two name memory in common.
    fn meets(&self, other: &ViewKey) -> bool {
        match (self, other) {
            (ViewKey::Range(a, b), ViewKey::Range(c, d)) => a < d && c < b,
            (ViewKey::Texture(a), ViewKey::Texture(b)) => a == b,
            _ => false,
        }
    }
}

/// Diagnostics: a view bound in a host list: the title's barrier calls
/// ordering execute-indirect recorded into the list before its last bind,
/// and the barrier calls of any kind before its last bind by a command
/// that may store, if one did (`crate::barriers::epochs`).
#[cfg(feature = "diagnostics")]
struct Bound {
    key: ViewKey,
    ordering: u64,
    stored: Option<u64>,
}

/// Diagnostics: the unordered access views bound in one host list (its
/// number, [`HostList::id`]), whether an indirect execution of the title's
/// record was recorded into it, and the keys of the command in hand.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Views {
    list: u64,
    bound: Vec<Bound>,
    indirect: bool,
    keys: Vec<ViewKey>,
}

#[cfg(feature = "diagnostics")]
impl crate::host::Reuse for Views {
    fn reuse(&mut self) {
        self.list = 0;
        self.bound.reuse();
        self.indirect = false;
        self.keys.reuse();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn every_rebound_stride_table_lives_until_the_list_is_released() {
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let mut state = Box::<State>::default();
    for heap in &heaps {
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let host = heap.host().unwrap();
        assert_eq!(state.heap_buffers(&list), host.strides_gpu());
    }
    for heap in &heaps {
        assert!(list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    list.close();
    list.release();
    for heap in &heaps {
        assert!(!list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
}

/// What one title list has set, and what its host list was last given.
#[derive(Default)]
pub(crate) struct State {
    /// The last bind's pipeline, heaps and roots as one number, for the
    /// count of binds the same as the one before (`LARP_RECORD_TIMES`).
    last_bind: u64,
    /// The host list's binds so far (`LARP_BIND_SAME`, a count).
    same: crate::bindsame::Same,
    pipeline: usize,
    /// The host pipeline resolved for `pipeline` this frame (`LARP_PIPELINE_ONCE=1`,
    /// [`State::bound_pipeline`]).
    resolved: crate::smallcpu::Kept<HostPipeline>,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The bound targets as one number, for the zones of the card's time
    /// (`crate::cardzones::mark`): another set, another zone.
    targets_key: u64,
    /// What the bound depth view needs of its texture ([`depth_state`]):
    /// `DEPTH_WRITE` or `DEPTH_READ`.
    depth_state: u32,
    /// The host list's last uses of its textures (`HostList::uses_key`)
    /// and the depth view's use when the targets were last noted as used:
    /// while both are the same they are not noted again
    /// ([`State::targets_used`]). Dropped whenever the targets are set.
    targets_noted: Option<((u64, u64), u32)>,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The views those handles named when the title set the targets: what
    /// the host list is given when the targets are set on it again
    /// ([`State::set_again`]), whatever the title wrote into the
    /// descriptors since.
    target_views: Vec<crate::descriptor::RtvRecord>,
    depth_view: Option<crate::descriptor::RtvRecord>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// What the host list was last given of that state, while known
    /// (`LARP_GPU_SAME_STATE_ONCE`, [`crate::samestate`]), and the host
    /// textures of the target views it names, held so that no other
    /// texture takes one's address while the views are compared by it.
    fixed: crate::samestate::Fixed,
    fixed_held: Vec<HeldResource>,
    /// The first colour target bound is a half-size interface target
    /// (`crate::ui_half`): the host list is given the title's viewports and
    /// scissors halved while it is.
    half_target: bool,
    /// The quad sample mask the title set since it last set a pipeline
    /// ([`State::set_quad_mask`]); none: the pipeline's own sample mask on all
    /// four pixels of the quad. A host list that continues this one after a
    /// cut needs nothing of it: every draw picks its pipeline and sets the
    /// mask's dword ([`State::quad_pipeline`]).
    quad_mask: Option<u64>,
    /// What the mask does to a draw with the host pipeline at this address
    /// ([`State::quad_class`]), until the title sets a mask or a pipeline.
    quad_classed: Option<(usize, Quad)>,
    /// The pixels of the quad the draw being bound enables, for its pixel
    /// stage's dword (`larp_shader::emit::USER_QUAD_MASK`).
    quad_bits: u32,
    /// `LARP_MESHVS=1` (all four stay as made with the switch off). Set by a mesh call that
    /// can be drawn in vertex form (a direct one, an indirect one of one record without a
    /// count buffer) before it prepares, and taken by [`State::prepare_for`].
    meshvs_convertible: bool,
    /// The form the mesh call being prepared takes ([`State::meshvs_form`]): the address of
    /// its variant's `VertexDraw` (0: the mesh form), and the form for the counts.
    meshvs_draw: usize,
    /// Address of the vertex-form `HostPipeline` chosen by `meshvs_form` (for `LARP_MULTIDRAW_PROBE=1`).
    meshvs_pipeline: usize,
    meshvs_taken: Option<(crate::meshvs::Form, bool)>,
    /// Whether the host list's topology and vertex buffer 0 are the vertex form's.
    meshvs_input: crate::meshvs::Input,
    /// `LARP_MESHVS_INDEXED=2` (all three stay as made without). The group count of the mesh
    /// call being prepared, taken by [`State::feed_call`].
    feed_count: Option<crate::meshvs::feed::Count>,
    /// The call being prepared, if it is drawn with index data of ours.
    feed_call: Option<FedCall>,
    /// The title memory of the view last asked for at a place of the view heap
    /// ([`State::feed_view`]): the heap, the place, the range.
    feed_seen: Option<(usize, u32, Option<(u64, u64)>)>,
    /// Pending coalesced vertex-form indirect draw batch (`LARP_MULTIDRAW_PROBE=1`, None when off).
    multidraw: Option<MultiDrawBatch>,
    /// Diagnostics: a quad sample mask not all enabled was set and no draw has
    /// used it yet.
    #[cfg(feature = "diagnostics")]
    quad_unused: bool,
    /// Diagnostics: the unordered access views bound in the host list
    /// ([`State::note_views`]).
    #[cfg(feature = "diagnostics")]
    views: Views,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// The depth bias the host list was given since its pipeline was last
    /// set ([`State::bind`], `HostPipeline::bias`); `None`: the pipeline's
    /// own.
    host_bias: Option<crate::pipeline::host::DepthBias>,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// The root arguments the host list has under those root signatures.
    sent: Sent,
    host_heaps: [usize; 2],
    /// The host list ([`HostList::id`]) and the view heap's table (its GPU
    /// address) that [`State::heap_buffers`] and [`State::view_shifts`] last
    /// asked the list about: a bind of the same takes no lock of the list's;
    /// then the title heaps bound and [`HEAP_TABLES_EPOCH`] at that ask, for
    /// `LARP_FAST_HEAP_TABLES` ([`fast_heap_tables`]).
    heap_tables: [(u64, u64, [usize; 2], u64); 2],
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The host resources of the views made at single slots of the list's
    /// own that its tables' lists name (views not staged, unsigned twins):
    /// held until the list has run.
    held: Vec<HeldResource>,
    /// The state's place in the order of lists
    /// (`crate::descriptor::stage::Live`): live from its first bind of
    /// tables through lists until the list has run or is reset, so the
    /// staged slots its lists name stay what they show meanwhile, with
    /// nothing held for them.
    live: crate::descriptor::stage::Live,
    /// The staged slots the host list's tables named and made readable
    /// ([`Seen`]).
    seen: Seen,
    /// Root UAVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none, 0) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_uav_slots: crate::host::FastMap<(usize, u64, u64), RootSlot>,
    /// Graphics, compute: by root parameter, the view table the title bound
    /// there last, what describes it, and the list of a transient one
    /// ([`SlotTable`]).
    table_slots: [Vec<SlotTable>; 2],
    /// The lists of the title's persistent tables, by the table's index in
    /// its array (`crate::tablefill`): a persistent table is bound again
    /// at whatever slot with no fill, and its list stands while nothing
    /// wrote into it.
    persistent: Vec<Box<Built>>,
    /// Which of those were taken out since the last clear, a bit by index
    /// ([`State::built_mut`]), and which at the clears before
    /// ([`Ages`], [`clear_used`]).
    persistent_used: Bits,
    ages: Ages,
    /// What stands in a list's place while [`State::stand`] has it: a list
    /// is taken out and put back by its pointer, at every bind of a table.
    lent: Option<Box<Built>>,
    /// Single dynamic slots the list took and has not used yet, and the
    /// title heap they are of.
    singles: (usize, Vec<u32>),
    /// The raw view of each scratch chunk that holds lists, by the title
    /// heap and the chunk's buffer: its dynamic slot; under chunk 0, the
    /// slot that reads zeros for null constant views
    /// ([`State::null_constants`]).
    list_views: crate::host::FastMap<(usize, usize), u32>,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// The blocks the list handed out to the title (`list.rs`,
    /// `allocate_upload`) since its reset.
    upload_blocks: Vec<UploadBlock>,
    /// The host lists the recording was continued on (cuts at waits).
    part: u64,
    /// Vectors a bind fills and empties again ([`Scratch`]).
    scratch: Scratch,
    /// Host copies the list's draws found by address ([`Memo`]).
    memo: Memo,
    /// What the host list's vertex buffers and its index buffer were recorded
    /// from ([`InputKey`]); none: the next draw that reads them records them.
    input_vertex: Option<InputKey>,
    input_index: Option<InputKey>,
    /// The host copies those recordings named (whether the index buffer's,
    /// the copy, the address and bytes asked): a draw that records nothing
    /// again still notes its use of each ([`crate::shadow::Shadow::used_by`]).
    input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
}

/// What a recording of the vertex buffers or the index buffer on a host list
/// rests on, beside the title's own set calls (which empty the note): the
/// list and its refreshes ([`HostList::refresh_key`]: another host list has
/// nothing set, and after the list's refreshes were emptied each copy is
/// asked again), the count of changes and the frame the host copies were
/// found at (as [`Memo`] keeps its answers), and the pipeline's vertex slots
/// (0 for the index buffer).
type InputKey = ((u64, u64), u64, u64, u32);

/// The host resource of a view made at a single slot of a list's own
/// ([`State::held`]).
struct HeldResource(#[allow(dead_code)] ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for HeldResource {}

/// The repeat check found a skipped push of `what` (at `at`, under the
/// note `note`) missing: counted, the first 16 said.
#[cfg(feature = "diagnostics")]
fn repeat_differs(what: &str, at: u64, note: u64) {
    use crate::descriptor::host::drawstat;
    drawstat::add(drawstat::REPEAT_DIFFERENT, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            note,
            "bind path check: {what} was skipped as a repeat but its list does not have it (the first 16 are said)"
        );
    }
}

/// Who asks the bind path for a host copy by address, for the counts
/// (`drawstat::FINDS` + this, but for the last).
#[derive(Clone, Copy)]
enum Asker {
    Vertex,
    Index,
    RootCbv,
    ViewBias,
    Constants,
    Indirect,
    /// A buffer view of a table, resolved by `buffer_copy` (one or two
    /// finds).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    TableView,
    /// Counted apart (`drawstat::FIND_ROOT_SRV`).
    RootSrv,
}

impl Asker {
    #[cfg(feature = "diagnostics")]
    fn words(self) -> &'static str {
        match self {
            Asker::Vertex => "a vertex buffer",
            Asker::Index => "an index buffer",
            Asker::RootCbv => "a root constant view",
            Asker::RootSrv => "a root shader resource view",
            Asker::ViewBias => "a root view's bias",
            Asker::Constants => "a table's constant view",
            Asker::Indirect => "indirect arguments or count",
            Asker::TableView => "a table's buffer view",
        }
    }
}

/// Slots of a [`Memo`].
const MEMO_SLOTS: usize = 64;

/// The host copies `crate::shadow::find` gave a list's draws, by (address,
/// length), one per slot by a hash of the two (a later answer takes the
/// slot); bytes of the fed heap are answered ahead of it ([`Memo::find`]). An answer stands while no change was told
/// (`crate::descriptor::stage::seq`: every change of what `find` answers
/// for an address is told, `crate::shadow`), in the frame it was given in.
/// Emptied when the count moves or the frame changes (at the next ask), and
/// when the list's tables are done or its state cleared: it holds copies no
/// longer than the list's own refreshes do, and never keeps a window of
/// memory outside buffers from being let go once its list has run
/// (`crate::shadow::let_go_idle` lets one go only when nothing else holds
/// it).
#[derive(Default)]
struct Memo {
    slots: Vec<Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// Slots that hold an answer.
    filled: usize,
    /// The count of changes and the frame the answers were given at.
    seq: u64,
    frame: u64,
    /// The host list (its number) that holds the fed heap's copy by a
    /// refresh asked here, and that copy: its later reads in the list ask
    /// nothing more, as holding it again is all a refresh of it would do
    /// (skuza-oss/vodka efcd2ae).
    fed_held: (u64, usize),
    /// Where the list's draws read constants outside the fed heap
    /// ([`ConstantsOnce`], `LARP_CONSTANTS_ONCE`).
    constants: ConstantsOnce,
}

/// What a draw binds the bytes of a table's constant view as: each has an
/// answer of its own in [`ConstantsOnce`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ConstantsAs {
    /// A root constant buffer whose reads end at this byte ([`table_cbv_at`]).
    Root(u32),
    /// A bound form's root constant buffer, whole ([`State::bound_cbv_at`]).
    Bound,
    /// A raw view at a slot of the list's own in this view heap
    /// ([`State::constant_slot`]).
    Slot(usize),
}

/// One answer of [`ConstantsOnce`]: of the view of `size` bytes at `address`,
/// bound `how`.
#[derive(Clone, Copy)]
struct ConstantsAt {
    address: u64,
    size: u32,
    how: ConstantsAs,
    /// The address bound and the rows it begins early by, or the slot.
    answer: (u64, u32),
}

/// `LARP_CONSTANTS_ONCE=1`, `co` (`crate::recordcpu`): where the draws of a
/// host list read table constants that lie outside the fed heap, kept by view
/// address, one a place. The title binds the same such view (a pass's or a
/// camera's constants) at draw after draw, and each found the copy again, held
/// it again and made its raw view again, or took new scratch memory for the
/// same bytes, filled again at the list's close.
///
/// Kept only of answers that stand ([`Constants::At`]): the host copy's own
/// buffer, whose refresh the list asked for, and scratch memory that is filled
/// after the list's last draw. A second draw that asked anew would read the
/// same bytes: fills and refreshes of a list all run together when it is closed
/// or submitted, so both draws' would read title memory at one time, whatever
/// the title wrote between the two binds. What comes between them in the list's
/// own order (a title copy done on the processor, a write run at submission)
/// begins a new count of the list's refreshes, and a wait in the list begins a
/// new host list; a change of which copy answers for an address is told
/// (`crate::descriptor::stage::seq`). An answer is given only while all of
/// these, and the frame, are as when it was found. Bytes copied on the card at
/// the draw's place in the list, or read from a piece's memory at the bind, are
/// not kept: what they hold depends on that place. The slot and the scratch
/// memory are the list's until its reset, which empties the memo.
#[derive(Default)]
struct ConstantsOnce {
    at: Vec<Option<ConstantsAt>>,
    /// The host list and its count of refreshes, the count of changes and the
    /// frame the answers were found at.
    under: ((u64, u64), u64, u64),
}

impl ConstantsOnce {
    /// The answers are looked for under `under` from here on: those found
    /// under another are dropped. Called before what finds a new one, so that
    /// a change made meanwhile is seen at the next call.
    fn begin(&mut self, under: ((u64, u64), u64, u64)) {
        if self.under != under {
            self.under = under;
            self.at.iter_mut().for_each(|a| *a = None);
        }
    }

    fn place(address: u64, size: u32) -> usize {
        ((address ^ u64::from(size) << 40).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize % MEMO_SLOTS
    }

    fn known(&self, address: u64, size: u32, how: ConstantsAs) -> Option<(u64, u32)> {
        let a = self.at.get(Self::place(address, size))?.as_ref()?;
        (a.address == address && a.size == size && a.how == how).then_some(a.answer)
    }

    fn keep(&mut self, address: u64, size: u32, how: ConstantsAs, answer: (u64, u32)) {
        if self.at.is_empty() {
            self.at.resize(MEMO_SLOTS, None);
        }
        self.at[Self::place(address, size)] = Some(ConstantsAt { address, size, how, answer });
    }

    fn clear(&mut self) {
        self.begin(Default::default());
    }
}

/// Since the report's last line, with `LARP_CONSTANTS_ONCE`: constant views
/// outside the fed heap asked for, and those answered from what the list had.
static CONSTANTS_ASKED: crate::recordcpu::Apart<2> = crate::recordcpu::Apart::new();

/// The report's line of [`CONSTANTS_ASKED`], over `secs` seconds.
pub(crate) fn constants_report(secs: f64) {
    let [asked, known] = [0, 1].map(|i| CONSTANTS_ASKED.take(i) as f64 / secs.max(1e-3));
    if asked > 0.0 {
        tracing::info!(
            "table constants outside the graphics heap: {asked:.0} a second asked for, {known:.0} of them answered by what \
             the list had found (LARP_CONSTANTS_ONCE)"
        );
    }
}

impl Memo {
    fn clear(&mut self) {
        if self.filled > 0 {
            self.slots.iter_mut().for_each(|s| *s = None);
            self.filled = 0;
        }
    }

    /// The memo with nothing kept, at the end of its list.
    fn end(&mut self) {
        self.clear();
        self.constants.clear();
    }

    /// Where `list` reads the constants of the view of `size` bytes at
    /// `address` already, bound `how` ([`ConstantsOnce`]). None with the switch
    /// off, and at the first ask.
    fn constants_known(&mut self, list: &HostList, address: u64, size: u32, how: ConstantsAs) -> Option<(u64, u32)> {
        if !crate::recordcpu::CONSTANTS_ONCE.on() {
            return None;
        }
        self.constants.begin((list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current()));
        let known = self.constants.known(address, size, how);
        CONSTANTS_ASKED.add(0, 1);
        CONSTANTS_ASKED.add(1, u64::from(known.is_some()));
        known
    }

    /// Keeps `answer` for the asks after the one [`Memo::constants_known`] had
    /// none for; `stands` as [`Constants::At`] says.
    fn keep_constants(&mut self, (address, size, how): (u64, u32, ConstantsAs), answer: (u64, u32), stands: bool) {
        if stands && crate::recordcpu::CONSTANTS_ONCE.on() {
            self.constants.keep(address, size, how, answer);
        }
    }

    /// The copy `crate::shadow::find(address, len)` gives now: kept, or
    /// found and kept.
    #[track_caller]
    fn find(&mut self, address: u64, len: u64, asker: Asker) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
        self.find_ref(address, len, asker).cloned()
    }

    /// Bytes of the fed heap: its one copy, which every title buffer in the
    /// heap answers with and no change replaces
    /// (`crate::descriptor::host::fed_bytes`), as [`Memo::find`] gives it:
    /// no lookup, nothing kept.
    #[track_caller]
    fn find_fed(&mut self, address: u64, len: u64, asker: Asker) -> Option<&'static std::sync::Arc<crate::shadow::Shadow>> {
        let fed = crate::heapfeed::copy_holding(address, len)?;
        #[cfg(feature = "diagnostics")]
        {
            use crate::descriptor::host::drawstat;
            drawstat::add(drawstat::RESOLVED_FED, 1);
            let stamp = crate::descriptor::stage::seq();
            let fresh = crate::shadow::find(address, len);
            resolved_check::compare(
                asker.words(),
                "the fed heap",
                address,
                len,
                stamp,
                None,
                Some((fed, address, len)),
                fresh.as_ref().map(|f| (f, address, len)),
            );
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        Some(fed)
    }

    /// [`Shadow::refresh`](crate::shadow::Shadow::refresh) of the fed heap's
    /// copy in `list`, asked once a list where a refresh of it does no
    /// more than hold it (`fed_held`). Diagnostics builds ask each time:
    /// their check notes every read of the heap.
    fn hold_fed(&mut self, list: &HostList, copy: &std::sync::Arc<crate::shadow::Shadow>, address: u64, len: u64, ask: Ask) {
        #[cfg(not(feature = "diagnostics"))]
        {
            let key = (list.id(), std::sync::Arc::as_ptr(copy) as usize);
            if self.fed_held == key {
                return;
            }
            self.fed_held = key;
        }
        copy.refresh(list, address, len, ask);
    }

    /// [`Memo::find`] without a count taken of the copy: borrowed from the
    /// memo (skuza-oss/vodka efcd2ae).
    #[track_caller]
    fn find_ref(&mut self, address: u64, len: u64, asker: Asker) -> Option<&std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        if let Some(fed) = self.find_fed(address, len, asker) {
            return Some(fed);
        }
        // Before the find: a change it does not see moves the count after.
        let seq = crate::descriptor::stage::seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(MEMO_SLOTS, || None);
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 58) as usize % MEMO_SLOTS;
        if let Some((a, l, shadow)) = &self.slots[i]
            && *a == address
            && *l == len
        {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return self.slots[i].as_ref().map(|(_, _, s)| s);
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let found = crate::shadow::find(address, len)?;
        if self.slots[i].is_none() {
            self.filled += 1;
        }
        self.slots[i] = Some((address, len, found));
        self.slots[i].as_ref().map(|(_, _, s)| s)
    }
}

/// Diagnostics builds: every kept answer
/// used is compared with the one found now; differences counted, the first
/// few said.
#[cfg(feature = "diagnostics")]
mod resolved_check {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::descriptor::host::drawstat;
    use crate::shadow::Shadow;

    /// A kept answer (`kept`: copy, address, bytes) against the one found
    /// now (`fresh`), for `asker`, kept by `cache` with the count of
    /// changes at `stamp`: a memo's (`range` none: any change since empties
    /// it), or a staged view's, the count up to which no change told met
    /// its `range`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compare(
        asker: &str,
        cache: &str,
        address: u64,
        len: u64,
        stamp: u64,
        range: Option<(u64, u64)>,
        kept: Option<(&Arc<Shadow>, u64, u64)>,
        fresh: Option<(&Arc<Shadow>, u64, u64)>,
    ) {
        drawstat::add(drawstat::CHECK_COMPARED, 1);
        let same = match (kept, fresh) {
            (Some(k), Some(f)) => Arc::ptr_eq(k.0, f.0) && k.1 == f.1 && k.2 == f.2,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // A change told since the stamp that could account for it: the
        // kept answer may be one a change on another thread replaced
        // meanwhile. None: a change of the answer was not told (the
        // premise of the kept answers).
        let now = crate::descriptor::stage::seq();
        let told = match range {
            Some(range) => crate::descriptor::stage::met_since(stamp, range),
            None => now != stamp,
        };
        drawstat::add(if told { drawstat::CHECK_DIFFERENT_TOLD } else { drawstat::CHECK_DIFFERENT }, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let copy = |c: Option<(&Arc<Shadow>, u64, u64)>| match c {
                Some((s, a, l)) => {
                    let (start, bytes) = s.span();
                    format!("copy {} of {start:#x}+{bytes:#x} ({}), read {a:#x}+{l:#x}", s.id(), s.placement())
                }
                None => "none".into(),
            };
            tracing::warn!(
                address = format_args!("{address:#x}"),
                len,
                stamp,
                now,
                told,
                "bind path check: {cache} kept for {asker} another host copy than a find gives now: kept {}, found {} \
                 (the first 16 are said)",
                copy(kept),
                copy(fresh),
            );
        }
    }
}

/// The temporaries of a bind, kept with the list's state so that a bind
/// allocates none (a run's profile: heap allocation 6% of the recording
/// threads' samples). Each is emptied where it is filled; what one holds
/// between binds is never read.
#[derive(Default)]
struct Scratch {
    /// A stage's user-data dwords ([`State::bind`]).
    values: Vec<u32>,
    /// The tables' user-data dwords of a stage that reads its tables
    /// through lists, by root parameter ([`State::table_lists`]).
    made: Vec<(u8, u32)>,
    /// [`State::memory_ready`]: the root views' addresses and the root
    /// constants.
    addresses: Vec<u64>,
    constants: Vec<u32>,
    /// [`State::set_targets`]: the host's render target views.
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// [`State::table_lists`]: the words of the stage's own lists, where
    /// the stage reads each table's list, and the entries one table
    /// selects.
    words: Vec<u32>,
    starts: Vec<Placed>,
    selected: Vec<u32>,
    viewed: Vec<(u32, ResourceType)>,
}

impl Scratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let Scratch { values, made, addresses, constants, rtvs, words, starts, selected, viewed } = self;
        values.reuse();
        made.reuse();
        addresses.reuse();
        constants.reuse();
        rtvs.reuse();
        words.reuse();
        starts.reuse();
        selected.reuse();
        viewed.reuse();
    }
}

/// Memory the list handed out for the CPU to write and the GPU to read at
/// the same address, the list's until its reset: ours, from our heap, not
/// title memory. A root view bound inside it shows the block's bytes as
/// they are when the list is submitted, in the host list's upload memory;
/// no copy of title memory is made for it.
struct UploadBlock {
    start: u64,
    len: u64,
    /// The block's bytes in the host list's upload memory: the buffer, the
    /// offset there and the host GPU address. Made at the first bind, and
    /// again after a cut (the part before keeps its own memory).
    copy: Option<(ID3D12Resource, u64, u64)>,
}

/// Root views bound inside a list's upload block, and their bytes, since
/// the last report.
#[cfg(feature = "diagnostics")]
static UPLOAD_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Drop for State {
    fn drop(&mut self) {
        for &(heap, first, n) in &self.dynamic {
            crate::descriptor::release_dynamic(heap, first, n);
        }
    }
}

impl State {
    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its lists and root views took, and what those slots
    /// show, are given back, not kept until the title resets the list.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    pub(crate) fn tables_done(&mut self) {
        self.memo.end();
        self.input_vertex = None;
        self.input_index = None;
        self.input_copies.clear();
        // The staged slots its lists named may be given back.
        self.live.end();
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        for (heap, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        self.held.clear();
        self.root_uav_slots.clear();
        // The lists name the slots given back: built again at their next
        // bind (the tables stay described).
        if clear_used() {
            // (As in [`State::clear`]: no other has one that stands.)
            self.table_slots.iter_mut().flatten().filter(|s| s.set()).for_each(|s| s.built.made = false);
            for i in self.persistent_used.iter() {
                self.persistent[i].made = false;
            }
        } else {
            self.table_slots.iter_mut().flatten().for_each(|s| s.built.made = false);
            self.persistent.iter_mut().for_each(|b| b.made = false);
        }
        self.singles.1.clear();
        self.list_views.clear();
        self.tables_gone = true;
    }
}

/// A persistent table's copy in a list that goes this many list resets unused is given back
/// (ported from GIMZZY larp 2.0.0, GPL-3.0-or-later: a report there showed memory growth of
/// about 55 MB/min falling to about 15 MB/min).
const IDLE_RESETS: u8 = 16;

/// `LARP_CLEAR_USED=1` (off by default; the study words `cu` and `nocu` turn
/// it on and off inside a start): a draw state that is cleared looks at the
/// tables' lists its recording used, not at every list it ever made, and a
/// host list's held copies go to the thread that lets them go in the map
/// they are in (`crate::host::Deferred::clear`).
///
/// Why: a state keeps a list for each of the title's 124 persistent tables
/// and for each root slot, every one an allocation of its own, and a state
/// is cleared up to three times for one recording (when its submission has
/// run, when it is given back, and at the title's reset of the list that
/// takes it), each on another thread than the one that recorded: some 150
/// reads and writes of memory another core had last, for the few lists a
/// recording builds. While driving, `State::clear` took 1.7 ms of processor
/// time a frame (12-23, 1.1 on the thread that lands submissions, 0.6 on the
/// title's).
///
/// Why it leaves the same state: a list stands (`Built::made`) only after
/// [`State::built_mut`] gave it out, which marks it ([`State::persistent_used`]),
/// or after a bind set its root slot ([`SlotTable::set`]); every other one was
/// cleared by the clear after its last use and nothing has touched it since.
pub(crate) fn clear_used() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("LARP_CLEAR_USED").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("draw states: a clear looks at the lists the recording used only (LARP_CLEAR_USED=1; off by default)");
        }
        on
    });
    if on { !crate::perfprobe::word("nocu") } else { crate::perfprobe::word("cu") }
}

/// The persistent tables' lists used at each of a state's last
/// [`IDLE_RESETS`] clears, so that one not used for that long is given back
/// without a look at the others (with [`clear_used`]; without it each list
/// counts for itself, [`Built::idle`]).
#[derive(Default)]
struct Ages {
    /// The state's clears so far, and by list the clear it was last used
    /// before.
    clears: u64,
    last: Vec<u64>,
    /// Each use: the clear after it and the list, oldest first.
    uses: std::collections::VecDeque<(u64, u32)>,
}

impl Ages {
    /// A clear begins: `used` are the lists used since the one before.
    fn clear(&mut self, used: impl Iterator<Item = usize>) {
        self.clears += 1;
        for i in used {
            if self.last.len() <= i {
                self.last.resize(i + 1, 0);
            }
            self.last[i] = self.clears;
            self.uses.push_back((self.clears, i as u32));
        }
    }

    /// A list not used since the clear [`IDLE_RESETS`] before this one, once.
    fn idle(&mut self) -> Option<usize> {
        while let Some(&(at, i)) = self.uses.front() {
            if at + u64::from(IDLE_RESETS) > self.clears {
                return None;
            }
            self.uses.pop_front();
            if self.last[i as usize] == at {
                return Some(i as usize);
            }
        }
        None
    }
}

/// A view table's list of host view slots ([`State::table_lists`]): a word
/// per slot of the table, the slot its entry's record names
/// ([`State::list_entry`]) for an entry its layout names and the null slot
/// for one it does not (the title does not write such a slot: it holds the
/// page's earlier bytes). Built once at the first draw or dispatch
/// that reads the table, from its description (`crate::tablefill`): a
/// transient table is not written after its fill, so a later bind finds
/// the list where it lies and reads nothing of the table.
///
/// The list stands in the part of the title's list it was built in
/// ([`State::replay`]), in the host list it was built for (its words lie in
/// that list's scratch memory and name the slots it holds), while the state
/// is live as it was then ([`State::live`]: the staged slots it names stay
/// what they show), for the view heap it names slots
/// of, and for a persistent table while nothing wrote into the table
/// (`crate::tablefill::writes`); otherwise it is built again.
///
/// The list's words are the table's: every stage that reads the table reads
/// them (or its own copy of them with some entries replaced,
/// [`State::stage_lists`]). Making an entry's memory readable is the
/// reading stage's work, done for the entries that stage names or selects
/// and no others (a table holds views its stages do not all read, and a
/// view with no steady answer is made readable at every use); an entry
/// named by its bytes' place has the list's read of the fed heap noted at
/// the build, whoever reads it ([`bytes_word`]). So each entry keeps whether that work is
/// owed ([`OWED`]): not done yet, or done with no steady answer (`readable`:
/// unordered access through a copy whose writes do not stay, a view the
/// title placed, a depth texture, unordered access to a texture), and how
/// long the work done stands ([`Lasts`], at [`LASTS_SHIFT`]). A bind does
/// it for the owed entries its stage reads, through the entry's view with
/// nothing taken ([`State::read_entry`]), and reads nothing else; with no
/// entry owed (`owed`), it reads no entry at all. Which those are it finds
/// without a look at the table's other entries: the owed entries are bits
/// by slot (`owing`), and so are the entries a stage names
/// (`TablePlan::named_bits`).
///
/// What undoes that work is an event of the host list, told by the counts
/// the state keeps: the list's bits of buffer views or of texture views
/// emptied ([`Seen`]), after which the work of the entries that lasts
/// until then ([`Lasts::Buffers`], [`Lasts::Textures`], each by its kind)
/// is owed again; a write lock on a buffer
/// object opened, after which the work of the entries of buffer objects'
/// copies is ([`Lasts::Opening`]); and a staged view's slot that may have
/// moved (`stage::moved`), after which the entries are taken again by the
/// function that built them. An entry whose copy's card buffer is the
/// layer's ([`Lasts::List`]) owes nothing more while the list stands: the
/// host list holds the copy, which is all it needs of it.
///
/// A transient table is filled anew for nearly every draw, and most of a
/// fill's records are those of the fill before at the same root slot (the
/// title's flush fills a table whole when one of its slots was bound). So
/// where the list of the fill before would stand but for the new fill, the
/// new list is built from it ([`State::stand`]): an entry whose record's
/// 32 bytes are the ones its word was found from keeps its word, its owed
/// work and how long that lasts, exactly as in a list that stands. The
/// others are found as a build finds them; so is a constant view whose
/// place holds bytes taken when it was made (a copy on the card, scratch
/// memory): only constants the card reads in place are carried, since a
/// fill is at another point of the list than the fill before. A single
/// slot of the list's own is taken again for the same record, as at a walk
/// again. A list no word of which changed keeps its place too.
#[derive(Default)]
struct Built {
    /// It holds a list.
    made: bool,
    /// List resets since this copy was last built (a persistent table's copy not used for
    /// [`IDLE_RESETS`] resets is freed: each list kept every copy it ever made).
    idle: u8,
    /// Where it stands: the part of the title's list, the host list
    /// ([`HostList::id`]), the state's serial in the order of lists
    /// ([`State::live`]), the view heap (`heap_key`), the persistent
    /// table's writes (else 0).
    part: u64,
    list: u64,
    live: u64,
    heap: usize,
    writes: u64,
    /// The counts its entries' words and work stand under.
    counts: Counts,
    /// The table's size in slots.
    count: u32,
    /// The entries its layout names, each its index in the table, its class
    /// (`crate::tablefill::CLASS_SHIFT`), how long its work done stands
    /// ([`Lasts`], at [`LASTS_SHIFT`]), whether its work is owed again at
    /// its next use ([`OWED`]) and what its word is ([`Own`], at
    /// [`OWN_SHIFT`]).
    entries: Vec<u32>,
    /// How many of `entries` are [`OWED`], and which, a bit by the entry's
    /// slot of the table.
    owed: u32,
    /// The kinds of [`Lasts`] among `entries`, a bit by its value (more
    /// bits than there are kinds left is no harm): a count that moves and
    /// that no entry lasts until owes nothing, with no look at the entries
    /// (skuza-oss/vodka ed07de8).
    lasts_mask: u8,
    owing: Vec<u64>,
    /// By slot of the table, its entry's place in `entries` plus one (0: the
    /// layout names none there).
    at: Vec<u16>,
    /// The list: a word per slot, at least one.
    words: Vec<u32>,
    /// The slots whose word names bytes of the fed heap by their place
    /// ([`bytes_word`]): a stage whose program takes one as a slot alone
    /// reads a view of them at it, in a list of its own
    /// ([`State::stage_lists`]).
    bytes: Vec<u32>,
    /// Where its words lie: the scratch chunk (its buffer, as a number) and
    /// the byte offset there.
    chunk: usize,
    offset: u64,
    /// A transient table's, for a build from the list of the fill before
    /// at this root slot ([`State::stand`]): whether a list stood here when
    /// the fill now bound was bound ([`State::set_table`]), the layout the
    /// list was built from, and by entry the 32 bytes of the record its
    /// word was found from (none past the heap's end).
    prior: bool,
    layout: u64,
    records: Vec<Option<[u64; 4]>>,
    /// The entries and the bytes' slots of the list before, while a build
    /// reads them (kept for their room).
    before: Vec<u32>,
    before_bytes: Vec<u32>,
    /// During the bind that built the list from the list before: the
    /// entries the build found anew, a bit by the entry's slot of the table
    /// (their work was done by the build; the carried ones' is owed work).
    found: Vec<u64>,
}

/// The counts a list's entries were walked under ([`Built`]):
/// `stage::moved`, and [`Seen`]'s of the bits of buffer views, of texture
/// views and of buffer objects' views emptied.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    moved: u64,
    buffers: u64,
    textures: u64,
    objects: u64,
}

impl Counts {
    /// The kinds of [`Lasts`] whose work a move from `self` to `now` undoes,
    /// a bit by the kind's value (as [`Built::lasts_mask`]).
    fn undone(self, now: Self) -> u8 {
        u8::from(self.buffers != now.buffers) << Lasts::Buffers as u8
            | u8::from(self.textures != now.textures) << Lasts::Textures as u8
            | u8::from(self.objects != now.objects) << Lasts::Opening as u8
    }
}

/// The entries of a table a stage reads: those it names (`TablePlan::named`,
/// by entry, and as bits) and those a bind selects beside them (by a root
/// constant, or moved halves through), in order.
#[derive(Clone, Copy)]
struct Reads<'a> {
    named: &'a [Option<ResourceType>],
    bits: &'a [u64],
    picks: &'a [u32],
}

impl Reads<'_> {
    fn names(&self, k: u32) -> bool {
        self.named.get(k as usize).is_some_and(Option::is_some)
    }

    fn has(&self, k: u32) -> bool {
        self.names(k) || self.picks.binary_search(&k).is_ok()
    }
}

/// The view table a root parameter has, as the title last bound it there:
/// its address, what describes it, and its list if it is a transient table
/// (a persistent table's is the state's, [`State::persistent`]).
#[derive(Default)]
struct SlotTable {
    table: u64,
    described: Described,
    built: Box<Built>,
}

/// `LARP_BIND_PREFETCH=1`: at a bind, before any of its stages, the records
/// of the view tables its stages read are asked into the cache together
/// ([`prefetch_tables`]): a list's build and walk read them one by one, each a
/// wait on memory when another thread filled the table (the pieces' threads,
/// `LARP_DEFER`). Said once when on.
fn bind_prefetch() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_BIND_PREFETCH").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("LARP_BIND_PREFETCH=1: a bind asks the records of its stages' view tables into the cache first");
        }
        on
    });
    *ON
}

/// The records of the view tables `p`'s stages read, from `roots`, asked
/// into the cache ([`bind_prefetch`]): of each table, the entries its stage
/// names and at least the first 8, at most 64. A hint only: nothing is read.
fn prefetch_tables(p: &HostPipeline, roots: &[Root]) {
    #[cfg(target_arch = "x86_64")]
    for stage in &p.stages {
        if !stage.plan.lists {
            continue;
        }
        for tp in &stage.plan.tables {
            let Some(&Root::Table(table)) = roots.get(usize::from(tp.slot)) else {
                continue;
            };
            let end = table.saturating_add(tp.named.len().clamp(8, 64) as u64 * 32);
            let mut at = table & !63;
            while at < end {
                // SAFETY: a prefetch is a hint; it reads nothing and faults on
                // no address.
                unsafe { std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(at as *const i8) };
                at += 64;
            }
        }
    }
}

/// The first records of the view table at `table`, of `count` slots, asked into the cache, with what
/// each is read under (`crate::descriptor::ask_stripes`): up to 32, past which the processor sees
/// the run and asks for the rest itself. Of a table whose size is not at hand 12, as many as the
/// title's tables have most often or more. A hint only: nothing is read (`LARP_RECORDS_AHEAD`,
/// `crate::list::defer`).
#[inline]
pub(crate) fn prefetch_records(table: u64, count: Option<usize>) {
    let count = count.unwrap_or(12).min(32);
    crate::recordcpu::ask(table as *const [u32; 8], count);
    crate::descriptor::ask_stripes(table, count);
}

impl SlotTable {
    /// Whether a bind set it since it was last forgotten: only then can it
    /// have a list that stands ([`State::set_table_noted`] and
    /// `State::prime` are all that set one, and a list is built only for a
    /// described table).
    fn set(&self) -> bool {
        self.table != 0 || self.described != Described::None
    }

    fn forget(&mut self) {
        self.table = 0;
        self.described = Described::None;
        self.built.made = false;
    }
}

/// What an entry's word in a list is, for a walk again of the list
/// ([`State::list_entry`]): a staged view's slot or the null slot, found
/// again at every walk; or the list's own, which stands: a single slot
/// with a view of the entry's record made in it, a single slot with the
/// null view made for a view staging refused, the place of a constant
/// view's constants or of a view's bytes ([`bytes_word`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Own {
    None = 0,
    View = 1,
    Refused = 2,
    Place = 3,
}

const OWN_SHIFT: u32 = 30;
/// In an entry of [`Built::entries`]: making its memory readable is owed at
/// its next read by a stage ([`Built`]).
const OWED: u32 = 1 << 29;
/// In an entry of [`Built::entries`]: where its [`Lasts`] is (two bits).
const LASTS_SHIFT: u32 = 27;
/// In an entry of [`Built::entries`], with [`OWED`] (`LARP_TABLE_LAZY=1`,
/// port-gellhorn 0da838f): not found yet, as the stage of its build does
/// not read it; its word is found where a stage first reads it, and the
/// list put again ([`State::stand`]).
const UNBUILT: u32 = 1 << 24;

/// Diagnostic probe `LARP_PROBE_NO_DRAWS=1`: every graphics draw, indirect
/// draw and mesh dispatch is dropped before any of the layer's per-draw work
/// (compute dispatches still run). Nothing is drawn: it measures the frame
/// with the layer's per-draw cost taken out of the title's recording, the
/// most that making that cost cheaper could give. Said once when on.
fn probe_no_draws() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_PROBE_NO_DRAWS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::warn!("LARP_PROBE_NO_DRAWS=1: every draw is dropped before the layer's work for it (a measurement, nothing is drawn)");
        }
        on
    });
    *ON
}

/// `LARP_TABLE_LAZY` (on unless `0`; on by default since bind-memo 12-10,
/// 5.43 -> 4.85-4.97 us per pooled indirect execute at third res): a list's
/// build leaves the entries its stage does not read for their first read
/// ([`UNBUILT`]). Said once when on.
fn table_lazy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        // Off by default since 12-10: with DLSS frame generation the user saw blinking textures and shadows and
        // a black bar for a second (fg60); off (fglazy0) cleared them, 26.9 ms against 27.0 ms. =1 turns it on.
        let on = std::env::var("LARP_TABLE_LAZY").map_or(false, |v| v.trim() == "1");
        // `LARP_TABLE_LAZY_NOFG=1`: on too where no frame can be generated in this run. Unset: nothing is asked.
        // (`=2`: the same, and frame generation that is off at the start stays off for the run.)
        let nofg = std::env::var("LARP_TABLE_LAZY_NOFG").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|n| (1..=2).contains(n));
        let (on, said) = lazy_by(on, nofg.is_some(), || crate::dlssfg::settle_for_run(nofg == Some(2)));
        match said {
            Some(Ok(())) => tracing::info!(
                "LARP_TABLE_LAZY_NOFG: no frame generation in this run (neither generator is there or both are given up), so table lists are \
                 built lazily (as LARP_TABLE_LAZY=1)"
            ),
            Some(Err(name)) => tracing::info!(
                "LARP_TABLE_LAZY_NOFG: left off, frame generation by {name} can run in this run (on now or turned on \
                 in the menu later): table lists are built whole"
            ),
            None => {}
        }
        if on {
            tracing::info!(
                "LARP_TABLE_LAZY=1: a table list's build leaves the entries its stage does not read for their first read \
                 (port-gellhorn 0da838f)"
            );
        }
        on
    })
}

/// Whether table lists are built lazily, and what `LARP_TABLE_LAZY_NOFG`
/// has to say: `lazy` is `LARP_TABLE_LAZY=1`, `nofg` is
/// `LARP_TABLE_LAZY_NOFG=1`, and `fg` says which generator could generate
/// frames in this run (asked only where `nofg` decides: not with the switch
/// unset, nor where `LARP_TABLE_LAZY=1` has it on already). The lazy build
/// was switched off for a fault seen only with frame generation (9f1d4fa).
fn lazy_by(
    lazy: bool,
    nofg: bool,
    fg: impl FnOnce() -> Option<crate::dlssfg::Generator>,
) -> (bool, Option<Result<(), &'static str>>) {
    if lazy || !nofg {
        return (lazy, None);
    }
    match fg() {
        None => (true, Some(Ok(()))),
        Some(generator) => (false, Some(Err(generator.name()))),
    }
}

/// The perf probe's flag word `tablelazy` (cputot 12-18; a study, never set
/// outside a bench scenario): table lists are built lazily, as under
/// `LARP_TABLE_LAZY=1`, from the next build on, so one start measures both
/// ways. A list built either way is read right by both: an entry left for its
/// first read carries [`UNBUILT`], which every read finishes whatever the
/// mode, and a build after the word is cleared builds such an entry anew.
/// `LARP_TABLE_LAZY_BYTES` stays as the start set it.
pub(crate) static TABLE_LAZY_WORD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The perf probe's flag word `tablewhole` (cputot 12-18; a study): table
/// lists are built whole whatever else says lazily, so one start measures
/// `LARP_TABLE_LAZY_WHILE_NOFG` both ways.
pub(crate) static TABLE_WHOLE_WORD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `LARP_TABLE_LAZY_WHILE_NOFG=1` (off by default; cputot 12-18): table lists
/// are built lazily while no frame is generated and none is asked for, and
/// whole from the moment frames are asked for (a frame before the first is
/// generated) for as long as any are. The lazy build is off by default for a
/// fault seen only with frame generation (9f1d4fa), and
/// `LARP_TABLE_LAZY_NOFG=1` leaves it off in every run where a generator
/// could be turned on (FSR's can on every card), so players never had it.
/// Changing the mode between builds is safe: an entry left for its first
/// read carries [`UNBUILT`], which every read finishes whatever the mode, and
/// a whole build builds such an entry anew (bench run ct-ab-7, both ways at
/// one place inside one start, the stills alike). On the 8-thread bench PC
/// (Series S, night street) it took 3-4 % of the process's processor time.
fn table_lazy_while_nofg() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_TABLE_LAZY_WHILE_NOFG").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "LARP_TABLE_LAZY_WHILE_NOFG=1: table lists are built lazily while no frame is generated or asked for, whole while one is"
            );
        }
        on
    })
}

/// Whether this build of a table list is lazy: `LARP_TABLE_LAZY` (with
/// `LARP_TABLE_LAZY_NOFG`) as the start settled it, or the probe's word
/// `tablelazy`, or `LARP_TABLE_LAZY_WHILE_NOFG` while `generating` (asked
/// only then) says no frame is generated or asked for; never under the
/// probe's word `tablewhole`.
fn lazy_now(settled: bool, word: bool, whole_word: bool, while_nofg: bool, generating: impl FnOnce() -> bool) -> bool {
    !whole_word && (settled || word || (while_nofg && !generating()))
}

/// Whether a build leaves an entry for its first read ([`UNBUILT`]): never
/// one the build's stage reads, nor one kept from the list before, and none
/// unless lists are built lazily.
fn left_unread(lazy: bool, kept: bool, read: bool) -> bool {
    lazy && !kept && !read
}

#[cfg(test)]
mod lazy_by_tests {
    use super::{lazy_by, lazy_now, left_unread};
    use crate::dlssfg::Generator;

    fn not_asked() -> bool {
        panic!("frame generation is not asked about")
    }

    /// `LARP_TABLE_LAZY_WHILE_NOFG`: unset, builds stay as the start settled
    /// them and frame generation is not asked about; set, lazy exactly while
    /// no frame is generated or asked for.
    #[test]
    fn lazy_while_no_frame_is_generated() {
        assert!(!lazy_now(false, false, false, false, not_asked));
        assert!(lazy_now(true, false, false, false, not_asked));
        assert!(lazy_now(false, false, false, true, || false));
        assert!(!lazy_now(false, false, false, true, || true));
        // `LARP_TABLE_LAZY=1` or the probe's `tablelazy` need no asking.
        assert!(lazy_now(true, false, false, true, not_asked));
        assert!(lazy_now(false, true, false, true, not_asked));
    }

    /// The probe's `tablewhole` builds whole whatever else says lazily.
    #[test]
    fn the_whole_word_wins() {
        for (settled, word, while_nofg) in [(true, false, false), (false, true, false), (false, false, true), (true, true, true)] {
            assert!(!lazy_now(settled, word, true, while_nofg, || false));
        }
    }

    fn never() -> Option<Generator> {
        panic!("frame generation is not asked about")
    }

    /// Without the new switch nothing changes, and nothing is asked (asking
    /// settles the generators for the run).
    #[test]
    fn unset_it_is_larp_table_lazy_alone() {
        assert_eq!(lazy_by(false, false, never), (false, None));
        assert_eq!(lazy_by(true, false, never), (true, None));
        // LARP_TABLE_LAZY=1 keeps its meaning with the new switch beside it.
        assert_eq!(lazy_by(true, true, never), (true, None));
    }

    #[test]
    fn set_it_is_on_only_where_no_frame_can_be_generated() {
        assert_eq!(lazy_by(false, true, || None), (true, Some(Ok(()))));
        assert_eq!(lazy_by(false, true, || Some(Generator::Dlss)), (false, Some(Err("DLSS"))));
        assert_eq!(lazy_by(false, true, || Some(Generator::Fsr)), (false, Some(Err("FSR"))));
    }

    /// The gate over the generators' state: on only with neither there.
    #[test]
    fn the_gate_follows_the_generators_state() {
        use crate::dlssfg::could_generate;
        for dlss in [None, Some(false), Some(true)] {
            for fsr in [None, Some(false), Some(true)] {
                for gave_up in [[false, false], [true, false], [false, true], [true, true]] {
                    let can = [dlss, fsr].iter().zip(gave_up).any(|(o, g)| !g && *o != Some(false));
                    let (on, _) = lazy_by(false, true, || could_generate([dlss, fsr], gave_up));
                    assert_eq!(on, !can, "{dlss:?} {fsr:?} {gave_up:?}");
                }
            }
        }
    }

    /// An entry the stage reads is built by the build, lazy or not: its
    /// word is the same either way. Lazy off leaves nothing.
    #[test]
    fn an_entry_the_stage_reads_is_never_left() {
        for lazy in [false, true] {
            for kept in [false, true] {
                assert!(!left_unread(lazy, kept, true));
                assert!(!left_unread(false, kept, lazy));
            }
        }
        assert!(left_unread(true, false, false));
        assert!(!left_unread(true, true, false));
    }
}

/// `LARP_TABLE_LAZY_BYTES` (on unless `0`, with [`table_lazy`]; on by default
/// since bind-memo 12-10: 4.85-4.97 -> 4.65 us per pooled indirect execute at
/// third res, captures clean): an entry
/// its build's stage does not read is left for its first read before the
/// look for bytes named by their place ([`bytes_word`]: the view's record,
/// its carried bytes, the heap view and the fed copy), not after it; the
/// first read looks for them, as the build would have. Most entries left so
/// are never read in the list. Said once when on.
fn table_lazy_bytes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = table_lazy() && std::env::var("LARP_TABLE_LAZY_BYTES").map_or(true, |v| v.trim() != "0");
        if on {
            tracing::info!("LARP_TABLE_LAZY_BYTES=1: entries a list's stage does not read are left before the look for bytes by place");
        }
        on
    })
}

/// How long the work of making an entry's memory readable stands in its
/// list ([`Built`], [`Seen`]): until the list's bits of the view's kind are
/// emptied, the buffer views' (a mirrored copy) or the texture views' (a
/// texture), each apart, so that the texture writes of a list owe no
/// buffer's work again and the refreshes no texture's (skuza-oss/vodka
/// ed07de8); until a write
/// lock on a buffer object opens (a buffer object's copy, whose read under
/// an open lock the list must note, `crate::bufobj::opened`); while the
/// list stands (a copy whose card buffer is the layer's, held by the list;
/// a constant view's place; the null slot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Lasts {
    Buffers = 0,
    Opening = 1,
    List = 2,
    Textures = 3,
}

impl Lasts {
    fn of(entry: u32) -> Lasts {
        match entry >> LASTS_SHIFT & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            3 => Lasts::Textures,
            _ => Lasts::Buffers,
        }
    }
}

impl Own {
    fn of(entry: u32) -> Own {
        match entry >> OWN_SHIFT {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }
}

/// An entry of a list ([`State::list_entry`]): its word, whether its
/// memory's work is owed again at its next use, how long the work done
/// stands, and what the word is.
struct Entry {
    word: u32,
    owed: bool,
    lasts: Lasts,
    own: Own,
}

/// Where a table's list is, for [`State::built_mut`]: in the root slot,
/// or the state's for a persistent table.
#[derive(Clone, Copy)]
enum At {
    Slot(u8),
    Persistent(u32),
}

/// A mesh call drawn with index data of ours ([`State::feed_call`]).
struct FedCall {
    /// The address of its variant's `Reads` (never let go, as the variant).
    reads: usize,
    needs: crate::meshvs::feed::Needs,
    count: crate::meshvs::feed::Count,
    job: u32,
    /// The job is kept by the list until it is closed (`LARP_JOBS_TOGETHER`).
    kept: bool,
    /// The table words of its mesh, offsets buffer and constants, from its bind.
    words: Option<[u32; 3]>,
}

/// Where a stage's bind reads a table's list ([`State::table_lists`]): the
/// root parameter, the list's words (the table's, or the stage's own: the
/// table's with unsigned twins in place, or longer than the table), and
/// where they lie.
struct Placed {
    slot: u8,
    source: Source,
    len: usize,
    chunk: usize,
    offset: u64,
}

#[derive(Clone, Copy)]
enum Source {
    Table(At),
    /// From this word of `Scratch::words` on.
    Own(usize),
}

/// The staged slots (`crate::descriptor::stage::numbered`) a draw state's
/// tables named in its host list, a bit each: named (the state's lists
/// named the slot since it was made live, [`State::live`]), and made
/// readable with nothing left to do at a later use in the list
/// ([`Steady`]). A slot named is the same view, of the same copy, while the
/// state stays live, so the bits are emptied when it is made live again (a
/// new serial); the made-readable bits also at another host list (a
/// reset, a cut). Within the list: the bits of a copy whose card buffer is
/// the layer's (`owned_read`, `owned_write`) stand, as the list holds the
/// copy; those of a buffer object's copy (`object_read`) are emptied when
/// a write lock on an object has opened since (`crate::bufobj::opened`,
/// looked at before a bind's first entry); those of the other buffer
/// views when the list's refreshes are emptied (a title copy,
/// `HostList::refresh_key`); the textures' when a texture of the list goes
/// from another use to one that writes it (`HostList::texture_writes`).
#[derive(Default)]
struct Seen {
    /// The state's serial in the order of lists the bits stand under.
    live: u64,
    list: u64,
    refresh: u64,
    textures: u64,
    /// `crate::bufobj::opened` as last looked at.
    opened: u64,
    named: Bits,
    /// Buffer views ready for a read, for unordered access; texture views
    /// ready for a read.
    read: Bits,
    write: Bits,
    texture: Bits,
    /// Buffer views of a copy whose card buffer is the layer's, held by the
    /// list: ready for a read, for any use (the fed heap's, whose shader
    /// writes stay in it). In `owned_read` too the texture views that ask
    /// nothing of a list ([`Steady::Settled`]).
    owned_read: Bits,
    owned_write: Bits,
    /// Buffer views of a buffer object's copy ready for a read.
    object_read: Bits,
    /// How often the buffer views' bits (`read`, `write`), the texture
    /// views' (`texture`) and the buffer objects' (`object_read`) were
    /// emptied, each with `named` too: while one stands, every bit of its
    /// kind set since stays set ([`Counts`]).
    buffers_emptied: u64,
    textures_emptied: u64,
    objects_emptied: u64,
}

/// What a later use of a view made readable needs in the same list
/// (`readable`'s answer): nothing until the list's refreshes are emptied, for
/// a read ([`Steady::Read`]) or any use ([`Steady::Any`]: a view of
/// nothing); nothing while the
/// list stands, for a read or (`writes`: the fed heap's) any use
/// ([`Steady::Held`]: a copy whose card buffer is the layer's, which the
/// list holds); nothing until a write lock on a buffer object opens, for a
/// read ([`Steady::Object`]); nothing until a texture of the list is
/// written, for a read ([`Steady::Texture`]); nothing while the list stands,
/// for a read of a texture ([`Steady::Settled`], [`asks_nothing`]).
#[derive(Clone, Copy)]
enum Steady {
    Read,
    Any,
    Held { writes: bool },
    Object,
    Texture,
    Settled,
}

impl Steady {
    fn lasts(self) -> Lasts {
        match self {
            // (A view of nothing sets the texture bits too, but has nothing
            // to make readable: its work lasts as a buffer view's.)
            Steady::Read | Steady::Any => Lasts::Buffers,
            Steady::Texture => Lasts::Textures,
            Steady::Held { .. } | Steady::Settled => Lasts::List,
            Steady::Object => Lasts::Opening,
        }
    }
}

impl Seen {
    fn clear(&mut self) {
        (self.live, self.list, self.refresh, self.textures) = (0, 0, 0, 0);
        self.named.clear();
        self.empty_list_bits();
    }

    /// Every made-readable bit, at another host list or serial.
    fn empty_list_bits(&mut self) {
        self.read.clear();
        self.write.clear();
        self.texture.clear();
        self.owned_read.clear();
        self.owned_write.clear();
        self.object_read.clear();
        self.buffers_emptied += 1;
        self.textures_emptied += 1;
        self.objects_emptied += 1;
    }

    /// Before a bind of `list`'s tables, the state live with serial `live`.
    fn begin(&mut self, list: &HostList, live: u64) {
        if self.live != live {
            self.clear();
            self.live = live;
        }
        let id = list.id();
        if self.list != id {
            self.list = id;
            self.empty_list_bits();
            self.refresh = list.refresh_key().1;
            self.textures = list.texture_writes();
        }
    }

    /// Whether slot `n`'s view was made readable for a use of `kind` in
    /// `list`, with nothing left to do now, and how long that stands;
    /// `texture`: it views a texture.
    fn ready(&mut self, list: &HostList, n: usize, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if texture {
            if kind != ResourceType::Srv {
                return None;
            }
            if self.owned_read.test(n) {
                return Some(Lasts::List);
            }
            self.textures_now(list);
            self.texture.test(n).then_some(Lasts::Textures)
        } else if kind == ResourceType::Uav {
            if self.owned_write.test(n) {
                return Some(Lasts::List);
            }
            self.refreshes_now(list);
            self.write.test(n).then_some(Lasts::Buffers)
        } else {
            if self.owned_read.test(n) {
                return Some(Lasts::List);
            }
            if self.object_read.test(n) {
                return Some(Lasts::Opening);
            }
            self.refreshes_now(list);
            self.read.test(n).then_some(Lasts::Buffers)
        }
    }

    /// Slot `n`'s view was made readable in `list`, `steady` so.
    fn made_ready(&mut self, list: &HostList, n: usize, steady: Steady) {
        match steady {
            Steady::Held { writes } => {
                self.owned_read.set(n);
                if writes {
                    self.owned_write.set(n);
                }
            }
            Steady::Object => self.object_read.set(n),
            Steady::Settled => self.owned_read.set(n),
            Steady::Read | Steady::Any => {
                self.refreshes_now(list);
                self.read.set(n);
                if matches!(steady, Steady::Any) {
                    // (A view of nothing is a texture view to `quick` too.)
                    self.textures_now(list);
                    self.write.set(n);
                    self.texture.set(n);
                }
            }
            Steady::Texture => {
                self.textures_now(list);
                self.texture.set(n);
            }
        }
    }

    fn refreshes_now(&mut self, list: &HostList) {
        let epoch = list.refresh_key().1;
        if epoch != self.refresh {
            self.refresh = epoch;
            self.read.clear();
            self.write.clear();
            self.buffers_emptied += 1;
        }
    }

    fn textures_now(&mut self, list: &HostList) {
        let writes = list.texture_writes();
        if writes != self.textures {
            self.textures = writes;
            self.texture.clear();
            self.textures_emptied += 1;
        }
    }

    /// Before a bind's first entry (and only then: an ask of a buffer
    /// object's copy at that bind saw every lock this count includes).
    fn objects_now(&mut self) {
        let opened = crate::bufobj::opened();
        if opened != self.opened {
            self.opened = opened;
            self.object_read.clear();
            self.objects_emptied += 1;
        }
    }
}

/// A staged entry of a list, for the report's counts (diagnostics builds):
/// its slot answered by the kept views' table, by the slot its record
/// carried, by the fallback (the binding thread's views of per-frame
/// memory, the views of placed memory kept by address), made now; the
/// list's first sight of the slot, a later one.
#[derive(Clone, Copy)]
enum Sight {
    Table,
    Carried,
    Fallback,
    Made,
    First,
    Repeat,
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_view(sight: Sight) {
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SIGHTS + sight as usize, 1);
}

/// Bits by number, grown as set; emptied by the words set since.
#[derive(Default)]
struct Bits {
    words: Vec<u64>,
    set: Vec<u32>,
}

impl Bits {
    fn test(&self, n: usize) -> bool {
        self.words.get(n / 64).is_some_and(|w| w & 1 << (n % 64) != 0)
    }

    fn set(&mut self, n: usize) {
        let at = n / 64;
        if at >= self.words.len() {
            self.words.resize(at + 1, 0);
        }
        if self.words[at] == 0 {
            self.set.push(at as u32);
        }
        self.words[at] |= 1 << (n % 64);
    }

    /// The bits set, by the order their words were first set in.
    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.set.iter().flat_map(|&at| {
            let mut word = self.words[at as usize];
            std::iter::from_fn(move || {
                let bit = word.trailing_zeros() as usize;
                word &= word.wrapping_sub(1);
                (bit < 64).then_some(at as usize * 64 + bit)
            })
        })
    }

    fn clear(&mut self) {
        for at in self.set.drain(..) {
            self.words[at as usize] = 0;
        }
    }
}

/// Single dynamic slots a list takes at a time (`State::single`).
const SINGLES_AT_ONCE: u32 = 16;

/// The most entries a table's list has: a selected entry past it (an index
/// from a root constant) is not written.
const LIST_MOST: u32 = 1 << 14;

/// How many of the entries of `table`, a handle that lies in `heap`
/// ([`crate::descriptor::Heap::index`]), lie in the heap: the first so
/// many. Entry k, at `table` + 32·k, is at or past the heap's start as
/// `table` is, so it lies in the heap exactly when it is below the heap's
/// end ([`crate::descriptor::Heap::end`]): when k < ceil((end − table) / 32).
/// Found once for a table, so that no entry's test divides; past these, an
/// entry has no record (`State::list_entry` names the null slot).
fn entries_in(heap: &crate::descriptor::Heap, table: u64) -> u32 {
    u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX)
}

/// Every record the description of the table at `table` names, as a number
/// (`LARP_BIND_SAME`).
fn table_records(heap: &crate::descriptor::Heap, table: u64, described: Described) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    let mut entries = Vec::new();
    let _ = crate::tablefill::entries(described, &mut entries);
    let in_heap = entries_in(heap, table);
    for k in entries.iter().map(|e| e & crate::tablefill::INDEX).filter(|&k| k < in_heap) {
        // SAFETY: an entry of the table in the view heap, 32 bytes.
        (k, unsafe { ((table + u64::from(k) * 32) as *const [u64; 4]).read_unaligned() }).hash(&mut h);
    }
    h.finish()
}

/// A table's constant view of `size` bytes at `address` inside a piece
/// (`crate::pieces`), not on 256 bytes of its buffer: where no program was
/// declared to write the piece, its bytes are its system copy's, read into
/// the list's scratch memory now, and the view reads them there. A piece's
/// system copy is final while the piece lives (a placed buffer's from its
/// place to its release; a vertex copy is not filled again after a bind).
/// None where a program was declared to write it (the card's bytes are not
/// the system copy's) or with no scratch memory: the copy on the card is
/// kept.
fn piece_constants(list: &HostList, address: u64, size: u32) -> Option<Constants> {
    let Some(from) = crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants) else {
        crate::host::CARD_CONSTANTS.add(10, 1);
        return None;
    };
    let Some((buffer, offset, _, to)) = list.scratch_view(u64::from(size)) else {
        crate::host::CARD_CONSTANTS.add(11, 1);
        return None;
    };
    // SAFETY: `size` bytes of the list's scratch memory, which it holds
    // until its reset.
    let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
    if !crate::host::read_title(from as *const u8, into) {
        return None;
    }
    Some(Constants::At(buffer.to_owned(), offset, false))
}

/// Where a draw reads the constants of a table's constant view
/// ([`table_constants`]).
enum Constants {
    /// In the heap view (`HostHeap::heap_view`), at this offset in units of
    /// 16 bytes: the card reads the fed heap's bytes where they are.
    InHeap(u32),
    /// At this byte of a buffer of the host's, on 256 bytes with room for
    /// the view: a raw view is made of them at a slot of the list's own.
    /// Whether that stands for the list's later draws ([`ConstantsOnce`]).
    At(ID3D12Resource, u64, bool),
    /// At this slot of the list's own, made for a draw before ([`ConstantsOnce`]).
    Slot(u32),
}

/// Where a table's constant view of `size` bytes at `address` reads its
/// constants for a draw of `list`: in the heap view of `host`, the title's
/// graphics heap fed in the card's memory; the copy on the card where
/// flights write them; the host copy of memory the GPU owns (inside a
/// piece, off 256 bytes: the list's scratch memory, filled now from the
/// piece's system copy); else the list's scratch memory, filled
/// when it is submitted (none without scratch memory).
fn table_constants(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    memo: &mut Memo,
    address: u64,
    size: u32,
    heap_key: usize,
) -> Option<Constants> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    // Fed in the card's memory (`crate::heapfeed`): read where it is, at its
    // offset in the heap view. Its bytes are complete before the list is
    // closed (announced before, and the list's submission goes behind their
    // copies). The ask for its refresh moves no bytes: the submission reads
    // it as the list's read of that memory.
    if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find_fed(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        if let Some(units) = host.heap_view(address, size) {
            memo.hold_fed(list, shadow, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            crate::host::CONSTANTS_IN_PLACE.add(0, 1);
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OFF_256, u64::from(!address.is_multiple_of(256)));
            return Some(Constants::InHeap(units));
        }
        // No heap view: on 256 bytes with the view's room, bound in the card
        // buffer where it is, as a root view is; else filled from title
        // memory below.
        if shadow.room(address) >= u64::from(size).next_multiple_of(256)
            && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256))
        {
            memo.hold_fed(list, shadow, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            return Some(Constants::At(shadow.buffer.clone(), offset, false));
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_NOT_VIEWED, 1);
    }
    if let Some((slot, _)) = memo.constants_known(list, address, size, ConstantsAs::Slot(heap_key)) {
        return Some(Constants::Slot(slot as u32));
    }
    table_constants_elsewhere(list, memo, address, size)
}

/// [`table_constants`] for bytes not read where the fed heap holds them.
fn table_constants_elsewhere(list: &HostList, memo: &mut Memo, address: u64, size: u32) -> Option<Constants> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    // Memory whose bytes are in a buffer on the card (what flights' shaders
    // write, or memory the GPU owns): read there. On 256 bytes with the
    // view's room they are read where they are, as the console reads them
    // and as a root view is (`root_view`): the title's barriers order the
    // read behind the write. Elsewhere the bytes are copied on the card
    // into the list's constants buffer, a copy between two transitions
    // behind a wait for every earlier store; or, inside a piece no program
    // writes, read on the CPU from its system copy.
    let on_card = |shadow: &std::sync::Arc<crate::shadow::Shadow>, which: usize| {
        shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
        let gpu = shadow.gpu(address);
        let reason = if !gpu.is_multiple_of(256) {
            if address.is_multiple_of(256) {
                crate::host::CARD_CONSTANTS.add(7, 1);
            }
            // Inside a piece: its system copy's bytes, read on the CPU with
            // no copy on the card where no program writes the piece
            // ([`piece_constants`]).
            if shadow.pieces_buffer() {
                crate::host::CARD_CONSTANTS.add(8, 1);
                if let Some(at) = piece_constants(list, address, size) {
                    crate::host::CARD_CONSTANTS.add(9, 1);
                    return Some(at);
                }
            }
            crate::host::CARD_CONSTANTS.add(which + 1, 1);
            "not on 256 bytes of the host buffer"
        } else if shadow.room(address) < u64::from(size).next_multiple_of(256) {
            crate::host::CARD_CONSTANTS.add(which + 2, 1);
            "no room for the view in the host buffer"
        } else if let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256)) {
            crate::host::CARD_CONSTANTS.add(which, 1);
            // (A buffer object's copy notes each use while a write lock on it is open.)
            return Some(Constants::At(shadow.buffer.clone(), offset, !shadow.uploaded()));
        } else {
            "not on 256 bytes of the host buffer's own bytes"
        };
        // The first copies in each 64 KiB of title memory, named: what the
        // title keeps there says what would let the view be bound.
        static NAMED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
        let (start, len) = shadow.span();
        let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
        if named.len() < 32 && !named.contains(&(address >> 16)) {
            named.push(address >> 16);
            tracing::debug!(
                "constant view: copied on the card ({reason}): title {address:#x}, {size} bytes, {:#x} bytes into \
                 the copy of {start:#x}+{len:#x}",
                address - start,
            );
        }
        drop(named);
        list.card_constants_at(shadow, address, u64::from(size)).map(|(buffer, at)| Constants::At(buffer, at, false))
    };
    if crate::host::late()
        && crate::host::flights_write(address as usize, address as usize + size as usize)
        && let Some(shadow) = memo.find_ref(address, u64::from(size), Asker::Constants)
        && !shadow.writes_stay()
        && crate::host::flights_write_only(shadow, address as usize, address as usize + size as usize)
        && let Some(at) = on_card(shadow, 0)
    {
        return Some(at);
    }
    if (crate::regions::owned(address as usize, size as usize) || crate::pieces::holds(address, u64::from(size)))
        && let Some(shadow) = memo.find_ref(address, u64::from(size), Asker::Constants)
        && shadow.owned()
        && let Some(at) = on_card(shadow, 3)
    {
        return Some(at);
    }
    if crate::regions::touches_owned(address as usize, size as usize) {
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
    }
    let (buffer, offset, _, to) = list.scratch_view(u64::from(size))?;
    list.defer_fill(to, address as *const u8, size as usize, crate::host::StepFrom::FillTable);
    #[cfg(feature = "diagnostics")]
    drawstat::add(drawstat::CONSTANTS_FILLED, 1);
    Some(Constants::At(buffer.to_owned(), offset, true))
}

/// Table constant views bound as root constant buffers
/// (`larp_shader::emit::TABLE_CBV_SPACE`): read where the fed heap holds
/// them, at another of the host's buffers ([`table_constants_elsewhere`]),
/// as zeros (a null view), as zeros for a record of another kind of view or
/// one read past its buffer's end; then tables' buffer views
/// (`larp_shader::emit::table_srv_cbv`): read where the fed heap holds them,
/// or through their raw views.
pub(crate) static TABLE_CBVS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Binds through [`table_cbv_at`] so far (counted as [`TABLE_CBVS`] are).
static CBV_BINDS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The thread's own counts of [`TABLE_CBVS`] (0..7) and [`CBV_BINDS`] (7)
    /// not yet added to the shared ones.
    static CBV_COUNTS: std::cell::Cell<[u32; 8]> = const { std::cell::Cell::new([0; 8]) };
}

/// Adds one to `TABLE_CBVS[which]` (`which` below 7) or to [`CBV_BINDS`]
/// (7) through the thread's own counts, added to the shared ones every
/// 1024th: the recording threads wrote the same cache line on every bind
/// (12-10: the lighting phase recorded 1.6 to 1.8 times slower with the 8
/// recording threads busy than alone). The binds' line is said once in
/// 2^21 binds, as before.
fn cbv_count(which: usize) {
    // (12-10 profile: the count cost 0.5-0.7% of the recording threads'
    // time; kept for diagnostic builds.)
    if !cfg!(feature = "diagnostics") {
        return;
    }
    CBV_COUNTS.with(|c| {
        let mut n = c.get();
        n[which] += 1;
        if n[which] >= 1024 {
            let by = u64::from(n[which]);
            n[which] = 0;
            if which == 7 {
                let before = CBV_BINDS.fetch_add(by, Ordering::Relaxed);
                if before >> 21 != (before + by) >> 21 || before == 0 {
                    let [fed, elsewhere, null, other, short, srv_fed, srv_raw] = TABLE_CBVS.each_ref().map(|n| n.load(Ordering::Relaxed));
                    tracing::info!(
                        fed,
                        elsewhere,
                        null,
                        other,
                        short,
                        srv_fed,
                        srv_raw,
                        "table constant views read as root constant buffers so far (counted by 1024 a thread)"
                    );
                }
            } else {
                TABLE_CBVS[which].fetch_add(by, Ordering::Relaxed);
            }
        }
        c.set(n);
    });
}

/// The host slot a view promoted out of a table binds ([`State::bind_promoted`]):
/// the one its list's word names, any of the heap's `slots` (title, null, single
/// and staged slots, `HostHeap::slots`); None for no word or one past them (the
/// null slot then).
fn promoted_slot(word: Option<u32>, slots: u32) -> Option<u32> {
    word.filter(|&w| w < slots)
}

/// The bits of the user-data dword `larp_shader::emit::USER_PROMOTED_SRV_SHIFTS`
/// for the raw buffer of field `field` whose view begins `shift` bytes (0, 4, 8
/// or 12) before the console's: the shift over four, two bits at `2 * field`.
fn shift_field(field: u8, shift: u32) -> u32 {
    (shift >> 2 & 3) << (2 * u32::from(field))
}

/// Where a draw reads a table's constant view of `size` bytes at `address`
/// as a root constant buffer whose reads end at byte `end` of the view: the
/// address to bind, on 256 bytes, and the rows of 16 bytes it begins before
/// the view's bytes (`larp_shader::emit::USER_CBV_BIAS`). In the fed heap
/// at its bytes where they are (no copy, whatever 16 bytes they begin on);
/// elsewhere where [`table_constants_elsewhere`] puts them, on 256 bytes.
/// Zeros for a null view, or where its reads would pass its buffer's end.
fn table_cbv_at(list: &HostList, memo: &mut Memo, address: u64, size: u32, end: u32) -> Option<(u64, u32)> {
    let zeros = |which: usize| {
        cbv_count(which);
        crate::shadow::zeros().map(|gpu| (gpu, 0))
    };
    cbv_count(7);
    if address == 0 || size == 0 || crate::shadow::in_null_page(address) {
        return zeros(2);
    }
    let reach = u64::from(end.max(16));
    if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find_fed(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        let gpu = shadow.gpu(address);
        let bias = gpu & 255;
        if bias.is_multiple_of(16)
            && shadow.offset_in(address).is_some_and(|at| at >= bias)
            && shadow.room(address) >= reach
        {
            memo.hold_fed(list, shadow, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            cbv_count(0);
            return Some((gpu - bias, (bias >> 4) as u32));
        }
    }
    if let Some(known) = memo.constants_known(list, address, size, ConstantsAs::Root(end)) {
        cbv_count(1);
        return Some(known);
    }
    match table_constants_elsewhere(list, memo, address, size) {
        Some(Constants::At(buffer, offset, stands)) => {
            // SAFETY: a live buffer.
            let (base, width) = unsafe { (buffer.GetGPUVirtualAddress(), buffer.GetDesc().Width) };
            if offset + reach <= width && (base + offset).is_multiple_of(256) {
                list.keep(&buffer);
                cbv_count(1);
                memo.keep_constants((address, size, ConstantsAs::Root(end)), (base + offset, 0), stands);
                return Some((base + offset, 0));
            }
            zeros(4)
        }
        _ => zeros(4),
    }
}

impl State {
    /// Binds root parameter `param`, a one-view table of a table's constant
    /// view (`pipeline::host::Stage::table_cbvs_tabled`), at a constant
    /// buffer view of the bytes at `gpu`: a slot of the bound view heap,
    /// made once per heap and address while the list's slots stand.
    fn table_cbv_table(&mut self, list: &HostList, compute: bool, param: u32, gpu: u64) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("draw: dropped, a table constant view as a one-view table without a bound view heap"));
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, gpu, 1);
        let index = match self.root_uav_slots.get(&key) {
            Some((index, _)) => *index,
            None => {
                let Some(index) = host.dynamic(1) else {
                    return false;
                };
                self.dynamic.push((key.0, index, 1));
                host.cbv_at(index, gpu);
                self.root_uav_slots.insert(key, (index, None));
                index
            }
        };
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }
}

/// Where a draw reads a table's buffer view at `handle` as a root constant
/// buffer, up to byte `end`, and the rows the bound address begins before
/// its bytes: where its record carries bytes of the fed heap (as the list's
/// word for it does, `bytes_word`), at those bytes. Otherwise the program
/// reads it through its raw view: any bytes, and the bias row
/// `larp_shader::emit::TABLE_SRV_RAW`.
fn table_srv_cbv_at(list: &HostList, memo: &mut Memo, handle: u64, end: u32) -> Option<(u64, u32)> {
    let raw = || {
        cbv_count(6);
        crate::shadow::zeros().map(|gpu| (gpu, larp_shader::emit::TABLE_SRV_RAW))
    };
    let Some((address, size)) =
        crate::descriptor::staged_record(handle).and_then(|r| crate::descriptor::stage::carried_bytes(&r))
    else {
        return raw();
    };
    let reach = u64::from(end.max(16));
    if reach <= u64::from(size)
        && crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find_fed(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        let gpu = shadow.gpu(address);
        let bias = gpu & 255;
        if bias.is_multiple_of(16)
            && ((bias >> 4) as u32) < larp_shader::emit::TABLE_SRV_RAW
            && shadow.offset_in(address).is_some_and(|at| at >= bias)
            && shadow.room(address) >= reach
        {
            memo.hold_fed(list, shadow, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            cbv_count(5);
            return Some((gpu - bias, (bias >> 4) as u32));
        }
    }
    raw()
}

/// Diagnostics: the hash of the program of `pipeline` translated as `t`.
#[cfg(feature = "diagnostics")]
fn program_of(pipeline: usize, t: &crate::pipeline::Translated) -> String {
    crate::pipeline::host_pipeline(pipeline as This)
        .and_then(|p| p.stages.iter().find(|s| std::ptr::eq(s.translated(), t)))
        .map_or_else(|| "?".to_owned(), |s| s.shader.hash.to_string())
}

/// Draws run on the host so far, from the lists closed so far
/// ([`ListDrawCounts`]).
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

/// One list's draws, dispatches and drops since its last close, added into
/// the totals ([`drawn`], [`dispatched`], [`take_dropped`]) when it closes.
/// Totals bumped on every draw were one cache line that every recording
/// thread pulled back and forth (a locked add per draw); a list's own counts
/// sit on a line of their own that only its recording thread writes.
///
/// A D3D12 list is not free-threaded: one thread records it at a time, and
/// whatever hands it to another thread orders the two. So a bump is a load
/// and a store, not a locked add: no two bumps of one list overlap.
///
/// What a reader of the totals sees: a list's counts at its first reading
/// after the list's close, none before. A list is closed before it is
/// submitted, so at a present the totals hold every list submitted for that
/// frame. A reader on a timer (the profiler's plots, the stall watcher) can
/// read while a list is still being recorded and then counts it one reading
/// later. No count is lost or counted twice: sums over readings are exact.
#[repr(align(64))]
pub(crate) struct ListDrawCounts {
    drawn: AtomicU64,
    dispatched: AtomicU64,
    dropped: AtomicU64,
}

impl ListDrawCounts {
    pub(crate) const fn new() -> Self {
        Self { drawn: AtomicU64::new(0), dispatched: AtomicU64::new(0), dropped: AtomicU64::new(0) }
    }

    /// Bumps a counter only the list's recording thread writes.
    #[inline]
    fn bump(counter: &AtomicU64) {
        counter.store(counter.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    }

    /// A draw (or mesh dispatch) run on the host.
    #[inline]
    pub(crate) fn drew(&self) {
        Self::bump(&self.drawn);
    }

    /// A dispatch run on the host.
    #[inline]
    pub(crate) fn dispatched(&self) {
        Self::bump(&self.dispatched);
    }

    /// A draw, mesh dispatch or dispatch recorded but not run on the host.
    #[inline]
    pub(crate) fn dropped(&self) {
        Self::bump(&self.dropped);
    }

    /// The counts since the last take (drawn, dispatched, dropped), left as
    /// they are: for the record of a list the host refused to close.
    pub(crate) fn peek(&self) -> [u64; 3] {
        [&self.drawn, &self.dispatched, &self.dropped].map(|c| c.load(Ordering::Relaxed))
    }

    /// The counts since the last take (drawn, dispatched, dropped), zeroed.
    fn take(&self) -> [u64; 3] {
        [&self.drawn, &self.dispatched, &self.dropped].map(|c| c.swap(0, Ordering::Relaxed))
    }

    /// Adds the counts into `totals` (drawn, dispatched, dropped) and zeroes them.
    fn flush_into(&self, totals: [&AtomicU64; 3]) {
        for (total, n) in totals.into_iter().zip(self.take()) {
            if n != 0 {
                total.fetch_add(n, Ordering::Relaxed);
            }
        }
    }

    /// Adds the counts into the totals and zeroes them: at the list's close,
    /// on the thread that closes it, and when the list is dropped.
    pub(crate) fn flush(&self) {
        self.flush_into([&DRAWN, &DISPATCHED, &DROPPED]);
    }
}

impl Drop for ListDrawCounts {
    /// A list dropped with counts not yet flushed (never closed since its
    /// last draws) still has them in the totals.
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod promoted_tests {
    use super::{promoted_slot, shift_field};

    /// f16d4d5f: a list names most views past the title's slots (the staged region and
    /// the single slots); each such slot is a real one, not the null slot.
    #[test]
    fn a_promoted_view_binds_every_slot_a_list_may_name() {
        let (title, slots) = (606_782, 1_048_576);
        for word in [0, 1, title - 1, title, title + 1, 738_110, slots - 1] {
            assert_eq!(promoted_slot(Some(word), slots), Some(word), "word {word}");
        }
        for word in [None, Some(slots), Some(u32::MAX)] {
            assert_eq!(promoted_slot(word, slots), None, "word {word:?}");
        }
    }

    /// `USER_PROMOTED_SRV_SHIFTS`: a raw buffer `t<n>` reads its shift over four from
    /// bits `2n..2n + 2` (`promote::Lower::promoted_shift`).
    #[test]
    fn raw_buffer_shifts_pack_two_bits_a_field() {
        assert_eq!(shift_field(0, 0), 0);
        assert_eq!(shift_field(0, 4), 1);
        assert_eq!(shift_field(0, 12), 3);
        assert_eq!(shift_field(1, 8), 2 << 2);
        assert_eq!(shift_field(15, 12), 3 << 30);
        let packed = [4, 8, 0, 12].iter().enumerate().fold(0, |a, (n, &s)| a | shift_field(n as u8, s));
        // As the shader takes each field apart.
        for (n, want) in [4u32, 8, 0, 12].into_iter().enumerate() {
            let got = match n {
                0 => (packed & 3) << 2,
                1 => packed & 12,
                n => packed >> (2 * n - 2) & 12,
            };
            assert_eq!(got, want, "field {n}");
        }
    }
}

#[cfg(test)]
mod list_draw_counts_tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::ListDrawCounts;

    fn totals() -> [AtomicU64; 3] {
        [const { AtomicU64::new(0) }; 3]
    }

    fn read(t: &[AtomicU64; 3]) -> [u64; 3] {
        t.each_ref().map(|c| c.load(Ordering::Relaxed))
    }

    #[test]
    fn list_draws_reach_the_total_at_close() {
        let t = totals();
        let list = ListDrawCounts::new();
        for _ in 0..5 {
            list.drew();
        }
        for _ in 0..3 {
            list.dispatched();
        }
        list.dropped();
        list.dropped();
        // Nothing reaches the totals before the close.
        assert_eq!(read(&t), [0, 0, 0]);
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [5, 3, 2], "drawn, dispatched, dropped after the first close");
        // A second close with nothing new adds nothing; a reused list adds
        // only what it recorded since.
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [5, 3, 2], "a close with no new draws adds nothing");
        list.drew();
        list.flush_into(t.each_ref());
        assert_eq!(read(&t), [6, 3, 2], "only the draws since the last close are added");
    }

    #[test]
    fn lists_closed_on_many_threads_sum_to_every_draw() {
        const THREADS: u64 = 8;
        const DRAWS: u64 = 10_000;
        let t = totals();
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    let list = ListDrawCounts::new();
                    for i in 0..DRAWS {
                        list.drew();
                        if i % 10 == 0 {
                            list.dropped();
                        }
                    }
                    list.flush_into(t.each_ref());
                });
            }
        });
        assert_eq!(read(&t), [THREADS * DRAWS, 0, THREADS * DRAWS / 10]);
    }
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}

/// Draws and dispatches dropped since the last [`take_dropped`].
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Draws that recorded their vertex buffers or index buffer on the host
/// list, and draws that found both as recorded ([`State::input_buffers`]).
#[cfg(feature = "diagnostics")]
static INPUT_SETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The diagnostics report's line of [`INPUT_SETS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn input_report(frames: f64) {
    let n = |k: usize| INPUT_SETS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "vertex and index buffers per frame: draws that recorded them on their host list {:.0}, draws that found them as \
         recorded {:.0}",
        n(0),
        n(1)
    );
}
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Buffer views the pass looked at, and the host copies it refreshed.
pub(crate) static HEAP_PASS_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of [`HEAP_BUFFER_MICROS`], the microseconds finding the slots to look at
/// (the events since the last pass), making their views, finding the views'
/// copies, and refreshing the copies' memory.
pub(crate) static HEAP_PASS_PARTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// Of the views looked at, by what named them: the slot was written; a
/// release ended its view; the host copies of its memory changed; a pass
/// over every slot (a heap's first, or after more releases or changes than
/// their logs keep); in a diagnostics build, the sweep's share
/// (`SWEEP_PASSES`).
pub(crate) static HEAP_PASS_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// What the sweep's looks found that none of the events had named
/// ([`Picks::unheard`]): a view that had ended; a view whose memory has no
/// copy any more; a copy where there was none; another copy; another range
/// of the same copy. While these stay 0 the events name every slot whose
/// answer changes, and the sweep finds nothing.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SWEEP_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Passes in which the sweep comes round to every buffer view of the heap
/// once.
#[cfg(feature = "diagnostics")]
const SWEEP_PASSES: usize = 16;

/// What the pass over the buffer views shaders pick by index
/// ([`State::heap_buffers`]) keeps of a title slot from pass to pass.
struct Picked<T = crate::shadow::Shadow> {
    /// The host copy the slot's view reads and the range `[from, to)` it
    /// reads there; none while its memory has no copy.
    copy: Option<(std::sync::Arc<T>, u64, u64)>,
    /// The title memory whose host copies decide `copy`
    /// (`descriptor::host::buffer_copy_watched`).
    watch: (u64, u64),
    /// The view table's entry the slot's record names, if it names one.
    entry: Option<u32>,
}

impl<T> Picked<T> {
    /// Whether `self` and `other` say the same of a slot: the same copy (the
    /// same `Shadow`, by address, as [`Picks`]' spans key it) and range, the
    /// same watched memory and the same entry. Taking a slot that says the
    /// same and putting it back leaves [`Picks`] as it was.
    fn same(&self, other: &Picked<T>) -> bool {
        self.watch == other.watch
            && self.entry == other.entry
            && match (&self.copy, &other.copy) {
                (None, None) => true,
                (Some((a, a_from, a_to)), Some((b, b_from, b_to))) => {
                    std::sync::Arc::ptr_eq(a, b) && (a_from, a_to) == (b_from, b_to)
                }
                _ => false,
            }
    }
}

#[cfg(test)]
mod picked_same_tests {
    use super::Picked;

    fn picked(watch: (u64, u64), entry: Option<u32>) -> Picked {
        Picked { copy: None, watch, entry }
    }

    #[test]
    fn the_same_watch_and_entry_without_a_copy_say_the_same() {
        assert!(picked((0x1000, 0x2000), Some(7)).same(&picked((0x1000, 0x2000), Some(7))));
        assert!(picked((0x1000, 0x2000), None).same(&picked((0x1000, 0x2000), None)));
    }

    #[test]
    fn another_watch_or_entry_is_not_the_same() {
        let was = picked((0x1000, 0x2000), Some(7));
        assert!(!was.same(&picked((0x1000, 0x2400), Some(7))));
        assert!(!was.same(&picked((0x0800, 0x2000), Some(7))));
        assert!(!was.same(&picked((0x1000, 0x2000), Some(8))));
        assert!(!was.same(&picked((0x1000, 0x2000), None)));
    }
}

#[cfg(test)]
mod picks_tests {
    use std::sync::Arc;

    use super::{Picked, Picks, WATCH_BUCKET_SHIFT, WATCH_LARGE, joined, meets};

    /// What the heap pass does with a slot's look: kept as it was when it
    /// says the same, else taken and put again.
    fn update<T>(picks: &mut Picks<T>, slot: u32, now: Option<Picked<T>>) {
        if let Some(now) = &now
            && picks.slots.get(&slot).is_some_and(|was| was.same(now))
        {
            return;
        }
        picks.take(slot);
        if let Some(now) = now {
            picks.put(slot, now);
        }
    }

    fn published(picks: &mut Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut out: Vec<_> = picks.published_spans().iter().map(|(s, from, to)| (**s, *from, *to)).collect();
        out.sort_unstable();
        out
    }

    /// The spans as the pass once worked them out from every slot.
    fn from_slots(picks: &Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut by: std::collections::BTreeMap<u32, (u64, u64)> = Default::default();
        for picked in picks.slots.values() {
            if let Some((copy, from, to)) = &picked.copy {
                let at = by.entry(**copy).or_insert((*from, *to));
                *at = (at.0.min(*from), at.1.max(*to));
            }
        }
        by.into_iter().map(|(c, (f, t))| (c, f, t)).collect()
    }

    /// The slots as the pass once found them: every watched range tried.
    fn meeting_by_trying_all<T>(picks: &Picks<T>, changes: &[(u64, u64)]) -> Vec<u32> {
        let mut out: Vec<u32> = picks
            .by_watch
            .iter()
            .filter(|(watch, _)| meets(changes, **watch))
            .flat_map(|(_, at)| at.iter().copied())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    fn meeting<T>(picks: &mut Picks<T>, changes: &[(u64, u64)]) -> Vec<u32> {
        let mut out = Vec::new();
        picks.slots_meeting(changes, &mut out);
        out.sort_unstable();
        out.dedup();
        out
    }

    #[test]
    fn buckets_find_ranges_across_a_bucket_edge_and_keep_shared_ranges_until_their_last_slot() {
        let mut picks = Picks::<()>::default();
        let bucket = 1 << WATCH_BUCKET_SHIFT;
        let across = (bucket - 8, bucket + 8);
        for (slot, watch) in [(0, across), (1, across), (2, (0, WATCH_LARGE + 1)), (3, (bucket + 8, bucket + 16))] {
            update(&mut picks, slot, Some(Picked { copy: None, watch, entry: None }));
        }
        assert_eq!(meeting(&mut picks, &[(bucket - 3, bucket - 2), (bucket, bucket + 8)]), [0, 1, 2]);
        update(&mut picks, 0, None);
        assert_eq!(meeting(&mut picks, &[(bucket, bucket + 1)]), [1, 2]);
        update(&mut picks, 1, None);
        update(&mut picks, 2, None);
        assert!(meeting(&mut picks, &[(bucket - 3, bucket + 8)]).is_empty());
        assert!(picks.large_watches.is_empty());
        assert_eq!(picks.by_bucket.len(), 1);
        update(&mut picks, 3, None);
        assert!(picks.by_bucket.is_empty());
    }

    /// Every field of the kept state, in a form to compare.
    #[allow(clippy::type_complexity)]
    fn state(
        picks: &Picks<u32>,
    ) -> (Vec<(u32, Option<(u32, u64, u64)>, (u64, u64), Option<u32>)>, Vec<(u32, u32)>, Vec<((u64, u64), Vec<u32>)>, u32, Vec<(u32, u64, u64)>) {
        let mut slots: Vec<_> = picks
            .slots
            .iter()
            .map(|(&s, p)| (s, p.copy.as_ref().map(|(c, f, t)| (**c, *f, *t)), p.watch, p.entry))
            .collect();
        slots.sort_unstable();
        let by_entry = picks.by_entry.iter().copied().collect();
        let mut by_watch: Vec<_> = picks.by_watch.iter().map(|(w, s)| (*w, s.iter().copied().collect())).collect();
        by_watch.sort_unstable();
        let mut spans: Vec<_> = picks.spans.values().map(|s| (*s.shadow, s.min_from, s.max_to)).collect();
        spans.sort_unstable();
        (slots, by_entry, by_watch, picks.views, spans)
    }

    /// `Picks::update` leaves every map as taking the slot and putting its
    /// look back does, over random looks that change only the entry, only
    /// the range, the copy, the watch, or nothing, or end the slot's view.
    #[test]
    fn update_reaches_the_state_of_a_take_and_a_put() {
        let copies: Vec<Arc<u32>> = (0..12).map(Arc::new).collect();
        let mut rng: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            rng >> 33
        };
        let mut fast = Picks::<u32>::default();
        let mut slow = Picks::<u32>::default();
        let clone_of = |p: &Picked<u32>, entry: Option<u32>, grow: u64| Picked {
            copy: p.copy.as_ref().map(|(c, f, t)| (c.clone(), *f, *t + grow)),
            watch: p.watch,
            entry,
        };
        for _ in 0..20_000 {
            let slot = (next() % 64) as u32;
            let was = slow.slots.get(&slot);
            let now = match (was, next() % 6) {
                (_, 0) => None,
                (Some(p), 1..=3) => Some(clone_of(p, (next() % 20 != 0).then(|| (next() % 20) as u32), 0)),
                (Some(p), 4) => Some(clone_of(p, p.entry, 64)),
                _ => {
                    let c = (next() % 12) as usize;
                    let from = (next() % 4) * 64;
                    Some(Picked {
                        copy: (next() % 5 != 0).then(|| (copies[c].clone(), from, from + 64 + (next() % 3) * 64)),
                        watch: ((next() % 6) * 4096, (next() % 6) * 4096 + 8192),
                        entry: (next() % 4 != 0).then(|| (next() % 20) as u32),
                    })
                }
            };
            let again = now.as_ref().map(|p| clone_of(p, p.entry, 0));
            // The pass's own order: nothing when the look says the same.
            let same = now.as_ref().zip(slow.slots.get(&slot)).is_some_and(|(n, w)| w.same(n));
            if !same {
                slow.take(slot);
                if let Some(now) = now {
                    slow.put(slot, now);
                }
            }
            fast.update(slot, again);
            assert_eq!(state(&fast), state(&slow));
        }
    }

    #[test]
    fn buckets_find_the_slots_trying_every_range_finds() {
        let mut picks = Picks::<()>::default();
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 33
        };
        // Ranges from a few bytes to past the large limit, over some 64 MiB.
        let range = |next: &mut dyn FnMut() -> u64| {
            let start = next() % (64 << 20);
            let len = match next() % 4 {
                0 => next() % 256 + 1,
                1 => next() % (1 << 20) + 1,
                2 => next() % WATCH_LARGE + 1,
                _ => WATCH_LARGE + next() % (8 << 20),
            };
            (start, start + len)
        };
        for round in 0..3_000 {
            let slot = (next() % 512) as u32;
            let now = (next() % 6 != 0).then(|| Picked { copy: None, watch: range(&mut next), entry: None });
            update(&mut picks, slot, now);
            if round % 10 == 0 {
                let changes = joined((0..next() % 5 + 1).map(|_| range(&mut next)).collect());
                assert_eq!(meeting(&mut picks, &changes), meeting_by_trying_all(&picks, &changes));
            }
        }
    }

    /// A frame of the heap pass at the counts of a play log (about 80,000
    /// buffer views over 6,100 host copies, 300-1,300 views changed a
    /// frame): the bookkeeping the pass keeps in [`Picks`], timed. Run with
    /// `cargo test --release -p larp-gpu picks_frame_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn picks_frame_cost() {
        let mut picks = Picks::<u32>::default();
        let mut state: u64 = 0x1234_5678_9abc_def1;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 33
        };
        let copies: Vec<Arc<u32>> = (0..6_100).map(Arc::new).collect();
        let slot_picked = |next: &mut dyn FnMut() -> u64| {
            let c = (next() % 6_100) as usize;
            let from = (next() % 64) * 256;
            let len = (next() % 64 + 1) * 256;
            Picked { copy: Some((copies[c].clone(), from, from + len)), watch: ((c as u64) << 20, ((c as u64) << 20) + 65_536), entry: Some((next() % 4_000) as u32) }
        };
        for slot in 0..80_000u32 {
            let now = slot_picked(&mut next);
            picks.put(slot, now);
        }
        let _ = picks.published_spans();
        for changed in [300usize, 470, 1_300] {
            let t = std::time::Instant::now();
            let (frames, mut dirty) = (200, 0);
            let mut published = 0usize;
            for _ in 0..frames {
                for _ in 0..changed {
                    let slot = (next() % 80_000) as u32;
                    picks.take(slot);
                    let now = slot_picked(&mut next);
                    picks.put(slot, now);
                }
                dirty += usize::from(picks.spans_dirty);
                published += picks.published_spans().len();
            }
            let per = t.elapsed().as_secs_f64() * 1e3 / frames as f64;
            println!("{changed} views changed a frame: {per:.3} ms a frame in Picks, spans republished in {dirty} of {frames} frames ({published})");
        }
    }

    #[test]
    fn published_spans_are_made_again_only_when_a_copy_or_a_span_end_changes() {
        let mut picks = Picks::<u32>::default();
        let (a, b) = (Arc::new(1u32), Arc::new(2u32));
        update(&mut picks, 0, Some(Picked { copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        update(&mut picks, 1, Some(Picked { copy: Some((a.clone(), 200, 400)), watch: (200, 400), entry: Some(11) }));
        update(&mut picks, 2, Some(Picked { copy: Some((b.clone(), 0, 64)), watch: (0, 64), entry: None }));
        let first = picks.published_spans();
        assert_eq!(published(&mut picks), [(1, 100, 500), (2, 0, 64)]);
        // The same again, and a slot with nothing: kept.
        update(&mut picks, 0, Some(Picked { copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        update(&mut picks, 99, None);
        assert!(Arc::ptr_eq(&first, &picks.published_spans()));
        // A view inside the span: kept.
        update(&mut picks, 1, Some(Picked { copy: Some((a.clone(), 250, 350)), watch: (250, 350), entry: Some(11) }));
        assert!(Arc::ptr_eq(&first, &picks.published_spans()));
        // A view past its ends: made again.
        update(&mut picks, 1, Some(Picked { copy: Some((a.clone(), 50, 600)), watch: (50, 600), entry: Some(11) }));
        assert!(!Arc::ptr_eq(&first, &picks.published_spans()));
        assert_eq!(published(&mut picks), [(1, 50, 600), (2, 0, 64)]);
        update(&mut picks, 1, None);
        assert_eq!(published(&mut picks), [(1, 100, 500), (2, 0, 64)]);
        update(&mut picks, 2, None);
        assert_eq!(published(&mut picks), [(1, 100, 500)]);
        assert_eq!(picks.views, 1);
        update(&mut picks, 0, None);
        assert!(published(&mut picks).is_empty());
        assert_eq!(picks.views, 0);
        assert!(picks.by_entry.is_empty() && picks.by_watch.is_empty());
        assert!(picks.by_bucket.is_empty() && picks.large_watches.is_empty());
    }

    #[test]
    fn published_spans_match_the_spans_worked_out_from_every_slot() {
        let mut picks = Picks::<u32>::default();
        let copies: Vec<Arc<u32>> = (0..8u32).map(Arc::new).collect();
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 32
        };
        for _ in 0..2_000 {
            let slot = (next() % 64) as u32;
            let now = match next() % 5 {
                0 => None,
                1 => Some(Picked { copy: None, watch: (0x1000, 0x2000), entry: Some(slot % 16) }),
                _ => {
                    let copy = copies[(next() % copies.len() as u64) as usize].clone();
                    let from = (next() % 16) * 64;
                    let to = from + ((next() % 16) + 1) * 64;
                    Some(Picked { copy: Some((copy, from, to)), watch: (from, to), entry: (next() % 2 == 0).then_some(slot % 16) })
                }
            };
            update(&mut picks, slot, now);
            assert_eq!(published(&mut picks), from_slots(&picks));
        }
    }
}

/// The pass's slots of one host heap, with what names the ones to look at
/// again: a release by the entry of the view it ends, a change of host
/// copies by the memory it is told for. (Generic over the copy only for the
/// tests, which have no host copies to make.)
struct Picks<T = crate::shadow::Shadow> {
    passes: u64,
    /// The counts of copy changes (`descriptor::stage::seq`) and of ended
    /// views (`descriptor::ended_count`) the last pass began at.
    seq: u64,
    ended: u64,
    /// Where the sweep's next share begins.
    #[cfg(feature = "diagnostics")]
    cursor: u32,
    slots: crate::host::FastMap<u32, Picked<T>>,
    /// (entry, slot) of the slots whose record names a table entry.
    by_entry: std::collections::BTreeSet<(u32, u32)>,
    /// The slots of each watched range.
    by_watch: crate::host::FastMap<(u64, u64), std::collections::BTreeSet<u32>>,
    /// The watched ranges of `by_watch` of up to [`WATCH_LARGE`] bytes, by
    /// each [`WATCH_BUCKET_SHIFT`]-sized bucket of title memory they meet:
    /// a pass finds the slots a change of copies names by the buckets the
    /// change meets ([`Picks::slots_meeting`]), where it once tried every
    /// watched range against the changes (tens of thousands of them at
    /// every pass with a change). skuza-oss/vodka efcd2ae.
    by_bucket: std::collections::BTreeMap<u64, crate::host::FastSet<(u64, u64)>>,
    /// The watched ranges too large to put in buckets: tried one by one.
    large_watches: crate::host::FastSet<(u64, u64)>,
    /// Scratch for [`Picks::slots_meeting`]: each watched range once when
    /// several buckets or changes meet it.
    seen_watches: crate::host::FastSet<(u64, u64)>,
    /// Per host copy that slots' views read (by the copy's address): what
    /// they read of it ([`Span`]). Kept as slots are taken and put: a pass
    /// refreshes each copy over the span its views cover, and working the
    /// spans out from every slot at every pass was most of the pass (some
    /// 80,000 slots for 6,400 copies, each hashed into a map made anew).
    spans: crate::host::FastMap<usize, Span<T>>,
    /// The slots whose view reads a copy.
    views: u32,
    /// Every copy of `spans` with the span its views cover, as the pass
    /// hands them on ([`Picks::published_spans`]): made again only when a
    /// copy comes or goes or a span's ends move (`spans_dirty`), not at
    /// every pass (which cloned some 6,000 copies' `Arc`s and read two
    /// ordered maps for each). skuza-oss/vodka bc78273.
    published: std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>,
    spans_dirty: bool,
}

impl<T> Default for Picks<T> {
    fn default() -> Self {
        Self {
            passes: 0,
            seq: 0,
            ended: 0,
            #[cfg(feature = "diagnostics")]
            cursor: 0,
            slots: Default::default(),
            by_entry: Default::default(),
            by_watch: Default::default(),
            by_bucket: Default::default(),
            large_watches: Default::default(),
            seen_watches: Default::default(),
            spans: Default::default(),
            views: 0,
            published: std::sync::Arc::from([]),
            spans_dirty: false,
        }
    }
}

/// The views of [`Picks`]' slots that read one host copy: where they begin
/// and end in title memory, each with the number of views there. The span
/// they cover is from the lowest beginning to the highest end, kept as
/// `min_from` and `max_to`.
struct Span<T = crate::shadow::Shadow> {
    shadow: std::sync::Arc<T>,
    from: std::collections::BTreeMap<u64, u32>,
    to: std::collections::BTreeMap<u64, u32>,
    min_from: u64,
    max_to: u64,
}

/// The size of a bucket of [`Picks::by_bucket`] (1 MiB), as a shift.
const WATCH_BUCKET_SHIFT: u32 = 20;
/// Watched ranges larger than this (4 MiB) are not put in buckets.
const WATCH_LARGE: u64 = 4 << WATCH_BUCKET_SHIFT;

impl<T> Picks<T> {
    /// Puts a watched range that has just got its first slot in its buckets.
    fn index_watch(&mut self, watch: (u64, u64)) {
        let (start, end) = watch;
        if end <= start {
            return;
        }
        if end - start > WATCH_LARGE {
            self.large_watches.insert(watch);
        } else {
            for bucket in (start >> WATCH_BUCKET_SHIFT)..=((end - 1) >> WATCH_BUCKET_SHIFT) {
                self.by_bucket.entry(bucket).or_default().insert(watch);
            }
        }
    }

    /// Takes a watched range that has lost its last slot out of its buckets.
    fn unindex_watch(&mut self, watch: (u64, u64)) {
        let (start, end) = watch;
        if end <= start {
            return;
        }
        if end - start > WATCH_LARGE {
            self.large_watches.remove(&watch);
        } else {
            for bucket in (start >> WATCH_BUCKET_SHIFT)..=((end - 1) >> WATCH_BUCKET_SHIFT) {
                if let std::collections::btree_map::Entry::Occupied(mut at) = self.by_bucket.entry(bucket) {
                    at.get_mut().remove(&watch);
                    if at.get().is_empty() {
                        at.remove();
                    }
                }
            }
        }
    }

    /// Adds to `out` the slots whose watched range meets one of `changes`
    /// (in order and apart, as [`joined`] makes them): the same slots as
    /// trying every range of `by_watch` with [`meets`], some more than once
    /// (the pass sorts and dedups them).
    fn slots_meeting(&mut self, changes: &[(u64, u64)], out: &mut Vec<u32>) {
        for &watch in &self.large_watches {
            if meets(changes, watch) {
                out.extend(self.by_watch[&watch].iter().copied());
            }
        }
        // One change within one bucket (the common case): that bucket alone.
        if let &[(start, end)] = changes
            && start < end
            && start >> WATCH_BUCKET_SHIFT == (end - 1) >> WATCH_BUCKET_SHIFT
        {
            if let Some(watches) = self.by_bucket.get(&(start >> WATCH_BUCKET_SHIFT)) {
                for &watch in watches {
                    if watch.0 < end && watch.1 > start {
                        out.extend(self.by_watch[&watch].iter().copied());
                    }
                }
            }
            return;
        }
        self.seen_watches.clear();
        for &(start, end) in changes {
            if end <= start {
                continue;
            }
            let first = start >> WATCH_BUCKET_SHIFT;
            let last = (end - 1) >> WATCH_BUCKET_SHIFT;
            for (_, watches) in self.by_bucket.range(first..=last) {
                for &watch in watches {
                    if watch.0 < end && watch.1 > start && self.seen_watches.insert(watch) {
                        out.extend(self.by_watch[&watch].iter().copied());
                    }
                }
            }
        }
    }

    /// What the pass does with a slot's look `now`, the slot's kept look
    /// `was` being there or not: the same state as taking the slot and
    /// putting `now` back, reached by changing only what differs when `now`
    /// reads the same copy range of the same watched memory and names
    /// another entry of the view table (a view the title wrote again over
    /// the same buffer: the common change). That is two ordered-set updates
    /// where a take and a put do some twelve map operations (the pass's
    /// "picks taken and put", 0.4-0.6 ms a frame at 370 views).
    /// `LARP_PICKS_RETARGET=0` always takes and puts.
    fn update(&mut self, slot: u32, now: Option<Picked<T>>) {
        if let Some(now) = &now
            && retarget_on()
            && let Some(was) = self.slots.get_mut(&slot)
        {
            if was.same(now) {
                return;
            }
            let copy_same = match (&was.copy, &now.copy) {
                (None, None) => true,
                (Some((a, af, at)), Some((b, bf, bt))) => std::sync::Arc::ptr_eq(a, b) && (af, at) == (bf, bt),
                _ => false,
            };
            if copy_same && was.watch == now.watch {
                if let Some(entry) = was.entry {
                    self.by_entry.remove(&(entry, slot));
                }
                if let Some(entry) = now.entry {
                    self.by_entry.insert((entry, slot));
                }
                was.entry = now.entry;
                return;
            }
        }
        self.take(slot);
        if let Some(now) = now {
            self.put(slot, now);
        }
    }

    fn take(&mut self, slot: u32) -> Option<Picked<T>> {
        let was = self.slots.remove(&slot)?;
        if let Some(entry) = was.entry {
            self.by_entry.remove(&(entry, slot));
        }
        if let Some((shadow, from, to)) = &was.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            if let Some(span) = self.spans.get_mut(&key) {
                let mut ends_gone = [false; 2];
                for ((ends, at), gone) in [(&mut span.from, from), (&mut span.to, to)].into_iter().zip(&mut ends_gone) {
                    if let Some(n) = ends.get_mut(at) {
                        *n -= 1;
                        if *n == 0 {
                            ends.remove(at);
                            *gone = true;
                        }
                    }
                }
                if span.from.is_empty() || span.to.is_empty() {
                    self.spans.remove(&key);
                    self.spans_dirty = true;
                } else {
                    // The span's ends move when the last view at one goes.
                    if ends_gone[0] && *from == span.min_from {
                        span.min_from = *span.from.keys().next().unwrap_or(from);
                        self.spans_dirty = true;
                    }
                    if ends_gone[1] && *to == span.max_to {
                        span.max_to = *span.to.keys().next_back().unwrap_or(to);
                        self.spans_dirty = true;
                    }
                }
                self.views -= 1;
            }
        }
        if let Some(at) = self.by_watch.get_mut(&was.watch) {
            at.remove(&slot);
            if at.is_empty() {
                self.by_watch.remove(&was.watch);
                self.unindex_watch(was.watch);
            }
        }
        Some(was)
    }

    fn put(&mut self, slot: u32, picked: Picked<T>) {
        if let Some(entry) = picked.entry {
            self.by_entry.insert((entry, slot));
        }
        if let Some((shadow, from, to)) = &picked.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            match self.spans.get_mut(&key) {
                Some(span) => {
                    *span.from.entry(*from).or_default() += 1;
                    *span.to.entry(*to).or_default() += 1;
                    if *from < span.min_from {
                        span.min_from = *from;
                        self.spans_dirty = true;
                    }
                    if *to > span.max_to {
                        span.max_to = *to;
                        self.spans_dirty = true;
                    }
                }
                None => {
                    self.spans.insert(
                        key,
                        Span {
                            shadow: shadow.clone(),
                            from: [(*from, 1)].into(),
                            to: [(*to, 1)].into(),
                            min_from: *from,
                            max_to: *to,
                        },
                    );
                    self.spans_dirty = true;
                }
            }
            self.views += 1;
        }
        let at = self.by_watch.entry(picked.watch).or_default();
        let first = at.is_empty();
        at.insert(slot);
        if first {
            self.index_watch(picked.watch);
        }
        self.slots.insert(slot, picked);
    }

    /// Every copy that slots' views read with the span they cover
    /// (`[min_from, max_to)`): the list of the last call while no copy came
    /// or went and no span's ends moved since.
    fn published_spans(&mut self) -> std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]> {
        if self.spans_dirty {
            self.published = self.spans.values().map(|s| (s.shadow.clone(), s.min_from, s.max_to)).collect();
            self.spans_dirty = false;
        }
        self.published.clone()
    }

    /// What a look at a slot no event named found changed, as an index of
    /// [`HEAP_SWEEP_FOUND`]: `before` and `now` what was kept of the slot
    /// and what is, `alive` whether its record names a view now.
    #[cfg(feature = "diagnostics")]
    fn unheard(before: Option<&Picked<T>>, alive: bool, now: Option<&Picked<T>>) -> Option<usize> {
        let had = before.and_then(|p| p.copy.as_ref());
        let has = now.and_then(|p| p.copy.as_ref());
        match (had, has) {
            (_, None) if before.is_some() && !alive => Some(0),
            (Some(_), None) => Some(1),
            (None, Some(_)) => Some(2),
            (Some(a), Some(b)) if !std::sync::Arc::ptr_eq(&a.0, &b.0) => Some(3),
            (Some(a), Some(b)) if (a.1, a.2) != (b.1, b.2) => Some(4),
            _ => None,
        }
    }
}

/// Whether [`Picks::update`] changes only what differs (`LARP_PICKS_RETARGET`,
/// on; `=0` takes and puts every changed slot).
fn retarget_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PICKS_RETARGET").map_or(true, |v| v.trim() != "0"))
}

/// `ranges` in order, those that meet joined.
fn joined(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// A host copy and the title range `[from, to)` a heap pass's picked views
/// cover in it.
type HeapSpan = (std::sync::Arc<crate::shadow::Shadow>, u64, u64);

/// `LARP_HEAP_PASS_LOCK` (on; `=0` off): the heap pass's frame counts as done
/// only once the pass has recorded its refreshes ([`HeapPassGate`]).
fn heap_pass_lock() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_HEAP_PASS_LOCK").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "heap pass: a frame's pass counts as done once its refreshes are recorded; lists of that frame recorded \
             meanwhile wait for it (LARP_HEAP_PASS_LOCK=0: done at its start, those lists skip it)"
        );
        on
    })
}

/// `LARP_HEAP_PASS_SIBLINGS` (on; `=0` off): with [`heap_pass_lock`] on, a list of
/// the frame whose heap pass runs on another thread goes on at once instead
/// of waiting for it (larpcity/larp #5664, 7605b88d), and a pass that finds a
/// newer frame's pass already finished when it has the picks does not run
/// (`HeapPassRun::overtaken`). The b37 gate (12-11) measured about 10 lists a
/// frame waiting, 14 ms of thread time in all, and a camera cut's pass takes
/// 55-120 ms. The risk is what #5504 guarded: a sibling list may run before
/// the winner's refreshes are written (a frame-old buffer, flicker or a stale
/// object). On by default since 2026-12-12: the new-game opening cutscene's
/// cuts drew clean with it (run sib1), the waits were gone (7.4 lists and
/// 12.5 ms of thread time a frame), frame time unchanged on an RTX 5080 (a
/// card-bound PC); kept on for CPU-bound ones. Nothing with
/// `LARP_HEAP_PASS_LOCK=0`, whose lists never wait.
fn heap_pass_siblings() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_HEAP_PASS_SIBLINGS").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            lock = heap_pass_lock(),
            "heap pass: lists of the frame whose pass runs go on without waiting for it; an overtaken pass \
             does not run (LARP_HEAP_PASS_SIBLINGS=0: they wait, every pass runs)"
        );
        on
    })
}

/// Lists that waited for their frame's heap pass to finish, and the
/// microseconds they waited ([`HeapPassGate`]).
static HEAP_PASS_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Of [`HEAP_PASS_WAITS`] since the last call, per frame over `frames`:
/// [lists that waited, ms they waited].
pub(crate) fn take_heap_pass_waits(frames: f64) -> [f64; 2] {
    let n = HEAP_PASS_WAITS[0].swap(0, Ordering::Relaxed) as f64;
    let us = HEAP_PASS_WAITS[1].swap(0, Ordering::Relaxed) as f64;
    [n / frames, us / 1e3 / frames]
}

/// The heap pass's once-a-frame gate (larp #5504): a frame is done when
/// its pass has recorded its refreshes, not when the pass starts.
///
/// - Done already: nothing to do (one atomic load, no lock: the common path).
/// - The first list of a frame runs the pass; its [`HeapPassRun`] publishes
///   the frame done when dropped, on every way out of the pass.
/// - A list of the same frame that comes while the pass runs waits for it;
///   with `siblings` ([`heap_pass_siblings`]) it goes on at once.
/// - The pass of a newer frame does not wait for an older one still running
///   (a camera cut's long pass): that one's own busy path stands, as before.
///   A list of an older frame than one already started does nothing.
struct HeapPassGate {
    /// The newest frame whose pass has finished, plus one (0: none).
    done: AtomicU64,
    /// The newest frame whose pass has started, plus one (0: none).
    started: AtomicU64,
    /// The newest frame whose pass recorded its refreshes, plus one (0:
    /// none): `done` also counts a pass that left early (the busy path, no
    /// views), which did not do the work ([`HeapPassRun::finish`]).
    completed: AtomicU64,
    lock: std::sync::Mutex<()>,
    finished: std::sync::Condvar,
}

impl HeapPassGate {
    const fn new() -> Self {
        Self {
            done: AtomicU64::new(0),
            started: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            lock: std::sync::Mutex::new(()),
            finished: std::sync::Condvar::new(),
        }
    }

    /// For a list of `frame`: the pass to run, or `None` when there is none
    /// to run (done, or waited for until done; with `siblings`, started on
    /// another thread is enough).
    fn begin(&self, frame: u64, siblings: bool) -> Option<HeapPassRun<'_>> {
        let stamp = frame.saturating_add(1);
        if self.done.load(Ordering::Acquire) >= stamp {
            return None;
        }
        // (with `siblings`, one load for the lists after the frame's first,
        // as larpcity/larp #5664's fast path)
        if siblings && self.started.load(Ordering::Acquire) >= stamp {
            return None;
        }
        let before = self.started.fetch_max(stamp, Ordering::AcqRel);
        if before < stamp {
            return Some(HeapPassRun { gate: self, stamp });
        }
        if before == stamp && !siblings {
            // This frame's pass runs on another thread: its refreshes are not
            // recorded yet.
            let waited = std::time::Instant::now();
            let mut guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            while self.done.load(Ordering::Acquire) < stamp {
                guard = self.finished.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            drop(guard);
            HEAP_PASS_WAITS[0].fetch_add(1, Ordering::Relaxed);
            HEAP_PASS_WAITS[1].fetch_add(waited.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        None
    }
}

/// What a heap pass handed to the helper works on (`LARP_HEAP_PASS_HELPER`,
/// `crate::heappasshelp`): the list it asks its refreshes of, the title's
/// heap and its host heap.
struct HandedPass(*const HostList, *const crate::descriptor::Heap, *const crate::descriptor::host::HostHeap);

// SAFETY: the three are shared between threads already (a list's deferred
// work is behind its lock, the heap and its host heap are what the passes
// ahead read from their own thread); who hands them over keeps them alive
// ([`HandedPass::run`]).
unsafe impl Send for HandedPass {}

impl HandedPass {
    /// Runs the pass.
    ///
    /// # Safety
    /// The list, the heap and the host heap are alive and where they were
    /// until this returns.
    unsafe fn run(self, gpu: u64, frame: u64, pass: Option<HeapPassRun<'static>>) {
        // SAFETY: the caller's.
        let (list, heap, host) = unsafe { (&*self.0, &*self.1, &*self.2) };
        State::heap_pass_run(list, heap, host, gpu, frame, pass);
    }
}

/// A heap pass under way ([`HeapPassGate::begin`]): its frame is published
/// done when this is dropped.
struct HeapPassRun<'a> {
    gate: &'a HeapPassGate,
    stamp: u64,
}

impl HeapPassRun<'_> {
    /// Whether the pass of a frame as new as this one's or newer has
    /// recorded its refreshes meanwhile: this pass, of an older frame, came
    /// to the picks after it (larpcity/larp #5664's `completed`).
    fn overtaken(&self) -> bool {
        self.gate.completed.load(Ordering::Acquire) >= self.stamp
    }

    /// The pass recorded its refreshes: published completed, then done
    /// (the drop).
    fn finish(self) {
        self.gate.completed.fetch_max(self.stamp, Ordering::AcqRel);
    }
}

impl Drop for HeapPassRun<'_> {
    fn drop(&mut self) {
        self.gate.done.fetch_max(self.stamp, Ordering::AcqRel);
        // (under the lock: a waiter checks `done` and waits under it, so the
        // wake cannot fall between the two)
        let _guard = self.gate.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.gate.finished.notify_all();
    }
}

#[cfg(test)]
mod heap_pass_gate_tests {
    use super::{HeapPassGate, Ordering};

    /// larp #5504: the frame is done only when its pass has finished.
    #[test]
    fn done_is_published_when_the_pass_ends() {
        let gate = HeapPassGate::new();
        let pass = gate.begin(0, false).expect("the frame's first list runs the pass");
        assert_eq!(gate.done.load(Ordering::Acquire), 0, "done before the pass ran");
        drop(pass);
        assert_eq!(gate.done.load(Ordering::Acquire), 1);
        assert!(gate.begin(0, false).is_none());
    }

    #[test]
    fn duplicate_and_older_frames_do_not_run_again() {
        let gate = HeapPassGate::new();
        let ran: Vec<bool> = [0u64, 0, 11, 10, 11, 12].iter().map(|&f| gate.begin(f, false).is_some()).collect();
        assert_eq!(ran, [true, false, true, false, false, true]);
        assert_eq!(gate.done.load(Ordering::Acquire), 13);
        // Saturation: the last two frames share a stamp.
        assert!(gate.begin(u64::MAX - 1, false).is_some());
        assert!(gate.begin(u64::MAX, false).is_none());
    }

    /// A list of the same frame waits for the running pass; one of a newer
    /// frame does not wait for an older pass still running.
    #[test]
    fn same_frame_waits_newer_frame_does_not() {
        let gate = HeapPassGate::new();
        let pass = gate.begin(5, false).expect("runs");
        std::thread::scope(|s| {
            let waiter = s.spawn(|| assert!(gate.begin(5, false).is_none()));
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!waiter.is_finished(), "the same frame's list went on before its pass ended");
            // A newer frame's pass starts at once beside the older one.
            let newer = gate.begin(6, false).expect("a newer frame's pass does not wait");
            assert!(!waiter.is_finished());
            // (the newer frame's end covers the older frame too, and lets the waiter go)
            drop(newer);
            waiter.join().unwrap();
            drop(pass);
        });
        assert_eq!(gate.done.load(Ordering::Acquire), 7);
    }

    /// `LARP_HEAP_PASS_SIBLINGS` on, the burst test of larpcity/larp #5664
    /// (7605b88d), GPL-3.0, on our gate: of eight lists of one frame that
    /// come at once, one runs the pass and the seven others go on while it
    /// still runs (were one waiting, the winner's loop would never end).
    #[test]
    fn siblings_eight_thread_burst_runs_one_and_none_wait() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        const THREADS: usize = 8;
        let gate = HeapPassGate::new();
        let start = Barrier::new(THREADS);
        let winners = AtomicUsize::new(0);
        let skipped = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    start.wait();
                    if let Some(pass) = gate.begin(42, true) {
                        winners.fetch_add(1, Ordering::Relaxed);
                        while skipped.load(Ordering::Acquire) < THREADS - 1 {
                            std::thread::yield_now();
                        }
                        assert_eq!(gate.started.load(Ordering::Acquire), 43);
                        assert_eq!(gate.done.load(Ordering::Acquire), 0);
                        assert_eq!(gate.completed.load(Ordering::Acquire), 0);
                        pass.finish();
                    } else {
                        skipped.fetch_add(1, Ordering::Release);
                    }
                });
            }
        });
        assert_eq!(winners.load(Ordering::Relaxed), 1);
        assert_eq!(skipped.load(Ordering::Relaxed), THREADS - 1);
        assert_eq!(gate.done.load(Ordering::Acquire), 43);
        assert_eq!(gate.completed.load(Ordering::Acquire), 43);
    }

    /// With siblings, a frame still runs its pass once and an older frame
    /// than one started still does nothing (the monotonic gate stands).
    #[test]
    fn siblings_duplicate_and_older_frames_do_not_run_again() {
        let gate = HeapPassGate::new();
        let ran: Vec<bool> = [0u64, 0, 11, 10, 11, 12].iter().map(|&f| gate.begin(f, true).is_some()).collect();
        assert_eq!(ran, [true, false, true, false, false, true]);
        assert_eq!(gate.done.load(Ordering::Acquire), 13);
        // While frame 20's pass runs, frame 21's starts beside it; frame 20's
        // lists go on, and a late one of frame 19 does nothing.
        let pass20 = gate.begin(20, true).expect("runs");
        let pass21 = gate.begin(21, true).expect("a newer frame's pass does not wait");
        assert!(gate.begin(20, true).is_none());
        assert!(gate.begin(19, true).is_none());
        drop(pass21);
        drop(pass20);
        assert_eq!(gate.done.load(Ordering::Acquire), 22);
    }

    /// larpcity/larp #5664's `completed`: an older frame's pass that comes to
    /// the picks after a newer frame's pass recorded its refreshes is
    /// overtaken; one whose newer pass left early (busy path) is not. Neither
    /// stamp goes back.
    #[test]
    fn overtaken_only_by_a_newer_pass_that_finished() {
        let gate = HeapPassGate::new();
        let pass10 = gate.begin(10, true).expect("runs");
        let pass11 = gate.begin(11, true).expect("runs");
        drop(pass11);
        assert!(!pass10.overtaken(), "a pass that left early did no work");
        let pass12 = gate.begin(12, true).expect("runs");
        assert!(!pass10.overtaken());
        pass12.finish();
        assert!(pass10.overtaken());
        drop(pass10);
        assert_eq!(gate.done.load(Ordering::Acquire), 13);
        assert_eq!(gate.completed.load(Ordering::Acquire), 13);
        // A pass is not overtaken by an older one's finish.
        let pass30 = gate.begin(30, true).expect("runs");
        let pass31 = gate.begin(31, true).expect("runs");
        pass30.finish();
        assert!(!pass31.overtaken());
        pass31.finish();
        assert_eq!(gate.completed.load(Ordering::Acquire), 32);
    }

    fn nothing() {}

    /// `LARP_HEAP_PASS_HELPER`: over 20 frames of eight lists that come at
    /// once, the pass runs once a frame, on the helper or (helper busy) on
    /// the winner's thread; the winner's list does not close, and no
    /// submission begins, before the pass recorded its refreshes.
    #[test]
    fn helper_one_pass_a_frame_recorded_before_the_close_and_the_submission() {
        use std::sync::atomic::{AtomicU64, AtomicUsize};
        use std::sync::{Arc, Barrier};

        const THREADS: usize = 8;
        static GATE: HeapPassGate = HeapPassGate::new();
        let helper = crate::heappasshelp::Helper::new();
        let ran = Arc::new(AtomicUsize::new(0));
        let recorded = Arc::new(AtomicU64::new(0));
        let winners = AtomicUsize::new(0);
        for frame in 0..20u64 {
            let start = Barrier::new(THREADS);
            std::thread::scope(|s| {
                for i in 0..THREADS {
                    let (helper, ran, recorded, start, winners) = (&helper, &ran, &recorded, &start, &winners);
                    s.spawn(move || {
                        let list = frame as usize * THREADS + i + 1;
                        start.wait();
                        if let Some(pass) = GATE.begin(frame, true) {
                            winners.fetch_add(1, Ordering::Relaxed);
                            let (ran, recorded) = (ran.clone(), recorded.clone());
                            let job = move || {
                                std::thread::sleep(std::time::Duration::from_millis(2));
                                ran.fetch_add(1, Ordering::Relaxed);
                                recorded.fetch_max(frame + 1, Ordering::AcqRel);
                                pass.finish();
                            };
                            if let Err(job) = helper.hand(list, job, nothing) {
                                job();
                            }
                        }
                        // The list's close.
                        helper.wait_list(list);
                    });
                }
            });
            // The frame's submission.
            helper.wait_all();
            assert_eq!(recorded.load(Ordering::Acquire), frame + 1, "a submission went before the pass recorded");
            assert_eq!(GATE.completed.load(Ordering::Acquire), frame + 1);
            assert_eq!(GATE.done.load(Ordering::Acquire), frame + 1);
        }
        assert_eq!(winners.load(Ordering::Relaxed), 20);
        assert_eq!(ran.load(Ordering::Relaxed), 20, "a frame's pass ran twice or not at all");
    }

    /// `LARP_HEAP_PASS_HELPER`: a slow pass on the helper (100 ms and more)
    /// holds neither the thread that handed it over nor the frame's other
    /// lists: it ends only once they are all through (were one held, the
    /// test would never end). The winner's list waits at its close.
    #[test]
    fn helper_a_slow_pass_holds_no_recording_thread() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};

        static GATE: HeapPassGate = HeapPassGate::new();
        let helper = crate::heappasshelp::Helper::new();
        let release = Arc::new(AtomicBool::new(false));
        let r = release.clone();
        let pass = GATE.begin(3, true).expect("the frame's first list has the pass");
        let handed = helper.hand(
            1,
            move || {
                while !r.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(100));
                pass.finish();
            },
            nothing,
        );
        assert!(handed.is_ok());
        std::thread::scope(|s| {
            for list in 2..9usize {
                let helper = &helper;
                s.spawn(move || {
                    assert!(GATE.begin(3, true).is_none());
                    // (its own close: no pass of its own to wait for)
                    helper.wait_list(list);
                });
            }
        });
        // The winner and the seven others went on; the pass has not ended.
        assert_eq!(GATE.completed.load(Ordering::Acquire), 0);
        assert_eq!(GATE.done.load(Ordering::Acquire), 0);
        let released = Instant::now();
        release.store(true, Ordering::Release);
        helper.wait_list(1);
        assert!(released.elapsed() >= Duration::from_millis(100), "the list closed before its pass ended");
        assert_eq!(GATE.completed.load(Ordering::Acquire), 4);
        assert_eq!(GATE.done.load(Ordering::Acquire), 4);
    }

    /// `LARP_HEAP_PASS_HELPER`: the overtaken rule goes with the pass. An
    /// older frame's pass that reaches the helper after a newer frame's
    /// pass recorded its refreshes does not run, and its gate is still
    /// published.
    #[test]
    fn helper_an_overtaken_pass_does_not_run() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        static GATE: HeapPassGate = HeapPassGate::new();
        let helper = crate::heappasshelp::Helper::new();
        let pass10 = GATE.begin(10, true).expect("runs");
        let pass11 = GATE.begin(11, true).expect("runs");
        pass11.finish();
        let counts = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let c = counts.clone();
        let handed = helper.hand(
            1,
            move || {
                // (as `State::heap_pass_run` asks before its work)
                if pass10.overtaken() {
                    c[1].fetch_add(1, Ordering::Relaxed);
                    return;
                }
                c[0].fetch_add(1, Ordering::Relaxed);
                pass10.finish();
            },
            nothing,
        );
        assert!(handed.is_ok());
        helper.wait_list(1);
        assert_eq!(counts[0].load(Ordering::Relaxed), 0, "an overtaken pass ran");
        assert_eq!(counts[1].load(Ordering::Relaxed), 1);
        assert_eq!(GATE.completed.load(Ordering::Acquire), 12);
        assert_eq!(GATE.done.load(Ordering::Acquire), 12);
    }
}

/// Per host view heap: what each slot's buffer view reads, kept from pass to
/// pass ([`Picks`]). A heap's entry is dropped with the heap ([`forget_heap`],
/// #1836).
static HEAP_PICKS: std::sync::Mutex<Option<std::collections::HashMap<usize, Picks>>> =
    std::sync::Mutex::new(None);

/// The spans of each host heap's last finished pass, for a non-waiting pass
/// that finds the previous one still running; dropped alongside [`HEAP_PICKS`].
static HEAP_LAST_SPANS: std::sync::Mutex<Option<crate::host::FastMap<usize, std::sync::Arc<[HeapSpan]>>>> =
    std::sync::Mutex::new(None);

/// Whether the heap pass drops what it lets go of on a thread of its own
/// ([`drop_apart`]; `LARP_HEAP_DROP_APART=0`: in the pass, as before).
fn drops_apart() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_HEAP_DROP_APART").map_or(true, |v| v.trim() != "0"))
}

/// Drops `value` on a thread of its own when [`drops_apart`]: the heap pass's
/// last spans and forgotten picks hold the last references of copies of
/// memory let go, and a copy's release (its host memory, the allocator's
/// lock) can take long. A tester's run of build 15b (RTX 4070 Ti 12 GB,
/// 12-08): that part of the pass took 150-3,600 ms on the frame's path, 21
/// times over 500 ms, 49 s in 33 minutes (0-7 ms on a 16 GB card).
fn drop_apart<T: Send + 'static>(value: T) {
    type Dropped = Box<dyn std::any::Any + Send>;
    static TO: std::sync::OnceLock<Option<std::sync::Mutex<std::sync::mpsc::Sender<Dropped>>>> =
        std::sync::OnceLock::new();
    let to = drops_apart()
        .then(|| {
            TO.get_or_init(|| {
                let (send, take) = std::sync::mpsc::channel::<Dropped>();
                std::thread::Builder::new()
                    .name("larp heap drops".into())
                    .spawn(move || {
                        for dropped in take {
                            drop(dropped);
                        }
                    })
                    .ok()
                    .map(|_| std::sync::Mutex::new(send))
            })
            .as_ref()
        })
        .flatten();
    let Some(to) = to else { return };
    let value: Dropped = Box::new(value);
    // A send that fails gives the value back: dropped here.
    let _ = to.lock().unwrap_or_else(|e| e.into_inner()).send(value);
}

/// Drops per-heap buffer-view caches when a title descriptor heap's `HostHeap`
/// is destroyed (`crate::descriptor::Heap::drop`).
pub(crate) fn forget_heap(host: &crate::descriptor::host::HostHeap) {
    // A title heap made later at the same address is not taken for this one
    // by a list's remembered tables (`LARP_FAST_HEAP_TABLES`).
    HEAP_TABLES_EPOCH.fetch_add(1, Ordering::Release);
    forget_heap_at(std::ptr::from_ref(host) as usize);
}

/// `LARP_FAST_HEAP_TABLES=1` (off by default; port of tequila 0.5.1's
/// `LARP_OPT_FAST_HEAP_TABLES`, from larp-more-better v0.6.1, GPL-3.0-or-later;
/// on in both): [`State::heap_buffers`] and [`State::view_shifts`] answer a
/// list that asked about the same bound title heaps before, with no heap gone
/// since, without looking the heaps up (the heap lookups, the host heap and
/// its table each draw that reads buffers by index).
fn fast_heap_tables() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_FAST_HEAP_TABLES", "heap tables answered from the list's last ask")
}

/// Moves on whenever a title descriptor heap goes ([`forget_heap`]).
static HEAP_TABLES_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Heaps dropped while a heap pass held [`HEAP_PICKS`]: their entries are
/// removed by the next pass before it looks anything up, so a later heap at
/// the same address never meets an old heap's picks (#1836), and a heap's
/// drop does not wait out a running pass (55-120 ms at a camera cut).
static HEAP_FORGET: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

fn forget_heap_at(host_ptr: usize) {
    // No pass ahead of the recorders looks at the heap from now on
    // (`LARP_HEAP_AHEAD`): one under way on it gives up at its next slot.
    if heap_ahead_on() {
        AHEAD_STOP.store(host_ptr, Ordering::Release);
        let mut target = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        if target.is_some_and(|(_, host)| host == host_ptr) {
            *target = None;
        }
        drop(target);
        let _ = AHEAD_STOP.compare_exchange(host_ptr, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
    let gone = match HEAP_PICKS.try_lock() {
        Ok(mut kept) => kept.as_mut().and_then(|kept| kept.remove(&host_ptr)),
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().as_mut().and_then(|kept| kept.remove(&host_ptr)),
        Err(std::sync::TryLockError::WouldBlock) => {
            HEAP_FORGET.lock().unwrap_or_else(|e| e.into_inner()).push(host_ptr);
            None
        }
    };
    let gone_spans = HEAP_LAST_SPANS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|spans| spans.remove(&host_ptr));
    drop_apart(gone);
    drop_apart(gone_spans);
}

/// What [`heap_resolve`] found: the slots it looked at, whether that was all
/// of them, why, and its times, for the frame pass's report.
struct HeapResolved {
    slots: Vec<u32>,
    all: bool,
    full_why: (u64, bool, bool),
    why: [u64; 5],
    t_mirror: f64,
    t_copy: f64,
    loop_at: f64,
    picks_watch_n: usize,
    changes_n: usize,
    /// Host copies the walk made itself (`crate::shadow::made_on_this_thread`;
    /// not made ahead, `LARP_COPIES_AHEAD`) and their milliseconds; its
    /// waits for the heap's lock over its records and their milliseconds
    /// (`crate::descriptor::host::pass_lock_waits`).
    made_n: u64,
    made_ms: f64,
    /// Those by kind (`crate::shadow::MADE_KINDS`: mirrored, owned, taken,
    /// buffer object, window; then the copies made ahead it took), and
    /// their microseconds.
    made_by: [u64; crate::shadow::MADE_KINDS],
    made_by_us: [u64; crate::shadow::MADE_KINDS],
    waits_n: u64,
    wait_ms: f64,
    /// Its reads of slot records that waited past their spins for a write
    /// in their stripe (`crate::descriptor::record_waits`), and their
    /// milliseconds.
    stripe_n: u64,
    stripe_ms: f64,
}

/// The heap buffer views pass's look at the slots of `host` (the host heap
/// of `heap`) something named since the last pass ([`Picks`]): each slot's
/// view made and what it reads kept in `picks`. `started`: when the pass
/// began. `ahead`: a pass ahead of the recorders (`LARP_HEAP_AHEAD`,
/// [`heap_passes_ahead`]), whose counts are not the frame pass's and which
/// gives up (None) when `stop` says its heap is being dropped.
/// What the heap pass's look at one title slot found ([`heap_look`]).
enum HeapLook {
    /// A buffer view slot the title freed, held (`HostHeap::buffer_slot_held`):
    /// left as it is.
    Held,
    /// The view the slot shows, the copy it picks, and the look's seconds
    /// in the making of the view and in the finding of the copy.
    Seen(Option<View>, Option<Picked>, f64, f64),
}

/// The heap pass's look at title slot `index`: its view made from the
/// record the title has there if that changed, and the copy the view
/// reads. On the pass's thread or one of its kept threads
/// ([`HeapPassPool`], `LARP_PARALLEL_HEAP_PASS=1`), the walk marked on each
/// (`HeapPassWalk`).
fn heap_look(handles: HeapHandles, host: &crate::descriptor::host::HostHeap, index: u32) -> HeapLook {
    if host.buffer_slot_held(index) {
        return HeapLook::Held;
    }
    let handle = handles.handle(index);
    let t0 = std::time::Instant::now();
    let view = {
        let _walk = crate::descriptor::host::HeapPassWalk::enter();
        handle.and_then(|handle| host.mirror(index, handle, true))
    };
    let mirror = t0.elapsed().as_secs_f64();
    // (Freed and held since the look above: the making left it.)
    if view.is_none() && host.buffer_slot_held(index) {
        return HeapLook::Held;
    }
    let mut copy = 0f64;
    let now = match (&view, handle) {
        (Some(view), Some(handle)) => {
            // The copy the slot shows (`buffer_copy`), not the one
            // the view's range alone would find.
            let t1 = std::time::Instant::now();
            let r = crate::descriptor::host::buffer_copy_watched(view);
            copy = t1.elapsed().as_secs_f64();
            r.map(|(found, watch)| {
                let copy = found.map(|((shadow, address, len), _)| {
                    #[cfg(feature = "diagnostics")]
                    if host.shows(index, &shadow.buffer) == Some(false) {
                        HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                    }
                    (shadow.shared(), address, address + len)
                });
                Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
            })
        }
        _ => None,
    };
    HeapLook::Seen(view, now, mirror, copy)
}

/// A title heap's handles (`descriptor::Heap::handle`), as plain numbers the
/// heap pass's kept threads can share: the first, the step and the count.
#[derive(Clone, Copy)]
struct HeapHandles {
    start: u64,
    step: Option<u64>,
    count: u32,
}

impl HeapHandles {
    fn of(heap: &crate::descriptor::Heap) -> HeapHandles {
        let start = heap.handle(0).unwrap_or(0);
        let step = heap.handle(1).map(|second| second - start);
        let end = heap.end();
        let count = step.filter(|&s| s > 0).map_or(u32::from(heap.handle(0).is_some()), |s| ((end - start) / s) as u32);
        HeapHandles { start, step, count }
    }

    /// As `descriptor::Heap::handle`.
    fn handle(self, index: u32) -> Option<u64> {
        (index < self.count).then(|| self.start + u64::from(index) * self.step.unwrap_or(0))
    }
}

/// Fewest slots a heap pass looks at on several threads
/// (`LARP_PARALLEL_HEAP_PASS`, [`HeapPassPool`]).
const HEAP_PASS_MIN_PARALLEL: usize = 192;
/// As [`HEAP_PASS_MIN_PARALLEL`] with the study word `sl`: an ordinary
/// frame's pass (240 slots standing, 350 driving) stays on its own thread, a
/// camera cut's (10,000 and more) is still shared.
const HEAP_PASS_MIN_PARALLEL_LARGE: usize = 1024;

/// `LARP_HEAP_PASS_POOL_FROM=<slots>` (unset: 192; the study word `sl`:
/// 1024): the fewest slots a heap pass shares with its kept threads.
///
/// Why: 240 looks are some 0.6 ms of one thread, but the pass that shares
/// them ends only when the last of the kept threads has given its chunk
/// back. Those run above normal, the title's job threads higher: a kept
/// thread put aside with a chunk in hand holds up the pass, and with it the
/// close of the list that asked for it and the title's next submission
/// (12-23: passes of 2.2 to 4.5 ms with 1.0 ms of it in the refreshes after
/// the looks; a drive's submissions waited 3.5 ms for them in two frames of
/// three).
fn heap_pass_pool_from() -> usize {
    static FROM: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let from = *FROM.get_or_init(|| {
        let asked = std::env::var("LARP_HEAP_PASS_POOL_FROM").ok();
        let from = pool_from(asked.as_deref());
        if from != HEAP_PASS_MIN_PARALLEL {
            tracing::info!(from, "heap pass: shared with its kept threads from this many slots on (LARP_HEAP_PASS_POOL_FROM; 192 unless set)");
        }
        from
    });
    if crate::perfprobe::word("sl") { from.max(HEAP_PASS_MIN_PARALLEL_LARGE) } else { from }
}

/// The value of `LARP_HEAP_PASS_POOL_FROM`: a number above 0, else 192.
fn pool_from(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(HEAP_PASS_MIN_PARALLEL)
}
/// Slots a thread of the pass takes at a time.
const HEAP_PASS_CHUNK: usize = 32;

/// Heap passes looked at on several threads: [0] where the kept threads
/// had none of the work (too few chunks), [1] where they had some.
static PARALLEL_PASSES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `LARP_PARALLEL_HEAP_PASS=1` (tequila 0.5.1, larp-heap-pass threads; off
/// unless set here, on there).
fn parallel_heap_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_PARALLEL_HEAP_PASS", "the heap pass's looks on several threads (tequila port)")
}

/// Kept threads of the pass: a third of the CPU's threads, 3 to 6.
fn heap_pass_worker_count() -> usize {
    (crate::cpus::logical() / 3).clamp(3, 6)
}

/// The pass's work handed to the kept threads ([`HeapPassPool::map_chunks`]).
#[derive(Clone, Copy)]
struct PoolJob {
    call: unsafe fn(*const ()),
    data: *const (),
    workers: usize,
}

// SAFETY: `HeapPassPool::map_chunks` builds `PoolJob` only from `F: Fn() + Sync`
// and waits until every active worker exits `call` (even on unwind) before
// returning and letting `data` go out of scope.
unsafe impl Send for PoolJob {}
// SAFETY: as above.
unsafe impl Sync for PoolJob {}

struct DisjointMut<T>(*mut T);

impl<T> DisjointMut<T> {
    #[inline]
    fn ptr(&self) -> *mut T {
        self.0
    }
}

// SAFETY: `HeapPassPool::map_chunks` assigns disjoint `[start, end)` sub-ranges
// via `AtomicUsize::fetch_add` and joins all workers before releasing `&mut [T]`.
unsafe impl<T: Send> Send for DisjointMut<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for DisjointMut<T> {}

struct PoolState {
    epoch: u64,
    job: Option<PoolJob>,
    active_workers: usize,
    panicked: Option<Box<dyn std::any::Any + Send + 'static>>,
    #[cfg(test)]
    stop: bool,
}

/// Kept threads that share a heap pass's looks with its thread
/// (`LARP_PARALLEL_HEAP_PASS`, ported from tequila 0.5.1).
struct HeapPassPool {
    /// One job at a time.
    dispatch: std::sync::Mutex<()>,
    state: std::sync::Mutex<PoolState>,
    work_cv: std::sync::Condvar,
    done_cv: std::sync::Condvar,
    workers: std::sync::atomic::AtomicUsize,
}

impl HeapPassPool {
    fn new(requested: usize) -> std::sync::Arc<Self> {
        let pool = std::sync::Arc::new(Self {
            dispatch: std::sync::Mutex::new(()),
            state: std::sync::Mutex::new(PoolState {
                epoch: 0,
                job: None,
                active_workers: 0,
                panicked: None,
                #[cfg(test)]
                stop: false,
            }),
            work_cv: std::sync::Condvar::new(),
            done_cv: std::sync::Condvar::new(),
            workers: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut spawned = 0usize;
        for id in 0..requested {
            let shared = std::sync::Arc::clone(&pool);
            let built = std::thread::Builder::new()
                .name(format!("larp-heap-pass-{spawned}"))
                .spawn(move || shared.worker_loop(spawned));
            if built.is_ok() {
                spawned += 1;
            } else {
                tracing::warn!(worker = id, "heap pass: a kept thread could not be made");
            }
        }
        pool.workers.store(spawned, Ordering::Release);
        pool
    }

    fn worker_loop(&self, worker_id: usize) {
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadInformation, SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
                THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_ABOVE_NORMAL,
                ThreadPowerThrottling,
            };
            // Above normal and off EcoQoS: a worker put aside would stall
            // the pass's thread and every list that waits for its pass.
            // SAFETY: plain calls on this thread, the structure ours.
            unsafe {
                let thread = GetCurrentThread();
                let _ = SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL);
                let mut throttle = THREAD_POWER_THROTTLING_STATE {
                    Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                    StateMask: 0,
                };
                let _ = SetThreadInformation(
                    thread,
                    ThreadPowerThrottling,
                    std::ptr::addr_of_mut!(throttle).cast(),
                    std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
                );
            }
        }
        let mut seen_epoch = 0u64;
        loop {
            let (epoch, job) = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    #[cfg(test)]
                    if state.stop {
                        return;
                    }
                    if state.epoch != seen_epoch && state.job.is_some() {
                        break;
                    }
                    state = self.work_cv.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                let job = state.job.expect("checked Some above");
                (state.epoch, job)
            };
            seen_epoch = epoch;
            if worker_id >= job.workers {
                continue;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `job.data` remains valid until `active_workers` reaches 0
                // and `WaitGuard::drop` clears `state.job`.
                unsafe { (job.call)(job.data) };
            }));
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(payload) = result
                && state.panicked.is_none()
            {
                state.panicked = Some(payload);
            }
            state.active_workers -= 1;
            if state.active_workers == 0 {
                self.done_cv.notify_one();
            }
        }
    }

    /// Runs `work(idx, &mut ctx)` for every `idx` in `0..len` across the owner
    /// thread and up to `self.workers` pool workers, stealing chunks of
    /// `chunk_size` via `AtomicUsize::fetch_add` and writing each result into
    /// its disjoint slot `out[idx]`. Returns `true` when at least one worker
    /// participated.
    fn map_chunks<T: Send, G>(
        &self,
        len: usize,
        chunk_size: usize,
        out: &mut [T],
        init: impl Fn() -> G + Sync,
        work: impl Fn(usize, &mut G) -> T + Sync,
    ) -> bool {
        assert!(len <= out.len());
        assert!(chunk_size > 0);
        if len == 0 {
            return false;
        }
        let workers = self.workers.load(Ordering::Acquire);
        let chunks = len.div_ceil(chunk_size);
        let use_workers = workers.min(chunks.saturating_sub(1));
        if use_workers == 0 {
            let mut ctx = init();
            for (i, dst) in out[..len].iter_mut().enumerate() {
                *dst = work(i, &mut ctx);
            }
            return false;
        }
        let _dispatch = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let base = DisjointMut(out.as_mut_ptr());
        let run_thread = || {
            let mut ctx = init();
            loop {
                let start = next.fetch_add(chunk_size, Ordering::Relaxed);
                if start >= len {
                    break;
                }
                let end = (start + chunk_size).min(len);
                // SAFETY: `fetch_add` assigns strictly disjoint `[start, end)`
                // ranges inside `0..len <= out.len()`, and `out` is not touched
                // again directly until `WaitGuard` observes `active_workers == 0`.
                let slice = unsafe { std::slice::from_raw_parts_mut(base.ptr().add(start), end - start) };
                for (offset, dst) in slice.iter_mut().enumerate() {
                    *dst = work(start + offset, &mut ctx);
                }
            }
        };
        fn make_job<F: Fn() + Sync>(f: &F, workers: usize) -> PoolJob {
            unsafe fn call<F: Fn() + Sync>(data: *const ()) {
                // SAFETY: `WaitGuard` guarantees `data` stays alive until every
                // active worker finishes executing `call`.
                unsafe { (&*data.cast::<F>())() };
            }
            PoolJob { call: call::<F>, data: std::ptr::from_ref(f).cast::<()>(), workers }
        }
        struct WaitGuard<'a>(&'a HeapPassPool);
        impl Drop for WaitGuard<'_> {
            fn drop(&mut self) {
                let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                while state.active_workers > 0 {
                    state = self.0.done_cv.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                state.job = None;
            }
        }
        let run_ref = &run_thread;
        let guard = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.panicked = None;
            state.active_workers = use_workers;
            state.job = Some(make_job(run_ref, use_workers));
            state.epoch = state.epoch.wrapping_add(1);
            self.work_cv.notify_all();
            WaitGuard(self)
        };
        let owner_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_ref));
        drop(guard);
        let worker_panic = self.state.lock().unwrap_or_else(|e| e.into_inner()).panicked.take();
        if let Err(payload) = owner_result {
            std::panic::resume_unwind(payload);
        }
        if let Some(payload) = worker_panic {
            std::panic::resume_unwind(payload);
        }
        true
    }

    #[cfg(test)]
    fn shutdown(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.stop = true;
        self.work_cv.notify_all();
    }
}

fn heap_pass_pool() -> &'static HeapPassPool {
    static POOL: std::sync::OnceLock<std::sync::Arc<HeapPassPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| HeapPassPool::new(heap_pass_worker_count())).as_ref()
}

fn heap_resolve(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    picks: &mut Picks,
    started: std::time::Instant,
    ahead: bool,
    stop: &dyn Fn() -> bool,
) -> Option<HeapResolved> {
    // The counts before anything is resolved: what this pass finds
    // shows every change and release up to them, and a later one names
    // its slots at the next pass.
    let seq = crate::descriptor::stage::seq();
    let ended = crate::descriptor::ended_count();
    let changes = crate::descriptor::stage::changes_in(picks.seq, seq);
    let entries = crate::descriptor::ended_in(picks.ended, ended);
    let mut slots = host.buffer_changes();
    let mut why = [0u64; 5];
    let mut changes_n = 0usize;
    let picks_watch_n = picks.by_watch.len();
    let full_why = (picks.passes, changes.is_none(), entries.is_none());
    let all = match (picks.passes, changes, entries) {
        (1.., Some(changes), Some(entries)) => {
            let written = slots.len();
            for entry in entries {
                slots.extend(picks.by_entry.range((entry, 0)..=(entry, u32::MAX)).map(|&(_, slot)| slot));
            }
            let released = slots.len();
            changes_n = changes.len();
            if !changes.is_empty() {
                let changes = joined(changes);
                picks.slots_meeting(&changes, &mut slots);
            }
            why[0] = written as u64;
            why[1] = (released - written) as u64;
            why[2] = (slots.len() - released) as u64;
            false
        }
        _ => {
            slots.extend(host.buffer_slots());
            slots.extend(picks.slots.keys().copied());
            true
        }
    };
    slots.sort_unstable();
    slots.dedup();
    if all {
        why[3] = slots.len() as u64;
    }
    picks.seq = seq;
    picks.ended = ended;
    picks.passes += 1;
    // In a diagnostics build, the sweep: a share of the heap's buffer
    // slots at every pass, named or not, so that each is looked at once
    // in `SWEEP_PASSES` passes. It checks the events above: a slot it
    // finds changed that none of them named is counted and said
    // (`HEAP_SWEEP_FOUND`), and brought up to date as a named one is.
    // (One run: none found in 45 reports, 16,000 slots swept a frame.)
    // Without it a slot is looked at when an event names it, and at no
    // other time.
    #[cfg(feature = "diagnostics")]
    let named = slots.len();
    #[cfg(feature = "diagnostics")]
    if !all && !ahead {
        let share = host.buffer_slot_count().div_ceil(SWEEP_PASSES);
        let swept = host.buffer_slots_from(picks.cursor, share);
        picks.cursor = match swept.last() {
            Some(&last) if swept.len() == share => last.saturating_add(1),
            _ => 0,
        };
        for slot in swept {
            if slots[..named].binary_search(&slot).is_err() {
                slots.push(slot);
            }
        }
        why[4] = (slots.len() - named) as u64;
    }
    if !ahead {
        for (count, n) in HEAP_PASS_WHY.iter().zip(why) {
            count.fetch_add(n, Ordering::Relaxed);
        }
    }
    // Whether the device was there before the pass: a view that removes
    // it is named below.
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mut alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let (mut t_mirror, mut t_copy) = (0f64, 0f64);
    let loop_at = started.elapsed().as_secs_f64() * 1e3;
    let made_before = crate::shadow::made_on_this_thread();
    let waits_before = crate::descriptor::host::pass_lock_waits();
    let stripe_before = crate::descriptor::record_waits();
    // `LARP_PARALLEL_HEAP_PASS=1` (tequila 0.5.1, off unless set): the looks
    // of a big pass, `HEAP_PASS_MIN_PARALLEL` slots or more, made on this
    // thread and the pass's kept threads ([`HeapPassPool`]) at once, and
    // taken below in slot order as the walk takes its own. (Not in a
    // diagnostics build, whose sweep reads each slot before its look.)
    let handles = HeapHandles::of(heap);
    #[cfg(not(feature = "diagnostics"))]
    let mut looked: Vec<Option<HeapLook>> = Vec::new();
    #[cfg(not(feature = "diagnostics"))]
    if parallel_heap_pass() && slots.len() >= heap_pass_pool_from() {
        if ahead && stop() {
            return None;
        }
        looked.resize_with(slots.len(), || None);
        let t0 = std::time::Instant::now();
        let named = &slots;
        let memo_list = crate::descriptor::host::memo_list();
        let helped = heap_pass_pool().map_chunks(
            named.len(),
            HEAP_PASS_CHUNK,
            &mut looked,
            || crate::descriptor::host::memo_scope(memo_list),
            |n, _memo| Some(heap_look(handles, host, named[n])),
        );
        t_mirror += t0.elapsed().as_secs_f64();
        PARALLEL_PASSES[usize::from(helped)].fetch_add(1, Ordering::Relaxed);
        if alive && let Some(why) = crate::descriptor::host::device_removed() {
            alive = false;
            GONE.store(true, Ordering::Relaxed);
            tracing::error!(why, slots = named.len(), "host device: removed while buffer views of the heap were made");
            crate::host::log_removal_context();
        }
    }
    for (n, &index) in slots.iter().enumerate() {
        // (A pass ahead whose heap is being dropped: its picks go with it.)
        if ahead && stop() {
            return None;
        }
        // For a slot of the sweep's share: whether the title wrote it
        // since the pass began, and the counts now. Taken before the
        // look, which may make a copy itself.
        #[cfg(feature = "diagnostics")]
        let swept = (n >= named)
            .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
        #[cfg(not(feature = "diagnostics"))]
        let made_apart = looked.get_mut(n).and_then(Option::take);
        #[cfg(feature = "diagnostics")]
        let made_apart: Option<HeapLook> = None;
        let parallel = made_apart.is_some();
        let (view, now) = match made_apart.unwrap_or_else(|| heap_look(handles, host, index)) {
            // A buffer view slot the title freed keeps what it reads until
            // the title's pool has it back (`HostHeap::buffer_slot_freeing`),
            // for lists in flight that pick it: so does its entry here, and
            // the slot is looked at when the hold ends, which names it.
            HeapLook::Held => continue,
            HeapLook::Seen(view, now, mirror, copy) => {
                t_mirror += mirror;
                t_copy += copy;
                (view, now)
            }
        };
        // Every 64 views while the device lives (a cheap query).
        if !parallel
            && view.is_some()
            && alive
            && n % 64 == 63
            && let Some(why) = crate::descriptor::host::device_removed()
        {
            alive = false;
            GONE.store(true, Ordering::Relaxed);
            let last: Vec<String> = slots[n - 63..=n]
                .iter()
                .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                .map(|s| s.chars().take(200).collect())
                .collect();
            tracing::error!(why, slot = index, "host device: removed while buffer views of the heap were made; one of: {last:#?}");
            crate::host::log_removal_context();
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = &view;
        // A slot whose look finds what is kept of it stays as it is: taking
        // it and putting it back would remove and insert it in four maps for
        // nothing (about a third of the slots a pass looks at in a city drive,
        // 520 of 1,640: larp-ing 5fd32f8, the unchanged-slot part of larp
        // #1437; take + put + check 1.56 -> 1.12 ms a pass on an RTX 3080).
        // Nothing the look reads is in `picks`, so it may come first.
        if let Some(now) = &now
            && picks.slots.get(&index).is_some_and(|was| was.same(now))
        {
            continue;
        }
        // (A diagnostics build's sweep reads what was kept, so it takes the
        // slot as before.)
        #[cfg(not(feature = "diagnostics"))]
        picks.update(index, now);
        #[cfg(feature = "diagnostics")]
        let _before = picks.take(index);
        #[cfg(feature = "diagnostics")]
        if let Some((written, seq_then, ended_then)) = swept
            && let before = &_before
            && let Some(what) = Picks::unheard(before.as_ref(), view.is_some(), now.as_ref())
            && !written
        {
            // Named since the pass began, for the next pass: by a
            // change of the copies of its memory, or by a release that
            // ended its view. (A log that lost some counts as naming.)
            let watches = [before.as_ref().map(|p| p.watch), now.as_ref().map(|p| p.watch)];
            let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                let told = joined(told);
                watches.iter().flatten().any(|watch| meets(&told, *watch))
            });
            let released = crate::descriptor::ended_in(ended, ended_then).is_none_or(|gone| {
                before.as_ref().and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry))
            });
            if !changed && !released {
                HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                static SAID: AtomicU64 = AtomicU64::new(0);
                if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                    const WHAT: [&str; 5] = [
                        "its view had ended",
                        "its memory has no copy any more",
                        "its memory has a copy where it had none",
                        "its memory has another copy",
                        "its view reads another range of the same copy",
                    ];
                    let text: String =
                        view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                    tracing::warn!(
                        slot = index,
                        found = WHAT[what],
                        watched = ?before.as_ref().map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                        entry = ?before.as_ref().and_then(|p| p.entry),
                        view = %text,
                        "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                         first 32 are said)"
                    );
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if let Some(now) = now {
            picks.put(index, now);
        }
    }
    let made = crate::shadow::made_on_this_thread();
    let made_by: [u64; crate::shadow::MADE_KINDS] = std::array::from_fn(|k| made.0[k] - made_before.0[k]);
    let made_by_us: [u64; crate::shadow::MADE_KINDS] = std::array::from_fn(|k| (made.1[k] - made_before.1[k]) / 1000);
    let made_n: u64 = made_by[..crate::shadow::MADE_PREMADE].iter().sum();
    let made_ns: u64 = (0..crate::shadow::MADE_PREMADE).map(|k| made.1[k] - made_before.1[k]).sum();
    let waits = crate::descriptor::host::pass_lock_waits();
    let stripe = crate::descriptor::record_waits();
    Some(HeapResolved {
        slots,
        all,
        full_why,
        why,
        t_mirror,
        t_copy,
        loop_at,
        picks_watch_n,
        changes_n,
        made_n,
        made_ms: made_ns as f64 / 1e6,
        made_by,
        made_by_us,
        waits_n: waits.0 - waits_before.0,
        wait_ms: (waits.1 - waits_before.1) as f64 / 1e6,
        stripe_n: stripe.0 - stripe_before.0,
        stripe_ms: (stripe.1 - stripe_before.1) as f64 / 1e6,
    })
}

/// `LARP_HEAP_AHEAD=1` (port-gellhorn 5655326): a thread of the layer's own
/// runs the heap buffer views pass's look at the named slots
/// ([`heap_resolve`]) every millisecond over the heap the frame's pass last
/// ran on ([`heap_passes_ahead`]), so the pass at a frame's first draw that
/// needs the heap ([`State::heap_buffers`]) has only the last millisecond's
/// slots left to look at. The frame's pass still makes and publishes the
/// spans and refreshes the copies, at the same moment as before. Said once
/// when on.
fn heap_ahead_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_HEAP_AHEAD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "LARP_HEAP_AHEAD=1: a thread of its own keeps the heap buffer views pass current every millisecond, ahead \
                 of the recorders (port-gellhorn 5655326)"
            );
        }
        on
    })
}

/// The heap the passes ahead look at: the title heap's address and its host
/// heap's, set by the frame's pass, cleared by the heap's drop
/// ([`forget_heap_at`], which waits here for a pass ahead under way).
static AHEAD: std::sync::Mutex<Option<(usize, usize)>> = std::sync::Mutex::new(None);
/// The host heap being dropped: a pass ahead over it gives up at once.
static AHEAD_STOP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Whether a pass ahead holds [`HEAP_PICKS`]: the frame's pass then waits
/// for it (its work is the frame pass's own) rather than refresh the last
/// spans.
static AHEAD_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Passes ahead since the start, the slots they looked at, their
/// microseconds, and the frame passes that waited for one.
pub(crate) static HEAP_AHEAD_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The thread of the passes ahead (`LARP_HEAP_AHEAD`): every millisecond,
/// unless a recorder's pass holds the picks, the slots named since the last
/// pass are looked at as the frame's pass would ([`heap_resolve`]).
fn heap_passes_ahead() {
    crate::host::frame_thread();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(1));
        let target = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        let Some((heap_at, host_at)) = *target else { continue };
        let mut kept = match HEAP_PICKS.try_lock() {
            Ok(kept) => kept,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => continue,
        };
        // A heap dropped while a pass held the picks: not looked at.
        if HEAP_FORGET.lock().unwrap_or_else(|e| e.into_inner()).contains(&host_at) {
            continue;
        }
        let Some(picks) = kept.as_mut().and_then(|k| k.get_mut(&host_at)) else { continue };
        AHEAD_RUNNING.store(true, Ordering::Release);
        // SAFETY: the heap's drop clears the target under `AHEAD`, which is
        // held here, before any of its fields goes ([`forget_heap_at`]).
        let heap = unsafe { &*(heap_at as *const crate::descriptor::Heap) };
        let started = std::time::Instant::now();
        let looked = match heap.host() {
            Some(host) if std::ptr::from_ref(host) as usize == host_at => {
                heap_resolve(heap, host, picks, started, true, &|| AHEAD_STOP.load(Ordering::Acquire) == host_at)
                    .map_or(0, |r| r.slots.len())
            }
            _ => 0,
        };
        drop(kept);
        AHEAD_RUNNING.store(false, Ordering::Release);
        drop(target);
        HEAP_AHEAD_COUNTS[0].fetch_add(1, Ordering::Relaxed);
        HEAP_AHEAD_COUNTS[1].fetch_add(looked as u64, Ordering::Relaxed);
        HEAP_AHEAD_COUNTS[2].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// Host copies the frame's heap passes made themselves since the start (not
/// made ahead, `LARP_COPIES_AHEAD`), and their microseconds.
pub(crate) static HEAP_PASS_MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Heap passes that found the last one still running and refreshed its spans
/// instead of waiting (`heap_buffers`).
pub(crate) static HEAP_PASS_BUSY: AtomicU64 = AtomicU64::new(0);

/// The bundle of the heap pass's refreshes for each host heap, made again
/// when the published spans or the set of copies not write-watched change
/// (`crate::bulkrefresh`). A bundle let go is dropped apart from the frame
/// (it holds the last references of copies as the spans do).
static HEAP_BUNDLES: std::sync::Mutex<Option<crate::host::FastMap<usize, std::sync::Arc<crate::bulkrefresh::Bundle>>>> =
    std::sync::Mutex::new(None);

fn heap_bundle(host_key: usize, spans: &std::sync::Arc<[HeapSpan]>) -> std::sync::Arc<crate::bulkrefresh::Bundle> {
    let mut all = HEAP_BUNDLES.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(Default::default);
    if let Some(b) = all.get(&host_key)
        && std::sync::Arc::ptr_eq(&b.spans, spans)
        && b.generation == crate::shadow::unwatched_gen()
    {
        return b.clone();
    }
    let made = std::sync::Arc::new(crate::bulkrefresh::Bundle::build(spans.clone()));
    if let Some(old) = all.insert(host_key, made.clone()) {
        drop_apart(old);
    }
    made
}

/// How many copies ahead [`heap_refresh`] asks the processor for.
const PREFETCH_AHEAD: usize = 8;

fn prefetch_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_HEAP_PREFETCH").map_or(true, |v| v.trim() != "0"))
}

/// A hint to the processor to bring the copy's first lines in (its count
/// and the flags the ask reads); no effect on what is read or written.
#[inline(always)]
fn prefetch_copy(shadow: &std::sync::Arc<crate::shadow::Shadow>) {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        let at = std::sync::Arc::as_ptr(shadow).cast::<i8>();
        // SAFETY: a prefetch of an address never faults, valid or not.
        unsafe {
            _mm_prefetch(at, _MM_HINT_T0);
            _mm_prefetch(at.wrapping_add(64), _MM_HINT_T0);
            _mm_prefetch(at.wrapping_add(128), _MM_HINT_T0);
            _mm_prefetch(at.wrapping_add(192), _MM_HINT_T0);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = shadow;
}

/// `LARP_HEAP_HOLD_ONCE=1` with `LARP_SUBMIT_NO_HELD=1` (off by default; the
/// study words `ho` and `noho`): of the copies a heap pass's views read,
/// those whose card buffer is the layer's own are held for the list by one
/// hold of the published spans, not each by a hold of its own.
///
/// Why: such a copy has nothing to bring up to date; all its refresh does is
/// keep it until the list is reset ([`HostList::hold_copy`]). In play that is
/// every one of the pass's 6,000 copies: each frame 6,000 counts raised,
/// 6,000 keys put in the list's set and 6,000 in the pass's own of the
/// frame's asks, and after the list has run the set walked and 6,000 counts
/// lowered on another thread. While driving (12-23) the refresh took 1.05 ms
/// of a pass, for which the list waited at its close or a submission at its
/// start in most frames, and the letting go some 0.5 ms of processor time a
/// frame.
///
/// Why it is right: the published spans hold every one of their copies
/// ([`Picks::published_spans`]), and are not changed once published, so a
/// list that holds them holds the copies, until the same moment. The set
/// that is not filled any more was read by the count of what two queues
/// share alone ([`crate::host::touch_held`], off here). What a copy with a
/// buffer object behind it asks besides, whether a write lock on the object
/// is open, is still asked of each ([`HeldSpans::objects`]), and copies of
/// any other kind are refreshed one by one as before.
fn hold_once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("LARP_HEAP_HOLD_ONCE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "heap pass: the copies that have only to be held are held by one hold of the pass's spans (LARP_HEAP_HOLD_ONCE=1 with \
                 LARP_SUBMIT_NO_HELD=1; off by default)"
            );
        }
        on
    });
    (if on { !crate::perfprobe::word("noho") } else { crate::perfprobe::word("ho") }) && !crate::host::touch_held()
}

/// What a pass has to ask copy by copy of the spans it holds in one
/// ([`hold_once`]): worked out when the spans were published, by what never
/// changes in a copy's life.
struct HeldSpans {
    /// The spans it was worked out from. (Weak: it keeps no copy; and while
    /// it stands no other spans can come to lie at their address.)
    of: std::sync::Weak<[HeapSpan]>,
    /// The spans of copies with a buffer object behind them.
    objects: Vec<u32>,
    /// The spans of copies that are brought up to date.
    asked: Vec<u32>,
    /// Of the others, the count and bytes not write-watched, for the lines.
    unwatched: (u64, u64),
}

/// What the pass's refresh of a copy does ([`HeldSpans`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PassAsk {
    /// Holds it.
    Held,
    /// Holds it, and notes the use if a write lock on the buffer object
    /// behind it is open.
    Object,
    /// Brings it up to date.
    Asked,
}

/// The places among a pass's copies of those with an object, of those
/// asked, from what each is.
fn sorted_asks(kinds: impl Iterator<Item = PassAsk>) -> (Vec<u32>, Vec<u32>) {
    let (mut objects, mut asked) = (Vec::new(), Vec::new());
    for (i, kind) in kinds.enumerate() {
        match kind {
            PassAsk::Held => {}
            PassAsk::Object => objects.push(i as u32),
            PassAsk::Asked => asked.push(i as u32),
        }
    }
    (objects, asked)
}

/// [`HeldSpans`] of `spans`: kept until others are published.
fn held_spans(spans: &std::sync::Arc<[HeapSpan]>) -> std::sync::Arc<HeldSpans> {
    static KEPT: std::sync::Mutex<Option<std::sync::Arc<HeldSpans>>> = std::sync::Mutex::new(None);
    let of = std::sync::Arc::downgrade(spans);
    if let Some(kept) = &*KEPT.lock().unwrap_or_else(|e| e.into_inner())
        && std::sync::Weak::ptr_eq(&kept.of, &of)
    {
        return kept.clone();
    }
    let mut unwatched = (0, 0);
    let (objects, asked) = sorted_asks(spans.iter().enumerate().map(|(i, (shadow, from, to))| {
        if let Some((next, _, _)) = spans.get(i + PREFETCH_AHEAD) {
            prefetch_copy(next);
        }
        let ask = shadow.pass_ask();
        if ask != PassAsk::Asked && shadow.unwatched() {
            unwatched.0 += 1;
            unwatched.1 += to - from;
        }
        ask
    }));
    let made = std::sync::Arc::new(HeldSpans { of, objects, asked, unwatched });
    *KEPT.lock().unwrap_or_else(|e| e.into_inner()) = Some(made.clone());
    made
}

/// Refreshes `spans` for `list` (`heap_buffers`); the count and bytes of
/// the copies that are not write-watched.
fn heap_refresh(
    list: &HostList,
    frame: u64,
    spans: &std::sync::Arc<[HeapSpan]>,
    bundle: Option<&std::sync::Arc<crate::bulkrefresh::Bundle>>,
) -> (u64, u64) {
    if bundle.is_none() && hold_once() {
        let held = held_spans(spans);
        // The one hold: before anything is asked of the copies.
        list.hold(Box::new(spans.clone()));
        for (n, &i) in held.objects.iter().enumerate() {
            if let Some(&next) = held.objects.get(n + PREFETCH_AHEAD) {
                prefetch_copy(&spans[next as usize].0);
            }
            spans[i as usize].0.note_if_open(list);
        }
        let (n, bytes) = if held.asked.is_empty() { (0, 0) } else { refresh_each(list, frame, spans, None, Some(&held.asked)) };
        return (held.unwatched.0 + n, held.unwatched.1 + bytes);
    }
    refresh_each(list, frame, spans, bundle, None)
}

/// [`heap_refresh`] copy by copy: of the spans at the places `only`, or of
/// all.
fn refresh_each(
    list: &HostList,
    frame: u64,
    spans: &[HeapSpan],
    bundle: Option<&std::sync::Arc<crate::bulkrefresh::Bundle>>,
    only: Option<&[u32]>,
) -> (u64, u64) {
    // Memory that is not write-watched is copied whole by every refresh.
    // It was once refreshed only every 120 frames (unmapped pages read
    // one by one cost 14 GB a frame in one run, before they were
    // remembered): streamed geometry then drew from stale buffers, and
    // the garbage ended runs (the card stopped answering 14-90 frames
    // into the opening cutscene; with every frame it ran on). The pass
    // costs some 30 ms a frame this way.
    static WHOLE: std::sync::Mutex<Option<crate::host::FastMap<usize, u64>>> = std::sync::Mutex::new(None);
    let mut whole = WHOLE.lock().unwrap_or_else(|e| e.into_inner());
    let whole = whole.get_or_insert_with(Default::default);
    let (mut unwatched_n, mut unwatched_bytes) = (0u64, 0u64);
    // The asks under one lock of the list's deferred work
    // (`HostList::refresh_batch`); the few copies whose ask takes the
    // list's locks itself (`Shadow::refresh_in`) after it, in their order
    // (they only hold their copy: nothing is pushed for them that the
    // others' order could change).
    let mut later: Vec<&HeapSpan> = Vec::new();
    // On the helper (`LARP_HEAP_PASS_HELPER`) the list's own thread records
    // meanwhile and takes the same lock at every ask: the copies' lines are
    // read before the lock is taken, not under it. Nothing is decided here.
    if crate::heappasshelp::on_helper() && bundle.is_none() && only.is_none() {
        for (shadow, _, _) in spans {
            std::hint::black_box(shadow.unwatched());
        }
    }
    list.refresh_batch(|batch| {
        batch.reserve(only.map_or(spans.len(), <[u32]>::len));
        // Bulk (`LARP_HEAP_BULK_REFRESH`): one step for the copies that push
        // a plain refresh; the others (copies the layer holds) as below.
        let bulk = bundle.filter(|b| b.current() && std::ptr::eq(b.spans.as_ptr(), spans.as_ptr()) && b.spans.len() == spans.len());
        let bulk = match bulk {
            Some(b) if batch.push_bulk(b, crate::bulkrefresh::check_on()) => Some(b),
            Some(_) => None,
            None => {
                if bundle.is_some() {
                    crate::bulkrefresh::HEAP_BULK[1].fetch_add(1, Ordering::Relaxed);
                }
                None
            }
        };
        let ahead = bulk.is_none() && only.is_none() && prefetch_on();
        let only = bulk.map(|b| &b.special[..]).or(only);
        let each = |n: usize| -> Option<&HeapSpan> {
            match only {
                Some(places) => places.get(n).map(|&i| &spans[i as usize]),
                None => spans.get(n),
            }
        };
        let mut n = 0;
        while let Some(span) = each(n) {
            // The copies are 6,000 separate allocations; the ask reads
            // their flags and counts: the next ones' lines are asked for
            // while this one is worked on (`LARP_HEAP_PREFETCH=0` off).
            if ahead && let Some((next, _, _)) = spans.get(n + PREFETCH_AHEAD) {
                prefetch_copy(next);
            }
            n += 1;
            let (shadow, from, to) = span;
            if shadow.unwatched() {
                unwatched_n += 1;
                unwatched_bytes += to - from;
                // By the copy's number: a copy made where one let go was
                // (`shadow::let_go_idle`) has never been refreshed.
                let key = shadow.id() as usize;
                // At most one whole refresh of it a frame.
                const EVERY: u64 = 1;
                match whole.get(&key) {
                    Some(&last) if frame < last + EVERY => continue,
                    _ => {
                        whole.insert(key, frame);
                    }
                }
            }
            if !shadow.refresh_in(batch, *from, to - from, Ask::sized(Who::HeapViews, to - from)) {
                later.push(span);
            }
        }
    });
    for (shadow, from, to) in later {
        shadow.refresh(list, *from, to - from, Ask::sized(Who::HeapViews, to - from));
    }
    (unwatched_n, unwatched_bytes)
}

/// Whether one of the ranges of [`joined`] meets `[start, end)`.
fn meets(joined: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    // The first that ends past `start`: they are apart, so in order by
    // their ends too.
    let k = joined.partition_point(|r| r.1 <= start);
    joined.get(k).is_some_and(|r| r.0 < end)
}
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

/// Dispatches run on the host so far, from the lists closed so far
/// ([`ListDrawCounts`]).
static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

/// The host address of a root constant buffer view: its buffer's host
/// copy, or for a constant buffer not 256-byte aligned there (the console
/// needs 16) a copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end).
///
/// `size`: what the engine's setter stored for the view (0: nothing).
fn root_view(list: &HostList, memo: &mut Memo, address: u64, size: u64) -> Option<u64> {
    // A root view at a null address: a buffer of zeros, what a null view
    // reads, and no copy of the memory from 0 on.
    if crate::shadow::in_null_page(address) {
        return crate::shadow::zeros();
    }
    let shadow = memo.find_ref(address, 1, Asker::RootCbv)?;
    let len = shadow.left(address).min(1 << 16);
    let gpu = shadow.gpu(address);
    // Who asks: with the engine's size, it is what the reader may read.
    let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
    if gpu % 256 == 0 {
        shadow.refresh(list, address, len, ask);
        return Some(gpu);
    }
    // Memory the GPU owns: from its host copy, on the card where the list
    // stands.
    if shadow.owned() {
        shadow.refresh(list, address, len, ask);
        if let Some(gpu) = list.card_constants(shadow, address, len) {
            crate::host::CARD_CONSTANTS.add(6, 1);
            return Some(gpu);
        }
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
    }
    let (gpu, to) = list.scratch(len)?;
    list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
    Some(gpu)
}

/// The user-data dword `USER_VIEW_BIAS` of the root view at `slot` of
/// `roots`: the bytes it begins past 16 in the host copy `find` gives for
/// its address (`State::root_uav`, `State::root_srv`), or in a block
/// of `blocks` the list handed out (on 16 bytes in title memory and in the
/// list's upload memory alike).
/// shortcut: found again here, not taken from the list's slot.
fn view_bias(
    roots: &[Root],
    blocks: &[UploadBlock],
    slot: u8,
    find: impl FnOnce(u64) -> Option<std::sync::Arc<crate::shadow::Shadow>>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    find(address).map_or(0, |s| {
        // SAFETY: a live buffer.
        let base = unsafe { s.buffer.GetGPUVirtualAddress() };
        ((s.gpu(address) - base) & 15) as u32
    })
}

/// Brings a root shader resource view at `address` in `shadow` up to date
/// for a draw: with a `size` from the engine's setter (`crate::rootsize`)
/// that many bytes, copied whole at submission with nothing asked of the
/// guards (`Shadow::refresh_exact`); without one `len` bytes from there,
/// as root views always were. Counted either way (diagnostics).
fn refresh_root_srv(list: &HostList, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, size: u64, len: u64) {
    let left = shadow.left(address);
    if size != 0 {
        let len = size.min(left);
        #[cfg(feature = "diagnostics")]
        {
            crate::rootsize::used(false, address, size, len, left);
            crate::finals::view_bound(address as usize, len as usize);
        }
        shadow.refresh_exact(list, address, len, Ask::sized(Who::RootSrvSized, size));
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::rootsize::used(false, address, size, len, left);
    shadow.refresh(list, address, len, Ask::sizeless(Who::RootSrv));
}

/// The address a root view reads: `resolved`, where the title's view came to in a host copy,
/// or with none a buffer of zeros (`zeros` makes it, so it is asked only then), what a null
/// view reads. A root view left unset is undefined (a stale address, a possible page fault).
/// Port of larpcity larp c0c3d19b (#6324), GPL-3.0.
fn root_source(resolved: Option<u64>, zeros: impl FnOnce() -> Option<u64>) -> Option<u64> {
    resolved.or_else(zeros)
}

/// Binds host address `gpu` as the root view of `kind` (`Arg::Srv` or
/// `Arg::Cbv`) at `param`, or with none the buffer of zeros
/// (`crate::shadow::zeros`, 64 KiB: the most a constant buffer view reads).
/// False if there is nothing to bind.
fn root_at(sent: &mut Sent, list: &HostList, kind: Arg, gpu: Option<u64>, param: u32, compute: bool) -> bool {
    let Some(gpu) = root_source(gpu, crate::shadow::zeros) else {
        return false;
    };
    // SAFETY: an open list; the address is in a buffer the list holds, or
    // in the buffer of zeros, which lives as long as the process.
    unsafe { sent.set(list, compute, param, kind, gpu) };
    true
}

/// The bytes of a vertex or index buffer view of `size` bytes that the host
/// copy ending `left` bytes past the view's address can back: the whole
/// view unless the copy ends first (a streamed piece's copy answers its
/// address whatever length was asked), as a view longer than its buffer is
/// invalid on the host. 0: nothing to read. Port of larpcity larp c0c3d19b
/// (#6324), GPL-3.0.
fn backed_view_size(size: u32, left: u64) -> u32 {
    u32::try_from(left).map_or(size, |left| size.min(left))
}

/// The size an index buffer view of `size` bytes is bound with ([`backed_view_size`]), or
/// `None`: the copy has no bytes at its address (whatever size the title set: the address may
/// lie past the copy's end), which no indexed draw can read. A view the title set to no bytes
/// at an address inside the copy stays one.
fn index_view_size(size: u32, left: u64) -> Option<u32> {
    if left == 0 {
        return None;
    }
    Some(backed_view_size(size, left))
}

/// A kind of root argument a bind sends a host list ([`Sent`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Arg {
    Srv = 1,
    Cbv,
    Uav,
    Table,
    Constants,
}

/// One root parameter's argument as the host list has it.
#[derive(Default)]
struct Had {
    /// 0 while not known, else the [`Arg`].
    kind: u8,
    /// A view's address or a table's handle.
    value: u64,
    /// A block of constants.
    words: Vec<u32>,
}

/// The root arguments the host list has, by bind point (graphics, compute)
/// and root parameter, as the binds sent them under the root signature set
/// there ([`State::host_roots`]): a bind sends an argument only if it is
/// another than the list has. A list keeps its root arguments from draw to
/// draw while the root signature stays, and vkd3d-proton does not compare
/// them: every set marks its parameter dirty, and the next draw sends the
/// driver what is dirty (the constants, the tables' offsets, the root
/// descriptors), equal or not.
///
/// Known from the root signature's set on ([`Sent::begin`]). Whatever else
/// sets root arguments on the list, a pass of the layer's, sets its own
/// root signature for them, after which the next bind sets the pipeline's
/// again (`State::host_compute_lost`, `State::set_again`). A dword written
/// alone into a block of constants leaves the block not known
/// ([`Sent::forget`]).
#[derive(Default)]
struct Sent {
    had: [Vec<Had>; 2],
}

impl Sent {
    /// A root signature was set at the bind point: none of its arguments is
    /// known.
    fn begin(&mut self, compute: bool) {
        self.had[usize::from(compute)].iter_mut().for_each(|h| h.kind = 0);
    }

    fn forget(&mut self, compute: bool, param: u32) {
        if let Some(h) = self.had[usize::from(compute)].get_mut(param as usize) {
            h.kind = 0;
        }
    }

    fn at(&mut self, compute: bool, param: u32) -> &mut Had {
        let had = &mut self.had[usize::from(compute)];
        if had.len() <= param as usize {
            had.resize_with(param as usize + 1, Had::default);
        }
        &mut had[param as usize]
    }

    /// Sets the view at address `value`, or the table at handle `value`, at
    /// root parameter `param`, unless the list has it there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; the address is
    /// in memory that lives until the list has run, the handle in the bound
    /// heap.
    unsafe fn set(&mut self, list: &HostList, compute: bool, param: u32, kind: Arg, value: u64) {
        use crate::tablefill::{N, add};
        let table = kind == Arg::Table;
        let had = self.at(compute, param);
        if (had.kind, had.value) == (kind as u8, value) {
            add(if table { N::RootTablesSame } else { N::RootViewsSame }, 1);
            return;
        }
        if !compute && list.refuse("a graphics root argument") {
            return;
        }
        (had.kind, had.value) = (kind as u8, value);
        add(if table { N::RootTables } else { N::RootViews }, 1);
        let l = &list.list;
        // SAFETY: the caller's.
        unsafe {
            match (kind, compute) {
                (Arg::Srv, false) => l.SetGraphicsRootShaderResourceView(param, value),
                (Arg::Srv, true) => l.SetComputeRootShaderResourceView(param, value),
                (Arg::Cbv, false) => l.SetGraphicsRootConstantBufferView(param, value),
                (Arg::Cbv, true) => l.SetComputeRootConstantBufferView(param, value),
                (Arg::Uav, false) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (Arg::Uav, true) => l.SetComputeRootUnorderedAccessView(param, value),
                (Arg::Table, false) => l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Table, true) => l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Constants, _) => unreachable!("constants are set whole (Sent::constants)"),
            }
        }
    }

    /// Sets the constants `values`, the whole of root parameter `param`,
    /// unless the list has them there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; `values` covers
    /// the parameter.
    unsafe fn constants(&mut self, list: &HostList, compute: bool, param: u32, values: &[u32]) {
        use crate::tablefill::{N, add};
        if !compute && list.refuse("graphics root constants") {
            return;
        }
        let had = self.at(compute, param);
        if had.kind == Arg::Constants as u8 && had.words == values {
            add(N::RootConstantsSame, 1);
            return;
        }
        had.kind = Arg::Constants as u8;
        had.words.clear();
        had.words.extend_from_slice(values);
        add(N::RootConstants, 1);
        let (l, count) = (&list.list, values.len() as u32);
        // SAFETY: the caller's.
        unsafe {
            if compute {
                l.SetComputeRoot32BitConstants(param, count, values.as_ptr().cast(), 0);
            } else {
                l.SetGraphicsRoot32BitConstants(param, count, values.as_ptr().cast(), 0);
            }
        }
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// Records the expansion of a checked range of whole rectangles.
/// Returns false for a piece address with no live piece at recording time.
/// A piece read holds the pieces lock from the identity check through the
/// copy, so a piece released and reused before the submission feeds zeros,
/// not another owner's bytes. Port of larpcity larp aef59fad (#6285), GPL-3.0.
///
/// # Safety
/// The list must own writable scratch at `to` for twice `vertex_len` bytes
/// through every submission. A non-piece source must be a checked title buffer.
unsafe fn defer_rect_read(
    list: &HostList,
    from: u64,
    vertex_len: u64,
    to: usize,
    stride: usize,
    elements: Vec<(u32, u32)>,
) -> bool {
    let (from, piece) = crate::pieces::readable_piece(from, vertex_len, crate::pieces::Reader::Rects);
    if crate::pieces::holds(from, 1) {
        return false;
    }
    let (from, len) = (from as usize, vertex_len as usize);
    list.defer_host_read(from as *const u8, len, move || {
        // Wait for mapping changes before taking the pieces lock.
        let _mapped = crate::watch::title_memory_reading(from, len);
        // SAFETY: the caller checked the doubled size and owns the scratch through submission.
        let dst = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, len * 2) };
        if let Some(piece) = piece {
            // Deferred reads execute serially on the submitting thread. Grow its
            // snapshot outside STATE, then recheck ownership under the copy lock.
            thread_local! {
                static SNAPSHOT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            let copied = SNAPSHOT.with_borrow_mut(|src| {
                if src.len() < len {
                    // A stale or padded range must not grow the snapshot.
                    piece.with_source(from, len, || Some(()))?;
                    src.resize(len, 0);
                }
                piece.with_source(from, len, || {
                    crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), len).then_some(())
                })?;
                // Expansion only needs the snapshot, so release can proceed now.
                crate::primitive::expand_rects(&src[..len], dst, stride, &elements);
                Some(())
            });
            if copied.is_none() {
                dst.fill(0);
                crate::pieces::rects_gone();
            }
            return;
        }
        // SAFETY: the caller checked the title buffer and its mapping is held.
        let src = unsafe { std::slice::from_raw_parts(from as *const u8, len) };
        crate::primitive::expand_rects(src, dst, stride, &elements);
    });
    true
}

/// Whether a list can be built from the list before it: the layout, read
/// now, names the same entries in the same order (each its index and
/// class), and the list before holds a record for each. The last is the
/// list's own invariant, and a list that breaks it is built whole: a build
/// from it would read and write records it does not have.
fn names_the_same(entries: &[u32], before: &[u32], records: usize) -> bool {
    const SHAPE: u32 = crate::tablefill::INDEX | 3 << crate::tablefill::CLASS_SHIFT;
    entries.len() == before.len() && records == entries.len() && entries.iter().zip(before).all(|(e, old)| (e ^ old) & SHAPE == 0)
}

/// Whether the words of the list before, and the places of their entries,
/// are sized as a whole build sizes them for a table of `count` slots (a
/// word and a place for each slot, one of each for an empty table). A build
/// from the list before reads and writes both by an entry's index, so a
/// list whose sizes are others is built whole, as one short of records is.
fn sized_for(count: u32, words: usize, at: usize) -> bool {
    words == count.max(1) as usize && at == words
}

#[cfg(test)]
mod hold_once_tests {
    use super::{PassAsk, sorted_asks};

    #[test]
    fn copies_only_held_are_asked_nothing_and_the_others_in_their_order() {
        let kinds = [PassAsk::Held, PassAsk::Asked, PassAsk::Object, PassAsk::Held, PassAsk::Object, PassAsk::Asked];
        assert_eq!(sorted_asks(kinds.into_iter()), (vec![2, 4], vec![1, 5]));
        assert_eq!(sorted_asks([PassAsk::Held; 3].into_iter()), (vec![], vec![]));
    }

    /// The published spans hold their copies for whoever holds the spans,
    /// and the weak name of spans let go is no other spans' name.
    #[test]
    fn one_hold_of_the_spans_keeps_every_copy() {
        use std::sync::{Arc, Weak};
        let copies: Vec<Arc<u32>> = (0..4).map(Arc::new).collect();
        let spans: Arc<[(Arc<u32>, u64, u64)]> = copies.iter().map(|c| (c.clone(), 0, 1)).collect();
        let held: Box<dyn std::any::Any + Send> = Box::new(spans.clone());
        let name = Arc::downgrade(&spans);
        drop(spans);
        assert!(copies.iter().all(|c| Arc::strong_count(c) == 2));
        drop(held);
        assert!(copies.iter().all(|c| Arc::strong_count(c) == 1));
        let others: Arc<[(Arc<u32>, u64, u64)]> = copies.iter().map(|c| (c.clone(), 0, 1)).collect();
        assert!(!Weak::ptr_eq(&name, &Arc::downgrade(&others)));
    }
}

/// `LARP_CLEAR_USED`: a clear of the lists used only leaves what a clear of
/// all of them does.
#[cfg(test)]
mod clear_used_tests {
    use super::*;

    /// As a bind that builds the list there does.
    fn built(state: &mut State, at: At) {
        let b = state.built_mut(true, at);
        (b.made, b.idle, b.words) = (true, 0, vec![1, 2, 3]);
    }

    fn standing(state: &State) -> usize {
        state.table_slots.iter().flatten().map(|s| &s.built).chain(&state.persistent).filter(|b| b.made).count()
    }

    #[test]
    fn no_list_stands_after_either_clear_and_idle_ones_go_at_the_same_one() {
        let mut states = [State::default(), State::default()];
        // What the lists used are, from a small generator: the same for both.
        let mut seed = 7u32;
        for round in 0..200 {
            let mut uses = Vec::new();
            if round < 150 {
                for _ in 0..3 {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    uses.push(seed >> 16);
                }
            }
            for (state, used) in states.iter_mut().zip([false, true]) {
                for &u in &uses {
                    built(state, At::Persistent(u % 124));
                    state.set_table_noted(true, u % 9, 0x1000 + u64::from(u), Some(0x77));
                    built(state, At::Slot((u % 9) as u8));
                }
                assert_eq!(standing(state) == 0, uses.is_empty());
                state.clear_by(used);
                assert_eq!(standing(state), 0, "round {round}");
                assert!(state.table_slots.iter().flatten().all(|s| !s.set()));
            }
            let kept = |s: &State| s.persistent.iter().map(|b| b.words.capacity() != 0).collect::<Vec<_>>();
            assert_eq!(kept(&states[0]), kept(&states[1]), "round {round}");
        }
        assert!(states[1].persistent.iter().all(|b| b.words.capacity() == 0));
        assert!(states[1].ages.uses.is_empty());
    }

    #[test]
    fn bits_are_given_as_set() {
        let mut bits = Bits::default();
        for n in [3, 63, 64, 300, 0] {
            bits.set(n);
        }
        let mut at: Vec<_> = bits.iter().collect();
        at.sort_unstable();
        assert_eq!(at, [0, 3, 63, 64, 300]);
        bits.clear();
        assert_eq!(bits.iter().count(), 0);
    }

    /// The time of either clear, for a state that has lists of every
    /// persistent table and of 16 root slots, five of them used
    /// (`--ignored --nocapture`, a release build), the states cold.
    #[test]
    #[ignore = "a timing"]
    fn what_a_clear_costs() {
        eprintln!("a State is {} bytes, a HostList {}", size_of::<State>(), size_of::<HostList>());
        for used in [false, true, false, true] {
            let mut states: Vec<Box<State>> = (0..600).map(|_| Box::default()).collect();
            for state in &mut states {
                for i in 0..124 {
                    built(state, At::Persistent(i));
                }
                for s in 0..16 {
                    state.set_table_noted(true, s, 0x1000, Some(0x77));
                    built(state, At::Slot(s as u8));
                }
                state.clear_by(used);
            }
            let mut spent = [std::time::Duration::ZERO; 2];
            const ROUNDS: u32 = 10;
            for _ in 0..ROUNDS {
                for state in &mut states {
                    for i in 0..5 {
                        built(state, At::Persistent(i * 20));
                        state.set_table_noted(true, i, 0x1000, Some(0x77));
                        built(state, At::Slot(i as u8));
                    }
                }
                // The first clear of each state, and one more with nothing used since.
                for spent in &mut spent {
                    let from = std::time::Instant::now();
                    states.iter_mut().for_each(|s| s.clear_by(used));
                    *spent += from.elapsed();
                }
            }
            let each = |d: std::time::Duration| d.as_nanos() as f64 / f64::from(ROUNDS) / 600.0;
            eprintln!("used only {used}: a clear {:.0} ns, one of a clear state {:.0} ns", each(spent[0]), each(spent[1]));
        }
    }
}

#[cfg(test)]
mod names_the_same_tests {
    use super::{OWED, names_the_same, sized_for};
    use crate::tablefill::{CBV, CLASS_SHIFT, SRV, UAV};

    fn entry(k: u32, class: u32) -> u32 {
        k | class << CLASS_SHIFT
    }

    #[test]
    fn the_same_entries_with_a_record_each_carry() {
        let now = [entry(0, SRV), entry(1, SRV), entry(4, UAV), entry(7, CBV)];
        // (The list before keeps its entries' other bits: they are not the shape.)
        let before = [entry(0, SRV) | OWED, entry(1, SRV), entry(4, UAV) | 1 << 30, entry(7, CBV)];
        assert!(names_the_same(&now, &before, 4));
        assert!(names_the_same(&[], &[], 0));
    }

    #[test]
    fn another_index_class_or_length_does_not_carry() {
        let now = [entry(0, SRV), entry(1, SRV)];
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(2, SRV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(1, UAV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV)], 2));
    }

    /// larpcity/larp issue 3844: seven entries and seven before them, with
    /// six records, was built from the list before and wrote a seventh record.
    #[test]
    fn a_list_before_short_of_records_does_not_carry() {
        let now: Vec<u32> = (0..7).map(|k| entry(k, SRV)).collect();
        assert!(!names_the_same(&now, &now, 6));
        assert!(!names_the_same(&now, &now, 8));
        assert!(names_the_same(&now, &now, 7));
    }

    /// The words and the places are read and written by an entry's index
    /// in the same build: a list before whose sizes are not a whole build's
    /// for the table does not carry either.
    #[test]
    fn words_or_places_of_another_size_do_not_carry() {
        assert!(sized_for(7, 7, 7));
        assert!(sized_for(0, 1, 1));
        assert!(!sized_for(7, 6, 6));
        assert!(!sized_for(7, 8, 8));
        assert!(!sized_for(7, 7, 6));
        assert!(!sized_for(0, 0, 0));
    }
}

/// The view and sampler heaps among `heaps`, by kind ([`State::set_heaps`]).
pub(crate) fn heaps_of(heaps: &[This]) -> [usize; 2] {
    let mut sorted = [0; 2];
    for &h in heaps {
        if !h.is_null() {
            let samplers = crate::descriptor::heap(h).samplers();
            sorted[usize::from(samplers)] = h as usize;
        }
    }
    sorted
}

/// The render target views recorded at `handles`, those there are, into `out`.
pub(crate) fn target_records(handles: &[u64], out: &mut Vec<crate::descriptor::RtvRecord>) {
    for &h in handles {
        match crate::descriptor::rtv_record(h) {
            Some(record) => out.push(record),
            None => once!(
                handle = format_args!("{h:#x}"),
                "render target: no recorded view"
            ),
        }
    }
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        self.clear();
        self.pipeline = pipeline as usize;
    }

    /// What dropping it and taking `State::default()` did, keeping the
    /// containers' capacity (`crate::host::Reuse`): the dynamic slots given
    /// back first, as [`Drop`] does, then each field in the order of its
    /// declaration, the order they were dropped in (what the slots showed,
    /// `held`, the state's place in the order of lists and the root slots'
    /// copies, goes after the slots).
    pub(crate) fn clear(&mut self) {
        self.clear_by(clear_used());
    }

    /// [`State::clear`], of the lists used only with `used` ([`clear_used`]).
    fn clear_by(&mut self, used: bool) {
        use crate::host::Reuse;
        let State {
            last_bind,
            same,
            pipeline,
            resolved,
            heaps,
            graphics,
            compute,
            vertex,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            target_views,
            depth_view,
            viewports,
            scissors,
            blend,
            stencil,
            depth_bounds,
            fixed,
            fixed_held,
            half_target,
            quad_mask,
            quad_classed,
            quad_bits,
            meshvs_convertible,
            meshvs_draw,
            meshvs_pipeline,
            meshvs_taken,
            meshvs_input,
            feed_count,
            feed_call,
            feed_seen,
            multidraw,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline,
            host_bias,
            host_roots,
            sent: _,
            host_heaps,
            heap_tables,
            dynamic,
            held,
            live,
            seen,
            root_uav_slots,
            table_slots,
            persistent,
            persistent_used,
            ages,
            lent: _,
            singles,
            list_views,
            tables_gone,
            upload_blocks,
            part,
            scratch,
            memo,
            input_vertex,
            input_index,
            input_copies,
        } = self;
        for &(heap, first, n) in dynamic.iter() {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        *last_bind = 0;
        same.clear();
        *pipeline = 0;
        resolved.forget();
        *heaps = [0; 2];
        graphics.reuse();
        compute.reuse();
        *vertex = [VertexView::default(); 32];
        *index = IndexView::default();
        targets.reuse();
        *depth = 0;
        *targets_key = 0;
        *depth_state = 0;
        *targets_noted = None;
        *topology = 0;
        *topology_set = false;
        target_handles.reuse();
        *depth_handle = 0;
        *targets_set = false;
        target_views.reuse();
        *depth_view = None;
        viewports.reuse();
        scissors.reuse();
        *blend = None;
        *stencil = None;
        *depth_bounds = None;
        fixed.clear();
        fixed_held.reuse();
        *half_target = false;
        *quad_mask = None;
        *quad_classed = None;
        *quad_bits = 0;
        *meshvs_convertible = false;
        *meshvs_draw = 0;
        *meshvs_pipeline = 0;
        *meshvs_taken = None;
        meshvs_input.forget();
        *feed_count = None;
        *feed_call = None;
        *feed_seen = None;
        *multidraw = None;
        #[cfg(feature = "diagnostics")]
        {
            *quad_unused = false;
        }
        #[cfg(feature = "diagnostics")]
        views.reuse();
        *host_pipeline = 0;
        *host_bias = None;
        *host_roots = [0; 2];
        *host_heaps = [0; 2];
        *heap_tables = [(0, 0, [0; 2], 0); 2];
        dynamic.reuse();
        held.reuse();
        live.end();
        seen.clear();
        root_uav_slots.reuse();
        // (Kept with their vectors' room: a list reset forgets them.)
        if used {
            table_slots.iter_mut().flatten().filter(|s| s.set()).for_each(SlotTable::forget);
            ages.clear(persistent_used.iter().inspect(|&i| persistent[i].made = false));
            while let Some(i) = ages.idle() {
                *persistent[i] = Built::default();
            }
        } else {
            table_slots.iter_mut().flatten().for_each(SlotTable::forget);
            for b in persistent.iter_mut() {
                b.made = false;
                if b.idle < IDLE_RESETS {
                    b.idle += 1;
                } else if b.words.capacity() != 0 {
                    **b = Built::default();
                }
            }
        }
        persistent_used.clear();
        singles.0 = 0;
        singles.1.reuse();
        list_views.reuse();
        *tables_gone = false;
        upload_blocks.reuse();
        *part = 0;
        scratch.clear();
        memo.end();
        *input_vertex = None;
        *input_index = None;
        input_copies.clear();
    }

    /// The list handed `[at, at + len)` out to the title (`list.rs`,
    /// `allocate_upload`).
    pub(crate) fn upload_block(&mut self, at: u64, len: u64) {
        if len > 0 {
            self.upload_blocks.push(UploadBlock { start: at, len, copy: None });
        }
    }

    /// Whether `address` lies in a block the list handed out.
    fn in_upload_block(&self, address: u64) -> bool {
        self.upload_blocks.iter().any(|b| b.start <= address && address - b.start < b.len)
    }

    /// For a root view at `address` inside a block the list handed out:
    /// the offset of `address` in `list`'s upload memory that holds the
    /// block's bytes, and its host GPU address (no hold of the buffer taken
    /// per view: the block keeps it; skuza-oss/vodka fd38bcce). The bytes
    /// are filled when the list is submitted, once per block and host list.
    fn upload_view(&mut self, list: &HostList, address: u64) -> Option<(u64, u64)> {
        let block = self.upload_blocks.iter_mut().find(|b| b.start <= address && address - b.start < b.len)?;
        if block.copy.is_none() {
            let (buffer, offset, gpu, to) = list.scratch_view(block.len)?;
            list.defer_fill(to, block.start as *const u8, block.len as usize, crate::host::StepFrom::FillUpload);
            block.copy = Some((buffer.to_owned(), offset, gpu));
        }
        let (_, offset, gpu) = block.copy.as_ref()?;
        let into = address - block.start;
        #[cfg(feature = "diagnostics")]
        {
            UPLOAD_VIEWS[0].fetch_add(1, Ordering::Relaxed);
            UPLOAD_VIEWS[1].fetch_add(block.len - into, Ordering::Relaxed);
        }
        Some((offset + into, gpu + into))
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        self.flush_multidraw(list);
        self.topology = topology;
        self.topology_set = true;
        // (`LARP_MESHVS=1`: the list's topology is the title's from here, not a vertex form's)
        self.meshvs_input.forget();
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, "topology: a console topology is drawn as a triangle list");
                4
            }
            t => t,
        };
        // (A compute list has no input assembler: `LARP_ASYNC_COMPUTE=1`.)
        if list.compute() || self.same_state(list, crate::samestate::Set::Topology(host as i32)) {
            return;
        }
        // SAFETY: an open list.
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    /// `LARP_GPU_SAME_STATE_ONCE` ([`crate::samestate`]): whether `set`
    /// equals what the host list was last given of its kind and is left
    /// out. With the switch unset, false and nothing else. While the list
    /// holds the state of the pass that draws a depth plane's twin
    /// (`HostList::pass_state_pending`), nothing of what it had is known.
    fn same_state(&mut self, list: &HostList, set: crate::samestate::Set) -> bool {
        if !crate::samestate::on() {
            return false;
        }
        if list.pass_state_pending() {
            self.fixed.forget();
        }
        self.fixed.left_out(list.id(), set)
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
        self.resolved.forget();
        // A pipeline set puts its own sample mask back on the four pixels of
        // the quad.
        #[cfg(feature = "diagnostics")]
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::ResetUnused, 1);
        }
        self.quad_mask = None;
        self.quad_classed = None;
    }

    /// The title's quad sample mask (slot 142, vt+0x470): sixteen bits of
    /// sample enables for each pixel of a 2 x 2 quad, from the low bits up the
    /// pixels at (x even, y even), (x odd, y even), (x even, y odd) and (x odd,
    /// y odd) of the window. In place of the pipeline's sample mask until the
    /// next pipeline set. (The order of the four is inferred from the
    /// hardware's layout of these masks, not read in code.)
    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        self.quad_mask = Some(mask);
        self.quad_classed = None;
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Set, 1);
            if mask != u64::MAX {
                quad_count(QuadN::SetOther, 1);
                self.quad_unused = true;
            }
            quad_value_seen(mask);
        }
    }

    /// What the quad sample mask does to a draw with `p`.
    fn quad_class(&mut self, p: &HostPipeline) -> Quad {
        let Some(mask) = self.quad_mask else {
            return Quad::Whole;
        };
        // The mask and the pipeline's samples and sample mask say it all: kept
        // until the title sets either.
        let key = std::ptr::from_ref(p) as usize;
        if let Some((k, class)) = self.quad_classed
            && k == key
        {
            return class;
        }
        let class = Self::quad_class_of(mask, p);
        self.quad_classed = Some((key, class));
        class
    }

    fn quad_class_of(mask: u64, p: &HostPipeline) -> Quad {
        // Only the target's samples count: bit 0 alone for one sample.
        let all = if p.samples >= 16 { 0xffff } else { (1u32 << p.samples) - 1 };
        let fields = [0, 1, 2, 3].map(|i| (mask >> (16 * i)) as u32 & all);
        if fields.iter().all(|&f| f == p.sample_mask & all) {
            return Quad::Whole;
        }
        let pixels = fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i);
        Quad::Pixels(pixels, fields.iter().any(|&f| f != 0 && f != all))
    }

    /// Whether quad sample mask `mask` leaves a draw with `p` as the
    /// pipeline's own sample mask has it (no variant, nothing left out).
    pub(crate) fn quad_whole(mask: u64, p: &HostPipeline) -> bool {
        matches!(Self::quad_class_of(mask, p), Quad::Whole)
    }

    /// A draw with the bound pipeline whose quad sample mask enables no pixel
    /// and whose first stage stores nothing: it is not recorded (no pixel of
    /// it exists, and its vertices leave nothing behind).
    fn masked_out(&mut self) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let out = matches!(self.quad_class(p), Quad::Pixels(0, _))
            && !p.stages.first().is_some_and(|s| s.translated().stores || s.translated().stores_images);
        #[cfg(feature = "diagnostics")]
        if out {
            quad_count(QuadN::Skipped, 1);
            self.quad_used();
        }
        out
    }

    /// The host pipeline a draw with `p`, the bound pipeline's, runs with:
    /// its quad mask variant (`crate::pipeline::quad_pipeline`) when the quad
    /// sample mask leaves out pixels of the quad, with their bits for its
    /// pixel stage; `p` itself otherwise, and while the variant is being made
    /// or when it cannot be (drawn whole, as without the mask).
    fn quad_pipeline<'p>(&mut self, p: &'p HostPipeline) -> &'p HostPipeline {
        #[cfg(feature = "diagnostics")]
        if self.quad_mask.is_some() {
            self.quad_used();
        }
        let Quad::Pixels(pixels, _partial) = self.quad_class(p) else {
            return p;
        };
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Pixels0 as usize + pixels.count_ones() as usize, 1);
            if _partial {
                quad_count(QuadN::Partial, 1);
            }
        }
        match crate::pipeline::quad_pipeline(self.pipeline as This) {
            // (the same geometry stage, or none, as the draw was checked for)
            Some(v) if v.rects == p.rects && v.mesh == p.mesh => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Variant, 1);
                self.quad_bits = pixels;
                v
            }
            _ => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Whole, 1);
                p
            }
        }
    }

    /// Diagnostics: a draw used the quad sample mask set last.
    #[cfg(feature = "diagnostics")]
    fn quad_used(&mut self) {
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::UsedSets, 1);
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = heaps_of(heaps);
    }

    /// [`State::set_heaps`] with the heaps already sorted ([`heaps_of`]).
    pub(crate) fn set_heaps_sorted(&mut self, heaps: [usize; 2]) {
        self.heaps = heaps;
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    /// The title binds the view table at `handle` at root parameter `slot`:
    /// the slot takes what describes it (`crate::tablefill`). A table the
    /// thread has just filled is a new table with that fill's layout,
    /// whatever the slot had. With no fill before it, the address the slot
    /// had last is the table it had (the title binds a table again with no
    /// fill only within the list it filled it in) and nothing changes;
    /// another address is a persistent table's or nothing described it,
    /// and a slot nothing described asks again at its next bind (the
    /// persistent tables are read once the title has made them).
    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        self.set_table_noted(compute, slot, handle, crate::tablefill::noted(handle));
    }

    /// [`State::set_table`] with the calling thread's note of its last fill
    /// already taken (`crate::tablefill::noted`, a thread's own): for a bind
    /// recorded on another thread than the title's (`crate::list` `defer`).
    pub(crate) fn set_table_noted(&mut self, compute: bool, slot: u32, handle: u64, noted: Option<u64>) {
        let slots = &mut self.table_slots[usize::from(compute)];
        let s = slot as usize;
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        if let Some(layout) = noted {
            // (Whether the list of the fill before stands: a build from it.)
            at.built.prior = at.built.made;
            (at.table, at.described, at.built.made) = (handle, Described::Transient(layout), false);
        } else if at.table != handle || at.described == Described::None {
            (at.table, at.described, at.built.made) = (handle, crate::tablefill::unfilled(handle), false);
        }
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        // Equal views keep the host input already set (`LARP_OPT_STATE_DEDUP`, upstream 5c43fe6).
        if crate::perf_flags::opt_state_dedup() {
            let mut changed = false;
            for (i, v) in views.iter().enumerate() {
                if let Some(slot) = self.vertex.get_mut(start as usize + i)
                    && !vertex_view_eq(*slot, *v)
                {
                    *slot = *v;
                    changed = true;
                }
            }
            if changed {
                self.input_vertex = None;
            }
            return;
        }
        self.input_vertex = None;
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                *slot = *v;
            }
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        let default = VertexView::default();
        if crate::perf_flags::opt_state_dedup() {
            let mut changed = false;
            for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
                if !vertex_view_eq(*slot, default) {
                    *slot = default;
                    changed = true;
                }
            }
            if changed {
                self.input_vertex = None;
            }
            return;
        }
        self.input_vertex = None;
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            *slot = default;
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let next = view.copied().unwrap_or_default();
        if crate::perf_flags::opt_state_dedup() && index_view_eq(self.index, next) {
            return;
        }
        self.input_index = None;
        self.index = next;
    }

    /// Render targets and depth, set on the host list at once.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        self.flush_multidraw(list);
        if crate::host::host().is_none() {
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        target_records(handles, &mut self.target_views);
        self.depth_view = crate::descriptor::dsv_record(depth);
        self.targets_recorded(list);
    }

    /// [`State::set_targets`] with the views the handles named when the title
    /// set them, read then ([`target_records`]): the title may write other
    /// views at those handles before a later thread records the set
    /// (`crate::list` `defer`).
    pub(crate) fn set_targets_records(
        &mut self,
        list: &HostList,
        handles: &[u64],
        depth: u64,
        views: &[crate::descriptor::RtvRecord],
        depth_view: Option<crate::descriptor::RtvRecord>,
    ) {
        self.flush_multidraw(list);
        if crate::host::host().is_none() {
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        self.target_views.extend_from_slice(views);
        self.depth_view = depth_view;
        self.targets_recorded(list);
    }

    fn targets_recorded(&mut self, list: &HostList) {
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list);
        // The colour before transparency, for DLSS Ray Reconstruction.
        if self.targets.len() == 1 && self.depth != 0 && crate::rr::taking_before_transparency() {
            crate::rr::before_transparency(list, self.targets[0], self.depth);
        }
    }

    /// The targets the title set last, set on `list`: host views of the
    /// views its handles named then.
    fn targets_viewed(&mut self, list: &HostList) {
        let Some(host) = crate::host::host() else {
            return;
        };
        if list.refuse("render targets") {
            return;
        }
        if crate::samestate::on() {
            if self.target_views.len() <= TARGETS_MOST {
                self.targets_viewed_once(list, host);
                return;
            }
            // More than the host binds: set as before, and what the list
            // has is not known.
            self.fixed.forget();
        }
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.targets.clear();
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        let mut first = None;
        for record in &self.target_views {
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    rtvs.push(host.rtv(rtvs.len() as u32, None, Some(&desc)));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            first = first.or(Some(texture));
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            rtvs.push(host.rtv(rtvs.len() as u32, Some(texture), record.desc().as_ref()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let mut depth_texture = None;
        let dsv = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            depth_texture = Some(texture);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some(host.dsv(texture, record.depth_desc().as_ref()))
        });
        self.targets_half(list, first, depth_texture);
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        self.scratch.rtvs = rtvs;
    }

    /// [`State::targets_viewed`] under `LARP_GPU_SAME_STATE_ONCE`: the
    /// targets are found and noted as there, and the host views are made
    /// and set only where they are not the ones the host list was last
    /// given ([`State::same_state`]): the same textures (by their host
    /// interfaces, held from that set on) and descriptions in the same
    /// slots. The views are made after the textures are found, in the same
    /// order and slots as there, and the list is given the same call.
    fn targets_viewed_once(&mut self, list: &HostList, host: &crate::host::Host) {
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.targets.clear();
        let mut views: [(Option<&ID3D12Resource>, Option<D3D12_RENDER_TARGET_VIEW_DESC>); TARGETS_MOST] =
            [(None, None); TARGETS_MOST];
        let mut keys: [crate::samestate::View; TARGETS_MOST] = [(0, None); TARGETS_MOST];
        let mut n = 0;
        for record in &self.target_views {
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view takes its slot (as in `targets_viewed`).
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    views[n] = (None, Some(desc));
                    keys[n] = (0, Some(view_words(&desc)));
                    n += 1;
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            let desc = record.desc();
            views[n] = (Some(texture), desc);
            keys[n] = (texture.as_raw() as usize, desc.as_ref().map(view_words));
            n += 1;
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let depth = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            let desc = record.depth_desc();
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, desc.as_ref());
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some((texture, desc))
        });
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        self.targets_half(list, views[..n].iter().find_map(|v| v.0), depth.map(|d| d.0));
        let depth_key = depth.as_ref().map(|(texture, desc)| (texture.as_raw() as usize, desc.as_ref().map(view_words)));
        if self.same_state(list, crate::samestate::Set::Targets(&keys[..n], depth_key)) {
            return;
        }
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        for (texture, desc) in &views[..n] {
            rtvs.push(host.rtv(rtvs.len() as u32, *texture, desc.as_ref()));
        }
        let dsv = depth.as_ref().map(|(texture, desc)| host.dsv(texture, desc.as_ref()));
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        self.scratch.rtvs = rtvs;
        self.fixed_held.clear();
        let named = views[..n].iter().filter_map(|v| v.0).chain(depth.map(|d| d.0));
        self.fixed_held.extend(named.map(|t| HeldResource(t.clone())));
    }

    /// The title bound targets, the first colour one's host texture `first`
    /// and the depth one's `depth`: while the first is a halved interface
    /// target (`crate::ui_half`), the host list is given the title's
    /// viewports and scissors halved.
    fn targets_half(
        &mut self,
        list: &HostList,
        first: Option<&ID3D12Resource>,
        depth: Option<&ID3D12Resource>,
    ) {
        let half = first.is_some_and(crate::ui_half::is_halved);
        crate::ui_half::bound(half, first.is_some(), depth);
        if half == self.half_target {
            return;
        }
        self.half_target = half;
        if !self.viewports.is_empty() {
            self.give_viewports(list);
        }
        if !self.scissors.is_empty() {
            self.give_scissors(list);
        }
    }

    /// The viewports the title set, as the host list is given them: halved
    /// for a halved target ([`State::targets_half`]).
    fn give_viewports(&mut self, list: &HostList) {
        let title = std::mem::take(&mut self.viewports);
        let mut halved = [D3D12_VIEWPORT::default(); 16];
        let given: &[D3D12_VIEWPORT] = if self.half_target {
            let n = title.len().min(halved.len());
            for (to, v) in halved.iter_mut().zip(&title) {
                *to = crate::ui_half::viewport(v);
            }
            &halved[..n]
        } else {
            &title
        };
        if !self.same_state(list, crate::samestate::Set::Viewports(given)) {
            crate::draw::viewports(list, given);
        }
        self.viewports = title;
    }

    /// As [`State::give_viewports`], the scissors.
    fn give_scissors(&mut self, list: &HostList) {
        let title = std::mem::take(&mut self.scissors);
        let mut halved = [RECT::default(); 16];
        let given: &[RECT] = if self.half_target {
            let n = title.len().min(halved.len());
            for (to, r) in halved.iter_mut().zip(&title) {
                *to = crate::ui_half::scissor(r);
            }
            &halved[..n]
        } else {
            &title
        };
        if !self.same_state(list, crate::samestate::Set::Scissors(given)) {
            crate::draw::scissors(list, given);
        }
        self.scissors = title;
    }

    /// The bound targets for a zone's name (`crate::cardzones`): the size
    /// of the first one's texture (the depth texture's with none), and how
    /// many there are.
    fn targets_name(&self) -> std::borrow::Cow<'static, str> {
        let first = self.targets.first().copied().or((self.depth != 0).then_some(self.depth));
        let Some(texture) = first.and_then(|t| crate::resource::host_resource(t as crate::object::This)) else {
            return "draws, no target".into();
        };
        // SAFETY: a live host texture.
        let desc = unsafe { texture.GetDesc() };
        let depth = if self.depth != 0 { " and depth" } else { "" };
        match self.targets.len() {
            0 => format!("draws {}x{}, depth only", desc.Width, desc.Height).into(),
            1 => format!("draws {}x{}, 1 target{depth}", desc.Width, desc.Height).into(),
            n => format!("draws {}x{}, {n} targets{depth}", desc.Width, desc.Height).into(),
        }
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    /// (Each passed only if it is not what the host list has, under
    /// `LARP_GPU_SAME_STATE_ONCE`: [`State::same_state`].)
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        self.flush_multidraw(list);
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        self.give_viewports(list);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        self.flush_multidraw(list);
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        self.give_scissors(list);
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        self.flush_multidraw(list);
        self.blend = factor.copied();
        if !self.same_state(list, crate::samestate::Set::Blend(factor)) {
            crate::draw::blend_factor(list, factor);
        }
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        self.flush_multidraw(list);
        self.stencil = Some(reference);
        if !self.same_state(list, crate::samestate::Set::Stencil(reference)) {
            crate::draw::stencil_ref(list, reference);
        }
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        self.flush_multidraw(list);
        self.depth_bounds = Some([min, max]);
        if !self.same_state(list, crate::samestate::Set::DepthBounds(min, max)) {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// Work of the layer's recorded on the host list set its own compute root signature and
    /// pipeline (`crate::rt`): the next dispatch sets the title's again.
    pub(crate) fn host_compute_lost(&mut self) {
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the lists that name
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list has run or is reset.
    pub(crate) fn replay(&mut self, list: &HostList) {
        crate::cardzones::own(list, crate::cardzones::START);
        self.part += 1;
        for block in &mut self.upload_blocks {
            block.copy = None;
        }
        self.set_again(list);
    }

    /// Something not of ours recorded into `list` and left it in a state of
    /// its own (NGX, `crate::dlss`): as for a new list ([`Self::replay`]),
    /// the next draw or dispatch sets the heaps, root signatures and
    /// pipeline, and the fixed-function state the title set is set again.
    pub(crate) fn after_foreign(&mut self, list: &HostList) {
        self.set_again(list);
    }

    /// The host list has none of the state the title set: the pipeline, root
    /// signatures and heaps are set by the next bind, the rest here.
    fn set_again(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.input_vertex = None;
        self.input_index = None;
        self.meshvs_input.forget();
        // Nothing of what the list had is known (`crate::samestate`): each
        // set below is passed, and what the list has from here.
        self.fixed.forget();
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        if list.compute() {
            // (A compute list has no targets and no fixed-function state.)
        } else if self.targets_set {
            self.targets_viewed(list);
        } else if !self.same_state(list, crate::samestate::Set::Targets(&[], None)) {
            // The title set none: none of ours stays set (the depth target
            // of the pass that draws a twin into its depth plane).
            // SAFETY: an open list.
            unsafe { list.list.OMSetRenderTargets(0, None, false, None) };
        }
        if !self.viewports.is_empty() {
            self.give_viewports(list);
        }
        if !self.scissors.is_empty() {
            self.give_scissors(list);
        }
        if let Some(factor) = self.blend
            && !self.same_state(list, crate::samestate::Set::Blend(Some(&factor)))
        {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil
            && !self.same_state(list, crate::samestate::Set::Stencil(reference))
        {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds
            && !self.same_state(list, crate::samestate::Set::DepthBounds(min, max))
        {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table: outside the bound heaps, read as 0"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "root argument: a shader reads one the title did not set, it reads 0"
                );
                0
            }
        }
    }

    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    /// A user-data dword the host computes for a translated shader
    /// (`larp_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use larp_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
            USER_ZERO,
        };
        // Set between the parts of a large dispatch (`group_base`).
        if kind == USER_GROUP_BASE {
            return 0;
        }
        // Added to the row of every other user-data read (`USER_ZERO`, #2811).
        if kind == USER_ZERO {
            return 0;
        }
        // The pixels of the quad the draw enables ([`State::quad_pipeline`]).
        if kind == USER_QUAD_MASK {
            return self.quad_bits;
        }
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_VIEW_BIAS {
            // ([`view_bias`]; a bind takes it with the list's memo,
            // `State::bind`.)
            return view_bias(self.roots_ref(compute), &self.upload_blocks, slot, |a| crate::shadow::find(a, 1));
        }
        if kind.wrapping_sub(larp_shader::emit::sites::USER_RTAS) < u32::from(larp_shader::emit::sites::RTAS_VIEWS) {
            // The host structure view a ray query traces (`bind` binds it); the shader
            // does not read the dword.
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "host value: a shader reads one this build does not know, it reads 0");
            return 0;
        }
        // The title address of the buffer view at that dword of the table,
        // or of the ray-tracing structure a view names (the passes that walk
        // structures read the view's address dwords as numbers).
        let view = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let address = view
            .as_ref()
            .and_then(|view| {
                crate::descriptor::host::buffer_range(view)
                    .map(|range| range.0)
                    .or_else(|| crate::bvh::structure_view(view))
            })
            .unwrap_or(0);
        if address == 0 {
            once!(slot, dword, view = ?view, "buffer view address: a shader takes it of a view that is not there, it reads 0");
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages of the root views the list has set made ready.
    fn memory_ready(
        &mut self,
        list: &HostList,
        compute: bool,
        writes: bool,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let mut addresses = std::mem::take(&mut self.scratch.addresses);
        let mut constants = std::mem::take(&mut self.scratch.constants);
        addresses.clear();
        constants.clear();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address, _) => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        let ready = crate::memory::ready(list, heap, &addresses, &constants, writes);
        self.scratch.addresses = addresses;
        self.scratch.constants = constants;
        ready
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// The limit-study probe's bits (`crate::perfprobe`) for a host draw or dispatch call of the
    /// bound pipeline that is about to be made, counted under the census.
    #[inline]
    fn probe_call(&self, kind: u8, work: u64) -> u8 {
        if crate::perfprobe::census() {
            crate::pipeline::census(self.pipeline as This, kind, work);
        }
        if crate::perfprobe::active() { crate::pipeline::probe(self.pipeline as This, kind) } else { 0 }
    }

    /// Makes a host draw call as the probe's `bits` say: not at all (`idle`), under an empty
    /// scissor rectangle (`cut`), twice (`twice`). With no bits: the call.
    #[inline]
    fn probed(&self, list: &HostList, bits: u8, call: impl Fn()) {
        use crate::perfprobe::{CUT, IDLE, TWICE};
        if bits & IDLE != 0 {
            return;
        }
        if bits & CUT != 0 {
            scissors(list, &[RECT::default()]);
        }
        call();
        if bits & TWICE != 0 {
            call();
        }
        if bits & CUT != 0 {
            if self.half_target {
                let halved: Vec<RECT> = self.scissors.iter().map(crate::ui_half::scissor).collect();
                scissors(list, &halved);
            } else {
                scissors(list, &self.scissors);
            }
        }
    }

    /// The host pipeline of the pipeline the title set last (`crate::pipeline::host_pipeline`):
    /// asked at every call, or with `LARP_PIPELINE_ONCE=1` once for a set and frame.
    #[inline]
    fn bound_pipeline<'p>(&mut self) -> Option<&'p HostPipeline> {
        let this = self.pipeline;
        if !crate::smallcpu::pipeline_once() {
            return crate::pipeline::host_pipeline(this as This);
        }
        // SAFETY: a made pipeline the heap cap releases (`LARP_PIPELINE_HEAP_CAP`) was not
        // drawn with for frames, and what is kept was asked for in this one; without the cap a
        // made pipeline lives as long as its title pipeline, which the title keeps while a list
        // it records has it set.
        unsafe { self.resolved.get((this, crate::frame::current(), false), || crate::pipeline::host_pipeline(this as This)) }
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        if probe_no_draws() || crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        if crate::perfprobe::active()
            && crate::pipeline::probe(self.pipeline as This, u8::from(mesh)) & crate::perfprobe::DROP != 0
        {
            return false;
        }
        let Some(p) = ({ let _s = crate::submitzones::slow("prepare: host_pipeline"); self.bound_pipeline() }) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, "draw: a draw or mesh dispatch with another kind of pipeline is dropped");
            return false;
        }
        if p.rects != crate::pipeline::host::RectMode::None && self.topology != RECTANGLES {
            // Its geometry stage or zero-GS rect VS would turn each triangle into a rectangle.
            once!("rectangle pipeline: drawn with another topology");
        }
        let own = p;
        let p = { let _s = crate::submitzones::slow("prepare: quad_pipeline"); self.quad_pipeline(p) };
        // (`LARP_MESHVS=1`: a mesh call's vertex-form variant in place of its mesh pipeline)
        let p = if mesh && crate::meshvs::on() { self.meshvs_form(list, own, p) } else { p };
        // (never true with the switch off: the title's topology back before its draw)
        if !mesh && self.meshvs_input.give_back() && self.topology_set {
            self.set_topology(list, self.topology);
        }
        if !{ let _s = crate::submitzones::slow("prepare: bind"); self.bind(list, p, false) } {
            return false;
        }
        if !{ let _s = crate::submitzones::slow("prepare: input_buffers"); self.input_buffers(list, p.slots, indexed) } {
            return false;
        }
        { let _s = crate::submitzones::slow("prepare: targets_used"); self.targets_used(list); }
        // The G-buffer's targets, for DLSS Ray Reconstruction's guides.
        if crate::pipeline::rr_role(self.pipeline as This) == crate::rr::GBUFFER {
            crate::rr::gbuffer_drawn(&self.target_views, self.depth);
        }
        #[cfg(feature = "diagnostics")]
        {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        true
    }

    /// The vertex buffers the pipeline's input layout reads (`slots`) and,
    /// for an indexed draw, the index buffer, on the host list, each brought
    /// up to date when the list is submitted. Recorded where the title set
    /// them anew or what a recording rests on moved ([`InputKey`]); a draw
    /// that finds both as recorded notes its use of the copies and records
    /// nothing. False if the index buffer has no host copy (the draw is
    /// dropped).
    fn input_buffers(&mut self, list: &HostList, slots: u32, indexed: bool) -> bool {
        if list.refuse("vertex or index buffers") {
            return false;
        }
        let l = &list.list;
        // Before the finds: a change they do not see moves the count after.
        let at = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
        let vertex_key = (at.0, at.1, at.2, slots);
        let index_key = (at.0, at.1, at.2, 0);
        let vertex_stands = self.input_vertex == Some(vertex_key);
        let index_stands = !indexed || self.input_index == Some(index_key);
        // What stands: its copies' use noted.
        for (index, shadow, address, len) in &self.input_copies {
            let (stands, who) = if *index { (indexed && index_stands, Who::Index) } else { (vertex_stands, Who::Vertex) };
            if stands {
                shadow.used_by(list, *address, *len, Ask::sized(who, *len));
            }
        }
        #[cfg(feature = "diagnostics")]
        INPUT_SETS[usize::from(vertex_stands && index_stands)].fetch_add(1, Ordering::Relaxed);
        if !vertex_stands {
            self.input_vertex = None;
            self.input_copies.retain(|c| c.0);
            // Whether every slot the layout reads got its host copy (one
            // without is asked again by the next draw).
            let mut whole = true;
            let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
            let mut count = 0;
            for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
                if slots & 1 << slot == 0 {
                    continue;
                }
                count = slot + 1;
                if v.address == 0 || v.size == 0 {
                    continue;
                }
                let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Vertex) else {
                    whole = false;
                    continue;
                };
                let size = backed_view_size(v.size, shadow.left(v.address));
                if size == 0 {
                    // No bytes of the copy at the address: left unbound, asked again by the next
                    // draw.
                    once!("vertex buffer view: left unbound, its host copy has no bytes at the view's address");
                    whole = false;
                    continue;
                }
                if size < v.size {
                    once!("vertex buffer view: cut to the bytes its host copy has");
                }
                shadow.refresh(list, v.address, u64::from(size), Ask::sized(Who::Vertex, u64::from(size)));
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: size,
                    StrideInBytes: v.stride,
                };
                self.input_copies.push((false, shadow, v.address, u64::from(size)));
            }
            // SAFETY: an open list; the views name live host buffers.
            unsafe {
                if count > 0 {
                    l.IASetVertexBuffers(0, Some(&views[..count]));
                }
            }
            if whole {
                self.input_vertex = Some(vertex_key);
            }
        }
        if !index_stands {
            self.input_index = None;
            self.input_copies.retain(|c| !c.0);
            let v = self.index;
            let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Index) else {
                return false;
            };
            // An indexed draw needs its index buffer, so a copy with no bytes there drops the draw
            // (a vertex slot, above, is left unbound).
            let Some(size) = index_view_size(v.size, shadow.left(v.address)) else {
                once!("index buffer view: dropped the draw, its host copy has no bytes at the view's address");
                return false;
            };
            if size < v.size {
                once!("index buffer view: cut to the bytes its host copy has");
            }
            shadow.refresh(list, v.address, u64::from(size), Ask::sized(Who::Index, u64::from(size)));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: size,
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
            self.input_copies.push((true, shadow, v.address, u64::from(size)));
            self.input_index = Some(index_key);
        }
        true
    }

    /// The render targets and the depth texture noted as the draw uses
    /// them (`HostList::uses`: the title's barriers have them in the
    /// layouts it needs), unless the list's last uses are as the last note
    /// of these targets left them.
    fn targets_used(&mut self, list: &HostList) {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth == 0 { 0 } else { self.depth_state };
        if self.targets_noted == Some((list.uses_key(), depth_state)) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::TARGETS_SKIPPED, 1);
                self.check_targets(list, RENDER_TARGET, depth_state);
            }
            return;
        }
        for &t in &self.targets {
            crate::list::uses(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            crate::list::uses(list, self.depth as This, depth_state);
        }
        self.targets_noted = Some((list.uses_key(), depth_state));
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::TARGETS_NOTED, 1);
    }

    /// Diagnostics builds, at skipped notes: each target and the
    /// depth texture looked up in the list's last uses; one whose last use
    /// is another than the draw's counted, the first 16 said.
    #[cfg(feature = "diagnostics")]
    fn check_targets(&self, list: &HostList, target_state: u32, depth_state: u32) {
        use crate::descriptor::host::drawstat;
        let wanted = self
            .targets
            .iter()
            .map(|&t| (t, target_state))
            .chain((self.depth != 0).then_some((self.depth, depth_state)));
        for (t, state) in wanted {
            let Some(copy) = crate::resource::host_copy_made(t as This) else { continue };
            drawstat::add(drawstat::TARGETS_COMPARED, 1);
            let want = crate::host::use_class(crate::host::legal_for(copy.flags(), state));
            let found = list.last_use(&copy);
            if found == Some(want) {
                continue;
            }
            drawstat::add(drawstat::TARGETS_DIFFERENT, 1);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    texture = format_args!("{t:#x}"),
                    wanted = format_args!("{want:#x}"),
                    found = ?found,
                    key = ?list.uses_key(),
                    "bind path check: a draw skipped the note of its targets with a target last used otherwise (the \
                     first 16 are said)"
                );
            }
        }
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    /// [`State::last_bind`] of this bind.
    fn bind_key(&self, list: &HostList, p: &HostPipeline, compute: bool) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (std::ptr::from_ref(list) as usize, p.pso.as_raw() as usize, compute, self.heaps).hash(&mut h);
        for r in if compute { &self.compute } else { &self.graphics } {
            match r {
                Root::None => 0u8.hash(&mut h),
                Root::Table(t) => (1u8, t).hash(&mut h),
                Root::Constants(c) => (2u8, c).hash(&mut h),
                Root::View(a, s) => (3u8, a, s).hash(&mut h),
            }
        }
        h.finish()
    }

    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let _zone = larp_tracy::zone_fine!("draw: bind (pipeline, roots, tables)");
        // (A compute list draws nothing: `LARP_ASYNC_COMPUTE=1`.)
        if !compute && list.refuse("a draw") {
            return false;
        }
        // The pass that gave a depth plane what shaders wrote to its twin
        // (`HostList::twin_out`) left the list with state of its own.
        if list.pass_state_left() {
            self.set_again(list);
        }
        if compute || crate::cardzones::draws_by_pipeline() {
            crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
        } else {
            crate::cardzones::mark(list, self.targets_key | 2, || self.targets_name());
        }
        if crate::submitzones::record_on() {
            let key = self.bind_key(list, p, compute);
            crate::submitzones::bind_seen(key == self.last_bind);
            self.last_bind = key;
        }
        let count_same = crate::bindsame::on();
        if count_same {
            self.same.begin(list.id());
            let mask = crate::bindsame::take_mask();
            if crate::bindsame::compares(list.id()) {
                let roots = self.root_numbers(p, compute);
                self.same.checks.bound(compute, roots, mask);
            }
        }
        let l = &list.list;
        CAST_USE.with_borrow_mut(CastUse::clear);
        // (`LARP_COPY_MEMO=1`: the copies the bind's views find kept for the list.)
        let _memo = crate::descriptor::host::memo_scope(list.id() as usize);
        #[cfg(feature = "diagnostics")]
        self.watch_picks(p, compute);
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them.
        if self.host_heaps != self.heaps {
            let heaps: Vec<Option<ID3D12DescriptorHeap>> = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .filter_map(|&h| crate::descriptor::heap(h as This).host())
                .map(|h| Some(h.heap.clone()))
                .collect();
            heaps.iter().flatten().for_each(|h| {
                list.keep(h);
            });
            // SAFETY: an open list and shader-visible heaps.
            unsafe { l.SetDescriptorHeaps(&heaps) };
            crate::listslope::heaps_set(&heaps);
            self.host_heaps = self.heaps;
            self.host_roots = [0; 2];
        }
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            crate::pipeline::dedup::set_seen(true, self.host_roots[usize::from(compute)], root);
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
            self.sent.begin(compute);
        }
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        // With no pipeline made without its depth bias (`HostPipeline::bias`,
        // `LARP_PIPELINE_DYNAMIC_DEPTH_BIAS`) by that alone; with them, see
        // `bias_bind`.
        let step = crate::pipeline::host::bias_bind(self.host_pipeline == p.pso.as_raw() as usize, self.host_bias, p.bias);
        if step.set_pipeline {
            crate::pipeline::dedup::set_seen(false, self.host_pipeline, p.pso.as_raw() as usize);
            note_bind(list, p, compute);
            let timed = crate::drvtime::begin();
            // SAFETY: an open list and a live pipeline. Its first bind is not run on two threads at once.
            p.first_bind.run(p.pso.as_raw() as usize, || unsafe { l.SetPipelineState(&p.pso) });
            if timed.is_some() {
                crate::drvtime::named(p.pso.as_raw() as usize, || format!("{}{}", if compute { "compute " } else { "" }, p.name));
                crate::drvtime::end_bind(timed, p.pso.as_raw() as usize, list.id());
            }
            self.host_pipeline = p.pso.as_raw() as usize;
            // The title may release the pipeline before it submits the list:
            // the pipeline and its root signature held under one lock
            // (larpcity larp 62cdad99).
            let held = !list.keep_pipeline(&p.pso, &p.root);
            if crate::diet::PIPELINE_NAMED_ONCE.on() {
                // One the list held already had its name noted at its
                // first bind here (both go at the list's reset alone).
                if !crate::diet::PIPELINE_NAMED_ONCE.leave_out(held) {
                    list.used_pipeline(&p.name);
                }
            } else {
                list.used_pipeline(&p.name);
            }
        }
        // The bias of a pipeline made without it, after the pipeline.
        if let Some(bias) = step.set_bias
            && !crate::pipeline::host::set_depth_bias(l, bias)
        {
            once!("draw: a pipeline's depth bias not set, the host list is no ID3D12GraphicsCommandList9");
        }
        self.host_bias = step.has;
        if bind_prefetch() {
            prefetch_tables(p, if compute { &self.compute } else { &self.graphics });
        }
        for stage in &p.stages {
            let t = stage.translated();
            let plan = &stage.plan;
            // Diagnostics, with the fed heap's check: what the stage's roots
            // and tables ask of the fed heap is this program's.
            #[cfg(feature = "diagnostics")]
            let _fed = crate::heapfeed::Binding::stage(stage.shader.stage, &stage.shader.hash);
            #[cfg(feature = "diagnostics")]
            if plan.memory || plan.structures {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures && !{ let _s = crate::submitzones::slow("bind: rt heap_structures"); crate::rt::heap_structures(list, &stage.shader.hash) } {
                return false;
            }
            // A program that reads title memory by address and traces no host structure walks
            // the console's structures, which nothing builds.
            // On AMD (`LARP_DROP_UNBUILT_RT`) the dispatch is dropped: such walks ran without end.
            if plan.memory && !plan.structures && !crate::rt::walks_unbuilt(&stage.shader.hash) {
                return false;
            }
            STORES.set(t.stores);
            #[cfg(feature = "diagnostics")]
            crate::nullviews::begin();
            // A stage that reads a view descriptor through a table reads
            // its view tables through lists (`t<SLOT_TABLES>`).
            let mut made = std::mem::take(&mut self.scratch.made);
            made.clear();
            let list_view = if plan.lists {
                let from = (count_same && !crate::bindsame::compares(list.id())).then(crate::bindsame::cycles);
                let lists = { let _s = crate::submitzones::slow("bind: table_lists"); self.table_lists(list, t, plan, compute, &mut made) };
                if let Some(from) = from {
                    crate::bindsame::whole(crate::bindsame::cycles().wrapping_sub(from));
                }
                match lists {
                    Some(view) => Some(view),
                    None => {
                        made.clear();
                        made.push((0, u32::MAX));
                        None
                    }
                }
            } else {
                #[cfg(feature = "diagnostics")]
                if !plan.table_used.is_empty() {
                    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_NONE, 1);
                }
                { let _s = crate::submitzones::slow("bind: sampler_tables"); self.sampler_tables(list, &plan.table_used, compute); }
                None
            };
            #[cfg(feature = "diagnostics")]
            crate::nullviews::end(stage.shader.stage, &stage.shader.hash);
            STORES.set(true);
            if count_same && plan.lists && crate::bindsame::compares(list.id()) {
                let had = self.had(t, plan, compute);
                self.same.stage(stage.shader.stage, compute, had);
            }
            // (`LARP_MESHVS_INDEXED=2`: the words the index data step reads the call's lists by)
            if self.feed_call.is_some() && !compute && stage.shader.stage == "mesh" && list_view.is_some() {
                self.feed_words();
            }
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!(
                    "draw: dropped, its tables' lists could not be made (a table nothing described, no scratch memory or \
                     no free slot)"
                );
                return false;
            }
            // The bindings promoted out of its tables (`LARP_PROMOTE_BINDINGS`), at what
            // this bind's lists hold, and the shifts of the raw buffers among them.
            let mut promoted_shifts = 0;
            if !stage.promoted.is_empty() {
                let Some(shifts) = self.bind_promoted(list, compute, &stage.promoted, list_view.is_some()) else {
                    return false;
                };
                promoted_shifts = shifts;
            }
            // A bound form's root views of table entries (`LARP_REPLACE_BOUND`), the raw views'
            // shifts beside the raw buffers' in the same dword.
            if !stage.bound_cbvs.is_empty() || !stage.bound_srvs.is_empty() {
                let Some(shifts) = ({ let _s = crate::submitzones::slow("bind: bound views"); self.bind_bound(list, compute, stage) }) else {
                    return false;
                };
                promoted_shifts |= shifts;
            }
            if let Some(index) = stage.bound_index {
                crate::shader_replace::bound_bind(index);
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = t.stores;
            // Title memory by address: what the shader finds it by.
            let memory = if plan.memory {
                // A shader that stores only through its views declares no copy of title memory
                // by address written (every one was, each list: GBs a frame compared on the
                // CPU).
                let writes = writes && t.stores_by_address;
                let Some(ready) = ({ let _s = crate::submitzones::slow("bind: memory_ready"); self.memory_ready(list, compute, writes) }) else {
                    once!("draw: dropped, its shader reads title memory by address and no view heap holds its views");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            // The tables' constant views read as root constant buffers: bound
            // at their bytes, the rows each begins early by in the user-data
            // dword `USER_CBV_BIAS`.
            let mut cbv_bias = 0u32;
            for (n, &(slot, dword, end, param)) in stage.table_cbvs.iter().enumerate() {
                let handle = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => Some(table + u64::from(dword) * 4),
                    _ => None,
                };
                let view = handle.and_then(crate::descriptor::view);
                let at = match view {
                    Some(crate::descriptor::View::Constant(address, size)) => {
                        let _s = crate::submitzones::slow("bind: table cbv");
                        table_cbv_at(list, &mut self.memo, address, size, end)
                    }
                    // A buffer view (programs read those as root constant
                    // buffers only with the raw view's way behind the bias;
                    // `LARP_PROMOTE_SRVS` chooses such views too).
                    Some(_) if larp_shader::emit::table_srv_cbv() || larp_shader::emit::promote_srvs() => {
                        let _s = crate::submitzones::slow("bind: table srv cbv");
                        table_srv_cbv_at(list, &mut self.memo, handle.unwrap_or(0), end)
                    }
                    // (a record of another kind of view, or none: zeros)
                    _ => {
                        cbv_count(3);
                        crate::shadow::zeros().map(|gpu| (gpu, 0))
                    }
                };
                let Some((gpu, bias)) = at else {
                    once!("draw: dropped, a table constant view read as a root constant buffer has no bytes to bind");
                    return false;
                };
                cbv_bias |= bias << (4 * n);
                if stage.table_cbvs_tabled {
                    if !self.table_cbv_table(list, compute, param, gpu) {
                        return false;
                    }
                    continue;
                }
                // SAFETY: an open list; the address is in live memory the list holds.
                unsafe { self.sent.set(list, compute, param, Arg::Cbv, gpu) };
            }
            // Diagnostics (`LARP_CONST_STATS`): the values of the constants its tables name.
            if crate::constlog::on() {
                let roots = self.roots_ref(compute);
                let mut places: Vec<(u8, u32)> = Vec::new();
                for p in plan.tables.iter() {
                    places.extend(p.named.iter().enumerate().filter(|(_, kind)| kind.is_some()).map(|(k, _)| (p.slot, k as u32)));
                }
                // The views bound in other ways (root and one-view tables) are not among the named.
                places.extend(t.host.constant_reads.iter().filter(|c| c.1 % 8 == 0).map(|c| (c.0, c.1 / 8)));
                places.extend(t.host.table_cbvs.iter().filter(|c| c.1 % 8 == 0).map(|c| (c.0, c.1 / 8)));
                places.extend(t.host.promoted.views.iter().map(|v| (v.1, v.2)));
                places.sort_unstable();
                places.dedup();
                let views = places.into_iter().filter_map(|(slot, k)| {
                    let Some(&Root::Table(table)) = roots.get(usize::from(slot)) else {
                        return None;
                    };
                    let handle = table + u64::from(k) * 32;
                    if let Some(crate::descriptor::View::Constant(address, size)) = crate::descriptor::view(handle) {
                        return Some((slot, k * 8, true, address, size));
                    }
                    let (address, size) = crate::descriptor::staged_record(handle).and_then(|r| crate::descriptor::stage::carried_bytes(&r))?;
                    Some((slot, k * 8, false, address, size))
                });
                let users = || {
                    let words = t.host.user_data.iter().filter(|u| u.root == RootType::Table);
                    words.map(|u| format!("{}={}.{}", u.index, u.slot, u.dword)).collect::<Vec<_>>().join(" ")
                };
                crate::constlog::bind(&stage.shader.hash.to_string(), users, views);
            }
            if let Some((param, dwords)) = stage.user_data {
                let mut values = std::mem::take(&mut self.scratch.values);
                values.clear();
                values.resize(dwords as usize, 0);
                for u in &t.host.user_data {
                    if u.root == RootType::Other(larp_shader::emit::USER_CBV_BIAS) {
                        values[u.index as usize] = cbv_bias;
                        continue;
                    }
                    if u.root == RootType::Other(larp_shader::emit::USER_PROMOTED_SRV_SHIFTS) {
                        values[u.index as usize] = promoted_shifts;
                        continue;
                    }
                    if u.root == RootType::Other(larp_shader::emit::USER_VIEW_BIAS) {
                        let roots = if compute { &self.compute } else { &self.graphics };
                        values[u.index as usize] = view_bias(roots, &self.upload_blocks, u.slot, |a| {
                            self.memo.find(a, 1, Asker::ViewBias)
                        });
                        continue;
                    }
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let listed = made
                        .iter()
                        .find(|m| m.0 == u.slot && u.root == RootType::Table);
                    values[u.index as usize] = match listed {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                // SAFETY: an open list; `values` covers the parameter.
                unsafe { self.sent.constants(list, compute, param, &values) };
                self.scratch.values = values;
            }
            self.scratch.made = made;
            // The instance arrays of the top levels bound to the structure views (`crate::rt`).
            let mut arrays = [None; larp_shader::emit::sites::RTAS_VIEWS as usize];
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == larp_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                        }
                        continue;
                    }
                    if srv && larp_shader::emit::sites::is_rtas_slot(slot) {
                        // Ours: the host top level of the structure view the shader's
                        // query traces (`crate::rt`).
                        let k = u32::from(slot - larp_shader::emit::sites::SLOT_RTAS);
                        let title = plan.structure_user[k as usize]
                            .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                        let Some((gpu, array)) = ({ let _s = crate::submitzones::slow("bind: rt structure"); crate::rt::structure(list, title, &stage.shader.hash, k) }) else {
                            return false;
                        };
                        // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                        arrays[k as usize] = Some(array);
                        // SAFETY: an open list; the structure lives while the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_TABLES {
                        // Ours: the stage's table lists, a one-view table of
                        // the scratch chunk that holds them.
                        if let Some(handle) = list_view {
                            // SAFETY: an open list; the slot is in the bound
                            // view heap and the list holds the chunk.
                            unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                        }
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match { let _s = crate::submitzones::slow("bind: heap_buffers"); self.heap_buffers(list) } {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => {
                                once!("view heap: a shader picks buffers from one that is not set");
                                // A root view left unset is undefined: zeros.
                                if !self.bind_heap_table_zeros(list, param, compute) {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_SHIFTS {
                        // Ours, not the title's: the bytes each raw buffer
                        // view of the bound view heap begins before the
                        // title's view, which the shader adds to its offsets.
                        match { let _s = crate::submitzones::slow("bind: view_shifts"); self.view_shifts(list) } {
                            // SAFETY: an open list; the list holds the table.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => {
                                once!("view heap: a shader reads buffers through one that is not set");
                                // A root view left unset is undefined: zeros.
                                if !self.bind_heap_table_zeros(list, param, compute) {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "root view: a shader reads one the title did not set");
                        // A root view left unset is undefined: zeros.
                        let kind = if srv { Arg::Srv } else { Arg::Cbv };
                        if !root_at(&mut self.sent, list, kind, None, param, compute) {
                            return false;
                        }
                        continue;
                    };
                    if srv {
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::clear();
                        // The shader adds the bytes a raw view begins early by.
                        let gpu = { let _s = crate::submitzones::slow("bind: root_srv"); self.root_srv(list, address, size, plan.biased(slot)) };
                        if !root_at(&mut self.sent, list, Arg::Srv, gpu, param, compute) {
                            return false;
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                        continue;
                    }
                    // A constant buffer view inside a block the list handed
                    // out: the block's bytes (on 256 bytes of it only).
                    let block = self
                        .upload_view(list, address)
                        .map(|(_, gpu)| gpu)
                        .filter(|gpu| gpu % 256 == 0);
                    let gpu = block.or_else(|| root_view(list, &mut self.memo, address, size));
                    if gpu.is_none() {
                        // No host copy of the address, or no scratch memory for its bytes:
                        // zeros, not an unbound (undefined) root view.
                        once!(slot, "root view: a constant buffer view reads memory with no host copy");
                    }
                    if !root_at(&mut self.sent, list, Arg::Cbv, gpu, param, compute) {
                        return false;
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if crate::rt::is_positions_slot(slot) {
                    // Ours: the positions' pool, or the instance array of the top level bound
                    // to structure view k (`crate::rt`; a replacement that declares positions).
                    let gpu = match crate::rt::instances_view(slot) {
                        Some(k) => arrays[k],
                        None => crate::rt::pool(),
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, "dispatch: dropped, its shader reads positions the host side does not have (or its structure view is not bound)");
                        return false;
                    };
                    // SAFETY: an open list; the pool lives as long as the process, the array
                    // while the list holds it.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == larp_shader::emit::sites::SLOT_RT_COUNTS {
                    // Ours: comparison mode's counters (`crate::rt`).
                    let Some(gpu) = crate::rt::counters() else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == larp_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, m.faults) };
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address, _)) => Some(address),
                    _ => {
                        once!(slot, "root view: a shader writes through one the title did not set");
                        None
                    }
                };
                #[cfg(feature = "diagnostics")]
                crate::nullviews::clear();
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
                #[cfg(feature = "diagnostics")]
                crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
            }
        }
        if count_same && crate::bindsame::compares(list.id()) {
            self.same.end(compute);
        }
        #[cfg(feature = "diagnostics")]
        if CAST_USE.with_borrow(|c| c.both) {
            crate::formatviews::both_ways(&p.name);
        }
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer.
    fn root_uav(&mut self, list: &HostList, address: Option<u64>, param: u32, compute: bool, writes: bool) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            let flags = s.host_shape().1;
            if flags.0 & UNORDERED == 0 {
                once!("root UAV: of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a);
            #[cfg(feature = "diagnostics")]
            crate::rootsize::used(true, a, 0, len, s.left(a));
            s.refresh(list, a, len, Ask::sizeless(Who::RootUav));
            if writes {
                s.gpu_writes(list, a, len);
            }
        };
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("draw: dropped, a root UAV without a bound view heap");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0), 0);
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic(1) else {
                    return false;
                };
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SLOTS_ROOT_UAVS, 1);
                self.dynamic.push((key.0, index, 1));
                if let Some((a, s)) = &shadow {
                    // SAFETY: a live buffer.
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`larp_shader::emit::USER_VIEW_BIAS`).
                    let bias = offset & 15;
                    let len = s.left(*a);
                    host.raw_uav_at(index, &s.buffer, offset - bias, len + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                    #[cfg(feature = "diagnostics")]
                    if let Some(a) = address {
                        use crate::descriptor::host::buffer_null as w;
                        crate::nullviews::path(crate::nullviews::PATH_ROOT);
                        crate::nullviews::made_null(if crate::shadow::find(a, 1).is_some() { w::NOT_WRITABLE } else { w::NO_COPY });
                    }
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }

    /// The host address a root SRV at `address` is bound at
    /// ([`root_at`]): of its bytes in a block the list handed out
    /// (`UploadBlock`: the block's bytes in this host list's upload memory,
    /// no copy of title memory, nothing to bring up to date), or in the
    /// title buffer's host copy, brought up to date and held by the list
    /// ([`refresh_root_srv`]); from the 16 bytes below for a shader that
    /// adds the rest (`larp_shader::emit::USER_VIEW_BIAS`). None, for
    /// zeros: a null address, no host copy, or an address not on 16 bytes
    /// of a shader that adds nothing (its every read would be shifted).
    ///
    /// A root descriptor, not a view: the title binds a root SRV at every
    /// draw by its address alone, and a descriptor is that address in the
    /// host copy, with no slot taken and no view made for a bind. Nothing
    /// bounds the shader's reads; the copy reaches to its buffer's end.
    /// shortcut: a root view has no size; without the engine's
    /// (`crate::rootsize`) all that is left of its buffer is brought up to
    /// date. (Root views were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
    /// streams of a cutscene frame reach further, and what lay past the
    /// first megabyte was never brought up to date - meshes without bodies,
    /// exploded triangles.)
    fn root_srv(&mut self, list: &HostList, address: u64, size: u64, biased: bool) -> Option<u64> {
        #[cfg(feature = "diagnostics")]
        let null = |why: u8| {
            crate::nullviews::path(crate::nullviews::PATH_ROOT);
            crate::nullviews::made_null(why);
        };
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::buffer_null;
        if crate::shadow::in_null_page(address) {
            return None;
        }
        let (gpu, offset) = if self.in_upload_block(address) {
            let Some((offset, gpu)) = self.upload_view(list, address) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            (gpu, offset)
        } else {
            let Some(s) = self.memo.find_ref(address, 1, Asker::RootSrv) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            refresh_root_srv(list, s, address, size, s.left(address));
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            (s.gpu(address), s.gpu(address) - base)
        };
        match (biased, offset & 15) {
            (true, bias) => Some(gpu - bias),
            (false, 0) => Some(gpu),
            (false, _) => {
                once!(address = format_args!("{address:#x}"), "root SRV: not on 16 bytes, it reads zeros");
                #[cfg(feature = "diagnostics")]
                null(buffer_null::ROOT_OFF_16);
                None
            }
        }
    }

    /// For a shader that reads buffers through descriptors from tables or
    /// the view heap: the GPU address of the bound view heap's table of raw
    /// view shifts by host slot (`larp_shader::emit::SLOT_SHIFTS`), held
    /// by `list`.
    fn view_shifts(&mut self, list: &HostList) -> Option<u64> {
        if let Some(gpu) = self.heap_table_fast(1, list.id()) {
            return Some(gpu);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.shifts_gpu()?;
        if self.heap_table_asked(1, list.id(), gpu) {
            return Some(gpu);
        }
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.shifts_buffer()
            && list.first_use(buffer.as_raw() as usize)
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// `LARP_FAST_HEAP_TABLES=1` ([`fast_heap_tables`]): the table `which`
    /// (0, [`State::heap_buffers`]'; 1, [`State::view_shifts`]') this list
    /// was last answered, if it asks with the same title heaps bound and no
    /// title heap went since.
    fn heap_table_fast(&self, which: usize, list: u64) -> Option<u64> {
        let (id, gpu, heaps, epoch) = self.heap_tables[which];
        (gpu != 0
            && id == list
            && heaps == self.heaps
            && fast_heap_tables()
            && epoch == HEAP_TABLES_EPOCH.load(Ordering::Acquire))
        .then_some(gpu)
    }

    /// Notes that `list` asked for table `which` at `gpu`; whether it had
    /// asked for that one last already.
    fn heap_table_asked(&mut self, which: usize, list: u64, gpu: u64) -> bool {
        let was = self.heap_tables[which];
        self.heap_tables[which] = (list, gpu, self.heaps, HEAP_TABLES_EPOCH.load(Ordering::Acquire));
        (was.0, was.1) == (list, gpu)
    }

    /// Binds the buffer of zeros of a view heap's tables
    /// (`crate::shadow::heap_table_zeros`) as the root SRV at `param`, for a
    /// shader that reads buffers through a view heap when none is set: every
    /// stride and shift reads 0 (no buffer). False if there is nothing to
    /// bind. Port of larpcity larp c0c3d19b (#6324), GPL-3.0.
    fn bind_heap_table_zeros(&mut self, list: &HostList, param: u32, compute: bool) -> bool {
        let Some(gpu) = crate::shadow::heap_table_zeros() else {
            return false;
        };
        // SAFETY: an open list; the buffer of zeros lives as long as the process.
        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
        true
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&mut self, list: &HostList) -> Option<u64> {
        let _zone = larp_tracy::zone_fine!("draw: heap buffer views pass");
        if let Some(gpu) = self.heap_table_fast(0, list.id()) {
            return Some(gpu);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        if self.heap_table_asked(0, list.id(), gpu) {
            return Some(gpu);
        }
        // The sweep is once per list, but every bound table must live until
        // execution, including a second heap bound after the first sweep.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // (before the frame's pass may be found claimed: a submission that
        // holds this list waits for it)
        list.note_picks();
        // One key per list, as textures have: no title resource is there.
        const ONCE: usize = usize::MAX - 0x5e;
        if !list.first_use(ONCE) {
            return Some(gpu);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame.
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        // The frame counts as done when the pass has recorded its refreshes
        // (its gate published on every way out), not when it starts: a list
        // recorded meanwhile in the same frame waits for it instead of
        // skipping refreshes not recorded yet (larp #5504).
        // `LARP_HEAP_PASS_LOCK=0`: claimed at the start, as before.
        // `LARP_HEAP_PASS_SIBLINGS` on: claimed at the start through the gate
        // (an older frame still does nothing), the lists of the frame go on.
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static GATE: HeapPassGate = HeapPassGate::new();
        let frame = crate::frame::current();
        let pass = if heap_pass_lock() {
            match GATE.begin(frame, heap_pass_siblings()) {
                Some(pass) => Some(pass),
                None => return Some(gpu),
            }
        } else {
            if FRAME.swap(frame, Ordering::Relaxed) == frame {
                return Some(gpu);
            }
            None
        };
        // `LARP_HEAP_PASS_HELPER=1`: the pass goes to a thread of its own with
        // its gate, and this list goes on as the frame's other lists do; the
        // list waits for it at its close, a submission at its start
        // (`crate::heappasshelp`). With the helper busy (a camera cut's long
        // pass) the pass runs here, as with the switch off.
        if crate::heappasshelp::on() {
            let handed = HandedPass(list, heap, host);
            // SAFETY: the list is neither closed, emptied, moved nor freed
            // before the pass has ended (`heappasshelp::wait_list`), and so
            // not submitted either; the heap is bound in that open list,
            // which the title keeps alive until the list has run. (With
            // `LARP_HEAP_PASS_LISTS` other submissions may run beside it.)
            let job = move || unsafe { handed.run(gpu, frame, pass) };
            if let Err(job) = crate::heappasshelp::hand(std::ptr::from_ref(list) as usize, job) {
                job();
            }
            return Some(gpu);
        }
        Self::heap_pass_run(list, heap, host, gpu, frame, pass)
    }

    /// The frame's heap pass itself ([`State::heap_buffers`], which took its
    /// gate): on the thread that records `list`, or with
    /// `LARP_HEAP_PASS_HELPER` on the helper's (`crate::heappasshelp`).
    fn heap_pass_run(
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        gpu: u64,
        frame: u64,
        pass: Option<HeapPassRun<'static>>,
    ) -> Option<u64> {
        let started = std::time::Instant::now();
        // Diagnostics: the pass is a phase of its own (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::HeapPass);
        // Per host heap: what each slot's buffer view reads, kept from pass
        // to pass ([`Picks`]; to look at all 83,000 slots takes 0.1 s at
        // best). A pass looks again at the slots something named since the
        // last one: the title wrote the slot (`HostHeap::buffer_changes`),
        // a release ended its view (`descriptor::ended_in`), or the host
        // copies of its memory changed (`descriptor::stage::changes_in`).
        // At a heap's first pass, and after more releases or changes than
        // their logs keep, it looks at all of them.
        let host_key = std::ptr::from_ref(host) as usize;
        // A pass that finds the last frame's still running (a camera cut: the
        // title rewrote 10,000-25,000 slots, 55-120 ms of view making) does
        // not wait for it (the wait was a second long frame, 40-105 ms): its
        // list refreshes the memory of that pass's spans before it, and what
        // was named since is looked at by the next pass, a frame late, as
        // between lists of one frame. `LARP_HEAP_PASS_WAIT=1`: waits.
        static WAITS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let waits = *WAITS.get_or_init(|| std::env::var("LARP_HEAP_PASS_WAIT").is_ok_and(|v| v == "1"));
        let mut kept = match HEAP_PICKS.try_lock() {
            Ok(kept) => kept,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            // A pass ahead (`LARP_HEAP_AHEAD`) does this pass's own work:
            // waited for.
            Err(std::sync::TryLockError::WouldBlock) if AHEAD_RUNNING.load(Ordering::Acquire) => {
                HEAP_AHEAD_COUNTS[3].fetch_add(1, Ordering::Relaxed);
                HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner())
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                let last = (!waits)
                    .then(|| {
                        HEAP_LAST_SPANS
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref()?
                            .get(&host_key)
                            .cloned()
                    })
                    .flatten();
                if let Some(spans) = last {
                    heap_refresh(list, frame, &spans, None);
                    HEAP_PASS_BUSY.fetch_add(1, Ordering::Relaxed);
                    tracing::info!(frame, spans = spans.len(), "heap pass: the last one still runs; its spans refreshed, no wait");
                    return Some(gpu);
                }
                HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner())
            }
        };
        // `LARP_HEAP_PASS_SIBLINGS` on: a newer frame's pass recorded its
        // refreshes while this one came to the picks (it waited for a pass
        // ahead, or for the heap's first pass): this older pass does not run
        // after it (larpcity/larp #5664). Its list refreshes the spans of that
        // newer pass, as the busy path above does.
        if heap_pass_siblings() && pass.as_ref().is_some_and(|p| p.overtaken()) {
            drop(kept);
            let last = HEAP_LAST_SPANS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|l| l.get(&host_key).cloned());
            if let Some(spans) = &last {
                heap_refresh(list, frame, spans, None);
            }
            tracing::info!(
                frame,
                spans = last.map_or(0, |s| s.len()),
                "heap pass: a newer frame's pass finished first; this one not run, its spans refreshed"
            );
            return Some(gpu);
        }
        // Heaps dropped while a pass held the picks ([`HEAP_FORGET`]): gone
        // before any lookup, so a heap now at one of their addresses starts
        // afresh.
        let forgotten: Vec<Picks> = {
            let mut forget = HEAP_FORGET.lock().unwrap_or_else(|e| e.into_inner());
            match kept.as_mut() {
                Some(kept) => forget.drain(..).filter_map(|at| kept.remove(&at)).collect(),
                None => {
                    forget.clear();
                    Vec::new()
                }
            }
        };
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(std::ptr::from_ref(host) as usize)
            .or_default();
        // The heap the passes ahead look at from now on (`LARP_HEAP_AHEAD`).
        if heap_ahead_on() {
            // (Once a frame; a pass ahead holds it only while it holds the
            // picks, which this pass holds.)
            let mut target = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
            let now = Some((std::ptr::from_ref(heap) as usize, host_key));
            if *target != now {
                *target = now;
            }
            static STARTED: std::sync::Once = std::sync::Once::new();
            STARTED.call_once(|| {
                if let Err(e) = std::thread::Builder::new().name("larp heap passes ahead".into()).spawn(heap_passes_ahead) {
                    tracing::warn!("heap pass: no thread for the passes ahead ({e}); LARP_HEAP_AHEAD does nothing");
                }
            });
        }
        let Some(HeapResolved {
            slots,
            all,
            full_why,
            why,
            t_mirror,
            t_copy,
            loop_at,
            picks_watch_n,
            changes_n,
            made_n,
            made_ms,
            made_by,
            made_by_us,
            waits_n,
            wait_ms,
            stripe_n,
            stripe_ms,
        }) = ({
            // (`LARP_COPY_MEMO=1`: the copies the pass's views find kept for the list.)
            let _memo = crate::descriptor::host::memo_scope(list.id() as usize);
            heap_resolve(heap, host, picks, started, false, &|| false)
        })
        else {
            return Some(gpu);
        };
        crate::shadow::heap_pass_ran();
        let resolved_ms = started.elapsed().as_secs_f64() * 1e3;
        // Per host copy, the span its picked views cover ([`Picks`]' own).
        let views = picks.views;
        let spans: std::sync::Arc<[HeapSpan]> = picks.published_spans();
        let locking = std::time::Instant::now();
        let (old_spans, lock_ms) = {
            let mut last = HEAP_LAST_SPANS.lock().unwrap_or_else(|e| e.into_inner());
            let lock_ms = locking.elapsed().as_secs_f64() * 1e3;
            (last.get_or_insert_with(Default::default).insert(host_key, spans.clone()), lock_ms)
        };
        drop(kept);
        // The last pass's spans and the picks of heaps dropped meanwhile hold
        // the last references of copies let go: dropped apart from the frame.
        let dropping = std::time::Instant::now();
        drop_apart(old_spans);
        if !forgotten.is_empty() {
            drop_apart(forgotten);
        }
        let drop_ms = dropping.elapsed().as_secs_f64() * 1e3;
        let bytes: u64 = spans.iter().map(|s| s.2 - s.1).sum();
        let bundle = crate::bulkrefresh::on().then(|| heap_bundle(host_key, &spans));
        let refresh_at = started.elapsed().as_secs_f64() * 1e3;
        let (unwatched_n, unwatched_bytes) = heap_refresh(list, frame, &spans, bundle.as_ref());
        // (its refreshes recorded: the lists of this frame waiting for it go on)
        if let Some(pass) = pass {
            pass.finish();
        }
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_PASS_VIEWS[1].fetch_add(spans.len() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        // Beyond the four of the report's first line: the spans' publish, lock
        // and drops (`refresh_at - resolved_ms`), what the loop spends outside
        // the view making and copy finding (taking and putting picks, the
        // handle, clocks), the waits for the `made` lock inside it, and the
        // copies the pass made itself.
        let loop_other = (resolved_ms - loop_at - (t_mirror + t_copy) * 1e3).max(0.0);
        let parts = [
            loop_at * 1e3,
            t_mirror * 1e6,
            t_copy * 1e6,
            (started.elapsed().as_secs_f64() * 1e3 - refresh_at) * 1e3,
            (refresh_at - resolved_ms) * 1e3,
            loop_other * 1e3,
            wait_ms * 1e3,
            made_ms * 1e3,
        ];
        for (part, micros) in HEAP_PASS_PARTS.iter().zip(parts) {
            part.fetch_add(micros as u64, Ordering::Relaxed);
        }
        HEAP_PASS_MADE[0].fetch_add(made_n, Ordering::Relaxed);
        HEAP_PASS_MADE[1].fetch_add((made_ms * 1e3) as u64, Ordering::Relaxed);
        if started.elapsed().as_millis() >= 20 {
            // The copies made ahead since the start (`LARP_COPIES_AHEAD`):
            // views sent and dropped, the thread's milliseconds, what each
            // ask came to (`crate::shadow::AheadWhy`: made, kept aside, had
            // one, outside buffers, fed heap, kind not made ahead, raced, not
            // kept, failed) and the copies kept aside let go untaken; and the
            // copies the passes made themselves since the start, with their
            // milliseconds.
            let ahead = crate::shadow::AHEAD_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
            let ahead_why = crate::shadow::AHEAD_WHY.each_ref().map(|c| c.load(Ordering::Relaxed));
            let ahead_expired = crate::shadow::AHEAD_EXPIRED.load(Ordering::Relaxed);
            let pass_made = HEAP_PASS_MADE.each_ref().map(|c| c.load(Ordering::Relaxed));
            tracing::info!(
                slots = slots.len(), all, passes = full_why.0, changes_lost = full_why.1, releases_lost = full_why.2,
                frame, ms = started.elapsed().as_millis(), resolved_ms, spans_ms = refresh_at - resolved_ms,
                refresh_ms = started.elapsed().as_secs_f64() * 1e3 - refresh_at, copies = spans.len(), mb = bytes >> 20,
                unwatched_n, unwatched_mb = unwatched_bytes >> 20, why = ?why, mirror_ms = t_mirror * 1e3, copy_ms = t_copy * 1e3, gather_ms = loop_at, by_watch = picks_watch_n, changes_n,
                lock_ms, drop_ms, drops_apart = drops_apart(),
                made_n, made_ms, made_by = ?made_by, made_by_us = ?made_by_us, waits_n, wait_ms, stripe_n, stripe_ms,
                ahead_on = crate::shadow::copies_ahead_on(), ahead = ?&ahead[..2], ahead_ms = ahead[2] / 1000,
                ahead_why = ?ahead_why, ahead_expired,
                pass_made_n = pass_made[0], pass_made_ms = pass_made[1] / 1000,
                "heap pass (buffer views picked by index): a slow one"
            );
        }
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        // The first pass and every growth of the set by half.
        let seen = LOGGED.load(Ordering::Relaxed);
        if u64::from(views) > seen + seen / 2 {
            LOGGED.store(u64::from(views), Ordering::Relaxed);
            tracing::debug!(
                slots = slots.len(),
                views,
                copies = spans.len(),
                mb = bytes >> 20,
                ms = started.elapsed().as_millis(),
                "buffer views picked by index: those of the heap made ready"
            );
        }
        Some(gpu)
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written.
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a, size) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        if *size != 0 {
                            let _ = write!(text, " of {size} bytes");
                        }
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: a draw, dispatch or indirect execution was recorded
    /// into `list` (`compute`: with the compute roots). Its unordered access
    /// views ([`State::view_keys`]) are compared with those bound earlier in
    /// the host list (`crate::barriers` counts):
    /// - `indirect`, an indirect execution of the title's record: `None`
    ///   when clamped, else the record's range. As
    ///   [`crate::barriers::Execution`] has it: the record in a view bound
    ///   earlier in the list, and
    ///   whether a title barrier ordering execute-indirect stands after the
    ///   last such bind; or bound nowhere earlier in it.
    /// - Whether a command that may store bound one of the views earlier in
    ///   the list with no barrier call since: on the host nothing orders the
    ///   two (texture transitions the layer records at binds are not
    ///   counted as barrier calls: an upper bound).
    #[cfg(feature = "diagnostics")]
    fn note_views(&mut self, list: &HostList, compute: bool, indirect: Option<Option<(u64, u64)>>) {
        let (calls, ordering) = crate::barriers::epochs(list);
        let id = list.id();
        let mut views = std::mem::take(&mut self.views);
        if views.list != id {
            views.bound.clear();
            views.indirect = false;
            views.list = id;
        }
        views.keys.clear();
        let stores = self.view_keys(compute, &mut views.keys);
        if let Some(record) = indirect {
            use crate::barriers::Execution;
            let first = !std::mem::replace(&mut views.indirect, true);
            let e = match record {
                None => Execution::Clamped,
                Some((at, len)) => {
                    let r = ViewKey::Range(at, at.saturating_add(len.max(1)));
                    match views.bound.iter().filter(|b| b.key.meets(&r)).map(|b| b.ordering).max() {
                        Some(last) => Execution::Bound(last < ordering),
                        None => Execution::Elsewhere,
                    }
                }
            };
            crate::barriers::execution(e, first);
        }
        if views.keys.iter().any(|k| views.bound.iter().any(|b| b.stored == Some(calls) && b.key.meets(k))) {
            crate::barriers::unordered(indirect.is_some());
        }
        let Views { bound, keys, .. } = &mut views;
        for k in keys.iter() {
            match bound.iter_mut().find(|b| b.key == *k) {
                Some(b) => {
                    b.ordering = ordering;
                    if stores {
                        b.stored = Some(calls);
                    }
                }
                None => bound.push(Bound { key: *k, ordering, stored: stores.then_some(calls) }),
            }
        }
        self.views = views;
    }

    /// Diagnostics: the unordered access views the bound pipeline's stages
    /// name, into `keys`: root views by the title's address and the size
    /// its setter stored (4 bytes when none), the first view of each table
    /// entry the program reads as unordered access (buffers by the range
    /// they view, textures by resource); the layer's own slots and the views
    /// a program picks from the heap by index are not seen. Whether a stage
    /// may store.
    #[cfg(feature = "diagnostics")]
    fn view_keys(&self, compute: bool, keys: &mut Vec<ViewKey>) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let roots = self.roots_ref(compute);
        let mut stores = false;
        for stage in &p.stages {
            let t = stage.translated();
            stores |= t.stores || t.stores_images;
            for &(slot, _) in &stage.root_uavs {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                if let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) {
                    keys.push(ViewKey::Range(address, address.saturating_add(size.max(4))));
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Uav) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let key = match (crate::descriptor::host::buffer_range(&view), &view) {
                    (Some((at, len)), _) => ViewKey::Range(at, at.saturating_add(len.max(1))),
                    (None, View::Unordered(r, _, desc)) => match crate::resource::buffer_bytes(*r as This) {
                        Some((base, size)) if desc.is_none() => {
                            ViewKey::Range(base as u64, (base as u64).saturating_add(size.max(1)))
                        }
                        _ => ViewKey::Texture(*r),
                    },
                    (None, View::Placed(true, _, desc)) => {
                        ViewKey::Texture((u64::from(desc[10]) | u64::from(desc[11]) << 32) as usize)
                    }
                    _ => continue,
                };
                keys.push(key);
            }
        }
        stores
    }

    /// Runs a dispatch on the host. `threads`: x, y and z count threads
    /// (`DispatchX` with the hardware's `USE_THREAD_DIMENSIONS`), else
    /// thread groups.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, threads: bool) {
        crate::bindsame::runs::mark(crate::bindsame::runs::COMMAND);
        self.flush_multidraw(list);
        if crate::perfprobe::active()
            && crate::pipeline::probe(self.pipeline as This, crate::perfprobe::COMPUTE) & crate::perfprobe::DROP != 0
        {
            list.draw_counts.dropped();
            return;
        }
        if crate::pipeline::is_skipped(self.pipeline as This) {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        // The console's structure builder never runs (`crate::bvh`): reached only with its
        // calls not hooked.
        if crate::pipeline::is_builder(self.pipeline as This) {
            list.draw_counts.dropped();
            once!("ray-tracing structure builder: a stage of the console's is dispatched (its calls are not hooked), not run");
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_why_of(
                self.pipeline as This,
                "a stage of the console's ray-tracing structure builder, which never runs".to_owned(),
            );
            return;
        }
        let Some(p) = ({ let _s = crate::submitzones::slow("dispatch: host_pipeline"); self.bound_pipeline() }) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "dispatch: dropped, no host pipeline"
            );
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("dispatch: dropped, with a graphics pipeline");
            return;
        }
        if self.sky_reflection_replaced(list, p) {
            list.draw_counts.dropped();
            return;
        }
        if !{ let _s = crate::submitzones::slow("dispatch: bind"); self.bind(list, p, true) } {
            list.draw_counts.dropped();
            return;
        }
        // Bound, and nothing run (`LARP_IDLE_PIPELINES`): what binding does
        // for the dispatch stays done.
        if crate::pipeline::is_idle(self.pipeline as This) {
            return;
        }
        if self.probe_call(crate::perfprobe::COMPUTE, u64::from(x) * u64::from(y) * u64::from(z)) & crate::perfprobe::IDLE != 0 {
            return;
        }
        let asked = [x, y, z];
        let mut groups = if threads { groups_of(p, asked) } else { asked };
        // (An indirect dispatch keeps its rows: the ones past the picture leave at once.)
        if let Some(s) = p.stages.first().filter(|s| s.group_rows > 1) {
            once!(?groups, hash = %s.shader.hash, "LARP_HIGH_GROUPS: groups twice as high, half the rows are dispatched");
            groups[1] = groups[1].div_ceil(s.group_rows);
        }
        // Direct3D 12 takes 65,535 groups a dimension (`LARP_DISPATCH_CLAMP`: ported from
        // larp-more-better crates/larp-gpu/src/draw.rs (v0.5.2), GPL-3.0-or-later).
        // (The look for a group base only for a count over the limit.)
        let ([x, y, z], clamped) = if groups.iter().any(|n| *n > crate::indirect::PART) {
            crate::pixguards::clamp_direct_dispatch(groups, group_base(p).is_some())
        } else {
            (groups, false)
        };
        if clamped {
            once!(
                requested = format_args!("{}x{}x{}", groups[0], groups[1], groups[2]),
                clamped = format_args!("{x}x{y}x{z}"),
                pipeline = %p.name,
                "dispatch: more than 65535 thread groups in a dimension the layer does not split, clamped (said once)"
            );
        }
        #[cfg(feature = "diagnostics")]
        if threads {
            let all = |n: [u32; 3]| n.iter().map(|n| u64::from(*n)).product();
            crate::list::note_dispatch_x(all(asked), all([x, y, z]));
        }
        for stage in &p.stages {
            crate::barriers::exposure_wait(list, &stage.shader.hash);
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("dispatch"));
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, true, || format!("dispatch {x}x{y}x{z}"));
        match group_base(p) {
            Some((param, dword)) if x > crate::indirect::PART => {
                // More than the host runs in one dimension: in parts.
                // SAFETY: an open list with everything set; the parameter
                // and dword are the pipeline's.
                unsafe {
                    let mut base = 0;
                    while base < x {
                        list.list.SetComputeRoot32BitConstant(param, base, dword);
                        list.list.Dispatch((x - base).min(crate::indirect::PART), y, z);
                        base += crate::indirect::PART;
                    }
                    list.list.SetComputeRoot32BitConstant(param, 0, dword);
                }
                self.sent.forget(true, param);
            }
            // SAFETY: an open list with everything set.
            _ => { let _s = crate::submitzones::slow("dispatch: d3d Dispatch"); unsafe { list.list.Dispatch(x, y, z) } }
        }
        order_compute_output(list, p);
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        list.draw_counts.dispatched();
        self.rr_after_dispatch(list);
        self.light_after_dispatch(list);
    }

    /// After a compute dispatch (direct or indirect): the reflections' hit
    /// distances and the glass, for DLSS Ray Reconstruction, right after the
    /// title's resolves read them.
    fn rr_after_dispatch(&mut self, list: &HostList) {
        match crate::pipeline::rr_role(self.pipeline as This) {
            crate::rr::REFLECTIONS => {
                let views = [crate::rr::HIT_TABLE, crate::rr::MASK_TABLE].map(|(slot, dwords)| self.table_view(true, slot, dwords));
                crate::rr::reflections_resolved(list, self, views);
            }
            crate::rr::GLASS => {
                let (slot, dwords) = crate::rr::ALPHA_TABLE;
                let view = self.table_view(true, slot, dwords);
                crate::rr::glass_resolved(list, self, view);
            }
            _ => {}
        }
    }

    /// After a compute dispatch (direct or indirect): the stand-in for the
    /// light no ray finds, right after the title's light programs
    /// (`crate::indoor_light`; off unless asked).
    fn light_after_dispatch(&mut self, list: &HostList) {
        if !crate::indoor_light::active() {
            return;
        }
        let mut role = crate::pipeline::light_role(self.pipeline as This);
        if role == crate::indoor_light::MISS {
            // The program ran: only what follows it for see-through surfaces.
            role = match crate::pipeline::host_pipeline(self.pipeline as This).map(|p| self.sky_pass(p)) {
                Some(crate::indoor_light::GLASS) => crate::indoor_light::GLASS,
                _ => return,
            };
        }
        if role != crate::indoor_light::NONE && self.indoor_light(list, role) {
            self.after_foreign(list);
        }
    }

    /// What the indoor light does at this dispatch of the reflections' miss
    /// program `p` (`crate::indoor_light::sky_pass`).
    fn sky_pass(&self, p: &HostPipeline) -> u8 {
        let constants = p.stages.first().and_then(|s| {
            s.translated().used.iter().find(|u| u.root == larp_shader::RootType::Constants).map(|u| usize::from(u.slot))
        });
        let layer = constants.and_then(|slot| match self.roots_ref(true).get(slot) {
            Some(Root::Constants(c)) => c.first().copied(),
            _ => None,
        });
        crate::indoor_light::sky_pass(layer)
    }

    /// Where this dispatch of `p` would give missed reflections the sky's light
    /// while the indoor light stands in, its fill is recorded instead: then
    /// true, and the title's program is not to run.
    fn sky_reflection_replaced(&mut self, list: &HostList, p: &HostPipeline) -> bool {
        if !crate::indoor_light::active() || crate::pipeline::light_role(self.pipeline as This) != crate::indoor_light::MISS {
            return false;
        }
        let replaced = self.sky_pass(p) == crate::indoor_light::MISS && self.indoor_light(list, crate::indoor_light::MISS);
        if replaced {
            self.after_foreign(list);
        }
        replaced
    }

    /// The passes after a dispatch of the light program of `role`. Whether any
    /// were recorded.
    fn indoor_light(&self, list: &HostList, role: u8) -> bool {
        use crate::descriptor::View;
        use crate::indoor_light as light;
        use larp_shader::{ResourceType, RootType};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return false };
        let Some(t) = p.stages.first().map(|s| s.translated()) else { return false };
        // A texture the program declares at a place of its tables, as the title has it there
        // now: a pass of ours reads only what the title's program just used, so each is in a
        // state the title's own barriers made for that use. With the format of a shader view;
        // a view of a depth texture's stencil plane is no depth.
        let texture = |kind: ResourceType, (slot, dwords): (u8, u32)| {
            t.used.iter().find(|u| u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, dwords))?;
            match self.table_view(true, usize::from(slot), dwords)? {
                View::Shader(resource, words) if kind == ResourceType::Srv => {
                    let viewed = words.map_or(0, |w| crate::resource::pc_format(w[0]));
                    if matches!(viewed, 22 | 47) || words.is_some_and(|w| w[1] == 4 && w[6] == 1) {
                        return None;
                    }
                    Some((crate::dlss::input_resource(list, resource as This)?.clone(), viewed))
                }
                View::Unordered(resource, ..) if kind == ResourceType::Uav => {
                    Some((crate::resource::host_resource(resource as This)?.clone(), 0))
                }
                _ => None,
            }
        };
        let at = match role {
            light::RESOLVE => light::RESOLVE_LIGHT,
            light::RADIANCE => light::RADIANCE_LIGHT,
            light::MISS | light::GLASS => light::MISS_LIGHT,
            _ => light::AIR_LIGHT,
        };
        let Some((image, _)) = texture(ResourceType::Uav, at) else {
            light::said("its tables hold no image where one was looked for");
            return false;
        };
        let depth = (role == light::RESOLVE).then(|| {
            let size = light::size_of(&image);
            let fits = |found: &(ID3D12Resource, u32)| light::depth_like(&found.0, size);
            // Variants of the program bind the depth at other places: the first declared
            // shader view that is a depth of the light's size.
            texture(ResourceType::Srv, light::RESOLVE_DEPTH).filter(&fits).or_else(|| {
                t.used
                    .iter()
                    .filter(|u| u.kind == ResourceType::Srv && u.root == RootType::Table)
                    .filter_map(|u| texture(ResourceType::Srv, (u.slot, u.table_offset_dwords)))
                    .find(&fits)
            })
        });
        let depth = depth.flatten().map(|(resource, viewed)| {
            // SAFETY: a live resource.
            let own = unsafe { resource.GetDesc() }.Format.0 as u32;
            (resource, crate::rr::read_format(own, viewed, false))
        });
        if role == light::RESOLVE && depth.is_none() {
            light::said("its tables hold no depth of the light's size");
            return false;
        }
        light::after(list, role, &light::Views { image: &image, depth: depth.as_ref().map(|(d, f)| (d, *f)) })
    }

    /// The view the title's record names `dwords` into the table of root
    /// parameter `slot` of the bound compute (or graphics) roots, a placed
    /// view as the view of the texture made for its memory: for a pass of
    /// the layer's that reads what a title pass read (`crate::rr`).
    fn table_view(&self, compute: bool, slot: usize, dwords: u32) -> Option<crate::descriptor::View> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(slot) else {
            return None;
        };
        let view = crate::descriptor::view(table + u64::from(dwords) * 4)?;
        match view {
            crate::descriptor::View::Placed(..) => crate::descriptor::host::placed_texture(&view),
            view => Some(view),
        }
    }

    /// With the pass recorder on (`crate::passrec`), before an execution of
    /// the bound pipeline (`what`: the command as recorded): what it reads
    /// is recorded, and what [`crate::passrec::after`] copies of what it
    /// writes.
    #[cfg(feature = "diagnostics")]
    fn record_before(&self, list: &HostList, compute: bool, what: impl FnOnce() -> String) -> Option<crate::passrec::Token> {
        if !crate::passrec::on() {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (targets, depth): (&[usize], _) =
            if compute { (&[], None) } else { (&self.targets, Some((self.depth, self.depth_state != DEPTH_READ))) };
        crate::passrec::before(list, p, what, || self.record_views(p, compute), targets, depth)
    }

    /// The views the tables of `p`'s stages name, as the title's records
    /// have them now: each table's entries the stage names and those it
    /// picks by a root constant (a range of several views is named by its
    /// first; a view the program reaches by a heap index it computes is not
    /// here).
    #[cfg(feature = "diagnostics")]
    fn record_views(&self, p: &HostPipeline, compute: bool) -> Vec<crate::passrec::Named> {
        let roots = self.roots_ref(compute);
        let mut out = Vec::new();
        for stage in &p.stages {
            for table_plan in &stage.plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(table_plan.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> = table_plan
                    .named
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.is_some())
                    .map(|(k, _)| k as u32)
                    .collect();
                for index in &table_plan.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.sort_unstable();
                entries.dedup();
                for k in entries.into_iter().filter(|&k| k < LIST_MOST) {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        out.push(crate::passrec::Named { stage: stage.shader.stage, slot: table_plan.slot, entry: k, view });
                    }
                }
            }
        }
        out
    }

    /// Before a draw in a frame whose targets are dumped: the grid of
    /// pixels of its first target (`capture::probe_cells`), read now or as
    /// the draw before it on this list left it. With the draw's line in the
    /// frame's operations, for [`State::cells_after`].
    #[cfg(feature = "diagnostics")]
    fn cells_before(&self, list: &HostList) -> Option<(u64, usize, u64)> {
        let target = *self.targets.first()?;
        let texture = crate::resource::host_made(target as This)?;
        let (on, of, slot) = CELLS_READ.with(std::cell::Cell::get);
        let before = if on == std::ptr::from_ref(list) as usize && of == target {
            slot
        } else {
            crate::capture::probe_cells(&list.list, texture)?
        };
        Some((crate::capture::last_op(), target, before))
    }

    /// After the draw [`State::cells_before`] was called for: reads the
    /// grid again and notes the two for the frame's `frame-<n>-cells.txt`.
    #[cfg(feature = "diagnostics")]
    fn cells_after(&self, list: &HostList, before: Option<(u64, usize, u64)>) {
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        let Some((op, target, before)) = before else { return };
        let Some(texture) = crate::resource::host_made(target as This) else { return };
        let Some(after) = crate::capture::probe_cells(&list.list, texture) else { return };
        crate::capture::cells_of_draw(op, target, before, after);
        CELLS_READ.with(|c| c.set((std::ptr::from_ref(list) as usize, target, after)));
    }

    /// With `LARP_DUMP_DRAW_BYTES`, in a frame whose targets are dumped,
    /// after the draw's line in the frame's operations and before the draw:
    /// for each stage whose hash the switch names, the views its program
    /// reads, with where the host holds each one's bytes, to
    /// `capture::draw_bytes` (`frame-<n>-bytes.txt`).
    ///
    /// `arguments`: an indirect execution's record, read with the first
    /// named stage. Of a dispatch only that is read.
    #[cfg(feature = "diagnostics")]
    fn draw_bytes(&self, list: &HostList, arguments: Option<crate::capture::ByteView>) {
        let Some(wanted) = crate::capture::bytes_wanted() else { return };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        let mut arguments = arguments;
        // (The draw's line: the dump's own wait adds one.)
        let op = crate::capture::last_op();
        for stage in &p.stages {
            let hash = stage.shader.hash.to_ascii_lowercase();
            let mut entries = wanted.iter().filter(|w| hash.starts_with(w.hash.as_str())).peekable();
            if entries.peek().is_none() {
                continue;
            }
            let follows: Vec<&crate::capture::Follow> = entries.flat_map(|w| &w.follows).collect();
            let (notes, mut views) = if p.compute {
                (vec!["a dispatch: only its arguments are read".to_owned()], Vec::new())
            } else {
                self.bytes_of(stage, &follows)
            };
            if let Some(arguments) = arguments.take() {
                views.insert(0, arguments);
            }
            crate::capture::draw_bytes(list, op, stage.shader.hash.clone(), notes, views);
        }
    }

    /// [`State::draw_bytes`] for one stage of a draw: lines for what is not
    /// read, and the views to read (each with its name in the op record,
    /// its title address, and the host buffer and offset holding its bytes
    /// as the bind found them, or why none is read). Then, per follow, the
    /// source's word and the target's bytes at the offset it gives, or the
    /// bytes of the view its heap pick names.
    #[cfg(feature = "diagnostics")]
    fn bytes_of(
        &self,
        stage: &crate::pipeline::host::Stage,
        follows: &[&crate::capture::Follow],
    ) -> (Vec<String>, Vec<crate::capture::ByteView>) {
        use crate::capture::ByteView;
        // The host buffer, the offset in it, what it is, and the bytes of
        // it from there that hold the view's memory; or why none is read.
        type Host = Result<(ID3D12Resource, u64, String, u64), String>;
        let t = stage.translated();
        let mut notes = Vec::new();
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
            notes.push("reads title memory by address too: those reads are not listed".to_owned());
        }
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
            notes.push("picks buffers from the view heap by index too: only those user data names are listed".to_owned());
        }
        // A host copy at a title address: its buffer and the address's
        // offset there.
        let copy_at = |s: &crate::shadow::Shadow, address: u64| -> (ID3D12Resource, u64, String, u64) {
            // SAFETY: a live buffer.
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let what = format!("copy {} {}", s.id(), s.placement());
            (s.buffer.clone(), s.gpu(address) - base, what, s.left(address))
        };
        // A buffer view's host bytes: the copy the slot's making finds.
        let buffer_view = |view: &View| -> Option<(u64, u64, Host)> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let host = match crate::descriptor::host::buffer_copy(view) {
                Some((s, a, _)) => Ok(copy_at(&s, a)),
                None if len == 0 => Err("an empty view".to_owned()),
                None => Err("no host copy".to_owned()),
            };
            Some((address, len, host))
        };
        // (name, title address, view bytes if known, host)
        let mut base: Vec<(String, u64, Option<u64>, Host)> = Vec::new();
        for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
            for &(slot, _) in views {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                let name = format!("root{slot} {what}");
                let Some(&Root::View(address, size)) = self.roots_ref(false).get(usize::from(slot)) else {
                    notes.push(format!("{name}: not set"));
                    continue;
                };
                if crate::shadow::in_null_page(address) {
                    notes.push(format!("{name} {address:#x}: a null address (a buffer of zeros)"));
                    continue;
                }
                let block = self
                    .upload_blocks
                    .iter()
                    .find(|b| b.start <= address && address - b.start < b.len);
                let host: Host = match block {
                    // A view inside a block the list handed out: the
                    // block's bytes in the list's upload memory.
                    Some(UploadBlock { start, len, copy: Some((buffer, offset, gpu)) })
                        if what != "uav" && (what == "srv" || (gpu + address - start) % 256 == 0) =>
                    {
                        let into = address - start;
                        Ok((buffer.clone(), offset + into, "list upload block".to_owned(), len - into))
                    }
                    Some(UploadBlock { copy: None, .. }) if what != "uav" => {
                        Err("in a list upload block not yet copied".to_owned())
                    }
                    _ => match crate::shadow::find(address, 1) {
                        None => Err("no host copy".to_owned()),
                        // A root constant view not on 256 bytes of a copy
                        // the GPU does not own: filled in scratch (`root_view`).
                        Some(s) if what == "cbv" && s.gpu(address) % 256 != 0 && !s.owned() => Err(
                            "constants not on 256 bytes of their copy: filled from title memory into list scratch at \
                             submission"
                                .to_owned(),
                        ),
                        Some(s) => Ok(copy_at(&s, address)),
                    },
                };
                base.push((name, address, (size != 0).then_some(size), host));
            }
        }
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let kind = format!("{:?}", u.kind).to_ascii_lowercase();
            let name = format!("s{}+{} {kind}", u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                notes.push(format!("{name}: table not set"));
                continue;
            };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                None => notes.push(format!("{name}: no view in the title's slot")),
                Some(View::Constant(address, size)) => {
                    let len = u64::from(size);
                    let on_card = crate::shadow::find(address, len).filter(|s| {
                        let (a, end) = (address as usize, (address + len) as usize);
                        (crate::host::late()
                            && crate::host::flights_write(a, end)
                            && !s.writes_stay()
                            && crate::host::flights_write_only(s, a, end))
                            || ((crate::regions::owned(a, size as usize) || crate::pieces::holds(address, len))
                                && s.owned())
                    });
                    let host = match on_card {
                        // Copied on the card from its host copy, on the list.
                        Some(s) => Ok(copy_at(&s, address)),
                        None => Err("constants: filled from title memory into list scratch at submission".to_owned()),
                    };
                    base.push((name, address, Some(len), host));
                }
                Some(view) => {
                    if let Some((address, len, host)) = buffer_view(&view) {
                        base.push((name, address, Some(len), host));
                    }
                }
            }
        }
        // User data that names a slot of the view heap holding a buffer
        // view (as the op record reads them).
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        for u in &t.host.user_data {
            if let RootType::Other(_) = u.root {
                continue;
            }
            let v = self.user_value(false, u.slot, u.root, u.dword);
            let index = if u.root == RootType::Table { v / 32 } else { v };
            let Some(view) = heap.and_then(|h| h.handle(index)).and_then(crate::descriptor::view) else {
                continue;
            };
            if let Some((address, len, host)) = buffer_view(&view) {
                base.push((format!("u{} heap slot {index}", u.index), address, Some(len), host));
            }
        }
        // The host side of the bytes `by` past a view's first.
        let shift = |host: &Host, by: u64| -> Host {
            match host.clone()? {
                (_, _, what, left) if by >= left => Err(format!("{what}: {by:#x} is past the bytes it holds ({left:#x})")),
                (buffer, offset, what, left) => Ok((buffer, offset + by, what, left - by)),
            }
        };
        let mut views: Vec<ByteView> = base
            .iter()
            .map(|(name, address, len, host)| ByteView {
                label: name.clone(),
                address: *address,
                // A view of unknown length: its first 128 bytes.
                len: len.unwrap_or(128).min(crate::capture::BYTES_SLOT),
                note: len.map(|l| format!("view {l:#x}")).unwrap_or_default(),
                host: host.clone(),
            })
            .collect();
        let named = |n: &str| base.iter().find(|b| b.0.split(' ').next() == Some(n));
        // `len` bytes of a view from byte `by`, in pieces of what one read
        // holds.
        let pieces = |views: &mut Vec<ByteView>, label: &str, note: String, address: u64, host: &Host, by: u64, len: u64| {
            const PIECE: u64 = 128;
            for at in (0..len).step_by(PIECE as usize) {
                views.push(ByteView {
                    label: if at == 0 { label.to_owned() } else { format!("{label} +{at:#x}") },
                    address: address.wrapping_add(by + at),
                    len: (len - at).min(PIECE),
                    note: if at == 0 { note.clone() } else { String::new() },
                    host: shift(host, by + at),
                });
            }
        };
        for f in follows {
            if let Some(pick) = &f.pick {
                let spec = format!("heap@{}", f.source);
                let Some(u) = t
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == pick.user && !matches!(u.root, RootType::Other(_)))
                else {
                    notes.push(format!("{spec}: the program has no such user data"));
                    continue;
                };
                let v = u64::from(self.user_value(false, u.slot, u.root, u.dword));
                let slot = v & pick.slot_mask;
                let picked = heap
                    .and_then(|h| h.handle(slot as u32))
                    .and_then(crate::descriptor::view)
                    .and_then(|view| buffer_view(&view));
                let Some((address, len, host)) = picked else {
                    notes.push(format!("{spec}: value {v:#x}, heap slot {slot} holds no buffer view"));
                    continue;
                };
                let by = ((v >> pick.shift) & pick.element_mask).wrapping_mul(f.scale);
                let note = format!(
                    "value {v:#x}: heap slot {slot}, view {address:#x} of {len:#x} bytes, from byte {by:#x}{}",
                    if by >= len { ", past its end" } else { "" }
                );
                pieces(&mut views, &spec, note, address, &host, by, f.len);
                continue;
            }
            let mut spec = format!("{}@{}.{}", f.target, f.source, f.word);
            if f.shift != 0 {
                spec.push_str(&format!(">>{}", f.shift));
            }
            if f.mask != u64::from(u32::MAX) {
                spec.push_str(&format!("&{}", f.mask));
            }
            spec.push_str(&format!("*{}", f.scale));
            if f.count != 1 {
                spec.push_str(&format!("^{}/{}", f.count, f.stride));
            }
            let Some(source) = named(&f.source) else {
                notes.push(format!("{spec}: the program reads no such view"));
                continue;
            };
            // `None`: the heap slot the value names (`slot@`).
            let target = if f.target == "slot" {
                None
            } else {
                let Some(target) = named(&f.target) else {
                    notes.push(format!("{spec}: the program reads no such view"));
                    continue;
                };
                Some(target)
            };
            // Per heap slot named, the elements that name it.
            let mut slots: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
            let (mut spent, mut unreadable) = (0u64, 0u64);
            for e in 0..f.count {
                let at = e * f.stride + f.word * 4;
                let past = source.2.is_some_and(|l| at + 4 > l);
                if past && f.count > 1 {
                    notes.push(format!("{spec}: element {e} on is past the source view's end"));
                    break;
                }
                if f.count == 1 && target.is_some() {
                    views.push(ByteView {
                        label: format!("{} word {}", f.source, f.word),
                        address: source.1 + at,
                        len: 4,
                        note: if past { "past the view's end".to_owned() } else { String::new() },
                        host: shift(&source.3, at),
                    });
                }
                let mut word = [0u8; 4];
                if !crate::host::read_title((source.1 + at) as *const u8, &mut word) {
                    unreadable += 1;
                    continue;
                }
                let word = u64::from(u32::from_le_bytes(word));
                let by = ((word >> f.shift) & f.mask).wrapping_mul(f.scale);
                let Some(target) = target else {
                    slots.entry(by).or_default().push(e);
                    continue;
                };
                if spent + f.len > crate::capture::FOLLOW_MOST {
                    notes.push(format!("{spec}: elements from {e} on not read (more than the bytes one follow reads)"));
                    break;
                }
                spent += f.len;
                let note = format!(
                    "word {word:#x} -> {by:#x} into the view{}",
                    if target.2.is_some_and(|l| by >= l) { ", past its end" } else { "" }
                );
                let label = if f.count == 1 {
                    format!("{}@{}.{}", f.target, f.source, f.word)
                } else {
                    format!("{}@{}.{}[{e}]", f.target, f.source, f.word)
                };
                pieces(&mut views, &label, note, target.1, &target.3, by, f.len);
            }
            if unreadable > 0 {
                notes.push(format!("{spec}: the source's word is unreadable in {unreadable} element(s)"));
            }
            let view_heap = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers());
            for (index, elements) in &slots {
                let mut named_by: Vec<String> = elements.iter().take(8).map(u64::to_string).collect();
                if elements.len() > 8 {
                    named_by.push(format!("and {} more", elements.len() - 8));
                }
                let what = match (u32::try_from(*index), view_heap) {
                    (Err(_), _) => "past any heap".to_owned(),
                    (_, None) => "no view heap set".to_owned(),
                    (Ok(index), Some(h)) => match h.host() {
                        Some(host) => host.describe_pick(index, h.handle(index)),
                        None => "the view heap has no host heap".to_owned(),
                    },
                };
                notes.push(format!(
                    "{spec}: heap slot {index} (named by {} element(s): {}): {what}",
                    elements.len(),
                    named_by.join(" ")
                ));
            }
        }
        (notes, views)
    }

    /// What a draw or dispatch runs, for the device-removed report of a
    /// build without diagnostics (`HostList::note_program`): its kind and
    /// the pipeline, whose name is its programs'.
    #[cfg(not(feature = "diagnostics"))]
    fn program_text(&self, kind: &str) -> String {
        match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) => format!("{kind} {}", p.name),
            None => kind.to_owned(),
        }
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        let _ = write!(text, " {{mem {}}}", self.placements(&kind, compute).join(","));
        // The timing run's slowest programs: everything they bind, said in
        // the report (`crate::copystat::where_wanted`).
        if crate::host::timing_run()
            && let Some(key) = crate::copystat::where_wanted(&text)
        {
            crate::copystat::where_note(key, self.where_text(&kind, compute));
        }
        text
    }

    /// `LARP_WATCH_PICKS` (`crate::pickwatch`): for a stage of `p` that
    /// is the watched program, the slots it picks by the indices in its
    /// table, each with what the host heap holds there now, and the four
    /// floats of its constants.
    #[cfg(feature = "diagnostics")]
    fn watch_picks(&self, p: &HostPipeline, compute: bool) {
        use crate::pickwatch;
        let Some(w) = pickwatch::wanted() else { return };
        if self.heaps[0] == 0 {
            return;
        }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let Some(host) = heap.host() else { return };
        // The view the listing names `s<slot>+<dword>`.
        let named = |(slot, dword): pickwatch::Named| match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        for stage in &p.stages {
            let program = stage.shader.hash.to_string();
            if !program.starts_with(&w.hash) {
                continue;
            }
            let t = stage.translated();
            let Some(u) = t.host.user_data.iter().find(|u| u.index == w.user) else { continue };
            let offset = match u.root {
                RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                _ => self.user_value(compute, u.slot, u.root, u.dword),
            };
            let Some(View::Placed(_, _, desc)) = named(w.heap_view) else { continue };
            let table = (u64::from(desc[10]) | u64::from(desc[11]) << 32) + u64::from(offset);
            for &at in &w.offsets {
                let Some(slot) = pickwatch::peek::<u32>(table + u64::from(at)) else { continue };
                let handle = heap.handle(slot);
                if pickwatch::pick_changed(table, at, slot, host.pick_key(slot, handle)) {
                    pickwatch::say_pick(&program, table, at, slot, &host.describe_pick(slot, handle));
                }
            }
            // The floats' view: constants, or a buffer view (the glass reads
            // them from the first record of a buffer view of its draw).
            let floats_at = w.constants.and_then(|(view, byte)| {
                let address = match named(view)? {
                    View::Constant(address, _) => address,
                    view => crate::descriptor::host::buffer_range(&view)?.0,
                };
                Some(address + u64::from(byte))
            });
            if let Some(at) = floats_at
                && let Some(values) = pickwatch::peek::<[f32; 4]>(at)
            {
                pickwatch::floats(&program, table, values);
            }
        }
    }

    /// The heap of the element stride table of the bound view heap
    /// ([`larp_shader::emit::SLOT_STRIDES`]; diagnostics).
    #[cfg(feature = "diagnostics")]
    fn strides_heap(&self) -> Option<String> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        Some(crate::host::heap_kind(heap.host()?.strides_buffer()?))
    }

    /// Everything a command binds, for the timing run's report on the
    /// slowest programs (diagnostics): the command (group counts of a
    /// dispatch; an indirect one's arguments are the card's, written
    /// before it runs, and are not read here), then per stage its root
    /// views and the views its tables name, each with the title range, the
    /// host copy's range and placement ([`crate::shadow::Shadow::placement`])
    /// and the heap its buffer was made in, whether the program may write
    /// it, textures with their size and heap; our directory of title memory
    /// by address with what it numbers, our fault notes and stride table;
    /// a draw's vertex and index buffers.
    #[cfg(feature = "diagnostics")]
    fn where_text(&self, kind: &str, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return format!("{kind}: no host pipeline");
        };
        let copy = |s: &crate::shadow::Shadow| {
            let (start, len) = s.span();
            format!(
                "copy {start:#x}+{len:#x} {} {}{}",
                s.placement(),
                crate::host::heap_kind(&s.buffer),
                if s.writes_pending() { " (shader writes pending)" } else { "" }
            )
        };
        let texture = |r: This| {
            crate::resource::host_made(r).map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!(
                    "texture dim {} {}x{}x{} mips {} f{} {}",
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::heap_kind(t)
                )
            })
        };
        let mut text = format!("{kind} {}", p.name);
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}: stores {} stores-by-address {}", stage.shader.hash, t.stores, t.stores_by_address);
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                let _ = write!(text, "; reads title memory by address: {}", crate::memory::where_text());
            }
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
                let _ = write!(
                    text,
                    "; picks buffers from the view heap by index (any buffer view of the heap; not listed), stride table {}",
                    self.strides_heap().unwrap_or_else(|| "none".into())
                );
            }
            for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav (written)")] {
                for &(slot, _) in views {
                    if slot >= larp_shader::emit::sites::SLOT_RTAS {
                        continue;
                    }
                    match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, size)) => {
                            let host = crate::shadow::find(address, 1).map(|s| copy(&s)).unwrap_or_else(|| "no copy".into());
                            let _ = write!(text, "; root {slot} {what} {address:#x} size {size:#x}: {host}");
                        }
                        _ => {
                            let _ = write!(text, "; root {slot} {what} not set");
                        }
                    }
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    let _ = write!(text, "; table {}+{} {:?} not set", u.slot, u.table_offset_dwords, u.kind);
                    continue;
                };
                let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4);
                let what = match &view {
                    None => "no view".to_owned(),
                    Some(View::Constant(address, size)) => format!("constants {address:#x} size {size:#x} (scratch: up)"),
                    Some(v) => match crate::descriptor::host::buffer_copy(v) {
                        Some((s, address, len)) => format!("buffer {address:#x} size {len:#x}: {}", copy(&s)),
                        None => match v {
                            View::Shader(r, _) | View::Unordered(r, ..) => {
                                texture(*r as This).unwrap_or_else(|| describe(Some(v)))
                            }
                            _ => describe(Some(v)),
                        },
                    },
                };
                let written = matches!(view, Some(View::Unordered(..)) | Some(View::Placed(true, ..)));
                let _ = write!(
                    text,
                    "; table {}+{} {:?}{}: {what}",
                    u.slot,
                    u.table_offset_dwords,
                    u.kind,
                    if written { " (written)" } else { "" }
                );
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 {
                    let host = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                        .map(|s| copy(&s))
                        .unwrap_or_else(|| "no copy".into());
                    let _ = write!(text, "; vertex {slot} {:#x} size {:#x}: {host}", v.address, v.size);
                }
            }
            if kind.starts_with("indexed") {
                let host = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
                    .map(|s| copy(&s))
                    .unwrap_or_else(|| "no copy".into());
                let _ = write!(text, "; index {:#x} size {:#x}: {host}", self.index.address, self.index.size);
            }
            for &t in &self.targets {
                if let Some(d) = texture(t as This) {
                    let _ = write!(text, "; target {d}");
                }
            }
            if let Some(d) = texture(self.depth as This) {
                let _ = write!(text, "; depth {d}");
            }
        }
        text
    }

    /// Where the buffer memory a command reads lives (diagnostics, for the
    /// timing run's sums by placement, `crate::copystat`): for its root
    /// views, vertex and index buffers and the buffer views of its tables,
    /// each host copy's [`crate::shadow::Shadow::placement`], and "up" for
    /// constant buffer views of tables (filled in scratch memory, or on the
    /// card behind flights). Views picked by index from the heap are not
    /// looked at.
    #[cfg(feature = "diagnostics")]
    fn placements(&self, kind: &str, compute: bool) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut add = |what: &'static str| {
            if !out.contains(&what) {
                out.push(what);
            }
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        for stage in &p.stages {
            // Our own buffers of a program that reads title memory by
            // address or picks buffers from the heap by index.
            let host = &stage.translated().host;
            if host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                match crate::memory::directory_in_pc() {
                    Some(true) => add("dir-pc"),
                    Some(false) => add("dir-card"),
                    None => {}
                }
            }
            if host.root_uavs.contains(&larp_shader::emit::SLOT_FAULTS) {
                add("faults-pc");
            }
            if host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES)
                && self.strides_heap().is_some_and(|h| h.contains("PC memory"))
            {
                add("strides-pc");
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot))
                    && let Some(s) = crate::shadow::find(*address, 1)
                {
                    add(s.placement());
                }
            }
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(..)) => add("up"),
                    Some(view) => {
                        if let Some((s, _, _)) = crate::descriptor::host::buffer_copy(&view) {
                            add(s.placement());
                        }
                    }
                    None => {}
                }
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0
                    && v.address != 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                {
                    add(s.placement());
                }
            }
            if kind.starts_with("indexed")
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
            {
                add(s.placement());
            }
        }
        out
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        crate::bindsame::runs::mark(crate::bindsame::runs::COMMAND);
        self.flush_multidraw(list);
        if self.masked_out() {
            return;
        }
        // More than 65,535 groups in a dimension is undefined on the host
        // (D3D12's limit); cut to that, said once.
        let x = if x > 65_535 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(groups = x, "a mesh dispatch over 65,535 groups is cut to 65,535"));
            65_535
        } else {
            x
        };
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        self.meshvs_convertible = true;
        self.feed_count = Some(crate::meshvs::feed::Count::Direct(x));
        let ran = if self.prepare_for(list, false, true) {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("mesh {x}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("mesh"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || format!("mesh {x}"));
            // SAFETY: an open list7 (inherits ID3D12GraphicsCommandList6) with everything set.
            let bits = self.probe_call(crate::perfprobe::MESH, u64::from(x));
            // (`LARP_MESHVS`, count mode: counted, and on a sampled frame inside a statistics query)
            let sampled = if crate::meshvs::counting() { self.meshvs_call(list, crate::meshvs::Call::Direct(x)) } else { None };
            if self.meshvs_draw != 0 {
                // (`LARP_MESHVS=1`: the bound pipeline is a vertex-form variant; group i is instance i)
                let draw = self.meshvs_begin(list);
                if let Some(step) = crate::meshvs::feed::step() {
                    if let Some(job) = self.feed_job(list) {
                        // SAFETY: an open list with the variant, the triangle list, the group stream and the step's index data set.
                        self.probed(list, bits, || unsafe { step.draw(&list.list, job) });
                    }
                } else if let Some(indexed) = crate::meshvs::indexed() {
                    // SAFETY: an open list with the variant, the triangle list, the group stream and the index buffer set.
                    self.probed(list, bits, || unsafe { indexed.draw(&list.list, &draw.records, x) });
                } else {
                    let (vertices, _) = crate::meshvs::launched(draw);
                    // SAFETY: an open list with the variant, the triangle list and the group stream set.
                    self.probed(list, bits, || unsafe { crate::meshvs::Fixed::draw(&list.list, vertices, x) });
                }
            } else {
                self.probed(list, bits, || unsafe { list.list7.DispatchMesh(x, 1, 1) });
            }
            if let Some(open) = sampled {
                crate::meshvs::end(&list.list, open);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
            true
        } else {
            false
        };
        self.queried(list, ran);
        if !ran {
            if crate::meshvs::counting() {
                self.meshvs_missed();
            }
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// `LARP_MESHVS`, count mode: a mesh call of the bound pipeline is about to be drawn.
    /// Counted by its kind and by whether the quad mask variant draws it; on a sampled frame
    /// a statistics query is begun around it, for the caller to end behind the call.
    #[cold]
    fn meshvs_call(&self, list: &HostList, call: crate::meshvs::Call) -> Option<crate::meshvs::Open> {
        let counts = crate::pipeline::meshvs_counts(self.pipeline as This)?;
        if let Some((form, quad)) = self.meshvs_taken {
            // (`LARP_MESHVS=1`: the form was chosen where the pipeline was, `State::meshvs_form`)
            counts.call(call, quad);
            counts.form(form, call);
            return crate::meshvs::begin(&list.list, counts, call, form == crate::meshvs::Form::Vertex);
        }
        // (the pipeline just bound is the title pipeline's own, or its quad mask variant)
        let own = crate::pipeline::host_pipeline(self.pipeline as This).map(|p| p.pso.as_raw() as usize);
        counts.call(call, own.is_some_and(|own| own != self.host_pipeline));
        crate::meshvs::begin(&list.list, counts, call, false)
    }

    /// `LARP_MESHVS=1`: the host pipeline of the mesh call being prepared. `own` is the
    /// title pipeline's mesh pipeline and `p` what the call would be drawn with (`own`, or
    /// its quad mask variant): `p`'s vertex-form variant if the call can be converted, the
    /// variant is made and the filter passes the program (`crate::meshvs::take`), else `p`.
    /// What was chosen is kept for the call and for the counts.
    fn meshvs_form<'p>(&mut self, list: &HostList, own: &'p HostPipeline, p: &'p HostPipeline) -> &'p HostPipeline {
        use crate::pipeline::vertex::State as Made;
        let this = self.pipeline as This;
        let quad = !std::ptr::eq(own, p);
        let convertible = std::mem::take(&mut self.meshvs_convertible);
        let mut variant = None;
        let form = crate::meshvs::take(
            convertible,
            || match crate::pipeline::vertex_pipeline(this, quad) {
                Made::Ready(v) => match &v.vertex_form {
                    Some(draw) => {
                        variant = Some((v, draw));
                        crate::meshvs::Variant::Ready(draw.class)
                    }
                    None => crate::meshvs::Variant::Refused,
                },
                Made::Making => crate::meshvs::Variant::Making,
                Made::Refused => crate::meshvs::Variant::Refused,
            },
            |class| crate::pipeline::meshvs_passes(this, class),
        );
        self.feed_call = None;
        let form = match (form, variant) {
            (crate::meshvs::Form::Vertex, Some((_, draw))) if crate::meshvs::feed::asked() && !self.feed_call(list, draw) => {
                crate::meshvs::Form::Mesh(crate::meshvs::Why::Unfed)
            }
            _ => form,
        };
        self.meshvs_taken = Some((form, quad));
        match (form, variant) {
            (crate::meshvs::Form::Vertex, Some((v, draw))) => {
                self.meshvs_draw = std::ptr::from_ref(draw) as usize;
                self.meshvs_pipeline = std::ptr::from_ref(v) as usize;
                v
            }
            _ => {
                self.meshvs_draw = 0;
                self.meshvs_pipeline = 0;
                p
            }
        }
    }

    /// `LARP_MESHVS_INDEXED=2`: whether the mesh call being prepared is drawn with index data of
    /// ours, which the step in front of the list makes at its submission: a job is held for it.
    fn feed_call(&mut self, list: &HostList, draw: &crate::pipeline::host::VertexDraw) -> bool {
        use crate::meshvs::feed;
        let (Some(count), Some(reads), Some(step)) = (self.feed_count.take(), draw.reads.as_ref(), feed::step()) else { return false };
        if self.heaps[0] == 0 || reads.refused.load(Ordering::Relaxed) {
            return false;
        }
        let constant = reads.constant.map_or(0, |(slot, root, dword)| self.user_value(false, slot, root, dword));
        let Some(needs) = reads.layout.needs(constant) else { return false };
        // The lists of meshlets are at a place of the view heap the constant says; those a word
        // of the offsets buffer names are written with it.
        let listed = needs.constant & feed::LISTED != 0 && needs.constant & feed::BY_OFFSET == 0;
        let lists = if listed { self.feed_view(needs.constant & 0x3ff) } else { None };
        let range = |place: Option<(u8, u32)>| {
            let (slot, entry) = place?;
            let Some(Root::Table(table)) = self.graphics.get(usize::from(slot)) else { return None };
            let view = crate::descriptor::view(table + u64::from(entry) * 32)?;
            crate::descriptor::host::ahead_range(&view).map(|(at, len)| (at, at + len))
        };
        let offsets = range(reads.offsets.filter(|_| needs.offsets));
        // (of the constants the one word the step reads: they lie in a ring other draws' are in)
        let named = range(reads.constants.filter(|_| needs.constants)).map(|(at, _)| (at + feed::LISTS_VIEW_AT, at + feed::LISTS_VIEW_AT + 4));
        let asked = feed::Asked {
            program: reads.program,
            count,
            reads: [lists, offsets, named],
            constants: needs.constants,
            heap: self.heaps[0],
            together: crate::recordcpu::JOBS_TOGETHER.on(),
        };
        let Some(job) = list.feed.reserve(step, &asked, || self.feed_heap(list)) else { return false };
        let kept = asked.together;
        self.feed_call = Some(FedCall { reads: std::ptr::from_ref(reads) as usize, needs, count, job, kept, words: None });
        true
    }

    /// The title memory of the buffer whose view is at `place` of the bound view heap.
    fn feed_view(&mut self, place: u32) -> Option<(u64, u64)> {
        let title = self.heaps[0];
        if let Some((heap, at, range)) = self.feed_seen
            && (heap, at) == (title, place)
        {
            return range;
        }
        let view = crate::descriptor::heap(title as This).handle(place).and_then(crate::descriptor::view);
        let range = view.and_then(|view| crate::descriptor::host::ahead_range(&view)).map(|(at, len)| (at, at + len));
        self.feed_seen = Some((title, place, range));
        range
    }

    /// The bound view heap as the index data step sets it.
    fn feed_heap(&mut self, list: &HostList) -> Option<crate::meshvs::feed::HeapAt> {
        let title = self.heaps[0];
        let host = crate::descriptor::heap(title as This).host()?;
        Some(crate::meshvs::feed::HeapAt {
            title,
            heap: host.heap.clone(),
            start: host.gpu_handle(0),
            shifts: self.view_shifts(list)?,
            null_slot: host.title_null(),
        })
    }

    /// In the bind of a call [`State::feed_call`] took, behind its mesh stage's lists.
    fn feed_words(&mut self) {
        let Some(call) = self.feed_call.as_ref() else { return };
        // SAFETY: a field of a made variant, which is never let go (`crate::pipeline::vertex`).
        let reads = unsafe { &*(call.reads as *const crate::meshvs::feed::Reads) };
        let word = |needed: bool, place: Option<(u8, u32)>| {
            if needed { place.and_then(|(slot, entry)| self.listed_word(false, slot, entry)) } else { Some(0) }
        };
        let words = (|| {
            Some([word(true, Some(reads.mesh))?, word(call.needs.offsets, reads.offsets)?, word(call.needs.constants, reads.constants)?])
        })();
        if let Some(call) = self.feed_call.as_mut() {
            call.words = words;
        }
    }

    /// The job of the call [`State::feed_call`] took, written now that it is bound; `None`: the
    /// call is not drawn (its bind listed no word for what its look-up reads: said once, and
    /// its program is drawn in mesh form from here on).
    fn feed_job(&mut self, list: &HostList) -> Option<u32> {
        let call = self.feed_call.take()?;
        // SAFETY: as in `feed_words`.
        let reads = unsafe { &*(call.reads as *const crate::meshvs::feed::Reads) };
        let Some(words) = call.words else {
            reads.refused.store(true, Ordering::Relaxed);
            once!(program = format_args!("{:016x}", reads.program), "meshvs: a mesh call was not drawn, its bind lists no word for its index data");
            return None;
        };
        let step = crate::meshvs::feed::step()?;
        if call.kept {
            list.feed.write(step, call.job, words, call.needs.constant, &reads.layout, call.count);
        } else {
            step.write(call.job, words, call.needs.constant, &reads.layout, call.count);
        }
        Some(call.job)
    }

    /// `LARP_MESHVS=1`, before a call in vertex form is recorded: the triangle list and the
    /// group stream on the host list unless the call before left them there, and what the
    /// call needs of the variant [`State::meshvs_form`] chose.
    fn meshvs_begin<'p>(&mut self, list: &HostList) -> &'p crate::pipeline::host::VertexDraw {
        // SAFETY: the address of a made variant's own field, set by `meshvs_form` for this
        // call; a variant made is never let go (`crate::pipeline::vertex`).
        let draw = unsafe { &*(self.meshvs_draw as *const crate::pipeline::host::VertexDraw) };
        if self.meshvs_input.take() {
            // The title's vertex buffers are set again by its next draw that reads them.
            self.input_vertex = None;
            if !self.same_state(list, crate::samestate::Set::Topology(4)) {
                // SAFETY: an open list.
                unsafe { list.list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4)) };
            }
            if let Some(fixed) = crate::meshvs::fixed() {
                // SAFETY: an open list.
                unsafe { fixed.bind_groups(&list.list) };
            }
            if let Some(step) = crate::meshvs::feed::step() {
                self.input_index = None;
                // SAFETY: an open list.
                unsafe { step.bind(&list.list) };
            }
            if let Some(indexed) = crate::meshvs::indexed() {
                self.input_index = None;
                // SAFETY: an open list.
                unsafe { indexed.bind(&list.list) };
            }
        }
        draw
    }

    /// `LARP_MESHVS`, count mode: a mesh call of the bound pipeline was not drawn.
    #[cold]
    fn meshvs_missed(&self) {
        let Some(counts) = crate::pipeline::meshvs_counts(self.pipeline as This) else { return };
        let probe = crate::perfprobe::active()
            && crate::pipeline::probe(self.pipeline as This, crate::perfprobe::MESH) & crate::perfprobe::DROP != 0;
        counts.missed(if probe { crate::meshvs::Missed::Probe } else { crate::meshvs::Missed::Other });
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// The host slot of the title's slot that the table entry `u` names,
    /// made from the title's record, and the memory of its view made
    /// readable for the draw.
    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        if let Some(view) = host.mirror(index, handle, true) {
            // Why the slot reads nothing: as made now, or as made before.
            #[cfg(feature = "diagnostics")]
            {
                let now = crate::nullviews::last();
                let why = if now != 0 { now } else { host.null_why(index) };
                crate::nullviews::note(why, u.slot, u.table_offset_dwords, &view);
            }
            readable(list, u.kind, &view, None);
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::is_texture_view(&view) {
                crate::texlevels::bind(std::ptr::from_ref(list) as usize, handle);
            }
        }
    }

    /// Whether the table entry `u` names lies at or past the host heap's
    /// count: the title's slot there has no host slot of its own.
    fn past_host(&self, u: &UsedResource, compute: bool) -> bool {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return false;
        };
        let end = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(table) else {
            return false;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
            return false;
        };
        index >= host.count()
    }

    /// Binds a stage's bindings promoted out of its tables
    /// (`pipeline::host::Stage::promoted`): a view's or UAV's table at the
    /// heap slot this bind's lists hold for its entry (`listed`: the lists
    /// were made, [`Self::listed_word`]), the slot the program would read
    /// from them; a sampler table's where the host's sampler heap holds the
    /// title's table from its first sampler on. A word that names no slot of
    /// the heap binds the null slot. False (the draw is dropped, said once):
    /// no lists, no view heap, a sampler table not bound or not in a sampler
    /// heap. Port of skuza-oss/vodka v0.8.1 (da4549a) promoted table binds
    /// (`draw.rs`), GPL-3.0, without its copies.
    fn bind_promoted(
        &mut self,
        list: &HostList,
        compute: bool,
        promoted: &[crate::pipeline::host::PromotedTable],
        listed: bool,
    ) -> Option<u32> {
        // The raw buffers' shifts (`USER_PROMOTED_SRV_SHIFTS`).
        let mut shifts = 0u32;
        for p in promoted {
            let handle = if p.samplers {
                let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(p.slot)) else {
                    once!(slot = p.slot, "draw: dropped, a sampler table promoted to a root table is not bound");
                    return None;
                };
                // (its first sampler's record, 16 bytes each, where `past_host` finds an entry)
                let first = table + u64::from(p.first) * 16;
                let heap = self.heap_of(table).filter(|h| h.samplers());
                let Some((host, index)) = heap.and_then(|h| Some((h.host()?, h.index(first)?))) else {
                    once!(slot = p.slot, "draw: dropped, a sampler table promoted to a root table is in no host sampler heap");
                    return None;
                };
                // (a range that would pass the heap's end begins earlier, said once: never read
                // past it; the samplers past it are not mirrored either, `past_host`)
                let start = index.min(host.count().saturating_sub(u32::from(p.count)));
                if start != index {
                    once!(slot = p.slot, index, count = p.count, "promoted samplers: the table passes the host sampler heap's end, bound earlier");
                }
                host.gpu_handle(start)
            } else {
                let host = match self.heaps[0] {
                    0 => None,
                    h => crate::descriptor::heap(h as This).host(),
                };
                let (Some(host), true) = (host, listed) else {
                    once!("draw: dropped, a view promoted to a root table has no lists to read its slot from");
                    return None;
                };
                // (any slot of the heap: a list names most views in the staged region, past
                // the title's slots, `HostHeap::slots`)
                let word = self.listed_word(compute, p.slot, p.first);
                let slot = promoted_slot(word, host.slots()).unwrap_or_else(|| {
                    once!(
                        slot = p.slot,
                        entry = p.first,
                        ?word,
                        "promoted view: its entry names no slot of the view heap, it reads the null slot"
                    );
                    host.title_null()
                });
                // (a raw buffer: the bytes its view at the slot begins early by)
                if let Some(field) = p.shift {
                    shifts |= shift_field(field, host.shift(slot));
                }
                host.gpu_handle(slot)
            };
            // SAFETY: an open list; the descriptors are in the heaps the list has set.
            unsafe { self.sent.set(list, compute, p.param, Arg::Table, handle.ptr) };
        }
        Some(shifts)
    }

    /// Binds a bound form's root views of table entries (`LARP_REPLACE_BOUND`,
    /// `pipeline::host::Stage::bound_cbvs`, `bound_srvs`): each constant view at its first byte
    /// ([`State::bound_cbv_at`]), each raw view on 16 bytes at or before its own
    /// ([`State::bound_srv_at`]). The raw views' shifts, in their fields of the user-data dword
    /// `USER_PROMOTED_SRV_SHIFTS`; None (the draw dropped) where no bytes could be bound, not
    /// even zeros. A table the title has not set, or an entry that holds no view of the kind,
    /// reads zeros (vodka's `promoted_cbv_gpu_tracked` and `promoted_srv_gpu_with`, skuza-oss/vodka
    /// v0.8.1, da4549a, GPL-3.0).
    fn bind_bound(&mut self, list: &HostList, compute: bool, stage: &crate::pipeline::host::Stage) -> Option<u32> {
        let handle = |roots: &[Root], slot: u8, entry: u32| match roots.get(usize::from(slot)) {
            Some(&Root::Table(table)) if table != 0 => Some(table + u64::from(entry) * 32),
            _ => None,
        };
        for &(_reg, slot, entry, param) in &stage.bound_cbvs {
            let view = handle(self.roots_ref(compute), slot, entry).and_then(crate::descriptor::view);
            let gpu = match view {
                Some(View::Constant(address, size)) => self.bound_cbv_at(list, address, size),
                _ => crate::shadow::zeros(),
            };
            let Some(gpu) = gpu else {
                once!("draw: dropped, a bound form's root constant view has no bytes to bind");
                return None;
            };
            if stage.bound_cbvs_tabled {
                if !self.table_cbv_table(list, compute, param, gpu) {
                    return None;
                }
                continue;
            }
            // SAFETY: an open list; the address is in live memory the list holds, on 256 bytes.
            unsafe { self.sent.set(list, compute, param, Arg::Cbv, gpu) };
        }
        let mut shifts = 0;
        for &(field, slot, entry, need, param) in &stage.bound_srvs {
            let at = match handle(self.roots_ref(compute), slot, entry) {
                Some(handle) => self.bound_srv_at(list, handle, need),
                None => crate::shadow::zeros().map(|gpu| (gpu, 0)),
            };
            let Some((gpu, bias)) = at else {
                once!("draw: dropped, a bound form's root raw view has no bytes to bind");
                return None;
            };
            shifts |= shift_field(field, bias);
            // SAFETY: an open list; the address is in live memory the list holds, on 16 bytes,
            // with the bytes the program reads after it.
            unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
        }
        Some(shifts)
    }

    /// Where a bound form reads a table's constant view of `size` bytes at `address` as a root
    /// constant view: at its first byte, on 256 bytes (the program adds no bias rows, unlike a
    /// table constant view read as a root constant buffer, [`table_cbv_at`]). In the fed heap at
    /// its bytes where they begin on 256 bytes with the view's room; elsewhere where
    /// [`table_constants_elsewhere`] puts them. Zeros for a null view or no room.
    fn bound_cbv_at(&mut self, list: &HostList, address: u64, size: u32) -> Option<u64> {
        if address == 0 || size == 0 || crate::shadow::in_null_page(address) {
            return crate::shadow::zeros();
        }
        let room = u64::from(size).next_multiple_of(256);
        if crate::heapfeed::holds(address, u64::from(size))
            && let Some(shadow) = self.memo.find_fed(address, u64::from(size), Asker::Constants)
            && shadow.fed()
        {
            let gpu = shadow.gpu(address);
            if gpu.is_multiple_of(256) && shadow.room(address) >= room {
                self.memo.hold_fed(list, shadow, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
                return Some(gpu);
            }
        }
        if let Some((gpu, _)) = self.memo.constants_known(list, address, size, ConstantsAs::Bound) {
            return Some(gpu);
        }
        match table_constants_elsewhere(list, &mut self.memo, address, size) {
            Some(Constants::At(buffer, offset, stands)) => {
                // SAFETY: a live buffer.
                let (base, width) = unsafe { (buffer.GetGPUVirtualAddress(), buffer.GetDesc().Width) };
                if offset + room <= width && (base + offset).is_multiple_of(256) {
                    list.keep(&buffer);
                    self.memo.keep_constants((address, size, ConstantsAs::Bound), (base + offset, 0), stands);
                    return Some(base + offset);
                }
                crate::shadow::zeros()
            }
            _ => crate::shadow::zeros(),
        }
    }

    /// Where a bound form reads the view at table slot `handle` as a root raw view of `need`
    /// bytes: the address to bind, on 16 bytes at or before the view, and the bytes (0, 4, 8 or
    /// 12) it begins early by. At the view's bytes where their copy (the fed heap's, a block the
    /// list handed out, or the host copy the view's slot shows) has `need` bytes from them; else
    /// a copy of the view's bytes with zeros after them ([`State::bound_srv_padded`]: a raw read
    /// past a console view's end reads zeros, a root view has no bounds). Zeros for a null view,
    /// one of another kind, or one not on 4 bytes.
    fn bound_srv_at(&mut self, list: &HostList, handle: u64, need: u32) -> Option<(u64, u32)> {
        let zeros = || crate::shadow::zeros().map(|gpu| (gpu, 0));
        let need = u64::from(need.max(16));
        // A view of bytes of the fed heap: where the heap holds them.
        if let Some((at, len)) =
            crate::descriptor::staged_record(handle).and_then(|r| crate::descriptor::stage::carried_bytes(&r))
        {
            if len == 0 || !at.is_multiple_of(4) {
                return zeros();
            }
            if u64::from(len) >= need
                && let Some(copy) = self.memo.find_fed(at, need, Asker::TableView)
            {
                let gpu = copy.gpu(at);
                let bias = gpu & 15;
                if bias.is_multiple_of(4) && copy.offset_in(at).is_some_and(|o| o >= bias) && copy.room(at) >= need {
                    self.memo.hold_fed(list, copy, at, need, Ask::sized(Who::TableSrv, need));
                    return Some((gpu - bias, bias as u32));
                }
            }
            return Self::bound_srv_padded(list, at, u64::from(len), need, crate::host::StepFrom::FillTable).or_else(zeros);
        }
        let Some(view) = crate::descriptor::view(handle) else {
            return zeros();
        };
        let (address, len) = match &view {
            View::Constant(address, size) => (*address, u64::from(*size)),
            v => match crate::descriptor::host::buffer_range(v) {
                Some(range) => range,
                None => return zeros(),
            },
        };
        if address == 0 || len == 0 || !address.is_multiple_of(4) || crate::shadow::in_null_page(address) {
            return zeros();
        }
        // Inside a block the list handed out: the block's bytes.
        if let Some(left) =
            self.upload_blocks.iter().find(|b| b.start <= address && address - b.start < b.len).map(|b| b.start + b.len - address)
        {
            if len >= need
                && left >= need
                && let Some((_, gpu)) = self.upload_view(list, address)
            {
                let bias = gpu & 15;
                return Some((gpu - bias, bias as u32));
            }
            return Self::bound_srv_padded(list, address, len.min(left), need, crate::host::StepFrom::FillUpload).or_else(zeros);
        }
        let direct = |copy: &std::sync::Arc<crate::shadow::Shadow>| -> Option<(u64, u32)> {
            let gpu = copy.gpu(address);
            let bias = gpu & 15;
            let fits = len >= need && copy.offset_in(address).is_some_and(|o| o >= bias) && copy.room(address) >= need;
            (fits && bias.is_multiple_of(4)).then(|| {
                copy.refresh(list, address, need.min(copy.left(address)), Ask::sized(Who::TableSrv, need));
                (gpu - bias, bias as u32)
            })
        };
        let found = match &view {
            View::Constant(..) => self.memo.find_ref(address, 1, Asker::RootSrv).and_then(direct),
            // (the copy the view's slot shows, `buffer_copy`, as the table lists read)
            v => crate::descriptor::host::buffer_copy(v).and_then(|(copy, _, _)| direct(&*copy)),
        };
        found.or_else(|| Self::bound_srv_padded(list, address, len, need, crate::host::StepFrom::FillTable)).or_else(zeros)
    }

    /// A bound form's root raw view of `need` bytes made of the `len` bytes at `address` (fewer
    /// than its program reads, or where no copy has room for them) and zeros after them, in the
    /// list's scratch memory, filled when the list is submitted: for title memory the CPU writes.
    /// None for memory the card writes (no CPU copy of its bytes is current) or no scratch.
    fn bound_srv_padded(list: &HostList, address: u64, len: u64, need: u64, from: crate::host::StepFrom) -> Option<(u64, u32)> {
        let len = len.min(need);
        if crate::regions::touches_owned(address as usize, len as usize)
            || crate::pieces::holds(address, len)
            || (crate::host::late() && crate::host::flights_write(address as usize, (address + len) as usize))
        {
            once!(
                address = format_args!("{address:#x}"),
                len,
                need,
                "bound form: a root raw view shorter than its program reads, of memory the card writes, reads zeros"
            );
            return None;
        }
        let (_, _, gpu, to) = list.scratch_view(need)?;
        // SAFETY: `need` bytes of mapped scratch memory the list holds until its reset; `len <= need`.
        unsafe { std::ptr::write_bytes(to.add(len as usize), 0, (need - len) as usize) };
        list.defer_fill(to, address as *const u8, len as usize, from);
        Some((gpu, 0))
    }

    /// The word this bind's lists ([`Self::table_lists`]) hold for entry
    /// `entry` of the table at root parameter `slot`: None for a table they do
    /// not list, or an entry past its list.
    fn listed_word(&self, compute: bool, slot: u8, entry: u32) -> Option<u32> {
        let placed = self.scratch.starts.iter().find(|p| p.slot == slot)?;
        let words: &[u32] = match placed.source {
            Source::Table(at) => &self.built_ref(compute, at).words,
            Source::Own(start) => self.scratch.words.get(start..start + placed.len)?,
        };
        words.get(..placed.len.min(words.len()))?.get(entry as usize).copied()
    }

    /// For a stage that reads no table through lists: the host slots of
    /// the entries `used` names in sampler tables, made from the title's
    /// records. (The translator reads every view descriptor of a table
    /// through the stage's lists; such a stage reads samplers alone through
    /// its tables.)
    fn sampler_tables(&self, list: &HostList, used: &[UsedResource], compute: bool) {
        #[cfg(feature = "diagnostics")]
        let _whole = {
            use crate::descriptor::host::drawstat;
            drawstat::span(drawstat::TABLES, drawstat::TABLES_T)
        };
        // (The plan's entries read through tables.)
        for u in used {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            if self.heap_of(table).is_some_and(|h| h.samplers()) && !self.past_host(u, compute) {
                self.table_entry(list, u, compute);
            }
        }
    }

    /// The geometry call about to be recorded, for `LARP_BIND_SAME`
    /// (`crate::bindsame::runs`): the roots and the host list are as the
    /// call will have them.
    fn geometry_call(&self, list: &HostList) -> crate::bindsame::runs::Call {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let [mut title, mut host, mut targets, mut state] = std::array::from_fn(|_| DefaultHasher::new());
        self.heaps.hash(&mut title);
        self.heaps.hash(&mut host);
        for (slot, r) in self.graphics.iter().enumerate() {
            if let Root::Table(t) = r {
                (slot, t).hash(&mut title);
            }
        }
        for (param, had) in self.sent.had[0].iter().enumerate() {
            if had.kind == Arg::Table as u8 {
                (param, had.value).hash(&mut host);
            }
        }
        (&self.target_handles[..], self.depth_handle).hash(&mut targets);
        for v in self.viewports.iter() {
            [v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth].map(f32::to_bits).hash(&mut state);
        }
        for r in self.scissors.iter() {
            [r.left, r.top, r.right, r.bottom].hash(&mut state);
        }
        self.blend.map(|b| b.map(f32::to_bits)).hash(&mut state);
        self.stencil.hash(&mut state);
        self.depth_bounds.map(|b| b.map(f32::to_bits)).hash(&mut state);
        format!("{:?}", self.host_bias).hash(&mut state);
        crate::bindsame::runs::Call {
            list: list.id(),
            pipeline: [self.host_pipeline, self.host_roots[0]],
            tables: [title.finish(), host.finish()],
            targets: targets.finish(),
            state: state.finish(),
        }
    }

    /// The roots of a bind as a number each, for `LARP_BIND_SAME`, then the
    /// pipeline and the heaps.
    fn root_numbers(&self, p: &HostPipeline, compute: bool) -> Vec<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut v = vec![0; crate::bindsame::SLOTS + 2];
        for (n, r) in v.iter_mut().take(crate::bindsame::SLOTS).zip(self.roots_ref(compute)) {
            let mut h = DefaultHasher::new();
            match r {
                Root::None => continue,
                Root::Table(t) => (1u8, t).hash(&mut h),
                Root::Constants(c) => (2u8, c).hash(&mut h),
                Root::View(a, s) => (3u8, a, s).hash(&mut h),
            }
            *n = h.finish();
        }
        v[crate::bindsame::PIPELINE] = p.pso.as_raw() as u64;
        let mut h = DefaultHasher::new();
        self.heaps.hash(&mut h);
        v[crate::bindsame::HEAPS] = h.finish();
        v
    }

    /// What a stage's bind had, for `LARP_BIND_SAME` ([`crate::bindsame`]):
    /// its view tables' addresses, every record their descriptions name, the
    /// entries its root constants select, the other roots, and the counts
    /// its lists stand under now.
    fn had(&self, t: &crate::pipeline::Translated, plan: &crate::pipeline::host::Plan, compute: bool) -> crate::bindsame::Had {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let [mut tables, mut records, mut picks, mut others] = std::array::from_fn(|_| DefaultHasher::new());
        self.heaps.hash(&mut tables);
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        let mut view_slots = [false; 256];
        let mut entries = Vec::new();
        for p in &plan.tables {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(p.slot)) else {
                continue;
            };
            view_slots[usize::from(p.slot)] = true;
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(p.slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            (p.slot, table).hash(&mut tables);
            match described {
                Described::None => 0u64.hash(&mut tables),
                Described::Transient(layout) => (1u8, layout).hash(&mut tables),
                // (written since: its records are read here all the same)
                Described::Persistent(i) => (2u8, i).hash(&mut tables),
            }
            // (a table of samplers: its address alone)
            let Some(heap) = heap.filter(|h| h.index(table).is_some()) else {
                continue;
            };
            let in_heap = entries_in(heap, table);
            entries.clear();
            let _ = crate::tablefill::entries(described, &mut entries);
            for e in &entries {
                let k = e & crate::tablefill::INDEX;
                if k < in_heap {
                    // SAFETY: an entry of the table in the view heap, 32 bytes.
                    let record = unsafe { ((table + u64::from(k) * 32) as *const [u64; 4]).read_unaligned() };
                    (p.slot, k, record).hash(&mut records);
                }
            }
            for index in &p.indexed {
                let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                (p.slot, index.byte_offset.wrapping_add(constant << index.shift) / 32).hash(&mut picks);
            }
        }
        for (slot, r) in self.roots_ref(compute).iter().enumerate() {
            match r {
                _ if view_slots.get(slot).copied().unwrap_or(false) => {}
                Root::None => {}
                Root::Table(table) => (slot, 1u8, table).hash(&mut others),
                Root::Constants(c) => (slot, 2u8, c).hash(&mut others),
                Root::View(a, s) => (slot, 3u8, a, s).hash(&mut others),
            }
        }
        crate::bindsame::Had {
            program: std::ptr::from_ref(t) as usize,
            tables: tables.finish(),
            records: records.finish(),
            picks: picks.finish(),
            others: others.finish(),
            under: [
                crate::descriptor::stage::moved(),
                self.seen.buffers_emptied,
                self.seen.textures_emptied,
                self.seen.objects_emptied,
                self.live.serial(),
            ],
        }
    }

    /// The view tables the stage of `t` reads, as lists of host view slots
    /// in the host list's scratch memory ([`Built`]). Returns the handle of
    /// the raw view of the scratch chunk that holds them (`t<SLOT_TABLES>`)
    /// and puts into `made`, by root parameter, each table's user-data
    /// dword: its list's byte offset in the chunk times 8. None if the stage
    /// cannot run (no view heap, a table nothing described, no scratch
    /// memory, no single slot); `made` is then as it was. `plan`: the
    /// stage's tables, as its host pipeline laid them out.
    fn table_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(feature = "diagnostics")]
        let _whole = (drawstat::span(drawstat::TABLES, drawstat::TABLES_T), drawstat::span(drawstat::LIST_BINDS, drawstat::LIST_T));
        let mut words = std::mem::take(&mut self.scratch.words);
        let mut starts = std::mem::take(&mut self.scratch.starts);
        let mut selected = std::mem::take(&mut self.scratch.selected);
        let mut viewed = std::mem::take(&mut self.scratch.viewed);
        words.clear();
        starts.clear();
        let lists = (&mut words, &mut starts, &mut selected, &mut viewed);
        let handle = self.stage_lists(list, t, plan, compute, made, lists);
        self.scratch.words = words;
        self.scratch.starts = starts;
        self.scratch.selected = selected;
        self.scratch.viewed = viewed;
        #[cfg(feature = "diagnostics")]
        if handle.is_none() {
            drawstat::add(drawstat::LIST_DROPPED, 1);
        }
        handle
    }

    /// [`State::table_lists`], with the bind's vectors: the words of the
    /// stage's own lists, where it reads each table's list, the entries a
    /// table selects.
    ///
    /// A table's list is built at the first bind that reads it and found at
    /// later ones ([`State::stand`]). The stage reads it as it is, unless it
    /// is shown the unsigned twin of a view at an entry (`crate::halves`),
    /// reads an entry named by its bytes' place that its program does not
    /// take so ([`bytes_word`]), or names or selects an entry at or past the
    /// table's size: then it reads a list of its own, made at this bind, the
    /// table's with the twins and those entries' views in place and the null
    /// slot past the table's end.
    ///
    /// The stage reads its lists through one raw view of a scratch chunk: a
    /// list that lies in another chunk than the bind's is copied into it,
    /// its words only, and lies there from then on.
    fn stage_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
        (words, starts, selected, viewed): (&mut Vec<u32>, &mut Vec<Placed>, &mut Vec<u32>, &mut Vec<(u32, ResourceType)>),
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let Some(heap) = (match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        }) else {
            once!("draw: dropped, a stage reads its tables through lists without a bound view heap");
            return None;
        };
        let host = heap.host()?;
        let heap_key = std::ptr::from_ref(heap) as usize;
        let staged_here = crate::descriptor::stage::region_in(&host.heap);
        // Live from here, before any look at a staged view
        // (`crate::descriptor::stage::Live`): what the lists name and made
        // readable stands while the state stays live.
        let live = self.live.begin();
        self.seen.begin(list, live);
        // The counts the lists stand under, before any record's slot is
        // loaded: a count that moves after this is found moved at the next
        // bind.
        let now = {
            let moved = crate::descriptor::stage::moved();
            self.seen.refreshes_now(list);
            self.seen.textures_now(list);
            self.seen.objects_now();
            Counts {
                moved,
                buffers: self.seen.buffers_emptied,
                textures: self.seen.textures_emptied,
                objects: self.seen.objects_emptied,
            }
        };
        if !t.host.half_views.is_empty() {
            crate::halves::add(crate::halves::N::Binds, 1);
        }
        for table_plan in &plan.tables {
            let slot = table_plan.slot;
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            // A table of another heap (samplers): as without lists, its
            // entries' host slots made from the title's records. (The view
            // heap is the bound heap `heap_of` asks first, and the other
            // is a sampler heap: the table is of the view heap exactly
            // when it lies in it.)
            let Some(first) = heap.index(table) else {
                for u in &table_plan.used {
                    if !self.past_host(u, compute) {
                        self.table_entry(list, u, compute);
                    }
                }
                continue;
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::LIST_TABLES, 1);
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            let at = match described {
                Described::None => {
                    once!(
                        slot,
                        table = format_args!("{table:#x}"),
                        "descriptor table: a draw or dispatch reads one nothing described (not the table of its \
                         thread's last fill, not a persistent table), it is dropped"
                    );
                    crate::tablefill::add(crate::tablefill::N::Dropped, 1);
                    return None;
                }
                Described::Transient(_) => At::Slot(slot),
                Described::Persistent(i) => At::Persistent(i),
            };
            // The entries the stage reads beside those it names: those it
            // selects by a root constant, those it moves halves through (a
            // range of several views names only its first).
            let picks: &[u32] = if table_plan.indexed.is_empty() && table_plan.halves.last().is_none_or(|&k| k < LIST_MOST) {
                &table_plan.halves
            } else {
                selected.clear();
                selected.extend(table_plan.indexed.iter().map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                }));
                selected.extend_from_slice(&table_plan.halves);
                selected.sort_unstable();
                selected.dedup();
                if selected.last().is_some_and(|&k| k >= LIST_MOST) {
                    once!(slot, "table entry: one selected past the most a list holds is not written");
                    selected.retain(|&k| k < LIST_MOST);
                }
                &selected[..]
            };
            let reads = Reads { named: &table_plan.named, bits: &table_plan.named_bits, picks };
            let lent = self.lent.take().unwrap_or_default();
            let mut built = std::mem::replace(self.built_mut(compute, at), lent);
            let count_check = crate::bindsame::on().then(|| {
                let writes = if let Described::Persistent(i) = described { crate::tablefill::writes(i) } else { 0 };
                let stood = built.made
                    && built.part == self.part
                    && built.list == list.id()
                    && built.live == self.live.serial()
                    && built.heap == heap_key
                    && built.writes == writes;
                let before = crate::bindsame::Before {
                    stood,
                    moved: built.counts.moved,
                    owed: built.owed,
                    place: (built.chunk as usize, built.offset),
                };
                (before, writes, crate::bindsame::cycles())
            });
            let stood = self.stand(list, host, heap, heap_key, staged_here, (table, first, described), now, reads, &mut built);
            if let Some((before, writes, from)) = count_check {
                let took = crate::bindsame::cycles().wrapping_sub(from);
                let found = crate::bindsame::found(&before, built.counts.moved, built.owed, (built.chunk as usize, built.offset), stood.is_some());
                let compared = crate::bindsame::compares(list.id()).then(|| (table_records(heap, table, described), writes));
                self.same.checks.checked((compute, slot), table, found, took, compared);
            }
            self.lent = Some(std::mem::replace(self.built_mut(compute, at), built));
            stood?;
            let reach = (table_plan.named.len() as u32).max(picks.last().map_or(0, |&k| k + 1));
            // The entries at which the shader is shown the unsigned twin of
            // a 16-bit float or signed view (`crate::halves`).
            let twins = if table_plan.half_dwords.is_empty() {
                Vec::new()
            } else {
                half_twins(heap, &self.live, table, &table_plan.half_dwords)
            };
            let built = self.built_ref(compute, at);
            let len = built.words.len();
            // The entries named by their bytes' place that the stage reads
            // and whose word its program takes as a slot alone
            // (`slot_views`): each with the class the layout names it as.
            // Reused across tables and draws (upstream 5c43fe6): no allocation per table.
            // (None when the program takes no entry as a slot alone: no walk
            // of the list's byte-named entries.)
            viewed.clear();
            let any_slot = table_plan.every_slot || table_plan.slot_bits.iter().any(|&w| w != 0);
            viewed.extend(
                built
                    .bytes
                    .iter()
                    .take(if any_slot { usize::MAX } else { 0 })
                    .filter(|&&k| {
                        let slot = table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                        (table_plan.every_slot || slot) && reads.has(k)
                    })
                    .filter_map(|&k| Some((k, entry_kind(*built.entries.get(usize::from(*built.at.get(k as usize)?).checked_sub(1)?)?)))),
            );
            if twins.is_empty() && viewed.is_empty() && reach as usize <= len {
                starts.push(Placed { slot, source: Source::Table(at), len, chunk: built.chunk, offset: built.offset });
            } else {
                if reach > built.count {
                    once!(
                        slot,
                        reach,
                        count = built.count,
                        "table entry: a stage names or selects one at or past the table's size, it reads the null \
                         slot"
                    );
                }
                let start = words.len();
                words.extend_from_slice(&built.words);
                words.resize(start + len.max(reach as usize), host.title_null());
                // Each twin made readable as the kind the layout names its
                // entry as. A place the layout does not name has no twin:
                // the title wrote no record there, and it reads the null
                // slot as in the table's list.
                let kinds: Vec<Option<ResourceType>> = twins
                    .iter()
                    .map(|(k, ..)| built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e)))
                    .collect();
                if !twins.is_empty() {
                    crate::halves::add(crate::halves::N::Fresh, 1);
                }
                for ((k, view, twin), kind) in twins.iter().zip(kinds) {
                    let Some(kind) = kind else {
                        continue;
                    };
                    let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                    if let Some(w) = words.get_mut(start + *k as usize) {
                        *w = word;
                    }
                }
                if table_plan.every_slot {
                    crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed.len() as u64);
                }
                for &(k, kind) in viewed.iter() {
                    let word = self.view_entry(list, host, heap_key, table + u64::from(k) * 32, kind)?;
                    if let Some(w) = words.get_mut(start + k as usize) {
                        *w = word;
                    }
                }
                starts.push(Placed { slot, source: Source::Own(start), len: words.len() - start, chunk: 0, offset: 0 });
            }
            // Diagnostics: the constant views in the heap view this stage
            // reads past their size (`crate::constcheck::read_past`).
            #[cfg(feature = "diagnostics")]
            if let Some(placed) = starts.last() {
                for &(dword, end, computed) in &table_plan.constant_reads {
                    let k = (dword / 8) as usize;
                    let word = match placed.source {
                        Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
                        Source::Own(start) => words[start..start + placed.len].get(k).copied(),
                    };
                    if word.is_some_and(|w| w & larp_shader::emit::CONSTANTS_IN_HEAP != 0)
                        && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                    {
                        let place = (std::ptr::from_ref(t) as usize, slot, dword);
                        crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                    }
                }
            }
        }
        // A stage that reads no view table here still reads its view.
        let lone = starts.is_empty();
        if lone {
            words.push(host.title_null());
            starts.push(Placed { slot: 0, source: Source::Own(0), len: 1, chunk: 0, offset: 0 });
        }
        // The stage's own lists, together.
        if !words.is_empty() {
            let (chunk, offset) = self.put(list, heap_key, host, words)?;
            for p in starts.iter_mut() {
                if let Source::Own(start) = p.source {
                    (p.chunk, p.offset) = (chunk, offset + start as u64 * 4);
                }
            }
        }
        // One chunk: that of the stage's own lists, written just now, else
        // that of the first table's list. Lists elsewhere are copied into
        // room taken for them together; if that room is in another chunk
        // (the list's scratch memory has gone on to its next), that chunk
        // is the bind's and the rest follow: three rounds at most, the
        // lists in the first chunk, then those in the second.
        let mut target = starts.iter().find(|p| matches!(p.source, Source::Own(_))).unwrap_or(&starts[0]).chunk;
        for _ in 0..3 {
            let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
            if away == 0 {
                break;
            }
            let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
            let mut at = 0;
            for p in starts.iter_mut().filter(|p| p.chunk != target) {
                {
                    let from: &[u32] = match p.source {
                        Source::Table(table) => &self.built_ref(compute, table).words,
                        Source::Own(start) => &words[start..start + p.len],
                    };
                    // SAFETY: room for `away` words at `to`, of the list's
                    // scratch memory, which nothing else writes; `at` and
                    // the list's length are within it.
                    unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                }
                (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                if let Source::Table(table) = p.source {
                    let built = self.built_mut(compute, table);
                    (built.chunk, built.offset) = (p.chunk, p.offset);
                    crate::tablefill::add(crate::tablefill::N::Copied, 1);
                }
                at += p.len;
            }
            target = chunk;
        }
        // Diagnostics: the lists' slots that show a destroyed object
        // (`crate::shows`).
        #[cfg(feature = "diagnostics")]
        if crate::shows::stale_any() {
            for p in starts.iter() {
                let list_words: &[u32] = match p.source {
                    Source::Table(table) => &self.built_ref(compute, table).words,
                    Source::Own(start) => &words[start..start + p.len],
                };
                crate::shows::listed(list_words, |slot| host.cpu(slot).ptr, || program_of(self.pipeline, t));
            }
        }
        let view = match self.list_views.get(&(heap_key, target)) {
            Some(&view) if starts.iter().all(|p| p.chunk == target) => view,
            _ => {
                once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                return None;
            }
        };
        if !lone {
            made.extend(starts.iter().map(|p| (p.slot, (p.offset * 8) as u32)));
        }
        Some(host.gpu_handle(view))
    }

    /// Makes `built` the list of the view table at `table`, descriptor
    /// `first` of `heap`, as `described` lays it out, for a bind by a stage
    /// that reads the entries `reads`, under the counts `now` ([`Built`]).
    /// Where the list does not stand it is built: every entry's slot taken,
    /// the memory of those the stage reads made readable, but for the
    /// entries carried from the list of the fill before ([`Built`]), whose
    /// owed work is then done as a standing list's (and theirs alone: the
    /// build did the work of the entries it found). Where it
    /// stands, a staged slot that may have moved has every entry taken
    /// again, and a count moved leaves owed the work of the entries whose
    /// work lasted until it ([`Lasts`]); then, if any entry is owed, the
    /// work owed by the entries the stage reads is done, and nothing else
    /// is read. None (and the list not made) if the description gives no
    /// layout, an entry needs a single slot and none is free, or there is no
    /// scratch memory.
    #[allow(clippy::too_many_arguments)]
    fn stand(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap: &crate::descriptor::Heap,
        heap_key: usize,
        staged_here: bool,
        (table, first, described): (u64, u32, Described),
        now: Counts,
        reads: Reads<'_>,
        built: &mut Built,
    ) -> Option<()> {
        use crate::tablefill::{self, N};
        let writes = match described {
            Described::Persistent(i) => tablefill::writes(i),
            _ => 0,
        };
        let stands = built.made
            && built.part == self.part
            && built.list == list.id()
            && built.live == self.live.serial()
            && built.heap == heap_key
            && built.writes == writes;
        // The entries with a record: those in the heap ([`entries_in`]).
        let in_heap = entries_in(heap, table);
        let title = |k: u32| (k < in_heap).then_some(first + k);
        let handle = |k: u32| table + u64::from(k) * 32;
        if !stands {
            // Built from the list of the fill before at this root slot
            // ([`Built`]), where that list would stand now but for the new
            // fill: it stood when this fill was bound, in the same part of
            // the title's list, host list, live serial and view heap, with
            // no staged slot moved since its words were taken, and the
            // layout is the same one and, read now, names the same entries.
            let layout = match described {
                Described::Transient(layout) => layout,
                _ => 0,
            };
            let from_before = std::mem::take(&mut built.prior)
                && layout != 0
                && built.layout == layout
                && built.part == self.part
                && built.list == list.id()
                && built.live == self.live.serial()
                && built.heap == heap_key
                && built.counts.moved == now.moved;
            built.made = false;
            std::mem::swap(&mut built.entries, &mut built.before);
            std::mem::swap(&mut built.bytes, &mut built.before_bytes);
            built.entries.clear();
            built.bytes.clear();
            let count = tablefill::entries(described, &mut built.entries)?;
            if from_before
                && built.entries.len() == built.before.len()
                && (built.records.len() != built.entries.len() || !sized_for(count, built.words.len(), built.at.len()))
            {
                // (larpcity/larp issue 3844: such a build wrote a record past the end.)
                once!(
                    entries = built.entries.len(),
                    records = built.records.len(),
                    words = built.words.len(),
                    at = built.at.len(),
                    count,
                    "descriptor tables: the list before is short of a record, a word or a place for some entry;                      built whole (said once)"
                );
            }
            let from_before = from_before
                && count == built.count
                && names_the_same(&built.entries, &built.before, built.records.len())
                && sized_for(count, built.words.len(), built.at.len());
            if !from_before {
                built.words.clear();
                built.words.resize(count.max(1) as usize, host.title_null());
                built.at.clear();
                built.at.resize(built.words.len(), 0);
                built.records.clear();
                built.records.resize(built.entries.len(), None);
            }
            // What lasted until a count that moved is owed again by a
            // carried entry, as by a standing list's below.
            let undone = built.counts.undone(now);
            // Whether a word is another than the list before had there (the
            // draws recorded before read that list where it lies).
            let mut changed = !from_before;
            let lazy = lazy_now(
                table_lazy(),
                TABLE_LAZY_WORD.load(Ordering::Relaxed),
                TABLE_WHOLE_WORD.load(Ordering::Relaxed),
                table_lazy_while_nofg(),
                crate::dlssfg::generating_or_asked,
            );
            let lazy_bytes = table_lazy_bytes();
            let record_once = crate::smallcpu::record_once();
            let (mut carried, mut next_bytes) = (0u64, 0);
            built.found.clear();
            if from_before {
                built.found.resize(built.words.len().div_ceil(64), 0);
            }
            for i in 0..built.entries.len() {
                let e = built.entries[i];
                let k = e & tablefill::INDEX;
                // (`LARP_RECORD_ONCE=1`: read once, whole, and what finds its word is given what was
                // read. An entry the list before may carry is compared first: a carried one needs no more.)
                let may_carry = from_before && built.before[i] & UNBUILT == 0;
                let whole = |k| title(k).filter(|_| record_once).map(|_| crate::descriptor::raw_record(handle(k)));
                let mut known = if may_carry { None } else { whole(k) };
                let mut record = match known {
                    Some(known) => Some(known.quads()),
                    // SAFETY: an entry of the table in the view heap, 32 bytes.
                    None => title(k).map(|_| unsafe { (handle(k) as *const [u64; 4]).read_unaligned() }),
                };
                // The entry of the list before, if its word was found from
                // this very record; and whether its word names bytes by
                // their place (the slots of those are in the entries' order).
                let before = (may_carry && record.is_some() && built.records[i] == record).then(|| built.before[i]);
                let was_bytes = from_before && built.before_bytes.get(next_bytes) == Some(&k);
                next_bytes += usize::from(was_bytes);
                // Carried: a staged view's slot or the null slot, bytes'
                // place, the place of constants the card reads in place.
                let carries = |old: u32| match Own::of(old) {
                    Own::None => true,
                    Own::Place => was_bytes || built.words[k as usize] & larp_shader::emit::CONSTANTS_IN_HEAP != 0,
                    Own::View | Own::Refused => false,
                };
                let mut kept = match before {
                    Some(old) if carries(old) => {
                        #[cfg(feature = "diagnostics")]
                        self.carry_checked(list, title(k), host, heap_key, staged_here, handle(k), old, built.words[k as usize], was_bytes);
                        built.entries[i] = if undone & 1 << Lasts::of(old) as u8 != 0 { old | OWED } else { old };
                        if was_bytes {
                            built.bytes.push(k);
                        }
                        carried += 1;
                        continue;
                    }
                    // A single slot of the list's own with a view of the
                    // record: taken again for the same record, as at a walk
                    // again. (A constant view's bytes are taken anew.)
                    Some(old) if Own::of(old) != Own::Place => Some((Own::of(old), built.words[k as usize])),
                    _ => None,
                };
                if from_before {
                    built.found[k as usize / 64] |= 1 << (k % 64);
                }
                if may_carry && let Some(now) = whole(k) {
                    known = Some(now);
                    if record != Some(now.quads()) {
                        // (Written between the two reads: no longer the record the slot was made for.)
                        (record, kept) = (Some(now.quads()), None);
                    }
                }
                let unread = left_unread(lazy, kept.is_some(), reads.has(k));
                // (`LARP_TABLE_LAZY_BYTES`: an unread entry's bytes are
                // looked for at its first read.)
                let bytes = if unread && lazy_bytes {
                    None
                } else {
                    title(k).and_then(|_| bytes_word(list, host, &mut self.memo, handle(k), known))
                };
                let entry = match bytes {
                    Some(word) => {
                        built.bytes.push(k);
                        Entry { word, owed: false, lasts: Lasts::List, own: Own::Place }
                    }
                    // Not read by this stage: found at its first read
                    // ([`UNBUILT`]); its word stays as it was, unread.
                    None if unread => {
                        tablefill::add(N::Anew, 1);
                        tablefill::add(N::AnewUnread, 1);
                        built.at[k as usize] = i as u16 + 1;
                        built.records[i] = record;
                        built.entries[i] = e & !(3 << OWN_SHIFT | 3 << LASTS_SHIFT) | OWED | UNBUILT;
                        continue;
                    }
                    None => {
                        if lazy {
                            tablefill::add(N::Anew, 1);
                        }
                        self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), known, entry_kind(e), reads.has(k), kept)?
                    }
                };
                changed |= entry.word != built.words[k as usize];
                built.words[k as usize] = entry.word;
                built.at[k as usize] = i as u16 + 1;
                built.records[i] = record;
                built.entries[i] = walked(e & !UNBUILT, &entry);
            }
            built.owe();
            if changed {
                (built.chunk, built.offset) = self.put(list, heap_key, host, &built.words)?;
            }
            (built.part, built.list, built.live, built.heap, built.writes) =
                (self.part, list.id(), self.live.serial(), heap_key, writes);
            (built.counts, built.count, built.layout, built.made) = (now, count, layout, true);
            built.idle = 0;
            tablefill::add(if matches!(described, Described::Persistent(_)) { N::BuiltPersistent } else { N::BuiltTransient }, 1);
            tablefill::add(N::Entries, built.entries.len() as u64);
            tablefill::add(N::Bytes, built.bytes.len() as u64);
            if !from_before {
                return Some(());
            }
            tablefill::add(N::Carries, 1);
            tablefill::add(N::Carried, carried);
            tablefill::add(N::CarriesInPlace, u64::from(!changed));
            // (The work owed by the carried entries this stage reads: below,
            // as a standing list's; not that of the entries found anew,
            // whose work this build did.)
        }
        if built.counts.moved != now.moved {
            // Taken again by the function that built it: a word that changed
            // (a staged view's slot moved) is written with the rest anew, as
            // the draws recorded before read the list where it lies.
            tablefill::add(N::Retaken, 1);
            let mut changed = false;
            for e in &mut built.entries {
                let k = *e & tablefill::INDEX;
                // (Bytes named by their place lie there for the run. An
                // entry left for its first read, which may name bytes so
                // under `LARP_TABLE_LAZY_BYTES`, is found there.)
                if built.bytes.contains(&k) || (*e & UNBUILT != 0 && table_lazy_bytes()) {
                    continue;
                }
                let word = &mut built.words[k as usize];
                let kept = match Own::of(*e) {
                    Own::None => None,
                    own => Some((own, *word)),
                };
                let entry =
                    self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), None, entry_kind(*e), reads.has(k), kept);
                let Some(entry) = entry else {
                    built.made = false;
                    return None;
                };
                changed |= entry.word != *word;
                *word = entry.word;
                *e = walked(*e & !UNBUILT, &entry);
            }
            built.owe();
            if changed {
                let Some(place) = self.put(list, heap_key, host, &built.words) else {
                    built.made = false;
                    return None;
                };
                (built.chunk, built.offset) = place;
            }
            built.counts = now;
            return Some(());
        }
        if built.counts != now {
            // What lasted until a count that moved is owed again: bits
            // emptied, a write lock on a buffer object opened.
            let undone = built.counts.undone(now);
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            if emptied {
                tablefill::add(N::Emptied, 1);
            }
            if opened {
                tablefill::add(N::Opened, 1);
            }
            // No entry lasts until a count that moved: nothing owed anew,
            // and `owed` and `owing` stand.
            if built.lasts_mask & undone != 0 {
                for e in &mut built.entries {
                    if undone & 1 << Lasts::of(*e) as u8 != 0 {
                        *e |= OWED;
                    }
                }
                built.owe();
            }
            built.counts = now;
        }
        // Nothing owed by any entry: nothing to read.
        if built.owed == 0 {
            built.found.clear();
            if stands {
                tablefill::add(N::Found, 1);
                tablefill::add(N::Skipped, 1);
            }
            return Some(());
        }
        // The work owed by the entries this stage reads: those it names,
        // then those the bind selects beside them.
        let mut worked = 0;
        // Whether an entry found at its first read ([`UNBUILT`]) changed a
        // word.
        let mut rebuilt = false;
        let mut work = |state: &mut Self, built: &mut Built, k: u32| -> Option<()> {
            let i = usize::from(built.at[k as usize]) - 1;
            let e = built.entries[i];
            worked += 1;
            if e & UNBUILT != 0 {
                tablefill::add(N::BuiltAtRead, 1);
                // (`LARP_TABLE_LAZY_BYTES`: bytes named by their place first,
                // as at a build; kept in the entries' order.)
                let bytes = if table_lazy_bytes() {
                    title(k).and_then(|_| bytes_word(list, host, &mut state.memo, handle(k), None))
                } else {
                    None
                };
                let entry = match bytes {
                    Some(word) => {
                        let at = &built.at;
                        let place = built.bytes.partition_point(|&b| usize::from(at[b as usize]) <= i);
                        built.bytes.insert(place, k);
                        Entry { word, owed: false, lasts: Lasts::List, own: Own::Place }
                    }
                    None => state.list_entry(list, title(k), host, heap_key, staged_here, handle(k), None, entry_kind(e), true, None)?,
                };
                rebuilt |= entry.word != built.words[k as usize];
                built.words[k as usize] = entry.word;
                let new_e = walked(e & !UNBUILT, &entry);
                built.entries[i] = new_e;
                built.lasts_mask |= 1 << Lasts::of(new_e) as u8;
                if new_e & OWED == 0 {
                    built.owed -= 1;
                    built.owing[k as usize / 64] &= !(1 << (k % 64));
                }
            } else if let Some(lasts) = state.read_entry(list, title(k), built.words[k as usize], handle(k), entry_kind(e)) {
                built.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
                built.lasts_mask |= 1 << lasts as u8;
                built.owed -= 1;
                built.owing[k as usize / 64] &= !(1 << (k % 64));
            }
            Some(())
        };
        for at in 0..built.owing.len().min(reads.bits.len()) {
            let mut both = built.owing[at] & reads.bits[at] & !built.found.get(at).copied().unwrap_or(0);
            while both != 0 {
                if work(self, built, at as u32 * 64 + both.trailing_zeros()).is_none() {
                    built.made = false;
                    return None;
                }
                both &= both - 1;
            }
        }
        for &k in reads.picks {
            if !reads.names(k)
                && built.owes(k)
                && !built.found.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
                && work(self, built, k).is_none()
            {
                built.made = false;
                return None;
            }
        }
        built.found.clear();
        if rebuilt {
            // The draws recorded before read the list where it lies, and
            // none of them read these entries: the list goes in anew.
            let Some(place) = self.put(list, heap_key, host, &built.words) else {
                built.made = false;
                return None;
            };
            (built.chunk, built.offset) = place;
        }
        if !stands {
            // (A list just built: not a bind of a standing list.)
        } else if worked == 0 {
            tablefill::add(N::Found, 1);
        } else {
            tablefill::add(N::Worked, 1);
            tablefill::add(N::WorkedEntries, worked);
        }
        Some(())
    }

    /// Diagnostics builds: the word a build finds
    /// for the record at `handle`, against `word`, which the list carries
    /// for it from the list before as entry `old`. Found as a build finds it
    /// for a stage that does not read the entry (a view not staged yet is
    /// made, nothing is made readable). The first differences are said.
    #[cfg(feature = "diagnostics")]
    #[allow(clippy::too_many_arguments)]
    fn carry_checked(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        old: u32,
        word: u32,
        was_bytes: bool,
    ) {
        use crate::tablefill::{self, N};
        let found = if was_bytes {
            bytes_word(list, host, &mut self.memo, handle, None)
        } else {
            self.list_entry(list, title, host, heap_key, staged_here, handle, None, entry_kind(old), false, None)
                .filter(|e| e.own == Own::of(old))
                .map(|e| e.word)
        };
        tablefill::add(N::CarryCompared, 1);
        if found == Some(word) {
            return;
        }
        // A slot of a set of views of per-frame memory that ended (a new
        // frame began, or the set was full): a build makes the view again
        // in the thread's new set, and the list's word shows the same view
        // until the list ends (`stage::moved`), as a standing list's does.
        let record = crate::descriptor::staged_record(handle);
        if !was_bytes && Own::of(old) == Own::None && crate::descriptor::stage::of_ended_set(word) {
            tablefill::add(N::CarrySetEnded, 1);
            return;
        }
        tablefill::add(N::CarryDifferent, 1);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                found = ?found.map(|w| format!("{w:#x}")),
                was_bytes,
                own = Own::of(old) as u32,
                record = ?record.map(|r| format!("i {:#x} generation {:#x} carried {:x?}", r.i, r.generation, r.carried)),
                quick = ?record.as_ref().and_then(crate::descriptor::stage::quick).map(|q| format!("{:#x} carried {}", q.index, q.carried)),
                "table lists: a list carries for a record another word than a build finds (the first 8 are said)"
            );
        }
    }

    /// The memory of a list's entry made readable for a stage that reads
    /// it, at a bind after the one that took its slot: `word` is the list's
    /// word for the record at `handle`, an entry its layout names as `kind`,
    /// and stands ([`Built`]). Whether nothing is owed at its next read, and
    /// for how long: the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer. The view is the one
    /// the record names, found with nothing taken or made: a staged view at
    /// the slot the record gives with one load (`stage::quick`), else the
    /// record's own view. `title`: as for [`State::list_entry`].
    fn read_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        word: u32,
        handle: u64,
        kind: ResourceType,
    ) -> Option<Lasts> {
        use crate::descriptor::stage;
        if title.is_none() {
            return Some(Lasts::List);
        }
        if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(q) = stage::quick(&r)
            && q.index == word
            && let Some(n) = stage::numbered(word)
        {
            if self.seen.named.test(n)
                && let Some(lasts) = self.seen.ready(list, n, kind, q.texture)
            {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, &r, !q.texture);
                count_view(Sight::Repeat);
                return Some(lasts);
            }
            if let Some(taken) = stage::find(&r, &self.live)
                && taken.index() == word
            {
                return match readable(list, kind, taken.view(), Some(&taken)) {
                    Some(steady) if self.seen.named.test(n) => {
                        self.seen.made_ready(list, n, steady);
                        Some(steady.lasts())
                    }
                    _ => None,
                };
            }
        }
        match crate::descriptor::view(handle) {
            Some(View::Constant(..)) | None => Some(Lasts::List),
            Some(view) => readable(list, kind, &view, None).map(Steady::lasts),
        }
    }

    /// The list at `at` (a root slot's of graphics or of compute, or a
    /// persistent table's), made empty where there is none yet.
    fn built_mut(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => &mut self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => {
                let i = i as usize;
                if self.persistent.len() <= i {
                    self.persistent.resize_with(i + 1, Box::default);
                }
                self.persistent_used.set(i);
                &mut self.persistent[i]
            }
        }
    }

    /// Whether the list being recorded names the view at heap slot `index` already
    /// (`LARP_VIEWS_AHEAD`, `crate::list::defer`; a list just begun may still have the one before's
    /// bits, which its first bind clears: what is asked is asked ahead only).
    pub(crate) fn view_named(&self, index: u32) -> bool {
        crate::descriptor::stage::numbered(index).is_some_and(|n| self.seen.named.test(n))
    }

    /// How many records lie from `table` to the end of the title's view heap that is set; 0 for a
    /// table of another heap.
    pub(crate) fn records_from(&self, table: u64) -> usize {
        let heap = match self.heaps[0] {
            0 => return 0,
            h => crate::descriptor::heap(h as This),
        };
        if heap.index(table).is_some() { entries_in(heap, table) as usize } else { 0 }
    }

    /// The list at `at`, which [`State::built_mut`] has made.
    fn built_ref(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => &self.persistent[i as usize],
        }
    }

    /// Room for `n` words of lists in `list`'s scratch memory: the chunk
    /// they lie in (its buffer, as a number), their byte offset there and
    /// their CPU address. The chunk's raw view, what a stage reads its
    /// lists through (`t<SLOT_TABLES>`), is made at a single slot of the
    /// list's own when a list first lies in the chunk. None without scratch
    /// memory or a free slot.
    fn place(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        n: usize,
    ) -> Option<(usize, u64, *mut u32)> {
        // (The chunk's buffer is lent for this call, not counted: the list
        // holds the chunk until its reset, `HostList::scratch_view`.)
        let Some((buffer, offset, _, to)) = list.scratch_view(n as u64 * 4) else {
            once!("draw: dropped, no scratch memory for a stage's table lists");
            return None;
        };
        let chunk = self.chunk_viewed(heap_key, host, &buffer)?;
        Some((chunk, offset, to.cast()))
    }

    /// The chunk that is `buffer`, a scratch buffer of the list's, as a
    /// number, with its raw view made ([`State::place`]).
    fn chunk_viewed(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap, buffer: &ID3D12Resource) -> Option<usize> {
        let chunk = buffer.as_raw() as usize;
        if !self.list_views.contains_key(&(heap_key, chunk)) {
            let view = self.single(heap_key, host)?;
            // SAFETY: a live buffer.
            let width = unsafe { buffer.GetDesc() }.Width;
            if host.raw_at(view, buffer, 0, width).is_none() {
                // Refused: the slot is given back, and the stage's lists are not read through it.
                self.singles.1.push(view);
                return None;
            }
            self.list_views.insert((heap_key, chunk), view);
        }
        Some(chunk)
    }

    /// `words` written into `list`'s scratch memory ([`State::place`]):
    /// their chunk and byte offset. (`LARP_WORDS_TOGETHER`: kept until the
    /// list is closed, or a room is full of them, and written together,
    /// `HostList::put_words`.)
    fn put(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        words: &[u32],
    ) -> Option<(usize, u64)> {
        if crate::recordcpu::WORDS_TOGETHER.on() {
            let Some((buffer, offset)) = list.put_words(words) else {
                once!("draw: dropped, no scratch memory for a stage's table lists");
                return None;
            };
            return Some((self.chunk_viewed(heap_key, host, &buffer)?, offset));
        }
        let (chunk, offset, to) = self.place(list, heap_key, host, words.len())?;
        // SAFETY: room for these words of the list's scratch memory, which
        // nothing else writes.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some((chunk, offset))
    }

    /// The word a table's list holds for the record at `handle`, an entry
    /// its layout names as `kind`: the host view slot of its staged view; a
    /// single slot of the list's own for a view not staged here; the null
    /// slot for no view. For a constant view, where its constants lie: their
    /// offset in the heap view, or a single slot of the list's own made a
    /// raw view of them ([`table_constants`]). `read`: the binding stage
    /// reads the entry, and the view's memory is made readable for `kind`.
    /// The entry says whether that work is owed at its next read by a
    /// stage: unless the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer for a view at a slot
    /// of the list's own; and how long the work done stands ([`Lasts`]). A
    /// constant view's place owes nothing while the list stands: its bytes
    /// were asked for when it was made. None if a single slot is needed and
    /// none is free. `title`: the index of the record's descriptor in its
    /// heap, none past the heap's end (the caller's [`entries_in`]).
    ///
    /// `kept`: at a walk again of a list, the entry's word as built when it
    /// is the list's own ([`Own`]): taken again where the record still asks
    /// for that kind of word, with its view's memory made readable again and
    /// nothing made.
    ///
    /// `known`: the record, where the caller read it (`LARP_RECORD_ONCE=1`); else it is read here.
    ///
    /// A staged slot the list named already whose view the list made
    /// readable with nothing left to do ([`Seen`]) is named with no more
    /// work: its record's slot is found with one load
    /// (`crate::descriptor::stage::quick`). Otherwise the view is taken
    /// (found, or made now; nothing is held for it, [`State::live`]) and
    /// made readable.
    #[allow(clippy::too_many_arguments)]
    fn list_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        known: Option<crate::descriptor::RawRecord>,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
    ) -> Option<Entry> {
        use crate::descriptor::stage::{self, Found, Got};
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind) =
            (drawstat::LIST_STAGED, drawstat::LIST_CONSTANT, drawstat::LIST_SINGLE, drawstat::LIST_NULL, drawstat::LIST_ELSEWHERE);
        #[cfg(feature = "diagnostics")]
        let constant_made_kind = drawstat::CONSTANTS_MADE;
        #[cfg(not(feature = "diagnostics"))]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind, constant_made_kind) = (0, 0, 0, 0, 0, 0);
        // The word kept for the entry, if it was of this kind.
        let kept_as = |own: Own| kept.and_then(|(was, word)| (was == own).then_some(word));
        // Diagnostics: an entry the layout names as constants whose record
        // is another view's (the stage reads that view's slot as a raw view
        // of constants).
        let as_constants = || {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(kind == ResourceType::Cbv));
        };
        use crate::tablefill::{N as TN, add as tadd};
        if !read {
            tadd(TN::EntryUnread, 1);
        }
        if title.is_none() {
            count(null_kind);
            tadd(TN::EntryOther, 1);
            return Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None });
        }
        let record = match &known {
            Some(known) => known.staged(),
            None => crate::descriptor::staged_record(handle),
        };
        // Named by the list already, with nothing left to make readable (or
        // nothing to make readable now: the stage does not read it).
        if staged_here
            && let Some(r) = &record
            && let Some(q) = stage::quick(r)
            && let Some(n) = stage::numbered(q.index)
            && self.seen.named.test(n)
        {
            let ready = self.seen.ready(list, n, kind, q.texture);
            if ready.is_some() || !read {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, r, read && !q.texture);
                count_view(if q.carried { Sight::Carried } else { Sight::Table });
                count_view(Sight::Repeat);
                count(staged_kind);
                as_constants();
                let lasts = ready.unwrap_or(if q.texture { Lasts::Textures } else { Lasts::Buffers });
                tadd(TN::EntryQuick, 1);
                return Some(Entry { word: q.index, owed: ready.is_none(), lasts, own: Own::None });
            }
        }
        // What follows a view's slot: its memory made readable if the stage
        // reads the entry.
        let after = |view: &View, staged: Option<&stage::Taken>| {
            if read { readable(list, kind, view, staged) } else { None }
        };
        // A buffer view the stage reads left null: counted by why for the
        // stage's program (`crate::nullviews`).
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        let null_read = |_view: &View| {
            #[cfg(feature = "diagnostics")]
            if read {
                crate::nullviews::note(crate::nullviews::buffer_why(crate::nullviews::last()), 0, 0, _view);
            }
        };
        let view = match record {
            Some(r) if staged_here => match stage::take(&r, &self.live) {
                Got::Staged(taken) => {
                    // What its making noted (a structured view read raw).
                    #[cfg(feature = "diagnostics")]
                    let why = taken.why();
                    #[cfg(not(feature = "diagnostics"))]
                    let why = 0;
                    #[cfg(feature = "diagnostics")]
                    if read {
                        crate::nullviews::note(crate::nullviews::buffer_why(why), 0, 0, taken.view());
                    }
                    let index = taken.index();
                    let n = stage::numbered(index);
                    count_view(match (taken.made, taken.found) {
                        (true, _) => Sight::Made,
                        (false, Found::Table) => Sight::Table,
                        (false, Found::Carried) => Sight::Carried,
                        (false, Found::Fallback) => Sight::Fallback,
                    });
                    match n {
                        Some(n) if self.seen.named.test(n) => count_view(Sight::Repeat),
                        _ => {
                            count_view(Sight::First);
                            if let Some(n) = n {
                                self.seen.named.set(n);
                            }
                        }
                    }
                    let texture = crate::descriptor::host::is_texture_view(taken.view());
                    // (A view whose making noted something is made
                    // readable at every use: the note is counted so.)
                    if !n.is_some_and(|n| self.seen.ready(list, n, kind, texture).is_some())
                        && let Some(steady) = after(taken.view(), Some(&taken))
                        && let Some(n) = n
                        && why == 0
                    {
                        self.seen.made_ready(list, n, steady);
                    }
                    // Owed at its next read unless the list's bits say the
                    // slot is ready for the kind.
                    let ready = n.and_then(|n| self.seen.ready(list, n, kind, texture));
                    count(staged_kind);
                    as_constants();
                    let lasts = ready.unwrap_or(if texture { Lasts::Textures } else { Lasts::Buffers });
                    tadd(TN::EntryTaken, 1);
                    return Some(Entry { word: index, owed: ready.is_none(), lasts, own: Own::None });
                }
                Got::Direct(view) | Got::Other(view) => Some(view),
                Got::Refused(view) => {
                    null_read(&view);
                    let index = match kept_as(Own::Refused) {
                        Some(index) => index,
                        None => {
                            let index = self.single(heap_key, host)?;
                            host.make_null_for(index, &view);
                            index
                        }
                    };
                    let steady = after(&view, None);
                    count(single_kind);
                    as_constants();
                    tadd(TN::EntryOther, 1);
                    return Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::Refused });
                }
                Got::Gone => None,
            },
            _ => {
                let view = match &known {
                    Some(known) => known.view(),
                    None => crate::descriptor::view(handle),
                };
                if record.is_some() && view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                    count(elsewhere_kind);
                }
                view
            }
        };
        let constants = |word: u32| {
            tadd(TN::EntryConstants, 1);
            Some(Entry { word, owed: false, lasts: Lasts::List, own: Own::Place })
        };
        // A constant view's place, kept: its bytes were asked for when it was
        // made.
        if matches!(view, Some(View::Constant(..)))
            && let Some(word) = kept_as(Own::Place)
        {
            count(constant_kind);
            return constants(word);
        }
        match view {
            // The null constant view (no address, or no bytes): the
            // console's view of no bytes reads zeros, so does the raw view
            // the shader reads it through. (A raw view of its scratch would
            // hold no fewer than four bytes, which no fill writes.)
            Some(View::Constant(address, size)) if address == 0 || size == 0 => {
                let index = self.null_constants(heap_key, host)?;
                count(constant_kind);
                #[cfg(feature = "diagnostics")]
                drawstat::add(drawstat::CONSTANTS_NULL, 1);
                constants(index)
            }
            // A constant view: where its constants lie, for the shader's
            // raw loads (`larp_shader::emit::SLOT_TABLES`).
            Some(View::Constant(address, size)) => match table_constants(list, host, &mut self.memo, address, size, heap_key) {
                Some(Constants::InHeap(units)) => {
                    count(constant_kind);
                    // Diagnostics: the bytes kept for the compare once the
                    // list has run (`crate::constcheck`); and an entry the
                    // layout names as another kind of view, which reads the
                    // null slot for this dword.
                    #[cfg(feature = "diagnostics")]
                    {
                        list.heap_constants(address, size, self.pipeline);
                        drawstat::add(drawstat::CONSTANTS_OTHER_KIND, u64::from(kind != ResourceType::Cbv));
                    }
                    constants(larp_shader::emit::CONSTANTS_IN_HEAP | units)
                }
                Some(Constants::Slot(index)) => {
                    count(constant_kind);
                    constants(index)
                }
                Some(Constants::At(buffer, offset, stands)) => {
                    let index = self.constant_slot(heap_key, host, &buffer, offset, size)?;
                    self.memo.keep_constants((address, size, ConstantsAs::Slot(heap_key)), (u64::from(index), 0), stands);
                    count(constant_kind);
                    count(constant_made_kind);
                    constants(index)
                }
                None => {
                    count(null_kind);
                    tadd(TN::EntryOther, 1);
                    Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
                }
            },
            Some(view) => {
                let index = match kept_as(Own::View) {
                    Some(index) => index,
                    None => {
                        let index = self.single(heap_key, host)?;
                        if let Some(resource) = host.make_held(index, &view) {
                            self.held.push(HeldResource(resource));
                        }
                        index
                    }
                };
                null_read(&view);
                let steady = after(&view, None);
                count(single_kind);
                as_constants();
                tadd(TN::EntryOther, 1);
                Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::View })
            }
            None => {
                once!("table entry: one its layout names holds no view, it is given the null slot");
                count(null_kind);
                tadd(TN::EntryOther, 1);
                Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
            }
        }
    }

    /// A list's entry for the view whose record is at `handle`, made in a
    /// single slot of the stage's own list, for a stage whose program takes
    /// as a slot alone an entry named by its bytes' place ([`bytes_word`],
    /// `slot_views`); the view's
    /// memory made readable as `kind`, the layout's class of the entry. The
    /// null slot where the record names no view; None if no single slot is
    /// free.
    fn view_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        handle: u64,
        kind: ResourceType,
    ) -> Option<u32> {
        let Some(view) = crate::descriptor::view(handle) else {
            return Some(host.title_null());
        };
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, &view) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, &view, None);
        crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
        Some(index)
    }

    /// A list's entry for `view`, at a place the shader moves halves
    /// through, shown as `twin`, its unsigned twin (`crate::halves`): a
    /// single slot of the stage's own list; the view's memory made readable
    /// as `kind`, the layout's class of the entry. None if no single slot is
    /// free.
    fn twin_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        view: &View,
        twin: &View,
        kind: ResourceType,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, twin) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, view, None);
        crate::halves::add(crate::halves::N::Twins, 1);
        Some(index)
    }

    /// Diagnostics builds, at an entry of
    /// record `r` named with no more work as a staged slot: (`refreshed`: a
    /// buffer view made readable) the list has its refresh, or holds its
    /// copy whose card buffer is the layer's; of a buffer object's copy, if
    /// no write lock on an object opened since the bind's count ([`Seen`])
    /// and one on this object is open, the list noted its use under the open
    /// lock (the lock was open at the ask the slot's bit stands on).
    #[cfg(feature = "diagnostics")]
    fn repeat_checked(&self, list: &HostList, r: &crate::descriptor::Record, refreshed: bool) {
        use crate::descriptor::host::drawstat;
        drawstat::add(drawstat::REPEAT_COMPARED, 1);
        let Some(taken) = crate::descriptor::stage::find(r, &self.live) else {
            return;
        };
        let Some(((shadow, address, len), _, _)) = taken.answer().filter(|_| refreshed) else {
            return;
        };
        if !shadow.refresh_asked(list, address, len) {
            repeat_differs("a staged buffer view's refresh or its copy's hold", address, list.refresh_key().1);
        }
        if let Some(object) = shadow.object()
            && object.in_class()
            && self.seen.opened == crate::bufobj::opened()
            && object.lock_open()
            && !list.noted_open_use(object)
        {
            repeat_differs("a buffer object's use under an open write lock", address, self.seen.opened);
        }
    }

    /// A raw view of a table's constants, or (the host refused it) the list's null
    /// constants: a refused view reads zeros for this entry and does not drop the
    /// draw. The rest of the table is still usable, unlike a refused view of the
    /// list itself.
    ///
    /// Ported from larpcity/larp 93e415ba (#6858).
    fn constant_slot(
        &mut self,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        buffer: &ID3D12Resource,
        offset: u64,
        size: u32,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        // (With the room a constant buffer view of them had: each source holds
        // them on 256 bytes.)
        if host.raw_at(index, buffer, offset, u64::from(size).next_multiple_of(256)).is_none() {
            // The unpublished slot goes back first, even if it was the last one.
            self.singles.1.push(index);
            return self.null_constants(heap_key, host);
        }
        Some(index)
    }

    /// The slot of the list's own, in the view heap `heap_key`, that reads
    /// zeros as a raw view: what a table's null constant view is read
    /// through. Made at the list's first such entry, held with its other
    /// dynamic slots; kept in `list_views` under no chunk.
    fn null_constants(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if let Some(&index) = self.list_views.get(&(heap_key, 0)) {
            return Some(index);
        }
        let index = self.single(heap_key, host)?;
        host.null_raw_at(index);
        self.list_views.insert((heap_key, 0), index);
        Some(index)
    }

    /// A single dynamic slot of the view heap `heap_key`
    /// for this list, taken [`SINGLES_AT_ONCE`] at a time and held with the
    /// list's other dynamic slots until its submission has run.
    fn single(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if self.singles.0 != heap_key {
            self.singles = (heap_key, Vec::new());
        }
        if let Some(index) = self.singles.1.pop() {
            return Some(index);
        }
        let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
            Some(first) => (first, SINGLES_AT_ONCE),
            None => (host.dynamic(1)?, 1),
        };
        self.dynamic.push((heap_key, first, n));
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
        self.singles.1.extend((first + 1..first + n).rev());
        Some(first)
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    /// With `LARP_FG_HUDLESS` and frame generation (`crate::hudless`),
    /// before a draw into one colour target and no depth: the draw is told
    /// there, which copies the colour without the interface in front of the
    /// title's interface composite when the target is a texture it presents.
    /// `triangle`: one triangle, one instance (the composite's shape). Only
    /// a copy and its barriers are recorded, from and back to the target's
    /// layout.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else { return };
        crate::hudless::before_target_draw(list, target as This, self.pipeline as This, triangle);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        crate::bindsame::runs::mark(crate::bindsame::runs::COMMAND);
        self.flush_multidraw(list);
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if crate::hudless::wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        let rect_mode = self.rect_mode();
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; a zero-GS rect VS expands counts 3 -> 6;
        // any other gets its rectangles expanded on the CPU.
        let rects = self.topology == RECTANGLES && rect_mode == crate::pipeline::host::RectMode::None;
        let expand_rects = self.topology == RECTANGLES && rect_mode == crate::pipeline::host::RectMode::ExpandTriangles;
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if rects {
            // (the expansion set vertex buffers of its own on the host list)
            self.input_vertex = None;
        }
        if ran {
            // Rectangles were expanded into their own vertex buffers, or expanded 3 -> 6 in VS.
            let (count, from) = if rects {
                (crate::indirect::expand_rect_vertices(vertices), 0)
            } else if expand_rects {
                (
                    crate::indirect::expand_rect_vertices(vertices),
                    crate::indirect::expand_rect_vertices(first),
                )
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("draw"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded =
                self.record_before(list, false, || format!("draw {count}x{instances} from {from} instance {first_instance}"));
            // SAFETY: an open list with everything set.
            let bits = self.probe_call(crate::perfprobe::DRAW, u64::from(count) * u64::from(instances));
            self.probed(list, bits, || unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            });
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
        }
        self.queried(list, ran);
        if !ran {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// A title draw on `list`, recorded on the host if `ran`: the title's
    /// occlusion queries open there note it (`crate::query::drawn`), with
    /// the host pipeline's depth, stencil and blend state and the targets
    /// it drew into (diagnostics).
    pub(crate) fn queried(&self, list: &HostList, ran: bool) {
        if !list.queries().open() {
            return;
        }
        crate::query::drawn(list, ran, || match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) if ran => format!(
                "{}; {} colour targets, depth target {}",
                if p.state.is_empty() { "no state" } else { &p.state },
                self.targets.len(),
                self.depth != 0
            ),
            _ => "not drawn".to_owned(),
        });
    }

    /// How the bound pipeline completes rectangles (`HostPipeline::rects`).
    fn rect_mode(&self) -> crate::pipeline::host::RectMode {
        crate::pipeline::host_pipeline(self.pipeline as This)
            .map_or(crate::pipeline::host::RectMode::None, |p| p.rects)
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        if list.refuse("a rectangle list's vertices") {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            if v.address == 0
                || stride == 0
                || u64::from(first + count) * stride > u64::from(v.size)
                || crate::shadow::find(from, rects * 3 * stride).is_none()
            {
                once!(slot, "rectangles: vertices outside their buffer, not drawn");
                return false;
            }
            // Vertices in memory the GPU owns: title memory there holds
            // nothing (said once, counted).
            if crate::regions::touches_owned(from as usize, (rects * 3 * stride) as usize) {
                crate::regions::refused(crate::regions::Refused::Rects, from as usize, (rects * 3 * stride) as usize);
                return false;
            }
            let Some((gpu, to)) = list.scratch(rects * 6 * stride) else {
                return false;
            };
            // A piece's address is not memory: its system copy is read at the
            // submission, under the pieces lock (`defer_rect_read`).
            // SAFETY: the list owns the scratch (`rects * 6 * stride` bytes)
            // through every submission; the vertices were checked above.
            if !unsafe { defer_rect_read(list, from, rects * 3 * stride, to as usize, stride as usize, elements) } {
                once!(slot, "rectangles: vertices at a piece's address with no piece, not drawn");
                return false;
            }
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: (rects * 6 * stride as u64) as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        crate::bindsame::runs::mark(crate::bindsame::runs::COMMAND);
        self.flush_multidraw(list);
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        // Indexed rectangles are drawn by the rectangle geometry stage alone (or via zero-GS
        // non-indexed expansion when `ExpandTriangles` with base 0); nothing expands them on CPU.
        let rect_mode = self.rect_mode();
        let expand_rects = self.topology == RECTANGLES && rect_mode == crate::pipeline::host::RectMode::ExpandTriangles;
        let lost = self.topology == RECTANGLES
            && (rect_mode == crate::pipeline::host::RectMode::None || (expand_rects && base != 0));
        if lost {
            once!("rectangles: indexed ones not drawn");
        }
        if crate::hudless::wanted() {
            self.before_shown_target(list, false);
        }
        let ran = !lost && self.prepare(list, !expand_rects);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("indexed"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || {
                format!("indexed {indices}x{instances} from {first} base {base} instance {first_instance}")
            });
            // SAFETY: an open list with everything set.
            let bits = self.probe_call(crate::perfprobe::DRAW, u64::from(indices) * u64::from(instances));
            self.probed(list, bits, || unsafe {
                if expand_rects {
                    list.list.DrawInstanced(
                        crate::indirect::expand_rect_vertices(indices),
                        instances,
                        crate::indirect::expand_rect_vertices(first),
                        first_instance,
                    );
                } else {
                    list.list
                        .DrawIndexedInstanced(indices, instances, first, base, first_instance);
                }
            });
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            list.draw_counts.drew();
        }
        self.queried(list, ran);
        if !ran {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

/// Outcome of [`State::execute_indirect`], separating intentional skips and
/// not-yet-ready pipelines from genuine refusals so callers only count and
/// warn on real drops.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum IndirectOutcome {
    /// Executed on the host (or intentionally masked/idle).
    Ran,
    /// Intentionally skipped (`LARP_DEPTH_OF_FIELD=0`, `LARP_SKIP_PIPELINES`,
    /// or builder pipeline).
    Skipped(&'static str),
    /// Title pipeline has no host pipeline ready yet (still compiling; counted
    /// under `DROPPED` / "without a host pipeline").
    NoPipeline,
    /// Genuine refusal with an explanation and pipeline identity.
    Dropped(String),
}

impl State {
    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> IndirectOutcome {
        // Skip before the argument clamp can mutate the indirect buffer.
        if kind != 2 && probe_no_draws() {
            return IndirectOutcome::Skipped("LARP_PROBE_NO_DRAWS");
        }
        let probe_kind = match kind {
            2 => crate::perfprobe::COMPUTE,
            10 => crate::perfprobe::MESH,
            _ => crate::perfprobe::DRAW,
        };
        if crate::perfprobe::active()
            && crate::pipeline::probe(self.pipeline as This, probe_kind) & crate::perfprobe::DROP != 0
        {
            if kind == 10 && crate::meshvs::counting() {
                self.meshvs_missed();
            }
            return IndirectOutcome::Skipped("the limit-study probe drops it (LARP_PERF_PROBE)");
        }
        if crate::pipeline::is_skipped(self.pipeline as This) {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return IndirectOutcome::Skipped("pipeline skipped (depth of field off or LARP_SKIP_PIPELINES)");
        }
        if crate::pipeline::is_builder(self.pipeline as This) {
            return IndirectOutcome::Skipped("builder pipeline");
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        // (done: nothing of it exists)
        if kind != DISPATCH && self.masked_out() {
            return IndirectOutcome::Ran;
        }
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = ({ let _s = crate::submitzones::slow("indirect: host_pipeline"); self.bound_pipeline() }) else {
            list.draw_counts.dropped();
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return IndirectOutcome::NoPipeline;
        };
        if kind == DISPATCH && self.sky_reflection_replaced(list, p) {
            list.draw_counts.dropped();
            return IndirectOutcome::Skipped("missed reflections filled by the indoor light");
        }
        let drop_with = |reason: String| {
            why(&reason);
            IndirectOutcome::Dropped(format!("{reason} (pipeline {})", p.name))
        };
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let p_completes_rects = p.rects != crate::pipeline::host::RectMode::None;
        let expand_rects = kind == DRAW
            && self.topology == RECTANGLES
            && p.rects == crate::pipeline::host::RectMode::ExpandTriangles;
        let made_rects = !p_completes_rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("rectangles: indirect ones without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW => (self.topology != RECTANGLES || made_rects || p_completes_rects) && !p.compute && !p.mesh,
            INDEXED => {
                (self.topology != RECTANGLES || p.rects == crate::pipeline::host::RectMode::GeometryShader)
                    && !p.compute
                    && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            return drop_with(format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = ({ let _s = crate::submitzones::slow("indirect: find"); self.memo.find(arguments, len, Asker::Indirect) }) else {
            return drop_with("arguments outside title buffers".to_owned());
        };
        let counter = match count {
            Some(at) => match self.memo.find(at, 4, Asker::Indirect) {
                Some(s) => Some((s, at)),
                None => {
                    return drop_with("count outside title buffers".to_owned());
                }
            },
            None => None,
        };
        // `LARP_GPU_INDIRECT_LEAN=1` (`crate::diet`): the signature borrowed
        // from this thread's (`host_signature_kept`), not a counted
        // reference taken and let go, and the parts' signature looked up
        // only for a dispatch that may be split.
        let lean = crate::diet::INDIRECT_LEAN.mode() == crate::diet::Mode::Once;
        let owned = (!lean && matches!(kind, DRAW | INDEXED | DISPATCH | MESH))
            .then(|| host_signature(kind, stride))
            .flatten();
        let found = if !matches!(kind, DRAW | INDEXED | DISPATCH | MESH) {
            None
        } else if lean {
            { let _s = crate::submitzones::slow("indirect: signature"); host_signature_kept(kind, stride) }
        } else {
            owned.as_ref()
        };
        let _s_rest = crate::submitzones::slow("indirect: after signature");
        let Some(signature) = found else {
            return drop_with("no host signature".to_owned());
        };
        let offset = args.offset(arguments);
        // A dispatch by a program that takes the number of its first group,
        // which may have more groups than the host runs in one dimension:
        // in parts if its program's record can pass that
        // (`crate::indirect::bounded` says no), else as the title made it.
        let based = if kind == DISPATCH && max == 1 && count.is_none() {
            group_base(p)
        } else {
            None
        };
        let exempt = based
            .and(p.stages.first())
            .and_then(|stage| crate::indirect::bounded(stage.shader.hash.as_str()));
        crate::diet::INDIRECT_LEAN.leave_out(based.is_none() || exempt.is_some());
        let parts = if lean {
            based
                .filter(|_| exempt.is_none())
                .and_then(|b| Some((b, host_signature(DISPATCH, crate::indirect::PART_BYTES as u32)?)))
        } else {
            based
                .filter(|_| exempt.is_none())
                .zip(host_signature(DISPATCH, crate::indirect::PART_BYTES as u32))
        };
        let (bounded, at) = {
            crate::cardzones::title_op(list, || "title indirect execution: its records and count".to_owned());
            { let _s = crate::submitzones::slow("indirect: args refresh"); args.refresh(list, arguments, len, Ask::sized(Who::Indirect, len)); }
            if let Some((s, at)) = &counter {
                s.refresh(list, *at, 4, Ask::sized(Who::Indirect, 4));
            }
            // The title's own record is executed where it is, in its host
            // copy: an indirect execution as the title made it. By the
            // title's ordering a record holds what its writer put there when
            // it is executed (its barrier to execute-indirect after the
            // write, passed through, or its wait for the writer's value: a
            // barrier at the start of the host list after it, `crate::list`
            // `cut`), and the title bounds nothing itself;
            // a clamp pass per such
            // record changed the counts of none. The list's budget does not
            // apply to it. Records executed in parts are clamped: a clamp
            // binds a compute pipeline of its own and copies clamped active
            // records into a place of a scratch buffer.
            let unclamped = parts.is_none() && !expand_rects;
            let bounded = if parts.is_some() {
                let two_d = p.stages.first().is_some_and(|s| crate::indirect::split_2d(s.shader.hash.as_str()));
                crate::indirect::bound_split(list, (&args.buffer, offset), two_d)
            } else if expand_rects {
                let cnt = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                crate::indirect::bound_rect_expand(list, (&args.buffer, offset), cnt, stride, max)
            } else {
                Some((args.buffer.clone(), offset))
            };
            let Some((bounded, at)) = bounded else {
                return drop_with("not bounded (no clamp, or arguments not 4-byte aligned)".to_owned());
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            // Diagnostics: whether a record executed as made by its count's
            // bound asks more than the host runs.
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && {
                let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                crate::indirect::record_check(list, (&bounded, at), tag.unwrap_or(u32::MAX))
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            // (A clamp or a check bound its own compute pipeline and root.)
            if !unclamped || checked {
                self.flush_multidraw(list);
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
            // Where the record is in what the execution reads: in the
            // scratch buffer, or in the host copy itself.
            (bounded, at)
        };
        // `LARP_MULTIDRAW_PROBE=1` (off by default): timing-only ceiling probe that coalesces
        // consecutive same-PSO vertex-form indirect mesh draws sharing the same count buffer,
        // skipping redundant `State::bind` / `SetGraphicsRoot*` rebinds and emitting one
        // batched `ExecuteIndirect` on flush.
        let probe_bits_fast = self.probe_call(probe_kind, 0);
        if multidraw_probe_enabled()
            && kind == MESH
            && max == 1
            && counter.is_none()
            && parts.is_none()
            && probe_bits_fast == 0
            && !crate::meshvs::counting()
            && self.try_append_multidraw(&bounded, at)
        {
            list.draw_counts.drew();
            return IndirectOutcome::Ran;
        }
        self.flush_multidraw(list);
        // (`LARP_MESHVS=1`: one record, no count buffer of the title's, not in parts)
        self.meshvs_convertible = kind == MESH && max == 1 && counter.is_none() && parts.is_none();
        self.feed_count = if self.meshvs_convertible && crate::meshvs::feed::asked() {
            // SAFETY: a plain query of a live buffer.
            u32::try_from(at).ok().map(|at| crate::meshvs::feed::Count::At { buffer: unsafe { bounded.GetGPUVirtualAddress() }, at, title: arguments })
        } else {
            None
        };
        let ran = match kind {
            DRAW | INDEXED => self.prepare(list, kind == INDEXED),
            MESH => self.prepare_for(list, false, true),
            DISPATCH => { let _s = crate::submitzones::slow("indirect: bind"); self.bind(list, p, true) }
            _ => false,
        };
        if !ran {
            if kind == MESH && crate::meshvs::counting() {
                self.meshvs_missed();
            }
            return drop_with("prepare failed".to_owned());
        }
        // Bound, and nothing run (`LARP_IDLE_PIPELINES`): it ran as far as
        // the host is concerned.
        if kind == DISPATCH && crate::pipeline::is_idle(self.pipeline as This) {
            return IndirectOutcome::Ran;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect"));
        #[cfg(feature = "diagnostics")]
        self.draw_bytes(
            list,
            Some(crate::capture::ByteView {
                label: "indirect arguments".to_owned(),
                address: arguments,
                len,
                note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                host: if parts.is_some() {
                    Err("clamped into the scratch buffer in parts: not read".to_owned())
                } else {
                    Ok((bounded.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                },
            }),
        );
        #[cfg(feature = "diagnostics")]
        let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, kind == DISPATCH, || {
            format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
        });
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        let _s_ei = crate::submitzones::slow("indirect: d3d ExecuteIndirect");
        let probe_bits = self.probe_call(probe_kind, 0);
        // (`LARP_MESHVS`, count mode: counted, and on a sampled frame inside a statistics query)
        let sampled = if kind == MESH && crate::meshvs::counting() {
            let one = max == 1 && counter.is_none();
            self.meshvs_call(list, if one { crate::meshvs::Call::IndirectOne } else { crate::meshvs::Call::IndirectMany })
        } else {
            None
        };
        // (`LARP_MESHVS=1`: the bound pipeline is a vertex-form variant: as many of our draw
        // records as the title's record names groups, which the card reads where it lies)
        let vertex_form = (kind == MESH && self.meshvs_draw != 0).then(|| self.meshvs_begin(list));
        if crate::bindsame::on() {
            if vertex_form.is_some() && max == 1 && counter.is_none() && parts.is_none() {
                let call = self.geometry_call(list);
                self.same.runs.call(call);
            } else {
                if kind == MESH {
                    crate::bindsame::runs::other_mesh();
                }
                crate::bindsame::runs::mark(crate::bindsame::runs::COMMAND);
            }
        }
        let timed = crate::drvtime::begin();
        unsafe {
            if let (Some(draw), Some(fixed)) = (vertex_form, vertex_form.and_then(|_| crate::meshvs::fixed())) {
                if let Some(step) = crate::meshvs::feed::step() {
                    if let Some(job) = self.feed_job(list) {
                        self.probed(list, probe_bits, || step.draw(&list.list, job));
                    }
                } else if let Some(indexed) = crate::meshvs::indexed() {
                    self.probed(list, probe_bits, || indexed.execute(&list.list, &draw.records, &bounded, at));
                } else if multidraw_probe_enabled()
                    && probe_bits == 0
                    && sampled.is_none()
                    && self.begin_multidraw(draw, &bounded, at)
                {
                    // Deferred into `self.multidraw`; flushed on state/PSO/buffer change or list close.
                } else {
                    let (_, records) = crate::meshvs::launched(draw);
                    self.probed(list, probe_bits, || fixed.execute(&list.list, records, &bounded, at));
                }
            } else if let Some(((param, dword), signature)) = &parts {
                for part in 0..crate::indirect::SPLIT * u32::from(probe_bits & crate::perfprobe::IDLE == 0) {
                    list.list.SetComputeRoot32BitConstant(*param, part * crate::indirect::PART, *dword);
                    let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                    list.list.ExecuteIndirect(signature, 1, &bounded, at, None, 0);
                }
                list.list.SetComputeRoot32BitConstant(*param, 0, *dword);
                self.sent.forget(true, *param);
            } else {
                self.probed(list, probe_bits, || {
                    list.list.ExecuteIndirect(
                        signature,
                        max,
                        &bounded,
                        at,
                        counter.as_ref().map(|(s, _)| &s.buffer),
                        counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                    )
                })
            }
        };
        crate::drvtime::end(timed, crate::drvtime::INDIRECT, self.host_pipeline, || {
            format!("kind {kind} max {max} count buffer {} vertex form {}", counter.is_some(), vertex_form.is_some())
        });
        if let Some(open) = sampled {
            crate::meshvs::end(&list.list, open);
        }
        drop(_s_ei);
        if kind == DISPATCH {
            order_compute_output(list, p);
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.cells_after(list, cells);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
        if kind == DISPATCH {
            list.draw_counts.dispatched();
            // The title's reflection resolve is executed indirectly.
            { let _s = crate::submitzones::slow("indirect: rr_after_dispatch"); self.rr_after_dispatch(list); }
            self.light_after_dispatch(list);
        } else {
            list.draw_counts.drew();
        }
        IndirectOutcome::Ran
    }
}

/// The layer's own wait after a dispatch of a compute program that needs one
/// ([`crate::barriers::Wait::after_compute`]).
fn order_compute_output(list: &HostList, p: &HostPipeline) {
    if let Some(wait) = p.stages.first().and_then(|s| crate::barriers::Wait::after_compute(&s.shader.hash)) {
        crate::barriers::wait(list, wait);
        static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
        SAID[usize::from(wait == crate::barriers::Wait::WindowVisibility)].call_once(|| {
            tracing::info!(program = %p.name, "compute output: the first wait of the layer's own after this program");
        });
    }
}

/// The thread groups that hold `threads` threads in each dimension of a
/// compute pipeline's program: each count divided by the console program's
/// group size, rounded up. The host starts every lane of the last group.
fn groups_of(p: &HostPipeline, threads: [u32; 3]) -> [u32; 3] {
    let Some(stage) = p.stages.first() else { return threads };
    let Some(group) = stage.translated().threads.filter(|g| !g.contains(&0)) else {
        once!(
            pipeline = %p.name,
            "dispatch: counted in threads, of a program without a thread-group size; the counts are dispatched as \
             groups"
        );
        return threads;
    };
    std::array::from_fn(|d| threads[d].div_ceil(group[d]))
}

/// Diagnostics: indirect dispatches of programs with a group base executed
/// as made, by [`crate::indirect::Bound`], and those split, by program.
#[cfg(feature = "diagnostics")]
static BASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static SPLIT_BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// Diagnostics: an indirect dispatch of a program with a group base,
/// executed as made by its count's bound (`exempt`), or split (`split`,
/// its pipeline).
#[cfg(feature = "diagnostics")]
fn note_based(exempt: Option<crate::indirect::Bound>, split: Option<&crate::pipeline::host::HostPipeline>) {
    if let Some(b) = exempt {
        BASED[b as usize].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(p) = split {
        let hash = p.stages.first().map_or("?", |s| s.shader.hash.as_str());
        let mut by = SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner());
        let by = by.get_or_insert_with(Default::default);
        match by.get_mut(hash) {
            Some(n) => *n += 1,
            None => {
                by.insert(hash.to_owned(), 1);
            }
        }
    }
}

/// The split lines (diagnostics): indirect dispatches of programs with a
/// group base, executed as made or in parts, and the check of those
/// executed as made, per frame.
#[cfg(feature = "diagnostics")]
fn split_report(frames: f64) {
    let [cpu, writer, screen, unread] = [0, 1, 2, 3].map(|i| BASED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by: Vec<(String, u64)> =
        SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let split = by.iter().map(|(_, n)| *n).sum::<u64>() as f64 / frames;
    let most: Vec<String> = by.iter().take(16).map(|(h, n)| format!("{h} {:.1}", *n as f64 / frames)).collect();
    tracing::debug!(
        "  indirect dispatches of programs that take their first group's number, per frame: {:.1} executed as the \
         title made them ({cpu:.1} bounded by the CPU's caps, {writer:.1} by their writer's groups, {screen:.1} by \
         the screen's tiles, {unread:.1} with no bound read and nothing read that passes the limit); {split:.1} \
         executed in two parts through our clamp pass ({} programs), by program, most first: {}",
        cpu + writer + screen + unread,
        by.len(),
        most.join(", "),
    );
    let asked = &crate::indirect::EXEMPT_ASKED;
    let [over, largest, tag] = [0, 1, 2].map(|i| asked[i].swap(0, Ordering::Relaxed));
    tracing::debug!(
        "  indirect records executed as made that asked more than 65,535 groups in a dimension (must be 0; a \
         program that does belongs in indirect.rs OVER): {:.1} per frame; the most groups in x one asked: \
         {largest}; a program one of them was of: {}",
        over as f64 / frames,
        if over == 0 { "none".to_owned() } else { format!("{tag:08x}") },
    );
}

/// Where a compute pipeline's program takes the number of its first thread
/// group (`larp_shader::emit::USER_GROUP_BASE`): the root parameter of
/// its user data and the dword in it.
fn group_base(p: &crate::pipeline::host::HostPipeline) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let base = RootType::Other(larp_shader::emit::USER_GROUP_BASE);
    let word = stage.translated().host.user_data.iter().find(|u| u.root == base)?;
    Some((param, word.index))
}

/// The thread's last pipeline bind handed to the driver, for a crash report
/// ([`crash_note`]): name (pipelines live for the process), pipeline, host
/// list and its driver list, frame, kind.
#[derive(Clone, Copy)]
struct LastBind {
    name: (*const u8, usize),
    pso: usize,
    list: usize,
    driver_list: usize,
    frame: u64,
    kind: &'static str,
}

thread_local! {
    static LAST_BIND: std::cell::Cell<Option<LastBind>> = const { std::cell::Cell::new(None) };
}

fn note_bind(list: &HostList, p: &HostPipeline, compute: bool) {
    let kind = if compute { "compute" } else if p.mesh { "mesh" } else { "graphics" };
    LAST_BIND.set(Some(LastBind {
        name: (p.name.as_ptr(), p.name.len()),
        pso: p.pso.as_raw() as usize,
        list: list as *const HostList as usize,
        driver_list: list.list.as_raw() as usize,
        frame: crate::frame::current(),
        kind,
    }));
}

/// The programs of the pipeline this thread bound last, if on `list`
/// (`LARP_SHARED_LOG`).
pub(crate) fn last_bound(list: &HostList) -> Option<String> {
    let b = LAST_BIND.get().filter(|b| b.list == std::ptr::from_ref(list) as usize)?;
    // SAFETY: host pipelines (and their names) are kept for the process.
    std::str::from_utf8(unsafe { std::slice::from_raw_parts(b.name.0, b.name.1) }).ok().map(str::to_owned)
}

/// For the crash report: the faulting thread's last pipeline bind (if it
/// made one), then the title's watchdog and the time since a frame last
/// began (`crate::pipeline::watchdog_note`, `crate::stall::no_frame_ms`):
/// what tells a stall the watchdog ended from one it could not end.
pub fn crash_note() -> String {
    let mut lines: Vec<String> = Vec::new();
    // With the debug layer on (`LARP_D3D12_DEBUG`): its first error since
    // its last report.
    if let Some(e) = crate::host::host().and_then(|h| h.log_messages()) {
        lines.push(format!("  the D3D12 debug layer's first error since its last report: {e}"));
    }
    if let Some(b) = LAST_BIND.get() {
        // SAFETY: host pipelines (and their names) are kept for the process.
        let name = unsafe { std::str::from_utf8(std::slice::from_raw_parts(b.name.0, b.name.1)).unwrap_or("?") };
        lines.push(format!(
            "  this thread's last pipeline bind: {} pipeline {name} ({:#x}) on host list {:#x} (driver list {:#x}), frame {} (now {})",
            b.kind,
            b.pso,
            b.list,
            b.driver_list,
            b.frame,
            crate::frame::current()
        ));
    }
    let dog = crate::pipeline::watchdog_note();
    if !dog.is_empty() {
        let frame = match crate::stall::no_frame_ms() {
            Some(ms) => format!("; frame {} began {ms} ms ago", crate::frame::current()),
            None => String::new(),
        };
        lines.push(format!("  {dog}{frame}"));
    }
    lines.join("\n")
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
fn host_signature(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    type Made = Vec<((u32, u32), ID3D12CommandSignature)>;
    // Each thread keeps the ones it asked for: the lock is taken at a
    // thread's first ask of a kind only.
    thread_local! {
        static MINE: std::cell::RefCell<Made> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mine = MINE.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| s.clone()));
    if mine.is_some() {
        return mine;
    }
    let signature = host_signature_made(kind, stride)?;
    MINE.with_borrow_mut(|m| m.push(((kind, stride), signature.clone())));
    Some(signature)
}

/// [`host_signature`], borrowed (`LARP_GPU_INDIRECT_LEAN`): each thread
/// keeps a reference of its own to each signature it asked for, for the
/// process's life (the signatures every thread shares are kept as long),
/// and lends it out with no reference taken or let go.
fn host_signature_kept(kind: u32, stride: u32) -> Option<&'static ID3D12CommandSignature> {
    thread_local! {
        static KEPT: std::cell::RefCell<Vec<((u32, u32), &'static ID3D12CommandSignature)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    let kept = KEPT.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| *s));
    if kept.is_some() {
        return kept;
    }
    let signature: &'static ID3D12CommandSignature = Box::leak(Box::new(host_signature_made(kind, stride)?));
    KEPT.with_borrow_mut(|m| m.push(((kind, stride), signature)));
    Some(signature)
}

/// [`host_signature`], from the signatures every thread shares.
fn host_signature_made(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature: refused");
        return None;
    }
    let signature = signature?;
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(&signature, kind);
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

/// For the table at `table`, the entries among the shader's half places
/// there (`halves`, their dwords, `HostShader::half_views`) whose view has
/// an unsigned twin (`crate::halves::twin`): (entry, view, twin). Each half
/// place's view is counted by its format (`crate::halves::looked`).
fn half_twins(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
) -> Vec<(u32, View, View)> {
    let mut twins = Vec::new();
    for &dword in halves {
        let k = dword / 8;
        let handle = table + u64::from(k) * 32;
        // (An entry past the heap's end has no record: the list names the null slot.)
        let view = if heap.index(handle).is_none() {
            None
        } else if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(taken) = crate::descriptor::stage::find(&r, live)
        {
            Some(taken.view().clone())
        } else {
            crate::descriptor::view(handle)
        };
        if let Some(twin) = crate::halves::looked(view.as_ref())
            && let Some(view) = view
            && !twins.iter().any(|w: &(u32, View, View)| w.0 == k)
        {
            twins.push((k, view, twin));
        }
    }
    twins
}

/// The kind a list's entry is made readable as: its class in the table's
/// layout ([`Built::entries`]).
fn entry_kind(entry: u32) -> ResourceType {
    match entry >> crate::tablefill::CLASS_SHIFT & 3 {
        crate::tablefill::SRV => ResourceType::Srv,
        crate::tablefill::UAV => ResourceType::Uav,
        _ => ResourceType::Cbv,
    }
}

/// The word of the table entry at `handle` if its record carries bytes of
/// the fed heap (`crate::descriptor::stage::carried_bytes`): their place in
/// the heap view (`larp_shader::emit::BYTES_IN_HEAP`), and the list's
/// read of them noted, as for a table's constants ([`table_constants`]):
/// they are complete before the list is closed, and its submission goes
/// behind their copies. No view is made and nothing is held; the word
/// stands while the list does. None for any other record, and for bytes the
/// heap view does not show on 16 bytes (or with no heap view): that entry
/// is a view like any other.
/// `known`: the record, where the caller read it.
fn bytes_word(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    memo: &mut Memo,
    handle: u64,
    known: Option<crate::descriptor::RawRecord>,
) -> Option<u32> {
    let r = match known {
        Some(known) => known.staged(),
        None => crate::descriptor::staged_record(handle),
    }?;
    let (at, len) = crate::descriptor::stage::carried_bytes(&r)?;
    let units = host.heap_view(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    memo.hold_fed(list, copy, at, u64::from(len), Ask::sized(Who::TableSrv, u64::from(len)));
    Some(larp_shader::emit::BYTES_IN_HEAP | units)
}

/// A list's entry (its index and class) with what a walk found: what its
/// word is ([`Own`]), whether its work is owed again ([`OWED`]) and how long
/// the work done stands ([`Lasts`]).
fn walked(entry: u32, found: &Entry) -> u32 {
    entry & !(3 << OWN_SHIFT | OWED | 3 << LASTS_SHIFT)
        | (found.own as u32) << OWN_SHIFT
        | if found.owed { OWED } else { 0 }
        | (found.lasts as u32) << LASTS_SHIFT
}

impl Built {
    /// Sets `owed` and `owing` by the entries that are [`OWED`], and
    /// `lasts_mask` by them all.
    fn owe(&mut self) {
        self.owing.clear();
        self.owing.resize(self.words.len().div_ceil(64), 0);
        self.owed = 0;
        let mut mask = 0u8;
        for &e in &self.entries {
            mask |= 1 << Lasts::of(e) as u8;
            if e & OWED != 0 {
                let k = (e & crate::tablefill::INDEX) as usize;
                self.owing[k / 64] |= 1 << (k % 64);
                self.owed += 1;
            }
        }
        self.lasts_mask = mask;
    }

    /// Whether the entry at slot `k` of the table is owed.
    fn owes(&self, k: u32) -> bool {
        self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }
}

/// How long the work of `readable`'s answer stands; with none, it is owed
/// at every read.
fn lasts_of(steady: Option<Steady>) -> Lasts {
    steady.map_or(Lasts::Buffers, Steady::lasts)
}

/// The most render targets the host binds ([`State::targets_viewed_once`]).
const TARGETS_MOST: usize = 8;

/// A host view description (a render target's or a depth target's, both
/// 24 bytes of words, as `crate::descriptor::RtvRecord` makes them) as its
/// six words: a target view's key ([`crate::samestate::View`]).
fn view_words<T: Copy>(desc: &T) -> [u32; 6] {
    const { assert!(size_of::<T>() == size_of::<[u32; 6]>()) };
    // SAFETY: 24 bytes of words (asserted), all written.
    unsafe { std::ptr::from_ref(desc).cast::<[u32; 6]>().read_unaligned() }
}

/// What a depth view does with its texture: `DEPTH_READ` if the view
/// writes no plane the format has (the title's read-only flags, with
/// which the host view is made), else `DEPTH_WRITE`
/// (`State::targets_used` notes each).
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// Whether a use of the staged view `view` for a shader's read asks nothing
/// of any list, `kept` being what its making found a use of it to be: a view
/// of a texture the title streams itself (placed in memory where no texture
/// object lies, or by a mip handle, `crate::texevents::takes`), which
/// `kept` names no texture made for its memory for. `crate::texevents`
/// fills such a texture's host copy at the submissions, whatever the lists
/// read; [`readable`] names no texture for it, notes no use, and brings no
/// memory up to date. So it is for as long as the staged view answers for
/// its record: what `kept` says is a property of the view while it does
/// (`crate::descriptor::host::TextureUse`), a change at its address or of
/// its mips makes the record another staged view, at another slot, and each
/// bind asks the record's slot first (`stage::quick`, `stage::moved`).
fn asks_nothing(view: &View, kept: &crate::descriptor::host::TextureUse) -> bool {
    let side = &kept.side;
    matches!(view, View::Placed(false, ..))
        && kept.placed.is_none()
        && side.copy.is_none()
        && side.twin.is_none()
        && side.alias.is_none()
        && !side.cast
}

/// `staged`: the staged view the list took for `view`. What its making
/// resolved is used in place of resolving the view again: a buffer view's
/// copy (`crate::descriptor::stage`'s `Answer`), and what a use of a texture
/// view finds it to be (`crate::descriptor::host::TextureUse`: the view a
/// placed one stands for, the host copy, a cast, an alias). What is left
/// here is the list's and the command's: the note of the use, an alias's
/// copy, the cast's read or write, the twin's hold. Returns what a later use
/// of the view in the same list needs ([`Steady`]); none: all of this again.
///
/// A buffer view's copy whose card buffer is the layer's
/// (`Shadow::only_held`: the fed heap, pieces, memory the GPU owns, a
/// buffer object's copy) needs of the list only that it hold the copy
/// (`Shadow::owned_use`), so the answer stands while the list does; of a
/// buffer object's copy, until a write lock on an object opens (the use
/// under an open lock is noted, `crate::bufobj::opened`). Any other copy
/// gets its refresh step, which stands until the list's refreshes are
/// emptied. Shaders' writes through a copy whose writes do not stay are
/// declared at every use.
fn readable(
    list: &HostList,
    kind: ResourceType,
    view: &View,
    staged: Option<&crate::descriptor::stage::Taken>,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    #[cfg(feature = "diagnostics")]
    let _timed = drawstat::span(drawstat::READABLE, drawstat::READABLE_T);
    #[cfg(feature = "diagnostics")]
    crate::texevents::picked(view);
    #[cfg(feature = "diagnostics")]
    if let View::Shader(resource, _) = view
        && crate::descriptor::host::is_texture_view(view)
    {
        crate::texevents::drawn_object(*resource as crate::object::This);
    }
    // Diagnostics: what the ask found.
    #[cfg(feature = "diagnostics")]
    let mut found = drawstat::OTHER;
    const UNORDERED_ACCESS: u32 = 0x8;
    // A view of nothing: nothing to make readable, now or later.
    if crate::descriptor::stage::of_nothing(view) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(found, 1);
        return Some(Steady::Any);
    }
    let mut steady = None;
    // A texture view's resolution, kept by its staged view.
    let kept = staged.and_then(crate::descriptor::stage::Taken::texture);
    // (All below does nothing for such a view: said, so that the list does
    // not come back here at every bind that reads it.)
    if kind == ResourceType::Srv
        && let Some(kept) = kept
        && asks_nothing(view, kept)
        && crate::recordcpu::TEXTURE_SETTLED.on()
    {
        #[cfg(feature = "diagnostics")]
        {
            use crate::descriptor::host::texture_check;
            drawstat::add(drawstat::TEXTURE_KEPT, 1);
            texture_check::compare(view, kept);
            drawstat::add(found, 1);
        }
        return Some(Steady::Settled);
    }
    #[cfg(feature = "diagnostics")]
    if let Some(kept) = kept {
        use crate::descriptor::host::texture_check;
        drawstat::add(drawstat::TEXTURE_KEPT, 1);
        texture_check::compare(view, kept);
    }
    let fresh_placed;
    let placed = match kept {
        Some(kept) => kept.placed.as_ref(),
        None => {
            fresh_placed = crate::descriptor::host::placed_texture(view);
            fresh_placed.as_ref()
        }
    };
    let view = placed.unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    let fresh;
    let copy = match staged.and_then(crate::descriptor::stage::Taken::answer) {
        Some((resolved, _stamp, _range)) => {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_STAGED, 1);
                let (shadow, address, len) = resolved;
                let now = crate::descriptor::host::buffer_copy(view);
                resolved_check::compare(
                    Asker::TableView.words(),
                    "the staged view",
                    address,
                    len,
                    _stamp,
                    Some(_range),
                    Some((shadow, address, len)),
                    now.as_ref().map(|(s, a, l)| (&**s, *a, *l)),
                );
            }
            resolved.0.used_again();
            Some(resolved)
        }
        // A view of a texture has no buffer copy.
        None if kept.is_some() => None,
        None => {
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::buffer_range(view).is_some_and(|r| r.1 > 0) {
                drawstat::add(drawstat::FINDS + Asker::TableView as usize, 1);
            }
            fresh = crate::descriptor::host::buffer_copy(view);
            fresh.as_ref().map(|(copy, address, len)| (&**copy, *address, *len))
        }
    };
    if let Some((shadow, address, len)) = copy {
        let who = match kind {
            ResourceType::Srv => Who::TableSrv,
            ResourceType::Uav => Who::TableUav,
            ResourceType::Cbv => Who::TableCbv,
            _ => Who::TableOther,
        };
        // Shaders' writes through it stay in the buffer, with nothing to
        // declare: the fed heap. Through any other copy they are declared at
        // every use.
        let declared = kind == ResourceType::Uav && !shadow.writes_stay();
        if shadow.only_held() {
            let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
            steady = match (shadow.uploaded(), declared) {
                (_, true) => None,
                (true, false) => Some(Steady::Object),
                (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
            };
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_OWNED;
                drawstat::add(if _first { drawstat::OWNED_FIRST } else { drawstat::OWNED_AGAIN }, 1);
                drawstat::add(drawstat::OWNED_OBJECT, u64::from(matches!(steady, Some(Steady::Object))));
            }
        } else {
            shadow.refresh(list, address, len, Ask::sized(who, len));
            if !declared {
                steady = Some(Steady::Read);
            }
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_REFRESH;
                drawstat::add(drawstat::REFRESHES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::UNORDERED_DECLARED, u64::from(declared));
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() {
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if found == drawstat::OTHER && view.is_buffer() {
        found = drawstat::BUFFER_NONE;
    }
    // A texture view's host side, asked by the uses below that read it
    // (`crate::descriptor::host::TextureSide`) unless it was kept.
    let mut asked = None;
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE;
            }
            let this = *resource as This;
            // Its host side: whether it is a view the title placed in
            // another format that is a view of the texture the host writes
            // there (`crate::formatviews`), its host copy, and an alias.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::TEXTURE_RESOLVED, u64::from(side.copy.is_some()));
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let alias = side.alias.map(|source| source as This);
            let aliased = alias.is_some_and(|source| crate::texture::alias(list, this, source));
            // Diagnostics: a use of a texture the title fills.
            #[cfg(feature = "diagnostics")]
            if !aliased
                && let Some(copy) = &side.copy
                && copy.title_written()
            {
                crate::texture::used(this);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = aliased;
            if let Some(copy) = &side.copy {
                // Read through a view in another format by a command that
                // also writes it (`CS_ScreenProbes_PrefilterRadianceMips`):
                // the command's use of it is the write, as the console
                // reads the memory as it is.
                let written_here = side.cast && CAST_USE.with_borrow_mut(|c| c.read(*resource));
                if !written_here {
                    const SHADER_READ: u32 = 0x40 | 0x80;
                    list.uses(this, copy, SHADER_READ);
                }
                // Read again in the list, the note stands until a texture
                // of the list is written: but a view placed by the title,
                // an alias's copy, and a depth texture (a draw between may
                // write it) are asked at every use.
                const DEPTH_STENCIL: u32 = 0x2;
                if placed.is_none() && alias.is_none() && copy.flags() & DEPTH_STENCIL == 0 {
                    steady = Some(Steady::Texture);
                }
            }
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::read(*resource as usize, &d);
                if d.Flags.0 & 7 == 0 {
                    tracing::trace!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "texture read: a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE_UNORDERED;
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Its host side: its host copy and a depth texture's twin.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                drawstat::add(drawstat::TEXTURE_RESOLVED, 1);
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::written(*resource as usize, &d);
            }
            if let Some(copy) = &side.copy {
                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                match &side.twin {
                    // Unordered access to a depth texture is its colour
                    // twin's, which holds what the texture does from the
                    // title's barrier into that layout on
                    // (`HostList::twin_in`).
                    Some(twin) => list.holds_twin(twin),
                    None => CAST_USE.with_borrow_mut(|c| c.wrote(*resource)),
                }
            }
        }
        _ => {}
    }
    #[cfg(feature = "diagnostics")]
    drawstat::add(found, 1);
    steady
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        // A ray-tracing structure (dimension 11): its location.
        Some(View::Shader(0, Some(d))) if d[1] == 11 => {
            format!("structure at {:#x}", u64::from(d[4]) | u64::from(d[5]) << 32)
        }
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // Read through the kernel, not in place.
            let mut bytes = [0u8; 16];
            crate::host::read_into(*address as *const u8, &mut bytes);
            let v: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap_or_default()));
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// What one draw or dispatch does with textures it may also read through
/// a view in another format ([`CAST_USE`]).
struct CastUse {
    written: Vec<usize>,
    /// Diagnostics: those read through such a view, and whether one is
    /// both (counted, `crate::formatviews::both_ways`).
    #[cfg(feature = "diagnostics")]
    read: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    both: bool,
}

impl CastUse {
    fn clear(&mut self) {
        self.written.clear();
        #[cfg(feature = "diagnostics")]
        {
            self.read.clear();
            self.both = false;
        }
    }

    /// The command reads `texture` through a view in another format:
    /// whether it moved it to unordered access already.
    fn read(&mut self, texture: usize) -> bool {
        let written = self.written.contains(&texture);
        #[cfg(feature = "diagnostics")]
        {
            self.read.push(texture);
            self.both |= written;
        }
        written
    }

    /// The command moves `texture` to unordered access.
    fn wrote(&mut self, texture: usize) {
        self.written.push(texture);
        #[cfg(feature = "diagnostics")]
        if !self.read.is_empty() && self.read.contains(&texture) {
            self.both = true;
        }
    }
}

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    if list.compute() {
        return;
    }
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    if list.compute() {
        return;
    }
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    if list.compute() {
        return;
    }
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    if list.compute() {
        return;
    }
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if !list.compute() && crate::host::host().is_some_and(|h| h.depth_bounds()) {
        // SAFETY: an open list7 (inherits ID3D12GraphicsCommandList1) on a device that supports depth bounds.
        unsafe { list.list7.OMSetDepthBounds(min, max) };
    }
}

#[inline]
fn vertex_view_eq(a: VertexView, b: VertexView) -> bool {
    a.address == b.address && a.size == b.size && a.stride == b.stride
}

#[inline]
fn index_view_eq(a: IndexView, b: IndexView) -> bool {
    a.address == b.address && a.size == b.size && a.format == b.format
}

#[cfg(test)]
mod state_dedup_tests {
    use super::*;

    #[test]
    fn vertex_and_index_views_compare_every_field() {
        let v = VertexView { address: 0x1000, size: 64, stride: 16 };
        assert!(vertex_view_eq(v, v));
        assert!(!vertex_view_eq(v, VertexView { stride: 32, ..v }));
        assert!(!vertex_view_eq(v, VertexView { size: 65, ..v }));
        let i = IndexView { address: 0x2000, size: 128, format: 57 };
        assert!(index_view_eq(i, i));
        assert!(!index_view_eq(i, IndexView { format: 42, ..i }));
        assert!(!index_view_eq(i, IndexView { address: 0x2010, ..i }));
    }
}

#[cfg(test)]
mod constants_once_tests {
    use super::{ConstantsAs, ConstantsOnce, MEMO_SLOTS};

    /// An answer is given for the view it was found for, bound the same way, and no other.
    #[test]
    fn an_answer_is_of_one_view_and_one_way_to_bind_it() {
        let mut once = ConstantsOnce::default();
        let under = ((7, 1), 40, 900);
        once.begin(under);
        assert_eq!(once.known(0x1000, 256, ConstantsAs::Bound), None);
        once.keep(0x1000, 256, ConstantsAs::Root(64), (0x9000, 3));
        once.begin(under);
        assert_eq!(once.known(0x1000, 256, ConstantsAs::Root(64)), Some((0x9000, 3)));
        for (address, size, how) in [
            (0x1100, 256, ConstantsAs::Root(64)),
            (0x1000, 512, ConstantsAs::Root(64)),
            (0x1000, 256, ConstantsAs::Root(80)),
            (0x1000, 256, ConstantsAs::Bound),
            (0x1000, 256, ConstantsAs::Slot(64)),
        ] {
            assert_eq!(once.known(address, size, how), None, "{address:#x} {size} {how:?}");
        }
        // Views whose answers share a place: the last found has it.
        let mut had = std::collections::HashMap::new();
        for k in 0..4 * MEMO_SLOTS as u64 {
            let address = 0x4_0000 + k * 256;
            once.keep(address, 256, ConstantsAs::Slot(1), (k, 0));
            had.insert(ConstantsOnce::place(address, 256), (address, k));
        }
        for (address, k) in had.values() {
            assert_eq!(once.known(*address, 256, ConstantsAs::Slot(1)), Some((*k, 0)));
        }
    }

    /// Another host list, a list whose refreshes began anew, a change of which copy answers, and
    /// another frame each drop every answer; so does the end of the list.
    #[test]
    fn answers_stand_only_under_what_they_were_found_under() {
        let first = ((7, 1), 40, 900);
        for other in [((8, 1), 40, 900), ((7, 2), 40, 900), ((7, 1), 41, 900), ((7, 1), 40, 901)] {
            let mut once = ConstantsOnce::default();
            once.begin(first);
            once.keep(0x1000, 256, ConstantsAs::Bound, (0x9000, 0));
            once.begin(other);
            assert_eq!(once.known(0x1000, 256, ConstantsAs::Bound), None);
            // (Not given again when what was comes back.)
            once.begin(first);
            assert_eq!(once.known(0x1000, 256, ConstantsAs::Bound), None);
        }
        let mut once = ConstantsOnce::default();
        once.begin(first);
        once.keep(0x1000, 256, ConstantsAs::Bound, (0x9000, 0));
        once.clear();
        once.begin(first);
        assert_eq!(once.known(0x1000, 256, ConstantsAs::Bound), None);
    }
}

#[cfg(test)]
mod settled_tests {
    use super::{Lasts, Seen, Steady, View, asks_nothing};
    use crate::descriptor::host::{TextureSide, TextureUse};

    fn placed(unordered: bool) -> View {
        let (mut resource, mut desc) = ([0; 14], [0; 16]);
        (resource[0], desc[10]) = (3, 0x1000);
        View::Placed(unordered, resource, desc)
    }

    /// Only a placed view that stands for no texture made for its memory, with nothing on the host's
    /// side of it, asks nothing of a list.
    #[test]
    fn only_a_streamed_textures_view_asks_nothing() {
        let nothing = || TextureUse { placed: None, side: TextureSide::default() };
        assert!(asks_nothing(&placed(false), &nothing()));
        assert!(!asks_nothing(&placed(true), &nothing()));
        assert!(!asks_nothing(&View::Shader(0x1000, None), &nothing()));
        assert!(!asks_nothing(&View::Unordered(0x1000, 0, None), &nothing()));
        let made = TextureUse { placed: Some(View::Shader(0x1000, None)), ..nothing() };
        assert!(!asks_nothing(&placed(false), &made));
        for side in [
            TextureSide { cast: true, ..TextureSide::default() },
            TextureSide { alias: Some(0x2000), ..TextureSide::default() },
        ] {
            assert!(!asks_nothing(&placed(false), &TextureUse { placed: None, side }));
        }
    }

    /// It lasts as long as the list: no count that moves within a list takes it back, a new list does.
    #[test]
    fn a_settled_view_is_settled_until_another_list() {
        assert_eq!(Steady::Settled.lasts(), Lasts::List);
        let mut seen = Seen::default();
        seen.owned_read.set(70);
        seen.texture.clear();
        seen.read.clear();
        assert!(seen.owned_read.test(70) && !seen.owned_read.test(71));
        seen.empty_list_bits();
        assert!(!seen.owned_read.test(70));
    }
}

#[cfg(test)]
mod lasts_tests {
    use super::{Built, Counts, LASTS_SHIFT, Lasts, OWED};

    fn entry(k: u32, lasts: Lasts, owed: bool) -> u32 {
        k | (lasts as u32) << LASTS_SHIFT | if owed { OWED } else { 0 }
    }

    #[test]
    fn every_kind_reads_back_from_its_entry() {
        for lasts in [Lasts::Buffers, Lasts::Opening, Lasts::List, Lasts::Textures] {
            assert_eq!(Lasts::of(entry(5, lasts, true)), lasts);
        }
    }

    #[test]
    fn owe_counts_the_owed_and_marks_every_kind_there_is() {
        let mut built = Built::default();
        built.words.resize(4, 0);
        built.entries =
            vec![entry(0, Lasts::Buffers, false), entry(1, Lasts::List, false), entry(2, Lasts::Opening, true)];
        built.owe();
        assert_eq!(built.owed, 1);
        assert!(built.owes(2) && !built.owes(0));
        assert_eq!(built.lasts_mask, 1 << Lasts::Buffers as u8 | 1 << Lasts::List as u8 | 1 << Lasts::Opening as u8);
    }

    #[test]
    fn a_count_undoes_the_work_of_its_own_kind_only() {
        let was = Counts { moved: 1, buffers: 10, textures: 20, objects: 30 };
        let textures = Counts { textures: 21, ..was };
        let buffers = Counts { buffers: 11, ..was };
        let objects = Counts { objects: 31, ..was };
        assert_eq!(was.undone(was), 0);
        assert_eq!(was.undone(textures), 1 << Lasts::Textures as u8);
        assert_eq!(was.undone(buffers), 1 << Lasts::Buffers as u8);
        assert_eq!(was.undone(objects), 1 << Lasts::Opening as u8);
        // A list of buffer views alone owes nothing when textures are written.
        let mut built = Built::default();
        built.words.resize(2, 0);
        built.entries = vec![entry(0, Lasts::Buffers, false), entry(1, Lasts::List, false)];
        built.owe();
        assert_eq!(built.lasts_mask & was.undone(textures), 0);
        assert_ne!(built.lasts_mask & was.undone(buffers), 0);
    }
}

#[cfg(test)]
mod bound_view_tests {
    use super::*;

    /// A view the copy backs whole keeps its size; one the copy ends inside
    /// is cut to the copy's end; one at the end reads nothing. The sizes
    /// are the title's, the room is the copy's: `left` above `u32::MAX`
    /// must not wrap to a small one. From larpcity larp c0c3d19b (#6324).
    #[test]
    fn a_vertex_or_index_view_is_cut_to_its_host_copy() {
        // (size the title set, bytes the copy has from the address, the view's size)
        for (size, left, expected) in [
            (64, 4096, 64),
            (64, 65, 64),
            (64, 64, 64),
            (64, 63, 63),
            (64, 1, 1),
            (64, 0, 0),
            (0, 4096, 0),
            (u32::MAX, u64::from(u32::MAX), u32::MAX),
            (u32::MAX, u64::from(u32::MAX) - 1, u32::MAX - 1),
            (u32::MAX, u64::from(u32::MAX) + 1, u32::MAX),
            (64, 1 << 40, 64),
            (64, u64::MAX, 64),
        ] {
            assert_eq!(backed_view_size(size, left), expected, "size {size}, left {left}");
        }
    }

    /// An index view the copy backs is bound cut to it; one at the copy's
    /// end drops the draw; one the title set to no bytes is kept as it is.
    #[test]
    fn an_index_view_with_no_bytes_behind_it_drops_the_draw() {
        assert_eq!(index_view_size(64, 4096), Some(64));
        assert_eq!(index_view_size(64, 10), Some(10));
        assert_eq!(index_view_size(64, 0), None);
        assert_eq!(index_view_size(0, 0), None);
        assert_eq!(index_view_size(u32::MAX, 0), None);
        assert_eq!(index_view_size(0, 4096), Some(0));
        assert_eq!(index_view_size(0, 1), Some(0));
    }

    /// A root view the title's address does not resolve reads the buffer of
    /// zeros; one it resolves keeps its address and never makes the buffer
    /// of zeros.
    #[test]
    fn an_unresolved_root_view_reads_zeros_and_a_resolved_one_does_not() {
        const ZEROS: u64 = 0xDEAD_0000;
        const RESOLVED: u64 = 0x1_2345_6700;
        assert_eq!(root_source(None, || Some(ZEROS)), Some(ZEROS));
        assert_eq!(root_source(Some(RESOLVED), || Some(ZEROS)), Some(RESOLVED));
        assert_eq!(root_source(None, || None), None);
        assert_eq!(root_source(Some(RESOLVED), || unreachable!("a resolved view needs no zeros")), Some(RESOLVED));
    }

    #[test]
    fn multidraw_offset_validation_guards_alignment_and_bounds() {
        assert!(multidraw_offset_valid(0, 16));
        assert!(multidraw_offset_valid(12, 16));
        assert!(!multidraw_offset_valid(13, 16), "unaligned offset must be rejected");
        assert!(!multidraw_offset_valid(16, 16), "out-of-bounds offset must be rejected");
        assert!(!multidraw_offset_valid(u64::from(u32::MAX) * 4 + 4, u64::MAX), "word offset > u32::MAX rejected");
    }

    #[test]
    fn multidraw_max_batch_clamps_range() {
        assert_eq!(clamp_multidraw_max(None), 64);
        assert_eq!(clamp_multidraw_max(Some(0)), 2);
        assert_eq!(clamp_multidraw_max(Some(1)), 2);
        assert_eq!(clamp_multidraw_max(Some(16)), 16);
        assert_eq!(clamp_multidraw_max(Some(256)), 64);
    }
}

/// `LARP_MULTIDRAW_PROBE=1` (off by default): timing-only ceiling probe that coalesces
/// consecutive same-PSO vertex-form indirect mesh draws on the same command list into a
/// single batched `ExecuteIndirect` (repeating the first draw's root constants so triangle
/// count is identical while measuring the true GPU ms + Watts ceiling of multi-draw).
pub(crate) fn multidraw_probe_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_MULTIDRAW_PROBE")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"));
        if on {
            tracing::info!(
                max_batch = multidraw_max_batch(),
                "LARP_MULTIDRAW_PROBE=1: timing-only vertex-form multi-draw ExecuteIndirect probe enabled"
            );
        }
        on
    })
}

fn clamp_multidraw_max(v: Option<usize>) -> usize {
    v.unwrap_or(64).clamp(2, 64)
}

fn multidraw_max_batch() -> usize {
    static MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        clamp_multidraw_max(
            std::env::var("LARP_MULTIDRAW_MAX")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
        )
    })
}

fn multidraw_offset_valid(offset: u64, width: u64) -> bool {
    offset.is_multiple_of(4)
        && offset.checked_add(4).is_some_and(|end| end <= width)
        && (offset / 4) <= u64::from(u32::MAX)
}

struct MultiDrawBatch {
    title_pipeline: usize,
    quad_mask: Option<u64>,
    pso: ID3D12PipelineState,
    vertices: u32,
    records: ID3D12Resource,
    count_buf: ID3D12Resource,
    count_buf_ptr: usize,
    count_buf_width: u64,
    offsets: Vec<u64>,
}

static MULTIDRAW_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MULTIDRAW_BATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MULTIDRAW_COALESCED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl State {
    fn try_append_multidraw(&mut self, count_buf: &ID3D12Resource, offset: u64) -> bool {
        let Some(batch) = self.multidraw.as_mut() else {
            return false;
        };
        if batch.title_pipeline != self.pipeline
            || batch.quad_mask != self.quad_mask
            || batch.offsets.len() >= multidraw_max_batch()
        {
            return false;
        }
        let ptr = windows::core::Interface::as_raw(count_buf) as usize;
        if ptr != batch.count_buf_ptr || !multidraw_offset_valid(offset, batch.count_buf_width) {
            return false;
        }
        batch.offsets.push(offset);
        true
    }

    fn begin_multidraw(
        &mut self,
        draw: &crate::pipeline::host::VertexDraw,
        count_buf: &ID3D12Resource,
        offset: u64,
    ) -> bool {
        if self.meshvs_pipeline == 0 {
            return false;
        }
        // SAFETY: live D3D12 buffer resource.
        let width = unsafe { count_buf.GetDesc().Width };
        if !multidraw_offset_valid(offset, width) {
            return false;
        }
        // SAFETY: `meshvs_pipeline` was set from a made vertex-form `HostPipeline` which is never freed.
        let pso = unsafe { &*(self.meshvs_pipeline as *const HostPipeline) }.pso.clone();
        let mut offsets = Vec::with_capacity(16);
        offsets.push(offset);
        self.multidraw = Some(MultiDrawBatch {
            title_pipeline: self.pipeline,
            quad_mask: self.quad_mask,
            pso,
            vertices: draw.vertices,
            records: draw.records.clone(),
            count_buf: count_buf.clone(),
            count_buf_ptr: windows::core::Interface::as_raw(count_buf) as usize,
            count_buf_width: width,
            offsets,
        });
        true
    }

    /// Flushes any pending `LARP_MULTIDRAW_PROBE=1` batch onto `list`.
    /// No-op with zero overhead when `self.multidraw` is `None`.
    pub(crate) fn flush_multidraw(&mut self, list: &HostList) {
        let Some(batch) = self.multidraw.take() else {
            return;
        };
        let Some(fixed) = crate::meshvs::fixed() else {
            return;
        };
        let n = batch.offsets.len() as u64;
        let calls = MULTIDRAW_CALLS.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n;
        let batches = MULTIDRAW_BATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let coalesced = if n >= 2 {
            MULTIDRAW_COALESCED.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n
        } else {
            MULTIDRAW_COALESCED.load(std::sync::atomic::Ordering::Relaxed)
        };
        if batches.is_multiple_of(4096) {
            tracing::info!(
                "multidraw probe: calls {calls} -> {batches} batches ({coalesced} coalesced, avg {:.2} calls/batch)",
                calls as f64 / batches as f64,
            );
        }
        if batch.offsets.len() == 1 {
            // SAFETY: open list with graphics PSO/root/VB0/topology already bound when the batch started.
            unsafe { fixed.execute(&list.list, &batch.records, &batch.count_buf, batch.offsets[0]) };
            return;
        }
        let word_offsets: Vec<u32> = batch.offsets.iter().map(|&o| (o / 4) as u32).collect();
        if let Some((dst, at)) = crate::indirect::gather_multidraw(
            list,
            batch.vertices,
            &batch.count_buf,
            batch.count_buf_width,
            &word_offsets,
        ) {
            // Compute gather disturbed only the compute root and the active PSO; graphics root
            // signature, root arguments, RTs, viewports, scissors, topology and VB0 remain intact.
            self.host_roots[1] = 0;
            // SAFETY: open list; `batch.pso` is the exact graphics PSO bound when the batch started.
            unsafe {
                list.list.SetPipelineState(&batch.pso);
                fixed.execute_batch(&list.list, batch.offsets.len() as u32, &dst, at);
            }
        } else {
            // Safe fallback if scratch was full: issue each draw individually.
            for off in batch.offsets {
                // SAFETY: open list with graphics state bound.
                unsafe { fixed.execute(&list.list, &batch.records, &batch.count_buf, off) };
            }
        }
    }
}

/// `LARP_PARALLEL_HEAP_PASS`'s kept threads (tests from tequila 0.5.1).
#[cfg(test)]
mod heap_pass_pool_tests {
    #[test]
    fn heap_handles_answer_as_the_heap_does() {
        use super::HeapHandles;
        let h = HeapHandles { start: 0x1000, step: Some(32), count: 4 };
        assert_eq!(h.handle(0), Some(0x1000));
        assert_eq!(h.handle(3), Some(0x1000 + 96));
        assert_eq!(h.handle(4), None);
        let none = HeapHandles { start: 0, step: None, count: 0 };
        assert_eq!(none.handle(0), None);
        let one = HeapHandles { start: 0x2000, step: None, count: 1 };
        assert_eq!(one.handle(0), Some(0x2000));
        assert_eq!(one.handle(1), None);
    }

    #[test]
    fn the_pool_takes_part_from_the_slots_asked_for() {
        assert_eq!(super::pool_from(None), 192);
        assert_eq!(super::pool_from(Some("")), 192);
        assert_eq!(super::pool_from(Some("0")), 192);
        assert_eq!(super::pool_from(Some("many")), 192);
        assert_eq!(super::pool_from(Some(" 2048 ")), 2048);
    }

    #[test]
    fn heap_pass_pool_matches_serial_across_sizes_epochs_and_concurrency() {
        use super::{HEAP_PASS_CHUNK, HeapPassPool};
        let pool = HeapPassPool::new(4);
        let compute = |epoch: usize, i: usize| -> u64 {
            ((epoch as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                ^ ((i as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9))
        };
        for &len in &[0usize, 1, 63, 64, 192, 5_000] {
            let mut out = vec![u64::MAX; len];
            for epoch in 0..5 {
                let worked = pool.map_chunks(
                    len,
                    HEAP_PASS_CHUNK,
                    &mut out,
                    || epoch,
                    |idx, ep| compute(*ep, idx),
                );
                let expected: Vec<u64> = (0..len).map(|i| compute(epoch, i)).collect();
                assert_eq!(out, expected, "len={len} epoch={epoch}");
                if len > HEAP_PASS_CHUNK {
                    assert!(worked, "expected worker participation for len={len}");
                } else {
                    assert!(!worked, "expected inline run for len={len}");
                }
            }
        }
        // Concurrent callers serialize cleanly on `dispatch` without losing or mixing results.
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let handles: Vec<_> = (0..6usize)
                .map(|caller| {
                    scope.spawn(move || {
                        for round in 0..8usize {
                            let len = 192 + caller * 73 + round * 17;
                            let mut out = vec![0u64; len];
                            let tag = caller * 100 + round;
                            let worked = pool_ref.map_chunks(
                                len,
                                HEAP_PASS_CHUNK,
                                &mut out,
                                || tag,
                                |idx, t| compute(*t, idx),
                            );
                            assert!(worked);
                            for (idx, &val) in out.iter().enumerate() {
                                assert_eq!(val, compute(tag, idx), "caller={caller} round={round} idx={idx}");
                            }
                        }
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
        });
        pool.shutdown();
    }

    #[test]
    fn heap_pass_pool_recovers_cleanly_after_worker_panic() {
        use super::{HEAP_PASS_CHUNK, HeapPassPool};
        let pool = HeapPassPool::new(4);
        let mut out = vec![0usize; 512];
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.map_chunks(
                out.len(),
                HEAP_PASS_CHUNK,
                &mut out,
                || (),
                |idx, ()| {
                    if idx == 300 {
                        panic!("intentional chunk panic");
                    }
                    idx + 1
                },
            );
        }));
        assert!(panicked.is_err());
        let mut after = vec![0usize; 256];
        let worked = pool.map_chunks(after.len(), HEAP_PASS_CHUNK, &mut after, || (), |idx, ()| idx * 3);
        assert!(worked);
        assert_eq!(after, (0..256).map(|i| i * 3).collect::<Vec<_>>());
        pool.shutdown();
    }
}
