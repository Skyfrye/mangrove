//! Compiled host pipelines kept on disk, one cached blob each.
//!
//! Each host pipeline's own cache, `GetCachedBlob`, is kept in a file of
//! its own, named by a hash of all that its host description holds
//! ([`name`]: kind, root signature, the translated shaders' code, which
//! changes when a translation does, and the graphics state), and handed
//! back at creation as `D3D12_CACHED_PIPELINE_STATE`. A pipeline is
//! written once, when it is made, and nothing written is written again.
//!
//! The host's pipeline library, which this replaced, is written whole at
//! every save: 5.35 GB with the pipelines of earlier translations in it,
//! over 79 s under Proton, and a run that ended before a save did lost all
//! it had compiled (two runs compiled the same 2,500 one after
//! the other).
//!
//! - An entry is `blobs/<first two hex digits>/<the rest>` beside the
//!   library's file: a header of ours (a tag, the blob's length and a hash
//!   of it), then the host's blob. A file that is short, of another tag or
//!   whose hash does not match is counted as damaged and taken as absent.
//! - Entries are written once, by one writer thread below normal priority
//!   fed by a channel, to a temporary name and renamed when complete: a
//!   file under an entry's name is always whole. The one lock shared with
//!   creation is the map of blobs still queued, held for a lookup, an
//!   insert or a removal and never over a disk call. What the queue holds
//!   when the process is killed is lost and compiled again by the next run.
//! - The host refuses a blob of another adapter, driver or vkd3d-proton
//!   build (`D3D12_ERROR_ADAPTER_NOT_FOUND`, `D3D12_ERROR_DRIVER_VERSION_MISMATCH`,
//!   also for a blob it finds damaged) or of another description
//!   (`E_INVALIDARG`): vkd3d-proton's `d3d12_cached_pipeline_state_validate`.
//!   The pipeline is then created without it, the code counted, and the
//!   entry replaced.
//!   Under vkd3d-proton each such host has a folder of its own
//!   ([`vkd3d_host`]), so only a blob it finds damaged is refused there.
//! - Under vkd3d-proton a pipeline made without a library has a
//!   `VkPipelineCache` of its own, and its blob holds that cache's data and
//!   the pipeline's SPIR-V, while vkd3d-proton keeps no cache of its own
//!   ([`prepare_host`]); with its own cache a blob holds no driver data.
//! - The list of the title's creations (`created`) is appended to by the
//!   writer (at most every 20 s, from the sweep), and at the end.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
};
use windows::core::{Error, HRESULT};

/// The cache's folder for pipelines: the entries in `blobs/` under it, the
/// lists of the title's creations (`super::created`) beside them.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps compiled pipelines and the lists of the title's creations in
/// `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder they are kept in, if any.
pub(crate) fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

/// The entries' folder: one of its own with the GPU capture library in
/// the process, which the host takes no other run's pipelines with
/// (`crate::pix`), and under vkd3d-proton one for each host the blobs are
/// made for ([`vkd3d_host`]).
fn entries() -> Option<PathBuf> {
    static ENTRIES: OnceLock<PathBuf> = OnceLock::new();
    let dir = DIR.get()?;
    Some(
        ENTRIES
            .get_or_init(|| {
                if crate::pix::capturing() {
                    dir.join("blobs-pix")
                } else if let Some(host) = vkd3d_host() {
                    dir.join(format!("blobs-{host}"))
                } else {
                    dir.join("blobs")
                }
            })
            .clone(),
    )
}

/// The entries' folder ([`entries`]), for `super::names`.
pub(crate) fn entries_dir() -> Option<PathBuf> {
    entries()
}

/// Whether the entry named `name` is still queued for the writer.
pub(crate) fn queued(name: &str) -> bool {
    QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|q| q.contains_key(name))
}

/// Under vkd3d-proton, what it takes a cached blob by, as 16 hex digits:
/// a hash of the blob header's version, vendor and device, its build, its
/// shader interface key and the driver's cache UUID
/// (`struct vkd3d_pipeline_blob`, `d3d12_cached_pipeline_state_validate`:
/// a blob that differs in one of them is refused), read from the blob of
/// a pipeline of our own (`crate::indirect::own_pipeline`). `None` on
/// Windows, where a blob's layout is the driver's own, and if that
/// pipeline or its blob is not to be had.
///
/// The entries of each such host are in a folder of their own, so a run
/// of one neither is refused the other's nor writes its own over them:
/// the interface key differs by `VKD3D_CONFIG` (`fault`,
/// `descriptor_qa_checks`) and by the extensions left to vkd3d-proton
/// (`VKD3D_DISABLE_EXTENSIONS`), the UUID by driver version. In one folder,
/// 818 compute pipelines of one run were refused the blobs an earlier run
/// of another interface key had written under their names, and compiled
/// for 5 s each at the load.
fn vkd3d_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        if !crate::host::on_wine() {
            return None;
        }
        let Some(pso) = crate::indirect::own_pipeline() else {
            tracing::warn!("pipeline blobs: no pipeline of ours to read the host from, the entries are in `blobs`");
            return None;
        };
        // SAFETY: a live pipeline; the header is copied out before the blob is let go.
        let header = unsafe { pso.GetCachedBlob() }.ok().and_then(|blob| {
            // SAFETY: the blob's own bytes, alive until it is released.
            let bytes =
                unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
            // Version, vendor, device (12 bytes), a checksum of the
            // contents (4), then build, interface key and UUID (32).
            (bytes.len() >= 48).then(|| [&bytes[..12], &bytes[16..48]].concat())
        });
        let Some(header) = header else {
            tracing::warn!("pipeline blobs: no cached blob of our own pipeline to read the host from, the entries are in `blobs`");
            return None;
        };
        // FNV-1a, 64 bits.
        let hash = header.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let word = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap_or_default());
        let host = format!("{hash:016x}");
        tracing::info!(
            folder = %format!("blobs-{host}"),
            build = %format!("{:x}", word(12)),
            interface_key = %format!("{:x}", word(20)),
            cache_uuid = %header[28..44].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "pipeline blobs: this host's entries (vkd3d-proton's build, its shader interface key and the driver's cache UUID)"
        );
        Some(host)
    })
    .as_deref()
}

/// Appends the title's creations the list on disk lacks
/// (`super::created::save`), and says so.
pub(crate) fn save_created() {
    super::names::save();
    match super::created::save() {
        Some(Ok((new, listed))) if new > 0 => {
            tracing::debug!(new, listed, "pipeline creations: listed for the next start")
        }
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline creations: the list for the next start is not saved"),
        _ => {}
    }
    static SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    match super::drawn::save() {
        Some(Ok((keys, compacted))) => {
            if !SAVED.swap(true, Relaxed) || compacted {
                tracing::info!(
                    keys,
                    compacted,
                    "drawn pipelines: the counts of this run's draws are saved for the next start (said at the \
                     first save and when the file is compacted)"
                )
            }
        }
        Some(Err(e)) => tracing::warn!(error = %e, "drawn pipelines: the list for the next start is not saved"),
        None => {}
    }
}

/// The option of vkd3d-proton's `VKD3D_CONFIG` that has it keep compiled
/// pipelines in the application's library.
const APP_CACHE: &str = "pipeline_library_app_cache";

/// Called before the host device is made: under Wine (vkd3d-proton), with
/// pipelines kept on disk, asks vkd3d-proton to keep no cache of its own,
/// so that a pipeline's cached blob holds what it is made from.
///
/// vkd3d-proton keeps a shader cache of its own (`vkd3d-proton.cache` in
/// the working folder) and then gives the application a library of names
/// only: it enforces `global_pipeline_cache` (`device_workarounds.c`,
/// "shader_cache is used, global_pipeline_cache is enforced"), with which
/// `CreatePipelineLibrary` stores neither the SPIR-V nor the driver's
/// compiled pipeline (`d3d12_device_CreatePipelineLibrary`). Its own cache
/// on an NVIDIA card holds shader module identifiers only (2,407 entries of
/// 200 bytes in one), which answer only while the driver's cache
/// still has the pipeline; else the DXIL is converted and compiled again.
/// Measured offline under Proton on the RTX 5090 with the driver's cache
/// off, 11 compute pipelines, made by one process and loaded by the next:
/// as before, a library of 1,816 bytes and every load as slow as a compile
/// (1.7-2.6 s for the 300 KB programs); with this option, 4.2 MB and each
/// load 1-23 ms. A pipeline made without a library then has a
/// `VkPipelineCache` of its own, and its cached blob holds that cache's
/// data and the pipeline's SPIR-V (`vkd3d_serialize_pipeline_state`).
/// vkd3d-proton reads `VKD3D_CONFIG` once, when the first
/// device is made, from this process's environment.
pub(crate) fn prepare_host() {
    if DIR.get().is_none() || !crate::host::on_wine() {
        return;
    }
    let config = std::env::var("VKD3D_CONFIG").unwrap_or_default();
    if config.split([',', ';']).any(|o| o.trim() == APP_CACHE) {
        return;
    }
    let config = if config.trim().is_empty() { APP_CACHE.to_owned() } else { format!("{config},{APP_CACHE}") };
    // SAFETY: on Windows the standard library sets the variable under its
    // own lock with SetEnvironmentVariableW, which is safe to call while
    // other threads run; nothing holds a pointer into the environment.
    unsafe { std::env::set_var("VKD3D_CONFIG", &config) };
    tracing::info!(
        config,
        "vkd3d-proton: keeps compiled pipelines in their cached blobs, not in a cache of its own"
    );
}

/// Host pipelines made, and created from their blobs, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);

/// The pipeline creations running now: thread, what (load, make), the
/// pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Names the pipeline this thread makes next: its shaders.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// The pipeline this thread is making ([`label`]).
fn label_now() -> String {
    LABEL.with(|l| l.borrow().clone())
}

/// A creation of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64, #[allow(dead_code)] larp_tracy::Zone);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    let zone = larp_tracy::Zone::at(match what {
        "load" => larp_tracy::location!("pipeline: load"),
        _ => larp_tracy::location!("pipeline: create"),
    });
    zone.text(format_args!("{label}"));
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since, zone)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// The host pipelines created in the last [`RECENT_MS`] (at most
/// [`RECENT_MOST`]): when (ms of `crate::host::now_ms`), kind, from a blob
/// or compiled, blob KB, ms taken, name; named at a removal
/// ([`recent_note`], BACKLOG 1r: a driver heap filling shows as creations
/// just before it).
static RECENT: std::sync::Mutex<std::collections::VecDeque<(u64, usize, bool, u32, u32, String)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
const RECENT_MS: u64 = 60_000;
const RECENT_MOST: usize = 512;

fn note_recent(kind: usize, loaded: bool, blob: usize, took: Duration, name: &str) {
    let now = crate::host::now_ms();
    let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    while recent.front().is_some_and(|r| r.0 + RECENT_MS < now) || recent.len() >= RECENT_MOST {
        recent.pop_front();
    }
    recent.push_back((now, kind, loaded, (blob / 1024) as u32, took.as_millis() as u32, name.to_owned()));
}

/// For the report when the host device is removed: the host pipelines
/// created in the last 60 s, newest first, each named (the first 60).
pub(crate) fn recent_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_ms();
    let recent = match RECENT.try_lock() {
        Ok(r) => r,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return "pipelines created in the last 60 s: not read (held)".to_owned(),
    };
    let last: Vec<_> = recent.iter().rev().filter(|r| r.0 + RECENT_MS >= now).collect();
    let kb: u64 = last.iter().map(|r| u64::from(r.3)).sum();
    let mut text = format!(
        "pipelines created in the last 60 s: {} ({} from blobs, {:.1} MB of blobs){}",
        last.len(),
        last.iter().filter(|r| r.2).count(),
        kb as f64 / 1024.0,
        if last.len() == RECENT_MOST { ", at least: the list keeps 512" } else { "" }
    );
    for r in last.iter().take(60) {
        let _ = write!(
            text,
            "\n  {:.1} s before: {} {} {} KB, {} ms: {}",
            now.saturating_sub(r.0) as f64 / 1000.0,
            KINDS.get(r.1).unwrap_or(&"?"),
            if r.2 { "from its blob" } else { "compiled" },
            r.3,
            r.4,
            r.5
        );
    }
    text
}

/// For the report when the host device is removed: the pipeline creations
/// running at that moment.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipelines: ");
    let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    if calls.is_empty() {
        text.push_str("no creation running");
    }
    for (i, (thread, what, name, since)) in calls.iter().enumerate() {
        let _ = write!(
            text,
            "{}{what} of {name} running for {:.1} ms on thread {thread}",
            if i == 0 { "" } else { ", " },
            now.saturating_sub(*since) as f64 / 1000.0
        );
    }
    text
}

/// A pipeline's name on disk: the hash of what its host
/// description holds.
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex()[..32].to_owned()
}

/// The entry's file for the pipeline named `name` ([`name`], 32 hex
/// digits).
fn path_of(dir: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    dir.join(&name[..split]).join(&name[split..])
}

/// An entry's header: [`TAG`], the blob's length (u64, little-endian) and
/// the first 16 bytes of its blake3 hash; the blob follows.
const TAG: &[u8; 8] = b"VICBLOB1";
pub(crate) const HEADER: usize = 8 + 8 + 16;

fn header(blob: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(blob.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(blob).as_bytes()[..16]);
    header
}

thread_local! {
    /// This thread makes a pipeline only for its blob ([`unless_on_disk`]),
    /// and whether [`pipeline`] passed one over because it had one.
    static WARMING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// `make`'s result and whether it was passed over: with `warming`, a
/// graphics or mesh pipeline [`pipeline`] is asked for on this thread
/// meanwhile is not created if its entry is on disk or queued for the
/// writer ([`on_disk`]); `make` then sees the creation fail, and says
/// nothing of it ([`passed_over`]). For a pipeline made at the menu for
/// its blob alone (`super::make`): at a start after the first, every one.
pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, bool) {
    /// Leaves the thread not warming however `make` ends: one left warming by a
    /// panic would pass over the next pipeline it makes for a draw. (Ported from
    /// ka1qux/clancy-larp 13ba01b8.)
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            WARMING.set((false, false));
        }
    }
    WARMING.set((warming, false));
    reset_outcome();
    let done = Done;
    let made = make();
    let (_, passed) = WARMING.get();
    drop(done);
    (made, passed)
}

thread_local! {
    /// What [`pipeline`] last did on this thread since [`unless_on_disk`]:
    /// the bytes of the blob the pipeline was created with or gave, and
    /// whether the host refused its creation.
    static MADE_NOTE: std::cell::Cell<(u64, bool)> = const { std::cell::Cell::new((0, false)) };
}

/// The bytes of the blob of the pipeline made in the last
/// [`unless_on_disk`] on this thread, and whether the host refused a
/// creation in it (not a translation's failure, which is refused before).
pub(crate) fn made_note() -> (u64, bool) {
    MADE_NOTE.get()
}

/// What [`pipeline`] last did on this thread ([`outcome`]).
pub(crate) const HOW_NONE: u8 = 0;
/// Not created: its entry is on disk or queued ([`unless_on_disk`]).
pub(crate) const HOW_PASSED: u8 = 1;
/// Created from its blob.
pub(crate) const HOW_LOADED: u8 = 2;
/// Made without a blob: none on disk, a damaged one, one the host refused.
pub(crate) const HOW_NO_ENTRY: u8 = 3;
pub(crate) const HOW_DAMAGED: u8 = 4;
pub(crate) const HOW_REFUSED: u8 = 5;
/// The host refused to make it.
pub(crate) const HOW_FAILED: u8 = 6;

/// [`HOW_NONE`] and the others, as said in lines.
pub(crate) fn how_text(how: u8) -> &'static str {
    match how {
        HOW_PASSED => "passed over, its blob on disk",
        HOW_LOADED => "created from its blob",
        HOW_NO_ENTRY => "compiled, no blob on disk",
        HOW_DAMAGED => "compiled, its blob damaged",
        HOW_REFUSED => "compiled, its blob refused by the host",
        HOW_FAILED => "refused by the host",
        _ => "not made (no translation, or no host pipeline for it)",
    }
}

thread_local! {
    /// What [`pipeline`] last did on this thread, and the name of the entry
    /// the pipeline has on disk or queued then, if any ([`outcome`]).
    static HOW: std::cell::Cell<u8> = const { std::cell::Cell::new(HOW_NONE) };
    static NAME: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Forgets what [`pipeline`] did on this thread ([`outcome`]).
pub(crate) fn reset_outcome() {
    MADE_NOTE.set((0, false));
    HOW.set(HOW_NONE);
    NAME.with(|n| *n.borrow_mut() = None);
}

/// What [`pipeline`] did on this thread since [`reset_outcome`] (or
/// [`unless_on_disk`]): [`HOW_PASSED`] and the others, and the name the
/// pipeline's entry has on disk or in the writer's queue (none if it has
/// no entry: the host gave no blob, or refused the pipeline).
pub(crate) fn outcome() -> (u8, Option<String>) {
    (HOW.get(), NAME.with(|n| n.borrow().clone()))
}

fn noted(how: u8, name: Option<&str>) {
    HOW.set(how);
    NAME.with(|n| *n.borrow_mut() = name.map(str::to_owned));
}

/// Whether [`pipeline`] passed over the creation it was last asked for on
/// this thread ([`unless_on_disk`]): not a failure, and not to be tried
/// another way.
pub(crate) fn passed_over() -> bool {
    WARMING.get().1
}

/// Whether the entry named `name` is queued for the writer or on disk at
/// its full header's length (a damaged one is found when it is read).
fn on_disk(name: &str) -> bool {
    if QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|q| q.contains_key(name)) {
        return true;
    }
    entries().is_some_and(|dir| std::fs::metadata(path_of(&dir, name)).is_ok_and(|m| m.len() > HEADER as u64))
}

/// What [`read`] found for a pipeline.
enum Found {
    /// The host's blob.
    Blob(Arc<[u8]>),
    /// No entry.
    Absent,
    /// An entry that is short, of another tag or whose hash does not match.
    Damaged,
}

/// The entry named `name`: still in the writer's queue, or on disk.
fn read(name: &str) -> Found {
    if let Some(blob) = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|q| q.get(name)) {
        return Found::Blob(blob.clone());
    }
    let Some(dir) = entries() else { return Found::Absent };
    let _zone = larp_tracy::zone!("pipeline blob: read");
    let began = Instant::now();
    let bytes = std::fs::read(path_of(&dir, name));
    let found = match bytes {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
        Err(_) => Found::Damaged,
        Ok(bytes) => {
            let whole = bytes.len() >= HEADER
                && &bytes[..8] == TAG
                && u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default()) == (bytes.len() - HEADER) as u64
                && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16];
            if whole { Found::Blob(Arc::from(&bytes[HEADER..])) } else { Found::Damaged }
        }
    };
    COUNTS.read.add(began.elapsed());
    found
}

/// A time measured many times: how many, the total and the longest, in
/// microseconds.
struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(us, Relaxed);
        self.0[2].fetch_max(us, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    /// "<n> in <total> ms, longest <longest> ms".
    fn text(&self) -> String {
        let ms = |i: usize| self.0[i].load(Relaxed) as f64 / 1e3;
        format!("{} in {:.1} ms, longest {:.1} ms", self.n(), ms(1), ms(2))
    }
}

/// The kinds of pipeline [`pipeline`] is given.
const KINDS: [&str; 3] = ["compute", "graphics", "mesh"];

struct Counts {
    /// Pipelines whose entry was not on disk, was damaged, or was refused
    /// by the host (and created without it).
    absent: AtomicU64,
    damaged: AtomicU64,
    /// Entries written, and their bytes (header included); writes that
    /// failed; `GetCachedBlob` calls that failed.
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    blob_failed: AtomicU64,
    /// Entries in the writer's queue now, and the most at once.
    queue: AtomicU64,
    queue_peak: AtomicU64,
    write: Timed,
    get_blob: Timed,
    read: Timed,
    /// Creation by kind ([`KINDS`]): with a blob (accepted), and without.
    with_blob: [Timed; 3],
    without: [Timed; 3],
    /// The bytes of the blobs pipelines were created with, by kind: what a
    /// pipeline kept alive holds on the host's side is about its blob.
    blob_bytes: [AtomicU64; 3],
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    blob_failed: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    write: Timed::new(),
    get_blob: Timed::new(),
    read: Timed::new(),
    with_blob: [const { Timed::new() }; 3],
    without: [const { Timed::new() }; 3],
    blob_bytes: [const { AtomicU64::new(0) }; 3],
};

/// Blobs the host refused at creation, by result code.
static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

/// Pipelines not created because their entry was there ([`unless_on_disk`]).
pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

/// The upper ends of the buckets of creation times ([`TIMES`]), in ms; the
/// last bucket is from 2 s on.
const EDGES_MS: [u64; 11] = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000];
const BUCKETS: usize = EDGES_MS.len() + 1;
const BUCKET_NAMES: &str = "<1 1-2 2-5 5-10 10-20 20-50 50-100 100-200 200-500 500-1000 1000-2000 >=2000";
type Histogram = [AtomicU64; BUCKETS];
/// The upper ends of the blob sizes [`Times::by_size`] is kept by, in KB.
const SIZE_EDGES_KB: [u64; 4] = [32, 128, 512, 2048];

/// Every host creation's time, by bucket ([`EDGES_MS`]), said in an info
/// line ([`say_times`]): to tell what makes some creations from a blob slow
/// (a run on the RTX 5080: 145 to 1,028 ms each for some, all mesh
/// pipelines, on the draw path; a tester's laptop: 7 makes took 35 s of
/// waits in one freeze of 11.8 s), whether the driver compiles again
/// (its own cache, `DXCache`, said with them: [`driver_cache`]), other
/// creations under way at once, or the blob's size.
struct Times {
    /// From a blob, by kind ([`KINDS`]): begun with no other creation under
    /// way ([`CREATING`]), and with some.
    loads: [[Histogram; 2]; 3],
    /// Without a blob (none on disk, damaged, refused), by kind.
    compiles: [Histogram; 3],
    /// Those a draw or dispatch had asked for when they began
    /// ([`set_asked`]): from a blob, and without.
    asked: [Histogram; 2],
    /// From a blob, by the blob's size ([`SIZE_EDGES_KB`]): how many, their
    /// µs, and how many took 100 ms or more.
    by_size: [[AtomicU64; 3]; SIZE_EDGES_KB.len() + 1],
}

static TIMES: Times = Times {
    loads: [const { [const { [const { AtomicU64::new(0) }; BUCKETS] }; 2] }; 3],
    compiles: [const { [const { AtomicU64::new(0) }; BUCKETS] }; 3],
    asked: [const { [const { AtomicU64::new(0) }; BUCKETS] }; 2],
    by_size: [const { [const { AtomicU64::new(0) }; 3] }; SIZE_EDGES_KB.len() + 1],
};

/// Host creations under way now, from a blob or not.
static CREATING: AtomicU64 = AtomicU64::new(0);

/// Creations of 100 ms or more said one by one ([`time_creation`]).
static SLOW_SAID: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The pipeline this thread creates next was asked for by a draw or
    /// dispatch ([`set_asked`]); this thread's creations are a probe's,
    /// not counted ([`set_probing`]).
    static ASKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PROBING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a draw or dispatch asked for the pipeline this thread creates
/// next (`super::make`), for [`TIMES`].
pub(crate) fn set_asked(asked: bool) {
    ASKED.set(asked);
}

/// This thread's creations from now on are a probe's (`super::make`'s
/// `probe`): timed by the probe, not counted in [`TIMES`].
pub(crate) fn set_probing(on: bool) {
    PROBING.set(on);
}

/// The bucket of `took` ([`EDGES_MS`]).
fn bucket(took: Duration) -> usize {
    let us = took.as_micros() as u64;
    EDGES_MS.iter().position(|&e| us < e * 1000).unwrap_or(EDGES_MS.len())
}

/// Counts a host creation of `kind` that took `took`: from a blob of
/// `blob` bytes, or compiled (`blob` 0), begun with `others` other
/// creations under way. One of 100 ms or more from a blob, or one a draw
/// waited for, is said in a line (the first 300).
fn time_creation(kind: usize, loaded: bool, blob: usize, others: u64, took: Duration, name: &str) {
    note_recent(kind, loaded, blob, took, name);
    if PROBING.get() {
        return;
    }
    let b = bucket(took);
    let asked = ASKED.get();
    if loaded {
        TIMES.loads[kind][usize::from(others > 0)][b].fetch_add(1, Relaxed);
        let s = SIZE_EDGES_KB.iter().position(|&e| (blob as u64) < e * 1024).unwrap_or(SIZE_EDGES_KB.len());
        TIMES.by_size[s][0].fetch_add(1, Relaxed);
        TIMES.by_size[s][1].fetch_add(took.as_micros() as u64, Relaxed);
        TIMES.by_size[s][2].fetch_add(u64::from(took >= Duration::from_millis(100)), Relaxed);
    } else {
        TIMES.compiles[kind][b].fetch_add(1, Relaxed);
    }
    if asked {
        TIMES.asked[usize::from(!loaded)][b].fetch_add(1, Relaxed);
    }
    if took >= Duration::from_millis(100) && (loaded || asked) && SLOW_SAID.fetch_add(1, Relaxed) < 300 {
        tracing::info!(
            how = if loaded { "from its blob" } else { "compiled" },
            kind = KINDS[kind],
            ms = took.as_millis() as u64,
            blob_kb = blob / 1024,
            other_creations_under_way = others,
            asked_by_a_draw = asked,
            thread = %std::thread::current().name().unwrap_or("title"),
            name,
            shaders = %label_now(),
            "pipeline blobs: a host creation took 100 ms or more (from its blob, or one a draw waited for; the first \
             300)"
        );
    }
}

/// NVIDIA's own shader cache for D3D (`%LOCALAPPDATA%\NVIDIA\DXCache`):
/// its files and bytes, "none" where it is not there. A creation from our
/// blob that the driver compiles again grows it.
fn driver_cache() -> String {
    let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("NVIDIA").join("DXCache")) else {
        return "none".to_owned();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else { return "none".to_owned() };
    let (mut files, mut bytes) = (0u64, 0u64);
    for e in entries.flatten() {
        if let Ok(m) = e.metadata()
            && m.is_file()
        {
            files += 1;
            bytes += m.len();
        }
    }
    format!("{files} files, {:.2} GB", bytes as f64 / 1e9)
}

/// The info line of [`TIMES`], said `at` a moment (`super::make`): the
/// counts by bucket of ms ([`BUCKET_NAMES`]) of creations from a blob by
/// kind, begun alone and with others under way, of compiles by kind, of
/// those a draw waited for, the creations from a blob by blob size, and
/// NVIDIA's cache ([`driver_cache`]).
pub(crate) fn say_times(at: &str) {
    let row = |h: &Histogram| h.iter().map(|n| n.load(Relaxed).to_string()).collect::<Vec<_>>().join(" ");
    let by_kind = |pick: &dyn Fn(usize) -> &'static Histogram| {
        KINDS.iter().enumerate().map(|(k, kind)| format!("{kind} [{}]", row(pick(k)))).collect::<Vec<_>>().join("; ")
    };
    let sizes = TIMES
        .by_size
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let n = s[0].load(Relaxed);
            let low = if i == 0 { 0 } else { SIZE_EDGES_KB[i - 1] };
            let high = SIZE_EDGES_KB.get(i).map_or("up".to_owned(), |h| h.to_string());
            format!(
                "{low}-{high} KB: {n}, mean {:.1} ms, {} of 100 ms or more",
                s[1].load(Relaxed) as f64 / 1e3 / n.max(1) as f64,
                s[2].load(Relaxed)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    tracing::info!(
        at,
        buckets_ms = BUCKET_NAMES,
        from_blob_begun_alone = %by_kind(&|k| &TIMES.loads[k][0]),
        from_blob_with_others_under_way = %by_kind(&|k| &TIMES.loads[k][1]),
        compiled = %by_kind(&|k| &TIMES.compiles[k]),
        asked_by_a_draw_from_blob = %row(&TIMES.asked[0]),
        asked_by_a_draw_compiled = %row(&TIMES.asked[1]),
        from_blob_by_size = %sizes,
        nvidia_dxcache = %driver_cache(),
        "pipeline creation times since the start, counts by bucket of ms"
    );
    if same_name_once() {
        tracing::info!(
            at,
            passed_over = PASSED_SAME_NAME.load(Relaxed),
            "pipeline blobs: pipelines passed over while another of their name was being compiled \
             (LARP_PIPELINE_SAME_NAME_ONCE=1; counted in not_made_blob_on_disk too)"
        );
    }
    super::host::say_dynamic_bias(at);
}

/// Blobs handed to the writer and not on disk yet, by name: a second
/// pipeline of the same name meanwhile is given this one.
static QUEUED: Mutex<Option<HashMap<String, Arc<[u8]>>>> = Mutex::new(None);

/// `LARP_PIPELINE_SAME_NAME_ONCE=1`: a graphics or mesh pipeline made only
/// for its blob ([`unless_on_disk`]) is passed over too while another
/// thread compiles a pipeline of the same name ([`Compiling`]); that one's
/// blob serves both. Pipelines of one name are those the title describes
/// with different containers that translate to the same code, with the same
/// state: 16,518 of the 101,705 one cache's start queues (85,187 names).
/// Once the first of a name is compiled the others are passed over as it is
/// ([`on_disk`]), but those workers hold at the same moment were each
/// compiled: 3,346 of the 14,820 such graphics and mesh pipelines stand
/// within 12 places of another of their name in the list, 5,112 within 24.
/// Should the one compile fail, the one passed over has no blob and its
/// first draw compiles it. Off by default.
fn same_name_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PIPELINE_SAME_NAME_ONCE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "LARP_PIPELINE_SAME_NAME_ONCE=1: a pipeline made only for its blob is passed over while another of \
                 its name is being compiled"
            );
        }
        on
    })
}

/// The names of the pipelines being compiled now, with
/// [`same_name_once`]: from before the host's creation until the blob is
/// queued for the writer ([`on_disk`] finds it from then) or the creation
/// failed.
static COMPILING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Pipelines passed over because another of their name was being compiled
/// ([`same_name_once`]); counted in [`PASSED_OVER`] too.
pub(crate) static PASSED_SAME_NAME: AtomicU64 = AtomicU64::new(0);

/// A name in [`COMPILING`] while this lives.
struct Compiling(String);

impl Compiling {
    /// Marks `name` as being compiled; `None` if another thread compiles a
    /// pipeline of that name now.
    fn begin(name: &str) -> Option<Compiling> {
        let mut compiling = COMPILING.lock().unwrap_or_else(|e| e.into_inner());
        compiling.get_or_insert_with(HashSet::new).insert(name.to_owned()).then(|| Compiling(name.to_owned()))
    }
}

impl Drop for Compiling {
    fn drop(&mut self) {
        if let Some(compiling) = COMPILING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            compiling.remove(&self.0);
        }
    }
}

/// Errors that make further creation attempts on the same device futile.
///
/// Ported from larpcity/larp 8ab031e0 (#4682).
pub(crate) fn device_lost(code: HRESULT) -> bool {
    matches!(
        code,
        DXGI_ERROR_DEVICE_HUNG | DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET | DXGI_ERROR_DRIVER_INTERNAL_ERROR
    )
}

/// D3D12 can return a generic error from creation after removing its device: when
/// the device says why it is gone, that reason is the error.
pub(crate) fn creation_failure(error: Error, removed_reason: impl FnOnce() -> windows::core::Result<()>) -> Error {
    if device_lost(error.code()) {
        return error;
    }
    match removed_reason() {
        Ok(()) => error,
        Err(reason) if device_lost(reason.code()) => reason,
        Err(reason) => {
            tracing::debug!(
                creation_error = %error,
                removal_reason = %reason,
                "pipeline creation: unrecognized GetDeviceRemovedReason result, keeping creation error"
            );
            error
        }
    }
}

/// The pipeline named `name`, of `kind`: by `create` with its cached blob
/// if there is one, else (or if the host refuses the blob) by `create(None)`,
/// its blob then queued for the writer. Returned at once in every case. A
/// creation that fails because the device is lost is not tried again without the
/// blob, and the blob's entry is left as it is.
pub(crate) fn pipeline(
    device: &ID3D12Device,
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    pipeline_in(name, kind, |blob| {
        // SAFETY: this reads the status of the device that just rejected creation.
        create(blob).map_err(|error| creation_failure(error, || unsafe { device.GetDeviceRemovedReason() }))
    })
}

/// [`pipeline`] with its `create` already reporting a lost device as such.
fn pipeline_in(
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    super::dedup::begin();
    // Made only for its blob, which is there or will be.
    let for_its_blob = WARMING.get().0 && kind != "compute";
    if for_its_blob && on_disk(name) {
        WARMING.set((true, true));
        PASSED_OVER.fetch_add(1, Relaxed);
        noted(HOW_PASSED, Some(name));
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    // `LARP_PSO_DEDUP=1` (off by default): one alive under this name is
    // given in place of a creation. Its entry is on disk or queued where
    // the first got a blob.
    if let Some(pso) = super::dedup::shared(name) {
        MADE_NOTE.set((0, false));
        noted(HOW_LOADED, on_disk(name).then_some(name));
        return Ok(pso);
    }
    let kind = KINDS.iter().position(|&k| k == kind).unwrap_or(KINDS.len() - 1);
    let began = Instant::now();
    let (found, replace) = match read(name) {
        Found::Blob(blob) => {
            let others = CREATING.fetch_add(1, Relaxed);
            let created = Instant::now();
            let made = {
                let _call = call("load", name);
                create(Some(&blob))
            };
            CREATING.fetch_sub(1, Relaxed);
            match made {
                Ok(pso) => {
                    time_creation(kind, true, blob.len(), others, created.elapsed(), name);
                    COUNTS.with_blob[kind].add(created.elapsed());
                    COUNTS.blob_bytes[kind].fetch_add(blob.len() as u64, Relaxed);
                    MADE_NOTE.set((blob.len() as u64, false));
                    noted(HOW_LOADED, Some(name));
                    LOADED.fetch_add(1, Relaxed);
                    crate::host::trail(|| {
                        format!(
                            "pipeline blobs: created {} from its blob in {:.1} ms",
                            label_now(),
                            began.elapsed().as_secs_f64() * 1e3
                        )
                    });
                    return Ok(super::dedup::made(name, pso));
                }
                Err(e) if device_lost(e.code()) => return Err(e),
                Err(e) => {
                    let first = {
                        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                        let first = refused.is_empty();
                        *refused.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::debug!(
                            error = %e,
                            "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                             build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                             counts line has them by code"
                        );
                    }
                    HOW.set(HOW_REFUSED);
                    (format!("its blob refused: {e}"), true)
                }
            }
        }
        Found::Absent => {
            COUNTS.absent.fetch_add(1, Relaxed);
            HOW.set(HOW_NO_ENTRY);
            ("no blob".to_owned(), false)
        }
        Found::Damaged => {
            COUNTS.damaged.fetch_add(1, Relaxed);
            HOW.set(HOW_DAMAGED);
            ("its blob damaged".to_owned(), true)
        }
    };
    // Compiled now. With [`same_name_once`]: unless another thread compiles
    // one of this name and this one is made only for its blob.
    let _compiling = if same_name_once() {
        let mine = Compiling::begin(name);
        if mine.is_none() && for_its_blob {
            WARMING.set((true, true));
            PASSED_OVER.fetch_add(1, Relaxed);
            PASSED_SAME_NAME.fetch_add(1, Relaxed);
            noted(HOW_PASSED, Some(name));
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
        }
        mine
    } else {
        None
    };
    let made_how = HOW.get();
    let others = CREATING.fetch_add(1, Relaxed);
    let created = Instant::now();
    let pso = {
        let _call = call("make", name);
        let made = create(None);
        CREATING.fetch_sub(1, Relaxed);
        made.inspect_err(|_| {
            MADE_NOTE.set((0, true));
            noted(HOW_FAILED, None);
        })?
    };
    noted(made_how, None);
    time_creation(kind, false, 0, others, created.elapsed(), name);
    COUNTS.without[kind].add(created.elapsed());
    MADE.fetch_add(1, Relaxed);
    crate::host::trail(|| {
        format!(
            "pipeline blobs: made {} in {:.1} ms ({found})",
            label_now(),
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    if DIR.get().is_none() {
        return Ok(super::dedup::made(name, pso));
    }
    let asked = Instant::now();
    let getting = larp_tracy::zone!("pipeline blob: get from the host");
    // SAFETY: a live pipeline; the blob is copied out before it is let go.
    let blob = unsafe { pso.GetCachedBlob() }.map(|blob| {
        // SAFETY: the blob's own bytes, alive until it is released.
        let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        Arc::<[u8]>::from(bytes)
    });
    drop(getting);
    COUNTS.get_blob.add(asked.elapsed());
    match blob {
        Ok(blob) if !blob.is_empty() => {
            MADE_NOTE.set((blob.len() as u64, false));
            let queued = queue(name, blob, replace);
            noted(made_how, queued.then_some(name));
        }
        Ok(_) => {
            COUNTS.blob_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            if COUNTS.blob_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline blobs: the host gave none for a pipeline, it is compiled again by the next run");
            }
        }
    }
    Ok(super::dedup::made(name, pso))
}

/// What the writer is given.
enum Job {
    /// An entry: written unless one is there already, or over it
    /// (`replace`: the one there was refused or damaged).
    Entry { name: String, blob: Arc<[u8]>, replace: bool },
    /// The list of the title's creations, and the counts' line after it.
    Created,
}

/// Hands `blob` to the writer; whether it took it.
fn queue(name: &str, blob: Arc<[u8]>, replace: bool) -> bool {
    QUEUED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(name.to_owned(), blob.clone());
    COUNTS.queue_peak.fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    let sent = send(Job::Entry { name: name.to_owned(), blob, replace });
    if !sent {
        forget(name);
    }
    sent
}

/// The entry named `name` is no longer in the queue.
fn forget(name: &str) {
    if let Some(queued) = QUEUED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        queued.remove(name);
    }
    COUNTS.queue.fetch_sub(1, Relaxed);
}

/// Sends `job` to the writer, started on first use; whether it went.
fn send(job: Job) -> bool {
    static WRITER: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (sender, jobs) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("larp-pipeline-blobs".into()).spawn(move || {
            // Below the title's threads and ours that it waits for; raised
            // while a backlog builds (below) and at the end ([`end`]),
            // through a handle of its own.
            // SAFETY: plain calls on our own thread; the handle is a real
            // one of this thread, kept for the process's life.
            unsafe {
                use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
                use windows_sys::Win32::System::Threading::*;
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                let mut handle: HANDLE = std::ptr::null_mut();
                if DuplicateHandle(
                    GetCurrentProcess(),
                    GetCurrentThread(),
                    GetCurrentProcess(),
                    &mut handle,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                ) != 0
                {
                    WRITER_THREAD.store(handle as usize, Relaxed);
                }
            }
            // Raised to normal while a backlog builds (a cold start's
            // thousands of compiles at once, the workers at normal priority
            // on the loading screen: below them it fell 38,000 entries
            // behind), so that a close loses fewer; lowered again once it
            // caught up. The end raises it further ([`end`]).
            let mut raised = false;
            for job in jobs {
                let backlog = COUNTS.queue.load(Relaxed);
                let raise = if raised { backlog >= BACKLOG_LOW } else { backlog > BACKLOG_HIGH };
                if raise != raised && !ENDING.load(Relaxed) {
                    raised = raise;
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        use windows_sys::Win32::System::Threading::*;
                        let priority = if raise { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_BELOW_NORMAL };
                        SetThreadPriority(GetCurrentThread(), priority);
                    }
                }
                match job {
                    Job::Entry { name, blob, replace } => {
                        write(&name, &blob, replace);
                        forget(&name);
                    }
                    Job::Created => {
                        save_created();
                        say("a save of the list");
                    }
                }
            }
        });
        match spawned {
            Ok(_) => Some(Mutex::new(sender)),
            Err(e) => {
                tracing::warn!(error = %e, "pipeline blobs: no thread to write them, pipelines are not kept");
                None
            }
        }
    });
    writer
        .as_ref()
        .is_some_and(|sender| sender.lock().unwrap_or_else(|e| e.into_inner()).send(job).is_ok())
}

/// Writes the entry named `name` (the writer's thread): to a temporary
/// name beside it, renamed over it when whole.
fn write(name: &str, blob: &[u8], replace: bool) {
    let Some(dir) = entries() else { return };
    let _zone = larp_tracy::zone!("pipeline blob: write");
    let path = path_of(&dir, name);
    if !replace && path.is_file() {
        return;
    }
    let began = Instant::now();
    let tmp = path.with_extension("tmp");
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&header(blob))?;
            file.write_all(blob)
        })
        .and_then(|()| std::fs::rename(&tmp, &path));
    COUNTS.write.add(began.elapsed());
    match written {
        Ok(()) => {
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS.written_bytes.fetch_add((HEADER + blob.len()) as u64, Relaxed);
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, path = %path.display(), "pipeline blobs: an entry was not written");
            }
        }
    }
}

/// Called once a second by the host's sweep: at most
/// every 20 s, when the title created pipelines the list lacks or
/// entries were written since the last time, the writer appends to the
/// list and says the counts.
pub(crate) fn save_soon() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + 20_000 {
        return;
    }
    let written = COUNTS.written.load(Relaxed);
    if !super::created::waiting() && !super::make::drawn_waiting() && WRITTEN.load(Relaxed) == written {
        return;
    }
    LAST.store(now, Relaxed);
    WRITTEN.store(written, Relaxed);
    send(Job::Created);
}

/// The writer's thread (a real handle), to raise it at the end.
static WRITER_THREAD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How long the end waits for the writer's queue at most ([`end`]).
const END_WAIT: Duration = Duration::from_secs(15);

/// The writer's queue above which it runs at normal priority, and below
/// which it goes back below normal.
const BACKLOG_HIGH: u64 = 512;
const BACKLOG_LOW: u64 = 64;

/// The end began ([`end`]): the writer keeps the priority it was given.
static ENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The writer's counts for the "all made" line: entries written, writes
/// that failed, in its queue now and at most.
pub(crate) fn writer_counts() -> [u64; 4] {
    [
        COUNTS.written.load(Relaxed),
        COUNTS.write_failed.load(Relaxed),
        COUNTS.queue.load(Relaxed),
        COUNTS.queue_peak.load(Relaxed),
    ]
}

/// At the end (`end_title`): the workers take no more pipelines, the writer
/// is raised above normal priority, and the end waits up to [`END_WAIT`]
/// for its queue to be written, then says what was and was not.
///
/// What the queue holds when the process ends is lost, and compiled again
/// by the next start. It waited 2 s at most before, at the writer's own
/// priority (below normal, behind the title's threads and the workers).
pub(crate) fn end() {
    let began = Instant::now();
    ENDING.store(true, Relaxed);
    super::make::stop_workers();
    let queued = COUNTS.queue.load(Relaxed);
    let handle = WRITER_THREAD.load(Relaxed);
    if handle != 0 {
        // SAFETY: the writer's own handle, never closed.
        unsafe {
            use windows_sys::Win32::System::Threading::*;
            SetThreadPriority(handle as _, THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }
    let mut after_2_s = None;
    while COUNTS.queue.load(Relaxed) > 0 && began.elapsed() < END_WAIT {
        if after_2_s.is_none() && began.elapsed() >= Duration::from_secs(2) {
            after_2_s = Some(COUNTS.queue.load(Relaxed));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let left = COUNTS.queue.load(Relaxed);
    let unsaved = super::names::if_ready().map_or(0, |n| n.unsaved());
    tracing::info!(
        queued_at_the_end = queued,
        still_queued_after_2_s = after_2_s.unwrap_or(0),
        not_written = left,
        waited_ms = began.elapsed().as_millis() as u64,
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        writes = %COUNTS.write.text(),
        names_not_saved_yet = unsaved,
        "pipeline blobs at the end: entries in the writer's queue when the end began, after 2 s (the old wait) and when it ended (not written: lost, compiled again by the next start), and since the start: written, failed, the queue at most"
    );
    say("the end");
    say_times("the end");
}

/// The counts' line, said `at` a save of the list, the end, or the
/// diagnostics report.
fn say(at: &str) {
    let refused = {
        let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let n: u64 = refused.values().sum();
        let codes: Vec<String> = refused.iter().map(|(code, n)| format!("{n} with {:#x}", *code as u32)).collect();
        if codes.is_empty() { "0".to_owned() } else { format!("{n} ({})", codes.join(", ")) }
    };
    let by_kind = |timed: &[Timed; 3]| {
        KINDS.iter().zip(timed).map(|(kind, t)| format!("{kind} {}", t.text())).collect::<Vec<_>>().join("; ")
    };
    let blob_mb = KINDS
        .iter()
        .zip(&COUNTS.blob_bytes)
        .map(|(kind, b)| format!("{kind} {:.0}", b.load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join("; ");
    let loaded: u64 = COUNTS.with_blob.iter().map(Timed::n).sum();
    let made: u64 = COUNTS.without.iter().map(Timed::n).sum();
    tracing::debug!(
        at,
        loaded_with_blob = loaded,
        made_without = made,
        no_entry = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        no_blob_from_host = COUNTS.blob_failed.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        writes = %COUNTS.write.text(),
        get_cached_blob = %COUNTS.get_blob.text(),
        reads = %COUNTS.read.text(),
        create_with_blob = %by_kind(&COUNTS.with_blob),
        create_without = %by_kind(&COUNTS.without),
        blob_mb = %blob_mb,
        "pipeline blobs since the start: pipelines created with their blob and made without one (no entry \
         on disk, a damaged entry, or a blob the host refused, by result code), entries written by the writer \
         thread and their MB, its queue now and at most, and the times: writes, GetCachedBlob, reads, creation \
         with a blob and without by kind, and the MB of the blobs created with by kind"
    );
}

/// The diagnostics report's line (`copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    say("the diagnostics report");
}

/// For the memory report (`crate::memreport`): the lengths of the tables.
pub(crate) fn mem_lens(out: &mut Vec<(&'static str, u64)>) {
    use crate::memreport::push;
    let queued = QUEUED.lock().unwrap_or_else(|e| e.into_inner());
    push(out, "pipeline_blobs_queued", queued.as_ref().map_or(0, |m| m.len()));
    push(out, "pipeline_blobs_queued_bytes", queued.as_ref().map_or(0, |m| m.values().map(|b| b.len()).sum()));
    out.push(("pipelines_made", MADE.load(std::sync::atomic::Ordering::Relaxed)));
    out.push(("pipelines_loaded", LOADED.load(std::sync::atomic::Ordering::Relaxed)));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (ported from larpcity/larp 8ab031e0, #4682)
    #[test]
    fn a_panic_while_making_leaves_the_thread_not_warming() {
        let unwound = std::panic::catch_unwind(|| unless_on_disk(true, || -> () { panic!("a translator bug") }));
        assert!(unwound.is_err());
        assert_eq!(WARMING.get(), (false, false));
        assert_eq!(unless_on_disk(true, || 5), (5, false));
        assert_eq!(WARMING.get(), (false, false));
    }

    #[test]
    fn creation_failure_preserves_healthy_errors_and_recognizes_confirmed_removal() {
        use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};

        let healthy = creation_failure(E_INVALIDARG.into(), || Ok(()));
        assert_eq!(healthy.code(), E_INVALIDARG);
        assert!(!device_lost(healthy.code()));

        let hung = creation_failure(E_FAIL.into(), || Err(DXGI_ERROR_DEVICE_HUNG.into()));
        assert_eq!(hung.code(), DXGI_ERROR_DEVICE_HUNG);

        let generic = creation_failure(E_INVALIDARG.into(), || Err(E_FAIL.into()));
        assert_eq!(generic.code(), E_INVALIDARG);
        assert!(!device_lost(generic.code()));

        let removed = creation_failure(DXGI_ERROR_DEVICE_REMOVED.into(), || {
            panic!("explicit device removal needs no follow-up query")
        });
        assert_eq!(removed.code(), DXGI_ERROR_DEVICE_REMOVED);
        for code in [DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR] {
            assert!(device_lost(code));
        }
    }

    #[test]
    fn a_name_is_compiled_by_one_thread_at_a_time() {
        let first = Compiling::begin("test: a name being compiled");
        assert!(first.is_some());
        // Another thread with a pipeline of that name finds it being compiled.
        assert!(Compiling::begin("test: a name being compiled").is_none());
        // Another name is its own.
        let other = Compiling::begin("test: another name");
        assert!(other.is_some());
        // The first is done (its blob queued, or its creation failed): the
        // name is free again; the other still is being compiled.
        drop(first);
        assert!(Compiling::begin("test: another name").is_none());
        let again = Compiling::begin("test: a name being compiled");
        assert!(again.is_some());
        drop(again);
        drop(other);
        assert!(Compiling::begin("test: another name").is_some());
        // The tests' environment does not set the switch.
        assert!(!same_name_once());
    }
}
