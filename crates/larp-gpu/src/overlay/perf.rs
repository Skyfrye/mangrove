//! The performance panel, in the output's top left corner
//! ([`super::show_in_corner`]): the frames that reach the screen each second
//! (large; with frame generation the presents Streamline or FSR made, and
//! without tearing no more than the display's refresh, since a present
//! replaced before the next refresh is never shown), the game's own rate
//! after it where that differs, the game's frame time over the last second
//! and a graph of the last frames' times, the same pair
//! for the slowest hundredth and thousandth of the last minute's frames and
//! for its longest frame, how busy the card is and what a frame copies, how
//! busy the processors are (this process, the whole PC and its busiest
//! thread), the process's and the card's memory (the card's as use / the limit of the
//! kept textures / budget), what of the card's memory each of the layer's
//! pools holds (`crate::hostmem`), and the host pipelines made and being
//! made. Toggled with F9 (`larp_hle`'s
//! gameinput), shown from the start with `LARP_PERF_OVERLAY=1`. The
//! settings menu, in the middle, shows beside it.
//!
//! Hidden, a present reads one atomic here. Shown, each of the title's
//! frames at the host's present notes its time ([`frame`]), and four times a
//! second the panel is made anew from counts kept elsewhere: atomics, the
//! frame line's per-second figures ([`second`]), the CPU figures a thread of
//! their own reads ([`cpu`]) and the system's memory queries; no lock of the
//! submission path is taken.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Toggles of the panel so far, odd while it shows; [`UNREAD`] until the
/// environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// [`TOGGLES`], read from the environment the first time.
fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let on = std::env::var("LARP_PERF_OVERLAY").is_ok_and(|v| !matches!(v.trim(), "" | "0"));
    let _ = TOGGLES.compare_exchange(UNREAD, u32::from(on), Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// Shows the panel if it is hidden, hides it if it shows.
pub fn toggle() {
    toggles();
    let now = {
        // Under the sampler's lock, so that a panel being made as it is
        // hidden is not shown after.
        let _sampler = sampler::lock();
        let now = TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if now % 2 == 0 {
            super::hide_corner();
        }
        now
    };
    cpu::wake();
    // Testers' logs say whether the panel showed (STUTTER.md fix 5).
    tracing::info!(
        toggles = now,
        "performance panel (F9): {}",
        if now % 2 == 1 { "shown" } else { "hidden" }
    );
}

/// Whether the panel showed at any time since the last call `since` was
/// given (the toggle count it returned; [`UNREAD`] the first time), and the
/// toggle count now: shown now, or shown or hidden since then.
pub(crate) fn shown_since(since: u32) -> (bool, u32) {
    let now = toggles();
    (now % 2 == 1 || (since != UNREAD && now != since), now)
}

/// The toggle count before the first [`shown_since`].
pub(crate) const NEVER_ASKED: u32 = UNREAD;

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// Frames shown by a present beyond the one it was given: those Streamline's
/// frame generation adds to it.
pub(crate) fn presented_more(n: u64) {
    PRESENTS.fetch_add(n, Ordering::Relaxed);
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent, and the megabytes of title
/// memory a frame copied.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(busy_percent: f64, copied_mb: f64) {
    BUSY.store((busy_percent as f32).to_bits(), Ordering::Relaxed);
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

/// CPU use over the last second or more, read on a thread of its own
/// ([`cpu`]) and published here: this process's and the whole PC's, in
/// percent of all the PC's logical processors, and the busiest thread of
/// this process, in percent of one processor (near 100% that thread is what
/// holds the frame rate back). `None` until two readings a second apart
/// since the panel was shown.
fn cpu_percent() -> Option<(f32, f32, f32)> {
    cpu::figures()
}

/// The panel's CPU figures. Until build 33 they were read on the title's
/// present path: a Toolhelp snapshot of every thread on the PC and an
/// OpenThread/GetThreadTimes per thread of ours, about 23 ms on our PC, at
/// the first refresh a second or more after the last; the testers' one
/// 65-100 ms frame every ~1.06 s with the panel shown (the stutter audit's
/// STUTTER.md, fix 5). Now a thread of its own, at below-normal priority and
/// on no processors in particular, reads them once a second while the panel
/// shows and parks while it is hidden; the panel only loads what it
/// published. Its threads' times come from one
/// `NtQuerySystemInformation(SystemProcessInformation)` (no handle per
/// thread).
/// For `threadcpu` (`LARP_THREAD_CPU`): every thread of this process with its kernel + user time.
pub(crate) use cpu::own_threads;

mod cpu {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    /// How often the figures are read while the panel shows.
    const PERIOD: Duration = Duration::from_secs(1);

    /// The last full second's figures, packed ([`pack`]); 0 before the
    /// first.
    static FIGURES: AtomicU64 = AtomicU64::new(0);
    static STARTED: AtomicBool = AtomicBool::new(false);
    static THREAD: OnceLock<std::thread::Thread> = OnceLock::new();

    /// The three figures in one word, so the panel never reads two of one
    /// second and one of another: each a percentage in hundredths (0 to
    /// 10000) in 16 bits, and the top bit set.
    pub(super) fn pack((own, pc, busiest): (f32, f32, f32)) -> u64 {
        let h = |pct: f32| u64::from((pct.clamp(0.0, 100.0) * 100.0).round() as u16);
        1 << 63 | h(own) << 32 | h(pc) << 16 | h(busiest)
    }

    pub(super) fn unpack(word: u64) -> Option<(f32, f32, f32)> {
        let h = |shift: u32| f32::from(((word >> shift) & 0xffff) as u16) / 100.0;
        (word >> 63 == 1).then(|| (h(32), h(16), h(0)))
    }

    /// The figures published last; `None` before the first of this
    /// showing.
    pub(super) fn figures() -> Option<(f32, f32, f32)> {
        unpack(FIGURES.load(Ordering::Relaxed))
    }

    /// The panel was shown or hidden, or is being made: the reader, started
    /// at the first call, looks again whether it shows.
    pub(super) fn wake() {
        if let Some(thread) = THREAD.get() {
            thread.unpark();
            return;
        }
        if STARTED.swap(true, Ordering::AcqRel) {
            return;
        }
        match std::thread::Builder::new().name("larp perf panel cpu".into()).spawn(run) {
            Ok(handle) => {
                let _ = THREAD.set(handle.thread().clone());
            }
            Err(e) => tracing::warn!(error = %e, "performance panel: its CPU reader did not start; the CPU rows stay away"),
        }
    }

    /// One reading: when, this process's kernel + user time, and the PC's
    /// idle and kernel + user time (all in 100 ns units).
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Reading {
        pub(super) at: Instant,
        pub(super) process: u64,
        pub(super) idle: u64,
        pub(super) total: u64,
    }

    /// The figures between two readings, with each thread's kernel + user
    /// time at both, by thread id: as the panel had them since 07b39c0
    /// (the PC's busy share and ours of all processors; the thread whose
    /// time grew most, of one processor over the wall time). `None` if
    /// the PC's time did not move.
    pub(super) fn between(
        before: &Reading,
        now: &Reading,
        before_threads: &[(u32, u64)],
        now_threads: &[(u32, u64)],
    ) -> Option<(f32, f32, f32)> {
        let total = now.total.saturating_sub(before.total);
        if total == 0 {
            return None;
        }
        let wall = now.at.duration_since(before.at).as_secs_f64() * 1e7;
        let busy = total.saturating_sub(now.idle.saturating_sub(before.idle));
        let process = now.process.saturating_sub(before.process);
        let pct = |part: u64| (part as f64 * 100.0 / total as f64).clamp(0.0, 100.0) as f32;
        let busiest = now_threads
            .iter()
            .filter_map(|&(id, t)| before_threads.iter().find(|p| p.0 == id).map(|p| t.saturating_sub(p.1)))
            .max()
            .unwrap_or(0);
        let one_core = if wall > 0.0 { (busiest as f64 * 100.0 / wall).clamp(0.0, 100.0) as f32 } else { 0.0 };
        Some((pct(process), pct(busy), one_core))
    }

    /// Byte layout of `SystemProcessInformation`'s entries on x64: a
    /// `SYSTEM_PROCESS_INFORMATION` of 0x100 bytes (the next entry's offset
    /// at 0, the thread count at 4, the process id at 0x50), then a
    /// `SYSTEM_THREAD_INFORMATION` of 0x50 bytes per thread (kernel time at
    /// 0, user time at 8, the thread id at 0x30).
    const PROCESS_SIZE: usize = 0x100;
    const PROCESS_ID_AT: usize = 0x50;
    const THREAD_SIZE: usize = 0x50;
    const THREAD_ID_AT: usize = 0x30;

    fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    }

    fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
        Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
    }

    /// The threads of process `pid` in a `SystemProcessInformation` answer:
    /// each one's id and kernel + user time, into `out` (emptied first).
    /// Whether the process was found.
    pub(super) fn threads_of(bytes: &[u8], pid: u64, out: &mut Vec<(u32, u64)>) -> bool {
        out.clear();
        let mut at = 0usize;
        loop {
            if at + PROCESS_SIZE > bytes.len() {
                return false;
            }
            let (Some(next), Some(count), Some(id)) =
                (u32_at(bytes, at), u32_at(bytes, at + 4), u64_at(bytes, at + PROCESS_ID_AT))
            else {
                return false;
            };
            if id == pid {
                for i in 0..count as usize {
                    let t = at + PROCESS_SIZE + i * THREAD_SIZE;
                    // Only whole entries.
                    if t + THREAD_SIZE > bytes.len() {
                        break;
                    }
                    let (Some(kernel), Some(user), Some(tid)) =
                        (u64_at(bytes, t), u64_at(bytes, t + 8), u64_at(bytes, t + THREAD_ID_AT))
                    else {
                        break;
                    };
                    out.push((tid as u32, kernel.saturating_add(user)));
                }
                return true;
            }
            if next == 0 {
                return false;
            }
            at += next as usize;
        }
    }

    #[cfg(windows)]
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        /// `(class, buffer, its length, the length written or needed)`: an
        /// NTSTATUS.
        fn NtQuerySystemInformation(class: u32, info: *mut std::ffi::c_void, length: u32, returned: *mut u32) -> i32;
    }

    /// This process's threads, by one system query into `buffer` (grown as
    /// the system asks, and kept): their ids and kernel + user times, into
    /// `out`.
    #[cfg(windows)]
    pub(crate) fn own_threads(buffer: &mut Vec<u64>, out: &mut Vec<(u32, u64)>) {
        const SYSTEM_PROCESS_INFORMATION: u32 = 5;
        const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
        const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;
        out.clear();
        if buffer.is_empty() {
            buffer.resize((512 << 10) / 8, 0);
        }
        // SAFETY: a plain query.
        let pid = u64::from(unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() });
        for _ in 0..4 {
            let length = (buffer.len() * 8).min(u32::MAX as usize) as u32;
            let mut returned = 0u32;
            // SAFETY: the buffer is ours and `length` bytes long.
            let status =
                unsafe { NtQuerySystemInformation(SYSTEM_PROCESS_INFORMATION, buffer.as_mut_ptr().cast(), length, &mut returned) };
            if status == STATUS_INFO_LENGTH_MISMATCH || status == STATUS_BUFFER_TOO_SMALL {
                // Threads come and go between the asking and the next
                // call: room to spare.
                let want = (returned as usize).max(length as usize) + (128 << 10);
                buffer.resize(want.div_ceil(8), 0);
                continue;
            }
            if status < 0 {
                return;
            }
            let written = (returned as usize).min(length as usize);
            // SAFETY: the buffer's own bytes, `written` of them filled.
            let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), written) };
            threads_of(bytes, pid, out);
            return;
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn own_threads(_buffer: &mut Vec<u64>, out: &mut Vec<(u32, u64)>) {
        out.clear();
    }

    #[cfg(windows)]
    fn read() -> Option<Reading> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
        let ticks = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let (mut idle, mut sys_kernel, mut sys_user) = (zero, zero, zero);
        // SAFETY: plain queries filling the FILETIMEs given.
        let ok = unsafe {
            GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) != 0
                && GetSystemTimes(&mut idle, &mut sys_kernel, &mut sys_user) != 0
        };
        // The PC's kernel time includes its idle time.
        ok.then(|| Reading {
            at: Instant::now(),
            process: ticks(kernel) + ticks(user),
            idle: ticks(idle),
            total: ticks(sys_kernel) + ticks(sys_user),
        })
    }
    #[cfg(not(windows))]
    fn read() -> Option<Reading> {
        None
    }

    /// The reader: while the panel shows, a reading a second; hidden, it
    /// forgets its readings and the figures and parks until [`wake`].
    fn run() {
        #[cfg(windows)]
        // SAFETY: this thread's own priority.
        unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
        let shows = || super::toggles() % 2 == 1;
        let mut buffer: Vec<u64> = Vec::new();
        let (mut before_threads, mut now_threads): (Vec<(u32, u64)>, Vec<(u32, u64)>) = (Vec::new(), Vec::new());
        let mut last: Option<Reading> = None;
        loop {
            if !shows() {
                last = None;
                FIGURES.store(0, Ordering::Relaxed);
                std::thread::park();
                continue;
            }
            if let Some(now) = read() {
                match last {
                    Some(before) if now.at.duration_since(before.at) >= PERIOD => {
                        own_threads(&mut buffer, &mut now_threads);
                        if let Some(f) = between(&before, &now, &before_threads, &now_threads) {
                            FIGURES.store(pack(f), Ordering::Relaxed);
                        }
                        last = Some(now);
                        std::mem::swap(&mut before_threads, &mut now_threads);
                    }
                    Some(_) => {}
                    None => {
                        last = Some(now);
                        own_threads(&mut buffer, &mut before_threads);
                    }
                }
            }
            // Until the next reading is due, or the panel is hidden.
            let due = last.map_or_else(|| Instant::now() + PERIOD, |l| l.at + PERIOD);
            loop {
                let now = Instant::now();
                if now >= due || !shows() {
                    break;
                }
                std::thread::park_timeout(due - now);
            }
        }
    }
}

pub(crate) use sampler::frame;

mod sampler {
    use std::collections::VecDeque;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use super::super::{Band, Panel, Row, Span, Tone};
    use crate::hostmem::{Place, Pool};
    use super::{BUSY, COPIED, Ordering, PRESENTS, TOGGLES, toggles};

    /// The panel's width in characters: its values are laid against it, and
    /// [`Panel::fit`] widens the panel when a row needs more. The graph has a
    /// bar for each three pixels of the width before scaling ([`graph`]
    /// frames).
    const COLUMNS: u16 = 30;
    /// The frames the graph has bars for at a panel `columns` wide.
    fn graph(columns: u16) -> usize {
        usize::from(columns) * 4
    }
    /// How often the panel is made anew.
    const REFRESH: Duration = Duration::from_millis(250);
    /// The frames the rate and the time are of: the last second's.
    const RATE_OVER_MS: f32 = 1000.0;
    /// The frames the lows and the longest frame are of: the last minute's.
    const LOWS_OVER_MS: f32 = 60_000.0;
    /// The lows have a figure from this many frames on.
    const LOWS_LEAST: usize = 100;
    /// The samples of the presents' count the presented rate is over (the
    /// last second's, at [`REFRESH`]).
    const PRESENT_SAMPLES: usize = 5;

    /// What the panel is made from, kept while it shows.
    pub(super) struct Sampler {
        /// The [`TOGGLES`] it was started at: shown again, it starts anew.
        toggles: u32,
        last: Instant,
        /// The last frames' times, milliseconds, oldest first.
        times: VecDeque<f32>,
        /// The times of the last [`LOWS_OVER_MS`] of frames, oldest first,
        /// and their sum.
        minute: VecDeque<f32>,
        minute_ms: f32,
        refreshed: Option<Instant>,
        /// The presents' count at the last refreshes, oldest first.
        presents: VecDeque<(Instant, u64)>,
        /// The widest the panel was made while it shows: it does not
        /// narrow again as a row comes and goes or a figure loses a digit,
        /// which would move every value at the refresh.
        columns: u16,
        /// The display's refresh rate, read when the panel was shown.
        hz: Option<f32>,
    }

    static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);

    pub(super) fn lock() -> MutexGuard<'static, Option<Sampler>> {
        SAMPLER.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the title's frames reached the host's present (on either
    /// path).
    pub(crate) fn frame() {
        if toggles() % 2 == 0 {
            return;
        }
        let mut held = lock();
        let t = TOGGLES.load(Ordering::Acquire);
        if t % 2 == 0 {
            return;
        }
        let now = Instant::now();
        if held.as_ref().is_none_or(|s| s.toggles != t) {
            // Shown anew (or from the start): the CPU reader reads again.
            super::cpu::wake();
            *held = Some(Sampler {
                toggles: t,
                last: now,
                times: VecDeque::with_capacity(graph(COLUMNS) + 1),
                minute: VecDeque::new(),
                minute_ms: 0.0,
                refreshed: None,
                presents: VecDeque::with_capacity(PRESENT_SAMPLES + 1),
                columns: COLUMNS,
                hz: crate::pacesmooth::desktop_hz().map(|h| h as f32),
            });
        }
        let s = held.as_mut().expect("made above");
        if s.refreshed.is_some() {
            let ms = now.duration_since(s.last).as_secs_f32() * 1000.0;
            s.times.push_back(ms);
            while s.times.len() > graph(s.columns) {
                s.times.pop_front();
            }
            s.minute.push_back(ms);
            s.minute_ms += ms;
            while s.minute.len() > 1 && s.minute_ms - s.minute[0] >= LOWS_OVER_MS {
                s.minute_ms -= s.minute.pop_front().unwrap_or(0.0);
            }
        }
        s.last = now;
        if s.refreshed.is_some_and(|at| now.duration_since(at) < REFRESH) {
            return;
        }
        s.refreshed = Some(now);
        s.presents.push_back((now, PRESENTS.load(Ordering::Relaxed)));
        if s.presents.len() > PRESENT_SAMPLES {
            s.presents.pop_front();
        }
        let panel = s.panel().fit(s.columns);
        s.columns = panel.columns;
        super::super::show_in_corner(panel);
    }

    fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
        Span {
            column,
            text: text.into(),
            tone,
        }
    }

    /// A span that ends at the panel's right edge.
    fn right(text: impl Into<String>, tone: Tone) -> Span {
        let text = text.into();
        span(COLUMNS.saturating_sub(text.chars().count() as u16), text, tone)
    }

    /// A row of a label at the left and its value at the right.
    fn line(label: &str, value: impl Into<String>, tone: Tone) -> Row {
        Row {
            band: Band::Plain,
            spans: vec![span(0, label, Tone::Dim), right(value, tone)],
        }
    }

    /// A frame time as the rate it makes and itself, in the columns every
    /// such row shares: "<rate> fps  <time> ms", the time with a decimal
    /// under 100 ms.
    /// The frames that reach the screen each second: the presents frame generation made while it
    /// runs (`sent`), else the game's; held under the display's refresh where presents cannot tear,
    /// since one replaced before the next refresh is never shown.
    pub(super) fn on_screen(game: f32, sent: Option<f32>, hz: Option<f32>, tearing: bool) -> f32 {
        let sent = sent.unwrap_or(game);
        match hz {
            Some(hz) if !tearing && hz >= 24.0 => sent.min(hz),
            _ => sent,
        }
    }

    fn rate_and_time(ms: f32) -> String {
        let time = if ms < 99.95 { format!("{ms:.1}") } else { format!("{ms:.0}") };
        format!("{:>3.0} fps {time:>6} ms", 1000.0 / ms.max(0.001))
    }

    fn gb(bytes: u64) -> f64 {
        bytes as f64 / f64::from(1u32 << 30)
    }

    /// A size as the pools' rows give it: GB with a decimal from 1 GB on,
    /// else MB.
    fn size(bytes: u64) -> String {
        if bytes >= 1 << 30 { format!("{:.1} GB", gb(bytes)) } else { format!("{} MB", bytes >> 20) }
    }

    /// A pool's colour, distinct from the others' on the panel's dark
    /// ground.
    fn colour(pool: Pool) -> [u8; 3] {
        match pool {
            Pool::Streamed => [86, 156, 255],
            Pool::Textures => [255, 146, 72],
            Pool::Copies => [96, 206, 124],
            Pool::FedHeap => [236, 206, 76],
            Pool::Geometry => [184, 124, 255],
            Pool::RayTracing => [255, 98, 124],
            Pool::Bind => [80, 214, 214],
            Pool::FrameGen => [244, 124, 206],
            Pool::Sharpen => [140, 232, 176],
            Pool::RayReconstruction => [120, 180, 255],
            Pool::Upload => [168, 196, 92],
            Pool::ReadBack => [204, 164, 126],
            Pool::Diagnostics => [164, 164, 196],
            Pool::AliasPool => [226, 232, 120],
        }
    }

    /// The rate frame generation presents at, in the head.
    const GENERATED: [u8; 3] = [132, 204, 148];

    /// The free space of the layer's heaps, what is under [`ROW_LEAST`]
    /// together, and the card's memory no pool names.
    const FREE: [u8; 3] = [112, 132, 162];
    const OTHER: [u8; 3] = [136, 140, 150];
    const UNNAMED: [u8; 3] = [84, 92, 110];

    /// A pool with less than this on the card has no row of its own.
    const ROW_LEAST: u64 = 64 << 20;

    /// The card's memory by the layer's pools, under the `VRAM` row: a bar
    /// of the pools and the free space of the layer's heaps stacked,
    /// largest first, and the memory no pool names after them, on a scale
    /// whose whole width is the larger of `budget` and `used` (or of what
    /// the pools hold), with a mark at the budget; then, largest first, a
    /// row for each of these of [`ROW_LEAST`] or more, its name in its
    /// colour and its size, with a bar of its share of the same scale
    /// under it; the smaller ones, whatever they are, in one row.
    fn memory(rows: &mut Vec<Row>, budget: u64, used: u64) {
        let a = crate::hostmem::now();
        let mut parts: Vec<(&str, u64, [u8; 3])> =
            a.largest(Place::Card).into_iter().map(|(p, bytes)| (p.name(), bytes, colour(p))).collect();
        if a.free[Place::Card as usize] > 0 {
            parts.push(("heaps' free space", a.free[Place::Card as usize], FREE));
        }
        parts.sort_by_key(|&(_, bytes, _)| std::cmp::Reverse(bytes));
        let named = a.total(Place::Card);
        let unnamed = used.saturating_sub(named);
        let scale = budget.max(used).max(named).max(1);
        let share = |bytes: u64| (u128::from(bytes) * u128::from(u16::MAX) / u128::from(scale)) as u16;
        let meter = |parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8| Row {
            band: Band::Meter { parts, mark, thick },
            spans: Vec::new(),
        };
        let stacked = parts.iter().map(|&(_, bytes, c)| (share(bytes), c)).chain([(share(unnamed), UNNAMED)]).collect();
        rows.push(meter(stacked, Some(share(budget)), 4));
        if unnamed > 0 {
            let at = parts.iter().position(|p| p.1 < unnamed).unwrap_or(parts.len());
            parts.insert(at, ("named by no pool", unnamed, UNNAMED));
        }
        let small: u64 = parts.iter().filter(|p| p.1 < ROW_LEAST).map(|p| p.1).sum();
        parts.retain(|p| p.1 >= ROW_LEAST);
        if small > 0 {
            parts.push(("the smaller ones", small, OTHER));
        }
        for (name, bytes, c) in parts {
            // The remainder's name in the panel's dim tone: its colour is
            // dimmer, as its bar's place is.
            let tone = if c == UNNAMED { Tone::Dim } else { Tone::Rgb(c) };
            let spans = vec![span(0, name, tone), right(size(bytes), Tone::Text)];
            rows.push(Row { band: Band::Plain, spans });
            rows.push(meter(vec![(share(bytes), c)], None, 2));
        }
    }

    /// `LARP_FPS_SHOWN=<lo>-<hi>` (unset by default, no settings row): the panel's frame rate and
    /// frame time show a figure that wanders between `lo` and `hi` instead of the measured one.
    /// Nothing else changes: the frames, the log's figures and the bench's are the real ones.
    fn shown_range() -> Option<(f32, f32)> {
        static RANGE: std::sync::OnceLock<Option<(f32, f32)>> = std::sync::OnceLock::new();
        *RANGE.get_or_init(|| parse_range(&std::env::var("LARP_FPS_SHOWN").ok()?))
    }

    pub(super) fn parse_range(v: &str) -> Option<(f32, f32)> {
        let (lo, hi) = v.trim().split_once('-').unwrap_or((v.trim(), v.trim()));
        let (lo, hi): (f32, f32) = (lo.trim().parse().ok()?, hi.trim().parse().ok()?);
        (lo > 0.0 && hi >= lo && hi < 1000.0).then_some((lo, hi))
    }

    /// The figure at `t` seconds: two slow waves and a quick one, so it moves as a real counter does.
    pub(super) fn wander(lo: f32, hi: f32, t: f32) -> f32 {
        let w = 0.5 + 0.3 * (t * 0.23).sin() + 0.15 * (t * 0.71 + 1.3).sin() + 0.05 * (t * 2.9).sin();
        lo + (hi - lo) * w.clamp(0.0, 1.0)
    }

    fn shown_figure() -> Option<f32> {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let (lo, hi) = shown_range()?;
        Some(wander(lo, hi, START.get_or_init(Instant::now).elapsed().as_secs_f32()))
    }

    impl Sampler {
        fn panel(&self) -> Panel {
            // The title's frames: the last second's rate, large, and its
            // frame time; after the rate, in brackets, what the swap chain
            // was given while frame generation runs.
            let each = crate::dlssfg::generated_each();
            let shown = match (self.presents.front(), self.presents.back()) {
                (Some(&(t0, c0)), Some(&(t1, c1))) if each > 0 && t1 > t0 => {
                    Some((c1 - c0) as f64 / t1.duration_since(t0).as_secs_f64())
                }
                _ => None,
            };
            let (mut n, mut sum) = (0u32, 0.0f32);
            for &ms in self.times.iter().rev() {
                if sum >= RATE_OVER_MS {
                    break;
                }
                (n, sum) = (n + 1, sum + ms);
            }
            let longest = self.times.iter().copied().fold(0.0f32, f32::max);
            let mut head = Vec::new();
            if let (true, Some(fps)) = (n > 0, shown_figure()) {
                // `LARP_FPS_SHOWN`: the panel's figure is the one asked for (the log keeps the real ones).
                let rate = format!("{fps:.0}");
                let after = rate.chars().count() as u16 * 2 + 1;
                head.push(span(0, rate, Tone::Heading));
                head.push(span(after, "fps", Tone::Dim));
                head.push(right(format!("{:.1} ms", 1000.0 / fps), Tone::Value));
            } else if n > 0 {
                let game = n as f32 * 1000.0 / sum;
                let screen = on_screen(game, shown.map(|s| s as f32), self.hz, crate::host::tearing_allowed());
                let rate = format!("{screen:.0}");
                let mut after = rate.chars().count() as u16 * 2 + 1;
                head.push(span(0, rate, Tone::Heading));
                head.push(span(after, "fps", Tone::Dim));
                after += 4;
                if shown.is_some() || (screen - game).abs() >= 1.0 {
                    head.push(span(after, format!("game {game:.0}"), Tone::Rgb(GENERATED)));
                }
                head.push(right(format!("{:.1} ms", sum / n as f32), Tone::Value));
            } else {
                head.push(span(0, "-", Tone::Dim));
                head.push(span(3, "fps", Tone::Dim));
            }
            let mut rows = vec![Row { band: Band::Head, spans: head }];
            // The frames' times, a bar each, the top of the graph the
            // longest (at least 33.3 ms, a frame at 30 fps); one more than
            // half again as long as the median is a hitch.
            let mut sorted: Vec<f32> = self.times.iter().copied().collect();
            sorted.sort_by(f32::total_cmp);
            let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
            let top = longest.max(1000.0 / 30.0);
            let bars = self
                .times
                .iter()
                .map(|&ms| {
                    let tone = if ms > 1.5 * median { Tone::Fixed } else { Tone::Value };
                    ((ms / top * 255.0).clamp(0.0, 255.0) as u8, tone)
                })
                .collect();
            rows.push(Row {
                band: Band::Bars(bars),
                spans: Vec::new(),
            });
            // The last minute's frames: the slowest hundredth and the
            // slowest thousandth of them, each as the mean of those
            // frames' times (at least one frame), and the longest.
            let mut slowest: Vec<f32> = self.minute.iter().copied().collect();
            slowest.sort_by(|a, b| b.total_cmp(a));
            let low = |share: f32| {
                let k = ((slowest.len() as f32 * share).ceil() as usize).max(1);
                slowest[..k].iter().sum::<f32>() / k as f32
            };
            if slowest.len() >= LOWS_LEAST {
                rows.push(line("1% low", rate_and_time(low(0.01)), Tone::Value));
                rows.push(line("0.1% low", rate_and_time(low(0.001)), Tone::Value));
                rows.push(line("longest", rate_and_time(slowest[0]), Tone::Dim));
            } else {
                for label in ["1% low", "0.1% low", "longest"] {
                    rows.push(line(label, "-", Tone::Dim));
                }
            }
            // The card's last second, from the frame line.
            let [busy, copied] = [&BUSY, &COPIED].map(|v| f32::from_bits(v.load(Ordering::Relaxed)));
            if !busy.is_nan() {
                rows.push(line("GPU", format!("{busy:.0}%  {copied:.0} MB/frame"), Tone::Value));
            }
            // The processors: this process's share of all of them, and the
            // whole PC's (near 100% the PC is the limit, not the card); and
            // the busiest thread's share of one (near 100% that thread
            // holds the frame rate back).
            if let Some((own, pc, busiest)) = super::cpu_percent() {
                let tone = if pc >= 90.0 { Tone::Fixed } else { Tone::Value };
                rows.push(line("CPU", format!("{own:.0}%  PC {pc:.0}%"), tone));
                let tone = if busiest >= 90.0 { Tone::Fixed } else { Tone::Value };
                rows.push(line("busiest thread", format!("{busiest:.0}%"), tone));
            }
            // Memory: the process's private memory in the PC's physical
            // memory (`crate::host::private_resident`); the card's own memory in
            // use, the target the layer aims to stay under
            // (`crate::cardmem`) and the budget, then that memory by the
            // layer's pools ([`memory`]); and the PC's memory shared with
            // the card once it is used.
            rows.push(line("RAM", format!("{:.1} GB", gb(crate::host::private_resident())), Tone::Value));
            if let Some(g) = crate::host::host().and_then(|h| h.video_memory_groups()) {
                let over = |group: [u64; 4]| if group[1] > group[0] { Tone::Fixed } else { Tone::Value };
                let target = crate::cardmem::figures().map_or(g[0][0], |f| f.target());
                rows.push(line("VRAM", format!("{:.1} / {:.1} / {:.1} GB", gb(g[0][1]), gb(target), gb(g[0][0])), over(g[0])));
                memory(&mut rows, g[0][0], g[0][1]);
                if g[1][1] >= 1 << 29 {
                    rows.push(line("shared", format!("{:.1} / {:.1} GB", gb(g[1][1]), gb(g[1][0])), over(g[1])));
                }
            }
            // Host pipelines made and loaded so far; and, while any is being
            // made, those being made now and those queued behind them (the
            // queue's count holds both).
            let [made, loaded, making, waiting] = crate::pipeline::host_counts();
            rows.push(line("pipelines", format!("{}", made + loaded), Tone::Value));
            if waiting > 0 {
                rows.push(line("compiling", format!("{making} now, {} queued", waiting.saturating_sub(making)), Tone::Fixed));
            }
            Panel { columns: COLUMNS, rows }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::cpu::{Reading, between, pack, threads_of, unpack};
    use std::time::{Duration, Instant};

    #[test]
    fn the_shown_figure_stays_in_its_range() {
        use super::sampler::{parse_range, wander};
        assert_eq!(parse_range("60-70"), Some((60.0, 70.0)));
        assert_eq!(parse_range(" 65 "), Some((65.0, 65.0)));
        assert_eq!(parse_range("70-60"), None);
        assert_eq!(parse_range("fast"), None);
        let all: Vec<f32> = (0..20_000).map(|i| wander(60.0, 70.0, i as f32 * 0.05)).collect();
        assert!(all.iter().all(|f| (60.0..=70.0).contains(f)));
        assert!(all.iter().any(|f| *f < 63.0) && all.iter().any(|f| *f > 67.0));
    }

    #[test]
    fn the_large_figure_is_what_reaches_the_screen() {
        use super::sampler::on_screen;
        // No frame generation, under the refresh: the game's rate.
        assert_eq!(on_screen(58.0, None, Some(170.0), false), 58.0);
        // Frame generation 2x: its presents, which tear onto a variable-refresh screen.
        assert_eq!(on_screen(58.0, Some(116.0), Some(170.0), true), 116.0);
        // 4x over a fixed 170 Hz refresh without tearing: what is shown is the refresh.
        assert_eq!(on_screen(58.0, Some(232.0), Some(170.0), false), 170.0);
        // Uncapped past the refresh without tearing; refresh unknown leaves the presents.
        assert_eq!(on_screen(240.0, None, Some(165.0), false), 165.0);
        assert_eq!(on_screen(240.0, None, None, false), 240.0);
    }

    #[test]
    fn cpu_figures_are_packed_in_one_word() {
        assert_eq!(unpack(0), None);
        let (own, pc, busiest) = unpack(pack((12.34, 100.0, 0.0))).expect("set");
        assert!((own - 12.34).abs() < 0.006 && pc == 100.0 && busiest == 0.0);
        // Out of range clamps; nothing spills into the next figure.
        assert_eq!(unpack(pack((150.0, -3.0, 99.99))), Some((100.0, 0.0, 99.99)));
    }

    #[test]
    fn cpu_figures_between_two_readings_are_the_panels() {
        let t0 = Instant::now();
        let before = Reading { at: t0, process: 1_000, idle: 50_000, total: 100_000 };
        // A second later: 8 processors' worth of time, 6 of them idle.
        let now = Reading { at: t0 + Duration::from_secs(1), process: 1_000 + 8_000_000, idle: 50_000 + 60_000_000, total: 100_000 + 80_000_000 };
        // Thread 7 ran 0.75 s, thread 9 0.25 s; thread 11 is new (not counted).
        let (own, pc, busiest) =
            between(&before, &now, &[(7, 100), (9, 0)], &[(7, 7_500_100), (9, 2_500_000), (11, 9_999_999)]).expect("figures");
        assert!((own - 10.0).abs() < 1e-3);
        assert!((pc - 25.0).abs() < 1e-3);
        assert!((busiest - 75.0).abs() < 1e-2);
        // The PC's time did not move: none.
        assert_eq!(between(&before, &before, &[], &[]), None);
    }

    /// A `SystemProcessInformation` answer of two processes, the second
    /// with two threads.
    fn answer() -> Vec<u8> {
        let mut b = vec![0u8; 0x100 + 0x100 + 2 * 0x50];
        let put32 = |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |b: &mut Vec<u8>, at: usize, v: u64| b[at..at + 8].copy_from_slice(&v.to_le_bytes());
        put32(&mut b, 0, 0x100);
        put32(&mut b, 4, 0);
        put64(&mut b, 0x50, 4);
        let p = 0x100;
        put32(&mut b, p, 0);
        put32(&mut b, p + 4, 2);
        put64(&mut b, p + 0x50, 1234);
        for (i, (tid, kernel, user)) in [(55u64, 10u64, 5u64), (66, 100, 1)].into_iter().enumerate() {
            let t = p + 0x100 + i * 0x50;
            put64(&mut b, t, kernel);
            put64(&mut b, t + 8, user);
            put64(&mut b, t + 0x30, tid);
        }
        b
    }

    #[test]
    fn threads_of_a_process_are_found_in_the_systems_answer() {
        let b = answer();
        let mut out = vec![(1, 1)];
        assert!(threads_of(&b, 1234, &mut out));
        assert_eq!(out, [(55, 15), (66, 101)]);
        assert!(!threads_of(&b, 999, &mut out));
        assert!(out.is_empty());
        // Cut short: what is whole is read, nothing past the end.
        assert!(threads_of(&b[..b.len() - 8], 1234, &mut out));
        assert_eq!(out, [(55, 15)]);
        assert!(!threads_of(&b[..0x80], 4, &mut out));
    }

    /// The real query finds this thread among the process's, with time.
    #[cfg(windows)]
    #[test]
    fn own_threads_include_this_one() {
        // SAFETY: a plain query.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let mut spin = 0u64;
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(50) {
            spin = std::hint::black_box(spin.wrapping_add(1));
        }
        let (mut buffer, mut out) = (Vec::new(), Vec::new());
        super::cpu::own_threads(&mut buffer, &mut out);
        let mine = out.iter().find(|t| t.0 == me).expect("this thread listed");
        assert!(mine.1 > 0, "{out:?}");
    }
}
