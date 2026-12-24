//! The host GPU: one D3D12 device, two queues (`crate::queues`: the title's
//! graphics queue and the layer's own work on one, the title's compute
//! queues on the other), and a window to present on.
//!
//! Submissions are sent ahead and land on a thread of their own ([`late`]);
//! in the timing run every submission is waited for, so CPU and GPU never
//! overlap there.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

use crate::askwhy::{Ask, Who};
use crate::hostmem::Pool;

/// Resource states without the console's own bits (compression hints from
/// bit 25 up), which the host rejects.
pub(crate) fn pc_state(state: u32) -> u32 {
    state & 0x01ff_ffff
}

/// A console state as a host texture state: PC bits only, and none of the
/// buffer-only ones the console allows on textures (vertex, constant and
/// index buffer, stream out, indirect arguments, as in "generic read").
pub(crate) fn texture_state(state: u32) -> u32 {
    const BUFFER_ONLY: u32 = 0x1 | 0x2 | 0x100 | 0x200;
    pc_state(state) & !BUFFER_ONLY
}

/// The render target slots of a thread's own view heap ([`Host::rtv`]):
/// as many as a list binds at once.
const TARGET_SLOTS: u32 = D3D12_SIMULTANEOUS_RENDER_TARGET_COUNT;

/// A thread's own host target views ([`Host::rtv`], [`Host::dsv`]):
/// [`TARGET_SLOTS`] render target slots and one depth slot, in heaps made
/// at the thread's first view. A view lives only until the command that
/// names it is recorded (`OMSetRenderTargets` or a `Clear*View`: D3D12
/// copies the descriptors at that call), and only the thread that owns a
/// slot writes it, so no other thread's view can take its place between
/// the making and the recording. Every caller records before it makes
/// another view at the same slot: the targets of a draw take one slot each,
/// by their place; a clear and a layer pass make one view and record it at
/// once. The heaps are released when the thread ends; the host device,
/// static, outlives them.
struct TargetViews {
    rtvs: ID3D12DescriptorHeap,
    dsvs: ID3D12DescriptorHeap,
}

thread_local! {
    static TARGET_VIEWS: std::cell::OnceCell<TargetViews> = const { std::cell::OnceCell::new() };
}

pub(crate) struct Host {
    pub(crate) device: ID3D12Device,
    /// The host queues, by `crate::queues::GRAPHICS` and `COMPUTE`.
    queues: [ID3D12CommandQueue; 2],
    /// Each queue's fence, signalled behind what goes to it.
    fences: [ID3D12Fence; 2],
    /// The last value signalled on each queue's fence, behind the
    /// submission lock.
    submitted: Mutex<[u64; 2]>,
    /// The same values once their signals are on the queues, for threads
    /// that do not hold the submission lock (the relay's fetch).
    signalled: [std::sync::atomic::AtomicU64; 2],
    /// Per queue, the value of the other queue's fence it was told to wait
    /// for last ([`Host::order`]); held while a wait is put on a queue, so
    /// that what any thread sends after it is behind it.
    waited: Mutex<[u64; 2]>,
    /// Per host queue, the other queue's fence value the title's waits put
    /// its work behind, the highest so far ([`Host::title_ordered`]).
    ordered: [std::sync::atomic::AtomicU64; 2],
    /// A send of the layer's went to the graphics queue in the submission
    /// being prepared ([`Host::graphics_send`], [`Host::sends_signal`]).
    sends_made: std::sync::atomic::AtomicBool,
    /// The graphics queue's fence value signalled behind the layer's last
    /// sends ([`Host::sends_signal`]).
    sends_at: std::sync::atomic::AtomicU64,
    /// The copy queue: copies from upload memory into buffers in the
    /// card's memory, run beside the host queues ([`Host::copy_send`]); its
    /// fence, signalled behind each send.
    copy_queue: ID3D12CommandQueue,
    copy_fence: ID3D12Fence,
    /// The last value signalled on `copy_fence` (sent under the submission
    /// lock).
    copy_sent: std::sync::atomic::AtomicU64,
    /// Per host queue, the value of `copy_fence` it was told to wait for
    /// last, or found reached ([`Host::behind_copies`]).
    copy_waited: Mutex<[u64; 2]>,
    /// Signalled on the graphics queue behind each send that maps chunks
    /// of the pieces' buffers ([`Host::geometry_tiles_sent`]): the last
    /// value signalled, and the value the copy queue was told to wait for
    /// last ([`Host::copies_behind_tiles`]). Both under the submission lock.
    tiles_fence: ID3D12Fence,
    tiles_sent: std::sync::atomic::AtomicU64,
    tiles_waited: std::sync::atomic::AtomicU64,
    /// Waited on under the submission lock, for `fences[GRAPHICS]`.
    event: HANDLE,
    /// The size of a render target descriptor, for the slots of the
    /// threads' own view heaps ([`TargetViews`]; the depth heap has one).
    rtv_size: u32,
    /// With `LARP_D3D12_DEBUG` set: the debug layer's messages.
    messages: Option<ID3D12InfoQueue>,
    presenter: Mutex<Option<Presenter>>,
    /// The adapter the device is on, for its memory budget
    /// ([`Host::video_memory`]); `None` if the system does not name it.
    adapter: Option<IDXGIAdapter3>,
}

// SAFETY: D3D12 devices, queues, fences and descriptor heaps are
// free-threaded; the event handle is only waited on under `submitted`.
unsafe impl Send for Host {}
// SAFETY: as above.
unsafe impl Sync for Host {}

/// Host objects the title let go of while a submission may still use them
/// (a texture its descriptors name, a descriptor slot's old resource), by
/// the submission count they wait for. The title's descriptor writes and
/// releases reach the host at once, from its own threads, while the host
/// runs a submission: freeing there is a GPU page fault on the freed
/// texture (a device hang).
static RETIRED: Mutex<Vec<(u64, Retired)>> = Mutex::new(Vec::new());
/// Submissions started and finished (waited for).
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Host submissions started so far, and the number up to which they have
/// finished: what is noted at the first is read by no list the card may
/// still run once the second has reached it.
pub(crate) fn submissions() -> (u64, u64) {
    (STARTED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire))
}

/// A list of ours sent ahead of a submission, open, and the lease of the
/// allocator it records from (`crate::allocators`).
type Small = (crate::allocators::Lease, ID3D12GraphicsCommandList);

/// The graphics queue's lists of the layer's sends ([`Host::small_list`]:
/// readback objects' bytes up to their copies, [`Host::small_send`]; the
/// texture events' uploads; title lists' waits
/// recorded anew), each with the submission it went in, the lease of the
/// allocator it was recorded from and the copies it names, held until that
/// submission has finished ([`FINISHED`]); then the lease goes back and the
/// list is used again.
type SmallList = (
    u64,
    Option<crate::allocators::Lease>,
    ID3D12GraphicsCommandList,
    Vec<std::sync::Arc<crate::shadow::Shadow>>,
);
static SMALL_LISTS: Mutex<Vec<SmallList>> = Mutex::new(Vec::new());

/// The copy queue's lists ([`Host::copy_send`]), each with the submission
/// it went ahead of and the lease of the allocator it was recorded from:
/// given back, and the list used again, once that submission has finished
/// ([`FINISHED`]), which its queue ran behind the list's copies.
type CopyList = (u64, Option<crate::allocators::Lease>, ID3D12GraphicsCommandList);
static COPY_LISTS: Mutex<Vec<CopyList>> = Mutex::new(Vec::new());

/// Keeps `small`, closed and sent ahead of submission `number`, with the
/// copies it names ([`SMALL_LISTS`]).
fn keep_small(number: u64, (lease, list): Small, held: Vec<std::sync::Arc<crate::shadow::Shadow>>) {
    lease.closed();
    SMALL_LISTS.lock().unwrap_or_else(|e| e.into_inner()).push((number, Some(lease), list, held));
}

/// `LARP_ASYNC_TEX_RECORD=1` (port of larp-xmem 31196e6 and af4b8f2, off by
/// default): a thread of its own (`larp-tex-record`) records the texture
/// events' uploads whose bytes the texture threads have read
/// (`crate::texevents::take_ready_uploads`) into closed lists between
/// submissions, at most one a half millisecond, so that the submission
/// thread's drain ([`Host::texture_send`]) only sends them and records what
/// is left. Said once when on.
fn async_tex_record() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_ASYNC_TEX_RECORD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "LARP_ASYNC_TEX_RECORD=1: the texture events' uploads are recorded ahead of the submissions on a thread of \
                 their own (larp-xmem af4b8f2)"
            );
        }
        on
    })
}

/// A list of texture uploads the recorder made ahead (`LARP_ASYNC_TEX_RECORD`).
struct ReadyDrainBatch {
    lease: crate::allocators::Lease,
    list: ID3D12GraphicsCommandList,
    cmd: ID3D12CommandList,
    textures: Vec<std::sync::Arc<crate::texevents::Hosted>>,
    buffers: Vec<ID3D12Resource>,
    uploads: u64,
}
// SAFETY: D3D12 lists and resources are free-threaded; a batch's list is
// closed before it leaves the recorder.
unsafe impl Send for ReadyDrainBatch {}

/// The lists the recorder made ahead, and the textures they hold (moved to
/// the shader-read state once those run, though not sent yet). The recorder
/// holds it over each of its lists, the submission thread from taking them
/// to its own drain's [`crate::texevents::Hosted::set_sent`], so that each
/// sees the textures' states as the other left them.
struct TexRecorded {
    ready: std::collections::VecDeque<ReadyDrainBatch>,
    in_flight: std::collections::BTreeSet<usize>,
}
static TEX_RECORDED: Mutex<TexRecorded> =
    Mutex::new(TexRecorded { ready: std::collections::VecDeque::new(), in_flight: std::collections::BTreeSet::new() });

/// Since the last line (`LARP_ASYNC_TEX_RECORD`): lists recorded ahead and
/// sent, their uploads, the recorder's microseconds, and the submission
/// thread's microseconds waiting for it.
static ASYNC_TEX: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn ensure_tex_recorder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("larp-tex-record".into()).spawn(tex_record_worker) {
            tracing::warn!("texture events: no recorder thread ({e}); the drains record every upload");
        }
    });
}

fn tex_record_worker() {
    crate::host::frame_thread();
    loop {
        crate::texevents::wait_for_ready_uploads();
        // Those the other texture threads finish meanwhile go in the same
        // list.
        std::thread::sleep(std::time::Duration::from_micros(500));
        let Some(host) = host() else { continue };
        let mut q = TEX_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        let began = std::time::Instant::now();
        let uploads = crate::texevents::take_ready_uploads();
        if uploads.is_empty() {
            continue;
        }
        let Some((lease, list)) = host.small_list() else {
            fail(format_args!("no host list for the texture events' uploads recorded ahead"));
        };
        let read = crate::texevents::shader_read();
        let mut seen = std::collections::BTreeSet::new();
        let textures: Vec<(std::sync::Arc<crate::texevents::Hosted>, ID3D12Resource)> = uploads
            .iter()
            .map(|u| &u.hosted)
            .filter(|h| seen.insert(std::sync::Arc::as_ptr(h) as usize))
            .filter_map(|h| Some((h.clone(), h.texture(crate::texevents::Maker::Thread)?)))
            .collect();
        // In the shader-read state: those drained, and those of lists made
        // ahead that run before this one.
        let to_copy: Vec<D3D12_RESOURCE_BARRIER> = textures
            .iter()
            .filter(|(h, _)| h.ready() || q.in_flight.contains(&(std::sync::Arc::as_ptr(h) as usize)))
            .map(|(_, texture)| transition(texture, read, D3D12_RESOURCE_STATE_COPY_DEST))
            .collect();
        let to_read: Vec<D3D12_RESOURCE_BARRIER> =
            textures.iter().map(|(_, texture)| transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, read)).collect();
        // SAFETY: the list's last submission finished; live textures and
        // upload buffers (held by the batch until its submission has
        // finished), footprints inside them.
        let closed = unsafe {
            (|| -> windows::core::Result<ID3D12CommandList> {
                if !to_copy.is_empty() {
                    list.ResourceBarrier(&to_copy);
                }
                for upload in &uploads {
                    let Some((buffer, copies)) = upload.copies() else { continue };
                    let Some(texture) = upload.hosted.made() else { continue };
                    for (subresource, footprint) in copies {
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&texture),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                        };
                        let from = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(buffer),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                        };
                        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                        crate::linkbytes::add_footprint(crate::linkbytes::Kind::StreamedTextures, &footprint);
                    }
                }
                if !to_read.is_empty() {
                    list.ResourceBarrier(&to_read);
                }
                list.Close()?;
                list.cast()
            })()
        };
        let cmd = match closed {
            Ok(cmd) => cmd,
            Err(e) => fail(format_args!("the texture events' uploads recorded ahead could not be closed ({e})")),
        };
        let n = uploads.len() as u64;
        let textures: Vec<_> = textures.into_iter().map(|(h, _)| h).collect();
        for h in &textures {
            q.in_flight.insert(std::sync::Arc::as_ptr(h) as usize);
        }
        let buffers = uploads.into_iter().filter_map(|u| u.buffer()).collect();
        q.ready.push_back(ReadyDrainBatch { lease, list, cmd, textures, buffers, uploads: n });
        drop(q);
        ASYNC_TEX[2].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// Keeps `copy`, closed and sent ahead of submission `number` on the copy
/// queue ([`COPY_LISTS`]).
fn keep_copy(number: u64, (lease, list): Small) {
    lease.closed();
    COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner()).push((number, Some(lease), list));
}

/// `LARP_OPT_COPY_BATCH=1` (off by default; port of tequila 0.5.1's, from
/// larp-more-better v0.6.3, GPL-3.0-or-later; on in both): the copy queue's
/// uploads of a submission (the pieces', the small owned copies', the fed
/// heap's and any other [`Host::copy_send`]) go into one open list, the runs
/// that may overlap behind a global copy-to-copy barrier instead of each in a
/// list of its own, and the list goes out in one `ExecuteCommandLists` where
/// the copy queue's fence is next signalled ([`Host::signal_copies`]): the
/// gaps between the copy queue's lists, and the calls, are one instead of one
/// per run. Our host has enhanced barriers on every queue (checked at its
/// making); `LARP_COPY_ENHANCED_BARRIER=0` keeps the switch off (tequila: AMD's
/// copy queues hung on them in larp-more-better; there they are off unless
/// `=1`).
fn copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::vodka_opt_in(&ON, "LARP_OPT_COPY_BATCH", "one copy queue list per signal, runs behind barriers")
        && copy_queue_barriers()
}

/// Whether the copy queue takes enhanced global barriers between runs
/// (`LARP_COPY_ENHANCED_BARRIER`: `1` / `0` force; unset, every host but AMD's).
fn copy_queue_barriers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = copy_barriers_for(
            larp_shader::emit::host_is_amd(),
            std::env::var("LARP_COPY_ENHANCED_BARRIER").ok().as_deref(),
        );
        tracing::info!(on, "copy queue: runs of one batch behind a barrier in one list (LARP_COPY_ENHANCED_BARRIER)");
        on
    })
}

fn copy_barriers_for(amd: bool, value: Option<&str>) -> bool {
    match value.map(str::trim) {
        Some(v) if ["1", "on", "true", "yes"].iter().any(|w| v.eq_ignore_ascii_case(w)) => true,
        Some(v) if ["0", "off", "false", "no"].iter().any(|w| v.eq_ignore_ascii_case(w)) => false,
        _ => !amd,
    }
}

/// The copy queue's open list ([`copy_batch`]): the list, as
/// `ID3D12GraphicsCommandList7` for its barriers, and the latest submission
/// whose copies it holds.
struct OpenCopies {
    small: Small,
    list7: ID3D12GraphicsCommandList7,
    number: u64,
}

// SAFETY: COM interfaces used by one thread at a time, under [`OPEN_COPIES`].
unsafe impl Send for OpenCopies {}

static OPEN_COPIES: std::sync::Mutex<Option<OpenCopies>> = std::sync::Mutex::new(None);

/// Since the start ([`copy_batch`]): batched lists sent, and barriers put
/// between runs in them.
pub(crate) static COPY_BATCH_COUNTS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The barrier between two runs of one batched copy list ([`copy_batch`]):
/// every copy before it has written before any copy after it writes.
const COPY_PHASE_BARRIER: D3D12_GLOBAL_BARRIER = D3D12_GLOBAL_BARRIER {
    SyncBefore: D3D12_BARRIER_SYNC_COPY,
    SyncAfter: D3D12_BARRIER_SYNC_COPY,
    AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
    AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
};

fn copy_phase_barrier_group(global: &D3D12_GLOBAL_BARRIER) -> D3D12_BARRIER_GROUP {
    D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: global },
    }
}

/// Copies were sent to the copy queue ([`Host::copy_send`]) that its fence
/// is not yet signalled behind: signalled where the next host submission's
/// queue goes behind them ([`Host::behind_copies`]).
static COPIES_UNSIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Since the last frame line: host submissions whose queue was to go behind
/// copies of the copy queue it was not behind yet ([`Host::behind_copies`]),
/// and of them those for which the copy queue had not reached them (a wait
/// was put on the queue).
static COPY_WAITS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Since the last frame line: per [`CopyClass`], the copies the copy queue
/// was sent and their bytes; then its lists (each an `ExecuteCommandLists`
/// call of its own) and its fence signals.
static COPY_COUNTS: [std::sync::atomic::AtomicU64; 2 * COPY_CLASSES + 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2 * COPY_CLASSES + 2];
const COPY_LIST_COUNT: usize = 2 * COPY_CLASSES;
const COPY_SIGNAL_COUNT: usize = 2 * COPY_CLASSES + 1;

/// Since the last frame line: the fed graphics heap's ranges written by the
/// CPU straight into its card buffer, mapped in the card's memory
/// (`LARP_FEED_DIRECT=1`, `crate::heapfeed`), in place of copies on the
/// copy queue, and their bytes.
static DIRECT_WRITES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The fed graphics heap wrote `bytes` straight into its card buffer
/// ([`DIRECT_WRITES`], said in [`copy_line`]).
pub(crate) fn fed_written_direct(bytes: u64) {
    DIRECT_WRITES[0].fetch_add(1, Ordering::Relaxed);
    DIRECT_WRITES[1].fetch_add(bytes, Ordering::Relaxed);
    crate::linkbytes::add(crate::linkbytes::Kind::FedDirect, bytes);
}

/// As [`fed_written_direct`], for `writes` of them of `bytes` in all that
/// the announcing threads counted for themselves first
/// (`LARP_FEED_SNAPSHOT=1`, `crate::heapfeed`): added at the frame line, so
/// [`copy_line`] may say them one line late.
pub(crate) fn fed_written_direct_sum(writes: u64, bytes: u64) {
    DIRECT_WRITES[0].fetch_add(writes, Ordering::Relaxed);
    DIRECT_WRITES[1].fetch_add(bytes, Ordering::Relaxed);
    crate::linkbytes::add(crate::linkbytes::Kind::FedDirect, bytes);
}

/// The link's count (`crate::linkbytes`) of a copy of class `class` on the
/// copy queue: upload memory to the card.
fn link_copy(class: CopyClass, bytes: u64) {
    use crate::linkbytes::Kind;
    let kind = match class {
        CopyClass::Heap => Kind::CopyHeap,
        CopyClass::Object => Kind::CopyObject,
        CopyClass::Taken => Kind::CopyTaken,
        CopyClass::Pieces => Kind::CopyPieces,
        CopyClass::Directory => Kind::CopyDirectory,
    };
    crate::linkbytes::add(kind, bytes);
}

/// `LARP_NO_GPU_UPLOAD=1` (a test switch, off by default): the host is
/// taken to have no heaps in the card's memory that the CPU maps (no GPU
/// upload heaps, as on a PC without Resizable BAR), so every path takes its
/// fallback (the fed heap through the copy queue, copies of windows in the
/// PC's memory, the staged directory, scratch in upload memory).
fn no_gpu_upload() -> bool {
    std::env::var("LARP_NO_GPU_UPLOAD").is_ok_and(|v| v.trim() == "1")
}

/// What a copy on the copy queue carries (for the counts only).
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum CopyClass {
    /// The fed graphics heap (`crate::heapfeed`).
    Heap = 0,
    /// A buffer object's bytes (`crate::bufobj`, `crate::shadow::owned_sends`).
    Object = 1,
    /// A taken buffer's bytes (`crate::wcheap`, `crate::shadow::owned_sends`).
    Taken = 2,
    /// Pieces' bytes (`crate::pieces`, [`Host::pieces_send`]).
    Pieces = 3,
    /// Staged address-directory updates (`crate::memory`, non-ReBAR fallback).
    Directory = 4,
}

/// How many [`CopyClass`]es there are.
const COPY_CLASSES: usize = 5;

/// A copy the copy queue makes ([`Host::copy_send`]): `len` bytes from
/// `offset` of upload buffer `from` to offset `at` of buffer `to` in the
/// card's memory.
pub(crate) struct CopyUp {
    pub(crate) class: CopyClass,
    pub(crate) to: ID3D12Resource,
    pub(crate) from: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

/// Disjoint ranges `[from, to)` of one buffer by their start, those that
/// touch joined.
#[derive(Default)]
struct Spans(std::collections::BTreeMap<u64, u64>);

// The fast planner's combined checks and insertions. Port of larpcity larp
// ee001067 (#2214), GPL-3.0.
impl Spans {
    /// Adds `[from, to)` only if no range already covers all of it (true:
    /// added). Reuses the predecessor the coverage check found: a range
    /// touching on the left usually grows in place.
    fn add_if_uncovered(&mut self, from: u64, mut to: u64, scratch: &mut Vec<u64>) -> bool {
        use std::ops::Bound::{Excluded, Included};

        let mut extended = None;
        if let Some((&left, end)) = self.0.range_mut(..=from).next_back() {
            if *end >= to {
                return false;
            }
            if *end >= from {
                *end = to;
                extended = Some(left);
            }
        }
        // The predecessor already accounts for a key at `from`. Ranges never
        // touch, so absorbing a successor cannot reach another.
        scratch.clear();
        scratch.extend(self.0.range((Excluded(from), Included(to))).map(|(&a, _)| a));
        if extended.is_some() && scratch.is_empty() {
            return true;
        }
        for &a in scratch.iter() {
            if let Some(b) = self.0.remove(&a) {
                to = to.max(b);
            }
        }
        self.0.insert(extended.unwrap_or(from), to);
        true
    }

    /// Adds `[from, to)` unless a range shares a byte with it (false, the
    /// ranges unchanged: a conflicting write starts a new run). Only the two
    /// immediate neighbours can touch it.
    fn try_add_disjoint(&mut self, from: u64, mut to: u64) -> bool {
        let start = match self.0.range(..to).next_back() {
            Some((_, &end)) if end > from => return false,
            Some((&left, &end)) if end == from => left,
            _ => from,
        };
        if let Some(right) = self.0.remove(&to) {
            to = right;
        }
        self.0.insert(start, to);
        true
    }
}

impl Spans {
    /// Whether one range holds all of `[from, to)`.
    fn covers(&self, from: u64, to: u64) -> bool {
        self.0.range(..=from).next_back().is_some_and(|(_, &end)| end >= to)
    }

    /// Whether a range shares a byte with `[from, to)`.
    fn meets(&self, from: u64, to: u64) -> bool {
        self.0.range(..to).next_back().is_some_and(|(_, &end)| end > from)
    }

    fn add(&mut self, mut from: u64, mut to: u64) {
        if let Some((&a, &b)) = self.0.range(..=from).next_back()
            && b >= from
        {
            from = a;
            to = to.max(b);
        }
        let inside: Vec<u64> = self.0.range(from..=to).map(|(&a, _)| a).collect();
        for a in inside {
            if let Some(b) = self.0.remove(&a) {
                to = to.max(b);
            }
        }
        self.0.insert(from, to);
    }
}

/// `LARP_COPY_PLAN_FAST` (on; `=0` off): the copy queue's runs
/// ([`copy_runs`]) are planned by sorting the copies by destination and
/// offset and looking only at the copies that meet others
/// ([`copy_runs_core`], upstream 7d96eac), not by the interval maps over
/// every copy ([`copy_runs_ref`]). The runs are the same (the test
/// `copy_runs_matches_reference_fuzz`); upstream measured 3.0-4.1 ms a
/// frame for the planning before, 0.05-0.5 ms after.
fn copy_plan_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_COPY_PLAN_FAST").is_ok_and(|v| v.trim() == "0");
        tracing::info!(on, "copy queue: runs planned by sort and cluster (LARP_COPY_PLAN_FAST=0: by interval maps over every copy)");
        on
    })
}

/// The copies `copies`, in the order they were taken, as the copy queue's
/// runs: indices into `copies`, in order. The same bytes are the same
/// offsets of the same buffer (the destinations are buffers of their own:
/// no two alias). A copy all of whose bytes later copies write is left out
/// (those hold later bytes); a copy that writes a byte an earlier copy of
/// the run writes begins the next run, which the queue runs after it.
fn copy_runs(copies: &[CopyUp]) -> Vec<Vec<usize>> {
    if copy_plan_fast() {
        copy_runs_core(copies.len(), |i| {
            let c = &copies[i];
            (c.to.as_raw() as usize, c.at, c.len)
        })
    } else {
        let places: Vec<(usize, u64, u64)> = copies.iter().map(|c| (c.to.as_raw() as usize, c.at, c.len)).collect();
        copy_runs_ref(&places)
    }
}

/// A run's spans of one destination, and the generation of the run they
/// belong to ([`copy_runs_core`]): spans of an older generation count as
/// none, so a new run need not empty every destination's map.
#[derive(Default)]
struct GenSpans {
    gen_id: u32,
    spans: Spans,
}

/// Whether each destination of `items` (destination, start, end, index;
/// in input order) is written in ascending, disjoint, non-empty spans,
/// with at most eight destinations, interleaved or not (upstream #1066,
/// adapted there from CNF-Larp 72dadfb): then no copy covers or meets
/// another, and all go in one run, in order. An empty or saturated span,
/// a ninth destination or a span below its destination's last end leave
/// the batch to the planner.
fn ordered_copies(items: &[(usize, u64, u64, u32)]) -> bool {
    let mut ends = [(0usize, 0u64); 8];
    let mut used = 0;
    for &(id, at, end, _) in items {
        if end <= at || end == u64::MAX {
            return false;
        }
        if let Some((_, last)) = ends[..used].iter_mut().find(|(key, _)| *key == id) {
            if at < *last {
                return false;
            }
            *last = end;
        } else {
            if used == ends.len() {
                return false;
            }
            ends[used] = (id, end);
            used += 1;
        }
    }
    true
}

/// [`copy_runs`] by sort and cluster (upstream 7d96eac): `get(i)` is copy
/// `i`'s destination, offset and bytes. The copies sorted by destination
/// and offset fall into clusters of copies that share bytes; a copy alone
/// in its cluster is neither covered by a later one nor meets one, and a
/// cluster of one survivor neither. Only the copies of clusters with two
/// survivors or more are put through the interval maps, in input order.
/// The same runs as [`copy_runs_ref`]; the scratch is the calling thread's
/// (the submitting thread's), kept from one submission to the next.
fn copy_runs_core(n: usize, get: impl Fn(usize) -> (usize, u64, u64)) -> Vec<Vec<usize>> {
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![vec![0]];
    }
    thread_local! {
        static COPY_RUNS_SCRATCH: std::cell::RefCell<(
            Vec<(usize, u64, u64, u32)>,
            Vec<u8>,
            Spans,
            FastMap<usize, GenSpans>,
            Vec<u64>,
            u32,
        )> = std::cell::RefCell::new((
            Vec::new(),
            Vec::new(),
            Spans::default(),
            FastMap::default(),
            Vec::new(),
            0,
        ));
    }
    COPY_RUNS_SCRATCH.with(|cell| {
        let (items, state, cluster_spans, run_map, scratch, gen_ctr) = &mut *cell.borrow_mut();
        items.clear();
        if items.capacity() < n {
            items.reserve(n - items.capacity());
        }
        let mut any_zero = false;
        for i in 0..n {
            let (to, at, len) = get(i);
            if len == 0 {
                any_zero = true;
            }
            items.push((to, at, at.saturating_add(len), i as u32));
        }
        // Upstream #1066: a batch already in order needs no sort.
        if n >= 16 && ordered_copies(items) {
            return vec![(0..n).collect()];
        }
        // Sort by (buffer, start offset) so overlapping intervals on the same
        // buffer are contiguous connected components.
        items.sort_unstable_by_key(|&(to, at, _, _)| (to, at));

        // 0 = dropped (covered by later copies), 1 = kept & disjoint, 2 = kept & clustered.
        state.clear();
        state.resize(n, 1);
        let mut any_clustered = false;
        let mut kept_count = n;

        let mut start = 0usize;
        while start < n {
            let to = items[start].0;
            let mut max_end = items[start].2;
            let mut end = start + 1;
            while end < n && items[end].0 == to {
                let cur_at = items[end].1;
                if cur_at < max_end || (any_zero && cur_at <= max_end) {
                    if items[end].2 > max_end {
                        max_end = items[end].2;
                    }
                    end += 1;
                } else {
                    break;
                }
            }
            let clen = end - start;
            if clen == 1 {
                // Singleton: cannot be covered by or conflict with any other copy.
            } else if clen == 2 && !any_zero {
                let mut a = items[start];
                let mut b = items[start + 1];
                if a.3 > b.3 {
                    std::mem::swap(&mut a, &mut b);
                }
                // `a` is earlier than `b`.
                if b.1 <= a.1 && b.2 >= a.2 {
                    state[a.3 as usize] = 0;
                    kept_count -= 1;
                    // `b` is now alone in this component; stays `1` (disjoint).
                } else {
                    state[a.3 as usize] = 2;
                    state[b.3 as usize] = 2;
                    any_clustered = true;
                }
            } else if !any_zero
                && items[start].1 == items[end - 1].1
                && max_end != u64::MAX
                && items[start..end].iter().all(|item| item.2 == max_end)
            {
                // Upstream cab474d (#1070): sorted starts agree at both
                // ends, and every write ends at max_end. Only the last
                // input write survives. The sort is unstable, so take the
                // greatest original index explicitly.
                let mut last = 0;
                for &(_, _, _, idx) in &items[start..end] {
                    state[idx as usize] = 0;
                    last = last.max(idx as usize);
                }
                state[last] = 1;
                kept_count -= clen - 1;
            } else {
                let cluster = &mut items[start..end];
                cluster.sort_unstable_by(|a, b| b.3.cmp(&a.3));
                cluster_spans.0.clear();
                let mut survivors = 0usize;
                let mut last_survivor = 0usize;
                for &(_, at, end_at, idx) in cluster.iter() {
                    if cluster_spans.add_if_uncovered(at, end_at, scratch) {
                        survivors += 1;
                        last_survivor = idx as usize;
                    } else {
                        state[idx as usize] = 0;
                        kept_count -= 1;
                    }
                }
                if survivors >= 2 {
                    for &(_, _, _, idx) in cluster.iter() {
                        if state[idx as usize] != 0 {
                            state[idx as usize] = 2;
                        }
                    }
                    any_clustered = true;
                } else if survivors == 1 {
                    // Only one copy survived in this component: disjoint in pass 2.
                    state[last_survivor] = 1;
                }
            }
            start = end;
        }

        if kept_count == 0 {
            return Vec::new();
        }
        if !any_clustered {
            let mut only = Vec::with_capacity(kept_count);
            for (i, &st) in state.iter().enumerate() {
                if st != 0 {
                    only.push(i);
                }
            }
            return vec![only];
        }

        // General pass 2: only clustered copies (`state == 2`) touch `run_map`.
        // Generation tagging avoids freeing `BTreeMap`s on every run split.
        *gen_ctr = gen_ctr.wrapping_add(1);
        if *gen_ctr == 0 {
            run_map.clear();
            *gen_ctr = 1;
        }
        // At least one copy survived pass 1 (`any_clustered`).
        let mut runs: Vec<Vec<usize>> = vec![Vec::new()];
        for i in 0..n {
            let st = state[i];
            if st == 0 {
                continue;
            }
            if st == 2 {
                let (to, at, len) = get(i);
                let end_at = at.saturating_add(len);
                let entry = run_map.entry(to).or_default();
                if entry.gen_id != *gen_ctr {
                    entry.spans.0.clear();
                    entry.gen_id = *gen_ctr;
                }
                if !entry.spans.try_add_disjoint(at, end_at) {
                    runs.push(Vec::new());
                    *gen_ctr = gen_ctr.wrapping_add(1);
                    if *gen_ctr == 0 {
                        run_map.clear();
                        *gen_ctr = 1;
                    }
                    let first = run_map.entry(to).or_default();
                    first.gen_id = *gen_ctr;
                    first.spans.0.clear();
                    first.spans.0.insert(at, end_at);
                }
            }
            if let Some(last) = runs.last_mut() {
                last.push(i);
            }
        }
        if run_map.capacity().saturating_mul(std::mem::size_of::<(usize, GenSpans)>()) > KEEP_BYTES {
            run_map.clear();
            run_map.shrink_to_fit();
        }
        runs
    })
}

/// [`copy_runs`] as it was before upstream 7d96eac, by interval maps over
/// every copy: `copies` are (the buffer each writes, as its interface
/// pointer; the offset there; bytes). Kept unchanged as the reference
/// [`copy_runs_core`] is tested against, and for `LARP_COPY_PLAN_FAST=0`.
fn copy_runs_ref(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
    let mut later: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
    let mut kept = vec![false; copies.len()];
    for (i, &(to, at, len)) in copies.iter().enumerate().rev() {
        let later = later.entry(to).or_default();
        if !later.covers(at, at + len) {
            kept[i] = true;
            later.add(at, at + len);
        }
    }
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut run: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
    for (i, &(to, at, len)) in copies.iter().enumerate().filter(|(i, _)| kept[*i]) {
        if runs.is_empty() || run.get(&to).is_some_and(|s| s.meets(at, at + len)) {
            runs.push(Vec::new());
            run.clear();
        }
        run.entry(to).or_default().add(at, at + len);
        if let Some(last) = runs.last_mut() {
            last.push(i);
        }
    }
    runs
}

/// The layer's helper lists for the graphics queue gathered over a stretch of
/// a submission's sends (`Host::texture_send` and the readback objects'
/// bytes, `LARP_COALESCE_SENDS`), in the order they were made, and the
/// loaded mip handles whose uploads are among them, told sent once the
/// lists are on the queue ([`Host::helpers_send`]). Generic for the tests.
struct HelperBatch<T> {
    lists: Vec<T>,
    mips_sent: Vec<u64>,
}

impl<T: Clone> HelperBatch<T> {
    fn new() -> Self {
        HelperBatch { lists: Vec::new(), mips_sent: Vec::new() }
    }
}

/// Into the stretch being gathered, if one is (`gathered`): `lists`, after
/// those gathered so far. False if none is, and the caller sends them now.
fn batch_into<T: Clone>(gathered: &mut Option<HelperBatch<T>>, lists: &[T]) -> bool {
    match gathered {
        Some(g) => {
            g.lists.extend_from_slice(lists);
            true
        }
        None => false,
    }
}

thread_local! {
    /// The submitting thread's gathered helper lists ([`HelperBatch`]); None
    /// outside a stretch that gathers them.
    static HELPER_SENDS: std::cell::RefCell<Option<HelperBatch<Option<ID3D12CommandList>>>> =
        const { std::cell::RefCell::new(None) };
}

/// `LARP_HEAP_SEND_JOIN` (on by default; `=0` off): within each conflict-free
/// copy run returned by [`copy_runs`], sort by destination and join touching
/// copies whose `(to, at + len)` and `(from, offset + len)` continue the
/// previous one into a single `CopyBufferRegion`.
fn heap_send_join() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_HEAP_SEND_JOIN").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "copy queue: join touching copies before recording (LARP_HEAP_SEND_JOIN=0 to disable)"
        );
        on
    })
}

/// One coalesced copy within a single conflict-free run: `first` indexes the
/// originating [`CopyUp`] for its `to`/`from` handles, while `at`, `offset`
/// and `len` hold the joined byte span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JoinedCopy {
    first: usize,
    to_id: usize,
    from_id: usize,
    at: u64,
    offset: u64,
    len: u64,
    class: u8,
}

/// Coalesces touching copies within a single pairwise-disjoint `run` of
/// indices from [`copy_runs`].
///
/// Every copy inside one run writes pairwise-disjoint destination bytes (and
/// reads from upload buffers disjoint from card destinations), so sorting the
/// run by `(to_id, at)` preserves exact destination bytes while bringing
/// interleaved touching writes (e.g. from concurrent recording threads)
/// adjacent so they merge into one `CopyBufferRegion`.
///
/// Zero-length copies write no bytes and are dropped so they neither emit
/// empty D3D12 copy calls nor split touching neighbours.
fn join_copy_run<F>(run: &[usize], get: F, out: &mut Vec<JoinedCopy>)
where
    F: Fn(usize) -> (usize, u64, usize, u64, u64, u8),
{
    out.clear();
    if run.is_empty() {
        return;
    }
    if out.capacity() < run.len() {
        out.reserve(run.len() - out.capacity());
    }
    let mut sorted = true;
    let mut prev_key = (0usize, 0u64);
    for &idx in run {
        let (to_id, at, from_id, offset, len, class) = get(idx);
        if len == 0 {
            continue;
        }
        let key = (to_id, at);
        if !out.is_empty() && key < prev_key {
            sorted = false;
        }
        prev_key = key;
        out.push(JoinedCopy { first: idx, to_id, from_id, at, offset, len, class });
    }
    if out.len() <= 1 {
        return;
    }
    if !sorted {
        out.sort_unstable_by_key(|c| (c.to_id, c.at));
    }
    let mut write = 0usize;
    for read in 1..out.len() {
        let cur = out[read];
        let last = &mut out[write];
        if last.to_id == cur.to_id
            && last.from_id == cur.from_id
            && last.class == cur.class
            && last.at.checked_add(last.len) == Some(cur.at)
            && last.offset.checked_add(last.len) == Some(cur.offset)
            && let Some(new_len) = last.len.checked_add(cur.len)
            && last.at.checked_add(new_len).is_some()
            && last.offset.checked_add(new_len).is_some()
        {
            last.len = new_len;
        } else {
            write += 1;
            out[write] = cur;
        }
    }
    out.truncate(write + 1);
}

/// The gathering of helper lists ([`HelperBatch`], [`batch_into`]), on its own.
#[cfg(test)]
mod gathered_sends_tests {
    use super::{HelperBatch, batch_into};

    /// Outside a stretch nothing is gathered (the caller sends at once);
    /// inside one, every send's lists are kept in the order they were made,
    /// for one call at the stretch's end.
    #[test]
    fn lists_are_gathered_in_order_only_inside_a_stretch() {
        let mut none: Option<HelperBatch<u32>> = None;
        assert!(!batch_into(&mut none, &[1, 2]));
        assert!(none.is_none());
        let mut on = Some(HelperBatch::new());
        assert!(batch_into(&mut on, &[1]));
        assert!(batch_into(&mut on, &[]));
        assert!(batch_into(&mut on, &[2, 3]));
        assert!(batch_into(&mut on, &[4]));
        let g = on.take().unwrap();
        assert_eq!(g.lists, vec![1, 2, 3, 4]);
        assert!(g.mips_sent.is_empty());
        // Ended: the next send goes at once again.
        assert!(!batch_into(&mut on, &[5]));
    }
}

#[cfg(test)]
mod copy_runs_tests {
    use super::*;

    /// xorshift64, as upstream's test.
    fn rng(mut seed: u64) -> impl FnMut() -> u64 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        }
    }

    fn check(case: &[(usize, u64, u64)], what: &str) {
        let expected = copy_runs_ref(case);
        let actual = copy_runs_core(case.len(), |i| case[i]);
        assert_eq!(actual, expected, "{what} case failed: {case:?}");
    }

    /// Upstream cab474d (#1070): a cluster of identical spans keeps its
    /// last input copy; a shorter write at the same start, a partial
    /// overlap and an empty span keep the general planner's answer.
    #[test]
    fn copy_spans_bridge_neighbours_and_reject_conflicts_without_mutating() {
        let mut spans = Spans::default();
        let mut scratch = Vec::new();
        for start in [0, 8, 16, 24] {
            assert!(spans.try_add_disjoint(start, start + 4));
        }
        assert!(spans.try_add_disjoint(4, 8));
        assert!(!spans.try_add_disjoint(11, 16));
        assert_eq!(spans.0, [(0, 12), (16, 20), (24, 28)].into());
        assert!(spans.add_if_uncovered(10, 24, &mut scratch));
        assert!(!spans.add_if_uncovered(0, 28, &mut scratch));
        assert_eq!(spans.0, [(0, 28)].into());
    }

    #[test]
    fn repeated_copy_spans_keep_the_last_input_index() {
        let mut batch = Vec::new();
        for _ in 0..32 {
            batch.extend([(1, 12, 7), (2, 12, 7), (1, 19, 7)]);
        }
        let runs = copy_runs_core(batch.len(), |i| batch[i]);
        assert_eq!(runs, vec![vec![93, 94, 95]]);
        assert_eq!(runs, copy_runs_ref(&batch));
        for tail in [(1, 12, 5), (1, 18, 3), (1, 19, 0)] {
            batch.push(tail);
            check(&batch, "repeated");
            batch.pop();
        }
    }

    /// Upstream #1066: interleaved ascending destinations are one run; an
    /// overlap, a repeat, a ninth destination and an empty span are not
    /// taken for ordered, and the planner's answer is the reference's.
    #[test]
    fn ordered_copies_preserve_interleaved_destinations_and_reject_ambiguity() {
        let mut batch: Vec<_> = (0..128u64).map(|i| ((i % 8) as usize, i / 8 * 4, 4)).collect();
        let probe = |batch: &[(usize, u64, u64)], ordered| {
            let items: Vec<_> = batch
                .iter()
                .enumerate()
                .map(|(i, &(id, at, len))| (id, at, at.saturating_add(len), i as u32))
                .collect();
            assert_eq!(ordered_copies(&items), ordered);
            check(batch, "ordered");
        };
        probe(&batch, true);
        for tail in [(0, 63, 4), (0, 0, 4), (8, 64, 4), (0, 64, 0)] {
            batch.push(tail);
            probe(&batch, false);
            batch.pop();
        }
        assert!(!ordered_copies(&[(0, u64::MAX - 1, u64::MAX, 0)]));
    }

    /// Upstream 7d96eac's test: 2,000 random batches and the fixed cases,
    /// against our planner as it was ([`copy_runs_ref`]).
    #[test]
    fn copy_runs_matches_reference_fuzz() {
        let mut next = rng(0x1234_5678_9ABC_DEF0);
        let fixed: Vec<Vec<(usize, u64, u64)>> = vec![
            vec![],
            vec![(1, 0, 16)],
            vec![(1, 0, 0)],
            vec![(1, 0, 20), (1, 0, 10), (1, 10, 10)],
            vec![(1, 5, 10), (1, 0, 10), (1, 10, 10)],
            vec![(1, 0, 10), (1, 10, 10), (1, 5, 10)],
            vec![(1, 5, 0), (1, 0, 5), (1, 5, 10)],
            vec![(1, 0, 5), (1, 5, 0), (1, 5, 10)],
            vec![(1, 0, 10), (2, 0, 10), (1, 0, 10), (3, 0, 10)],
            vec![(1, 0, 5), (1, 5, 5), (1, 5, 0)],
            vec![(1, 0, 5), (1, 5, 5), (1, 3, 4)],
        ];
        for case in &fixed {
            check(case, "fixed");
        }
        for _ in 0..2000 {
            let n = (next() % 40) as usize;
            let bufs = 1 + (next() % 5) as usize;
            let max_off = 1 + (next() % 64);
            let mut case = Vec::with_capacity(n);
            for _ in 0..n {
                let to = 1 + (next() as usize % bufs);
                let at = next() % max_off;
                let len = if next() % 20 == 0 { 0 } else { 1 + (next() % 16) };
                case.push((to, at, len));
            }
            check(&case, "fuzz");
        }
    }

    /// Wider batches than upstream's: up to 300 copies over up to 40
    /// buffers, the submission's shapes (many disjoint, some repeated,
    /// some ordered, some with no empty copy at all), on one thread so the
    /// kept scratch and the generations carry from batch to batch.
    #[test]
    fn copy_runs_matches_reference_wide() {
        let mut next = rng(0x0F1E_2D3C_4B5A_6978);
        for round in 0..3000u64 {
            let n = (next() % 300) as usize;
            let bufs = 1 + (next() % 40) as usize;
            let max_off = 1 + (next() % 4096);
            let zeros = round % 3 == 0;
            let mut case = Vec::with_capacity(n);
            for k in 0..n {
                let to = 1 + (next() as usize % bufs);
                let (at, len) = match round % 5 {
                    // Ascending, disjoint per buffer (the pieces' uploads).
                    0 => ((k as u64) * 64, 64),
                    // The same span again and again.
                    1 => (next() % 4 * 256, 256),
                    _ => (next() % max_off, if zeros && next() % 16 == 0 { 0 } else { 1 + next() % 512 }),
                };
                case.push((to, at, len));
            }
            check(&case, "wide");
        }
    }

    #[test]
    fn copy_batch_barriers_follow_the_host_and_the_switch() {
        assert!(copy_barriers_for(false, None));
        assert!(!copy_barriers_for(true, None));
        assert!(copy_barriers_for(true, Some(" on ")));
        assert!(!copy_barriers_for(false, Some("0")));
        assert!(copy_barriers_for(false, Some("maybe")));
    }

    #[test]
    fn join_copy_run_edges_and_overflow_safety() {
        // (to_id, at, from_id, offset, len, class)
        let copies: Vec<(usize, u64, usize, u64, u64, u8)> = vec![
            // Interleaved touching spans on dst 1 (from 10) and dst 2 (from 20),
            // plus a zero-length copy right at the boundary that must not split the join.
            (1, 0, 10, 100, 64, 0),
            (2, 0, 20, 0, 32, 0),
            (1, 64, 99, 0, 0, 0),    // zero-length at boundary
            (1, 64, 10, 164, 128, 0), // joins with index 0 -> len 192
            (2, 32, 20, 32, 32, 0),   // joins with index 1 -> len 64
            // Same dst/offset contiguous, but different src buffer -> must NOT join.
            (1, 192, 11, 292, 64, 0),
            // Same dst/src contiguous, but non-contiguous src offset -> must NOT join.
            (1, 256, 11, 400, 64, 0),
            // Same dst/src/offset contiguous, but different class -> must NOT join.
            (1, 320, 11, 464, 64, 1),
            // Near u64::MAX: checked_add prevents overflow panic or bogus wrap join.
            (3, u64::MAX - 16, 30, u64::MAX - 16, 16, 0),
            (3, u64::MAX, 30, u64::MAX, 16, 0),
        ];
        let run: Vec<usize> = (0..copies.len()).collect();
        let mut out = Vec::new();
        join_copy_run(&run, |i| copies[i], &mut out);
        let summary: Vec<_> = out.iter().map(|c| (c.to_id, c.at, c.from_id, c.offset, c.len, c.class)).collect();
        assert_eq!(
            summary,
            vec![
                (1, 0, 10, 100, 192, 0),
                (1, 192, 11, 292, 64, 0),
                (1, 256, 11, 400, 64, 0),
                (1, 320, 11, 464, 64, 1),
                (2, 0, 20, 0, 64, 0),
                (3, u64::MAX - 16, 30, u64::MAX - 16, 16, 0),
                (3, u64::MAX, 30, u64::MAX, 16, 0),
            ]
        );
        // Empty and all-zero runs produce empty output.
        join_copy_run(&[], |i| copies[i], &mut out);
        assert!(out.is_empty());
        join_copy_run(&[2], |i| copies[i], &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn join_copy_run_oracle_matches_unjoined_bytes_fuzz() {
        const DST_COUNT: usize = 4;
        const SRC_COUNT: usize = 3;
        const BUF_LEN: usize = 4096;

        let mut next = rng(0x51A7_E210_C0DE_7711);
        let mut srcs = vec![vec![0u8; BUF_LEN]; SRC_COUNT];
        for (s, buf) in srcs.iter_mut().enumerate() {
            for (i, b) in buf.iter_mut().enumerate() {
                *b = ((s * 73 + i * 29 + 17) & 0xff) as u8;
            }
        }

        let mut scratch = Vec::new();
        for round in 0..2000u64 {
            let n = (next() % 250) as usize;
            let mut copies: Vec<(usize, u64, usize, u64, u64, u8)> = Vec::with_capacity(n);
            let mut cursor_dst = [0u64; DST_COUNT];
            let mut cursor_src = [0u64; SRC_COUNT];
            for _ in 0..n {
                let to = (next() as usize) % DST_COUNT;
                let from = (next() as usize) % SRC_COUNT;
                let class = (next() % 4) as u8;
                let len = match next() % 12 {
                    0 => 0,
                    1..=6 => (1 + (next() % 8)) * 16,
                    _ => 1 + (next() % 192),
                };
                // Mix contiguous arena/dest bump writes (high join rate) with random overlaps.
                let (at, offset) = if next() % 3 != 0
                    && cursor_dst[to] + len <= BUF_LEN as u64
                    && cursor_src[from] + len <= BUF_LEN as u64
                {
                    let a = cursor_dst[to];
                    let o = cursor_src[from];
                    cursor_dst[to] += len;
                    cursor_src[from] += len;
                    (a, o)
                } else {
                    let max_off = (BUF_LEN as u64 - len).max(1);
                    (next() % max_off, next() % max_off)
                };
                copies.push((to, at, from, offset, len, class));
            }

            // 1. Naive ground truth: execute every copy in input order.
            let mut truth = vec![vec![0xAAu8; BUF_LEN]; DST_COUNT];
            for &(to, at, from, offset, len, _) in &copies {
                let (a, o, l) = (at as usize, offset as usize, len as usize);
                truth[to][a..a + l].copy_from_slice(&srcs[from][o..o + l]);
            }

            // 2. copy_runs unjoined.
            let runs = copy_runs_core(copies.len(), |i| (copies[i].0, copies[i].1, copies[i].4));
            let mut unjoined = vec![vec![0xAAu8; BUF_LEN]; DST_COUNT];
            let mut unjoined_calls = 0usize;
            let mut unjoined_bytes = 0u64;
            for run in &runs {
                for &idx in run {
                    let (to, at, from, offset, len, _) = copies[idx];
                    let (a, o, l) = (at as usize, offset as usize, len as usize);
                    unjoined[to][a..a + l].copy_from_slice(&srcs[from][o..o + l]);
                    if len > 0 {
                        unjoined_calls += 1;
                        unjoined_bytes += len;
                    }
                }
            }

            // 3. copy_runs + join_copy_run.
            let mut joined = vec![vec![0xAAu8; BUF_LEN]; DST_COUNT];
            let mut joined_calls = 0usize;
            let mut joined_bytes = 0u64;
            for run in &runs {
                join_copy_run(run, |i| copies[i], &mut scratch);
                for c in &scratch {
                    let (a, o, l) = (c.at as usize, c.offset as usize, c.len as usize);
                    joined[c.to_id][a..a + l].copy_from_slice(&srcs[c.from_id][o..o + l]);
                    joined_calls += 1;
                    joined_bytes += c.len;
                }
            }

            assert_eq!(unjoined, truth, "round {round}: copy_runs diverged from ground truth");
            assert_eq!(joined, truth, "round {round}: joined copies diverged from ground truth");
            assert!(joined_calls <= unjoined_calls, "round {round}: joined {joined_calls} > unjoined {unjoined_calls}");
            assert_eq!(joined_bytes, unjoined_bytes, "round {round}: byte total mismatch");
        }
    }

    /// Reproducible synthetic workload modeled on `heapfeed.rs` + `staging.rs`
    /// (`cut_from` 16-byte aligned bump arena, ~6,170 copies/frame across 16 sends).
    #[test]
    fn join_copy_run_synthetic_heap_send_reduction() {
        let mut next = rng(0xFEED_BEEF_6170_2026);
        let mut scratch = Vec::new();

        // Profile A: Single-stream contiguous bump runs (e.g. per-draw constants
        // allocated sequentially in one transient page + one 16 MiB staging arena),
        // 16 sends/frame totaling 6,170 copies, bursts of 4-24 touching draws.
        let mut prof_a_before = 0usize;
        let mut prof_a_after = 0usize;
        // Profile B: 8 recording threads interleaving bump writes into 8 separate
        // transient pages, sharing one staging arena (touching when same thread
        // runs back-to-back in a burst of 2-6 copies, or separate per-thread arenas).
        let mut prof_b_before = 0usize;
        let mut prof_b_after = 0usize;
        // Profile C: 8 threads each writing their own transient page AND own
        // contiguous staging range (interleaved in submission queue order ->
        // sequential-only join misses them; sort+join coalesces them!).
        let mut prof_c_before = 0usize;
        let mut prof_c_after_seq_only = 0usize;
        let mut prof_c_after = 0usize;

        let sends = 16usize;
        let per_send = 6170 / sends; // 385 * 16 = 6,160 (+10 on send 0 = 6,170)

        for send in 0..sends {
            let count = per_send + usize::from(send == 0) * (6170 - per_send * sends);

            // Profile A
            let mut batch_a = Vec::with_capacity(count);
            let mut dst = 0u64;
            let mut src = 0u64;
            let mut burst_left = 0usize;
            for _ in 0..count {
                if burst_left == 0 {
                    dst += 256; // gap between draw-batch pages
                    burst_left = 4 + (next() as usize % 21);
                }
                let len = (1 + (next() % 16)) * 16; // 16..256 B aligned
                batch_a.push((1usize, dst, 100usize, src, len, 0u8));
                dst += len;
                src += len;
                burst_left -= 1;
            }
            let runs_a = copy_runs_core(batch_a.len(), |i| (batch_a[i].0, batch_a[i].1, batch_a[i].4));
            for run in &runs_a {
                prof_a_before += run.len();
                join_copy_run(run, |i| batch_a[i], &mut scratch);
                prof_a_after += scratch.len();
            }

            // Profile B (8 threads sharing 1 staging arena; bursts of 2-6 per thread before switching)
            let mut batch_b = Vec::with_capacity(count);
            let mut td_dst = [0u64; 8];
            for (t, d) in td_dst.iter_mut().enumerate() {
                *d = (t as u64) * 0x10_0000;
            }
            let mut src_b = 0u64;
            let mut cur_t = 0usize;
            let mut t_left = 0usize;
            for _ in 0..count {
                if t_left == 0 {
                    cur_t = (next() as usize) % 8;
                    t_left = 2 + (next() as usize % 5);
                }
                let len = (1 + (next() % 16)) * 16;
                batch_b.push((1usize, td_dst[cur_t], 100usize, src_b, len, 0u8));
                td_dst[cur_t] += len;
                src_b += len;
                t_left -= 1;
            }
            let runs_b = copy_runs_core(batch_b.len(), |i| (batch_b[i].0, batch_b[i].1, batch_b[i].4));
            for run in &runs_b {
                prof_b_before += run.len();
                join_copy_run(run, |i| batch_b[i], &mut scratch);
                prof_b_after += scratch.len();
            }

            // Profile C (8 threads with per-thread arenas interleaved copy-by-copy)
            let mut batch_c = Vec::with_capacity(count);
            let mut tc_dst = [0u64; 8];
            let mut tc_src = [0u64; 8];
            for t in 0..8 {
                tc_dst[t] = (t as u64) * 0x10_0000;
            }
            for k in 0..count {
                let t = k % 8;
                let len = (1 + (next() % 16)) * 16;
                batch_c.push((1usize, tc_dst[t], 200 + t, tc_src[t], len, 0u8));
                tc_dst[t] += len;
                tc_src[t] += len;
            }
            let runs_c = copy_runs_core(batch_c.len(), |i| (batch_c[i].0, batch_c[i].1, batch_c[i].4));
            for run in &runs_c {
                prof_c_before += run.len();
                // Count what sequential-only join (no sort) would get.
                let mut seq = 0usize;
                let mut prev: Option<(usize, u64, usize, u64, u64)> = None;
                for &idx in run {
                    let (to, at, from, off, len, _) = batch_c[idx];
                    if let Some((pt, pa, pf, po, pl)) = prev
                        && pt == to
                        && pf == from
                        && pa + pl == at
                        && po + pl == off
                    {
                        prev = Some((pt, pa, pf, po, pl + len));
                    } else {
                        seq += 1;
                        prev = Some((to, at, from, off, len));
                    }
                }
                prof_c_after_seq_only += seq;
                join_copy_run(run, |i| batch_c[i], &mut scratch);
                prof_c_after += scratch.len();
            }
        }

        assert_eq!(prof_a_before, 6170);
        assert!(prof_a_after < prof_a_before / 5, "A: {prof_a_before} -> {prof_a_after}");
        assert_eq!(prof_b_before, 6170);
        assert!(prof_b_after < prof_b_before / 2, "B: {prof_b_before} -> {prof_b_after}");
        assert_eq!(prof_c_before, 6170);
        assert_eq!(prof_c_after_seq_only, 6170);
        assert_eq!(prof_c_after, sends * 8, "C: {prof_c_before} -> {prof_c_after}");
        println!(
            "L2 synthetic 6170 copies/frame (16 sends): \
             ProfileA(bursts 4-24) {prof_a_before}->{prof_a_after} | \
             ProfileB(8T shared arena, bursts 2-6) {prof_b_before}->{prof_b_after} | \
             ProfileC(8T per-thread arena interleaved) {prof_c_before}->seq:{prof_c_after_seq_only}->sort+join:{prof_c_after}"
        );
    }
}

/// The report's line of the copy queue, per frame: copies and
/// megabytes by [`CopyClass`], lists and fence signals, and the host
/// submissions put behind it ([`Host::behind_copies`]) with those it had
/// not reached. Said only when there is something to say.
pub(crate) fn copy_line(frames: f64) {
    let c: [u64; 2 * COPY_CLASSES + 2] = std::array::from_fn(|i| COPY_COUNTS[i].swap(0, Ordering::Relaxed));
    let waits = COPY_WAITS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    let direct = DIRECT_WRITES.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    if c.iter().all(|&v| v == 0) && waits == [0, 0] && direct == [0, 0] {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let class = |k: CopyClass| (n(c[2 * k as usize]), mb(c[2 * k as usize + 1]));
    let [h, o, t, w, d] = [
        CopyClass::Heap,
        CopyClass::Object,
        CopyClass::Taken,
        CopyClass::Pieces,
        CopyClass::Directory,
    ]
    .map(class);
    let text = format!(
        "the copy queue per frame: copies sent (MB) of the fed graphics heap {:.1} ({:.2}), of buffer objects {:.1} \
         ({:.2}), of taken buffers {:.1} ({:.2}), of pieces {:.1} ({:.2}), of address directory {:.1} ({:.2}); {:.1} lists, {:.1} fence \
         signals; host submissions put behind it {:.1}, of them {:.1} it had not reached; the fed graphics heap's \
         ranges written straight into the card's memory instead (LARP_FEED_DIRECT) {:.1} ({:.2})",
        h.0,
        h.1,
        o.0,
        o.1,
        t.0,
        t.1,
        w.0,
        w.1,
        d.0,
        d.1,
        n(c[COPY_LIST_COUNT]),
        n(c[COPY_SIGNAL_COUNT]),
        n(waits[0]),
        n(waits[1]),
        n(direct[0]),
        mb(direct[1]),
    );
    // Said with the submit stages (`LARP_SUBMIT_TIMES=1`), else a debug line.
    if crate::submitzones::timed() {
        tracing::info!("{text}");
    } else {
        tracing::debug!("{text}");
    }
    if let Some([closes, sent, whole]) = crate::shadow::pages_sent() {
        tracing::debug!(
            "the copy queue per frame: buffer objects' closes sent by their changed pages (LARP_BUFOBJ_PAGES) {:.1}, \
             {:.2} MB sent of {:.2} MB of whole objects",
            n(closes),
            mb(sent),
            mb(whole),
        );
    }
    crate::shadow::closes_report(frames);
    if let Some([closes, bytes, us, waits, wait_us, settles, settle_us]) = crate::shadow::apart_counts() {
        tracing::info!(
            "uploads apart per frame (LARP_UPLOAD_APART): {:.1} closes of {:.2} MB, {:.3} ms on their thread; {:.2} \
             submissions waited {:.3} ms, {:.2} locks and releases {:.3} ms",
            n(closes),
            mb(bytes),
            n(us) / 1000.0,
            n(waits),
            n(wait_us) / 1000.0,
            n(settles),
            n(settle_us) / 1000.0,
        );
    }
}

/// A retired object, dropped on whatever thread finishes the submission.
struct Retired(#[allow(dead_code)] Box<dyn std::any::Any>);
// SAFETY: what is retired is D3D12 objects (free-threaded) and the
// reference-counted wrappers holding them, dropped once.
unsafe impl Send for Retired {}

/// Milliseconds since the first call.
pub(crate) fn now_ms() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// [`now_ms`] as it was last moved ([`tick`]): at every submission, at
/// every frame begun and every 100 ms by the thread that watches for stalls
/// (`crate::stall`). 0: not moved yet. A host object is noted as used at
/// every bind that names it (a run's profile: the clock was 4% of the
/// recording threads' samples), for an idle time of seconds.
static COARSE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Moves [`COARSE_MS`] to the clock (never back, whichever thread moves it
/// last).
pub(crate) fn tick() {
    COARSE_MS.fetch_max(now_ms(), Ordering::Relaxed);
}

/// This moment, for telling later how long ago it was ([`long_ago`]): the
/// frames begun so far (high half, `crate::frame::current`) and tenths of a
/// second since the start, by [`COARSE_MS`] (the clock itself until that is
/// first moved). Host copies of title memory and host textures note when
/// they were last used with it.
pub(crate) fn moment() -> u64 {
    let ms = match COARSE_MS.load(Ordering::Relaxed) {
        0 => now_ms(),
        ms => ms,
    };
    (crate::frame::current() << 32) | ((ms / 100) & 0xffff_ffff)
}

/// A number no earlier call gave, never 0: what a container of the bind
/// path's takes each time it is emptied (a host list's [`HostList::id`] at
/// its reset), so that a note of the number says "this container, with
/// nothing emptied since", whichever list or state is pooled and used again.
pub(crate) fn fresh_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Notes in `used` that it was used at this [`moment`]: stored only where
/// that changes, so that threads binding the same object within a tenth of
/// a second read its line and leave it shared.
pub(crate) fn note_used(used: &std::sync::atomic::AtomicU64) {
    let now = moment();
    if used.load(Ordering::Relaxed) != now {
        used.store(now, Ordering::Relaxed);
    }
}

/// Whether `moment` lies at least `ms` milliseconds and `frames` frames
/// back. Both: at seconds per frame, what every frame uses is not touched
/// for seconds, and at many frames per second not for many frames. (A title
/// that never waits for frames has no frame count: nothing is then idle.)
pub(crate) fn long_ago(moment: u64, ms: u64, frames: u64) -> bool {
    let now = self::moment();
    let tenths = (now & 0xffff_ffff).saturating_sub(moment & 0xffff_ffff);
    (now >> 32).saturating_sub(moment >> 32) >= frames && tenths * 100 >= ms
}

/// Available physical RAM on the host in bytes, from `GlobalMemoryStatusEx`.
pub(crate) fn available_physical_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullAvailPhys)
}

/// Total installed physical RAM on the host in bytes (queried once).
pub(crate) fn total_physical_ram() -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data the call fills in.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: a sized structure.
        let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
        ok.then_some(m.ullTotalPhys)
    })
}

/// Whether the host is a tight-RAM PC (32 GiB or less installed physical RAM).
pub(crate) fn tight_host_ram() -> bool {
    total_physical_ram().is_some_and(|t| t <= 34 << 30)
}

/// Whether the host is a tight-memory configuration for cache sizing: 32 GiB or
/// less physical RAM, OR an 8 GB-class GPU budget (`<= 8704 MiB`).
pub(crate) fn tight_memory() -> bool {
    tight_host_ram()
        || crate::cardmem::figures().is_some_and(|f| f.budget <= 8704 << 20)
}

/// Effective idle timeout (in milliseconds) for system-RAM caches (loose
/// shadows), scaled down
/// when free physical RAM is low. Never returns less than 2,000 ms.
pub(crate) fn ram_idle_ms(avail_phys: Option<u64>) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    const NORMAL_MS: u64 = 10_000;
    const MODERATE_MS: u64 = 5_000;
    const HIGH_MS: u64 = 2_000;
    let Some(avail) = avail_phys else {
        return NORMAL_MS;
    };
    if avail < 2 * GIB {
        HIGH_MS
    } else if avail < 4 * GIB {
        MODERATE_MS
    } else {
        NORMAL_MS
    }
}

/// Effective idle timeout (in milliseconds) scaled down when VRAM usage nears
/// or exceeds the card target. Never returns less than 2,000 ms.
pub(crate) fn vram_idle_ms(vram: Option<crate::cardmem::Figures>) -> u64 {
    const NORMAL_MS: u64 = 10_000;
    const MODERATE_MS: u64 = 5_000;
    const HIGH_MS: u64 = 2_000;
    let Some(f) = vram else {
        return NORMAL_MS;
    };
    let target = f.target();
    if target == 0 {
        return NORMAL_MS;
    }
    if f.used >= target / 10 * 9 {
        HIGH_MS
    } else if f.used >= target / 10 * 8 {
        MODERATE_MS
    } else {
        NORMAL_MS
    }
}

/// Combined idle timeout for loose-window caches: tightens under either low
/// physical RAM or high VRAM pressure.
pub(crate) fn cache_idle_ms(
    avail_phys: Option<u64>,
    vram: Option<crate::cardmem::Figures>,
) -> u64 {
    ram_idle_ms(avail_phys).min(vram_idle_ms(vram))
}

/// `LARP_HOST_RAM_FLOOR_MB=<n>` (upstream #1162 used 768 by default): the
/// least free physical RAM, in MiB, with which a new card copy of a window is made
/// (`crate::shadow` `card_for`); below it the copy stays on the host. Defaults to
/// 768 MiB on `<= 32 GiB` RAM PCs and 0 (off) on larger PCs; explicit `=0` disables.
/// From Kelvaroq's 0091: a 16 GiB PC died with E_OUTOFMEMORY at 147 MB of RAM free
/// while commit still showed 1,682 MB. Uploads that give host memory back are never gated.
fn host_ram_floor_mb() -> u64 {
    static FLOOR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FLOOR.get_or_init(|| {
        let floor = host_ram_floor_from(
            std::env::var("LARP_HOST_RAM_FLOOR_MB").ok().as_deref(),
            tight_host_ram(),
        );
        if floor > 0 {
            tracing::info!(mb = floor, "card copies: none made with less free RAM than this (LARP_HOST_RAM_FLOOR_MB)");
        }
        floor
    })
}

/// `LARP_HOST_RAM_FLOOR_MB`'s megabytes: explicit value wins (0 disables);
/// when unset, defaults to 768 MiB on `<= 32 GiB` PCs and 0 on larger PCs.
fn host_ram_floor_from(value: Option<&str>, tight_ram: bool) -> u64 {
    const TIGHT_DEFAULT_MB: u64 = 768;
    let default = if tight_ram { TIGHT_DEFAULT_MB } else { 0 };
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
        .min(1 << 26)
}

/// Whether a new card copy may be made with `avail` bytes of free physical RAM: always
/// with no floor, or where the RAM could not be asked.
fn host_ram_ok_for(avail: Option<u64>, floor_mb: u64) -> bool {
    floor_mb == 0 || avail.is_none_or(|a| (a >> 20) >= floor_mb)
}

/// Whether a new card copy may be made now ([`host_ram_floor_mb`]); with no floor, RAM is
/// not asked.
pub(crate) fn host_ram_ok() -> bool {
    let floor = host_ram_floor_mb();
    floor == 0 || host_ram_ok_for(available_physical_ram(), floor)
}

#[cfg(test)]
mod host_ram_floor_tests {
    use super::{cache_idle_ms, host_ram_floor_from, host_ram_ok_for};

    #[test]
    fn the_ram_floor_defaults_by_ram_tier_and_honors_explicit_overrides() {
        assert_eq!(host_ram_floor_from(None, false), 0);
        assert_eq!(host_ram_floor_from(None, true), 768);
        assert_eq!(host_ram_floor_from(Some("768"), false), 768);
        assert_eq!(host_ram_floor_from(Some(" 0 "), true), 0);
        assert_eq!(host_ram_floor_from(Some("soon"), false), 0);
        assert_eq!(host_ram_floor_from(Some("soon"), true), 768);
    }

    #[test]
    fn below_the_floor_is_no_room_and_unknown_or_no_floor_is_room() {
        assert!(!host_ram_ok_for(Some(147 << 20), 768));
        assert!(host_ram_ok_for(Some(768 << 20), 768));
        assert!(!host_ram_ok_for(Some((768 << 20) - (1 << 20)), 768));
        assert!(host_ram_ok_for(None, 768));
        assert!(host_ram_ok_for(Some(0), 0));
    }

    #[test]
    fn cache_idle_ms_tightens_under_vram_pressure() {
        let plenty_ram = Some(16u64 << 30);
        let budget = 8u64 << 30;
        // target = 8 GiB - 512 MiB = 7680 MiB; 80% = 6144 MiB, 90% = 6912 MiB.
        let low_vram = Some(crate::cardmem::Figures { budget, system: budget, used: 4 << 30, shared: 0 });
        let mid_vram = Some(crate::cardmem::Figures { budget, system: budget, used: 6400 << 20, shared: 0 });
        let high_vram = Some(crate::cardmem::Figures { budget, system: budget, used: 7200 << 20, shared: 0 });
        assert_eq!(cache_idle_ms(plenty_ram, low_vram), 10_000);
        assert_eq!(cache_idle_ms(plenty_ram, mid_vram), 5_000);
        assert_eq!(cache_idle_ms(plenty_ram, high_vram), 2_000);
        // Low RAM still tightens even when VRAM is low.
        assert_eq!(cache_idle_ms(Some(1 << 30), low_vram), 2_000);
    }
}

/// How many references are held on a host object (its COM count): ours
/// all, since the host's views and commands hold none. A buffer or texture
/// with one is held by its owner alone: no descriptor slot keeps it
/// (`HostHeap::kept`) and no list (`HostList::keep`).
pub(crate) fn references(object: &impl Interface) -> u32 {
    type Method = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
    let raw = object.as_raw();
    // SAFETY: a live COM object, whose first three methods are those of
    // `IUnknown` (query, add a reference, release one); the pair leaves the
    // count as it was, and the release returns it. The first is not called.
    unsafe {
        let methods = *raw.cast::<*const [Method; 3]>();
        ((*methods)[1])(raw);
        ((*methods)[2])(raw)
    }
}

/// `LARP_SWEEP_SETTLE=1` (off by default): restores the old periodic sweep
/// inside `Host::submitted.lock()` that calls `Host::settle()` every
/// [`SWEEP_SETTLE_MS`] (5 s) while flights stay in the air.
///
/// Default (off): runs the non-queue-submitting sweep outside
/// `Host::submitted.lock()` behind a non-blocking re-entry guard
/// (`try_enter_sweep`) without settling the GPU pipeline (ported from upstream
/// 5b29228 + e33e369); in-flight resources are guarded by `IDLE_FRAMES`,
/// `stage::ORDER`, refcounts, and deferred retirement (`retire`).
fn parse_sweep_settle(env: Option<&str>) -> bool {
    env.is_some_and(|v| v.trim() == "1")
}

fn sweep_settle_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_sweep_settle(std::env::var("LARP_SWEEP_SETTLE").ok().as_deref());
        tracing::info!(
            on,
            interval_ms = SWEEP_SETTLE_MS,
            "sweep: periodic 5s sweep runs outside submit lock without GPU settle (LARP_SWEEP_SETTLE=1 restores old settle-in-lock)"
        );
        on
    })
}

/// Whether a pre-submission sweep should run now: always when no flights are in
/// the air (`!behind`), or once [`SWEEP_SETTLE_MS`] has elapsed since
/// `last_swept_ms` while flights stay in the air (`behind`).
fn should_sweep_before_submit(behind: bool, now: u64, last_swept_ms: u64) -> bool {
    !behind || now > last_swept_ms.saturating_add(SWEEP_SETTLE_MS)
}

struct SweepGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for SweepGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Non-blocking single-flight guard for outside-lock sweeps: returns `None` if
/// another thread is already sweeping so concurrent submissions never stall.
fn try_enter_sweep(flag: &std::sync::atomic::AtomicBool) -> Option<SweepGuard<'_>> {
    if flag.swap(true, Ordering::Acquire) {
        None
    } else {
        Some(SweepGuard(flag))
    }
}

/// Once a second, before a submission starts: lets go of what nothing
/// names any more (copies of windows of title memory, idle staged views,
/// expired spare upload arenas). Safe to run outside `Host::submitted.lock()`
/// and without settling in-flight GPU work: every retired object goes through
/// `retire()` or waits on `IDLE_FRAMES` / `ORDER` / `finished()`.
fn sweep_unlocked() {
    let _timed = crate::longframe::Timed::new(crate::longframe::Item::Sweep);
    tick();
    // Staged views, every few frames (`crate::descriptor::stage`).
    crate::descriptor::stage::sweep();
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + 1000
        || LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    crate::pipeline::save_lists_soon();
    crate::rt::trim_live_table();
    let letting = std::time::Instant::now();
    let copies = crate::shadow::let_go_idle();
    crate::longframe::let_go(copies, letting.elapsed().as_micros() as u64);
    if crate::staging::trim_on() {
        let finished = finished();
        crate::shadow::trim_uploads(finished, now);
        crate::heapfeed::trim_uploads(finished, now);
    }
}

/// Opt-in alias-pool heap eviction / texture migration on renderer reset
/// (larpcity/larp #2634; `LARP_ALIAS_POOL_EVICT=1`, off by default for A/B).
/// Kept inside `Host::submitted.lock()` because texture migration records and
/// submits a copy list on the host graphics queue.
///
/// First, on by default: the view slots that still show the old alias
/// pool's host copies let go at the title's frame reset are made null
/// (`crate::resource::reset_let_go_sweep`).
fn sweep_alias_pool_evict() {
    crate::resource::reset_let_go_sweep();
    crate::hostmem::after_reset(now_ms());
    if !alias_pool_evict_on() {
        return;
    }
    let stale_before = crate::poolheap::take_stale_before();
    if stale_before > 0 {
        let (tex_n, tex_bytes) = crate::resource::migrate_stale_pool_textures(stale_before);
        let buf_n = crate::shadow::evict_pool_before(stale_before);
        let slot_n = crate::descriptor::unmake_stale_pool(stale_before);
        tracing::info!(
            before = stale_before,
            migrated_textures = tex_n,
            migrated_mb = tex_bytes >> 20,
            evicted_shadows = buf_n,
            unmade_pool_slots = slot_n,
            "alias pool: evicted stale references to superseded pool heap(s)"
        );
    }
}

/// The number of the last submission finished (waited for, or landed).
pub(crate) fn finished() -> u64 {
    FINISHED.load(Ordering::Acquire)
}

/// The number of the last submission started.
pub(crate) fn started() -> u64 {
    STARTED.load(Ordering::Acquire)
}

/// `LARP_NOTE_BUFFERS=1`: whether host objects of 1 MiB or more are
/// logged as they are made and as they go ([`note_buffer`], [`note_texture`]).
fn notes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_NOTE_BUFFERS").is_some_and(|v| v == "1"))
}

/// `LARP_NOTE_BUFFERS=1`: a log line for each host buffer of 1 MiB or
/// more as it is made (what it is for, its size, its address on the card),
/// and one as the host destroys it ([`Gone`]), to name the objects whose
/// memory a fault report's address lay in: the report lists every range
/// that ever held the address, with the times it was bound and unbound.
///
/// With `LARP_D3D12_DRED` every buffer, whatever its size, also goes in the
/// list a fault report looks its address up in ([`noted_near`]; from
/// mark199850/larp dc504e1a).
pub(crate) fn note_buffer(what: &'static str, buffer: &ID3D12Resource, size: u64) {
    let listed = dred_on();
    if !listed && (size < (1 << 20) || !notes_on()) {
        return;
    }
    // SAFETY: a plain query of a buffer.
    let at = unsafe { buffer.GetGPUVirtualAddress() };
    if size >= (1 << 20) && notes_on() {
        tracing::debug!(what, size, at = format_args!("{at:#x}"), "noted host objects: a buffer made");
    }
    let id = if listed { noted_made(what, at, size) } else { 0 };
    let gone = Box::into_raw(Box::new(Gone {
        methods: &GONE_METHODS,
        refs: AtomicU32::new(1),
        what,
        shape: format!("size={size} at={at:#x}"),
        noted: (id != 0).then_some((at, id)),
        #[cfg(feature = "diagnostics")]
        object: buffer.as_raw() as usize,
    }));
    Gone::hand(buffer, &GONE_KEY, gone, what);
}

/// A buffer in the list of [`noted_near`]: what it is for, its bytes, when it was made and
/// when the host destroyed it (`crate::host::now_ms`).
struct Noted {
    id: u64,
    what: &'static str,
    size: u64,
    made: u64,
    gone: Option<u64>,
}

/// The buffers made with `LARP_D3D12_DRED`, by their address on the card: a fault report says
/// which of them held the faulting address, alive or gone, and which ended just below it.
/// Each address keeps its last few buffers.
static NOTED: Mutex<std::collections::BTreeMap<u64, Vec<Noted>>> = Mutex::new(std::collections::BTreeMap::new());

fn noted_made(what: &'static str, at: u64, size: u64) -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let list = noted.entry(at).or_default();
    if list.len() >= 4 {
        list.remove(0);
    }
    list.push(Noted { id, what, size: size.max(1), made: now_ms(), gone: None });
    id
}

fn noted_gone(at: u64, id: u64) {
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = noted.get_mut(&at).and_then(|l| l.iter_mut().find(|n| n.id == id)) {
        n.gone = Some(now_ms());
    }
}

/// For a fault report: the noted buffers ([`note_buffer`]) whose range holds `va`, alive or
/// gone, with their times; else the nearest one ending at or below it and the nearest one
/// starting above it.
pub(crate) fn noted_near(va: u64) -> String {
    if !dred_on() {
        return String::new();
    }
    let Ok(noted) = NOTED.try_lock() else {
        return "; the noted buffers were locked".to_owned();
    };
    let now = now_ms();
    let say = |at: u64, n: &Noted| {
        let gone = match n.gone {
            Some(g) => format!("gone {} ms before", now.saturating_sub(g)),
            None => "alive".to_owned(),
        };
        format!("{} {at:#x}+{:#x} (made {} ms before, {gone})", n.what, n.size, now.saturating_sub(n.made))
    };
    let mut holding = Vec::new();
    let mut below: Option<(u64, String)> = None;
    for (&at, list) in noted.range(..=va).rev() {
        for n in list {
            let end = at + n.size;
            if va < end {
                if holding.len() < 8 {
                    holding.push(say(at, n));
                }
            } else if below.as_ref().is_none_or(|(e, _)| end > *e) {
                below = Some((end, say(at, n)));
            }
        }
    }
    let count: usize = noted.values().map(Vec::len).sum();
    let mut text = format!("; of {count} noted buffers");
    if holding.is_empty() {
        text.push_str(" none held it");
    } else {
        text.push_str(&format!(" it lay in {holding:?}"));
    }
    if let Some((end, s)) = below {
        text.push_str(&format!("; the nearest below ends {:#x} before it: {s}", va - end));
    }
    if let Some((&at, list)) = noted.range(va + 1..).next()
        && let Some(n) = list.last()
    {
        text.push_str(&format!("; the nearest above starts {:#x} after it: {}", at - va, say(at, n)));
    }
    text
}

/// `LARP_NOTE_BUFFERS=1`: as [`note_buffer`], for a host texture of 1 MiB
/// or more (by the host's allocation size). D3D12 gives a texture no address
/// on the card: the fault report names its range by the image's size, levels
/// and format, so its line gives those.
pub(crate) fn note_texture(what: &'static str, texture: &ID3D12Resource) {
    if !notes_on() {
        return;
    }
    let Some(host) = host() else { return };
    // SAFETY: plain queries of a live texture and the device.
    let (desc, size) = unsafe {
        let desc = texture.GetDesc();
        (desc, host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes)
    };
    if size < (1 << 20) {
        return;
    }
    let shape = format!(
        "size={size} {}x{}x{} levels={} format={} flags={:#x}",
        desc.Width, desc.Height, desc.DepthOrArraySize, desc.MipLevels, desc.Format.0, desc.Flags.0
    );
    tracing::debug!(what, "noted host objects: a texture made, {shape}");
    Gone::attach(texture, what, shape);
}

/// What a noted host object was, logged when the host destroys the object:
/// kept as private data of the object, which the host releases when it
/// destroys it, after it gave back the object's memory (vkd3d-proton
/// `d3d12_resource_destroy`, as D3D12 does). A minimal COM object: its first
/// field is the table of `IUnknown`'s three methods.
#[repr(C)]
struct Gone {
    methods: &'static GoneMethods,
    refs: AtomicU32,
    what: &'static str,
    shape: String,
    /// Its place in [`NOTED`] (address, id), to mark it gone.
    noted: Option<(u64, u64)>,
    /// The object, as [`LET_GO`] has it.
    #[cfg(feature = "diagnostics")]
    object: usize,
}

#[repr(C)]
struct GoneMethods {
    query: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows::core::GUID, *mut *mut std::ffi::c_void) -> windows::core::HRESULT,
    add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
}

/// The key of [`Gone`] in an object's private data.
const GONE_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f14);

static GONE_METHODS: GoneMethods = GoneMethods { query: Gone::query, add_ref: Gone::add_ref, release: Gone::release };

impl Gone {
    /// Gives `object` a [`Gone`] that logs `what` and `shape` when the host
    /// destroys it.
    fn attach(object: &ID3D12Resource, what: &'static str, shape: String) {
        Gone::attach_as(object, &GONE_KEY, what, shape);
    }

    /// [`Gone::attach`] under `key`: an object has one `Gone` for each key.
    fn attach_as(object: &ID3D12Resource, key: &windows::core::GUID, what: &'static str, shape: String) {
        let gone = Box::into_raw(Box::new(Gone {
            methods: &GONE_METHODS,
            refs: AtomicU32::new(1),
            what,
            shape,
            noted: None,
            #[cfg(feature = "diagnostics")]
            object: object.as_raw() as usize,
        }));
        Gone::hand(object, key, gone, what);
    }

    /// Hands `gone` (made by `Box::into_raw`) to `object` as its private data under `key`.
    fn hand(object: &ID3D12Resource, key: &windows::core::GUID, gone: *mut Gone, what: &'static str) {
        // SAFETY: a COM object of ours, its first field its method table;
        // the `IUnknown` made here owns the reference it was made with.
        let unknown = unsafe { windows::core::IUnknown::from_raw(gone.cast()) };
        // SAFETY: a plain call on a live object; the host takes a reference
        // of its own.
        if let Err(e) = unsafe { object.SetPrivateDataInterface(key, &unknown) } {
            tracing::warn!(error = %e, what, "noted host objects: one takes no private data; its end is not said");
        }
    }

    unsafe extern "system" fn query(
        this: *mut std::ffi::c_void,
        iid: *const windows::core::GUID,
        out: *mut *mut std::ffi::c_void,
    ) -> windows::core::HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller passes an interface id and a place for the answer.
        unsafe {
            if !iid.is_null() && *iid == windows::core::IUnknown::IID {
                Gone::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut std::ffi::c_void) -> u32 {
        // SAFETY: a live `Gone`.
        unsafe { &*this.cast::<Gone>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut std::ffi::c_void) -> u32 {
        // SAFETY: a live `Gone`.
        let left = unsafe { &*this.cast::<Gone>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `attach`.
            let gone = unsafe { Box::from_raw(this.cast::<Gone>()) };
            if let Some((at, id)) = gone.noted {
                noted_gone(at, id);
                if !notes_on() {
                    return left;
                }
            }
            #[cfg(feature = "diagnostics")]
            if gone.what == crate::shows::WHAT {
                crate::shows::gone(gone.object, &gone.shape);
                return left;
            }
            tracing::debug!(what = gone.what, "noted host objects: one gone, {}", gone.shape);
            #[cfg(feature = "diagnostics")]
            if gone.what == LET_GO_WHAT {
                let mut let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(map) = let_go.as_mut() {
                    map.remove(&gone.object);
                    LET_GO_N.store(map.len(), Ordering::Relaxed);
                }
            }
        }
        left
    }
}

/// The key of `crate::shows`'s [`Gone`] in an object's private data.
#[cfg(feature = "diagnostics")]
const SHOWN_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f16);

/// Diagnostics (`crate::shows`): `object`, written into a descriptor for
/// the first time, tells that record its end, with `shape`.
#[cfg(feature = "diagnostics")]
pub(crate) fn watch_shown(object: &ID3D12Resource, shape: String) {
    Gone::attach_as(object, &SHOWN_KEY, crate::shows::WHAT, shape);
}

/// Diagnostics: the host textures a freed slot's host slot showed when it
/// was made null with the slot still held back from the title's pool
/// (`crate::descriptor::host`, `HostHeap::make_from`; `crate::slotfree`),
/// by the object's address with what was said of it, from that null until
/// the host destroys the texture ([`Gone`] under [`LET_GO_KEY`]). A card
/// fault's dump has named destroyed textures of the sizes such nulls let
/// go, read by a program half a minute after: the lines say whether the
/// null is what ends the texture (who else holds it then), when the host
/// destroys it, and whether a slot is made of it again in between
/// ([`shown_after_let_go`]); named objects carry the null in their name,
/// so a dump says whether its texture is one of these.
#[cfg(feature = "diagnostics")]
static LET_GO: Mutex<Option<FastMap<usize, String>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static LET_GO_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
const LET_GO_WHAT: &str = "a texture let go at a held slot's null";
/// The key of [`LET_GO`]'s [`Gone`] in a texture's private data.
#[cfg(feature = "diagnostics")]
const LET_GO_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f15);

/// Diagnostics ([`LET_GO`]): the host slot `slot` of the title slot at
/// `handle` is made null while the title's pool has not the slot back, and
/// lets go of `texture`, which it showed (the caller holds `texture` by a
/// reference of its own beside the slot's). `others`: the other slots of
/// the heap that keep the texture, how many and the first of them; asked
/// only when something beside the slot holds it, and at most
/// [`LET_GO_LOOKS`] times a frame (it walks the heap's slots).
#[cfg(feature = "diagnostics")]
pub(crate) fn let_go_at_null(texture: &ID3D12Resource, slot: u32, handle: u64, showed: &str, others: impl FnOnce() -> (usize, Vec<u32>)) {
    /// The walks of the heap a frame, and the lines since the start.
    const LET_GO_LOOKS: u64 = 8;
    const LET_GO_SAID: u64 = 4000;
    static LOOKS: Mutex<(u64, u64)> = Mutex::new((u64::MAX, 0));
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let raw = texture.as_raw() as usize;
    let frame = crate::frame::current();
    // (The slot's reference and the caller's.)
    let beside = references(texture).saturating_sub(2);
    // SAFETY: a plain query of a live texture.
    let d = unsafe { texture.GetDesc() };
    let shape = format!(
        "{}x{}x{} levels={} format={} flags={:#x}",
        d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0, d.Flags.0
    );
    let slots = if beside == 0 {
        "none looked for".to_string()
    } else {
        let look = {
            let mut looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
            if looks.0 != frame {
                *looks = (frame, 0);
            }
            looks.1 += 1;
            looks.1 <= LET_GO_LOOKS
        };
        if look {
            let (n, first) = others();
            format!("{n} {first:?}")
        } else {
            "not looked for (the frame's walks are spent)".to_string()
        }
    };
    let said = format!(
        "slot {slot} at {handle:#x}, frame {frame}, {shape}, object {raw:#x}; it showed {showed}; references beside the slot's {beside} (other slots of the heap, lists, staged views, the texture's owner); other slots that keep it: {slots}"
    );
    let first = {
        let mut let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
        let map = let_go.get_or_insert_with(Default::default);
        let first = map.insert(raw, said.clone()).is_none();
        LET_GO_N.store(map.len(), Ordering::Relaxed);
        first
    };
    if SAID.fetch_add(1, Ordering::Relaxed) < LET_GO_SAID {
        tracing::trace!("freed view slots: a held slot's null lets go of a host texture{}: {said}", if first { "" } else { " (let go by another such null before)" });
    }
    if first {
        name(texture, || format!("let go at null: slot {slot} frame {frame} {shape}"));
        Gone::attach_as(texture, &LET_GO_KEY, LET_GO_WHAT, said);
    }
}

/// Diagnostics ([`LET_GO`]): host slot `slot` is made of `texture`; said
/// if a held slot's null let go of that texture and the host has not
/// destroyed it since.
#[cfg(feature = "diagnostics")]
pub(crate) fn shown_after_let_go(texture: &ID3D12Resource, slot: u32, by: &str) {
    if LET_GO_N.load(Ordering::Relaxed) == 0 {
        return;
    }
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(said) = let_go.as_ref().and_then(|map| map.get(&(texture.as_raw() as usize)))
        && SAID.fetch_add(1, Ordering::Relaxed) < 400
    {
        tracing::debug!(
            "freed view slots: slot {slot} is made ({by}) of a host texture a held slot's null let go of (frame {}): {said}",
            crate::frame::current()
        );
    }
}

/// What [`retire`] let go while a list made live at or before its stamp
/// ([`crate::descriptor::stage::list_watermark`]) had not ended yet (`LARP_RETIRE_HOLD=1`): such a list may name it
/// and be submitted later. Moved on by [`bury`] once no such list is live.
static RETIRED_LISTS: Mutex<std::collections::VecDeque<(u64, Retired)>> =
    Mutex::new(std::collections::VecDeque::new());

/// Objects waiting in [`RETIRED_LISTS`] now.
static HELD_FOR_LISTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `LARP_RETIRE_HOLD=1` (off by default): an object let go ([`retire`]) waits until no recorded but unsubmitted
/// list can name it, then for the submissions running, where otherwise it waits only for the submissions started
/// (and goes at once with none). Closes a use-after-free class: the title's lists record on several threads and
/// are submitted out of order. Costs memory held longer (clancy-larp measured +170 MB and the slowest 1 % of
/// frames +7 ms on an RX 7800 XT at 8 GB); meant for the 12 GB PCs of the tester profile. Port of the idea of
/// ka1qux/clancy-larp 05b4857ed1 and 58d6dbfda0 (GPL-3.0); all kinds of object, not the AMD-only subset.
fn retire_hold() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_RETIRE_HOLD").is_ok_and(|v| v.trim() == "1"))
}

/// Objects that wait for live lists now (`LARP_RETIRE_HOLD`).
pub(crate) fn held_for_lists() -> u64 {
    HELD_FOR_LISTS.load(Ordering::Relaxed)
}

/// Drops `object` once every submission running now has finished: at once
/// if none is.
pub(crate) fn retire<T: 'static>(object: T) {
    if retire_hold() {
        // (`LARP_RETIRE_HOLD=1`) A list recorded but not submitted yet may name the object and be submitted
        // later, out of the order of submissions: it waits for every list live now to have ended.
        let (stamp, oldest) = crate::descriptor::stage::list_watermark();
        if oldest <= stamp {
            RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
            HELD_FOR_LISTS.fetch_add(1, Ordering::Relaxed);
            let mut lists = RETIRED_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            lists.push_back((stamp, Retired(Box::new(object))));
            if lists.len() == 1 << 14 {
                tracing::warn!("retire hold: 16384 objects wait for a list made live long ago (LARP_RETIRE_HOLD)");
            }
            return;
        }
    }
    let started = STARTED.load(Ordering::Acquire);
    if started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    RETIRED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((started, Retired(Box::new(object))));
}

/// `LARP_RELEASE_BG=1` (off by default): offloads completed `held` / retired
/// COM and resource drops onto a dedicated low-priority background thread
/// (`larp-release-bg`) via a bounded channel, and makes speculative
/// `queue::release_held` passes non-blocking on lock contention.
pub(crate) fn release_bg() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_RELEASE_BG").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "cpu(4b): background release_held offload enabled (LARP_RELEASE_BG=1, worker larp-release-bg)"
            );
        }
        on
    })
}

/// Bounded capacity of [`ReleaseBg`]'s channel so queued batches can never
/// accumulate unbounded VRAM; when full, batches drop inline on the caller.
const RELEASE_BG_BOUND: usize = 64;

enum ReleaseBgMsg {
    Drop(Box<dyn std::any::Any + Send>),
    Flush(std::sync::Arc<(Mutex<bool>, std::sync::Condvar)>),
}

/// Dedicated low-priority background dropper with bounded channel backpressure
/// and graceful drain on flush or drop.
struct ReleaseBg {
    tx: Option<std::sync::mpsc::SyncSender<ReleaseBgMsg>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ReleaseBg {
    fn start(bound: usize) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<ReleaseBgMsg>(bound.max(1));
        let handle = std::thread::Builder::new()
            .name("larp-release-bg".into())
            .spawn(move || {
                // Low priority so COM/VRAM drops never preempt title recorders
                // or the submit thread.
                // SAFETY: calling thread's own handle.
                unsafe {
                    use windows::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    };
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                while let Ok(msg) = rx.recv() {
                    match msg {
                        ReleaseBgMsg::Drop(batch) => drop(batch),
                        ReleaseBgMsg::Flush(done) => {
                            let (lock, cv) = &*done;
                            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                            cv.notify_all();
                        }
                    }
                }
            })
            .ok()?;
        Some(Self { tx: Some(tx), handle: Some(handle) })
    }

    /// Sends `batch` to the background thread without blocking. Returns `true`
    /// if handed off, or drops `batch` inline and returns `false` when the
    /// channel is full or closed (backpressure).
    fn send_or_drop<T: Send + 'static>(&self, batch: T) -> bool {
        let boxed: Box<dyn std::any::Any + Send> = Box::new(batch);
        if let Some(tx) = &self.tx {
            match tx.try_send(ReleaseBgMsg::Drop(boxed)) {
                Ok(()) => return true,
                Err(std::sync::mpsc::TrySendError::Full(ReleaseBgMsg::Drop(b)))
                | Err(std::sync::mpsc::TrySendError::Disconnected(ReleaseBgMsg::Drop(b))) => {
                    drop(b);
                }
                Err(_) => {}
            }
        } else {
            drop(boxed);
        }
        false
    }

    /// Waits until every batch sent before this call has been dropped.
    fn flush(&self) {
        let Some(tx) = &self.tx else { return };
        let done = std::sync::Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        if tx.send(ReleaseBgMsg::Flush(done.clone())).is_err() {
            return;
        }
        let (lock, cv) = &*done;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !*guard {
            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for ReleaseBg {
    fn drop(&mut self) {
        // Closing the sender causes the worker loop to drain all remaining
        // queued items and exit cleanly.
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

static RELEASE_BG: OnceLock<Option<ReleaseBg>> = OnceLock::new();

fn release_bg_worker() -> Option<&'static ReleaseBg> {
    RELEASE_BG.get_or_init(|| ReleaseBg::start(RELEASE_BG_BOUND)).as_ref()
}

/// Sends `batch` to `larp-release-bg` when `LARP_RELEASE_BG=1`, or drops it
/// inline when off or under backpressure.
pub(crate) fn offload_drop<T: Send + 'static>(batch: T) {
    if release_bg()
        && let Some(worker) = release_bg_worker()
    {
        worker.send_or_drop(batch);
        return;
    }
    drop(batch);
}

/// Drains any batches already queued on `larp-release-bg` (used on suspend /
/// shutdown). No-op if the worker was never started.
pub(crate) fn drain_release_bg() {
    if let Some(Some(worker)) = RELEASE_BG.get() {
        worker.flush();
    }
}

/// Drops what waited for submissions up to `finished`.
fn bury(finished: u64) {
    if retire_hold() {
        let (_, oldest) = crate::descriptor::stage::list_watermark();
        let ready: Vec<Retired> = {
            let mut lists = RETIRED_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            let mut ready = Vec::new();
            while lists.front().is_some_and(|(stamp, _)| *stamp < oldest) {
                if let Some((_, object)) = lists.pop_front() {
                    ready.push(object);
                }
            }
            ready
        };
        if !ready.is_empty() {
            HELD_FOR_LISTS.fetch_sub(ready.len() as u64, Ordering::Relaxed);
            // Now the submissions running: at once with none.
            let started = STARTED.load(Ordering::Acquire);
            if started <= finished.max(FINISHED.load(Ordering::Acquire)) {
                offload_drop(ready.into_iter().map(|object| (started, object)).collect::<Vec<(u64, Retired)>>());
            } else {
                RETIRED.lock().unwrap_or_else(|e| e.into_inner()).extend(ready.into_iter().map(|o| (started, o)));
            }
        }
    }
    let done: Vec<(u64, Retired)> = {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        if retired.is_empty() {
            return;
        }
        let (done, keep) = std::mem::take(&mut *retired)
            .into_iter()
            .partition(|(at, _)| *at <= finished);
        *retired = keep;
        done
    };
    if done.is_empty() {
        return;
    }
    offload_drop(done);
}

/// Objects [`retire`] dropped at once (no submission was running) and
/// kept until a running submission finished, since the start.
static RETIREMENTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// What the layer did to the host's objects lately, newest last (sweeps
/// that let host copies go, pipeline creations and trims): said
/// once when the host device is removed ([`log_removal_context`]), with
/// what the submitting thread and the pipeline workers were doing at that
/// moment. A device the driver removes "internally" names no command, and
/// the pass that happens to notice first names only the view it was at:
/// the three such losses, in three runs, each came within 5 ms of a
/// pipeline creation that no line of the log tied to them.
static TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
/// The entries kept.
const TRAIL_MOST: usize = 96;

/// Microseconds since the first call.
pub(crate) fn now_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// The calling thread, as the log's other lines name threads.
pub(crate) fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
}

/// Notes something done to the host's objects ([`TRAIL`]).
pub(crate) fn trail(what: impl FnOnce() -> String) {
    let entry = (now_us(), thread_id(), what());
    let mut trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    if trail.len() >= TRAIL_MOST {
        trail.pop_front();
    }
    trail.push_back(entry);
}

/// What the submitting thread is doing (0 nothing: between submissions,
/// 1 preparing one, 2 waiting for the card to run it, 3 copying back what
/// it wrote), the lists of that submission, and since when ([`now_us`]).
static SUBMITTING: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn submitting(phase: u64, lists: usize) {
    SUBMITTING[1].store(lists as u64, Ordering::Relaxed);
    SUBMITTING[2].store(now_us(), Ordering::Relaxed);
    SUBMITTING[0].store(phase, Ordering::Relaxed);
}

/// What the submitting thread is doing now and for how long (the stall
/// observer's report, `crate::stall::say`).
pub(crate) fn submitting_now() -> String {
    let phase = match SUBMITTING[0].load(Ordering::Relaxed) {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    format!(
        "the submitting thread is {phase} (of {} lists) for {:.1} ms",
        SUBMITTING[1].load(Ordering::Relaxed),
        now_us().saturating_sub(SUBMITTING[2].load(Ordering::Relaxed)) as f64 / 1000.0
    )
}

/// The host queues' fences as the card has them now (the stall observer's
/// report, `crate::stall::say`): per queue the value signalled, the value
/// the card has reached, and the other queue's values it was told to wait
/// for (by [`Host::order`] and by the title's waits); the copy queue, the
/// tile mappings and the relay's fetch the same way. A queue that has not
/// reached its signal while a wait of it names a value the other has not
/// reached stands at that wait; two that so wait on each other are a cycle
/// nothing on the CPU ends (12-08, sweep sw3: the title's frame reset
/// stopped with the card idle, and the process could not be torn down).
/// Locks are only tried: a stalled thread may hold them.
pub(crate) fn fences_now() -> String {
    use crate::queues::{COMPUTE, GRAPHICS};
    let Some(host) = host() else { return "card fences: no host device".to_owned() };
    // SAFETY: plain queries of our own fences.
    let reached = |f: &ID3D12Fence| unsafe { f.GetCompletedValue() };
    let r = [reached(&host.fences[GRAPHICS]), reached(&host.fences[COMPUTE])];
    let s = [host.signalled[GRAPHICS].load(Ordering::Acquire), host.signalled[COMPUTE].load(Ordering::Acquire)];
    let o = [host.ordered[GRAPHICS].load(Ordering::Acquire), host.ordered[COMPUTE].load(Ordering::Acquire)];
    let w = host.waited.try_lock().map(|w| *w).ok();
    let wait_of = |q: usize| w.map_or(0, |w| w[q]).max(o[q]);
    let other = |q: usize| if q == GRAPHICS { COMPUTE } else { GRAPHICS };
    let stands = |q: usize| r[q] < s[q] && wait_of(q) > r[other(q)];
    let mut text = String::from("card fences:");
    for (q, name) in [(GRAPHICS, "graphics"), (COMPUTE, "compute")] {
        text += &format!(
            " {name} signalled {} reached {} waits for the other at {} (ours {}, the title's {}){};",
            s[q],
            r[q],
            wait_of(q),
            w.map_or_else(|| "lock held".to_owned(), |w| w[q].to_string()),
            o[q],
            if stands(q) { " STANDS AT A WAIT" } else { "" }
        );
    }
    let copy_waited = host.copy_waited.try_lock().map(|w| *w).ok();
    text += &format!(
        " copy sent {} reached {} (queues wait for {});",
        host.copy_sent.load(Ordering::Acquire),
        reached(&host.copy_fence),
        copy_waited.map_or_else(|| "lock held".to_owned(), |w| format!("{w:?}"))
    );
    text += &format!(
        " tiles sent {} reached {} (copy waits for {});",
        host.tiles_sent.load(Ordering::Acquire),
        reached(&host.tiles_fence),
        host.tiles_waited.load(Ordering::Acquire)
    );
    text += &match RELAY_FETCH.try_lock() {
        Ok(mark) => match mark.as_ref() {
            Some(m) => format!(" relay fetch {} reached {} (compute told {});", m.value, reached(&m.fence), m.told),
            None => " relay fetch none;".to_owned(),
        },
        Err(_) => " relay fetch lock held;".to_owned(),
    };
    text += &format!(
        " submissions started {} finished {}",
        STARTED.load(Ordering::Acquire),
        FINISHED.load(Ordering::Acquire)
    );
    if stands(GRAPHICS) && stands(COMPUTE) {
        text += "; THE TWO QUEUES WAIT ON EACH OTHER";
    }
    text
}

/// What was going on when the host device went: whether a submission was
/// on the card, the pipeline creations running,
/// and the trail.
pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    let phase = SUBMITTING[0].load(Ordering::Relaxed);
    // Submissions sent ahead ([`late`]) run on the card whatever the
    // submitting thread is doing.
    let open = STARTED.load(Ordering::Relaxed).saturating_sub(FINISHED.load(Ordering::Relaxed));
    let card = match (phase, open) {
        (2, _) => String::new(),
        (_, 0) => " (nothing of ours was running on the card)".to_owned(),
        (_, n) => format!(" ({n} submissions started and not finished)"),
    };
    let phase = match phase {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    let mut text = format!(
        "the submitting thread was {phase}{card}, of {} lists, for {:.1} ms; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        STARTED.load(Ordering::Relaxed),
        FINISHED.load(Ordering::Relaxed),
    );
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write!(text, "; the last {} things done, newest last:", trail.len());
    for (at, thread, what) in trail.iter() {
        let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
    }
    text
}

/// Says [`removal_context`] in the log, once: called by whoever finds the
/// host device removed. Then the flights still in the line, with their
/// lists' pipelines (those the relay took out of it to land are said
/// where it finds the removal, [`Host::relay_land`]); not waited for if
/// another thread holds the line.
pub(crate) fn log_removal_context() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SAID.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::error!("device removal: {}", removal_context());
    // What the driver says of the removal and what our pipelines held
    // (BACKLOG 1r: build 33's removal on a 5080 had no fault and no TDR).
    if let Some(host) = host() {
        tracing::error!("device removal: {}", removal_state(&host.device));
    }
    tracing::error!(
        "device removal: {}; {}; {}; {}",
        crate::pipeline::host::alive(),
        crate::nvprofile::heap_state(),
        crate::heaps::memory_note(),
        crate::pipeline::blobs::recent_note()
    );
    let line = match LINE.try_lock() {
        Ok(line) => line,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            tracing::error!("device removal: the line of flights sent ahead was held by another thread; its flights are not said");
            return;
        }
    };
    let flights = flights_of(&line);
    if !flights.is_empty() {
        say_flights(&flights, "in the line at the removal", 0, true);
    }
}

/// At a removal, with or without `LARP_D3D12_DRED`: the device state the
/// runtime's removed-data gives (`GetDeviceState`: hung, fault, page fault
/// or unknown) and the page fault, each said as found, none or a failed
/// query (the runtime answers only where the data was switched on).
fn removal_state(device: &ID3D12Device) -> String {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_DRED_DEVICE_STATE_FAULT, D3D12_DRED_DEVICE_STATE_HUNG, D3D12_DRED_DEVICE_STATE_PAGEFAULT,
        D3D12_DRED_DEVICE_STATE_UNKNOWN, ID3D12DeviceRemovedExtendedData1, ID3D12DeviceRemovedExtendedData2,
    };
    let state = match device.cast::<ID3D12DeviceRemovedExtendedData2>() {
        // SAFETY: a plain query of the removed device's data.
        Ok(dred) => match unsafe { dred.GetDeviceState() } {
            D3D12_DRED_DEVICE_STATE_UNKNOWN => "device state: unknown".to_owned(),
            D3D12_DRED_DEVICE_STATE_HUNG => "device state: hung".to_owned(),
            D3D12_DRED_DEVICE_STATE_FAULT => "device state: fault".to_owned(),
            D3D12_DRED_DEVICE_STATE_PAGEFAULT => "device state: page fault".to_owned(),
            other => format!("device state: {}", other.0),
        },
        Err(e) => format!("device state: query failed (no removed-data interface 2: {e})"),
    };
    let fault = match device.cast::<ID3D12DeviceRemovedExtendedData1>() {
        // SAFETY: a plain query; the output is the runtime's.
        Ok(dred) => match unsafe { dred.GetPageFaultAllocationOutput1() } {
            Ok(f) if f.PageFaultVA == 0 => "page fault: none".to_owned(),
            Ok(f) => format!("page fault: at {:#x}", f.PageFaultVA),
            Err(e) => format!(
                "page fault: query failed ({e}{})",
                if dred_on() { "" } else { "; device-removed data is off, LARP_D3D12_DRED=faults records it" }
            ),
        },
        Err(e) => format!("page fault: query failed (no removed-data interface: {e})"),
    };
    format!("{state}; {fault}")
}

/// Time spent in submissions since the last frame-rate line, in
/// microseconds: preparing them on the CPU (title memory copies, texture
/// detiling), then waiting for the GPU.
static SUBMISSION_US: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// Since the last frame-rate line: the `ExecuteCommandLists` calls that sent
/// a submission's gathered helper lists, and the lists they sent
/// ([`Host::helpers_send`]): each list beyond one per call is a call saved.
static COALESCED_SENDS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// After submissions: shader-written ranges compared and copied back into
/// title memory (microseconds, bytes that differed), since the last
/// frame-rate line.
static COPY_BACK: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// The card's clock, for the frame line of every run, in microseconds since
/// the last one: how long the card had nothing of ours queued on either
/// host queue; how much of that while the thread that holds the submission
/// lock was working (the card idle behind us: preparing and copying back
/// are done with the card standing); how long that thread stood waiting for
/// the card; how long both host queues had something of ours to run with
/// neither standing at a wait for the other (the card could run both); and
/// per queue how long it stood at a wait for the other ([`card_clock_held`]).
///
/// Every send of lists to a queue is followed by a signal on a fence of the
/// clock's own for that queue ([`Host::card_sent`]). A thread of the clock
/// per queue waits for the newest signal on it and notes the moment the
/// card reached it with nothing newer sent; the next send to that queue
/// ends that queue's idle stretch.
static CARD_CLOCK_US: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Of the thread that holds the submission lock: the microseconds it has
/// worked so far (preparing, copying back; not its waits for the card), and
/// since when it works now ([`now_us`] plus one; 0: it does not).
static WORKING: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The thread that holds the submission lock starts (`on`) or stops
/// working; whether it worked until now.
fn working(on: bool) -> bool {
    let now = now_us() + 1;
    let since = WORKING[1].swap(if on { now } else { 0 }, Ordering::Relaxed);
    if since != 0 {
        WORKING[0].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
    since != 0
}

/// [`WORKING`] as of now: microseconds worked so far.
fn worked() -> u64 {
    let since = WORKING[1].load(Ordering::Relaxed);
    let now = if since != 0 { (now_us() + 1).saturating_sub(since) } else { 0 };
    WORKING[0].load(Ordering::Relaxed) + now
}

/// The thread that holds the submission lock stood waiting for the card
/// from `since` until now ([`CARD_CLOCK_US`]).
fn stood(since: std::time::Instant) {
    CARD_CLOCK_US[2].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// What [`CARD_CLOCK_US`] is measured with.
struct CardClock {
    /// A fence per host queue.
    fences: [ID3D12Fence; 2],
    /// The host's own fence per host queue ([`Host::fences`]), which a
    /// queue's wait for the other names.
    host: [ID3D12Fence; 2],
    state: Mutex<ClockState>,
    /// Per queue: a signal was sent.
    sent: [std::sync::Condvar; 2],
    /// Per queue: a wait for the other queue was put on it.
    waits: [std::sync::Condvar; 2],
}

/// [`CardClock`]'s state.
struct ClockState {
    /// Signals sent so far on each queue's fence.
    sent: [u64; 2],
    /// Per queue, since when the card has reached its last signal (`None`
    /// while something sent to it is not run).
    idle: [Option<std::time::Instant>; 2],
    /// While both are idle: since when, and what [`worked`] said then.
    none: Option<(std::time::Instant, u64)>,
    /// Per queue, the waits for the other queue put on it and not yet
    /// watched, oldest first: the signals sent on its fence before the
    /// wait, and the value of the other queue's host fence it waits for.
    waits: [std::collections::VecDeque<(u64, u64)>; 2],
    /// Per queue, while it stands at a wait for the other queue (what was
    /// sent to it before the wait has run, the other has not reached the
    /// wait's value): since when.
    held: [Option<std::time::Instant>; 2],
    /// While both have something sent and not run and neither stands at a
    /// wait for the other: since when.
    both: Option<std::time::Instant>,
}

/// After a change of a queue's idle or held time: starts or ends the
/// stretch in which both queues run something ([`ClockState::both`]).
fn clock_both(state: &mut ClockState) {
    let on = (0..2).all(|q| state.idle[q].is_none() && state.held[q].is_none());
    if on {
        state.both.get_or_insert_with(std::time::Instant::now);
    } else if let Some(since) = state.both.take() {
        CARD_CLOCK_US[3].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// The clock's second thread for host queue `queue`: for each wait for the
/// other queue put on it, in order, notes from when the queue stands at
/// the wait (what was sent before it has run) until the other queue has
/// reached the wait's value.
fn card_clock_held(clock: &'static CardClock, queue: usize) {
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let reached = |fence: &ID3D12Fence, value: u64| {
        // SAFETY: a plain query; the fence and this thread's event.
        unsafe {
            if fence.GetCompletedValue() < value && fence.SetEventOnCompletion(value, event).is_ok() {
                WaitForSingleObject(event, INFINITE);
            }
        }
    };
    let other = crate::queues::other(queue);
    loop {
        let (before, value) = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            loop {
                if let Some(wait) = state.waits[queue].pop_front() {
                    break wait;
                }
                state = clock.waits[queue].wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        reached(&clock.fences[queue], before);
        // SAFETY: a plain query.
        if unsafe { clock.host[other].GetCompletedValue() } >= value {
            continue;
        }
        {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            state.held[queue] = Some(std::time::Instant::now());
            clock_both(&mut state);
        }
        reached(&clock.host[other], value);
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(since) = state.held[queue].take() {
            CARD_CLOCK_US[4 + queue].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        clock_both(&mut state);
    }
}

// SAFETY: fences (free-threaded) behind a lock.
unsafe impl Send for CardClock {}
// SAFETY: as above.
unsafe impl Sync for CardClock {}

/// The clock's thread for host queue `queue`: waits for the newest signal
/// sent to it and notes when the card got there with nothing newer behind
/// it.
fn card_clock_watch(clock: &'static CardClock, queue: usize) {
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let other = crate::queues::other(queue);
    let mut seen = 0;
    loop {
        let target = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            while state.sent[queue] == seen {
                state = clock.sent[queue].wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.sent[queue]
        };
        // SAFETY: the clock's fence and this thread's event.
        unsafe {
            if clock.fences[queue].SetEventOnCompletion(target, event).is_ok() {
                WaitForSingleObject(event, INFINITE);
            }
        }
        seen = target;
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sent[queue] == target && state.idle[queue].is_none() {
            let now = std::time::Instant::now();
            state.idle[queue] = Some(now);
            clock_both(&mut state);
            if state.idle[other].is_some() {
                state.none = Some((now, worked()));
            }
        }
    }
}

/// Presents sent ahead ([`late`]), since the last frame-rate line: how many
/// earlier ones the card had not finished at each, how long the swap
/// chain's `Present` took, and how long after that call the present's own
/// flight landed (the card had copied the frame to the back buffer). For
/// the question of how far the title's frames run ahead of the picture.
#[derive(Default)]
struct PresentsAhead {
    /// Presents in the air by the submission they flew as, and when their
    /// `Present` returned.
    flying: std::collections::VecDeque<(u64, std::time::Instant)>,
    presents: u64,
    /// Earlier presents in the air at a present: summed, the most.
    air: (u64, u64),
    /// `Present` calls, microseconds: summed, the longest.
    call: (u64, u64),
    /// From `Present` returning to the flight landing, microseconds:
    /// landings, summed, the longest.
    land: (u64, u64, u64),
}

static PRESENTS_AHEAD: Mutex<Option<PresentsAhead>> = Mutex::new(None);

fn presents_ahead() -> std::sync::MutexGuard<'static, Option<PresentsAhead>> {
    PRESENTS_AHEAD.lock().unwrap_or_else(|e| e.into_inner())
}

/// A present sent ahead as submission `flown`, with `air` earlier ones not
/// finished, whose `Present` took `call`.
fn present_ahead(flown: u64, air: u64, call: std::time::Duration) {
    let mut p = presents_ahead();
    let p = p.get_or_insert_with(PresentsAhead::default);
    let us = call.as_micros() as u64;
    p.presents += 1;
    p.air = (p.air.0 + air, p.air.1.max(air));
    p.call = (p.call.0 + us, p.call.1.max(us));
    p.flying.push_back((flown, std::time::Instant::now()));
}

/// Submissions up to `last` have landed: the presents among them.
fn presents_landed(last: u64) {
    let mut p = presents_ahead();
    let Some(p) = p.as_mut() else { return };
    while let Some(&(flown, since)) = p.flying.front() {
        if flown > last {
            break;
        }
        p.flying.pop_front();
        let us = since.elapsed().as_micros() as u64;
        p.land = (p.land.0 + 1, p.land.1 + us, p.land.2.max(us));
    }
}

/// For the frame-rate line: [`PresentsAhead`].
fn presents_ahead_line() {
    let mut p = presents_ahead();
    let Some(p) = p.as_mut() else { return };
    if p.presents == 0 {
        return;
    }
    let n = p.presents as f64;
    tracing::debug!(
        "presents sent ahead: {} since the last line; earlier presents the card had not finished at each: {:.2} on \
         average, {} at most; the swap chain's Present call {:.2} ms on average, {:.1} ms the longest; from that call \
         to the present's flight landing {:.1} ms on average, {:.1} ms the longest ({} landed)",
        p.presents,
        p.air.0 as f64 / n,
        p.air.1,
        p.call.0 as f64 / n / 1000.0,
        p.call.1 as f64 / 1000.0,
        if p.land.0 == 0 { 0.0 } else { p.land.1 as f64 / p.land.0 as f64 / 1000.0 },
        p.land.2 as f64 / 1000.0,
        p.land.0,
    );
    (p.presents, p.air, p.call, p.land) = (0, (0, 0), (0, 0), (0, 0, 0));
}

/// For the frame-rate line: [`CARD_CLOCK_US`] per frame, `ms` being the
/// frame's time. Returns the card's busy share by this count, in percent.
fn card_clock_line(frames: f64, ms: f64) -> f64 {
    let [idle, behind, stood, both, graphics, compute] =
        CARD_CLOCK_US.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
    let busy = if ms > 0.0 { (100.0 * (1.0 - idle / ms)).clamp(0.0, 100.0) } else { 0.0 };
    tracing::debug!(
        "the card's clock per frame: nothing of ours queued {idle:.1} ms (the card about {:.0}% busy by this count), \
         {behind:.1} ms of that while the submitting thread was working (the card idle behind us), the rest while the title \
         had not submitted; the submitting thread stood waiting for the card {stood:.1} ms; both host queues had \
         something of ours to run, neither standing at a wait for the other, {both:.1} ms; standing at a wait for \
         the other queue: the graphics queue {graphics:.1} ms, the compute queue {compute:.1} ms",
        busy
    );
    crate::queues::stats_line(frames, [graphics, compute], both);
    busy
}

/// Of the preparing: title memory copies (microseconds, bytes), since the
/// last frame-rate line.
pub(crate) static PREPARING: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// Host buffers made since the start, as (count, bytes): in the upload heap
/// (staging, list scratch), shared with the processor (host copies of title
/// memory) and the graphics card's own (indirect arguments, twins' copies).
/// For the memory line: against what is alive, they show what was let go.
pub(crate) static MADE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// What of that is alive now, for the memory line (`MADE` counts what was
/// ever made: 42,607 upload buffers, 77.9 GB, in five minutes of one run,
/// and nothing said how many were alive): host lists; the lists' scratch
/// chunks and their bytes; of those, the chunks no list holds (kept for the
/// next list, [`Spare`]) and their bytes; chunks taken from those kept
/// instead of made, since the start; and the lists' other upload buffers
/// (texture data copied from buffers, scratch too big for a chunk) and
/// their bytes.
pub(crate) static ALIVE: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// About host lists, for the memory line: lists made by the host since the
/// start; preludes made (a list's second list, for its prelude or its list
/// behind, made when it first needs one, [`HostList::prelude`]); and, in
/// diagnostics builds, the bytes the process's private memory grew by while
/// lists were being made
/// (what a list costs: host objects with the driver's command memory; 631
/// lists were alive in one run, each with a prelude it may never use).
/// Then the lists alive that were never reset since they were made: the
/// host sides of title lists the title made and has not used (a host list
/// cost 0.68 MB of private memory in one run: 431 MB for the 632 the title
/// makes at its start).
pub(crate) static LISTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The process's private bytes (around the making of lists).
#[cfg(feature = "diagnostics")]
pub(crate) fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PagefileUsage as u64
}

/// The process's private memory that is in the PC's physical memory (the
/// performance panel's RAM row). The private bytes are not that on
/// Windows: they count every page committed, touched or not, and whatever
/// else the system charges to the process's commit. Windows reports the
/// private working set in the longer form of the counters
/// (`PROCESS_MEMORY_COUNTERS_EX2`, Windows 10 22H2 on); a system that
/// fills only the short form leaves the field 0, or refuses the longer
/// one, and the private bytes stand in: an older Windows, and Wine, whose
/// private bytes are the anonymous memory resident or swapped out, so the
/// same thing already.
pub(crate) fn private_resident() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    /// `PROCESS_MEMORY_COUNTERS_EX2`: `cb`, the page faults, six sizes
    /// (the working set's and the quotas'), `PagefileUsage`, its peak and
    /// `PrivateUsage`, `PrivateWorkingSetSize`, `SharedCommitUsage`.
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        _page_faults: u32,
        _before: [usize; 6],
        pagefile: usize,
        _between: [usize; 2],
        private_working_set: usize,
        _shared_commit: u64,
    }
    let mut c = Counters { cb: size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: our own process; the structure begins as the short form does
    // and `cb` says its whole size, which is what the call may fill.
    let filled = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
    if filled && c.private_working_set != 0 {
        return c.private_working_set as u64;
    }
    // The short form, which every system fills.
    c = Counters { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: as above; the short form is the structure's beginning, up
    // to the peak of `PagefileUsage`.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    c.pagefile as u64
}

/// What the runtime does when the host GPU fails for good: report it like a
/// crash and end the run. The console has no such state, and carrying on
/// draws nothing at seconds per frame.
static ON_FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();

/// Sets what a host GPU failure does (the runtime's crash report).
pub fn on_failure(report: fn(&str) -> !) {
    let _ = ON_FAILURE.set(report);
}

/// What the runtime prints with the diagnostics report, after the GPU side's
/// lines (`larp-hle`: the storage module's counts, the settings
/// manager's update), in the order they were added.
static ON_REPORT: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Adds to what the runtime prints with each diagnostics report.
pub fn on_report(report: fn()) {
    ON_REPORT.lock().unwrap_or_else(|e| e.into_inner()).push(report);
}

/// What the runtime prints with each report in every build, release too
/// (`larp-hle` gameinput's line).
static ON_EVERY_REPORT: OnceLock<fn()> = OnceLock::new();

/// Sets what the runtime prints with each report, in every build.
pub fn on_every_report(report: fn()) {
    let _ = ON_EVERY_REPORT.set(report);
}

/// What each of the layer's threads that does a frame's work beside the
/// title's threads calls first (`larp-hle`'s placement: binds it where
/// the title's threads run).
static ON_FRAME_THREAD: OnceLock<fn()> = OnceLock::new();

/// Sets what each of the layer's frame threads calls first.
pub fn on_frame_thread(start: fn()) {
    let _ = ON_FRAME_THREAD.set(start);
}

/// Called first by each of the layer's frame threads: the relay, its
/// helper and the lander, the memory value watcher, the shadow refresh
/// workers, the texture thread, the frame pacer. The layer's other
/// threads (pipeline compiles, writers, watchers, the window) do not call
/// it.
pub(crate) fn frame_thread() {
    if let Some(start) = ON_FRAME_THREAD.get() {
        start();
    }
}

/// Set once a creation found the host device removed ([`creation_lost`]):
/// from then on the creations that look at it ([`lost`]) make no call to
/// the device. Before it, a removal seen only by creations went on for a
/// while (a committed buffer after each placed one, uploads tried again and
/// again, a long queue of pipelines) until the driver itself crashed, and the
/// run never said "host GPU failure".
static LOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a creation found the host device removed ([`creation_lost`]).
pub(crate) fn lost() -> bool {
    LOST.load(Ordering::Acquire)
}

/// Whether `e`, a creation's failure, means the device is gone: a loss code,
/// or any other code while the device's removal reason (`removed`, asked only
/// then) is one. Running out of memory on a healthy device is not.
fn loss_of(e: &windows::core::Error, removed: impl FnOnce() -> windows::core::Result<()>) -> bool {
    crate::pipeline::blobs::device_lost(crate::pipeline::blobs::creation_failure(e.clone(), removed).code())
}

/// Whether the creation of `what` failed with `e` because the host device is
/// gone. The first thread to find it ends the run ([`fail`]: "host GPU
/// failure"), on a thread of its own, since the caller may hold a lock of its
/// own that the report takes (a heap of views being made, a list's upload) and
/// lets go of it on the way back with nothing made; the report is made inline
/// if no thread can be had, or nothing would ever end the run. The others, and
/// every creation after it, are only told so and return without a further call
/// to the device.
pub(crate) fn creation_lost(e: &windows::core::Error, what: &str) -> bool {
    if lost() {
        return true;
    }
    // SAFETY: a plain query of the live device.
    let removed = || HOST.get().and_then(Option::as_ref).map_or(Ok(()), |host| unsafe { host.device.GetDeviceRemovedReason() });
    if !loss_of(e, removed) {
        return false;
    }
    if !LOST.swap(true, Ordering::AcqRel) {
        let text = format!("host GPU failure: {what} on a removed device: {e}");
        let inline = text.clone();
        if std::thread::Builder::new()
            .name("larp-device-lost".into())
            .spawn(move || fail(format_args!("{text}")))
            .is_err()
        {
            fail(format_args!("{inline}"));
        }
    }
    true
}

#[cfg(test)]
#[test]
fn a_creation_on_a_removed_device_is_a_loss_and_out_of_memory_on_a_healthy_one_is_not() {
    use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY};
    // A healthy device: the creation's own error, out of memory included, is no loss.
    for code in [E_INVALIDARG, E_OUTOFMEMORY, E_FAIL] {
        assert!(!loss_of(&code.into(), || Ok(())), "{code:?}");
    }
    // A plain failure on a hung or removed device is one.
    assert!(loss_of(&E_FAIL.into(), || Err(DXGI_ERROR_DEVICE_HUNG.into())));
    assert!(loss_of(&E_OUTOFMEMORY.into(), || Err(DXGI_ERROR_DEVICE_REMOVED.into())));
    // A removal reason that is no loss is none.
    assert!(!loss_of(&E_INVALIDARG.into(), || Err(E_FAIL.into())));
    // A loss reported by the creation itself is not asked about again.
    for code in
        [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DRIVER_INTERNAL_ERROR]
    {
        assert!(loss_of(&code.into(), || panic!("not asked")), "{code:?}");
    }
}

/// Ends the run on a host GPU failure: what failed, the removal reason and
/// the debug layer's first error, if any (`LARP_D3D12_DEBUG=1` names
/// the command, on a D3D12 that has the layer).
pub(crate) fn fail(what: std::fmt::Arguments) -> ! {
    let mut text = what.to_string();
    let mut removed = false;
    if let Some(host) = host() {
        // SAFETY: a plain query.
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            removed = true;
            text.push_str(&format!("; device removed: {e}"));
            // A copy, upload or view thread can find the removal before a
            // submitting thread does: device-removed data is collected here
            // too, or that first failure loses the fault address and the
            // lists' breadcrumbs (gamingwithhomie/larp 1072b96, vanya890).
            if dred_on() && !has_dred_report(&text) {
                text.push_str(&host.removal_data(&[]));
            }
            log_removal_context();
        }
        match host.log_messages() {
            Some(first) => text.push_str(&format!("; debug layer: {first}")),
            None if host.messages.is_none() => text.push_str(
                "; no debug layer messages (LARP_D3D12_DEBUG=1, where the D3D12 has the layer; \
                 vkd3d-proton has none, and reports a fault in its own log with VKD3D_CONFIG=fault and \
                 VKD3D_DEBUG=err)",
            ),
            None => {}
        }
    }
    tracing::error!("{text}");
    // The card driver's dump of the fault, if Aftermath is on: written by
    // a thread of the driver's, which the end of the process would cut off.
    #[cfg(feature = "aftermath")]
    if removed {
        crate::aftermath::wait_dump();
    }
    // vkd3d-proton marks the device removed before it writes its fault
    // report (up to 5 s to see the loss, 1 s for the driver's report: its
    // `device.c`, `d3d12_device_report_fault`); ending the process at once
    // would cut the report off.
    if removed && let Some(config) = vkd3d_reports_faults() {
        tracing::error!("device removal: the process ends in 6 s, after vkd3d-proton's fault report (VKD3D_CONFIG={config})");
        std::thread::sleep(std::time::Duration::from_secs(6));
    }
    match ON_FAILURE.get() {
        Some(report) => report(&text),
        None => std::process::abort(),
    }
}

/// `LARP_SEND_OBJECTS_ONCE` (on; `=0` off): a buffer object several lists of
/// one submission used under an open write lock goes up once, not once per
/// list ([`Host::submit`]'s uploads).
fn send_objects_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_SEND_OBJECTS_ONCE").is_ok_and(|v| v.trim() == "0");
        tracing::info!(on, "submission: each buffer object goes up once a submission (LARP_SEND_OBJECTS_ONCE=0: once a list)");
        on
    })
}

/// `LARP_ALIAS_POOL_EVICT=1` (off by default): migrates surviving textures and
/// evicts stale buffers/slots referencing superseded alias-pool heaps after a
/// renderer reset (larpcity/larp #2634).
pub(crate) fn alias_pool_evict_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_ALIAS_POOL_EVICT").ok().as_deref() == Some("1"))
}

/// `LARP_EARLY_COPY_FENCE` (on; `=0` off): the copy queue's fence is
/// signalled right after a submission's uploads ([`Host::submit`]).
fn early_copy_fence() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_EARLY_COPY_FENCE").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "submission: the copy queue's fence is signalled right after the uploads (LARP_EARLY_COPY_FENCE=0: where \
             the first list goes behind them)"
        );
        on
    })
}

/// Whether the failure text already includes a DRED report from a submission path.
fn has_dred_report(text: &str) -> bool {
    ["; page fault", "; breadcrumbs", "; no device-removed data", "; no breadcrumbs"]
        .iter()
        .any(|marker| text.contains(marker))
}

#[cfg(test)]
#[test]
fn failure_text_detects_existing_dred_report() {
    for report in [
        "; page fault at 0x1234",
        "; breadcrumbs (done/count, list) []",
        "; no device-removed data from this D3D12",
        "; no breadcrumbs (0x887A0004)",
    ] {
        assert!(has_dred_report(report), "{report}");
    }
    assert!(!has_dred_report("host GPU device removed after a submission"));
}

/// `VKD3D_CONFIG`, if it asks vkd3d-proton for its fault report or its
/// breadcrumbs (`fault`, `breadcrumbs`, `breadcrumbs_sync`,
/// `breadcrumbs_trace`: whole names between commas or semicolons, as it
/// reads them).
fn vkd3d_reports_faults() -> Option<String> {
    let config = std::env::var("VKD3D_CONFIG").ok()?;
    config
        .split([',', ';'])
        .any(|o| o == "fault" || o == "breadcrumbs" || o == "breadcrumbs_sync" || o == "breadcrumbs_trace")
        .then_some(config)
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();

/// The host GPU, created on first use; `None` without one (a run then
/// behaves as before: nothing executes).
pub(crate) fn host() -> Option<&'static Host> {
    HOST.get_or_init(|| match create() {
        Ok(host) => Some(host),
        Err(e) => {
            tracing::error!(error = %e, "host device: no D3D12 device; command lists will not run");
            None
        }
    })
    .as_ref()
}

/// The card the device is made on: the first hardware adapter DXGI lists
/// by its high-performance preference that takes a D3D12 device, so a
/// laptop with an integrated and a discrete card plays on the discrete one
/// (the default adapter, `None`, can be the integrated card: the one the
/// laptop's screen hangs off). `LARP_ADAPTER=default` keeps the default.
/// None when DXGI has no such list (the default adapter is used).
pub(crate) fn fastest_adapter() -> Option<IDXGIAdapter1> {
    if std::env::var("LARP_ADAPTER").is_ok_and(|v| v.eq_ignore_ascii_case("default")) {
        tracing::info!("graphics card: the default adapter (LARP_ADAPTER=default)");
        return None;
    }
    // SAFETY: DXGI factory and adapter queries with valid out pointers.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        for i in 0.. {
            let Ok(adapter) =
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            // Can it make the device (a test with no device kept)?
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, std::ptr::null_mut::<Option<ID3D12Device>>()).is_err() {
                continue;
            }
            let name = String::from_utf16_lossy(&desc.Description);
            let name = name.trim_end_matches(' ');
            tracing::info!(
                card = name,
                mb = desc.DedicatedVideoMemory / (1 << 20),
                "graphics card: the fastest the system lists (LARP_ADAPTER=default for the default adapter)"
            );
            return Some(adapter);
        }
    }
    None
}

fn create() -> windows::core::Result<Host> {
    // Before the device: vkd3d-proton reads its options when it is made.
    crate::pipeline::prepare_host();
    // The 12-15 ports' switches that are otherwise read at their first use (a barrier, a
    // dispatch over the limit, a readback object): read and said here, once, at the start.
    let _ = crate::pixguards::get();
    let _ = crate::aliasfresh::layouts_on();
    let _ = crate::copyback::readbacks::snapshot_under_count();
    // And PIX's capture libraries hook its making.
    crate::pix::load();
    // And NVIDIA's Aftermath takes no device made before it was enabled.
    #[cfg(feature = "aftermath")]
    crate::aftermath::enable();
    // And NVIDIA's driver applies this program's profile to the process,
    // which has the shader heap setting from here on.
    crate::nvprofile::apply();
    // SAFETY: plain D3D12 object creation with valid descriptions.
    unsafe {
        // The debug layer under its switch, in every build: a fault that
        // shows only at a release build's frame times is looked for there.
        let debug = std::env::var_os("LARP_D3D12_DEBUG").is_some();
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, "D3D12 debug layer: not available (LARP_D3D12_DEBUG)"),
            }
            // GPU-based validation (`LARP_D3D12_GBV`): out-of-range
            // descriptor heap indices and the like become messages naming
            // the command instead of page faults. Without state tracking
            // (directly indexed textures are not transitioned).
            if std::env::var_os("LARP_D3D12_GBV").is_some()
                && let Some(l) = &layer
            {
                if let Ok(d1) = l.cast::<ID3D12Debug1>() {
                    d1.SetEnableGPUBasedValidation(true);
                }
                if let Ok(d2) = l.cast::<ID3D12Debug2>() {
                    d2.SetGPUBasedValidationFlags(
                        D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING,
                    );
                }
                tracing::debug!("D3D12 debug layer: GPU-based validation on (LARP_D3D12_GBV)");
            }
        }
        // Device-removed data (the command that faulted, the faulting
        // address), read when the device is removed.
        if dred_on() {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                if crumbs_on() {
                    dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                } else {
                    dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_OFF);
                }
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                if crumbs_on() {
                    tracing::info!("device-removed data on (LARP_D3D12_DRED): breadcrumbs and page faults");
                } else {
                    tracing::info!("device-removed data on (LARP_D3D12_DRED=faults): page faults only");
                }
            } else {
                tracing::warn!("device-removed data asked (LARP_D3D12_DRED) but this D3D12 gave no settings for it");
            }
        }
        let mut device: Option<ID3D12Device> = None;
        match fastest_adapter() {
            Some(adapter) => D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?,
            None => D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?,
        }
        let device = device.ok_or_else(windows::core::Error::empty)?;
        // Before Streamline/NGX or anything else has a static sampler.
        crate::pipeline::samplers::prime(&device);
        crate::sampler::probe_point_mip(&device);
        // Before any swap chain is made.
        crate::streamline::init(&device);
        crate::tdr::log();
        // A test of a smaller card (`LARP_EMULATE_CARD_BALLAST_MB`, off by default).
        crate::ballast::make(&device);
        #[cfg(feature = "aftermath")]
        crate::aftermath::initialize(&device);
        enhanced_barriers(&device)?;
        // The runtime's background work (the driver compiling shaders again
        // on the "D3D Background Thread"s, for minutes after pipelines were
        // made or loaded): while those threads ran, the same shot took
        // 1,000-1,200 ms a frame, and 830-950 ms from the moment they
        // stopped (one run). It is not switched off (whether the card is
        // slower with the shaders it would then keep is not known); its
        // threads are kept on one core, away from the title's
        // (`LARP_BACKGROUND_CORES`, `background.rs`).
        crate::background::confine();
        // the widest wave the GPU runs: 32 (NVIDIA) gets console wave64 compute programs whose
        // cross-lane code stays in 32-lane halves translated for waves of 32
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        if device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
            .is_ok()
        {
            tracing::info!(min = o1.WaveLaneCountMin, max = o1.WaveLaneCountMax, "host device: wave lanes");
            larp_shader::emit::set_host_max_wave(o1.WaveLaneCountMax);
        }
        // NVIDIA's graphics stages add `USER_ZERO` to user-data rows (#2811).
        // AMD's (0x1002) get the Radeon measures: set before any worker, heap
        // probe or translation cache key is made (port of vodka ad61e45, Radeon
        // support, GPL-3.0).
        {
            use windows::Win32::Graphics::Dxgi::{
                CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
            };
            let ids = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()))
                .and_then(|a| a.GetDesc1())
                .map(|d| (d.VendorId, d.DeviceId))
                .ok();
            let is_nvidia = ids.is_some_and(|(vendor, _)| vendor == 0x10de);
            let is_amd = ids.is_some_and(|(vendor, _)| vendor == 0x1002);
            let rdna2 = is_amd && ids.is_some_and(|(_, id)| larp_shader::emit::rdna2_device(id));
            larp_shader::emit::set_host_nvidia(is_nvidia);
            larp_shader::emit::set_host_amd(is_amd);
            larp_shader::emit::set_host_rdna2(rdna2);
            // A card without DXR tier 1.1 cannot make the programs translated with ray
            // queries: software ray tracing then (`larp_shader::emit::sites::soft_rt`, unless
            // `LARP_SOFT_RT` says otherwise), set here before any translation or cache key.
            let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
            let tier = device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32)
                .map_or(0, |()| o5.RaytracingTier.0);
            if tier < D3D12_RAYTRACING_TIER_1_1.0 {
                larp_shader::emit::sites::set_host_without_queries(true);
                tracing::warn!(
                    tier = format_args!("{}.{}", tier / 10, tier % 10),
                    soft_rt = larp_shader::emit::sites::soft_rt(),
                    "host device: no DXR tier 1.1 (inline ray queries): the title's ray-tracing programs run their \
                     own walks in shader code, which find no structure and miss (the title's miss path: no RT \
                     shadows, reflections or GI hits), in place of dropping their dispatches and leaving their \
                     targets stale (LARP_SOFT_RT=0: drop them as before)"
                );
            }
            if let (true, Some((_, id))) = (is_amd, ids) {
                crate::pipeline::set_glass_safe_device(id);
                crate::amd::say_measures(id, rdna2);
            }
        }
        let messages = debug
            .then(|| device.cast::<ID3D12InfoQueue>().ok())
            .flatten();
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })?;
        let compute: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: crate::queues::compute_type(),
            Priority: crate::queues::compute_priority(),
            ..Default::default()
        })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let compute_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let copy_queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            ..Default::default()
        })?;
        let copy_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let tiles_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
            .ok();
        tracing::info!("host device: D3D12 device made");
        crate::drivercache::open_ahead(&device);
        Ok(Host {
            device,
            queues: [queue, compute],
            fences: [fence, compute_fence],
            submitted: Mutex::new([0; 2]),
            signalled: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
            waited: Mutex::new([0; 2]),
            ordered: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
            sends_made: std::sync::atomic::AtomicBool::new(false),
            sends_at: std::sync::atomic::AtomicU64::new(0),
            copy_queue,
            copy_fence,
            copy_sent: std::sync::atomic::AtomicU64::new(0),
            copy_waited: Mutex::new([0; 2]),
            tiles_fence,
            tiles_sent: std::sync::atomic::AtomicU64::new(0),
            tiles_waited: std::sync::atomic::AtomicU64::new(0),
            event,
            rtv_size,
            messages,
            presenter: Mutex::new(None),
            adapter,
        })
    }
}

/// What the host device must have for the layer's barriers: D3D12 enhanced
/// barriers (`D3D12_OPTIONS12.EnhancedBarriersSupported`), and its lists as
/// `ID3D12GraphicsCommandList7`, whose `Barrier` records them. The title's
/// barrier groups and the layer's own waits go to the host as enhanced
/// barriers (`crate::barriers`), and a title texture's host texture is
/// made in the layout the title names, which `ID3D12Device10` takes. The
/// error names the missing one; a device without it is no host device.
fn enhanced_barriers(device: &ID3D12Device) -> windows::core::Result<()> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut options).cast(), size_of_val(&options) as u32)
            .is_ok()
    };
    if !ok || !options.EnhancedBarriersSupported.as_bool() {
        return Err(windows::core::Error::new(
            DXGI_ERROR_UNSUPPORTED,
            "the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which \
             the layer requires",
        ));
    }
    device.cast::<ID3D12Device10>().map_err(|e| {
        windows::core::Error::new(
            e.code(),
            "the host device is no ID3D12Device10 (D3D12 enhanced barriers: a texture made in a layout), which the \
             layer requires",
        )
    })?;
    crate::allocators::closed_list(crate::allocators::DIRECT, device)?
        .cast::<ID3D12GraphicsCommandList7>()
        .map(drop)
        .map_err(|e| {
            windows::core::Error::new(
                e.code(),
                "the host device's command lists are no ID3D12GraphicsCommandList7 (D3D12 enhanced barriers), \
                 which the layer requires",
            )
        })
}

/// Places of a list's `held_lately`.
const HELD_LATELY: usize = 8;

/// A list's deferred work under one lock ([`HostList::refresh_batch`]): its
/// asks do what [`HostList::defer_refresh`] and [`HostList::hold_copy`] do,
/// in the same order, without taking the lock for each.
pub(crate) struct RefreshBatch<'a> {
    deferred: &'a mut Deferred,
    held_lately: &'a [std::sync::atomic::AtomicUsize; HELD_LATELY],
}

impl RefreshBatch<'_> {
    /// Room for `n` more asks, made once (the heap pass asks thousands: a
    /// vector and a set grown a doubling at a time copy and rehash twice
    /// their final size).
    pub(crate) fn reserve(&mut self, n: usize) {
        self.deferred.copies.reserve(n);
        self.deferred.refreshed.reserve(n);
    }

    /// [`HostList::defer_refresh`].
    pub(crate) fn refresh(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if self.deferred.bulk_has(&key) {
            return;
        }
        if self.deferred.refreshed.insert(key) {
            self.deferred.copies.push(Step::Refresh(shadow.clone(), address, len, ask));
        }
    }

    /// The heap pass's refreshes of `bundle` as one step in place of a
    /// `refresh` for each ([`crate::bulkrefresh`]); false, nothing done, when
    /// the list is not in a state the bulk step models (a bulk step before
    /// it, many earlier asks): the caller asks them one by one. With
    /// `check`, the old loop's keys are worked out for the comparison at the
    /// expansion.
    pub(crate) fn push_bulk(&mut self, bundle: &std::sync::Arc<crate::bulkrefresh::Bundle>, check: bool) -> bool {
        use crate::bulkrefresh::{HEAP_BULK, Meta, Run, old_plan, skipped};
        if !self.deferred.bulk_runs.is_empty() || self.deferred.refreshed.len() > 4096 {
            HEAP_BULK[1].fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let skip = skipped(&bundle.index, &self.deferred.refreshed);
        let expected = check.then(|| {
            let metas: Vec<Meta> = bundle.spans.iter().map(Meta::of).collect();
            old_plan(&metas, &self.deferred.refreshed)
        });
        let run = std::sync::Arc::new(Run { bundle: bundle.clone(), skip, expected });
        self.deferred.copies.push(Step::RefreshMany(run.clone()));
        self.deferred.bulk_runs.push(run);
        self.deferred.bulk_pending += 1;
        HEAP_BULK[0].fetch_add(1, Ordering::Relaxed);
        true
    }

    /// [`HostList::hold_copy`].
    pub(crate) fn hold(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        let copy = std::sync::Arc::as_ptr(shadow) as usize;
        let lately = &self.held_lately[(copy >> 6) % HELD_LATELY];
        let first = if lately.load(Ordering::Relaxed) == copy {
            false
        } else {
            let first = match self.deferred.copies_held.entry(copy) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(shadow.clone());
                    true
                }
                std::collections::hash_map::Entry::Occupied(_) => false,
            };
            lately.store(copy, Ordering::Relaxed);
            first
        };
        #[cfg(feature = "diagnostics")]
        {
            use crate::descriptor::host::drawstat;
            drawstat::add(if first { drawstat::COPIES_HELD } else { drawstat::COPIES_HELD_AGAIN }, 1);
        }
        first
    }
}

/// Legacy resource states of the graphics stages, which a compute list
/// cannot move a resource from or to: index buffer, render target, depth
/// write and read, pixel-shader resource, stream output, resolve
/// destination and source, shading-rate source.
const GRAPHICS_STATES: u32 = 0x2 | 0x4 | 0x10 | 0x20 | 0x80 | 0x100 | 0x1000 | 0x2000 | 0x100_0000;

/// A buffer's read state `state` as a list of the layer's own takes it
/// to: on a compute list without the graphics stages' states. (A buffer
/// goes back to common when the submission that ran it has run, so
/// within the list either holds its reads there.)
fn buffer_read_state(compute: bool, state: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_STATES {
    if compute { D3D12_RESOURCE_STATES(state.0 & !(GRAPHICS_STATES as i32)) } else { state }
}

/// A host command list, recorded from allocators of the threads that open
/// it (`crate::allocators`).
pub(crate) struct HostList {
    pub(crate) list: ID3D12GraphicsCommandList,
    /// The same list as `ID3D12GraphicsCommandList7`, for its `Barrier`
    /// (`crate::barriers`): cast once when the list is made.
    pub(crate) list7: ID3D12GraphicsCommandList7,
    /// A compute list (`crate::queues::compute_list`), with its prelude
    /// and list behind: it runs on the compute host queue only, and holds
    /// nothing of the graphics stages ([`HostList::refuse`]).
    compute: bool,
    /// Work for submission time, in recorded order.
    deferred: Mutex<Deferred>,
    /// Copies the list holds (`Deferred::copies_held`), each at the place
    /// its address falls on, 0 for none: [`HostList::hold_copy`] of one of
    /// them returns with no lock. Written with `deferred` locked, and
    /// emptied with it ([`HostList::clear`]), so a copy found here is held.
    held_lately: [std::sync::atomic::AtomicUsize; HELD_LATELY],
    /// Upload memory for data the list's draws make (expanded vertices),
    /// reused after a reset.
    scratch: Mutex<Scratch>,
    /// Words put together before they go to scratch memory
    /// ([`HostList::put_words`]).
    words: Mutex<Words>,
    /// How often [`Self::scratch`] went on to another chunk, for
    /// [`Self::put_words`].
    scratch_turns: AtomicU32,
    /// The title textures the list names, by host copy: by a use of a
    /// command of the title's ([`HostList::uses`]) or by a barrier of the
    /// title's ([`HostList::stated`]). The list moves none of them itself
    /// (`crate::barriers`): what it reads and writes is for the order
    /// between the host queues ([`Touch`]). Holding the copies keeps every
    /// texture the list names alive until it is reset, even if the title
    /// releases the resource first.
    named: Mutex<FastMap<usize, Named>>,
    /// The layouts the list's title barriers leave their textures in, in
    /// recorded order: host copy, subresource range, host layout. Applied
    /// to the textures when the list is submitted
    /// ([`HostList::layouts_submitted`]).
    entries: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, [u32; 6], u32)>>,
    /// The textures of the layer's own that the list has out of their
    /// resting state now, each with the state it is in
    /// ([`HostList::own_use`]): back there before the list closes.
    away: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, u32)>>,
    /// The twins of depth textures the list's commands name
    /// ([`HostList::holds_twin`]), by twin.
    twins: Mutex<FastMap<usize, std::sync::Arc<crate::resource::Twin>>>,
    /// The pass that draws a depth plane's twin into the plane was
    /// recorded and left the list with its own heap, graphics root
    /// signature, pipeline, target, viewport, scissor and topology
    /// ([`HostList::pass_state_left`]).
    pass_state: std::sync::atomic::AtomicBool,
    /// How often the last use of a texture the list names changed
    /// ([`HostList::uses_key`]), and how often to one that writes it
    /// ([`HostList::texture_writes`]).
    uses_changed: std::sync::atomic::AtomicU64,
    texture_writes: std::sync::atomic::AtomicU64,
    /// The list that runs just before this one with the fills done on the
    /// card ([`fill_late`]), made when the list first has such fills:
    /// most lists never have one.
    prelude: OnceLock<Option<ID3D12GraphicsCommandList>>,
    /// For `crate::copyback`: the list that runs behind the submission
    /// this list ends, copying the textures read through readback buffers
    /// that it wrote, made when it is first needed.
    behind: OnceLock<Option<ID3D12GraphicsCommandList>>,
    /// The leases of the allocators the list, its prelude and its list
    /// behind were last recorded from ([`LEASE_LIST`], [`LEASE_PRELUDE`],
    /// [`LEASE_BEHIND`]), held until that recording is done with: the list
    /// is opened again, given back ([`HostList::release`]) or dropped. The
    /// list's is `None` once given back: it holds nothing to run then.
    leases: Mutex<[Option<crate::allocators::Lease>; 3]>,
    /// The pipelines the list binds, for reports of slow submissions.
    pipelines: Mutex<crate::smallcpu::Names>,
    /// With [`shared_log`]: how the list uses each texture it names, by
    /// host copy (empty with the log off).
    shared_uses: Mutex<FastMap<usize, SharedUse>>,
    /// The work its indirect executions may still do (`indirect`): a
    /// shader-writable word, zeroed when the list is submitted, and after
    /// it what the clamp notes about mesh records. In memory the CPU maps.
    budget: OnceLock<Option<(ID3D12Resource, usize)>>,
    /// The same words in the card's own memory ([`card_budget`]), which the
    /// clamp uses instead when there is one: zeroed in the list before its
    /// first clamp, its notes copied to `budget` when the list closes.
    card_budget: OnceLock<Option<ID3D12Resource>>,
    /// Device-local scratch buffer for clamped indirect arguments (`indirect`),
    /// grown to the largest indirect execution recorded on the list.
    indirect_args: Mutex<Option<(ID3D12Resource, u64)>>,
    /// A device-local buffer constant buffer views of the list read, filled by copies on the card ([`HostList::card_constants`]):
    /// the buffer, the bytes used, and whether it is in the constant buffer
    /// state (it decays to the common state when a submission has run).
    card_constants: Mutex<Option<(ID3D12Resource, u64, bool)>>,
    /// What those copies read: the host copy (its pointer) and the title
    /// addresses (from, to), for the order between the host queues
    /// ([`Touch`]).
    card_reads: Mutex<Vec<(usize, usize, usize)>>,
    /// Whether this list recorded reads of host ray-tracing structures
    /// (`rt::structure`, `rt::heap_structures`) or writes of structures or
    /// their position copies (`rt::record_jobs`, `rt::copied`), for the order
    /// between the host queues ([`Touch`], larp #5507).
    rt_read: std::sync::atomic::AtomicBool,
    rt_write: std::sync::atomic::AtomicBool,
    /// What the title's list holds that this host list does not show, as
    /// [`Repeat`] bits; set when a submission takes it ([`HostList::mark`]).
    repeat: std::sync::atomic::AtomicU8,
    /// The copy of the colour without the interface this list recorded
    /// (`crate::hudless`; 0: none), taken at its submission.
    hudless: std::sync::atomic::AtomicU64,
    /// With [`fill_late`]: fills of this submission done on the card, in its
    /// prelude: the scratch chunk and the offset in it, the host copy and
    /// the offset in its buffer, the bytes.
    card_fills: Mutex<Vec<(ID3D12Resource, u64, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>>,
    /// With [`copy_late`]: the ranges of host copies this submission's
    /// card copies write (copy, address, bytes), declared as shaders'
    /// writes are (`Step::GpuWrite`) so that the flight's landing puts
    /// them into title memory. Set anew at each submission of the list.
    card_declared: Mutex<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>>,
    /// With [`refresh_late`]: the ranges of host copies this submission's
    /// card copies write from another copy (copy, address, bytes, the
    /// other copy), kept closed until the flight lands ([`Closed`]). Set
    /// anew at each submission of the list.
    card_closed: Mutex<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// Opened ahead of the title's reset (`LARP_OPEN_AHEAD`, [`HostList::open_ahead`]) and not
    /// reset or taken since: open, holding nothing.
    ahead: std::sync::atomic::AtomicBool,
    /// The list's number ([`fresh_id`]), taken anew at every reset: two
    /// equal ones are the same list with no reset between.
    id: std::sync::atomic::AtomicU64,
    /// Moved wherever `Deferred::refreshed` is emptied while the list
    /// records: with [`HostList::id`], [`HostList::refresh_key`].
    refresh_epoch: std::sync::atomic::AtomicU64,
    /// Whether a shader of the list picks buffers from the view heap by an
    /// index since its last reset ([`HostList::note_picks`]).
    picks: std::sync::atomic::AtomicBool,
    /// Counts the list in [`ALIVE`] while it lives.
    _alive: Counted,
    /// The title's occlusion queries recorded into it (`crate::query`).
    queries: crate::query::OnList,
    /// Its timestamps of the card's clock, for the profiler's zones
    /// (`crate::cardzones`).
    pub(crate) zones: crate::cardzones::OnList,
    /// Its draws, dispatches and drops since it was last closed, added into
    /// the frame line's totals at [`HostList::close`] (and when dropped).
    pub(crate) draw_counts: crate::draw::ListDrawCounts,
    /// Its mesh calls that are drawn with index data of ours (`crate::meshvs::feed`).
    pub(crate) feed: crate::meshvs::feed::OnList,
    /// The texts of the markers `note_op` and `note_program` set, in order
    /// (for device-removed data without marker texts), with the host GPU
    /// range a copy reads.
    notes: Mutex<Vec<Note>>,
    /// With `LARP_GPU_TIMING`: a GPU timestamp before each noted command
    /// and at the end, and where they are read back.
    #[cfg(feature = "diagnostics")]
    stamps: OnceLock<Option<(ID3D12QueryHeap, ID3D12Resource)>>,
    /// What `crate::barriers` keeps of the list's draws and barrier calls
    /// (`crate::barriers::Marks`).
    #[cfg(feature = "diagnostics")]
    barrier_marks: Mutex<crate::barriers::Marks>,
}

/// An allocator and a closed list of their own (the card copies' lists,
/// [`Host::own_pair`]).
type Prelude = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

/// The places in [`HostList::leases`].
const LEASE_LIST: usize = 0;
const LEASE_PRELUDE: usize = 1;
const LEASE_BEHIND: usize = 2;

/// Timestamps per list (diagnostics); commands past them are not timed.
#[cfg(feature = "diagnostics")]
pub(crate) const STAMPS: u32 = 4096;

/// A marker's text and the host range its command reads.
type Note = (String, Option<(u64, u64)>);

/// The notes a list keeps room for after a reset however few its last use
/// took ([`HostList::reset`]'s shrink: room past four times that, or this,
/// goes back).
const NOTES_KEPT: usize = 1024;

/// What a title list submitted holds beside its host list
/// (`crate::list`'s `taking`).
#[derive(Clone, Copy, Default)]
pub(crate) struct Repeat {
    /// The title recorded a wait for earlier work (pipeline sync 0x420)
    /// into it: the title's setup lists, run before a list that reuses a
    /// transient page another queue, or this one earlier in the frame,
    /// released. Its submission goes behind everything submitted before it
    /// on both host queues.
    pub(crate) syncs: bool,
    /// It is submitted again with no reset since its last submission: its
    /// host list is one given back, which is not run, and the wait is
    /// recorded anew.
    pub(crate) again: bool,
    /// And its first submission did work besides its syncs, which is not
    /// run again.
    pub(crate) worked: bool,
}

/// What a list does with a title texture ([`HostList::named`]).
struct Named {
    /// Held until the list is reset.
    _copy: std::sync::Arc<crate::resource::HostTexture>,
    /// The list's last use of it ([`HostList::uses`]): the legacy state
    /// of a use that writes it, [`TEXTURE_READ`] for any that reads it, 0
    /// with none yet; and the states of the uses since that last changed,
    /// together.
    last: u32,
    seen: u32,
    /// A command of the list writes it, or a barrier of the title's in the
    /// list takes it to a layout the title writes it in.
    write: bool,
    /// How often: each such command and barrier counts one
    /// (`crate::aliasfresh`; ported from larp-more-better v0.5.1 `host.rs`).
    writes: u64,
    /// As a view placed in another format: the source and the count of
    /// its writes last copied into it.
    alias_copy: crate::aliasfresh::AliasCopyState,
    /// The layer copied into it in the list (a view placed in another
    /// format, [`HostList::own_copy`]): a write no command of the title's
    /// asked for, so nothing of the title's orders it between the queues.
    own: bool,
}

impl Named {
    fn of(copy: &std::sync::Arc<crate::resource::HostTexture>) -> Named {
        Named { _copy: copy.clone(), last: 0, seen: 0, write: false, writes: 0, alias_copy: Default::default(), own: false }
    }
}

/// The host states in which a texture is written (target, unordered
/// access, depth write, stream out, copy and resolve destination, video
/// writes, ray-tracing structure): a list whose uses of a texture have
/// none of them only reads it.
const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x100 | 0x400 | 0x1000 | 0x2_0000 | 0x8_0000 | 0x40_0000 | 0x80_0000;

/// The pass that draws the twin of a depth plane into the plane: one
/// triangle over each mip of each slice, its pixel shader writing the
/// twin's texel as the depth, with the depth test "always" and no stencil
/// (the stencil plane is copied through a buffer and not touched here).
///
/// A 16-bit twin holds whole steps of 1/65535, and the depth written is
/// the step times the float nearest 1/65535 (0x37800080). That is how
/// The title's tiled lighting computes the depth of the
/// rectangles it then draws with the test "equal", one class of materials
/// a draw (all six of its vertex shaders multiply the class number by that
/// constant), so the pass and the draw give the host the same float, and
/// the host turns the same float into the same 24 bits. The step divided
/// by 65535 is another float for 512 of the 65,536 steps (none under 257),
/// and lands in another 24-bit step for 127 of them (none under 385).
pub(crate) const PLANE_CORNERS: &str = r#"
float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}
"#;
pub(crate) const PLANE_STEPS: &str = r#"
Texture2DArray<uint> twin : register(t0);
float plane(float4 p : SV_Position) : SV_Depth {
    return float(twin.Load(int4(int2(p.xy), 0, 0))) * asfloat(0x37800080);
}
"#;
pub(crate) const PLANE_FLOATS: &str = r#"
Texture2DArray<float> twin : register(t0);
float plane(float4 p : SV_Position) : SV_Depth {
    return twin.Load(int4(int2(p.xy), 0, 0));
}
"#;

/// Views of twins the pass reads, in a heap of ours used as a ring.
/// shortcut: a view must last until its list has run; with a pass for
/// each command that writes a twin of a depth plane (a handful a frame)
/// the ring is far from coming round.
const PLANE_VIEWS: u32 = 256;

/// What the pass draws with: the heap of its views of twins, and per kind
/// of twin (16-bit steps or floats) and depth format the root signature
/// and pipeline, made when first needed (`None`: the host refused).
struct PlanePass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    made: Mutex<Vec<(bool, i32, Option<PlanePipeline>)>>,
}

/// The pass's root signature and pipeline for one kind of twin and one
/// depth format.
type PlanePipeline = (ID3D12RootSignature, ID3D12PipelineState);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for PlanePass {}
// SAFETY: as above.
unsafe impl Sync for PlanePass {}

fn plane_pass() -> Option<&'static PlanePass> {
    static PASS: OnceLock<Option<PlanePass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: plain heap creation and queries.
        unsafe {
            let views: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: PLANE_VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .ok()?;
            Some(PlanePass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: host.device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                made: Mutex::default(),
            })
        }
    })
    .as_ref()
}

/// Compiles function `entry` of `source` for `target` with the system's
/// compiler, as the indirect-argument clamp is (`crate::indirect`).
pub(crate) fn compile(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            windows::core::s!("larp"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("shaders of ours: one did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

impl PlanePass {
    /// The root signature and pipeline for a twin of 16-bit steps (`steps`)
    /// or of floats and the depth format `format`. Made outside the lock, so
    /// that a title thread never waits behind [`warm_plane_pipelines`] making
    /// another; where two threads make the same one, the first kept is used.
    fn pipeline(&self, steps: bool, format: DXGI_FORMAT) -> Option<PlanePipeline> {
        let find = |made: &[(bool, i32, Option<PlanePipeline>)]| {
            made.iter().find(|m| (m.0, m.1) == (steps, format.0)).map(|m| m.2.clone())
        };
        if let Some(pipeline) = find(&self.made.lock().unwrap_or_else(|e| e.into_inner())) {
            return pipeline;
        }
        let pipeline = match Self::make(steps, format) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    steps,
                    format = format.0,
                    "depth planes: no pipeline to draw one from its twin; such planes stay as they are"
                );
                None
            }
        };
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kept) = find(&made) {
            return kept;
        }
        made.push((steps, format.0, pipeline.clone()));
        pipeline
    }

    fn make(steps: bool, format: DXGI_FORMAT) -> windows::core::Result<PlanePipeline> {
        use windows::core::s;
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let vs = compile(PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?;
        let source = if steps { PLANE_STEPS } else { PLANE_FLOATS };
        let ps = compile(source, s!("plane"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        // SAFETY: `range` lives through serialization inside
        // `root_signature_from_params`; the PSO points at live data.
        unsafe {
            let range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
            };
            let param = D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            };
            let root = root_signature_from_params(device, &[param])?;
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                // Every texel is written; stencil stays off.
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                DSVFormat: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
            Ok((root, pipeline))
        }
    }
}

/// Records into `list` the pass that draws `plane`, the twin of the depth
/// plane of `depth`, into that plane: `depth` in the depth-write state,
/// `plane` readable by pixel shaders. The pass sets the list's descriptor
/// heap, graphics root signature, pipeline, depth target, viewport,
/// scissor and topology and puts none of them back: the list records
/// nothing of the title's after it, or has the title's state set again
/// (`HostList::pass_state_left`).
fn record_plane_pass(
    list: &ID3D12GraphicsCommandList,
    depth: &ID3D12Resource,
    plane: &ID3D12Resource,
) {
    let (Some(host), Some(pass)) = (host(), plane_pass()) else {
        return;
    };
    // SAFETY: live resources.
    let (of, twin) = unsafe { (depth.GetDesc(), plane.GetDesc()) };
    // An R16 typeless twin (53) holds steps, read as R16_UINT (57); an R32
    // typeless one floats, read as R32_FLOAT (41). The depth view names
    // the depth-stencil format of the texture's family (44: 45, 19: 20).
    let steps = twin.Format.0 == 53;
    let format = DXGI_FORMAT(match of.Format.0 {
        44 => 45,
        19 => 20,
        typed => typed,
    });
    let Some((root, pipeline)) = pass.pipeline(steps, format) else {
        return;
    };
    let (slices, mips) = (u32::from(of.DepthOrArraySize), u32::from(of.MipLevels));
    if slices == 0 || mips == 0 {
        return;
    }
    // What every mip and slice's draw shares, set once: the heap, root signature, pipeline
    // and topology (the list ends with the same state as before: `pass_state_left`).
    // SAFETY: an open list; the pass's heap, root signature and pipeline live as long as the
    // process.
    unsafe {
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&root);
        list.SetPipelineState(&pipeline);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
    }
    for slice in 0..slices {
        for mip in 0..mips {
            let slot = pass.next.fetch_add(1, Ordering::Relaxed) % PLANE_VIEWS;
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT(if steps { 57 } else { 41 }),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MostDetailedMip: mip,
                        MipLevels: 1,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            };
            let target = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_DSV {
                        MipSlice: mip,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                    },
                },
                ..Default::default()
            };
            let target = host.dsv(depth, Some(&target));
            let (width, height) = ((of.Width >> mip).max(1) as u32, (of.Height >> mip).max(1));
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: pass.cpu + (slot * pass.step) as usize,
            };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: pass.gpu + u64::from(slot * pass.step),
            };
            // SAFETY: an open list; a slot of our heap; live resources and
            // objects (the pass's own live as long as the process).
            unsafe {
                host.device
                    .CreateShaderResourceView(plane, Some(&view), cpu);
                crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
                list.SetGraphicsRootDescriptorTable(0, gpu);
                list.OMSetRenderTargets(0, None, false, Some(&target));
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: width as f32,
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                }]);
                list.DrawInstanced(3, 1, 0, 0);
            }
            crate::resource::PLANES[0].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Which pieces' copies the copy queue runs behind the lists already sent to
/// the host queues (`LARP_PIECES_COPY_ORDER`, [`Host::pieces_behind_queues`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PiecesOrder {
    /// A send that writes a live piece's bytes again.
    Fills,
    /// Every send with a piece's bytes.
    All,
    /// None: the copies run beside the host queues' work.
    Off,
}

fn pieces_order_for(asked: Option<&str>) -> PiecesOrder {
    match asked.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("all") => PiecesOrder::All,
        Some("fills" | "1") => PiecesOrder::Fills,
        _ => PiecesOrder::Off,
    }
}

#[cfg(test)]
mod pieces_order_tests {
    use super::{PiecesOrder, pieces_order_for};

    #[test]
    fn the_pieces_copies_wait_only_where_asked() {
        assert_eq!(pieces_order_for(None), PiecesOrder::Off);
        assert_eq!(pieces_order_for(Some("")), PiecesOrder::Off);
        assert_eq!(pieces_order_for(Some("0")), PiecesOrder::Off);
        assert_eq!(pieces_order_for(Some("fills")), PiecesOrder::Fills);
        assert_eq!(pieces_order_for(Some("1")), PiecesOrder::Fills);
        assert_eq!(pieces_order_for(Some(" ALL ")), PiecesOrder::All);
    }
}

/// Whether a barrier's range `sub` names every subresource: the first index
/// `u32::MAX` with no mip count. The array and plane fields are then not read
/// (D3D12's enhanced barriers), so it need not be `WHOLE` word for word.
/// Ported from larpcity/larp 2ba567bc.
fn is_all_subresources(sub: [u32; 6]) -> bool {
    let all = sub[0] == crate::barriers::WHOLE[0] && sub[1] == 0;
    if all && sub != crate::barriers::WHOLE {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(?sub, "title barriers: a range of every subresource with other fields set"));
    }
    all
}

/// The subresources of a depth plane of `mips` by `slices` that a twin copy of `sub` (a
/// barrier's range, as the title gave it) names: an index, every one for `u32::MAX`, or each mip
/// and slice of a range. A range's count may be `u32::MAX` (all that remain), so its end is
/// clamped to the shape, not added past it; an index or range outside the shape names none.
/// Port of larpcity/larp 17ee07f4 (#5576, GPL-3.0).
fn twin_copy_indices(sub: [u32; 6], mips: u32, slices: u32) -> Vec<u32> {
    let Some(count) = mips.checked_mul(slices) else {
        return Vec::new();
    };
    if sub[1] == 0 {
        return match sub[0] {
            u32::MAX => (0..count).collect(),
            index if index < count => vec![index],
            _ => Vec::new(),
        };
    }
    let mip_end = sub[0].saturating_add(sub[1]).min(mips);
    let slice_end = sub[2].saturating_add(sub[3]).min(slices);
    (sub[2]..slice_end).flat_map(|slice| (sub[0]..mip_end).map(move |mip| mip + slice * mips)).collect()
}

#[cfg(test)]
mod twin_copy_indices_tests {
    use super::{is_all_subresources, twin_copy_indices};

    #[test]
    fn every_subresource_is_told_by_the_first_index_and_no_mip_count() {
        assert!(is_all_subresources(crate::barriers::WHOLE));
        assert!(is_all_subresources([u32::MAX, 0, 3, 1, 0, 1]));
        assert_eq!(twin_copy_indices([u32::MAX, 0, 3, 1, 0, 1], 2, 2), [0, 1, 2, 3]);
        for sub in [[0, 0, 0, 0, 0, 0], [1, 0, 3, 1, 0, 1], [u32::MAX, 1, 0, 1, 0, 1], [0, 1, 0, 1, 0, 1]] {
            assert!(!is_all_subresources(sub), "{sub:?}");
        }
    }

    fn unclamped(sub: [u32; 6], mips: u32, slices: u32) -> Vec<u32> {
        let mut indices = Vec::new();
        for slice in sub[2]..(sub[2] + sub[3]).min(slices) {
            for mip in sub[0]..(sub[0] + sub[1]).min(mips) {
                indices.push(mip + slice * mips);
            }
        }
        indices
    }

    #[test]
    fn a_range_inside_the_shape_names_what_it_named_before() {
        for sub in [[0, 1, 0, 1, 0, 1], [1, 2, 0, 3, 0, 1], [0, 4, 2, 1, 0, 1], [2, 5, 1, 9, 0, 1]] {
            assert_eq!(twin_copy_indices(sub, 4, 3), unclamped(sub, 4, 3), "{sub:?}");
        }
        assert_eq!(twin_copy_indices([1, 2, 1, 2, 0, 1], 4, 3), [5, 6, 9, 10]);
    }

    #[test]
    fn all_that_remain_after_a_first_mip_or_slice_is_clamped_to_the_shape() {
        assert_eq!(twin_copy_indices([1, u32::MAX, 0, 1, 0, 1], 4, 3), [1, 2, 3]);
        assert_eq!(twin_copy_indices([0, 1, 1, u32::MAX, 0, 1], 4, 3), [4, 8]);
        assert_eq!(twin_copy_indices([3, u32::MAX, 2, u32::MAX, 0, 1], 4, 3), [11]);
    }

    #[test]
    fn an_index_names_itself_inside_the_shape_and_none_outside_it() {
        assert_eq!(twin_copy_indices([11, 0, 0, 0, 0, 0], 4, 3), [11]);
        assert!(twin_copy_indices([12, 0, 0, 0, 0, 0], 4, 3).is_empty());
        assert_eq!(twin_copy_indices([u32::MAX, 0, 0, 0, 0, 0], 2, 2), [0, 1, 2, 3]);
    }

    #[test]
    fn a_range_starting_past_the_shape_or_of_no_slices_names_none() {
        assert!(twin_copy_indices([4, 1, 0, 1, 0, 1], 4, 3).is_empty());
        assert!(twin_copy_indices([0, 1, 3, 1, 0, 1], 4, 3).is_empty());
        assert!(twin_copy_indices([0, 1, 0, 0, 0, 1], 4, 3).is_empty());
        assert!(twin_copy_indices([0, 1, 0, 1, 0, 1], u32::MAX, u32::MAX).is_empty());
    }
}

/// Records into `list` the copy of the subresources `sub` (a barrier's
/// range) of depth texture `depth` into its colour twin (`colour`) or of
/// the twin's into the depth texture, each side where a copy may read or
/// write it: textures of one size in one format family, which the host
/// copies as they are; or, for the twin of a stencil plane, that plane
/// alone and whole, through the twin's buffer.
fn record_twin_copy(
    list: &ID3D12GraphicsCommandList,
    depth: &crate::resource::HostTexture,
    twin: &crate::resource::Twin,
    sub: [u32; 6],
    colour: bool,
) {
    let whole = is_all_subresources(sub);
    let [mips, slices, _] = depth.shape();
    let depth = &depth.texture;
    let (from, to) = if colour {
        (depth, &twin.colour.texture)
    } else {
        (&twin.colour.texture, depth)
    };
    crate::resource::TWINS[2 + usize::from(colour)].fetch_add(1, Ordering::Relaxed);
    // shortcut: the depth plane's twin is not given the plane (that is a
    // pass the other way: the plane read by a shader, the twin as its
    // target). The twin then lacks what draws and clears wrote to the
    // plane since shaders last wrote the twin. In the title
    // nothing writes that plane but the twin's pass (its 192 draws against
    // it only test), so the twin lacks nothing. Counted.
    if colour && twin.plane.is_some() {
        crate::resource::PLANES[1].fetch_add(1, Ordering::Relaxed);
    }
    let subresource = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let Some(through) = &twin.through else {
        // SAFETY: an open list and two live textures of one shape.
        unsafe {
            if whole {
                list.CopyResource(to, from);
            } else {
                for index in twin_copy_indices(sub, mips, slices) {
                    list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &subresource(from, index), None);
                }
            }
        }
        return;
    };
    // A stencil plane and its twin: each mip and slice of the plane goes
    // into the buffer, laid out as the host lays the plane out for copies,
    // and from the buffer into the other texture, whole subresources both
    // times. In the depth texture the stencil plane's subresources follow
    // the depth plane's; the twin has the one plane.
    // (the plane's footprints, laid out when the twin was made)
    let rows = &twin.through_rows;
    let planes = rows.len() as u32;
    if planes == 0 {
        return;
    }
    let (first_from, first_to) = if colour { (planes, 0) } else { (0, planes) };
    let placed = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(through) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, source, dest) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // SAFETY: an open list and live resources; the buffer was made as big
    // as these footprints, and rests in the common state between copies.
    unsafe {
        list.ResourceBarrier(&[transition(through, common, dest)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_from + i as u32;
            list.CopyTextureRegion(&placed(row), 0, 0, 0, &subresource(from, index), None);
        }
        list.ResourceBarrier(&[transition(through, dest, source)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_to + i as u32;
            list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &placed(row), None);
        }
        list.ResourceBarrier(&[transition(through, source, common)]);
    }
}

/// Whether device-removed data is on (`LARP_D3D12_DRED`, in every
/// build): the runtime keeps each list's commands by kind and how far the
/// card came in it, and names what a faulting address lies in. A diagnostics
/// build notes every command for it ([`HostList::note_op`]); a build
/// without, the program of each of the title's draws and dispatches
/// ([`HostList::note_program`]), so the report of either names the programs
/// the card stood in.
pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_D3D12_DRED").is_some())
}

/// Whether device-removed data records each command too: the runtime's
/// breadcrumbs and our note (a marker) per draw and dispatch. On with
/// `LARP_D3D12_DRED` set to anything but `faults`; `faults` keeps only the
/// faulting address and what lies there. Breadcrumbs make the card finish
/// each command before the next (a 5080 bench: a tiny dispatch 0.025 us
/// without, 0.26-0.32 us with; the marker 0.15 us more and 0.5 us of CPU),
/// thousands a frame here.
pub(crate) fn crumbs_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_D3D12_DRED").is_ok_and(|v| !v.trim().eq_ignore_ascii_case("faults")))
}

/// Indirect mesh dispatches since the last frame line: the largest group
/// count a record asked for, and the groups asked in all (from the lists'
/// budget buffers, a run late).
static MESH_GROUPS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The indirect budget the lists spent since the last frame line (a run
/// late, as [`MESH_GROUPS`]): the most one list's run spent, and the runs
/// that spent all of it (their later records ran empty).
static BUDGET_SPENT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// What the clamp noted about the records it bounded (budget words 5 and
/// 6, taken as [`MESH_GROUPS`] is): those whose counts it changed, and
/// all.
static CLAMP_NOTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether each list of a submission runs and is timed on its own, slow
/// ones logged with their commands (`LARP_GPU_TIMING`, diagnostics
/// builds; the commands are noted with `LARP_D3D12_DRED` on).
#[cfg(feature = "diagnostics")]
fn timing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_GPU_TIMING").is_some())
}

/// [`timing`] for the other modules.
#[cfg(feature = "diagnostics")]
pub(crate) fn timing_run() -> bool {
    timing()
}

/// The heap a host resource was made in, as the device says
/// (diagnostics): its type, and for a custom heap its memory pool (L0 the
/// PC's memory, L1 the card's) and CPU page property.
#[cfg(feature = "diagnostics")]
pub(crate) fn heap_kind(resource: &ID3D12Resource) -> String {
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: a plain query of a live resource.
    if unsafe { resource.GetHeapProperties(Some(&mut heap), None) }.is_err() {
        return "heap unknown (reserved?)".into();
    }
    match heap.Type.0 {
        1 => "default".into(),
        2 => "upload (PC memory)".into(),
        3 => "readback (PC memory)".into(),
        5 => "gpu-upload (card memory)".into(),
        4 => format!(
            "custom {} cpu-page {}",
            match heap.MemoryPoolPreference.0 {
                1 => "L0 (PC memory)",
                2 => "L1 (card memory)",
                _ => "pool unknown",
            },
            match heap.CPUPageProperty.0 {
                1 => "not-available",
                2 => "write-combine",
                3 => "write-back",
                _ => "unknown",
            }
        ),
        t => format!("type {t}"),
    }
}

/// Whether host objects are named: with device-removed data on, whose
/// report names the allocations a page fault hit; with NVIDIA's Aftermath
/// on (`crate::aftermath`, a build with the `aftermath` feature), whose dump names the resource a faulting
/// address lay in, alive or destroyed; or with `LARP_NAME_OBJECTS` set
/// (in every build), for a report taken outside the program: the same dump
/// through Nsight's crash-dump monitor (under vkd3d-proton the names reach
/// the driver only with `debug_utils` in `VKD3D_CONFIG`).
/// `crate::aftermath::wanted`, in a build with the `aftermath` feature.
fn aftermath_wanted() -> bool {
    #[cfg(feature = "aftermath")]
    return crate::aftermath::wanted();
    #[cfg(not(feature = "aftermath"))]
    false
}

pub(crate) fn names_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        dred_on() || aftermath_wanted() || std::env::var_os("LARP_NAME_OBJECTS").is_some() || shared_log()
    })
}

/// Names a host object for such a report ([`names_on`]).
pub(crate) fn name(object: &impl Interface, text: impl FnOnce() -> String) {
    if names_on()
        && let Ok(object) = object.cast::<ID3D12Object>()
    {
        // SAFETY: a plain call on a live object.
        let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text())) };
    }
}

/// One in [`ALIVE`]`[0]` while it lives (a host list), and one in
/// [`LISTS`]`[3]` until it is first reset.
struct Counted {
    /// Not reset since it was made.
    fresh: std::sync::atomic::AtomicBool,
}

impl Counted {
    fn new() -> Counted {
        ALIVE[0].fetch_add(1, Ordering::Relaxed);
        LISTS[3].fetch_add(1, Ordering::Relaxed);
        Counted {
            fresh: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// The list is reset: it is in use.
    fn used(&self) {
        if self.fresh.swap(false, Ordering::Relaxed) {
            LISTS[3].fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        self.used();
    }
}

/// A chunk of upload memory for lists' scratch data: the buffer, its
/// mapping and its host GPU address.
struct Chunk {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
    /// In a GPU upload heap ([`SCRATCH_ON_CARD`]): the card may copy into it
    /// ([`fill_late`]); an upload heap's buffer may only be read.
    card: bool,
}

// SAFETY: a D3D12 resource (free-threaded) and its persistent mapping,
// written only by the list that holds the chunk.
unsafe impl Send for Chunk {}

/// Upload chunks handed out front to back: the chunks (each with its
/// bytes), the one in use and the bytes used in it.
#[derive(Default)]
struct Scratch {
    chunks: Vec<(Chunk, u64)>,
    current: usize,
    used: u64,
}

// SAFETY: the chunk pointers are persistent mappings of upload buffers.
unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.chunks));
    }
}

/// Words a list's recording puts into its scratch memory a few at a time,
/// kept in memory of our own until there is a room full of them or the list
/// is closed ([`HostList::put_words`]).
///
/// Scratch memory is the card's, or upload memory: what the processor stores
/// there waits in a write-combining buffer until its 64 bytes are full, or
/// until the next instruction with a lock (a mutex taken or let go, a count
/// added to), which has to wait for it to go out, in part. The lists of a
/// draw's tables are a dozen words each with several such instructions after
/// each. Kept here they cost a copy to memory in the cache, and go out
/// together, in whole lines.
#[derive(Default)]
struct Words {
    /// The buffer of the room taken for them, as a number, and what the room
    /// is at: its offset in the buffer and its processor address.
    chunk: usize,
    offset: u64,
    to: usize,
    /// How many words the room holds (0: none taken).
    room: usize,
    /// The words put so far, from the room's start on.
    put: Vec<u32>,
    /// [`HostList::scratch_turns`] when the room was taken.
    turn: u32,
}

/// The words of a room, a list's first and the ones after it: 2 KiB, enough
/// for most lists, then 8 KiB.
const WORDS_FIRST: usize = 512;
const WORDS_ROOM: usize = 2048;
/// Words put together start at a multiple of this many: 64 bytes, so that a
/// table's list is in as few lines of the card's caches as before.
const WORDS_AT: usize = 16;

impl Words {
    /// Where `n` more words go in the room, in words from its start; none if
    /// they do not fit, or if the list's scratch memory went on to another
    /// chunk since the room was taken (`turn` counts that): the lists of a
    /// stage have to lie in one chunk, and words put into the old one would
    /// have a draw's lists copied together again at every bind until the
    /// room is full.
    fn fits(&self, n: usize, turn: u32) -> Option<usize> {
        let at = self.put.len().next_multiple_of(WORDS_AT);
        (at + n <= self.room && turn == self.turn).then_some(at)
    }

    /// Puts `words` at `at` ([`Words::fits`]).
    fn add(&mut self, at: usize, words: &[u32]) {
        self.put.resize(at, 0);
        self.put.extend_from_slice(words);
    }

    /// The words put so far go into the room, and the room is done with.
    fn out(&mut self) {
        if !self.put.is_empty() {
            // SAFETY: the room is `room` words of a scratch chunk the list
            // holds until its reset, taken for these words alone, and no
            // more than `room` are put ([`Words::fits`]). The card reads
            // them only once the list, closed after this, is submitted.
            unsafe { std::ptr::copy_nonoverlapping(self.put.as_ptr(), self.to as *mut u32, self.put.len()) };
            self.put.clear();
        }
        self.room = 0;
    }

    /// Nothing is kept: the list is reset, its scratch memory given back.
    fn forget(&mut self) {
        self.put.clear();
        self.room = 0;
    }
}

const SCRATCH_CHUNK: u64 = 4 << 20;
/// A list's first chunk: most
/// lists put a few constants or a rectangle's corners there, and every
/// list that did took 4 MiB of the PC's memory for it.
const SCRATCH_FIRST: u64 = 256 << 10;
/// A list's chunk after its small one(s), before full [`SCRATCH_CHUNK`]s:
/// a list that grows once takes 1 MiB more, not 4 (3 MiB less each).
/// Port of larpcity larp 7605b386 (#6050), GPL-3.0.
const SCRATCH_MIDDLE: u64 = 1 << 20;
/// The most bytes of chunks kept while no list holds them.
const SPARE_MOST: u64 = 128 << 20;
/// A list's first chunk with [`scratch_ladder`].
const SCRATCH_SMALLEST: u64 = 64 << 10;

/// `LARP_SCRATCH_LADDER=1` (item 1i): a list's first scratch chunk is
/// [`SCRATCH_SMALLEST`], its second [`SCRATCH_FIRST`], then one
/// [`SCRATCH_MIDDLE`] and [`SCRATCH_CHUNK`]s. Lists hold their chunks until they are reset, and
/// the title keeps hundreds of lists closed between uses: 459 first chunks
/// of 256 KiB alive in the world (115 MB, in the card's memory where the
/// host maps it; av-cen2). Said once.
fn scratch_ladder() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_SCRATCH_LADDER").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("list scratch: first chunk 64 KiB, second 256 KiB, then 1 MiB, then 4 MiB (LARP_SCRATCH_LADDER=1)");
        }
        on
    })
}

/// The size of a list's next scratch chunk for `len` bytes, `previous` the
/// size of the last it holds (`None`: its first). Each size is taken once
/// on the way up ([`SCRATCH_SMALLEST`] with the ladder, [`SCRATCH_FIRST`],
/// [`SCRATCH_MIDDLE`]), then [`SCRATCH_CHUNK`]s; never one smaller than
/// `len` (the caller makes those over a chunk apart).
fn next_chunk_size(previous: Option<u64>, len: u64, ladder: bool) -> u64 {
    let below = |size: u64| previous.is_none_or(|p| p < size);
    if ladder && previous.is_none() && len <= SCRATCH_SMALLEST {
        SCRATCH_SMALLEST
    } else if (ladder || previous.is_none()) && below(SCRATCH_FIRST) && len <= SCRATCH_FIRST {
        SCRATCH_FIRST
    } else if below(SCRATCH_MIDDLE) && len <= SCRATCH_MIDDLE {
        SCRATCH_MIDDLE
    } else {
        SCRATCH_CHUNK
    }
}

/// The scratch bytes lists had used when they were reset: how many lists
/// used none, 64 KiB or less, 256 KiB or less, 4 MiB or less, and more;
/// and the most one used (for the census, `crate::hostmem`).
pub(crate) static SCRATCH_USED: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Counts a list's scratch use at its reset ([`SCRATCH_USED`]): the chunks
/// it moved past whole, and what it used of the last.
fn count_scratch_used(scratch: &Scratch) {
    let used = scratch.chunks.iter().take(scratch.current).map(|c| c.1).sum::<u64>()
        + if scratch.current < scratch.chunks.len() { scratch.used } else { 0 };
    let at = match used {
        0 => 0,
        u if u <= SCRATCH_SMALLEST => 1,
        u if u <= SCRATCH_FIRST => 2,
        u if u <= SCRATCH_CHUNK => 3,
        _ => 4,
    };
    SCRATCH_USED[at].fetch_add(1, Ordering::Relaxed);
    SCRATCH_USED[5].fetch_max(used, Ordering::Relaxed);
}

// Lists share their scratch chunks: a list takes a chunk when it first
// needs one, a small one first, and gives all of them back when it is
// reset or dropped, for the next list ([`SPARE`]). A list that kept every
// chunk it ever took (4 MiB each) for as long as it lived, used or not,
// and the host lists of held submissions, which live for one submission,
// each making theirs anew: some 57 upload buffers of 4 MiB made, zeroed
// and freed per frame of gameplay.

/// The lists' scratch memory (what draws read of constant buffer views
/// filled at submission, root views not on a 256-byte line, made
/// rectangles, replay tables) is in the card's memory, mapped for the CPU
/// to write, where the host has such heaps.
///
/// Upload memory is where vkd3d-proton chooses: in the card's memory
/// through the large BAR, within a budget of a sixteenth of the card, as
/// long as nothing was ever made in a GPU upload heap; from the first such
/// buffer on (the walks' page directory, `crate::memory`, or windows with
/// [`crate::shadow`]'s mapped windows) every upload buffer made is in the
/// PC's memory ("UPLOAD_HEAP memory will not use ReBar memory because the
/// game has allocated memory from the GPU_UPLOAD_HEAP in the past",
/// `libs/vkd3d/memory.c`), and every draw's constants are read over the
/// bus. A buffer asked for in a GPU upload heap is in the card's memory
/// whatever was made before. The CPU only writes scratch memory (fills at
/// submission, tables when recording); nothing reads it back.
///
/// Scratch chunks made in the card's memory, and their bytes.
pub(crate) static SCRATCH_ON_CARD: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A buffer of `size` bytes for scratch memory: in the card's memory
/// ([`SCRATCH_ON_CARD`]) if the host can, else upload memory.
#[track_caller]
fn scratch_buffer(host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    if let Some(made) = host.card_mapped_buffer(Pool::Bind, size) {
        crate::made::at("card-mapped buffer", size);
        SCRATCH_ON_CARD[0].fetch_add(1, Ordering::Relaxed);
        SCRATCH_ON_CARD[1].fetch_add(size, Ordering::Relaxed);
        return Some(made);
    }
    host.upload_buffer(Pool::Bind, size)
}

/// Things of some sizes that nothing holds now, kept for whoever next asks
/// for one of the same size.
struct Spare<T> {
    kept: Vec<(T, u64)>,
    bytes: u64,
}

impl<T> Spare<T> {
    const fn new() -> Self {
        Spare { kept: Vec::new(), bytes: 0 }
    }

    /// A kept thing of `size` bytes, the one given last.
    fn take(&mut self, size: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, s)| *s == size)?;
        self.bytes -= size;
        Some(self.kept.remove(at).0)
    }

    /// Keeps `thing` (`size` bytes) unless that takes the kept bytes past
    /// `most`: then it comes back.
    fn give(&mut self, thing: T, size: u64, most: u64) -> Option<T> {
        if self.bytes + size > most {
            return Some(thing);
        }
        self.bytes += size;
        self.kept.push((thing, size));
        None
    }
}

/// Scratch chunks no list holds.
static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

/// A scratch chunk of `size` bytes: one kept ([`SPARE`]) or a new one.
fn take_chunk(host: &Host, size: u64) -> Option<Chunk> {
    if let Some(chunk) = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take(size)
    {
        ALIVE[3].fetch_sub(1, Ordering::Relaxed);
        ALIVE[4].fetch_sub(size, Ordering::Relaxed);
        ALIVE[5].fetch_add(1, Ordering::Relaxed);
        return Some(chunk);
    }
    let (buffer, data) = scratch_buffer(host, size)?;
    name(&buffer, || "list scratch".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    // SAFETY: as above; a plain query.
    let card = unsafe {
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        buffer.GetHeapProperties(Some(&mut heap), None).is_ok() && heap.Type.0 == 5 // GPU_UPLOAD
    };
    ALIVE[1].fetch_add(1, Ordering::Relaxed);
    ALIVE[2].fetch_add(size, Ordering::Relaxed);
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
        card,
    })
}

/// A list is done with `chunks` (it was reset after its submissions ran,
/// or dropped): kept for the next list, or freed past [`SPARE_MOST`] and
/// without the pool.
fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in chunks {
            match spare.give(chunk, size, SPARE_MOST) {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
}

/// What the host keeps for copies in the card's own memory
/// ([`crate::shadow::cards`]): three lists of ours and the compare.
struct CardWork {
    /// Before a submission's lists: what changed on the copies' CPU side
    /// goes to their card side. Those not in use: a plan takes one and
    /// gives it back when its submission has run (`Host::card_done`), so
    /// that submissions sent ahead ([`late`]) each have their own.
    sync: Vec<Prelude>,
    /// After them, in the same submission: the compare of the declared
    /// ranges with their bytes from before. As `sync`.
    check: Vec<Prelude>,
    /// After it ran: the pieces that differ come down.
    fetch: Prelude,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// One dword per piece compared, set where the piece differs: PC
    /// memory, mapped (buffer, mapping, bytes).
    differs: (ID3D12Resource, usize, u64),
    /// Where the pieces that differ are fetched to: PC memory, mapped.
    fetched: Option<(ID3D12Resource, usize, u64)>,
    /// The dwords of `differs` taken by plans whose results were not read
    /// yet.
    taken: u32,
    /// Plans made and not done with (`Host::card_done`).
    out: u32,
    /// The fetch inside flights ([`inflight_fetch`]), if it is on and was
    /// made.
    inflight: Option<CardInflight>,
}

/// What the fetch inside flights needs ([`inflight_fetch`], [`CARD_FETCH`]).
struct CardInflight {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// PC memory, mapped (buffer, mapping, bytes): dword 0 the counter of
    /// tickets, then one dword per dword of `CardWork::differs`, the entry
    /// of that piece.
    table: (ID3D12Resource, usize, u64),
    /// PC memory, mapped (buffer, mapping, slots of [`INFLIGHT_SLOT`]
    /// bytes): where the pieces come down.
    fetched: (ID3D12Resource, usize, u32),
    /// Every ticket below it belongs to a landed flight: its slot may be
    /// written over. Raised by the thread that lands flights; read when a
    /// compare's list is recorded (an older value only gives fewer slots).
    landed: u32,
    /// What fetches the old way brought (copy, offsets, and the highest
    /// send whose lists were surely on the queue ahead of the fetch: its
    /// order of the queue less one). A flight sent at or before that ran
    /// ahead of the fetch, so the CPU's side holds those bytes as the card
    /// had them after the flight, or newer: the flight's own slot is older
    /// there and is not merged there. Dropped once every flight sent up to
    /// it has landed.
    brought: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)>,
}

// SAFETY: D3D12 objects (free-threaded) and persistent mappings, used only
// under the submission lock.
unsafe impl Send for CardWork {}

static CARD_WORK: Mutex<Option<CardWork>> = Mutex::new(None);

pub(crate) fn root_param_constants(
    shader_register: u32,
    num_32bit_values: u32,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: shader_register,
                RegisterSpace: 0,
                Num32BitValues: num_32bit_values,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

pub(crate) fn root_param_descriptor(
    parameter_type: D3D12_ROOT_PARAMETER_TYPE,
    shader_register: u32,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: parameter_type,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: shader_register,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

/// Serializes and creates a root signature from `params` without relying on
/// HLSL `[RootSignature(...)]`, which Wine's `vkd3d-shader` drops.
pub(crate) fn root_signature_from_params(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER],
) -> windows::core::Result<ID3D12RootSignature> {
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    // SAFETY: `desc` points at the live `params` slice and the serialized
    // blob bytes are consumed completely before `blob` is dropped.
    unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

pub(crate) fn card_compare_root_signature(
    device: &ID3D12Device,
) -> windows::core::Result<ID3D12RootSignature> {
    root_signature_from_params(
        device,
        &[
            root_param_constants(0, 6),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        ],
    )
}

/// [`CARD_FETCH`]'s root signature: 8 constants, the copy, the tickets'
/// table, the slots and the compare's results.
pub(crate) fn card_fetch_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    root_signature_from_params(
        device,
        &[
            root_param_constants(0, 8),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 2),
        ],
    )
}

/// The compare of a declared range of a copy in the card's memory with
/// its bytes from before, a group of 64 threads per 64 KiB piece (cut at
/// multiples of 64 KiB of title memory, as `Shadow::card_piece` cuts
/// them): `differs` gets a dword per piece, 1 where a byte differs. The
/// constants: the first piece, where the copy starts in its piece 0, the
/// copy's buffer in bytes (a multiple of 64 KiB), the pieces, the first
/// piece's dword in `differs` in bytes, and 0 (the hashes are stored) or
/// else compared with those stored (2: and then stored). `hashes` holds
/// 16 bytes per piece: the hash of its bytes when they were last sent up
/// (or hashed whole, the first time). The offsets are widened to 16 bytes;
/// buffers are multiples of 64 KiB, and a piece flagged for a byte just
/// outside the range costs a fetch that finds nothing.
///
/// The threads take the piece's 16-byte steps in turn, 64 each, and their
/// hashes are summed. One thread per piece made 4,096 loads one after the
/// other, so a pass took milliseconds however few its pieces, and a wide
/// one left the card's load units waiting. A change in the steps of one
/// thread always changes that thread's hash; the last mixing keeps changes
/// in several threads from cancelling out in the sum.
/// Written with structured buffers of dwords, the root signature
/// [`card_compare_root_signature`]'s, a group's hashes summed by its first
/// thread from shared memory, no atomics there: the author's
/// `ByteAddressBuffer`/`Load4` form and embedded root signature are not
/// taken by Wine's own compiler (vkd3d-shader, `D3DCOMPILER_DLL=`); under Wine
/// Microsoft's is loaded. Whether Wine's takes the shared memory and
/// the group barrier is not checked. A compile failure turns copies in the
/// card's memory off (`make_card_work`).
/// shortcut: the final mixing is not one-to-one, so a change in one thread's
/// steps changes its hash before that mixing, not certainly after it.

pub(crate) const CARD_COMPARE_WIDE: &str = r#"
cbuffer Span : register(b0) {
    uint first;
    uint skew;
    uint size;
    uint pieces;
    uint out_at;
    uint compare;
};
StructuredBuffer<uint> now : register(t0);
RWStructuredBuffer<uint> hashes : register(u0);
RWStructuredBuffer<uint> differs : register(u1);
groupshared uint4 part[64];
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    uint piece = first + group.x;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) ^ ((t + 1u) * 0x9E3779B1u);
    [loop]
    for (uint at = lo + t * 16u; at < hi; at += 1024u) {
        uint w = at / 4u;
        uint4 v = uint4(now[w], now[w + 1u], now[w + 2u], now[w + 3u]);
        h = (h ^ v) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    // Two rounds in which every word goes into every other.
    h = (h ^ (h >> 16)) * 0x85EBCA6Bu;
    h += h.yzwx;
    h = (h ^ (h >> 13)) * 0xC2B2AE35u;
    h += h.zwxy;
    h ^= h >> 16;
    part[t] = h;
    GroupMemoryBarrierWithGroupSync();
    if (t != 0u || group.x >= pieces) return;
    uint4 all = uint4(0u, 0u, 0u, 0u);
    [loop]
    for (uint i = 0u; i < 64u; i++) {
        all += part[i];
    }
    uint hw = piece * 4u;
    if (compare != 0u) {
        uint4 old = uint4(hashes[hw], hashes[hw + 1u], hashes[hw + 2u], hashes[hw + 3u]);
        differs[(out_at / 4u) + group.x] = any(all != old) ? 1u : 0u;
        if (compare == 2u) {
            hashes[hw] = all.x;
            hashes[hw + 1u] = all.y;
            hashes[hw + 2u] = all.z;
            hashes[hw + 3u] = all.w;
        }
    } else {
        hashes[hw] = all.x;
        hashes[hw + 1u] = all.y;
        hashes[hw + 2u] = all.z;
        hashes[hw + 3u] = all.w;
    }
}
"#;

/// Whether the pieces a flight's compare flags come down to the PC inside
/// the flight itself: with [`late`].
///
/// With the relay the thread that lands flights fetched the flagged pieces
/// with a list of its own on the host's queue, the one the submitting
/// thread keeps filling: the fetch ran behind every flight sent meanwhile.
/// Measured on an RTX 3070 Laptop: 140.9 ms a frame of that thread waiting
/// for fetches, for 63 pieces (3.2 MB) in about five fetches, some 28 ms a
/// fetch spent queued behind newer flights; and the submitting thread
/// waited 81.7 ms a frame in "title memory read" settles for that thread.
///
/// So the compare's list does the fetch: right behind the
/// compare, [`CARD_FETCH`] copies each piece it flagged into a slot of a
/// buffer in the PC's memory ([`CardInflight`]), so when the flight's fence
/// is reached its bytes are there, and the landing merges them
/// (`Shadow::card_merge_relay`) with no list, signal or wait of its own.
/// The merge's "fetched after" is the flight's own send number
/// (`CardPlan::sent_as`): see [`Host::relay_card_back`] for why that is
/// exact and when a landing falls back to the old fetch.
///
/// One run (RTX 5090, fetching inside flights): 1,446 pieces (89 MB) a frame merged with no
/// fetch of their own, none fetched the old way, none overflowing the
/// slots; the relay's waits for fetches went from 78.8 ms a frame (in an earlier run) to
/// 0, the settles for title memory read from 77 to 44 ms a frame, the frame
/// from 255-310 ms to 210-232 ms, the picture right. What it costs where
/// nothing is flagged: one dispatch of one group per compared piece, behind
/// the compare in the same list, that writes the piece's table entry.
fn inflight_fetch() -> bool {
    late()
}

/// The bytes of the PC's memory pieces fetched inside flights go to
/// ([`inflight_fetch`]): 64 MiB, 1,024 slots ([`inflight_slots`]). A
/// flight whose flagged pieces find no free slot lands the old way.
const INFLIGHT_FETCH_BYTES: u64 = 64 << 20;

/// A slot of [`CARD_FETCH`]: a 64 KiB piece as the compare cuts it, widened
/// to 16 bytes at both ends (one more 16-byte step where the copy does not
/// start at a multiple of 16 in its piece).
pub(crate) const INFLIGHT_SLOT: u64 = (64 << 10) + 16;

/// The slots for `bytes` asked of [`INFLIGHT_FETCH_BYTES`]: one per 64 KiB,
/// rounded down to a power of two (at least 1, at most 2^15: the shader's
/// byte offsets into the slots are 32-bit), so that
/// `ticket % slots` runs on without a jump when the 32-bit ticket wraps
/// (2^32 is a multiple of it; with 1,023 slots it would jump by 4 and two
/// tickets in the air could share a slot). The buffer is `slots` times
/// [`INFLIGHT_SLOT`], a little over `bytes`.
pub(crate) fn inflight_slots(bytes: u64) -> u32 {
    let wanted = (bytes >> 16).clamp(1, 1 << 15);
    1u32 << (63 - wanted.leading_zeros())
}

/// [`CARD_FETCH`]'s table entry for a piece the compare did not flag.
pub(crate) const INFLIGHT_NONE: u32 = 0xffff_ffff;

/// Where piece `i` of `span` starts in its [`CARD_FETCH`] slot, as an
/// offset of the copy: the compare's lower bound of the piece, widened down
/// to 16 bytes ([`CARD_COMPARE_WIDE`], before clamping to the declared range).
/// What `Shadow::card_piece` gives for the piece lies at or above it, and
/// within [`INFLIGHT_SLOT`] of it.
pub(crate) fn inflight_piece_from(span: &crate::shadow::CardSpan, i: u32) -> usize {
    let lo = (span.first + i) as usize * 65536;
    let lo = lo.saturating_sub(span.skew as usize);
    lo & !15
}

/// Whether the ticket `k` of [`CARD_FETCH`]'s counter gets a slot, with
/// every ticket below `floor` landed and `slots` slots: the slot is
/// `k % slots`. The tickets of flights still in the air are at or above
/// `floor` (they are taken in the order the compares run, which is the
/// line's: two compares on different host queues are ordered by a wait,
/// [`meet`]; and flights land in the line's order), so two that get a
/// slot are fewer than `slots` apart and never share one. The arithmetic
/// of the shader.
pub(crate) fn inflight_gets_slot(k: u32, floor: u32, slots: u32) -> bool {
    k.wrapping_sub(floor) < slots
}

/// The fetch inside a flight ([`inflight_fetch`]), run in the compare's list
/// right behind the compare of a declared range (a UAV barrier between):
/// one group per piece (looping where a range has more than 65,535); where
/// `differs` flags the piece, its first thread takes a ticket of the
/// counter (`table`'s dword 0) and, if [`inflight_gets_slot`], the group
/// copies the piece, cut and widened as the compare hashes it, into slot
/// `ticket % slots` of `fetched`. Every piece's entry in `table` (dword 1 +
/// its dword in `differs`) is written: the ticket, also one that got no
/// slot (the landing repeats the test with the plan's `landed`), or
/// [`INFLIGHT_NONE`].
/// Written as [`CARD_COMPARE_WIDE`] is (structured buffers of dwords, the root
/// signature [`card_fetch_root_signature`]'s), not as the author's
/// `ByteAddressBuffer` form with an embedded root signature, which Wine's
/// own compiler does not take.
pub(crate) const CARD_FETCH: &str = r#"
#define SLOT 65552u
#define NONE 0xffffffffu
cbuffer Span : register(b0) {
    uint first;    // the first piece
    uint skew;     // where the copy starts in its piece 0
    uint size;     // the copy's buffer, in bytes (a multiple of 64 KiB)
    uint pieces;
    uint out_at;   // the first piece's dword in `differs`, in bytes
    uint landed;   // every ticket below it is landed
    uint slots;    // slots of `fetched`
    uint groups;   // groups dispatched
};
StructuredBuffer<uint> now : register(t0);
RWStructuredBuffer<uint> differs : register(u0);
RWStructuredBuffer<uint> table : register(u1);
RWStructuredBuffer<uint> fetched : register(u2);
groupshared uint ticket;
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    [loop]
    for (uint i = group.x; i < pieces; i += groups) {
        if (t == 0u) {
            uint entry = NONE;
            if (differs[(out_at / 4u) + i] != 0u) {
                uint k;
                InterlockedAdd(table[0], 1u, k);
                entry = k;
            }
            table[1u + (out_at / 4u) + i] = entry;
            ticket = entry;
        }
        GroupMemoryBarrierWithGroupSync();
        uint k = ticket;
        GroupMemoryBarrierWithGroupSync();
        if (k != NONE && (k - landed) < slots) {
            uint piece = first + i;
            uint lo = piece * 65536u;
            lo = lo > skew ? lo - skew : 0u;
            uint hi = min((piece + 1u) * 65536u - skew, size);
            lo = lo & ~15u;
            hi = (hi + 15u) & ~15u;
            uint into = (k % slots) * (SLOT / 4u);
            [loop]
            for (uint at = lo + t * 16u; at < hi; at += 1024u) {
                uint w = at / 4u;
                uint d = into + (at - lo) / 4u;
                fetched[d] = now[w];
                fetched[d + 1u] = now[w + 1u];
                fetched[d + 2u] = now[w + 2u];
                fetched[d + 3u] = now[w + 3u];
            }
        }
    }
}
"#;

/// Since the last frame-rate line, of our own passes over copies in the
/// card's memory: hash passes after ranges were sent up, the pieces they
/// hashed, and compare passes after the lists.
static CARD_PASSES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// One declared range of a copy in the card's memory, in a submission.
struct CardRange {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// As declared (title addresses), for the statistics.
    declared: (usize, usize),
    span: crate::shadow::CardSpan,
    /// Its first piece's dword in the compare's results; unused when `compared` is false.
    at: u32,
    /// Whether the card compares it; else every piece is fetched.
    compared: bool,
}

/// What a submission does for copies in the card's memory.
struct CardPlan {
    ranges: Vec<CardRange>,
    /// The compare, run after the submission's lists.
    check: Option<ID3D12CommandList>,
    /// The copies whose card side was brought up to date, alive until the
    /// submission has run.
    _synced: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    /// The lists of ours the plan recorded (whether the compare, the
    /// list), given back by `Host::card_done`.
    lists: Vec<(bool, Prelude)>,
    /// With [`late`], the number of this plan's send of changed ranges
    /// (`QUEUE_ORDER`); else 0.
    sent_as: u64,
    /// Whether the compare's list fetches the flagged pieces itself
    /// ([`inflight_fetch`]): every compared range has its [`CARD_FETCH`].
    inflight: bool,
    /// The `CardInflight::landed` its [`CARD_FETCH`] was told: which of its
    /// tickets got a slot ([`inflight_gets_slot`]).
    inflight_landed: u32,
}

/// One compare (and optional in-flight fetch) for consecutive pieces of one buffer.
/// Port of larpcity larp 336c1906 (#3392), GPL-3.0.
struct PieceRun {
    owner: usize,
    skew: u32,
    first: u32,
    pieces: u32,
    at: u32,
}

#[cfg(test)]
#[path = "host/compare_landing_tests.rs"]
mod compare_landing_tests;

fn plan_pieces(
    runs: &mut Vec<PieceRun>,
    floor: usize,
    owner: usize,
    skew: u32,
    first: u32,
    pieces: u32,
    next: &mut u32,
    capacity: u64,
) -> Option<u32> {
    let end = first + pieces;
    if runs.len() > floor
        && let Some(last) = runs.last_mut()
        && last.skew == skew
        && first <= last.first + last.pieces
    {
        let extra = end.saturating_sub(last.first + last.pieces);
        if u64::from(*next) + u64::from(extra) > capacity {
            return None;
        }
        last.pieces += extra;
        *next += extra;
        return Some(last.at + (first - last.first));
    }
    if u64::from(*next) + u64::from(pieces) > capacity {
        return None;
    }
    let at = *next;
    runs.push(PieceRun {
        owner,
        skew,
        first,
        pieces,
        at,
    });
    *next += pieces;
    Some(at)
}

#[cfg(test)]
#[test]
fn disjoint_declarations_share_flags_only_for_the_same_buffers_pieces() {
    let mut runs = Vec::new();
    let mut next = 7;
    assert_eq!(plan_pieces(&mut runs, 0, 0, 0, 1, 2, &mut next, 12), Some(7));
    assert_eq!(plan_pieces(&mut runs, 0, 1, 0, 2, 2, &mut next, 12), Some(8));
    assert_eq!(plan_pieces(&mut runs, 0, 2, 0, 6, 1, &mut next, 12), Some(10));
    assert_eq!(plan_pieces(&mut runs, 2, 3, 0, 6, 1, &mut next, 12), Some(11));
    assert_eq!(plan_pieces(&mut runs, 2, 4, 0, 6, 2, &mut next, 12), None);
    assert_eq!(plan_pieces(&mut runs, 2, 5, 0, 6, 1, &mut next, 12), Some(11));
    assert_eq!(next, 12);
    assert_eq!(
        runs.iter()
            .map(|r| (r.owner, r.first, r.pieces))
            .collect::<Vec<_>>(),
        [(0, 1, 3), (2, 6, 1), (3, 6, 1)]
    );
}

#[cfg(test)]
#[test]
fn different_skews_never_share_compare_flags() {
    for first in [1, 2] { // overlapping and adjacent pieces
        let mut runs = Vec::new();
        let mut next = 0;
        assert_eq!(plan_pieces(&mut runs, 0, 0, 4, 1, 1, &mut next, 2), Some(0));
        assert_eq!(plan_pieces(&mut runs, 0, 1, 12, first, 1, &mut next, 2), Some(1));
        assert_eq!(runs.iter().map(|r| (r.owner, r.skew)).collect::<Vec<_>>(), [(0, 4), (1, 12)]);
    }
}

/// What made a copy or fill step (`Step::Copy`, `Step::Fill`), for the
/// steps' counts (`crate::safecopy::steps_line`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StepFrom {
    /// The title's buffer-region copy (`list.rs`, `copy_buffer_region`).
    CopyRegion,
    /// The title's copy of a whole buffer (`list.rs`, `copy_resource`).
    CopyResource,
    /// A constant buffer view in a descriptor table (`draw.rs`).
    FillTable,
    /// A root constant buffer view not on 256 bytes (`draw.rs`,
    /// `root_view`).
    FillRoot,
    /// A block the list handed out to the title (`draw.rs`,
    /// `upload_view`).
    FillUpload,
    /// A texture copy's source footprint in a buffer (`list.rs`).
    FillFootprint,
}

impl StepFrom {
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 6;
    #[cfg(feature = "diagnostics")]
    pub(crate) const ALL: [StepFrom; Self::N] =
        [Self::CopyRegion, Self::CopyResource, Self::FillTable, Self::FillRoot, Self::FillUpload, Self::FillFootprint];

    #[cfg(feature = "diagnostics")]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::CopyRegion => "title buffer-region copies",
            Self::CopyResource => "title whole-buffer copies",
            Self::FillTable => "fills for table constant views",
            Self::FillRoot => "fills for root constant views not on 256 bytes",
            Self::FillUpload => "fills of upload blocks",
            Self::FillFootprint => "fills of texture copy footprints",
        }
    }
}

/// One piece of submission-time work, in recorded order.
enum Step {
    /// A copy into title memory (destination, source, bytes, what made
    /// it): the title's buffer copies, which later refreshes must see.
    Copy(usize, usize, usize, StepFrom),
    /// A copy of title memory into the list's own upload memory
    /// (destination, source, bytes, what made it).
    Fill(usize, usize, usize, StepFrom),
    /// Brings a range (address, bytes) of a buffer's host copy up to date:
    /// once per submission, whichever lists ask, until a `Copy` or `Run`
    /// intervenes. With who asked (diagnostics, `crate::askwhy`).
    Refresh(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask),
    /// Work that may write title memory.
    Run(Box<dyn Fn() + Send>),
    /// Work that writes host memory only.
    Host(Box<dyn Fn() + Send>),
    /// Work that writes host memory only, reading title memory `(address, bytes)`.
    HostRead(usize, usize, Box<dyn Fn() + Send>),
    /// Shaders write a range (address, bytes) of a buffer's host copy.
    GpuWrite(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Brings exactly a range (address, bytes) of a buffer's host copy up
    /// to date, copied whole from title memory with nothing asked of the
    /// guards: a root view read by the engine's size (`crate::rootsize`).
    /// The checks of submissions sent ahead ([`late`]) take it as a read of
    /// title memory, as they take a `Refresh`; it is never done on the card
    /// behind the flights ([`plan_card_order`]).
    Exact(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask),
    /// The heap pass's refreshes as one step (`crate::bulkrefresh`): made
    /// into the same `Refresh`es, in this place, by [`Deferred::expand_bulk`]
    /// before anything reads the steps ([`HostList::deferred_expanded`]).
    RefreshMany(std::sync::Arc<crate::bulkrefresh::Run>),
}

/// What a list does on the CPU when it is submitted: copies between host
/// memory regions (title buffers, upload buffers and buffer copies), and
/// the upload buffers its GPU commands read, kept until the list is reset.
#[derive(Default)]
struct Deferred {
    /// Destination, source, bytes.
    copies: Vec<Step>,
    uploads: Vec<ID3D12Resource>,
    /// The bytes of `uploads` (counted in [`ALIVE`] while they are held).
    upload_bytes: u64,
    /// Host objects the list's commands name (pipelines, root signatures,
    /// descriptor heaps): the title may release its objects before it
    /// submits the list.
    kept: Vec<windows::core::IUnknown>,
    /// The objects of `kept`, by interface pointer: each is kept once
    /// however often the list's commands name it.
    kept_ids: FastSet<usize>,
    /// Host copies whose card buffer is the layer's that the list's commands
    /// read or write, each once, by pointer ([`HostList::hold_copy`]).
    copies_held: FastMap<usize, std::sync::Arc<crate::shadow::Shadow>>,
    /// What else the list's commands need alive until it has run: a DLSS
    /// feature it evaluated (`crate::dlss`).
    held: Vec<Box<dyn std::any::Any + Send>>,
    /// Staged VRAM address directories bound by this recording (non-ReBAR
    /// fallback, `crate::memory`); kept through repeated submissions until reset.
    staged_directories: Vec<std::sync::Arc<crate::memory::StagedDirectory>>,
    /// Buffer ranges refreshed since the last title copy (host copy,
    /// address, bytes): refreshing them again would find the same bytes.
    refreshed: FastSet<(usize, usize, usize)>,
    /// The bulk refreshes of the heap pass the list has asked since
    /// `refreshed` was last emptied: they answer for their keys as
    /// `refreshed` would (`crate::bulkrefresh`).
    bulk_runs: Vec<std::sync::Arc<crate::bulkrefresh::Run>>,
    /// Bulk steps still in `copies` unexpanded.
    bulk_pending: usize,
    /// Textures the list has used ([`HostList::first_use`]).
    textures: FastSet<usize>,
    /// Bottom-of-pipe writes, done once the list has run: address, what,
    /// bytes.
    writes: Vec<(usize, crate::queue::Written, usize)>,
    /// Textures read back (texture to buffer copies), done once the list
    /// has run: the host buffer the list copies the texels into, the title
    /// memory they go to, the bytes of a row, the rows, the title's row
    /// pitch.
    backs: Vec<(ID3D12Resource, usize, [usize; 3])>,
    /// For `crate::copyback`: the textures the list moved into a write
    /// state, by resource, with their host copies.
    wrote: FastMap<usize, std::sync::Arc<crate::resource::HostTexture>>,
    /// For `crate::copyback`: the copies into textures' readback buffers
    /// recorded behind the list's submission, counted once it has run.
    texture_backs: Vec<crate::copyback::Back>,
    /// For `crate::copyback`: the ranges of readback objects the list
    /// declared written, grouped by the copy for each generation.
    readbacks: Vec<crate::copyback::readbacks::Writes>,
    /// For `crate::copyback`: the copies of readback objects recorded
    /// behind the list's submission, landed once it has run.
    readback_backs: Vec<crate::copyback::readbacks::Back>,
    /// Whether the indirect-work budget is zeroed for this recording (a
    /// step on the CPU, or in the list for the card's copy).
    budget_zeroed: bool,
    /// The bytes of the indirect scratch buffer the clamps of this
    /// recording wrote, from its start ([`HostList::indirect_slot`]).
    indirect_used: u64,
    /// Buffer objects (`crate::bufobj`) the list used while a write lock
    /// on them was open, each once: their bytes go up at its submission.
    open_uses: Vec<std::sync::Arc<crate::bufobj::Object>>,
    /// Fills of table constant views done at the list's close instead of
    /// as steps (`crate::fillclose`).
    at_close: crate::fillclose::AtClose,
    /// Diagnostics: the constants the list reads in the heap view, and
    /// their bytes at its submission (`crate::constcheck`).
    #[cfg(feature = "diagnostics")]
    heap_constants: crate::constcheck::Held,
    /// Diagnostics, with the fed heap's check: the ranges of the fed heap
    /// the list's binds read, compared at its submission with what went up
    /// (`crate::heapfeed::Reads`).
    #[cfg(feature = "diagnostics")]
    fed_reads: crate::heapfeed::Reads,
    /// The list ends at a bottom-of-pipe value write that a queue may wait
    /// for (`crate::list`'s cut at such a write): its submission signals
    /// the host queue's fence right behind it ([`Host::submit`]).
    ends_at_write: bool,
}

impl Deferred {
    /// Whether a bulk refresh of the heap pass covers `key`.
    fn bulk_has(&self, key: &(usize, usize, usize)) -> bool {
        !self.bulk_runs.is_empty() && self.bulk_runs.iter().any(|r| r.has(key))
    }

    /// The bulk steps of `copies` made into the `Refresh`es they stand for,
    /// in their places.
    fn expand_bulk(&mut self) {
        if self.bulk_pending == 0 {
            return;
        }
        let old = std::mem::take(&mut self.copies);
        let extra: usize = old
            .iter()
            .map(|s| if let Step::RefreshMany(run) = s { run.pushes() } else { 0 })
            .sum();
        let mut out = Vec::with_capacity(old.len() + extra);
        for step in old {
            match step {
                Step::RefreshMany(run) => {
                    let start = out.len();
                    for &(i, len) in &run.bundle.plain {
                        let (shadow, from, to) = &run.bundle.spans[i as usize];
                        if !run.skip.is_empty() && run.skip.contains(&(std::sync::Arc::as_ptr(shadow) as usize)) {
                            continue;
                        }
                        out.push(Step::Refresh(shadow.clone(), *from as usize, len, Ask::sized(Who::HeapViews, to - from)));
                    }
                    if run.expected.is_some() {
                        let made: Vec<_> = out[start..]
                            .iter()
                            .filter_map(|s| match s {
                                Step::Refresh(shadow, at, len, _) => Some((std::sync::Arc::as_ptr(shadow) as usize, *at, *len)),
                                _ => None,
                            })
                            .collect();
                        run.compare(&made);
                    }
                }
                other => out.push(other),
            }
        }
        self.copies = out;
        self.bulk_pending = 0;
    }

    /// Holds `buffer` (`size` bytes of upload memory) until the list is
    /// reset.
    fn hold_upload(&mut self, buffer: ID3D12Resource, size: u64) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(size, Ordering::Relaxed);
        self.upload_bytes += size;
        self.uploads.push(buffer);
    }
}

/// What a list held for its commands ([`Deferred`]'s fields of these
/// names), in the containers it was held in.
#[derive(Default)]
struct HeldByList {
    uploads: Vec<ID3D12Resource>,
    kept: Vec<windows::core::IUnknown>,
    copies_held: FastMap<usize, std::sync::Arc<crate::shadow::Shadow>>,
    held: Vec<Box<dyn std::any::Any + Send>>,
}
// SAFETY: D3D12 resources and COM interfaces are free-threaded and are
// dropped once, after the submission that names them has finished.
unsafe impl Send for HeldByList {}

/// Emptied ones, with their room, for the next lists cleared
/// (`LARP_CLEAR_USED`), at most [`SPARE_HELD_MOST`].
static SPARE_HELD: Mutex<Vec<HeldByList>> = Mutex::new(Vec::new());
const SPARE_HELD_MOST: usize = 32;

/// One on its way to be let go ([`offload_drop`]): dropped, what it holds
/// goes, in the order a list's clear let it go, and the containers are kept
/// as spares.
struct HeldGoing(HeldByList);

impl Drop for HeldGoing {
    fn drop(&mut self) {
        let mut held = std::mem::take(&mut self.0);
        held.uploads.reuse();
        held.kept.reuse();
        held.copies_held.reuse();
        held.held.reuse();
        let mut spare = SPARE_HELD.lock().unwrap_or_else(|e| e.into_inner());
        if spare.len() < SPARE_HELD_MOST {
            spare.push(held);
        }
    }
}

impl Deferred {
    /// What dropping it and taking a new one did, keeping the containers'
    /// capacity ([`Reuse`]): the counts of [`Drop`] first, then each field
    /// in the order of its declaration, the order they were dropped in.
    fn clear(&mut self) {
        let Deferred {
            copies,
            uploads,
            upload_bytes,
            kept,
            kept_ids,
            copies_held,
            held,
            staged_directories,
            refreshed,
            bulk_runs,
            bulk_pending,
            textures,
            writes,
            backs,
            wrote,
            texture_backs,
            readbacks,
            readback_backs,
            budget_zeroed,
            indirect_used,
            open_uses,
            at_close,
            #[cfg(feature = "diagnostics")]
            heap_constants,
            #[cfg(feature = "diagnostics")]
            fed_reads,
            ends_at_write,
        } = self;
        ALIVE[6].fetch_sub(uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(*upload_bytes, Ordering::Relaxed);
        copies.reuse();
        let holds = !uploads.is_empty() || !kept.is_empty() || !copies_held.is_empty() || !held.is_empty();
        if release_bg() && holds && crate::draw::clear_used() {
            // Handed over in the containers they are in, for emptied ones
            // ([`HeldGoing`]): no walk of the map and no new vectors here.
            // (The staged directories stay here, as below.)
            let mut going = SPARE_HELD.lock().unwrap_or_else(|e| e.into_inner()).pop().unwrap_or_default();
            std::mem::swap(&mut going.uploads, uploads);
            std::mem::swap(&mut going.kept, kept);
            std::mem::swap(&mut going.copies_held, copies_held);
            std::mem::swap(&mut going.held, held);
            offload_drop(HeldGoing(going));
        } else if release_bg() && holds {
            // The staged directories stay here: giving one up is a count
            // going down, and `crate::memory` reads that count to find an
            // idle version; late, it would find none and refuse a replace.
            struct DeferredHeldDrop {
                _uploads: Vec<ID3D12Resource>,
                _kept: Vec<windows::core::IUnknown>,
                _copies_held: Vec<std::sync::Arc<crate::shadow::Shadow>>,
                _held: Vec<Box<dyn std::any::Any + Send>>,
            }
            // SAFETY: D3D12 resources and COM interfaces are free-threaded and
            // are dropped once after the GPU submission has finished.
            unsafe impl Send for DeferredHeldDrop {}
            let batch = DeferredHeldDrop {
                _uploads: uploads.drain(..).collect(),
                _kept: kept.drain(..).collect(),
                _copies_held: copies_held.drain().map(|(_, s)| s).collect(),
                _held: held.drain(..).collect(),
            };
            offload_drop(batch);
        }
        uploads.reuse();
        *upload_bytes = 0;
        kept.reuse();
        kept_ids.reuse();
        copies_held.reuse();
        held.reuse();
        staged_directories.reuse();
        refreshed.reuse();
        bulk_runs.clear();
        *bulk_pending = 0;
        textures.reuse();
        writes.reuse();
        backs.reuse();
        wrote.reuse();
        texture_backs.reuse();
        readbacks.reuse();
        readback_backs.reuse();
        *budget_zeroed = false;
        *indirect_used = 0;
        open_uses.reuse();
        at_close.reuse();
        #[cfg(feature = "diagnostics")]
        heap_constants.reuse();
        #[cfg(feature = "diagnostics")]
        fed_reads.reuse();
        *ends_at_write = false;
    }
}

/// The most bytes of capacity one container of a list's ([`Deferred`],
/// `crate::draw::State`) keeps across the list's reset; one that grew
/// past it is let go and starts empty, as every one did before. A list's
/// reset dropped every container, and each recording grew them again
/// (a run's profile: heap allocation 6% of the recording threads'
/// samples, with the vectors' and maps' growth among it). The bound keeps
/// one large recording from holding its memory for the run on a host list
/// that later records little (host lists move between the title's lists
/// through `crate::list`'s idle ones; rtoff1 had 887 alive), and bounds
/// what clearing a map costs (it walks the map's whole capacity). Not
/// measured: how large lists' containers grow.
pub(crate) const KEEP_BYTES: usize = 256 << 10;

/// The most bytes of capacity a container keeps past [`KEEP_BYTES`] when its
/// last use filled a quarter of it or more (`LARP_LIST_KEEP_BUSY`).
pub(crate) const KEEP_BUSY_BYTES: usize = 4 << 20;

/// Whether the list containers that grew past [`KEEP_BYTES`] and were then
/// well used keep their capacity across a reset (`LARP_LIST_KEEP_BUSY`,
/// on; `=0` is the old rule, every container past [`KEEP_BYTES`] let go).
///
/// The frame's heap pass asks some 6,100 host copies a frame of its list:
/// 6,100 steps and as many keys of `Deferred::refreshed`, which is
/// past 256 KiB once the vector has doubled to 8,192 steps or the set has
/// grown past 7,168 keys. Every reset then let it go and the next frame
/// grew it again, a doubling at a time (the vector copied about twice its
/// final size, the set rehashed at every step), on the thread that
/// submits. A container whose last use filled a quarter of its capacity
/// is a list's steady load, not one large recording that later lists
/// record little on; it is kept, up to [`KEEP_BUSY_BYTES`]. Only what
/// is kept changes, never what a container holds.
fn keep_busy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_LIST_KEEP_BUSY").map_or(true, |v| v.trim() != "0"))
}

/// Whether a container of `capacity` bytes of which the last use filled
/// `used` is emptied with its capacity kept ([`Reuse`]).
fn keeps(capacity: usize, used: usize) -> bool {
    keeps_with(capacity, used, keep_busy())
}

fn keeps_with(capacity: usize, used: usize, busy: bool) -> bool {
    capacity <= KEEP_BYTES || (busy && capacity <= KEEP_BUSY_BYTES && used.saturating_mul(4) >= capacity)
}

/// The per-list maps' and sets' hasher: their keys are pointers,
/// addresses and small numbers the layer makes, each mixed once
/// (`crate::descriptor::stage::KeyHasher`) in place of SipHash.
pub(crate) type FastHash = std::hash::BuildHasherDefault<crate::descriptor::stage::KeyHasher>;
pub(crate) type FastMap<K, V> = std::collections::HashMap<K, V, FastHash>;
pub(crate) type FastSet<K> = std::collections::HashSet<K, FastHash>;

/// Emptied for the next use, with its capacity kept up to [`KEEP_BYTES`].
/// The elements are dropped in the same order either way.
pub(crate) trait Reuse {
    fn reuse(&mut self);
}

impl<T> Reuse for Vec<T> {
    fn reuse(&mut self) {
        let size = std::mem::size_of::<T>();
        if !keeps(self.capacity().saturating_mul(size), self.len().saturating_mul(size)) {
            *self = Vec::new();
        } else {
            self.clear();
        }
    }
}

impl<K, V, S: Default> Reuse for std::collections::HashMap<K, V, S> {
    fn reuse(&mut self) {
        let size = std::mem::size_of::<(K, V)>();
        if !keeps(self.capacity().saturating_mul(size), self.len().saturating_mul(size)) {
            *self = Self::default();
        } else {
            self.clear();
        }
    }
}

thread_local! {
    /// Per-thread scratch set for deduplicating open buffer-object uses across
    /// the lists of one submission ([`Host::submit`]).
    static SENT_OBJECTS: std::cell::RefCell<FastSet<usize>> = std::cell::RefCell::new(FastSet::default());
}

/// The submission's set of buffer objects already sent, taken out of the thread's
/// [`SENT_OBJECTS`] at the first insert (a submission with no open uses touches neither) and
/// given back cleared on drop, instead of a fresh set every submission. Taken out, not
/// borrowed, so no `RefCell` borrow is held across the submission's callbacks. Port of
/// larpcity larp 62cdad99 (#2416), GPL-3.0.
struct SentObjects(Option<FastSet<usize>>);

impl SentObjects {
    fn new() -> Self {
        Self(None)
    }

    fn insert(&mut self, id: usize) -> bool {
        self.0.get_or_insert_with(|| SENT_OBJECTS.with(|cell| std::mem::take(&mut *cell.borrow_mut()))).insert(id)
    }
}

impl Drop for SentObjects {
    fn drop(&mut self) {
        if let Some(mut set) = self.0.take() {
            if std::thread::panicking() {
                return;
            }
            set.reuse();
            SENT_OBJECTS.with(|cell| {
                let mut slot = cell.borrow_mut();
                if set.capacity() >= slot.capacity() {
                    *slot = set;
                }
            });
        }
    }
}

impl<K, S: Default> Reuse for std::collections::HashSet<K, S> {
    fn reuse(&mut self) {
        let size = std::mem::size_of::<K>();
        if !keeps(self.capacity().saturating_mul(size), self.len().saturating_mul(size)) {
            *self = Self::default();
        } else {
            self.clear();
        }
    }
}

impl Drop for Deferred {
    fn drop(&mut self) {
        ALIVE[6].fetch_sub(self.uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
    }
}

/// Whether a queue's submissions go to the card without a wait for each:
/// always but in the timing run (`LARP_GPU_TIMING`, which waits for
/// every list on its own).
///
/// Every submission was prepared, sent, waited for and copied back before
/// the next one was looked at, so the card stood idle while we prepared
/// and we stood idle while it ran: in one run a frame of 446 ms is 134 ms of
/// preparing, 194 ms of waiting and 78 ms of copying back, one after the
/// other, on the one thread that submits.
///
/// So a queue's submission is sent and joins a line of "flights"
/// ([`Flight`]); the thread goes on to the next one while the card runs.
/// A thread of its own ([`relay_worker`]) lands flights as soon as the
/// card has run them, in the order they were sent and without the
/// submission lock: it fetches and merges what their shaders wrote to
/// copies in the card's memory, compares and merges the other copies,
/// frees the flights' ranges, and then does their read-backs, their
/// bottom-of-pipe writes and the fence signals behind them, in the line's
/// order. The submitting thread meanwhile prepares and sends the next
/// submissions. Where the title, or our own preparing, can observe what
/// the flights do, [`Host::settle`] waits until that thread has landed
/// what is in the air. Those points, exactly:
///
/// 1. a synchronous submission of ours ([`Host::execute`]): a read-back or
///    map of a texture, a clear or upload run at once;
/// 2. the next submission reads title memory that a flight's shaders may
///    write: a title buffer copy, a fill of upload memory, a texture's
///    memory, any step that runs code of ours on title memory
///    ([`late_blocked`]); a read that runs no code of ours waits only
///    until the flights that declared that memory have landed, not for
///    everything in the air (the walls of the first room were found drawn
///    in every run with this and in fewer than half without it);
/// 3. the next submission refreshes a range of a host copy that a flight's
///    shaders may write, the title wrote a page of it since it was last
///    copied, and the bytes the title changed cannot be put in beside the
///    flights' writes ([`stale_under_flights`], below);
/// 4. a queue stands at a wait for a memory value that no flight's
///    bottom-of-pipe write is known to satisfy, at an address a flight may
///    write ([`late_met`]);
/// 5. the title blocks on a fence without an event;
/// 6. the flights hold [`LATE_MOST`] host lists: it waits until there are
///    fewer, not until there are none.
///
/// What the title is told (bottom-of-pipe writes, fence values) is told
/// when the card has really run the work, later than before and never
/// earlier; a fence signalled on a queue while flights are in the air is
/// set behind them. A wait for a memory value that a flight's
/// bottom-of-pipe write satisfies counts as met: the waiting part goes to
/// the card behind the fence signal right after the list that ends at the
/// write (the flight's own signal for a write no wait had named when it
/// was recorded), which is the order the wait asks for.
///
/// With every settle done on the thread that holds the submission lock
/// (wait for everything in the air, copy back with the card standing, only
/// then go on preparing) the frame stayed a relay: the card worked about
/// 242 ms of it and one thread prepared, waited and copied back for about
/// 220. What makes landing on another thread safe is in
/// `crate::shadow`'s notes on the relay (ranges counted per flight; a merge that never
/// stores into memory the card may be writing; sends to card copies
/// numbered) and here: flights land in the order of [`LINE`] by one
/// thread, so a later flight's results never reach title memory before an
/// earlier flight's; the compare on the card stores the hash it made, so
/// each flight's compare flags exactly what changed since the compare
/// before it, however late the pieces are fetched; the fetch goes to the
/// queue under [`QUEUE_ORDER`], which says which sends of title bytes the
/// card had received when it ran.
///
/// Where the title wrote a page that lies in a range a flight's shaders
/// may write, the bytes the title changed are found (the page as it is now
/// against what the copy held when the flight was prepared) and put into
/// the copy, and only those: what the flight's shaders write beside them
/// stays (`Shadow::merge_under_writes`). The flights are settled for it
/// only where that cannot be done: memory that is not write-watched, or a
/// copy in the card's memory with more changed runs than a submission
/// should send up one by one. Settling there instead settled the flights
/// five times a frame of twelve in one run, each time with the card's work
/// still to wait for: 172 ms a frame of waiting were left of 200. What
/// differs from settling first: a byte both the title and a flight's
/// shader wrote is the title's if the shader wrote it first, the shader's
/// if it wrote it afterwards; settled first it was always the shader's.
/// The title writing a byte a shader of its own is writing is a race on
/// the console too.
///
/// The present is no point where flights are settled either. The copy to
/// the back buffer is sent as a flight of its own (`Host::execute_own`, a
/// list of its own for each present in the air) and the swap chain is told
/// to present behind it; the queue's call returns, and the card finishes
/// the frame while the title records the next one. What is left out with
/// it: the look whether the presented frame is black (diagnostics; it
/// reads the frame back at once). A frame that is saved or listed is
/// presented the old way. Once every second and a half a submission
/// settles the flights all the same, for the sweep that lets idle host
/// objects go (it needs nothing in the air).
///
/// What it assumes beyond today: memory the title rewrites between two of
/// its submissions, without waiting for the first, may be seen by the
/// first's shaders (as on the console, where the card reads title memory
/// when it runs, not when the list is submitted).
pub(crate) fn late() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_GPU_TIMING").is_none())
}

/// Told when something joins [`LINE`], for the thread that lands flights
/// ([`late`]); [`LINE_MOVED`] stays the word for the thread that looks at
/// what queues hold.
static RELAY_MOVED: std::sync::Condvar = std::sync::Condvar::new();

/// Told when flights have landed ([`late`]): who waits for that looks
/// again, and the lander ([`lander`]) takes their lists.
static LINE_LANDED: std::sync::Condvar = std::sync::Condvar::new();

/// With [`late`], the order of what we put on the queue: the number of
/// sends of changed ranges to copies in the card's memory so far
/// (`Host::card_before`). Held from the taking of the ranges until their
/// list is on the queue, and while a fetch of pieces goes to the queue: a
/// fetch sent with the count at N ran behind sends 1..N and ahead of every
/// later one.
static QUEUE_ORDER: Mutex<u64> = Mutex::new(0);

/// The relay's last fetch of card copies' pieces on the graphics queue
/// ([`Host::relay_card_back`]): its fence, the value signalled behind it,
/// and the value the compute queue was last told to wait for
/// ([`Host::behind_fetch`]). Set and read with [`QUEUE_ORDER`] held.
struct FetchMark {
    fence: ID3D12Fence,
    value: u64,
    told: u64,
}
// SAFETY: a D3D12 fence (free-threaded).
unsafe impl Send for FetchMark {}
static RELAY_FETCH: Mutex<Option<FetchMark>> = Mutex::new(None);

/// Since the last frame-rate line, of the thread that lands flights
/// ([`late`]): landings, flights landed, microseconds it waited for the
/// card with nothing to land, microseconds it waited for fetches of card
/// copies' pieces, microseconds of landing in all.
static RELAY_STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Since the last frame-rate line, with [`inflight_fetch`]: pieces merged
/// from the slots their flights fetched them to, their bytes, landings that
/// went the old way because a plan's pieces overflowed the slots, and
/// landings that fetched the old way (for any reason, overflow too).
static INFLIGHT_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// After a fetch the old way taken with the queue's count at `after`, for
/// plans whose highest send is `landed`: up to which send the notes of
/// sends to card copies may go (`crate::shadow::relay_fetched`).
///
/// Without [`inflight_fetch`] every later merge is of a later fetch, whose
/// count is `after` or more: notes up to `after` are of no use, as before.
/// With it, a flight still in the air, sent before the fetch, merges its
/// own slot with "fetched after" its own send, which may be below `after`:
/// it needs the notes of the sends between, or it takes the title's bytes
/// that went up in them for its shaders' writes and puts its older card
/// bytes over them. (Flights 5, 6, 7 in the air; 5 lands the old way with
/// the count at 7; a title byte went up in send 7 into a piece 6's shaders
/// write; 6 lands from its slot, which holds that byte from before send 7.)
/// So the mark goes only to the landed plans' highest send: every flight
/// still to land was sent after it, and every later fetch the old way
/// takes a count at least that high. (`CardInflight::brought` is another
/// matter: the card's bytes the fetch put in the CPU's side, not the
/// title's.)
pub(crate) fn fallback_fetched_mark(inflight: bool, after: u64, landed: Option<u64>) -> u64 {
    match (inflight, landed) {
        (false, _) => after,
        (true, Some(landed)) => landed.min(after),
        (true, None) => 0,
    }
}

/// The landed mark of [`CARD_FETCH`]'s tickets after ticket `k` landed: one
/// past `k` if that is ahead of `landed`, in wrapping order (tickets in the
/// air are always within 2^31 of the mark), else `landed`.
pub(crate) fn inflight_raise(landed: u32, k: u32) -> u32 {
    let next = k.wrapping_add(1);
    if (next.wrapping_sub(landed) as i32) > 0 { next } else { landed }
}

/// With [`inflight_fetch`], after a landing merged (either way): the tickets
/// these plans' fetches took are landed, and their slots may be written
/// over. Plans land in the line's order and tickets are taken in the
/// order the compares run (a UAV barrier opens every compare's list, and
/// two compares on different host queues are ordered by a wait, [`meet`]),
/// which is the line's, so every ticket of a plan in the air is ahead of
/// these.
///
/// The counter is never reset and wraps after 2^32 tickets: the mark is
/// raised in wrapping order ([`inflight_raise`]), and the slots are a power
/// of two, so `k % slots` runs on across the wrap. shortcut: ticket
/// 0xffff_ffff reads as [`INFLIGHT_NONE`]; a flagged piece that draws it
/// copies nothing and its landing goes the old way, once every 2^32.
fn inflight_tickets_landed(plans: &[&CardPlan]) {
    let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(work) = work.as_mut() else {
        return;
    };
    let dwords = (work.differs.2 / 4) as usize;
    let Some(inflight) = work.inflight.as_mut() else {
        return;
    };
    // SAFETY: the mapping of the tickets; these plans' fetches have run.
    let table = unsafe { std::slice::from_raw_parts((inflight.table.1 as *const u32).add(1), dwords) };
    for plan in plans.iter().filter(|p| p.inflight) {
        for r in plan.ranges.iter().filter(|r| r.compared) {
            for p in 0..r.span.pieces {
                if let Some(&k) = table.get((r.at + p) as usize)
                    && k != INFLIGHT_NONE
                {
                    inflight.landed = inflight_raise(inflight.landed, k);
                }
            }
        }
    }
    // Every flight still to land was sent after these: what fetches the old
    // way brought up to them concerns none of them.
    if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
        inflight.brought.retain(|b| b.3 > last);
    }
}

/// Of the line's things in order (a flight: its host queue and the value
/// signalled on that queue's fence behind it; a write or a signal behind a
/// flight: `None`): how many, from the front, can be landed when the card
/// has reached `completed` on each queue's fence: everything ahead of the
/// first flight it has not run. A later flight never lands before an
/// earlier one, whichever queue each ran on, and what follows a flight (its
/// bottom-of-pipe writes, signals) never before the flight. `None`: a
/// removed device reports `u64::MAX` for a fence, which proves no flight ran
/// (ported from skuza-oss/vodka d0ac26fc).
fn landable(line: &[Option<(usize, u64)>], completed: [u64; 2]) -> Option<usize> {
    if completed.contains(&u64::MAX) {
        return None;
    }
    Some(line.iter().position(|f| f.is_some_and(|(q, f)| f > completed[q])).unwrap_or(line.len()))
}

#[cfg(test)]
mod landable_tests {
    #[test]
    fn a_removed_device_lands_nothing() {
        let line = [Some((0, 2)), None, Some((1, 5)), Some((0, 2))];
        assert_eq!(super::landable(&line, [1, 5]), Some(0));
        assert_eq!(super::landable(&line, [2, 4]), Some(2));
        assert_eq!(super::landable(&line, [2, 5]), Some(4));
        assert_eq!(super::landable(&line, [u64::MAX, 5]), None);
        assert_eq!(super::landable(&line, [2, u64::MAX]), None);
    }
}

/// For one plan of copies in the card's memory, with [`late`]: `flags`
/// holds, for every piece of every range of the plan, the copy, the
/// piece's number in the copy and whether the compare flagged it there (or
/// did not run). The pieces to fetch, under whichever range: all of them
/// flagged under any. Two ranges of a plan may hold parts of the same
/// 64 KiB piece; the compare hashes the whole piece for each and stores
/// the hash, so the second of them may find it stored already and not
/// flag it.
fn flagged_pieces(flags: &[(usize, u32, bool)]) -> std::collections::HashSet<(usize, u32)> {
    flags.iter().filter(|f| f.2).map(|f| (f.0, f.1)).collect()
}

/// The most host lists in the air before the submitting thread waits for
/// fewer (128 stopped the submitting thread twice a frame for 92-103 ms in
/// all while the card stood idle 64-113 ms a frame, in three runs;
/// 32 settled the flights three times a
/// frame in one run and 64 still 1.3-1.7 times in another, with 12,919 tables
/// asked and none refused; watch "tables asked, N refused"): their dynamic
/// descriptor slots, upload
/// memory and scratch chunks are held until then, and a frame's lists held
/// all at once ran the slots out before.
const LATE_MOST: usize = 256;

/// [`LATE_MOST`], or `LARP_LATE_MOST` (a number of 64 or more; fps-loop l1: with ~218
/// lists a frame, 256 let barely more than one frame be in the air, and the
/// title's submitting thread waited ~3.4 ms a frame for the card).
fn late_most() -> usize {
    // (Study words `most384`, `most512`: the cap raised inside one start.)
    if crate::perfprobe::word("most512") {
        return 512;
    }
    if crate::perfprobe::word("most384") {
        return 384;
    }
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        let most = std::env::var("LARP_LATE_MOST").ok().and_then(|v| v.trim().parse().ok()).filter(|&n: &usize| n >= 64).unwrap_or(LATE_MOST);
        tracing::info!(most, "flights: the most host lists in the air before the submitting thread waits for fewer (LARP_LATE_MOST)");
        most
    })
}

/// Per host copy, the ranges a submission's shaders may write, as declared
/// (address, end).
type Declared = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>);

/// Per host copy, ranges (address, end) a submission's card copies wrote
/// from another host copy ([`refresh_late`]), and that copy: kept closed
/// to the copy's refreshes until the submission lands, with nothing put
/// back into title memory from them (the other copy's own flight puts the
/// same bytes there). Until then they count as that other copy's writes
/// in the air.
type Closed = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>, std::sync::Arc<crate::shadow::Shadow>);

/// A submission's [`Closed`] ranges, from its lists' notes, each once.
fn closed_ranges(runs: &[&HostList]) -> Vec<Closed> {
    let mut out: Vec<Closed> = Vec::new();
    for list in runs {
        for (copy, address, len, from) in list.card_closed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let range = (*address, *address + *len);
            match out.iter_mut().find(|(c, _, f)| std::sync::Arc::ptr_eq(c, copy) && std::sync::Arc::ptr_eq(f, from)) {
                Some((_, ranges, _)) => {
                    if !ranges.contains(&range) {
                        ranges.push(range);
                    }
                }
                None => out.push((copy.clone(), vec![range], from.clone())),
            }
        }
    }
    out
}

/// What flights' [`Closed`] ranges add to the line: (address, end) and
/// (owner, address, end), the owner the copy the bytes came from.
fn closed_in_line(closed: &[Closed]) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    closed
        .iter()
        .flat_map(|(_, ranges, from)| ranges.iter().map(move |&(a, b)| (std::sync::Arc::as_ptr(from) as usize, a, b)))
}

/// A landed flight's declared ranges released: each declared range of a
/// copy once ([`crate::shadow::Shadow::copy_back_done`]), whether its
/// shaders write it (`back`), its card copies do ([`Closed`]), or both.
///
/// Each submission that declares a range counts once in the copy's
/// flights' counts, however it declares it (`writing` or `closing`, any
/// number of times). The landing released `back` and then each `Closed`
/// group: a range in both (a title buffer copy done on the card,
/// [`copy_late`], whose destination is also a piece of a refresh done on
/// the card, [`refresh_late`]) or in two groups was released twice, and
/// with another flight in the air holding it too, that flight's hold went
/// with it: the range open to refreshes (title bytes over what its
/// shaders write), its bytes taken again for a later snapshot, and with
/// nothing else declared the snapshot given back while that flight was
/// still to be compared with it.
///
/// The pages a flight's card copies wrote from another copy ([`Closed`])
/// keep that copy's bytes, and stay noted current, until the title writes
/// them: where the other copy's bytes were not the title's (bytes of it
/// the write watch did not flag, a merge left with title memory not
/// there), nothing takes the title's again.
///
/// With diagnostics, each range that is no longer held though a flight
/// still in the air declared it is said (`crate::shadow::RACE` 0), and
/// ranges that were released twice are counted (1) either way.
fn release(flight: &Flight) {
    let mut all: Vec<Declared> = flight.back.clone();
    for (shadow, ranges, _) in &flight.closed {
        match all.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
            Some((_, list)) => {
                for range in ranges {
                    if list.contains(range) {
                        let number = flight.number;
                        crate::shadow::race(1, || format!("flight {number}: {range:x?} both written and closed, or closed twice"));
                    } else {
                        list.push(*range);
                    }
                }
            }
            None => all.push((shadow.clone(), ranges.clone())),
        }
    }
    for (shadow, ranges) in &all {
        shadow.copy_back_done(ranges);
    }
    #[cfg(feature = "diagnostics")]
    {
        let open: Vec<(&std::sync::Arc<crate::shadow::Shadow>, (usize, usize))> = all
            .iter()
            .flat_map(|(shadow, ranges)| ranges.iter().map(move |&range| (shadow, range)))
            .filter(|(shadow, range)| !shadow.holds(*range))
            .collect();
        if open.is_empty() {
            return;
        }
        let line = line();
        for (shadow, range) in open {
            let held = line.line.iter().find_map(|item| match item {
                Late::Run(f)
                    if f.back.iter().any(|(s, r)| std::sync::Arc::ptr_eq(s, shadow) && r.contains(&range))
                        || f.closed.iter().any(|(s, r, _)| std::sync::Arc::ptr_eq(s, shadow) && r.contains(&range)) =>
                {
                    Some(f.number)
                }
                _ => None,
            });
            if let Some(later) = held {
                let number = flight.number;
                crate::shadow::race(0, || format!("flight {number} released {range:x?}, which flight {later} in the air declared"));
            }
        }
    }
}

/// What [`Host::submit`] hands back for a submission it sent and did not
/// wait for.
struct Sent {
    /// Its number among the submissions started.
    number: u64,
    /// The host queue its lists went to (`crate::queues`), and the value
    /// signalled on that queue's fence behind them.
    queue: usize,
    fence: u64,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    /// Ranges its card copies wrote from other copies ([`Closed`]).
    closed: Vec<Closed>,
    /// Title memory ranges written by its texture read-backs on landing.
    backs: Vec<(usize, usize)>,
    /// Its bottom-of-pipe writes: address, what, bytes, and the value of
    /// its host queue's fence signalled behind the list that holds the
    /// write (at most `fence`: a list that ends at a write a queue may wait
    /// for ends a group of the submission's lists, [`Host::submit`]).
    writes: Vec<(usize, crate::queue::Written, usize, u64)>,
    /// What its lists touch, for the other host queue's work sent while
    /// it may run.
    touch: Option<Box<Touch>>,
    /// The marks of its lists of the layer's own (`crate::cardzones`).
    layers: Vec<crate::cardzones::Layer>,
    /// How its lists were sent (`crate::cardzones::sent_at`).
    sent_at: crate::cardzones::Sending,
    /// When and in which frame it was sent, for the card's busy time from its landing
    /// (`crate::longframe::flight_landed`).
    sent_mark: crate::longframe::FlightMark,
}

/// A submission on the card that has not been waited for ([`late`]): its
/// host lists, taken from the title's (which it may reset meanwhile), and
/// what is to be done once it has run.
struct Flight {
    number: u64,
    /// The host queue its lists run on (`crate::queues`), and the value
    /// signalled on that queue's fence behind them.
    queue: usize,
    fence: u64,
    lists: Vec<crate::list::Detached>,
    order: Vec<usize>,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    closed: Vec<Closed>,
    backs: Vec<(usize, usize)>,
    /// As [`Sent`]'s.
    touch: Option<Box<Touch>>,
    /// As [`Sent`]'s, landed with its lists.
    layers: Vec<crate::cardzones::Layer>,
    /// As [`Sent`]'s.
    sent_at: crate::cardzones::Sending,
    /// As [`Sent`]'s.
    sent_mark: crate::longframe::FlightMark,
}

/// What a submission's own work beside the title's commands did, for the
/// order between the host queues: the title textures its copies of
/// textures read back (`crate::copyback::behind`) took to a copy layout
/// and back (by host copy), and the host copies its fills on the card
/// read.
#[derive(Default)]
struct PreludeNotes {
    moves: Vec<usize>,
    read: Vec<usize>,
}

/// A texture as a submission uses it ([`Touch`]).
#[derive(Clone, Copy)]
struct TexUse {
    /// A list writes it ([`Named`]'s); else the lists only read it or
    /// state its layout.
    write: bool,
    /// The layer takes it to a copy layout and back behind the lists, for
    /// the copy of a texture read back (`crate::copyback::behind`): the
    /// one layout change that is not the title's.
    bracket: bool,
    /// The layer copies into it in a list ([`Named`]'s): a write that is
    /// not the title's.
    own: bool,
}

impl TexUse {
    const NONE: TexUse = TexUse { write: false, bracket: false, own: false };
}

/// What a submission's lists and the layer's work in them touch, as far as
/// the layer tracks it: the textures they name and those the layer takes
/// to a copy layout, the ranges of host copies they bring up to date
/// and those their shaders and card copies write, what the layer's copies
/// on the card read, the copies of memory the GPU owns they name, the
/// copies their compare in the card's memory reads, the copies their fills
/// on the card read. What shaders read through views they pick from a heap
/// by a computed index is not in it.
#[derive(Default)]
struct Touch {
    textures: FastMap<usize, TexUse>,
    /// By host copy (its pointer): title address ranges, sorted and joined.
    reads: FastMap<usize, Vec<(usize, usize)>>,
    writes: FastMap<usize, Vec<(usize, usize)>>,
    /// What the layer's copies on the card read ([`HostList::card_constants`],
    /// the card copies of [`refresh_late`]).
    steps: FastMap<usize, Vec<(usize, usize)>>,
    /// Copies of memory the GPU owns and buffer objects the lists name
    /// (read or written: not told apart).
    held: FastSet<usize>,
    /// The host copies the compare in the card's memory reads.
    card: FastSet<usize>,
    /// The host copies the fills of [`fill_late`] read in the preludes.
    fills: FastSet<usize>,
    /// Its lists read host ray-tracing structures, or write structures or
    /// their position copies ([`HostList::note_rt_read`]; both false with
    /// `LARP_RT_QUEUE_ORDER=0`).
    rt_read: bool,
    rt_write: bool,
    /// The value of its host queue's fence signalled last before its
    /// lists: its marks (the signals behind its groups,
    /// [`Host::send_groups`]) and its fence are above it, and no other
    /// signal of that queue lies between them ([`bracketed`]).
    from: u64,
    /// It is not where the title's waits have it on its queue
    /// ([`out_of_place`]): the title's fences order nothing between it and
    /// the other queue's work.
    loose: bool,
    /// With [`shared_log`]: how the lists use each texture they name.
    /// (Weak: the log changes nothing about how long a texture lives.)
    log: Option<Box<FastMap<usize, (std::sync::Weak<crate::resource::HostTexture>, SharedUse)>>>,
}

impl Touch {
    /// Of the lists `runs` of a submission, with its compare `card` and
    /// what its own work did, `noted`; `from`, its host queue's fence value
    /// signalled last before its lists.
    fn of(runs: &[&HostList], card: Option<&CardPlan>, noted: &PreludeNotes, from: u64) -> Touch {
        use std::sync::Arc;
        let mut t = Touch { from, loose: out_of_place(), ..Touch::default() };
        let add = |to: &mut FastMap<usize, Vec<(usize, usize)>>, shadow: usize, from: usize, end: usize| {
            to.entry(shadow).or_default().push((from, end));
        };
        let rt_order = rt_queue_order();
        let keep_held = touch_held();
        for list in runs {
            if rt_order {
                t.rt_read |= list.rt_read.load(Ordering::Relaxed);
                t.rt_write |= list.rt_write.load(Ordering::Relaxed);
            }
            for (&key, n) in list.named.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                let used = t.textures.entry(key).or_insert(TexUse::NONE);
                used.write |= n.write;
                used.own |= n.own;
            }
            if shared_log() {
                let log = t.log.get_or_insert_default();
                let uses = list.shared_uses.lock().unwrap_or_else(|e| e.into_inner());
                for (&key, n) in list.named.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                    let (_, all) = log.entry(key).or_insert_with(|| (Arc::downgrade(&n._copy), SharedUse::default()));
                    all.layer_copy |= n.alias_copy.copied();
                    if let Some(used) = uses.get(&key) {
                        all.add(used);
                    }
                }
            }
            {
                let deferred = list.deferred_expanded();
                for step in &deferred.copies {
                    match step {
                        Step::Refresh(shadow, address, len, _) | Step::Exact(shadow, address, len, _) => {
                            add(&mut t.reads, Arc::as_ptr(shadow) as usize, *address, *address + *len)
                        }
                        Step::GpuWrite(shadow, address, len) => {
                            add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len)
                        }
                        _ => {}
                    }
                }
                if keep_held {
                    for &key in deferred.copies_held.keys() {
                        t.held.insert(key);
                    }
                }
            }
            for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len);
            }
            for (shadow, address, len, from) in list.card_closed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len);
                add(&mut t.steps, Arc::as_ptr(from) as usize, *address, *address + *len);
            }
            for &(shadow, from, end) in list.card_reads.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.steps, shadow, from, end);
            }
        }
        // The layer's own: a texture taken to a copy layout and back.
        for &key in &noted.moves {
            t.textures.entry(key).or_insert(TexUse::NONE).bracket = true;
        }
        t.fills.extend(noted.read.iter().copied());
        if let Some(plan) = card {
            t.card.extend(plan.ranges.iter().map(|r| Arc::as_ptr(&r.shadow) as usize));
        }
        for ranges in t.reads.values_mut().chain(t.writes.values_mut()).chain(t.steps.values_mut()) {
            *ranges = crate::shadow::joined(std::mem::take(ranges));
        }
        t
    }

    /// Whether the submission names host copy `shadow` at all.
    fn names(&self, shadow: usize) -> bool {
        self.held.contains(&shadow)
            || self.reads.contains_key(&shadow)
            || self.writes.contains_key(&shadow)
            || self.steps.contains_key(&shadow)
            || self.card.contains(&shadow)
            || self.fills.contains(&shadow)
    }
}

/// The present count up to which submissions are not trusted to stand where
/// the title's waits have them ([`wait_forced`]).
static OUT_OF_PLACE_UNTIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A wait of the title's between its queues was passed at a present without
/// being met: the runs behind it, and those handed in later, may go to the
/// card before the work the title has them follow. For the next presents what
/// two queues share is not left to the title's fences
/// ([`trust_title_textures`]); nothing recorded now is still out then.
pub(crate) fn wait_forced() {
    const PRESENTS: u64 = 6;
    static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = crate::longframe::presents();
    let before = OUT_OF_PLACE_UNTIL.fetch_max(now + PRESENTS, Ordering::Relaxed);
    if before <= now && trust_title_textures() {
        let times = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
        if times <= 8 || times.is_power_of_two() {
            tracing::info!(times, present = now, "host queues: a wait of the title's was passed unmet; for some frames shared textures are ordered by the layer");
        }
    }
}

fn out_of_place() -> bool {
    crate::longframe::presents() < OUT_OF_PLACE_UNTIL.load(Ordering::Relaxed)
}

/// What a submission and a flight of the other host queue the card may
/// still run share ([`meet`]).
#[derive(Default)]
struct Shared {
    /// The submission's work goes behind the flight.
    order: bool,
    /// A texture one of the two writes was left to the title's fences
    /// ([`trust_title_textures`]): they order it only if a wait of the
    /// title's puts the submission behind a part of the flight
    /// ([`Shared::ordered`]).
    left: bool,
    /// Of that, a texture one of the two writes by a title command, and a
    /// range of a host copy one writes and the other touches: the pairs the
    /// title's own fences are to order between its queues.
    textures: bool,
    ranges: bool,
    /// Both name a copy of memory the GPU owns or a buffer object (reads
    /// and writes not told apart).
    held: bool,
}

impl Shared {
    /// Whether the submission's work goes behind the flight, `inside` saying
    /// whether a wait of the title's was met at a mark inside it. A texture
    /// left to the title's fences with no such wait is ordered by nothing of
    /// the title's, so the layer orders it: while driving, the next frame's
    /// depth and normals were drawn with no wait for the particles' collision
    /// pass that still read the last ones (12-23, second PC, tt30-drive: 305
    /// and 472 times in some 24 s and 35 s).
    fn ordered(&self, inside: bool) -> bool {
        self.order || (self.left && !inside)
    }
}

/// Whether submission `a` must go behind flight `b` of the other host
/// queue, by what both touch as the layer tracks it (the rule is the same
/// either way round):
/// - a texture both name, one of the two writing it, or taking it to a
///   copy layout and back for a copy back (a layout change of the layer's
///   own on one queue may not meet a use on the other). A layout change a
///   barrier of the title's states is no reason: it stands on the host
///   where it stands on the console, and the title orders it against its
///   other queue's uses by its fences as it does there;
/// - a range of a host copy one writes and the other reads or writes;
/// - a host copy one writes that the other's layer copies on the card,
///   compare in the card's memory or fills on the card read;
/// - a fill of one over a copy the other's compare reads;
/// - two compares in the card's memory, whatever copies they read: the
///   fetch behind a compare takes its tickets on the card in the order the
///   lists run, and the landings count on that being the line's order
///   ([`inflight_tickets_landed`]).
///
/// Copies of memory the GPU owns and buffer objects both name are not a
/// reason: in a list the layer neither copies into them nor moves them
/// (its sends to them go ahead of a submission's lists, ordered by
/// [`Host::graphics_send`] and the compute queue's wait for the sends), so
/// what both do there is the title's commands, ordered by its fences as on
/// the console. They are counted.
fn meet(a: &Touch, b: &Touch) -> Shared {
    let mut s = Shared::default();
    let trust = trust_title_textures() && !a.loose && !b.loose;
    for (k, u) in &a.textures {
        let Some(v) = b.textures.get(k) else { continue };
        if u.write || v.write {
            // (`LARP_TRUST_TITLE_TEXTURES=1`: left to the title's fences,
            // as on the console, unless the layer takes it to a copy
            // layout and back for a copy back, or copies into it, or one
            // of the two is not where the title's fences have it.)
            if !trust || u.bracket || v.bracket || u.own || v.own {
                s.order = true;
            } else {
                s.left = true;
            }
            s.textures = true;
        } else if u.bracket || v.bracket {
            s.order = true;
        }
    }
    for (x, y) in [(a, b), (b, a)] {
        for (k, w) in &x.writes {
            if y.reads.get(k).is_some_and(|r| ranges_meet(r, w)) || y.writes.get(k).is_some_and(|r| ranges_meet(r, w)) {
                s.order = true;
                s.ranges = true;
            }
            if y.steps.get(k).is_some_and(|r| ranges_meet(r, w)) || y.card.contains(k) || y.fills.contains(k) {
                s.order = true;
            }
        }
        if x.fills.iter().any(|k| y.card.contains(k)) {
            s.order = true;
        }
    }
    if !a.card.is_empty() && !b.card.is_empty() {
        s.order = true;
    }
    // Ray-tracing structures (and their position copies) one writes and the
    // other reads or writes: the layer's builds, copies and traces are not
    // in the ranges above, and a trace on one queue over a structure the
    // other is still building removes the device (larp #5507). Other work of
    // the two still overlaps.
    if (a.rt_write && (b.rt_read || b.rt_write)) || (b.rt_write && a.rt_read) {
        if !s.order {
            rt_ordered();
        }
        s.order = true;
    }
    s.held = a.held.iter().any(|k| b.names(*k)) || b.held.iter().any(|k| a.names(*k));
    s
}

/// Whether [`Touch::of`] fills `held` (the copies of memory the GPU owns and buffer objects the
/// lists name). Only counts read it ([`meet`]'s `held`, the `why` of [`Host::order`] and the
/// untold sends: `crate::queues`, all of them diagnostics), never an order, so a build without
/// `diagnostics` leaves it empty with `LARP_SUBMIT_NO_HELD=1` (off by default; study word
/// `noheld`). It was the submit thread's largest item of the layer's own (street at 1280x720,
/// one third: about 1.4 of 6.3 CPU-ms a frame, the walk of every list's `copies_held`, some
/// 6,000 copies a frame, and the inserts).
pub(crate) fn touch_held() -> bool {
    if cfg!(feature = "diagnostics") {
        return true;
    }
    static OFF: OnceLock<bool> = OnceLock::new();
    let off = *OFF.get_or_init(|| {
        let off = std::env::var("LARP_SUBMIT_NO_HELD").is_ok_and(|v| v.trim() == "1");
        if off {
            tracing::info!("submissions: the copies their lists hold are not gathered for the order between the host queues (only counts read them; LARP_SUBMIT_NO_HELD=1)");
        }
        off
    });
    !(off || crate::perfprobe::word("noheld"))
}

/// `LARP_TRUST_TITLE_TEXTURES=1` (off by default): a texture a submission
/// and a flight of the other host queue both name, one of the two writing
/// it by a title command, is no reason for a wait between the queues
/// ([`meet`]) if a wait of the title's puts the submission behind a part of
/// that flight ([`Shared::ordered`]); the title's own fences order it, as on
/// the console. The layer's copy layouts for copies back still order (a layout change of
/// the layer's own on one queue may not meet a use on the other), and so
/// do ranges of host copies, the layer's card work and ray-tracing
/// structures. Diagnostics 12-21 (owner PC, street): of 9.3 graphics
/// waits for compute flights a frame 2.7 were for such textures, and of
/// the compute queue's 8.0 waits for graphics flights 5.6 (the title's
/// own value waits 1.9): the compute queue starts the title's async work
/// late and the graphics queue then waits for it (0.7 ms a frame idle).
fn trust_title_textures() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // (Study word `trust`.)
    crate::perfprobe::word("trust") || *ON.get_or_init(|| {
        let on = std::env::var("LARP_TRUST_TITLE_TEXTURES").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "host queues: textures both queues name, one writing by a title command, are left to the title's \
                 fences (LARP_TRUST_TITLE_TEXTURES=1)"
            );
        }
        on
    })
}

/// `LARP_TRUST_TITLE_UPLOADS=1` (off by default): bytes the title wrote into
/// its textures go up on the graphics queue without a wait for the compute
/// flights in the air that do not name those textures. Such a flight may
/// read one through a view picked from a heap, which is not tracked, but
/// then the title wrote over memory its own card work was still reading: on
/// the console that work reads the bytes as they are written, with no wait.
/// (Copies of the layer's own between textures still wait.)
fn trust_title_uploads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // (Study word `trustup`.)
    crate::perfprobe::word("trustup") || *ON.get_or_init(|| {
        let on = std::env::var("LARP_TRUST_TITLE_UPLOADS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "host queues: the title's texture bytes go up without a wait for compute work that does not name the \
                 textures (LARP_TRUST_TITLE_UPLOADS=1)"
            );
        }
        on
    })
}

/// `LARP_SHARED_LOG=1` (off by default): the log names each texture that
/// submissions of the two host queues share with no wait of the title's
/// between the whole of them, one of the two writing it (the pairs
/// [`trust_title_textures`] leaves to the title; [`shared_pairs`]). It
/// changes no order. Read once: off, it costs its callers one load.
fn shared_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_SHARED_LOG").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("host queues: textures both queues touch, one writing, are logged (LARP_SHARED_LOG=1)");
        }
        on
    })
}

/// How a list, or the lists of a submission, use a texture ([`shared_log`]).
#[derive(Clone, Default)]
struct SharedUse {
    /// The states its uses need, together. With none of [`WRITE_STATES`] in
    /// them, a side said to write has no command that writes: only a
    /// barrier of the title's into a layout it writes in.
    states: u32,
    /// Its title memory (0: not known, no command of the lists uses it).
    at: usize,
    /// The layer copied another texture into it, a view placed in another
    /// format (`crate::texture::alias`; told apart with `LARP_ALIAS_WRITES=1`):
    /// a write where the title only reads, which no fence of the title's
    /// orders.
    layer_copy: bool,
    /// The first few programs bound at those uses.
    programs: Vec<String>,
}

impl SharedUse {
    fn add(&mut self, other: &SharedUse) {
        const PROGRAMS: usize = 4;
        self.states |= other.states;
        self.layer_copy |= other.layer_copy;
        if other.at != 0 {
            self.at = other.at;
        }
        for p in &other.programs {
            if self.programs.len() < PROGRAMS && !self.programs.contains(p) {
                self.programs.push(p.clone());
            }
        }
    }
}

/// [`shared_log`]: the textures submission `t` to host queue `queue` shares
/// with `flight` of the other queue, one of the two writing. Each is said
/// once for each way round (which queues write it), at most [`LINES`] in a
/// run, and those said again with their count at each power of two. `inside`:
/// a wait of the title's was met at a mark inside the flight, so that the
/// title does order `t` behind a part of it (the pair is then most likely
/// one of whole submissions only; without it nothing of the title's orders
/// the two). `behind`: the queue was told to wait for the flight already, so
/// the pair asks for no wait of its own.
fn shared_pairs(queue: usize, t: &Touch, flight: &Touch, inside: bool, behind: bool) {
    use crate::queues::{COMPUTE, GRAPHICS};
    const LINES: usize = 200;
    struct Pair {
        /// Keeps the address, the key, from another texture's use.
        _texture: std::sync::Weak<crate::resource::HostTexture>,
        /// The texture in words; `None` past [`LINES`].
        said: Option<String>,
        met: u64,
        inside: u64,
        compute_first: u64,
        /// Said to have met with no wait of the title's inside.
        bare: bool,
    }
    static PAIRS: Mutex<std::collections::BTreeMap<(usize, [bool; 2]), Pair>> = Mutex::new(std::collections::BTreeMap::new());
    let logged = |of: &Touch, key: usize| of.log.as_ref().and_then(|l| l.get(&key).cloned());
    for (&key, &u) in &t.textures {
        let Some(&v) = flight.textures.get(&key) else { continue };
        if !u.write && !v.write {
            continue;
        }
        let (ours, theirs) = (logged(t, key), logged(flight, key));
        let Some(texture) = ours.as_ref().or(theirs.as_ref()).map(|(w, _)| w.clone()) else { continue };
        // By host queue, whichever was sent first.
        let mut sides = [(u, ours), (v, theirs)];
        if queue == COMPUTE {
            sides.swap(GRAPHICS, COMPUTE);
        }
        let writes = [sides[GRAPHICS].0.write, sides[COMPUTE].0.write];
        let mut pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        let lines = pairs.values().filter(|p| p.said.is_some()).count();
        let mut new = false;
        let pair = pairs.entry((key, writes)).or_insert_with(|| {
            new = true;
            let said = (lines < LINES).then(|| shared_name(&texture));
            Pair { _texture: texture.clone(), said, met: 0, inside: 0, compute_first: 0, bare: false }
        });
        pair.met += 1;
        pair.inside += u64::from(inside);
        pair.compute_first += u64::from(queue == GRAPHICS);
        // (The pairs nothing of the title's orders are what this log is for:
        // past the last line as well, the first time each.)
        if !inside && !pair.bare {
            pair.bare = true;
            tracing::info!(
                met = pair.met,
                present = crate::longframe::presents(),
                waited = behind,
                "shared texture with no title wait inside: {}; graphics writes: {}, compute writes: {}; the {} queue's \
                 work was sent first",
                pair.said.clone().unwrap_or_else(|| shared_name(&texture)),
                writes[GRAPHICS],
                writes[COMPUTE],
                crate::queues::name(crate::queues::other(queue)),
            );
        }
        let Some(said) = &pair.said else { continue };
        if new {
            let side = |(used, logged): &(TexUse, Option<(std::sync::Weak<crate::resource::HostTexture>, SharedUse)>)| {
                let how = logged.as_ref().map(|(_, how)| how.clone()).unwrap_or_default();
                format!(
                    "{}{}{}, states {:#x}, title memory {:#x}, programs {:?}",
                    if used.write { "writes" } else { "reads" },
                    if used.bracket { ", taken to a copy layout by the layer" } else { "" },
                    if how.layer_copy { ", copied into by the layer" } else { "" },
                    how.states,
                    how.at,
                    how.programs
                )
            };
            tracing::info!(
                "shared texture {} of at most {LINES}: {said}; graphics {}; compute {}; the {} queue's work was sent \
                 first; a title wait met inside it: {inside}; waited for already: {behind}",
                lines + 1,
                side(&sides[GRAPHICS]),
                side(&sides[COMPUTE]),
                crate::queues::name(crate::queues::other(queue)),
            );
        } else if pair.met.is_power_of_two() {
            tracing::info!(
                "shared texture met {} times: {said}; graphics writes: {}, compute writes: {}; {} with a title wait \
                 met inside the work sent first, {} with the compute queue's work sent first",
                pair.met,
                writes[GRAPHICS],
                writes[COMPUTE],
                pair.inside,
                pair.compute_first
            );
        }
    }
}

/// A host texture in words for [`shared_pairs`]: size, format, mips, flags
/// and the name the layer gave it ([`name`]: the title's object and the
/// title's name for it).
fn shared_name(texture: &std::sync::Weak<crate::resource::HostTexture>) -> String {
    let Some(texture) = texture.upgrade() else { return "gone".to_owned() };
    // SAFETY: a plain query on a live resource.
    let d = unsafe { texture.texture.GetDesc() };
    let mut wide = [0u16; 256];
    let mut bytes = std::mem::size_of_val(&wide) as u32;
    // SAFETY: the buffer is ours and `bytes` long.
    let named = unsafe {
        texture.texture.GetPrivateData(
            &windows::Win32::Graphics::Direct3D::WKPDID_D3DDebugObjectNameW,
            &mut bytes,
            Some(wide.as_mut_ptr().cast()),
        )
    };
    let name = if named.is_ok() { String::from_utf16_lossy(&wide[..bytes as usize / 2]) } else { String::new() };
    format!(
        "{}x{} depth or slices {} f{} mips {} flags {:#x} ({})",
        d.Width,
        d.Height,
        d.DepthOrArraySize,
        d.Format.0,
        d.MipLevels,
        d.Flags.0,
        name.trim_end_matches('\0')
    )
}

/// `LARP_RT_QUEUE_ORDER` (on; `=0` off): a submission goes behind a flight
/// of the other host queue the title's waits leave unordered when one
/// writes ray-tracing structures or their position copies and the other
/// reads or writes them ([`meet`]).
fn rt_queue_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_RT_QUEUE_ORDER").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "host queues: a submission waits for a flight of the other queue when one writes ray-tracing structures \
             and the other traces or writes them, where the title's waits leave the two unordered \
             (LARP_RT_QUEUE_ORDER=0: no such wait)"
        );
        on
    })
}

/// Waits between the host queues asked only by ray-tracing structures
/// ([`meet`]): counted, the first said.
static RT_ORDERED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn rt_ordered() {
    if RT_ORDERED.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::info!(
            "host queues: a submission waits for a flight of the other queue only for ray-tracing structures one \
             writes and the other uses (the first; counted)"
        );
    }
}

#[cfg(test)]
mod rt_queue_order_tests {
    use super::{Shared, Touch, meet};

    /// A texture left to the title's fences is ordered by the layer where no wait of the title's
    /// was met inside the flight; what the layer orders by itself is ordered either way.
    #[test]
    fn textures_left_to_the_title_need_a_wait_of_its_own() {
        let left = Shared { left: true, ..Shared::default() };
        assert!(!left.ordered(true));
        assert!(left.ordered(false));
        let ours = Shared { order: true, ..Shared::default() };
        assert!(ours.ordered(true) && ours.ordered(false));
        assert!(!Shared::default().ordered(false));
    }

    /// larp #5507: structure writes on one host queue are ordered against traces and writes on
    /// the other; traces on both, and work without ray tracing, still overlap.
    #[test]
    fn meet_orders_rt_writes_against_rt_use_only() {
        let none = Touch::default();
        let read = Touch { rt_read: true, ..Touch::default() };
        let write = Touch { rt_write: true, ..Touch::default() };
        let both = Touch { rt_read: true, rt_write: true, ..Touch::default() };
        assert!(meet(&write, &read).order);
        assert!(meet(&read, &write).order);
        assert!(meet(&write, &write).order);
        assert!(meet(&both, &read).order);
        assert!(meet(&read, &both).order);
        assert!(!meet(&read, &read).order);
        assert!(!meet(&write, &none).order);
        assert!(!meet(&none, &write).order);
        assert!(!meet(&read, &none).order);
        assert!(!meet(&none, &none).order);
    }
}

/// The textures of submission `t` that the layer takes to a copy layout
/// and back for a copy back and that its lists do not write, which a
/// flight of the other host queue may read through a view picked from a
/// heap (which no [`Touch`] holds): each asks the wait for every flight of
/// the other queue. A texture the submission writes by the title's
/// commands is not asked about: the title orders its writes against every
/// read on its other queues by its fences. Nor is a layout change a
/// barrier of the title's states ([`meet`]). `newest` is the newest flight
/// of the other queue the submission is not behind yet: one that names the
/// texture is behind every flight before it on its queue, and [`meet`]
/// puts the submission behind it.
fn untold(t: &Touch, newest: &Touch) -> u32 {
    t.textures.iter().filter(|(k, u)| u.bracket && !u.write && !newest.textures.contains_key(*k)).count() as u32
}

/// The other way round from [`untold`]: the textures flight `f` of the
/// other host queue takes to a copy layout and back for a copy back that
/// submission `t`, sent after it, does not name, which `t`'s lists may
/// reach through a view picked from a heap: each asks the wait for all of
/// `f`. The copy back follows `f`'s last list, behind every mark of `f`'s
/// (the signals behind its groups, [`Host::send_groups`]), so a value wait
/// of the title's met at a mark of `f`'s puts `t` behind `f`'s lists up to
/// it and not behind the copy back. A texture `f` writes by the title's
/// commands is asked about only where the title's waits put `t` behind a
/// mark of `f`'s (`floor`, the fence value of `f`'s queue they put it
/// behind, [`Host::title_ordered`], above `f`'s `from`): the title orders a
/// use of it on its other queues behind the write by its fences, and a use
/// behind none of `f` would meet the write on the console. One `f` does
/// not write (a first copy into a buffer just asked for) is asked about
/// whatever the title's waits. A texture `t` names is [`meet`]'s.
fn bracketed(t: &Touch, f: &Touch, floor: u64) -> u32 {
    let into = floor > f.from;
    f.textures.iter().filter(|(k, u)| u.bracket && (into || !u.write) && !t.textures.contains_key(*k)).count() as u32
}

/// [`Host::graphics_lists`] and [`Host::compute_lists`]: submission `t` to
/// host queue `queue` against `flights` of the other queue, those above
/// the title's order (oldest first; `waited`: the other queue's fence value
/// `queue` was told to wait for so far; `floor`: the one the title's waits
/// put `t` behind, [`Host::title_ordered`]). The newest flight it shares
/// something with ([`meet`]; 0: none), and where [`untold`] found textures
/// the newest flight does not name or [`bracketed`] textures of a flight
/// `queue` is not behind yet, the newest such flight with what each found.
/// The pairs the title's waits leave unordered are counted.
fn across(
    queue: usize,
    t: &Touch,
    flights: &[(u64, Option<&Touch>)],
    waited: u64,
    floor: u64,
) -> (u64, Option<(u64, [u32; 2])>) {
    let mut shared = 0;
    let mut pairs = [0u64; 3];
    let (mut latest, mut found) = (0, [0u32; 2]);
    for &(fence, other) in flights {
        let Some(other) = other else {
            shared = fence;
            continue;
        };
        let s = meet(t, other);
        if s.ordered(floor > other.from) {
            shared = fence;
        }
        if s.textures && shared_log() {
            shared_pairs(queue, t, other, floor > other.from, fence <= waited);
        }
        for (n, on) in pairs.iter_mut().zip([s.textures, s.ranges, s.held]) {
            *n += u64::from(on);
        }
        if fence > waited {
            let n = bracketed(t, other, floor);
            if n > 0 {
                latest = fence;
                found[1] += n;
            }
        }
    }
    crate::queues::unordered(queue, pairs);
    if let Some(&(fence, Some(newest))) = flights.last()
        && fence > waited
    {
        let n = untold(t, newest);
        if n > 0 {
            latest = fence;
            found[0] = n;
        }
    }
    (shared, (latest > 0).then_some((latest, found)))
}

/// Whether `ranges` (sorted and joined, of one host copy) meet any of
/// `other`'s.
fn ranges_meet(ranges: &[(usize, usize)], other: &[(usize, usize)]) -> bool {
    other.iter().any(|&(from, to)| touches(ranges, from, to))
}

/// One thing in the line of what waits for the card, in order. (A few
/// dozen in the line at most: the flights' size is not worth a box.)
#[allow(clippy::large_enum_variant)]
enum Late {
    Run(Flight),
    /// A bottom-of-pipe write of the flight before it: address, what,
    /// bytes, and the value of the flight's host queue fence from which the
    /// card has run everything before the write ([`Sent`]'s `writes`).
    Write(usize, crate::queue::Written, usize, u64),
    /// A fence signalled behind the flights before it (a reference of
    /// the layer's own: the title may release it meanwhile).
    Signal(crate::fence::FenceRef, u64),
}

struct Line {
    line: Vec<Late>,
    /// The title memory the flights' shaders and read-backs may write
    /// (address, end), in order and joined.
    written: Vec<(usize, usize)>,
    /// `written` by owner (`Shadow` pointer, or `0` for read-backs), joined
    /// per owner so an aliased `Shadow` refresh sees writes of other copies.
    by_copy: Vec<(usize, usize, usize)>,
    /// Host lists in the flights.
    lists: usize,
    /// A settle has taken the line and is not done: a signal still goes
    /// behind it.
    settling: bool,
    /// Something was settled away from a queue's own calls: the helper
    /// thread looks at what queues hold.
    poke: bool,
    /// Host lists of landed flights, with when they landed: reset and given
    /// back by the lander ([`lander`]), on no thread a settle or the frame
    /// waits for. Only the relay adds to it, once the card has run them.
    landed: Vec<(std::time::Instant, Vec<crate::list::Detached>, Vec<usize>)>,
    /// With [`late`]: the bottom-of-pipe writes of the flights being
    /// landed (taken out of `line`, not done yet), for [`late_met`].
    in_hand: Vec<(usize, crate::queue::Written, usize)>,
}

// Bottom-of-pipe writes still in flight or being landed (labels, fence
// values: `Late::Write`) do not hold back a submission whose CPU-side
// reads touch them: 18-34 such writes are in the air each frame, and if
// one sits inside a range refreshed every submission (the frame heap,
// say) nearly every submission would wait; where they lie has not been
// looked at in a run.

// SAFETY: D3D12 objects (free-threaded) and host lists nothing records
// into; touched under the lock.
unsafe impl Send for Line {}

static LINE: Mutex<Line> = Mutex::new(Line {
    line: Vec::new(),
    written: Vec::new(),
    by_copy: Vec::new(),
    lists: 0,
    settling: false,
    poke: false,
    landed: Vec::new(),
    in_hand: Vec::new(),
});
/// Told when a flight joins [`LINE`] or it is poked.
static LINE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

fn line() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why flights were settled ([`LATE_STATS`]' places from 2 on).
const WHY_SYNC: usize = 2;
const WHY_VALUE: usize = 4;
const WHY_STALE: usize = 5;
const WHY_READ: usize = 6;
const WHY_RUN: usize = 7;
const WHY_MOST: usize = 8;
const WHY_FENCE: usize = 10;

/// Since the last frame-rate line: submissions sent without a wait;
/// settles; settles by reason ([`WHY_SYNC`]..; 3, 9 and 11 unused);
/// microseconds settles waited for the card; value waits met by a flight's
/// bottom-of-pipe write; fence signals set behind flights.
/// Then: the settles for title memory read, by what read it (a buffer
/// copy, a fill of upload memory, another host copy).
static LATE_STATS: [std::sync::atomic::AtomicU64; 18] = [const { std::sync::atomic::AtomicU64::new(0) }; 18];

/// Since the last frame-rate line: the microseconds settles waited for the
/// card, by why they settled (the `WHY_` places).
static LATE_WAITED: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// Diagnostics, since the last frame-rate line: the settles for title
/// memory read with the relay: settles, flights in the air
/// when each began, flights still in the air when each ended, microseconds
/// waited, microseconds of the relay's waits for fetches of card copies'
/// pieces that ended meanwhile, settles that left nothing in the air (the
/// card had nothing of ours queued when the submission went on preparing).
/// Then the settles made for the sweep ([`SWEEP_SETTLE_MS`]) and their
/// microseconds. Then, of the settling submissions' steps, those before
/// the first that the flights block (which could be done while waiting),
/// and all of them.
#[cfg(feature = "diagnostics")]
static READ_SETTLES: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

/// Diagnostics, since the last frame-rate line: the first step of a
/// settling submission that the flights block, by kind: a fill of upload
/// memory whose bytes only one host copy's shaders may write (so a copy on
/// the card, behind the flights, would read them as the fill does after
/// the settle), another fill, a title buffer copy, a read of ours, a
/// refresh of a copy over bytes another copy's shaders write, a step of
/// ours that may write title memory; then the bytes that step reads, and
/// the bytes of the declared shader writes it meets.
#[cfg(feature = "diagnostics")]
static READ_FIRST: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// Diagnostics: [`READ_FIRST`] for `step`, the first that the flights
/// block.
#[cfg(feature = "diagnostics")]
fn read_first(step: &Step, written: &[(usize, usize)], by_copy: &[(usize, usize, usize)]) {
    let (kind, from, len) = match step {
        &Step::Fill(_, src, len, _) => {
            let only = crate::shadow::find(src as u64, len as u64).is_some_and(|c| {
                let owner = std::sync::Arc::as_ptr(&c) as usize;
                by_copy.iter().filter(|&&(_, a, b)| a < src + len && src < b).all(|&(o, _, _)| o == owner)
            });
            (if only { 0 } else { 1 }, src, len)
        }
        &Step::Copy(_, src, len, _) => (2, src, len),
        &Step::HostRead(src, len, _) => (3, src, len),
        &Step::Refresh(_, at, len, _) => (4, at, len),
        &Step::Exact(_, at, len, _) => (4, at, len),
        _ => (5, 0, 0),
    };
    READ_FIRST[kind].fetch_add(1, Ordering::Relaxed);
    READ_FIRST[6].fetch_add(len as u64, Ordering::Relaxed);
    let met: usize = written.iter().filter(|r| r.0 < from + len && from < r.1).map(|r| r.1 - r.0).sum();
    READ_FIRST[7].fetch_add(met as u64, Ordering::Relaxed);
}

/// Diagnostics: a settle for title memory read under way ([`READ_SETTLES`]).
#[cfg(feature = "diagnostics")]
struct ReadSettle {
    started: std::time::Instant,
    fetching: u64,
}

#[cfg(feature = "diagnostics")]
impl ReadSettle {
    fn flying() -> u64 {
        line().line.iter().filter(|l| matches!(l, Late::Run(_))).count() as u64
    }

    fn begin(runs: &[&HostList]) -> Self {
        READ_SETTLES[1].fetch_add(Self::flying(), Ordering::Relaxed);
        let (written, by_copy) = {
            let line = line();
            (line.written.clone(), line.by_copy.clone())
        };
        let (mut before, mut total) = (None, 0u64);
        for list in runs {
            for step in &list.deferred_expanded().copies {
                if before.is_none() && blocked_by_steps(&written, &by_copy, std::iter::once(step)).is_some() {
                    before = Some(total);
                    read_first(step, &written, &by_copy);
                }
                total += 1;
            }
        }
        READ_SETTLES[8].fetch_add(before.unwrap_or(total), Ordering::Relaxed);
        READ_SETTLES[9].fetch_add(total, Ordering::Relaxed);
        ReadSettle {
            started: std::time::Instant::now(),
            fetching: RELAY_STATS[3].load(Ordering::Relaxed),
        }
    }

    fn end(self) {
        let left = Self::flying();
        READ_SETTLES[0].fetch_add(1, Ordering::Relaxed);
        READ_SETTLES[2].fetch_add(left, Ordering::Relaxed);
        READ_SETTLES[3].fetch_add(self.started.elapsed().as_micros() as u64, Ordering::Relaxed);
        READ_SETTLES[4].fetch_add(RELAY_STATS[3].load(Ordering::Relaxed).saturating_sub(self.fetching), Ordering::Relaxed);
        READ_SETTLES[5].fetch_add(u64::from(left == 0), Ordering::Relaxed);
    }
}

/// With the present sent ahead ([`late`]): at least this many
/// milliseconds between the settles made so that the sweep finds nothing
/// in the air. Each settles every flight, with the card's work and the
/// copy-back still to wait for: one run (3.6 frames a second) made 0.2 a
/// frame, 15 ms a frame of waiting. A longer time keeps idle host objects
/// (copies of windows) that long before they are let go.
const SWEEP_SETTLE_MS: u64 = 5000;

/// What the flights in the air may write ([`Line`]'s `written` and
/// `by_copy`) as they were last changed, written under the line's lock
/// ([`in_air_changed`]): the recording threads ask at every constant view,
/// and do not wait for the line or for each other.
static IN_AIR: std::sync::LazyLock<std::sync::RwLock<std::sync::Arc<InAir>>> = std::sync::LazyLock::new(Default::default);

/// What [`IN_AIR`] holds: the line's `written` and `by_copy`.
#[derive(Clone, Default)]
struct InAir {
    written: Vec<(usize, usize)>,
    by_copy: Vec<(usize, usize, usize)>,
}

/// The changes of [`IN_AIR`], for the threads' own holds of it (`LARP_LOCK_SNAPSHOT=1`).
static IN_AIR_CHANGES: crate::smallcpu::Changes = crate::smallcpu::Changes::new();

thread_local! {
    static OWN_IN_AIR: std::cell::RefCell<crate::smallcpu::Snapshot<Option<std::sync::Arc<InAir>>>> =
        const { std::cell::RefCell::new(crate::smallcpu::Snapshot::new(None)) };
}

/// The line's `written` and `by_copy` are these now.
fn in_air_changed(written: &[(usize, usize)], by_copy: &[(usize, usize, usize)]) {
    let mut held = IN_AIR.write().unwrap_or_else(|e| e.into_inner());
    // (In place, unless a thread holds the lists before: then they are its own from here on.)
    if std::sync::Arc::get_mut(&mut held).is_none() {
        *held = std::sync::Arc::default();
    }
    let now = std::sync::Arc::get_mut(&mut held).expect("no other holds it");
    now.written.clear();
    now.written.extend_from_slice(written);
    now.by_copy.clear();
    now.by_copy.extend_from_slice(by_copy);
    IN_AIR_CHANGES.changed();
}

/// `f` of what flights in the air may write: read under [`IN_AIR`]'s lock, or with
/// `LARP_LOCK_SNAPSHOT=1` from the lists the thread holds while nothing changed.
fn in_air<R>(f: impl FnOnce(&InAir) -> R) -> R {
    if !crate::smallcpu::lock_snapshot() {
        return f(&IN_AIR.read().unwrap_or_else(|e| e.into_inner()));
    }
    OWN_IN_AIR.with_borrow_mut(|own| {
        let own = own.get(
            &IN_AIR_CHANGES,
            || IN_AIR.read().unwrap_or_else(|e| e.into_inner()),
            |now, own| *own = Some(std::sync::Arc::clone(now)),
        );
        f(own.as_ref().expect("taken at the first look"))
    })
}

/// Whether title memory `[from, to)` lies in what flights in the air may
/// write (with [`late`]).
pub(crate) fn flights_write(from: usize, to: usize) -> bool {
    in_air(|now| touches(&now.written, from, to))
}

/// Whether what flights in the air may write of title memory `[from, to)`
/// is all written through the host copy `copy` (its shaders write that
/// copy's buffer; a texture read-back, or another copy over the same bytes,
/// lands in title memory only, so `copy`'s card side would not hold it).
pub(crate) fn flights_write_only(copy: &crate::shadow::Shadow, from: usize, to: usize) -> bool {
    let owner = copy as *const crate::shadow::Shadow as usize;
    in_air(|now| {
        now.by_copy
            .iter()
            .filter(|&&(_, a, b)| a < to && from < b)
            .all(|&(o, _, _)| o == owner)
    })
}

/// Whether a fill of upload memory (`Step::Fill`: a table's or a root
/// constant buffer view in the list's scratch memory) that reads bytes a
/// flight's shaders write is done on the card instead of settling the
/// submission (with the relay's exact mode).
///
/// When the submission is planned ([`plan_card_order`]): if only one host
/// copy's shaders write those bytes, no bottom-of-pipe write lands in them,
/// the list's scratch is in a GPU upload heap, and no list of the
/// submission before this one declares a write of those bytes, then at its
/// turn the copy's range is refreshed (around what the shaders write) and
/// the card copies the bytes from the copy's buffer into the scratch in the
/// list's prelude, behind the flights (on the same host queue by its
/// order, on the other by a wait, [`meet`]), as
/// [`HostList::card_constants`] does for what it sees at recording. A fill where that cannot be done
/// (or whose copy the title wrote under the flights' writes, found after
/// the submission's write-watch asking: [`recheck_plan`]) is done on the
/// CPU at its turn as before, the flights it meets waited for just before
/// its list's steps: the lists before it are prepared meanwhile, and by
/// then those flights have often landed. (The first form of the switch
/// waited at the fill itself, with its list's steps held, which a landing
/// that needs the same list's steps could not get past.)
///
/// Two runs: 2.0 and 1.0 settles for title memory read a frame began at
/// such a fill. A third (with the first form of the switch, which waited at
/// the fill itself where it could not copy on the card): the fill settles
/// were gone, and the fills' line counted none met at their turn: the
/// only way that line counts nothing is that by then the flights they met
/// at the start of the submission had landed, so the fills were done on
/// the CPU, after the landing, with the right bytes.
/// The line now also counts the fills that met flights' writes when their
/// submission began.
pub(crate) fn fill_late() -> bool {
    late()
}

/// Since the last frame-rate line, with [`fill_late`]: fills done on the
/// card, waits before a list for its fills' flights and their time
/// (microseconds), fills that met a flight's writes when their submission
/// began; the bytes the card copied, and the preludes that did.
static FILL_LATE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Since the last frame-rate line: tables' constant views in the fed
/// graphics heap read where they are, in the heap view
/// (`crate::draw`'s `table_constants`).
pub(crate) static CONSTANTS_IN_PLACE: crate::recordcpu::Apart<1> = crate::recordcpu::Apart::new();
/// Constant views whose bytes are in a buffer on the card
/// (`crate::draw` `table_constants`, `root_view`). Tables' views of what
/// flights write: bound where they are, copied for not lying on 256 bytes,
/// copied for the view's room; the same three of memory the GPU owns; root
/// views of memory the GPU owns not on 256 bytes, copied; of the tables'
/// views not on 256 bytes, those whose title address is on 256 bytes and
/// those inside a piece (`crate::pieces`); of the latter, those filled on
/// the CPU from the piece's system copy (`crate::draw` `piece_constants`;
/// not copied, so in neither count of copies), and those still copied on
/// the card: of a piece a program was declared to write, with no scratch
/// memory.
pub(crate) static CARD_CONSTANTS: crate::recordcpu::Apart<12> = crate::recordcpu::Apart::new();

/// Whether a title buffer copy (`Step::Copy`) whose source bytes a
/// flight's shaders write is done on the card in queue order instead of
/// settling the submission (with the relay's exact mode).
///
/// At submission, if the flights' writes the copy's source meets are all
/// one host copy's (the source's own), the destination is a host copy too,
/// no flight writes the destination, and no other step of the submission
/// reads or writes the destination's bytes in title memory (or through
/// another copy): the source copy's range is brought up to date (around
/// what the flights' shaders write, as any refresh), the destination
/// copy's range too, and that range is declared written by this
/// submission, as a shader's write is. In the list's prelude the card then
/// copies the bytes from the source copy into the destination copy, behind
/// the flights (on the same host queue by its order, on the other by a
/// wait, [`meet`]). Title memory at the destination is not
/// written now: the flight's landing puts the bytes there, as for any
/// shader write, before anything that tells the title its work is done.
///
/// What could read the destination's stale title bytes meanwhile: our
/// refreshes of that copy (they leave declared ranges alone), of other
/// copies over those bytes and other steps reading them (they meet this
/// flight's declared write and wait for it, as for any shader write); the
/// title's CPU (the copy is GPU work: only after the fence, which waits for
/// the landing). Anything else keeps the old way: the submission settles
/// before its steps.
///
/// One run: 1.0 settle a frame began at such a copy (0.34 MB read on
/// average), each draining all flights in the air.
pub(crate) fn copy_late() -> bool {
    late()
}

/// Whether a refresh of a host copy over bytes another copy's shaders
/// write in a flight (`Step::Refresh`, the settle "a refresh of a copy over
/// bytes another copy's shaders write") is done without settling
/// (with the relay's exact mode).
///
/// The bytes the other copy's shaders write are closed to this copy's
/// refreshes ([`Closed`]: declared as this submission's, with nothing put
/// back from them when it lands), the refresh is done around them, and
/// ahead of the submission's lists the card copies them from that copy into
/// this one, behind the flights (on the same host queue by its order, on
/// the other by a wait, [`meet`]): on the card this copy
/// holds what the flight wrote, as it would after a settle. Where each such
/// byte is written by one other copy's flights and by none of this copy's
/// (in the air or in this submission), in any host copy but one in title
/// memory itself: one in the card's memory (its CPU side keeps what it had
/// there) or a window the card reads where the CPU writes it (in the PC's
/// memory, or mapped from the card's: in one run every such refresh was of a
/// 4 MiB window over 8-64-byte writes of other copies).
///
/// Exact: the copy's bytes there are the writing flight's, as after the
/// settle. Until this submission lands they stay closed, so no refresh puts
/// title memory's older bytes over them while its lists may read them, and
/// later submissions find them as the other copy's writes in the air (a
/// refresh of this copy over them is planned the same way again, or
/// settles; title memory read there waits for this flight). Nothing is put
/// back into title memory from them: the other copy's own flight landed
/// first and put the same bytes there, and a write of the title's CPU
/// there after that flight's fence is not overwritten. When this flight
/// lands the bytes open, title memory having changed there since the copy
/// took it, and the next refresh takes them.
///
/// Not chosen: refreshing around those bytes with no card copy, letting the
/// landing bring them. This submission's lists would read the copy's old
/// bytes there, not the flight's: inexact wherever they read them.
///
/// One run: 0.8 settle a frame began at such a refresh; another: 1.2, none taken
/// to the card while only copies in the card's memory were.
pub(crate) fn refresh_late() -> bool {
    late()
}

/// A copy between host copies on the card, ahead of a submission's lists:
/// from `src`'s buffer at `from` into `dst`'s at `to`, `len` bytes. Ahead
/// of all the lists, as the title buffer copies done on the CPU and the
/// refreshes are (their bytes go up before the lists).
struct CardCopy {
    src: std::sync::Arc<crate::shadow::Shadow>,
    from: u64,
    dst: std::sync::Arc<crate::shadow::Shadow>,
    to: u64,
    len: u64,
}

/// What a submission does on the card for a step instead of settling
/// ([`copy_late`], [`refresh_late`]), by the step's address.
enum Planned {
    /// A title buffer copy: from this copy into that one; its source
    /// (address, bytes); and other copies that hold destination bytes the
    /// submission refreshes, with the destination bytes each holds
    /// (address, end), copied into from the source too.
    Copy(
        std::sync::Arc<crate::shadow::Shadow>,
        std::sync::Arc<crate::shadow::Shadow>,
        usize,
        usize,
        Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    ),
    /// A refresh: these ranges (address, end) from these copies after it.
    Refresh(Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>),
    /// A fill of upload memory ([`fill_late`]): from this copy (at this
    /// offset) into this scratch chunk (at that offset); its list in the
    /// submission and the title bytes it reads (from, to).
    Fill(std::sync::Arc<crate::shadow::Shadow>, ID3D12Resource, u64, u64, usize, usize, usize),
    /// A fill of upload memory ([`fill_late`]) that is done on the CPU as
    /// before, once the flights that write `[from, to)` have landed: they
    /// are waited for before the steps of its list (the list's index in
    /// the submission, from, to), not before the submission's.
    Wait(usize, usize, usize),
}

thread_local! {
    /// The card copies of the submission the thread prepares, sent in a
    /// list of their own right behind the send-up of host copies' changes
    /// and ahead of the submission's lists ([`Host::card_before`]).
    static CARD_COPIES: std::cell::RefCell<Vec<CardCopy>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The submitting thread's plan for the submission it prepares.
    static PLANNED: std::cell::RefCell<FastMap<usize, Planned>> =
        std::cell::RefCell::new(FastMap::default());
}

/// Whether the submission's plan takes `step` to the card.
fn planned(step: &Step) -> bool {
    PLANNED.with(|p| {
        let p = p.borrow();
        !p.is_empty() && p.contains_key(&(step as *const Step as usize))
    })
}

/// Since the last frame-rate line: title buffer copies done on the card
/// ([`copy_late`]), and their bytes; such copies left to the settle;
/// refreshes followed by card copies ([`refresh_late`]), and the bytes;
/// such refreshes left to the settle; steps taken off the plan after the
/// asking ([`recheck_plan`]), and the waits that made (microseconds); card
/// copies of a title buffer copy's bytes into other copies over its
/// destination; refreshes so followed of copies not in the card's memory.
static CARD_ORDER: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

/// Since the last frame-rate line, [`recheck_plan`]: steps taken off the
/// plan by kind (a title buffer copy, a refresh, a fill) and why their
/// source counted as written under the flights' writes (`Shadow::stale_why`:
/// the memory not write-watched, the asking not covering it, a page of it
/// written since the copy took it), at `kind * 3 + why`.
static RECHECK: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];

/// Before a submission sent ahead is checked against the flights: which of
/// its steps the card can do in queue order instead ([`copy_late`],
/// [`refresh_late`]); and, with [`fill_late`], counts its fills that meet
/// a flight's writes now.
fn plan_card_order(runs: &[&HostList]) {
    let _zone = larp_tracy::zone!("plan_card_order");
    use std::sync::Arc;
    PLANNED.with(|p| p.borrow_mut().clear());
    CARD_COPIES.with(|c| c.borrow_mut().clear());
    if !(copy_late() || refresh_late() || fill_late()) {
        return;
    }
    // The card copies go in a list of the card's own work.
    let card = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let (written, by_copy, owners) = {
        let line = line();
        if line.written.is_empty() {
            return;
        }
        let mut owners: Vec<(usize, Arc<crate::shadow::Shadow>)> = Vec::new();
        for item in &line.line {
            if let Late::Run(flight) = item {
                // (Closed ranges count as the copy's they came from.)
                for shadow in flight.back.iter().map(|(s, _)| s).chain(flight.closed.iter().map(|(_, _, from)| from)) {
                    let key = Arc::as_ptr(shadow) as usize;
                    if !owners.iter().any(|o| o.0 == key) {
                        owners.push((key, shadow.clone()));
                    }
                }
            }
        }
        (line.written.clone(), line.by_copy.clone(), owners)
    };
    let any_written = |from: usize, to: usize| touches(&written, from, to);
    // The steps, one list after another: (list, step address, kind, the
    // title bytes it touches, the copy it names). Kinds: 0 copy (and its
    // source second), 1 fill, 2 refresh, 3 other reads, 4 shader writes,
    // 5 a step that may write title memory anywhere.
    struct Item {
        list: usize,
        at: usize,
        kind: u8,
        from: usize,
        to: usize,
        src: usize,
        shadow: Option<Arc<crate::shadow::Shadow>>,
    }
    let mut items: Vec<Item> = Vec::new();
    for (i, list) in runs.iter().enumerate() {
        for step in &list.deferred_expanded().copies {
            let at = step as *const Step as usize;
            let item = |kind, from, len, src, shadow| Item { list: i, at, kind, from, to: from + len, src, shadow };
            items.push(match step {
                &Step::Copy(dst, src, len, _) => item(0, dst, len, src, None),
                &Step::Fill(dst, src, len, _) => item(1, src, len, dst, None),
                Step::Refresh(shadow, address, len, _) => item(2, *address, *len, 0, Some(shadow.clone())),
                Step::Exact(shadow, address, len, _) => item(3, *address, *len, 0, Some(shadow.clone())),
                &Step::HostRead(src, len, _) => item(3, src, len, 0, None),
                Step::GpuWrite(shadow, address, len) => item(4, *address, *len, 0, Some(shadow.clone())),
                Step::Run(_) => item(5, 0, 0, 0, None),
                Step::Host(_) => continue,
                // (Expanded by the walk's `deferred_expanded`.)
                Step::RefreshMany(_) => continue,
            });
        }
    }
    // The ranges each copy's shaders write in this submission (`GpuWrite`
    // steps), by copy, as (list, from, to): asked for each fill and each
    // refresh below, where a search of all the steps cost 1.9% of the
    // submitting thread (a run's profile, `plan_card_order`'s `any`).
    let mut gpu_writes: FastMap<usize, Vec<(usize, usize, usize)>> = FastMap::default();
    for t in items.iter().filter(|t| t.kind == 4) {
        if let Some(c) = &t.shadow {
            gpu_writes.entry(Arc::as_ptr(c) as usize).or_default().push((t.list, t.from, t.to));
        }
    }
    let shaders_write = |copy: usize, before_list: usize, from: usize, to: usize| {
        gpu_writes.get(&copy).is_some_and(|w| w.iter().any(|&(l, a, b)| l < before_list && a < to && from < b))
    };
    // A step that may write title memory anywhere settles the submission
    // whatever is planned.
    if items.iter().any(|t| t.kind == 5) {
        return;
    }
    if fill_late() {
        let met = items.iter().filter(|t| t.kind == 1 && any_written(t.from, t.to)).count();
        FILL_LATE[3].fetch_add(met as u64, Ordering::Relaxed);
    }
    let one_owner = |from: usize, to: usize| -> Option<usize> {
        let mut owners = by_copy.iter().filter(|&&(_, a, b)| a < to && from < b).map(|&(o, _, _)| o);
        let first = owners.next()?;
        owners.all(|o| o == first).then_some(first)
    };
    // (Not the fed heap: the layer puts no copy of its own into it.)
    let usable = |c: &crate::shadow::Shadow, from: usize, len: usize| {
        !c.writes_stay() && c.offset_in(from as u64).is_some() && c.left(from as u64) >= len as u64
    };
    let key = |c: &Arc<crate::shadow::Shadow>| Arc::as_ptr(c) as usize;
    // `PLANNED`'s map, emptied at the top, with its room (upstream 7d96eac).
    let mut plan: FastMap<usize, Planned> = PLANNED.with(|p| std::mem::take(&mut *p.borrow_mut()));
    // The buffers the card copies read and write: one list does them all,
    // and a buffer is not both (each stays in one state there).
    let mut reads: Vec<usize> = Vec::new();
    let mut writes: Vec<usize> = Vec::new();
    fn take(reads: &mut Vec<usize>, writes: &mut Vec<usize>, from: &[usize], to: usize) -> bool {
        if from.iter().any(|f| writes.contains(f) || *f == to) || reads.contains(&to) {
            return false;
        }
        reads.extend(from.iter().copied());
        writes.push(to);
        true
    }
    for (n, t) in items.iter().enumerate() {
        match t.kind {
            1 if fill_late() => {
                let (src, len, dst) = (t.from, t.to - t.from, t.src);
                if !any_written(src, src + len) {
                    continue;
                }
                if let Some(owner) = one_owner(src, src + len)
                    && let Some(shadow) = crate::shadow::find(src as u64, len as u64)
                    && key(&shadow) == owner
                    && usable(&shadow, src, len)
                    && let Some(from) = shadow.offset_in(src as u64)
                    && let Some((chunk, at)) = runs[t.list].fill_chunk(dst, len)
                    // The prelude runs after the submission's lists before
                    // this one: none of them may write the bytes (the fill
                    // on the CPU takes them as they were before all lists).
                    && !shaders_write(owner, t.list, src, src + len)
                {
                    plan.insert(t.at, Planned::Fill(shadow, chunk, at, from, t.list, src, src + len));
                } else {
                    plan.insert(t.at, Planned::Wait(t.list, src, src + len));
                }
            }
            0 if copy_late() && card => {
                let (dst, src, len) = (t.from, t.src, t.to - t.from);
                if !any_written(src, src + len) && !any_written(dst, dst + len) {
                    continue;
                }
                let why: Result<Planned, &str> = (|| {
                    if touches(&written, dst, dst + len) {
                        return Err("flights write its destination");
                    }
                    let source = crate::shadow::find(src as u64, len as u64).ok_or("no host copy of its source")?;
                    let dest = crate::shadow::find(dst as u64, len as u64).ok_or("no host copy of its destination")?;
                    if !usable(&source, src, len) || !usable(&dest, dst, len) || key(&source) == key(&dest) {
                        return Err("the fed heap's copy, too short, or the same copy");
                    }
                    if by_copy.iter().any(|&(o, a, b)| a < src + len && src < b && o != key(&source)) {
                        return Err("another copy's shaders write its source");
                    }
                    // The other steps over the destination's bytes. One before
                    // the copy that reads them reads title memory as it was
                    // before the copy, as on the CPU (title memory is not
                    // written now). A refresh after it of another copy that
                    // holds them gets them from the source on the card too
                    // (the copy on the CPU would have put them into title
                    // memory before that refresh read it); anything else
                    // after it that reads them, and anything that writes
                    // them, keeps the settle.
                    let mut extra: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
                    for (m, u) in items.iter().enumerate() {
                        if m == n {
                            continue;
                        }
                        if m > n && u.kind == 0 && u.src < dst + len && dst < u.src + (u.to - u.from) {
                            return Err("another title buffer copy after it reads its destination");
                        }
                        if !(u.from < dst + len && dst < u.to) {
                            continue;
                        }
                        match (u.kind, &u.shadow) {
                            (2 | 4, Some(c)) if key(c) == key(&dest) => {}
                            // (Not a fill the plan may take to the card: that
                            // reads a copy's buffer after the card copies.)
                            (1, _) if m < n && !(fill_late() && any_written(u.from, u.to)) => {}
                            (2 | 3, _) if m < n => {}
                            (2, Some(c)) => {
                                if key(c) == key(&source) {
                                    return Err("its source's copy holds its destination's bytes");
                                }
                                if extra.iter().any(|e| key(&e.0) == key(c)) {
                                    continue;
                                }
                                // All the destination's bytes the copy holds.
                                let (start, n) = c.span();
                                let (a, b) = (dst.max(start as usize), (dst + len).min((start + n) as usize));
                                if a >= b || !usable(c, a, b - a) {
                                    return Err("another copy over its destination is the fed heap's, or too short");
                                }
                                extra.push((c.clone(), a, b));
                            }
                            (4, _) => return Err("another copy's shaders write its destination in this submission"),
                            (0, _) => return Err("another title buffer copy writes its destination"),
                            (1, _) => return Err("a fill after it reads its destination"),
                            (3, _) => return Err("a texture, a read on the CPU or an exact refresh after it reads its destination"),
                            _ => return Err("another step of the submission touches its destination"),
                        }
                    }
                    // One list does the card copies: the source is read
                    // there, each destination written, none both.
                    let tos: Vec<usize> = std::iter::once(key(&dest)).chain(extra.iter().map(|e| key(&e.0))).collect();
                    if tos.iter().any(|&to| to == key(&source) || reads.contains(&to)) || writes.contains(&key(&source)) {
                        return Err("its copies meet another card copy of the list");
                    }
                    for &to in &tos {
                        take(&mut reads, &mut writes, &[key(&source)], to);
                    }
                    Ok(Planned::Copy(source, dest, src, len, extra))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_copy(runs[t.list], dst, src, len, &by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[2].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            2 if refresh_late() && card => {
                let Some(copy) = &t.shadow else { continue };
                let (from, to) = (t.from, t.to);
                let mine = key(copy);
                if !touches_other(&written, &by_copy, mine, from, to) {
                    continue;
                }
                let why: Result<Planned, &str> = (|| {
                    // Any host copy: in the card's memory (the CPU's side
                    // stays as the refresh leaves it), or one the card reads
                    // where the CPU writes it (a window in the PC's memory or
                    // mapped from the card's): either way the bytes are
                    // closed to its refreshes until this flight lands, so the
                    // CPU writes nothing there that the card copy wrote.
                    let mut pieces = Vec::new();
                    let mut sources = Vec::new();
                    for &(o, a, b) in by_copy.iter().filter(|&&(o, a, b)| o != mine && a < to && from < b) {
                        let (a, b) = (a.max(from), b.min(to));
                        if o == 0 {
                            return Err("a read-back writes those bytes");
                        }
                        if by_copy.iter().any(|&(p, c, d)| p != o && c < b && a < d) {
                            return Err("two copies' shaders write the same bytes");
                        }
                        let source = owners.iter().find(|w| w.0 == o).map(|w| w.1.clone()).ok_or("the writing flight is being landed")?;
                        if !usable(&source, a, b - a) || !usable(copy, a, b - a) {
                            return Err("the fed heap's copy, or too short");
                        }
                        if shaders_write(mine, usize::MAX, a, b) {
                            return Err("its own shaders write those bytes in this submission");
                        }
                        sources.push(o);
                        pieces.push((source, a, b));
                    }
                    if !take(&mut reads, &mut writes, &sources, mine) {
                        return Err("its copies meet another card copy of the list");
                    }
                    Ok(Planned::Refresh(pieces))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_refresh(copy, from, to, &by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[5].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        }
    }
    PLANNED.with(|p| *p.borrow_mut() = plan);
}

/// After the submission's write-watch asking: takes off the plan
/// ([`plan_card_order`]) each step whose source copy the title wrote under
/// the flights' declared writes since the copy took it
/// (`Shadow::stale_why`): on the card that copy holds older bytes
/// there than title memory where the flights' shaders write nothing, and
/// the card would copy those. A fill so taken off is done on the CPU once
/// its flights have landed (`Planned::Wait`); whether a copy or a refresh
/// was taken off (the submission may then be blocked).
fn recheck_plan() -> bool {
    // Whether the source piece `[a, a + n)` of `w` still holds bytes the
    // title changed after the copy took them (`kind`: 0 a copy, 1 a
    // refresh, 2 a fill; counted in `RECHECK`).
    let stale = |w: &crate::shadow::Shadow, a: usize, n: usize, kind: usize| -> bool {
        let Some(why) = w.stale_why(a, n) else {
            return false;
        };
        RECHECK[kind * 3 + why].fetch_add(1, Ordering::Relaxed);
        true
    };
    PLANNED.with(|p| {
        let mut p = p.borrow_mut();
        let before = p.len();
        let mut waits = Vec::new();
        p.retain(|at, planned| match planned {
            Planned::Copy(source, _, src, len, _) => !stale(source, *src, *len, 0),
            &mut Planned::Fill(ref shadow, _, _, _, list, from, to) => {
                if stale(shadow, from, to - from, 2) {
                    // On the CPU after all, once its flights have landed.
                    waits.push((*at, Planned::Wait(list, from, to)));
                    return false;
                }
                true
            }
            // Each piece looked at (and counted), not only up to the first
            // stale one.
            Planned::Refresh(pieces) => !pieces.iter().fold(false, |any, (w, a, b)| stale(w, *a, b - a, 1) || any),
            Planned::Wait(..) => true,
        });
        let dropped = before - p.len();
        CARD_ORDER[6].fetch_add(dropped as u64, Ordering::Relaxed);
        p.extend(waits);
        before > p.len()
    })
}

/// Diagnostics: a title buffer copy whose bytes flights write, said for
/// the first 24 (destination, source, bytes): the copies on both sides,
/// whose writes it meets, the pipelines its list binds, and why it is not
/// done on the card if it is not.
#[cfg(feature = "diagnostics")]
fn say_blocked_copy(list: &HostList, dst: usize, src: usize, len: usize, by_copy: &[(usize, usize, usize)], why: Option<&str>) {
    static SAID: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 24 || said.contains(&(dst, src, len)) {
            return;
        }
        said.push((dst, src, len));
    }
    let span = |at: usize| crate::shadow::find(at as u64, len as u64).map(|c| {
        let (a, n) = c.span();
        format!("{a:#x}+{n:#x}{}", if c.carded() { " on the card" } else { "" })
    });
    let met: Vec<String> = by_copy
        .iter()
        .filter(|&&(_, a, b)| a < src + len && src < b || a < dst + len && dst < b)
        .map(|&(o, a, b)| format!("{a:#x}..{b:#x} by {o:#x}"))
        .collect();
    let pipelines: Vec<String> = list.pipelines.lock().unwrap_or_else(|e| e.into_inner()).all().into_iter().take(4).collect();
    tracing::debug!(
        dst = format_args!("{dst:#x}"),
        src = format_args!("{src:#x}"),
        len,
        source = ?span(src),
        destination = ?span(dst),
        met = ?met,
        pipelines = ?pipelines,
        on_card = why.is_none(),
        why_not = why.unwrap_or(""),
        "settles: a title buffer copy reads or writes bytes flights' shaders write (the first 24)"
    );
}

/// Diagnostics: as [`say_blocked_copy`], for a refresh over bytes another
/// copy's shaders write (the first 24 copies and ranges).
#[cfg(feature = "diagnostics")]
fn say_blocked_refresh(copy: &crate::shadow::Shadow, from: usize, to: usize, by_copy: &[(usize, usize, usize)], why: Option<&str>) {
    static SAID: Mutex<Vec<(u64, usize, usize)>> = Mutex::new(Vec::new());
    let (start, n) = copy.span();
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 24 || said.contains(&(start, from, to)) {
            return;
        }
        said.push((start, from, to));
    }
    let met: Vec<String> = by_copy
        .iter()
        .filter(|&&(_, a, b)| a < to && from < b)
        .map(|&(o, a, b)| format!("{a:#x}..{b:#x} by {o:#x}"))
        .collect();
    tracing::debug!(
        copy = format_args!("{start:#x}+{n:#x}{}", if copy.carded() { " on the card" } else { "" }),
        id = format_args!("{:#x}", copy as *const _ as usize),
        range = format_args!("{from:#x}..{to:#x}"),
        met = ?met,
        on_card = why.is_none(),
        why_not = why.unwrap_or(""),
        "settles: a refresh meets bytes another copy's shaders write (the first 24)"
    );
}

/// Whether `[from, to)` touches one of `ranges` (in order, joined).
fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

/// Whether `[from, to)` of `copy` overlaps an in-flight write belonging to
/// another host copy or to a read-back (`owner == 0`).
fn touches_other(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    copy: usize,
    from: usize,
    to: usize,
) -> bool {
    touches(written, from, to)
        && by_copy
            .iter()
            .any(|&(owner, a, b)| owner != copy && a < to && b > from)
}

/// `ranges` with `more`, in order, joined where they overlap or touch.
fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    *ranges = out;
}

/// `(owner, from, to)` ranges joined per `owner` where they overlap or touch.
fn join_copy_ranges(
    ranges: &mut Vec<(usize, usize, usize)>,
    more: impl IntoIterator<Item = (usize, usize, usize)>,
) {
    ranges.extend(more.into_iter().filter(|r| r.1 < r.2));
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize, usize)> = Vec::with_capacity(ranges.len());
    for &(owner, from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if last.0 == owner && from <= last.2 => last.2 = last.2.max(to),
            _ => out.push((owner, from, to)),
        }
    }
    *ranges = out;
}

/// Whether anything is in the air.
fn flying() -> bool {
    if !late() {
        return false;
    }
    let line = line();
    // (With the relay: also while flights are being landed.)
    line.settling || line.line.iter().any(|l| matches!(l, Late::Run(_)))
}

/// With flights in the air ([`late`]): why `runs` cannot be prepared
/// before they are settled, if so. Preparing reads title memory on the
/// CPU (the title's buffer copies, fills of upload memory, textures, or
/// another host copy over the same bytes) and runs steps of ours that may
/// read or write it anywhere; what the flights write is not there yet.
fn late_blocked(runs: &[&HostList]) -> Option<usize> {
    let _zone = larp_tracy::zone!("late_blocked");
    let (written, by_copy) = {
        let line = line();
        if line.written.is_empty() {
            return None;
        }
        (line.written.clone(), line.by_copy.clone())
    };
    blocked_by(&written, &by_copy, runs, true)
}

/// [`blocked_by`] over one slice of steps against `written` (joined) and
/// `by_copy` (per owner): `(reason,
/// read_stat)`, with `WHY_RUN` taking precedence over an earlier `WHY_READ`.
/// Merges #191 (aliased refreshes, read-backs, late writes) and #207
/// (`Step::HostRead`, run-first ordering).
fn blocked_by_steps<'a>(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    steps: impl IntoIterator<Item = &'a Step>,
) -> Option<(usize, Option<usize>)> {
    if written.is_empty() {
        return None;
    }
    let any_written = |from: usize, to: usize| touches(written, from, to);
    let mut read_stat: Option<Option<usize>> = None;
    for step in steps {
        match step {
            &Step::Copy(dst, src, len, _) => {
                // Done on the card in queue order ([`copy_late`]).
                if planned(step) {
                    continue;
                }
                if read_stat.is_none() && (any_written(src, src + len) || any_written(dst, dst + len)) {
                    read_stat = Some(Some(15));
                }
            }
            &Step::Fill(_, src, len, _) => {
                // Done on the card in the list's prelude ([`fill_late`]).
                if read_stat.is_none() && !planned(step) && any_written(src, src + len) {
                    read_stat = Some(Some(16));
                }
            }
            &Step::HostRead(src, len, _) => {
                if read_stat.is_none() && any_written(src, src + len) {
                    read_stat = Some(Some(16));
                }
            }
            Step::Refresh(shadow, address, len, _) => {
                if read_stat.is_none() && !planned(step) {
                    let (from, to) = (*address, *address + *len);
                    let copy = std::sync::Arc::as_ptr(shadow) as usize;
                    if touches_other(written, by_copy, copy, from, to) {
                        read_stat = Some(Some(17));
                    }
                }
            }
            // A refresh of exactly a range reads title memory as a refresh does.
            Step::Exact(shadow, address, len, _) => {
                if read_stat.is_none() {
                    let (from, to) = (*address, *address + *len);
                    let copy = std::sync::Arc::as_ptr(shadow) as usize;
                    if touches_other(written, by_copy, copy, from, to) {
                        read_stat = Some(Some(17));
                    }
                }
            }
            Step::Run(_) => return Some((WHY_RUN, None)),
            Step::GpuWrite(..) | Step::Host(_) | Step::RefreshMany(_) => {}
        }
    }
    read_stat.map(|stat| (WHY_READ, stat))
}

/// [`late_blocked`] against `written` (joined) and `by_copy` (per owner);
/// `count` whether the kind of read is
/// counted for the frame line.
fn blocked_by(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    runs: &[&HostList],
    count: bool,
) -> Option<usize> {
    if written.is_empty() {
        return None;
    }
    let mut read_stat: Option<Option<usize>> = None;
    for list in runs {
        let deferred = list.deferred_expanded();
        if let Some((why, stat)) = blocked_by_steps(written, by_copy, &deferred.copies) {
            if why == WHY_RUN {
                return Some(WHY_RUN);
            }
            if read_stat.is_none() {
                read_stat = Some(stat);
            }
        }
    }
    if let Some(stat) = read_stat {
        if count
            && let Some(slot) = stat
        {
            LATE_STATS[slot].fetch_add(1, Ordering::Relaxed);
        }
        return Some(WHY_READ);
    }
    None
}

/// With flights in the air, after the submission's write-watch asking:
/// whether `runs` refresh a range of a host copy that a flight's shaders
/// may write and that the title wrote since it was last copied. The
/// refresh leaves ranges shaders are writing alone (`Shadow::update`), so
/// the title's bytes there would reach the card a submission late.
fn stale_under_flights(runs: &[&HostList]) -> bool {
    use std::sync::Arc;
    // Per copy, the span of what is refreshed (a flush brings that much
    // up to date at most).
    let mut spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for list in runs {
        for step in &list.deferred_expanded().copies {
            // A range brought up to date exactly by the engine's size
            // (`Step::Exact`) leaves what shaders may be writing alone just
            // as a plain refresh does.
            let refreshed = match step {
                Step::Refresh(shadow, address, len, _) => Some((shadow, address, len)),
                Step::Exact(shadow, address, len, _) => Some((shadow, address, len)),
                _ => None,
            };
            if let Some((shadow, address, len)) = refreshed
                && shadow.writes_pending()
            {
                match spans.iter_mut().find(|s| Arc::ptr_eq(&s.0, shadow)) {
                    Some(s) => (s.1, s.2) = (s.1.min(*address), s.2.max(*address + *len)),
                    None => spans.push((shadow.clone(), *address, *address + *len)),
                }
            }
        }
    }
    // The title's bytes are put in beside the flights' writes; a settle is
    // still due where that could not be done. At most this many changed
    // runs go up to copies in the card's memory, each a copy of its own
    // there.
    let mut runs_left = 512;
    spans.iter().any(|(shadow, from, to)| shadow.merge_under_writes(*from, *to - *from, &mut runs_left))
}

/// A fence signal on a queue ([`late`]): goes behind the flights in the
/// air, if there are any, and is set when they are settled. Whether it
/// did; if not the caller sets the fence now.
pub(crate) fn late_signal(fence: crate::object::This, value: u64) -> bool {
    if !late() {
        return false;
    }
    let mut line = line();
    if line.line.is_empty() && !line.settling {
        return false;
    }
    line.line.push(Late::Signal(crate::fence::FenceRef::retain(fence), value));
    LATE_STATS[14].fetch_add(1, Ordering::Relaxed);
    drop(line);
    // A signal alone (behind a settle under way) has no flight to wake
    // the helper thread for it.
    LINE_MOVED.notify_one();
    RELAY_MOVED.notify_one();
    true
}

/// A queue stands at `wait`, which memory does not meet now ([`late`]):
/// whether it is met once the flights in the air have run. A flight's
/// bottom-of-pipe write of a value that meets it says yes without a wait
/// for the card: the part behind the wait goes to the card behind the
/// write's mark (the fence signal behind the list that holds the write,
/// [`Sent`]'s `writes`), which is the order the wait asks for; on the
/// flight's own host queue that is the queue's order, on the other a wait
/// for that value of the flight's queue's fence. If the flights may write
/// the value in a way not known here (shaders, a timestamp, another
/// width), they are settled and memory is asked again. If it is met: per
/// host queue (`crate::queues`) the fence value it waits behind (0: none).
pub(crate) fn late_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    let (address, bytes) = wait.place();
    {
        let line = line();
        if line.line.is_empty() && line.in_hand.is_empty() {
            return None;
        }
        let mut unsure = touches(&line.written, address, address + bytes);
        // (With the relay: first the writes of flights being landed, which
        // the card has run.)
        // A write of a flight in the air counts from its own mark: the value
        // of the flight's host queue fence signalled behind the list that
        // holds it, which is the flight's own fence unless that list ends
        // at the write.
        let mut flight = None;
        let writes = line.in_hand.iter().map(|(at, what, n)| (None, at, what, n)).chain(line.line.iter().filter_map(|item| match item {
            Late::Run(f) => {
                flight = Some((f.queue, f.fence));
                None
            }
            Late::Write(at, what, n, mark) => Some((flight.map(|(q, f)| (q, f, *mark)), at, what, n)),
            Late::Signal(..) => None,
        }));
        for (by, at, what, n) in writes {
            if *at >= address + bytes || address >= *at + *n {
                continue;
            }
            match what {
                crate::queue::Written::Value(v) if *at == address && *n >= bytes => {
                    // Apply the same predicate as for the word in guest memory.
                    if wait.holds_for(*v) {
                        LATE_STATS[13].fetch_add(1, Ordering::Relaxed);
                        let mut after = [0; 2];
                        if let Some((queue, fence, mark)) = by {
                            after[queue] = if mark == 0 { fence } else { mark.min(fence) };
                            crate::queues::met_at(mark != 0 && mark < fence);
                        }
                        return Some(after);
                    }
                }
                _ => unsure = true,
            }
        }
        if !unsure {
            return None;
        }
    }
    settle_now(WHY_VALUE);
    wait.met().then_some([0; 2])
}

/// Settles the flights in the air, if any ([`Host::settle`]), for reason
/// `why` (one of the `WHY_` places). Not from inside a submission.
pub(crate) fn settle_now(why: usize) {
    if !late() {
        return;
    }
    // Until the device is published no caller can have submitted work: a CPU fence wait
    // must not start (or block on) the device's making. Port of vodka 88d765f, GPL-3.0.
    let Some(host) = HOST.get().and_then(Option::as_ref) else {
        return;
    };
    let locking = crate::submitzones::within(crate::submitzones::Kind::Lock);
    let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
    drop(locking);
    host.settle(&mut submitted, why);
}

/// [`settle_now`] for a fence the title blocks on.
pub(crate) fn settle_for_fence() {
    settle_now(WHY_FENCE);
}

/// [`settle_now`] for a queue the title suspends (`crate::queue`): what it
/// was given has run when the call returns.
pub(crate) fn settle_for_suspend() {
    settle_now(WHY_SYNC);
    drain_release_bg();
}

/// Since the last frame-rate line, with [`late`]: the most host lists
/// waiting in [`Line::landed`] at once, and the longest time in
/// microseconds from a flight's landing to the reset of its lists.
static LAND_STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The lander ([`late`]): resets the host lists of landed flights and keeps
/// them for reuse, as a queue does for the lists it ran
/// (`crate::list::recycle`: descriptor slots, scratch chunks, allocator
/// leases, each behind a lock of its own). A thread of its own, so that a
/// wait elsewhere (the helper's for the card or for a queue's release)
/// never leaves landed lists piling up with what they hold. It waits only
/// on the line's lock and [`LINE_LANDED`], and takes the whole list at
/// once; it is the only thread that takes from it, so nothing is given
/// back twice. No one waits for the list to drain: the count of lists in
/// the air ([`LATE_MOST`]) leaves landed lists out. It never ends; the
/// process ends it.
fn lander() {
    frame_thread();
    loop {
        let landed = {
            let mut line = line();
            while line.landed.is_empty() {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::take(&mut line.landed)
        };
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Land);
        for (at, lists, order) in landed {
            crate::list::recycle(lists, &order);
            LAND_STATS[1].fetch_max(at.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }
}

/// The thread that looks at what queues hold once something was landed
/// away from a queue's own calls ([`late`]; it takes locks a waiter may
/// hold). It never ends; the process ends it.
fn late_helper() {
    frame_thread();
    loop {
        {
            let mut line = line();
            while !line.poke {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                line = LINE_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            line.poke = false;
        }
        let _zone = larp_tracy::zone!("queues looked at after a landing");
        crate::queue::release_held(false, crate::queue::Releaser::Helper);
    }
}

/// Returns `true` unless `LARP_THREAD_PRIORITY` is explicitly set to `"0"`.
fn thread_priority_enabled(val: Option<&std::ffi::OsStr>) -> bool {
    val.is_none_or(|v| v != "0")
}

/// Sets the current thread's Windows scheduling priority relative to normal,
/// unless `LARP_THREAD_PRIORITY=0` (larpcity/larp #2733).
///
/// Priority tiers:
/// - `+2` (`THREAD_PRIORITY_HIGHEST`): `larp-relay`, `larp-land`, `larp-late-wait`,
///   `larp-value-wait`, `larp-frame-pacer`
/// - `+1` (`THREAD_PRIORITY_ABOVE_NORMAL`): `larp-textures`, `larp-wide-*`, `larp XMA decoder`
/// - ` 0` (`THREAD_PRIORITY_NORMAL`): title threads
/// - `-1` (`THREAD_PRIORITY_BELOW_NORMAL`): `dstorage *`
pub(crate) fn set_thread_priority(delta: i32) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED
        .get_or_init(|| thread_priority_enabled(std::env::var_os("LARP_THREAD_PRIORITY").as_deref()))
    {
        return;
    }
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY};
    // SAFETY: plain current-thread scheduling hint.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(delta));
    }
}

/// Parses a relative thread priority value (`-2..=2`, matching Win32
/// `THREAD_PRIORITY_LOWEST..=THREAD_PRIORITY_HIGHEST`), or 15
/// (`THREAD_PRIORITY_TIME_CRITICAL`: ahead of the title's job threads, which
/// it runs at `HIGHEST`).
fn parse_thread_priority_delta(val: Option<&str>) -> Option<i32> {
    val.and_then(|v| v.trim().parse::<i32>().ok()).filter(|n| (-2..=2).contains(n) || *n == 15)
}

/// Sets the calling thread's priority to `var`'s value (`-2` to `2` relative to
/// normal) if set, and logs what it was and is (once per thread). Unset or
/// out-of-range leaves the thread's priority unchanged.
pub(crate) fn thread_priority_from(var: &str, what: &str) {
    let val = std::env::var(var).ok();
    let Some(delta) = parse_thread_priority_delta(val.as_deref()) else {
        return;
    };
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY};
    // SAFETY: the calling thread's own handle.
    let (before, set, after) = unsafe {
        let h = GetCurrentThread();
        let before = GetThreadPriority(h);
        (before, SetThreadPriority(h, THREAD_PRIORITY(delta)).is_ok(), GetThreadPriority(h))
    };
    tracing::info!(before, after, set, "cpu: {what} thread priority ({var}={delta})");
}

/// Starts the threads of [`late`], once: the one that looks at what
/// queues hold, the lander, and the one that lands flights.
fn late_threads() {
    static HELPER: std::sync::Once = std::sync::Once::new();
    HELPER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("larp-late-wait".into()).spawn(|| {
            set_thread_priority(2);
            late_helper();
        }) {
            tracing::warn!(error = %e, "submissions: no thread to look at what queues hold once flights land");
        }
        // Without it landed lists would never come back for reuse.
        if let Err(e) = std::thread::Builder::new().name("larp-land".into()).spawn(|| {
            set_thread_priority(2);
            lander();
        }) {
            fail(format_args!("no thread to reset the lists of landed submissions: {e}"));
        }
        tracing::debug!("submissions: sent to the card without a wait for each, landed by a thread of their own");
        // Without it nothing would ever land.
        if let Err(e) = std::thread::Builder::new().name("larp-relay".into()).spawn(|| {
            set_thread_priority(2);
            relay_worker();
        }) {
            fail(format_args!("no thread to land submissions sent ahead: {e}"));
        }
        if plane_warm_on()
            && let Err(e) = std::thread::Builder::new().name("larp-plane-warm".into()).spawn(warm_plane_pipelines)
        {
            tracing::warn!(error = %e, "depth planes: no thread to make their pipelines ahead; made at first use");
        }
    });
}

/// `LARP_PLANE_WARM=1` (off): the depth-plane pass's pipelines are made ahead
/// ([`warm_plane_pipelines`]).
fn plane_warm_on() -> bool {
    std::env::var("LARP_PLANE_WARM").as_deref() == Ok("1")
}

/// Makes the depth-plane pass's pipelines ([`PlanePass::pipeline`]) for both
/// kinds of twin and the depth formats [`record_plane_pass`] names, on a
/// thread of its own. Made at first use they are made on a title recording
/// thread, where one took 5.9 s in the driver's shader cache 22 minutes into
/// a session of another port and froze the game (ported from
/// ka1qux/clancy-larp 747288c0).
fn warm_plane_pipelines() {
    let began = std::time::Instant::now();
    let Some(pass) = plane_pass() else { return };
    // D24_UNORM_S8_UINT, D32_FLOAT_S8X24_UINT, D32_FLOAT, D16_UNORM.
    let made = [false, true]
        .into_iter()
        .flat_map(|steps| [45, 20, 40, 55].map(|format| (steps, DXGI_FORMAT(format))))
        .filter(|&(steps, format)| pass.pipeline(steps, format).is_some())
        .count();
    tracing::info!(made, ms = began.elapsed().as_secs_f64() * 1000.0, "depth planes: pipelines made ahead");
}

/// With [`late`]: waits until `done` says so of the line, looked at each
/// time flights have landed. Counted as a settle for `why`, and its time
/// as waiting for the card. The caller may hold the submission lock: the
/// thread that lands flights never takes it.
fn relay_wait(why: usize, done: impl Fn(&Line) -> bool) {
    let mut line = line();
    if done(&line) {
        return;
    }
    LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
    LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
    if line.line.iter().any(|item| matches!(item, Late::Run(f) if f.queue == crate::queues::COMPUTE)) {
        crate::queues::settled();
    }
    let was_working = working(false);
    let zone = crate::submitzones::within(crate::submitzones::Kind::Landings);
    let waiting = std::time::Instant::now();
    let noted = crate::stall::doing(crate::stall::Doing::LineWait, why as u64);
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(noted);
    drop(line);
    drop(zone);
    stood(waiting);
    working(was_working);
    let us = waiting.elapsed().as_micros() as u64;
    crate::longframe::flight_wait(us);
    LATE_STATS[12].fetch_add(us, Ordering::Relaxed);
    LATE_WAITED[why.min(10)].fetch_add(us, Ordering::Relaxed);
    SUBMISSION_US[1].fetch_add(us, Ordering::Relaxed);
}

/// What the thread that lands flights fetches card copies' pieces with
/// ([`late`]): a list, a fence and an event of its own (the host's are
/// behind the submission lock), and the memory the pieces come down to.
struct RelayFetch {
    list: Prelude,
    fence: ID3D12Fence,
    event: HANDLE,
    /// The last value signalled on `fence`.
    sent: u64,
    /// Buffer, mapping, bytes.
    buffer: Option<(ID3D12Resource, usize, u64)>,
}

/// The thread that lands flights ([`late`]): as soon as the card has run
/// the first flights of the line it takes them, with what follows them,
/// and does what they left to do ([`Host::relay_land`]); else it waits for
/// the card, or for a flight. It takes neither the submission lock nor
/// anything a caller of [`Host::settle`] may hold: resetting the landed
/// lists is left to [`lander`], looking at what queues hold to
/// [`late_helper`].
fn relay_worker() {
    frame_thread();
    let Some(host) = host() else {
        return;
    };
    #[cfg(feature = "diagnostics")]
    crate::copystat::own_thread();
    // Its merges spread over threads are counted apart from the submitting
    // thread's refreshes and snapshots.
    crate::shadow::wide_behind();
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        fail(format_args!("no event for the thread that lands submissions sent ahead"));
    };
    let mut fetch: Option<RelayFetch> = None;
    loop {
        let next = {
            let mut line = line();
            loop {
                if line.line.is_empty() {
                    let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                    line = RELAY_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let fences: Vec<Option<(usize, u64)>> = line
                    .line
                    .iter()
                    .map(|l| match l {
                        Late::Run(flight) => Some((flight.queue, flight.fence)),
                        _ => None,
                    })
                    .collect();
                // SAFETY: plain queries.
                let completed = host.fences.each_ref().map(|f| unsafe { f.GetCompletedValue() });
                let Some(n) = landable(&fences, completed) else {
                    drop(line);
                    fail(format_args!("device removed: the fences read {completed:?} while landing submissions"));
                };
                if n == 0 {
                    // The first thing is a flight the card has not run.
                    break Err(fences[0].unwrap_or((crate::queues::GRAPHICS, 0)));
                }
                line.settling = true;
                let items: Vec<Late> = line.line.drain(..n).collect();
                line.in_hand = items
                    .iter()
                    .filter_map(|l| match l {
                        Late::Write(at, what, bytes, _) => Some((*at, *what, *bytes)),
                        _ => None,
                    })
                    .collect();
                break Ok(items);
            }
        };
        match next {
            Ok(items) => host.relay_land(items, &mut fetch),
            Err((queue, target)) => {
                let waiting = std::time::Instant::now();
                // SAFETY: the flight's queue's fence and this thread's event.
                let waited = unsafe {
                    host.fences[queue].SetEventOnCompletion(target, event).map(|()| {
                        wait_card(event, "the relay");
                    })
                };
                if waited.is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                RELAY_STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

/// [`late`]: what shaders wrote to the declared ranges `back` of copies
/// in the PC's memory goes into title memory. As [`hand_back`], each byte
/// once, the pieces that differ found on several threads; but the merge is
/// `Shadow::relay_merge`, which does not write the copy, and the ranges
/// are not done with here (each flight's are, afterwards).
fn relay_hand_back(back: &[Declared]) {
    let _zone = larp_tracy::zone!("relay: hand back what shaders wrote");
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = Vec::new();
        join_ranges(&mut spans, declared.iter().copied());
        for &(from, to) in &spans {
            shadow.relay_compared(from, to - from);
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    if work.is_empty() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    let scanning = std::time::Instant::now();
    // Looked through without a lock: a piece that changes meanwhile (a
    // later flight writing, the title's bytes going in) is found now or by
    // that flight's landing, and the merge looks again under the lock.
    let found = crate::shadow::find_all(&work);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    let (mut now, mut title) = (Vec::new(), Vec::new());
    for ((shadow, from, to), found) in work.iter().zip(found) {
        let mut written = 0;
        for (at, n) in found {
            written += shadow.relay_merge(at, n, &mut now, &mut title);
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::compared(*from, to - from, written);
        let _ = (from, to);
    }
}

/// For the frame-rate line, with [`late`]: what the line of flights did
/// per frame since the last one.
fn late_line(frames: f64) {
    if !late() {
        return;
    }
    let s: Vec<f64> = LATE_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::debug!(
        "submissions sent ahead per frame: {:.1} in {:.1} settles, {:.1} ms waiting for the card in them; \
         settled for: a synchronous submission or present {:.1}, a wait for a memory value {:.1}, \
         title memory changed under shader writes {:.1}, title memory read {:.1} (by a buffer copy {:.1}, a fill of upload memory {:.1}, \
         another copy {:.1}), a step of ours {:.1}, lists in the air {:.1}, \
         a blocking fence wait {:.1}; \
         {:.1} waits for memory values met by a flight's bottom-of-pipe write, {:.1} fence signals set behind flights",
        s[0],
        s[1],
        s[12] / 1000.0,
        s[WHY_SYNC],
        s[WHY_VALUE],
        s[WHY_STALE],
        s[WHY_READ],
        s[15],
        s[16],
        s[17],
        s[WHY_RUN],
        s[WHY_MOST],
        s[WHY_FENCE],
        s[13],
        s[14],
    );
    {
        let most = LAND_STATS[0].swap(0, Ordering::Relaxed);
        let longest = LAND_STATS[1].swap(0, Ordering::Relaxed) as f64 / 1000.0;
        let r = crate::queue::release_waited().map(|us| us as f64 / 1000.0 / frames);
        tracing::debug!(
            "landed lists: at most {most} waiting at once for their reset, {longest:.2} ms the longest from a landing to its reset; \
             waiting to look at what queues hold, per frame: the title's queue calls {:.2} ms, its presents {:.2}, \
             fence signals {:.2}, the thread that looks after a landing {:.2}, the memory value watcher {:.2}",
            r[0],
            r[1],
            r[2],
            r[3],
            r[4],
        );
    }
    {
        let w: Vec<f64> = LATE_WAITED.iter().map(|w| w.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames).collect();
        tracing::debug!(
            "of the waiting for the card in settles, per frame, by what settled: a synchronous submission or present {:.1} ms, \
             a wait for a memory value {:.1}, title memory changed under shader writes {:.1}, \
             title memory read {:.1}, a step of ours {:.1}, lists in the air {:.1}, a blocking fence wait {:.1}",
            w[WHY_SYNC],
            w[WHY_VALUE],
            w[WHY_STALE],
            w[WHY_READ],
            w[WHY_RUN],
            w[WHY_MOST],
            w[WHY_FENCE],
        );
    }
    #[cfg(feature = "diagnostics")]
    {
        let r: Vec<u64> = READ_SETTLES.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        let n = r[0].max(1) as f64;
        tracing::debug!(
            "settles for title memory read per frame (with the relay): {:.1}, each {:.1} ms; flights in the air when \
             one began {:.1}, still in the air when it ended {:.1} (the card kept busy behind it), {:.1} of them \
             left nothing in the air (the card idle until the next submission is prepared); {:.1} ms of the \
             relay's waits for fetches of card copies' pieces ended inside them (a fetch runs behind every flight \
             sent before it, so pieces come down inside their own flight where they can); \
             of the settling submissions' steps, {:.0} of {:.0} came before the first one the flights block (those \
             could be done while waiting); settles for the sweep (at least {} ms apart): {:.2} a frame, {:.1} \
             ms a frame",
            r[0] as f64 / frames,
            r[3] as f64 / 1e3 / n,
            r[1] as f64 / n,
            r[2] as f64 / n,
            r[5] as f64 / frames,
            r[4] as f64 / 1e3 / frames,
            r[8] as f64 / n,
            r[9] as f64 / n,
            SWEEP_SETTLE_MS,
            r[6] as f64 / frames,
            r[7] as f64 / 1e3 / frames,
        );
        let l: Vec<u64> = FILL_LATE.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  fills of upload memory that met flights' writes when their submission began, per frame \
             (on: {}): {:.1}; done on the card in their list's prelude {:.1} ({:.3} MB, in {:.1} \
             lists' preludes, each a barrier that waits for the work before it, the copies and a barrier for the \
             scratch); the others on the CPU after the flights they meet: before their list's steps {:.1} waits \
             ({:.1} ms), the rest found those flights landed by then",
            u8::from(fill_late()),
            l[3] as f64 / frames,
            l[0] as f64 / frames,
            l[4] as f64 / 1e6 / frames,
            l[5] as f64 / frames,
            l[1] as f64 / frames,
            l[2] as f64 / 1e3 / frames,
        );
        tracing::debug!(
            "  tables' constant views in the fed graphics heap, read in the heap view with no copy: {:.1} a frame",
            CONSTANTS_IN_PLACE.take(0) as f64 / frames,
        );
        let c: [f64; 12] = std::array::from_fn(|i| CARD_CONSTANTS.take(i) as f64 / frames);
        tracing::debug!(
            "  constant views of bytes in a buffer on the card, a frame: tables' views of what flights write {:.1} \
             bound where they are, {:.1} copied on the card for not lying on 256 bytes, {:.1} for the view's room; \
             of memory the GPU owns {:.1} bound where they are, {:.1} copied for not lying on 256 bytes, {:.1} for \
             the view's room; root views of memory the GPU owns not on 256 bytes, copied {:.1}; of the tables' \
             views not on 256 bytes of their host buffer, {:.1} at a title address on 256 bytes, {:.1} inside a \
             piece: {:.1} filled on the CPU from its system copy (no copy), and copied on the card {:.1} of a \
             piece a program was declared to write, {:.1} with no scratch memory (a copy on the card is three \
             legacy barrier calls and ends an open render pass)",
            c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[9], c[10], c[11],
        );
        let w: Vec<f64> = WIDE_REFRESH.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64).collect();
        let lw: Vec<f64> = crate::watch::LOCK_WAITS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64).collect();
        tracing::debug!(
            "the refreshes spread over threads per frame: {:.1} flushes, {:.1} ms of wall time, \
             {:.0} jobs (a copy each) of {:.1} ms in all (so {:.1} threads at once on average), the longest job of each \
             flush {:.1} ms summed, the submitting thread in jobs itself {:.1} ms (it stood {:.1} ms waiting for the \
             others); waits for the guards' lock {:.1} ms ({:.0} of 0.1 ms or more), for the write-watch journal's {:.1} \
             ms ({:.0}), all threads",
            w[0] / frames,
            w[1] / 1e3 / frames,
            w[2] / frames,
            w[3] / 1e3 / frames,
            w[3] / w[1].max(1.0),
            w[4] / 1e3 / frames,
            w[5] / 1e3 / frames,
            (w[1] - w[5]).max(0.0) / 1e3 / frames,
            lw[0] / 1e3 / frames,
            lw[2] / frames,
            lw[1] / 1e3 / frames,
            lw[3] / frames,
        );
        let p = crate::shadow::wide_stats().map(|v| v as f64);
        let notes = crate::stall::notes();
        tracing::debug!(
            "  the threads kept for work spread over threads, per frame: calls from the submitting side {:.1}, {:.1} ms \
             of wall time, {:.1} ms of it waiting for the kept threads after its own jobs; calls from the thread that \
             lands flights {:.1}, {:.1} ms, {:.1} ms waiting; jobs of another call run by a caller {:.1}; the stall \
             diagnostic's notes {:.0} and lock takers noted {:.0}",
            p[0] / frames,
            p[1] / 1e3 / frames,
            p[2] / 1e3 / frames,
            p[3] / frames,
            p[4] / 1e3 / frames,
            p[5] / 1e3 / frames,
            p[6] / frames,
            notes[0] as f64 / frames,
            notes[1] as f64 / frames,
        );
        let g = crate::shadow::gaps_stats().map(|v| v as f64);
        tracing::debug!(
            "  refreshes around ranges shaders of flights in the air may be writing, per frame: {:.0}, in {:.0} gaps",
            g[0] / frames,
            g[1] / frames,
        );
        let d = crate::shadow::snap_stats().map(|v| v as f64);
        tracing::debug!(
            "  shader-written ranges declared per frame: {:.0} declarations (their time: the phase \
             \"submission: shader-written ranges declared\"; {:.1} ms waiting for the copy's declared ranges' lock, {:.1} for the flights' counts', {:.1} for the snapshot's), each finding {:.1} \
             declared ranges and {:.1} flights' counted ranges in its copy on average; {:.0} found the snapshot's memory \
             without its lock, {:.1} snapshot buffers made ({:.1} ms); {:.1} MB noted for snapshots, taken in {:.1} \
             takings of {:.1} ms",
            d[0] / frames,
            d[2] / 1e3 / frames,
            d[3] / 1e3 / frames,
            d[4] / 1e3 / frames,
            d[1] / d[0].max(1.0),
            d[11] / d[0].max(1.0),
            d[12] / frames,
            d[6] / frames,
            d[7] / 1e3 / frames,
            d[10] / 1e6 / frames,
            d[8] / frames,
            d[9] / 1e3 / frames,
        );
        let k: Vec<[f64; 2]> = crate::safecopy::NOT_IN_PLACE
            .iter()
            .map(|r| [r[0].swap(0, Ordering::Relaxed) as f64 / frames, r[1].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames])
            .collect();
        tracing::debug!(
            "reads of title memory through the kernel per frame, by why not in place: into title memory {:.0} \
             ({:.1} MB), the runtime changing the mapping {:.0} ({:.1} MB), the guards' lock held {:.0} ({:.1} MB), view \
             memory not read-only by us now (open for writing, absent, an alias) {:.0} ({:.1} MB), memory the guards \
             do not keep (write-watched heaps, windows) {:.0} ({:.1} MB)",
            k[0][0], k[0][1], k[2][0], k[2][1], k[3][0], k[3][1], k[4][0], k[4][1], k[5][0], k[5][1],
        );
        let c: Vec<u64> = CARD_ORDER.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  done on the card in queue order instead of settling, per frame: title buffer copies whose bytes \
             flights write (on: {}) {:.1} ({:.3} MB; with {:.1} card copies of their bytes into other \
             copies over the destination that the submission refreshes after the copy), {:.1} left to the settle; \
             refreshes over bytes another copy's shaders write (on: {}) {:.1} followed by card \
             copies ({:.3} MB; {:.1} of them of copies not in the card's memory: windows), {:.1} left to the settle \
             (the first ones of each kind are said once, with why); {:.1} steps taken off the plan after the asking \
             (the title wrote their source under the flights' writes: copies, refreshes and fills), \
             and the waits that made {:.1} ms",
            u8::from(copy_late()),
            c[0] as f64 / frames,
            c[1] as f64 / 1e6 / frames,
            c[8] as f64 / frames,
            c[2] as f64 / frames,
            u8::from(refresh_late()),
            c[3] as f64 / frames,
            c[4] as f64 / 1e6 / frames,
            c[9] as f64 / frames,
            c[5] as f64 / frames,
            c[6] as f64 / frames,
            c[7] as f64 / 1e3 / frames,
        );
        let r: Vec<f64> = RECHECK.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "  steps taken off the plan after the asking, per frame, by why their source counted as written under \
             the flights' writes (not write-watched / the asking did not cover it / a 64 KiB page of it written \
             since the copy took it): title buffer copies {:.1} / {:.1} / {:.1}, refreshes (by piece) {:.1} / {:.1} / \
             {:.1}, fills {:.1} / {:.1} / {:.1}",
            r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7], r[8],
        );
        let f: Vec<u64> = READ_FIRST.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  the first blocked step of those settles, per frame: a fill of upload memory only one host copy's \
             shaders may write {:.1} (a copy on the card behind the flights could take it without the settle), \
             another fill {:.1}, a title buffer copy {:.1}, a read of ours {:.1}, a refresh of a copy over bytes \
             another copy's shaders write {:.1}, a step that may write title memory {:.1}; it read {:.3} MB on \
             average, and met {:.1} MB of declared shader writes",
            f[0] as f64 / frames,
            f[1] as f64 / frames,
            f[2] as f64 / frames,
            f[3] as f64 / frames,
            f[4] as f64 / frames,
            f[5] as f64 / frames,
            f[6] as f64 / 1e6 / n,
            f[7] as f64 / 1e6 / n,
        );
    }
    {
        let r: Vec<f64> = RELAY_STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "the relay per frame: {:.1} flights landed in {:.1} landings by the thread that copies back, \
             beside the submitting thread; that thread waited {:.1} ms for the card with nothing to land and {:.1} ms for \
             fetches of card copies' pieces, and was {:.1} ms landing in all (the frame line's \"copying back\" is its time; \
             \"settles\" above are waits of other threads for it)",
            r[1],
            r[0],
            r[2] / 1000.0,
            r[3] / 1000.0,
            r[4] / 1000.0,
        );
        if inflight_fetch() {
            let i: Vec<f64> = INFLIGHT_STATS.iter().map(|i| i.swap(0, Ordering::Relaxed) as f64 / frames).collect();
            tracing::debug!(
                "card copies' pieces fetched inside their flights per frame: {:.1} pieces \
                 ({:.2} MB) merged with no fetch of their own; {:.1} landings fetched after their flight (the wait above), {:.1} of \
                 them because a flight's pieces overflowed the slots",
                i[0],
                i[1] / (1 << 20) as f64,
                i[3],
                i[2],
            );
        }
    }
    {
        let [pages, runs, bytes] = crate::shadow::merged_stats().map(|n| n as f64 / frames);
        tracing::debug!(
            "title bytes put in under flights' shader writes per frame: {pages:.0} pages looked at, \
             {runs:.0} changed runs, {:.2} MB",
            bytes / (1 << 20) as f64
        );
    }
}

/// The ranges the shaders of `runs` may write, per host copy, as declared.
/// One list's lock at a time: a submission may name a list twice.
fn declared_writes(runs: &[&HostList]) -> Vec<Declared> {
    let mut back: Vec<Declared> = Vec::new();
    let mut add = |shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize| {
        let range = (address, address + len);
        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
            Some((_, ranges)) => {
                if !ranges.contains(&range) {
                    ranges.push(range);
                }
            }
            None => back.push((shadow.clone(), vec![range])),
        }
    };
    for list in runs {
        for step in &list.deferred_expanded().copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                add(shadow, *address, *len);
            }
        }
        // What the list's card copies write ([`copy_late`]).
        for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            add(shadow, *address, *len);
        }
    }
    back
}

/// After `list` has run: the texels its read-backs copied into host
/// buffers of ours go to the title's memory (`HostList::defer_read_back`).
///
/// A submission that is waited for did this itself. One sent ahead
/// ([`late`]) did not, at any stage: the flights' lists were settled
/// without it, so the title read a buffer nobody wrote, as before read-backs
/// were made (the exposure metering's two small float targets, every frame).
fn read_backs(list: &HostList) {
    // Diagnostics: the constants the list read in the heap view, against
    // what they held at its submission.
    #[cfg(feature = "diagnostics")]
    list.deferred().heap_constants.compare();
    let texture_backs = std::mem::take(&mut list.deferred().texture_backs);
    if !texture_backs.is_empty() {
        crate::copyback::ran(texture_backs);
    }
    let readback_backs = std::mem::take(&mut list.deferred().readback_backs);
    if !readback_backs.is_empty() {
        crate::copyback::readbacks::land(readback_backs);
    }
    for (buffer, at, [row, rows, pitch]) in &list.deferred().backs {
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of ours, written by the list that has
        // run; the title's destination holds every row (checked when the
        // copy was recorded).
        unsafe {
            if buffer.Map(0, None, Some(&mut data)).is_ok() && !data.is_null() {
                let from = data.cast::<u8>().cast_const();
                for line in 0..*rows {
                    std::ptr::copy_nonoverlapping(from.add(line * row.next_multiple_of(256)), (*at as *mut u8).add(line * pitch), *row);
                }
                buffer.Unmap(0, None);
            }
        }
    }
}

/// After the card ran what declared `back`: what shaders wrote there goes
/// into title memory, and the ranges are done with.
fn hand_back(back: &[Declared]) {
    let _zone = larp_tracy::zone!("hand back what shaders wrote");
    // Every range first (the pieces that differ, found on several threads),
    // then the merges, in order. Each byte compared once: the world
    // declares dozens of views of its 174 MB heap that overlap almost
    // entirely, and comparing every one whole was gigabytes a frame
    // (0.3-0.5 s) for the few MB shaders wrote. Only ranges that overlap or
    // touch are joined: what lies between two was not given to shaders
    // (the snapshot does not hold it).
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            // Done before (`Host::card_back`).
            continue;
        }
        let mut sorted = declared.clone();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    #[cfg(feature = "diagnostics")]
    let scanning = std::time::Instant::now();
    let found = crate::shadow::find_all(&work);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    for ((shadow, from, to), found) in work.iter().zip(found) {
        let written = shadow.copy_back_with(*from, to - from, found);
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::compared(*from, to - from, written);
    }
    for (shadow, declared) in back {
        shadow.copy_back_done(declared);
    }
}

impl Host {
    /// Whether the host runs mesh shaders at shader model 6.6 (translated
    /// mesh shaders need both); logged once.
    pub(crate) fn mesh_shaders(&self) -> bool {
        static MESH: OnceLock<bool> = OnceLock::new();
        *MESH.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            // SAFETY: each query writes its own structure of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS7,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
                    && self
                        .device
                        .CheckFeatureSupport(
                            D3D12_FEATURE_SHADER_MODEL,
                            (&raw mut model).cast(),
                            size_of_val(&model) as u32,
                        )
                        .is_ok()
            };
            let mesh = ok
                && options.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
                && model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
            tracing::info!(supported = mesh, "host device: mesh shaders");
            mesh
        })
    }

    /// The host device as `ID3D12Device10` if it reports relaxed format
    /// casting (`D3D12_OPTIONS12.RelaxedFormatCastingSupported`): what makes
    /// a texture castable to formats outside its family
    /// (`crate::formatviews`); with the answer and whether the device has
    /// that interface. Asked once.
    pub(crate) fn format_casting(&self) -> (Option<&'static ID3D12Device10>, bool, bool) {
        static CASTING: OnceLock<(Option<ID3D12Device10>, bool, bool)> = OnceLock::new();
        let (device, relaxed, device10) = CASTING.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS12,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let relaxed = ok && options.RelaxedFormatCastingSupported.as_bool();
            let device = self.device.cast::<ID3D12Device10>().ok();
            let device10 = device.is_some();
            (device.filter(|_| relaxed), relaxed, device10)
        });
        (device.as_ref(), *relaxed, *device10)
    }

    /// The host device as `ID3D12Device10`, whose creation calls take a
    /// texture's first layout (`crate::resource` `host_texture`).
    pub(crate) fn device10(&self) -> Option<&'static ID3D12Device10> {
        static DEVICE: OnceLock<Option<ID3D12Device10>> = OnceLock::new();
        DEVICE.get_or_init(|| self.device.cast().ok()).as_ref()
    }

    /// Whether the host GPU supports the depth bounds test; logged once.
    pub(crate) fn depth_bounds(&self) -> bool {
        static BOUNDS: OnceLock<bool> = OnceLock::new();
        *BOUNDS.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS2,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.DepthBoundsTestSupported.as_bool();
            tracing::info!(supported, "host device: depth bounds test");
            supported
        })
    }

    /// A new list, open for recording on one of this thread's allocators.
    #[track_caller]
    pub(crate) fn new_list(&self) -> windows::core::Result<HostList> {
        self.counted_list(true, false)
    }

    /// [`Host::new_list`], a compute list for `compute`
    /// (`crate::queues::compute_list`).
    #[track_caller]
    pub(crate) fn new_list_of(&self, compute: bool) -> windows::core::Result<HostList> {
        self.counted_list(true, compute)
    }

    /// [`Host::new_closed_list`], a compute list for `compute`.
    #[track_caller]
    pub(crate) fn new_closed_list_of(&self, compute: bool) -> windows::core::Result<HostList> {
        self.counted_list(false, compute)
    }

    /// A new list, closed and on no allocator, as one given back is
    /// ([`HostList::release`]): [`HostList::reset`] opens it.
    #[track_caller]
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) fn new_closed_list(&self) -> windows::core::Result<HostList> {
        self.counted_list(false, false)
    }

    #[track_caller]
    fn counted_list(&self, open: bool, compute: bool) -> windows::core::Result<HostList> {
        crate::made::at("host list", 0);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let before = private_bytes();
        let list = self.make_list(open, compute);
        LISTS[0].fetch_add(1, Ordering::Relaxed);
        // (May shrink while a list is made, on another thread's account:
        // added as it is, the sum is what counts.)
        #[cfg(feature = "diagnostics")]
        LISTS[2].fetch_add(private_bytes().wrapping_sub(before), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::HostLists, 1);
            add(C::HostListNs, started.elapsed().as_nanos() as u64);
        }
        list
    }

    /// An allocator and a closed list of their own, for the card copies'
    /// lists ([`CardWork`], [`RelayFetch`]): sent and waited for on threads
    /// of their own, they keep their allocators.
    #[track_caller]
    fn own_pair(&self) -> Option<Prelude> {
        crate::made::at("allocator and list", 0);
        // SAFETY: plain object creation.
        let made: windows::core::Result<Prelude> = unsafe {
            (|| {
                let allocator: ID3D12CommandAllocator =
                    self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList =
                    self.device
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.Close()?;
                Ok((allocator, list))
            })()
        };
        match made {
            Ok(pair) => Some(pair),
            Err(e) => {
                tracing::warn!(error = %e, "copies in the card's memory: no allocator and list");
                None
            }
        }
    }

    /// A closed list of `kind` (`crate::allocators`) on no allocator, for a
    /// list of ours opened on the allocators of the thread that records it
    /// (preludes, lists behind, the sends ahead of a submission).
    #[track_caller]
    fn closed_list(&self, kind: usize) -> Option<ID3D12GraphicsCommandList> {
        crate::made::at(if kind == crate::allocators::COPY { "copy list" } else { "list" }, 0);
        match crate::allocators::closed_list(kind, &self.device) {
            Ok(list) => Some(list),
            Err(e) => {
                tracing::warn!(error = %e, "host lists: no list of our own");
                None
            }
        }
    }

    /// [`Host::closed_list`] for a host list's prelude or list behind,
    /// counted as a prelude ([`LISTS`]).
    #[track_caller]
    fn prelude_list(&self, kind: usize) -> Option<ID3D12GraphicsCommandList> {
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        self.closed_list(kind)
    }

    /// A host list, open on one of this thread's allocators or closed on
    /// none.
    fn make_list(&self, open: bool, compute: bool) -> windows::core::Result<HostList> {
        let _zone = larp_tracy::zone!("host list made");
        let kind = if compute { crate::allocators::COMPUTE } else { crate::allocators::DIRECT };
        let (lease, list) = if open {
            let (lease, list) = crate::allocators::create(kind, &self.device)?;
            (Some(lease), list)
        } else {
            (None, crate::allocators::closed_list(kind, &self.device)?)
        };
        {
            let prelude = OnceLock::new();
            #[cfg(feature = "diagnostics")]
            crate::passes::watch(&list);
            let list7 = list.cast::<ID3D12GraphicsCommandList7>()?;
            Ok(HostList {
                list,
                list7,
                compute,
                deferred: Mutex::default(),
                held_lately: Default::default(),
                scratch: Mutex::default(),
                words: Mutex::default(),
                scratch_turns: AtomicU32::new(0),
                named: Mutex::default(),
                entries: Mutex::default(),
                away: Mutex::default(),
                twins: Mutex::default(),
                pass_state: std::sync::atomic::AtomicBool::new(false),
                uses_changed: std::sync::atomic::AtomicU64::new(0),
                texture_writes: std::sync::atomic::AtomicU64::new(0),
                prelude,
                behind: OnceLock::new(),
                leases: Mutex::new([lease, None, None]),
                pipelines: Mutex::default(),
                shared_uses: Mutex::default(),
                budget: OnceLock::new(),
                card_budget: OnceLock::new(),
                indirect_args: Mutex::default(),
                card_constants: Mutex::default(),
                card_reads: Mutex::default(),
                rt_read: std::sync::atomic::AtomicBool::new(false),
                rt_write: std::sync::atomic::AtomicBool::new(false),
                repeat: std::sync::atomic::AtomicU8::new(0),
                hudless: std::sync::atomic::AtomicU64::new(0),
                card_fills: Mutex::default(),
                card_declared: Mutex::default(),
                card_closed: Mutex::default(),
                ahead: std::sync::atomic::AtomicBool::new(false),
                id: std::sync::atomic::AtomicU64::new(fresh_id()),
                refresh_epoch: std::sync::atomic::AtomicU64::new(0),
                picks: std::sync::atomic::AtomicBool::new(false),
                _alive: Counted::new(),
                queries: crate::query::OnList::default(),
                zones: crate::cardzones::OnList::default(),
                draw_counts: crate::draw::ListDrawCounts::new(),
                feed: crate::meshvs::feed::OnList::default(),
                notes: Mutex::default(),
                #[cfg(feature = "diagnostics")]
                stamps: OnceLock::new(),
                #[cfg(feature = "diagnostics")]
                barrier_marks: Mutex::default(),
            })
        }
    }

    /// The card's clock ([`CARD_CLOCK_US`]), made at the first send.
    fn card_clock(&self) -> Option<&'static CardClock> {
        static CLOCK: OnceLock<Option<CardClock>> = OnceLock::new();
        static WATCH: std::sync::Once = std::sync::Once::new();
        let clock = CLOCK
            .get_or_init(|| {
                // SAFETY: plain fences on our device.
                let fence = || unsafe { self.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok();
                let now = std::time::Instant::now();
                Some(CardClock {
                    fences: [fence()?, fence()?],
                    host: self.fences.clone(),
                    state: Mutex::new(ClockState {
                        sent: [0; 2],
                        idle: [Some(now); 2],
                        none: None,
                        waits: Default::default(),
                        held: [None; 2],
                        both: None,
                    }),
                    sent: [std::sync::Condvar::new(), std::sync::Condvar::new()],
                    waits: [std::sync::Condvar::new(), std::sync::Condvar::new()],
                })
            })
            .as_ref()?;
        WATCH.call_once(|| {
            for queue in [crate::queues::GRAPHICS, crate::queues::COMPUTE] {
                let name = format!("larp-card-clock-{}", crate::queues::name(queue));
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_watch(clock, queue)) {
                    tracing::warn!(error = %e, "card's clock: no thread; its idle times stay 0");
                }
                let name = format!("larp-card-clock-{}-held", crate::queues::name(queue));
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_held(clock, queue)) {
                    tracing::warn!(error = %e, "card's clock: no thread; its held times stay 0");
                }
            }
        });
        Some(clock)
    }

    /// A list for the sends ahead of a submission ([`Host::small_send`]
    /// and the others), open on one of this thread's allocators: one whose
    /// submission has finished, or a new one. [`keep_small`] keeps it once
    /// it is closed and sent.
    fn small_list(&self) -> Option<Small> {
        self.small_list_of(false)
    }

    /// [`Host::small_list`], a compute list for `compute` (for a
    /// submission to the compute host queue, `crate::queues::real_compute`).
    fn small_list_of(&self, compute: bool) -> Option<Small> {
        let kind = if compute { crate::allocators::COMPUTE } else { crate::allocators::DIRECT };
        let want = if compute { D3D12_COMMAND_LIST_TYPE_COMPUTE } else { D3D12_COMMAND_LIST_TYPE_DIRECT };
        let finished = FINISHED.load(Ordering::Acquire);
        let (kept, held) = {
            let mut pool = SMALL_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            // Those whose submission has finished give their allocators back.
            for (_, lease, ..) in pool.iter_mut().filter(|(n, ..)| *n <= finished) {
                *lease = None;
            }
            // SAFETY: a plain query of our list.
            match pool.iter().position(|(n, _, list, _)| *n <= finished && unsafe { list.GetType() } == want) {
                Some(i) => {
                    let (_, _, list, held) = pool.swap_remove(i);
                    (Some(list), held)
                }
                None => (None, Vec::new()),
            }
        };
        if !held.is_empty() {
            offload_drop(held);
        }
        let list = match kept {
            Some(list) => list,
            None => self.closed_list(kind)?,
        };
        match crate::submitzones::host(|| crate::allocators::open(kind, &list)) {
            Ok(lease) => Some((lease, list)),
            Err(e) => {
                tracing::warn!(error = %e, "submissions: a list sent ahead of one did not open");
                None
            }
        }
    }

    /// A list of ours with the title's wait for earlier work as
    /// `crate::barriers::sync_wait` records it, for a title list submitted
    /// again with no reset since ([`Repeat`]): one of the small lists, kept
    /// until submission `number` has finished, so that no list is sent
    /// again while it may be on the card. `None` where no list could be
    /// had, the wait not be recorded or the list not be closed.
    fn sync_list(&self, number: u64, compute: bool) -> Option<ID3D12CommandList> {
        let (lease, list) = self.small_list_of(compute)?;
        crate::cardzones::layer(&list, false, "layer: title's waits for earlier work, recorded again");
        let recorded = crate::barriers::sync_on(&list).is_ok();
        // (A list not sent is not closed for the card's times: they are
        // not read.)
        if recorded {
            crate::cardzones::layer_close(&list);
        }
        // SAFETY: an open list of ours; closed also where nothing was
        // recorded, as a list kept is.
        let closed = unsafe { list.Close() }.is_ok();
        let out = if recorded && closed { list.cast().ok() } else { None };
        keep_small(number, (lease, list), Vec::new());
        out
    }

    /// Ahead of submission `number`'s lists, and of the card's other copies
    /// ([`Host::card_before`]): the bytes of taken buffers of the
    /// write-combined heap and of buffer objects waiting to go up to their
    /// copies (`crate::shadow::owned_sends`, `crate::wcheap`,
    /// `crate::bufobj`).
    ///
    /// Buffer objects' and taken buffers' go to the copy queue
    /// ([`Host::copy_send`]), in the order they were taken, and order
    /// neither host queue: every host submission from this one on goes
    /// behind them ([`Host::behind_copies`]). Each was taken at the title's
    /// event for its bytes (a write lock's close, initial data, a use under
    /// an open lock), into a buffer of its own in the card's memory. On the
    /// console a CPU write there is seen by all GPU work that has not run, so
    /// the title itself keeps lists still to run from depending on those
    /// bytes as they were: a buffer object no shader writes (it leaves the
    /// class otherwise), and a taken ring member is written by the CPU again
    /// only once the lists of its last use are behind the title's latency
    /// limit, their async work joined to the graphics queue.
    /// Nothing the layer's own work in a list does reads or writes
    /// these copies (their shader writes are not declared, compared or
    /// copied back).
    ///
    /// A readback object's (`crate::copyback`) stays on the graphics queue
    /// behind every compute flight the card may still run: the layer copies
    /// it back behind its writers, and no rule of the title's read so far
    /// orders a CPU write into it against that.
    /// Sends non-readback taken-buffer/buffer-object uploads on the COPY queue
    /// and returns any pending readback-object uploads for
    /// [`Host::send_readback_owned`] (larpcity/larp #2253).
    fn small_send(&self, number: u64) -> Vec<crate::shadow::OwnedSend> {
        let _zone = larp_tracy::zone!("small_send");
        let owned = if crate::shadow::owned_sends_waiting() { crate::shadow::owned_sends(number) } else { Vec::new() };
        if owned.is_empty() {
            return Vec::new();
        }
        let (owned, up): (Vec<_>, Vec<_>) = owned.into_iter().partition(|send| send.copy.readback().is_some());
        if !up.is_empty() {
            let copies: Vec<CopyUp> = up
                .iter()
                .map(|send| CopyUp {
                    class: if send.copy.uploaded() { CopyClass::Object } else { CopyClass::Taken },
                    to: send.copy.buffer.clone(),
                    from: send.upload.clone(),
                    offset: send.offset,
                    at: send.at,
                    len: send.len,
                })
                .collect();
            self.copy_send(number, &copies);
            // Until this submission has finished (it is counted started),
            // whose queue runs behind the copies: the copies they go into,
            // and the upload buffers of their own (an arena's piece is kept
            // by its arena until then).
            for send in up {
                if send.own_buffer() {
                    retire(send.upload);
                }
                retire(send.copy);
            }
        }
        owned
    }

    /// Submits pending readback-object uploads on the GRAPHICS queue behind
    /// prior compute flights and after `texture_send`, preserving graphics
    /// queue ordering relative to mip/texture uploads (larpcity/larp #2253).
    fn send_readback_owned(&self, number: u64, owned: Vec<crate::shadow::OwnedSend>) {
        if owned.is_empty() {
            return;
        }
        self.graphics_send(crate::queues::SEND_READBACK, |t| owned.iter().any(|send| t.names(std::sync::Arc::as_ptr(&send.copy) as usize)));
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list to send readback objects' bytes up"));
        };
        crate::cardzones::layer(&list, true, "layer: readback objects' bytes up");
        // SAFETY: the list's last submission finished; live buffers (held
        // with the list until this one has).
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                // What shaders of submissions before wrote, first.
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
                // In the order they were made: a later one holds later bytes.
                for send in &owned {
                    list.CopyBufferRegion(&send.copy.buffer, send.at, &send.upload, send.offset, send.len);
                    crate::linkbytes::add(crate::linkbytes::Kind::ReadbackObjectsUp, send.len);
                }
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    self.helper_execute(&[Some(list.cast()?)]);
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("readback objects' bytes could not be sent up ({e})"));
        }
        self.helper_card_sent();
        let mut held: Vec<std::sync::Arc<crate::shadow::Shadow>> = Vec::new();
        for send in owned {
            // Until this submission has finished (it is counted started);
            // an arena's piece is kept by its arena until then.
            if send.own_buffer() {
                retire(send.upload);
            }
            held.push(send.copy);
        }
        keep_small(number, (lease, list), held);
    }

    /// A list of the copy queue's for [`Host::copy_send`], open on one of
    /// this thread's copy allocators: one whose submission has finished, or
    /// a new one. [`keep_copy`] keeps it once it is closed and sent.
    fn copy_list(&self) -> Option<Small> {
        let finished = FINISHED.load(Ordering::Acquire);
        let kept = {
            let mut pool = COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            // Those whose submission has finished give their allocators back.
            for (_, lease, _) in pool.iter_mut().filter(|(n, ..)| *n <= finished) {
                *lease = None;
            }
            pool.iter().position(|(n, ..)| *n <= finished).map(|i| pool.swap_remove(i).2)
        };
        let list = match kept {
            Some(list) => list,
            None => self.closed_list(crate::allocators::COPY)?,
        };
        match crate::submitzones::host(|| crate::allocators::open(crate::allocators::COPY, &list)) {
            Ok(lease) => Some((lease, list)),
            Err(e) => {
                tracing::warn!(error = %e, "copy queue: no list");
                None
            }
        }
    }

    /// Ahead of submission `number`'s lists, under the submission lock:
    /// `copies` go to the copy queue in the order given, which is the order
    /// their bytes were taken ([`copy_runs`]: a copy all of whose bytes
    /// later ones write is left out; each run is a list of its own and an
    /// `ExecuteCommandLists` call of its own, in order, its copies writing no
    /// byte another copy of the run writes; a byte two runs write is written
    /// by the later run last, the calls finishing in order on the queue).
    /// The copy queue's fence is signalled behind them where the next host
    /// submission's queue goes behind them ([`Host::behind_copies`]), so
    /// that one submission's sends of every class take one signal. The lists
    /// are used again once submission `number` has finished; what they read
    /// and write (the upload buffers and the destinations) is the caller's
    /// to keep until then.
    /// Copies surviving textures out of a superseded alias pool heap into
    /// their fresh committed replacements on the graphics queue (larpcity/larp #2634).
    pub(crate) fn copy_migrated_textures(
        &self,
        pairs: &[(
            std::sync::Arc<crate::resource::HostTexture>,
            ID3D12Resource,
            Vec<([u32; 6], u32)>,
        )],
    ) -> bool {
        if pairs.is_empty() {
            return true;
        }
        let number = STARTED.fetch_add(1, Ordering::AcqRel) + 1;
        let Some((lease, list)) = self.small_list() else {
            return false;
        };
        let mut to_copy = Vec::new();
        let mut after_copy = Vec::new();
        for (old_host, new_tex, layouts) in pairs {
            let (there, back) = crate::barriers::bracket(old_host, crate::barriers::ACCESS_COPY_SOURCE);
            to_copy.extend(there);
            after_copy.extend(back);
            for &(sub, layout) in layouts {
                if layout != crate::barriers::LAYOUT_COPY_DEST {
                    let [_, from_dest] =
                        crate::barriers::around(new_tex, sub, layout, crate::barriers::ACCESS_COPY_DEST);
                    after_copy.push(from_dest);
                }
            }
        }
        self.graphics_send(crate::queues::SEND_EVENT_TEXTURES, |_| false);
        self.behind_copies(crate::queues::GRAPHICS);
        // SAFETY: `list` is fresh from `small_list()`; all source/destination
        // textures are kept alive until `number` finishes via `keep_small` / `retire`.
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                crate::barriers::record_textures(&list, &to_copy);
                for (old_host, new_tex, _) in pairs {
                    list.CopyResource(new_tex, &old_host.texture);
                }
                crate::barriers::record_textures(&list, &after_copy);
                list.Close()?;
                crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                Ok(())
            })()
        };
        if let Err(e) = sent {
            tracing::warn!(error = %e, "alias pool: failed to copy migrated textures");
            return false;
        }
        keep_small(number, (lease, list), Vec::new());
        for (old_host, new_tex, _) in pairs {
            retire(old_host.texture.clone());
            retire(new_tex.clone());
        }
        self.card_sent(crate::queues::GRAPHICS);
        true
    }

    /// Uploads dirty staged address-directory entries on the GPU copy queue
    /// before executing `runs` (non-ReBAR fallback only; no-op on ReBAR PCs).
    /// Waits the copy queue on prior reader fences (GPU-side, never blocking
    /// the submit thread) before overwriting, then relies on `behind_copies`
    /// right below to order the consuming queue behind the uploaded entries.
    fn stage_memory_directories(
        &self,
        runs: &[&HostList],
        number: u64,
    ) -> Vec<std::sync::Arc<crate::memory::StagedDirectory>> {
        let mut directories = Vec::new();
        if !crate::memory::staging_active() {
            return directories;
        }
        for list in runs {
            for directory in &list.deferred().staged_directories {
                if !directories.iter().any(|other| std::sync::Arc::ptr_eq(other, directory)) {
                    directories.push(directory.clone());
                }
            }
        }
        for directory in &directories {
            let Some(upload) = directory.prepare(self) else { continue };
            for (fence, value) in self.fences.iter().zip(upload.readers) {
                // A wait may go on the copy queue (`feedscatter`).
                feedscatter::PUT.fetch_add(1, Ordering::Relaxed);
                // SAFETY: live copy queue and per-queue fences; each `value`
                // was signalled by an earlier submission.
                if value != 0
                    && unsafe { fence.GetCompletedValue() } < value
                    && let Err(e) = unsafe { self.copy_queue.Wait(fence, value) }
                {
                    fail(format_args!(
                        "title memory by address: copy queue could not wait for directory readers ({e})"
                    ));
                }
            }
            let copies: Vec<CopyUp> = upload
                .spans
                .iter()
                .map(|span| CopyUp {
                    class: CopyClass::Directory,
                    to: directory.buffer.clone(),
                    from: upload.buffer.clone(),
                    at: span.to,
                    offset: span.from,
                    len: span.len,
                })
                .collect();
            self.copy_send(number, &copies);
            drop(copies);
            retire(upload.buffer);
        }
        directories
    }

    pub(crate) fn copy_send(&self, number: u64, copies: &[CopyUp]) {
        let _zone = larp_tracy::zone!("copy_send");
        if copies.is_empty() {
            return;
        }
        if copy_batch() {
            self.copy_send_batched(number, copies);
            return;
        }
        let planning = crate::submitzones::mark();
        let runs = copy_runs(copies);
        let join = heap_send_join();
        crate::submitzones::add(crate::submitzones::Place::CopyPlan, planning);
        if !join {
            crate::submitzones::runs_of(runs.iter().map(Vec::len));
        }
        let recording = crate::submitzones::mark();
        let mut joined_lens: Vec<usize> = if join { Vec::with_capacity(runs.len()) } else { Vec::new() };
        thread_local! {
            static JOINED_SCRATCH: std::cell::RefCell<Vec<JoinedCopy>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        for run in runs {
            if join {
                JOINED_SCRATCH.with(|cell| {
                    let mut joined = cell.borrow_mut();
                    join_copy_run(
                        &run,
                        |i| {
                            let c = &copies[i];
                            (c.to.as_raw() as usize, c.at, c.from.as_raw() as usize, c.offset, c.len, c.class as u8)
                        },
                        &mut joined,
                    );
                    if joined.is_empty() {
                        return;
                    }
                    joined_lens.push(joined.len());
                    let Some((lease, list)) = self.copy_list() else {
                        fail(format_args!("no list for the copy queue"));
                    };
                    // SAFETY: the list's last submission finished; live buffers (the
                    // caller keeps them until this one has); every joined copy covers
                    // contiguous sub-ranges of the same `from` and `to` buffers within
                    // one pairwise-disjoint run.
                    let sent = unsafe {
                        crate::submitzones::host(|| -> windows::core::Result<()> {
                            let calls = crate::submitzones::mark();
                            for c in joined.iter() {
                                let base = &copies[c.first];
                                list.CopyBufferRegion(&base.to, c.at, &base.from, c.offset, c.len);
                            }
                            crate::submitzones::add(crate::submitzones::Place::CopyCalls, calls);
                            let close = crate::submitzones::mark();
                            list.Close()?;
                            crate::submitzones::add(crate::submitzones::Place::CopyClose, close);
                            let execute = crate::submitzones::mark();
                            crate::asyncres::execute(&self.copy_queue, &[Some(list.cast()?)]);
                            crate::submitzones::add(crate::submitzones::Place::CopyExecute, execute);
                            Ok(())
                        })
                    };
                    if let Err(e) = sent {
                        fail(format_args!("copies could not be sent on the copy queue ({e})"));
                    }
                    keep_copy(number, (lease, list));
                    for c in joined.iter() {
                        COPY_COUNTS[2 * c.class as usize].fetch_add(1, Ordering::Relaxed);
                        COPY_COUNTS[2 * c.class as usize + 1].fetch_add(c.len, Ordering::Relaxed);
                        link_copy(copies[c.first].class, c.len);
                    }
                    COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
                    COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
                    feedscatter::PUT.fetch_add(1, Ordering::Relaxed);
                    if joined.capacity().saturating_mul(std::mem::size_of::<JoinedCopy>()) > KEEP_BYTES {
                        joined.clear();
                        joined.shrink_to_fit();
                    }
                });
                continue;
            }
            let Some((lease, list)) = self.copy_list() else {
                fail(format_args!("no list for the copy queue"));
            };
            // SAFETY: the list's last submission finished; live buffers (the
            // caller keeps them until this one has).
            let sent = unsafe {
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    for copy in run.iter().map(|&i| &copies[i]) {
                        list.CopyBufferRegion(&copy.to, copy.at, &copy.from, copy.offset, copy.len);
                    }
                    list.Close()?;
                    crate::asyncres::execute(&self.copy_queue, &[Some(list.cast()?)]);
                    Ok(())
                })
            };
            if let Err(e) = sent {
                fail(format_args!("copies could not be sent on the copy queue ({e})"));
            }
            keep_copy(number, (lease, list));
            for copy in run.iter().map(|&i| &copies[i]) {
                COPY_COUNTS[2 * copy.class as usize].fetch_add(1, Ordering::Relaxed);
                COPY_COUNTS[2 * copy.class as usize + 1].fetch_add(copy.len, Ordering::Relaxed);
                link_copy(copy.class, copy.len);
            }
            COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
            COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
            feedscatter::PUT.fetch_add(1, Ordering::Relaxed);
        }
        if join {
            crate::submitzones::runs_of(joined_lens.into_iter());
        }
        crate::submitzones::add(crate::submitzones::Place::CopyRecord, recording);
    }

    /// [`Host::copy_send`] with `LARP_OPT_COPY_BATCH=1` ([`copy_batch`]): the
    /// copies go into the copy queue's open list ([`OPEN_COPIES`]), each run
    /// of [`copy_runs`] (and each call's first) behind a global barrier that
    /// orders copy writes, joined as before ([`heap_send_join`]); the list
    /// is closed and sent once, where the copy queue's fence is next
    /// signalled ([`Host::signal_copies`]), which every reader of the copies
    /// goes behind.
    fn copy_send_batched(&self, number: u64, copies: &[CopyUp]) {
        let planning = crate::submitzones::mark();
        let runs = copy_runs(copies);
        let join = heap_send_join();
        crate::submitzones::add(crate::submitzones::Place::CopyPlan, planning);
        let recording = crate::submitzones::mark();
        let mut lens: Vec<usize> = Vec::with_capacity(runs.len());
        let mut joined: Vec<JoinedCopy> = Vec::new();
        let mut open = OPEN_COPIES.lock().unwrap_or_else(|e| e.into_inner());
        for run in runs {
            joined.clear();
            if join {
                join_copy_run(
                    &run,
                    |i| {
                        let c = &copies[i];
                        (c.to.as_raw() as usize, c.at, c.from.as_raw() as usize, c.offset, c.len, c.class as u8)
                    },
                    &mut joined,
                );
            } else {
                joined.extend(run.iter().map(|&i| {
                    let c = &copies[i];
                    JoinedCopy {
                        first: i,
                        to_id: c.to.as_raw() as usize,
                        from_id: c.from.as_raw() as usize,
                        at: c.at,
                        offset: c.offset,
                        len: c.len,
                        class: c.class as u8,
                    }
                }));
            }
            if joined.is_empty() {
                continue;
            }
            lens.push(joined.len());
            let batch = match open.as_mut() {
                Some(batch) => {
                    // SAFETY: the batch's open copy list.
                    unsafe { batch.list7.Barrier(&[copy_phase_barrier_group(&COPY_PHASE_BARRIER)]) };
                    COPY_BATCH_COUNTS[1].fetch_add(1, Ordering::Relaxed);
                    batch
                }
                None => {
                    let Some(small) = self.copy_list() else {
                        fail(format_args!("no list for the copy queue"));
                    };
                    let Ok(list7) = small.1.cast::<ID3D12GraphicsCommandList7>() else {
                        fail(format_args!("the copy queue's list is no ID3D12GraphicsCommandList7"));
                    };
                    open.insert(OpenCopies { small, list7, number })
                }
            };
            batch.number = batch.number.max(number);
            let calls = crate::submitzones::mark();
            for c in joined.iter() {
                let base = &copies[c.first];
                // SAFETY: the batch's open list; live buffers (the caller
                // keeps them until submission `number` has finished, which
                // goes behind the copy queue's next signal, where the list is
                // sent); a joined copy covers contiguous ranges of one `from`
                // and one `to` within one pairwise-disjoint run.
                unsafe { batch.small.1.CopyBufferRegion(&base.to, c.at, &base.from, c.offset, c.len) };
                COPY_COUNTS[2 * base.class as usize].fetch_add(1, Ordering::Relaxed);
                COPY_COUNTS[2 * base.class as usize + 1].fetch_add(c.len, Ordering::Relaxed);
                link_copy(base.class, c.len);
            }
            crate::submitzones::add(crate::submitzones::Place::CopyCalls, calls);
            COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
            feedscatter::PUT.fetch_add(1, Ordering::Relaxed);
        }
        drop(open);
        crate::submitzones::runs_of(lens.into_iter());
        crate::submitzones::add(crate::submitzones::Place::CopyRecord, recording);
    }

    /// The copy queue's open list of `LARP_OPT_COPY_BATCH=1`
    /// ([`Host::copy_send_batched`]) closed and sent, if there is one.
    fn copy_batch_send(&self) {
        let Some(OpenCopies { small, list7, number }) =
            OPEN_COPIES.lock().unwrap_or_else(|e| e.into_inner()).take()
        else {
            return;
        };
        drop(list7);
        let (lease, list) = small;
        // SAFETY: the open copy list, recorded under [`OPEN_COPIES`]; its
        // buffers live until submission `number` has finished.
        let sent = unsafe {
            crate::submitzones::host(|| -> windows::core::Result<()> {
                let close = crate::submitzones::mark();
                list.Close()?;
                crate::submitzones::add(crate::submitzones::Place::CopyClose, close);
                let execute = crate::submitzones::mark();
                crate::asyncres::execute(&self.copy_queue, &[Some(list.cast()?)]);
                crate::submitzones::add(crate::submitzones::Place::CopyExecute, execute);
                Ok(())
            })
        };
        if let Err(e) = sent {
            fail(format_args!("copies could not be sent on the copy queue ({e})"));
        }
        keep_copy(number, (lease, list));
        COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
        COPY_BATCH_COUNTS[0].fetch_add(1, Ordering::Relaxed);
        // (Sent: the signal that follows is behind them, even where a copy
        // recorded meanwhile took the flag first.)
        COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
    }

    /// Host queue `queue` runs nothing sent to it from here on before the
    /// copy queue has run everything sent to it so far ([`Host::copy_send`]):
    /// the copy queue's fence signalled behind what it was sent since its
    /// last signal, and a wait on the queue for that value, unless the
    /// queue was told to wait for that much before or the fence has reached
    /// it. Counted ([`COPY_WAITS`]) where the queue was not behind it yet.
    /// Called under the submission lock, as [`Host::copy_send`] is; taken
    /// under the lock of [`Host::copy_waited`], so that whatever any thread
    /// sends to the queue after it returns is behind the copies.
    fn behind_copies(&self, queue: usize) {
        self.signal_copies();
        let value = self.copy_sent.load(Ordering::Acquire);
        let mut waited = self.copy_waited.lock().unwrap_or_else(|e| e.into_inner());
        if value <= waited[queue] {
            return;
        }
        waited[queue] = value;
        COPY_WAITS[0].fetch_add(1, Ordering::Relaxed);
        // SAFETY: a plain query.
        if unsafe { self.copy_fence.GetCompletedValue() } >= value {
            return;
        }
        // SAFETY: our queue and the copy queue's fence, at a value whose
        // signal is on the copy queue.
        if let Err(e) = unsafe { self.queues[queue].Wait(&self.copy_fence, value) } {
            fail(format_args!("a host queue could not be told to wait for the copy queue ({e})"));
        }
        COPY_WAITS[1].fetch_add(1, Ordering::Relaxed);
        crate::cardzones::behind(queue, crate::cardzones::WAIT_COPY);
    }

    /// The copy queue's fence ([`Host::copy_fence`]) signalled behind what
    /// it was sent since its last signal, if anything was. Under the
    /// submission lock, as [`Host::behind_copies`], which calls it first.
    fn signal_copies(&self) {
        // `LARP_OPT_COPY_BATCH=1`: the copies recorded since the last signal
        // go out first, in one list ([`Host::copy_send_batched`]).
        self.copy_batch_send();
        if COPIES_UNSIGNALLED.swap(false, Ordering::Relaxed) {
            let value = self.copy_sent.load(Ordering::Acquire) + 1;
            // SAFETY: our queue and its fence.
            if let Err(e) = unsafe { self.copy_queue.Signal(&self.copy_fence, value) } {
                fail(format_args!("the copy queue's fence could not be signalled ({e})"));
            }
            self.copy_sent.store(value, Ordering::Release);
            COPY_COUNTS[COPY_SIGNAL_COUNT].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Ahead of submission `number`'s lists and of everything else of it:
    /// the pieces' bytes waiting to go up (`crate::pieces`), on the copy
    /// queue, as the title's pager puts its page mappings on a copy queue of
    /// its own that nothing orders against its other queues. Every host
    /// submission from this one on goes behind them
    /// ([`Host::behind_copies`]).
    ///
    /// A piece's memory is a chunk of a reserved buffer, mapped on the
    /// graphics queue (`crate::sparse`): the mappings of every chunk taken
    /// so far go out first here, which holds those of every copy taken (a
    /// piece takes its chunks before its bytes are queued), and the copy
    /// queue goes behind them ([`Host::copies_behind_tiles`]).
    fn pieces_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("pieces_send");
        let crate::pieces::Taken { copies, refills } = crate::pieces::take();
        if copies.is_empty() {
            return;
        }
        crate::sparse::send(self);
        self.copies_behind_tiles();
        self.pieces_behind_queues(refills);
        self.copy_send(number, &copies);
        crate::pieces::sent(&copies);
        // Until this submission has finished (it is counted started), whose
        // queue runs behind the copies: the upload memory, and the buffer
        // written (a piece's own buffer is let go when its piece's release
        // has settled, which can be before the copy has run).
        for c in copies {
            retire(c.from);
            retire(c.to);
        }
    }

    /// Ahead of submission `number`'s lists: what waits in
    /// `crate::texevents`. The slots showing textures whose memory was
    /// released keep them for the lists that may still read them
    /// (`crate::texevents::linger`), and are made null last here, once
    /// those have finished; one list moves the textures filled again to
    /// the copy state, copies every upload, and moves every texture of the
    /// drain to the shader-read state, where they stay; then the slots the
    /// events wrote are made, but those held on what they showed
    /// (`crate::texevents::hold`); then the held slots whose texture's
    /// copy now runs before every list that may read them, or whose texture
    /// left the registry.
    fn texture_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("texture_send");
        // The mip handles' first: a handle's slots are made again after its
        // texture's copies, under the same holds.
        self.mips_send(number);
        // With `LARP_ASYNC_TEX_RECORD`, the lists the recorder made ahead
        // go first, in the order it made them; it records nothing more
        // until the drain below is sent ([`TEX_RECORDED`]).
        let mut recorded = async_tex_record().then(|| {
            ensure_tex_recorder();
            let waited = std::time::Instant::now();
            let q = TEX_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            ASYNC_TEX[3].fetch_add(waited.elapsed().as_micros() as u64, Ordering::Relaxed);
            q
        });
        if let Some(q) = recorded.as_mut()
            && !q.ready.is_empty()
        {
            let batches: Vec<ReadyDrainBatch> = q.ready.drain(..).collect();
            q.in_flight.clear();
            self.graphics_send(crate::queues::SEND_EVENT_TEXTURES, |_| false);
            let lists: Vec<Option<ID3D12CommandList>> = batches.iter().map(|b| Some(b.cmd.clone())).collect();
            // Closed lists of ours; their textures and upload buffers are
            // held until this submission has finished (retired below).
            crate::submitzones::host(|| self.helper_execute(&lists));
            ASYNC_TEX[0].fetch_add(batches.len() as u64, Ordering::Relaxed);
            for batch in batches {
                for h in &batch.textures {
                    h.set_sent(number);
                }
                ASYNC_TEX[1].fetch_add(batch.uploads, Ordering::Relaxed);
                keep_small(number, (batch.lease, batch.list), Vec::new());
                for buffer in batch.buffers {
                    retire(buffer);
                }
            }
            self.helper_card_sent();
        }
        if let Some(drained) = crate::texevents::take() {
            self.texture_drain(number, drained);
        }
        drop(recorded);
        // After the drain's copies into the textures.
        self.texheap_compact(number);
        let due = crate::texevents::due();
        if !due.is_empty() {
            let began = std::time::Instant::now();
            for handle in due {
                crate::descriptor::mirror_now(handle);
                crate::texevents::tried(handle);
            }
            crate::texevents::flips_took(began.elapsed().as_micros() as u64);
        }
        // Last, so that a slot held on a released texture is flipped
        // first: the slots whose released texture no list reads any more.
        for (handle, hosted) in crate::texevents::lingered(finished()) {
            // (A slot shows only a texture that was made.)
            if let Some(texture) = hosted.made()
                && crate::descriptor::unmake_shown(handle, &texture)
            {
                crate::slotfree::nulled(
                    handle,
                    false,
                    || "a released texture of the registry".to_string(),
                    || "by the end of a linger".to_string(),
                );
                crate::texevents::nulled();
            }
        }
    }

    /// [`Host::texture_send`]'s part for the heaps' compaction
    /// (`crate::texevents::compact`, `LARP_TEXHEAP_COMPACT=1`; port of
    /// larpcity/larp PR #5238 part 1): copies finished are put in place, and
    /// one list copies the next textures out of the heap being emptied into
    /// textures in the other heaps, ahead of submission `number`, while the
    /// old ones stay shown.
    fn texheap_compact(&self, number: u64) {
        let planned = crate::texevents::compact::tick(number);
        if planned.is_empty() {
            return;
        }
        let _zone = larp_tracy::zone!("texheap compaction: copies");
        self.graphics_send(crate::queues::SEND_EVENT_TEXTURES, |_| false);
        let Some((lease, list)) = self.small_list() else {
            crate::texevents::compact::abort(planned);
            return;
        };
        let read = crate::texevents::shader_read();
        let to_source: Vec<D3D12_RESOURCE_BARRIER> =
            planned.iter().map(|p| transition(&p.old, read, D3D12_RESOURCE_STATE_COPY_SOURCE)).collect();
        let to_read: Vec<D3D12_RESOURCE_BARRIER> = planned
            .iter()
            .flat_map(|p| {
                [
                    transition(&p.old, D3D12_RESOURCE_STATE_COPY_SOURCE, read),
                    transition(&p.new, D3D12_RESOURCE_STATE_COPY_DEST, read),
                ]
            })
            .collect();
        crate::cardzones::layer(&list, true, "layer: texture heaps' compaction");
        // SAFETY: the list's last submission finished; both textures of each
        // copy are held by `planned` until it is put in place or let go
        // (through `retire`).
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                list.ResourceBarrier(&to_source);
                for p in &planned {
                    list.CopyResource(&p.new, &p.old);
                }
                list.ResourceBarrier(&to_read);
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    self.helper_execute(&[Some(list.cast()?)]);
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = %e, "texheap compaction: the copies could not be sent: none put in place (said once)");
            });
            // (The list is let go unused: its allocator stays leased.)
            crate::texevents::compact::abort(planned);
            return;
        }
        keep_small(number, (lease, list), Vec::new());
        self.helper_card_sent();
        crate::texevents::compact::commit(number, planned);
    }

    /// [`Host::texture_send`]'s drain of what the events queued.
    fn texture_drain(&self, number: u64, drained: crate::texevents::Drained) {
        // Slots showing a texture whose memory was released keep it for
        // the lists that may still read them (`crate::texevents::linger`).
        for (handle, hosted) in drained.unbind {
            crate::texevents::linger(handle, hosted, number);
        }
        if !drained.uploads.is_empty() {
            // (Its textures are the title's streamed ones, named by views
            // in heaps: not tracked per flight. One filled again where it
            // stands may be read by a flight now; a new one is in no slot
            // of a list sent so far.)
            let again = drained.uploads.iter().any(|u| u.hosted.ready());
            self.title_bytes_send(crate::queues::SEND_EVENT_TEXTURES, again, |_| false);
            let read = crate::texevents::shader_read();
            let Some((lease, list)) = self.small_list() else {
                fail(format_args!("no host list for the texture events' uploads"));
            };
            crate::cardzones::layer(&list, true, "layer: texture uploads");
            // Each texture moves once to the copy state and once out of it,
            // however many uploads of it the drain has.
            let mut seen = std::collections::BTreeSet::new();
            // (Each with its texture, made here if neither the texture
            // thread nor a slot needed it yet; one the host had no memory
            // for has no copy and no state.)
            let textures: Vec<(&std::sync::Arc<crate::texevents::Hosted>, ID3D12Resource)> = drained
                .uploads
                .iter()
                .map(|u| &u.hosted)
                .filter(|h| seen.insert(std::sync::Arc::as_ptr(h) as usize))
                .filter_map(|h| Some((h, h.texture(crate::texevents::Maker::Drain)?)))
                .collect();
            let to_copy: Vec<D3D12_RESOURCE_BARRIER> = textures
                .iter()
                .filter(|(h, _)| h.ready())
                .map(|(_, texture)| transition(texture, read, D3D12_RESOURCE_STATE_COPY_DEST))
                .collect();
            let to_read: Vec<D3D12_RESOURCE_BARRIER> =
                textures.iter().map(|(_, texture)| transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, read)).collect();
            // SAFETY: the list's last submission finished; live textures and
            // upload buffers (retired below, held by the drain until then),
            // footprints inside them.
            let sent = unsafe {
                (|| -> windows::core::Result<()> {
                    if !to_copy.is_empty() {
                        list.ResourceBarrier(&to_copy);
                    }
                    for upload in &drained.uploads {
                        let Some((buffer, copies)) = upload.copies() else { continue };
                        let Some(texture) = upload.hosted.made() else { continue };
                        for (subresource, footprint) in copies {
                            let to = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(&texture),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                            };
                            let from = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(buffer),
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                            };
                            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                            crate::linkbytes::add_footprint(crate::linkbytes::Kind::StreamedTextures, &footprint);
                        }
                    }
                    if !to_read.is_empty() {
                        list.ResourceBarrier(&to_read);
                    }
                    crate::cardzones::layer_close(&list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        self.helper_execute(&[Some(list.cast()?)]);
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = sent {
                fail(format_args!("the texture events' uploads could not be sent ({e})"));
            }
            for (h, _) in &textures {
                h.set_sent(number);
                // (A copy of it for the heaps' compaction recorded before
                // this one is not put in its place.)
                h.written();
            }
            keep_small(number, (lease, list), Vec::new());
            self.helper_card_sent();
        }
        // Until this submission has finished (it is counted started).
        for upload in drained.uploads {
            if let Some(buffer) = upload.buffer() {
                retire(buffer);
            }
        }
        for handle in drained.mirrors {
            crate::descriptor::mirror_now(handle);
        }
        // (`LARP_FILLED_LEVELS`) Slots whose texture's first level with bytes changed.
        for handle in drained.remakes {
            crate::descriptor::remake(handle, crate::descriptor::host::By::Drain);
        }
    }

    /// [`Host::texture_send`]'s part for the mip handles (`crate::mips`):
    /// one list makes their queued uploads and card copies in the order
    /// they were queued, each texture moved to the copy state it needs
    /// (destination, or source for a card copy) from the state the last op
    /// left it in (one never drained is in the copy-destination state, one
    /// drained in its resting state, `crate::texevents::Hosted::rest`), and
    /// every texture of the list to its resting state at its end. A texture
    /// that became a handle's
    /// is recorded as copied ahead of this submission, becomes the handle's
    /// entry if it waited behind it (`crate::texevents::handle_shows`:
    /// exchanged while no drain had sent it), and the slots
    /// showing the handle are made again ([`crate::texevents::hold`] keeps
    /// each on its old texture until the new one's copies run before every
    /// list that can read it).
    fn mips_send(&self, number: u64) {
        use crate::mips::Op;
        use crate::texevents::Hosted;
        // The kept textures' look at the card's memory, once a submission.
        crate::mips::submission();
        let ops = crate::mips::take();
        if ops.is_empty() {
            return;
        }
        let _zone = larp_tracy::zone!("mips: the handles' copies");
        struct Seen {
            hosted: std::sync::Arc<Hosted>,
            texture: ID3D12Resource,
            state: D3D12_RESOURCE_STATES,
        }
        // (A texture the host had no memory for has no copy and no state.)
        fn find(seen: &mut Vec<Seen>, hosted: &std::sync::Arc<Hosted>) -> Option<usize> {
            if let Some(i) = seen.iter().position(|s| std::sync::Arc::ptr_eq(&s.hosted, hosted)) {
                return Some(i);
            }
            let texture = hosted.texture(crate::texevents::Maker::Drain)?;
            let state = if hosted.ready() { hosted.rest() } else { D3D12_RESOURCE_STATE_COPY_DEST };
            seen.push(Seen { hosted: hosted.clone(), texture, state });
            Some(seen.len() - 1)
        }
        fn move_to(seen: &mut [Seen], i: usize, state: D3D12_RESOURCE_STATES, barriers: &mut Vec<D3D12_RESOURCE_BARRIER>) {
            if seen[i].state != state {
                barriers.push(transition(&seen[i].texture, seen[i].state, state));
                seen[i].state = state;
            }
        }
        self.graphics_send(crate::queues::SEND_MIP_HANDLES, |_| false);
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list for the mip handles' copies"));
        };
        crate::cardzones::layer(&list, true, "layer: mip handles' copies");
        let mut seen: Vec<Seen> = Vec::new();
        let mut shows = Vec::new();
        let mut buffers = Vec::new();
        // SAFETY: the list's last submission finished; live textures and
        // upload buffers (retired below, held until then), footprints and
        // subresources inside them.
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                let mut barriers = Vec::new();
                for op in &ops {
                    match op {
                        Op::Upload { into, buffer, copies } => {
                            buffers.push(buffer.clone());
                            let Some(i) = find(&mut seen, into) else { continue };
                            move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                            if !barriers.is_empty() {
                                list.ResourceBarrier(&std::mem::take(&mut barriers));
                            }
                            for &(subresource, footprint) in copies {
                                let to = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[i].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                                };
                                let from = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(buffer),
                                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                                };
                                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                                crate::linkbytes::add_footprint(crate::linkbytes::Kind::StreamedTextures, &footprint);
                            }
                        }
                        Op::Copy { from, into, subresources } => {
                            let (Some(f), Some(i)) = (find(&mut seen, from), find(&mut seen, into)) else {
                                continue;
                            };
                            move_to(&mut seen, f, D3D12_RESOURCE_STATE_COPY_SOURCE, &mut barriers);
                            move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                            if !barriers.is_empty() {
                                list.ResourceBarrier(&std::mem::take(&mut barriers));
                            }
                            for &(source, destination) in subresources {
                                let to = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[i].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: destination },
                                };
                                let from = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[f].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: source },
                                };
                                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                            }
                        }
                        Op::Shows { handle, hosted } => {
                            let _ = find(&mut seen, hosted);
                            shows.push((*handle, hosted.clone()));
                        }
                    }
                }
                for i in 0..seen.len() {
                    let rest = seen[i].hosted.rest();
                    move_to(&mut seen, i, rest, &mut barriers);
                }
                if !barriers.is_empty() {
                    list.ResourceBarrier(&barriers);
                }
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    self.helper_execute(&[Some(list.cast()?)]);
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the mip handles' copies could not be sent ({e})"));
        }
        for s in &seen {
            s.hosted.drained();
            // (Written or read: a copy of it for the heaps' compaction
            // recorded before this list is not put in its place.)
            s.hosted.written();
        }
        // (`LARP_MIP_BATCH`) The exchanges published together: one hold of
        // the registry's lock, each changed handle told once.
        let batch = crate::texevents::batch_on();
        if batch {
            for (_, hosted) in &shows {
                hosted.set_sent(number);
            }
            crate::texevents::handles_sent(&shows);
            for (handle, _) in &shows {
                self.helper_mips_sent(*handle);
            }
        }
        for (handle, hosted) in shows.iter().filter(|_| !batch) {
            hosted.set_sent(number);
            // One exchanged with no drain's copies behind it waited behind
            // the handle's entry: it is the entry from here on, before the
            // handle's slots are made again below.
            crate::texevents::handle_sent(*handle, hosted);
            // A loaded handle's upload is on the queue ahead of anything
            // sent from here on (`crate::mips::level_image`): told once
            // the list is on it ([`Host::helper_mips_sent`]).
            self.helper_mips_sent(*handle);
        }
        keep_small(number, (lease, list), Vec::new());
        self.helper_card_sent();
        // Until this submission has finished (it is counted started).
        for buffer in buffers {
            retire(buffer);
        }
        drop(seen);
        drop(ops);
        if batch {
            // Each slot showing one of them made again once.
            let handles: Vec<u64> = shows.iter().map(|(handle, _)| *handle).collect();
            drop(shows);
            let slots = crate::texevents::slots_showing_all(&handles);
            crate::mips::remade(slots.len() as u64);
            for slot in slots {
                crate::descriptor::remake(slot, crate::descriptor::host::By::Drain);
            }
            return;
        }
        for (handle, _) in shows {
            let mut slots = crate::texevents::slots_showing(handle);
            // Slots made null from its creation view (`LARP_MIP_CREATION_REMAKE`).
            slots.extend(crate::texevents::creation_slots(handle));
            crate::mips::remade(slots.len() as u64);
            for slot in slots {
                crate::descriptor::remake(slot, crate::descriptor::host::By::Drain);
            }
        }
    }

    /// Ahead of submission `number`'s lists: the uploads of
    /// `crate::texevents` into title texture objects' host copies (the
    /// video planes). One list takes each texture from the layouts the
    /// lists submitted so far left it in to the copy destination layout
    /// where those do not hold a copy's write (`crate::barriers::bracket`),
    /// copies every upload in event order, and takes it back.
    fn object_send(&self, number: u64) {
        let _zone = larp_tracy::zone!("object_send");
        let uploads = crate::texevents::take_objects();
        if uploads.is_empty() {
            return;
        }
        // (Targets and textures shaders write: a flight may write one
        // through a view picked from a heap.)
        const WRITTEN: u32 = 0x1 | 0x2 | 0x4;
        let written = uploads.iter().any(|u| u.host.flags() & WRITTEN != 0);
        self.title_bytes_send(crate::queues::SEND_OBJECT_TEXTURES, written, |t| uploads.iter().any(|u| t.textures.contains_key(&(std::sync::Arc::as_ptr(&u.host) as usize))));
        // Each texture is taken once to the copy layout and once out of it.
        let mut seen = std::collections::BTreeSet::new();
        let mut to_copy = Vec::new();
        let mut back = Vec::new();
        for u in &uploads {
            if !seen.insert(std::sync::Arc::as_ptr(&u.host) as usize) {
                continue;
            }
            let (there, from) = crate::barriers::bracket(&u.host, crate::barriers::ACCESS_COPY_DEST);
            to_copy.extend(there);
            back.extend(from);
        }
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list for the texture events' uploads into texture objects"));
        };
        crate::cardzones::layer(&list, true, "layer: uploads into texture objects");
        // SAFETY: the list's last submission finished; live textures and
        // upload buffers (retired below, held until then), footprints
        // inside them.
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                crate::barriers::record_textures(&list, &to_copy);
                for u in &uploads {
                    for &(subresource, footprint) in &u.copies {
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&u.host.texture),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                        };
                        let from = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&u.buffer),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                        };
                        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                        crate::linkbytes::add_footprint(crate::linkbytes::Kind::TextureObjects, &footprint);
                    }
                }
                crate::barriers::record_textures(&list, &back);
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the texture events' uploads into texture objects could not be sent ({e})"));
        }
        keep_small(number, (lease, list), Vec::new());
        self.card_sent(crate::queues::GRAPHICS);
        // Until this submission has finished (it is counted started).
        for u in uploads {
            retire(u.buffer);
            retire(u.host);
        }
    }

    /// Ahead of submission `number`'s lists: every texture placed in the
    /// alias pool's heap since the last submission is initialised, one
    /// barrier from the undefined layout to the one it was made in with the
    /// discard flag (`crate::barriers::discard_whole`,
    /// `crate::poolheap::init_on`; ka1qux/clancy-larp 6944a2dd, GPL-3.0). On
    /// the graphics queue behind every compute flight, as a member shares
    /// memory with others that one may still use; marked as a send, so the
    /// compute queue's lists go behind it too ([`Host::sends_signal`]). With
    /// the pool unshared (a card with room) there are none, and nothing is
    /// sent.
    fn pool_init_send(&self, number: u64) {
        let textures = crate::poolheap::take_to_init();
        if textures.is_empty() {
            return;
        }
        let _zone = larp_tracy::zone!("pool_init_send");
        // (`|_| true`: counted as a send, never as could not tell.)
        self.graphics_send(crate::queues::SEND_OBJECT_TEXTURES, |_| true);
        let barriers: Vec<crate::barriers::Texture> =
            textures.iter().map(|(t, layout)| crate::barriers::discard_whole(t, *layout)).collect();
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list for the alias pool's initialisations"));
        };
        crate::cardzones::layer(&list, true, "layer: alias pool initialisations");
        // SAFETY: the list's last submission finished; live textures (held
        // by `textures`, retired below until this submission has finished).
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                crate::barriers::record_textures(&list, &barriers);
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the alias pool's initialisations could not be sent ({e})"));
        }
        keep_small(number, (lease, list), Vec::new());
        self.card_sent(crate::queues::GRAPHICS);
        {
            static TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let total = TOTAL.fetch_add(textures.len() as u64, Ordering::Relaxed) + textures.len() as u64;
            tracing::info!(
                now = textures.len(),
                total,
                submission = number,
                "alias pool: members initialised (discarded) ahead of their first use"
            );
        }
        // Until this submission has finished (it is counted started).
        for (t, _) in textures {
            retire(t);
        }
    }

    /// From here to [`Host::helpers_send`] (with `on`), the helper lists the
    /// submission's sends make for the graphics queue are gathered and sent
    /// in one `ExecuteCommandLists` (vodka 0208882, `LARP_COALESCE_SENDS`):
    /// in the order they were made, after every wait for compute flights
    /// those sends asked for (each waits for the same flights or more), at
    /// the place the last of them was sent. Nothing between puts work on
    /// the graphics queue.
    fn helpers_gather(&self, on: bool) {
        // (A gathering a submission left without its send, as on a panic
        // caught on this thread: sent now, not dropped.)
        self.helpers_send();
        if on {
            HELPER_SENDS.with_borrow_mut(|h| *h = Some(HelperBatch::new()));
        }
    }

    /// Closed helper lists of the layer's for the graphics queue: gathered
    /// ([`Host::helpers_gather`]), or sent now.
    fn helper_execute(&self, lists: &[Option<ID3D12CommandList>]) {
        if !HELPER_SENDS.with_borrow_mut(|h| batch_into(h, lists)) {
            // SAFETY: closed lists of ours and our queue.
            unsafe { crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], lists) };
        }
    }

    /// [`Host::card_sent`] for the graphics queue after a helper list went to
    /// it; while they are gathered, once when they are sent.
    fn helper_card_sent(&self) {
        if HELPER_SENDS.with_borrow(Option::is_none) {
            self.card_sent(crate::queues::GRAPHICS);
        }
    }

    /// `crate::mips::sent` for a loaded handle whose upload is in a helper
    /// list: once that list is on the queue (another thread's read of the
    /// level on the card goes behind it, `crate::mips::level_image`).
    fn helper_mips_sent(&self, handle: u64) {
        let now = HELPER_SENDS.with_borrow_mut(|h| match h {
            Some(g) => {
                g.mips_sent.push(handle);
                false
            }
            None => true,
        });
        if now {
            crate::mips::sent(handle);
        }
    }

    /// Sends the gathered helper lists ([`Host::helpers_gather`]) in one
    /// `ExecuteCommandLists`, and ends the gathering.
    fn helpers_send(&self) {
        let Some(gathered) = HELPER_SENDS.with_borrow_mut(Option::take) else {
            return;
        };
        if !gathered.lists.is_empty() {
            COALESCED_SENDS[0].fetch_add(1, Ordering::Relaxed);
            COALESCED_SENDS[1].fetch_add(gathered.lists.len() as u64, Ordering::Relaxed);
            // SAFETY: closed lists of ours, held until this submission has
            // finished, and our queue.
            crate::submitzones::host(|| unsafe {
                crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &gathered.lists)
            });
            self.card_sent(crate::queues::GRAPHICS);
        }
        for handle in gathered.mips_sent {
            crate::mips::sent(handle);
        }
    }

    /// Lists of ours just went to host queue `queue`: the clock's signal
    /// goes behind them, and that queue's idle stretch, if one was under
    /// way, ends here, with the card's if the other queue was idle too
    /// ([`CARD_CLOCK_US`]).
    fn card_sent(&self, queue: usize) {
        let Some(clock) = self.card_clock() else {
            return;
        };
        let _host = crate::submitzones::within(crate::submitzones::Kind::Host);
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        state.sent[queue] += 1;
        // SAFETY: our queue and the clock's fence.
        let _ = unsafe { self.queues[queue].Signal(&clock.fences[queue], state.sent[queue]) };
        if state.idle[queue].take().is_some() {
            if let Some((since, worked_then)) = state.none.take() {
                CARD_CLOCK_US[0].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
                CARD_CLOCK_US[1].fetch_add(worked().saturating_sub(worked_then), Ordering::Relaxed);
            }
            clock_both(&mut state);
        }
        drop(state);
        clock.sent[queue].notify_one();
    }

    /// Whether the host has what copies in the card's memory need (three
    /// lists and the compare); made at the first ask. A copy goes to the
    /// card's memory only if it has.
    pub(crate) fn card_ready(&self) -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| match self.make_card_work() {
            Ok(work) => {
                *CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "copies in the card's memory: off; the compare pass could not be made");
                false
            }
        })
    }

    fn make_card_work(&self) -> windows::core::Result<CardWork> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let source = CARD_COMPARE_WIDE;
        // SAFETY: the source and names live through the call; the out
        // pointer is ours.
        let compiled = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                windows::core::s!("card compare"),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(e) = compiled {
            if let Some(errors) = errors {
                let text = unsafe {
                    std::slice::from_raw_parts(
                        errors.GetBufferPointer().cast::<u8>(),
                        errors.GetBufferSize(),
                    )
                };
                tracing::warn!("card compare: its shader did not compile: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let code = code.ok_or_else(windows::core::Error::empty)?;
        let list = || self.own_pair().ok_or_else(windows::core::Error::empty);
        // A megabyte of results: 262,144 pieces, 16 GB of declared ranges
        // in one submission.
        const RESULTS: u64 = 1 << 20;
        let (differs, data) = self.shared_buffer(Pool::ReadBack, RESULTS).ok_or_else(windows::core::Error::empty)?;
        name(&differs, || "card compare results".into());
        let root = card_compare_root_signature(&self.device)?;
        // SAFETY: the blob's own bytes.
        unsafe {
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: bytes.len(),
                },
                ..Default::default()
            })?;
            Ok(CardWork {
                sync: vec![list()?],
                check: vec![list()?],
                fetch: list()?,
                root,
                pso,
                differs: (differs, data as usize, RESULTS),
                fetched: None,
                taken: 0,
                out: 0,
                inflight: if inflight_fetch() { self.make_card_inflight(RESULTS) } else { None },
            })
        }
    }

    /// [`CardInflight`] for `results` bytes of the compare's results; `None`
    /// (and the old fetch) if the shader or the memory cannot be had.
    fn make_card_inflight(&self, results: u64) -> Option<CardInflight> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let made = (|| -> windows::core::Result<CardInflight> {
            let mut code: Option<ID3DBlob> = None;
            // SAFETY: the source and names live through the call; the out
            // pointer is ours.
            unsafe {
                D3DCompile(
                    CARD_FETCH.as_ptr().cast(),
                    CARD_FETCH.len(),
                    windows::core::s!("card fetch in flight"),
                    None,
                    None,
                    windows::core::s!("main"),
                    windows::core::s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    None,
                )?;
            }
            let code = code.ok_or_else(windows::core::Error::empty)?;
            let slots = inflight_slots(INFLIGHT_FETCH_BYTES);
            let (table, table_data) =
                self.shared_buffer(Pool::ReadBack, 4 + results).ok_or_else(windows::core::Error::empty)?;
            name(&table, || "card fetch in flight: tickets".into());
            let fetched_bytes = u64::from(slots) * INFLIGHT_SLOT;
            let (fetched, fetched_data) =
                self.shared_buffer(Pool::ReadBack, fetched_bytes).ok_or_else(windows::core::Error::empty)?;
            name(&fetched, || "card fetch in flight: pieces".into());
            // SAFETY: the mapping holds the counter; nothing of ours ran
            // on the card with it yet.
            unsafe { table_data.cast::<u32>().write_volatile(0) };
            let root = card_fetch_root_signature(&self.device)?;
            // SAFETY: the blob's own bytes.
            unsafe {
                let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
                let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })?;
                Ok(CardInflight {
                    root,
                    pso,
                    table: (table, table_data as usize, 4 + results),
                    fetched: (fetched, fetched_data as usize, slots),
                    landed: 0,
                    brought: Vec::new(),
                })
            }
        })();
        match made {
            Ok(inflight) => {
                tracing::debug!(
                    slots = inflight.fetched.2,
                    "card copies' pieces: flagged ones are fetched inside their flights"
                );
                Some(inflight)
            }
            Err(e) => {
                tracing::warn!(error = %e, "card copies' pieces: no fetch inside flights; they are fetched after their flight lands");
                None
            }
        }
    }

    /// Before a submission's lists run, for copies in the card's memory
    /// ([`crate::shadow::cards`]): what changed on their CPU side since
    /// the last submission goes to their card side (a list of ours, run
    /// now; the submission's lists follow it on the queue), and the ranges
    /// this submission's shaders may write get a compare to run after its
    /// lists. `None` if there is nothing to do.
    ///
    /// `flown`: the submission is sent ahead with [`late`]. Its compare
    /// then stores the hashes it makes (see [`flagged_pieces`] and
    /// `crate::shadow`'s notes on the relay).
    fn card_before(
        &self,
        runs: &[&HostList],
        back: &[(std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)],
        flown: bool,
    ) -> Option<CardPlan> {
        let _zone = larp_tracy::zone!("card_before: copies in the card's memory up");
        use std::sync::Arc;
        // The ranges this submission's shaders may write, per copy: `back`
        // as given (the compare tests' declarations), then the lists'.
        let mut declared: Vec<(Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)> =
            back.iter().filter(|(s, _)| s.carded()).cloned().collect();
        for list in runs {
            for step in &list.deferred_expanded().copies {
                if let Step::GpuWrite(shadow, address, len) = step
                    && shadow.carded()
                {
                    let range = (*address, *address + *len);
                    match declared.iter_mut().find(|(s, _)| Arc::ptr_eq(s, shadow)) {
                        Some((_, ranges)) => {
                            if !ranges.contains(&range) {
                                ranges.push(range);
                            }
                        }
                        None => declared.push((shadow.clone(), vec![range])),
                    }
                }
            }
            // What the list's card copies write ([`copy_late`]).
            for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                if !shadow.carded() {
                    continue;
                }
                let range = (*address, *address + *len);
                match declared.iter_mut().find(|(s, _)| Arc::ptr_eq(s, shadow)) {
                    Some((_, ranges)) => {
                        if !ranges.contains(&range) {
                            ranges.push(range);
                        }
                    }
                    None => declared.push((shadow.clone(), vec![range])),
                }
            }
        }
        // The compute flights in the air the sends below go behind
        // ([`Host::graphics_send`]): the newest, and the host copies they
        // name (`None`: one of them is not known). Taken before the order of
        // the queue is held, which the line's lock must not be taken under.
        let air = self
            .flights(crate::queues::COMPUTE, 0, |flights, waited| {
                let live: Vec<_> = flights.iter().filter(|f| f.0 > waited).collect();
                let latest = live.last()?.0;
                let mut named: Option<FastSet<usize>> = Some(FastSet::default());
                for (_, t) in &live {
                    match (t, named.as_mut()) {
                        (Some(t), Some(n)) => n.extend(
                            t.held.iter().chain(t.reads.keys()).chain(t.writes.keys()).chain(t.steps.keys()).chain(t.card.iter()).copied(),
                        ),
                        _ => named = None,
                    }
                }
                Some((latest, named))
            })
            .flatten();
        // With the relay: the order of the queue is held from here until
        // what is taken is on the queue, and the taking is numbered.
        let mut order = late().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        let sent_as = match order.as_mut() {
            Some(order) => {
                **order += 1;
                **order
            }
            None => 0,
        };
        let mut dirty = crate::shadow::card_dirty(sent_as);
        // The submission's copies between host copies ([`copy_late`],
        // [`refresh_late`]).
        let copies = CARD_COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
        if declared.is_empty() && dirty.is_empty() && copies.is_empty() {
            return None;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let work = work.as_mut()?;
        // A copy whose shader writes are declared for the first time gets
        // its bytes from before, whole.
        let mut whole: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        for (shadow, _) in &declared {
            if shadow.card_make_before(|size| {
                let before = self.uav_buffer(Pool::Copies, crate::shadow::card_hash_bytes(size))?;
                name(&before, || "title buffer on the card, hashes of its pieces".into());
                Some(before)
            }) {
                whole.push(shadow.clone());
                if !dirty.iter().any(|(s, _)| Arc::ptr_eq(s, shadow)) {
                    dirty.push((shadow.clone(), Vec::new()));
                }
            }
        }
        // The sends below behind the compute flights in the air, and
        // marked for the compute queue's lists ([`Host::sends_signal`]).
        if !dirty.is_empty() || !copies.is_empty() {
            self.sends_made.store(true, Ordering::Relaxed);
        }
        if let Some((latest, named)) = &air
            && (!dirty.is_empty() || !copies.is_empty())
        {
            let key = |s: &Arc<crate::shadow::Shadow>| Arc::as_ptr(s) as usize;
            let touches = named.as_ref().is_none_or(|n| {
                dirty.iter().map(|(s, _)| key(s)).any(|k| n.contains(&k))
                    || copies.iter().any(|c| n.contains(&key(&c.src)) || n.contains(&key(&c.dst)))
            });
            let why = if touches { crate::queues::WHY_SEND } else { crate::queues::WHY_UNTOLD };
            if self.order(crate::queues::GRAPHICS, *latest, why) && !touches {
                crate::queues::untold_send(crate::queues::SEND_COPIES);
            }
        }
        // A copy between host copies may write or read a buffer the copy
        // queue was sent bytes for (a taken buffer's copy, a buffer
        // object's): the graphics queue, which runs them, goes behind
        // those first, as the submission's lists do.
        if !copies.is_empty() {
            self.behind_copies(crate::queues::GRAPHICS);
        }
        let mut used: Vec<(bool, Prelude)> = Vec::new();
        if !dirty.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list to bring host copies in the card's memory up to date"));
            };
            let (allocator, list) = &sync;
            // SAFETY: the list's last run finished (it ran ahead of a
            // submission that was waited for, and came back after that);
            // live buffers, and the ranges lie in them.
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        allocator.Reset()?;
                        list.Reset(allocator, None)
                    })?;
                    crate::cardzones::layer(list, true, "layer: card copies brought up to date");
                    let copies = |shadow: &crate::shadow::Shadow, staging: &ID3D12Resource, ranges: &[(usize, usize)]| {
                        for &(a, b) in ranges {
                            list.CopyBufferRegion(&shadow.buffer, a as u64, staging, a as u64, (b - a) as u64);
                            crate::shadow::CARD_STATS[0].fetch_add((b - a) as u64, Ordering::Relaxed);
                            crate::linkbytes::add(crate::linkbytes::Kind::CardSides, (b - a) as u64);
                        }
                        crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                    };
                    // All copies first, then one barrier, then all passes.
                    let mut barriers = Vec::new();
                    for (shadow, ranges) in &dirty {
                        let Some((staging, before, _)) = shadow.card_sides() else {
                            continue;
                        };
                        copies(shadow, staging, ranges);
                        if before.is_some() && !ranges.is_empty() {
                            barriers.push(transition(
                                &shadow.buffer,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                            ));
                        }
                    }
                    if !barriers.is_empty() {
                        list.ResourceBarrier(&barriers);
                    }
                    for (shadow, ranges) in &dirty {
                        let Some((_, before, size)) = shadow.card_sides() else {
                            continue;
                        };
                        let Some(before) = before else {
                            continue;
                        };
                        // No twin (it cost the card the copy's size again,
                        // 399 MB in one run): `before` holds a 128-bit hash
                        // of each 64 KiB piece. The pieces just sent up are
                        // hashed again, all of them the first time; the
                        // compare after the lists hashes the declared
                        // pieces and flags those whose hash is another.
                        list.SetComputeRootSignature(&work.root);
                        list.SetPipelineState(&work.pso);
                        list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                        let runs: Vec<crate::shadow::CardSpan> = if whole.iter().any(|s| Arc::ptr_eq(s, shadow)) {
                            vec![shadow.card_run(0, usize::MAX)]
                        } else {
                            ranges.iter().map(|&(a, b)| shadow.card_run(a, b)).collect()
                        };
                        CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                        CARD_PASSES[1].fetch_add(runs.iter().map(|r| u64::from(r.pieces)).sum::<u64>(), Ordering::Relaxed);
                        for run in runs {
                            let constants = [run.first, run.skew, size as u32, run.pieces, 0, 0];
                            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                            list.Dispatch(run.pieces, 1, 1);
                        }
                    }
                    crate::cardzones::layer_close(list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
            }
            self.card_sent(crate::queues::GRAPHICS);
            used.push((false, sync));
        }
        // Behind the send-up, in a list of their own (every buffer starts
        // it in the common state and is in one state there: a copy's
        // source, or its destination): the copies between host copies,
        // behind the flights' shader writes (the graphics queue's by its
        // order, the compute queue's by the wait above), ahead of the
        // submission's lists.
        if !copies.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list for copies between host copies on the card"));
            };
            let (allocator, list) = &sync;
            // SAFETY: as for the send-up's list; the ranges lie in the
            // buffers (checked when they were planned).
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        allocator.Reset()?;
                        list.Reset(allocator, None)
                    })?;
                    crate::cardzones::layer(list, true, "layer: copies between card copies");
                    for c in &copies {
                        list.CopyBufferRegion(&c.dst.buffer, c.to, &c.src.buffer, c.from, c.len);
                    }
                    crate::cardzones::layer_close(list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("copies between host copies on the card could not be sent ({e})"));
            }
            self.card_sent(crate::queues::GRAPHICS);
            used.push((false, sync));
        }
        // The copies' buffers live until the flight lands.
        let held: Vec<Arc<crate::shadow::Shadow>> = copies.into_iter().flat_map(|c| [c.src, c.dst]).collect();
        drop(order);
        let mut plan = CardPlan {
            ranges: Vec::new(),
            check: None,
            _synced: dirty.into_iter().map(|(shadow, _)| shadow).chain(held).collect(),
            lists: used,
            sent_as,
            inflight: false,
            inflight_landed: 0,
        };
        // Each byte once, as the copy-back joins the declared ranges. The
        // results go behind those of plans still in the air.
        let mut at = work.taken;
        let mut compares = Vec::new();
        for (shadow, ranges) in &declared {
            let floor = compares.len();
            let mut sorted = ranges.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            let twin = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            for (from, to) in spans {
                let Some(span) = shadow.card_span(from, to) else {
                    continue;
                };
                let result = twin.then(|| plan_pieces(&mut compares, floor, plan.ranges.len(),
                    span.skew, span.first, span.pieces, &mut at, work.differs.2 / 4)).flatten();
                plan.ranges.push(CardRange {
                    shadow: shadow.clone(),
                    declared: (from, to),
                    span,
                    at: result.unwrap_or(0),
                    compared: result.is_some(),
                });
            }
        }
        work.taken = at;
        if !compares.is_empty() {
            let Some(check) = work.check.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list for the compare of host copies in the card's memory"));
            };
            let (allocator, list) = &check;
            // SAFETY: the list's last run finished (its submission was
            // waited for, and it came back after that); live buffers; the
            // compare's own root signature.
            let recorded = unsafe {
                (|| -> windows::core::Result<ID3D12CommandList> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    crate::cardzones::layer(list, false, "layer: compare of card copies");
                    // What the submission's shaders wrote, first.
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                pResource: std::mem::ManuallyDrop::new(None),
                            }),
                        },
                    }]);
                    list.SetComputeRootSignature(&work.root);
                    list.SetPipelineState(&work.pso);
                    list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                    for run in &compares {
                        let r = &plan.ranges[run.owner];
                        let Some((_, Some(before), size)) = r.shadow.card_sides() else {
                            continue;
                        };
                        let store = flown;
                        let constants = [run.first, run.skew, size as u32, run.pieces, run.at * 4, if store { 2 } else { 1 }];
                        list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                        list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        list.Dispatch(run.pieces, 1, 1);
                        CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                    }
                    // The fetch inside the flight (`inflight_fetch`): behind
                    // every compare of the list, the pieces they flagged go
                    // to slots in the PC's memory.
                    if flown && let Some(inflight) = &work.inflight {
                        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                    pResource: std::mem::ManuallyDrop::new(None),
                                }),
                            },
                        }]);
                        list.SetComputeRootSignature(&inflight.root);
                        list.SetPipelineState(&inflight.pso);
                        list.SetComputeRootUnorderedAccessView(2, work.differs.0.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(3, inflight.table.0.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(4, inflight.fetched.0.GetGPUVirtualAddress());
                        let mut every = true;
                        for run in &compares {
                            let r = &plan.ranges[run.owner];
                            let Some((_, Some(_), size)) = r.shadow.card_sides() else {
                                every = false;
                                continue;
                            };
                            let groups = run.pieces.clamp(1, 65535);
                            let constants =
                                [run.first, run.skew, size as u32, run.pieces, run.at * 4, inflight.landed, inflight.fetched.2, groups];
                            list.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
                            list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                            list.Dispatch(groups, 1, 1);
                        }
                        plan.inflight = every;
                        plan.inflight_landed = inflight.landed;
                    }
                    crate::cardzones::layer_close(list);
                    list.Close()?;
                    list.cast()
                })()
            };
            match recorded {
                Ok(list) => plan.check = Some(list),
                Err(e) => fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})")),
            }
            plan.lists.push((true, check));
        }
        work.out += 1;
        Some(plan)
    }

    /// With [`late`]: whether the compare's result area is half taken by
    /// plans in the air. It starts from the beginning only when no plan is
    /// out, so the caller lets the flights land first.
    fn card_results_low(&self) -> bool {
        CARD_WORK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|work| u64::from(work.taken) * 8 > work.differs.2)
    }

    /// The plan's submission has run and its results were read
    /// ([`Host::card_back`]): its lists are free for the next plan. Called
    /// when nothing of ours is on the card, so the compare's results start
    /// from the beginning again.
    fn card_done(&self, plan: CardPlan) {
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        for (check, list) in plan.lists {
            if check { work.check.push(list) } else { work.sync.push(list) }
        }
        work.out = work.out.saturating_sub(1);
        // With the relay other plans may be on the card, their results
        // not read yet: the area starts again only when none is out.
        if !late() || work.out == 0 {
            work.taken = 0;
        }
    }

    /// The relay's own list, fence, event for [`Host::relay_card_back`].
    fn make_relay_fetch(&self) -> Option<RelayFetch> {
        let list = self.own_pair()?;
        // SAFETY: plain objects of our own.
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            Some(RelayFetch {
                list,
                fence,
                event,
                sent: 0,
                buffer: None,
            })
        }
    }

    /// Copies subresources of `texture` (in a state a copy reads, with no
    /// move) into a read-back buffer at their footprints (`parts`, offsets
    /// from the buffer's start; `total` its bytes), on the graphics queue
    /// behind everything sent to it so far, with a list, a fence and an
    /// event of the layer's own (one such read at a time), and waits for it:
    /// the buffer's bytes. The layer's fences and submission numbers are
    /// not touched; the card's clock hears of the list as of any of ours.
    /// For `crate::mips::level_image`, on the thread that asks.
    pub(crate) fn read_now(
        &self,
        texture: &ID3D12Resource,
        parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
        total: u64,
    ) -> Option<Vec<u8>> {
        struct Own {
            list: Prelude,
            fence: ID3D12Fence,
            event: HANDLE,
            sent: u64,
        }
        // SAFETY: D3D12 objects and an event handle, used under the lock.
        unsafe impl Send for Own {}
        static OWN: Mutex<Option<Own>> = Mutex::new(None);
        let _zone = larp_tracy::zone!("mips: a level read back");
        let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_none() {
            let list = self.own_pair()?;
            // SAFETY: plain objects of our own.
            *own = unsafe {
                let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Own { list, fence, event, sent: 0 })
            };
        }
        let o = own.as_mut()?;
        let buffer = self.read_back_buffer(Pool::ReadBack, total)?;
        crate::linkbytes::add(crate::linkbytes::Kind::TextureReadback, total);
        o.sent += 1;
        let ((allocator, list), fence, event, sent) = (&o.list, &o.fence, o.event, o.sent);
        // SAFETY: the list's last run was waited for under this lock; a live
        // texture and buffer, footprints inside the buffer, subresources of
        // the texture; the fence and the event are ours.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                for (sub, footprint) in parts {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&buffer),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *sub },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                list.Close()?;
                let graphics = &self.queues[crate::queues::GRAPHICS];
                crate::asyncres::execute(&graphics, &[Some(list.cast::<ID3D12CommandList>()?)]);
                graphics.Signal(fence, sent)?;
                self.card_sent(crate::queues::GRAPHICS);
                fence.SetEventOnCompletion(sent, event)?;
                let _waiting = larp_tracy::zone!("wait: the card (a level read back)");
                WaitForSingleObject(event, INFINITE);
                Ok(())
            })()
        };
        if let Err(e) = ran {
            tracing::warn!(error = %e, "mips: a level could not be read back from the card");
            return None;
        }
        let mut data = std::ptr::null_mut();
        let read = D3D12_RANGE { Begin: 0, End: total as usize };
        let written = D3D12_RANGE::default();
        // SAFETY: a read-back buffer of `total` bytes the card has written
        // and finished with; mapped for reading, copied, unmapped with
        // nothing written.
        unsafe {
            buffer.Map(0, Some(&raw const read), Some(&mut data)).ok()?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), total as usize).to_vec();
            buffer.Unmap(0, Some(&raw const written));
            Some(bytes)
        }
    }

    /// [`late`], on the thread that lands flights: for the plans of the
    /// flights being landed (the card has run them), the pieces their
    /// compares flagged are fetched, once each, with a list and a wait of
    /// this thread's own, and what shaders wrote in them goes into title
    /// memory (`Shadow::card_merge_relay`). As [`Host::card_back`], but:
    /// no submission lock; a piece flagged under one range of a plan is
    /// fetched under all ([`flagged_pieces`]); the fetch runs behind
    /// whatever was sent meanwhile, so it may bring a later flight's
    /// bytes, which that flight's landing then finds merged already; and
    /// nothing is sent back up.
    ///
    /// With [`inflight_fetch`] the pieces are first looked for where the
    /// flights' own compare lists put them ([`Host::relay_card_inflight`]);
    /// only a landing that cannot take them from there fetches, as here.
    fn relay_card_back(&self, plans: &[&CardPlan], fetch: &mut Option<RelayFetch>) {
        let _zone = larp_tracy::zone!("relay: card copies back");
        if inflight_fetch() {
            let landed = self.relay_card_inflight(plans);
            inflight_tickets_landed(plans);
            if landed {
                return;
            }
        }
        let differs = {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            work.as_ref().map(|work| (work.differs.1, (work.differs.2 / 4) as usize))
        };
        let mut pieces: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        if let Some((differs, dwords)) = differs {
            // SAFETY: the mapping of the results. The compares of these
            // plans have run, and their dwords are given to no other plan
            // before these are done with (`card_done`).
            let differs = unsafe { std::slice::from_raw_parts(differs as *const u32, dwords) };
            let mut seen = std::collections::HashSet::new();
            for plan in plans {
                let flags: Vec<(usize, u32, bool)> = plan
                    .ranges
                    .iter()
                    .flat_map(|r| {
                        (0..r.span.pieces).map(move |p| {
                            let flagged = !r.compared || differs.get((r.at + p) as usize).is_none_or(|&d| d != 0);
                            (std::sync::Arc::as_ptr(&r.shadow) as usize, r.span.first + p, flagged)
                        })
                    })
                    .collect();
                let fetched = flagged_pieces(&flags);
                for r in &plan.ranges {
                    let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        if !fetched.contains(&(copy, r.span.first + p)) {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo < hi && seen.insert((copy, lo, hi)) {
                            pieces.push((r.shadow.clone(), lo, hi, total));
                            total += (hi - lo) as u64;
                        }
                    }
                    crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
                }
            }
        }
        if pieces.is_empty() {
            if inflight_fetch() {
                // The next merge may be of a flight in the air now, with
                // bytes from when it ran: only sends up to these plans' are
                // older than it.
                if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
                    crate::shadow::relay_fetched(last);
                }
                return;
            }
            // Nothing to fetch: every send so far is older than the next fetch.
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
            return;
        }
        if inflight_fetch() {
            INFLIGHT_STATS[3].fetch_add(1, Ordering::Relaxed);
        }
        if fetch.is_none() {
            *fetch = self.make_relay_fetch();
        }
        let Some(f) = fetch.as_mut() else {
            fail(format_args!("no list, fence or event to fetch what shaders wrote to the card's memory"));
        };
        if f.buffer.as_ref().is_none_or(|b| b.2 < total) {
            let size = total.next_multiple_of(16 << 20);
            f.buffer = self.shared_buffer(Pool::ReadBack, size).map(|(buffer, data)| (buffer, data as usize, size));
        }
        let Some((buffer, data, _)) = f.buffer.clone() else {
            fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
        };
        f.sent += 1;
        let ((allocator, list), fence, event, sent) = (f.list.clone(), f.fence.clone(), f.event, f.sent);
        let waiting = std::time::Instant::now();
        // SAFETY: the list's last run was waited for by this thread; live
        // buffers (the copies are held by the plans); the fence and the
        // event are this thread's.
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                for (shadow, lo, hi, at) in &pieces {
                    list.CopyBufferRegion(&buffer, *at, &shadow.buffer, *lo as u64, (*hi - *lo) as u64);
                    crate::linkbytes::add(crate::linkbytes::Kind::Fetched, (*hi - *lo) as u64);
                }
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                // In the order of the graphics queue, where every send
                // goes: the sends of title bytes so far are ahead of this
                // fetch, every later one behind it. Behind the compute
                // queue's work sent so far too: the copies it reads may be
                // written there; and the compute queue's lists sent after it
                // go behind it ([`Host::behind_fetch`]), so it never reads
                // a piece a later flight is writing.
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                let graphics = &self.queues[crate::queues::GRAPHICS];
                self.order(
                    crate::queues::GRAPHICS,
                    self.signalled[crate::queues::COMPUTE].load(Ordering::Acquire),
                    crate::queues::WHY_SEND,
                );
                crate::asyncres::execute(&graphics, &lists);
                graphics.Signal(&fence, sent)?;
                {
                    let mut mark = RELAY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
                    let told = mark.as_ref().map_or(0, |m| m.told);
                    *mark = Some(FetchMark { fence: fence.clone(), value: sent, told });
                }
                let after = *order;
                drop(order);
                self.card_sent(crate::queues::GRAPHICS);
                fence.SetEventOnCompletion(sent, event)?;
                let waiting = larp_tracy::zone!("wait: the card (card copies fetched)");
                WaitForSingleObject(event, INFINITE);
                drop(waiting);
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})")),
        };
        // This fetch may bring bytes of flights in the air now: their own
        // slots are older than what it puts in the CPU's side there
        // (`relay_card_inflight`). Sends up to `after` are numbered, and the
        // submission numbered `after` may not have its lists on the queue
        // yet; every one before it has (the submission lock).
        if inflight_fetch()
            && after > 1
            && let Some(inflight) = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|w| w.inflight.as_mut())
        {
            inflight.brought.extend(pieces.iter().map(|(shadow, lo, hi, _)| (shadow.clone(), *lo, *hi, after - 1)));
        }
        let us = waiting.elapsed().as_micros() as u64;
        RELAY_STATS[3].fetch_add(us, Ordering::Relaxed);
        {
            use crate::shadow::CARD_STATS;
            CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
            CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
            CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
            CARD_STATS[6].fetch_add(us, Ordering::Relaxed);
        }
        // The pieces' guards opened together, copy by copy, before any is
        // put back.
        for chunk in pieces.chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0)) {
            chunk[0].0.opening(chunk.iter().map(|(_, lo, hi, _)| (*lo, *hi - *lo)));
        }
        let mut title = Vec::new();
        let mut written = 0;
        for (shadow, lo, hi, at) in &pieces {
            // SAFETY: the mapping of the fetched bytes, `total` of them;
            // the copy into it has run.
            let gpu = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, hi - lo) };
            let merged = shadow.card_merge_relay(*lo, gpu, after, &mut title);
            written += merged;
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        // Sends up to `after` are of no use to any later merge; with the
        // fetch inside flights only those up to these plans' are
        // (`fallback_fetched_mark`).
        let landed = plans.iter().map(|p| p.sent_as).max();
        crate::shadow::relay_fetched(fallback_fetched_mark(inflight_fetch(), after, landed));
    }

    /// [`Host::relay_card_back`] with [`inflight_fetch`]: the pieces these
    /// plans' compares flagged are taken from the slots their own compare
    /// lists copied them to ([`CARD_FETCH`]) and merged, plan by plan in the
    /// line's order, with no list or wait of ours. `false` (nothing merged)
    /// if any plan cannot land so; the caller then lands them all the old
    /// way, as without the switch.
    ///
    /// The merge's "fetched after" (`Shadow::card_merge_relay`) is the
    /// plan's own `sent_as`. `QUEUE_ORDER` is raised only in
    /// `Host::card_before`, under the submission lock, and that lock is held
    /// until the submission's lists and its compare's list are on the queue
    /// behind its sync list: so when the compare's list ran, the card had
    /// received exactly the sends 1..=`sent_as` of title bytes and no later
    /// one, which is what the merge's skip of later sends asks. (The old
    /// fetch, by contrast, ran whenever it reached the queue, and took the
    /// count at its own ExecuteCommandLists.)
    ///
    /// When a landing goes the old way instead, all of it does: a fetch the
    /// old way brings the card's bytes as they are now, newer than the slots
    /// of plans in the air then, and merging an older slot after it would
    /// put a flight's bytes back over a later flight's. For the same reason
    /// the bytes such a fetch brought (`CardInflight::brought`) are left
    /// out of the slots of flights whose lists were on the queue ahead of
    /// it: the CPU's side holds what the card held after them there. The
    /// rest of their slots is merged, newer than anything merged there
    /// before. (Left out whole, a flight sent before such a fetch would have
    /// had to land the old way, its fetch taking a later count still: one
    /// overflow kept every landing on the old way while flights were in
    /// the air.) Plans land in the line's order, each plan's slot as it was
    /// right behind its own lists, so every merge here is of bytes at least
    /// as new as the CPU's side holds.
    ///
    /// shortcut: all or nothing per landing, and a plan whose pieces overflow
    /// the slots lands the old way for all its pieces, not only the ones
    /// left out.
    fn relay_card_inflight(&self, plans: &[&CardPlan]) -> bool {
        let _zone = larp_tracy::zone!("relay: card copies fetched in flight");
        use std::sync::Arc;
        type Piece = (Arc<crate::shadow::Shadow>, usize, usize, usize, u64);
        let mut pieces: Vec<Piece> = Vec::new();
        {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            let Some(work) = work.as_ref() else {
                return false;
            };
            let Some(inflight) = &work.inflight else {
                return false;
            };
            let dwords = (work.differs.2 / 4) as usize;
            // SAFETY: the mappings of the results and the tickets. The
            // compares and fetches of these plans have run, and their dwords
            // are given to no other plan before these are done with
            // (`card_done`).
            let (differs, table) = unsafe {
                (
                    std::slice::from_raw_parts(work.differs.1 as *const u32, dwords),
                    std::slice::from_raw_parts((inflight.table.1 as *const u32).add(1), dwords),
                )
            };
            let slots = inflight.fetched.2;
            for plan in plans {
                if plan.ranges.is_empty() {
                    continue;
                }
                if !plan.inflight || plan.ranges.iter().any(|r| !r.compared) {
                    return false;
                }
                // Pieces (copy, number) the compare flagged, with their ticket.
                let mut tickets: std::collections::HashMap<(usize, u32), u32> = std::collections::HashMap::new();
                let mut flags: Vec<(usize, u32, bool)> = Vec::new();
                for r in &plan.ranges {
                    let copy = Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        let at = (r.at + p) as usize;
                        let (Some(&flag), Some(&entry)) = (differs.get(at), table.get(at)) else {
                            return false;
                        };
                        if flag != 0 {
                            if entry == INFLIGHT_NONE {
                                return false;
                            }
                            if !inflight_gets_slot(entry, plan.inflight_landed, slots) {
                                INFLIGHT_STATS[2].fetch_add(1, Ordering::Relaxed);
                                return false;
                            }
                            tickets.insert((copy, r.span.first + p), entry);
                        }
                        flags.push((copy, r.span.first + p, flag != 0));
                    }
                }
                let fetched = flagged_pieces(&flags);
                let mut seen = std::collections::HashSet::new();
                for r in &plan.ranges {
                    let copy = Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        let piece = r.span.first + p;
                        if !fetched.contains(&(copy, piece)) {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo >= hi || !seen.insert((copy, lo, hi)) {
                            continue;
                        }
                        let from = inflight_piece_from(&r.span, p);
                        let Some(&k) = tickets.get(&(copy, piece)) else {
                            return false;
                        };
                        if lo < from || (hi - from) as u64 > INFLIGHT_SLOT {
                            return false;
                        }
                        let slot = inflight.fetched.1 + (k % slots) as usize * INFLIGHT_SLOT as usize;
                        // Bytes a fetch the old way brought after this flight ran.
                        let newer: Vec<(usize, usize)> = inflight
                            .brought
                            .iter()
                            .filter(|b| b.3 >= plan.sent_as && Arc::ptr_eq(&b.0, &r.shadow) && b.1 < hi && b.2 > lo)
                            .map(|b| (b.1, b.2))
                            .collect();
                        for (a, b) in crate::shadow::outside(lo, hi, newer) {
                            pieces.push((r.shadow.clone(), a, b, slot + (a - from), plan.sent_as));
                        }
                    }
                }
            }
        }
        // Outside the lock: no slot of these plans is written over before
        // their tickets are landed (`inflight_tickets_landed`, after this).
        let mut title = Vec::new();
        let (mut written, mut bytes) = (0, 0u64);
        for (shadow, lo, hi, at, after) in &pieces {
            // SAFETY: inside the mapping of the slots (checked above); the
            // copy into it ran in the plan's flight, which the card has run.
            let gpu = unsafe { std::slice::from_raw_parts(*at as *const u8, hi - lo) };
            written += shadow.card_merge_relay(*lo, gpu, *after, &mut title);
            bytes += (hi - lo) as u64;
        }
        for plan in plans {
            for r in &plan.ranges {
                crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
            }
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        INFLIGHT_STATS[0].fetch_add(pieces.len() as u64, Ordering::Relaxed);
        INFLIGHT_STATS[1].fetch_add(bytes, Ordering::Relaxed);
        // The next merge is of a later plan, or a fetch the old way sent now.
        if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
            crate::shadow::relay_fetched(last);
        }
        true
    }

    /// [`late`], on the thread that lands flights: `items` are the first
    /// things of the line, flights the card has run and what follows them.
    /// What their shaders wrote goes into title memory (copies in the
    /// card's memory first, then the others, each byte once whichever
    /// flights declared it); then every flight's ranges are done with;
    /// then, in the line's order, each flight's read-backs, its
    /// bottom-of-pipe writes and the fence signals behind it. Title memory
    /// is complete before the title is told anything.
    fn relay_land(&self, items: Vec<Late>, fetch: &mut Option<RelayFetch>) {
        let _zone = larp_tracy::zone!("relay: land flights");
        let landing = std::time::Instant::now();
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayLand);
        let landed_at = landing;
        {
            let flights: Vec<&Flight> = items
                .iter()
                .filter_map(|l| match l {
                    Late::Run(flight) => Some(flight),
                    _ => None,
                })
                .collect();
            if !flights.is_empty() {
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    // A removed device's fences read as reached (vkd3d-proton
                    // with its fault report and breadcrumbs off), so these are
                    // every flight the line held, the ones the card finished
                    // before the fault among them: which one it stood in is
                    // not known here, so all are named. (With the fault
                    // report on, fences stay blocked and the wait for the
                    // first unfinished flight names it, [`wait_card`].)
                    say_flights(&flights, "landing at the removal", 3, true);
                    let runs: Vec<&HostList> = flights.iter().flat_map(|f| f.order.iter().map(|&i| f.lists[i].host())).collect();
                    fail(format_args!(
                        "host GPU device removed after {} submissions sent ahead of {} lists{}{}",
                        flights.len(),
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                let plans: Vec<&CardPlan> = flights.iter().filter_map(|f| f.card.as_ref()).collect();
                self.relay_card_back(&plans, fetch);
                let mut back: Vec<Declared> = Vec::new();
                for flight in &flights {
                    for (shadow, ranges) in &flight.back {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => {
                                for range in ranges {
                                    if !all.contains(range) {
                                        all.push(*range);
                                    }
                                }
                            }
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                relay_hand_back(&back);
                // Only now, and flight by flight: a range another flight
                // in the air declared too stays closed to refreshes.
                for flight in &flights {
                    release(flight);
                }
                COPY_BACK[0].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
                RELAY_STATS[0].fetch_add(1, Ordering::Relaxed);
                RELAY_STATS[1].fetch_add(flights.len() as u64, Ordering::Relaxed);
            }
        }
        // In the order given: what tells the title the card is done.
        let mut last = 0;
        let mut landed = Vec::new();
        for item in items {
            match item {
                Late::Run(mut flight) => {
                    last = flight.number;
                    if flight.queue == crate::queues::GRAPHICS {
                        crate::longframe::flight_landed(flight.sent_mark, landed_at);
                    }
                    for (run, &i) in flight.order.iter().enumerate() {
                        crate::cardzones::layers_landed(&mut flight.layers, run, flight.sent_at);
                        read_backs(flight.lists[i].host());
                        crate::cardzones::landed(flight.queue, flight.lists[i].host(), flight.sent_at);
                    }
                    crate::cardzones::layers_landed(&mut flight.layers, usize::MAX, flight.sent_at);
                    if let Some(card) = flight.card {
                        self.card_done(card);
                    }
                    landed.push((flight.lists, flight.order));
                }
                Late::Write(at, what, bytes, _) => what.write(at as *mut u8, bytes),
                Late::Signal(fence, value) => crate::fence::set_late(fence.as_this(), value),
            }
        }
        if last > 0 {
            FINISHED.store(last, Ordering::Release);
            crate::removalages::landed();
            presents_landed(last);
            crate::capture::landed(last);
        }
        self.log_messages();
        {
            let mut line = line();
            let Line {
                line: items,
                written,
                by_copy,
                lists,
                settling,
                poke,
                landed: kept,
                in_hand,
                ..
            } = &mut *line;
            if !landed.is_empty() {
                let at = std::time::Instant::now();
                kept.extend(landed.into_iter().map(|(lists, order)| (at, lists, order)));
                let waiting: usize = kept.iter().map(|(_, lists, _)| lists.len()).sum();
                LAND_STATS[0].fetch_max(waiting as u64, Ordering::Relaxed);
            }
            in_hand.clear();
            // What is still in the air, from the flights that are.
            written.clear();
            by_copy.clear();
            *lists = 0;
            let mut ranges = Vec::new();
            let mut copy_ranges = Vec::new();
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    for (shadow, r) in &flight.back {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.extend(r.iter().copied());
                        copy_ranges.extend(r.iter().map(|&(a, b)| (owner, a, b)));
                    }
                    ranges.extend(flight.backs.iter().copied());
                    copy_ranges.extend(flight.backs.iter().map(|&(a, b)| (0, a, b)));
                    for (owner, a, b) in closed_in_line(&flight.closed) {
                        ranges.push((a, b));
                        copy_ranges.push((owner, a, b));
                    }
                }
            }
            join_ranges(written, ranges);
            join_copy_ranges(by_copy, copy_ranges);
            in_air_changed(written, by_copy);
            *settling = false;
            // What queues hold is looked at by the helper thread (it takes
            // locks a waiter may hold); the landed lists are reset by the
            // lander ([`lander`]), which this landing's notice wakes: not
            // here, where every settle waits for the landing to end.
            *poke = true;
        }
        LINE_MOVED.notify_all();
        LINE_LANDED.notify_all();
        // Only now, with no lock held and the waiters woken: the drops need
        // neither the line's lock nor the submission lock, and no waiter
        // counts on these objects being gone when it wakes (a settle is for
        // title memory, a fence, a value or the count of lists in the air,
        // all set above; the card's budget figures are read, not waited on).
        if last > 0 {
            bury(last);
        }
        RELAY_STATS[4].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    /// After a submission ran, for copies in the card's memory: the pieces
    /// of the declared ranges that the compare found differing (all of a
    /// range it did not compare) are fetched, with one more wait for the
    /// card, and what shaders wrote in them goes into title memory.
    /// `submitted` holds the last values signalled on the queues' fences
    /// (the fetch goes to the graphics queue). `seen` holds the pieces
    /// fetched already since the card was last waited for (several
    /// submissions settled together name the same ones).
    fn card_back(
        &self,
        plan: &CardPlan,
        submitted: &mut [u64; 2],
        seen: &mut std::collections::HashSet<(usize, usize, usize)>,
    ) {
        let _zone = larp_tracy::zone!("card copies back");
        if plan.ranges.is_empty() {
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        // SAFETY: the mapping of the results, which the compare (it has
        // run) wrote.
        let differs = unsafe { std::slice::from_raw_parts(work.differs.1 as *const u32, (work.differs.2 / 4) as usize) };
        // The pieces to fetch: the range, the offsets in its copy, and
        // where the bytes come down.
        let mut pieces: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        for (i, r) in plan.ranges.iter().enumerate() {
            for p in 0..r.span.pieces {
                if r.compared && differs[(r.at + p) as usize] == 0 {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                if lo < hi && seen.insert((std::sync::Arc::as_ptr(&r.shadow) as usize, lo, hi)) {
                    pieces.push((i, lo, hi, total));
                    total += (hi - lo) as u64;
                }
            }
            crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
        }
        let mut written = vec![0usize; plan.ranges.len()];
        if !pieces.is_empty() {
            if work.fetched.as_ref().is_none_or(|f| f.2 < total) {
                let size = total.next_multiple_of(16 << 20);
                work.fetched =
                    self.shared_buffer(Pool::ReadBack, size).map(|(buffer, data)| (buffer, data as usize, size));
            }
            let Some((fetched, data, _)) = &work.fetched else {
                fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
            };
            let waiting = std::time::Instant::now();
            let (allocator, list) = &work.fetch;
            // SAFETY: the list's last run was waited for; live buffers; the
            // fence and event are ours, under the submission lock.
            let ran = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    for &(i, lo, hi, at) in &pieces {
                        list.CopyBufferRegion(fetched, at, &plan.ranges[i].shadow.buffer, lo as u64, (hi - lo) as u64);
                        crate::linkbytes::add(crate::linkbytes::Kind::Fetched, (hi - lo) as u64);
                    }
                    list.Close()?;
                    crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
                    self.card_sent(crate::queues::GRAPHICS);
                    let value = self.signal(submitted, crate::queues::GRAPHICS)?;
                    self.fences[crate::queues::GRAPHICS].SetEventOnCompletion(value, self.event)?;
                    let was_working = working(false);
                    wait_card(self.event, "a submission waited for at once");
                    stood(waiting);
                    working(was_working);
                    Ok(())
                })()
            };
            if let Err(e) = ran {
                fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})"));
            }
            {
                use crate::shadow::CARD_STATS;
                CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
                CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
                CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
                CARD_STATS[6].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            // The pieces' guards opened together, copy by copy, before
            // any is put back.
            for chunk in pieces.chunk_by(|a, b| a.0 == b.0) {
                plan.ranges[chunk[0].0].shadow.opening(chunk.iter().map(|&(_, lo, hi, _)| (lo, hi - lo)));
            }
            let mut title = Vec::new();
            for &(i, lo, hi, at) in &pieces {
                // SAFETY: the mapping of the fetched bytes, `total` of
                // them; the copy into it has run.
                let gpu = unsafe { std::slice::from_raw_parts((*data + at as usize) as *const u8, hi - lo) };
                let merged = plan.ranges[i].shadow.card_merge(lo, gpu, &mut title);
                written[i] += merged;
            }
        }
        for (r, written) in plan.ranges.iter().zip(written) {
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            let (from, to) = r.declared;
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
            let _ = (from, to);
        }
    }

    /// Runs closed lists and waits for them, and with [`late`] for
    /// everything sent to the card before them, which is settled first.
    pub(crate) fn execute(&self, runs: &[&HostList]) {
        let _ = self.submit(runs, false, false, crate::queues::GRAPHICS, [0; 2]);
    }

    /// Host queue `queue` runs nothing sent to it from here on before the
    /// other queue has run what is signalled on its fence up to `value` (a
    /// value signalled already): a wait on the queue, unless it was told
    /// to wait for that much before. Counted for `why` (a `WHY_` place of
    /// `crate::queues`) if a wait was put on the queue. Taken under the
    /// lock of [`Host::waited`], so that whatever any thread sends to the
    /// queue after it returns is behind the wait.
    fn order(&self, queue: usize, value: u64, why: usize) -> bool {
        let mut waited = self.waited.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a plain query.
        if value <= waited[queue] || unsafe { self.fences[crate::queues::other(queue)].GetCompletedValue() } >= value {
            return false;
        }
        // SAFETY: our queue and the other queue's fence, at a value whose
        // signal is on that queue.
        if let Err(e) = unsafe { self.queues[queue].Wait(&self.fences[crate::queues::other(queue)], value) } {
            fail(format_args!("a host queue could not be told to wait for the other ({e})"));
        }
        waited[queue] = value;
        crate::queues::waited(queue, why);
        crate::cardzones::behind(queue, crate::cardzones::WAIT_OTHER);
        // For the card's clock: the queue stands at this wait once what
        // was sent to it so far has run, until the other reaches `value`.
        if let Some(clock) = self.card_clock() {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let before = state.sent[queue];
            state.waits[queue].push_back((before, value));
            drop(state);
            clock.waits[queue].notify_one();
        }
        true
    }

    /// What host queue `queue`'s clock reads now, the clock its lists'
    /// timestamps are taken from, and its ticks a second.
    pub(crate) fn queue_clock(&self, queue: usize) -> Option<(u64, u64)> {
        let (mut card, mut ours) = (0, 0);
        // SAFETY: plain queries of our queue.
        unsafe {
            self.queues[queue].GetClockCalibration(&mut card, &mut ours).ok()?;
            Some((card, self.queues[queue].GetTimestampFrequency().ok()?))
        }
    }

    /// Signals host queue `queue`'s fence behind what was sent to it: the
    /// value (`submitted` is the submission lock's).
    fn signal(&self, submitted: &mut [u64; 2], queue: usize) -> windows::core::Result<u64> {
        submitted[queue] += 1;
        let value = submitted[queue];
        // SAFETY: our queue and its fence.
        unsafe { self.queues[queue].Signal(&self.fences[queue], value) }?;
        self.signalled[queue].store(value, Ordering::Release);
        Ok(value)
    }

    /// Sends a submission's `lists` to host queue `queue` and signals its
    /// fence behind them: the value. Counted as sent beside the other
    /// queue's work where that queue has work the card may still run that
    /// this one was not told to wait for (diagnostics).
    fn send_lists(
        &self,
        submitted: &mut [u64; 2],
        queue: usize,
        lists: &[Option<ID3D12CommandList>],
    ) -> windows::core::Result<u64> {
        // (None where every list of the submission was left out: then only
        // the signal is sent.)
        if !lists.is_empty() {
            crate::cardzones::sending(self, queue);
            // SAFETY: closed lists and our queue.
            unsafe { crate::asyncres::execute(&self.queues[queue], lists) };
        }
        #[cfg(feature = "diagnostics")]
        {
            let other = crate::queues::other(queue);
            let waited = self.waited.lock().unwrap_or_else(|e| e.into_inner())[queue];
            // SAFETY: a plain query.
            let done = unsafe { self.fences[other].GetCompletedValue() };
            crate::queues::sent(queue, self.signalled[other].load(Ordering::Acquire) > waited.max(done));
        }
        #[cfg(not(feature = "diagnostics"))]
        crate::queues::sent(queue, false);
        self.signal(submitted, queue)
    }

    /// [`Host::send_lists`] in groups: `lists` up to each of `ends` (places
    /// in `lists`, rising, each below its length) go to the queue with the
    /// fence signalled behind them, then the rest as `send_lists` sends
    /// them. The fence values behind the groups that `ends` closes, in
    /// order, and the value behind the last. A group's signal is reached
    /// once the card has run everything sent to the queue up to it: the
    /// mark from which a bottom-of-pipe write at the end of its last list
    /// counts ([`late_met`]).
    fn send_groups(
        &self,
        submitted: &mut [u64; 2],
        queue: usize,
        lists: &[Option<ID3D12CommandList>],
        ends: &[usize],
    ) -> windows::core::Result<(Vec<u64>, u64)> {
        let mut marks = Vec::with_capacity(ends.len());
        let mut start = 0;
        for &end in ends {
            crate::cardzones::sending(self, queue);
            // SAFETY: closed lists and our queue.
            unsafe { crate::asyncres::execute(&self.queues[queue], &lists[start..end]) };
            marks.push(self.signal(submitted, queue)?);
            crate::queues::marked(queue);
            start = end;
        }
        let last = self.send_lists(submitted, queue, &lists[start..])?;
        Ok((marks, last))
    }

    /// The flights of host queue `of` the card may still be running whose
    /// fence value is above `floor`, oldest first, each with what it
    /// touches (`None`: not known), given to `f` under the line's lock,
    /// with the value of `of`'s fence the other queue was told to wait for
    /// so far ([`Host::order`]). `None` if there are none.
    fn flights<R>(&self, of: usize, floor: u64, f: impl FnOnce(&[(u64, Option<&Touch>)], u64) -> R) -> Option<R> {
        let latest = self.signalled[of].load(Ordering::Acquire);
        let waited = self.waited.lock().unwrap_or_else(|e| e.into_inner())[crate::queues::other(of)];
        // SAFETY: a plain query.
        let done = unsafe { self.fences[of].GetCompletedValue() };
        let floor = floor.max(done);
        if latest <= floor {
            return None;
        }
        let line = line();
        let flights: Vec<(u64, Option<&Touch>)> = line
            .line
            .iter()
            .filter_map(|item| match item {
                Late::Run(flight) if flight.queue == of && flight.fence > floor => Some((flight.fence, flight.touch.as_deref())),
                _ => None,
            })
            .collect();
        if flights.is_empty() {
            return None;
        }
        Some(f(&flights, waited))
    }

    /// Before a send of the layer's to the graphics queue (title bytes,
    /// textures, tile mappings, copies on the card): behind every compute
    /// flight in the air, as what the title's shaders read through views
    /// picked from a heap is not tracked. Counted as a send if `touches`
    /// says a flight names what it writes, else as could not tell, by the
    /// send's `kind` (a `SEND_` place of `crate::queues`). The send is
    /// marked for the compute queue's lists ([`Host::sends_signal`]).
    fn graphics_send(&self, kind: usize, touches: impl Fn(&Touch) -> bool) {
        self.graphics_send_of(kind, false, touches);
    }

    /// [`Host::graphics_send`] of bytes the title wrote into its textures:
    /// with [`trust_title_uploads`] behind a flight that names one of them
    /// only, unless `kept` (one of them a flight may read or write with no
    /// word of it: filled before, or written by shaders).
    fn title_bytes_send(&self, kind: usize, kept: bool, touches: impl Fn(&Touch) -> bool) {
        self.graphics_send_of(kind, !kept && trust_title_uploads(), touches);
    }

    fn graphics_send_of(&self, kind: usize, trusted: bool, touches: impl Fn(&Touch) -> bool) {
        self.sends_made.store(true, Ordering::Relaxed);
        let decided = self.flights(crate::queues::COMPUTE, 0, |flights, waited| {
            let live: Vec<_> = flights.iter().filter(|f| f.0 > waited).collect();
            let latest = live.last()?.0;
            Some((latest, live.iter().any(|(_, t)| t.is_none_or(&touches))))
        });
        if let Some(Some((latest, named))) = decided {
            if trusted && !named {
                return;
            }
            let why = if named { crate::queues::WHY_SEND } else { crate::queues::WHY_UNTOLD };
            if self.order(crate::queues::GRAPHICS, latest, why) && !named {
                crate::queues::untold_send(kind);
            }
        }
    }

    /// After a submission's sends to the graphics queue (if it made any):
    /// the graphics queue's fence is signalled behind them, and the value is
    /// what every compute queue submission from here on goes behind
    /// ([`Host::compute_lists`]), whatever ran on the graphics queue after
    /// it.
    fn sends_signal(&self, submitted: &mut [u64; 2], late: bool) {
        if !self.sends_made.swap(false, Ordering::Relaxed) || !late {
            return;
        }
        match self.signal(submitted, crate::queues::GRAPHICS) {
            Ok(value) => self.sends_at.store(value, Ordering::Release),
            Err(e) => fail(format_args!("the sends to the graphics queue could not be followed by a signal ({e})")),
        }
    }

    /// Tile mappings of reserved buffers (`crate::sparse`) go to the
    /// graphics queue ahead of the submission's lists: `send` puts them on
    /// the queue it is given. With `unmaps` (mappings taken out) the queue
    /// goes behind every compute flight in the air first
    /// ([`Host::graphics_send`]): a list that holds nothing of the tiles
    /// may still run there. New mappings need no wait: nothing sent before
    /// them reaches their tiles. Either way the send is marked, so that every
    /// compute submission from here on goes behind it ([`Host::sends_signal`]).
    pub(crate) fn tiles_send(&self, unmaps: bool, send: impl FnOnce(&ID3D12CommandQueue)) {
        if unmaps {
            self.graphics_send(crate::queues::SEND_TILES, |_| false);
        } else {
            self.sends_made.store(true, Ordering::Relaxed);
        }
        crate::submitzones::host(|| send(&self.queues[crate::queues::GRAPHICS]));
    }

    /// Chunks of reserved buffers moved to other heaps (`crate::sparse::moves`,
    /// `LARP_TILE_COMPACT`), ahead of submission `number`'s lists, under the
    /// submission lock: the graphics queue goes behind every copy sent to the
    /// copy queue so far (with `geometry`: the pieces' buffers, which it
    /// writes) and behind every compute flight in the air ([`Host::graphics_send`]:
    /// a list that writes a chunk may run there); then one list `record`s the
    /// copies of the chunks' bytes into their new memory, and `map` puts the
    /// new mappings on the queue behind it. A list or a queue that runs later
    /// reads the same bytes at the same addresses. With `geometry` the
    /// mappings' fence is signalled behind them, so the copy queue's next
    /// copies land in the new memory ([`Host::geometry_tiles_sent`]). False
    /// (nothing sent, nothing mapped) where no list could be had or recorded.
    pub(crate) fn tiles_move_send(
        &self,
        number: u64,
        geometry: bool,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
        map: impl FnOnce(&ID3D12CommandQueue),
    ) -> bool {
        let _zone = larp_tracy::zone!("tile moves");
        if geometry {
            self.tiles_behind_copies();
        }
        self.graphics_send(crate::queues::SEND_TILES, |_| false);
        let Some((lease, list)) = self.small_list() else {
            return false;
        };
        crate::cardzones::layer(&list, true, "layer: tile moves");
        record(&list);
        crate::cardzones::layer_close(&list);
        // SAFETY: an open list of ours, recorded above.
        let sent = crate::submitzones::host(|| -> windows::core::Result<()> {
            unsafe { list.Close() }?;
            let closed: ID3D12CommandList = list.cast()?;
            // SAFETY: a closed list of ours and our queue.
            unsafe { crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &[Some(closed)]) };
            Ok(())
        });
        if let Err(e) = sent {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = %e, "tile moves: the copies could not be sent: none moved (said once)");
            });
            return false;
        }
        keep_small(number, (lease, list), Vec::new());
        self.card_sent(crate::queues::GRAPHICS);
        crate::submitzones::host(|| map(&self.queues[crate::queues::GRAPHICS]));
        if geometry {
            self.geometry_tiles_sent();
        }
        true
    }

    /// The graphics queue goes behind every copy sent to the copy queue so far, before tile
    /// mappings of the pieces' buffers, which the copy queue writes (`crate::sparse::send`,
    /// under the submission lock).
    pub(crate) fn tiles_behind_copies(&self) {
        self.behind_copies(crate::queues::GRAPHICS);
    }

    /// A send mapped chunks of the pieces' buffers on the graphics queue
    /// (`crate::sparse::send`, under the submission lock): a fence of
    /// their own is signalled behind them there, for the copy queue
    /// ([`Host::copies_behind_tiles`]). The queues' own fences are left to
    /// the submissions.
    pub(crate) fn geometry_tiles_sent(&self) {
        let value = self.tiles_sent.load(Ordering::Relaxed) + 1;
        // SAFETY: our queue and a fence of ours.
        if let Err(e) = unsafe { self.queues[crate::queues::GRAPHICS].Signal(&self.tiles_fence, value) } {
            fail(format_args!("the tile mappings' fence could not be signalled on the graphics queue ({e})"));
        }
        self.tiles_sent.store(value, Ordering::Relaxed);
    }

    /// The copy queue runs nothing sent to it from here on before the
    /// graphics queue has mapped every chunk of the pieces' buffers whose
    /// mapping was sent to it so far: a wait on the copy queue for the mappings' fence,
    /// unless it waits for that much already or the fence has reached it.
    /// Under the submission lock, as the sends are. No queue waits for
    /// what is sent after its own wait: the fence's signal is on the
    /// graphics queue before this wait is on the copy queue, and a host
    /// queue's wait for the copy queue ([`Host::behind_copies`]) is for a
    /// signal the copy queue got before or gets behind this.
    fn copies_behind_tiles(&self) {
        let value = self.tiles_sent.load(Ordering::Relaxed);
        if value <= self.tiles_waited.load(Ordering::Relaxed) {
            return;
        }
        self.tiles_waited.store(value, Ordering::Relaxed);
        // SAFETY: a plain query.
        if unsafe { self.tiles_fence.GetCompletedValue() } >= value {
            return;
        }
        // SAFETY: our queue and a fence of ours, at a value whose signal is
        // on the graphics queue.
        if let Err(e) = unsafe { self.copy_queue.Wait(&self.tiles_fence, value) } {
            fail(format_args!("the copy queue could not be told to wait for the tile mappings ({e})"));
        }
        feedscatter::PUT.fetch_add(1, Ordering::Relaxed);
        crate::pieces::copies_waited();
    }

    /// Ahead of a send with pieces' bytes: where `refills` (a copy writes a
    /// live piece's bytes again), the copy queue runs nothing sent to it from
    /// here on before each host queue has run the lists sent to it so far,
    /// which may read those bytes. Else the copy may land while a list still
    /// reads the piece (a vertex buffer read half old and half new). A
    /// piece's first bytes go into memory no list sent before reads.
    /// `LARP_PIECES_COPY_ORDER`: `fills` (waits where a copy is a refill),
    /// `all` (ahead of every send with pieces' bytes); unset, never. Ported
    /// from ka1qux/clancy-larp 763caa3f.
    ///
    /// Under the submission lock, as the sends and every signal of the host
    /// queues' fences are: the value waited for is already on its queue, and a
    /// host queue waits only for copy signals sent before this, so no queue
    /// waits for one behind its own wait.
    fn pieces_behind_queues(&self, refills: bool) {
        static ORDER: OnceLock<PiecesOrder> = OnceLock::new();
        static WAITED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
        let order = *ORDER.get_or_init(|| {
            let order = pieces_order_for(std::env::var("LARP_PIECES_COPY_ORDER").ok().as_deref());
            if order != PiecesOrder::Off {
                tracing::info!(?order, "copy queue: pieces' copies wait for the host queues' lists (LARP_PIECES_COPY_ORDER)");
            }
            order
        });
        match order {
            PiecesOrder::Off => return,
            PiecesOrder::Fills if !refills => return,
            PiecesOrder::Fills | PiecesOrder::All => {}
        }
        for queue in [crate::queues::GRAPHICS, crate::queues::COMPUTE] {
            let value = self.signalled[queue].load(Ordering::Acquire);
            if value <= WAITED[queue].load(Ordering::Relaxed) {
                continue;
            }
            WAITED[queue].store(value, Ordering::Relaxed);
            // SAFETY: a plain query.
            if unsafe { self.fences[queue].GetCompletedValue() } >= value {
                continue;
            }
            // SAFETY: the copy queue and a host queue's fence, at a value
            // whose signal is on that queue.
            if let Err(e) = unsafe { self.copy_queue.Wait(&self.fences[queue], value) } {
                fail(format_args!("the copy queue could not be told to wait for a host queue ({e})"));
            }
            feedscatter::PUT.fetch_add(1, Ordering::Relaxed);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::info!("copy queue: the first wait for a host queue ahead of a pieces' copy"));
            crate::pieces::host_queue_waited();
        }
    }

    /// The title's waits put a submission to host queue `queue` behind the
    /// flights `after` names (per host queue, [`Host::execute_late`]): the
    /// other queue's fence value its work is behind by the title's waits,
    /// this one's or an earlier one's on the same queue. What is above it
    /// on the other queue the title left unordered against this submission.
    fn title_ordered(&self, queue: usize, after: [u64; 2]) -> u64 {
        let other = after[crate::queues::other(queue)];
        self.ordered[queue].fetch_max(other, Ordering::AcqRel).max(other)
    }

    /// Before a graphics queue submission's lists (what they touch `g`) go
    /// to the card: behind each compute flight in the air they share
    /// something with ([`meet`]), behind every compute flight if the
    /// layer takes a texture a flight may read through a view picked from
    /// a heap to a copy layout ([`untold`]), and behind a compute flight
    /// whose copy back takes a texture to a copy layout that the lists may
    /// reach so ([`bracketed`]). `floor` is the compute queue's fence value
    /// the title's waits put them behind ([`Host::title_ordered`]).
    fn graphics_lists(&self, g: &Touch, floor: u64) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let Some((shared, untold)) =
            self.flights(COMPUTE, floor, |flights, waited| across(GRAPHICS, g, flights, waited, floor))
        else {
            return;
        };
        self.order(GRAPHICS, shared, crate::queues::WHY_SHARED);
        if let Some((latest, found)) = untold {
            let waited = self.order(GRAPHICS, latest, crate::queues::WHY_UNTOLD);
            crate::queues::untold_textures(GRAPHICS, found, waited);
        }
    }

    /// Before a compute queue submission's lists (what they touch `c`) go
    /// to the card: behind what they need of the graphics queue, and no
    /// more. One wait, for the furthest of
    /// - `title`, the graphics queue's fence value behind the list that
    ///   ends at the bottom-of-pipe write that met the title's value waits
    ///   before them (the flight's own if the write did not end its list);
    /// - with `setup` (a title list with a wait for earlier work), all sent
    ///   to the graphics queue so far;
    /// - the layer's last sends ([`Host::sends_signal`]): its own, or an
    ///   earlier submission's;
    /// - each graphics flight in the air they share something with
    ///   ([`meet`]), every one if the layer takes a texture a flight may
    ///   read through a view picked from a heap to a copy layout
    ///   ([`untold`]), and one whose copy back takes a texture to a copy
    ///   layout that the lists may reach so ([`bracketed`]);
    ///
    /// counted for the reason that asked the furthest (the title's first on
    /// a tie, then a setup list's, the sends', what both touch). `floor` is
    /// the graphics queue's fence value the title's waits put them behind
    /// ([`Host::title_ordered`]).
    fn compute_lists(&self, c: &Touch, title: u64, floor: u64, setup: bool) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let mut need = (title, crate::queues::WHY_TITLE);
        let mut raise = |value: u64, why: usize| {
            if value > need.0 {
                need = (value, why);
            }
        };
        if setup {
            raise(self.signalled[GRAPHICS].load(Ordering::Acquire), crate::queues::WHY_SETUP);
        }
        raise(self.sends_at.load(Ordering::Acquire), crate::queues::WHY_SEND);
        let mut found = [0; 2];
        if let Some((shared, untold)) = self.flights(GRAPHICS, floor, |flights, waited| across(COMPUTE, c, flights, waited, floor)) {
            raise(shared, crate::queues::WHY_SHARED);
            if let Some((latest, textures)) = untold {
                raise(latest, crate::queues::WHY_UNTOLD);
                found = textures;
            }
        }
        let (value, why) = need;
        let waited = self.order(COMPUTE, value, why) && why == crate::queues::WHY_UNTOLD;
        if found != [0; 2] {
            crate::queues::untold_textures(COMPUTE, found, waited);
        }
    }

    /// A compute queue submission's lists go behind the relay's last fetch
    /// of card copies' pieces on the graphics queue ([`RELAY_FETCH`]), if
    /// the card has not run it: a wait on the relay's own fence. Called
    /// with [`QUEUE_ORDER`] held up to the lists' `ExecuteCommandLists`, so
    /// that a fetch is either behind them (it waits for every compute flight
    /// sent before it) or ahead of them. (Not in the card's clock's waits:
    /// the compute queue counts as running while it stands there.)
    fn behind_fetch(&self) {
        let mark = {
            let mut mark = RELAY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
            match mark.as_mut() {
                Some(m) if m.told < m.value => {
                    m.told = m.value;
                    Some((m.fence.clone(), m.value))
                }
                _ => None,
            }
        };
        let Some((fence, value)) = mark else { return };
        // SAFETY: a plain query.
        if unsafe { fence.GetCompletedValue() } >= value {
            return;
        }
        // SAFETY: our queue and the relay's fence, at a value whose signal
        // is on the graphics queue.
        if let Err(e) = unsafe { self.queues[crate::queues::COMPUTE].Wait(&fence, value) } {
            fail(format_args!("the compute queue could not be told to wait for the relay's fetch ({e})"));
        }
        crate::queues::waited(crate::queues::COMPUTE, crate::queues::WHY_FETCH);
        crate::cardzones::behind(crate::queues::COMPUTE, crate::cardzones::WAIT_FETCH);
    }

    /// A queue's submission with [`late`]: the host lists `lists`, taken
    /// from the title's, go to the card in `order` on host queue `queue`
    /// (`crate::queues`), behind the flights whose fence values `after`
    /// names per host queue (the title's value waits before them met by
    /// those flights' bottom-of-pipe writes), and are not waited for.
    /// They join the line of flights and are settled, with the others in
    /// the air, at the next point where what they do can be observed
    /// ([`late`] lists those points); their host lists are reset and kept
    /// for reuse then, as a queue does for the lists it ran.
    pub(crate) fn execute_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, queue: usize, after: [u64; 2]) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        self.sweep_outside_lock(true);
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        self.execute_late_locked(&mut submitted, lists, order, queue, after);
    }

    /// [`Host::execute_late`] with `self.submitted` already held by the caller
    /// (used by [`sendprep::execute`] so a split submission's groups are planned
    /// and sent atomically without interleaving from other submission paths).
    pub(super) fn execute_late_locked(
        &self,
        submitted: &mut [u64; 2],
        lists: Vec<crate::list::Detached>,
        order: Vec<usize>,
        queue: usize,
        after: [u64; 2],
    ) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        // The profiler's zones of what is done here around the submission.
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Join);
        late_threads();
        let submitting = crate::submitzones::mark();
        // Its stages counted as `Host::submit`'s are (`LARP_SUBMIT_TIMES=1`):
        // the joined submissions are most of a frame's.
        let _stages = crate::submitzones::submission();
        let sent = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            self.submit_locked(submitted, &runs, true, false, queue, after)
        };
        crate::submitzones::add(crate::submitzones::Place::JoinSubmit, submitting);
        let Some(sent) = sent else {
            // (Not reached: a submission sent ahead always comes back.)
            crate::list::recycle(lists, &order);
            return;
        };
        let locking = crate::submitzones::mark();
        let most = {
            let mut line = line();
            crate::submitzones::add(crate::submitzones::Place::JoinLock, locking);
            let joining = crate::submitzones::mark();
            let Line { line: items, written, by_copy, lists: flying, .. } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.backs.iter().copied())
                    .chain(closed_in_line(&sent.closed).map(|(_, a, b)| (a, b))),
            );
            join_copy_ranges(
                by_copy,
                sent.back
                    .iter()
                    .flat_map(|(shadow, ranges)| {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.iter().map(move |&(a, b)| (owner, a, b))
                    })
                    .chain(sent.backs.iter().map(|&(a, b)| (0, a, b)))
                    .chain(closed_in_line(&sent.closed)),
            );
            in_air_changed(written, by_copy);
            crate::submitzones::add(crate::submitzones::Place::JoinRanges, joining);
            *flying += order.len();
            items.push(Late::Run(Flight {
                number: sent.number,
                queue: sent.queue,
                fence: sent.fence,
                lists,
                order,
                card: sent.card,
                back: sent.back,
                closed: sent.closed,
                backs: sent.backs,
                touch: sent.touch,
                layers: sent.layers,
                sent_at: sent.sent_at,
                sent_mark: sent.sent_mark,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes, mark)| Late::Write(at, what, bytes, mark)));
            *flying >= late_most()
        };
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        RELAY_MOVED.notify_one();
        crate::submitzones::to(crate::submitzones::Place::Most);
        if most {
            // Until there are fewer, not until there are none.
            let most = late_most();
            let waiting = crate::submitzones::mark();
            relay_wait(WHY_MOST, move |line| line.lists < most);
            crate::submitzones::add(crate::submitzones::Place::JoinMost, waiting);
        } else {
            LINE_MOVED.notify_one();
        }
        // (The lists of landed flights are reset by the lander, which each
        // landing wakes: not here, on the thread the frame waits for, nor
        // on the relay, whose landings every settle waits for.)
    }

    /// Runs `list`, a closed list of frame generation's
    /// (`crate::dlssfg`), on the graphics queue, behind everything sent to
    /// it so far, and signals `fence` with `value` behind it. The list
    /// reads the texture the title presents and textures of the caller's
    /// own, and writes those and the swap chain's buffer: nothing a flight
    /// lands, so it is no flight and nothing settles for it.
    pub(crate) fn run_own(&self, list: &ID3D12GraphicsCommandList, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        // SAFETY: a closed list, our queue and the caller's fence.
        unsafe {
            crate::asyncres::execute(&self.queues[crate::queues::GRAPHICS], &[Some(list.cast()?)]);
            self.queues[crate::queues::GRAPHICS].Signal(fence, value)?;
        }
        self.card_sent(crate::queues::GRAPHICS);
        Ok(())
    }

    /// Sends `list`, a closed list of ours (the present's copy), as a
    /// flight ([`late`]): not waited for, settled with the
    /// others. The caller keeps the list and does not reset it before the
    /// submission whose number comes back has finished ([`FINISHED`]); 0 if
    /// it ran and was waited for after all.
    fn execute_own(&self, list: &HostList) -> u64 {
        late_threads();
        let Some((submitted, sent)) = self.submit(&[list], true, true, crate::queues::GRAPHICS, [0; 2]) else {
            return 0;
        };
        let number = sent.number;
        {
            let mut line = line();
            let Line { line: items, written, by_copy, lists: flying, .. } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.backs.iter().copied())
                    .chain(closed_in_line(&sent.closed).map(|(_, a, b)| (a, b))),
            );
            join_copy_ranges(
                by_copy,
                sent.back
                    .iter()
                    .flat_map(|(shadow, ranges)| {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.iter().map(move |&(a, b)| (owner, a, b))
                    })
                    .chain(sent.backs.iter().map(|&(a, b)| (0, a, b)))
                    .chain(closed_in_line(&sent.closed)),
            );
            in_air_changed(written, by_copy);
            *flying += 1;
            items.push(Late::Run(Flight {
                number,
                queue: sent.queue,
                fence: sent.fence,
                lists: Vec::new(),
                order: Vec::new(),
                card: sent.card,
                back: sent.back,
                closed: sent.closed,
                backs: sent.backs,
                touch: sent.touch,
                layers: sent.layers,
                sent_at: sent.sent_at,
                sent_mark: sent.sent_mark,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes, mark)| Late::Write(at, what, bytes, mark)));
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        LINE_MOVED.notify_one();
        RELAY_MOVED.notify_one();
        drop(submitted);
        number
    }

    /// Waits until the thread that lands flights ([`relay_worker`]) has
    /// landed everything in the air ([`late`]) and nothing is being landed.
    /// Every point that settled the flights comes here, so each still sees
    /// title memory, fences and bottom-of-pipe values as after a settle.
    /// `submitted` is the submission lock's value (held by the caller; the
    /// landing thread never takes it); `why` one of the `WHY_` places.
    /// Nothing happens if nothing flies.
    fn settle(&self, _submitted: &mut [u64; 2], why: usize) {
        if !late() {
            return;
        }
        let _zone = larp_tracy::zone!("settle: every flight landed", "why {why}");
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
        relay_wait(why, |line| line.line.is_empty() && !line.settling);
    }

    /// Runs [`sweep_unlocked`] outside `self.submitted.lock()` without settling
    /// the GPU pipeline (default mode, when `LARP_SWEEP_SETTLE != 1`).
    pub(super) fn sweep_outside_lock(&self, late: bool) {
        if sweep_settle_on() {
            return;
        }
        tick();
        let behind = late && flying();
        static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static SWEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let now = now_ms();
        if should_sweep_before_submit(behind, now, SWEPT.load(Ordering::Relaxed))
            && let Some(_guard) = try_enter_sweep(&SWEEPING)
        {
            sweep_unlocked();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        }
    }

    /// [`Host::execute`], or with `late` the first half of
    /// [`Host::execute_late`]: the lists are prepared and sent to host
    /// queue `queue` (the graphics queue without `late`), behind the flights
    /// `after` names, and what is to be done once they have run comes back
    /// with the submission lock still held.
    fn submit<'a>(
        &'a self,
        runs: &[&HostList],
        late: bool,
        own: bool,
        queue: usize,
        after: [u64; 2],
    ) -> Option<(std::sync::MutexGuard<'a, [u64; 2]>, Sent)> {
        // The profiler's zones of the stages from here to the return.
        let _zones = crate::submitzones::submission();
        if !sweep_settle_on() {
            crate::submitzones::to(crate::submitzones::Place::Sweep);
            self.sweep_outside_lock(late);
            crate::submitzones::to(crate::submitzones::Place::Lock);
        }
        // One submission at a time from preparation to copy-back.
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        let sent = self.submit_locked(&mut submitted, runs, late, own, queue, after)?;
        Some((submitted, sent))
    }

    /// [`Host::submit`] with the submission lock held by the caller
    /// ([`Host::execute_late_locked`], [`sendprep::execute`]).
    fn submit_locked(
        &self,
        mut submitted: &mut [u64; 2],
        runs: &[&HostList],
        late: bool,
        own: bool,
        queue: usize,
        after: [u64; 2],
    ) -> Option<Sent> {
        let queue = if late { queue } else { crate::queues::GRAPHICS };
        // Diagnostics, with the fed heap's check: the lists' host queue,
        // for its lines (`crate::heapfeed::Reads::check`).
        #[cfg(feature = "diagnostics")]
        let _fed = crate::heapfeed::Submitting::to(queue);
        #[cfg(feature = "diagnostics")]
        let called = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_begins();
        // Diagnostics: the phases of the submission (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Begin);
        // One submission at a time from preparation to copy-back: snapshots
        // and the ranges shaders write are per host copy, not per submission.
        #[cfg(feature = "diagnostics")]
        let locked = std::time::Instant::now();
        crate::submitzones::to(crate::submitzones::Place::Plan);
        let was_working = working(true);
        submitting(1, runs.len());
        // Flights in the air ([`late`]): a submission that is waited for
        // settles them first, one sent ahead only if preparing it reads
        // what they write.
        if late {
            plan_card_order(runs);
        } else {
            PLANNED.with(|p| p.borrow_mut().clear());
        }
        crate::submitzones::to(crate::submitzones::Place::Blocked);
        if !late {
            self.settle(&mut submitted, WHY_SYNC);
        } else if let Some(why) = late_blocked(runs) {
            if why == WHY_READ {
                #[cfg(feature = "diagnostics")]
                let read_settle = ReadSettle::begin(runs);
                // Only until the flights that may write what is read have
                // landed: their copy-back's end, not the card's other work.
                relay_wait(why, |line| blocked_by(&line.written, &line.by_copy, runs, false).is_none());
                #[cfg(feature = "diagnostics")]
                read_settle.end();
            } else {
                self.settle(&mut submitted, why);
            }
        }
        if sweep_settle_on() {
            crate::submitzones::to(crate::submitzones::Place::Sweep);
            tick();
            let behind = late && flying();
            // Legacy (`LARP_SWEEP_SETTLE=1`): settle the GPU every SWEEP_SETTLE_MS
            // inside `submitted.lock()` before sweeping.
            static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if !behind {
                sweep_unlocked();
                sweep_alias_pool_evict();
                SWEPT.store(now_ms(), Ordering::Relaxed);
            } else if now_ms() > SWEPT.load(Ordering::Relaxed) + SWEEP_SETTLE_MS {
                #[cfg(feature = "diagnostics")]
                let waiting = std::time::Instant::now();
                self.settle(&mut submitted, WHY_SYNC);
                #[cfg(feature = "diagnostics")]
                {
                    READ_SETTLES[6].fetch_add(1, Ordering::Relaxed);
                    READ_SETTLES[7].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
                }
                sweep_unlocked();
                sweep_alias_pool_evict();
                SWEPT.store(now_ms(), Ordering::Relaxed);
            }
        } else {
            // Opt-in alias-pool texture migration submits on the graphics queue
            // and therefore stays under `submitted.lock()`; no-op unless enabled.
            sweep_alias_pool_evict();
        }
        crate::submitzones::to(crate::submitzones::Place::Begin);
        let behind = late && flying();
        // The slots that waited for a texture's host copy, before the
        // lists that may read them run.
        crate::descriptor::make_waiting();
        // The title's freed view slots whose lists have finished go back to its pool.
        crate::slotfree::send();
        let this_submission = STARTED.fetch_add(1, Ordering::AcqRel) + 1;
        // The graphics queue's work of this submission (its sends, and its
        // lists if they run there) goes behind a compute flight the title's
        // value waits before it wait for. Otherwise it waits for compute
        // flights only where a send or the lists touch what they touch
        // ([`Host::graphics_send`], [`Host::graphics_lists`]). Compute
        // lists go behind the graphics queue's work they need, and no more
        // ([`Host::compute_lists`]).
        if queue == crate::queues::GRAPHICS {
            self.order(crate::queues::GRAPHICS, after[crate::queues::COMPUTE], crate::queues::WHY_TITLE);
        }
        let floor = self.title_ordered(queue, after);
        crate::queues::submitted(queue);
        // A title list with a wait for earlier work (its setup lists): the
        // submission goes behind everything submitted before it on both
        // host queues (on the compute queue at [`Host::compute_lists`]); on
        // its own queue the wait is the list's, recorded anew where the
        // list was submitted before with no reset ([`Host::sync_list`]).
        let setup = runs.iter().any(|r| r.repeat().syncs);
        for r in runs {
            let repeat = r.repeat();
            if repeat.again {
                crate::queues::repeated(queue, repeat.syncs, repeat.worked);
            }
        }
        if setup && queue == crate::queues::GRAPHICS {
            self.order(crate::queues::GRAPHICS, submitted[crate::queues::COMPUTE], crate::queues::WHY_SETUP);
        }
        // Uploads into title texture objects at the title's events
        // (`crate::texevents`, the video planes): on the queue ahead of
        // every list of this submission.
        self.object_send(this_submission);
        // The alias pool's textures placed since the last submission are
        // initialised ahead of it (`LARP_ALIAS_INIT`; none with the pool
        // unshared).
        self.pool_init_send(this_submission);
        // The ranges shaders write are counted for it (with the relay).
        crate::shadow::preparing(this_submission);
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let (lock, before) = ((locked - called).as_micros() as u64, (started - locked).as_micros() as u64);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::Submissions, 1);
        let mut lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2 * runs.len());
        // Where each run's lists start in `lists`.
        let mut firsts = Vec::with_capacity(runs.len());
        // The submitting thread's batch, with the room of the last one's
        // (upstream 7d96eac): given back empty below, after its flush.
        thread_local! {
            static BATCH_POOL: std::cell::RefCell<Batch> = std::cell::RefCell::new(Batch::default());
        }
        let mut batch = BATCH_POOL.with(|b| std::mem::take(&mut *b.borrow_mut()));
        // The time a settle of flights takes inside this preparing: the
        // wait for the card and the copy-back have their own places on the
        // frame line (one run showed them twice, "preparing" 250 ms for 135).
        let mut settled = std::time::Duration::ZERO;
        crate::submitzones::to(crate::submitzones::Place::AskOnce);
        crate::vmcalls::set(crate::vmcalls::Phase::AskOnce);
        // One write-watch asking for everything the submission refreshes
        // (`crate::watch::ask_once`): per copy, the span of its refreshed
        // ranges.
        {
            // The spans by copy, and the ranges asked: the submitting
            // thread's, with their room kept (upstream 7d96eac).
            thread_local! {
                static ASK_SCRATCH: std::cell::RefCell<(FastMap<usize, (usize, usize)>, Vec<(usize, usize)>)> =
                    std::cell::RefCell::new((FastMap::default(), Vec::new()));
            }
            ASK_SCRATCH.with(|cell| {
                let (spans, ranges) = &mut *cell.borrow_mut();
                spans.reuse();
                ranges.reuse();
                for list in runs {
                    for step in &list.deferred_expanded().copies {
                        if let Step::Refresh(shadow, address, len, _) = step
                            && !shadow.unwatched()
                        {
                            let span = spans
                                .entry(std::sync::Arc::as_ptr(shadow) as usize)
                                .or_insert((*address, *address + *len));
                            *span = (span.0.min(*address), span.1.max(*address + *len));
                        }
                    }
                }
                // The sources of steps done on the card ([`copy_late`],
                // [`refresh_late`]): whether the title wrote them under the
                // flights' writes is told by this asking.
                let mut add_span = |shadow: &std::sync::Arc<crate::shadow::Shadow>, a: usize, b: usize| {
                    if shadow.unwatched() {
                        return;
                    }
                    let span = spans.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert((a, b));
                    *span = (span.0.min(a), span.1.max(b));
                };
                PLANNED.with(|p| {
                    for planned in p.borrow().values() {
                        match planned {
                            Planned::Copy(source, _, src, len, _) => add_span(source, *src, *src + *len),
                            Planned::Refresh(pieces) => {
                                for (w, a, b) in pieces {
                                    add_span(w, *a, *b);
                                }
                            }
                            Planned::Fill(shadow, _, _, _, _, from, to) => add_span(shadow, *from, *to),
                            Planned::Wait(..) => {}
                        }
                    }
                });
                ranges.extend(spans.values().copied());
                crate::watch::ask_once(ranges);
                // Steps planned for the card whose source the title wrote under
                // the flights' writes: off the plan, and if that blocks the
                // submission now, the wait it would have had before its steps
                // (only for the flights that write what it reads), and the
                // asking again (the landing wrote title memory).
                if late && recheck_plan() && late_blocked(runs) == Some(WHY_READ) {
                    let settling = std::time::Instant::now();
                    {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
                        relay_wait(WHY_READ, |line| blocked_by(&line.written, &line.by_copy, runs, false).is_none());
                    }
                    let waited = settling.elapsed();
                    CARD_ORDER[7].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                    settled += waited;
                    crate::watch::ask_once(ranges);
                }
                // Behind flights: the title wrote memory that a flight's shaders
                // may write too, and this submission refreshes it. The flights
                // are settled, and the asking made again: the copy-back wrote
                // title memory, which other copies of it must see.
                if behind && stale_under_flights(runs) {
                    let settling = std::time::Instant::now();
                    self.settle(&mut submitted, WHY_STALE);
                    settled += settling.elapsed();
                    crate::watch::ask_once(ranges);
                }
            });
        }
        crate::vmcalls::set(crate::vmcalls::Phase::Refresh);
        let mut noted = PreludeNotes::default();
        // Where groups of `lists` end ([`Host::send_groups`]), and per run
        // the group its list is in.
        let mut ends: Vec<usize> = Vec::new();
        let mut groups_of: Vec<usize> = Vec::with_capacity(runs.len());
        // Whether the plan has any fill to wait for: if not, no list's
        // waits are gathered (upstream 7d96eac).
        let any_waits = PLANNED.with(|p| p.borrow().values().any(|v| matches!(v, Planned::Wait(..))));
        let fed = queue == crate::queues::GRAPHICS && crate::meshvs::feed::asked();
        let mut feeds = meshfeed::Steps::default();
        for (i, list) in runs.iter().enumerate() {
            crate::submitzones::to(crate::submitzones::Place::Steps);
            // Fills of this list to be done on the CPU once the flights
            // that write their bytes have landed ([`fill_late`]): waited
            // for here, with no list's steps under way.
            let waits: Vec<(usize, usize)> = if any_waits {
                PLANNED.with(|p| {
                    p.borrow().values().filter_map(|v| match v {
                        &Planned::Wait(l, a, b) if l == i => Some((a, b)),
                        _ => None,
                    }).collect()
                })
            } else {
                Vec::new()
            };
            if !waits.is_empty() {
                let met = |line: &Line| waits.iter().any(|&(a, b)| touches(&line.written, a, b));
                if met(&line()) {
                    let waiting = std::time::Instant::now();
                    {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
                        relay_wait(WHY_READ, |line| !met(line));
                    }
                    let waited = waiting.elapsed();
                    FILL_LATE[1].fetch_add(1, Ordering::Relaxed);
                    FILL_LATE[2].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                    settled += waited;
                }
            }
            list.run_deferred(&mut batch);
            crate::submitzones::to(crate::submitzones::Place::Preludes);
            firsts.push(lists.len());
            // A queue runs lists of its type only (`LARP_ASYNC_COMPUTE=1`):
            // one of the other is left out, counted.
            if list.compute() != (queue == crate::queues::COMPUTE && crate::queues::real_compute()) {
                crate::queues::compute_refused("a list of the other host queue's type in a submission");
                groups_of.push(ends.len());
                continue;
            }
            let repeat = list.repeat();
            if repeat.again
                && repeat.syncs
                && let Some(sync) = self.sync_list(this_submission, list.compute())
            {
                lists.push(Some(sync));
            }
            let prelude = list.prelude(&mut noted);
            let filled = prelude.is_some();
            if prelude.is_some() {
                lists.push(prelude);
            }
            // (`LARP_MESHVS_INDEXED=2`: the index data of its mesh calls, and of the lists' behind it)
            if fed && let Some(step) = feeds.before(self, this_submission, list, filled) {
                lists.push(Some(step));
            }
            crate::cardzones::layers_before(i, queue);
            // A list given back with nothing recorded since (that of a
            // title list submitted again with no reset) is not run: its
            // allocator may have been reset since.
            if list.released() {
                crate::allocators::skipped();
                crate::hudless::not_run(list.take_hudless());
            } else {
                #[cfg(feature = "diagnostics")]
                if list.untouched() {
                    crate::allocators::sent_untouched();
                }
                // Its title barriers run, in this order: the layouts they
                // leave are the textures' from here.
                list.layouts_submitted();
                lists.push(list.list.cast().ok());
                // A copy of the colour without the interface it recorded is
                // the next present's (`crate::hudless`).
                crate::hudless::submitted(list.take_hudless());
            }
            // A list that ends at a bottom-of-pipe value write a queue may
            // wait for ends a group: the fence is signalled behind it, and
            // the write counts from there, not from the end of the flight.
            groups_of.push(ends.len());
            if late && list.ends_at_write() {
                ends.push(lists.len());
            }
        }
        feeds.close(this_submission);
        // Copies of the textures the title reads by raw address
        // (`crate::copyback`), behind the lists that wrote them; every
        // host texture's layouts are as the lists leave them.
        if !own {
            if let Some(behind) = crate::copyback::behind(self, runs, this_submission, &mut noted.moves) {
                lists.push(Some(behind));
            }
        }
        crate::submitzones::to(crate::submitzones::Place::Flush);
        batch.flush();
        // Empty after its flush: given back with its room.
        batch.refreshes.reuse();
        batch.index.reuse();
        BATCH_POOL.with(|b| *b.borrow_mut() = batch);
        crate::submitzones::to(crate::submitzones::Place::Snapshots);
        crate::watch::ask_once_end();
        crate::vmcalls::set(crate::vmcalls::Phase::Snapshot);
        // The snapshots of the ranges shaders may write, left for now
        // (`crate::shadow::take_snapshots`): the refreshes are done, the
        // lists have not gone to the card.
        {
            #[cfg(feature = "diagnostics")]
            let snapshots = std::time::Instant::now();
            crate::shadow::take_snapshots();
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::SnapshotUs, snapshots.elapsed().as_micros() as u64);
        }
        crate::vmcalls::set(crate::vmcalls::Phase::CardBefore);
        // Copies in the card's memory: what changed on their CPU side goes
        // up ahead of the lists, and a compare of what the shaders may
        // write follows them in the same submission.
        let flown = late;
        if flown && self.card_results_low() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_MOST);
            settled += settling.elapsed();
        }
        // `LARP_GC_WRITEBACK_DEFER=1`: the draw record builds' copies put
        // off on the job threads are made here, ahead of the lists.
        crate::heapfeed::drain_deferred();
        // `LARP_GC_WRITEBACK_GATHER=1`: and those the job threads' last
        // builds left ([`crate::heapfeed::gather`]).
        crate::heapfeed::drain_gathered();
        // Flush buffer objects used under an open write lock before kicking off
        // copy-queue uploads so pieces, small_send, and heapfeed can run and
        // signal on the COPY queue ahead of `texture_send` (larpcity/larp #2253;
        // `LARP_COPY_BEFORE_TEX=0` restores the old order).
        static COPY_BEFORE_TEX: OnceLock<bool> = OnceLock::new();
        let copy_before_tex = *COPY_BEFORE_TEX.get_or_init(|| {
            std::env::var("LARP_COPY_BEFORE_TEX").ok().as_deref() != Some("0")
        });
        // The helper lists of the sends to the graphics queue below, sent in
        // one `ExecuteCommandLists` (`LARP_COALESCE_SENDS`; not for the
        // layer's own submissions, vodka f9be808).
        let gather_helpers = !own && crate::perf_flags::coalesce_sends();
        if copy_before_tex {
            let once = send_objects_once();
            let mut sent_objects = SentObjects::new();
            for l in runs.iter() {
                #[cfg(feature = "diagnostics")]
                crate::barriers::submitted(l);
                let used = l.take_open_uses();
                for object in used.iter().filter(|o| o.in_class()) {
                    if once && !sent_objects.insert(std::sync::Arc::as_ptr(object) as usize) {
                        continue;
                    }
                    if crate::bufobj::sent_since(object) {
                        continue;
                    }
                    crate::bufobj::lock_event(object);
                    if matches!(crate::shadow::object_written(object, None), crate::bufobj::Closed::Sent) {
                        crate::bufobj::sent_at_submission(object.len as u64);
                    }
                }
                #[cfg(feature = "diagnostics")]
                if !used.is_empty() {
                    crate::bufobj::submitting(used);
                }
            }
            #[cfg(feature = "diagnostics")]
            crate::bufobj::check::sweep();
            crate::submitzones::to(crate::submitzones::Place::PiecesSend);
            self.pieces_send(this_submission);
            crate::submitzones::to(crate::submitzones::Place::SmallSend);
            let readback_owned = if crate::shadow::owned_sends_waiting() {
                self.small_send(this_submission)
            } else {
                Vec::new()
            };
            crate::submitzones::to(crate::submitzones::Place::HeapSend);
            if crate::heapfeed::queued() {
                crate::heapfeed::send(self, this_submission);
            }
            if early_copy_fence() {
                self.signal_copies();
            }
            crate::submitzones::to(crate::submitzones::Place::TextureSend);
            self.helpers_gather(gather_helpers);
            self.texture_send(this_submission);
            if !readback_owned.is_empty() {
                crate::submitzones::to(crate::submitzones::Place::SmallSend);
                self.send_readback_owned(this_submission, readback_owned);
            }
            self.helpers_send();
            crate::submitzones::to(crate::submitzones::Place::SparseSend);
        } else {
            crate::submitzones::to(crate::submitzones::Place::PiecesSend);
            self.pieces_send(this_submission);
            crate::submitzones::to(crate::submitzones::Place::TextureSend);
            self.helpers_gather(gather_helpers);
            self.texture_send(this_submission);
            self.helpers_send();
            let once = send_objects_once();
            let mut sent_objects = SentObjects::new();
            for l in runs.iter() {
                #[cfg(feature = "diagnostics")]
                crate::barriers::submitted(l);
                let used = l.take_open_uses();
                for object in used.iter().filter(|o| o.in_class()) {
                    if once && !sent_objects.insert(std::sync::Arc::as_ptr(object) as usize) {
                        continue;
                    }
                    if crate::bufobj::sent_since(object) {
                        continue;
                    }
                    crate::bufobj::lock_event(object);
                    if matches!(crate::shadow::object_written(object, None), crate::bufobj::Closed::Sent) {
                        crate::bufobj::sent_at_submission(object.len as u64);
                    }
                }
                #[cfg(feature = "diagnostics")]
                if !used.is_empty() {
                    crate::bufobj::submitting(used);
                }
            }
            #[cfg(feature = "diagnostics")]
            crate::bufobj::check::sweep();
            crate::submitzones::to(crate::submitzones::Place::SmallSend);
            let readback_owned = if crate::shadow::owned_sends_waiting() {
                self.small_send(this_submission)
            } else {
                Vec::new()
            };
            if !readback_owned.is_empty() {
                self.send_readback_owned(this_submission, readback_owned);
            }
            crate::submitzones::to(crate::submitzones::Place::HeapSend);
            if crate::heapfeed::queued() {
                crate::heapfeed::send(self, this_submission);
            }
            crate::submitzones::to(crate::submitzones::Place::SparseSend);
            if early_copy_fence() {
                self.signal_copies();
            }
        }
        // Chunks of reserved buffers moved out of a heap being emptied
        // (`LARP_TILE_COMPACT`), then the tile mappings of reserved buffers
        // (`crate::sparse`): the memory of what the lists of this submission
        // and later ones use, on the graphics queue ahead of them.
        crate::sparse::moves(self, this_submission);
        crate::sparse::send(self);
        crate::submitzones::to(crate::submitzones::Place::CardBefore);
        let card = self.card_before(runs, &[], flown);
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            lists.push(Some(check));
        }
        self.sends_signal(&mut submitted, late);
        let prepared = std::time::Instant::now();
        // What the lists touch, kept with the flight for the other queue's
        // work while they may run; the lists behind the other queue's
        // flights they need. (Every signal of a host queue is made under the
        // submission lock: the next on `queue` is this submission's first.)
        let touch = late.then(|| Box::new(Touch::of(runs, card.as_ref(), &noted, submitted[queue])));
        if let Some(t) = &touch {
            if queue == crate::queues::GRAPHICS {
                self.graphics_lists(t, floor);
            } else {
                self.compute_lists(t, after[crate::queues::GRAPHICS], floor, setup);
            }
        }
        let staged_directories = self.stage_memory_directories(runs, this_submission);
        if late {
            crate::submitzones::to(crate::submitzones::Place::Execute);
            let signalled = crate::submitzones::host(|| {
                // The compute queue's lists and the relay's fetch go to the
                // queues one at a time ([`Host::behind_fetch`]).
                let _order = (queue == crate::queues::COMPUTE).then(|| {
                    let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                    self.behind_fetch();
                    order
                });
                // A group that would end with the submission's last list
                // is the submission itself.
                ends.retain(|&end| end < lists.len());
                // Behind every copy the copy queue was sent so far, whichever
                // thread queued it: the lists may read what any of them
                // copies.
                self.behind_copies(queue);
                self.send_groups(&mut submitted, queue, &lists, &ends)
            });
            self.card_sent(queue);
            crate::submitzones::to(crate::submitzones::Place::After);
            let (marks, fence) = match signalled {
                Ok(sent) => sent,
                Err(e) => fail(format_args!("a submission sent ahead could not be followed by a signal ({e})")),
            };
            for directory in staged_directories {
                directory.read_by(queue, fence);
            }
            let back = declared_writes(runs);
            let closed = closed_ranges(runs);
            let backs: Vec<(usize, usize)> = runs
                .iter()
                .flat_map(|l| {
                    l.deferred()
                        .backs
                        .iter()
                        .filter(|&&(_, _, [row, rows, _])| row > 0 && rows > 0)
                        .map(|&(_, at, [row, rows, pitch])| {
                            let span = rows.saturating_sub(1).saturating_mul(pitch).saturating_add(row);
                            (at, at.saturating_add(span))
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            // Each write counts from the signal behind its list's group.
            let writes = runs
                .iter()
                .zip(&groups_of)
                .flat_map(|(l, &group)| {
                    let mark = marks.get(group).copied().unwrap_or(fence);
                    l.deferred().writes.iter().map(|&(at, what, bytes)| (at, what, bytes, mark)).collect::<Vec<_>>()
                })
                .collect();
            let prep_us = (prepared - started).saturating_sub(settled).as_micros() as u64;
            SUBMISSION_US[0].fetch_add(prep_us, Ordering::Relaxed);
            crate::longframe::stage(crate::longframe::Stage::Preparing, prep_us);
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock, before);
            let sent = Sent {
                number: this_submission,
                queue,
                fence,
                card,
                back,
                closed,
                backs,
                writes,
                touch,
                layers: crate::cardzones::layers_sent(runs.len(), queue),
                sent_at: crate::cardzones::sent_at(),
                sent_mark: crate::longframe::FlightMark::now(),
            };
            working(was_working);
            return Some(sent);
        }
        // Diagnostics: each list on its own, timed (`LARP_GPU_TIMING`).
        #[cfg(feature = "diagnostics")]
        let groups: Vec<&[Option<ID3D12CommandList>]> = if timing() {
            firsts
                .iter()
                .zip(firsts.iter().skip(1).chain([&lists.len()]))
                .map(|(&a, &b)| &lists[a..b])
                .collect()
        } else {
            vec![&lists[..]]
        };
        #[cfg(not(feature = "diagnostics"))]
        let groups = [&lists[..]];
        crate::submitzones::to(crate::submitzones::Place::Sync);
        submitting(2, runs.len());
        crate::vmcalls::set(crate::vmcalls::Phase::Card);
        // Behind every copy the copy queue was sent so far, as above.
        self.behind_copies(crate::queues::GRAPHICS);
        for (i, group) in groups.iter().enumerate() {
            let _zone = larp_tracy::zone!("synchronous submission: run and wait");
            let started = std::time::Instant::now();
            // SAFETY: closed lists; the fence and event are ours.
            unsafe {
                let waited = self.send_lists(&mut submitted, crate::queues::GRAPHICS, group).and_then(|value| {
                    self.card_sent(crate::queues::GRAPHICS);
                    self.fences[crate::queues::GRAPHICS].SetEventOnCompletion(value, self.event)
                });
                match waited {
                    Ok(()) => {
                        working(false);
                        #[cfg(feature = "diagnostics")]
                        let _waiting = crate::submitzones::within(crate::submitzones::Kind::Landings);
                        // A submission the card has not finished in 5 s is
                        // named with what it holds, then waited for as
                        // before: a title that waits on it gives up
                        // (the title's watchdog after about 30 s)
                        // and nothing said which lists were on the card.
                        #[cfg(feature = "diagnostics")]
                        if WaitForSingleObject(self.event, 5000) == windows::Win32::Foundation::WAIT_TIMEOUT {
                            let held = if timing() { &runs[i..=i] } else { &runs[..] };
                            tracing::warn!(lists = held.len(), submission = this_submission, "host submission: not finished after 5 s; its lists follow");
                            for (n, run) in held.iter().enumerate() {
                                let pipelines = run.pipelines.lock().unwrap_or_else(|e| e.into_inner()).all();
                                let notes = run.notes.lock().unwrap_or_else(|e| e.into_inner());
                                tracing::warn!("  unfinished list {n}: {} commands, pipelines {pipelines:?}", notes.len());
                                // (all of them: the one the card stopped in may be the
                                // list's first, as vkd3d-proton's breadcrumbs showed)
                                for note in notes.iter().take(400) {
                                    tracing::warn!("  unfinished list {n} command: {}", note.0.chars().take(6000).collect::<String>());
                                }
                            }
                            wait_long(self.event, "a host submission");
                            tracing::warn!(ms = started.elapsed().as_millis(), submission = this_submission, "host submission: finished after all");
                        }
                        #[cfg(not(feature = "diagnostics"))]
                        {
                            let _waiting = crate::submitzones::within(crate::submitzones::Kind::Landings);
                            if card_wait_bounded() {
                                wait_event_bounded(self.event, "a host submission");
                            } else {
                                WaitForSingleObject(self.event, INFINITE);
                            }
                        }
                        stood(started);
                        working(true);
                    }
                    // Not sent, or sent and not waited for: what follows
                    // counts this submission finished, and what it retired
                    // is freed on that count, under lists that may run.
                    Err(e) => fail(format_args!("a synchronous submission could not be sent and waited for ({e})")),
                }
            }
            // With timing on each group is one of `runs` (and the compare
            // of copies in the card's memory, with the last): every
            // command's time on the card goes to the sums by pipeline.
            #[cfg(feature = "diagnostics")]
            if timing() {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queues[crate::queues::GRAPHICS].GetTimestampFrequency() }.unwrap_or(1);
                let mut timed = 0.0;
                for (ms, op) in runs[i].slowest(frequency, usize::MAX) {
                    timed += ms;
                    crate::copystat::command_took(&op, ms);
                }
                // What the wait took past the timed commands.
                use crate::copystat::C;
                let outside = (started.elapsed().as_secs_f64() * 1e3 - timed).max(0.0);
                crate::copystat::add(C::TimedGroups, 1);
                crate::copystat::add(if i == 0 { C::TimedOutsideFirstUs } else { C::TimedOutsideUs }, (outside * 1e3) as u64);
                let notes = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                crate::copystat::add(C::UntimedCommands, notes.saturating_sub(STAMPS as usize - 1) as u64);
            }
            // A submission of one list was never named here (`groups.len()
            // > 1` was the test): the two 50 ms lists of the gameplay
            // frame, each a submission of its own, printed nothing.
            #[cfg(feature = "diagnostics")]
            if timing() && started.elapsed() > std::time::Duration::from_millis(50) {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queues[crate::queues::GRAPHICS].GetTimestampFrequency() }.unwrap_or(1);
                let commands = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                tracing::debug!(ms = started.elapsed().as_millis(), commands, "host lists: a slow one (timing run)");
                for (ms, op) in runs[i].slowest(frequency, 6) {
                    tracing::debug!("  slow list command, {ms:.1} ms: {op}");
                }
            }
            let _ = (i, started);
        }
        let _ = &firsts;
        crate::cardzones::layers_unread();
        FINISHED.store(this_submission, Ordering::Release);
        crate::removalages::landed();
        let gpu = prepared.elapsed();
        let prep_us = (prepared - started).as_micros() as u64;
        SUBMISSION_US[0].fetch_add(prep_us, Ordering::Relaxed);
        crate::longframe::stage(crate::longframe::Stage::Preparing, prep_us);
        SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::card_waited(gpu.as_micros() as u64, || {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).all())
                .collect();
            let text = format!("{} lists, pipelines {pipelines:?}", runs.len());
            text.chars().take(1200).collect()
        });
        // The host resets a device whose submission runs for about 2 s.
        if gpu > std::time::Duration::from_millis(250) {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).all())
                .collect();
            tracing::warn!(ms = gpu.as_millis(), lists = runs.len(), ?pipelines, "host submission: slow, over 250 ms");
        }
        // SAFETY: a plain query.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            // Flights sent ahead were settled before this submission was
            // sent: the card stood in one of these lists.
            for (n, run) in runs.iter().enumerate() {
                let pipelines = run.pipelines.lock().unwrap_or_else(|e| e.into_inner()).all();
                tracing::error!("the submission at the removal, list {n} of {}: pipelines {pipelines:?}", runs.len());
            }
            fail(format_args!(
                "host GPU device removed after a submission of {} lists{}{}",
                runs.len(),
                self.removal_data(runs),
                last_notes(runs)
            ));
        }
        submitting(3, runs.len());
        crate::vmcalls::set(crate::vmcalls::Phase::Back);
        // What shaders wrote goes back before the bottom-of-pipe writes,
        // which tell the title the GPU is done; each range once per
        // submission, however many dispatches declared it (the world's
        // passes declare the same big ranges dozens of times).
        let copying = std::time::Instant::now();
        // For copies in the card's memory the compare has run there: the
        // pieces that differ are fetched and merged.
        if let Some(card) = &card {
            self.card_back(card, &mut submitted, &mut std::collections::HashSet::new());
        }
        let back = declared_writes(runs);
        hand_back(&back);
        if let Some(card) = card {
            self.card_done(card);
        }
        #[cfg(feature = "diagnostics")]
        if !back.is_empty() {
            crate::copystat::add(crate::copystat::C::BackSubmissions, 1);
        }
        // Nothing of this submission goes back to the title: no range of
        // shader writes, no value written when it is done. The wait for
        // such a one is only for order and for what the card still holds.
        #[cfg(feature = "diagnostics")]
        if back.is_empty() && runs.iter().all(|l| l.deferred().writes.is_empty()) {
            use crate::copystat::{C, add};
            add(C::NothingBack, 1);
            add(C::NothingBackUs, gpu.as_micros() as u64);
        }
        COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
        for list in runs {
            // Read backs first: a value written at the bottom of the pipe
            // may be what tells the title that they are there.
            read_backs(list);
            for &(at, what, bytes) in &list.deferred().writes {
                what.write(at as *mut u8, bytes);
            }
        }
        self.log_messages();
        submitting(0, 0);
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_ends(lock, before);
        // With the relay: nothing is in the air now, so no fetch still to
        // be merged is older than the sends to card copies so far, and
        // their notes can go.
        if crate::host::late() {
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        }
        // What waited for this submission goes before the caller hears that the
        // submission is done.
        bury(this_submission);
        working(was_working);
        None
    }

    /// With `LARP_D3D12_DRED`: the faulting address and the allocations
    /// it lies in (by the names we give them) or the title memory copy just
    /// below it; for each list that did not finish, the command it stopped
    /// at and what the draws and dispatches in flight there run (the whole
    /// command in a diagnostics build, the program in one without; or, in
    /// lists that never started, the pipelines they bind).
    fn removal_data(&self, runs: &[&HostList]) -> String {
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            // vkd3d-proton has only the settings, as stubs: no data.
            return if dred_on() { "; no device-removed data from this D3D12".to_owned() } else { String::new() };
        };
        let mut text = String::new();
        let mut fault_va = None;
        // SAFETY: the outputs are the runtime's, valid while the device
        // lives; nodes are walked as linked, histories have their counts.
        unsafe {
            if let Ok(fault) = dred.GetPageFaultAllocationOutput1()
                && fault.PageFaultVA != 0
            {
                let va = fault.PageFaultVA;
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {va:#x}"));
                for (what, head) in [
                    ("inside", fault.pHeadExistingAllocationNode),
                    ("inside freed", fault.pHeadRecentFreedAllocationNode),
                ] {
                    let mut names = Vec::new();
                    let mut node = head;
                    while let Some(n) = node.as_ref()
                        && names.len() < 8
                    {
                        let name = if n.ObjectNameW.is_null() {
                            "unnamed".to_owned()
                        } else {
                            n.ObjectNameW.to_string().unwrap_or_default()
                        };
                        names.push(format!("{name} (type {})", n.AllocationType.0));
                        node = n.pNext;
                    }
                    if !names.is_empty() {
                        text.push_str(&format!("; {what} {names:?}"));
                    }
                }
                text.push_str(&crate::shadow::near(va));
                text.push_str(&crate::descriptor::host::near_heaps(va));
                text.push_str(&noted_near(va));
            }
            // The plain output: the extended one (with marker texts) came
            // back without stopped lists on this host.
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                // Without the settings the runtime answers DXGI_ERROR_UNSUPPORTED
                // (0x887A0004), which reads like the removal's reason: it is not.
                Err(_) if !dred_on() => {
                    text.push_str(
                        "; no breadcrumbs: device-removed data is off (LARP_D3D12_DRED=1 records the command \
                         each list stopped at and the faulting address)",
                    );
                    return text;
                }
                Err(_) if !crumbs_on() => {
                    text.push_str(
                        "; no breadcrumbs: LARP_D3D12_DRED=faults keeps only the faulting address \
                         (LARP_D3D12_DRED=1 also records the command each list stopped at)",
                    );
                    return text;
                }
                Err(e) => {
                    text.push_str(&format!("; no breadcrumbs ({e})"));
                    return text;
                }
            };
            // Every list's progress (done/count), in the runtime's order.
            let mut progress = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let ours = p.pCommandList.as_ref().map(|l| l.as_raw());
                let index = runs.iter().position(|r| Some(r.list.as_raw()) == ours);
                progress.push(format!("{done}/{} {index:?}", p.BreadcrumbCount));
                node = p.pNext;
            }
            text.push_str(&format!("; breadcrumbs (done/count, list) {progress:?}"));
            // No list in flight and no faulting address: the GPU was not
            // stopped in a command of ours. The removal came from outside the
            // lists (the driver itself, e.g. NVIDIA's shader heap filled, or
            // a reset), which a switch on what the lists do will not change.
            if progress.is_empty() && fault_va.is_none() {
                text.push_str(
                    "; no list was in flight and no page fault: the device was removed outside our command \
                     lists (on NVIDIA check the shader heap: larp.exe nv-profile)",
                );
            }
            let mut plain = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = plain.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < p.BreadcrumbCount && !p.pCommandHistory.is_null() {
                    let history =
                        std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize);
                    text.push_str(&format!(
                        "; a list stopped at command {done} of {} (op {})",
                        p.BreadcrumbCount, history[done as usize].0
                    ));
                    let list = p.pCommandList.as_ref().map(|l| l.as_raw());
                    let run = runs.iter().find(|r| Some(r.list.as_raw()) == list);
                    // The k-th marker command is the k-th note.
                    let markers: Vec<(u32, String)> = run.map_or_else(Vec::new, |r| {
                        let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
                        history
                            .iter()
                            .enumerate()
                            .filter(|(_, op)| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
                            .zip(notes.iter())
                            .map(|((at, _), (note, range))| {
                                let place = fault_va.zip(*range).map(|(va, r)| fault_in(va, r));
                                (at as u32, format!("{note}{}", place.unwrap_or_default()))
                            })
                            .collect()
                    });
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    } else if let Some(r) = run {
                        let pipelines = r.pipelines.lock().unwrap_or_else(|e| e.into_inner()).all();
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        text
    }

    /// Moves the debug layer's messages into our log; returns the first
    /// error among them.
    pub(crate) fn log_messages(&self) -> Option<String> {
        let Some(queue) = &self.messages else {
            return None;
        };
        let mut first_error = None;
        // SAFETY: each message is read into a buffer of the size the queue
        // reports, then the queue is emptied.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    let text = String::from_utf8_lossy(text);
                    let text = text.trim_end_matches('\0');
                    tracing::warn!(id = m.ID.0, severity = m.Severity.0, "D3D12 debug layer: {text}");
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                        first_error = Some(text.to_owned());
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        first_error
    }

    /// This thread's own view heaps ([`TargetViews`]): the start of each,
    /// render target and depth.
    fn target_views(&self) -> (D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_CPU_DESCRIPTOR_HANDLE) {
        TARGET_VIEWS.with(|views| {
            let views = views.get_or_init(|| {
                let heap = |kind, count| {
                    // SAFETY: a plain creation on our device.
                    unsafe {
                        self.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: kind,
                            NumDescriptors: count,
                            ..Default::default()
                        })
                    }
                    .unwrap_or_else(|e| fail(format_args!("no heap for a thread's target views ({e})")))
                };
                TargetViews {
                    rtvs: heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, TARGET_SLOTS),
                    dsvs: heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1),
                }
            });
            // SAFETY: plain queries of live heaps.
            unsafe { (views.rtvs.GetCPUDescriptorHandleForHeapStart(), views.dsvs.GetCPUDescriptorHandleForHeapStart()) }
        })
    }

    /// A host render target view of `resource` in this thread's render
    /// target slot `slot` (below [`TARGET_SLOTS`]), valid until it is
    /// recorded or this thread makes another view at that slot
    /// ([`TargetViews`]).
    pub(crate) fn rtv(
        &self,
        slot: u32,
        resource: Option<&ID3D12Resource>,
        desc: Option<&D3D12_RENDER_TARGET_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(slot < TARGET_SLOTS, "render target slot {slot}");
        // (A list binds no more targets than there are slots.)
        let slot = slot % TARGET_SLOTS;
        // A view of a mip or slice the host texture does not have is a
        // typed null view instead (`descriptor::host::in_texture`: a render
        // target view's description is laid out as an unordered access
        // view's): the host would draw into memory that is not the
        // texture's.
        let resource = match (resource, desc) {
            (Some(texture), Some(d))
                if !crate::descriptor::host::in_texture(
                    texture,
                    &crate::descriptor::host::view_words(d),
                    2,
                    true,
                ) =>
            {
                None
            }
            _ => resource,
        };
        // SAFETY: a slot of this thread's heap and a live resource, or none
        // with a description (a typed null view).
        unsafe {
            let mut handle = self.target_views().0;
            handle.ptr += (slot * self.rtv_size) as usize;
            self.device
                .CreateRenderTargetView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    /// A host depth view of `resource` in this thread's depth slot, valid
    /// until it is recorded or this thread makes another depth view
    /// ([`TargetViews`]).
    pub(crate) fn dsv(
        &self,
        resource: &ID3D12Resource,
        desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: this thread's depth slot and a live resource.
        unsafe {
            let handle = self.target_views().1;
            self.device
                .CreateDepthStencilView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }
}

impl HostList {
    /// The layout subresource `subresource` of `copy` has at this point of
    /// the list's recording: after the lists submitted, this list's own
    /// barriers of it so far.
    pub(crate) fn layout_of_now(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, subresource: u32) -> Option<u32> {
        let initial = copy.layout_of(subresource)?;
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let own = entries.iter().filter(|(held, _, _)| std::sync::Arc::ptr_eq(held, copy)).map(|(_, sub, stated)| (*sub, *stated));
        crate::barriers::resolve_subresource_layout(copy.shape(), initial, own, subresource)
    }

    /// The timestamp heap and its read-back buffer (diagnostics, timing on).
    #[cfg(feature = "diagnostics")]
    fn stamps(&self) -> Option<&(ID3D12QueryHeap, ID3D12Resource)> {
        if !timing() {
            return None;
        }
        self.stamps
            .get_or_init(|| {
                let device = &host()?.device;
                let mut heap: Option<ID3D12QueryHeap> = None;
                let mut back: Option<ID3D12Resource> = None;
                let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(STAMPS) * 8,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                // SAFETY: plain object creation.
                unsafe {
                    device
                        .CreateQueryHeap(
                            &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS, NodeMask: 0 },
                            &mut heap,
                        )
                        .ok()?;
                    device
                        .CreateCommittedResource(
                            &readback,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut back,
                        )
                        .ok()?;
                }
                crate::hostmem::committed(Pool::Diagnostics, &readback, back.as_ref()?);
                Some((heap?, back?))
            })
            .as_ref()
    }

    /// The noted commands that took longest on the GPU, longest first, as
    /// (milliseconds, text) (diagnostics, timing on, after the list ran).
    #[cfg(feature = "diagnostics")]
    fn slowest(&self, frequency: u64, n: usize) -> Vec<(f64, String)> {
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let (Some((_, back)), count) = (self.stamps(), notes.len().min(STAMPS as usize - 1)) else {
            return Vec::new();
        };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: (count + 1) * 8 };
        // SAFETY: a read-back buffer the finished list resolved into.
        let stamps: Vec<u64> = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return Vec::new();
            }
            let s = std::slice::from_raw_parts(data.cast::<u64>(), count + 1).to_vec();
            back.Unmap(0, None);
            s
        };
        let mut times: Vec<(f64, String)> = (0..count)
            .map(|i| {
                let ticks = stamps[i + 1].saturating_sub(stamps[i]);
                // The head, and the placements the note ends with (`{mem
                // ...}`, which the sums by placement read): a dispatch's
                // note runs to thousands of characters, and cut at 300
                // those sums saw only the shortest notes.
                let full = &notes[i].0;
                let mut text: String = full.chars().take(300).collect();
                if text.len() < full.len()
                    && let Some(at) = full.rfind(" {mem ")
                {
                    text.push_str(&full[at..]);
                }
                (ticks as f64 * 1e3 / frequency.max(1) as f64, text)
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        times.truncate(n);
        times
    }

    pub(crate) fn close(&self) {
        // (`LARP_HEAP_PASS_HELPER`: a heap pass handed over for this list has
        // recorded its refreshes before the list closes; off, one load)
        crate::heappasshelp::wait_list(std::ptr::from_ref(self) as usize);
        // (`LARP_WORDS_TOGETHER`: what is not in the scratch memory yet)
        self.words.lock().unwrap_or_else(|e| e.into_inner()).out();
        // (`LARP_JOBS_TOGETHER`: the jobs not in the step's buffer yet)
        if crate::meshvs::feed::asked()
            && let Some(step) = crate::meshvs::feed::step()
        {
            self.feed.out(step);
        }
        crate::query::close(self);
        self.card_budget_out();
        // The fills held for the close (`crate::fillclose`), on the thread
        // that closes the list.
        self.deferred().at_close.run(true);
        // After everything else the list records.
        let own_back = self.own_back();
        crate::cardzones::close(self);
        #[cfg(feature = "diagnostics")]
        if let Some((heap, back)) = self.stamps() {
            let count = (self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32).min(STAMPS - 1);
            // SAFETY: an open list, our heap and read-back buffer.
            unsafe {
                self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
                self.list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, back, 0);
            }
        }
        // SAFETY: our list.
        if let Err(e) = unsafe { self.list.Close() } {
            fail(format_args!(
                "a host command list did not close ({e}): a command recorded into it was invalid; {}",
                self.close_note(own_back)
            ));
        }
        // On the thread that recorded it: its counts into the frame line's totals.
        self.draw_counts.flush();
        self.closed_side(LEASE_LIST);
    }

    /// A compute list (`crate::queues::compute_list`): it runs on the
    /// compute host queue only.
    pub(crate) fn compute(&self) -> bool {
        self.compute
    }

    /// The kind of allocator (`crate::allocators`) its sides open on.
    fn alloc_kind(&self) -> usize {
        if self.compute { crate::allocators::COMPUTE } else { crate::allocators::DIRECT }
    }

    /// On a compute list, `what` (a command of the graphics stages) is
    /// refused: counted (`crate::queues::compute_refused`) and `true`, and
    /// the caller leaves it out; `false` on a direct list.
    pub(crate) fn refuse(&self, what: &'static str) -> bool {
        if self.compute {
            crate::queues::compute_refused(what);
        }
        self.compute
    }

    /// Opens the list for recording on one of this thread's allocators,
    /// with nothing of its last recording kept. Only after the list's last
    /// submission finished (a host list is submitted again only after
    /// that), and with the list closed.
    pub(crate) fn reset(&self) {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // `LARP_OPT_LIST_REUSE=1` (`crate::list::list_reuse`): a list given
        // back and not opened since (the spare a title list takes at its
        // submission) was cleared when given back, and holds nothing.
        // Opened ahead (`LARP_OPEN_AHEAD`): open already, on an allocator of
        // its own, with nothing recorded since.
        let ahead = self.ahead.swap(false, Ordering::Relaxed);
        if !(crate::list::list_reuse() && (ahead || self.released())) {
            self.clear();
        }
        if !ahead {
            self.open();
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::ResetNs, started.elapsed().as_nanos() as u64);
    }

    /// `LARP_OPEN_AHEAD`: a closed list holding nothing (a spare a submission leaves a title list,
    /// `crate::list::detach`) is opened now, on the calling thread's allocator, so that the
    /// title's reset of it, on the thread that records, finds it open ([`HostList::reset`]).
    pub(crate) fn open_ahead(&self) {
        self.open();
        self.ahead.store(true, Ordering::Relaxed);
    }

    /// A list opened ahead ([`HostList::open_ahead`]) that no reset took: closed again and given
    /// back ([`HostList::release`]), as it would be without the switch. True if it was one.
    pub(crate) fn ahead_undone(&self) -> bool {
        if !self.ahead.swap(false, Ordering::Relaxed) {
            return false;
        }
        // SAFETY: our list, open with nothing recorded.
        if let Err(e) = unsafe { self.list.Close() } {
            fail(format_args!("a host command list opened ahead did not close ({e})"));
        }
        self.closed_side(LEASE_LIST);
        self.release();
        true
    }

    /// [`HostList::reset`] for a list given back ([`HostList::release`]) or
    /// with nothing recorded since: it is opened, and holds nothing of what
    /// it held before.
    pub(crate) fn open(&self) {
        if let Err(e) = self.open_side(LEASE_LIST, &self.list) {
            fail(format_args!("a host command list did not reset ({e})"));
        }
    }

    /// Once the list's last submission finished, with the list closed: what
    /// it kept for its commands goes, as at [`HostList::reset`], and its
    /// recording, its prelude's and its list behind's give their
    /// allocators back. It stays closed and holds nothing to run
    /// ([`HostList::released`]) until it is opened again.
    pub(crate) fn release(&self) {
        self.clear();
        *self.leases.lock().unwrap_or_else(|e| e.into_inner()) = [None, None, None];
    }

    /// Whether the list was given back ([`HostList::release`]) and not
    /// opened since: it holds nothing, and its allocator may have been
    /// reset, so it is not to be run.
    pub(crate) fn released(&self) -> bool {
        self.leases.lock().unwrap_or_else(|e| e.into_inner())[LEASE_LIST].is_none()
    }

    /// Opens `list` (this list, its prelude or its list behind: `side`, a
    /// place in [`HostList::leases`]) on one of this thread's allocators;
    /// the side's last recording gives its allocator back first. Only once
    /// the side's last submission has finished.
    fn open_side(&self, side: usize, list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
        let mut leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        leases[side] = None;
        let lease = crate::submitzones::host(|| crate::allocators::open(self.alloc_kind(), list))?;
        leases[side] = Some(lease);
        Ok(())
    }

    /// The side `side` was closed ([`HostList::open_side`]).
    fn closed_side(&self, side: usize) {
        if let Some(lease) = &self.leases.lock().unwrap_or_else(|e| e.into_inner())[side] {
            lease.closed();
        }
    }

    /// What the list kept for its last recording goes. Only after the
    /// list's last submission finished.
    fn clear(&self) {
        // (`LARP_HEAP_PASS_HELPER`: as at the close)
        crate::heappasshelp::wait_list(std::ptr::from_ref(self) as usize);
        self._alive.used();
        self.id.store(fresh_id(), Ordering::Relaxed);
        self.picks.store(false, Ordering::Relaxed);
        {
            let mut deferred = self.deferred();
            deferred.clear();
            for held in &self.held_lately {
                held.store(0, Ordering::Relaxed);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::texlevels::reset(std::ptr::from_ref(self) as usize);
        crate::query::reset(self);
        self.zones.reset();
        self.named.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.away.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pass_state.store(false, Ordering::Relaxed);
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if shared_log() {
            self.shared_uses.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        if crate::meshvs::feed::asked() {
            self.feed.clear();
        }
        self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.rt_read.store(false, Ordering::Relaxed);
        self.rt_write.store(false, Ordering::Relaxed);
        self.repeat.store(0, Ordering::Relaxed);
        self.hudless.store(0, Ordering::Relaxed);
        if let Some(c) = self.card_constants.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            // Every submission of the list has run: the buffer is free, and
            // in the common state again.
            (c.1, c.2) = (0, false);
        }
        {
            // The texts go; the room for them stays only near what this use
            // took. Lists are taken from one pool for every kind of work, so
            // one that once noted a long list's thousands of draws kept that
            // room through every later use: a walk's lists held some 100 MB
            // of it (device-removed data on, its notes kept).
            let mut notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
            let used = notes.len();
            notes.clear();
            if notes.capacity() > 4 * used.max(NOTES_KEPT) {
                notes.shrink_to(used.max(NOTES_KEPT));
            }
        }
        {
            let mut words = self.words.lock().unwrap_or_else(|e| e.into_inner());
            words.forget();
            words.chunk = 0;
        }
        {
            let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            if !scratch.chunks.is_empty() {
                count_scratch_used(&scratch);
            }
            (scratch.current, scratch.used) = (0, 0);
            // Every submission of the list has run: nothing reads its
            // scratch memory any more, and the next list to ask takes it.
            give_chunks(std::mem::take(&mut scratch.chunks));
        }
    }

    /// Whether view `alias`, placed in another format in `source`'s
    /// memory, holds another state of `source` than the list last copied
    /// into it, and the count of `source`'s writes in the list so far
    /// (`crate::aliasfresh`): read ahead of the copy and given to
    /// [`HostList::alias_refreshed`] behind it. (Ported from
    /// larp-more-better v0.5.1 `host.rs`, `alias_write_epoch`.)
    pub(crate) fn alias_write_count(
        &self,
        alias: &std::sync::Arc<crate::resource::HostTexture>,
        source: &std::sync::Arc<crate::resource::HostTexture>,
    ) -> (bool, u64) {
        let source_key = std::sync::Arc::as_ptr(source) as usize;
        let named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        let writes = named.get(&source_key).map_or(0, |n| n.writes);
        let stale = named
            .get(&(std::sync::Arc::as_ptr(alias) as usize))
            .is_none_or(|n| n.alias_copy.needs_refresh(source_key, writes));
        (stale, writes)
    }

    /// The layer copies into `view`, a view placed in another format, for a
    /// read of the title's ([`Named`]'s `own`).
    pub(crate) fn own_copy(&self, view: &std::sync::Arc<crate::resource::HostTexture>) {
        let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        named.entry(std::sync::Arc::as_ptr(view) as usize).or_insert_with(|| Named::of(view)).own = true;
    }

    /// The list copied `source`, written `writes` times so far, into view
    /// `alias` ([`HostList::alias_write_count`]).
    pub(crate) fn alias_refreshed(
        &self,
        alias: &std::sync::Arc<crate::resource::HostTexture>,
        source: &std::sync::Arc<crate::resource::HostTexture>,
        writes: u64,
    ) {
        let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        let n = named.entry(std::sync::Arc::as_ptr(alias) as usize).or_insert_with(|| Named::of(alias));
        n.alias_copy.refreshed(std::sync::Arc::as_ptr(source) as usize, writes);
    }

    /// A command of the title's about to be recorded uses title texture
    /// `resource`, host copy `copy`, in a way that needs legacy state
    /// `wanted` (a target, a depth target read or written, a shader's read
    /// or unordered access, a copy's or resolve's side). The list records
    /// no layout change for it: the title's barriers have the texture in a
    /// layout that holds the use (`crate::barriers`; diagnostics count a
    /// use they do not, `crate::barriers::used`). Noted: that the list
    /// names the texture and whether it writes it ([`Touch`]), and a write
    /// for the copy back (`crate::copyback`). A texture of the layer's own
    /// (an object at a loaded handle) is moved for the use
    /// ([`HostList::own_use`]).
    ///
    /// Whether the use is another than the list's last of the texture: a
    /// write after a read or another write, a read after a write, or the
    /// first ([`Named::last`]).
    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(crate) fn uses(&self, resource: crate::object::This, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) -> bool {
        let legal = legal_for(copy.flags(), wanted);
        if copy.rest().is_some() {
            self.own_use(copy, wanted);
        }
        if crate::copyback::writes(legal) {
            self.deferred().wrote.entry(resource as usize).or_insert_with(|| copy.clone());
            // Diagnostics: a GPU writer of a texture whose lock writes go
            // into its host copy (`crate::texevents` `lock_written`).
            #[cfg(feature = "diagnostics")]
            copy.note_list_write();
        }
        // (By what the title asks: unordered access to a depth texture,
        // which its host copy's flags do not allow, writes its twin.)
        let write = wanted & WRITE_STATES != 0;
        let class = use_class(wanted);
        let (before, _new) = {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            let n = named.entry(std::sync::Arc::as_ptr(copy) as usize).or_insert_with(|| Named::of(copy));
            let before = std::mem::replace(&mut n.last, class);
            if before != class {
                n.seen = 0;
            }
            let new = n.seen & wanted != wanted || wanted == 0 && before != class;
            n.seen |= wanted;
            n.write |= write;
            n.writes = n.writes.wrapping_add(u64::from(write));
            (before, new)
        };
        if shared_log() {
            self.shared_use(resource, copy, wanted);
        }
        // Diagnostics: what the title's barriers say of the texture where
        // the use stands. (Unordered access asked of a depth texture is
        // its twin's: the title has the texture in that layout all the
        // same.)
        #[cfg(feature = "diagnostics")]
        if _new && copy.rest().is_none() {
            const UNORDERED_ACCESS: u32 = 0x8;
            let needed = if wanted == UNORDERED_ACCESS { wanted } else { legal };
            crate::barriers::used(self, resource as usize, needed, std::panic::Location::caller());
        }
        if before == class {
            return false;
        }
        self.uses_changed.fetch_add(1, Ordering::Relaxed);
        // (A texture the list names first has no draw of the list that
        // made it readable.)
        if write && before != 0 {
            self.texture_writes.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// [`shared_log`]: a use ([`HostList::uses`]) with the program bound
    /// when it was noted. (A list notes a texture read again and again
    /// once, so these are its first programs, not all of them.)
    fn shared_use(&self, resource: crate::object::This, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        // Copies and resolves run no program: the bound one is not theirs.
        const NO_PROGRAM: u32 = 0x400 | 0x800 | 0x1000 | 0x2000;
        let program = if wanted & NO_PROGRAM == 0 { crate::draw::last_bound(self) } else { None };
        let used = SharedUse {
            states: wanted,
            at: crate::resource::texture_memory(resource).map_or(0, |(at, _)| at as usize),
            layer_copy: false,
            programs: program.into_iter().collect(),
        };
        let mut uses = self.shared_uses.lock().unwrap_or_else(|e| e.into_inner());
        uses.entry(std::sync::Arc::as_ptr(copy) as usize).or_default().add(&used);
    }

    /// How often a texture the list names went from another use to one
    /// that writes it (a target, unordered access, a copy or resolve
    /// destination, a clear): while it and [`HostList::id`] stand, what a
    /// draw did to make a texture readable for its shaders still holds
    /// (`crate::draw`'s `Seen`).
    pub(crate) fn texture_writes(&self) -> u64 {
        self.texture_writes.load(Ordering::Relaxed)
    }

    /// The list's last use of `copy` ([`HostList::uses`]), if it has one:
    /// for the diagnostics that read a texture inside the list.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn last_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> Option<u32> {
        let named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        named.get(&(std::sync::Arc::as_ptr(copy) as usize)).map(|n| n.last).filter(|&last| last != 0)
    }

    /// The list's number and how often the last use of a texture it names
    /// changed since: while the key is the same, the last use noted of
    /// every texture is the one noted when the key was read.
    pub(crate) fn uses_key(&self) -> (u64, u64) {
        (self.id(), self.uses_changed.load(Ordering::Relaxed))
    }

    /// A barrier of the title's just read for this list leaves the
    /// subresources `sub` of host texture `copy` in host layout `layout`
    /// (`crate::barriers` `title_groups`); `written`: the title writes
    /// the texture in the layout the entry goes to. Kept for the list's
    /// submission ([`HostList::layouts_submitted`]); the list names the
    /// texture for the order between the host queues ([`Touch`]), as
    /// written where the entry says so.
    #[allow(dead_code)]
    pub(crate) fn stated(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, sub: [u32; 6], layout: u32, written: bool) {
        {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            let n = named.entry(std::sync::Arc::as_ptr(copy) as usize).or_insert_with(|| Named::of(copy));
            n.write |= written;
            n.writes = n.writes.wrapping_add(u64::from(written));
        }
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).push((copy.clone(), sub, layout));
    }

    /// Batched [`Self::stated`]: notes all barriers from a single `title_groups`
    /// call while acquiring each host list mutex once (upstream 5c43fe6).
    pub(crate) fn stated_many<'a>(
        &self,
        items: impl Iterator<Item = (&'a std::sync::Arc<crate::resource::HostTexture>, [u32; 6], u32, bool)> + Clone,
    ) {
        {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            for (copy, _, _, written) in items.clone() {
                let n = named.entry(std::sync::Arc::as_ptr(copy) as usize).or_insert_with(|| Named::of(copy));
                n.write |= written;
                n.writes = n.writes.wrapping_add(u64::from(written));
            }
        }
        {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            for (copy, sub, layout, _) in items {
                entries.push((copy.clone(), sub, layout));
            }
        }
    }

    /// The host layout `copy`, a texture of one subresource, is in at this
    /// point of the list's recording, where a barrier of the title's in this
    /// list stated it ([`HostList::stated`]): the last such entry's. `None`
    /// where the list states none (the layout the list finds it in is known
    /// only at its submission, after the lists submitted before it) or the
    /// texture has more subresources (`crate::hudless`).
    pub(crate) fn stated_layout(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> Option<u32> {
        if copy.shape() != [1, 1, 1] {
            return None;
        }
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.iter().rev().find(|(held, _, _)| std::sync::Arc::ptr_eq(held, copy)).map(|e| e.2)
    }

    /// A copy of the colour without the interface, `id`, was recorded into
    /// the list (`crate::hudless`): taken at its submission.
    pub(crate) fn mark_hudless(&self, id: u64) {
        self.hudless.store(id, Ordering::Relaxed);
    }

    /// The copy of the colour without the interface the list recorded
    /// (0: none).
    pub(crate) fn hudless(&self) -> u64 {
        self.hudless.load(Ordering::Relaxed)
    }

    /// [`HostList::hudless`], taken.
    fn take_hudless(&self) -> u64 {
        self.hudless.swap(0, Ordering::Relaxed)
    }

    /// The list is submitted, in the title's order: its textures are in
    /// the layouts its barriers leave them in
    /// (`crate::resource::HostTexture::stated`).
    fn layouts_submitted(&self) {
        for (copy, sub, layout) in self.entries.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            copy.stated(*sub, *layout);
        }
    }

    /// A texture of the layer's own (`crate::resource::HostTexture::rest`)
    /// is about to be used in this list in a way that needs legacy state
    /// `wanted`: moved there from the state the list has it in, its resting
    /// state where that holds the use. [`HostList::own_back`] brings it
    /// back before the list closes, so every list finds it resting.
    fn own_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        let Some(rest) = copy.rest() else { return };
        let wanted = legal_for(copy.flags(), wanted);
        let to = if wanted & !rest == 0 { rest } else { wanted };
        let from = {
            let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
            let at = away.iter().position(|(c, _)| std::sync::Arc::ptr_eq(c, copy));
            let from = at.map_or(rest, |at| away[at].1);
            match at {
                _ if from == to => return,
                Some(at) if to == rest => drop(away.swap_remove(at)),
                Some(at) => away[at].1 = to,
                None => away.push((copy.clone(), to)),
            }
            from
        };
        if (from | to) & GRAPHICS_STATES != 0 && self.refuse("a move of a texture of the layer's own from or to a state of the graphics stages") {
            return;
        }
        let barrier = transition(&copy.texture, D3D12_RESOURCE_STATES(from as i32), D3D12_RESOURCE_STATES(to as i32));
        // SAFETY: an open list and a live texture.
        unsafe { self.list.ResourceBarrier(&[barrier]) };
    }

    /// What the list had recorded, for the record of a close the host
    /// refused. A release build keeps no note of a list's commands (the
    /// markers are device-removed data's, `LARP_D3D12_DRED`), and a
    /// tester's record of this failure named nothing of the list (an 8 GB
    /// laptop, build 47, 12-14): the counts and the pipelines here say
    /// which pass the list was, and the debug layer (`LARP_D3D12_DEBUG=1`)
    /// names the command. `own_back`: [`HostList::own_back`]'s count.
    fn close_note(&self, own_back: usize) -> String {
        let [drawn, dispatched, dropped] = self.draw_counts.peek();
        let thread = std::thread::current();
        let pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).all();
        let bound: Vec<&str> = pipelines.iter().take(6).map(String::as_str).collect();
        let named = self.named.lock().unwrap_or_else(|e| e.into_inner()).len();
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner()).len();
        let twins = self.twins.lock().unwrap_or_else(|e| e.into_inner()).len();
        let fills = self.card_fills.lock().unwrap_or_else(|e| e.into_inner()).len();
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let last: Vec<&str> = notes.iter().rev().take(6).rev().map(|(what, _)| what.as_str()).collect();
        format!(
            "the list (number {}, closed on thread {}) had {drawn} draws and {dispatched} dispatches recorded for the host and {dropped} dropped; {} pipelines bound{}{}; {named} title textures named, {entries} layouts left by title texture barriers, {twins} depth twins, {own_back} textures of the layer's own taken back to their resting state at the close, {fills} fills on the card; a prelude list: {}; a list behind: {}; ray tracing structures read: {}, written: {}{}",
            self.id.load(Ordering::Relaxed),
            thread.name().unwrap_or("unnamed"),
            pipelines.len(),
            if bound.is_empty() { "" } else { ", by name the first: " },
            bound.join(", "),
            matches!(self.prelude.get(), Some(Some(_))),
            matches!(self.behind.get(), Some(Some(_))),
            self.rt_read.load(Ordering::Relaxed),
            self.rt_write.load(Ordering::Relaxed),
            if last.is_empty() {
                "; no notes of its commands (LARP_D3D12_DRED=1 keeps the programs its draws ran)".to_owned()
            } else {
                format!("; the last of its {} noted commands: {}", notes.len(), last.join(" | "))
            },
        )
    }

    /// Before the close: every texture of the layer's own the list has out
    /// of its resting state goes back to it ([`HostList::own_use`]). How
    /// many went.
    fn own_back(&self) -> usize {
        let away = std::mem::take(&mut *self.away.lock().unwrap_or_else(|e| e.into_inner()));
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = away
            .iter()
            .filter_map(|(copy, state)| {
                let rest = copy.rest()?;
                if (*state | rest) & GRAPHICS_STATES != 0
                    && self.refuse("a move of a texture of the layer's own from or to a state of the graphics stages")
                {
                    return None;
                }
                Some(transition(&copy.texture, D3D12_RESOURCE_STATES(*state as i32), D3D12_RESOURCE_STATES(rest as i32)))
            })
            .collect();
        if !barriers.is_empty() {
            // SAFETY: an open list and live textures (`away`).
            unsafe { self.list.ResourceBarrier(&barriers) };
        }
        barriers.len()
    }

    /// The list's commands name the twin of a depth texture (a view of it,
    /// a copy): held until the list is reset, whatever the title releases.
    pub(crate) fn holds_twin(&self, twin: &std::sync::Arc<crate::resource::Twin>) {
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).entry(std::sync::Arc::as_ptr(twin) as usize).or_insert_with(|| twin.clone());
    }

    /// Records the copy of the subresources `sub` of depth texture `depth`
    /// into its colour twin (`colour`) or of the twin's into the depth
    /// texture, the depth texture in the common layout
    /// (`crate::barriers`); the twin from its resting state and back.
    /// False, counted and said once, for a range of a depth texture with a
    /// stencil plane: its planes' twins are copied whole.
    fn twin_copy(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
        colour: bool,
    ) -> bool {
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        if twin.through.is_some() && !is_all_subresources(sub) {
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_NOT, 1);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    ?sub,
                    "title barriers: one takes a range of a depth texture with a stencil plane into or out of \
                     unordered access; the planes' twins are copied whole, and this one is not (said once; counted)"
                );
            });
            return false;
        }
        // (A compute list copies no depth texture: D3D12 copies those on
        // direct lists only.)
        if self.refuse("a copy between a depth texture and its twin") {
            return false;
        }
        self.holds_twin(twin);
        if !colour {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            let n = named.entry(std::sync::Arc::as_ptr(depth) as usize).or_insert_with(|| Named::of(depth));
            n.write = true;
            n.writes = n.writes.wrapping_add(1);
        }
        if twin.stencil_idle(colour) {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::info!("depth twins: the stencil planes no shader has a view of stay out of the copies (LARP_TWIN_STENCIL_SKIP=1)"));
            return true;
        }
        crate::cardzones::own(self, "layer: depth textures and their twins");
        self.own_use(&twin.colour, if colour { COPY_DEST } else { COPY_SOURCE });
        record_twin_copy(&self.list, depth, twin, sub, colour);
        self.own_use(&twin.colour, UNORDERED_ACCESS);
        true
    }

    /// Behind a barrier of the title's that takes the subresources `sub`
    /// of depth texture `depth` into UNORDERED_ACCESS: its twin, which the
    /// shaders write and read from here, is given what the texture holds.
    pub(crate) fn twin_in(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) {
        if self.twin_copy(depth, twin, sub, true) {
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_IN, 1);
        }
    }

    /// Ahead of a barrier of the title's that takes the subresources `sub`
    /// of depth texture `depth` out of UNORDERED_ACCESS: the texture is
    /// given what the shaders wrote to its twin. A depth plane's twin is
    /// drawn into the plane by a pass ([`record_plane_pass`]), outside the
    /// title's occlusion queries, the whole texture taken to
    /// DEPTH_STENCIL_WRITE for it and back; the pass leaves the list with
    /// its own state, which the next draw or dispatch replaces with the
    /// title's before it sets anything ([`HostList::pass_state_left`]).
    pub(crate) fn twin_out(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        if !self.twin_copy(depth, twin, sub, false) {
            return;
        }
        #[cfg(feature = "diagnostics")]
        crate::barriers::stats::add(crate::barriers::stats::TWINS_OUT, 1);
        let Some(plane) = &twin.plane else { return };
        crate::query::outside(self, || {
            let [write, back] = crate::barriers::depth_written(depth);
            crate::barriers::record_textures(&self.list, &[write]);
            self.own_use(plane, PIXEL_SHADER_RESOURCE);
            record_plane_pass(&self.list, &depth.texture, &plane.texture);
            self.own_use(plane, UNORDERED_ACCESS);
            crate::barriers::record_textures(&self.list, &[back]);
        });
        self.pass_state.store(true, Ordering::Relaxed);
    }

    /// Before a draw or dispatch sets anything on the list: whether the
    /// list holds the state of the pass that draws a depth plane's twin
    /// into the plane ([`HostList::twin_out`]), which the caller replaces
    /// with the title's.
    pub(crate) fn pass_state_left(&self) -> bool {
        self.pass_state.load(Ordering::Relaxed) && self.pass_state.swap(false, Ordering::Relaxed)
    }

    /// [`HostList::pass_state_left`] without taking it: whether the list
    /// holds the pass's state and no draw or dispatch has replaced it yet
    /// (`crate::samestate`: what the title set before the pass is not what
    /// the list has).
    pub(crate) fn pass_state_pending(&self) -> bool {
        self.pass_state.load(Ordering::Relaxed)
    }

    /// At submission: the list that runs just before this one with the
    /// fills done on the card ([`fill_late`]), if it has any. What it
    /// reads goes into `noted`.
    fn prelude(&self, noted: &mut PreludeNotes) -> Option<ID3D12CommandList> {
        let _zone = larp_tracy::zone!("list prelude");
        let fills = std::mem::take(&mut *self.card_fills.lock().unwrap_or_else(|e| e.into_inner()));
        noted.read.extend(fills.iter().map(|(_, _, shadow, _, _)| std::sync::Arc::as_ptr(shadow) as usize));
        if fills.is_empty() {
            return None;
        }
        let Some(list) = self.prelude.get_or_init(|| host().and_then(|h| h.prelude_list(self.alloc_kind()))).as_ref() else {
            fail(format_args!("no host list for a prelude"));
        };
        // SAFETY: the prelude's last submission has finished (the list's
        // has: a host list is submitted again only after that); the
        // buffers are live.
        let recorded = unsafe {
            self.open_side(LEASE_PRELUDE, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: preludes");
                // Behind what the flights' shaders wrote to the copies,
                // into the scratch (a GPU upload heap's buffer, in the
                // common state, taken to the copy state by the copy),
                // which the list's draws then read.
                FILL_LATE[5].fetch_add(1, Ordering::Relaxed);
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    ..Default::default()
                }]);
                let mut chunks: Vec<&ID3D12Resource> = Vec::new();
                for (chunk, at, shadow, from, len) in &fills {
                    list.CopyBufferRegion(chunk, *at, &shadow.buffer, *from, *len);
                    if !chunks.iter().any(|c| c.as_raw() == chunk.as_raw()) {
                        chunks.push(chunk);
                    }
                }
                let read_state = buffer_read_state(self.compute, D3D12_RESOURCE_STATE_GENERIC_READ);
                let read: Vec<D3D12_RESOURCE_BARRIER> = chunks
                    .iter()
                    .map(|c| transition(c, D3D12_RESOURCE_STATE_COPY_DEST, read_state))
                    .collect();
                list.ResourceBarrier(&read);
                crate::cardzones::layer_close(list);
                list.Close()
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host prelude did not record ({e})"));
        }
        self.closed_side(LEASE_PRELUDE);
        // The copies are held by the list's steps until it is reset.
        drop(fills);
        list.cast().ok()
    }

    /// Notes what the command about to be recorded does, as a marker
    /// command whose text the list keeps (diagnostics, with device-removed
    /// data on): the report pairs the breadcrumbs' marker commands with the
    /// texts in order and names the commands a fault stopped among.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_op(&self, what: impl FnOnce() -> String) {
        self.note(what, None);
    }

    /// As [`HostList::note_op`], for a copy that reads the host GPU range
    /// `(address, bytes)`: the report places the faulting address in it.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_read(&self, what: impl FnOnce() -> String, range: (u64, u64)) {
        self.note(what, Some(range));
    }

    #[cfg(feature = "diagnostics")]
    fn note(&self, what: impl FnOnce() -> String, range: Option<(u64, u64)>) {
        if !crumbs_on() {
            crate::capture::op(std::ptr::from_ref(self) as usize, what);
            return;
        }
        {
            let started = std::time::Instant::now();
            let at = self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
            if let Some((heap, _)) = self.stamps() && at < STAMPS - 1 {
                // SAFETY: an open list and our query heap.
                unsafe { self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
            }
            let what = what();
            crate::capture::op(std::ptr::from_ref(self) as usize, || what.clone());
            self.marker(what, range);
            crate::copystat::add(crate::copystat::C::NoteNs, started.elapsed().as_nanos() as u64);
        }
    }

    /// In a build without diagnostics, with device-removed data on: notes
    /// the program the title's draw or dispatch about to be recorded runs
    /// (`what`: its kind and the pipeline's name), as [`HostList::note_op`]
    /// notes the whole command in a diagnostics build. Called where that
    /// is, so the report reads the two alike; with nothing else noted, a
    /// command of the layer's own has no marker before it.
    #[cfg(not(feature = "diagnostics"))]
    pub(crate) fn note_program(&self, what: impl FnOnce() -> String) {
        if crumbs_on() {
            self.marker(what(), None);
        }
    }

    /// A marker command with `what` as its text, and the text kept in the
    /// order recorded: the runtime's history of a list has the marker
    /// commands and not their texts, so the k-th marker is the k-th note.
    fn marker(&self, what: String, range: Option<(u64, u64)>) {
        let text: Vec<u16> = what.encode_utf16().chain([0]).collect();
        const UNICODE: u32 = 0;
        // SAFETY: an open list; the marker is copied when recorded.
        unsafe {
            self.list.SetMarker(UNICODE, Some(text.as_ptr().cast()), 2 * text.len() as u32)
        };
        self.notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((what, range));
    }

    /// A submission takes this host list for a title list holding `repeat`.
    pub(crate) fn mark(&self, repeat: Repeat) {
        let bits = u8::from(repeat.syncs) | (u8::from(repeat.again) << 1) | (u8::from(repeat.worked) << 2);
        self.repeat.store(bits, Ordering::Relaxed);
    }

    /// What [`HostList::mark`] was told.
    fn repeat(&self) -> Repeat {
        let bits = self.repeat.load(Ordering::Relaxed);
        Repeat { syncs: bits & 1 != 0, again: bits & 2 != 0, worked: bits & 4 != 0 }
    }

    /// Whether nothing recorded since the list was opened does any work:
    /// no draw or dispatch (the first keeps its pipeline), no copy, clear,
    /// upload or resolve (they defer a step or name a texture), no barrier
    /// of a texture, no bottom-of-pipe write. State set on the list does not count.
    pub(crate) fn untouched(&self) -> bool {
        {
            let deferred = self.deferred();
            if !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.copies_held.is_empty()
                && deferred.held.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.at_close.is_empty())
            {
                return false;
            }
        }
        self.named.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Notes a pipeline the list binds.
    pub(crate) fn used_pipeline(&self, name: &std::sync::Arc<str>) {
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).note(name, crate::smallcpu::names_shared());
    }

    fn deferred(&self) -> std::sync::MutexGuard<'_, Deferred> {
        self.deferred.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`HostList::deferred`] with the bulk steps of the heap pass made
    /// into their `Refresh`es: for everything that reads the list's steps.
    fn deferred_expanded(&self) -> std::sync::MutexGuard<'_, Deferred> {
        let mut deferred = self.deferred();
        deferred.expand_bulk();
        deferred
    }

    /// Copies `len` bytes from `src` to `dst` when the list is submitted.
    ///
    /// Each copy is done at submission through the kernel, which reports a
    /// page that is not there instead of faulting (`copy_mapped`), tells
    /// the write watch and the guards, and ends the refreshes gathered so
    /// far: a call into the kernel for some 480 bytes, 14,042 times a frame
    /// in one run (6.8 MB; "moves 19 ms" with the refreshes' own reads).
    pub(crate) fn defer_copy(&self, dst: *mut u8, src: *const u8, len: usize, from: StepFrom) {
        let mut deferred = self.deferred();
        deferred
            .copies
            .push(Step::Copy(dst as usize, src as usize, len, from));
        deferred.refreshed.clear();
        deferred.bulk_runs.clear();
        self.refresh_epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// `len` bytes of the host copy `shadow` from title
    /// address `address`, copied on the card where the list stands into its
    /// device-local constants buffer: the GPU address of the bytes there (on
    /// 256 bytes, for a constant buffer view), or `None` (no buffer, no room).
    ///
    /// A fill of upload memory reads title memory on the CPU at submission,
    /// and a submission whose fill reads what a flight's shaders write waits
    /// for the flight to land (52-80 ms a frame in the world, one table
    /// constant buffer of 512 bytes). Read on the card, behind the flight (on
    /// the same host queue by its order, on the other by a wait for what the
    /// list's copies on the card read, [`meet`]), those bytes are what the
    /// shaders wrote without the wait; title writes to them reach the copy
    /// first, through its refresh.
    pub(crate) fn card_constants(&self, shadow: &crate::shadow::Shadow, address: u64, len: u64) -> Option<u64> {
        let (buffer, at) = self.card_constants_at(shadow, address, len)?;
        // SAFETY: a live buffer.
        Some(unsafe { buffer.GetGPUVirtualAddress() } + at)
    }

    /// [`Self::card_constants`], as the buffer and the byte in it (on 256
    /// bytes) the copy is at: what a raw view of the bytes is made from (a
    /// table's constants, `crate::draw`).
    pub(crate) fn card_constants_at(
        &self,
        shadow: &crate::shadow::Shadow,
        address: u64,
        len: u64,
    ) -> Option<(ID3D12Resource, u64)> {
        const SIZE: u64 = 1 << 20;
        let host = host()?;
        let offset = shadow.offset_in(address)?;
        if len == 0 || shadow.left(address) < len {
            return None;
        }
        let room = len.next_multiple_of(256);
        let mut c = self.card_constants.lock().unwrap_or_else(|e| e.into_inner());
        if c.is_none() {
            let buffer = host.uav_buffer(Pool::Bind, SIZE)?;
            name(&buffer, || "list constants on the card".into());
            *c = Some((buffer, 0, false));
        }
        let (buffer, used, readable) = c.as_mut()?;
        let buffer: &ID3D12Resource = buffer;
        if *used + room > SIZE {
            return None;
        }
        let at = *used;
        *used += room;
        // Read as a constant buffer (a root view) and through a raw view (a
        // table's constants): every read state a shader's buffer takes.
        let constants = buffer_read_state(
            self.compute,
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        );
        // SAFETY: an open list; both buffers are live and the ranges inside
        // them (checked above).
        unsafe {
            if *readable {
                self.list.ResourceBarrier(&[transition(buffer, constants, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            // What shaders of this list wrote to the copy before, first.
            self.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
            self.list.CopyBufferRegion(buffer, at, &shadow.buffer, offset, len);
            self.list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, constants)]);
            *readable = true;
            self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).push((
                std::ptr::from_ref(shadow) as usize,
                address as usize,
                (address + len) as usize,
            ));
            Some((buffer.clone(), at))
        }
    }

    /// [`copy_late`], at a title buffer copy the submission's plan takes to
    /// the card: both copies' ranges brought up to date, the destination's
    /// declared written by this submission, and the copy recorded for the
    /// list's prelude.
    fn copy_on_card(
        &self,
        source: &std::sync::Arc<crate::shadow::Shadow>,
        dest: &std::sync::Arc<crate::shadow::Shadow>,
        dst: usize,
        src: usize,
        len: usize,
        batch: &mut Batch,
    ) {
        let (Some(from), Some(to)) = (source.offset_in(src as u64), dest.offset_in(dst as u64)) else {
            return;
        };
        // The source's title bytes around what the flights' shaders write.
        batch.add(source, src, len, Ask::sized(Who::Fill, len as u64));
        // The destination as title memory has it, then declared written:
        // what changes there is found after the flight and put back, as
        // for a shader's write (`Step::GpuWrite`).
        batch.add(dest, dst, len, Ask::sized(Who::Fill, len as u64));
        batch.flush_one(dest);
        {
            let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
            dest.writing(dst, len);
        }
        self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).push((dest.clone(), dst, len));
        CARD_COPIES.with(|c| {
            c.borrow_mut().push(CardCopy {
                src: source.clone(),
                from,
                dst: dest.clone(),
                to,
                len: len as u64,
            })
        });
    }

    /// The scratch chunk of this list in a GPU upload heap that holds
    /// `[dst, dst + len)`, and the offset there ([`fill_late`]).
    fn fill_chunk(&self, dst: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
        let s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        s.chunks
            .iter()
            .find(|(c, size)| c.card && c.data <= dst && dst + len <= c.data + *size as usize)
            .map(|(c, _)| (c.buffer.clone(), (dst - c.data) as u64))
    }

    /// Copies `len` bytes of title memory at `src` into the list's upload
    /// memory at `dst` when the list is submitted.
    /// (Or at the list's close, on the recording thread, for a table's
    /// constant view whose source is in the transient pool:
    /// `crate::fillclose`.)
    pub(crate) fn defer_fill(&self, dst: *mut u8, src: *const u8, len: usize, from: StepFrom) {
        // A piece's address is not memory: its system copy is read
        // (`crate::pieces`).
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as *const u8;
        let mut deferred = self.deferred();
        if deferred.at_close.hold(dst as usize, src as usize, len, from) {
            return;
        }
        deferred.copies.push(Step::Fill(dst as usize, src as usize, len, from));
    }

    /// Diagnostics: a bind of `pipeline` names `size` bytes of constants at
    /// title address `address` that the card reads in the heap view
    /// (`crate::constcheck`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn heap_constants(&self, address: u64, size: u32, pipeline: usize) {
        self.deferred().heap_constants.note(address, size, pipeline);
    }

    /// Diagnostics, with the fed heap's check: a bind reads `len` bytes at
    /// title address `address` of the fed heap (`crate::heapfeed::Reads`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn fed_read(&self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        self.deferred().fed_reads.note(address, len, ask);
    }

    /// Brings `[address, address + len)` of a buffer's host copy up to date
    /// when the list is submitted (once per range until a title copy
    /// intervenes), keeping the copy alive until the list is reset.
    pub(crate) fn defer_refresh(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
        ask: Ask,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if deferred.bulk_has(&key) {
            return;
        }
        if deferred.refreshed.insert(key) {
            deferred
                .copies
                .push(Step::Refresh(shadow.clone(), address, len, ask));
        }
    }

    /// Brings exactly `[address, address + len)` of a buffer's host copy up
    /// to date when the list is submitted, copied whole (`Step::Exact`),
    /// once per range until a title copy intervenes; keeps the copy alive
    /// until the list is reset.
    pub(crate) fn defer_exact(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
        ask: Ask,
    ) {
        let mut deferred = self.deferred();
        // Apart from a plain refresh of the same range.
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len | 1 << 63);
        if deferred.refreshed.insert(key) {
            deferred.copies.push(Step::Exact(shadow.clone(), address, len, ask));
        }
    }

    /// Shaders of the list write `[address, address + len)` of a buffer's
    /// host copy: copied back into title memory once the list has run.
    pub(crate) fn defer_gpu_write(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        self.deferred()
            .copies
            .push(Step::GpuWrite(shadow.clone(), address, len));
    }

    /// A read back: once the list has run, `rows` rows of `row` bytes go
    /// from `buffer` (rows 256-byte pitched, see `PlacedFootprint::host_rows`)
    /// to title memory at `dst`, pitched `pitch`. The buffer lives until
    /// the list is reset.
    pub(crate) fn defer_read_back(&self, buffer: ID3D12Resource, dst: *mut u8, [row, rows, pitch]: [usize; 3]) {
        self.deferred().backs.push((buffer, dst as usize, [row, rows, pitch]));
    }

    /// For `crate::copyback`: the textures the list moved into a write
    /// state since its reset, by resource, with their host copies.
    pub(crate) fn wrote(&self) -> Vec<(usize, std::sync::Arc<crate::resource::HostTexture>)> {
        self.deferred().wrote.iter().map(|(&k, c)| (k, c.clone())).collect()
    }

    /// For `crate::copyback`: records the list that runs behind the
    /// submission this list ends (`record` fills it) and returns it closed.
    /// As for the prelude, the list is not executing: a host list is
    /// submitted again only once its last submission has run.
    pub(crate) fn record_behind(&self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> Option<ID3D12CommandList> {
        let list = self.behind.get_or_init(|| host().and_then(|h| h.prelude_list(self.alloc_kind()))).as_ref()?;
        // SAFETY: as above; the caller records commands on live objects.
        let recorded = unsafe {
            self.open_side(LEASE_BEHIND, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: copies back behind the lists");
                record(list);
                crate::cardzones::layer_close(list);
                list.Close()
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host list of texture copies back did not record ({e})"));
        }
        self.closed_side(LEASE_BEHIND);
        list.cast().ok()
    }

    /// For `crate::copyback`: copies into textures' readback buffers
    /// recorded behind this submission of the list, counted once it has run
    /// (`read_backs`).
    pub(crate) fn defer_texture_backs(&self, backs: Vec<crate::copyback::Back>) {
        self.deferred().texture_backs.extend(backs);
    }

    /// For `crate::copyback`: the list declares `[address, address + len)`
    /// of the readback object whose copy is `shadow` written (shader
    /// writes, a copy into it): copied back behind its submission.
    pub(crate) fn note_readback(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) {
        let end = address.saturating_add(len);
        if address == end {
            return;
        }
        let mut d = self.deferred();
        match d.readbacks.iter_mut().find(|writes| std::sync::Arc::ptr_eq(&writes.shadow, shadow)) {
            Some(writes) => writes.insert(address, end),
            None => {
                d.readbacks.push(crate::copyback::readbacks::Writes {
                    shadow: shadow.clone(),
                    ranges: vec![(address, end)],
                });
            }
        }
    }

    /// For `crate::copyback`: the readback objects' ranges the list
    /// declared written since its reset ([`HostList::note_readback`]).
    pub(crate) fn readback_writes(&self) -> Vec<crate::copyback::readbacks::Writes> {
        self.deferred().readbacks.clone()
    }

    /// For `crate::copyback`: copies of readback objects recorded behind
    /// this submission of the list, landed once it has run (`read_backs`).
    pub(crate) fn defer_readback_backs(&self, backs: Vec<crate::copyback::readbacks::Back>) {
        self.deferred().readback_backs.extend(backs);
    }

    #[cfg(test)]
    pub(crate) fn land_readbacks_for_test(&self) {
        read_backs(self);
    }

    /// Stores `what` (`bytes` of it) at `dst` once the list has run.
    pub(crate) fn defer_write(&self, dst: *mut u8, what: crate::queue::Written, bytes: usize) {
        self.deferred().writes.push((dst as usize, what, bytes));
    }

    /// The list ends at a bottom-of-pipe value write a queue may wait for
    /// (`crate::list`'s cut there): its submission signals the host queue's
    /// fence behind it, and the write counts from that signal.
    pub(crate) fn end_at_write(&self) {
        self.deferred().ends_at_write = true;
    }

    /// Whether [`HostList::end_at_write`] was said since the list's reset.
    pub(crate) fn ends_at_write(&self) -> bool {
        self.deferred().ends_at_write
    }

    /// A mapped upload buffer of `size` bytes, alive until the list is
    /// reset.
    ///
    /// shortcut: one buffer per copy; pool them once uploads are frequent.
    pub(crate) fn upload(&self, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        let (buffer, data) = host.upload_buffer(Pool::Upload, size)?;
        name(&buffer, || format!("list upload {size:#x}"));
        self.deferred().hold_upload(buffer.clone(), size);
        crate::linkbytes::add(crate::linkbytes::Kind::ListUploads, size);
        Some((buffer, data))
    }

    /// `len` bytes of upload memory (256-byte aligned) until the list is
    /// reset: the host GPU address and the CPU pointer.
    pub(crate) fn scratch(&self, len: u64) -> Option<(u64, *mut u8)> {
        self.scratch_at(len, false).map(|(_, gpu, data)| (gpu, data))
    }

    /// As [`Self::scratch`], for a view of the bytes: the buffer they are
    /// in and their offset there, the host GPU address and the CPU pointer.
    ///
    /// The buffer is lent, not counted (no AddRef, and no Release when the
    /// caller is done: a count every recording thread's binds changed
    /// under vkd3d-proton). The list holds it until it is reset or released
    /// (`HostList::clear`: its chunks given back, its uploads let go), and
    /// that is done only with the list closed after its submissions ran,
    /// never while a recording call holds the list: within the caller's
    /// recording call the buffer lives. A caller that keeps it past that
    /// takes a count of its own (`InterfaceRef::to_owned`).
    #[allow(clippy::type_complexity)]
    pub(crate) fn scratch_view(&self, len: u64) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64, u64, *mut u8)> {
        let (place, gpu, data) = self.scratch_at(len, true)?;
        let (buffer, offset) = place?;
        Some((buffer, offset, gpu, data))
    }

    /// [`Self::scratch`]; with `place`, also the buffer, lent as
    /// [`Self::scratch_view`] says, and the offset in it.
    #[allow(clippy::type_complexity)]
    fn scratch_at(&self, len: u64, place: bool) -> Option<(Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64)>, u64, *mut u8)> {
        // SAFETY: a buffer the list holds until its reset or release, which
        // a recording call that borrows the list does not see happen
        // ([`Self::scratch_view`]).
        let lent = |buffer: &ID3D12Resource| unsafe {
            windows::core::InterfaceRef::from_raw(std::ptr::NonNull::new_unchecked(buffer.as_raw()))
        };
        let host = host()?;
        let mut s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        let len = len.max(1).next_multiple_of(256);
        crate::linkbytes::add(
            if host.gpu_upload_supported() { crate::linkbytes::Kind::ScratchMapped } else { crate::linkbytes::Kind::ScratchPc },
            len,
        );
        if len > SCRATCH_CHUNK {
            let (buffer, data) = scratch_buffer(host, len)?;
            name(&buffer, || format!("list scratch {len:#x}"));
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let place = place.then(|| (lent(&buffer), 0));
            self.deferred().hold_upload(buffer, len);
            return Some((place, gpu, data));
        }
        // The chunk in use while `len` fits in what is left of it, else the
        // next one (a list's first chunk may be a small one).
        while s.current < s.chunks.len() && s.used + len > s.chunks[s.current].1 {
            (s.current, s.used) = (s.current + 1, 0);
            // (The list is one thread's while it records: a plain count.)
            self.scratch_turns.fetch_add(1, Ordering::Relaxed);
        }
        if s.current == s.chunks.len() {
            let size = next_chunk_size(s.chunks.last().map(|c| c.1), len, scratch_ladder());
            let chunk = take_chunk(host, size)?;
            s.chunks.push((chunk, size));
            s.used = 0;
        }
        let (data, gpu) = (s.chunks[s.current].0.data, s.chunks[s.current].0.gpu);
        let at = s.used;
        s.used += len;
        let place = place.then(|| (lent(&s.chunks[s.current].0.buffer), at));
        Some((place, gpu + at, (data + at as usize) as *mut u8))
    }

    /// `words` for the list's scratch memory (`LARP_WORDS_TOGETHER`): the
    /// buffer they will lie in, lent as [`HostList::scratch_view`] says, and
    /// their byte offset there. They are written with the others put before
    /// and after them ([`Words`]), at the latest when the list is closed
    /// ([`HostList::close`]): every list is closed before it is submitted, so
    /// the card finds them, and nothing on the processor reads them there.
    /// None without scratch memory.
    pub(crate) fn put_words(&self, words: &[u32]) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64)> {
        let mut kept = self.words.lock().unwrap_or_else(|e| e.into_inner());
        let kept = &mut *kept;
        let at = match kept.fits(words.len(), self.scratch_turns.load(Ordering::Relaxed)) {
            Some(at) => at,
            None => {
                let first = kept.chunk == 0;
                kept.out();
                let room = words.len().next_multiple_of(WORDS_AT).max(if first { WORDS_FIRST } else { WORDS_ROOM });
                let (buffer, offset, _, to) = self.scratch_view(room as u64 * 4)?;
                (kept.chunk, kept.offset, kept.to, kept.room) = (buffer.as_raw() as usize, offset, to as usize, room);
                // (Read after the room was taken, which may itself have gone
                // on to the next chunk.)
                kept.turn = self.scratch_turns.load(Ordering::Relaxed);
                kept.put.reserve(room);
                0
            }
        };
        kept.add(at, words);
        // SAFETY: the buffer of the room, which is one of the list's chunks
        // or an upload it holds, until its reset or release
        // ([`HostList::scratch_view`]).
        let buffer = unsafe { windows::core::InterfaceRef::from_raw(std::ptr::NonNull::new(kept.chunk as *mut std::ffi::c_void)?) };
        Some((buffer, kept.offset + at as u64 * 4))
    }

    /// The bytes of scratch chunks the list holds now (after a reset:
    /// none).
    pub(crate) fn scratch_kept(&self) -> u64 {
        let scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        scratch.chunks.iter().map(|c| c.1).sum()
    }

    /// The host address of the list's indirect-work budget, zeroed at each
    /// submission of the list from the first use after a reset on.
    pub(crate) fn budget(&self) -> Option<u64> {
        let (buffer, data) = self
            .budget
            .get_or_init(|| {
                let (b, d) = host()?.shared_buffer(Pool::Bind, 256)?;
                Some((b, d as usize))
            })
            .as_ref()?;
        let card = self.card_budget.get_or_init(|| self.make_card_budget()).as_ref();
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = *data;
            // SAFETY: the list's own mapped words, written before it runs.
            // The words after the budget hold what the clamp noted about the
            // list's last run (mesh dispatches: the largest group count
            // asked for, the groups asked in all; with the card's copy, as
            // the list's end copied them here): taken, then zeroed.
            deferred.copies.push(Step::Host(Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                // Word 0: the budget the last run spent (with the card's
                // copy, as the list's end copied it here).
                let spent = u64::from(words.read_volatile());
                BUDGET_SPENT[0].fetch_max(spent, Ordering::Relaxed);
                if spent >= 1 << 27 {
                    BUDGET_SPENT[1].fetch_add(1, Ordering::Relaxed);
                }
                for (k, note) in CLAMP_NOTES.iter().enumerate() {
                    note.fetch_add(u64::from(words.add(5 + k).read_volatile()), Ordering::Relaxed);
                }
                // Words 7 and 8: the check of records executed as made
                // (`crate::indirect::record_check`).
                #[cfg(feature = "diagnostics")]
                {
                    let asked = &crate::indirect::EXEMPT_ASKED;
                    asked[0].fetch_add(u64::from(words.add(7).read_volatile()), Ordering::Relaxed);
                    asked[1].fetch_max(u64::from(words.add(8).read_volatile()), Ordering::Relaxed);
                    asked[2].fetch_max(u64::from(words.add(9).read_volatile()), Ordering::Relaxed);
                }
                for k in 0..10 {
                    words.add(k).write_volatile(0);
                }
            })));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        // SAFETY: a live buffer.
        Some(unsafe { card.unwrap_or(buffer).GetGPUVirtualAddress() })
    }

    /// The budget's words in the card's own memory, if the list can zero
    /// them itself (`WriteBufferImmediate`). The clamp charges them with
    /// atomics, at least two in a row for every clamp; in mapped memory on
    /// a card of its own each of them crosses the bus.
    fn make_card_budget(&self) -> Option<ID3D12Resource> {
        let buffer = host()?.uav_buffer(Pool::Bind, 256)?;
        name(&buffer, || "indirect budget".to_owned());
        Some(buffer)
    }

    /// Records, before the list's first clamp, the zeroing of the card's
    /// copy of the budget: common, written as a copy, then left for
    /// unordered access until the list closes ([`HostList::card_budget_out`]).
    /// With `LARP_GPU_BUDGET_PROMOTED=1` (`crate::diet`) no transition takes
    /// it from common to the copy state: the write does, by D3D12's implicit
    /// promotion of a buffer in the common state, as the clamp's writes take
    /// its scratch and its reads the records (`crate::indirect`).
    fn zero_card_budget(&self, card: &ID3D12Resource) {
        // SAFETY: a live buffer.
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros = [0u64, 4, 8, 12, 16, 20, 24, 28, 32, 36].map(|offset| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: at + offset,
            Value: 0,
        });
        let promoted = crate::diet::BUDGET_PROMOTED.leave_out(true);
        // SAFETY: an open list; the buffer is the list's own and in the
        // common state at the start of every recording (a buffer decays to
        // it when the submission that ran it has run, whatever state the
        // list left it in).
        unsafe {
            if !promoted {
                self.list.ResourceBarrier(&[transition(
                    card,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
            }
            // `list7`, cast once when the list was made, is a CommandList2 too: no
            // QueryInterface per list (larpcity larp 62cdad99).
            self.list7.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    /// Before the list closes, if this recording charged the card's copy
    /// of the budget: its notes on mesh records go to the mapped words
    /// (read at the next submission), and it goes back to common. With
    /// `LARP_GPU_BUDGET_PROMOTED=1` (`crate::diet`) it is left as the copy's
    /// source: nothing of the list touches it after the copy, and a buffer
    /// decays to common when the submission that ran it has run.
    fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed {
            return;
        }
        let (Some(Some(card)), Some(Some((mapped, _)))) =
            (self.card_budget.get(), self.budget.get())
        else {
            return;
        };
        // SAFETY: an open list; both buffers are the list's own. The
        // mapped one is promoted from common to the copy destination.
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            // The budget spent too, for the frame line (`BUDGET_SPENT`).
            self.list.CopyBufferRegion(mapped, 0, card, 0, 40);
            if !crate::diet::BUDGET_PROMOTED.leave_out(true) {
                self.list.ResourceBarrier(&[transition(
                    card,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
        }
    }

    /// A device-local unordered-access buffer of at least `size` bytes for
    /// clamped indirect arguments, reused across executions and resets of the
    /// list. Smaller buffers replaced mid-list stay alive until
    /// [`HostList::reset`].
    pub(crate) fn indirect_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let needed = size.max(64 << 10);
        let mut slot = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, cap)) = &*slot
            && *cap >= needed
        {
            return Some(buffer.clone());
        }
        let prev = slot.as_ref().map_or(0, |(_, cap)| *cap);
        let alloc = prev
            .saturating_mul(2)
            .max(needed)
            .next_multiple_of(64 << 10);
        // A piece of a heap of ours (`crate::heaps`): a clamp writes a place
        // of it before the execution it is for fetches there.
        let host = host()?;
        let buffer = crate::heaps::buffer(
            &host.device,
            crate::heaps::Kind::Card,
            Pool::Bind,
            alloc,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )
        .or_else(|| host.uav_buffer(Pool::Bind, alloc))?;
        name(&buffer, || format!("indirect arguments {alloc:#x}"));
        let old = slot.replace((buffer.clone(), alloc));
        drop(slot);
        if let Some((old_buf, _)) = old {
            self.keep(&old_buf);
        }
        Some(buffer)
    }

    /// A place of `size` bytes in the list's indirect scratch buffer
    /// ([`HostList::indirect_scratch`]) that no earlier clamp of this
    /// recording wrote: from where the last one's ended, in a bigger buffer
    /// when the one in use is full (nothing of this recording read that
    /// one). A clamp's write is ordered after nothing, so it must not land
    /// where an earlier execution of the list fetches. The buffer and the
    /// offset.
    pub(crate) fn indirect_slot(&self, size: u64) -> Option<(ID3D12Resource, u64)> {
        let at = self.deferred().indirect_used;
        let buffer = self.indirect_scratch(at.checked_add(size)?)?;
        self.deferred().indirect_used = at + size;
        Some((buffer, at))
    }

    /// The list uses the buffer object `object` (`crate::bufobj`) while a
    /// write lock on it is open: noted once per object, and counted.
    /// Whether this was the list's first such use of it.
    pub(crate) fn note_open_use(&self, object: &std::sync::Arc<crate::bufobj::Object>) -> bool {
        let mut d = self.deferred();
        if d.open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object)) {
            return false;
        }
        d.open_uses.push(object.clone());
        drop(d);
        #[cfg(feature = "diagnostics")]
        crate::bufobj::used_open(object);
        true
    }

    /// Diagnostics (the repeat check): whether the list noted a use of
    /// `object` under an open write lock ([`HostList::note_open_use`]) not
    /// yet taken.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn noted_open_use(&self, object: &std::sync::Arc<crate::bufobj::Object>) -> bool {
        self.deferred().open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object))
    }

    /// The buffer objects noted by [`HostList::note_open_use`] since the
    /// reset, taken (at the list's submission).
    pub(crate) fn take_open_uses(&self) -> Vec<std::sync::Arc<crate::bufobj::Object>> {
        std::mem::take(&mut self.deferred().open_uses)
    }

    /// What the list's refreshes are at: its number and how often
    /// `refreshed` was emptied since. While the key is the same, a refresh
    /// the list asked for is in `refreshed`.
    pub(crate) fn refresh_key(&self) -> (u64, u64) {
        (self.id(), self.refresh_epoch.load(Ordering::Relaxed))
    }

    /// Diagnostics (the repeat check): whether the list asked a refresh of
    /// `len` bytes at `address` of `shadow` since `refreshed` was last
    /// emptied.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn refresh_asked(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) -> bool {
        {
            let d = self.deferred();
            let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
            d.refreshed.contains(&key) || d.bulk_has(&key)
        }
    }

    /// Holds host copy `shadow` (one whose card buffer is the layer's,
    /// `crate::shadow::Shadow::only_held`) until the list is reset, once
    /// however often it is asked: the copy holds its buffer, and the
    /// submission's plan counts it as read by the list. Whether this was
    /// the list's first hold of it. A copy asked again while it is at its
    /// place in `held_lately` takes no lock (a table's entries ask once per
    /// list and view, `crate::draw`'s `Seen`; root views, vertex buffers
    /// and the heap pass ask at their every use).
    pub(crate) fn hold_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        let copy = std::sync::Arc::as_ptr(shadow) as usize;
        // (A copy is its own line of memory at least: the bits above 6.)
        let lately = &self.held_lately[(copy >> 6) % HELD_LATELY];
        let first = if lately.load(Ordering::Relaxed) == copy {
            false
        } else {
            let mut deferred = self.deferred();
            let first = match deferred.copies_held.entry(copy) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(shadow.clone());
                    true
                }
                std::collections::hash_map::Entry::Occupied(_) => false,
            };
            lately.store(copy, Ordering::Relaxed);
            first
        };
        #[cfg(feature = "diagnostics")]
        {
            use crate::descriptor::host::drawstat;
            drawstat::add(if first { drawstat::COPIES_HELD } else { drawstat::COPIES_HELD_AGAIN }, 1);
        }
        first
    }

    /// Runs `f` with the list's deferred work locked once for all its asks
    /// ([`RefreshBatch`]): the heap pass asks some 6,000 copies a frame,
    /// each [`HostList::defer_refresh`] or [`HostList::hold_copy`] taking
    /// the lock again (skuza-oss/vodka ed07de8, `defer_refresh_batch`).
    /// Nothing that takes the list's locks may run inside `f`.
    pub(crate) fn refresh_batch<R>(&self, f: impl FnOnce(&mut RefreshBatch<'_>) -> R) -> R {
        let mut deferred = self.deferred();
        f(&mut RefreshBatch { deferred: &mut deferred, held_lately: &self.held_lately })
    }

    /// Diagnostics (the repeat check): whether the list holds `shadow`.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.deferred().copies_held.contains_key(&(std::sync::Arc::as_ptr(shadow) as usize))
    }
    /// This list reads host ray-tracing structures (a trace): a submission
    /// of the other host queue that writes them is ordered against it
    /// ([`meet`], larp #5507).
    pub(crate) fn note_rt_read(&self) {
        self.rt_read.store(true, Ordering::Relaxed);
    }

    /// This list writes host ray-tracing structures or their position
    /// copies (a build or a copy): a submission of the other host queue that
    /// reads or writes them is ordered against it ([`meet`], larp #5507).
    pub(crate) fn note_rt_write(&self) {
        self.rt_write.store(true, Ordering::Relaxed);
    }

    /// Keeps `object` alive until the list is reset; whether the list did
    /// not hold it yet.
    pub(crate) fn keep(&self, object: &impl Interface) -> bool {
        let mut deferred = self.deferred();
        // Once per list: a pipeline and its root signature are named at
        // every change of pipeline, and one hold keeps them.
        let new = deferred.kept_ids.insert(object.as_raw() as usize);
        if new && let Ok(object) = object.cast::<windows::core::IUnknown>() {
            deferred.kept.push(object);
        }
        new
    }

    /// Keeps a pipeline `pso` and its `root` signature alive until the list is reset, under one
    /// lock; whether the list did not hold `pso` yet. Port of larpcity larp 62cdad99 (#2416),
    /// GPL-3.0.
    pub(crate) fn keep_pipeline(&self, pso: &impl Interface, root: &impl Interface) -> bool {
        let mut deferred = self.deferred();
        let new = deferred.kept_ids.insert(pso.as_raw() as usize);
        if new && let Ok(object) = pso.cast::<windows::core::IUnknown>() {
            deferred.kept.push(object);
        }
        if deferred.kept_ids.insert(root.as_raw() as usize)
            && let Ok(object) = root.cast::<windows::core::IUnknown>()
        {
            deferred.kept.push(object);
        }
        new
    }

    #[cfg(test)]
    pub(crate) fn kept_for_test(&self, object: &impl Interface) -> bool {
        self.deferred().kept_ids.contains(&(object.as_raw() as usize))
    }

    /// Whether this is the list's first sight of `id` since its reset: the
    /// address of a thing alive that the list then holds as one
    /// ([`HostList::hold`]), among the objects' own ([`HostList::keep`]).
    pub(crate) fn first(&self, id: usize) -> bool {
        self.deferred().kept_ids.insert(id)
    }

    /// Keeps `thing` until the list is reset (after it has run, or without
    /// running).
    pub(crate) fn hold(&self, thing: Box<dyn std::any::Any + Send>) {
        self.deferred().held.push(thing);
    }

    /// Pins a staged VRAM address-directory version (`crate::memory`) to this
    /// recording until the list is reset (survives repeated submissions).
    pub(crate) fn use_staged_directory(&self, directory: &std::sync::Arc<crate::memory::StagedDirectory>) {
        let mut deferred = self.deferred();
        if !deferred.staged_directories.iter().any(|other| std::sync::Arc::ptr_eq(other, directory)) {
            deferred.staged_directories.push(directory.clone());
        }
    }

    /// The title's occlusion queries on the list (`crate::query`).
    pub(crate) fn queries(&self) -> &crate::query::OnList {
        &self.queries
    }

    /// The list's number since its last reset ([`HostList::id`]).
    pub(crate) fn id(&self) -> u64 {
        self.id.load(Ordering::Relaxed)
    }

    /// What `crate::barriers` keeps of the list's draws and barrier calls.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn barrier_marks(&self) -> std::sync::MutexGuard<'_, crate::barriers::Marks> {
        self.barrier_marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Notes that a shader of the list picks buffers from the view heap by
    /// an index: what the frame's heap pass makes ready is read by it
    /// (`crate::heappasshelp::wait_for`).
    pub(crate) fn note_picks(&self) {
        self.picks.store(true, Ordering::Release);
    }

    /// Whether [`HostList::note_picks`] was said since the last reset.
    pub(crate) fn picks(&self) -> bool {
        self.picks.load(Ordering::Acquire)
    }

    /// Whether this is the first time since the reset that the list asks
    /// about `key` (a texture to bring up to date).
    pub(crate) fn first_use(&self, key: usize) -> bool {
        self.deferred().textures.insert(key)
    }

    /// Runs `work` when the list is submitted, in order with its copies.
    /// `work` may write title memory (refreshes after it copy again).
    pub(crate) fn defer(&self, work: impl Fn() + Send + 'static) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Run(Box::new(work)));
        deferred.refreshed.clear();
        deferred.bulk_runs.clear();
        self.refresh_epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// As [`HostList::defer`], for work that writes only host memory.
    pub(crate) fn defer_host(&self, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work)));
    }

    /// As [`HostList::defer_host`], recording the title-memory range
    /// `[src, src + len)` read by `work` so late-wait / relay waits for
    /// in-flight writes to that range.
    pub(crate) fn defer_host_read(&self, src: *const u8, len: usize, work: impl Fn() + Send + 'static) {
        self.deferred()
            .copies
            .push(Step::HostRead(src as usize, len, Box::new(work)));
    }

    /// Runs the list's submission-time steps; refreshes go into `batch`
    /// (the title's big buffers, a 174 MB one among them, are read by most
    /// lists of a submission, through many ranges).
    fn run_deferred(&self, batch: &mut Batch) {
        #[cfg(feature = "diagnostics")]
        use crate::copystat::{C, add};
        let _zone = larp_tracy::zone!("steps of a list");
        #[cfg(feature = "diagnostics")]
        crate::texlevels::submitted(std::ptr::from_ref(self) as usize, started());
        {
            let mut deferred = self.deferred();
            // Fills held for a close that did not come; with the check,
            // those done at the close against their sources now.
            deferred.at_close.run(false);
            #[cfg(feature = "diagnostics")]
            deferred.at_close.check();
            // Diagnostics: the constants read in the heap view, as a fill
            // done now would copy them.
            #[cfg(feature = "diagnostics")]
            deferred.heap_constants.take();
            // Diagnostics, with the fed heap's check: what the list reads in
            // the fed heap against what went up, before this submission's
            // copies are sent.
            #[cfg(feature = "diagnostics")]
            deferred.fed_reads.check();
        }
        // Diagnostics: the pass recorder's executions on the list get their
        // submission (`crate::passrec`).
        #[cfg(feature = "diagnostics")]
        crate::passrec::submitted(self);
        self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).clear();
        for step in &self.deferred_expanded().copies {
            // The profiler's zone of the step, by kind (fine zones).
            let _zone = if larp_tracy::fine() {
                use larp_tracy::location as at;
                larp_tracy::Zone::at(match step {
                    Step::Copy(..) => at!("step: title buffer copy"),
                    Step::Fill(..) => at!("step: fill of upload memory"),
                    Step::Refresh(..) => at!("step: refresh"),
                    Step::Exact(..) => at!("step: exact refresh"),
                    Step::Run(_) => at!("step: work that may write title memory"),
                    Step::Host(_) | Step::HostRead(..) => at!("step: host work"),
                    Step::GpuWrite(..) => at!("step: shader writes declared"),
                    Step::RefreshMany(_) => at!("step: bulk refresh"),
                })
            } else {
                larp_tracy::Zone::off()
            };
            // Timed only where it is counted (the CPU's copies, fills and
            // steps of ours): most steps are refreshes and shader-write
            // declarations, 14,000 a frame, and a clock read each was part
            // of a run's 2.3% of the submitting thread in the clock.
            let started = matches!(step, Step::Copy(..) | Step::Fill(..) | Step::Run(_) | Step::Host(_) | Step::HostRead(..))
                .then(std::time::Instant::now);
            let since = || started.map_or(0, |s| s.elapsed().as_micros() as u64);
            let copied = match step {
                &Step::Copy(dst, src, len, made) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Copies, 1);
                        add(C::CopyBytes, len as u64);
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = made;
                    // On the card, behind the flights ([`copy_late`]).
                    if let Some((source, dest, extra)) = PLANNED.with(|p| match p.borrow().get(&(step as *const Step as usize)) {
                        Some(Planned::Copy(a, b, _, _, extra)) => Some((a.clone(), b.clone(), extra.clone())),
                        _ => None,
                    }) {
                        self.copy_on_card(&source, &dest, dst, src, len, batch);
                        CARD_ORDER[0].fetch_add(1, Ordering::Relaxed);
                        CARD_ORDER[1].fetch_add(len as u64, Ordering::Relaxed);
                        // Other copies over the destination's bytes that the
                        // submission refreshes after the copy: the same.
                        for (other, a, b) in &extra {
                            self.copy_on_card(&source, other, *a, src + (a - dst), b - a, batch);
                            CARD_ORDER[8].fetch_add(1, Ordering::Relaxed);
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::safecopy::count_step(made, crate::safecopy::how::CARD, len);
                        continue;
                    }
                    batch.title_written();
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    let read = crate::safecopy::step();
                    copy_mapped(dst as *mut u8, src as *const u8, len, true);
                    #[cfg(feature = "diagnostics")]
                    crate::safecopy::count_step(made, read.how(), len);
                    drop(read);
                    // With the submission's one asking: the journal learns it.
                    crate::watch::wrote(dst, len);
                    len
                }
                &Step::Fill(dst, src, len, made) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Copies, 1);
                        add(C::CopyBytes, len as u64);
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = made;
                    // On the card, in the list's prelude ([`fill_late`]).
                    if let Some((shadow, chunk, at, from)) = PLANNED.with(|p| match p.borrow().get(&(step as *const Step as usize)) {
                        Some(Planned::Fill(shadow, chunk, at, from, ..)) => Some((shadow.clone(), chunk.clone(), *at, *from)),
                        _ => None,
                    }) {
                        // The title's bytes there first (the refresh leaves
                        // what the shaders are writing alone); they go up
                        // ahead of the lists.
                        batch.add(&shadow, src, len, Ask::sized(Who::Fill, len as u64));
                        self.card_fills.lock().unwrap_or_else(|e| e.into_inner()).push((chunk, at, shadow, from, len as u64));
                        FILL_LATE[0].fetch_add(1, Ordering::Relaxed);
                        FILL_LATE[4].fetch_add(len as u64, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        crate::safecopy::count_step(made, crate::safecopy::how::CARD, len);
                        continue;
                    }
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    // Its source in place where views the runtime mapped
                    // show it (`crate::safecopy::read`).
                    let read = crate::safecopy::step();
                    copy_mapped(dst as *mut u8, src as *const u8, len, false);
                    #[cfg(feature = "diagnostics")]
                    crate::safecopy::count_step(made, read.how(), len);
                    drop(read);
                    len
                }
                Step::Refresh(shadow, address, len, ask) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Refreshes, 1);
                        add(C::RefreshBytes, *len as u64);
                    }
                    // What other copies' shaders write there, from them on
                    // the card behind the flights ([`refresh_late`]): those
                    // bytes closed to this copy's refreshes first (the
                    // refresh leaves them as they are), until this flight
                    // lands.
                    PLANNED.with(|p| {
                        if let Some(Planned::Refresh(pieces)) = p.borrow().get(&(step as *const Step as usize)) {
                            for (source, a, b) in pieces {
                                if let (Some(from), Some(to)) = (source.offset_in(*a as u64), shadow.offset_in(*a as u64)) {
                                    {
                                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
                                        shadow.closing(*a, b - a);
                                    }
                                    self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).push((
                                        shadow.clone(),
                                        *a,
                                        b - a,
                                        source.clone(),
                                    ));
                                    CARD_COPIES.with(|c| {
                                        c.borrow_mut().push(CardCopy {
                                            src: source.clone(),
                                            from,
                                            dst: shadow.clone(),
                                            to,
                                            len: (b - a) as u64,
                                        })
                                    });
                                    CARD_ORDER[4].fetch_add((b - a) as u64, Ordering::Relaxed);
                                }
                            }
                            CARD_ORDER[3].fetch_add(1, Ordering::Relaxed);
                            if !shadow.carded() {
                                CARD_ORDER[9].fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                    batch.add(shadow, *address, *len, *ask);
                    continue;
                }
                Step::Exact(shadow, address, len, ask) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Refreshes, 1);
                        add(C::RefreshBytes, *len as u64);
                    }
                    batch.add_exact(shadow, *address, *len, *ask);
                    continue;
                }
                Step::Run(work) | Step::Host(work) | Step::HostRead(_, _, work) => {
                    if matches!(step, Step::Run(_)) {
                        batch.title_written();
                    }
                    let phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    work();
                    drop(phase);
                    // It wrote title memory, where is not known here: the
                    // submission's one asking ends, later refreshes ask anew.
                    if matches!(step, Step::Run(_)) {
                        crate::watch::ask_once_end();
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Runs, 1);
                        add(C::RunUs, since());
                    }
                    continue;
                }
                Step::GpuWrite(shadow, address, len) => {
                    // The shaders start from the title's data: this copy's
                    // pending refresh first. The other copies' wait for
                    // the next flush of all (flushing all of them at every
                    // range a dispatch writes made thousands of write-watch
                    // askings a frame).
                    if batch.has(shadow) {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RefreshOne);
                        batch.flush_one(shadow);
                    }
                    #[cfg(feature = "diagnostics")]
                    let snapshot = std::time::Instant::now();
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
                    shadow.writing(*address, *len);
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::GpuWrites, 1);
                        add(C::SnapshotUs, snapshot.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                // Expanded above (`deferred_expanded`): none is left here.
                Step::RefreshMany(_) => continue,
            };
            PREPARING[0].fetch_add(since(), Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
    }
}

/// A submission's refreshes of host copies run on several threads, a copy
/// to a thread, when a flush holds four or more.
///
/// A submission brings some sixty copies up to date: for each, the pages
/// the title wrote are asked for and read through the kernel into the
/// copy. One after the other on the submitting thread that was the frame
/// line's "copies", 45-50 ms a frame, and the copies have nothing to do
/// with one another: each refresh writes its own copy and its own notes,
/// and reads title memory. So the copies of a flush are spread over the
/// threads kept for the snapshots (`crate::shadow::wide`). The write-watch
/// journal and the guards are behind their own locks, as they are for the
/// title's threads.
const WIDE_FROM: usize = 4;

/// Since the last frame-rate line: flushes spread
/// over threads, their wall time (us), their jobs (a copy each), the jobs'
/// summed time, the longest job of each flush summed, and the time the
/// submitting thread spent in jobs itself.
static WIDE_REFRESH: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// A submission's refreshes not done yet, merged per buffer copy into the
/// range that covers them: done before a step that writes title memory or
/// gives a range to shaders, and before the lists run.
///
/// Also the textures brought up to date in the submission so far: most
/// lists of a world submission sample the same textures, and a texture in
/// physical-page memory is hashed whole each time it is checked. Checked
/// once, it is checked again only after a step that writes title memory.
#[derive(Default)]
struct Batch {
    refreshes: Vec<Gathered>,
    /// Where each copy (by address) is in `refreshes`: the list that makes
    /// the heap's buffers ready adds some 4,100 copies, and searching them
    /// for every refresh of a submission was tens of millions of
    /// comparisons a frame.
    index: FastMap<usize, usize>,
}

/// What a batch has gathered for one copy.
struct Gathered {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// The span that covers its plain refreshes (`Step::Refresh`; `from >
    /// to`: none).
    from: usize,
    to: usize,
    /// The ranges to bring up to date exactly (`Step::Exact`).
    exact: Vec<(usize, usize)>,
    /// With `LARP_ASK_WHY=1`: the plain refreshes (address, bytes, who
    /// asked) and the exact ones (`crate::askwhy`), in order.
    #[cfg(feature = "diagnostics")]
    members: Vec<(usize, usize, Ask)>,
    #[cfg(feature = "diagnostics")]
    exact_members: Vec<(usize, usize, Ask)>,
}

impl Batch {
    /// The copy's entry, made if it has none.
    fn entry(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> &mut Gathered {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let at = match self.index.get(&key) {
            Some(&at) => at,
            None => {
                self.index.insert(key, self.refreshes.len());
                self.refreshes.push(Gathered {
                    shadow: shadow.clone(),
                    from: usize::MAX,
                    to: 0,
                    exact: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    members: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    exact_members: Vec::new(),
                });
                self.refreshes.len() - 1
            }
        };
        &mut self.refreshes[at]
    }

    fn add(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let end = address + len;
        let r = self.entry(shadow);
        (r.from, r.to) = (r.from.min(address), r.to.max(end));
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            r.members.push((address, len, ask));
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = ask;
    }

    /// A range of `shadow`'s copy to bring up to date exactly
    /// (`Step::Exact`).
    fn add_exact(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let r = self.entry(shadow);
        r.exact.push((address, address + len));
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            r.exact_members.push((address, len, ask));
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = ask;
    }

    /// Whether a refresh of `shadow`'s copy is gathered.
    fn has(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.index.contains_key(&(std::sync::Arc::as_ptr(shadow) as usize))
    }

    /// Before shaders are given a range of `shadow`'s copy: its pending
    /// refresh is done, the others stay pending.
    fn flush_one(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) {
        let Some(at) = self.index.remove(&(std::sync::Arc::as_ptr(shadow) as usize)) else {
            return;
        };
        let gathered = self.refreshes.swap_remove(at);
        // The last entry took its place.
        if let Some(moved) = self.refreshes.get(at) {
            self.index.insert(std::sync::Arc::as_ptr(&moved.shadow) as usize, at);
        }
        Self::update(gathered);
    }

    /// Brings what was gathered for a copy up to date, timed.
    fn update(gathered: Gathered) {
        let Gathered { shadow, from, to, .. } = &gathered;
        // (Plain refreshes there were: `from` is their lowest address.)
        if from <= to {
            // Why it asks (`crate::askwhy`).
            #[cfg(feature = "diagnostics")]
            let why = !gathered.members.is_empty();
            #[cfg(feature = "diagnostics")]
            if why {
                crate::askwhy::begin();
            }
            let started = std::time::Instant::now();
            let copied = shadow.update(*from, to - from);
            let us = started.elapsed().as_micros() as u64;
            #[cfg(feature = "diagnostics")]
            if why {
                crate::askwhy::end(shadow, *from, *to, &gathered.members, crate::askwhy::Unit::Update);
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::range(*from, to - from, us, 0);
            PREPARING[0].fetch_add(us, Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
        if !gathered.exact.is_empty() {
            let started = std::time::Instant::now();
            let (ranges, copied, busy) = shadow.take_exact(&gathered.exact);
            let us = started.elapsed().as_micros() as u64;
            #[cfg(feature = "diagnostics")]
            crate::rootsize::taken_exact(ranges, copied as u64, busy as u64, us);
            #[cfg(not(feature = "diagnostics"))]
            let _ = (ranges, busy);
            #[cfg(feature = "diagnostics")]
            if !gathered.exact_members.is_empty() {
                let low = gathered.exact.iter().map(|r| r.0).min().unwrap_or(0);
                let high = gathered.exact.iter().map(|r| r.1).max().unwrap_or(0);
                crate::askwhy::end(shadow, low, high, &gathered.exact_members, crate::askwhy::Unit::Exact);
            }
            PREPARING[0].fetch_add(us, Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
    }

    /// Before a step that writes title memory: pending refreshes are done
    /// first.
    fn title_written(&mut self) {
        self.flush();
    }

    fn flush(&mut self) {
        let _zone = larp_tracy::zone!("flush: refreshes");
        self.index.clear();
        let _phase = crate::vmcalls::enter(if self.refreshes.len() >= WIDE_FROM {
            crate::vmcalls::Phase::RefreshWide
        } else {
            crate::vmcalls::Phase::RefreshSmall
        });
        // One write-watch asking for the copies that lie close together,
        // not one per copy (none where the submission's one asking stands:
        // `ask_ahead` and `ask_ahead_done` would do nothing; upstream
        // 7d96eac).
        let ahead = self.refreshes.len() > 1 && !crate::watch::kept();
        if ahead {
            let started = std::time::Instant::now();
            let ranges: Vec<(usize, usize)> = self
                .refreshes
                .iter()
                .filter(|r| r.from <= r.to && !r.shadow.unwatched())
                .map(|r| (r.from, r.to))
                .collect();
            crate::watch::ask_ahead(&ranges);
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if self.refreshes.len() >= WIDE_FROM {
            // Each copy on its own, several at a time: a copy's refresh
            // writes that copy and reads title memory, nothing of another's.
            // The time counted is the time it took, not the threads' sum.
            let started = std::time::Instant::now();
            let before = PREPARING[0].load(Ordering::Relaxed);
            // Diagnostics ([`WIDE_REFRESH`]): each job's time, the longest,
            // and the submitting thread's own share.
            let me = std::thread::current().id();
            let times = std::sync::Arc::new([const { std::sync::atomic::AtomicU64::new(0) }; 3]);
            let n = self.refreshes.len() as u64;
            let jobs: Vec<Box<dyn FnOnce() + Send>> = self
                .refreshes
                .drain(..)
                .map(|gathered| {
                    let times = times.clone();
                    Box::new(move || {
                        let at = std::time::Instant::now();
                        Self::update(gathered);
                        let us = at.elapsed().as_micros() as u64;
                        times[0].fetch_add(us, Ordering::Relaxed);
                        times[1].fetch_max(us, Ordering::Relaxed);
                        if std::thread::current().id() == me {
                            times[2].fetch_add(us, Ordering::Relaxed);
                        }
                    }) as Box<dyn FnOnce() + Send>
                })
                .collect();
            crate::shadow::wide_run(jobs);
            let wall = started.elapsed().as_micros() as u64;
            for (i, v) in [1, wall, n, times[0].load(Ordering::Relaxed), times[1].load(Ordering::Relaxed), times[2].load(Ordering::Relaxed)]
                .into_iter()
                .enumerate()
            {
                WIDE_REFRESH[i].fetch_add(v, Ordering::Relaxed);
            }
            let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
            PREPARING[0].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
        } else {
            for gathered in self.refreshes.drain(..) {
                Self::update(gathered);
            }
        }
        if ahead {
            crate::watch::ask_ahead_done();
        }
    }
}

/// Copies title memory at submission. The ranges were checked against their
/// resources when recorded, but the title may since have unmapped pages of
/// them (tiled memory, page mappings), which read as zeros here; a title
/// destination (`title_dst`) that is not all mapped is left alone.
///
/// The source is read through the kernel (`ReadProcessMemory`), which
/// reports an unmapped page instead of faulting. Asking `VirtualQuery` first
/// cost about 2 ms per copy in the title's big pools (it walks the page
/// tables to the region's end), which made copies run at 100-200 MB/s.
#[track_caller]
pub(crate) fn copy_mapped(dst: *mut u8, src: *const u8, len: usize, title_dst: bool) {
    let _zone = larp_tracy::zone_fine!("copy of title memory");
    // A title copy to or from a piece's address (`crate::pieces`) is made
    // on the card (`crate::list` `copy_owned`); here it is refused.
    if title_dst && (crate::pieces::holds(dst as u64, len as u64) || crate::pieces::holds(src as u64, len as u64)) {
        crate::pieces::refused(crate::pieces::Refused::TitleCopy, dst as u64, len as u64);
        return;
    }
    // Into a live piece's system copy: the piece does not see it (counted).
    #[cfg(feature = "diagnostics")]
    if title_dst {
        crate::pieces::ours(dst as usize, len, crate::pieces::Ours::TitleCopy);
    }
    // A source in a buffer the GPU owns (`crate::wcheap`): its bytes there
    // are not the GPU's; counted by reader.
    if crate::regions::touches_taken(src as usize, len) {
        crate::regions::stale_read(src as usize, len, std::panic::Location::caller());
    }
    if len == 0 {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(src as usize, len);
    #[cfg(feature = "diagnostics")]
    if title_dst {
        crate::regions::into(dst as usize, len);
    }
    // A title destination that is not all mapped is left alone. Asking
    // Windows first (`VirtualQuery`) walks the page tables to the end of
    // the destination's region: in the title's big blocks that is
    // milliseconds a copy, and it was a seventh of the submitting thread's
    // time in gameplay (one run: 71 of 500 looks). The kernel's copy below
    // says the same when it fails, so the question is only asked then.
    // The kernel writes the destination: it must not be guarded. Its
    // consumers are told when this is dropped, at the function's end,
    // whichever way below the bytes went in.
    let _written = title_dst.then(|| {
        // A title copy carried out in title memory: buffer objects of
        // `crate::bufobj`'s class there leave it.
        crate::bufobj::layer_writes(dst as usize, len);
        crate::watch::writing(dst as usize, len)
    });
    #[cfg(feature = "diagnostics")]
    let moved = std::time::Instant::now();
    // Into title memory: through the kernel (its protection is the
    // title's, or ours just given back; `crate::safecopy` reads in place
    // only into memory of ours).
    let whole = read_to(src, dst, len, !title_dst);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::MoveUs, moved.elapsed().as_micros() as u64);
    if whole {
        return;
    }
    // The copy failed: a source page is not there, or the destination is
    // not all mapped. Then the destination stays as it is (the kernel may
    // have written its first pages).
    if title_dst && !crate::texture::committed(dst, len) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::Fallbacks, 1);
    #[cfg(feature = "diagnostics")]
    let sparse = std::time::Instant::now();
    if !title_dst && len >= 64 << 10 {
        read_sparse(src, dst, len);
    } else {
        read_pieces(src, dst, len, !title_dst);
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::SparseUs, sparse.elapsed().as_micros() as u64);
}

/// After a failed bulk read into host memory, skip contiguous holes. Never
/// cache the query across copies: the title may remap the same address.
fn read_sparse(src: *const u8, dst: *mut u8, len: usize) {
    let _zone = larp_tracy::zone!("read around unmapped pages");
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualQuery,
    };
    let mut offset = 0;
    while offset < len {
        let at = src.wrapping_add(offset);
        let to = dst.wrapping_add(offset);
        let remaining = len - offset;
        // SAFETY: the query inspects an address and fills a local structure.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) };
        let n = (info.BaseAddress as usize).saturating_add(info.RegionSize)
            .saturating_sub(at as usize).min(remaining);
        if size != size_of_val(&info) || n == 0 {
            read_pieces(at, to, remaining, true);
            break;
        }
        // Diagnostics: a guard page in a copy's range (a thread's stack
        // beside title memory), said once per region.
        #[cfg(feature = "diagnostics")]
        if info.State == MEM_COMMIT && info.Protect & windows_sys::Win32::System::Memory::PAGE_GUARD != 0 {
            static SAID: Mutex<Vec<usize>> = Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if said.len() < 64 && !said.contains(&(info.AllocationBase as usize)) {
                said.push(info.AllocationBase as usize);
                tracing::debug!(
                    copy = format_args!("{:#x}+{:#x}", src as usize, len),
                    region = format_args!("{:#x}+{:#x}", info.BaseAddress as usize, info.RegionSize),
                    allocation = format_args!("{:#x}", info.AllocationBase as usize),
                    "title memory copies: a copy spans a guard page, read as zeros (said once per region, the first 64)"
                );
            }
        }
        // A guard page (a thread's stack beside title memory)
        // holds nothing of the title's GPU data: zeros, without touching it
        // (reading it takes the guard off, or overflows a stack). Two runs
        // found copies of title memory reaching ten guard pages at
        // the bottom of thread stacks (a window at 0, windows in the low
        // heaps), each read through the kernel.
        let guard = info.Protect & windows_sys::Win32::System::Memory::PAGE_GUARD != 0;
        if info.State != MEM_COMMIT || info.Protect == PAGE_NOACCESS || guard {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
            // SAFETY: this path is only used with a writable host destination.
            unsafe { to.write_bytes(0, n) };
        } else if !read(at, to, n) {
            // A mapping may change between query and read.
            read_pieces(at, to, n, true);
        }
        offset += n;
    }
}

fn read_pieces(src: *const u8, dst: *mut u8, len: usize, in_place: bool) {
    // Something is unmapped: page by page (64 KiB, then 4 KiB in a piece
    // that fails), zeros for what cannot be read.
    for_pieces(src as usize, len, 64 << 10, |at, n| {
        let to = dst.wrapping_add(at - src as usize);
        if !read_to(at as *const u8, to, n, in_place) {
            for_pieces(at, n, 4 << 10, |at, n| {
                let to = dst.wrapping_add(at - src as usize);
                if !read_to(at as *const u8, to, n, in_place) {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
                    // SAFETY: inside the destination, which is mapped.
                    unsafe { to.write_bytes(0, n) };
                }
            });
        }
    });
}

/// The flights in `line`, oldest first.
fn flights_of(line: &Line) -> Vec<&Flight> {
    line.line
        .iter()
        .filter_map(|l| match l {
            Late::Run(flight) => Some(flight),
            _ => None,
        })
        .collect()
}

/// Says `flights` (oldest first, the order they land in; each host queue
/// runs its own in that order): their numbers, then each one's lists in
/// the order they run, each with its
/// pipelines (the title's programs it binds, and of the layer's own passes
/// the host ray-tracing builds and position copies) and, for the
/// first `noted` flights in a diagnostics build, the commands it noted
/// (`LARP_D3D12_DRED`). `what` heads every line; `error` says them as
/// errors, else as warnings.
fn say_flights(flights: &[&Flight], what: &str, noted: usize, error: bool) {
    macro_rules! say {
        ($($t:tt)*) => {
            if error { tracing::error!($($t)*) } else { tracing::warn!($($t)*) }
        };
    }
    let numbers: Vec<u64> = flights.iter().map(|f| f.number).collect();
    say!("{what}: {} flights, oldest first (the order they land in): submissions {numbers:?}", flights.len());
    if crate::removalages::on() {
        let sent: Vec<(u64, u64, u64)> = flights
            .iter()
            .map(|f| {
                let (us, presents) = f.sent_mark.ago();
                (f.number, us, presents)
            })
            .collect();
        say!("{what}: {}", crate::removalages::line(&sent));
    }
    for (i, f) in flights.iter().enumerate() {
        #[cfg(not(feature = "diagnostics"))]
        let _ = (i, noted);
        for (k, &n) in f.order.iter().enumerate() {
            let Some(list) = f.lists.get(n).map(crate::list::Detached::host) else { continue };
            let pipelines = list.pipelines.lock().unwrap_or_else(|e| e.into_inner()).all();
            #[cfg(feature = "diagnostics")]
            let notes = list.notes.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "diagnostics")]
            let count = format!("{} commands noted, ", notes.len());
            #[cfg(not(feature = "diagnostics"))]
            let count = "";
            say!(
                "{what}, submission {} ({} queue, fence {}), list {n} ({} of {} as they run): {count}pipelines {pipelines:?}",
                f.number,
                crate::queues::name(f.queue),
                f.fence,
                k + 1,
                f.order.len()
            );
            #[cfg(feature = "diagnostics")]
            if i < noted {
                for note in notes.iter().take(400) {
                    say!("{what}, submission {}, list {n} command: {}", f.number, note.0.chars().take(6000).collect::<String>());
                }
            }
        }
    }
}

/// Diagnostics: the flights the card has not finished, as the line holds
/// them now, each with its lists' pipelines and host queue, and the first
/// one's noted commands (each host queue runs its flights in order, so the
/// card stands in that one or in the first of the other queue's). Said
/// when a wait for the card does not end ([`wait_card`]).
#[cfg(feature = "diagnostics")]
fn unfinished_flights() {
    let line = line();
    let flights = flights_of(&line);
    if flights.is_empty() {
        tracing::warn!("unfinished: no flight in the line");
        return;
    }
    say_flights(&flights, "unfinished", 1, false);
}

/// Diagnostics: the rest of a wait for the card that already took long, in
/// 1 s slices; a removed host device ends the run here. With vkd3d-proton's
/// fault report or breadcrumbs on (`VKD3D_CONFIG=fault`, `breadcrumbs`) a
/// removed device's fences stay where they were (its `command.c`,
/// `d3d12_device_removed_unblocks_fences`), so the wait would never end.
#[cfg(feature = "diagnostics")]
fn wait_long(event: HANDLE, what: &str) {
    loop {
        // SAFETY: an event of ours.
        if unsafe { WaitForSingleObject(event, 1000) } != windows::Win32::Foundation::WAIT_TIMEOUT {
            return;
        }
        // SAFETY: a plain query.
        if let Some(host) = host()
            && unsafe { host.device.GetDeviceRemovedReason() }.is_err()
        {
            fail(format_args!("host GPU device removed while {what} waited for the card"));
        }
    }
}

/// Waits for `event`, which the card sets at a fence value. With the
/// debugging aids, a wait of more than 10 s is said (once per wait, and
/// again when it ends): a title that stops making frames with no other
/// line then shows whether the card is what it waits for (a shader that
/// does not end, a fence nothing signals) or not; a removed device found
/// after that ends the run ([`wait_long`]).
fn wait_card(event: HANDLE, what: &'static str) {
    let _noted = crate::stall::doing(crate::stall::Doing::CardWait, 0);
    #[cfg(feature = "diagnostics")]
    {
        let started = std::time::Instant::now();
        // SAFETY: an event of ours.
        if unsafe { WaitForSingleObject(event, 10_000) } != windows::Win32::Foundation::WAIT_TIMEOUT {
            return;
        }
        tracing::warn!(what, "card wait: not ended after 10 s");
        unfinished_flights();
        wait_long(event, what);
        tracing::warn!(what, ms = started.elapsed().as_millis() as u64, "card wait: ended after all");
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        if card_wait_bounded() {
            wait_event_bounded(event, what);
        } else {
            // SAFETY: an event of ours.
            unsafe { WaitForSingleObject(event, INFINITE) };
        }
    }
}

/// One slice of a wait on an event of ours, as the system answered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
enum WaitSlice {
    Signaled,
    TimedOut,
    Failed(u32),
}

#[cfg_attr(feature = "diagnostics", allow(dead_code))]
impl WaitSlice {
    fn from_win32(status: windows::Win32::Foundation::WAIT_EVENT) -> Self {
        use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        if status == WAIT_OBJECT_0 {
            Self::Signaled
        } else if status == WAIT_TIMEOUT {
            Self::TimedOut
        } else {
            Self::Failed(status.0)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
enum CardWaitOutcome {
    Signaled,
    DeviceRemoved,
    /// Every slice timed out and the device is still present: the caller says so and waits on.
    LongWait,
    /// The wait itself failed (`WAIT_FAILED`): never to be taken for a signal.
    WaitFailed(u32),
}

/// Polls `wait_slice` up to `max_slices` times, asking `is_device_removed` after each slice that
/// timed out (and after a failed wait), so a removed or hung card ends the run with a line
/// instead of a window that never answers.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
fn wait_card_bounded(
    max_slices: u32,
    mut wait_slice: impl FnMut(u32) -> WaitSlice,
    mut is_device_removed: impl FnMut() -> bool,
) -> CardWaitOutcome {
    for slice in 0..max_slices {
        match wait_slice(slice) {
            WaitSlice::Signaled => return CardWaitOutcome::Signaled,
            WaitSlice::Failed(code) => {
                return if is_device_removed() { CardWaitOutcome::DeviceRemoved } else { CardWaitOutcome::WaitFailed(code) };
            }
            WaitSlice::TimedOut => {
                if is_device_removed() {
                    return CardWaitOutcome::DeviceRemoved;
                }
            }
        }
    }
    CardWaitOutcome::LongWait
}

/// Whether a release build's waits for the card are cut into 1 s slices that ask whether the
/// device was removed (`LARP_CARD_WAIT_BOUNDED=0` waits on `INFINITE` as before). On by
/// default: a wait that ends in time takes the same path, and a card that hung or was removed
/// ends the run with the device's removal line (DRED and the log say why) instead of a frozen
/// window. A wait on a live device is never ended: it says so and goes on.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
fn card_wait_bounded() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_CARD_WAIT_BOUNDED").is_ok_and(|v| v.trim() == "0"))
}

/// Whether the title's watchdog is fed during a long wait for the card
/// ([`wait_event_bounded`]; `LARP_CARD_WAIT_FEED=0`: not fed, as before). On by default: a
/// wait under 5 s never reaches it.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
fn card_wait_feed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_CARD_WAIT_FEED").is_ok_and(|v| v.trim() == "0"))
}

/// How long a wait for the card lasts before the title's watchdog is fed for it
/// ([`wait_event_bounded`]): past the frame times of a card that is merely busy.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
const CARD_WAIT_FEED_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// How long into a wait for the card the title's watchdog is fed at most: a card that has
/// not ended by then is not coming back, and the watchdog's 30 s then end a run whose GPU
/// timeout was raised far (or turned off).
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
const CARD_WAIT_FEED_MOST: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether the title's watchdog is still to be fed `elapsed` into a wait for the card.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
fn card_wait_fed_at(elapsed: std::time::Duration) -> bool {
    (CARD_WAIT_FEED_AFTER..CARD_WAIT_FEED_MOST).contains(&elapsed)
}

/// Waits for `event` in 1 s slices (60 at a time) and ends the run if the host device was
/// removed or the wait failed; a live device is waited on for as long as it takes, with a line
/// at 10 s and every 60 s after. From [`CARD_WAIT_FEED_AFTER`] to [`CARD_WAIT_FEED_MOST`]
/// into it the title's watchdog is fed ([`crate::pipeline::card_wait_feeds`]): its thread
/// stands still behind this wait (`LARP_CARD_WAIT_FEED=0`: not fed, as before; ported from
/// ka1qux/clancy-larp a3179326 and 52d92aae).
///
/// Ported from larpcity/larp #3372 (11d75f2a, ce38c9cf; larping-clanker), GPL-3.0.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
fn wait_event_bounded(event: HANDLE, what: &str) {
    let started = std::time::Instant::now();
    let mut warned = false;
    // `fail` does not return, so a `feed` still held keeps the watchdog fed through the
    // failure report (crash dumps): on purpose, so that report is not cut short.
    let mut feed: Option<crate::pipeline::CardWaitFeed> = None;
    let mut fed_once = false;
    loop {
        let outcome = wait_card_bounded(
            60,
            |slice| {
                // SAFETY: an event of ours.
                let res = WaitSlice::from_win32(unsafe { WaitForSingleObject(event, 1_000) });
                if res == WaitSlice::TimedOut {
                    let elapsed = started.elapsed();
                    if !fed_once && card_wait_fed_at(elapsed) && card_wait_feed() {
                        fed_once = true;
                        feed = crate::pipeline::card_wait_feeds();
                        if feed.is_some() {
                            tracing::warn!(
                                what,
                                most_s = CARD_WAIT_FEED_MOST.as_secs(),
                                "card wait: not ended after 5 s; the title's watchdog is fed while it lasts"
                            );
                        }
                    }
                    // Checked each slice, not only at the end of 60: slices that end a little
                    // early would otherwise leave the watchdog fed until the next 60.
                    if feed.is_some() && elapsed >= CARD_WAIT_FEED_MOST {
                        feed = None;
                        tracing::warn!(what, "card wait: the title's watchdog is no longer fed for it");
                    }
                }
                if res == WaitSlice::TimedOut && slice == 9 && !warned {
                    warned = true;
                    tracing::warn!(what, "card wait: not ended after 10 s");
                }
                res
            },
            // SAFETY: a plain query.
            || host().is_some_and(|h| unsafe { h.device.GetDeviceRemovedReason() }.is_err()),
        );
        match outcome {
            CardWaitOutcome::Signaled => {
                if warned {
                    tracing::warn!(what, ms = started.elapsed().as_millis() as u64, "card wait: ended after all");
                }
                return;
            }
            CardWaitOutcome::DeviceRemoved => {
                fail(format_args!("host GPU device removed while {what} waited for the card"));
            }
            CardWaitOutcome::WaitFailed(code) => {
                fail(format_args!("WaitForSingleObject failed (status {code:#x}) while {what} waited for the card"));
            }
            CardWaitOutcome::LongWait => {
                tracing::warn!(
                    what,
                    secs = started.elapsed().as_secs(),
                    "card wait: still not ended; the device is still present, waiting on"
                );
            }
        }
    }
}

#[cfg(test)]
mod card_wait_tests {
    use super::{CardWaitOutcome, WaitSlice, wait_card_bounded};

    #[test]
    fn the_watchdog_is_fed_from_5_s_to_60_s_into_a_card_wait() {
        use std::time::Duration;
        assert!(!super::card_wait_fed_at(Duration::from_millis(4_999)));
        assert!(super::card_wait_fed_at(Duration::from_secs(5)));
        assert!(super::card_wait_fed_at(Duration::from_secs(33)));
        assert!(!super::card_wait_fed_at(Duration::from_secs(60)));
    }

    #[test]
    fn signals_without_checking_device_removal() {
        let mut checks = 0;
        let out = wait_card_bounded(60, |_| WaitSlice::Signaled, || {
            checks += 1;
            false
        });
        assert_eq!(out, CardWaitOutcome::Signaled);
        assert_eq!(checks, 0);
    }

    #[test]
    fn stops_promptly_when_the_device_is_removed() {
        let slices = std::cell::Cell::new(0u32);
        let out = wait_card_bounded(
            60,
            |_| {
                slices.set(slices.get() + 1);
                WaitSlice::TimedOut
            },
            || slices.get() >= 3,
        );
        assert_eq!(out, CardWaitOutcome::DeviceRemoved);
        assert_eq!(slices.get(), 3);
    }

    #[test]
    fn a_long_wait_on_a_live_device_is_not_ended() {
        let mut slices = 0;
        let out = wait_card_bounded(5, |_| {
            slices += 1;
            WaitSlice::TimedOut
        }, || false);
        assert_eq!(out, CardWaitOutcome::LongWait);
        assert_eq!(slices, 5);
    }

    #[test]
    fn a_failed_wait_is_never_a_signal() {
        use windows::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
        assert_eq!(WaitSlice::from_win32(WAIT_OBJECT_0), WaitSlice::Signaled);
        assert_eq!(WaitSlice::from_win32(WAIT_TIMEOUT), WaitSlice::TimedOut);
        assert_eq!(WaitSlice::from_win32(WAIT_FAILED), WaitSlice::Failed(WAIT_FAILED.0));
        let out = wait_card_bounded(60, |_| WaitSlice::from_win32(WAIT_FAILED), || false);
        assert_eq!(out, CardWaitOutcome::WaitFailed(WAIT_FAILED.0));
        let out = wait_card_bounded(60, |_| WaitSlice::from_win32(WAIT_FAILED), || true);
        assert_eq!(out, CardWaitOutcome::DeviceRemoved);
    }
}

/// Reads title memory at `src` into `dst`; false if a page of it is not
/// readable.
#[track_caller]
pub(crate) fn read_into(src: *const u8, dst: &mut [u8]) -> bool {
    // In a buffer the GPU owns (`crate::wcheap`): counted by reader.
    if crate::regions::touches_taken(src as usize, dst.len()) {
        crate::regions::stale_read(src as usize, dst.len(), std::panic::Location::caller());
    }
    read_title(src, dst)
}

/// [`read_into`] with no count of reads inside buffers the GPU owns: for
/// the one reader that is meant to read them, the upload of a taken
/// buffer's bytes to its copy on the card (`crate::shadow`).
pub(crate) fn read_title(src: *const u8, dst: &mut [u8]) -> bool {
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(src as usize, dst.len());
    read(src, dst.as_mut_ptr(), dst.len())
}

/// Copies `len` bytes from `src` to `dst` unless a source page is not
/// readable.
fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    read_to(src, dst, len, true)
}

/// [`read`]; in place ([`crate::safecopy`]) only with `in_place` (the
/// destination is memory of ours) and where the source is known readable.
fn read_to(src: *const u8, dst: *mut u8, len: usize, in_place: bool) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // In place, with no call into the system (`crate::safecopy`), where
    // the source is known readable; else the kernel, as before.
    if in_place && crate::safecopy::read(src, dst, len) {
        return true;
    }
    if !in_place {
        crate::safecopy::not_in_place(0, len);
        crate::safecopy::step_read(crate::safecopy::how::TITLE_DST);
    }
    let mut done = 0;
    // SAFETY: the destination is mapped writable memory of `len` bytes; the
    // kernel checks the source.
    // (timed with `crate::vmcalls` in diagnostics builds)
    crate::vmcalls::timed(
        || unsafe { ReadProcessMemory(GetCurrentProcess(), src.cast(), dst.cast(), len, &mut done) },
        |_| crate::vmcalls::Vm::Read,
    ) != 0
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// The kernel's write into a process's memory, `(process, address,
    /// bytes, length, written out)`: an NTSTATUS, negative when a page of
    /// the range is not there or not writable. It changes no protection.
    fn NtWriteVirtualMemory(
        process: *mut std::ffi::c_void,
        base: *mut std::ffi::c_void,
        buffer: *const std::ffi::c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
}

/// Whether we run under Wine (ntdll exports `wine_get_version`).
pub(crate) fn on_wine() -> bool {
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    })
}

/// Copies host memory into title memory after a submission (what shaders
/// wrote), leaving pages that are not mapped alone. Whether every byte was
/// written: if not, a 4 KiB piece or more was not (others may have been;
/// larp #5122).
pub(crate) fn write_mapped(dst: *mut u8, src: *const u8, len: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // Under Wine, writes into our own process (`NtWriteVirtualMemory`,
    // `WriteProcessMemory`) are wineserver requests, thousands a second
    // in gameplay behind one busy server thread; a read of our own process
    // is copied in place, and checks that its destination is writable
    // first. So there the write is a read from the host copy into the
    // title page.
    let wine = on_wine();
    let write = |at: usize, n: usize| {
        let from = src.wrapping_add(at - dst as usize);
        let mut done = 0;
        if wine {
            // SAFETY: the source is our mapped host copy; Wine checks the
            // destination before it copies.
            return unsafe {
                ReadProcessMemory(GetCurrentProcess(), from.cast(), at as _, n, &mut done) != 0
            };
        }
        // Elsewhere with the kernel's own call (`NtWriteVirtualMemory`) and
        // not `WriteProcessMemory`, which first asks what the pages are (as
        // `VirtualQuery` does: about 2 ms a call in the title's big pools,
        // see [`copy_mapped`]): putting back what shaders wrote cost
        // 1.2-1.9 s a frame for 430-800 pieces, 2 ms each whatever their
        // size.
        // SAFETY: the source is our mapped host copy; the kernel checks the
        // destination and writes nothing it cannot (the caller opened its
        // guards: `crate::watch::writing`).
        unsafe { NtWriteVirtualMemory(GetCurrentProcess(), at as _, from.cast(), n, &mut done) >= 0 }
    };
    // (timed with `crate::vmcalls` in diagnostics builds)
    let write = |at: usize, n: usize| crate::vmcalls::timed(|| write(at, n), |_| crate::vmcalls::Vm::Write);
    if len == 0 || write(dst as usize, len) {
        return true;
    }
    let mut all = true;
    for_pieces(dst as usize, len, 64 << 10, |at, n| {
        if !write(at, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                if !write(at, n) {
                    all = false;
                    crate::shadow::race(7, || format!("our write into title memory at {at:#x}+{n:#x} failed"));
                }
            });
        }
    });
    all
}

/// Calls `f` with the pieces of `[start, start + len)` cut at multiples of
/// `step`.
fn for_pieces(start: usize, len: usize, step: usize, mut f: impl FnMut(usize, usize)) {
    let end = start + len;
    let mut at = start;
    while at < end {
        let next = ((at / step + 1) * step).min(end);
        f(at, next - at);
        at = next;
    }
}

impl Host {
    /// A buffer of `size` bytes the card writes and we read (a read back),
    /// in the state copies into it need, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn read_back_buffer(&self, pool: Pool, size: u64) -> Option<ID3D12Resource> {
        // A piece of a heap of ours (`crate::heaps`): a copy fills what is
        // read from it.
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::ReadBack,
            pool,
            size,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            note_buffer("read-back", &buffer, size);
            return Some(buffer);
        }
        // No committed one where the placed one found the device removed.
        if lost() {
            return None;
        }
        crate::made::at("read-back buffer", size);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a read-back buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer.inspect(|b| {
                crate::hostmem::committed(pool, &heap, b);
                crate::residency::set_resource(&self.device, b, crate::residency::Priority::Low);
                note_buffer("read-back", b, size);
            }),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no read-back buffer");
                None
            }
        }
    }

    /// A buffer in the upload heap, mapped for writing, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn upload_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        // A removed device is not asked again: each caller that tries again
        // comes back here.
        if lost() {
            return None;
        }
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        // A piece of a heap of ours (`crate::heaps`): the CPU fills what it
        // sends, so what the piece held before does not matter.
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::Upload,
            pool,
            size,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            let mut data = std::ptr::null_mut();
            // SAFETY: a live upload buffer, mapped whole.
            if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_ok() {
                note_buffer("upload", &buffer, size);
                return Some((buffer, data.cast()));
            }
        }
        // No committed one where the placed one found the device removed.
        if lost() {
            return None;
        }
        crate::made::at("upload buffer", size);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of an upload buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    crate::residency::set_resource(&self.device, b, crate::residency::Priority::Low);
                    note_buffer("upload", b, size);
                })?,
                data.cast(),
            )),
            Err(e) if creation_lost(&e, "an upload buffer's creation") => None,
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no upload buffer");
                None
            }
        }
    }
}

/// The swap chain formats a presented texture can be copied into: its own
/// family's.
pub(crate) fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

/// The swap chain's buffers: `LARP_SWAP_BUFFERS` (2 to 4, default 3; 2 with
/// DLSS frame generation). With
/// two and presents that do not wait for the refresh, the present's copy
/// into the next back buffer waits on the card until the screen gives the
/// buffer back (the new game's opening cutscene: 0.66 ms a frame of the
/// queue holding a list "after the present's copy"). Three: 21.87 -> 21.55
/// ms there (two runs each, alternated), the picture the same.
fn buffers() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        // With DLSS frame generation (Streamline's proxy swap chain): two,
        // as vodka 0.5.2 (NVIDIA's flip metering on RTX 50; user 12-13, the
        // player "jumps" while the camera circles him). Shown images measured
        // with LARP_FLIP_STATS: three buffers, two in one refresh then 5-6
        // refreshes with none; two, a new image every third refresh.
        let default = if crate::streamline::active() { 2 } else { 3u32 };
        let n = std::env::var("LARP_SWAP_BUFFERS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default).clamp(2, 4);
        tracing::info!(buffers = n, "swap chain: buffers (LARP_SWAP_BUFFERS)");
        n
    })
}

/// Whether the swap chain was made to present without waiting for the
/// screen's refresh and with tearing allowed (the system says it can:
/// `DXGI_FEATURE_PRESENT_ALLOW_TEARING`). A present that names it goes to the
/// screen when it is made, which a screen of variable refresh follows
/// (G-SYNC, FreeSync); one that does not is held to the fixed refresh, in a
/// window as on the whole screen. Set where the swap chain is made.
static TEARING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The swap chain's flags, at its making and at every resize (which must
/// name them again).
fn swap_chain_flags() -> DXGI_SWAP_CHAIN_FLAG {
    if TEARING.load(Ordering::Relaxed) { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) }
}

/// Whether the swap chain's presents may tear (a screen of variable refresh follows them); else
/// they are held to the fixed refresh ([`TEARING`]).
pub(crate) fn tearing_allowed() -> bool {
    TEARING.load(Ordering::Relaxed)
}

/// The flags of a present at interval 0 ([`TEARING`]).
pub(crate) fn present_flags() -> DXGI_PRESENT {
    if TEARING.load(Ordering::Relaxed) { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }
}

struct Presenter {
    swap_chain: IDXGISwapChain3,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    copy: HostList,
    /// With presents sent ahead ([`late`]): a list for each
    /// present in the air, and the submission it last flew as (it is used
    /// again once that one has finished).
    ahead: Vec<(HostList, u64)>,
    hwnd: HWND,
    meter: Meter,
}

/// The profiler's plots (`larp_tracy`), at each present: the frame's
/// time and its share of counters, some of which the lines below take
/// every second (`Second`) or every five (`Lines`, diagnostics builds).
/// Each is read at every present and the difference plotted; a counter
/// taken by a line counts from 0 again.
struct Plots {
    at: Option<std::time::Instant>,
    last: [u64; PLOTTED],
}

/// [`Plots::read`]'s figures, and those of them the one-second lines take.
const PLOTTED: usize = 17;
const TAKEN_EACH_SECOND: [usize; 7] = [2, 4, 5, 6, 7, 8, 9];
#[cfg(feature = "diagnostics")]
const TAKEN_BY_LINES: [usize; 7] = [10, 11, 12, 13, 14, 15, 16];

impl Plots {
    fn new() -> Plots {
        Plots { at: None, last: Plots::read() }
    }

    fn read() -> [u64; PLOTTED] {
        let mut v = [0; PLOTTED];
        if !larp_tracy::ON {
            return v;
        }
        v[0] = crate::draw::drawn();
        v[1] = crate::draw::dispatched();
        v[2] = crate::draw::dropped_now();
        v[3] = STARTED.load(Ordering::Relaxed);
        v[4] = SUBMISSION_US[0].load(Ordering::Relaxed);
        v[5] = SUBMISSION_US[1].load(Ordering::Relaxed);
        for i in 0..2 {
            v[6 + i] = PREPARING[i].load(Ordering::Relaxed);
        }
        v[8] = COPY_BACK[0].load(Ordering::Relaxed);
        v[9] = COPY_BACK[1].load(Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, count};
            for (i, c) in [C::Copies, C::CopyBytes, C::Refreshes, C::RefreshBytes, C::RecordCalls, C::RecordNs, C::WatchUs]
                .into_iter()
                .enumerate()
            {
                v[10 + i] = count(c);
            }
        }
        v
    }

    /// A frame was presented: its plots.
    fn frame(&mut self) {
        if !larp_tracy::ON {
            return;
        }
        let now = Plots::read();
        let d: [f64; PLOTTED] = std::array::from_fn(|i| now[i].saturating_sub(self.last[i]) as f64);
        self.last = now;
        let at = std::time::Instant::now();
        if let Some(before) = self.at.replace(at) {
            larp_tracy::plot!("frame ms", (at - before).as_secs_f64() * 1e3);
        }
        larp_tracy::plot!("draws", d[0]);
        larp_tracy::plot!("dispatches", d[1]);
        larp_tracy::plot!("draws dropped", d[2]);
        larp_tracy::plot!("pipelines being made", crate::pipeline::making() as f64);
        larp_tracy::plot!("submissions", d[3]);
        larp_tracy::plot!("submissions: preparing ms", d[4] / 1e3);
        larp_tracy::plot!("submissions: waiting for the card ms", d[5] / 1e3);
        larp_tracy::plot!("copies ms", d[6] / 1e3);
        larp_tracy::plot!("copies MB", d[7] / 1e6);
        larp_tracy::plot!("copying back ms", d[8] / 1e3);
        larp_tracy::plot!("copying back MB", d[9] / 1e6);
        #[cfg(feature = "diagnostics")]
        {
            larp_tracy::plot!("title copies", d[10]);
            larp_tracy::plot!("title copies MB", d[11] / 1e6);
            larp_tracy::plot!("refreshes", d[12]);
            larp_tracy::plot!("refreshes MB", d[13] / 1e6);
            larp_tracy::plot!("list calls", d[14]);
            larp_tracy::plot!("list calls ms", d[15] / 1e6);
            larp_tracy::plot!("write-watch askings ms", d[16] / 1e3);
        }
    }

    /// The counters `which` were taken (set to 0) by a line.
    fn taken(&mut self, which: &[usize]) {
        for &i in which {
            self.last[i] = 0;
        }
    }
}

/// The frame rate, shown in the window's caption every second and logged
/// every few seconds.
struct Meter {
    since: std::time::Instant,
    frames: u32,
    #[cfg(feature = "diagnostics")]
    copy_stats_frames: u64,
    drawn: u64,
    logged: std::time::Instant,
    /// When the frame before was presented, and the times between
    /// presents since the last logged line, in microseconds
    /// ([`Meter::intervals_line`]).
    presented: Option<std::time::Instant>,
    intervals: Vec<u32>,
    /// The median of the times between presents at the last frame-time
    /// line, microseconds (0 before it): what a long frame is measured
    /// against ([`crate::longframe`]).
    median_us: u32,
    /// The performance panel's toggle count at the last frame-time line
    /// (`crate::overlay::perf::shown_since`).
    panel_toggles: u32,
    /// The caption the window had, once read.
    caption: Option<Vec<u16>>,
    plots: Plots,
}

/// Whether the read-back upload snapshot's counters (`LARP_READBACK_SNAPSHOT`,
/// `crate::copyback::readbacks::upload_snapshots`) differ from those of the
/// last call: their line is in the report only then, so a run in which no
/// landing met an upload logs what a run without the snapshot does.
fn readback_counts_moved(now: [u64; 4]) -> bool {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sum = now.iter().fold(0u64, |a, &n| a.wrapping_add(n));
    LAST.swap(sum, std::sync::atomic::Ordering::Relaxed) != sum
}

impl Meter {
    fn new() -> Self {
        let now = std::time::Instant::now();
        // Once: the PC's PCIe link and timer resolution (STUTTER.md log line 5).
        crate::longframe::pc_line_soon();
        Meter {
            since: now,
            frames: 0,
            #[cfg(feature = "diagnostics")]
            copy_stats_frames: 0,
            drawn: crate::draw::drawn(),
            logged: now,
            presented: None,
            intervals: Vec::new(),
            median_us: 0,
            panel_toggles: crate::overlay::perf::NEVER_ASKED,
            caption: None,
            plots: Plots::new(),
        }
    }

    /// The line of the times between the title's presents since the last
    /// such line, each taken where the present call returned: how even
    /// the frames reach the screen, which the frame line's average does
    /// not say. The title moves its world by the time its frame before took,
    /// so what shows as uneven motion is the change from
    /// one time to the next.
    fn intervals_line(&mut self) {
        let mut times = std::mem::take(&mut self.intervals);
        if times.len() >= 2 {
            let mut steps: Vec<u32> = times.windows(2).map(|w| w[0].abs_diff(w[1])).collect();
            // Test build only (cnf-test): the A/B harness's frame-time line, as VIctory's
            // `frame_times`, so its frame-time script reads both emulators the same way.
            {
                let long: Vec<String> =
                    times.iter().filter(|&&t| t > 50_000).map(|&t| format!("{:.0}", f64::from(t) / 1e3)).collect();
                // Each of those frames with where it ended in the line's
                // window, seconds from its first present, so a period
                // shows (STUTTER.md log line 3): a list of its own after
                // the first, which the census tools read as numbers.
                let at = crate::longframe::ends_over(&times, 50_000);
                let over = |us: u32| times.iter().filter(|&&t| t > us).count();
                let mut s = times.clone();
                s.sort_unstable();
                let q = |share: f64| f64::from(s[((s.len() - 1) as f64 * share).round() as usize]) / 1e3;
                self.median_us = s[((s.len() - 1) as f64 * 0.5).round() as usize];
                // Whether the performance panel (F9) showed in the window
                // (STUTTER.md fix 5 and log line 1).
                let (panel, toggles) = crate::overlay::perf::shown_since(self.panel_toggles);
                self.panel_toggles = toggles;
                tracing::info!(
                    "frame times since the last such line: {} frames, median {:.1} ms, 95% under {:.1}, 99% under {:.1}; \
                     {} over 50 ms, {} over 100 ms, the longest {:.0} ms; over 50 ms: [{}]; ended at: [{}]; panel={}; {}",
                    s.len(),
                    q(0.5),
                    q(0.95),
                    q(0.99),
                    over(50_000),
                    over(100_000),
                    q(1.0),
                    long.join(", "),
                    at,
                    if panel { "on" } else { "off" },
                    crate::longframe::window_text()
                );
            }
            times.sort_unstable();
            steps.sort_unstable();
            let at = |sorted: &[u32], share: f64| {
                f64::from(sorted[((sorted.len() - 1) as f64 * share).round() as usize]) / 1e3
            };
            tracing::info!(
                "times between presents over {} frames: shortest {:.1} ms, median {:.1}, 95th percentile {:.1}, 99th \
                 {:.1}, longest {:.1}; change from one to the next: median {:.1} ms, 95th percentile {:.1}, largest {:.1}",
                times.len(),
                at(&times, 0.0),
                at(&times, 0.5),
                at(&times, 0.95),
                at(&times, 0.99),
                at(&times, 1.0),
                at(&steps, 0.5),
                at(&steps, 0.95),
                at(&steps, 1.0),
            );
        }
        times.clear();
        self.intervals = times;
    }

    /// Counts a presented frame.
    fn frame(&mut self, hwnd: HWND) {
        let now = std::time::Instant::now();
        let mut frame_us = 0;
        if let Some(before) = self.presented.replace(now) {
            let us = (now - before).as_micros().min(u128::from(u32::MAX)) as u32;
            self.intervals.push(us);
            crate::bench::presented(us);
            frame_us = us;
        }
        // What the frame just ended was spent in, if it was long (STUTTER.md
        // log line 2); what follows counts in the next.
        crate::longframe::frame(frame_us, self.median_us);
        #[cfg(feature = "diagnostics")]
        tracing::trace!(target: "larp_gpu::frame", token = crate::frame::current(), "present: counted");
        #[cfg(feature = "diagnostics")]
        crate::copystat::presented();
        self.frames += 1;
        crate::linkbytes::frame();
        #[cfg(feature = "diagnostics")]
        {
            self.copy_stats_frames += 1;
        }
        self.plots.frame();
        {
            let _timed = crate::longframe::Timed::new(crate::longframe::Item::Panel);
            crate::overlay::perf::frame();
        }
        {
            let _timed = crate::longframe::Timed::new(crate::longframe::Item::CardZones);
            crate::cardzones::frame();
        }
        let elapsed = self.since.elapsed();
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let _timed = crate::longframe::Timed::new(crate::longframe::Item::MeterLines);
        let _report = larp_core::logging::frame_report();
        let drawn = crate::draw::drawn();
        let frames = f64::from(self.frames);
        let fps = frames / elapsed.as_secs_f64();
        let ms = elapsed.as_secs_f64() * 1000.0 / frames;
        let draws = (drawn - self.drawn) as f64 / frames;
        (self.since, self.frames, self.drawn) = (std::time::Instant::now(), 0, drawn);
        // Of a frame, ms preparing submissions and ms waiting for the GPU.
        let [cpu, gpu] = [0, 1].map(|i| {
            SUBMISSION_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames
        });
        let [copy_ms, copy_mb] = [0, 1].map(|i| {
            let scale = if i % 2 == 0 { 1e3 } else { 1e6 };
            PREPARING[i].swap(0, Ordering::Relaxed) as f64 / scale / frames
        });
        let [back_ms, back_mb] = [0, 1].map(|i| {
            COPY_BACK[i].swap(0, Ordering::Relaxed) as f64 / [1e3, 1e6][i] / frames
        });
        let dropped = crate::draw::take_dropped() as f64 / frames;
        self.plots.taken(&TAKEN_EACH_SECOND);
        let indirect = crate::list::take_indirect() as f64 / frames;
        let mesh_largest = MESH_GROUPS[0].swap(0, Ordering::Relaxed);
        let mesh_groups = MESH_GROUPS[1].swap(0, Ordering::Relaxed) as f64 / frames;
        let [spent, full] = [0, 1].map(|i| BUDGET_SPENT[i].swap(0, Ordering::Relaxed));
        {
            let [calls, lists] = [0, 1].map(|i| COALESCED_SENDS[i].swap(0, Ordering::Relaxed) as f64 / frames);
            tracing::debug!(
                "helper lists for the graphics queue sent together per frame (LARP_COALESCE_SENDS): {lists:.1} lists in {calls:.1} calls, {:.1} calls saved",
                lists - calls,
            );
        }
        tracing::debug!(
            "indirect mesh dispatches: the largest group count asked for {mesh_largest} (run: at most 65535), {mesh_groups:.0} groups asked per frame \
             by records clamped for their own draw (alone or replayed); the most of a list's indirect budget one run spent {:.2}%, \
             {full} runs spent all of it (their later records ran empty)",
            spent as f64 * 100.0 / f64::from(1u32 << 27),
        );
        {
            let n = CLAMP_NOTES.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
            tracing::debug!(
                "indirect records the clamp bounded per frame: for their own execution {:.1}, the counts of {:.2} of them \
                 changed (bounds or budget)",
                n[1],
                n[0],
            );
        }
        {
            let m = |i: usize| crate::shadow::MAPPED[i].load(Ordering::Relaxed);
            let c = |i: usize| SCRATCH_ON_CARD[i].load(Ordering::Relaxed);
            tracing::debug!(
                "buffers in the card's memory that the CPU maps (GPU upload heaps), since the start: windows outside buffers \
                 {} MB alive ({} made, {} left in the PC's memory for room), {} declarations of \
                 shader writes to them (the CPU reads those over the bus); list scratch {} chunks {} MB",
                m(0) >> 20,
                m(1),
                m(2),
                m(3),
                c(0),
                c(1) >> 20
            );
            let r = crate::shadow::MAPPED_READ.each_ref().map(|r| r.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames);
            tracing::debug!(
                "  read by the CPU from copies mapped in the card's memory (write-combined, over the bus; each megabyte \
                 costs some tens of milliseconds), MB per frame: snapshots of declared ranges {:.3}, the compare after \
                 the card {:.3}, the landing's merges {:.3}, diagnostics {:.3}",
                r[0],
                r[1],
                r[3],
                r[4],
            );
        }
        {
            let r = crate::shadow::RACE.each_ref().map(|r| r.swap(0, Ordering::Relaxed));
            tracing::debug!(
                "  shader-written bytes at risk since the last line (each kind warned the first 8 times): declared ranges \
                 released while a flight in the air still declared them {} (diagnostics builds), released twice by one \
                 landing {}, snapshots given back with parts not yet taken {}, compares or merges that \
                 found no snapshot {}, merges left with title memory not there {}; snapshot parts taken {}; \
                 4 KiB pieces of our writes into title memory that failed {}",
                r[0],
                r[1],
                r[2],
                r[4],
                r[5],
                r[6],
                r[7],
            );
        }
        late_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::queues::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::safecopy::steps_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::fillclose::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::constcheck::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::passrec::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::descriptor::stage::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::list::dispatch_x_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::skinstat::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::nullviews::line(frames);
        crate::overlay::perf::second(card_clock_line(frames, ms), copy_mb);
        crate::hostmem::second();
        crate::heaps::second();
        // (`LARP_COPY_SLABS=1`: the standing pieces' thread started, and its
        // first heaps made, before the first small copy asks for one.)
        crate::copyslab::warm();
        crate::texwatch::second();
        crate::heapfeed::line(frames);
        crate::barriers::same_line(frames);
        crate::samestate::line(frames);
        crate::diet::line(frames);
        crate::keptfast::line(frames);
        crate::draindiet::line(frames);
        crate::submitzones::line(frames);
        crate::submitzones::record_line(frames);
        crate::bindsame::line(frames);
        copy_line(frames);
        presents_ahead_line();
        crate::shadow::back_line(frames);
        {
            let [passes, pieces, compares] = [0, 1, 2].map(|i| CARD_PASSES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if passes + compares > 0.0 {
                tracing::debug!(
                    "our passes over copies in the card's memory per frame: {passes:.0} hash passes over {pieces:.0} pieces after \
                     ranges were sent up, {compares:.0} compare passes"
                );
            }
        }
        {
            #[cfg(feature = "diagnostics")]
            crate::texture::unfed_line(frames);
            let [changes, waiting, under_way] = [0, 1, 2].map(|i| {
                crate::watch::REMAPS[i].swap(0, Ordering::Relaxed) as f64 / [1.0, 1e3, 1e3][i] / frames
            });
            if changes > 0.0 {
                let [maps, mapped, unmaps, unmapped, cuts, again, faults, late, section, place, singly, joined] =
                    crate::watch::VIEW_CALLS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::debug!(
                    "changes of title memory's mapping per frame: {changes:.0}, {waiting:.1} ms of them waiting for reads in place, \
                     {under_way:.1} ms under way (each holds the bytes it changes); views mapped {maps:.1} showing {mapped:.1} \
                     pages, taken away {unmaps:.1} showing {unmapped:.1} pages, of them {cuts:.1} for a part only ({again:.1} \
                     pages mapped again) and {joined:.1} to be mapped again as part of a longer view; views that \
                     ended short of the pages asked for: {section:.1} at a page of another section, {place:.1} at a page not at the next place of the section, {singly:.1} pages \
                     mapped one by one over placeholders that would not join; title threads' faults in such a gap: \
                     {faults:.2} waited out, {late:.2} that found the address mapped again; views alive now {}",
                    crate::watch::VIEWS_ALIVE.load(Ordering::Relaxed)
                );
            }
            // The layer's allocator makes no such changes: its own line.
            crate::pager::line(frames);
            crate::mips::line(frames);
            crate::slotfree::line(frames);
            crate::descriptor::bufindex::line(frames);
            #[cfg(feature = "diagnostics")]
            crate::shows::line();
            #[cfg(feature = "diagnostics")]
            crate::tableslots::line(frames);
        }
        // Passes over the heap's buffer views for shaders that pick them by index.
        let picked = crate::draw::HEAP_BUFFER_PASSES.swap(0, Ordering::Relaxed) as f64 / frames;
        let picked_ms =
            crate::draw::HEAP_BUFFER_MICROS.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
        let [picked_views, picked_copies] =
            [0, 1].map(|i| crate::draw::HEAP_PASS_VIEWS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        let parts = crate::draw::HEAP_PASS_PARTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames);
        // Lists that waited for their frame's heap pass (`LARP_HEAP_PASS_LOCK`): a frame's, and ms a frame.
        let pass_waits = crate::draw::take_heap_pass_waits(frames);
        // Copies between depth textures and their colour twins, each way.
        let [twin_to_depth, twin_to_colour] =
            [2, 3].map(|i| crate::resource::TWINS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Depth planes drawn from their twins.
        let planes = crate::resource::PLANES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        // Copies in the card's memory (`crate::shadow::cards`).
        let card = crate::shadow::card_stats();
        #[cfg(feature = "diagnostics")]
        let slow = crate::watch::slow_asks();
        // Over the same frames as the counts above.
        #[cfg(feature = "diagnostics")]
        let drops = crate::pipeline::take_drops();
        if self.logged.elapsed() >= std::time::Duration::from_secs(5) {
            self.logged = std::time::Instant::now();
            self.intervals_line();
            crate::pacesmooth::report();
            crate::reflex::line();
            #[cfg(feature = "diagnostics")]
            crate::descriptor::makings_line();
            #[cfg(feature = "diagnostics")]
            tracing::debug!(
                "write-watch askings of a millisecond or more: {:.1} a frame, {:.1} ms a frame; the longest asking {:.1} ms",
                slow[0] as f64 / frames,
                slow[1] as f64 / 1e3 / frames,
                slow[2] as f64 / 1e3
            );
            {
                use crate::shadow::SMALL;
                let taken: [f64; 2] = std::array::from_fn(|i| SMALL[1 + i].swap(0, Ordering::Relaxed) as f64 / frames);
                let merge: [f64; 4] =
                    std::array::from_fn(|i| crate::shadow::MERGE_SETTLES[i].swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::debug!(
                    "small title buffers' copies (under the least size of a copy in the card's memory) alive: {} in the \
                     PC's memory; per frame: {:.0} asked for in the card's memory, {:.0} in the PC's memory only; \
                     settles asked by the merge of title bytes under flights' writes, per frame, by why: not \
                     write-watched {:.2}, the journal could not say {:.2}, no snapshot {:.2}, too many changed runs for \
                     copies in the card's memory {:.2}",
                    SMALL[0].load(Ordering::Relaxed),
                    taken[0],
                    taken[1],
                    merge[0],
                    merge[1],
                    merge[2],
                    merge[3],
                );
            }
            {
                let per_frame = |i: usize| card[i] as f64 / frames;
                tracing::debug!(
                    "host copies in the card's memory: {} copies {} MB, their bytes from before {} MB; per frame: \
                     {:.1} MB sent up in {:.0} ranges, {:.0} pieces compared on the card, {:.0} of them fetched \
                     ({:.1} MB) with {:.1} more waits for the card ({:.1} ms)",
                    card[7],
                    card[8] >> 20,
                    card[9] >> 20,
                    per_frame(0) / 1e6,
                    per_frame(1),
                    per_frame(2),
                    per_frame(3),
                    per_frame(4) / 1e6,
                    per_frame(5),
                    per_frame(6) / 1e3
                );
            }
            crate::made::log(frames);
            crate::allocators::log(frames);
            {
                let why = [0, 1, 2, 3, 4].map(|i| crate::draw::HEAP_PASS_WHY[i].swap(0, Ordering::Relaxed) as f64 / frames);
                let freed = [0, 1].map(|i| crate::descriptor::host::FREED_SLOTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
                // The sweep is a diagnostics build's (`crate::draw`'s pass).
                #[cfg(feature = "diagnostics")]
                let sweep = {
                    let found = [0, 1, 2, 3, 4].map(|i| crate::draw::HEAP_SWEEP_FOUND[i].load(Ordering::Relaxed));
                    format!(
                        "{:.0} as the sweep's share; slots the sweep found changed that none of those had named, so far: {} \
                         whose view had ended, {} whose memory has no copy any more, {} with a copy where there was none, {} \
                         with another copy, {} reading another range of the same copy",
                        why[4], found[0], found[1], found[2], found[3], found[4],
                    )
                };
                #[cfg(not(feature = "diagnostics"))]
                let sweep = "no sweep in this build";
                tracing::debug!(
                    "buffer views picked by index, looked at per frame by what named them: {:.0} written, {:.0} whose \
                     view a release ended, {:.0} whose memory's host copies changed, {:.0} in a pass over all of them, \
                     {sweep}; view slots the title freed per frame: {:.0}, {:.0} of them holding a buffer view (named as \
                     written)",
                    why[0],
                    why[1],
                    why[2],
                    why[3],
                    freed[0],
                    freed[1],
                );
            }
            tracing::info!(
                "heap buffer views picked by index per frame: {picked:.1} passes, {picked_ms:.1} ms, {picked_views:.0} \
                 buffer views looked at, {picked_copies:.0} host copies refreshed; texture slots written so far: {placed} \
                 placed, {objects} of objects; buffer views left null as the host would refuse them, so far: {refused}{refused_why}; \
                 of the pass's ms: {:.2} finding the slots, {:.2} making views, {:.2} finding their copies, {:.2} \
                 refreshing; and {:.2} publishing the spans (lock, drops), {:.2} in the loop outside those (picks \
                 taken and put); inside the making: {:.2} waiting for the `made` lock, {:.2} making host copies",
                parts[0],
                parts[1],
                parts[2],
                parts[3],
                parts[4],
                parts[5],
                parts[6],
                parts[7],
                placed = crate::descriptor::host::PLACED_TEXTURE_SLOTS.load(Ordering::Relaxed),
                objects = crate::descriptor::host::OBJECT_TEXTURE_SLOTS.load(Ordering::Relaxed),
                refused = crate::descriptor::host::REFUSED_VIEWS.load(Ordering::Relaxed),
                refused_why = crate::descriptor::host::refused_views_said(),
            );
            if pass_waits[0] > 0.0 {
                tracing::info!(
                    "heap pass: lists that waited for their frame's pass to record its refreshes (LARP_HEAP_PASS_LOCK) \
                     per frame: {:.2}, {:.3} ms of waiting",
                    pass_waits[0],
                    pass_waits[1],
                );
            }
            let rec = ASYNC_TEX.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
            if async_tex_record() {
                tracing::info!(
                    "texture uploads recorded ahead (LARP_ASYNC_TEX_RECORD) since the last line: {} lists, {} uploads, \
                     {:.1} ms recording; the submission thread waited {:.1} ms for the recorder",
                    rec[0],
                    rec[1],
                    rec[2] as f64 / 1e3,
                    rec[3] as f64 / 1e3,
                );
            }
            if crate::bulkrefresh::on() {
                let [steps, fell_back, mismatches, compared] =
                    crate::bulkrefresh::HEAP_BULK.each_ref().map(|c| c.load(Ordering::Relaxed));
                tracing::info!(
                    "heap pass bulk refresh (LARP_HEAP_BULK_REFRESH), so far: {steps} bulk steps, {fell_back} passes the old \
                     way; check (LARP_HEAP_PASS_CHECK): {mismatches} mismatches of {compared} keys compared"
                );
            }
            let ahead = crate::draw::HEAP_AHEAD_COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
            if ahead[0] > 0 {
                tracing::info!(
                    "heap buffer views passes ahead of the recorders (LARP_HEAP_AHEAD) since the last line: {} passes, {} \
                     slots looked at, {:.1} ms; frame passes that waited for one: {}",
                    ahead[0],
                    ahead[1],
                    ahead[2] as f64 / 1e3,
                    ahead[3],
                );
            }
            tracing::debug!(
                "depth textures with unordered access, so far: {du0} made, bound as depth {du1} times, cleared as depth \
                 {du2} times, unordered views refused {du3} times; depth twins: {} alive, {} depth textures left without \
                 one; per frame: twin copies {twin_to_depth:.1} into depth textures and {twin_to_colour:.1} into twins, \
                 depth planes drawn from their twins {planes:.1}; depth planes not given back to a twin, so far: {}",
                crate::resource::TWINS[0].load(Ordering::Relaxed),
                crate::resource::TWINS[1].load(Ordering::Relaxed),
                crate::resource::PLANES[1].load(Ordering::Relaxed),
                du0 = crate::resource::DEPTH_UNORDERED[0].load(Ordering::Relaxed),
                du1 = crate::resource::DEPTH_UNORDERED[1].load(Ordering::Relaxed),
                du2 = crate::resource::DEPTH_UNORDERED[2].load(Ordering::Relaxed),
                du3 = crate::resource::DEPTH_UNORDERED[3].load(Ordering::Relaxed),
            );
            tracing::info!(
                "{fps:.1} fps, {ms:.1} ms/frame ({cpu:.1} ms preparing: copies {copy_ms:.1} ms {copy_mb:.1} MB; {gpu:.1} ms \
                 on the GPU; {back_ms:.1} ms copying back {back_mb:.1} MB), {draws:.0} draws/frame; dropped per frame: \
                 {dropped:.0} without a host pipeline ({making} being made), {indirect:.0} indirect executions",
                making = crate::pipeline::making(),
            );
            crate::pipeline::report_draw_path();
            crate::list::record_priority_line();
        crate::placedrt::second();
            crate::cardzones::report();
            // `LARP_READBACK_SNAPSHOT`: here for the minimal log, which keeps
            // this module's lines.
            // SPDX-License-Identifier: GPL-3.0-or-later
            // Ported from DropItLikeItsHot crates/larp-gpu/src/host/meter.rs (DILIH 1.4.2).
            // (Only when a count moved since the last report: a run with
            // no landing beside an upload has the log of before.)
            if crate::copyback::readbacks::snapshot_under_count()
                && readback_counts_moved(crate::copyback::readbacks::upload_snapshots())
            {
                let [retried, exhausted, unsettled, resent] = crate::copyback::readbacks::upload_snapshots();
                tracing::info!(
                    "readback uploads since the start: upload snapshot retried {retried}, exhausted {exhausted}, \
                     unsettled {unsettled}, sent again at a close {resent}"
                );
            }
            // The driver's shader cache views out of the working set, from a
            // thread of its own (`crate::drivercache`, `LARP_DRIVER_CACHE_TRIM`).
            crate::drivercache::second();
            crate::memreport::start();
            if let Some(report) = ON_EVERY_REPORT.get() {
                report();
            }
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::log(std::mem::take(&mut self.copy_stats_frames) as f64);
                let reports = ON_REPORT.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for report in reports {
                    report();
                }
                self.plots.taken(&TAKEN_BY_LINES);
                for (why, n) in drops.iter().take(40) {
                    tracing::debug!(
                        "draws dropped without a host pipeline: {:.1} a frame, {why}",
                        *n as f64 / frames
                    );
                }
            }
        }
        if self.caption.is_none() {
            // The window's own text, read without a message.
            let mut buffer = vec![0u16; 512];
            // SAFETY: a window handle and a buffer of that length.
            let n = unsafe { InternalGetWindowText(hwnd, &mut buffer) };
            buffer.truncate(n.max(0) as usize);
            self.caption = Some(buffer);
        }
        let Some(caption) = &self.caption else { return };
        let text = format!(
            " | larp {fps:.0} fps {ms:.1} ms/frame {draws:.0} draws/frame{}",
            crate::pipeline::loading_note()
        );
        let mut text: Vec<u16> = caption.iter().copied().chain(text.encode_utf16()).collect();
        text.push(0);
        // Setting the text waits for the window's thread (a title thread,
        // which may not pump for a while), so a thread of ours does it and
        // presenting never waits; it takes the newest text when free.
        static PENDING: Mutex<Option<(usize, Vec<u16>)>> = Mutex::new(None);
        static SETTER: std::sync::Once = std::sync::Once::new();
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as usize, text));
        SETTER.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("larp-caption".into())
                .spawn(|| {
                    loop {
                        let next = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
                        match next {
                            // SAFETY: a window handle and a NUL-terminated text.
                            Some((hwnd, text)) => unsafe {
                                let _ = SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(text.as_ptr()));
                            },
                            None => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    }
                });
        });
    }
}

impl Host {
    /// Shows `shown`, a title texture's host copy, as frame `frame` (saved
    /// if captures are on), with the planes `over` laid over it in their
    /// order (`crate::planes`); the window's picture has the run's output
    /// size (`crate::output_mode`, from the title's first settings apply)
    /// or, before it is known, the size of the largest plane. The title has
    /// handed them to the display, which
    /// on the host is the common layout (`crate::barriers`): the copy and
    /// the draws read them there, bracketed like any of the layer's own at
    /// a submission if they are not. `None` if nothing was shown; else, in
    /// diagnostics builds, whether the frame was black.
    pub(crate) fn present(
        &self,
        shown: &crate::resource::HostTexture,
        over: &[std::sync::Arc<crate::resource::HostTexture>],
        frame: u64,
    ) -> Option<bool> {
        let _zone = larp_tracy::zone!("present: copy and Present");
        let texture = &shown.texture;
        // SAFETY: a live resource.
        let desc = unsafe { texture.GetDesc() };
        let Some(format) = swap_format(desc.Format) else {
            tracing::warn!(format = desc.Format.0, "present: a picture of this format cannot be presented");
            return None;
        };
        // The planes laid over the first, each with the format it is read
        // in: its own as the window has it.
        let over: Vec<(&crate::resource::HostTexture, DXGI_FORMAT, u32, u32)> = over
            .iter()
            .filter_map(|plane| {
                // SAFETY: a live resource.
                let of = unsafe { plane.texture.GetDesc() };
                let Some(viewed) = swap_format(of.Format) else {
                    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !ONCE.swap(true, Ordering::Relaxed) {
                        tracing::warn!(format = of.Format.0, "present: a plane of this format is not shown (said once)");
                    }
                    return None;
                };
                Some((&**plane, viewed, of.Width as u32, of.Height))
            })
            .collect();
        let own = (desc.Width as u32, desc.Height);
        let (width, height) = crate::output_mode::for_planes(own, over.iter().map(|plane| (plane.2, plane.3)));
        // The first plane is copied where it has the picture's size, and
        // drawn stretched where it has not.
        let whole = own == (width, height);
        if !over.is_empty() {
            static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !ONCE.swap(true, Ordering::Relaxed) {
                tracing::debug!(
                    first = ?own,
                    over = ?over.iter().map(|plane| (plane.2, plane.3)).collect::<Vec<_>>(),
                    picture = ?(width, height),
                    frame,
                    "present: the title presents more than one plane; the later ones are blended over the first"
                );
            }
        }
        let mut presenter = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        // The window the swap chain was made for can be destroyed after it
        // (upstream #1325: the title's first window went at frame 3 and another took
        // its place). Presents to a dead window show nothing, so the visible
        // one stayed white: make the swap chain again for the current window.
        if let Some(p) = presenter.as_ref()
            && !window_alive(p.hwnd)
        {
            tracing::warn!(
                hwnd = format_args!("{:p}", p.hwnd.0),
                frame,
                "swap chain: its window was destroyed; making it again for the title's current window"
            );
            // As before a resize: nothing of ours still holds a back buffer.
            settle_now(WHY_SYNC);
            crate::dlssfg::before_resize();
            crate::framewarp::before_resize();
            // Not the window shown in any more: until a swap chain is made
            // for another, the helpers that read it find none.
            SHOWN_IN.store(0, Ordering::Release);
            *presenter = None;
        }
        if presenter.is_none() {
            *presenter = match self.presenter(width, height, format) {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "swap chain: not made");
                    return None;
                }
            };
        }
        let p = presenter.as_mut()?;
        if (p.width, p.height, p.format) != (width, height, format) {
            // Presents sent ahead hold back buffers until they have run.
            settle_now(WHY_SYNC);
            crate::dlssfg::before_resize();
            crate::framewarp::before_resize();
            // SAFETY: no back buffer is held; every submission was waited for.
            let resized = unsafe {
                p.swap_chain
                    .ResizeBuffers(buffers(), width, height, format, swap_chain_flags())
            };
            match resized {
                Ok(()) => {
                    (p.width, p.height, p.format) = (width, height, format);
                    crate::hdr::apply_swap_chain(&p.swap_chain, format);
                    let was = SWAPCHAIN_SIZE.swap(packed_size(width, height), Ordering::AcqRel);
                    if was != 0 && !same_aspect(was, packed_size(width, height)) {
                        post_refit(p.hwnd);
                    }
                    tracing::info!(
                        width,
                        height,
                        format = format.0,
                        frame,
                        "swap chain: buffers made again for another size or format"
                    );
                    self.log_video_memory("right after the swap chain's buffers were made again");
                }
                Err(e) => {
                    tracing::warn!(error = %e, width, height, "swap chain: not resized");
                    return None;
                }
            }
        }
        // Frame generation shows the frame itself, behind the frames it
        // generates before it, unless the frame is read back at once.
        // A VIrage flight's streamed frame (`crate::capture::flight_start`) is read back without
        // waiting: its copy goes ahead with the present's like any other, and it is saved once landed.
        let streamed = crate::capture::streamed(frame);
        let read_now = !streamed && (crate::capture::wanted(frame) || crate::capture::listed(frame));
        let laid: Vec<crate::dlssfg::Over> = over.iter().map(|plane| (plane.0, plane.1)).collect();
        let generated = {
            let _timed = crate::longframe::Timed::new(crate::longframe::Item::FrameGenPresent);
            crate::dlssfg::present(self, &p.swap_chain, shown, &laid, [own.0, own.1], [width, height], format, read_now)
        };
        if generated {
            p.meter.frame(p.hwnd);
            return Some(false);
        }
        // SAFETY: our swap chain, list and a live source texture.
        unsafe {
            let index = p.swap_chain.GetCurrentBackBufferIndex();
            let Ok(back) = p.swap_chain.GetBuffer::<ID3D12Resource>(index) else {
                return None;
            };
            // Sent ahead ([`late`]) unless the frame is to be
            // read back at once (a saved or listed frame): then a list of
            // its own, one whose last flight has finished or a new one.
            let mut air = 0;
            let slot = if late() && !read_now {
                let finished = FINISHED.load(Ordering::Acquire);
                air = p.ahead.iter().filter(|(_, flown)| *flown > finished).count() as u64;
                p.ahead.iter().position(|(_, flown)| *flown <= finished).or_else(|| {
                    let list = self.new_list().ok()?;
                    list.close();
                    p.ahead.push((list, 0));
                    Some(p.ahead.len() - 1)
                })
            } else {
                None
            };
            let copy = match slot {
                Some(i) => &p.ahead[i].0,
                None => &p.copy,
            };
            copy.reset();
            let list = &copy.list;
            // Its card time under its own name; it goes with the
            // submission made of it below (`crate::cardzones::layer`).
            crate::cardzones::layer(list, false, "layer: the present's copy");
            let reads = if whole { crate::barriers::ACCESS_COPY_SOURCE } else { crate::barriers::ACCESS_SHADER_RESOURCE };
            let (mut read, mut unread) = crate::barriers::bracket(shown, reads);
            for plane in &over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_SHADER_RESOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            // The picture: the first plane, then the others over it. With
            // planes drawn, a saved frame is read from the picture.
            let drawn = !whole || !over.is_empty();
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                list.ResourceBarrier(&[transition(&back, *state, next)]);
                *state = next;
            };
            if whole {
                to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                // Reflex 2 Frame Warp (`crate::framewarp`, the player's
                // option): the picture turned to the latest aim, the planes
                // laid over it below left as they are.
                let warped = crate::framewarp::present(self, copy, texture, [width, height], format);
                list.CopyResource(&back, warped.as_ref().unwrap_or(texture));
            } else {
                crate::framewarp::stretched(own, (width, height));
            }
            if drawn {
                to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                if !whole {
                    crate::planes::record(self, list, &back, [width, height], format, texture, format, false);
                }
                for plane in &over {
                    crate::planes::record(self, list, &back, [width, height], format, &plane.0.texture, plane.1, true);
                }
            }
            // While the title waits on its loading screen for the
            // pipelines, the picture of the wait's first present in place of
            // the title's, with the progress over it (`crate::loading`).
            let (held, let_go) = crate::loading::record(self, list, &back, &mut state, format, width, height, frame);
            let drawn = drawn || held;
            if streamed {
                crate::capture::throttle();
            }
            let capture = crate::capture::wanted(frame)
                .then(|| {
                    if drawn {
                        to(&mut state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                        crate::capture::read_back(&self.device, list, &back)
                    } else {
                        crate::capture::read_back(&self.device, list, texture)
                    }
                })
                .flatten();
            if state != D3D12_RESOURCE_STATE_COPY_DEST {
                to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
            }
            // The layer's panel over the frame, if one shows.
            let overlay =
                if crate::overlay::shown() { crate::overlay::record(self, list, &back, format, width, height) } else { None };
            #[cfg(feature = "diagnostics")]
            let probe = if slot.is_some() { None } else { crate::capture::probe(&self.device, list, texture) };
            // Diagnostics: rows for the pass recorder's flash detector.
            #[cfg(feature = "diagnostics")]
            let rows = crate::passrec::rows(list, texture, frame);
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)]);
            crate::cardzones::layer_close(list);
            copy.close();
            let flown = match slot {
                Some(i) => {
                    let flown = self.execute_own(copy);
                    p.ahead[i].1 = flown;
                    flown
                }
                None => {
                    self.execute(&[copy]);
                    0
                }
            };
            #[cfg(feature = "diagnostics")]
            crate::passrec::rows_sent(rows, flown);
            if let Some(panel) = overlay {
                // Until the list that copies from it has run.
                retire(panel);
            }
            if !let_go.is_empty() {
                retire(let_go);
            }
            if let Some((buffer, footprint)) = capture {
                if streamed && flown != 0 {
                    crate::capture::later(flown, frame, buffer, footprint);
                    crate::capture::landed(FINISHED.load(Ordering::Acquire));
                } else {
                    crate::capture::save_read_back(frame, &buffer, &footprint);
                }
            }
            {
                let _zone = larp_tracy::zone!("swap chain Present");
                let called = std::time::Instant::now();
                presented(p.swap_chain.Present(0, present_flags()));
                let call = called.elapsed();
                crate::longframe::add(crate::longframe::Item::Present, call.as_micros() as u64);
                if flown != 0 {
                    present_ahead(flown, air, call);
                }
            }
            p.meter.frame(p.hwnd);
            #[cfg(feature = "diagnostics")]
            return Some(probe.is_some_and(|b| crate::capture::black(&b)));
            #[cfg(not(feature = "diagnostics"))]
            Some(false)
        }
    }

    fn presenter(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Presenter> {
        let hwnd = match title_window() {
            Some(hwnd) => hwnd,
            None => window(width, height)?,
        };
        self.log_video_memory("right before the swap chain is made");
        // SAFETY: plain object creation for our window.
        unsafe {
            let mut factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            // With Streamline, its proxy: the swap chain made through it is
            // Streamline's, which presents and paces DLSS-G's frames.
            if let Some(proxy) = crate::streamline::upgrade_factory(&factory) {
                factory = proxy;
            }
            self.log_video_memory("with the factory made");
            if crate::pieces::census_on() {
                for i in 1..=12 {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    self.log_video_memory(&format!("{} ms later, the swap chain not yet asked for", i * 25));
                }
            }
            // Presents that the screen's refresh does not hold, where the
            // system has them ([`TEARING`]).
            let mut tearing = windows::core::BOOL(0);
            let asked = factory.cast::<IDXGIFactory5>().and_then(|f| {
                f.CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    std::ptr::from_mut(&mut tearing).cast(),
                    std::mem::size_of::<windows::core::BOOL>() as u32,
                )
            });
            // `LARP_NO_TEARING=1`: presents held to the refresh even where the
            // system could tear (a screen without variable refresh: generated
            // frames that tear land two in one refresh, user 12-13).
            let refused = std::env::var("LARP_NO_TEARING").is_ok_and(|v| v.trim() == "1");
            if refused {
                tracing::info!("swap chain: no tearing (LARP_NO_TEARING)");
            }
            TEARING.store(asked.is_ok() && tearing.as_bool() && !refused, Ordering::Relaxed);
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: buffers(),
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: swap_chain_flags().0 as u32,
                ..Default::default()
            };
            let swap_chain = factory
                .CreateSwapChainForHwnd(&self.queues[crate::queues::GRAPHICS], hwnd, &desc, None, None)?
                .cast::<IDXGISwapChain3>()?;
            self.log_video_memory("right after CreateSwapChainForHwnd");
            crate::hdr::apply_swap_chain(&swap_chain, format);
            self.log_video_memory("right after the HDR setup");
            // DXGI's own Alt+Enter puts the swap chain into its full-screen
            // state, where a flip-model swap chain presents nothing until
            // its buffers are made again for the screen; ours follow the
            // title's picture. The layer takes the key itself
            // ([`alt_enter`]). On the factory the swap chain names as its
            // parent, which is the one whose association counts.
            let associated = swap_chain
                .GetParent::<IDXGIFactory1>()
                .and_then(|parent| parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER));
            if let Err(e) = associated {
                tracing::warn!(error = %e, "window: DXGI still handles Alt+Enter (its full-screen state shows nothing)");
            }
            SWAPCHAIN_SIZE.store(packed_size(width, height), Ordering::Release);
            SHOWN_IN.store(hwnd.0 as usize, Ordering::Release);
            start_borderless(hwnd, width, height);
            self.log_video_memory("right after the window setup");
            let copy = self.new_list()?;
            copy.close();
            tracing::info!(
                width,
                height,
                format = format.0,
                tearing = TEARING.load(Ordering::Relaxed),
                "swap chain: presenting to a window"
            );
            self.log_video_memory("right after the swap chain is made");
            Ok(Presenter {
                swap_chain,
                width,
                height,
                format,
                copy,
                ahead: Vec::new(),
                hwnd,
                meter: Meter::new(),
            })
        }
    }
}

/// Whether `hwnd` still names a window (`IsWindow`).
fn window_alive(hwnd: HWND) -> bool {
    // SAFETY: `IsWindow` takes any handle and only asks whether it is a window.
    unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// A visible top-level window of this process: the one the title made, if
/// it made one.
fn title_window() -> Option<HWND> {
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        // SAFETY: a window handle from the enumeration; `found` is ours.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId()
                && IsWindowVisible(hwnd).as_bool()
            {
                *(found.0 as *mut Option<HWND>) = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut found: Option<HWND> = None;
    // SAFETY: the callback only writes `found`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

/// The window the swap chain shows the picture in; 0 before there is one.
static SHOWN_IN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The window the picture is shown in, as a number; 0 before there is one.
pub(crate) fn shown_window() -> usize {
    SHOWN_IN.load(Ordering::Acquire)
}

/// For the title's window procedure (`larp-hle` lifecycle): whether `message` closes the game:
/// the user's close (close button, Alt+F4, window or taskbar menu: `SC_CLOSE`) or a `WM_CLOSE`
/// sent from outside (Task Manager's End task, taskkill without /F, a tool), to the window the
/// picture is shown in, or before there is one to a visible root window. Passed on, a
/// `WM_CLOSE` reaches the title's procedure, which destroys the window under the swap chain and
/// frame generation. The title hooks every window it makes; a close of another one ends
/// nothing. Port of vodka ad61e45 (#385), GPL-3.0.
pub fn closes_game_window(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize) -> bool {
    is_close_message(message, wparam)
        && close_target(hwnd as usize, SHOWN_IN.load(Ordering::Acquire), || {
            let window = HWND(hwnd);
            // SAFETY: plain queries of a window handle; neither dereferences it.
            unsafe { IsWindowVisible(window).as_bool() && GetAncestor(window, GA_ROOTOWNER) == window }
        })
}

fn is_close_message(message: u32, wparam: usize) -> bool {
    message == WM_CLOSE || (message == WM_SYSCOMMAND && wparam & 0xfff0 == SC_CLOSE as usize)
}

fn close_target(hwnd: usize, shown: usize, visible_root: impl FnOnce() -> bool) -> bool {
    hwnd != 0 && (hwnd == shown || (shown == 0 && visible_root()))
}

#[cfg(test)]
mod window_close_tests {
    use super::*;

    /// From vodka ad61e45 (#385).
    #[test]
    fn only_the_presentation_window_ends_the_run() {
        assert!(close_target(5, 5, || unreachable!()));
        assert!(!close_target(4, 5, || unreachable!()));
        assert!(!close_target(0, 0, || unreachable!()));
        assert!(close_target(5, 0, || true));
        assert!(!close_target(4, 0, || false));
    }

    #[test]
    fn direct_and_user_close_messages_agree() {
        assert!(is_close_message(WM_CLOSE, 0));
        assert!(is_close_message(WM_SYSCOMMAND, SC_CLOSE as usize));
        assert!(is_close_message(WM_SYSCOMMAND, SC_CLOSE as usize | 3));
        assert!(!is_close_message(WM_SYSCOMMAND, SC_KEYMENU as usize));
        assert!(!is_close_message(WM_KEYDOWN, SC_CLOSE as usize));
        assert!(!is_close_message(WM_NCDESTROY, 0));
    }
}

/// The DPI of the monitor the picture's window is on, and the height of the
/// window's client area in that monitor's pixels: for the size of what the
/// layer draws over the picture (`crate::overlay`). Asked as a thread that
/// knows each monitor's DPI, whatever the process declared of itself (one
/// that declared nothing is told 96 and a client area scaled to match).
pub(crate) fn shown_dpi() -> Option<(u32, u32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    }
    #[link(name = "shcore")]
    unsafe extern "system" {
        fn GetDpiForMonitor(monitor: *mut std::ffi::c_void, kind: u32, x: *mut u32, y: *mut u32) -> i32;
    }
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    const PER_MONITOR: isize = -4;
    /// `MDT_EFFECTIVE_DPI`.
    const EFFECTIVE: u32 = 0;
    let hwnd = HWND(SHOWN_IN.load(Ordering::Acquire) as *mut _);
    if hwnd.0.is_null() {
        return None;
    }
    // SAFETY: plain queries of a window of this process; the thread's
    // context is put back as it was.
    unsafe {
        let was = SetThreadDpiAwarenessContext(PER_MONITOR);
        let (mut x, mut y) = (0u32, 0u32);
        let asked = GetDpiForMonitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0, EFFECTIVE, &mut x, &mut y);
        let mut client = RECT::default();
        let sized = GetClientRect(hwnd, &mut client);
        if was != 0 {
            SetThreadDpiAwarenessContext(was);
        }
        (asked >= 0 && y > 0 && sized.is_ok() && client.bottom > client.top).then(|| (y, (client.bottom - client.top) as u32))
    }
}

/// The result of a swap chain's Present: one other than plain success is
/// said once for each result, since a swap chain that shows nothing says
/// why only there.
pub(crate) fn presented(result: windows::core::HRESULT) {
    crate::overlay::perf::presented();
    if result.0 == 0 {
        return;
    }
    static SAID: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&result.0) {
        said.push(result.0);
        tracing::warn!(
            result = format_args!("{:#010x}", result.0 as u32),
            message = %result.message(),
            "swap chain: Present did not plainly succeed (said once per result)"
        );
    }
}

/// What a list notes as its last use of a texture for every use that
/// reads it ([`use_class`]): by shaders through a view (both shader read
/// states), by a depth view that writes no plane (the depth read state),
/// as a copy's or resolve's source. One for every read: a depth texture
/// one draw tests and another's shaders read is used the same way by
/// both.
pub(crate) const TEXTURE_READ: u32 = 0x20 | 0x40 | 0x80;

/// A use that needs legacy state `state` as a list notes it
/// (`HostList::uses`): the state for one that writes the texture,
/// [`TEXTURE_READ`] for one that reads it.
pub(crate) fn use_class(state: u32) -> u32 {
    if state & WRITE_STATES != 0 { state } else { TEXTURE_READ }
}

/// `state` without the bits a host texture's flags `flags` forbid: the
/// console lets the title name states its own resources allow (unordered
/// access on a depth target, whose host copy cannot have both).
pub(crate) fn legal_for(flags: u32, state: u32) -> u32 {
    // (flag, set or clear forbids, state bits): render target, unordered
    // access, depth, denied shader resource.
    const FORBIDDEN: [(u32, bool, u32); 4] = [
        (0x1, false, 0x4),
        (0x4, false, 0x8),
        (0x2, false, 0x10 | 0x20),
        (0x8, true, 0x40 | 0x80),
    ];
    FORBIDDEN
        .iter()
        .filter(|&&(flag, deny, _)| (flags & flag != 0) == deny)
        .fold(state, |s, &(_, _, bits)| s & !bits)
}

impl Host {
    /// The graphics queue's timestamp frequency (Hz), for the layer's own
    /// timings of its passes (`crate::framewarp`).
    pub(crate) fn graphics_timestamp_frequency(&self) -> Option<u64> {
        // SAFETY: a plain query of a live queue.
        unsafe { self.queues[crate::queues::GRAPHICS].GetTimestampFrequency() }.ok().filter(|&f| f > 0)
    }

    /// The card's name, as its driver gives it to the system.
    pub(crate) fn adapter_name(&self) -> Option<String> {
        let adapter = self.adapter.as_ref()?;
        // SAFETY: a plain query.
        let desc = unsafe { adapter.GetDesc1() }.ok()?;
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        Some(String::from_utf16_lossy(&desc.Description[..len]))
    }

    /// The card's dedicated memory in bytes (its physical size), 0 where it cannot be
    /// asked: unlike [`Host::video_memory`]'s budget it does not move with other processes
    /// or `--card-budget`.
    pub(crate) fn adapter_memory(&self) -> u64 {
        // SAFETY: a plain query.
        self.adapter.as_ref().and_then(|a| unsafe { a.GetDesc1() }.ok()).map_or(0, |d| d.DedicatedVideoMemory as u64)
    }

    /// The card's memory as the system accounts it to this process, in
    /// bytes: the budget and the use of the card's own memory, then of the
    /// PC's memory shared with the card (where the system moves what does
    /// not fit on the card).
    pub(crate) fn video_memory(&self) -> Option<[u64; 4]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        let own = DXGI_QUERY_VIDEO_MEMORY_INFO { Budget: crate::ballast::less(own.Budget), CurrentUsage: crate::ballast::less(own.CurrentUsage), ..own };
        // The card's budget moved by 256 MB or more since the last look:
        // said at once, with what was in use at the last look, so the log
        // has the moment. (It fell from 11,242 MB to some 10,300 MB with
        // the first world frame in seven runs, and the memory line,
        // seconds later, was the first to show it. We reserve nothing
        // and make the swap chain once, at the start.)
        static LAST: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
        let now = [own.Budget, own.CurrentUsage, shared.CurrentUsage];
        let last = [0, 1, 2].map(|i| LAST[i].swap(now[i], Ordering::Relaxed));
        if last[0] != 0 && last[0].abs_diff(own.Budget) >= (256u64 << 20) {
            tracing::info!(
                "card memory: the system changed its budget from {} MB to {} MB (frame {}); at the last look {} MB of \
                 the card's and {} MB of the PC's shared memory were in use",
                last[0] >> 20,
                own.Budget >> 20,
                crate::frame::current(),
                last[1] >> 20,
                last[2] >> 20
            );
            self.log_video_memory("right after that change");
        }
        Some([own.Budget, own.CurrentUsage, shared.Budget, shared.CurrentUsage])
    }

    /// Both of the system's memory groups for this process, in bytes: for
    /// the card's own memory and then for the PC's memory shared with the
    /// card, the budget, the use, what could still be reserved and what
    /// is reserved (the layer reserves none).
    pub(crate) fn video_memory_groups(&self) -> Option<[[u64; 4]; 2]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        let own = DXGI_QUERY_VIDEO_MEMORY_INFO { Budget: crate::ballast::less(own.Budget), CurrentUsage: crate::ballast::less(own.CurrentUsage), ..own };
        let all = |m: &DXGI_QUERY_VIDEO_MEMORY_INFO| {
            [m.Budget, m.CurrentUsage, m.AvailableForReservation, m.CurrentReservation]
        };
        Some([all(&own), all(&shared)])
    }

    /// Tells the system how much of the card's own memory this process
    /// cannot go without (`IDXGIAdapter3::SetVideoMemoryReservation`): the
    /// budget of a process that is not in front is held at that much, so
    /// less of what is on the card is moved out to the PC's memory while
    /// another window is in front. False where the system refuses.
    pub(crate) fn reserve_video_memory(&self, bytes: u64) -> bool {
        let Some(adapter) = self.adapter.as_ref() else {
            return false;
        };
        // SAFETY: a plain call that sets a figure of this process.
        unsafe { adapter.SetVideoMemoryReservation(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, bytes) }.is_ok()
    }

    /// Logs [`Self::video_memory_groups`], with `when` it is said.
    pub(crate) fn log_video_memory(&self, when: &str) {
        let Some([own, shared]) = self.video_memory_groups() else {
            return;
        };
        if crate::pieces::census_on() {
            let layer = crate::hostmem::now().total(crate::hostmem::Place::Card);
            tracing::info!(
                "census: video memory {}: the card's own in use {} MB, the layer's pools on the card {} MB, outside any                  pool {} MB; the PC's shared in use {} MB",
                when,
                own[1] >> 20,
                layer >> 20,
                (own[1] as i64 - layer as i64) / (1 << 20),
                shared[1] >> 20
            );
        }
        tracing::debug!(
            "video memory as the system counts it, {}: the card's own: budget {} MB, in use {} MB, {} MB could still be \
             reserved, {} MB reserved; the PC's shared with the card: budget {} MB, in use {} MB, {} MB could still be \
             reserved, {} MB reserved",
            when,
            own[0] >> 20,
            own[1] >> 20,
            own[2] >> 20,
            own[3] >> 20,
            shared[0] >> 20,
            shared[1] >> 20,
            shared[2] >> 20,
            shared[3] >> 20
        );
    }

    /// A buffer in system memory that the CPU maps (write-back, so reading
    /// it is fast too) and shaders read and write: for host copies of title
    /// memory that shaders write, which upload memory cannot be. Starts in
    /// the common state (buffers move out of it implicitly).
    /// [`Host::shared_buffer`] for a taker that writes every byte it later
    /// reads: a piece of a heap of ours (`crate::heaps`), not zeroed; a
    /// committed one where none can be placed.
    #[track_caller]
    pub(crate) fn shared_scratch(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::Shared,
            pool,
            size,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ) {
            let mut data = std::ptr::null_mut();
            // SAFETY: a live buffer in memory the CPU maps, mapped whole.
            if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_ok() {
                note_buffer("shared scratch", &buffer, size);
                return Some((buffer, data.cast()));
            }
        }
        self.shared_buffer(pool, size)
    }

    /// A buffer in system memory the CPU maps and shaders read and write,
    /// counted in `pool` (`crate::hostmem`); committed, so zeroed.
    #[track_caller]
    pub(crate) fn shared_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        crate::made::at("shared buffer", size);
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    crate::residency::set_resource(&self.device, b, crate::residency::Priority::Low);
                    note_buffer("shared", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no shared buffer");
                None
            }
        }
    }

    /// A buffer in the card's memory that the CPU maps (write-combined, over
    /// the bus: the CPU should write it and not read it) and shaders read,
    /// if the host has such heaps (`GPUUploadHeapSupported`; a large BAR).
    /// Starts in the common state. Counted in `pool` (`crate::hostmem`).
    pub(crate) fn card_mapped_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.card_mapped_buffer_as(pool, size, false)
    }

    /// Whether the host has heaps in the card's memory that the CPU maps
    /// (`GPUUploadHeapSupported`; a large BAR), asked once.
    pub(crate) fn gpu_upload_supported(&self) -> bool {
        static SUPPORTED: OnceLock<bool> = OnceLock::new();
        *SUPPORTED.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            // SAFETY: a plain query into a struct of its size.
            let asked = unsafe {
                self.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS16,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
            };
            let supported = asked.is_ok() && options.GPUUploadHeapSupported.as_bool();
            if supported && no_gpu_upload() {
                tracing::info!(
                    "host: GPU upload heaps taken as unsupported (LARP_NO_GPU_UPLOAD=1, a test switch): the paths of a PC \
                     without Resizable BAR"
                );
                return false;
            }
            supported
        })
    }

    /// [`Host::card_mapped_buffer`], with `uav` one shaders may also write
    /// (unordered access).
    pub(crate) fn card_mapped_buffer_as(
        &self,
        pool: Pool,
        size: u64,
        uav: bool,
    ) -> Option<(ID3D12Resource, *mut u8)> {
        if !self.gpu_upload_supported() {
            return None;
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    crate::residency::set_resource(&self.device, b, crate::residency::Priority::Elevated);
                    note_buffer("mapped in the card's memory", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no buffer in the card's memory that the CPU maps");
                None
            }
        }
    }

    /// A device-local buffer shaders may write (unordered access) and indirect
    /// execution may read, starting in the common state, counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn uav_buffer(&self, pool: Pool, size: u64) -> Option<ID3D12Resource> {
        crate::made::at("card buffer", size);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a device-local buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer.inspect(|b| {
                crate::hostmem::committed(pool, &heap, b);
                crate::residency::set_resource(&self.device, b, crate::residency::Priority::Elevated);
                note_buffer("unordered access", b, size);
            }),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no unordered-access buffer");
                None
            }
        }
    }

    /// Title memory synchronized with enhanced barriers. Creating the buffer
    /// with an initial layout keeps copies and shader accesses in the same
    /// barrier model, including when a copy destination becomes a source in
    /// one ExecuteCommandLists scope.
    pub(crate) fn owned_title_buffer(
        &self,
        size: u64,
        placement: Option<(&ID3D12Heap, u64)>,
    ) -> Option<ID3D12Resource> {
        let device = self.device.cast::<ID3D12Device10>().ok()?;
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: a plain buffer, with a live heap for a placed allocation.
        let made = unsafe {
            if let Some((heap, offset)) = placement {
                device.CreatePlacedResource2(heap, offset, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, &mut buffer).map(
                    |()| {
                        if let Some(buffer) = &buffer {
                            note_buffer("title memory's copy, placed", buffer, size);
                        }
                    },
                )
            } else {
                crate::made::at("card buffer", size);
                MADE[4].fetch_add(1, Ordering::Relaxed);
                MADE[5].fetch_add(size, Ordering::Relaxed);
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                device.CreateCommittedResource3(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_BARRIER_LAYOUT_UNDEFINED,
                    None,
                    None,
                    None,
                    &mut buffer,
                ).map(|()| {
                    if let Some(buffer) = &buffer {
                        crate::hostmem::committed(Pool::Copies, &heap, buffer);
                        crate::residency::set_resource(&self.device, buffer, crate::residency::Priority::Elevated);
                        note_buffer("unordered access", buffer, size);
                    }
                })
            }
        };
        match made {
            Ok(()) => buffer,
            Err(error) => {
                tracing::warn!(%error, size, placed = placement.is_some(), "host buffers: no GPU-owned title buffer");
                None
            }
        }
    }

    /// A buffer as [`Host::uav_buffer`]'s of `size` bytes (a multiple of
    /// 64 KiB) placed `below` bytes (a multiple of 64 KiB, 0 for the whole
    /// heap) into a heap of its own of `size + below` bytes in the card's
    /// memory, with the heap: the buffer's bytes are the heap's, so a
    /// further buffer placed in the heap shows the same bytes from another
    /// first byte ([`Host::uav_buffer_from`]). Zeroed, as a committed buffer
    /// is: the heap is new and made zeroed. The heap is counted in `pool`
    /// (`crate::hostmem`).
    #[track_caller]
    pub(crate) fn uav_buffer_in_heap(&self, pool: Pool, size: u64, below: u64) -> Option<(ID3D12Resource, ID3D12Heap)> {
        crate::made::at("card buffer", size);
        let heap = self.buffer_heap(pool, size + below, D3D12_HEAP_TYPE_DEFAULT)?;
        let buffer = self.uav_buffer_from(&heap, below, size)?;
        note_buffer("unordered access, over a heap of its own", &buffer, size);
        Some((buffer, heap))
    }

    /// [`Host::uav_buffer_in_heap`] with the heap in the card's memory that
    /// the CPU maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`, a large BAR), and the
    /// buffer mapped whole: what the pointer shows is write-combined, over
    /// the bus, and the CPU writes it and never reads it. The buffers placed
    /// further in the heap ([`Host::uav_buffer_from`]) show the same bytes.
    /// `None` without such heaps or where it cannot be made (the caller
    /// then makes [`Host::uav_buffer_in_heap`]'s).
    #[track_caller]
    pub(crate) fn uav_buffer_in_mapped_heap(
        &self,
        pool: Pool,
        size: u64,
        below: u64,
    ) -> Option<(ID3D12Resource, ID3D12Heap, *mut u8)> {
        if !self.gpu_upload_supported() {
            return None;
        }
        crate::made::at("card buffer", size);
        let heap = self.buffer_heap(pool, size + below, D3D12_HEAP_TYPE_GPU_UPLOAD)?;
        let buffer = self.uav_buffer_from(&heap, below, size)?;
        let mut data = std::ptr::null_mut();
        // Nothing of it is read by the CPU: an empty read range.
        let none_read = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: a live buffer in a heap the CPU may map.
        if let Err(e) = unsafe { buffer.Map(0, Some(&none_read), Some(&mut data)) } {
            tracing::warn!(error = %e, size, "host buffers: a buffer over a mapped heap in the card's memory could not be mapped");
            return None;
        }
        if data.is_null() {
            return None;
        }
        note_buffer("unordered access, over a mapped heap of its own in the card's memory", &buffer, size);
        Some((buffer, heap, data.cast()))
    }

    /// A heap of `size` bytes of buffers only, of heap type `kind`, counted
    /// in `pool` and made resident at an elevated priority.
    fn buffer_heap(&self, pool: Pool, size: u64, kind: D3D12_HEAP_TYPE) -> Option<ID3D12Heap> {
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: size.max(1),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: kind,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { self.device.CreateHeap(&desc, &mut heap) };
        let heap = match made.ok().and(heap) {
            Some(heap) => heap,
            None => {
                tracing::warn!(size, kind = kind.0, "host buffers: no heap in the card's memory for an unordered-access buffer");
                return None;
            }
        };
        crate::hostmem::heap(pool, &heap);
        crate::residency::set_heap(&self.device, &heap, crate::residency::Priority::Elevated);
        Some(heap)
    }

    /// A buffer as [`Host::uav_buffer`]'s of `size` bytes placed at byte
    /// `from` (a multiple of 64 KiB) of `heap`, a heap of
    /// [`Host::uav_buffer_in_heap`]'s: it takes no memory of its own and
    /// shows the heap's bytes from `from` on.
    pub(crate) fn uav_buffer_from(&self, heap: &ID3D12Heap, from: u64, size: u64) -> Option<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation in a live heap.
        let made =
            unsafe { self.device.CreatePlacedResource(heap, from, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) };
        match made {
            Ok(()) => buffer.inspect(|b| {
                if from != 0 {
                    note_buffer("unordered access, placed further in a heap of its own", b, size);
                }
            }),
            Err(e) => {
                tracing::warn!(error = %e, from, size, "host buffers: no unordered-access buffer placed in its heap");
                None
            }
        }
    }
}

/// For adapters without device-removed data (the software one): the last
/// commands each list of the failed submission noted (with
/// `LARP_D3D12_DRED`).
fn last_notes(runs: &[&HostList]) -> String {
    let mut text = String::new();
    for (i, r) in runs.iter().enumerate() {
        let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
        for (n, _) in notes.iter().rev().take(6).rev() {
            text.push_str(&format!("; list {i} of {}, of its {}: {n}", runs.len(), notes.len()));
        }
    }
    text
}

/// Where the faulting address `va` lies against a range `(start, bytes)` a
/// command reads.
fn fault_in(va: u64, (start, bytes): (u64, u64)) -> String {
    let end = start + bytes;
    if va < start {
        format!(" (fault {:#x} below its source)", start - va)
    } else if va < end {
        format!(" (fault at source +{:#x})", va - start)
    } else {
        format!(" (fault {:#x} past its source's end)", va - end)
    }
}

/// The commands that may have been running where a list stopped at
/// command `done`: those between the barriers around it (work between
/// barriers overlaps on the GPU), by kind, and what the markers just
/// before them say (`HostList::note_op`, `HostList::note_program`: with
/// device-removed data on).
fn in_flight(history: &[D3D12_AUTO_BREADCRUMB_OP], markers: &[(u32, String)], done: usize) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER;
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..]
        .iter()
        .position(barrier)
        .map_or(history.len(), |b| (done + b).max(done + 1));
    let mut text = format!(", commands {from}..{to} between its barriers:");
    let mut shown = 0;
    // From just before the command the GPU had not finished: the first
    // twelve after the barrier named draws long done when a list of 79
    // mesh draws stopped at its 45th.
    for i in from.max(done.saturating_sub(4))..to {
        let op = history[i];
        if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER || shown == 12 {
            continue;
        }
        shown += 1;
        let marker = i
            .checked_sub(1)
            .filter(|&m| history[m] == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
            .and_then(|m| markers.iter().find(|(at, _)| *at as usize == m))
            .map_or("no marker", |(_, s)| s.as_str());
        text.push_str(&format!("; command {i} (op {}): {marker}", op.0));
    }
    text
}

pub(crate) fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// What the input side (`larp-hle` gameinput's mouse and keyboard) does
/// with a window message: `Some(result)` when it handled it (the procedure
/// returns that), `None` to go on.
pub type WindowInput = fn(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize>;

static WINDOW_INPUT: std::sync::OnceLock<WindowInput> = std::sync::OnceLock::new();

/// Sets the input side's handler of window messages, once.
pub fn on_window_input(f: WindowInput) {
    let _ = WINDOW_INPUT.set(f);
}

/// What ends the game when the player closes its window: set once by
/// `larp-hle`'s lifecycle, which suspends the title (a second at most) and
/// ends the process.
static WINDOW_CLOSE: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what closing the game's window does, once.
pub fn on_window_close(f: fn()) {
    let _ = WINDOW_CLOSE.set(f);
}

/// The player closed the game's window `hwnd` (the title's or the layer's
/// own): it is hidden at once, so the close shows straight away while the
/// title suspends, and the game ends. Without a lifecycle (a tool's window)
/// the process just exits.
pub fn close_game(hwnd: *mut std::ffi::c_void) {
    // SAFETY: hides a window of this process; any handle is accepted.
    let _ = unsafe { ShowWindow(HWND(hwnd), SW_HIDE) };
    if let Some(backdrop) = backdrop() {
        // SAFETY: our own black window behind a letterboxed picture.
        let _ = unsafe { ShowWindow(backdrop, SW_HIDE) };
    }
    match WINDOW_CLOSE.get() {
        Some(end) => end(),
        None => std::process::exit(0),
    }
}

/// For the procedure of a window (the title's, through `larp-hle`, or
/// ours), after [`alt_enter`]: what the input side made of `message`.
pub fn window_input(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    WINDOW_INPUT.get().and_then(|f| f(hwnd, message, wparam, lparam))
}

/// A window of the given client size, owned by its own message thread.
pub(crate) fn window(width: u32, height: u32) -> windows::core::Result<HWND> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("larp-window".into())
        .spawn(move || {
            let made = make_window(width, height);
            let ok = made.is_ok();
            let _ = sender.send(made.map(|h| h.0 as usize));
            if ok {
                pump();
            }
        })
        .map_err(|_| windows::core::Error::empty())?;
    let hwnd = receiver
        .recv()
        .map_err(|_| windows::core::Error::empty())??;
    Ok(HWND(hwnd as *mut _))
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Alt or F10 alone would open the window's system menu: a modal loop on
    // this thread that holds the picture until a key or click ends it (as
    // the title's window does in larp-hle's lifecycle; upstream #2772).
    const WM_SYSCOMMAND: u32 = 0x0112;
    const SC_KEYMENU: usize = 0xF100;
    if message == WM_SYSCOMMAND && wparam.0 & 0xFFF0 == SC_KEYMENU {
        return LRESULT(0);
    }
    // The player's close (close button, Alt+F4, the taskbar) or a WM_CLOSE
    // from outside (the launcher's Stop, Task Manager) ends the game. This
    // window is the one shown while the title has none, as at the start;
    // passed on, DefWindowProcW destroyed it, the presenter made another and
    // the game went on, so closing the game at the start brought it back.
    if is_close_message(message, wparam.0) {
        close_game(hwnd.0);
        return LRESULT(0);
    }
    if alt_enter(hwnd.0, message, wparam.0, lparam.0) {
        return LRESULT(0);
    }
    if let Some(handled) = window_input(hwnd.0, message, wparam.0, lparam.0) {
        return LRESULT(handled);
    }
    // SAFETY: the default handling for our window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// For the procedure of a window (the title's, through `larp-hle`, or
/// ours), before anything else sees `message`: true if it is Alt+Enter in
/// the window the picture is shown in, which then goes no further. The key
/// switches that window between how it was and a borderless window over
/// its monitor ([`switch_borderless`]), at the picture's aspect with black
/// bars where the monitor's differs ([`fit_borderless`]). The swap chain is
/// not touched: its buffers keep the title's size and stretch to the
/// window, as they do to a window of any size, so neither the copy into
/// them nor frame generation (made for the picture's size) is told
/// anything. The shown window's activation, size, display and monitor
/// changes are followed for a letterboxed window ([`follow_letterbox`]) and
/// go on.
pub fn alt_enter(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    // The start's switch to borderless ([`start_borderless`]), once; or a
    // borderless window fitted again ([`REFIT`]).
    if message != 0 && message == borderless_message() {
        if wparam == REFIT {
            refit_borderless(HWND(hwnd));
            return true;
        }
        let shown = hwnd as usize == SHOWN_IN.load(Ordering::Acquire);
        let framed = WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|w| w.hwnd != hwnd as usize);
        if shown && framed {
            switch_borderless(HWND(hwnd));
        }
        return true;
    }
    if matches!(message, WM_ACTIVATE | WM_SIZE | WM_DISPLAYCHANGE | WM_DPICHANGED | WM_WINDOWPOSCHANGED)
        && hwnd as usize == SHOWN_IN.load(Ordering::Acquire)
    {
        if message == WM_ACTIVATE {
            crate::cardmem::front(wparam & 0xFFFF != 0);
        }
        follow_letterbox(HWND(hwnd), message, wparam);
        return false;
    }
    // Alt held: bit 29 of the key's flags.
    const ALT: isize = 1 << 29;
    // The key was already down: a repeat.
    const REPEAT: isize = 1 << 30;
    const VK_RETURN: usize = 0x0D;
    let enter = match message {
        WM_SYSKEYDOWN => wparam == VK_RETURN,
        // The character the key makes, which the default procedure would
        // turn into the window menu's key.
        WM_SYSCHAR => wparam == usize::from(b'\r'),
        _ => false,
    };
    if !enter || lparam & ALT == 0 || hwnd as usize != SHOWN_IN.load(Ordering::Acquire) {
        return false;
    }
    if message == WM_SYSKEYDOWN && lparam & REPEAT == 0 {
        switch_borderless(HWND(hwnd));
    }
    true
}

/// The window message ([`start_borderless`]) that makes the picture's
/// window cover its monitor at start; 0 if Windows gave none.
fn borderless_message() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    // SAFETY: registers a message name, a plain call.
    *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("larp.borderless")) })
}

/// A picture as large as the monitor its window is on is shown over the
/// whole monitor, without a frame, as Alt+Enter does ([`switch_borderless`]):
/// one pixel of the picture to one of the screen, where a framed window,
/// smaller than the screen, has the system shrink it. Alt+Enter gives the
/// framed window back; `LARP_WINDOW=windowed` keeps it from the start.
/// Posted, for the window's own thread.
fn start_borderless(hwnd: HWND, width: u32, height: u32) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    if std::env::var("LARP_WINDOW").is_ok_and(|v| v.trim().eq_ignore_ascii_case("windowed")) {
        return;
    }
    let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: a query of the monitor a window of this process is on.
    if !unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor) }.as_bool() {
        return;
    }
    let m = monitor.rcMonitor;
    let screen = ((m.right - m.left) as u32, (m.bottom - m.top) as u32);
    let message = borderless_message();
    if screen != (width, height) || message == 0 {
        tracing::info!(
            picture = %format!("{width}x{height}"),
            screen = %format!("{}x{}", screen.0, screen.1),
            "window: framed (the picture is not the screen's size; Alt+Enter covers the screen)"
        );
        return;
    }
    // SAFETY: a message to a window of this process.
    if unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) }.is_ok() {
        tracing::info!(size = %format!("{width}x{height}"), "window: borderless over the screen, one pixel of the picture to one of the screen (Alt+Enter: framed)");
    }
}

/// How a window was before [`switch_borderless`] made it cover its monitor.
struct Windowed {
    hwnd: usize,
    style: isize,
    ex_style: isize,
    placement: WINDOWPLACEMENT,
    /// Fitted inside its monitor with the black backdrop over the rest
    /// ([`fit_borderless`]): topmost while it is the active window.
    letterboxed: bool,
    /// The monitor it was fitted to (`HMONITOR` as a number).
    monitor: isize,
}

// SAFETY: a window's handle as a number and plain values.
unsafe impl Send for Windowed {}

static WINDOWED: Mutex<Option<Windowed>> = Mutex::new(None);

/// Makes `hwnd` a borderless window over the monitor it is on, or, if it
/// is one, puts back its frame, place and size. On the window's thread.
fn switch_borderless(hwnd: HWND) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    // Not held while the window is moved: that sends it messages.
    let was = WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).take();
    // SAFETY: our caller's window, on its own thread; plain calls on it.
    unsafe {
        if let Some(was) = was.filter(|w| w.hwnd == hwnd.0 as usize) {
            hide_backdrop();
            SetWindowLongPtrW(hwnd, GWL_STYLE, was.style);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, was.ex_style);
            let _ = SetWindowPlacement(hwnd, &was.placement);
            // The frame put back is drawn; a letterboxed window was made
            // topmost, which it is no longer.
            let (z_after, z_flags) = if was.letterboxed { (Some(HWND_NOTOPMOST), SET_WINDOW_POS_FLAGS(0)) } else { (None, SWP_NOZORDER) };
            let _ = SetWindowPos(
                hwnd,
                z_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | z_flags,
            );
            tracing::debug!("Alt+Enter: the window is back as it was");
            return;
        }
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetWindowPlacement(hwnd, &mut placement).is_err()
            || !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool()
        {
            tracing::warn!("Alt+Enter: the window's place or its monitor is not known; the window stays as it is");
            return;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let frame = WS_OVERLAPPEDWINDOW.0 as isize;
        let edges = (WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE).0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !frame);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !edges);
        let Some(fit) = fit_borderless(hwnd) else {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);
            tracing::warn!("Alt+Enter: the window's monitor is not known; the window stays as it is");
            return;
        };
        *WINDOWED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Windowed {
            hwnd: hwnd.0 as usize,
            style,
            ex_style,
            placement,
            letterboxed: fit.letterboxed,
            monitor: fit.monitor,
        });
    }
}

/// [`borderless_message`]'s parameter for a borderless window fitted again
/// ([`refit_borderless`]); 0 is the start's switch.
const REFIT: usize = 3;

/// The swap chain's size, `(width << 32) | height` ([`packed_size`]), for
/// the fit of a borderless window ([`fit_borderless`]); 0 before one is made.
static SWAPCHAIN_SIZE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The black window over the monitor behind a letterboxed one
/// ([`ensure_backdrop`]); 0 until one is needed.
static BACKDROP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn packed_size(width: u32, height: u32) -> u64 {
    (u64::from(width) << 32) | u64::from(height)
}

/// Whether two [`packed_size`]s have the same aspect.
fn same_aspect(a: u64, b: u64) -> bool {
    let (aw, ah, bw, bh) = (a >> 32, a & 0xFFFF_FFFF, b >> 32, b & 0xFFFF_FFFF);
    u128::from(aw) * u128::from(bh) == u128::from(ah) * u128::from(bw)
}

/// Where a picture of `sw` x `sh` goes inside a monitor of `mw` x `mh`, kept
/// at its aspect and centred: `(x, y, width, height)` from the monitor's
/// corner. Bars of 1% of the monitor's side or less are not kept (the
/// whole monitor is): stretching that little does not show, and a sliver
/// of 1 to 3 pixels (16:9 on a 1360x768 panel) would only cost the window
/// covering its monitor.
fn fit_aspect(mw: i32, mh: i32, sw: u32, sh: u32) -> (i32, i32, i32, i32) {
    if mw <= 0 || mh <= 0 || sw == 0 || sh == 0 {
        return (0, 0, mw, mh);
    }
    let (mw64, mh64, sw64, sh64) = (i64::from(mw), i64::from(mh), i64::from(sw), i64::from(sh));
    let (lhs, rhs) = (mw64 * sh64, mh64 * sw64);
    if lhs < rhs {
        // Wider than the monitor: bars above and below.
        let fit_h = ((lhs + sw64 / 2) / sw64) as i32;
        if (mh - fit_h) * 100 > mh {
            return (0, (mh - fit_h) / 2, mw, fit_h);
        }
    } else if lhs > rhs {
        // Narrower: bars left and right.
        let fit_w = ((rhs + sh64 / 2) / sh64) as i32;
        if (mw - fit_w) * 100 > mw {
            return ((mw - fit_w) / 2, 0, fit_w, mh);
        }
    }
    (0, 0, mw, mh)
}

/// Whether a borderless window is stretched over its whole monitor
/// whatever the picture's aspect, as before: `LARP_BORDERLESS_STRETCH=1`,
/// or under Wine, where winex11 makes a window full-screen only if it
/// covers its whole monitor.
fn borderless_stretched() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_BORDERLESS_STRETCH").is_ok_and(|v| v.trim() == "1")) || on_wine()
}

/// What [`fit_borderless`] did.
struct Fit {
    letterboxed: bool,
    monitor: isize,
}

/// Sizes the frameless `hwnd` to the picture's aspect inside the monitor it
/// is on, centred ([`fit_aspect`]), with the black backdrop over the rest
/// of the monitor when that leaves bars; `None` if the monitor is not
/// known. A letterboxed window is topmost while it is the active one, so
/// the taskbar stays under the bars, but only if it is the foreground
/// window now: fitted from the background (a resize, a display change),
/// a topmost window would cover the app in use and no deactivation would
/// come to clear it; [`follow_letterbox`] makes it topmost once it is
/// activated. On the window's thread.
fn fit_borderless(hwnd: HWND) -> Option<Fit> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    // SAFETY: our caller's window and our backdrop, on the window's thread.
    unsafe {
        let handle = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(handle, &mut monitor).as_bool() {
            return None;
        }
        let m = monitor.rcMonitor;
        let (mw, mh) = (m.right - m.left, m.bottom - m.top);
        let packed = SWAPCHAIN_SIZE.load(Ordering::Acquire);
        let (x, y, w, h) =
            if borderless_stretched() { (0, 0, mw, mh) } else { fit_aspect(mw, mh, (packed >> 32) as u32, packed as u32) };
        let letterboxed = w < mw || h < mh;
        let foreground = GetForegroundWindow() == hwnd;
        // `HWND_NOTOPMOST` is `HWND_TOP` for a window that is not topmost,
        // and clears it for one a fit again no longer letterboxes.
        let (z_after, z_flags) = match (foreground, letterboxed) {
            (false, _) => (None, SWP_NOZORDER),
            (true, true) => (Some(HWND_TOPMOST), SET_WINDOW_POS_FLAGS(0)),
            (true, false) => (Some(HWND_NOTOPMOST), SET_WINDOW_POS_FLAGS(0)),
        };
        let _ = SetWindowPos(hwnd, z_after, m.left + x, m.top + y, w, h, SWP_NOOWNERZORDER | SWP_FRAMECHANGED | z_flags);
        if letterboxed {
            if let Some(backdrop) = ensure_backdrop() {
                let _ = SetWindowPos(backdrop, Some(hwnd), m.left, m.top, mw, mh, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER);
            }
        } else {
            hide_backdrop();
        }
        tracing::debug!(
            left = m.left + x,
            top = m.top + y,
            width = w,
            height = h,
            letterboxed,
            foreground,
            "Alt+Enter: the window is over its monitor, without a frame (LARP_BORDERLESS_STRETCH=1: stretched over all of it)"
        );
        Some(Fit { letterboxed, monitor: handle.0 as isize })
    }
}

/// Fits a borderless `hwnd` again ([`fit_borderless`]): after the swap
/// chain changed aspect, the display or its scaling changed, or the window
/// landed on another monitor. On the window's thread.
fn refit_borderless(hwnd: HWND) {
    let ours = WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|w| w.hwnd == hwnd.0 as usize);
    // SAFETY: a plain query of our caller's window.
    if !ours || unsafe { IsIconic(hwnd) }.as_bool() {
        return;
    }
    // (Not held while the window is moved: that sends it messages.)
    let Some(fit) = fit_borderless(hwnd) else { return };
    let mut windowed = WINDOWED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = windowed.as_mut().filter(|w| w.hwnd == hwnd.0 as usize) {
        w.letterboxed = fit.letterboxed;
        w.monitor = fit.monitor;
    }
}

/// Asks `hwnd`'s own thread to fit it again ([`refit_borderless`]).
fn post_refit(hwnd: HWND) {
    let message = borderless_message();
    if message != 0 {
        // SAFETY: a message to a window of this process.
        let _ = unsafe { PostMessageW(Some(hwnd), message, WPARAM(REFIT), LPARAM(0)) };
    }
}

/// For the shown window's messages ([`alt_enter`]), while it is borderless:
/// a letterboxed one is topmost while active and its backdrop follows it
/// (shown behind it, hidden while it is minimized), and one whose display,
/// scaling or monitor changed is fitted again. The message goes on.
fn follow_letterbox(hwnd: HWND, message: u32, wparam: usize) {
    let Some((letterboxed, monitor)) = WINDOWED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|w| w.hwnd == hwnd.0 as usize)
        .map(|w| (w.letterboxed, w.monitor))
    else {
        return;
    };
    let z_only = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    // SAFETY: the shown window and the backdrop, on the shown window's
    // thread: their order, visibility and plain queries.
    unsafe {
        match message {
            WM_ACTIVATE if letterboxed => {
                let active = (wparam & 0xFFFF) != WA_INACTIVE as usize;
                let minimized = (wparam >> 16) & 0xFFFF != 0;
                if active {
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, z_only);
                    if !minimized
                        && !IsIconic(hwnd).as_bool()
                        && let Some(backdrop) = backdrop()
                    {
                        let _ = SetWindowPos(backdrop, Some(hwnd), 0, 0, 0, 0, z_only | SWP_SHOWWINDOW);
                    }
                } else {
                    if let Some(backdrop) = backdrop() {
                        let _ = SetWindowPos(backdrop, Some(HWND_NOTOPMOST), 0, 0, 0, 0, z_only);
                    }
                    let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, z_only);
                    if minimized {
                        hide_backdrop();
                    }
                }
            }
            // A minimized game leaves no black monitor behind.
            WM_SIZE if wparam == SIZE_MINIMIZED as usize => hide_backdrop(),
            // Back from minimized: the activation came while it was still
            // minimized, so the backdrop is shown here. Not fitted again:
            // that would size the window and come back through WM_SIZE.
            WM_SIZE if letterboxed => {
                if let Some(backdrop) = backdrop() {
                    let _ = SetWindowPos(backdrop, Some(hwnd), 0, 0, 0, 0, z_only | SWP_SHOWWINDOW);
                }
            }
            // The title's own procedure may still move the window for
            // these: fitted again once it has.
            WM_DISPLAYCHANGE | WM_DPICHANGED => post_refit(hwnd),
            WM_WINDOWPOSCHANGED => {
                use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
                if !IsIconic(hwnd).as_bool() && MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0 as isize != monitor {
                    post_refit(hwnd);
                }
            }
            _ => {}
        }
    }
}

/// The backdrop window, once made.
fn backdrop() -> Option<HWND> {
    let backdrop = BACKDROP.load(Ordering::Acquire);
    (backdrop != 0).then_some(HWND(backdrop as *mut std::ffi::c_void))
}

fn hide_backdrop() {
    if let Some(backdrop) = backdrop() {
        // SAFETY: our own backdrop window.
        let _ = unsafe { ShowWindow(backdrop, SW_HIDE) };
    }
}

/// The backdrop's procedure: a click on the bars activates the game's
/// window, never the backdrop.
extern "system" fn backdrop_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_MOUSEACTIVATE {
        let shown = SHOWN_IN.load(Ordering::Acquire);
        if shown != 0 {
            // SAFETY: our own presentation window.
            let _ = unsafe { SetForegroundWindow(HWND(shown as *mut std::ffi::c_void)) };
        }
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // SAFETY: the default handling for the backdrop.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// The black, never active tool window (no taskbar button) behind a
/// letterboxed window, made on the first need, on the window's thread.
fn ensure_backdrop() -> Option<HWND> {
    if let Some(backdrop) = backdrop() {
        return Some(backdrop);
    }
    use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
    const CLASS: PCWSTR = w!("larp-backdrop");
    // SAFETY: registers our class once and makes a plain popup of it.
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(backdrop_proc),
            hInstance: instance.into(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()?;
        BACKDROP.store(hwnd.0 as usize, Ordering::Release);
        Some(hwnd)
    }
}

fn make_window(width: u32, height: u32) -> windows::core::Result<HWND> {
    const CLASS: PCWSTR = w!("larp");
    // SAFETY: registers our class once and creates a window of it.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("larp"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

fn pump() {
    let mut message = MSG::default();
    // SAFETY: the standard message loop of this thread's window.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
pub(crate) mod wait_test_support;

/// Large late submissions sent in closed groups (upstream PR 3326).
mod meshfeed;
pub(crate) mod sendprep;

/// The fed heap's written ranges scattered by one compute dispatch
/// (`LARP_FEED_SCATTER=1`, off by default).
pub(crate) mod feedscatter;

/// For the memory report (`crate::memreport`): the lengths of the tables.
pub(crate) fn mem_lens(out: &mut Vec<(&'static str, u64)>) {
    use crate::memreport::push;
    push(out, "host_retired", RETIRED.lock().unwrap_or_else(|e| e.into_inner()).len());
    push(out, "host_held_for_lists", held_for_lists() as usize);
    push(out, "host_small_lists", SMALL_LISTS.lock().unwrap_or_else(|e| e.into_inner()).len());
    push(out, "host_copy_lists", COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner()).len());
    push(out, "host_trail", TRAIL.lock().unwrap_or_else(|e| e.into_inner()).len());
    let air = IN_AIR.read().unwrap_or_else(|e| e.into_inner());
    push(out, "host_in_air", air.written.len() + air.by_copy.len());
    out.push(("submissions_started", STARTED.load(Ordering::Relaxed)));
}

#[cfg(test)]
mod sweep_nosettle_tests {
    use std::sync::{Arc, Barrier, Mutex};
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{SWEEP_SETTLE_MS, parse_sweep_settle, should_sweep_before_submit, try_enter_sweep};

    #[test]
    fn sweep_settle_flag_defaults_off_and_honors_one() {
        assert!(!parse_sweep_settle(None));
        assert!(!parse_sweep_settle(Some("")));
        assert!(!parse_sweep_settle(Some("0")));
        assert!(!parse_sweep_settle(Some("false")));
        assert!(parse_sweep_settle(Some("1")));
        assert!(parse_sweep_settle(Some(" 1 ")));
    }

    #[test]
    fn should_sweep_before_submit_respects_interval_and_saturation() {
        assert!(should_sweep_before_submit(false, 0, 0));
        assert!(should_sweep_before_submit(false, 100, 100));
        assert!(!should_sweep_before_submit(true, 100, 100));
        assert!(!should_sweep_before_submit(true, 100 + SWEEP_SETTLE_MS, 100));
        assert!(should_sweep_before_submit(true, 100 + SWEEP_SETTLE_MS + 1, 100));
        assert!(!should_sweep_before_submit(true, u64::MAX, u64::MAX));
    }

    #[test]
    fn sweep_guard_rejects_concurrent_reentry_and_unwinds_cleanly() {
        let flag = AtomicBool::new(false);
        {
            let first = try_enter_sweep(&flag);
            assert!(first.is_some());
            assert!(flag.load(Ordering::Acquire));
            assert!(try_enter_sweep(&flag).is_none());
        }
        assert!(!flag.load(Ordering::Acquire));

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = try_enter_sweep(&flag).expect("flag should be free");
            panic!("simulated panic in sweep");
        }));
        assert!(panicked.is_err());
        assert!(!flag.load(Ordering::Acquire));
        assert!(try_enter_sweep(&flag).is_some());
    }

    #[test]
    fn outside_lock_sweep_does_not_block_concurrent_submit_lock() {
        let submitted = Arc::new(Mutex::new(0u64));
        let sweeping = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let sweeper = {
            let sweeping = Arc::clone(&sweeping);
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                let _guard = try_enter_sweep(&sweeping).expect("first sweeper enters");
                entered.wait();
                release.wait();
            })
        };

        entered.wait();
        // Second submitter sees active sweep, skips non-blocking, and immediately acquires submitted lock.
        assert!(try_enter_sweep(&sweeping).is_none());
        {
            let mut s = submitted.try_lock().expect("submitted lock must not be held by sweeper");
            *s += 1;
        }
        release.wait();
        sweeper.join().unwrap();
        assert_eq!(*submitted.lock().unwrap(), 1);
        assert!(try_enter_sweep(&sweeping).is_some());
    }
}

#[cfg(test)]
mod letterbox_tests {
    use super::{fit_aspect, packed_size, same_aspect};

    #[test]
    fn fit_aspect_letterboxes_and_pillarboxes() {
        assert_eq!(fit_aspect(2560, 1600, 2560, 1440), (0, 80, 2560, 1440));
        assert_eq!(fit_aspect(2560, 1600, 3840, 2160), (0, 80, 2560, 1440));
        assert_eq!(fit_aspect(3440, 1440, 2560, 1440), (440, 0, 2560, 1440));
        assert_eq!(fit_aspect(2560, 1440, 2560, 1440), (0, 0, 2560, 1440));
        assert_eq!(fit_aspect(2560, 1600, 0, 0), (0, 0, 2560, 1600));
        // 4:3 on 16:9, and 16:9 on a portrait monitor.
        assert_eq!(fit_aspect(1920, 1080, 1024, 768), (240, 0, 1440, 1080));
        assert_eq!(fit_aspect(1080, 1920, 1920, 1080), (0, 656, 1080, 608));
    }

    #[test]
    fn fit_aspect_drops_slivers_of_one_percent_or_less() {
        // 16:9 on 1360x768 would leave a 3 px bar; on 1366x768 it fits.
        assert_eq!(fit_aspect(1360, 768, 1920, 1080), (0, 0, 1360, 768));
        assert_eq!(fit_aspect(1366, 768, 1920, 1080), (0, 0, 1366, 768));
        // 16:10 on 16:9 (10% bars) is still pillarboxed.
        assert_eq!(fit_aspect(1920, 1080, 1680, 1050), (96, 0, 1728, 1080));
    }

    #[test]
    fn aspects_compare_by_ratio() {
        assert!(same_aspect(packed_size(1920, 1080), packed_size(2560, 1440)));
        assert!(!same_aspect(packed_size(1920, 1080), packed_size(1920, 1200)));
    }
}

#[cfg(test)]
mod scratch_ladder_tests {
    use super::{SCRATCH_CHUNK, SCRATCH_FIRST, SCRATCH_MIDDLE, SCRATCH_SMALLEST, next_chunk_size};

    /// Without the ladder: 256 KiB first when the ask fits, then 4 MiB. With
    /// it: 64 KiB, 256 KiB, then 4 MiB, each only when the ask fits.
    #[test]
    fn chunk_sizes_step_up() {
        assert_eq!(next_chunk_size(None, 256, false), SCRATCH_FIRST);
        assert_eq!(next_chunk_size(None, SCRATCH_FIRST + 1, false), SCRATCH_MIDDLE);
        assert_eq!(next_chunk_size(Some(SCRATCH_FIRST), 256, false), SCRATCH_MIDDLE);
        assert_eq!(next_chunk_size(Some(SCRATCH_FIRST), SCRATCH_MIDDLE, false), SCRATCH_MIDDLE);
        assert_eq!(next_chunk_size(Some(SCRATCH_FIRST), SCRATCH_MIDDLE + 1, false), SCRATCH_CHUNK);
        assert_eq!(next_chunk_size(Some(SCRATCH_MIDDLE), 256, false), SCRATCH_CHUNK);
        assert_eq!(next_chunk_size(None, SCRATCH_MIDDLE + 256, false), SCRATCH_CHUNK);
        assert_eq!(next_chunk_size(Some(SCRATCH_CHUNK), 256, false), SCRATCH_CHUNK);
        assert_eq!(next_chunk_size(None, 256, true), SCRATCH_SMALLEST);
        assert_eq!(next_chunk_size(None, SCRATCH_SMALLEST + 256, true), SCRATCH_FIRST);
        assert_eq!(next_chunk_size(Some(SCRATCH_SMALLEST), 256, true), SCRATCH_FIRST);
        assert_eq!(next_chunk_size(Some(SCRATCH_SMALLEST), SCRATCH_FIRST + 1, true), SCRATCH_MIDDLE);
        assert_eq!(next_chunk_size(Some(SCRATCH_FIRST), 256, true), SCRATCH_MIDDLE);
        assert_eq!(next_chunk_size(Some(SCRATCH_MIDDLE), 256, true), SCRATCH_CHUNK);
    }
}

#[cfg(test)]
mod words_tests {
    use super::{WORDS_AT, Words};

    /// Words put one after another lie where they were said to once the room is out, each at 64
    /// bytes, and nothing is written past the room.
    #[test]
    fn words_put_together_lie_where_they_were_said_to() {
        let mut memory = vec![0xEEEE_EEEEu32; 80];
        let mut words = Words::default();
        assert_eq!(words.fits(1, 0), None, "no room taken");
        (words.to, words.room) = (memory.as_mut_ptr() as usize, 64);
        let mut put = Vec::new();
        for (i, n) in [3usize, 16, 17, 1].into_iter().enumerate() {
            let these: Vec<u32> = (0..n as u32).map(|k| (i as u32 + 1) << 16 | k).collect();
            match words.fits(n, 0) {
                Some(at) => {
                    assert_eq!(at % WORDS_AT, 0);
                    words.add(at, &these);
                    put.push((at, these));
                }
                None => assert_eq!(i, 3, "the first three fill 49 of the 64 words"),
            }
        }
        assert_eq!(put.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 16, 32]);
        assert!(memory.iter().all(|&w| w == 0xEEEE_EEEE), "nothing goes out before the room does");
        words.out();
        for (at, these) in put {
            assert_eq!(memory[at..at + these.len()], these);
        }
        assert!(memory[49..].iter().all(|&w| w == 0xEEEE_EEEE));
        // Out once: the room is another's from here.
        assert_eq!(words.fits(1, 0), None);
        memory.fill(7);
        words.out();
        assert!(memory.iter().all(|&w| w == 7));
    }

    /// A room in a chunk the list's scratch memory has gone on from takes no more words.
    #[test]
    fn a_room_in_a_chunk_left_behind_is_full() {
        let mut memory = vec![7u32; 64];
        let mut words = Words::default();
        (words.to, words.room, words.turn) = (memory.as_mut_ptr() as usize, 64, 3);
        assert_eq!(words.fits(4, 3), Some(0));
        words.add(0, &[1, 2, 3, 4]);
        assert_eq!(words.fits(4, 3), Some(16));
        assert_eq!(words.fits(4, 4), None);
        words.out();
        assert_eq!(memory[..5], [1, 2, 3, 4, 7]);
    }

    #[test]
    fn words_of_a_list_given_back_go_nowhere() {
        let mut memory = vec![7u32; 16];
        let mut words = Words::default();
        (words.to, words.room) = (memory.as_mut_ptr() as usize, 16);
        words.add(0, &[1, 2, 3]);
        words.forget();
        words.out();
        assert!(memory.iter().all(|&w| w == 7));
    }
}

#[cfg(test)]
mod keep_busy_tests {
    use super::{FastSet, KEEP_BUSY_BYTES, KEEP_BYTES, Reuse, keeps_with};

    #[test]
    fn small_containers_are_kept_as_before_either_way() {
        for busy in [false, true] {
            assert!(keeps_with(0, 0, busy));
            assert!(keeps_with(KEEP_BYTES, 0, busy));
        }
    }

    #[test]
    fn large_containers_are_kept_only_when_busy_and_well_used() {
        let big = KEEP_BYTES * 2;
        // The old rule: past the bound, let go.
        assert!(!keeps_with(big, big, false));
        // The new rule: kept when a quarter or more was used, up to the cap.
        assert!(keeps_with(big, big / 4, true));
        assert!(!keeps_with(big, big / 4 - 1, true));
        assert!(!keeps_with(KEEP_BUSY_BYTES + 1, KEEP_BUSY_BYTES, true));
        assert!(keeps_with(KEEP_BUSY_BYTES, KEEP_BUSY_BYTES, true));
    }

    #[test]
    fn a_reused_container_is_empty_and_keeps_room_for_the_next_frame() {
        // A steady load of 6,100 asks of 24-byte keys / 48-byte steps.
        let mut steps: Vec<[u64; 6]> = Vec::new();
        let mut keys: FastSet<(usize, usize, usize)> = Default::default();
        for frame in 0..3 {
            for i in 0..6_100usize {
                steps.push([i as u64; 6]);
                keys.insert((i, i + 1, frame));
            }
            assert_eq!(steps.len(), 6_100);
            assert_eq!(keys.len(), 6_100);
            let (steps_cap, keys_cap) = (steps.capacity(), keys.capacity());
            steps.reuse();
            keys.reuse();
            assert!(steps.is_empty() && keys.is_empty());
            // Whether it is kept follows the rule, whichever way the switch is.
            let wants = |cap: usize| keeps_with(cap, 6_100 * 48, super::keep_busy());
            assert_eq!(steps.capacity() > 0, wants(steps_cap * 48));
            assert_eq!(keys.capacity() > 0, wants(keys_cap * 24));
        }
    }

    #[test]
    fn a_container_that_was_barely_used_is_let_go() {
        let mut v: Vec<[u64; 8]> = Vec::with_capacity(KEEP_BYTES / 64 * 2);
        v.push([0; 8]);
        v.reuse();
        assert_eq!(v.capacity(), 0);
    }
}

#[cfg(test)]
mod thread_priority_tests {
    use super::parse_thread_priority_delta;

    #[test]
    fn parses_valid_priority_deltas_and_rejects_others() {
        assert_eq!(parse_thread_priority_delta(None), None);
        assert_eq!(parse_thread_priority_delta(Some("")), None);
        assert_eq!(parse_thread_priority_delta(Some("abc")), None);
        assert_eq!(parse_thread_priority_delta(Some("-3")), None);
        assert_eq!(parse_thread_priority_delta(Some("3")), None);
        assert_eq!(parse_thread_priority_delta(Some("14")), None);
        assert_eq!(parse_thread_priority_delta(Some("15")), Some(15));
        assert_eq!(parse_thread_priority_delta(Some("-2")), Some(-2));
        assert_eq!(parse_thread_priority_delta(Some("0")), Some(0));
        assert_eq!(parse_thread_priority_delta(Some(" 1 ")), Some(1));
        assert_eq!(parse_thread_priority_delta(Some("2")), Some(2));
    }
}

#[cfg(test)]
mod release_bg_tests {
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread::ThreadId;

    use super::ReleaseBg;

    struct DropOnThread {
        dropped_on: Arc<Mutex<Vec<ThreadId>>>,
    }

    impl Drop for DropOnThread {
        fn drop(&mut self) {
            self.dropped_on.lock().unwrap().push(std::thread::current().id());
        }
    }

    #[test]
    fn drops_items_off_caller_thread() {
        let worker = ReleaseBg::start(8).expect("larp-release-bg thread spawns");
        let caller = std::thread::current().id();
        let dropped_on = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..4 {
            assert!(worker.send_or_drop(DropOnThread { dropped_on: dropped_on.clone() }));
        }
        worker.flush();
        let ids = dropped_on.lock().unwrap();
        assert_eq!(ids.len(), 4);
        assert!(ids.iter().all(|&id| id != caller), "all batches must drop on larp-release-bg");
    }

    #[test]
    fn backpressure_drops_overflow_inline_and_drains_cleanly_on_drop() {
        struct GateDrop {
            entered: Arc<Barrier>,
            release: Arc<Barrier>,
            dropped_on: Arc<Mutex<Vec<ThreadId>>>,
        }
        impl Drop for GateDrop {
            fn drop(&mut self) {
                self.entered.wait();
                self.release.wait();
                self.dropped_on.lock().unwrap().push(std::thread::current().id());
            }
        }

        let worker = ReleaseBg::start(1).expect("larp-release-bg thread spawns");
        let caller = std::thread::current().id();
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let dropped_on = Arc::new(Mutex::new(Vec::new()));

        // Item 1 blocks the worker inside Drop.
        assert!(worker.send_or_drop(GateDrop {
            entered: entered.clone(),
            release: release.clone(),
            dropped_on: dropped_on.clone(),
        }));
        entered.wait();

        // Item 2 fills the 1-slot bounded channel.
        let queued = Arc::new(Mutex::new(Vec::new()));
        assert!(worker.send_or_drop(DropOnThread { dropped_on: queued.clone() }));

        // Item 3 hits backpressure and must drop inline on the caller thread without blocking.
        let overflow = Arc::new(Mutex::new(Vec::new()));
        assert!(!worker.send_or_drop(DropOnThread { dropped_on: overflow.clone() }));
        assert_eq!(overflow.lock().unwrap().as_slice(), &[caller]);

        // Unblock worker and drop `worker` to verify graceful drain on shutdown.
        release.wait();
        drop(worker);
        assert_eq!(dropped_on.lock().unwrap().len(), 1);
        assert_ne!(dropped_on.lock().unwrap()[0], caller);
        assert_eq!(queued.lock().unwrap().len(), 1);
        assert_ne!(queued.lock().unwrap()[0], caller);
    }
}
