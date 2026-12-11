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

/// Adds `us` to `item`.
pub fn add(item: Item, us: u64) {
    SPENT[item as usize].fetch_add(us, Relaxed);
}

/// `us` is `item`'s if it is the longest since the last present.
pub fn longest(item: Item, us: u64) {
    SPENT[item as usize].fetch_max(us, Relaxed);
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
const FIRST: u32 = 20;
const LONG_US: u32 = 50_000;
const EVERY_MS: u64 = 60_000;

static LINES: AtomicU32 = AtomicU32::new(0);
/// When the last line was, in ms from [`epoch`] (+1; 0 before the first).
static LAST_LINE_MS: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Whether a frame of `us` is long against the median `median_us` (0:
/// not known yet).
fn is_long(us: u32, median_us: u32) -> bool {
    us > LONG_US && u64::from(us) > 2 * u64::from(median_us)
}

/// Whether a line is due: the first [`FIRST`], then one a minute.
fn line_due(lines: u32, last_ms: u64, now_ms: u64) -> bool {
    lines < FIRST || last_ms == 0 || now_ms.saturating_sub(last_ms - 1) >= EVERY_MS
}

/// A present ended a frame of `us` (0 for the first present), the last
/// frame-time line's median `median_us` (0 before it): the counts are
/// taken, and a long frame gets its line if one is due.
pub(crate) fn frame(us: u32, median_us: u32) {
    let spent: [u64; ITEMS] = std::array::from_fn(|i| SPENT[i].swap(0, Relaxed));
    let let_go: [u64; 2] = std::array::from_fn(|i| LET_GO[i].swap(0, Relaxed));
    if !is_long(us, median_us) {
        return;
    }
    let now_ms = epoch().elapsed().as_millis() as u64;
    let lines = LINES.load(Relaxed);
    if !line_due(lines, LAST_LINE_MS.load(Relaxed), now_ms) {
        return;
    }
    LINES.store(lines + 1, Relaxed);
    LAST_LINE_MS.store(now_ms + 1, Relaxed);
    tracing::info!("{}", line(us, median_us, &spent, let_go, lines + 1));
}

/// The long frame's line: its time, the median, then each item that took
/// 0.1 ms or more, longest first.
fn line(us: u32, median_us: u32, spent: &[u64; ITEMS], let_go: [u64; 2], nth: u32) -> String {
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
    format!(
        "long frame {:.0} ms (median {:.1}; line {nth}{}): the longest item in it {longest}; the items, ms (on several threads, \
         they overlap): [{}]",
        ms(u64::from(us)),
        ms(u64::from(median_us)),
        if nth >= FIRST { ", now one a minute" } else { "" },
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
    fn lines_are_the_first_twenty_then_one_a_minute() {
        assert!(line_due(0, 0, 5));
        assert!(line_due(19, 1_001, 1_002));
        assert!(!line_due(20, 1_001, 1_002));
        assert!(!line_due(20, 1_001, 60_999));
        assert!(line_due(20, 1_001, 61_000));
    }

    #[test]
    fn long_frames_ends_in_the_window() {
        assert_eq!(ends_over(&[30_000, 83_000, 30_000, 67_000], 50_000), "83@0.11s, 67@0.21s");
        assert_eq!(ends_over(&[30_000; 3], 50_000), "");
        assert_eq!(ends_over(&[], 50_000), "");
    }

    #[test]
    fn the_line_names_the_longest_item_first() {
        let mut spent = [0u64; ITEMS];
        spent[Item::Panel as usize] = 23_100;
        spent[Item::Sweep as usize] = 300;
        spent[Item::CardZones as usize] = 40;
        let l = line(83_000, 30_100, &spent, [12, 200], 1);
        assert!(l.starts_with("long frame 83 ms (median 30.1; line 1): the longest item in it the performance panel's frame;"), "{l}");
        assert!(l.contains("[the performance panel's frame 23.1, the sweep 0.3 (let go of 12 idle copies in 0.2 ms)]"), "{l}");
        assert!(!l.contains("card zones"), "{l}");
        let none = line(83_000, 0, &[0; ITEMS], [0, 0], 20);
        assert!(none.contains("the longest item in it none of them") && none.contains("now one a minute"), "{none}");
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
