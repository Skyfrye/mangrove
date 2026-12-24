//! What a long frame was spent in (the stutter audit's STUTTER.md, log lines 2,
//! 3 and 5 for build 33).
//!
//! The pieces of the layer that run between two of the title's presents on
//! the present thread or beside it (the performance panel's frame, the card
//! zones' frame, the meter's once-a-second lines, frame generation's present,
//! the swap chain's Present, the Reflex sleep and our pacer's wait before
//! the game tick, the submission's sweep, the draws' waits for pipelines being
//! made) add their time here as it passes; the title's and our
//! waits for the card give their longest. At each present
//! ([`frame`], from `host`'s meter) the counts are taken; a frame over
//! 50 ms and over twice the last frame-time line's median gets a line of
//! them, longest first: the first [`FIRST`] such frames, then one a
//! minute. Pieces on other threads overlap each other and the present
//! thread's, so the times do not add up to the frame.
//!
//! Each piece costs two clock reads and an atomic add; the line is the only
//! allocation, at most once a minute after the first [`FIRST`].

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// What a frame's time is counted in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// `overlay::perf::frame`: the performance panel's frame (F9).
    Panel,
    /// `cardzones::frame`.
    CardZones,
    /// The meter's once-a-second lines, `hostmem::second` among them.
    MeterLines,
    /// Frame generation's present (`dlssfg::present`, Streamline's DLSS-G).
    FrameGenPresent,
    /// The swap chain's `Present` without frame generation.
    Present,
    /// The driver's Reflex sleep before the game tick (`reflex::tick_begin`).
    ReflexSleep,
    /// Our frame pacer's wait before the game tick (`frame::pace_tick`).
    PaceWait,
    /// The submission's sweep (`host::sweep_unlocked`).
    Sweep,
    /// The longest of the title's fence waits that blocked (its hook).
    TitleFenceWait,
    /// The longest of our waits for flights in the air to land.
    FlightWait,
    /// Draws' and dispatches' waits for a pipeline being made, over all the
    /// title's threads (`pipeline::make`). Without it a frame held by a
    /// depth-only draw's wait was put down to the Reflex sleep, the next
    /// tick's ordinary one (build 33's 5080 tester, 12-11: 15 of the 19
    /// frames over 100 ms were such waits, 101-276 ms each).
    PipelineWait,
}

const ITEMS: usize = 11;

impl Item {
    const ALL: [Item; ITEMS] = [
        Item::Panel,
        Item::CardZones,
        Item::MeterLines,
        Item::FrameGenPresent,
        Item::Present,
        Item::ReflexSleep,
        Item::PaceWait,
        Item::Sweep,
        Item::TitleFenceWait,
        Item::FlightWait,
        Item::PipelineWait,
    ];

    /// The short name in a class (`ours:<item>`) and the minute line.
    fn short(self) -> &'static str {
        match self {
            Item::Panel => "panel",
            Item::CardZones => "cardzones",
            Item::MeterLines => "meter",
            Item::FrameGenPresent => "dlssg-present",
            Item::Present => "present",
            Item::ReflexSleep => "reflex-sleep",
            Item::PaceWait => "pace-wait",
            Item::Sweep => "sweep",
            Item::TitleFenceWait => "title-fence-wait",
            Item::FlightWait => "flights",
            Item::PipelineWait => "pipeline-wait",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Item::Panel => "the performance panel's frame",
            Item::CardZones => "the card zones' frame",
            Item::MeterLines => "the meter's second (its lines, hostmem)",
            Item::FrameGenPresent => "frame generation's present (Streamline DLSS-G)",
            Item::Present => "the swap chain's Present",
            Item::ReflexSleep => "the Reflex sleep",
            Item::PaceWait => "our pacer's wait",
            Item::Sweep => "the sweep",
            Item::TitleFenceWait => "the title's longest fence wait",
            Item::FlightWait => "our longest wait for flights",
            Item::PipelineWait => "the draws' waits for pipelines being made",
        }
    }
}

/// Microseconds of each [`Item`] since the last present: summed, or the
/// longest for the waits.
static SPENT: [AtomicU64; ITEMS] = [const { AtomicU64::new(0) }; ITEMS];
/// The sweep's let-go of idle copies since the last present: how many
/// copies, and microseconds.
static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's threads' work in a frame, for the diagnostic lines only (`LARP_LONG_FRAME_MS`):
/// which thread's time grew in a long frame. Summed since the last present, so a stage that
/// straddles two presents counts in the one it ends in.
#[derive(Clone, Copy)]
pub enum Stage {
    /// The update thread's game tick (`frame_game_state_ingame_tick_q`), the Reflex sleep before
    /// it left out: the game's update, its job graph, and its wait for the render thread.
    Tick,
    /// The render phases, summed over the threads that run them: the title's draw building with
    /// our recording of each draw inside.
    Phases,
    /// The submit thread's preparing of submissions (ours: the meter's "ms preparing").
    Preparing,
}
const STAGES: usize = 3;
static STAGE_US: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];

/// Whether the stages are counted (`LARP_LONG_FRAME_MS` set).
#[inline]
pub fn stages_on() -> bool {
    diag_long().is_some()
}

/// Adds `us` to `stage` (only while [`stages_on`]).
#[inline]
pub fn stage(stage: Stage, us: u64) {
    if stages_on() {
        STAGE_US[stage as usize].fetch_add(us, Relaxed);
    }
}

/// Adds `us` to `item`.
pub fn add(item: Item, us: u64) {
    SPENT[item as usize].fetch_add(us, Relaxed);
}

/// `us` is `item`'s if it is the longest since the last present.
pub fn longest(item: Item, us: u64) {
    SPENT[item as usize].fetch_max(us, Relaxed);
}

/// `LARP_FLIGHT_WAIT_SUM=1` (off by default): a frame's wait for flights is
/// the presenting thread's waits added up, where that is more than the
/// longest single wait of any thread ([`Item::FlightWait`]). With the
/// title's async compute (`LARP_ASYNC_COMPUTE=1`) its submit thread makes
/// about 32 queue calls a frame instead of 9 (night street, second bench),
/// so where the card is the limit its wait for the card is cut into many
/// short waits, of which the longest alone was left out of the title's CPU
/// time: the rest read as the title's (night street 8.2 -> 11.5 ms with
/// async compute on, the processor-bound frame 15.9 -> 16.3).
pub(crate) fn flight_wait_sum() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_FLIGHT_WAIT_SUM").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("frame times: the presenting thread's waits for flights are added up (LARP_FLIGHT_WAIT_SUM=1)");
        }
        on
    })
}

/// The thread that called [`frame`] last (the presenting thread), and its
/// waits for flights since, microseconds ([`flight_wait`]).
static PRESENTER: AtomicU32 = AtomicU32::new(0);
static PRESENTER_FLIGHTS: AtomicU64 = AtomicU64::new(0);

/// A wait of `us` for flights to land, on the calling thread.
pub(crate) fn flight_wait(us: u64) {
    longest(Item::FlightWait, us);
    if flight_wait_sum() && crate::host::thread_id() == PRESENTER.load(Relaxed) {
        PRESENTER_FLIGHTS.fetch_add(us, Relaxed);
    }
}

/// The sweep let go of `copies` idle copies in `us`.
pub(crate) fn let_go(copies: usize, us: u64) {
    LET_GO[0].fetch_add(copies as u64, Relaxed);
    LET_GO[1].fetch_add(us, Relaxed);
}

/// Times what runs until it is dropped, added to its item.
pub struct Timed(Item, Instant);

impl Timed {
    pub fn new(item: Item) -> Timed {
        Timed(item, Instant::now())
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        add(self.0, self.1.elapsed().as_micros() as u64);
    }
}

/// The frames over [`LONG_US`] and over twice the median that get a line
/// each before they are limited to one a minute.
const FIRST: u32 = 40;
const LONG_US: u32 = 50_000;
const EVERY_MS: u64 = 60_000;

static LINES: AtomicU32 = AtomicU32::new(0);
/// When the last line was, in ms from [`epoch`] (+1; 0 before the first).
static LAST_LINE_MS: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// `LARP_LONG_FRAME_MS=<n>` (diagnostic, unset by default, read once): frames over n ms (10 to
/// 50) and over 1.3 times the median get a line, and `LARP_LONG_FRAME_LINES=<n>` (default 40)
/// lines come before the one a minute: for the frames of 25 to 50 ms behind a zone's p99 (the
/// fast drive under frame generation, 12-19). Unset: 50 ms and twice the median, 40 lines.
fn diag_long() -> Option<(u32, u32)> {
    static ON: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let ms: u32 = std::env::var("LARP_LONG_FRAME_MS").ok()?.trim().parse().ok()?;
        let lines = std::env::var("LARP_LONG_FRAME_LINES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(FIRST);
        let ms = ms.clamp(10, 50);
        tracing::info!(ms, lines, "LARP_LONG_FRAME_MS: long-frame lines from {ms} ms and 1.3 times the median (diagnostic)");
        Some((ms * 1000, lines))
    })
}

/// Whether a frame of `us` is long against the median `median_us` (0:
/// not known yet).
fn is_long(us: u32, median_us: u32) -> bool {
    match diag_long() {
        Some((long_us, _)) => us > long_us && u64::from(us) * 10 > 13 * u64::from(median_us),
        None => us > LONG_US && u64::from(us) > 2 * u64::from(median_us),
    }
}

/// Whether a line is due: the first [`FIRST`] (or `LARP_LONG_FRAME_LINES`), then one a minute.
fn line_due(lines: u32, last_ms: u64, now_ms: u64) -> bool {
    let first = diag_long().map_or(FIRST, |(_, n)| n);
    lines < first || last_ms == 0 || now_ms.saturating_sub(last_ms - 1) >= EVERY_MS
}

/// Presents so far: the index of the frame being recorded (the card's time of a list is counted
/// under the value this had when its first mark was taken; [`gpu_landed`]).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// The frame being recorded now.
pub(crate) fn presents() -> u64 {
    PRESENTS.load(Relaxed)
}

/// The ids of the threads that reset or submit the title's lists (`LARP_HITCH_SAMPLE=2` samples them).
static WATCHED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// Notes the calling thread as one of them; once a thread.
pub(crate) fn watch_thread() {
    thread_local!(static NOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !NOTED.with(|n| n.replace(true)) {
        // SAFETY: a plain query.
        let id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        WATCHED.lock().unwrap_or_else(|e| e.into_inner()).push(id);
    }
}

/// The card's budget and use and the shared memory's budget and use for this process, in bytes
/// (`LARP_FRAME_LOAD`).
pub fn video_memory() -> Option<[u64; 4]> {
    crate::host::host().and_then(|h| h.video_memory())
}

/// The threads noted so far.
pub fn watched_threads() -> Vec<u32> {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The microseconds of the frame the last present ended.
static LAST_US: AtomicU32 = AtomicU32::new(0);

/// Presents so far and the microseconds of the frame the last one ended
/// (`LARP_HITCH_SAMPLE`'s sampler).
pub fn last_present() -> (u64, u32) {
    (PRESENTS.load(Relaxed), LAST_US.load(Relaxed))
}

/// Frames the card's times are kept for: a ring.
const RING: usize = 256;
/// Microseconds the card worked on the graphics queue for each frame (by index modulo [`RING`]),
/// summed as its lists land: each title list's own time, from its first timestamp to its close.
/// Each slot holds its frame's tag ([`TAG_SHIFT`]) above the sum, so a list that lands after its
/// frame was judged (or recorded long before it was sent) is not added to the frame [`RING`]
/// later that reuses the slot.
static GPU: [AtomicU64; RING] = [const { AtomicU64::new(0) }; RING];
/// Where a slot's frame tag begins: the sum has 40 bits (12 days of microseconds).
const TAG_SHIFT: u32 = 40;
const SUM_MASK: u64 = (1 << TAG_SHIFT) - 1;

/// The tag of frame `frame` in its slot (never 0: an empty slot is no frame's).
fn tag(frame: u64) -> u64 {
    (frame / RING as u64) % ((1 << (64 - TAG_SHIFT)) - 1) + 1
}

/// A graphics-queue list of frame `frame` landed having run `us` microseconds on the card
/// (`cardzones`).
pub(crate) fn gpu_landed(frame: u64, us: u64) {
    // Judged already ([`settle`] takes frame `idx` once `PRESENTS` is past `idx + LAG`): not
    // counted anywhere.
    if PRESENTS.load(Relaxed) > frame + LAG as u64 {
        return;
    }
    slot_add(&GPU[(frame % RING as u64) as usize], tag(frame), us);
}

/// Whether the card's busy time is read from the flights' landings (on unless `LARP_GPU_TIMES=0`,
/// and the per-list timestamps off: they would count it twice).
pub(crate) fn flight_times_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_GPU_TIMES").map_or(true, |v| v.trim() != "0") && !crate::cardzones::light_on())
}

/// When a graphics-queue flight was sent and in which frame.
#[derive(Clone, Copy)]
pub(crate) struct FlightMark {
    frame: u64,
    at: Instant,
}

impl FlightMark {
    pub(crate) fn now() -> FlightMark {
        FlightMark { frame: presents(), at: Instant::now() }
    }

    /// Microseconds since it was sent, and the presents since (`crate::removalages`).
    pub(crate) fn ago(&self) -> (u64, u64) {
        (self.at.elapsed().as_micros() as u64, presents().saturating_sub(self.frame))
    }
}

/// When the last graphics flight landed.
static LAST_LAND: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// A graphics-queue flight sent as `mark` landed at `landed`. The queue runs flights in order, so
/// the card was busy with it from its send or the landing of the flight before, whichever was
/// later, to its landing: that is counted for the frame it was sent in. Free (no card work): the
/// landing is the relay thread's, which sees the fence a few microseconds after the card. A flight
/// that landed in one batch with the one before it counts the span between them as busy, so the
/// figure reads a little high when the relay is late.
pub(crate) fn flight_landed(mark: FlightMark, landed: Instant) {
    if !flight_times_on() {
        return;
    }
    let from = {
        let mut last = LAST_LAND.lock().unwrap_or_else(|e| e.into_inner());
        let from = last.map_or(mark.at, |l| l.max(mark.at));
        *last = Some(last.map_or(landed, |l| l.max(landed)));
        from
    };
    gpu_landed(mark.frame, landed.saturating_duration_since(from).as_micros() as u64);
}

/// Adds `us` to `slot` for the frame of tag `tag`: what another frame left there goes.
fn slot_add(slot: &AtomicU64, tag: u64, us: u64) {
    let us = us.clamp(1, SUM_MASK);
    let _ = slot.fetch_update(Relaxed, Relaxed, |v| {
        Some(if v >> TAG_SHIFT == tag { (tag << TAG_SHIFT) | ((v & SUM_MASK) + us).min(SUM_MASK) } else { (tag << TAG_SHIFT) | us })
    });
}

/// Takes `slot`'s sum for the frame of tag `tag`: `None` if no list of that frame landed there.
fn slot_take(slot: &AtomicU64, tag: u64) -> Option<u64> {
    let v = slot.swap(0, Relaxed);
    (v >> TAG_SHIFT == tag && v & SUM_MASK != 0).then_some(v & SUM_MASK)
}

/// Frames a frame waits behind before it is judged: the card's times land when its flight does,
/// a few frames on.
const LAG: usize = 8;

/// What the title's own frame was not: the pieces of the layer that block it, which the title's
/// CPU time leaves out.
const BLOCKS: [Item; 7] = [
    Item::Present,
    Item::FrameGenPresent,
    Item::ReflexSleep,
    Item::PaceWait,
    Item::TitleFenceWait,
    Item::FlightWait,
    Item::PipelineWait,
];

/// The title's CPU time in a frame of `us` between its presents: the frame less the time the
/// layer held it in the waits ([`BLOCKS`]). Pieces on other threads can overlap, so it is
/// at least zero.
fn title_cpu_us(us: u32, spent: &[u64; ITEMS]) -> u32 {
    let blocked: u64 = BLOCKS.iter().map(|&i| spent[i as usize]).sum();
    u64::from(us).saturating_sub(blocked) as u32
}

/// What a frame the smoothing pacer held by `extra_us` (of its `us` between presents) cost: the
/// longest of the card's time, the title's CPU time, and the time between its presents less the
/// hold. Never the held time itself: a cost read as the target would keep the target up for good
/// (every frame shorter than it held, and so read as long as it). Without the card's time (not
/// read, or `LARP_GPU_TIMES` off) the time less the hold stands for it.
fn held_cost(us: u32, extra_us: u32, cpu_us: u32, gpu_us: Option<u32>) -> u32 {
    us.saturating_sub(extra_us).max(cpu_us).max(gpu_us.unwrap_or(0))
}

/// Where a long frame went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// The card's time in the frame, or in it and the frame before, explains most of it.
    Gpu,
    /// The card was mostly idle and none of our waits explain it: the title's own CPU work
    /// (or its own waits).
    TitleCpu,
    /// One of our measured waits explains most of it.
    Ours(Item),
    /// The card's time was not read (its lists had not landed) and none of our waits explain it.
    Unknown,
}

impl Class {
    /// `gpu`, `title-cpu`, `ours:<item>`, `unknown`.
    fn label(self) -> String {
        match self {
            Class::Gpu => "gpu".to_owned(),
            Class::TitleCpu => "title-cpu".to_owned(),
            Class::Ours(item) => format!("ours:{}", item.short()),
            Class::Unknown => "unknown".to_owned(),
        }
    }
}

/// Our waits and work that can hold the title's frame: what a class `ours:<item>` can name.
/// (The title's own fence waits are not ours: they wait for the card, which `gpu` judges first.)
const OURS: [Item; 10] = [
    Item::Panel,
    Item::CardZones,
    Item::MeterLines,
    Item::Present,
    Item::FrameGenPresent,
    Item::ReflexSleep,
    Item::PaceWait,
    Item::FlightWait,
    Item::PipelineWait,
    Item::Sweep,
];

/// Our waits' time in a frame, microseconds, summed (threads overlap, so a rough upper bound).
fn ours_us(spent: &[u64; ITEMS]) -> u64 {
    OURS.iter().map(|&i| spent[i as usize]).sum()
}

/// The class of a long frame of `us` microseconds. `gpu_us`: the card's time in it (`None`: not
/// read); `before`: the frame before it as `(its us, its card time)` when known; `spent`: the
/// frame's items. In order:
/// - `Gpu`: the card's time is half the frame, or the card was busy over four fifths of this frame
///   and the one before (a backlog the title waited behind);
/// - `Ours(item)`: the longest of [`OURS`] is half the frame;
/// - `Unknown` without a card time, else `TitleCpu` (the card was idle, our waits are short).
pub(crate) fn classify(us: u32, gpu_us: Option<u32>, before: Option<(u32, u32)>, spent: &[u64; ITEMS]) -> Class {
    let us64 = u64::from(us);
    if let Some(g) = gpu_us {
        let g = u64::from(g);
        let busy = g * 2 >= us64
            || before.is_some_and(|(prev_us, prev_gpu)| (g + u64::from(prev_gpu)) * 5 >= (us64 + u64::from(prev_us)) * 4);
        if busy {
            return Class::Gpu;
        }
    }
    let longest = OURS.iter().map(|&i| (i, spent[i as usize])).max_by_key(|&(_, t)| t);
    if let Some((item, t)) = longest
        && t * 2 >= us64
        && t > 0
    {
        return Class::Ours(item);
    }
    if gpu_us.is_none() { Class::Unknown } else { Class::TitleCpu }
}

/// Size bands of the long frames: 50-100, 100-250, 250-500 and over 500 ms.
const BANDS: [&str; 4] = ["50-100", "100-250", "250-500", ">500"];

fn band(us: u32) -> usize {
    match us {
        0..100_000 => 0,
        100_000..250_000 => 1,
        250_000..500_000 => 2,
        _ => 3,
    }
}

/// The minute's counts: by class, then size band.
type Counts = std::collections::BTreeMap<String, [u32; 4]>;

/// The once-a-minute line: every long frame (50 ms and over) of the window by class and size
/// band, ms. Classes with none are left out.
fn summary_text(window_ms: u64, frames: u32, counts: &Counts) -> String {
    let total: u32 = counts.values().flatten().sum();
    let mut parts = Vec::new();
    for (class, n) in counts {
        let bands: Vec<String> = BANDS.iter().zip(n).filter(|&(_, &c)| c > 0).map(|(b, c)| format!("{b} ms x{c}")).collect();
        parts.push(format!("{class}: {}", bands.join(", ")));
    }
    format!(
        "long frames, last {:.0} s: {total} of {frames} frames at 50 ms or more{}{}",
        window_ms as f64 / 1e3,
        if parts.is_empty() { "" } else { "; " },
        parts.join("; ")
    )
}

/// A frame waiting for its card time.
struct Rec {
    idx: u64,
    us: u32,
    cpu_us: u32,
    budget_us: u32,
    median_us: u32,
    /// The pacer's smoothing wait in it, microseconds.
    extra_us: u32,
    long: bool,
    spent: [u64; ITEMS],
    let_go: [u64; 2],
    /// [`Stage`]s' microseconds (zero unless [`stages_on`]).
    stages: [u64; STAGES],
}

/// The frames of the last [`LAG`] presents, and the figures of the window since the last
/// frame-time line.
#[derive(Default)]
struct Book {
    waiting: std::collections::VecDeque<Rec>,
    gpu: Vec<u32>,
    cpu: Vec<u32>,
    /// Frames whose card time was not read, in the window.
    unread: u32,
    /// The frame judged last: its time and card time (for [`classify`]).
    before: Option<(u32, u32)>,
    /// The minute's long frames by class and band, and its frames.
    counts: Counts,
    frames: u32,
    /// When the minute began, ms from [`epoch`] (+1; 0: not begun).
    minute_from_ms: u64,
}

static BOOK: std::sync::Mutex<Option<Book>> = std::sync::Mutex::new(None);

fn book() -> std::sync::MutexGuard<'static, Option<Book>> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A present ended a frame of `us` (0 for the first present), the last
/// frame-time line's median `median_us` (0 before it): the counts are
/// taken, and a long frame gets its line (a few frames later, when the card's
/// time for it has landed) if one is due.
pub(crate) fn frame(us: u32, median_us: u32) {
    LAST_US.store(us, Relaxed);
    let idx = PRESENTS.fetch_add(1, Relaxed);
    crate::drvtime::frame(us, idx);
    crate::streamcap::frame(us);
    let mut spent: [u64; ITEMS] = std::array::from_fn(|i| SPENT[i].swap(0, Relaxed));
    if flight_wait_sum() {
        PRESENTER.store(crate::host::thread_id(), Relaxed);
        let own = PRESENTER_FLIGHTS.swap(0, Relaxed);
        let f = &mut spent[Item::FlightWait as usize];
        *f = (*f).max(own);
    }
    let let_go: [u64; 2] = std::array::from_fn(|i| LET_GO[i].swap(0, Relaxed));
    let stages: [u64; STAGES] = std::array::from_fn(|i| STAGE_US[i].swap(0, Relaxed));
    let extra_us = crate::pacesmooth::take_extra_us().min(u64::from(u32::MAX)) as u32;
    if us == 0 {
        return;
    }
    // A frame the smoothing pacer held was long by its own choice: its cost is judged
    // from the card's and the title's times when they are known ([`settle`]).
    if extra_us == 0 {
        crate::pacesmooth::observe(us);
    }
    let rec = Rec {
        idx,
        us,
        cpu_us: title_cpu_us(us, &spent),
        budget_us: crate::frame::budget_us(),
        median_us,
        extra_us,
        long: is_long(us, median_us),
        spent,
        let_go,
        stages,
    };
    let mut guard = book();
    let book = guard.get_or_insert_with(Book::default);
    book.waiting.push_back(rec);
    while book.waiting.len() > LAG {
        let Some(rec) = book.waiting.pop_front() else { break };
        settle(book, rec);
    }
}

/// `rec`'s card time has landed or will not: it joins the window, and its line is made.
fn settle(book: &mut Book, rec: Rec) {
    let mut gpu = slot_take(&GPU[(rec.idx % RING as u64) as usize], tag(rec.idx)).map(|g| g.min(u64::from(u32::MAX)) as u32);
    // From the flights: no flight of the frame landed, the card had no work from it.
    if gpu.is_none() && flight_times_on() {
        gpu = Some(0);
    }
    if book.gpu.capacity() == 0 {
        book.gpu.reserve(1024);
        book.cpu.reserve(1024);
    }
    match gpu {
        Some(g) => book.gpu.push(g),
        None => book.unread += 1,
    }
    book.cpu.push(rec.cpu_us);
    if rec.extra_us > 0 {
        crate::pacesmooth::observe(held_cost(rec.us, rec.extra_us, rec.cpu_us, gpu));
    }
    let now_ms = epoch().elapsed().as_millis() as u64;
    let class = classify(rec.us, gpu, book.before, &rec.spent);
    book.before = Some((rec.us, gpu.unwrap_or(0)));
    if book.minute_from_ms == 0 {
        book.minute_from_ms = now_ms + 1;
    }
    book.frames += 1;
    if rec.us >= LONG_US {
        book.counts.entry(class.label()).or_default()[band(rec.us)] += 1;
    }
    let from = book.minute_from_ms - 1;
    if now_ms.saturating_sub(from) >= EVERY_MS {
        let counts = std::mem::take(&mut book.counts);
        tracing::info!("{}", summary_text(now_ms - from, std::mem::take(&mut book.frames), &counts));
        book.minute_from_ms = now_ms + 1;
    }
    if !rec.long {
        return;
    }
    let lines = LINES.load(Relaxed);
    if !line_due(lines, LAST_LINE_MS.load(Relaxed), now_ms) {
        return;
    }
    LINES.store(lines + 1, Relaxed);
    LAST_LINE_MS.store(now_ms + 1, Relaxed);
    tracing::info!("{}", line(&rec, gpu, class, lines + 1));
}

/// The window's card and title CPU times, as the frame-time line has them: median and 95th percentile of each
/// since the last such line, and how many frames' card time was not read. Empties the window.
pub(crate) fn window_text() -> String {
    let (mut gpu, mut cpu, unread) = {
        let mut guard = book();
        let b = guard.get_or_insert_with(Book::default);
        (std::mem::take(&mut b.gpu), std::mem::take(&mut b.cpu), std::mem::take(&mut b.unread))
    };
    // (The sums or a profiler read the card's time too.)
    let card_on = crate::cardzones::light_on() || flight_times_on() || !gpu.is_empty();
    let text = stats_text(&mut gpu, &mut cpu, unread, card_on);
    // The vectors' room goes back.
    gpu.clear();
    cpu.clear();
    let mut guard = book();
    let b = guard.get_or_insert_with(Book::default);
    if b.gpu.is_empty() && b.cpu.is_empty() {
        (b.gpu, b.cpu) = (gpu, cpu);
    }
    text
}

fn stats_text(gpu: &mut [u32], cpu: &mut [u32], unread: u32, card_on: bool) -> String {
    let q = |v: &mut [u32], share: f64| -> String {
        if v.is_empty() {
            return "n/a".to_owned();
        }
        v.sort_unstable();
        format!("{:.1}", f64::from(v[((v.len() - 1) as f64 * share).round() as usize]) / 1e3)
    };
    let card = if card_on {
        format!("card GPU time median {} ms, 95% under {} ms ({} frames read, {} not)", q(gpu, 0.5), q(gpu, 0.95), gpu.len(), unread)
    } else {
        "card GPU time off (LARP_GPU_TIMES=0)".to_owned()
    };
    format!("{card}; title CPU time median {} ms, 95% under {} ms", q(cpu, 0.5), q(cpu, 0.95))
}

/// The long frame's line: its time, the median, its class with the numbers it rests on, then each
/// item that took 0.1 ms or more, longest first.
fn line(rec: &Rec, gpu: Option<u32>, class: Class, nth: u32) -> String {
    let (us, median_us, spent, let_go) = (rec.us, rec.median_us, &rec.spent, rec.let_go);
    let ms = |us: u64| us as f64 / 1e3;
    let mut order: Vec<(Item, u64)> = Item::ALL.iter().map(|&i| (i, spent[i as usize])).collect();
    order.sort_by_key(|&(_, us)| std::cmp::Reverse(us));
    let items: Vec<String> = order
        .iter()
        .filter(|&&(_, us)| us >= 100)
        .map(|&(item, us)| {
            if item == Item::Sweep && let_go[0] > 0 {
                format!("{} {:.1} (let go of {} idle copies in {:.1} ms)", item.name(), ms(us), let_go[0], ms(let_go[1]))
            } else {
                format!("{} {:.1}", item.name(), ms(us))
            }
        })
        .collect();
    let longest = order.first().filter(|f| f.1 >= 100).map_or("none of them", |f| f.0.name());
    let gpu_text = gpu.map_or("not read".to_owned(), |g| format!("{:.1} ms", ms(u64::from(g))));
    let stages = if stages_on() {
        let [tick, phases, preparing] = rec.stages;
        format!(
            "; the title's threads (diagnostic): game tick {:.1} ms, render phases {:.1} ms (summed over threads), our preparing {:.1} ms",
            ms(tick),
            ms(phases),
            ms(preparing)
        )
    } else {
        String::new()
    };
    format!(
        "long frame {:.0} ms (median {:.1}; line {nth}{}): class {}: card GPU time {gpu_text}, title CPU time {:.1} ms, our waits {:.1} ms, \
         present interval {:.1} ms, budget {:.1} ms; the longest item in it {longest}; the items, ms (on several threads, they overlap): [{}]{stages}",
        ms(u64::from(us)),
        ms(u64::from(median_us)),
        if nth >= diag_long().map_or(FIRST, |(_, n)| n) { ", now one a minute" } else { "" },
        class.label(),
        ms(u64::from(rec.cpu_us)),
        ms(ours_us(spent)),
        ms(u64::from(us)),
        ms(u64::from(rec.budget_us)),
        items.join(", ")
    )
}

/// The long frames in `times` (microseconds between presents, in order)
/// over `over_us`, each as its ms and where it ended, in seconds from the
/// first present before them: "83@1.84s, 62@3.10s".
pub(crate) fn ends_over(times: &[u32], over_us: u32) -> String {
    let mut out = String::new();
    let mut at = 0u64;
    for &t in times {
        at += u64::from(t);
        if t > over_us {
            if !out.is_empty() {
                out.push_str(", ");
            }
            use std::fmt::Write as _;
            let _ = write!(out, "{:.0}@{:.2}s", f64::from(t) / 1e3, at as f64 / 1e6);
        }
    }
    out
}

/// Once, at the first swap chain: a thread that waits until the card is at
/// work and then logs the PC's PCIe link (`nvidia-smi`; it decides whether a
/// card reading our memory over the bus is plausible) and the timer
/// resolution in effect (`NtQueryTimerResolution`; whether
/// `timeBeginPeriod(1)` took). STUTTER.md log line 5.
pub(crate) fn pc_line_soon() {
    crate::gpubusy::start();
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("larp pc line".into()).spawn(|| {
        // The link's generation drops while the card idles: read once it
        // has had time to load the world's first frames.
        std::thread::sleep(std::time::Duration::from_secs(45));
        tracing::info!(
            "the PC, 45 s after the first swap chain: PCIe link {}; timer resolution {}",
            pcie_link(),
            timer_resolution()
        );
    });
}

/// `nvidia-smi`'s link generation and width, current and the most.
fn pcie_link() -> String {
    let mut command = std::process::Command::new("nvidia-smi");
    command.args([
        "--query-gpu=name,pcie.link.gen.current,pcie.link.gen.max,pcie.link.width.current,pcie.link.width.max",
        "--format=csv,noheader",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    match command.output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            let first = text.lines().next().unwrap_or("").trim().to_owned();
            pcie_text(&first).unwrap_or_else(|| format!("not read (nvidia-smi said {first:?})"))
        }
        Ok(out) => format!("not read (nvidia-smi exit {:?})", out.status.code()),
        Err(e) => format!("not read (no nvidia-smi: {e})"),
    }
}

/// "gen 4 of 4, x8 of x16 (NAME)" from a line of `name, gen, gen max,
/// width, width max`.
fn pcie_text(line: &str) -> Option<String> {
    let parts: Vec<&str> = line.split(',').map(str::trim).collect();
    let [name, generation, most, width, widest] = parts.as_slice() else {
        return None;
    };
    Some(format!("gen {generation} of {most}, x{width} of x{widest} ({name})"))
}

/// The timer resolution in effect, and the coarsest and finest, in ms.
fn timer_resolution() -> String {
    #[cfg(windows)]
    {
        #[link(name = "ntdll", kind = "raw-dylib")]
        unsafe extern "system" {
            /// `(coarsest, finest, current)` in 100 ns units: an NTSTATUS.
            fn NtQueryTimerResolution(coarsest: *mut u32, finest: *mut u32, current: *mut u32) -> i32;
        }
        let (mut coarsest, mut finest, mut current) = (0u32, 0u32, 0u32);
        // SAFETY: three locals of ours.
        let status = unsafe { NtQueryTimerResolution(&mut coarsest, &mut finest, &mut current) };
        if status >= 0 {
            let ms = |t: u32| f64::from(t) / 1e4;
            return format!("{:.3} ms now (coarsest {:.3}, finest {:.3})", ms(current), ms(coarsest), ms(finest));
        }
        format!("not read (status {status:#x})")
    }
    #[cfg(not(windows))]
    {
        "not read".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_frames_are_over_50_ms_and_twice_the_median() {
        assert!(!is_long(50_000, 0));
        assert!(is_long(50_001, 0));
        assert!(is_long(70_000, 30_000));
        assert!(!is_long(70_000, 36_000));
        assert!(!is_long(40_000, 10_000));
    }

    #[test]
    fn lines_are_the_first_forty_then_one_a_minute() {
        assert!(line_due(0, 0, 5));
        assert!(line_due(39, 1_001, 1_002));
        assert!(!line_due(40, 1_001, 1_002));
        assert!(!line_due(40, 1_001, 60_999));
        assert!(line_due(40, 1_001, 61_000));
    }

    #[test]
    fn long_frames_ends_in_the_window() {
        assert_eq!(ends_over(&[30_000, 83_000, 30_000, 67_000], 50_000), "83@0.11s, 67@0.21s");
        assert_eq!(ends_over(&[30_000; 3], 50_000), "");
        assert_eq!(ends_over(&[], 50_000), "");
    }

    fn rec(us: u32, median_us: u32, spent: [u64; ITEMS], let_go: [u64; 2]) -> Rec {
        Rec {
            idx: 0,
            us,
            cpu_us: title_cpu_us(us, &spent),
            budget_us: 16_667,
            median_us,
            extra_us: 0,
            long: true,
            spent,
            let_go,
            stages: [0; STAGES],
        }
    }

    #[test]
    fn the_line_names_the_longest_item_first() {
        let mut spent = [0u64; ITEMS];
        spent[Item::Panel as usize] = 23_100;
        spent[Item::Sweep as usize] = 300;
        spent[Item::CardZones as usize] = 40;
        let r = rec(83_000, 30_100, spent, [12, 200]);
        let l = line(&r, Some(30_500), classify(r.us, Some(30_500), None, &r.spent), 1);
        assert!(l.starts_with("long frame 83 ms (median 30.1; line 1): class title-cpu: card GPU time 30.5 ms, title CPU time 83.0 ms, our waits 23.4 ms"), "{l}");
        assert!(l.contains("the longest item in it the performance panel's frame;"), "{l}");
        assert!(l.contains("[the performance panel's frame 23.1, the sweep 0.3 (let go of 12 idle copies in 0.2 ms)]"), "{l}");
        assert!(!l.contains("card zones"), "{l}");
        let r = rec(83_000, 0, [0; ITEMS], [0, 0]);
        let none = line(&r, None, Class::Unknown, 40);
        assert!(none.contains("the longest item in it none of them") && none.contains("now one a minute"), "{none}");
        assert!(none.contains("card GPU time not read"), "{none}");
    }

    #[test]
    fn title_cpu_leaves_out_what_the_layer_held() {
        let mut spent = [0u64; ITEMS];
        spent[Item::Present as usize] = 12_000;
        spent[Item::PaceWait as usize] = 3_000;
        spent[Item::ReflexSleep as usize] = 1_000;
        spent[Item::Sweep as usize] = 4_000; // not a wait
        assert_eq!(title_cpu_us(50_000, &spent), 34_000);
        assert_eq!(title_cpu_us(10_000, &spent), 0);
    }

    fn spent_of(items: &[(Item, u64)]) -> [u64; ITEMS] {
        let mut spent = [0u64; ITEMS];
        for &(i, us) in items {
            spent[i as usize] = us;
        }
        spent
    }

    #[test]
    fn long_frames_are_classed_gpu_ours_or_title_cpu() {
        const F: u32 = 100_000;
        let none = [0u64; ITEMS];
        // The card's time is half the frame or more.
        assert_eq!(classify(F, Some(50_000), None, &none), Class::Gpu);
        assert_eq!(classify(F, Some(95_000), None, &spent_of(&[(Item::Present, 90_000)])), Class::Gpu);
        // The card was busy over the frame before and this one (a backlog), though under half of this.
        assert_eq!(classify(F, Some(40_000), Some((300_000, 290_000)), &none), Class::Gpu);
        assert_eq!(classify(F, Some(40_000), Some((20_000, 15_000)), &none), Class::TitleCpu);
        // The card was idle and one of our waits is half the frame or more: the longest.
        let spent = spent_of(&[(Item::PipelineWait, 70_000), (Item::Present, 10_000)]);
        assert_eq!(classify(F, Some(10_000), None, &spent), Class::Ours(Item::PipelineWait));
        assert_eq!(classify(F, Some(10_000), None, &spent_of(&[(Item::FlightWait, 50_000)])), Class::Ours(Item::FlightWait));
        assert_eq!(classify(F, Some(10_000), None, &spent_of(&[(Item::Sweep, 60_000)])), Class::Ours(Item::Sweep));
        // Our waits are short, the card idle: the title's own time.
        assert_eq!(classify(F, Some(10_000), None, &spent_of(&[(Item::Present, 49_999)])), Class::TitleCpu);
        assert_eq!(classify(F, Some(0), None, &none), Class::TitleCpu);
        // The title's own fence waits are not ours.
        assert_eq!(classify(F, Some(10_000), None, &spent_of(&[(Item::TitleFenceWait, 90_000)])), Class::TitleCpu);
        // No card time: ours can still say, else unknown.
        assert_eq!(classify(F, None, None, &spent_of(&[(Item::ReflexSleep, 80_000)])), Class::Ours(Item::ReflexSleep));
        assert_eq!(classify(F, None, None, &none), Class::Unknown);
    }

    #[test]
    fn class_labels_and_bands() {
        assert_eq!(Class::Gpu.label(), "gpu");
        assert_eq!(Class::TitleCpu.label(), "title-cpu");
        assert_eq!(Class::Ours(Item::Present).label(), "ours:present");
        assert_eq!(Class::Ours(Item::FlightWait).label(), "ours:flights");
        assert_eq!(Class::Unknown.label(), "unknown");
        assert_eq!([band(50_000), band(99_999), band(100_000), band(249_999)], [0, 0, 1, 1]);
        assert_eq!([band(250_000), band(499_999), band(500_000), band(5_000_000)], [2, 2, 3, 3]);
    }

    #[test]
    fn the_minute_line_counts_by_class_and_band() {
        let mut counts = Counts::new();
        counts.entry("gpu".to_owned()).or_default()[0] += 3;
        counts.entry("gpu".to_owned()).or_default()[1] += 1;
        counts.entry("ours:flights".to_owned()).or_default()[3] += 2;
        let t = summary_text(60_012, 1800, &counts);
        assert_eq!(t, "long frames, last 60 s: 6 of 1800 frames at 50 ms or more; gpu: 50-100 ms x3, 100-250 ms x1; ours:flights: >500 ms x2");
        assert_eq!(summary_text(60_000, 10, &Counts::new()), "long frames, last 60 s: 0 of 10 frames at 50 ms or more");
    }

    #[test]
    fn the_window_text_has_medians_and_95th_percentiles() {
        let mut gpu: Vec<u32> = (1..=100).map(|i| i * 1_000).collect();
        let mut cpu = vec![5_000u32; 10];
        let t = stats_text(&mut gpu, &mut cpu, 2, true);
        assert!(t.contains("card GPU time median 51.0 ms, 95% under 95.0 ms (100 frames read, 2 not)"), "{t}");
        assert!(t.contains("title CPU time median 5.0 ms, 95% under 5.0 ms"), "{t}");
        assert!(stats_text(&mut [], &mut [], 0, true).contains("median n/a ms"));
        let off = stats_text(&mut [], &mut cpu, 7, false);
        assert!(off.starts_with("card GPU time off (LARP_GPU_TIMES=0); title CPU time median 5.0 ms"), "{off}");
    }

    #[test]
    fn a_card_time_counts_only_for_its_own_frame() {
        let slot = AtomicU64::new(0);
        // Frame 5's lists land, then the frame is judged.
        slot_add(&slot, tag(5), 3_000);
        slot_add(&slot, tag(5), 2_000);
        assert_eq!(slot_take(&slot, tag(5)), Some(5_000));
        // A late list of frame 5 lands in the slot frame 5 + RING uses: that frame does not take it.
        let later = 5 + RING as u64;
        assert_ne!(tag(5), tag(later));
        slot_add(&slot, tag(5), 9_000);
        assert_eq!(slot_take(&slot, tag(later)), None);
        // A late one landed first, then the frame's own: the frame's own alone.
        slot_add(&slot, tag(5), 9_000);
        slot_add(&slot, tag(later), 4_000);
        assert_eq!(slot_take(&slot, tag(later)), Some(4_000));
        assert_eq!(slot_take(&slot, tag(later)), None);
        // Frames 0..RING have a tag that is not an empty slot's.
        assert_ne!(tag(0), 0);
        assert_ne!(tag(0), tag(RING as u64));
    }

    #[test]
    fn a_held_frame_costs_what_it_would_have_without_the_hold() {
        // 50 ms between presents, 16 of them the pacer's hold: 34 ms, or the card's if longer.
        assert_eq!(held_cost(50_000, 16_000, 20_000, None), 34_000);
        assert_eq!(held_cost(50_000, 16_000, 20_000, Some(40_000)), 40_000);
        assert_eq!(held_cost(50_000, 16_000, 36_000, Some(30_000)), 36_000);
        // Never the held time itself.
        assert!(held_cost(50_000, 16_000, 0, None) < 50_000);
    }
    #[test]
    fn pcie_lines_are_read() {
        assert_eq!(
            pcie_text("NVIDIA GeForce RTX 5080, 5, 5, 16, 16").as_deref(),
            Some("gen 5 of 5, x16 of x16 (NVIDIA GeForce RTX 5080)")
        );
        assert_eq!(pcie_text("[N/A]"), None);
    }
}
