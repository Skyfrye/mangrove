//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `LARP_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`larp_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing.
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
//!
//! `LARP_CORE_FLOOR=1` (off by default) widens `fast` on a host with few fast
//! cores, for the threads the title creates ([`floor`]).
//!
//! The title's thread priorities pass through here too, with a floor
//! ([`SetThreadPriority`], `LARP_TITLE_PRIORITY_FLOOR`).
//!
//! The same threads can be given flush-to-zero and denormals-are-zero
//! (`LARP_DENORMALS=flush`, off by default: [`console_float_mode`]).
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

mod floor;

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The processors under the largest L3 cache(s), restricted to the fastest
/// core class (larpcity/larp #1223). On symmetric multi-CCD CPUs (7950X/9950X),
/// picks the lowest-numbered L3 domain when it provides at least
/// [`CONSOLE_PROCESSORS`] logical processors; otherwise preserves the union.
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64) -> u64 {
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

/// Restricts `mask` to one hardware thread (the lowest logical processor bit)
/// per physical core present in `cores`.
fn one_per_physical_core(cores: &[(u8, u64)], mask: u64) -> u64 {
    cores
        .iter()
        .map(|&(_, core_mask)| core_mask & mask)
        .filter(|&m| m != 0)
        .fold(0u64, |acc, m| acc | (m & m.wrapping_neg()))
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where cache
/// sizes differ, or one sufficiently large domain when equal-sized L3 caches
/// span multiple CCDs (#1223); otherwise all of that class. When `physical` is
/// true (`LARP_CORES=physical` or `LARP_PHYSICAL_CORES=1`), keeps only one
/// hardware thread per physical core within that mask.
fn better(physical: bool) -> Option<u64> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    // (size, the processors under it) of each third-level cache over them.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .filter(|cache| cache.1 & fast != 0)
        .collect();
    let under = largest_cache_mask(&caches, fast);
    let mask = if under & fast != 0 { under & fast } else { fast };
    let mask = if physical {
        let phys = one_per_physical_core(&cores, mask);
        if phys != 0 { phys } else { mask }
    } else {
        mask
    };
    Some(mask)
}

/// What `LARP_CORES` asks for (the module's text).
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Fast,
    Physical,
    Title,
    Free,
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("LARP_CORES").as_deref().map(str::trim) {
            Ok("title") => Mode::Title,
            Ok("free") => Mode::Free,
            Ok("physical") => Mode::Physical,
            Ok("fast") | Err(_) => {
                if std::env::var("LARP_PHYSICAL_CORES").ok().as_deref().map(str::trim) == Some("1") {
                    Mode::Physical
                } else {
                    Mode::Fast
                }
            }
            Ok(other) => {
                tracing::warn!("thread placement: LARP_CORES={other} is none of fast, physical, title and free; fast is used");
                Mode::Fast
            }
        };
        if mode == Mode::Free {
            tracing::info!("thread placement: LARP_CORES=free; nothing is bound");
        }
        mode
    })
}

/// Reads the mode and, in [`Mode::Fast`] / [`Mode::Physical`], which processors
/// threads are bound to, and has the layer's frame threads bound as they start.
/// Called once, before any title code runs.
pub fn start() {
    if bound_to().is_some() {
        larp_gpu::on_frame_thread(frame_thread);
        #[cfg(feature = "diagnostics")]
        larp_gpu::on_report(report);
    }
}

/// The processors the title's threads and the layer's frame threads are
/// bound to (the module's text): in [`Mode::Fast`] / [`Mode::Physical`] the
/// host's better cores (optionally one hardware thread per physical core)
/// within the process's processors, where they are fewer than those;
/// otherwise none, and nothing is bound.
fn bound_to() -> Option<usize> {
    static BOUND: OnceLock<Option<usize>> = OnceLock::new();
    *BOUND.get_or_init(|| match mode() {
        Mode::Fast => chosen(false),
        Mode::Physical => chosen(true),
        Mode::Title | Mode::Free => None,
    })
}

fn chosen(physical: bool) -> Option<usize> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some(better) = better(physical) else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    // (Inside what the process was started with.)
    let wanted = better & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    tracing::info!(
        bound = listed(wanted),
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
         libraries' threads) runs on all of the process's processors"
    );
    // In the world the background's pipeline compiles run on the others.
    larp_gpu::pipeline::set_title_processors(wanted);
    if !physical {
        core_floor(wanted, allowed as u64);
    }
    Some(wanted as usize)
}

/// `LARP_CORE_FLOOR`'s value read: `1` (or `on`) is on, anything else
/// (unset, `0`) off.
fn core_floor_of(value: Option<&str>) -> bool {
    value.is_some_and(|v| ["1", "on"].iter().any(|f| v.trim().eq_ignore_ascii_case(f)))
}

/// The processors a thread the title creates is bound to with
/// `LARP_CORE_FLOOR=1` where they are more than [`bound_to`]'s
/// ([`floor::floored`]); 0: [`bound_to`]'s, as with the switch off.
static FLOORED: AtomicU64 = AtomicU64::new(0);

/// Reads `LARP_CORE_FLOOR` (off by default) and, when on, sets [`FLOORED`]
/// for a host whose `wanted` processors are fewer than the console's
/// ([`floor`]'s text). Called once, by [`chosen`] in [`Mode::Fast`] when
/// threads are bound.
fn core_floor(wanted: u64, allowed: u64) {
    if !core_floor_of(std::env::var("LARP_CORE_FLOOR").ok().as_deref()) {
        tracing::info!(
            "thread placement: no floor of processors for a host with few fast cores (LARP_CORE_FLOOR=1 lets the \
             threads the title creates run on the slower cores under the same cache too)"
        );
        return;
    }
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48 ([`better`]).
    const ENTRY: usize = 56;
    let cores = classed_cores().unwrap_or_default();
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .collect();
    let floored = floor::floored(&cores, &caches, wanted, allowed, CONSOLE_PROCESSORS as u32);
    if floored == wanted {
        tracing::info!(
            bound = listed(wanted),
            "thread placement: LARP_CORE_FLOOR=1: nothing to add (the bound processors are {CONSOLE_PROCESSORS} or \
             more, or the host has no slower cores under their cache)"
        );
        return;
    }
    FLOORED.store(floored, Relaxed);
    tracing::info!(
        created = listed(floored),
        fast = listed(wanted),
        "thread placement: LARP_CORE_FLOOR=1: the fast cores have fewer than {CONSOLE_PROCESSORS} processors; the \
         threads the title creates also run on the slower cores under the same cache. The title's main thread, the \
         layer's threads that run title code and its frame threads stay on the fast cores"
    );
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` to [`bound_to`]'s processors, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    bind_mask(thread, mask, side);
}

/// Binds a thread the title created: to [`FLOORED`]'s processors where the
/// floor widened them, otherwise as [`bind`] does.
fn bind_created(thread: *mut c_void) {
    if bound_to().is_none() {
        return;
    }
    match FLOORED.load(Relaxed) {
        0 => bind(thread, Side::Title),
        mask => bind_mask(thread, mask as usize, Side::Title),
    }
}

/// Binds `thread` to `mask`.
fn bind_mask(thread: *mut c_void, mask: usize, side: Side) {
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text), and gives it the denormal mode asked
/// for ([`console_float_mode`]). Called first by such a thread.
pub fn title_thread() {
    console_float_mode();
    bind(current_thread(), Side::Title);
}

/// MXCSR's flush-to-zero (results) and denormals-are-zero (inputs) bits.
const FTZ_DAZ: u32 = 0x8000 | 0x0040;

/// `LARP_DENORMALS`'s value read: `flush` (or `1`, `on`) flushes, anything
/// else (`keep`, unset) keeps the host's mode.
fn flush_of(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        ["flush", "1", "on"]
            .iter()
            .any(|f| v.trim().eq_ignore_ascii_case(f))
    })
}

/// Whether title threads get [`FTZ_DAZ`] (`LARP_DENORMALS=flush`; off by
/// default).
fn flush_denormals() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let flush = flush_of(std::env::var("LARP_DENORMALS").ok().as_deref());
        tracing::info!(
            flush,
            "title threads and the XMA decoder: denormal floats flushed to zero when LARP_DENORMALS=flush \
             (off by default: the host's mode, denormals kept)"
        );
        flush
    })
}

/// Sets flush-to-zero and denormals-are-zero on the calling thread when
/// `LARP_DENORMALS=flush`. A Windows thread starts with both off: a float
/// that decays below the normal range (a reverb tail, a filter's state or a
/// voice fading out, left running on silence) is then kept as a denormal,
/// which some processors compute tens of times slower, so a mixer with many
/// such tails can take longer each block until it misses its deadline.
/// Nothing in the layer's own audio path was seen to produce them (the
/// convolutions of silence are exact zeros), and the console's own mode for
/// title threads is not established here, so this is a switch to compare
/// with (CPU time over a long session, crackle late in it), not the default.
pub fn console_float_mode() {
    if flush_denormals() {
        flush_on_this_thread();
    }
}

/// [`FTZ_DAZ`] on the calling thread, unconditionally.
fn flush_on_this_thread() {
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr = 0u32;
        // SAFETY: reads and writes this thread's SSE control word; only the
        // two denormal bits change.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
            csr |= FTZ_DAZ;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
        }
    }
}

/// A title thread's start routine and its parameter, for [`title_start`].
struct Start {
    start: extern "system" fn(*mut c_void) -> u32,
    parameter: *mut c_void,
}

/// Where a title image's new thread starts with `LARP_DENORMALS=flush`: the
/// denormal mode first, then the title's own start routine.
extern "system" fn title_start(start: *mut c_void) -> u32 {
    // SAFETY: made by `create_title_thread` with `Box::into_raw`, for this
    // thread alone.
    let Start { start, parameter } = *unsafe { Box::from_raw(start.cast::<Start>()) };
    flush_on_this_thread();
    start(parameter)
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`larp_gpu::on_frame_thread`).
fn frame_thread() {
    bind(current_thread(), Side::Layer);
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended. With `LARP_DENORMALS=flush` it
/// starts in [`title_start`], which sets the denormal mode before the
/// title's routine.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    create_title_thread(
        attributes,
        stack,
        start,
        parameter,
        flags,
        id,
        flush_denormals(),
    )
}

/// [`CreateThread`], with the denormal mode given (`flush`).
fn create_title_thread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
    flush: bool,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    let (start, parameter, wrapped) = if flush && !start.is_null() {
        // SAFETY: the title passes a thread start routine.
        let routine = unsafe {
            std::mem::transmute::<*const c_void, extern "system" fn(*mut c_void) -> u32>(start)
        };
        let wrapped = Box::into_raw(Box::new(Start {
            start: routine,
            parameter,
        }));
        (
            title_start as *const c_void,
            wrapped.cast::<c_void>(),
            Some(wrapped),
        )
    } else {
        (start, parameter, None)
    };
    // No thread made: nothing takes the wrapped start.
    let made = |thread: *mut c_void| {
        if thread.is_null()
            && let Some(wrapped) = wrapped
        {
            // SAFETY: made above and given to no thread.
            drop(unsafe { Box::from_raw(wrapped) });
        }
        thread
    };
    if bound_to().is_none() {
        return made(create(attributes, stack, start, parameter, flags, id));
    }
    let thread = made(create(
        attributes,
        stack,
        start,
        parameter,
        flags | CREATE_SUSPENDED,
        id,
    ));
    if thread.is_null() {
        return thread;
    }
    bind_created(thread);
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread: in [`Mode::Fast`] not passed on (the
/// module's text; the answer is the mask the thread is taken to have, the
/// better cores); in the other modes the host's call as it is.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    match bound_to() {
        Some(bound) => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
                )
            });
            bound
        }
        None => host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask),
    }
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

/// `THREAD_PRIORITY_BELOW_NORMAL`.
const BELOW_NORMAL: i32 = -1;
/// `THREAD_PRIORITY_LOWEST`.
const LOWEST: i32 = -2;

/// The lowest priority a thread of the title runs at
/// (`LARP_TITLE_PRIORITY_FLOOR`, read when first asked): unset, `1` or
/// `lowest`, "lowest"; `below`, "below normal"; `0`, none.
fn priority_floor() -> Option<i32> {
    static FLOOR: OnceLock<Option<i32>> = OnceLock::new();
    *FLOOR.get_or_init(|| floor_of(std::env::var("LARP_TITLE_PRIORITY_FLOOR").ok().as_deref()))
}

/// [`priority_floor`] of the variable's value.
fn floor_of(value: Option<&str>) -> Option<i32> {
    match value.map(str::trim) {
        None | Some("" | "1" | "lowest") => Some(LOWEST),
        Some("below") => Some(BELOW_NORMAL),
        Some("0") => None,
        Some(other) => {
            tracing::warn!("LARP_TITLE_PRIORITY_FLOOR={other} is none of lowest, below and 0; lowest is used");
            Some(LOWEST)
        }
    }
}

/// The priority a thread of the title is given when the title asks for
/// `asked`: that, but not below `floor`. The title's order is kept (a thread
/// it puts above another is not below it here; those under the floor share
/// it), and the background modes (`THREAD_MODE_BACKGROUND_BEGIN`, `_END`)
/// pass as they are.
fn floored(asked: i32, floor: Option<i32>) -> i32 {
    floor.map_or(asked, |floor| asked.max(floor))
}

/// The title's thread priorities, as it sets them but none below a floor
/// ([`priority_floor`]; `0` passes them as they are).
///
/// Six of the title's threads run at "idle", the streaming pager's among
/// them; on the console they have what the rest of the title leaves of its
/// cores. On a PC "idle" is shared with the runtime's background shader
/// threads (`larp-gpu` `background.rs`) and other programs' idle work, and
/// is below every thread at "lowest" and above: with the processors busy
/// such a thread runs when Windows lifts a thread that has waited some four
/// seconds. In VIctory (AnyXbox nb3/ports 49858e17, `bands.rs`) the title's
/// idle threads stood below pipeline workers at "lowest", and loads were
/// seen done 1.1 s late on average and 4.8 s late at worst (run stream-3);
/// with the floor at "lowest" and the workers at "idle" they were not.
/// Here the pipeline workers and the blob writer run at "below normal"
/// while the title plays (`pipeline/make.rs`, `pipeline/blobs.rs`), above
/// the default floor: `below` puts the title's lower threads level with
/// them.
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    set_floored(thread, priority, priority_floor())
}

/// `THREAD_PRIORITY_TIME_CRITICAL`: never capped ([`title_priority_max`]), the title's audio
/// mixer runs at it.
const TIME_CRITICAL: i32 = 15;

/// `LARP_TITLE_PRIORITY_MAX` (port of VODKA 0.8.1's, MiniXS #501; on there by default, off
/// here): unset, `0` or `off`, no cap (as before); `on` or `auto`, VODKA's default: the title's
/// thread priorities capped at `THREAD_PRIORITY_ABOVE_NORMAL` (+1) on a PC of 12 logical
/// processors or fewer (the title's high-priority worker threads otherwise starve the layer's
/// submission and recording threads on a 6-core, 12-thread CPU), none past that; a number, the cap
/// itself (-2 to 15) on any PC. `THREAD_PRIORITY_TIME_CRITICAL` is never capped.
fn title_priority_max() -> Option<i32> {
    static MAX: OnceLock<Option<i32>> = OnceLock::new();
    *MAX.get_or_init(|| {
        let logical = bound_to()
            .map(|m| m.count_ones() as usize)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(8, |n| n.get()));
        let max = priority_max_of(std::env::var("LARP_TITLE_PRIORITY_MAX").ok().as_deref(), logical);
        if let Some(max) = max {
            tracing::info!(
                max_priority = max,
                logical,
                "thread placement: the title's thread priorities capped (LARP_TITLE_PRIORITY_MAX; VODKA 0.8.1 port, off unless set; time-critical kept)"
            );
        }
        max
    })
}

/// [`title_priority_max`] of the variable's value on a PC of `logical` processors.
fn priority_max_of(value: Option<&str>, logical: usize) -> Option<i32> {
    let v = value?.trim();
    if v.is_empty() || v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("none") {
        return None;
    }
    if v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("auto") || v.eq_ignore_ascii_case("true") {
        return (logical <= 12).then_some(1);
    }
    match v.parse::<i32>() {
        Ok(n) => Some(n.clamp(-2, 15)),
        Err(_) => {
            tracing::warn!("LARP_TITLE_PRIORITY_MAX={v} is none of off, auto and a number: no cap");
            None
        }
    }
}

/// `asked` under `max` ([`title_priority_max`]), but time-critical as asked.
fn capped(asked: i32, max: Option<i32>) -> i32 {
    match max {
        Some(max) if asked < TIME_CRITICAL && asked > max => max,
        _ => asked,
    }
}

/// [`SetThreadPriority`] with `floor`.
fn set_floored(thread: *mut c_void, priority: i32, floor: Option<i32>) -> i32 {
    let given = capped(floored(priority, floor), title_priority_max());
    // SAFETY: the handle the title passed (a pseudo handle names the caller).
    larp_gpu::jobprio::asked(unsafe { windows_sys::Win32::System::Threading::GetThreadId(thread) }, given);
    if given != priority {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                asked = priority,
                given,
                "thread placement: a title thread's priority is raised to the floor (and so are later ones;                  LARP_TITLE_PRIORITY_FLOOR=0 passes them as asked)"
            )
        });
    }
    host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32)(thread, given)
}

/// `LARP_PRIORITY_BOOST=keep` (or `1`; port of VODKA 0.8.1's, which keeps them by default): the
/// title's call that turns Windows' wake boosts off for the process is answered as done and the
/// boosts stay on (a thread woken from a wait gets its short boost, as the layer's threads that
/// wait on fences do). Unset: passed to the system as before.
pub extern "system" fn SetProcessPriorityBoost(process: *mut c_void, disable: i32) -> i32 {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(|| {
        let keep = std::env::var("LARP_PRIORITY_BOOST")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "keep" | "true"));
        tracing::info!(keep, "thread placement: the title asked to turn the process's priority boosts off (LARP_PRIORITY_BOOST=keep keeps them; VODKA 0.8.1 port)");
        keep
    });
    if keep && disable != 0 {
        return 1;
    }
    host!("kernel32.dll", "SetProcessPriorityBoost": extern "system" fn(*mut c_void, i32) -> i32)(process, disable)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: vec![
            hle_export!(SetThreadGroupAffinity),
            hle_export!(SetThreadAffinityMask),
            hle_export!(CreateThread),
            hle_export!(SetThreadPriority),
            hle_export!(SetProcessPriorityBoost),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_priority_cap_is_off_unless_asked_and_keeps_time_critical() {
        assert_eq!(priority_max_of(None, 8), None);
        assert_eq!(priority_max_of(Some("0"), 8), None);
        assert_eq!(priority_max_of(Some("off"), 8), None);
        assert_eq!(priority_max_of(Some("auto"), 8), Some(1));
        assert_eq!(priority_max_of(Some(" on "), 12), Some(1));
        assert_eq!(priority_max_of(Some("on"), 16), None);
        assert_eq!(priority_max_of(Some("2"), 32), Some(2));
        assert_eq!(priority_max_of(Some("99"), 8), Some(15));
        assert_eq!(priority_max_of(Some("-9"), 8), Some(-2));
        assert_eq!(capped(2, Some(1)), 1);
        assert_eq!(capped(1, Some(1)), 1);
        assert_eq!(capped(-2, Some(1)), -2);
        assert_eq!(capped(TIME_CRITICAL, Some(1)), TIME_CRITICAL);
        assert_eq!(capped(2, None), 2);
    }

    #[test]
    fn the_core_floor_is_off_unless_asked() {
        assert!(!core_floor_of(None));
        assert!(!core_floor_of(Some("")));
        assert!(!core_floor_of(Some("0")));
        assert!(!core_floor_of(Some("off")));
        assert!(core_floor_of(Some("1")));
        assert!(core_floor_of(Some(" ON ")));
    }

    #[test]
    fn the_floor_is_lowest_unless_set() {
        assert_eq!(floor_of(None), Some(LOWEST));
        assert_eq!(floor_of(Some("lowest")), Some(LOWEST));
        assert_eq!(floor_of(Some("1")), Some(LOWEST));
        assert_eq!(floor_of(Some("below")), Some(BELOW_NORMAL));
        assert_eq!(floor_of(Some("0")), None);
        assert_eq!(floor_of(Some("high")), Some(LOWEST));
    }

    /// The title's idle threads run at the floor; the others as it sets
    /// them, in its order; the background modes pass.
    #[test]
    fn no_title_thread_runs_below_the_floor() {
        let asked = [-15, -2, -1, 0, 1, 2, 15, 0x1_0000, 0x2_0000];
        let given = |floor| asked.map(|p| floored(p, floor));
        assert_eq!(given(Some(LOWEST)), [-2, -2, -1, 0, 1, 2, 15, 0x1_0000, 0x2_0000]);
        assert_eq!(given(Some(BELOW_NORMAL)), [-1, -1, -1, 0, 1, 2, 15, 0x1_0000, 0x2_0000]);
        assert_eq!(given(None), asked);
        let get = host!("kernel32.dll", "GetThreadPriority": extern "system" fn(*mut c_void) -> i32);
        std::thread::spawn(move || {
            let thread = current_thread();
            assert_eq!(set_floored(thread, -15, Some(LOWEST)), 1);
            assert_eq!(get(thread), LOWEST);
            assert_eq!(set_floored(thread, -1, Some(LOWEST)), 1);
            assert_eq!(get(thread), -1);
            assert_eq!(set_floored(thread, -15, None), 1);
            assert_eq!(get(thread), -15);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn denormals_are_kept_unless_flush_is_asked() {
        assert!(!flush_of(None));
        assert!(!flush_of(Some("keep")));
        assert!(!flush_of(Some("0")));
        assert!(!flush_of(Some("")));
        assert!(flush_of(Some("flush")));
        assert!(flush_of(Some(" FLUSH ")));
        assert!(flush_of(Some("1")));
        assert!(flush_of(Some("on")));
    }

    #[cfg(target_arch = "x86_64")]
    fn mxcsr() -> u32 {
        let mut csr = 0u32;
        // SAFETY: reads this thread's SSE control word.
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack)) };
        csr
    }

    /// Writes the thread's MXCSR and a denormal times one (kept with the
    /// bits off, zero with them on) to the `[u32; 2]` it is given.
    #[cfg(target_arch = "x86_64")]
    extern "system" fn report_mode(out: *mut c_void) -> u32 {
        let tiny = std::hint::black_box(f32::from_bits(1));
        // SAFETY: the test passes a `[u32; 2]` that outlives the thread.
        unsafe {
            out.cast::<[u32; 2]>()
                .write([mxcsr(), (tiny * std::hint::black_box(1.0f32)).to_bits()])
        };
        7
    }

    /// A title thread made with `flush` starts with denormals flushed, one
    /// made without keeps them; either way its own routine gets its
    /// parameter and gives its exit code.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn title_threads_flush_denormals_when_asked() {
        let wait = host!("kernel32.dll", "WaitForSingleObject": extern "system" fn(*mut c_void, u32) -> u32);
        let code = host!("kernel32.dll", "GetExitCodeThread": extern "system" fn(*mut c_void, *mut u32) -> i32);
        let close = host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut c_void) -> i32);
        for flush in [true, false] {
            let mut seen = [0u32; 2];
            let start = report_mode as *const c_void;
            let thread = create_title_thread(
                std::ptr::null(),
                0,
                start,
                (&raw mut seen).cast(),
                0,
                std::ptr::null_mut(),
                flush,
            );
            assert!(!thread.is_null());
            assert_eq!(wait(thread, 10_000), 0);
            let mut exit = 0;
            assert!(code(thread, &mut exit) != 0);
            assert_eq!(exit, 7);
            if flush {
                assert_eq!(seen[0] & FTZ_DAZ, FTZ_DAZ, "mxcsr {:#x}", seen[0]);
                assert_eq!(seen[1], 0, "the denormal was kept");
            } else {
                assert_eq!(seen[0] & FTZ_DAZ, 0, "mxcsr {:#x}", seen[0]);
                assert_eq!(seen[1], 1, "the denormal was flushed");
            }
            close(thread);
        }
    }

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, second), (32, first)], first | second),
            first
        );
        // Smaller than CONSOLE_PROCESSORS (14) preserves the union.
        let small1 = 0x0fff;
        let small2 = 0x0fff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, small1), (32, small2)], small1 | small2),
            small1 | small2
        );
    }

    #[test]
    fn one_per_physical_core_keeps_lowest_smt_thread() {
        let cores = [(1, 0b0011), (1, 0b1100), (1, 0b11_0000), (1, 0b1100_0000)];
        assert_eq!(one_per_physical_core(&cores, 0b1111_1111), 0b0101_0101);
        assert_eq!(one_per_physical_core(&cores, 0b0011_1100), 0b0001_0100);
    }
}
