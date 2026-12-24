//! The layer's allocator of streamed memory, in place of the title's pager.
//!
//! **What it replaces.** The title's pager hands streamed resources
//! address ranges in two windows (A for the CPU, B for the GPU) and
//! maps pool pages under them with page-mapping calls on its own copy
//! queue. Here the windows are one
//! arena of ordinary title memory, write-watched like any plain reservation
//! (`crate::watch`), and nothing is mapped or unmapped in it: the
//! front end replaces the pager's entry points whole (`apps/larp`
//! `hooks::stream_pager`) and they call this module. `xmem_pager_init`
//! publishes the arena as both windows, so every address the title derives
//! from them (window B to A and back) is the arena address itself; the
//! title's own windows stay reserved and idle.
//!
//! **The arena.** A reservation of the window's size in the title's own
//! window's address range, made by the runtime as the title's plain
//! reservations are (`larp_hle` xmem `XMemVirtualAlloc`, registered in
//! `crate::regions`). Its pages are committed where the title's pager
//! mapped pool pages and decommitted where it unmapped them: a block's
//! first pages, as many as its chunk's size rounded to 64 KiB (the title
//! maps no more of a block), and a small page, at the hand-out; all of them
//! when the block or the emptied small page goes back to the free ones
//! (one a storage read still writes: when it leaves its rest). So what the
//! process has committed of the arena is what is handed out, and a title
//! or layer access to memory given back faults as it would on the console
//! once the unmap ran, where it read whatever the next owner wrote. The
//! layer's own reads of title memory at an address it holds from before a
//! release go through the kernel and fail there (`crate::safecopy`). Two
//! of its accesses come after the recording. The rectangle expansion
//! (`crate::draw`) reads its vertices at the submission: a streamed
//! buffer's only where a pipeline got no rectangle stage and its vertex
//! buffer is a piece (the pieces' line counts those reads). A deferred
//! read holds the pieces lock from checking the recorded identity through
//! copying the vertices. A released or reissued piece leaves the rectangles
//! zeroed and counted, even if its old system copy is still readable.
//! This deliberately suppresses stale geometry where the console could
//! read the next owner's bytes after reuse (larpcity larp aef59fad,
//! #6285).
//! A read-back's rows (`crate::host` `read_backs`) are written to the
//! address of the title's buffer object, which for a streamed buffer is
//! its piece's and no memory at all (`crate::pieces`).
//!
//! **The shapes.** As the title's pager hands them out:
//! - A chunk of over 61441 bytes gets a block of its own: 64 KiB pages, a
//!   power of two of them, aligned to the block's size, from a buddy
//!   allocator over the arena's pages ([`Buddy`]); the lowest free address
//!   that fits is taken.
//! - A smaller chunk gets 4 KiB slots in a small page (one 64 KiB page of 16
//!   slots); a chunk of the CPU (a resource map's virtual chunk) and one of
//!   the GPU (a physical chunk) never share a page. The first run of free
//!   slots that fits is taken, in the lowest page that has one.
//! - A map with a page count (`small_pages`, the trim of its last virtual
//!   chunk) gives back all of that chunk but its first slots: its page
//!   becomes a small page whose first `small_pages` slots stay handed out.
//!
//! **The budget.** The title's counter `g_mem_stream_pool_used` is kept as
//! the title's pager keeps it, under the title's own lock
//! (`g_xmem_pager_lock`, through the title's lock functions): a block adds
//! its chunk's size rounded to 64 KiB at the map's success, a new small
//! page adds 64 KiB, a small page emptied takes it back. A map whose
//! estimate does not fit under `g_mem_stream_pool_budget` is refused and
//! sets `g_mem_stream_starved`; a new small page is refused when the
//! counter stands at the budget. The peak is kept. This module keeps its
//! own count from what it holds, for the frame line beside the title's.
//!
//! **The GPU side.** Nothing of the arena is on the card: a buffer whose
//! memory lies in it has a piece of the layer's buffers (`crate::pieces`),
//! made from its bytes there and released when the memory comes back here
//! (a block, a small page's slots), and the ray-tracing structures named
//! in that memory end with it (`crate::rt::released`). Mip levels hold no
//! range of the arena: they are held under handles (`crate::mips`). A
//! loaded texture's bytes come with its chunk and go to the card under a
//! handle at the place; the pages that hold nothing else stay handed out
//! and committed, their content given up (`crate::streamed::placed`). Where
//! the title's pager would have unmapped pages of window B, the texture
//! events hear it (`crate::texevents::unmapped`).
//!
//! **Reads in flight.** The title's pager counts a block's users: a storage
//! read into a block holds it from its enqueue to its batch's poll, so a
//! block released meanwhile is not handed out again until the read is done.
//! Here a block or an emptied small page that a read the layer serves still
//! writes ([`install`]'s question, answered by the storage queue) rests
//! until it does not, and is looked at again before the next block is taken.
//! With `LARP_PAGER_SLOT_REST=1` (off by default; [`slot_rest`]) so do the
//! slots given back on a small page that still has other owners: those a
//! read still writes rest on their page, kept out of hand-outs, and are
//! looked at again when their class would otherwise take a new page. Off,
//! such slots are handed out again at once, as before.
//! The title's count leaves at the release, as the title's does.
//!
//! **Checks.** A wrong hand-out corrupts memory silently. Every hand-out is
//! taken from free space only, so two live ones cannot overlap; every
//! release is checked against what is live there (a block of that shape, or
//! slots all handed out), and one that does not match is refused and said
//! loudly ([`breach`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The pager's page and a small page's slot.
pub const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
/// The smallest chunk that gets a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: a chunk of 0 to 61441 bytes gets slots).
const BIG: u64 = 61442;
/// Orders of the buddy allocator: blocks of 1 to 2^MAX_ORDER pages.
const MAX_ORDER: usize = 20;

/// Where the title keeps what the allocator works with: offsets resolved to
/// addresses in its image.
#[derive(Clone, Copy, Debug)]
pub struct Title {
    /// `g_xmem_pager_lock` and the title's functions that take and give
    /// it (`fn(&lock)`).
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget` (eight bytes
    /// each), `g_mem_stream_starved` (a byte) and the peak of the used
    /// count (eight bytes).
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: [`CATEGORIES`] budgets of eight
    /// bytes each.
    pub categories: usize,
}

/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

/// Where the title keeps the allocator's lock and counters ([`install`]).
static TITLE: OnceLock<Title> = OnceLock::new();
/// The pool budget the launch asked for, in bytes; 0 for the title's own
/// ([`install`], [`lower_budget`]).
static ASKED: AtomicU64 = AtomicU64::new(0);
/// Whether a storage read the layer serves, not finished, writes `[at, at +
/// len)` (`larp_hle` dstorage `destination_in_flight`).
static IN_FLIGHT: OnceLock<fn(usize, usize) -> bool> = OnceLock::new();
/// The arena's start and length, from [`open`].
static ARENA: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// The length of the reservation [`open`] was given, which the title is told as its windows'
/// size (the arena is its whole 64 KiB pages).
static RESERVED: AtomicUsize = AtomicUsize::new(0);

/// Whether any of `[at, at + len)` lies in the address range of streamed memory: the
/// reservation published as the pager's windows, `[base, base + its size)` as the title tests
/// an address against them (false before [`open`]). No buffer of `crate::rt` that holds
/// ray-tracing structures has a card range that meets it, so a structure's card address is
/// never a prebuilt structure's title address, nor an address the title would rebase as one
/// of its windows'.
pub(crate) fn meets_window(at: u64, len: u64) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed) as u64, RESERVED.load(Relaxed) as u64);
    size != 0 && at < base + size && base < at.saturating_add(len.max(1))
}

/// Whether `[at, at + len)` lies in the arena (none before [`open`]).
pub(crate) fn in_arena(at: usize, len: usize) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed), ARENA[1].load(Relaxed));
    size != 0 && at >= base && at.checked_add(len).is_some_and(|end| end <= base + size)
}

/// The front end replaced the pager's entry points; `title` is where the
/// title keeps its lock and counters, `in_flight` whether a storage read
/// still writes a range, `budget` the pool budget the launch asked for in
/// place of the title's ([`lower_budget`]). Call before the title runs.
pub fn install(title: Title, in_flight: fn(usize, usize) -> bool, budget: Option<u64>) {
    let _ = TITLE.set(title);
    let _ = IN_FLIGHT.set(in_flight);
    ASKED.store(budget.unwrap_or(0), Relaxed);
}

/// `LARP_PAGER_SLOT_REST=1` (off by default): 4 KiB slots given back on a
/// small page that keeps other owners rest while a storage read still
/// writes them, as whole blocks and emptied small pages always do; off,
/// they are handed out again at once. Port of skuza-oss/vodka c21b51c
/// (#4232 by v8816), GPL-3.0. Read once; said once when on.
fn slot_rest() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PAGER_SLOT_REST").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "streamed memory: slots given back on a shared small page rest while a storage read still writes \
                 them (LARP_PAGER_SLOT_REST)"
            );
        }
        on
    })
}

/// `LARP_AUTO_STREAM_BUDGET=1` (upstream #1122, where it is always on; ours off by default):
/// where the launch asked for no stream budget and the card's own memory is under 10 GiB,
/// one is asked for ([`auto_stream_budget`]). Cards of 10 GiB and more never change.
fn auto_stream_budget_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_AUTO_STREAM_BUDGET").is_ok_and(|v| v.trim() == "1"))
}

/// The pool budget to lower the title's to: the launch's own where it asked for one, else,
/// on a card whose own memory (`physical`) is under 10 GiB, a third of the smaller of that
/// and the process's card budget (`process`), else none (the title's stands). Classed by the
/// card's physical memory, not the process budget, which moves with other processes and
/// `--card-budget`: a large card under pressure is not a small card. On an 8 GB card the
/// title's console-sized budget streams past what the card holds beside the title's other
/// memory and the layer's heaps; a third stays near the 2500 MB the setup guide gives
/// there. [`lower_budget`] still only ever lowers.
fn auto_stream_budget(asked: u64, process: u64, physical: u64) -> u64 {
    if asked != 0 {
        return asked;
    }
    if physical == 0 || physical >= (10 << 30) {
        return 0;
    }
    let third = (process.min(physical) / 3) & !0xFFFF;
    if third == 0 {
        return 0;
    }
    third.max(AUTO_FLOOR)
}

/// The least pool budget [`auto_stream_budget`] lowers the title's to (a multiple
/// of 64 KiB). On a 6 GB card (a process budget of about 5.1 GB) a third is about
/// 1.7 GB, which the title cannot fit what it must show in: it retries the refused
/// loads without end, leaves roads, faces and lights unloaded, and the run ends at
/// `larp-image+0x2279daa`. The same card at 2200 and 2500 MB ran 14 and 31 minutes
/// without that crash (larpcity/larp #5690, #3080).
const AUTO_FLOOR: u64 = 2400 << 20;

/// The budget the launch asked for (`larp run --stream-budget`) lowers
/// the title's category budgets in its ratio to the pool's; with `LARP_AUTO_STREAM_BUDGET=1` and none asked, one for a card under 10 GiB
/// ([`auto_stream_budget`]).
///
/// The title's budgets are constants its graphics init sets by the console
/// it sees (`xmem_set_stream_budgets`: the pool's and one for each
/// category), sized for a console's memory; it asks the system nothing.
/// The card's memory the layer takes for streamed textures and buffers
/// follows what the title streams, so a card with less memory than the
/// console needs the title to stream less, and the budgets are the title's
/// own means for that: its fit lowers the level caps of the lowest
/// priority owners of a category that is over its budget, and a hand-out
/// past the pool's is refused. Lowering the pool's alone would refuse
/// loads without telling the fit what to thin, hence the categories.
///
/// Only the categories are lowered; the pool's own budget stays the
/// title's. The pool also admits the loads the fit cannot thin, among
/// them what a map or the phone needs to open: lowered to the card's
/// target, those were refused again and again even after the categories
/// had been thinned, and the phone and map screens stayed black or late
/// and clothes and world textures stayed blurry. The pool is the title's
/// count of host memory, not the card's: what the card holds still obeys
/// the layer's own card budget (larpcity/larp #2411).
///
/// Called from [`open`]: the title's init calls the pager's init right
/// after it has set the budgets and has read the pool's for nothing but
/// that call's arguments, and no hand-out comes before it. A budget is a
/// multiple of 64 KiB, as the title counts its use (a small page is
/// refused where the use equals the budget). Only lower: one at or above
/// the title's leaves the title's.
fn lower_budget() {
    let asked = ASKED.load(Relaxed) & !0xFFFF;
    let source = if asked != 0 { "--stream-budget" } else { "LARP_AUTO_STREAM_BUDGET, for this card's memory" };
    let asked = if asked == 0 && auto_stream_budget_on() {
        let physical = crate::host::host().map_or(0, |h| h.adapter_memory());
        let process = crate::cardmem::figures().map_or(0, |f| f.budget);
        let auto = auto_stream_budget(0, process, physical);
        tracing::info!(
            physical_mb = physical >> 20,
            process_mb = process >> 20,
            asked_mb = auto >> 20,
            "streamed memory: a budget for this card's memory (LARP_AUTO_STREAM_BUDGET; none under 10 GiB is asked)"
        );
        auto
    } else {
        asked
    };
    if asked == 0 {
        return;
    }
    let t = title();
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let own = unsafe { (t.budget as *const u64).read_volatile() };
    if own == 0 || asked >= own {
        tracing::warn!(
            asked_mb = asked >> 20,
            title_mb = own >> 20,
            "streamed memory: the budget asked for ({}) is not below the title's, which stays",
            source
        );
        return;
    }
    let mut categories = [[0u64; 2]; CATEGORIES];
    let at = |i: usize| (t.categories + i * 8) as *mut u64;
    // SAFETY: the title's ten budgets, eight bytes each, in its mapped
    // image; its init thread is in the pager's init and nothing reads
    // them before a hand-out.
    let titles: [u64; CATEGORIES] = std::array::from_fn(|i| unsafe { at(i).read_volatile() });
    let lowered = if keep_small_categories() {
        category_budgets(titles, asked, own)
    } else {
        titles.map(|c| scaled_category(c, asked, own))
    };
    for (i, c) in categories.iter_mut().enumerate() {
        *c = [titles[i], lowered[i]];
        if c[1] != c[0] {
            // SAFETY: as above.
            unsafe { at(i).write_volatile(c[1]) };
        }
    }
    let mb = |i: usize| categories.iter().map(|c| format!("{:.1}", c[i] as f64 / 1048576.0)).collect::<Vec<_>>().join(", ");
    tracing::info!(
        "streamed memory: the title's category budgets lowered in the ratio of {} MB ({}) to its pool's {} MB, from {} MB to {} MB; the pool's own budget stays the title's",
        asked >> 20,
        source,
        own >> 20,
        mb(0),
        mb(1)
    );
}

/// `LARP_KEEP_SMALL_STREAM=1` (off by default): the categories of at most [`SMALL_CATEGORY`] keep the title's
/// budget when the pool's is lowered ([`category_budgets`]); otherwise all ten scale by the pool's ratio.
fn keep_small_categories() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_KEEP_SMALL_STREAM").is_ok_and(|v| v.trim() == "1"))
}

/// The largest of the title's category budgets [`lower_budget`] leaves at the title's size with
/// `LARP_KEEP_SMALL_STREAM=1`. The title sets categories 5 to 8 to 16, 8, 16 and 1 MiB on Series S and 64, 8, 64
/// and 1 MiB on Series X (what the map and the interface stream); the world's five are 80 MiB and more on both.
const SMALL_CATEGORY: u64 = 64 << 20;

/// The title's category budgets (`title`) once the pool's goes from `own` to `asked` ([`lower_budget`]), each a
/// multiple of 64 KiB where lowered. A small category (at most [`SMALL_CATEGORY`]) keeps the title's budget:
/// lowering those with the pool left the map screen on its loading screen for good, for at most some tens of MB
/// saved. A larger one is lowered by the pool's ratio, and further where that and the kept small ones together
/// would pass the lowered pool: the large ones absorb what the small ones keep. A pool too small for the small
/// ones alone lowers all of them in its ratio. Port of larpcity/larp 6d2d5b59d5 (from vodka-rdna bdfbcd7a9),
/// GPL-3.0.
fn category_budgets(title: [u64; CATEGORIES], asked: u64, own: u64) -> [u64; CATEGORIES] {
    let ratio = |c: u64, to: u64, from: u64| (u128::from(c) * u128::from(to) / u128::from(from)) as u64;
    let sum = |small: bool| {
        let them = title.iter().filter(|&&c| (c <= SMALL_CATEGORY) == small);
        them.fold(0u64, |s, &c| s.saturating_add(c))
    };
    let (kept, large) = (sum(true), sum(false));
    if own == 0 {
        return title;
    }
    if kept >= asked {
        return title.map(|c| ratio(c, asked, own) & !0xFFFF);
    }
    // The large ones in the pool's ratio, or in that of what the small ones leave of the pool where the pool's
    // would pass it.
    let (to, from) = if ratio(large, asked, own) <= asked - kept { (asked, own) } else { (asked - kept, large) };
    title.map(|c| if c <= SMALL_CATEGORY { c } else { ratio(c, to, from) & !0xFFFF })
}

/// A category budget `budget` lowered in the ratio of the target `asked` to
/// the title's pool budget `own` (`asked < own`), a multiple of 64 KiB as
/// the title counts ([`lower_budget`]).
fn scaled_category(budget: u64, asked: u64, own: u64) -> u64 {
    ((u128::from(budget) * u128::from(asked) / u128::from(own.max(1))) as u64) & !0xFFFF
}

/// The arena `[base, base + len)` was reserved (in place of
/// `xmem_pager_init`): hand-outs come from it from now on.
pub fn open(base: usize, len: usize) {
    let pages = (len / PAGE) as u32;
    RESERVED.store(len, Relaxed);
    ARENA[0].store(base, Relaxed);
    ARENA[1].store(pages as usize * PAGE, Relaxed);
    *state() = Some(State::new(base, pages));
    lower_budget();
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", pages as usize * PAGE),
        "streamed memory: the layer's allocator serves the pager's hand-outs from this arena (both of the pager's \
         windows)"
    );
    // A structure buffer made before the range was known may meet it (counted).
    crate::rt::window_opened(base as u64, len as u64);
}

/// The arena of `len` bytes could not be reserved: the pager's windows
/// stay unset (said).
pub fn not_reserved(len: usize) {
    tracing::error!(
        len = format_args!("{len:#x}"),
        "streamed memory: the arena could not be reserved; the pager's windows stay unset"
    );
}

fn title() -> &'static Title {
    TITLE.get().expect("the allocator is installed before the title runs")
}

/// The title's lock, held while this lives.
struct Locked(&'static Title);

impl Locked {
    fn take() -> Locked {
        let t = title();
        // SAFETY: the title's lock function on its lock, as its pager calls it.
        let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(t.lock_fn) };
        lock(t.lock);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
    }
}

impl Locked {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes in its image; written
        // under the lock this holds.
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    fn set_used(&self, v: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        // SAFETY: the title's flag, a byte in its image.
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
    }
    fn peak(&self) {
        let used = self.used();
        // SAFETY: the title's peak, eight bytes in its image.
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < used {
                peak.write_volatile(used);
            }
        }
    }
}

/// What a block was handed out for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk: the GPU's.
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
}

/// A small page: whether it holds GPU chunks, which of its 16 slots are
/// handed out, and which given back still rest under a storage read
/// ([`slot_rest`]; none with it off).
#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
    resting: u16,
}

impl Small {
    /// The slots no hand-out may take: the live ones and the resting ones.
    fn occupied(self) -> u16 {
        self.used | self.resting
    }
}

/// The longest run of free slots in a small page's bitmap: its start and
/// length.
fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

/// The first run of `n` free slots in a small page's bitmap.
fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=16 - n).find(|&slot| used & (mask << slot) == 0)
}

/// The buddy allocator over the arena's pages: free blocks by order, each
/// at a page aligned to its size.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        while at < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| at % (1 << k) == 0 && at as u64 + (1u64 << k) <= pages as u64)
                .unwrap_or(0);
            free[order as usize].insert(at);
            at += 1 << order;
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits.
    fn take(&mut self, order: usize) -> Option<u32> {
        let (mut k, at) =
            (order..=MAX_ORDER).filter_map(|k| Some((k, *self.free[k].first()?))).min_by_key(|&(_, at)| at)?;
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            self.free[k].insert(at + (1 << k));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }
}

/// The order of the block for `bytes`: the power of two of pages that holds
/// them.
fn order_for(bytes: u64) -> usize {
    let pages = bytes.div_ceil(PAGE as u64).max(1);
    pages.next_power_of_two().trailing_zeros() as usize
}

fn round64k(bytes: u64) -> u64 {
    bytes.wrapping_add(0xFFFF) & !0xFFFF
}

struct State {
    base: usize,
    pages: u32,
    buddy: Buddy,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page, and per class (CPU 0, GPU 1) and longest free
    /// run (1 to 16) the pages that have it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    /// Blocks given back while a storage read still wrote them (first
    /// page, order and committed pages): free again once it does not
    /// ([`State::settle`]).
    resting: Vec<(u32, usize, u32)>,
    /// Small pages with live slots and some resting ones, each once
    /// ([`State::settle_slots`]).
    resting_small: Vec<u32>,
    /// Whether slots given back on a shared page may rest ([`slot_rest`]).
    rest_slots: bool,
    /// What is handed out, by the allocator's own count: blocks of chunks
    /// (their chunks' bytes rounded to 64 KiB), small pages (64 KiB each).
    counted: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The last runs of arena pages given back to the system, for the crash report ([`crash_address`]):
/// first page and count in one word, and `GetTickCount64` then. Written under the state's lock,
/// read with none.
const GONE: usize = 1024;
static GONE_RUNS: [[AtomicU64; 2]; GONE] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; GONE];
static GONE_COUNT: AtomicUsize = AtomicUsize::new(0);

fn tick_ms() -> u64 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

fn note_gone(page: u32, pages: u32) {
    let n = GONE_COUNT.fetch_add(1, Relaxed);
    let [run, at] = &GONE_RUNS[n % GONE];
    run.store(u64::from(page) << 32 | u64::from(pages), Relaxed);
    at.store(tick_ms(), Relaxed);
}

/// The last giving back of the arena page `page` still remembered: how many ms before `now`, the
/// run's first page and its pages.
fn gone_of(page: u32, now: u64) -> Option<(u64, u32, u32)> {
    let count = GONE_COUNT.load(Relaxed);
    (1..=count.min(GONE)).find_map(|back| {
        let [run, at] = &GONE_RUNS[(count - back) % GONE];
        let (run, at) = (run.load(Relaxed), at.load(Relaxed));
        let (first, pages) = ((run >> 32) as u32, run as u32);
        (page >= first && page - first < pages).then(|| (now.saturating_sub(at), first, pages))
    })
}

/// For the crash report: what the allocator knows of `address`; empty outside the arena. Waits
/// for no lock.
pub(crate) fn crash_address(address: usize) -> String {
    if !in_arena(address, 1) {
        return String::new();
    }
    let state = match STATE.try_lock() {
        Ok(state) => Some(state),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    };
    let base = ARENA[0].load(Relaxed);
    let page = ((address - base) / PAGE) as u32;
    let held = match state.as_deref() {
        Some(Some(state)) => state.holds(page),
        Some(None) => "no allocator".to_owned(),
        None => "the allocator's lock is held, its records not read".to_owned(),
    };
    let gone = match gone_of(page, tick_ms()) {
        Some((ms, first, pages)) => format!("given back {ms} ms ago with {pages} pages from page {first}"),
        None => format!("not among the last {} givings back", GONE_COUNT.load(Relaxed).min(GONE)),
    };
    format!(
        "  streamed memory (arena {base:#x}+{:#x}): the address is page {page} (+{:#x}); {held}; {gone}",
        ARENA[1].load(Relaxed),
        (address - base) % PAGE
    )
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn new(base: usize, pages: u32) -> State {
        State {
            base,
            pages,
            buddy: Buddy::new(pages),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            resting: Vec::new(),
            resting_small: Vec::new(),
            rest_slots: slot_rest(),
            counted: 0,
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base + page as usize * PAGE
    }

    /// What holds the arena page `page` now.
    fn holds(&self, page: u32) -> String {
        if let Some((&first, block)) = self.blocks.range(..=page).next_back()
            && page - first < 1 << block.order
        {
            let past = if page - first < block.committed { "a committed page of" } else { "past the committed pages of" };
            return format!("{past} a live block at page {first} ({} pages, {} committed)", 1u32 << block.order, block.committed);
        }
        if let Some(small) = self.small.get(&page) {
            return format!("a live small page (slots out {:#06x}, resting {:#06x})", small.used, small.resting);
        }
        if self.resting.iter().any(|&(first, order, _)| page >= first && page - first < 1 << order) {
            return "a block given back that rests under a storage read".to_owned();
        }
        "nothing is handed out there".to_owned()
    }

    /// The arena page of `address`, if it lies in the arena.
    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = (off / PAGE) as u32;
        (page < self.pages).then_some(page)
    }

    /// Whether a storage read still writes the block of 2^`order` pages at
    /// `page`. Asks the scheduler's destination index with the allocator's
    /// lock held: counted, with its time.
    fn written(&self, page: u32, order: usize) -> bool {
        Self::written_range(self.address(page), PAGE << order)
    }

    /// Whether a storage read still writes any of `[at, at + len)`: as
    /// [`State::written`].
    fn written_range(at: usize, len: usize) -> bool {
        let Some(f) = IN_FLIGHT.get() else { return false };
        let started = std::time::Instant::now();
        let written = f(at, len);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        written
    }

    /// The slots of `mask` (not empty) on `page` that a storage read still
    /// writes. The answer comes from the reads themselves, so overlapping,
    /// failed and cancelled ones need no count here; the span is asked about
    /// first, each slot only if it meets one.
    fn written_slots(&self, page: u32, mask: u16) -> u16 {
        let base = self.address(page);
        let first = mask.trailing_zeros() as usize;
        let end = 16 - mask.leading_zeros() as usize;
        if !Self::written_range(base + first * SLOT, (end - first) * SLOT) {
            return 0;
        }
        if end == first + 1 {
            return mask;
        }
        (first..end)
            .filter(|&i| mask >> i & 1 != 0 && Self::written_range(base + i * SLOT, SLOT))
            .fold(0, |written, i| written | 1 << i)
    }

    /// The class's resting slots that no read writes any more become free.
    fn settle_slots(&mut self, gpu: bool) {
        let mut pages = std::mem::take(&mut self.resting_small);
        pages.retain(|&page| {
            let mut s = self.small[&page];
            if s.gpu == gpu {
                let still = self.written_slots(page, s.resting);
                if still != s.resting {
                    s.resting = still;
                    self.set_small(page, s);
                }
            }
            s.resting != 0
        });
        self.resting_small = pages;
    }

    /// The lowest small page of the class with `n` free slots in a row.
    fn page_with_run(&self, n: u32, gpu: bool) -> Option<u32> {
        (n as usize..=16).filter_map(|run| self.runs[usize::from(gpu)][run].first().copied()).min()
    }

    /// A block nothing holds any more, its first `committed` pages
    /// committed, goes back to the free ones and its pages to the system,
    /// unless a storage read still writes it: then it rests as it is.
    fn give(&mut self, page: u32, order: usize, committed: u32) {
        if self.written(page, order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else {
            self.decommit(page, committed);
            self.buddy.give(page, order);
        }
    }

    /// The resting blocks whose reads are done go back to the free ones.
    fn settle(&mut self) {
        if self.resting.is_empty() {
            return;
        }
        let resting = std::mem::take(&mut self.resting);
        for (page, order, committed) in resting {
            if self.written(page, order) {
                self.resting.push((page, order, committed));
            } else {
                self.decommit(page, committed);
                self.buddy.give(page, order);
            }
        }
    }

    /// Commits `pages` pages from `page`, which a hand-out takes from the
    /// free ones (none of them committed); false if the host refused.
    fn commit(&self, page: u32, pages: u32) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let _zone = larp_tracy::zone_fine!("streamed: arena pages committed");
        let started = std::time::Instant::now();
        let (at, len) = (self.address(page), pages as usize * PAGE);
        // SAFETY: inside the arena's reservation, which is ours.
        let done = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if done.is_null() {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to commit pages of the arena; the hand-out is refused"
            );
            return false;
        }
        add(COMMITS, 1);
        COMMITTED.fetch_add(len as u64, Relaxed);
        true
    }

    /// The `pages` committed pages from `page`, of a block that goes back
    /// to the free ones, go back to the system. Refused (said): they stay
    /// committed and counted, a later hand-out's commit finds them so, and
    /// the count of committed bytes runs high by them from then on.
    fn decommit(&self, page: u32, pages: u32) {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let _zone = larp_tracy::zone_fine!("streamed: arena pages decommitted");
        let started = std::time::Instant::now();
        let (at, len) = (self.address(page), pages as usize * PAGE);
        // SAFETY: pages of the arena's reservation that nothing is handed
        // out in and no storage read writes (`give`, `settle`).
        let done = unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) } != 0;
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !done {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to decommit pages of the arena; they stay committed"
            );
            return;
        }
        add(DECOMMITS, 1);
        COMMITTED.fetch_sub(len as u64, Relaxed);
        note_gone(page, pages);
    }

    /// A block that holds `bytes`, handed out as `kind`: it counts `bytes`
    /// (a multiple of 64 KiB).
    fn block(&mut self, bytes: u64, kind: Kind) -> Option<usize> {
        let order = order_for(bytes);
        self.settle();
        let Some(page) = self.buddy.take(order) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        let committed = (round64k(bytes) / PAGE as u64) as u32;
        if !self.commit(page, committed) {
            self.buddy.give(page, order);
            add(REFUSED_ROOM, 1);
            return None;
        }
        self.blocks.insert(page, Block { order: order as u8, kind, committed });
        self.counted += round64k(bytes);
        Some(self.address(page))
    }

    /// Gives back the block at `address` that was handed out as `kind` for
    /// `bytes`: its bytes counted, or None (said) if no such block is live.
    fn unblock(&mut self, address: usize, bytes: u64, kind: Kind, what: &str) -> Option<Block> {
        let page = self.page_of(address).filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            breach(format_args!("{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"));
            return None;
        };
        if b.kind != kind || (PAGE << b.order) < round64k(bytes) as usize {
            breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                PAGE << b.order
            ));
            return None;
        }
        // Lock order: pager then pieces. Finish any deferred vertex copy
        // and invalidate its identity before decommitting or reusing the block.
        crate::pieces::released(address, PAGE << b.order);
        self.blocks.remove(&page);
        self.give(page, b.order as usize, b.committed);
        self.counted = self.counted.saturating_sub(round64k(bytes));
        crate::rt::released(address, PAGE << b.order);
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        let occupied = s.occupied();
        let run = if occupied == u16::MAX { 0 } else { longest_free(occupied).1 } as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.gpu)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
        }
        self.index(page, s, true);
    }

    /// `n` slots (1 to 16) in a small page of the class, from an existing
    /// page if one has them; a new page adds 64 KiB to the title's count,
    /// unless it stands at the budget. Resting slots of the class are looked
    /// at again only when no page of it has room (each look asks the storage
    /// queue under both locks).
    fn slots(&mut self, t: &Locked, n: u32, gpu: bool) -> Option<usize> {
        if n <= 15 {
            let mut found = self.page_with_run(n, gpu);
            if found.is_none() && !self.resting_small.is_empty() {
                self.settle_slots(gpu);
                found = self.page_with_run(n, gpu);
            }
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot = first_fit(s.occupied(), n).expect("a page indexed by its longest free run has it");
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return Some(self.address(page) + slot as usize * SLOT);
            }
        }
        if t.used() == t.budget() {
            add(REFUSED_BUDGET, 1);
            return None;
        }
        self.settle();
        let Some(page) = self.buddy.take(0) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        if !self.commit(page, 1) {
            self.buddy.give(page, 0);
            add(REFUSED_ROOM, 1);
            return None;
        }
        t.set_used(t.used() + PAGE as u64);
        self.counted += PAGE as u64;
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16, resting: 0 });
        add(SMALL_PAGES, 1);
        Some(self.address(page))
    }

    /// Gives back `n` slots from `address` (the title's
    /// `xmem_pager_free_small`): a page handed out as a one-page block
    /// becomes a small page first, all of its slots handed out; a small page
    /// emptied goes back, and takes 64 KiB from the title's count.
    /// Returns the longest run of free slots the page then has, by its
    /// class, for the refusal back-off's wake-up ([`notify_freed`]).
    /// `published`: the title saw the slots (a refused map's never were, and
    /// came from space no read writes), so a read may still write them; on a
    /// page that keeps other owners those it writes rest ([`slot_rest`]).
    fn unslot(&mut self, t: &Locked, address: usize, n: u32, what: &str, published: bool) -> FreedSlots {
        let Some(page) = self.page_of(address) else {
            breach(format_args!("{what}: {address:#x} is outside the arena; nothing is given back"));
            return FreedSlots::default();
        };
        let slot = ((address - self.address(page)) / SLOT) as u32;
        if n == 0 || slot + n > 16 || address % SLOT != 0 {
            breach(format_args!(
                "{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return FreedSlots::default();
        }
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.order == 0 => {
                    let gpu = b.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(page, Small { gpu, used: u16::MAX, resting: 0 });
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!(
                        "{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return FreedSlots::default();
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            breach(format_args!(
                "{what}: {n} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return FreedSlots::default();
        }
        // As in unblock, wait for the copy before publishing free slots.
        // A page with live siblings is immediately reusable via set_small,
        // but for the slots a storage read still writes, with the switch on.
        crate::pieces::released(address, n as usize * SLOT);
        crate::rt::released(address, n as usize * SLOT);
        s.used &= !mask;
        if s.used != 0 {
            let written = if self.rest_slots && published { self.written_slots(page, mask) } else { 0 };
            if written != 0 {
                if s.resting == 0 {
                    self.resting_small.push(page);
                }
                s.resting |= written;
                add(RESTED_SLOTS, u64::from(written.count_ones()));
            }
            self.set_small(page, s);
            return FreedSlots::single(s.gpu, longest_free(s.occupied()).1);
        }
        // Emptied: the whole page goes through give's check (it rests whole
        // while a read still writes any of it).
        if s.resting != 0 {
            self.resting_small.retain(|&p| p != page);
        }
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give(page, 0, 1);
        t.set_used(t.used().wrapping_sub(PAGE as u64));
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
        // The title's pager unmaps it for both processors.
        let at = self.address(page);
        crate::texevents::unmapped(at, PAGE);
        FreedSlots::single(s.gpu, MAX_REUSABLE_SLOTS as u32)
    }
}

/// A chunk of a resource map, 24 bytes from +16: `{source, destination,
/// size}`; the virtual chunks first.
///
/// # Safety
/// `map` is a live resource map with at least `i + 1` chunks.
unsafe fn chunk(map: *mut u8, i: usize) -> *mut u64 {
    // SAFETY: by the contract.
    unsafe { map.add(16 + 24 * i).cast::<u64>() }
}

// The refusal back-off: a port of larpcity/larp #3746 as skuza-oss/vodka
// carries it (bcda79bd, "pager backoff"), by hand onto this allocator.
//
// The title's streaming threads retry a refused hand-out at once, in a loop:
// with the pool full (its budget, or no room or slots of the size in the
// arena) each retry takes the title's pager lock and the state's and is
// refused again, until something is given back. A thread refused
// [`REFUSAL_SPIN_THRESHOLD`] times in a row with nothing given back between
// then yields its core at each refusal (larpcity #6659, [`backoff_refusal`]);
// with `LARP_REFUSAL_PARK=1` it waits instead, with no lock held, until a
// release that could satisfy it ([`notify_freed`]: the pool's use fell, or a
// small page of its class has a free run as long as it asks) or
// [`REFUSAL_BACKOFF`] at most. Short bursts are not slowed; a hand-out that
// succeeds clears the thread's streaks. `LARP_PAGER_BACKOFF=0` turns it off.

/// The longest run of slots a small page already counted can hand out: a
/// chunk of 16 slots needs a page of its own, from the budget.
const MAX_REUSABLE_SLOTS: usize = 15;
const REFUSAL_KINDS: usize = 1 + 2 * MAX_REUSABLE_SLOTS;
/// Refusals in a row, with nothing given back, before a thread waits.
const REFUSAL_SPIN_THRESHOLD: u32 = 16;
/// The longest wait for a release.
const REFUSAL_BACKOFF: Duration = Duration::from_millis(1);

/// Refused hand-outs since the start, and the back-off's waits: in all,
/// those a release ended before their time, and their nanoseconds.
static REFUSALS: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static WAITS_WOKEN: AtomicU64 = AtomicU64::new(0);
static WAITED_NS: AtomicU64 = AtomicU64::new(0);
/// Refusals past the burst that yielded the core instead of waiting
/// ([`backoff_refusal`]).
static YIELDS: AtomicU64 = AtomicU64::new(0);

fn backoff_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PAGER_BACKOFF").map_or(true, |v| v.trim() != "0"))
}

/// The longest run of free slots a release left in a small page, by the
/// page's class (CPU or GPU).
#[derive(Clone, Copy, Default)]
struct FreedSlots {
    cpu_run: u32,
    gpu_run: u32,
}

impl FreedSlots {
    fn single(gpu: bool, run: u32) -> Self {
        if gpu { Self { cpu_run: 0, gpu_run: run } } else { Self { cpu_run: run, gpu_run: 0 } }
    }

    fn merge(&mut self, other: Self) {
        self.cpu_run = self.cpu_run.max(other.cpu_run);
        self.gpu_run = self.gpu_run.max(other.gpu_run);
    }
}

/// A count of releases for each of `N` kinds of wait, and the one condition
/// variable the waiters of all of them sleep on.
struct FreeSignal<const N: usize> {
    generations: [AtomicU64; N],
    waiters: [AtomicUsize; N],
    wait: (Mutex<()>, Condvar),
}

impl<const N: usize> FreeSignal<N> {
    const fn new() -> Self {
        Self {
            generations: [const { AtomicU64::new(0) }; N],
            waiters: [const { AtomicUsize::new(0) }; N],
            wait: (Mutex::new(()), Condvar::new()),
        }
    }

    fn epoch(&self, idx: usize) -> u64 {
        self.generations[idx].load(Ordering::Acquire)
    }

    /// A release for the kinds `0..count`: their counts move on, and their
    /// waiters, if any, are woken.
    fn notify_up_to(&self, count: usize) {
        let limit = count.min(N);
        if limit == 0 {
            return;
        }
        for g in &self.generations[..limit] {
            g.fetch_add(1, Ordering::SeqCst);
        }
        if self.waiters[..limit].iter().any(|w| w.load(Ordering::SeqCst) != 0) {
            // Taken so that a waiter between its check and its sleep is
            // asleep before the notice.
            drop(self.wait.0.lock().unwrap_or_else(|e| e.into_inner()));
            self.wait.1.notify_all();
        }
    }

    /// Sleeps until kind `idx`'s count leaves `epoch`, or `backoff`; true if
    /// a release ended it.
    fn wait(&self, idx: usize, epoch: u64, backoff: Duration) -> bool {
        let guard = self.wait.0.lock().unwrap_or_else(|e| e.into_inner());
        let _waiter = WaiterGuard::enter(&self.waiters[idx]);
        if self.generations[idx].load(Ordering::SeqCst) != epoch {
            return true;
        }
        let (_guard, timeout) = self
            .wait
            .1
            .wait_timeout_while(guard, backoff, |_| self.generations[idx].load(Ordering::Acquire) == epoch)
            .unwrap_or_else(|e| e.into_inner());
        !timeout.timed_out()
    }
}

struct WaiterGuard<'a>(&'a AtomicUsize);

impl<'a> WaiterGuard<'a> {
    fn enter(waiters: &'a AtomicUsize) -> Self {
        waiters.fetch_add(1, Ordering::SeqCst);
        Self(waiters)
    }
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

static BUDGET_FREE: FreeSignal<1> = FreeSignal::new();
static CPU_SLOT_FREE: FreeSignal<MAX_REUSABLE_SLOTS> = FreeSignal::new();
static GPU_SLOT_FREE: FreeSignal<MAX_REUSABLE_SLOTS> = FreeSignal::new();

/// What a refused hand-out waits for: the pool's use to fall (a block, a
/// new small page, the title's estimate), or a free run of `n` slots in a
/// small page of its class.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RefusalKind {
    Budget,
    CpuSlots(u32),
    GpuSlots(u32),
}

impl RefusalKind {
    /// The kind for a map refused at its chunk of `size` bytes.
    fn for_failed_chunk(size: u64, gpu: bool) -> Self {
        if size >= BIG {
            return Self::Budget;
        }
        let slots = slots_for(size);
        if slots > MAX_REUSABLE_SLOTS as u32 {
            return Self::Budget;
        }
        if gpu { Self::GpuSlots(slots) } else { Self::CpuSlots(slots) }
    }

    fn slot_index(n: u32) -> usize {
        (n as usize).saturating_sub(1).min(MAX_REUSABLE_SLOTS - 1)
    }

    fn spin_index(self) -> usize {
        match self {
            Self::Budget => 0,
            Self::CpuSlots(n) => 1 + Self::slot_index(n),
            Self::GpuSlots(n) => 1 + MAX_REUSABLE_SLOTS + Self::slot_index(n),
        }
    }

    fn epoch(self) -> u64 {
        match self {
            Self::Budget => BUDGET_FREE.epoch(0),
            Self::CpuSlots(n) => CPU_SLOT_FREE.epoch(Self::slot_index(n)),
            Self::GpuSlots(n) => GPU_SLOT_FREE.epoch(Self::slot_index(n)),
        }
    }

    fn wait(self, epoch: u64, backoff: Duration) -> bool {
        match self {
            Self::Budget => BUDGET_FREE.wait(0, epoch, backoff),
            Self::CpuSlots(n) => CPU_SLOT_FREE.wait(Self::slot_index(n), epoch, backoff),
            Self::GpuSlots(n) => GPU_SLOT_FREE.wait(Self::slot_index(n), epoch, backoff),
        }
    }
}

/// After a release, with no lock held: one that lowered the pool's use
/// wakes every kind; one that only freed slots, the slot kinds of runs up to
/// the longest it left.
fn notify_freed(freed_budget: bool, freed_slots: FreedSlots) {
    if freed_budget {
        BUDGET_FREE.notify_up_to(1);
        CPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS);
        GPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS);
    } else {
        CPU_SLOT_FREE.notify_up_to(freed_slots.cpu_run as usize);
        GPU_SLOT_FREE.notify_up_to(freed_slots.gpu_run as usize);
    }
}

#[derive(Clone, Copy, Default)]
struct RefusalSpin {
    epoch: u64,
    streak: u32,
}

thread_local! {
    static REFUSAL_SPIN: std::cell::RefCell<[RefusalSpin; REFUSAL_KINDS]> =
        const { std::cell::RefCell::new([RefusalSpin { epoch: 0, streak: 0 }; REFUSAL_KINDS]) };
    static REFUSAL_SPIN_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn reset_refusal_spin() {
    if REFUSAL_SPIN_ACTIVE.replace(false) {
        REFUSAL_SPIN.with(|cell| cell.borrow_mut().iter_mut().for_each(|spin| spin.streak = 0));
    }
}

/// Counts the refusal in this thread's streak for its kind; past
/// [`REFUSAL_SPIN_THRESHOLD`] with nothing given back since the streak
/// began, waits for a release, `backoff` at most. With no lock held.
/// True if it waited.
fn backoff_refusal_with(kind: RefusalKind, backoff: Duration) -> bool {
    if backoff.is_zero() {
        return false;
    }
    let epoch = kind.epoch();
    if !note_refusal(kind, epoch) {
        return false;
    }
    let start = Instant::now();
    let woken = kind.wait(epoch, backoff);
    WAITS.fetch_add(1, Relaxed);
    WAITS_WOKEN.fetch_add(u64::from(woken), Relaxed);
    WAITED_NS.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
    true
}

/// Counts one refusal of `kind` in this thread's streak at `epoch`: true
/// once the streak is past [`REFUSAL_SPIN_THRESHOLD`] with nothing given
/// back since it began.
fn note_refusal(kind: RefusalKind, epoch: u64) -> bool {
    let past_threshold = REFUSAL_SPIN.with(|cell| {
        let mut spins = cell.borrow_mut();
        let spin = &mut spins[kind.spin_index()];
        if spin.streak == 0 || spin.epoch != epoch {
            *spin = RefusalSpin { epoch, streak: 1 };
            false
        } else {
            spin.streak = spin.streak.saturating_add(1);
            spin.streak > REFUSAL_SPIN_THRESHOLD
        }
    });
    REFUSAL_SPIN_ACTIVE.set(true);
    past_threshold
}

/// `LARP_REFUSAL_PARK=1` (or `on`, `true`, `yes`): the title's refusal path
/// parks past the burst as before ([`backoff_refusal`]), for hosts where the
/// yield's core use shows. Read once.
fn refusal_park() -> bool {
    static PARK: OnceLock<bool> = OnceLock::new();
    *PARK.get_or_init(|| {
        let park = std::env::var("LARP_REFUSAL_PARK")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
        tracing::info!(park, "streamed memory: refusal streaks yield the core (LARP_REFUSAL_PARK=1: park up to 1 ms as before)");
        park
    })
}

/// The title's refusal path: past the burst, give the core away
/// ([`std::thread::yield_now`]) instead of parking, unless [`refusal_park`]
/// asks for the park.
///
/// A timed park is rounded up to the OS timer tick, about 15.6 ms on
/// Windows at the default resolution, not [`REFUSAL_BACKOFF`]. When the
/// title's own frame thread waits on a streamed load while the pool is full,
/// every refusal then costs a tick: a few hundred of them froze play for
/// 0.5-4 s at a time in larpcity's matched run (RTX 3070 8 GB: 11 freezes
/// over 0.5 s on one route, none with the park off). A yield returns at once
/// when nothing else is ready to run, and hands the core to the threads that
/// free memory when something is, so the threshold still eases the core and
/// the locks without the title's thread sleeping out a timer tick. The
/// streak is counted as before ([`note_refusal`]).
fn backoff_refusal(kind: RefusalKind) {
    if !backoff_on() {
        return;
    }
    if refusal_park() {
        backoff_refusal_with(kind, REFUSAL_BACKOFF);
    } else if note_refusal(kind, kind.epoch()) {
        YIELDS.fetch_add(1, Relaxed);
        std::thread::yield_now();
    }
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk of
/// the map gets its memory (the destination of each written in the map,
/// the map's base the first chunk's), or none does. True if they did.
///
/// # Safety
/// `map` is the title's resource map (`virtual_count` at +0,
/// `physical_count` at +1, the base at +8, the chunks from +16), alive and
/// the caller's for the call.
pub unsafe fn alloc_map(map: *mut u8) -> bool {
    let t = Locked::take();
    // SAFETY: by the contract.
    let result = unsafe { alloc_map_locked(&t, map) };
    // The back-off waits with no lock held: the title's and the state's
    // (dropped at the end of `alloc_map_locked`) are free for the frees that
    // end it.
    drop(t);
    match result {
        Ok(()) => {
            reset_refusal_spin();
            true
        }
        Err(kind) => {
            REFUSALS.fetch_add(1, Relaxed);
            if let Some(kind) = kind {
                backoff_refusal(kind);
            }
            false
        }
    }
}

/// [`alloc_map`] with the title's lock held: the refusal's kind for the
/// back-off on a refusal (none for one the back-off has nothing to wait for).
///
/// # Safety
/// As [`alloc_map`].
unsafe fn alloc_map_locked(t: &Locked, map: *mut u8) -> Result<(), Option<RefusalKind>> {
    // SAFETY: the map's header and chunks, by the contract.
    let (virtuals, physicals) = unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) };
    let count = virtuals + physicals;
    // SAFETY: as above.
    let size = |i: usize| unsafe { chunk(map, i).add(2).read_unaligned() };
    // The title's estimate before any hand-out: blocks by their 64 KiB, the
    // slots of the small chunks (4 KiB each, summed in 32 bits) by the 64
    // KiB pages they would fill together.
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        let s = size(i);
        if s.wrapping_add(4095) < 0x10000 {
            slots = slots.wrapping_add((s.wrapping_add(4095) & 0xF000) as u32);
        } else {
            blocks = blocks.wrapping_add(round64k(s));
        }
    }
    let total = blocks.wrapping_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000));
    if t.used().wrapping_add(total) > t.budget() {
        t.starve();
        add(REFUSED_BUDGET, 1);
        return Err(Some(RefusalKind::Budget));
    }
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's hand-out before the arena was opened; it is refused"));
        return Err(None);
    };
    let mut done = 0;
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        let at = if s < BIG {
            st.slots(t, slots_for(s), gpu)
        } else {
            st.block(round64k(s), if gpu { Kind::Gpu } else { Kind::Cpu })
        };
        let Some(at) = at else { break };
        // SAFETY: as above.
        unsafe { chunk(map, i).add(1).write_unaligned(at as u64) };
        done += 1;
    }
    if done < count {
        let kind = RefusalKind::for_failed_chunk(size(done), done >= virtuals);
        // What was handed out goes back, the last first; the title's count
        // keeps only what its small pages did.
        for i in (0..done).rev() {
            let s = size(i);
            // SAFETY: as above.
            let at = unsafe { chunk(map, i).add(1).read_unaligned() } as usize;
            if s < BIG {
                let _ = st.unslot(t, at, slots_for(s), "a refused map's hand-out back", false);
            } else {
                let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
                let _ = st.unblock(at, round64k(s), kind, "a refused map's hand-out back");
            }
        }
        add(REFUSED_MAPS, 1);
        return Err(Some(kind));
    }
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        if s >= BIG {
            t.set_used(t.used().wrapping_add(round64k(s)));
            add(if gpu { BLOCKS_GPU } else { BLOCKS_CPU }, 1);
        } else {
            add(if gpu { SLOTS_GPU } else { SLOTS_CPU }, 1);
        }
    }
    t.peak();
    // SAFETY: as above; the title's map takes its first chunk's address as
    // its base (whatever +24 holds when the map is empty).
    unsafe { map.add(8).cast::<u64>().write_unaligned(map.add(24).cast::<u64>().read_unaligned()) };
    Ok(())
}

/// The slots of a small chunk of `size` bytes; a chunk of no bytes takes
/// one, so that its address is its own.
fn slots_for(size: u64) -> u32 {
    (size.wrapping_add(4095) >> 12).clamp(1, 16) as u32
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks
/// go back, but with a page count at +2 (`small_pages`) the last virtual
/// chunk keeps its first `small_pages` slots (as a small page), and the
/// title's loop then walks one chunk fewer from the first.
///
/// # Safety
/// As [`alloc_map`].
pub unsafe fn free_map(map: *mut u8) {
    let t = Locked::take();
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, kept) =
        unsafe { (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned()) };
    // SAFETY: the map's chunks.
    let field = |i: usize, f: usize| unsafe { chunk(map, i).add(f).read_unaligned() };
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's release before the arena was opened; nothing is given back"));
        return;
    };
    let used_before = t.used();
    let mut freed_slots = FreedSlots::default();
    // The first physical chunk, as the header says.
    let first_physical = virtuals;
    if kept != 0 && virtuals != 0 {
        let i = virtuals - 1;
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        freed_slots.merge(trim(st, &t, at, size, kept));
        virtuals -= 1;
    } else if kept != 0 {
        breach(format_args!("a map with a page count and no virtual chunk; the count is not read"));
    }
    if kept != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the \
             first to one before the last, as here"
        ));
    }
    for i in 0..virtuals + physicals {
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        let gpu = i >= first_physical;
        if size < BIG {
            freed_slots.merge(st.unslot(&t, at, slots_for(size), "a map's small chunk", true));
            add(if gpu { FREED_SLOTS_GPU } else { FREED_SLOTS_CPU }, 1);
            continue;
        }
        let bytes = round64k(size);
        if st.unblock(at, bytes, if gpu { Kind::Gpu } else { Kind::Cpu }, "a map's chunk").is_none() {
            continue;
        }
        t.set_used(t.used().wrapping_sub(bytes));
        add(if gpu { FREED_GPU } else { FREED_CPU }, 1);
        if gpu {
            crate::texevents::unmapped(at, bytes as usize);
        }
    }
    let freed_budget = t.used() < used_before;
    drop(g);
    drop(t);
    notify_freed(freed_budget, freed_slots);
}

/// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots
/// (the title's release of a map with a page count): the 64 KiB pages past
/// the kept slots' go back (and leave the title's count), and the kept
/// slots' last page becomes a small page whose slots past them go back.
/// Returns the longest free run of slots it left, as [`State::unslot`].
fn trim(st: &mut State, t: &Locked, at: usize, size: u64, kept: u16) -> FreedSlots {
    add(TRIMS, 1);
    let keep = (u64::from(kept) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
    let gone = (size.wrapping_add(4095) & !0xFFFF).wrapping_sub(keep);
    if size >= BIG {
        let Some(page) = st.page_of(at).filter(|&p| st.address(p) == at) else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return FreedSlots::default();
        };
        let Some(b) = st.blocks.get(&page).copied() else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return FreedSlots::default();
        };
        if b.order != 0 || gone != 0 {
            // The title's trim writer trims chunks of at most 64 KiB, which
            // are one page.
            breach(format_args!(
                "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; the \
                 chunk is kept whole",
                1u32 << b.order
            ));
            return FreedSlots::default();
        }
        if kept & 0xF != 0 {
            return st.unslot(t, at + (usize::from(kept) << 12), 16 - u32::from(kept & 0xF), "a trim", true);
        }
        return FreedSlots::default();
    }
    // A chunk of slots: the slots past the kept ones go back. Under 61441
    // bytes the title's own arithmetic would also give back a range of
    // pages that is not there (its 64 KiB rounding of the size is 0 and of
    // the kept slots is not).
    if gone != 0 {
        breach(format_args!(
            "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would mishandle; \
             its slots past those go back"
        ));
    }
    let n = slots_for(size);
    if u32::from(kept) < n {
        return st.unslot(t, at + (usize::from(kept) << 12), n - u32::from(kept), "a trim of a small chunk", true);
    }
    FreedSlots::default()
}

/// Something the allocator was asked that does not match what it holds:
/// said loudly (the first [`SAID`] of them), counted for the report.
fn breach(what: std::fmt::Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!("streamed memory: {what} (an invariant of the allocator broken; {} so far)", n + 1);
    } else if n == SAID {
        tracing::error!("streamed memory: further broken invariants are counted in the report only");
    }
}

// Per-frame counts.
const BLOCKS_CPU: usize = 0;
const BLOCKS_GPU: usize = 1;
const SLOTS_CPU: usize = 2;
const SLOTS_GPU: usize = 3;
const FREED_CPU: usize = 5;
const FREED_GPU: usize = 6;
const FREED_SLOTS_CPU: usize = 7;
const FREED_SLOTS_GPU: usize = 8;
const SMALL_PAGES: usize = 10;
const SMALL_EMPTIED: usize = 11;
const MADE_SMALL: usize = 12;
const TRIMS: usize = 13;
const REFUSED_BUDGET: usize = 14;
const REFUSED_MAPS: usize = 15;
const REFUSED_ROOM: usize = 16;
/// Slots given back while a storage read wrote them, on a page with other
/// owners ([`slot_rest`]).
const RESTED_SLOTS: usize = 20;
const RESTED: usize = 21;
const COMMITS: usize = 22;
const DECOMMITS: usize = 23;
/// Nanoseconds in the system's commits and decommits.
const SYSTEM_NS: usize = 24;
/// Asks whether a storage read writes a block ([`State::written`]), and
/// the nanoseconds in them.
const IN_FLIGHT_ASKS: usize = 25;
const IN_FLIGHT_NS: usize = 26;
const COUNTS: usize = 27;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
    if i == REFUSED_BUDGET || i == REFUSED_ROOM {
        REFUSED_TOTAL.fetch_add(n, Relaxed);
    }
}

/// Hand-outs refused at the pool's budget or for room since the start: never
/// reset, so a reader takes differences (`crate::cardmem`'s streaming pressure,
/// larpcity/larp #5690).
static REFUSED_TOTAL: AtomicU64 = AtomicU64::new(0);

/// The streamed pool as the streaming pressure reads it: hand-outs refused
/// since the start, and the title's pool use and budget in bytes. `None`
/// before the arena is open (the title's counters are not known yet).
pub(crate) fn pressure_sample() -> Option<(u64, u64, u64)> {
    if ARENA[1].load(Relaxed) == 0 {
        return None;
    }
    let t = TITLE.get()?;
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, as the frame line does.
    let (used, budget) =
        unsafe { ((t.used as *const u64).read_volatile(), (t.budget as *const u64).read_volatile()) };
    Some((REFUSED_TOTAL.load(Relaxed), used, budget))
}

/// The title's own account of its streaming, for `crate::texwatch`'s line:
/// the pool's use, its budget and the use's peak, in bytes, whether the
/// title's starved flag is set now, and the hand-outs refused since the
/// start. `None` before the arena is open. The budget is the title's
/// constant by console type (`xmem_set_stream_budgets`: 6,540 MB on a
/// Series X, 3,977 MB on a Series S); nothing of the host's memory is in
/// it.
pub(crate) fn title_pool() -> Option<([u64; 3], bool, u64)> {
    if ARENA[1].load(Relaxed) == 0 {
        return None;
    }
    let t = TITLE.get()?;
    // SAFETY: the title's counters in its image, eight bytes each and the
    // starved byte; read without its lock, as the frame line does.
    let (figures, starved) = unsafe {
        (
            [t.used, t.budget, t.peak].map(|at| (at as *const u64).read_volatile()),
            (t.starved as *const u8).read_volatile() != 0,
        )
    };
    Some((figures, starved, REFUSED_TOTAL.load(Relaxed)))
}

/// The refusals and the back-off's waits since the start, at most every 5 s
/// and only once a hand-out was refused.
fn backoff_line() {
    static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let refusals = REFUSALS.load(Relaxed);
    if refusals == 0 {
        return;
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|(at, n)| n == refusals || at.elapsed() < Duration::from_secs(5)) {
        return;
    }
    *last = Some((Instant::now(), refusals));
    drop(last);
    let waits = WAITS.load(Relaxed);
    tracing::info!(
        "streamed memory: hand-outs refused since the start {refusals}; refusal back-off {} (LARP_PAGER_BACKOFF): \
         {} yields, {waits} waits, {} of them ended by a release, {:.1} ms waited in all",
        if backoff_on() { "on" } else { "off" },
        YIELDS.load(Relaxed),
        WAITS_WOKEN.load(Relaxed),
        WAITED_NS.load(Relaxed) as f64 / 1e6,
    );
}

/// The allocator's frame line, in every build, beside the line of changes
/// of title memory's mapping (`crate::host`).
pub(crate) fn line(frames: f64) {
    if ARENA[1].load(Relaxed) == 0 {
        return;
    }
    let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
    backoff_line();
    // With the switch on, a minute's count at info level, so a tester's log
    // shows whether slots rested at all (no allocator lock taken for it).
    if slot_rest() {
        static MINUTE: std::sync::Mutex<(u32, f64, f64)> = std::sync::Mutex::new((0, 0.0, 0.0));
        let mut m = MINUTE.lock().unwrap_or_else(|e| e.into_inner());
        m.0 += 1;
        m.1 += c[RESTED_SLOTS] * frames;
        m.2 += c[RESTED] * frames;
        if m.0 >= 60 {
            tracing::info!(
                "streamed memory, last minute: {:.0} slots of shared pages and {:.0} blocks given back while a storage \
                 read still wrote them, kept out of hand-outs until it ended (LARP_PAGER_SLOT_REST)",
                m.1,
                m.2
            );
            *m = (0, 0.0, 0.0);
        }
    }
    // The registry walk and allocator lock below are only for the debug
    // line. Do not stop a title present or streaming worker for a hidden line.
    if !tracing::enabled!(tracing::Level::DEBUG) { return; }
    let (counted, resting, resting_small) =
        state().as_ref().map_or((0, 0, 0), |s| (s.counted, s.resting.len(), s.resting_small.len()));
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, for the log.
    let (used, budget) =
        unsafe { ((t.used as *const u64).read_volatile(), (t.budget as *const u64).read_volatile()) };
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let (textures, texture_bytes, texture_pages) =
        crate::texevents::placed_in(ARENA[0].load(Relaxed) as u64, ARENA[1].load(Relaxed) as u64);
    tracing::debug!(
        "streamed memory per frame (the layer's allocator): handed out {:.1} CPU blocks, {:.1} GPU blocks, {:.1} CPU \
         slot runs, {:.1} GPU slot runs ({:.1} new small pages); given back {:.1} CPU blocks, {:.1} GPU blocks, \
         {:.1} CPU slot runs, {:.1} GPU slot runs ({:.1} small pages emptied, {:.2} trims, {:.2} blocks made small \
         pages); refused {:.2} for the budget, {:.2} maps undone, {:.2} for room in the arena; blocks given back \
         under a read {:.2} (resting now {}), slots of shared pages {:.2} (pages with some now {}); now in use \
         {:.1} MB by its count, {:.1} MB by the title's \
         (g_mem_stream_pool_used, budget {:.1} MB), arena committed {:.1} MB ({:.1} commits and {:.1} decommits a \
         frame, {:.3} ms in them); {:.1} asks whether a storage read writes a block, {:.3} ms in them; \
         textures placed in it now {} of \
         {:.1} MB, {:.1} MB of that on pages that hold nothing else; loaded textures' pages given up to the system \
         since the start {:.1} MB; broken invariants since the start {}",
        c[BLOCKS_CPU],
        c[BLOCKS_GPU],
        c[SLOTS_CPU],
        c[SLOTS_GPU],
        c[SMALL_PAGES],
        c[FREED_CPU],
        c[FREED_GPU],
        c[FREED_SLOTS_CPU],
        c[FREED_SLOTS_GPU],
        c[SMALL_EMPTIED],
        c[TRIMS],
        c[MADE_SMALL],
        c[REFUSED_BUDGET],
        c[REFUSED_MAPS],
        c[REFUSED_ROOM],
        c[RESTED],
        resting,
        c[RESTED_SLOTS],
        resting_small,
        mb(counted),
        mb(used),
        mb(budget),
        mb(COMMITTED.load(Relaxed)),
        c[COMMITS],
        c[DECOMMITS],
        c[SYSTEM_NS] / 1e6,
        c[IN_FLIGHT_ASKS],
        c[IN_FLIGHT_NS] / 1e6,
        textures,
        mb(texture_bytes),
        mb(texture_pages),
        mb(crate::mips::given_up_bytes()),
        BREACHES.load(Relaxed),
    );
}

#[cfg(test)]
mod slot_rest_tests {
    //! `LARP_PAGER_SLOT_REST` ([`slot_rest`]) on a [`State`] over a reservation of its own; the
    //! storage queue's answer is a list of pending reads, each a destination and a length.
    use super::*;
    use std::sync::atomic::AtomicU8;

    static SERIAL: Mutex<()> = Mutex::new(());
    static READS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    static USED: AtomicU64 = AtomicU64::new(0);
    static BUDGET: AtomicU64 = AtomicU64::new(u64::MAX);
    static STARVED: AtomicU8 = AtomicU8::new(0);
    static PEAK: AtomicU64 = AtomicU64::new(0);
    static CATS: [AtomicU64; CATEGORIES] = [const { AtomicU64::new(0) }; CATEGORIES];

    extern "system" fn no_lock(_: usize) {}

    fn reads() -> std::sync::MutexGuard<'static, Vec<(usize, usize)>> {
        READS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn in_flight(at: usize, len: usize) -> bool {
        reads().iter().any(|&(a, n)| a < at + len && at < a + n)
    }

    /// `f` with a state of `pages` pages, slots resting or not, the title's lock "held" and the
    /// arena's base.
    fn with_state(pages: u32, rest: bool, f: impl FnOnce(&mut State, &Locked, usize)) {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        install(
            Title {
                lock: 0,
                lock_fn: no_lock as usize,
                unlock_fn: no_lock as usize,
                used: USED.as_ptr() as usize,
                budget: BUDGET.as_ptr() as usize,
                starved: STARVED.as_ptr() as usize,
                peak: PEAK.as_ptr() as usize,
                categories: CATS.as_ptr() as usize,
            },
            in_flight,
            None,
        );
        USED.store(0, Relaxed);
        reads().clear();
        let len = pages as usize * PAGE;
        // SAFETY: a fresh reservation of our own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        let mut st = State::new(base, pages);
        st.rest_slots = rest;
        let t = Locked::take();
        f(&mut st, &t, base);
        drop(t);
        drop(st);
        reads().clear();
        // SAFETY: ours; nothing uses it any more.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn a_crash_report_tells_live_memory_from_memory_given_back() {
        with_state(8, false, |st, _, _| {
            assert_eq!(st.holds(3), "nothing is handed out there");
            let page = st.buddy.take(2).expect("four pages");
            assert!(st.commit(page, 3));
            st.blocks.insert(page, Block { order: 2, kind: Kind::Cpu, committed: 3 });
            assert!(st.holds(page + 2).starts_with("a committed page of a live block at page"), "{}", st.holds(page + 2));
            assert!(st.holds(page + 3).starts_with("past the committed pages of a live block"), "{}", st.holds(page + 3));
            st.blocks.remove(&page);
            st.give(page, 2, 3);
            assert_eq!(st.holds(page + 1), "nothing is handed out there");
            let now = tick_ms();
            let (ms, first, pages) = gone_of(page + 1, now).expect("remembered");
            assert!(ms < 60_000 && first == page && pages == 3);
        });
    }

    #[test]
    fn off_a_slot_under_a_read_is_handed_out_again_at_once() {
        with_state(1, false, |st, t, at| {
            assert_eq!(st.slots(t, 1, false), Some(at));
            assert_eq!(st.slots(t, 1, false), Some(at + SLOT));
            reads().push((at, SLOT));
            st.unslot(t, at, 1, "test", true);
            assert_eq!(st.small[&0].resting, 0);
            assert_eq!(st.slots(t, 1, false), Some(at));
            assert!(st.resting_small.is_empty());
        });
    }

    #[test]
    fn on_a_slot_under_a_read_rests_until_the_read_ends() {
        with_state(1, true, |st, t, at| {
            assert_eq!(st.slots(t, 1, false), Some(at));
            assert_eq!(st.slots(t, 1, false), Some(at + SLOT));
            reads().push((at + 100, 8));
            st.unslot(t, at, 1, "test", true);
            assert_eq!(st.small[&0].resting, 0b1);
            assert_eq!(st.resting_small, [0]);
            // The next hand-out passes it by.
            assert_eq!(st.slots(t, 14, false), Some(at + 2 * SLOT));
            // Only the resting slot is free and the arena has no other page.
            assert_eq!(st.slots(t, 1, false), None);
            assert_eq!(st.small[&0].resting, 0b1);
            reads().clear();
            assert_eq!(st.slots(t, 1, false), Some(at));
            assert_eq!(st.small[&0].resting, 0);
            assert!(st.resting_small.is_empty());
        });
    }

    #[test]
    fn a_refused_maps_slots_never_rest() {
        with_state(1, true, |st, t, at| {
            assert_eq!(st.slots(t, 1, false), Some(at));
            assert_eq!(st.slots(t, 1, false), Some(at + SLOT));
            reads().push((at, SLOT));
            st.unslot(t, at, 1, "test", false);
            assert_eq!(st.small[&0].resting, 0);
            assert_eq!(st.slots(t, 1, false), Some(at));
        });
    }

    #[test]
    fn only_the_slots_a_read_writes_rest() {
        with_state(1, true, |st, t, at| {
            assert_eq!(st.slots(t, 3, false), Some(at));
            assert_eq!(st.slots(t, 13, false), Some(at + 3 * SLOT));
            reads().push((at + 2 * SLOT + 5, 10));
            st.unslot(t, at, 3, "test", true);
            assert_eq!(st.small[&0].resting, 0b100);
            assert_eq!(st.slots(t, 2, false), Some(at));
            assert_eq!(st.slots(t, 1, false), None);
            reads().clear();
            assert_eq!(st.slots(t, 1, false), Some(at + 2 * SLOT));
        });
    }

    #[test]
    fn an_emptied_page_with_resting_slots_rests_whole() {
        with_state(1, true, |st, t, at| {
            assert_eq!(st.slots(t, 1, false), Some(at));
            assert_eq!(st.slots(t, 1, false), Some(at + SLOT));
            reads().push((at, SLOT));
            st.unslot(t, at, 1, "test", true);
            st.unslot(t, at + SLOT, 1, "test", true);
            assert!(st.small.is_empty());
            assert!(st.resting_small.is_empty());
            assert_eq!(st.resting.len(), 1);
            assert_eq!(USED.load(Relaxed), 0);
            assert_eq!(st.slots(t, 1, false), None);
            reads().clear();
            assert_eq!(st.slots(t, 1, false), Some(at));
            assert!(st.resting.is_empty());
        });
    }

    #[test]
    fn resting_slots_are_asked_about_only_when_their_class_needs_a_page() {
        with_state(2, true, |st, t, at| {
            assert_eq!(st.slots(t, 1, false), Some(at));
            assert_eq!(st.slots(t, 1, false), Some(at + SLOT));
            reads().push((at, SLOT));
            st.unslot(t, at, 1, "test", true);
            let asks = || FRAME[IN_FLIGHT_ASKS].load(Relaxed);
            let before = asks();
            // The page has room: nothing is asked.
            assert_eq!(st.slots(t, 1, false), Some(at + 2 * SLOT));
            assert_eq!(asks(), before);
            // A GPU hand-out takes a page of its own; the CPU slot is not asked about.
            assert_eq!(st.slots(t, 1, true), Some(at + PAGE));
            assert_eq!(asks(), before);
            assert_eq!(st.small[&0].resting, 0b1);
        });
    }
}

#[cfg(test)]
mod auto_stream_budget_tests {
    use super::{AUTO_FLOOR, auto_stream_budget, scaled_category};
    use super::{
        backoff_on, backoff_refusal, backoff_refusal_with, notify_freed, refusal_park, reset_refusal_spin,
        FreedSlots, RefusalKind, BUDGET_FREE, REFUSAL_SPIN_THRESHOLD, WAITS, YIELDS,
    };
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    #[test]
    fn categories_are_lowered_in_the_target_s_ratio_to_the_pool() {
        // The title's 3977 MB pool, a 2416 MB target: a 1000 MB category to 607.5 MB, by 64 KiB.
        let (own, asked) = (3977u64 << 20, 2416u64 << 20);
        assert_eq!(scaled_category(1000 << 20, asked, own), ((1000u64 << 20) * asked / own) & !0xFFFF);
        assert_eq!(scaled_category(1000 << 20, asked, own) % 0x10000, 0);
        assert!(scaled_category(1000 << 20, asked, own) < 1000 << 20);
        assert_eq!(scaled_category(0, asked, own), 0);
    }

    #[test]
    fn auto_stream_budget_only_lowers_small_cards_without_an_asked_budget() {
        const MIB: u64 = 1 << 20;
        // An asked-for budget always stands, whatever the card.
        assert_eq!(auto_stream_budget(2000 * MIB, 8 << 30, 8 << 30), 2000 * MIB);
        assert_eq!(auto_stream_budget(2000 * MIB, 16 << 30, 16 << 30), 2000 * MIB);
        // None asked: a third of the smaller of the process budget and the card's memory,
        // for a card under 10 GiB.
        assert_eq!(auto_stream_budget(0, 8 << 30, 8 << 30), ((8 << 30) / 3) & !0xFFFF);
        // A third under the floor is raised to it: a 6 GB card's process budget (5226 MB) would
        // give 1742 MB, which the title cannot fit in; an asked-for budget under it still stands.
        assert_eq!(auto_stream_budget(0, 6 << 30, 8 << 30), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(0, 5226 * MIB, 6 << 30), AUTO_FLOOR);
        assert_eq!(auto_stream_budget(1500 * MIB, 5226 * MIB, 6 << 30), 1500 * MIB);
        assert_eq!(AUTO_FLOOR & 0xFFFF, 0);
        // A large card whose process budget sits below the gate is not a small card.
        assert_eq!(auto_stream_budget(0, 8 << 30, 16 << 30), 0);
        assert_eq!(auto_stream_budget(0, 4 << 30, 16 << 30), 0);
        // At and above the gate, and with the card's memory unknown: none.
        assert_eq!(auto_stream_budget(0, 10 << 30, 10 << 30), 0);
        assert_eq!(auto_stream_budget(0, 16 << 30, 16 << 30), 0);
        assert_eq!(auto_stream_budget(0, 0, 0), 0);
        assert_eq!(auto_stream_budget(0, 8 << 30, 0), 0);
    }

    // The refusal back-off (larpcity/larp #3746, as skuza-oss/vodka bcda79bd ports it). The
    // tests share the signals: one at a time.
    static BACKOFF_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn refusal_backoff_waits_only_past_a_streak_and_a_release_or_success_restarts_it() {
        let _serial = BACKOFF_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let kind = RefusalKind::GpuSlots(3);
        let long = Duration::from_millis(30);
        reset_refusal_spin();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            assert!(!backoff_refusal_with(kind, long), "a short burst does not wait");
        }
        let start = Instant::now();
        assert!(backoff_refusal_with(kind, long), "past the streak it waits");
        assert!(start.elapsed() >= Duration::from_millis(20), "with no release, until the back-off ends");
        // A hand-out that succeeded restarts the streak.
        reset_refusal_spin();
        assert!(!backoff_refusal_with(kind, long));
        for _ in 1..REFUSAL_SPIN_THRESHOLD {
            backoff_refusal_with(kind, long);
        }
        // A release of a long enough run restarts it too; one too short does not.
        notify_freed(false, FreedSlots::single(true, 2));
        assert!(backoff_refusal_with(kind, Duration::from_millis(1)), "a run of 2 frees nothing for 3");
        notify_freed(false, FreedSlots::single(true, 3));
        assert!(!backoff_refusal_with(kind, long), "a run of 3 does");
        // Another kind's streak is its own.
        assert!(!backoff_refusal_with(RefusalKind::Budget, long));
        reset_refusal_spin();
    }

    #[test]
    fn refusal_backoff_wakes_at_a_release() {
        let _serial = BACKOFF_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let waiter = std::thread::spawn(|| {
            for _ in 0..REFUSAL_SPIN_THRESHOLD {
                backoff_refusal_with(RefusalKind::Budget, Duration::from_secs(5));
            }
            let start = Instant::now();
            backoff_refusal_with(RefusalKind::Budget, Duration::from_secs(5));
            start.elapsed()
        });
        // Released until the waiter is asleep and woken (a notice before it sleeps restarts its streak).
        while BUDGET_FREE.waiters[0].load(Ordering::SeqCst) == 0 && !waiter.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        notify_freed(true, FreedSlots::default());
        let waited = waiter.join().expect("the waiter");
        assert!(waited < Duration::from_secs(1), "a release wakes it (waited {waited:?})");
        assert_eq!(BUDGET_FREE.waiters[0].load(Ordering::SeqCst), 0);
    }

    /// The title's refusal path (larpcity #6659): past the burst a refusal
    /// yields the core and is counted as such, and never parks; the streak
    /// is counted as for the park.
    #[test]
    fn refusal_streaks_on_the_title_path_yield_instead_of_parking() {
        let _serial = BACKOFF_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        if !backoff_on() || refusal_park() {
            eprintln!("skipped: LARP_PAGER_BACKOFF=0 or LARP_REFUSAL_PARK=1 in this process");
            return;
        }
        let kind = RefusalKind::CpuSlots(5);
        reset_refusal_spin();
        let (waits, yields) = (WAITS.load(Ordering::SeqCst), YIELDS.load(Ordering::SeqCst));
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            backoff_refusal(kind);
        }
        assert_eq!(YIELDS.load(Ordering::SeqCst), yields, "a short burst does not yield");
        // Twice the burst plus a margin; nothing frees here.
        let past = REFUSAL_SPIN_THRESHOLD + 16;
        for _ in 0..past {
            backoff_refusal(kind);
        }
        assert_eq!(YIELDS.load(Ordering::SeqCst) - yields, u64::from(past), "each refusal past the burst yields");
        assert_eq!(WAITS.load(Ordering::SeqCst), waits, "none parks");
        // The streak is the one the park counts: the park path sees it past the burst.
        assert!(backoff_refusal_with(kind, Duration::from_millis(1)), "the streak carried over");
        reset_refusal_spin();
    }
}

#[cfg(test)]
mod small_category_tests {
    use super::{CATEGORIES, category_budgets};

    #[test]
    fn small_category_budgets_keep_the_titles_and_large_ones_scale() {
        const MB: u64 = 1 << 20;
        // The title's ten budgets on Series S, and a pool lowered from its 3977 MB to 2000 MB.
        let title: [u64; CATEGORIES] = [1029, 96, 100, 80, 100, 16, 8, 16, 1, 0].map(|c| c * MB);
        let (own, asked) = (3977 * MB, 2000 * MB);
        let got = category_budgets(title, asked, own);
        assert_eq!(got[5..], title[5..], "a small category keeps the title's");
        for (c, got) in title[..5].iter().zip(&got[..5]) {
            let exact = c * (asked / MB) / (own / MB);
            assert!(*got <= exact && exact - got < 64 * 1024, "{c}: {got} is not {exact} to 64 KiB");
            assert_eq!(got & 0xFFFF, 0, "a multiple of 64 KiB");
        }
        // Series X's small ones (64, 8, 64 and 1 MiB) are kept too.
        let x: [u64; CATEGORIES] = [1029, 96, 100, 80, 100, 64, 8, 64, 1, 0].map(|c| c * MB);
        let got_x = category_budgets(x, asked, own);
        assert_eq!(got_x[5..], x[5..]);
        assert_eq!(got_x[..5], got[..5], "the large ones as on Series S");
    }

    /// The kept small budgets never take the categories past the lowered pool.
    #[test]
    fn category_budgets_stay_within_the_lowered_pool() {
        const MB: u64 = 1 << 20;
        let title: [u64; CATEGORIES] = [1029, 96, 100, 80, 100, 64, 8, 64, 1, 0].map(|c| c * MB);
        let sum = |b: [u64; CATEGORIES]| b.iter().sum::<u64>();
        for own in [3977 * MB, sum(title)] {
            for asked in (138 * MB..own).step_by(37 * MB as usize) {
                let got = category_budgets(title, asked, own);
                assert!(sum(got) <= asked, "{own} to {asked}: {} past the pool", sum(got));
                assert_eq!(got[5..], title[5..], "{own} to {asked}: the small ones kept");
            }
        }
        // A pool too small for the small ones alone lowers all in its ratio.
        let tiny = category_budgets(title, 100 * MB, 3977 * MB);
        assert!(sum(tiny) <= 100 * MB);
    }
}
