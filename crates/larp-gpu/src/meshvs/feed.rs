//! The title's own triangle lists for the forms of indexed draws (`LARP_MESHVS_INDEXED=2`,
//! off by default).
//!
//! An indexed form (`super::indexed`) runs a vertex once and leaves what joins the vertices to
//! the index data. Which triangles a mesh group has is known only on the card: the title's
//! culling writes the lists of the meshlets it draws, and how many groups a call has. So a
//! step of ours stands before a run of mesh calls and makes from their job list
//! - the index data of every group of every call (128 triangle slots a group, an empty slot
//!   without area), and
//! - one draw record a call, an indexed draw of all its groups.
//!
//! **One step stands in front of many lists.** While a host list is recorded its calls only write
//! their jobs ([`OnList`]), each at a place of its own in memory all lists share. At the submission
//! the step is recorded in a list of its own, in front of the first list that has jobs, for the
//! jobs of all lists behind it (`crate::host::meshfeed`). What it reads must be there by then: the
//! title states a barrier wherever a buffer the card wrote becomes readable ([`OnList::made`]), so
//! - a call that reads such a buffer behind the barrier in its own list keeps the mesh form, and
//! - a list that reads one an earlier list made readable gets a new step in front of it.
//!
//! (A step waits for all the card did before it, some 30 us: one in front of each run of calls
//! between two writes, 53 a frame, cost as much as the indexed draws gained.)
//!
//! **How a group finds its meshlet** was read in the title's programs, all of them
//! (`layouts.bin`, [`layout`]): 72 ways that differ in where the views are and in what the
//! program follows. A call whose program or constant is not one of them keeps the mesh form.
//!
//! **What the card may draw** is bounded here, not by what it reads: a record's index count is
//! 384 a group of a call whose groups all have room in the index data, else 0, so all records
//! of a step together draw at most [`ROOM`] groups, whatever the title's memory holds; an
//! index is a group number below 65,536 and a lane below 128.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use larp_shader::RootType;
use larp_shader::emit::HostShader;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC};
use windows::core::{Interface, PCSTR, s};

/// The groups the index data has room for, at 128 triangles of three 32-bit indices: 96 MiB. (A
/// dispatch has no more groups than this.)
pub(crate) const ROOM: u32 = 65_535;
const GROUP_BYTES: u64 = 128 * 3 * 4;
/// The groups the index data holds with [`rings`]: 144 MiB.
const RING_ROOM: u32 = 98_304;
/// How much of [`RING_ROOM`] is kept for steps that count more groups than was told.
const SPARE: u32 = 16_384;
/// The places of the steps' counters with [`rings`], used by turns: those of some 17 frames.
const TURNS: u32 = 256;

/// The triangle slots of a group's index data. `LARP_MESHVS_FEED_SLOTS=<128..=256>` (a multiple of
/// 4; for measuring): more than the 128 a group can fill, for what an empty slot costs the card.
fn slots() -> u32 {
    static SET: OnceLock<u32> = OnceLock::new();
    *SET.get_or_init(|| {
        let asked = std::env::var("LARP_MESHVS_FEED_SLOTS").ok().and_then(|v| v.trim().parse().ok());
        asked.filter(|n| (128..=256).contains(n) && n % 4 == 0).unwrap_or(128)
    })
}
/// The jobs of all lists that are recorded or on their way: a job's number is 16 bits of an owner.
pub(crate) const JOBS: u32 = 65_536;
/// The jobs a list takes at once.
const BLOCK: u32 = 128;
const JOB_BYTES: u64 = 32;
const RECORD_BYTES: u64 = 20;
const STATE_BYTES: u64 = 32;
/// From one step's counters to the next's with [`rings`].
const TURN_BYTES: u64 = 64;
/// What the look-up of a packed call keeps of a group.
const FOUND_BYTES: u64 = 16;

/// Where a program's group look-up finds what it reads, and what it follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The user dword of the call's constant.
    pub(crate) constant: u8,
    /// The user dword of the table that holds the mesh's view, and the view's entry there.
    pub(crate) mesh: (u8, u32),
    /// The entry of the offsets buffer in the table at user dword 8, if it reads one.
    pub(crate) offsets: Option<u32>,
    /// The entry of the constants that name the lists' view, in the same table.
    pub(crate) constants: Option<u32>,
    flags: u8,
}

/// The user dword of the table of [`Layout::offsets`] and [`Layout::constants`].
pub(crate) const LISTS_TABLE: u8 = 8;

/// The byte of those constants that names the lists' view (`feed.hlsl`).
pub(crate) const LISTS_VIEW_AT: u64 = 0x7f8;

const INSTANCED: u8 = 1;
const VIEWS: u8 = 2;
const OFFSETS: u8 = 4;
const COPIES: u8 = 8;

/// The constant's bits: a list names the meshlets; an offsets buffer names the list.
pub(crate) const LISTED: u32 = 1 << 28;
pub(crate) const BY_OFFSET: u32 = 1 << 27;

static LAYOUTS: &[u8] = include_bytes!("layouts.bin");

/// The look-up of the mesh program of this hash (16 hexadecimal digits), if it was read.
pub(crate) fn layout(hash: &str) -> Option<Layout> {
    let hash = u64::from_str_radix(hash, 16).ok().filter(|_| hash.len() == 16)?;
    let word = |at: usize| u32::from_le_bytes(LAYOUTS[at..at + 4].try_into().unwrap()) as usize;
    let (kinds, programs) = (word(0), word(4));
    let hashes = &LAYOUTS[8 + 8 * kinds..][..8 * programs];
    let of = |i: usize| u64::from_le_bytes(hashes[8 * i..8 * i + 8].try_into().unwrap());
    let (mut low, mut high) = (0, programs);
    while low < high {
        let mid = usize::midpoint(low, high);
        if of(mid) < hash { low = mid + 1 } else { high = mid }
    }
    if low == programs || of(low) != hash {
        return None;
    }
    let kind = usize::from(LAYOUTS[8 + 8 * kinds + 8 * programs + low]);
    let k = &LAYOUTS[8 + 8 * kind..][..8];
    let entry = |b: u8| (b != 255).then_some(u32::from(b));
    Some(Layout {
        constant: k[0],
        mesh: (k[1], u32::from(u16::from_le_bytes([k[4], k[5]]))),
        flags: k[2],
        offsets: entry(k[6]),
        constants: entry(k[7]),
    })
}

/// `LARP_MESHVS_INDEXED`'s value that asks for the step.
pub(crate) fn asks(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "2")
}

/// Whether the groups of a call stand without their empty triangle slots in the index data
/// (`LARP_MESHVS_FEED_PACK=1`, off by default): a pass more, and 44 in 100 slots fewer to draw.
fn packs() -> bool {
    std::env::var("LARP_MESHVS_FEED_PACK").is_ok_and(|v| v.trim() == "1")
}

/// `LARP_MESHVS_FEED_RING=1` (off by default): a step's index data stands behind that of the step
/// before and its counters have a place of their own, so that a step waits for the computes and
/// copies before it only, not for the draws. When the index data is full a step begins at its front
/// again and waits for everything.
fn rings() -> bool {
    std::env::var("LARP_MESHVS_FEED_RING").is_ok_and(|v| v.trim() == "1")
}

/// Whether this run's indexed forms are given the title's own triangles
/// (`LARP_MESHVS_INDEXED=2` with `LARP_MESHVS=1`), read once.
#[inline]
pub(crate) fn asked() -> bool {
    static SET: OnceLock<bool> = OnceLock::new();
    *SET.get_or_init(|| asks(std::env::var("LARP_MESHVS_INDEXED").ok().as_deref()) && super::on())
}

/// The step's programs and memory, made at the first ask (where the first pipeline of such a
/// form is made: never on a recording thread); `None` without [`asked`], or if the host
/// refused them (no vertex form is drawn then: `super::records`).
pub(crate) fn step() -> Option<&'static Step> {
    static STEP: OnceLock<Option<Step>> = OnceLock::new();
    STEP.get_or_init(|| {
        if !asked() {
            return None;
        }
        match Step::new(&crate::host::host()?.device, packs(), rings()) {
            Ok(step) => {
                tracing::warn!(
                    "meshvs: LARP_MESHVS_INDEXED=2, indexed draws of the title's own triangles; the card writes their \
                     sizes, together at most {ROOM} groups a step{}{}",
                    if step.look_up.is_some() { "; without empty slots (LARP_MESHVS_FEED_PACK=1)" } else { "" },
                    if step.turns.is_some() { "; steps one behind another (LARP_MESHVS_FEED_RING=1)" } else { "" }
                );
                Some(step)
            }
            Err(e) => {
                tracing::warn!(error = %e, "meshvs: the index data step was refused by the host, no vertex form is drawn");
                None
            }
        }
    })
    .as_ref()
}

/// Where a program's calls find what the step needs, by root parameter.
#[derive(Debug)]
pub(crate) struct Reads {
    pub(crate) layout: Layout,
    /// The program's hash.
    pub(crate) program: u64,
    /// The constant: its root parameter and dword; `None`: the title gives it none, it is 0.
    pub(crate) constant: Option<(u8, RootType, u32)>,
    /// Of the mesh's view, the offsets buffer and the constants: the table's root parameter
    /// and the entry in it.
    pub(crate) mesh: (u8, u32),
    pub(crate) offsets: Option<(u8, u32)>,
    pub(crate) constants: Option<(u8, u32)>,
    /// A bind of the program listed no word for what its look-up reads: not fed again.
    pub(crate) refused: AtomicBool,
}

impl Reads {
    /// Those of the mesh program of this hash, by its translation's user data; `None` if its
    /// look-up was not read, or the title's root signature has no table where it looks.
    pub(crate) fn of(hash: &str, host: &HostShader) -> Option<Reads> {
        let layout = layout(hash)?;
        let user = |index: u8| host.user_data.iter().find(|u| u.index == u32::from(index));
        let table = |index: u8| user(index).filter(|u| u.root == RootType::Table).map(|u| u.slot);
        let lists = |entry: Option<u32>| match entry {
            Some(entry) => table(LISTS_TABLE).map(|slot| Some((slot, entry))),
            None => Some(None),
        };
        Some(Reads {
            program: u64::from_str_radix(hash, 16).ok()?,
            constant: user(layout.constant).map(|u| (u.slot, u.root, u.dword)),
            mesh: (table(layout.mesh.0)?, layout.mesh.1),
            offsets: lists(layout.offsets)?,
            constants: lists(layout.constants)?,
            refused: AtomicBool::new(false),
            layout,
        })
    }
}

/// The groups a call has, in thousandths, as the last steps' counters say: the most lately, down
/// by and by.
static GROUPS_A_CALL: AtomicU32 = AtomicU32::new(8_000);

/// The groups `jobs` calls may ask for.
fn groups_of(jobs: u32) -> u32 {
    let groups = u64::from(jobs) * u64::from(GROUPS_A_CALL.load(Relaxed)) / 1_000;
    u32::try_from(groups).unwrap_or(u32::MAX)
}

fn learn(jobs: u32, groups: u32) {
    // (a few calls say little of what thousands have)
    if jobs >= 64 {
        let now = u32::try_from(u64::from(groups) * 1_100 / u64::from(jobs)).unwrap_or(u32::MAX);
        let was = GROUPS_A_CALL.load(Relaxed);
        GROUPS_A_CALL.store(now.max(was - was / 256), Relaxed);
    }
}

/// Steps read back, the groups the card counted in them, and calls it had no room for.
static COUNTED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// "meshvs: N steps fed ...; the card counted G groups, R calls without room", since the
/// start; `None` without [`asked`].
pub(crate) fn line() -> Option<String> {
    let [steps, groups, refused] = COUNTED.each_ref().map(|n| n.load(Relaxed));
    asked().then(|| format!("meshvs: {}; the card counted {groups} groups in {steps} steps, {refused} calls without room", jobs::line()))
}

/// What a call needs beside its mesh ([`Layout::needs`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Needs {
    /// The constant as the step takes it.
    pub(crate) constant: u32,
    pub(crate) offsets: bool,
    pub(crate) constants: bool,
}

impl Layout {
    /// Of a job that draws nothing.
    pub(crate) const NONE: Layout = Layout { constant: 0, mesh: (0, 0), offsets: None, constants: None, flags: 0 };

    /// What a call with this constant needs, or `None` if the program's look-up under it is
    /// not one that was read.
    pub(crate) fn needs(&self, c: u32) -> Option<Needs> {
        let has = |flag: u8| self.flags & flag != 0;
        let (listed, by_offset, copies) = (c & LISTED != 0, c & BY_OFFSET != 0, c >> 29 != 0);
        let follows = has(VIEWS) || has(OFFSETS);
        if copies && !(has(COPIES) && listed && by_offset) {
            return None;
        }
        if !follows {
            // (a program that draws its groups' own meshlets reads the offsets word for the
            // number of copies alone)
            return Some(Needs { constant: if copies { c } else { 0 }, offsets: copies, constants: false });
        }
        match (listed, by_offset) {
            (false, false) => Some(Needs { constant: 0, offsets: false, constants: false }),
            (true, false) if has(VIEWS) => Some(Needs { constant: c, offsets: false, constants: false }),
            (true, true) if has(OFFSETS) => Some(Needs { constant: c, offsets: true, constants: true }),
            _ => None,
        }
    }

    fn job_flags(&self) -> u32 {
        let follows = self.flags & (VIEWS | OFFSETS) != 0;
        u32::from(self.flags & INSTANCED) * 2 | u32::from(follows) * 4
    }
}

/// The group count of a call: the processor's, or a word of the title's record.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Count {
    Direct(u32),
    At {
        /// The host address of the buffer and the byte in it.
        buffer: u64,
        at: u32,
        /// The word's title address.
        title: u64,
    },
}

/// The view heap of a list's calls.
#[derive(Debug, Clone)]
pub(crate) struct HeapAt {
    /// The title's.
    pub(crate) title: usize,
    pub(crate) heap: ID3D12DescriptorHeap,
    pub(crate) start: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The host address of the table of its raw views' shifts.
    pub(crate) shifts: u64,
    pub(crate) null_slot: u32,
}

/// The step's programs and its memory on the card, one for all lists: a queue runs lists one
/// after another, and a step waits for what is before it.
pub(crate) struct Step {
    root: ID3D12RootSignature,
    gather: ID3D12PipelineState,
    /// The pass between the two that finds what each group draws, if calls are packed, and what it writes.
    look_up: Option<(ID3D12PipelineState, ID3D12Resource)>,
    fill: ID3D12PipelineState,
    fills: ID3D12CommandSignature,
    draws: ID3D12CommandSignature,
    /// The jobs, [`JOBS`] places in upload memory, and which blocks of them a list holds.
    jobs: ID3D12Resource,
    places: *mut [u32; 8],
    taken: Mutex<[u64; (JOBS / BLOCK / 64) as usize]>,
    state: ID3D12Resource,
    records: ID3D12Resource,
    owners: ID3D12Resource,
    corners: ID3D12Resource,
    view: D3D12_INDEX_BUFFER_VIEW,
    ring: Ring,
    turns: Option<Turns>,
}

/// The steps one behind another in the index data ([`rings`]).
struct Turns {
    /// What each step's counters begin at, in upload memory, by place.
    sets: ID3D12Resource,
    data: *mut [u32; 16],
    /// The steps so far, and the groups asked for since the index data last began at its front, as
    /// [`groups_of`] told them.
    so_far: Mutex<(u32, u32)>,
}

/// Where a step stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Turn {
    place: u32,
    /// The place of the step before.
    before: u32,
    /// Its index data begins at the front.
    fresh: bool,
}

impl Turns {
    fn new(device: &ID3D12Device) -> windows::core::Result<Turns> {
        let sets = buffer_in(device, D3D12_HEAP_TYPE_UPLOAD, u64::from(TURNS) * TURN_BYTES)?;
        let mut data = std::ptr::null_mut();
        // SAFETY: a live upload buffer, mapped for as long as it lives.
        unsafe { sets.Map(0, None, Some(&mut data))? };
        Ok(Turns { sets, data: data.cast(), so_far: Mutex::new((0, 0)) })
    }

    /// The turn of a step told to have `groups` groups; `alone`: it waits for everything whatever
    /// room there is.
    fn next(&self, groups: u32, alone: bool) -> Turn {
        let mut so_far = self.so_far.lock().unwrap_or_else(|e| e.into_inner());
        take_turn(&mut so_far, groups, alone)
    }
}

fn take_turn(so_far: &mut (u32, u32), groups: u32, alone: bool) -> Turn {
    let (steps, asked) = *so_far;
    let groups = groups.min(ROOM);
    let fresh = alone || steps == 0 || asked + groups > RING_ROOM - SPARE;
    *so_far = (steps.wrapping_add(1).max(1), if fresh { groups } else { asked + groups });
    Turn { place: steps % TURNS, before: steps.wrapping_sub(1) % TURNS, fresh }
}

/// The counters of the last steps, copied back: what a step asked for is known some frames
/// later.
struct Ring {
    buffer: ID3D12Resource,
    data: *const [u32; 8],
    /// The steps so far, and by place the step whose counters are copied there.
    steps: Mutex<(u32, Vec<u32>)>,
}

const RING: u32 = 1_024;

impl Ring {
    fn new(device: &ID3D12Device) -> windows::core::Result<Ring> {
        let buffer = buffer_in(device, D3D12_HEAP_TYPE_READBACK, u64::from(RING) * STATE_BYTES)?;
        let mut data = std::ptr::null_mut();
        // SAFETY: a live read-back buffer, mapped for as long as it lives.
        unsafe { buffer.Map(0, None, Some(&mut data))? };
        Ok(Ring { buffer, data: data.cast(), steps: Mutex::new((0, vec![0; RING as usize])) })
    }

    /// The place of the next step and the number it writes there. What the step before at the
    /// place counted is learned, if the card has run it.
    fn next(&self) -> (u32, u32) {
        let mut steps = self.steps.lock().unwrap_or_else(|e| e.into_inner());
        steps.0 = steps.0.wrapping_add(1).max(1);
        let number = steps.0;
        let place = number % RING;
        let last = std::mem::replace(&mut steps.1[place as usize], number);
        drop(steps);
        if last != 0 {
            // SAFETY: a place of the mapped buffer; plain numbers, checked by the step's own.
            let state = unsafe { self.data.add(place as usize).read_volatile() };
            if state[5] == last {
                let (groups, refused, jobs) = (state[0], state[4], state[6]);
                learn(jobs, groups);
                COUNTED[0].fetch_add(1, Relaxed);
                COUNTED[1].fetch_add(u64::from(groups), Relaxed);
                if refused != 0 && COUNTED[2].fetch_add(u64::from(refused), Relaxed) == 0 {
                    tracing::warn!(groups, jobs, refused, "meshvs: a step was asked for more groups than the index data has room for, calls were left out (said once)");
                }
            }
        }
        (place, number)
    }
}

// SAFETY: D3D12 objects are free-threaded; the view is plain numbers, the jobs' memory is
// written at places one list holds at a time.
unsafe impl Send for Step {}
// SAFETY: as above.
unsafe impl Sync for Step {}

/// The waits of a step, in order ([`Step::record`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// Everything before: the draws that read the memory of the step before, the title's
    /// writes of what this one reads.
    Before,
    /// The counters set, before the first pass.
    Set,
    /// The counters copied in, and the computes and copies before, before the first pass: in place
    /// of the two above for a step behind another ([`rings`]).
    Turn,
    /// The first pass, before the second and its dispatch's record.
    Gathered,
    /// The look-up of packed calls, before the pass that writes the index data.
    Found,
    /// The second pass, before the draws and the copy of the counters.
    Filled,
}

const SOURCE: &str = include_str!("feed.hlsl");

fn compile(entry: PCSTR, pack: bool) -> windows::core::Result<ID3DBlob> {
    /// `D3DCOMPILE_ENABLE_UNBOUNDED_DESCRIPTOR_TABLES | D3DCOMPILE_OPTIMIZATION_LEVEL3`.
    const FLAGS: u32 = 1 << 20 | 1 << 15;
    let (mut code, mut errors) = (None, None);
    let source = format!("#define SLOTS {}\n#define PACK {}\n{SOURCE}", slots(), u8::from(pack));
    // SAFETY: a live source and static names; the out pointers are ours.
    let done = unsafe {
        D3DCompile(source.as_ptr().cast(), source.len(), s!("feed.hlsl"), None, None, entry, s!("cs_5_1"), FLAGS, 0, &mut code, Some(&mut errors))
    };
    if let Err(e) = done {
        if let Some(errors) = errors {
            tracing::warn!("meshvs: the index step did not compile: {}", String::from_utf8_lossy(bytes(&errors)));
        }
        return Err(e);
    }
    code.ok_or_else(windows::core::Error::empty)
}

fn bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: a blob owns its bytes for as long as it lives.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

/// A buffer of the card's own memory that shaders write.
fn card_buffer(device: &ID3D12Device, size: u64) -> windows::core::Result<ID3D12Resource> {
    buffer_in(device, D3D12_HEAP_TYPE_DEFAULT, size)
}

fn buffer_in(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, size: u64) -> windows::core::Result<ID3D12Resource> {
    let card = kind == D3D12_HEAP_TYPE_DEFAULT;
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if card { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let state = match kind {
        D3D12_HEAP_TYPE_DEFAULT => D3D12_RESOURCE_STATE_COMMON,
        D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
        _ => D3D12_RESOURCE_STATE_COPY_DEST,
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation. (Zeroed by the host: a record no step has written draws nothing.)
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

fn signature(device: &ID3D12Device, stride: u32, arguments: &[D3D12_INDIRECT_ARGUMENT_DESC], root: Option<&ID3D12RootSignature>) -> windows::core::Result<ID3D12CommandSignature> {
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: arguments.len() as u32,
        pArgumentDescs: arguments.as_ptr(),
        NodeMask: 0,
    };
    let mut made: Option<ID3D12CommandSignature> = None;
    // SAFETY: the description points at live arguments.
    unsafe { device.CreateCommandSignature(&desc, root, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

// The root parameters.
const P_RUN: u32 = 0;
const P_STEP: u32 = 1;
const P_JOBS: u32 = 2;
const P_COUNTS: u32 = 3;
const P_SHIFTS: u32 = 4;
const P_HEAP: u32 = 5;
const P_STATE: u32 = 6;
const P_RECORDS: u32 = 7;
const P_OWNERS: u32 = 8;
const P_CORNERS: u32 = 9;
const P_FOUND: u32 = 10;
const P_BEFORE: u32 = 11;

impl Step {
    pub(crate) fn new(device: &ID3D12Device, pack: bool, ring: bool) -> windows::core::Result<Step> {
        use crate::host::{root_param_constants, root_param_descriptor};
        let range = |space: u32| D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: u32::MAX,
            BaseShaderRegister: 0,
            RegisterSpace: space,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let ranges = [range(1), range(2)];
        let table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: ranges.len() as u32, pDescriptorRanges: ranges.as_ptr() },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let (srv, uav) = (D3D12_ROOT_PARAMETER_TYPE_SRV, D3D12_ROOT_PARAMETER_TYPE_UAV);
        let root = crate::host::root_signature_from_params(
            device,
            &[
                root_param_constants(0, 2),
                root_param_constants(1, 5),
                root_param_descriptor(srv, 0),
                root_param_descriptor(srv, 1),
                root_param_descriptor(srv, 2),
                table,
                root_param_descriptor(uav, 0),
                root_param_descriptor(uav, 1),
                root_param_descriptor(uav, 2),
                root_param_descriptor(uav, 3),
                root_param_descriptor(uav, 4),
                root_param_descriptor(srv, 3),
            ],
        )?;
        let pipeline = |entry: PCSTR| -> windows::core::Result<ID3D12PipelineState> {
            let code = compile(entry, pack)?;
            let code = bytes(&code);
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // SAFETY: a borrowed copy of the pointer, not released by the description.
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            // SAFETY: the description's code and root signature live through the call.
            unsafe { device.CreateComputePipelineState(&desc) }
        };
        let (gather, fill) = (pipeline(s!("gather"))?, pipeline(s!("fill"))?);
        let look_up = if pack { Some((pipeline(s!("look_up"))?, card_buffer(device, u64::from(ROOM) * FOUND_BYTES)?)) } else { None };
        let of = |kind| D3D12_INDIRECT_ARGUMENT_DESC { Type: kind, ..Default::default() };
        let dispatch = of(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH);
        let fills = signature(device, 12, &[dispatch], None)?;
        let draws = signature(device, RECORD_BYTES as u32, &[of(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED)], None)?;
        let size = u64::from(if ring { RING_ROOM } else { ROOM }) * GROUP_BYTES * u64::from(slots()) / 128;
        let corners = card_buffer(device, size)?;
        let view = D3D12_INDEX_BUFFER_VIEW {
            // SAFETY: a plain query of a live buffer.
            BufferLocation: unsafe { corners.GetGPUVirtualAddress() },
            SizeInBytes: size as u32,
            Format: DXGI_FORMAT_R32_UINT,
        };
        let jobs = buffer_in(device, D3D12_HEAP_TYPE_UPLOAD, u64::from(JOBS) * JOB_BYTES)?;
        let mut places = std::ptr::null_mut();
        // SAFETY: a live upload buffer, mapped for as long as it lives.
        unsafe { jobs.Map(0, None, Some(&mut places))? };
        Ok(Step {
            gather,
            look_up,
            fill,
            fills,
            draws,
            jobs,
            places: places.cast(),
            taken: Mutex::new(Default::default()),
            // (behind the counters the look-up's dispatch)
            state: card_buffer(device, if ring { u64::from(TURNS) * TURN_BYTES } else { STATE_BYTES + 12 })?,
            records: card_buffer(device, u64::from(JOBS) * RECORD_BYTES)?,
            owners: card_buffer(device, u64::from(ROOM) * 4)?,
            corners,
            view,
            ring: Ring::new(device)?,
            turns: if ring { Some(Turns::new(device)?) } else { None },
            root,
        })
    }

    /// A block of [`BLOCK`] jobs for a list, by its number.
    pub(crate) fn take_block(&self) -> Option<u32> {
        let mut taken = self.taken.lock().unwrap_or_else(|e| e.into_inner());
        let (word, bits) = taken.iter_mut().enumerate().find(|(_, bits)| **bits != u64::MAX)?;
        let bit = bits.trailing_ones();
        *bits |= 1 << bit;
        Some(word as u32 * 64 + bit)
    }

    /// The blocks a list held: every submission of it has run.
    pub(crate) fn give_blocks(&self, blocks: &[u32]) {
        let mut taken = self.taken.lock().unwrap_or_else(|e| e.into_inner());
        for b in blocks {
            taken[(b / 64) as usize] &= !(1 << (b % 64));
        }
    }

    /// Writes job `job`, which the caller's list holds: the table words of the call's mesh, offsets
    /// buffer and constants, its constant, its program's look-up and its group count.
    pub(crate) fn write(&self, job: u32, words: [u32; 3], constant: u32, layout: &Layout, count: Count) {
        self.put(job, Step::record_of(words, constant, layout, count));
    }

    /// What [`Step::write`] writes.
    fn record_of(words: [u32; 3], constant: u32, layout: &Layout, count: Count) -> [u32; 8] {
        let (direct, value) = match count {
            Count::Direct(n) => (1, n.min(super::MOST_GROUPS)),
            Count::At { at, .. } => (0, at),
        };
        [words[0], words[1], words[2], constant, direct | layout.job_flags(), value, 0, 0]
    }

    /// Writes `record` ([`Step::record_of`]) at job `job`, which the caller's list holds.
    fn put(&self, job: u32, record: [u32; 8]) {
        assert!(job < JOBS);
        // SAFETY: a place in the mapped buffer, one list's until the card has run it.
        unsafe { self.places.add(job as usize).write_volatile(record) };
    }

    /// Records the step of the jobs in `spans`, `jobs` of them, with room for `room` groups. The
    /// list's view heap, compute root signature, its arguments and its pipeline are the step's
    /// afterwards. `wait` records each [`Wait`]. `alone`: with [`rings`] too the step waits for
    /// everything before it.
    ///
    /// # Safety
    /// `list` is recording; the heap, the shifts' table and the buffers of the counts live until
    /// it has run, and the spans' jobs are written by its submission.
    pub(crate) unsafe fn record(&self, list: &ID3D12GraphicsCommandList, heap: &HeapAt, heap_view: u32, room: u32, spans: &[Span], alone: bool, wait: &mut dyn FnMut(Wait)) -> windows::core::Result<()> {
        let list2: ID3D12GraphicsCommandList2 = list.cast()?;
        let (place, number) = self.ring.next();
        let turn = self.turns.as_ref().map(|t| (t, t.next(groups_of(spans.iter().map(|s| s.here).sum()), alone)));
        let (at, before, fresh) = turn.map_or((0, 0, true), |(_, t)| (u64::from(t.place) * TURN_BYTES, u64::from(t.before) * TURN_BYTES, t.fresh));
        // SAFETY: by the caller; the step's own buffers live as long as the step.
        unsafe {
            let state = self.state.GetGPUVirtualAddress() + at;
            let before = self.state.GetGPUVirtualAddress() + before;
            let jobs = self.jobs.GetGPUVirtualAddress();
            if let Some((turns, turn)) = turn {
                if fresh {
                    wait(Wait::Before);
                }
                // (the look-up's dispatch behind the counters, as below)
                turns.data.add(turn.place as usize).write_volatile([0, 0, 1, 1, 0, number, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0]);
                list.CopyBufferRegion(&self.state, at, &turns.sets, at, TURN_BYTES);
                wait(Wait::Turn);
            } else {
                wait(Wait::Before);
                let mut to = state;
                let set = [0u32, 0, 1, 1, 0, number, 0].map(|value| {
                    let one = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: to, Value: value };
                    to += 4;
                    one
                });
                list2.WriteBufferImmediate(set.len() as u32, set.as_ptr(), None);
                let mut to = state + STATE_BYTES;
                let set = [0u32, 1, 1].map(|value| {
                    let one = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: to, Value: value };
                    to += 4;
                    one
                });
                list2.WriteBufferImmediate(set.len() as u32, set.as_ptr(), None);
                wait(Wait::Set);
            }
            list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.gather);
            let whole = if turn.is_some() { RING_ROOM } else { ROOM };
            let step = [heap_view, heap.null_slot, room.min(ROOM), u32::from(fresh), whole];
            list.SetComputeRoot32BitConstants(P_STEP, 5, step.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(P_BEFORE, before);
            list.SetComputeRootShaderResourceView(P_JOBS, jobs);
            list.SetComputeRootShaderResourceView(P_SHIFTS, heap.shifts);
            list.SetComputeRootDescriptorTable(P_HEAP, heap.start);
            list.SetComputeRootUnorderedAccessView(P_STATE, state);
            list.SetComputeRootUnorderedAccessView(P_RECORDS, self.records.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(P_OWNERS, self.owners.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(P_CORNERS, self.corners.GetGPUVirtualAddress());
            let found = self.look_up.as_ref().map_or(state, |(_, found)| found.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(P_FOUND, found);
            for s in spans {
                list.SetComputeRoot32BitConstants(P_RUN, 2, [s.first, s.here].as_ptr().cast(), 0);
                // (never a null address: the pass reads a word there whatever the call)
                list.SetComputeRootShaderResourceView(P_COUNTS, if s.counts == 0 { jobs } else { s.counts });
                list.Dispatch(s.here.div_ceil(64), 1, 1);
            }
            wait(Wait::Gathered);
            list.SetComputeRootShaderResourceView(P_COUNTS, jobs);
            if let Some((look_up, _)) = &self.look_up {
                list.SetPipelineState(look_up);
                list.ExecuteIndirect(&self.fills, 1, &self.state, at + STATE_BYTES, None, 0);
                wait(Wait::Found);
            }
            list.SetPipelineState(&self.fill);
            list.ExecuteIndirect(&self.fills, 1, &self.state, at + 4, None, 0);
            wait(Wait::Filled);
            list.CopyBufferRegion(&self.ring.buffer, u64::from(place) * STATE_BYTES, &self.state, at, STATE_BYTES);
            peek::copy(list, self);
        }
        Ok(())
    }

    /// The index data on the list.
    ///
    /// # Safety
    /// `list` is recording.
    pub(crate) unsafe fn bind(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: by the caller; the view is of a buffer that lives as long as `self`.
        unsafe { list.IASetIndexBuffer(Some(&self.view)) };
    }

    /// The draw of job `job` of the list.
    ///
    /// # Safety
    /// `list` is recording, with a pipeline of an indexed form, the group stream and the index
    /// data set.
    pub(crate) unsafe fn draw(&self, list: &ID3D12GraphicsCommandList, job: u32) {
        debug_assert!(job < JOBS);
        // SAFETY: by the caller; the record lies in the buffer.
        unsafe { list.ExecuteIndirect(&self.draws, 1, &self.records, u64::from(job) * RECORD_BYTES, None, 0) };
    }
}

mod jobs;
pub(crate) mod peek;
pub(crate) use jobs::{Asked, Batch, OnList, Span, Why};

#[cfg(test)]
mod tests;
