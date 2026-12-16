//! The drain diet (`LARP_DRAINDIET`, off by default, read once): the
//! title's buffer-only barrier calls held back and sent later, joined, just
//! before the first command they could matter for. No entry is dropped and
//! no layout change moves; each host `Barrier` call that goes away stood
//! between commands that do not meet.
//!
//! - unset, or any value but the two below: nothing changes, nothing is
//!   looked at or counted, no list has a tracker;
//! - `count`: everything is recorded as before; a tracker on each title
//!   list follows the calls and counts what regrouping would do;
//! - `1`: regrouped. A buffer-only call the tracker owes is kept by the
//!   list's [`Slot`] as the title made it and recorded later: with the
//!   other calls owed, as one host call, where the tracker sends them, or
//!   inside the next call that goes where the title made it.
//!
//! Two more switches, read once, for a picture that breaks with `1`:
//! `LARP_DRAINDIET_KEEP=<name>,<name>` makes the programs whose name holds
//! one of the names blind (a built-in table, [`KEEP`], is always in it);
//! `LARP_DRAINDIET_MOST=<n>` owes only the first n buffer-only calls of a
//! frame, for a bisect.
//!
//! `LARP_DRAINDIET_TRACE=<folder>` (with the switch set) writes what the
//! trackers were told for a few frames of each bench stop, for the replay
//! with its what-ifs ([`trace`], `larp drain-replay`).
//!
//! [`model`] and [`track`] are pure. Here: the switch, the tracker's place
//! on a title list ([`Slot`], which `crate::list` drives from the title's
//! entry points) and the lines with the frame line.
//!
//! Every command of the title's has the accesses [`glue`] works out from
//! what the title set on the list: dispatches, draws, mesh draws, indirect
//! executions, copies, resolves and clears. A command the glue cannot look
//! into is blind: it reads and writes everything, so an owed call is sent
//! before it. Work of the layer's own that rides on a title call (a depth
//! texture's twin copied at a barrier call, zeros given to a texture, a
//! copy made on the card, a clamp) is own work: everything, read and
//! written.

use std::panic::Location;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) mod glue;
pub(crate) mod model;
pub(crate) mod trace;
pub(crate) mod track;

pub(crate) use model::{CallClass, Decision, NowWhy, Tuple, Why};

/// What the switch asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// Unset, or anything but the two values: nothing changes.
    Off,
    /// `count`: nothing changes; what regrouping would do is counted.
    Count,
    /// `1`: regrouped (and counted).
    On,
}

impl Mode {
    /// (Not `crate::diet::Mode::of`: there unset means on.)
    pub(crate) fn of(value: Option<&str>) -> Mode {
        match value {
            Some("1") => Mode::On,
            Some("count") => Mode::Count,
            _ => Mode::Off,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The mode for the tests of this thread, whatever the environment.
    static FORCED: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
}

/// Sets the mode for this thread's tests until the guard goes.
#[cfg(test)]
pub(crate) fn force(mode: Mode) -> impl Drop {
    struct Back(Option<Mode>);
    impl Drop for Back {
        fn drop(&mut self) {
            FORCED.set(self.0);
        }
    }
    Back(FORCED.replace(Some(mode)))
}

/// The mode, read once (said once when set).
pub(crate) fn mode() -> Mode {
    #[cfg(test)]
    if let Some(mode) = FORCED.get() {
        return mode;
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = Mode::of(std::env::var("LARP_DRAINDIET").ok().as_deref());
        match mode {
            Mode::Off => {}
            Mode::Count => tracing::info!(
                "drain diet: the title's barrier calls are followed and what regrouping would do is counted; \
                 everything is recorded as before (LARP_DRAINDIET=count)"
            ),
            Mode::On => tracing::info!(
                "drain diet: the title's buffer-only barrier calls are held back and sent joined, just before the first \
                 command they could matter for (LARP_DRAINDIET=1)"
            ),
        }
        mode
    })
}

/// Whether the switch is set (`count` or `1`): the one read every hook
/// makes.
#[inline]
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Programs the drain diet keeps blind whatever the switch says: those
/// whose name holds one of these. (None is known to need it.)
const KEEP: [&str; 0] = [];

/// The names of `LARP_DRAINDIET_KEEP` (`value`), after the built-in ones:
/// split at commas, without the spaces around them, none empty.
fn keep_names(value: Option<&str>) -> Vec<String> {
    let said = value.unwrap_or("").split(',').map(str::trim).filter(|n| !n.is_empty());
    KEEP.iter().copied().chain(said).map(str::to_owned).collect()
}

/// Whether the fallback table keeps the program named `name` blind
/// (`LARP_DRAINDIET_KEEP` and [`KEEP`], read once; said once).
pub(crate) fn kept(name: &str) -> bool {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let names = keep_names(std::env::var("LARP_DRAINDIET_KEEP").ok().as_deref());
        if !names.is_empty() {
            tracing::info!("drain diet: programs whose name holds one of {names:?} are kept blind (LARP_DRAINDIET_KEEP)");
        }
        names
    });
    kept_by(names, name)
}

fn kept_by(names: &[String], name: &str) -> bool {
    names.iter().any(|n| name.contains(n.as_str()))
}

/// `LARP_DRAINDIET_MOST=<n>`: only the first n buffer-only calls of a
/// frame may be owed, over all the title's lists (which of two lists
/// recorded at once comes first is not fixed).
pub(crate) struct Budget {
    most: u32,
    frame: AtomicU64,
    used: std::sync::atomic::AtomicU32,
}

impl Budget {
    pub(crate) const fn new(most: u32) -> Budget {
        Budget { most, frame: AtomicU64::new(u64::MAX), used: std::sync::atomic::AtomicU32::new(0) }
    }

    /// Whether one more buffer-only call may be owed in frame `frame`.
    pub(crate) fn take(&self, frame: u64) -> bool {
        if self.frame.swap(frame, Relaxed) != frame {
            self.used.store(0, Relaxed);
        }
        self.used.fetch_add(1, Relaxed) < self.most
    }
}

/// The budget of `LARP_DRAINDIET_MOST` (none: unset or no number; read
/// once, said once).
fn budget() -> Option<&'static Budget> {
    static BUDGET: OnceLock<Option<Budget>> = OnceLock::new();
    BUDGET
        .get_or_init(|| {
            let most: u32 = std::env::var("LARP_DRAINDIET_MOST").ok()?.trim().parse().ok()?;
            tracing::info!("drain diet: only the first {most} buffer-only calls of a frame are owed (LARP_DRAINDIET_MOST)");
            Some(Budget::new(most))
        })
        .as_ref()
}

/// The kinds of command, for the coverage line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Draw,
    Mesh,
    Compute,
    Indirect,
    Copy,
    Clear,
    Other,
}

impl Kind {
    pub(crate) const COUNT: usize = 7;
    const NAMES: [&'static str; Kind::COUNT] = ["draws", "mesh", "compute", "indirect", "copies", "clears", "other"];
}

/// The kinds of call that cut, for the cuts line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CutKind {
    /// A bottom-of-pipe value write.
    Write,
    /// A wait for a memory value.
    Wait,
    /// A query's begin, end or resolve.
    Query,
}

impl CutKind {
    pub(crate) const COUNT: usize = 3;
    const NAMES: [&'static str; CutKind::COUNT] = ["value writes", "waits", "queries"];
}

/// The sizes of title lists by their barrier calls.
const SIZES: [&str; 5] = ["1", "2-3", "4-7", "8-15", "16+"];

fn size(calls: u32) -> usize {
    match calls {
        0..=1 => 0,
        2..=3 => 1,
        4..=7 => 2,
        8..=15 => 3,
        _ => 4,
    }
}

/// The kinds of work of the layer's own that ride on a title call, for the
/// own work line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Own {
    /// A depth texture's twin copied ahead of or behind a barrier call.
    Twin,
    /// Zeros given to a texture at a barrier call.
    Zeros,
    /// A copy of the title's made on the card, with the layer's refreshes
    /// and waits around it.
    CardCopy,
    /// The clamp of an indirect dispatch's record.
    Clamp,
}

impl Own {
    pub(crate) const COUNT: usize = 4;
    const NAMES: [&'static str; Own::COUNT] =
        ["barrier calls with a twin copy", "with zeros given", "copies on the card", "clamps"];
}

/// One texture entry of a title barrier call, as `crate::barriers`
/// reads it for the glue.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct TextureEntry {
    /// The title's texture object.
    pub(crate) resource: usize,
    /// The layout after is an unordered-access one.
    pub(crate) unordered: bool,
    /// The entry changes the host layout of a texture that was in use
    /// (sync before is not none), and the texture's unordered access is
    /// its own, not a twin's.
    pub(crate) changed: bool,
    /// The host layouts before and after differ.
    pub(crate) moved: bool,
    /// A depth texture's twin is copied at the call: behind it (true: the
    /// entry enters unordered access) or ahead of it (false: it leaves).
    pub(crate) twin: Option<bool>,
    /// The entry takes the texture into use out of the undefined layout:
    /// its layouts and flags, for `crate::barriers::zeros_at`.
    pub(crate) taken: Option<([u32; 2], u32)>,
}

/// How many hooks pass for one that is timed.
const TIMED_EVERY: u32 = 8;

/// The processor's tick counter (elsewhere: nanoseconds since the first
/// ask).
#[inline]
fn ticks() -> u64 {
    #[cfg(target_arch = "x86_64")]
    #[allow(unused_unsafe)]
    // SAFETY: reads a counter.
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
    }
}

/// What a tick is worth, and what a timed hook that does nothing reads.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rate {
    ns_a_tick: f64,
    empty: f64,
}

/// When the first list with a tracker was made, on both clocks.
static ORIGIN: OnceLock<(std::time::Instant, u64)> = OnceLock::new();

fn rate() -> Rate {
    static EMPTY: OnceLock<f64> = OnceLock::new();
    let empty = *EMPTY.get_or_init(|| {
        let mut pairs: Vec<u64> = (0..255)
            .map(|_| {
                let began = std::hint::black_box(ticks());
                ticks().wrapping_sub(began)
            })
            .collect();
        pairs.sort_unstable();
        pairs[pairs.len() / 2] as f64
    });
    let &(at, tick) = ORIGIN.get_or_init(|| (std::time::Instant::now(), ticks()));
    let passed = ticks().wrapping_sub(tick);
    let ns_a_tick = if passed == 0 { 0.0 } else { at.elapsed().as_nanos() as f64 / passed as f64 };
    Rate { ns_a_tick, empty }
}

/// The time of a list's hooks: one hook in [`TIMED_EVERY`] is timed,
/// picked by a generator of the list's own so that no pattern of calls
/// hides from it.
pub(crate) struct Clock {
    pick: u32,
    ticks: u64,
    timed: u32,
}

impl Clock {
    fn new(seed: u32) -> Clock {
        Clock { pick: seed | 1, ticks: 0, timed: 0 }
    }

    /// A hook begins: what to give [`Clock::stop`] (0: not timed).
    #[inline]
    pub(crate) fn start(&mut self) -> u64 {
        // (xorshift32)
        self.pick ^= self.pick << 13;
        self.pick ^= self.pick >> 17;
        self.pick ^= self.pick << 5;
        if self.pick % TIMED_EVERY == 0 { ticks().max(1) } else { 0 }
    }

    /// The hook ends.
    #[inline]
    pub(crate) fn stop(&mut self, began: u64) {
        if began != 0 {
            self.ticks += ticks().wrapping_sub(began);
            self.timed += 1;
        }
    }
}

/// Microseconds a frame of `timed` timed hooks that took `ticks`.
fn tracker_us(ticks: f64, timed: f64, rate: Rate, frames: f64) -> f64 {
    (ticks - timed * rate.empty).max(0.0) * f64::from(TIMED_EVERY) * rate.ns_a_tick / 1000.0 / frames
}

/// What the lists counted since the last line.
#[derive(Default)]
pub(crate) struct Totals {
    calls: AtomicU64,
    buffer_only: AtomicU64,
    empty: AtomicU64,
    now: [AtomicU64; NowWhy::COUNT],
    sends: [AtomicU64; Why::COUNT],
    sent_alone: AtomicU64,
    joined: AtomicU64,
    commands: AtomicU64,
    exact: AtomicU64,
    folds: AtomicU64,
    kinds: [AtomicU64; Kind::COUNT],
    cut_kinds: [AtomicU64; CutKind::COUNT],
    lists: AtomicU64,
    sizes: [AtomicU64; SIZES.len()],
    unannounced: AtomicU64,
    /// Who reached a title list's host list unannounced, and how often.
    callers: Mutex<Vec<(&'static Location<'static>, u64)>>,
    /// Views that could not be resolved, and views of placed textures.
    unresolved: AtomicU64,
    placed: AtomicU64,
    /// Commands an entry point did not describe (blind).
    untold: AtomicU64,
    /// Work of the layer's own on title calls, by kind.
    own: [AtomicU64; Own::COUNT],
    /// The layer's waits at that work: all; those with a call owed when
    /// they were recorded; those with a title barrier call right behind.
    waits: [AtomicU64; 3],
    /// Host barrier calls made for the title's calls with regrouping on,
    /// and calls held at a list's reset (never recorded).
    real: AtomicU64,
    dropped: AtomicU64,
    /// The hooks' time: ticks of the timed ones, and how many were timed.
    ticks: AtomicU64,
    timed: AtomicU64,
    /// At each host call of owed calls alone that a command forced: the
    /// program whose earlier access it met, and the command's program
    /// (`glue::name` of each), with how often.
    before: Mutex<Vec<(u32, u64)>>,
    at: Mutex<Vec<(u32, u64)>>,
}

fn totals() -> &'static Totals {
    static TOTALS: OnceLock<Totals> = OnceLock::new();
    TOTALS.get_or_init(Totals::default)
}

fn add(to: &AtomicU64, n: u32) {
    if n != 0 {
        to.fetch_add(u64::from(n), Relaxed);
    }
}

/// The tracker of one title list and what the list counted since it last
/// gave its counts away. A list has one only with the switch set.
pub(crate) struct Slot {
    tracker: track::Tracker,
    /// The title's entry points on the stack that announced themselves.
    depth: u32,
    /// Between the list's reset and its close.
    open: bool,
    /// The list's barrier calls since its reset.
    list_calls: u32,
    kinds: [u32; Kind::COUNT],
    cut_kinds: [u32; CutKind::COUNT],
    unannounced: u32,
    /// A barrier call's entries as the host would get them, for the
    /// call being classed (kept for its memory).
    pub(crate) tuples: Vec<Tuple>,
    /// The call's texture entries.
    pub(crate) textures: Vec<TextureEntry>,
    /// The title memory the call's kept buffer entries name, while the
    /// list is traced ([`Slot::tracing`]; `(0, u64::MAX)`: not known).
    pub(crate) named: Vec<(u64, u64)>,
    /// What the title set on the list.
    pub(crate) shadow: glue::Shadow,
    /// A command's accesses (kept for its memory).
    accs: Vec<model::Acc>,
    /// A command announced itself and has not said what it touches yet.
    untold: Option<Kind>,
    met: glue::Met,
    untold_count: u32,
    /// The pipeline's part of a draw's accesses, for the pipeline setting
    /// and class it was worked out for.
    draw_part: Option<((usize, usize), glue::DrawPart)>,
    own: [u32; Own::COUNT],
    waits: [u32; 3],
    /// The last thing on the list was a wait of the layer's own.
    wait_last: bool,
    before: Vec<(u32, u32)>,
    at: Vec<(u32, u32)>,
    /// `LARP_DRAINDIET=1`: the calls the tracker owes are held here, in
    /// the title's order, as the title made them, and nothing of them is
    /// recorded until the tracker sends them.
    regroup: bool,
    held: Vec<crate::barriers::OwnedGroups>,
    /// Host barrier calls for the title's calls (with `regroup`), and
    /// calls held at a reset.
    real: u32,
    dropped: u32,
    budget: Option<&'static Budget>,
    pub(crate) clock: Clock,
    totals: &'static Totals,
}

/// `calls` as one call, or as they are where they cannot be one.
fn joined(calls: Vec<crate::barriers::OwnedGroups>) -> Vec<crate::barriers::OwnedGroups> {
    if calls.len() < 2 {
        return calls;
    }
    match crate::barriers::join_groups(&calls.iter().collect::<Vec<_>>()) {
        Some(one) => vec![one],
        None => calls,
    }
}

/// One more of `who` in `counts`.
fn bump<N: std::ops::AddAssign>(counts: &mut Vec<(u32, N)>, who: u32, n: N) {
    match counts.iter_mut().find(|c| c.0 == who) {
        Some(c) => c.1 += n,
        None => counts.push((who, n)),
    }
}

impl Slot {
    /// The slot of a new title list: none with the switch unset.
    pub(crate) fn for_list() -> Option<Box<Slot>> {
        on().then(|| {
            ORIGIN.get_or_init(|| (std::time::Instant::now(), ticks()));
            Box::new(Slot::counting_into(totals()))
        })
    }

    fn counting_into(totals: &'static Totals) -> Slot {
        Slot {
            tracker: track::Tracker::new(),
            depth: 0,
            // (A list is made open.)
            open: true,
            list_calls: 0,
            kinds: [0; Kind::COUNT],
            cut_kinds: [0; CutKind::COUNT],
            unannounced: 0,
            tuples: Vec::new(),
            textures: Vec::new(),
            named: Vec::new(),
            shadow: glue::Shadow::default(),
            accs: Vec::new(),
            untold: None,
            met: glue::Met::default(),
            untold_count: 0,
            draw_part: None,
            own: [0; Own::COUNT],
            waits: [0; 3],
            wait_last: false,
            before: Vec::new(),
            at: Vec::new(),
            regroup: mode() == Mode::On,
            held: Vec::new(),
            real: 0,
            dropped: 0,
            budget: budget(),
            // (Each list its own sequence.)
            clock: Clock::new(0x9e37_79b9 ^ (std::ptr::from_ref(totals) as usize as u32).wrapping_add(ticks() as u32)),
            totals,
        }
    }

    /// Whether the list is traced (`LARP_DRAINDIET_TRACE`).
    #[inline]
    pub(crate) fn tracing(&self) -> bool {
        self.tracker.tracing()
    }

    /// A traced list's events go to the trace; it is traced no more.
    fn traced(&mut self) {
        if let Some(events) = self.tracker.traced() {
            trace::give(&events);
        }
    }

    /// Whether the list's owed calls are held back (`LARP_DRAINDIET=1`).
    #[inline]
    pub(crate) fn regroups(&self) -> bool {
        self.regroup
    }

    /// The tracker owes the call just classed ([`Decision::Owe`]): it is
    /// held, as the title made it.
    pub(crate) fn hold(&mut self, call: crate::barriers::OwnedGroups) {
        self.held.push(call);
    }

    /// Whether calls are held.
    #[inline]
    pub(crate) fn holds(&self) -> bool {
        !self.held.is_empty()
    }

    /// Whether calls are held that the tracker owes no more: it sent
    /// them, alone, and they must be recorded before anything else is.
    #[inline]
    pub(crate) fn is_due(&self) -> bool {
        !self.held.is_empty() && self.tracker.owed() == 0
    }

    /// The calls held that the tracker sent alone ([`Slot::is_due`]), to
    /// record now: as one call, or, where they cannot be one
    /// (`crate::barriers::join_groups`), each by itself in the title's
    /// order. Empty: none is due.
    pub(crate) fn due(&mut self) -> Vec<crate::barriers::OwnedGroups> {
        if !self.is_due() {
            return Vec::new();
        }
        let calls = joined(std::mem::take(&mut self.held));
        self.real += calls.len() as u32;
        calls
    }

    /// The tracker sends the calls held with `call`, which goes where the
    /// title made it ([`Decision::SendNow`] with calls owed): all of them
    /// as one call, in the title's order. Where they cannot be one: the
    /// held calls, to record first, and `call` is recorded as it is
    /// (`Err`).
    pub(crate) fn join_with(
        &mut self,
        call: crate::barriers::OwnedGroups,
    ) -> Result<crate::barriers::OwnedGroups, Vec<crate::barriers::OwnedGroups>> {
        let held = std::mem::take(&mut self.held);
        let mut all: Vec<&crate::barriers::OwnedGroups> = held.iter().collect();
        all.push(&call);
        match crate::barriers::join_groups(&all) {
            Some(one) => Ok(one),
            None => {
                let calls = joined(held);
                self.real += calls.len() as u32;
                Err(calls)
            }
        }
    }

    /// A command of a program the fallback table keeps blind.
    fn kept(&mut self, who: u32) -> Option<Why> {
        let why = self.tracker.work_kept(who);
        self.sent(why, who)
    }

    /// How many calls the list owes.
    #[cfg(test)]
    pub(crate) fn owed(&self) -> usize {
        self.tracker.owed()
    }

    /// What the tracker counted and the host barrier calls made for the
    /// title's calls, since the counts were last given away.
    #[cfg(test)]
    pub(crate) fn counted(&self) -> (track::Counts, u32) {
        (self.tracker.counts, self.real)
    }

    /// The commands that did not say what they touch since the counts
    /// were last given away.
    #[cfg(test)]
    pub(crate) fn untold_count(&self) -> u32 {
        self.untold_count
    }

    /// An entry point of the title's announces itself: whether it is the
    /// outermost (one entry point may call another).
    pub(crate) fn enter(&mut self) -> bool {
        self.depth += 1;
        self.depth == 1
    }

    /// The entry point returns. A command that did not say what it
    /// touches ([`Slot::indirect`], [`Slot::copy`], [`Slot::clear`])
    /// counts as a blind command here, late, and is counted: its entry
    /// point lacks its second hook.
    pub(crate) fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0
            && let Some(kind) = self.untold.take()
        {
            self.untold_count += 1;
            self.work(kind);
        }
    }

    /// A host call of owed calls alone was forced (or not) by a command of
    /// program `who`: both sides of it are counted.
    fn sent(&mut self, why: Option<Why>, who: u32) -> Option<Why> {
        self.wait_last = false;
        if why.is_some() {
            bump(&mut self.before, self.tracker.met(), 1);
            bump(&mut self.at, who, 1);
        }
        why
    }

    /// A command of the title's that is blind: it reads and writes
    /// everything. Whether the owed calls are sent first.
    pub(crate) fn work(&mut self, kind: Kind) -> Option<Why> {
        self.kinds[kind as usize] += 1;
        // (The kinds are the first of the names: `glue::name`.)
        let why = self.tracker.work(&model::BLIND, kind as u32);
        self.sent(why, kind as u32)
    }

    /// A dispatch of the title's with what the title set on the list.
    /// Whether the owed calls are sent first.
    pub(crate) fn compute(&mut self) -> Option<Why> {
        self.compute_in(glue::class_now(self.shadow.pipeline), &glue::Title)
    }

    /// [`Slot::compute`] of a pipeline of `class` (none: no host pipeline
    /// yet) in `world`.
    pub(crate) fn compute_in(&mut self, class: Option<&glue::ProgramClass>, world: &impl glue::World) -> Option<Why> {
        self.kinds[Kind::Compute as usize] += 1;
        if let Some(c) = class.filter(|c| c.kept) {
            return self.kept(c.who);
        }
        let mut accs = std::mem::take(&mut self.accs);
        let met = glue::compute_accs(&self.shadow, class, world, &mut accs);
        self.met.unresolved += met.unresolved;
        self.met.placed += met.placed;
        let who = class.map_or(Kind::Compute as u32, |c| c.who);
        let why = self.tracker.work(&accs, who);
        self.accs = accs;
        self.sent(why, who)
    }

    /// A draw or a mesh draw of the title's with what the title set on
    /// the list. Whether the owed calls are sent first.
    pub(crate) fn draw(&mut self, kind: Kind) -> Option<Why> {
        self.draw_in(kind, glue::class_now(self.shadow.pipeline), &glue::Title)
    }

    /// The pipeline's part of a draw's accesses, worked out once per
    /// pipeline setting, and what names the draw's access set to the
    /// tracker: the pipeline setting, its class and the target set. A
    /// draw with views resolved at each draw has no such name.
    fn draw_part(&mut self, class: Option<&glue::ProgramClass>) -> (glue::DrawPart, Option<track::Tag>) {
        let (pipeline, targets) = self.shadow.serials();
        let key = (pipeline, class.map_or(0, |c| std::ptr::from_ref(c) as usize));
        let part = match self.draw_part {
            Some((of, part)) if of == key => part,
            _ => {
                let part = glue::draw_part(class);
                self.draw_part = Some((key, part));
                part
            }
        };
        (part, (!part.per_draw).then_some([key.0, key.1, targets]))
    }

    /// [`Slot::draw`] of a pipeline of `class` (none: no host pipeline
    /// yet) in `world`. A draw that makes the accesses of the command
    /// before it (the same pipeline setting and target set, nothing
    /// between) costs a compare: it can force no send
    /// (`track::Tracker::repeat`).
    pub(crate) fn draw_in(&mut self, kind: Kind, class: Option<&glue::ProgramClass>, world: &impl glue::World) -> Option<Why> {
        self.kinds[kind as usize] += 1;
        if let Some(c) = class.filter(|c| c.kept) {
            return self.kept(c.who);
        }
        let (part, tag) = self.draw_part(class);
        if let Some(tag) = tag
            && self.tracker.repeat(tag)
        {
            return None;
        }
        let mut accs = std::mem::take(&mut self.accs);
        let met = glue::draw_accs(&self.shadow, &part, class, world, &mut accs);
        self.met.unresolved += met.unresolved;
        self.met.placed += met.placed;
        let who = class.map_or(kind as u32, |c| c.who);
        let why = self.tracker.work_tagged(&accs, who, usize::MAX, tag);
        self.accs = accs;
        self.sent(why, who)
    }

    /// A command announces itself whose entry point says what it touches
    /// with a second hook ([`Slot::indirect`], [`Slot::copy`],
    /// [`Slot::clear`]).
    pub(crate) fn expect(&mut self, kind: Kind) {
        self.untold = Some(kind);
    }

    /// The indirect execution that announced itself executes a dispatch
    /// (`draws` false) or draws with `record`, or anything else (none:
    /// blind). Whether the owed calls are sent first.
    pub(crate) fn indirect(&mut self, record: Option<(glue::Record, bool)>) -> Option<Why> {
        let class = glue::class_now(self.shadow.pipeline);
        match record {
            Some((record, true)) => self.indirect_draw_in(record, class, &glue::Title),
            Some((record, false)) => self.indirect_in(Some(record), class, &glue::Title),
            None => self.indirect_in(None, class, &glue::Title),
        }
    }

    /// An indirect execution of draws of a pipeline of `class` in `world`:
    /// a draw's accesses, and exact reads of its record and its counter.
    pub(crate) fn indirect_draw_in(
        &mut self,
        record: glue::Record,
        class: Option<&glue::ProgramClass>,
        world: &impl glue::World,
    ) -> Option<Why> {
        self.untold = None;
        self.kinds[Kind::Indirect as usize] += 1;
        if let Some(c) = class.filter(|c| c.kept) {
            return self.kept(c.who);
        }
        let (part, _) = self.draw_part(class);
        let mut accs = std::mem::take(&mut self.accs);
        let met = glue::draw_accs(&self.shadow, &part, class, world, &mut accs);
        self.met.unresolved += met.unresolved;
        self.met.placed += met.placed;
        let from = glue::record_accs(record, &mut accs);
        let who = class.map_or(Kind::Indirect as u32, |c| c.who);
        let why = self.tracker.work_marked(&accs, who, from);
        self.accs = accs;
        self.sent(why, who)
    }

    /// The copy (`kind`: a copy, or `Other` for a resolve) that announced
    /// itself copies `src` to `dst`. `card`: the layer makes it on the
    /// card, with that many waits of its own around it; its refreshes and
    /// waits are own work behind the copy's accesses. Whether the owed
    /// calls are sent first (by either).
    pub(crate) fn copy(&mut self, kind: Kind, dst: glue::Side, src: glue::Side, card: Option<u32>) -> Option<Why> {
        self.untold = None;
        self.kinds[kind as usize] += 1;
        let owed = self.tracker.owed() > 0;
        let mut accs = std::mem::take(&mut self.accs);
        glue::copy_accs(dst, src, &mut accs);
        let why = self.tracker.work(&accs, kind as u32);
        self.accs = accs;
        let why = self.sent(why, kind as u32);
        match card {
            Some(waits) => {
                let own = self.own(Own::CardCopy, waits, owed, kind as u32);
                why.or(own)
            }
            None => why,
        }
    }

    /// The clear that announced itself clears title texture `resource`
    /// (none: no view is recorded at its handle, and nothing is cleared).
    pub(crate) fn clear(&mut self, resource: Option<usize>) -> Option<Why> {
        self.untold = None;
        let resource = resource?;
        self.kinds[Kind::Clear as usize] += 1;
        let mut accs = std::mem::take(&mut self.accs);
        glue::clear_accs(&self.shadow, resource, &mut accs);
        let why = self.tracker.work(&accs, Kind::Clear as u32);
        self.accs = accs;
        self.sent(why, Kind::Clear as u32)
    }

    /// Work of the layer's own of kind `what` on a title call, with
    /// `waits` waits of the layer's own in it: everything, read and
    /// written. The waits are counted, and those of a title call that
    /// began with a call owed (`owed`: they could carry it, also where the
    /// title's own command sent it just before them: the what-if S3).
    /// Whether the owed calls are sent first.
    fn own(&mut self, what: Own, waits: u32, owed: bool, who: u32) -> Option<Why> {
        self.own[what as usize] += 1;
        self.waits[0] += waits;
        if owed {
            self.waits[1] += waits;
        }
        let own = self.tracker.own_work();
        let why = self.sent(own, who);
        self.wait_last = waits > 0;
        why
    }

    /// [`Slot::indirect`] of a pipeline of `class` in `world`. An indirect
    /// dispatch has its pipeline's accesses and reads its record and its
    /// counter; where the layer clamps the program, the clamp's work on
    /// the list follows, which the tracker does not model.
    pub(crate) fn indirect_in(
        &mut self,
        record: Option<glue::Record>,
        class: Option<&glue::ProgramClass>,
        world: &impl glue::World,
    ) -> Option<Why> {
        self.untold = None;
        let Some(record) = record else {
            return self.work(Kind::Indirect);
        };
        self.kinds[Kind::Indirect as usize] += 1;
        if let Some(c) = class.filter(|c| c.kept) {
            // (Blind: the clamp's work behind it is in it.)
            return self.kept(c.who);
        }
        let mut accs = std::mem::take(&mut self.accs);
        let (met, from) = glue::indirect_accs(&self.shadow, class, record, world, &mut accs);
        self.met.unresolved += met.unresolved;
        self.met.placed += met.placed;
        let who = class.map_or(Kind::Indirect as u32, |c| c.who);
        let owed = self.tracker.owed() > 0;
        let why = self.tracker.work_marked(&accs, who, from);
        self.accs = accs;
        let why = self.sent(why, who);
        if class.is_some_and(|c| c.clamped) {
            // (One wait of the layer's own behind the clamp.)
            let own = self.own(Own::Clamp, 1, owed, who);
            return why.or(own);
        }
        why
    }

    /// A barrier call of the title's of `class`, whose entries the host
    /// would get as `tuples`.
    pub(crate) fn barrier(&mut self, class: CallClass, tuples: &[Tuple]) -> Decision {
        self.list_calls += 1;
        // (A title call right behind a wait of the layer's own: the two
        // could be one host call. Counted for the what-if S3.)
        if std::mem::take(&mut self.wait_last) && class != CallClass::Empty {
            self.waits[2] += 1;
        }
        // (`LARP_DRAINDIET_MOST`: asked of the calls that could be owed.)
        let may_owe = class != CallClass::BufferOnly || self.budget.is_none_or(|b| b.take(crate::queue::presented()));
        let decision = self.tracker.barrier_within(class, tuples, may_owe);
        // (The call itself is a host call; the calls held go in it or
        // are counted where they are given out.)
        self.real += u32::from(matches!(decision, Decision::SendNow { .. }));
        decision
    }

    /// [`Slot::barrier`] of a call that goes where the title made it and
    /// that the layer records by other means than a call of barrier
    /// groups (the pipeline sync, a legacy transition): it cannot carry
    /// the owed calls, so they are sent first, as one host call of their
    /// own.
    pub(crate) fn barrier_apart(&mut self, class: CallClass, tuples: &[Tuple]) -> Decision {
        self.tracker.apart();
        self.barrier(class, tuples)
    }

    /// [`Slot::groups_with`] of a call at which no texture is given zeros.
    #[cfg(test)]
    pub(crate) fn groups(&mut self, class: CallClass, hosted: impl Fn(usize) -> bool) -> Decision {
        self.groups_with(class, hosted, |_| false)
    }

    /// [`Slot::barrier`] of the call classed into [`Slot::tuples`] and
    /// [`Slot::textures`].
    ///
    /// - What the call's texture entries say is kept for the commands
    ///   after it.
    /// - A texture whose host layout the call changes has its earlier
    ///   accesses finished: only where an access to it is pending and
    ///   `hosted` says the host records the entry (it drops those of
    ///   textures of the layer's own). Where the layouts differ and that
    ///   cannot be said, the pending accesses are taken as made in a plain
    ///   layout, which every reader meets (`track::Tracker::restated`).
    /// - Work of the layer's own at the call is own work: a depth
    ///   texture's twin copied ahead of the call (the entry leaves
    ///   unordered access) before the call is given to the tracker, one
    ///   copied behind it (the entry enters) and zeros given to a texture
    ///   (`zeros` says so of an entry out of the undefined layout) after.
    ///   Such a call is counted as `twin` or `zeros`, not `layout`.
    pub(crate) fn groups_with(
        &mut self,
        class: CallClass,
        hosted: impl Fn(usize) -> bool,
        zeros: impl Fn(&TextureEntry) -> bool,
    ) -> Decision {
        let ahead = self.textures.iter().any(|e| e.twin == Some(false));
        let behind = self.textures.iter().any(|e| e.twin == Some(true));
        let zeros = self.textures.iter().any(|e| e.taken.is_some() && zeros(e));
        let class = match class {
            CallClass::Now(NowWhy::Layout) if ahead || behind => CallClass::Now(NowWhy::Twin),
            CallClass::Now(NowWhy::Layout) if zeros => CallClass::Now(NowWhy::Zeros),
            class => class,
        };
        if ahead {
            self.own(Own::Twin, 0, false, track::NOBODY);
        }
        if self.tracker.tracing() {
            // (For the replay's what-ifs.)
            self.tracker.note_extra(trace::Event::Extra {
                named: std::mem::take(&mut self.named),
                textures: self.textures.iter().map(|e| e.resource).collect(),
                wide: self.textures.iter().all(|e| !e.moved && e.twin.is_none() && e.taken.is_none()),
            });
        }
        let tuples = std::mem::take(&mut self.tuples);
        let decision = self.barrier(class, &tuples);
        self.tuples = tuples;
        for e in &self.textures {
            self.shadow.stated(e.resource, e.unordered);
            if e.moved && matches!(decision, Decision::SendNow { .. }) && self.tracker.pends_texture(e.resource) {
                if e.changed && hosted(e.resource) {
                    self.tracker.layout_changed(e.resource);
                } else {
                    self.tracker.restated(e.resource);
                }
            }
        }
        if behind {
            self.own(Own::Twin, 0, false, track::NOBODY);
        }
        if zeros {
            self.own(Own::Zeros, 0, false, track::NOBODY);
        }
        decision
    }

    /// A call that records something that is no command.
    pub(crate) fn cut(&mut self, kind: CutKind) -> bool {
        self.wait_last = false;
        self.cut_kinds[kind as usize] += 1;
        let sent = self.tracker.cut(Why::Cut);
        self.give();
        sent
    }

    /// The list is reset.
    pub(crate) fn reset(&mut self) {
        self.wait_last = false;
        self.draw_part = None;
        // (A list reset with calls held was not closed: what it recorded
        // is thrown away with them.)
        self.dropped += self.held.len() as u32;
        self.held.clear();
        self.give();
        self.traced();
        if trace::wanted() {
            self.tracker.trace();
        }
        self.tracker.start();
        self.open = true;
        self.list_calls = 0;
        self.shadow.reset(0);
    }

    /// The list is closed.
    pub(crate) fn close(&mut self) -> bool {
        self.wait_last = false;
        let sent = self.tracker.cut(Why::ListEnd);
        if self.open {
            self.totals.lists.fetch_add(1, Relaxed);
            if self.list_calls > 0 {
                self.totals.sizes[size(self.list_calls)].fetch_add(1, Relaxed);
            }
        }
        self.open = false;
        self.list_calls = 0;
        self.give();
        self.traced();
        sent
    }

    /// The list's host list is reached by `at`. From an entry point that
    /// announced itself, or with the list closed (its submission), that is
    /// nothing. Otherwise it is work of the layer's own on the title's
    /// list that no entry point stands for: a cut, so that it gets the
    /// base's order by itself, and the caller is counted. Whether it cut.
    pub(crate) fn reached(&mut self, at: &'static Location<'static>) -> bool {
        if self.depth > 0 || !self.open {
            return false;
        }
        self.unannounced += 1;
        self.wait_last = false;
        self.tracker.cut(Why::OwnWork);
        let mut callers = self.totals.callers.lock().unwrap_or_else(|e| e.into_inner());
        match callers.iter_mut().find(|c| c.0 == at) {
            Some(c) => c.1 += 1,
            None => callers.push((at, 1)),
        }
        drop(callers);
        self.give();
        true
    }

    /// The list's counts go to the totals.
    fn give(&mut self) {
        let c = std::mem::take(&mut self.tracker.counts);
        let t = self.totals;
        add(&t.calls, c.calls);
        add(&t.buffer_only, c.buffer_only);
        add(&t.empty, c.empty);
        (0..NowWhy::COUNT).for_each(|i| add(&t.now[i], c.now[i]));
        (0..Why::COUNT).for_each(|i| add(&t.sends[i], c.sends[i]));
        add(&t.sent_alone, c.sent_alone);
        add(&t.joined, c.joined);
        add(&t.commands, c.commands);
        add(&t.exact, c.exact);
        add(&t.folds, c.folds);
        (0..Kind::COUNT).for_each(|i| add(&t.kinds[i], std::mem::take(&mut self.kinds[i])));
        (0..CutKind::COUNT).for_each(|i| add(&t.cut_kinds[i], std::mem::take(&mut self.cut_kinds[i])));
        add(&t.unannounced, std::mem::take(&mut self.unannounced));
        add(&t.unresolved, std::mem::take(&mut self.met.unresolved));
        add(&t.placed, std::mem::take(&mut self.met.placed));
        add(&t.untold, std::mem::take(&mut self.untold_count));
        add(&t.real, std::mem::take(&mut self.real));
        add(&t.dropped, std::mem::take(&mut self.dropped));
        (0..Own::COUNT).for_each(|i| add(&t.own[i], std::mem::take(&mut self.own[i])));
        (0..3).for_each(|i| add(&t.waits[i], std::mem::take(&mut self.waits[i])));
        t.ticks.fetch_add(std::mem::take(&mut self.clock.ticks), Relaxed);
        add(&t.timed, std::mem::take(&mut self.clock.timed));
        for (mine, all) in [(&mut self.before, &t.before), (&mut self.at, &t.at)] {
            if !mine.is_empty() {
                let mut all = all.lock().unwrap_or_else(|e| e.into_inner());
                for (who, n) in mine.drain(..) {
                    bump(&mut all, who, u64::from(n));
                }
            }
        }
    }
}

/// The eight programs of `counts` (emptied) met most often, each with its
/// count a frame.
fn top(counts: &Mutex<Vec<(u32, u64)>>, frames: f64, name: &impl Fn(u32) -> String) -> String {
    let mut counts = std::mem::take(&mut *counts.lock().unwrap_or_else(|e| e.into_inner()));
    counts.sort_by_key(|c| (std::cmp::Reverse(c.1), c.0));
    let more = counts.len().saturating_sub(8);
    let named: Vec<String> = counts.iter().take(8).map(|&(who, n)| format!("{} {:.1}", name(who), n as f64 / frames)).collect();
    format!("{}{}", named.join(", "), if more > 0 { format!(", and {more} more") } else { String::new() })
}

/// `name value` of each, with commas; values are per frame.
fn named(names: &[&str], values: &[f64]) -> String {
    names.iter().zip(values).map(|(n, v)| format!("{n} {v:.1}")).collect::<Vec<_>>().join(", ")
}

/// The lines of `totals` (emptied) over `frames` frames: the count, the
/// programs on each side of a send, the coverage, the cuts and the
/// layer's own work. `rate`
/// turns the hooks' ticks into time; `name` names a program's number.
fn lines(totals: &Totals, frames: f64, mode: Mode, rate: Rate, name: impl Fn(u32) -> String) -> [String; 5] {
    let take = |a: &AtomicU64| a.swap(0, Relaxed) as f64 / frames;
    let take_all = |a: &[AtomicU64]| a.iter().map(take).collect::<Vec<f64>>();
    let (calls, buffer_only, empty) = (take(&totals.calls), take(&totals.buffer_only), take(&totals.empty));
    let (now, sends) = (take_all(&totals.now), take_all(&totals.sends));
    let (sent_alone, joined) = (take(&totals.sent_alone), take(&totals.joined));
    let (at_once, alone) = (now.iter().sum::<f64>(), sends.iter().sum::<f64>());
    let (base, host) = (calls - empty, at_once + alone);
    let (real, dropped) = (take(&totals.real), take(&totals.dropped));
    let mut count = format!(
        "drain diet ({}): title barrier calls {calls:.1}; buffer-only {buffer_only:.1}, empty {empty:.1}; sent at once \
         {at_once:.1} by reason [{}]; owed {buffer_only:.1}: {sent_alone:.1} of them in {alone:.1} host calls of their \
         own by reason [{}], {joined:.1} joined into a later call; host calls would be {host:.1} against {base:.1}: \
         {:.1} fewer; tracker {:.1} us a frame (one hook in {TIMED_EVERY} timed)",
        if mode == Mode::On { "on" } else { "count" },
        named(&NowWhy::NAMES, &now),
        named(&Why::NAMES, &sends),
        base - host,
        tracker_us(totals.ticks.swap(0, Relaxed) as f64, totals.timed.swap(0, Relaxed) as f64, rate, frames),
    );
    if mode == Mode::On {
        use std::fmt::Write as _;
        let _ = write!(count, "; host barrier calls for the title: {real:.1}");
        if dropped > 0.0 {
            let _ = write!(count, "; calls held at a reset and never recorded {dropped:.1}");
        }
    }
    let programs = format!(
        "drain diet programs: before a send [{}]; at a send [{}]",
        top(&totals.before, frames, &name),
        top(&totals.at, frames, &name),
    );
    let (commands, exact) = (take(&totals.commands), take(&totals.exact));
    let kinds = take_all(&totals.kinds);
    let coverage = format!(
        "drain diet coverage: commands {commands:.1} ({}); exact {exact:.1}; blind {:.1}; title lists {:.1}, calls a \
         list by size [{}]; folds of the oldest accesses {:.1}; views not resolved {:.1}, of placed textures {:.1}; \
         commands not described {:.1}",
        named(&Kind::NAMES, &kinds),
        commands - exact,
        take(&totals.lists),
        named(&SIZES, &take_all(&totals.sizes)),
        take(&totals.folds),
        take(&totals.unresolved),
        take(&totals.placed),
        take(&totals.untold),
    );
    let mut callers = std::mem::take(&mut *totals.callers.lock().unwrap_or_else(|e| e.into_inner()));
    callers.sort_by_key(|c| std::cmp::Reverse(c.1));
    let more = callers.len().saturating_sub(8);
    let callers = callers
        .iter()
        .take(8)
        .map(|(at, n)| format!("{}:{} {:.1}", file(at.file()), at.line(), *n as f64 / frames))
        .collect::<Vec<_>>()
        .join(", ");
    let cuts = format!(
        "drain diet cuts: host list reached unannounced {:.1} a frame, by caller [{callers}{}]; calls that cut by kind \
         [{}]",
        take(&totals.unannounced),
        if more > 0 { format!(", and {more} more") } else { String::new() },
        named(&CutKind::NAMES, &take_all(&totals.cut_kinds)),
    );
    let waits = take_all(&totals.waits);
    let own = format!(
        "drain diet own work: {}; waits of the layer's own in them {:.1}: {:.1} with a call owed, {:.1} with a title \
         barrier call right behind",
        named(&Own::NAMES, &take_all(&totals.own)),
        waits[0],
        waits[1],
        waits[2],
    );
    [count, programs, coverage, cuts, own]
}

/// A source file's name without its folders.
fn file(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The drain diet's lines, with the frame line (nothing with the switch
/// unset).
pub(crate) fn line(frames: f64) {
    let mode = mode();
    if mode == Mode::Off {
        return;
    }
    for line in lines(totals(), frames, mode, rate(), glue::name) {
        tracing::info!("{line}");
    }
    tracing::info!("{}", glue::classes_line());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot() -> Slot {
        Slot::counting_into(Box::leak(Box::default()))
    }

    const T: Tuple = Tuple { sync: [0x80, 0x80], access: [0x10, 0x80] };

    /// A tick is a nanosecond and a timed hook that does nothing reads 10.
    const RATE: Rate = Rate { ns_a_tick: 1.0, empty: 10.0 };

    fn numbered(who: u32) -> String {
        format!("p{who}")
    }

    #[test]
    fn the_switch_is_off_unless_it_says_count_or_one() {
        assert_eq!(Mode::of(None), Mode::Off);
        for off in ["", "0", "true", "on", " 1", "1 ", "COUNT", "Count", "2", "count "] {
            assert_eq!(Mode::of(Some(off)), Mode::Off, "{off:?}");
        }
        assert_eq!(Mode::of(Some("count")), Mode::Count);
        assert_eq!(Mode::of(Some("1")), Mode::On);
    }

    #[test]
    fn a_list_has_a_tracker_only_with_the_switch_set() {
        {
            let _off = force(Mode::Off);
            assert!(!on());
            assert!(Slot::for_list().is_none());
        }
        for mode in [Mode::Count, Mode::On] {
            let _on = force(mode);
            assert!(on());
            assert!(Slot::for_list().is_some());
        }
    }

    #[test]
    fn an_announced_reach_is_nothing_and_an_unannounced_one_cuts() {
        let mut s = slot();
        let here = Location::caller();
        s.barrier(CallClass::BufferOnly, &[T]);
        // From inside an entry point (and one it calls).
        assert!(s.enter());
        assert!(!s.enter());
        assert!(!s.reached(here));
        s.leave();
        assert!(!s.reached(here));
        s.leave();
        assert_eq!(s.tracker.owed(), 1);
        // From anywhere else: the owed call is sent, the caller counted.
        assert!(s.reached(here));
        assert_eq!(s.tracker.owed(), 0);
        assert!(s.reached(here));
        assert_eq!(s.totals.unannounced.load(Relaxed), 2);
        assert_eq!(s.totals.sends[Why::OwnWork as usize].load(Relaxed), 1);
        assert_eq!(*s.totals.callers.lock().unwrap(), [(here, 2)]);
        // History again behind it.
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.work(Kind::Draw), Some(Why::History));
        // A closed list is reached by its submission: nothing.
        s.close();
        assert!(!s.reached(here));
        s.reset();
        assert!(s.reached(here));
    }

    #[test]
    fn a_list_gives_its_counts_at_its_cuts_and_its_close() {
        let mut s = slot();
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.barrier(CallClass::BufferOnly, &[T]);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.work(Kind::Compute), None, "nothing before the calls but the full barrier");
        s.barrier(CallClass::Empty, &[]);
        s.barrier(CallClass::Now(NowWhy::Layout), &[]);
        assert_eq!(s.work(Kind::Mesh), None);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.work(Kind::Draw), Some(Why::BlindWriter));
        assert_eq!(s.totals.calls.load(Relaxed), 0, "nothing given yet");
        assert!(!s.cut(CutKind::Wait));
        assert_eq!(s.totals.calls.load(Relaxed), 6);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert!(s.close());
        s.reset();
        s.close();
        let t = s.totals;
        assert_eq!(t.calls.load(Relaxed), 7);
        assert_eq!(t.buffer_only.load(Relaxed), 4);
        assert_eq!(t.empty.load(Relaxed), 1);
        assert_eq!(t.joined.load(Relaxed), 2);
        assert_eq!(t.sent_alone.load(Relaxed), 2);
        assert_eq!(t.sends[Why::BlindWriter as usize].load(Relaxed), 1);
        assert_eq!(t.sends[Why::ListEnd as usize].load(Relaxed), 1);
        assert_eq!(t.commands.load(Relaxed), 3);
        assert_eq!(t.exact.load(Relaxed), 0);
        assert_eq!(t.lists.load(Relaxed), 2);
        assert_eq!(t.sizes.each_ref().map(|s| s.load(Relaxed)), [0, 0, 1, 0, 0], "one list of 7 calls, one of none");
        assert_eq!(t.cut_kinds[CutKind::Wait as usize].load(Relaxed), 1);
        // (The hooks' time is its own test's.)
        t.ticks.store(0, Relaxed);
        t.timed.store(0, Relaxed);
        let [count, programs, coverage, cuts, own] = lines(t, 2.0, Mode::Count, RATE, numbered);
        assert_eq!(
            count,
            "drain diet (count): title barrier calls 3.5; buffer-only 2.0, empty 0.5; sent at once 1.0 by reason \
             [layout 0.5, same-layout texture 0.0, twin 0.0, zeros 0.0, unknown 0.0, sync 0.5, legacy 0.0]; owed 2.0: \
             1.0 of them in 1.0 host calls of their own by reason [history 0.0, write 0.0, read-then-write 0.0, blind \
             reader 0.0, blind writer 0.5, own work 0.0, indirect 0.0, cut 0.0, list end 0.5, cap 0.0, keep 0.0, \
             budget 0.0], 1.0 joined into a later call; host calls would be 2.0 against 3.0: 1.0 fewer; tracker 0.0 us \
             a frame (one hook in 8 timed)"
        );
        // The one send a command forced: a draw met a mesh draw's access.
        assert_eq!(programs, "drain diet programs: before a send [p1 0.5]; at a send [p0 0.5]");
        assert_eq!(
            coverage,
            "drain diet coverage: commands 1.5 (draws 0.5, mesh 0.5, compute 0.5, indirect 0.0, copies 0.0, clears \
             0.0, other 0.0); exact 0.0; blind 1.5; title lists 1.0, calls a list by size [1 0.0, 2-3 0.0, 4-7 0.5, \
             8-15 0.0, 16+ 0.0]; folds of the oldest accesses 0.0; views not resolved 0.0, of placed textures 0.0; \
             commands not described 0.0"
        );
        assert_eq!(
            own,
            "drain diet own work: barrier calls with a twin copy 0.0, with zeros given 0.0, copies on the card 0.0, \
             clamps 0.0; waits of the layer's own in them 0.0: 0.0 with a call owed, 0.0 with a title barrier call \
             right behind"
        );
        assert_eq!(
            cuts,
            "drain diet cuts: host list reached unannounced 0.0 a frame, by caller []; calls that cut by kind [value \
             writes 0.0, waits 0.5, queries 0.0]"
        );
        // The line took the counts.
        assert_eq!(t.calls.load(Relaxed), 0);
        let on = &lines(t, 1.0, Mode::On, RATE, numbered)[0];
        assert!(on.starts_with("drain diet (on): title barrier calls 0.0;"), "{on}");
        assert!(on.ends_with("; host barrier calls for the title: 0.0"), "{on}");
    }

    #[test]
    fn the_cuts_line_names_the_callers_without_their_folders() {
        let mut s = slot();
        let here = Location::caller();
        s.reached(here);
        s.reached(here);
        let [_, _, _, cuts, _] = lines(s.totals, 1.0, Mode::Count, RATE, numbered);
        assert!(cuts.contains(&format!("by caller [mod.rs:{} 2.0]", here.line())), "{cuts}");
        assert!(!cuts.contains("src"), "{cuts}");
        assert_eq!(file("crates\\larp-gpu\\src\\list.rs"), "list.rs");
        assert_eq!(file("crates/larp-gpu/src/list.rs"), "list.rs");
    }

    #[test]
    fn lists_are_sized_by_their_barrier_calls() {
        assert_eq!([1, 2, 3, 4, 7, 8, 15, 16, 900].map(size), [0, 1, 1, 2, 2, 3, 3, 4, 4]);
    }

    use glue::{ProgramClass, Reads, Record, RootUse, Seen, ViewUse, World, Writes};
    use model::{Acc, Res};

    /// Views by handle; no title buffer.
    struct Views(Vec<(u64, Seen)>);

    impl World for Views {
        fn view(&self, handle: u64) -> (Seen, Option<(u64, u64)>) {
            (self.0.iter().find(|v| v.0 == handle).map_or(Seen::Unknown, |v| v.1), None)
        }
        fn extent(&self, _: u64) -> Option<(u64, u64)> {
            None
        }
    }

    /// A program that reads entry 0 of the table at root parameter 0 and
    /// writes entry 1 (a buffer or a texture).
    fn exact(who: u32) -> ProgramClass {
        let view = |entry: u32, unordered| ViewUse { slot: 0, dword: entry * 8, unordered, stores: true, stores_images: true };
        ProgramClass {
            reads: Reads::Exact,
            writes: Writes::Exact,
            views: vec![view(0, false), view(1, true)],
            roots: Vec::new(),
            clamped: false,
            who,
            kept: false,
        }
    }

    /// Tables: A reads 0x1000 and writes 0x2000; B reads 0x3000 and writes
    /// 0x4000; C reads 0x2000 (what A wrote) and writes 0x5000; D reads
    /// 0x1000 and writes texture 0x7000.
    const A: u64 = 0xA000;
    const B: u64 = 0xB000;
    const C: u64 = 0xC000;
    const D: u64 = 0xD000;

    fn views() -> Views {
        let range = |at: u64| Seen::Range(at, at + 0x100);
        Views(vec![
            (A, range(0x1000)),
            (A + 32, range(0x2000)),
            (B, range(0x3000)),
            (B + 32, range(0x4000)),
            (C, range(0x2000)),
            (C + 32, range(0x5000)),
            (D, range(0x1000)),
            (D + 32, Seen::Texture(0x7000)),
        ])
    }

    #[test]
    fn a_dispatch_that_meets_nothing_before_an_owed_call_passes_it() {
        let (mut s, world) = (slot(), views());
        let (pa, pb, pc) = (exact(11), exact(12), exact(13));
        // Past the history: every value was sent once.
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.shadow.set_table(0, A);
        assert_eq!(s.compute_in(Some(&pa), &world), None);
        s.barrier(CallClass::BufferOnly, &[T]);
        // B touches nothing A did: the call stays owed.
        s.shadow.set_table(0, B);
        assert_eq!(s.compute_in(Some(&pb), &world), None);
        assert_eq!(s.owed(), 1);
        // C reads what A wrote before the call: the call is sent first.
        s.shadow.set_table(0, C);
        assert_eq!(s.compute_in(Some(&pc), &world), Some(Why::Write));
        assert_eq!(s.owed(), 0);
        // The same stream with every command blind sends at B already.
        let mut blind = slot();
        blind.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        blind.shadow.set_table(0, A);
        blind.compute_in(None, &world);
        blind.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(blind.compute_in(None, &world), Some(Why::BlindWriter));
        // Counted: three computes, all exact; one send, with A's program
        // before it and C's at it.
        s.close();
        let t = s.totals;
        assert_eq!((t.commands.load(Relaxed), t.exact.load(Relaxed)), (3, 3));
        assert_eq!(t.kinds[Kind::Compute as usize].load(Relaxed), 3);
        assert_eq!(*t.before.lock().unwrap(), [(11, 1)]);
        assert_eq!(*t.at.lock().unwrap(), [(13, 1)]);
        let [_, programs, ..] = lines(t, 1.0, Mode::Count, RATE, numbered);
        assert_eq!(programs, "drain diet programs: before a send [p11 1.0]; at a send [p13 1.0]");
    }

    #[test]
    fn a_dispatch_of_a_pipeline_not_made_is_blind_and_named_by_its_kind() {
        let (mut s, world) = (slot(), views());
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.compute_in(None, &world), Some(Why::BlindWriter));
        s.close();
        assert_eq!(*s.totals.at.lock().unwrap(), [(Kind::Compute as u32, 1)]);
        assert_eq!((s.totals.commands.load(Relaxed), s.totals.exact.load(Relaxed)), (2, 1));
    }

    #[test]
    fn an_indirect_dispatch_reads_its_record_and_its_counter() {
        let world = views();
        let record = |counter| Some(Record { address: 0x2040, bytes: 12, counter });
        // The record lies in what A wrote before the owed call.
        let mut s = slot();
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_table(0, B);
        s.expect(Kind::Indirect);
        assert_eq!(s.indirect_in(record(None), Some(&exact(12)), &world), Some(Why::Indirect));
        // The counter does: its four bytes are A's too.
        let mut s = slot();
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_table(0, B);
        let elsewhere = Some(Record { address: 0x9000, bytes: 12, counter: Some(0x20fc) });
        assert_eq!(s.indirect_in(elsewhere, Some(&exact(12)), &world), Some(Why::Indirect));
        // Record and counter in memory nothing wrote: the call stays owed.
        let mut s = slot();
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_table(0, B);
        let apart = Some(Record { address: 0x9000, bytes: 12, counter: Some(0x9800) });
        assert_eq!(s.indirect_in(apart, Some(&exact(12)), &world), None);
        assert_eq!(s.owed(), 1);
        // A later writer of the record meets the read.
        s.barrier(CallClass::BufferOnly, &[T]);
        let writer = ProgramClass { views: vec![ViewUse { slot: 0, dword: 0, unordered: true, stores: true, stores_images: false }], ..exact(14) };
        let world = Views(vec![(0xE000, Seen::Range(0x9000, 0x9100))]);
        s.shadow.set_table(0, 0xE000);
        assert_eq!(s.compute_in(Some(&writer), &world), Some(Why::ReadThenWrite));
        s.close();
        assert_eq!(s.totals.kinds[Kind::Indirect as usize].load(Relaxed), 1);
        assert_eq!(s.totals.exact.load(Relaxed), 3);
        // An execution that is no dispatch (or not described): blind.
        let mut s = slot();
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.work(Kind::Draw);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.indirect_in(None, Some(&exact(12)), &world), Some(Why::BlindWriter));
    }

    #[test]
    fn a_clamped_indirect_dispatch_is_followed_by_the_layers_own_work() {
        let world = views();
        let clamped = ProgramClass { clamped: true, ..exact(12) };
        let apart = Some(Record { address: 0x9000, bytes: 12, counter: None });
        for (class, own, after) in [(exact(12), 0, None), (clamped, 1, Some(Why::BlindReader))] {
            let mut s = slot();
            s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
            s.shadow.set_table(0, B);
            assert_eq!(s.indirect_in(apart, Some(&class), &world), None);
            assert_eq!(s.tracker.counts.own_work, own);
            // The clamp's work reads and writes everything: a command that
            // meets nothing of the dispatch itself still meets it.
            s.barrier(CallClass::BufferOnly, &[T]);
            s.shadow.set_table(0, A);
            assert_eq!(s.compute_in(Some(&exact(11)), &world), after, "clamped {}", class.clamped);
        }
        // With a call owed that the dispatch passes, the clamp's work
        // sends it.
        let mut s = slot();
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_table(0, B);
        let clamped = ProgramClass { clamped: true, ..exact(12) };
        assert_eq!(s.indirect_in(apart, Some(&clamped), &world), Some(Why::OwnWork));
        assert_eq!(s.owed(), 0);
    }

    #[test]
    fn an_indirect_execution_that_does_not_say_what_it_executes_is_blind_at_its_return() {
        let mut s = slot();
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.work(Kind::Draw);
        s.barrier(CallClass::BufferOnly, &[T]);
        // Described: nothing more at the return.
        assert!(s.enter());
        s.expect(Kind::Indirect);
        s.indirect_in(None, None, &views());
        s.leave();
        assert_eq!(s.tracker.counts.commands, 2);
        // Not described: one blind command, counted.
        s.barrier(CallClass::BufferOnly, &[T]);
        assert!(s.enter());
        s.expect(Kind::Indirect);
        assert_eq!(s.owed(), 1);
        s.leave();
        assert_eq!((s.owed(), s.tracker.counts.commands), (0, 3));
        s.close();
        assert_eq!(s.totals.untold.load(Relaxed), 1);
        assert_eq!(s.totals.kinds[Kind::Indirect as usize].load(Relaxed), 2);
    }

    #[test]
    fn a_layout_change_the_host_records_finishes_the_textures_accesses() {
        let world = views();
        let entry = |unordered, changed| TextureEntry { resource: 0x7000, unordered, changed, moved: changed, ..Default::default() };
        // D writes texture 0x7000; then a call changes its layout, and D
        // again writes it (a write after a write).
        let run = |textures: Vec<TextureEntry>, hosted: bool, class: CallClass| {
            let mut s = slot();
            s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
            s.shadow.set_table(0, D);
            s.compute_in(Some(&exact(11)), &world);
            s.textures = textures;
            s.groups(class, |resource| {
                assert_eq!(resource, 0x7000);
                hosted
            });
            let pends = s.tracker.pends_texture(0x7000);
            s.barrier(CallClass::BufferOnly, &[T]);
            (pends, s.compute_in(Some(&exact(11)), &world), s.shadow.layout(0x7000))
        };
        let now = CallClass::Now(NowWhy::Layout);
        // Changed, and the host records it: the write is finished, and the
        // owed call is passed.
        assert_eq!(run(vec![entry(false, true)], true, now), (false, None, model::Tex::Plain));
        // The host drops the entry (a texture of the layer's own), or the
        // entry changes nothing: the write stays pending.
        assert_eq!(run(vec![entry(false, true)], false, now), (true, Some(Why::Write), model::Tex::Plain));
        assert_eq!(run(vec![entry(true, false)], true, now), (true, Some(Why::Write), model::Tex::Unordered));
        // No texture entry at all.
        assert_eq!(run(Vec::new(), true, now), (true, Some(Why::Write), model::Tex::Plain));
        // What the entry says of the layout after is kept either way.
        assert_eq!(run(vec![entry(false, true), entry(true, false)], false, now).2, model::Tex::Unordered);
    }

    #[test]
    fn the_host_is_not_asked_of_a_texture_nothing_touched() {
        let mut s = slot();
        s.textures = vec![TextureEntry { resource: 0x7000, unordered: true, changed: true, moved: true, ..Default::default() }];
        s.groups(CallClass::Now(NowWhy::Layout), |_| unreachable!("no access to it is pending"));
        assert_eq!(s.shadow.layout(0x7000), model::Tex::Unordered);
    }

    #[test]
    fn a_reset_forgets_what_the_title_set() {
        let mut s = slot();
        s.shadow.set_pipeline(0x1230);
        s.shadow.set_table(0, A);
        s.shadow.stated(0x7000, true);
        s.close();
        assert!(!s.shadow.is_empty(), "a close keeps it: the list is submitted, not reset");
        s.reset();
        assert!(s.shadow.is_empty());
    }

    /// A draw program with no view of its own to resolve.
    fn drawer(who: u32, reads: Reads, writes: Writes) -> ProgramClass {
        ProgramClass { reads, writes, views: Vec::new(), roots: Vec::new(), clamped: false, who, kept: false }
    }

    /// A slot past the history (a pipeline sync), with a pipeline set.
    fn synced() -> Slot {
        let mut s = slot();
        s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        s.shadow.set_pipeline(0x100);
        s
    }

    use glue::Side;

    #[test]
    fn two_draws_into_one_target_set_with_an_owed_call_between_do_not_send() {
        let (mut s, world) = (synced(), views());
        let p = drawer(21, Reads::Exact, Writes::None);
        s.shadow.set_targets(&[0x7000, 0x7100], false);
        assert_eq!(s.draw_in(Kind::Draw, Some(&p), &world), None);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.draw_in(Kind::Mesh, Some(&p), &world), None);
        assert_eq!(s.owed(), 1);
        // The pass goes on: the same draw again and again.
        for _ in 0..5 {
            assert_eq!(s.draw_in(Kind::Draw, Some(&p), &world), None);
        }
        // A second call, another pipeline, another target set, a program
        // that picks its views: draws only read, and write their targets.
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_pipeline(0x200);
        let q = drawer(22, Reads::Shader, Writes::None);
        assert_eq!(s.draw_in(Kind::Mesh, Some(&q), &world), None);
        s.shadow.set_targets(&[0x7100, 0x7200], false);
        assert_eq!(s.draw_in(Kind::Mesh, Some(&q), &world), None);
        assert_eq!(s.owed(), 2);
        // A dispatch that only reads a buffer passes them too.
        let reader = ProgramClass { writes: Writes::None, views: vec![ViewUse { slot: 0, dword: 0, unordered: false, stores: false, stores_images: false }], ..exact(12) };
        s.shadow.set_table(0, A);
        assert_eq!(s.compute_in(Some(&reader), &world), None);
        assert_eq!(s.owed(), 2);
        // One that writes a texture the draws drew into, in a plain layout,
        // does not: the draws may have read it (and they drew into it).
        s.shadow.set_table(0, D);
        assert_eq!(s.compute_in(Some(&exact(13)), &world), Some(Why::BlindReader));
        s.close();
        let t = s.totals;
        assert_eq!((t.commands.load(Relaxed), t.exact.load(Relaxed)), (11, 2));
        assert_eq!((t.kinds[Kind::Draw as usize].load(Relaxed), t.kinds[Kind::Mesh as usize].load(Relaxed)), (6, 3));
        assert_eq!(t.sends[Why::BlindReader as usize].load(Relaxed), 1);
        assert_eq!(t.sent_alone.load(Relaxed), 2);
        // The dispatch met a draw of the first pipeline's: its read.
        assert_eq!(*t.before.lock().unwrap(), [(21, 1)]);
    }

    #[test]
    fn a_draw_behind_an_owed_call_behind_a_write_of_a_buffer_is_sent_before() {
        for reads in [Reads::Exact, Reads::Shader] {
            let (mut s, world) = (synced(), views());
            s.shadow.set_table(0, A);
            assert_eq!(s.compute_in(Some(&exact(11)), &world), None);
            s.barrier(CallClass::BufferOnly, &[T]);
            s.shadow.set_targets(&[0x7100], false);
            // The draw reads every buffer: blind to which, it meets the write.
            assert_eq!(s.draw_in(Kind::Draw, Some(&drawer(21, reads, Writes::None)), &world), Some(Why::BlindReader));
            assert_eq!(s.owed(), 0);
            // And the other way round: a write of a buffer behind draws.
            s.barrier(CallClass::BufferOnly, &[T]);
            s.shadow.set_table(0, B);
            assert_eq!(s.compute_in(Some(&exact(12)), &world), Some(Why::BlindReader));
            s.close();
            assert_eq!(*s.totals.before.lock().unwrap(), [(11, 1), (21, 1)]);
            assert_eq!(*s.totals.at.lock().unwrap(), [(21, 1), (12, 1)]);
        }
        // A draw whose pipeline is not made, or whose target is not known,
        // meets everything.
        let (mut s, world) = (synced(), views());
        s.shadow.set_targets(&[0x7100], false);
        s.draw_in(Kind::Draw, Some(&drawer(21, Reads::Exact, Writes::None)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.draw_in(Kind::Draw, None, &world), Some(Why::BlindWriter));
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_targets(&[0x7200], true);
        assert_eq!(s.draw_in(Kind::Draw, Some(&drawer(21, Reads::Exact, Writes::None)), &world), Some(Why::BlindWriter));
    }

    #[test]
    fn a_copy_into_a_range_the_next_dispatch_reads_is_sent_before_it() {
        let (mut s, world) = (synced(), views());
        s.expect(Kind::Copy);
        assert_eq!(s.copy(Kind::Copy, Side::Range(0x1000, 0x1100), Side::Range(0x9000, 0x9100), None), None);
        s.barrier(CallClass::BufferOnly, &[T]);
        // B touches neither side of the copy.
        s.shadow.set_table(0, B);
        assert_eq!(s.compute_in(Some(&exact(12)), &world), None);
        assert_eq!(s.owed(), 1);
        // A reads what the copy wrote.
        s.shadow.set_table(0, A);
        assert_eq!(s.compute_in(Some(&exact(11)), &world), Some(Why::Write));
        // A copy out of what A wrote, and one into what A read.
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.copy(Kind::Copy, Side::Range(0x9800, 0x9900), Side::Range(0x2080, 0x2090), None), Some(Why::Write));
        // (A again: its read before, of two sends ago, is behind the value
        // already.)
        assert_eq!(s.compute_in(Some(&exact(11)), &world), None);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.copy(Kind::Copy, Side::Range(0x10f0, 0x1200), Side::Range(0xA000, 0xA100), None), Some(Why::ReadThenWrite));
        // One between ranges nothing touched passes.
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.copy(Kind::Copy, Side::Range(0xB000, 0xB100), Side::Range(0xC000, 0xC100), None), None);
        assert_eq!(s.owed(), 1);
        // A resolve into a texture, then a draw into it: the texture was
        // written in a plain layout, not as a target.
        assert_eq!(s.copy(Kind::Other, Side::Texture(0x7000), Side::Texture(0x7100), None), None);
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_targets(&[0x7000], false);
        assert!(s.draw_in(Kind::Draw, Some(&drawer(21, Reads::Exact, Writes::None)), &world).is_some());
        // A copy with a side that is not known is blind.
        s.barrier(CallClass::BufferOnly, &[T]);
        assert!(s.copy(Kind::Copy, Side::Unknown, Side::Range(0xD000, 0xD100), None).is_some());
        s.close();
        let t = s.totals;
        assert_eq!((t.kinds[Kind::Copy as usize].load(Relaxed), t.kinds[Kind::Other as usize].load(Relaxed)), (5, 1));
        // (Exact: four copies, the resolve and three dispatches; not the
        // draw, not the copy with no known side.)
        assert_eq!((t.commands.load(Relaxed), t.exact.load(Relaxed)), (10, 8));
        assert_eq!(t.untold.load(Relaxed), 0);
        assert!(t.before.lock().unwrap().contains(&(Kind::Copy as u32, 2)));
    }

    #[test]
    fn a_clear_of_a_bound_target_is_a_use_as_a_target() {
        let (mut s, world) = (synced(), views());
        let p = drawer(21, Reads::Exact, Writes::None);
        s.shadow.set_targets(&[0x7000], false);
        assert_eq!(s.draw_in(Kind::Draw, Some(&p), &world), None);
        s.barrier(CallClass::BufferOnly, &[T]);
        s.expect(Kind::Clear);
        assert_eq!(s.clear(Some(0x7000)), None);
        assert_eq!(s.draw_in(Kind::Draw, Some(&p), &world), None);
        assert_eq!(s.owed(), 1);
        // A clear of a texture that is not bound writes it in a plain
        // layout: the draws before may have read it.
        assert_eq!(s.clear(Some(0x7200)), Some(Why::BlindReader));
        // Behind an owed call, a draw reads what the clear wrote.
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.draw_in(Kind::Draw, Some(&p), &world), Some(Why::BlindReader));
        // A clear through a handle with no view clears nothing.
        let commands = s.tracker.counts.commands;
        s.barrier(CallClass::BufferOnly, &[T]);
        assert!(s.enter());
        s.expect(Kind::Clear);
        assert_eq!(s.clear(None), None);
        s.leave();
        assert_eq!((s.owed(), s.tracker.counts.commands), (1, commands));
        s.close();
        assert_eq!(s.totals.kinds[Kind::Clear as usize].load(Relaxed), 2);
        assert_eq!(s.totals.untold.load(Relaxed), 0);
    }

    #[test]
    fn a_cut_sends_the_owed_calls_and_brings_history_back() {
        for kind in [CutKind::Wait, CutKind::Write, CutKind::Query] {
            let (mut s, world) = (synced(), views());
            let p = drawer(21, Reads::Exact, Writes::None);
            s.shadow.set_targets(&[0x7000], false);
            s.draw_in(Kind::Draw, Some(&p), &world);
            s.barrier(CallClass::BufferOnly, &[T]);
            s.barrier(CallClass::BufferOnly, &[T]);
            assert_eq!(s.draw_in(Kind::Draw, Some(&p), &world), None, "the draws pass the calls");
            assert!(s.cut(kind));
            assert_eq!(s.owed(), 0);
            assert_eq!(s.totals.sends[Why::Cut as usize].load(Relaxed), 1);
            assert_eq!(s.totals.sent_alone.load(Relaxed), 2);
            // All before the cut is history: the value sent at the cut
            // does not count, and the draw that passed before is sent now.
            s.barrier(CallClass::BufferOnly, &[T]);
            assert_eq!(s.draw_in(Kind::Draw, Some(&p), &world), Some(Why::History));
            // A cut with nothing owed sends nothing.
            assert!(!s.cut(kind));
            s.close();
            assert_eq!(s.totals.cut_kinds[kind as usize].load(Relaxed), 2);
            assert_eq!(s.totals.sends[Why::Cut as usize].load(Relaxed), 1);
        }
        // The close and the reset.
        let (mut s, world) = (synced(), views());
        s.draw_in(Kind::Draw, None, &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert!(s.close());
        s.reset();
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.draw_in(Kind::Draw, Some(&drawer(21, Reads::Exact, Writes::None)), &world), Some(Why::History));
    }

    #[test]
    fn a_twin_copied_or_zeros_given_at_a_barrier_call_is_the_layers_own_work() {
        let world = views();
        let warm = || {
            let mut s = synced();
            s.shadow.set_table(0, A);
            s.compute_in(Some(&exact(11)), &world);
            s.barrier(CallClass::BufferOnly, &[T]);
            s
        };
        let entry = TextureEntry { resource: 0x7000, moved: true, ..Default::default() };
        let now = CallClass::Now(NowWhy::Layout);
        // The twin copied behind the call: the owed call goes with the
        // call, and the copy is behind both.
        let mut s = warm();
        s.textures = vec![TextureEntry { twin: Some(true), ..entry }];
        assert_eq!(s.groups(now, |_| true), Decision::SendNow { with_owed: 1 });
        assert_eq!((s.tracker.counts.now[NowWhy::Twin as usize], s.tracker.counts.own_work), (1, 1));
        // The copy read and wrote everything: behind a call owed after
        // it, any command meets it.
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_table(0, B);
        assert_eq!(s.compute_in(Some(&exact(12)), &world), Some(Why::BlindReader));
        // The twin copied ahead of the call: the copy must not pass the
        // owed call, so that one is sent first, alone.
        let mut s = warm();
        s.textures = vec![TextureEntry { twin: Some(false), ..entry }];
        assert_eq!(s.groups(now, |_| true), Decision::SendNow { with_owed: 0 });
        assert_eq!(s.tracker.counts.sends[Why::OwnWork as usize], 1);
        assert_eq!(s.tracker.counts.now[NowWhy::Twin as usize], 1);
        // Zeros given: behind the call, where the host says so.
        let taken = TextureEntry { taken: Some(([0xffff_ffff, 3], 1)), ..entry };
        let mut s = warm();
        s.textures = vec![taken];
        assert_eq!(s.groups_with(now, |_| true, |e| e.resource == 0x7000), Decision::SendNow { with_owed: 1 });
        assert_eq!((s.tracker.counts.now[NowWhy::Zeros as usize], s.tracker.counts.own_work), (1, 1));
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_table(0, B);
        assert_eq!(s.compute_in(Some(&exact(12)), &world), Some(Why::BlindReader));
        // Neither: a layout call, and what does not meet passes on.
        let mut s = warm();
        s.textures = vec![taken];
        assert_eq!(s.groups_with(now, |_| true, |_| false), Decision::SendNow { with_owed: 1 });
        assert_eq!((s.tracker.counts.now[NowWhy::Layout as usize], s.tracker.counts.own_work), (1, 0));
        s.barrier(CallClass::BufferOnly, &[T]);
        s.shadow.set_table(0, B);
        assert_eq!(s.compute_in(Some(&exact(12)), &world), None);
        s.close();
        assert_eq!(s.totals.own.each_ref().map(|n| n.load(Relaxed)), [0; Own::COUNT]);
    }

    #[test]
    fn a_layout_the_title_restates_without_a_change_the_host_is_known_to_record_keeps_the_access_in_reach() {
        let world = views();
        let p = drawer(21, Reads::Exact, Writes::None);
        // A draw into 0x7000; an entry for it; an owed call; a draw into
        // another target that may read 0x7000.
        let run = |entry: TextureEntry, hosted: bool| {
            let mut s = synced();
            s.shadow.set_targets(&[0x7000], false);
            s.draw_in(Kind::Draw, Some(&p), &world);
            s.textures = vec![entry];
            s.groups(CallClass::Now(NowWhy::Layout), |_| hosted);
            s.barrier(CallClass::BufferOnly, &[T]);
            s.shadow.set_targets(&[0x7100], false);
            s.draw_in(Kind::Draw, Some(&p), &world)
        };
        let entry = TextureEntry { resource: 0x7000, ..Default::default() };
        // The host records the change: the write is finished (A3).
        assert_eq!(run(TextureEntry { moved: true, changed: true, ..entry }, true), None);
        // The layouts differ, but the host drops the entry, or the title
        // names no sync before: the write stays, in reach of the reader.
        assert_eq!(run(TextureEntry { moved: true, changed: true, ..entry }, false), Some(Why::BlindReader));
        assert_eq!(run(TextureEntry { moved: true, changed: false, ..entry }, true), Some(Why::BlindReader));
        // The same layout on both sides: still a target, out of reach.
        assert_eq!(run(entry, true), None);
    }

    #[test]
    fn a_copy_on_the_card_is_followed_by_the_layers_own_work_and_its_waits_are_counted() {
        let world = views();
        let mut s = synced();
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        // The copy itself meets nothing; the layer's refreshes and waits
        // around it are not modelled, and send the owed call.
        let copy = |s: &mut Slot, card| s.copy(Kind::Copy, Side::Range(0x10_0000, 0x10_0100), Side::Range(0x20_0000, 0x20_0100), card);
        assert_eq!(copy(&mut s, Some(3)), Some(Why::OwnWork));
        assert_eq!(s.waits, [3, 3, 0]);
        // A title call right behind the copy's last wait.
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.waits, [3, 3, 1]);
        // Nothing owed at the next one... the call just made is.
        assert!(copy(&mut s, Some(2)).is_some());
        assert_eq!(s.waits, [5, 5, 1]);
        assert_eq!(copy(&mut s, Some(2)), None);
        assert_eq!(s.waits, [7, 5, 1]);
        // A command between the wait and the call: not right behind. An
        // empty call is no call.
        s.draw_in(Kind::Draw, None, &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.waits, [7, 5, 1]);
        copy(&mut s, Some(2));
        s.barrier(CallClass::Empty, &[]);
        assert_eq!(s.waits, [9, 7, 1]);
        // A copy made in title memory has no own work.
        let own = s.tracker.counts.own_work;
        copy(&mut s, None);
        assert_eq!(s.tracker.counts.own_work, own);
        // The clamp of an indirect dispatch: one wait.
        let clamped = ProgramClass { clamped: true, ..exact(12) };
        s.shadow.set_table(0, B);
        s.indirect_in(Some(Record { address: 0x9000, bytes: 12, counter: None }), Some(&clamped), &world);
        assert_eq!(s.waits[0], 10);
        s.close();
        let t = s.totals;
        assert_eq!(t.own.each_ref().map(|n| n.load(Relaxed)), [0, 0, 4, 1]);
        let [.., own] = lines(t, 2.0, Mode::Count, RATE, numbered);
        assert_eq!(
            own,
            "drain diet own work: barrier calls with a twin copy 0.0, with zeros given 0.0, copies on the card 2.0, \
             clamps 0.5; waits of the layer's own in them 5.0: 3.5 with a call owed, 0.5 with a title barrier call \
             right behind"
        );
    }

    #[test]
    fn a_command_that_does_not_say_what_it_touches_is_blind_at_its_return() {
        for kind in [Kind::Copy, Kind::Clear, Kind::Other, Kind::Indirect] {
            let (mut s, world) = (synced(), views());
            s.draw_in(Kind::Draw, Some(&drawer(21, Reads::Exact, Writes::None)), &world);
            s.barrier(CallClass::BufferOnly, &[T]);
            assert!(s.enter());
            s.expect(kind);
            assert_eq!(s.owed(), 1);
            s.leave();
            assert_eq!(s.owed(), 0, "{kind:?}");
            s.close();
            assert_eq!(s.totals.untold.load(Relaxed), 1);
            assert_eq!(s.totals.kinds[kind as usize].load(Relaxed), 1);
        }
    }

    #[test]
    fn an_indirect_execution_of_draws_is_a_draw_that_reads_its_record() {
        let (mut s, world) = (synced(), views());
        let p = drawer(21, Reads::Exact, Writes::None);
        let record = Record { address: 0x9000, bytes: 20, counter: Some(0x9800) };
        s.shadow.set_targets(&[0x7000], false);
        s.draw_in(Kind::Draw, Some(&p), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        // Among draws into its targets it passes an owed call.
        assert!(s.enter());
        s.expect(Kind::Indirect);
        assert_eq!(s.indirect_draw_in(record, Some(&p), &world), None);
        s.leave();
        assert_eq!((s.owed(), s.tracker.counts.commands), (1, 2));
        // A draw behind it is not taken for a repeat of the draw before it.
        assert_eq!(s.draw_in(Kind::Draw, Some(&p), &world), None);
        // Behind a write of a buffer (its record's, or any) it does not.
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.indirect_draw_in(record, Some(&p), &world), Some(Why::BlindReader));
        // Without a host pipeline: blind.
        s.barrier(CallClass::BufferOnly, &[T]);
        assert_eq!(s.indirect_draw_in(record, None, &world), Some(Why::BlindWriter));
        s.close();
        assert_eq!(s.totals.kinds[Kind::Indirect as usize].load(Relaxed), 3);
        assert_eq!(s.totals.untold.load(Relaxed), 0);
    }

    /// What a title list's tracker is told goes to the trace when the list
    /// is reset inside the trace's window, and its replay counts what the
    /// list counted.
    #[test]
    fn a_traced_list_replays_to_the_counts_it_gave() {
        let world = views();
        let run = |s: &mut Slot| {
            s.reset();
            s.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
            s.shadow.set_pipeline(0x100);
            s.shadow.set_table(0, A);
            s.compute_in(Some(&exact(11)), &world);
            // A buffer-only call that names its buffers, and draws that pass it.
            s.tuples = vec![T];
            s.named = vec![(0x1000, 0x1100)];
            s.textures.clear();
            assert_eq!(s.groups(CallClass::BufferOnly, |_| true), Decision::Owe);
            let p = drawer(21, Reads::Exact, Writes::None);
            s.shadow.set_targets(&[0x7100], false);
            for _ in 0..4 {
                s.draw_in(Kind::Draw, Some(&p), &world);
            }
            // A layout call with a twin copied behind it, a restated texture.
            s.tuples.clear();
            s.textures = vec![TextureEntry { resource: 0x7100, moved: true, twin: Some(true), ..Default::default() }];
            s.groups(CallClass::Now(NowWhy::Layout), |_| false);
            s.tuples = vec![T, T];
            s.textures.clear();
            s.groups(CallClass::BufferOnly, |_| true);
            s.copy(Kind::Copy, Side::Range(0x1000, 0x1080), Side::Texture(0x7000), Some(2));
            s.clear(Some(0x7100));
            s.indirect_in(Some(Record { address: 0x9000, bytes: 12, counter: None }), Some(&exact(12)), &world);
            s.work(Kind::Other);
            s.barrier(CallClass::BufferOnly, &[T]);
            s.cut(CutKind::Wait);
            s.barrier(CallClass::BufferOnly, &[T]);
            s.barrier(CallClass::Empty, &[]);
            s.compute_in(Some(&exact(11)), &world);
            s.barrier(CallClass::BufferOnly, &[T]);
            s.close();
        };
        // Not traced: nothing is kept, and the counts are the same.
        let mut plain = slot();
        run(&mut plain);
        assert!(!plain.tracing());
        let mut s = slot();
        trace::catch();
        run(&mut s);
        // (A second list, and one reset and never closed, which goes at its next reset.)
        run(&mut s);
        s.reset();
        s.barrier(CallClass::BufferOnly, &[T]);
        assert!(s.tracing());
        s.reset();
        let lists = trace::caught();
        s.reset();
        assert!(!s.tracing());
        assert_eq!(lists.len(), 3);
        // (The same list again: only the draws' tags are new.)
        assert_eq!(lists[0].len(), lists[1].len());
        assert_eq!(
            trace::replay(&lists[0], trace::WhatIf::default(), |_, _, _| {}),
            trace::replay(&lists[1], trace::WhatIf::default(), |_, _, _| {})
        );
        assert_eq!(lists[2], [trace::Event::Start, trace::Event::Call { class: CallClass::BufferOnly, tuples: vec![T] }]);
        assert!(lists[0].contains(&trace::Event::Extra { named: vec![(0x1000, 0x1100)], textures: Vec::new(), wide: true }));
        assert!(lists[0].contains(&trace::Event::Extra { named: Vec::new(), textures: vec![0x7100], wide: false }));
        assert!(lists[0].iter().any(|e| matches!(e, trace::Event::Repeat(_))));
        // Written, read back and replayed: what the untraced list counted.
        let mut text = "draindiet trace 1\nframes 1\n".to_owned();
        trace::write_list(&mut text, &lists[0]);
        let read = trace::parse(&text).expect("a trace");
        assert_eq!(read.lists, [lists[0].clone()]);
        let mut sends = 0;
        let c = trace::replay(&read.lists[0], trace::WhatIf::default(), |_, _, _| sends += 1);
        let t = plain.totals;
        let load = |a: &AtomicU64| a.load(Relaxed) as u32;
        assert_eq!((c.calls, c.buffer_only, c.empty), (load(&t.calls), load(&t.buffer_only), load(&t.empty)));
        assert_eq!(c.now, t.now.each_ref().map(load));
        assert_eq!(c.sends, t.sends.each_ref().map(load));
        assert_eq!((c.sent_alone, c.joined), (load(&t.sent_alone), load(&t.joined)));
        assert_eq!((c.commands, c.exact, c.folds), (load(&t.commands), load(&t.exact), load(&t.folds)));
        assert_eq!((c.calls, c.commands, c.host_calls()), (8, 10, 7), "{c:?}");
        // Every send a command forced is told with its two programs.
        let forced: u32 = [Why::History, Why::Write, Why::ReadThenWrite, Why::BlindReader, Why::BlindWriter, Why::Indirect]
            .iter()
            .map(|&w| c.sends[w as usize])
            .sum();
        assert_eq!(sends, forced);
    }

    /// A made-up buffer-only call of the title's that names buffer `n`.
    fn call_of(n: u64) -> crate::barriers::OwnedGroups {
        let record: [u64; 5] = [0x80 | 0x80 << 32, 0x10 | 0x80 << 32, 0x1000 * n, 0, u64::MAX];
        let group: [u64; 2] = [2 | 1 << 32, record.as_ptr() as u64];
        crate::barriers::own_groups(1, group.as_ptr().cast())
    }

    /// A slot that regroups, past the history.
    fn regrouping() -> Slot {
        let mut s = synced();
        s.regroup = true;
        s
    }

    fn join(calls: &[&crate::barriers::OwnedGroups]) -> crate::barriers::OwnedGroups {
        crate::barriers::join_groups(calls).expect("readable calls")
    }

    #[test]
    fn calls_owed_are_held_and_given_out_as_one_when_the_tracker_sends_them() {
        let world = views();
        let mut s = regrouping();
        assert!(s.regroups() && !s.holds() && !s.is_due() && s.due().is_empty());
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        for n in 1..=2 {
            assert_eq!(s.barrier(CallClass::BufferOnly, &[T]), Decision::Owe);
            s.hold(call_of(n));
        }
        // Held, and owed: nothing is due.
        assert!(s.holds() && !s.is_due() && s.due().is_empty());
        // A command that meets nothing leaves them held.
        s.shadow.set_table(0, B);
        assert_eq!(s.compute_in(Some(&exact(12)), &world), None);
        assert!(!s.is_due());
        // One that does: both are due, as one call, in the title's order.
        s.shadow.set_table(0, C);
        assert!(s.compute_in(Some(&exact(13)), &world).is_some());
        assert!(s.is_due());
        assert_eq!(s.due(), [join(&[&call_of(1), &call_of(2)])]);
        assert!(!s.holds() && s.due().is_empty());
        // A call that goes now takes the held ones along, in front.
        assert_eq!(s.barrier(CallClass::BufferOnly, &[T]), Decision::Owe);
        s.hold(call_of(3));
        assert_eq!(s.barrier(CallClass::Now(NowWhy::Layout), &[]), Decision::SendNow { with_owed: 1 });
        assert_eq!(s.join_with(call_of(4)), Ok(join(&[&call_of(3), &call_of(4)])));
        assert!(!s.holds());
        // One that cannot carry them has them due before it.
        assert_eq!(s.barrier(CallClass::BufferOnly, &[T]), Decision::Owe);
        s.hold(call_of(5));
        assert_eq!(s.barrier_apart(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]), Decision::SendNow { with_owed: 0 });
        assert_eq!(s.due(), [call_of(5)]);
        // A cut, the close, an unannounced reach: due.
        for cut in 0..3 {
            assert_eq!(s.barrier(CallClass::BufferOnly, &[T]), Decision::Owe);
            s.hold(call_of(6));
            match cut {
                0 => assert!(s.cut(CutKind::Wait)),
                1 => assert!(s.reached(Location::caller())),
                _ => assert!(s.close()),
            }
            assert_eq!(s.due(), [call_of(6)]);
        }
        // The host calls made are the ones the tracker counted. (Those
        // given out behind the close are counted at the list's reset.)
        s.reset();
        let t = s.totals;
        let host: u64 = t.now.iter().chain(&t.sends).map(|n| n.load(Relaxed)).sum();
        assert_eq!((t.real.load(Relaxed), t.dropped.load(Relaxed)), (host, 0));
        assert_eq!(host, 8);
        // The line says what was counted and what was made.
        let [count, ..] = lines(t, 1.0, Mode::On, RATE, numbered);
        assert!(count.starts_with("drain diet (on): title barrier calls 10.0; buffer-only 7.0, empty 0.0;"), "{count}");
        assert!(count.contains("host calls would be 8.0 against 10.0: 2.0 fewer;"), "{count}");
        assert!(count.ends_with("; host barrier calls for the title: 8.0"), "{count}");
    }

    #[test]
    fn calls_that_cannot_be_one_are_given_out_each_by_itself() {
        // (More groups than a call may hold: 3 calls of 100 groups.)
        let record: [u64; 5] = [0x80 | 0x80 << 32, 0x10 | 0x80 << 32, 0x1000, 0, u64::MAX];
        let groups: Vec<[u64; 2]> = (0..100).map(|_| [2 | 1 << 32, record.as_ptr() as u64]).collect();
        let big = crate::barriers::own_groups(100, groups.as_ptr().cast());
        let mut s = regrouping();
        for _ in 0..2 {
            s.barrier(CallClass::BufferOnly, &[T]);
            s.hold(big.clone());
        }
        // Two fit one call; with a third they do not: the held ones go
        // first, as one, and the third as it is.
        assert_eq!(s.barrier(CallClass::Now(NowWhy::Layout), &[]), Decision::SendNow { with_owed: 2 });
        assert_eq!(s.join_with(big.clone()), Err(vec![join(&[&big, &big])]));
        for _ in 0..3 {
            s.barrier(CallClass::BufferOnly, &[T]);
            s.hold(big.clone());
        }
        assert!(s.cut(CutKind::Wait));
        assert_eq!(s.due(), [big.clone(), big.clone(), big.clone()]);
        // (Counted: more host calls than the tracker's.)
        s.close();
        let t = s.totals;
        let host: u64 = t.now.iter().chain(&t.sends).map(|n| n.load(Relaxed)).sum();
        assert_eq!((host, t.real.load(Relaxed)), (3, 6));
    }

    #[test]
    fn the_layers_own_work_ahead_of_a_call_has_the_held_calls_due_before_the_call() {
        let world = views();
        let mut s = regrouping();
        s.shadow.set_table(0, A);
        s.compute_in(Some(&exact(11)), &world);
        s.barrier(CallClass::BufferOnly, &[T]);
        s.hold(call_of(1));
        // A twin copied ahead of the call: the tracker sends what is owed
        // first, alone, and the call takes nothing along.
        s.tuples.clear();
        s.textures = vec![TextureEntry { resource: 0x7000, moved: true, twin: Some(false), ..Default::default() }];
        assert_eq!(s.groups(CallClass::Now(NowWhy::Layout), |_| true), Decision::SendNow { with_owed: 0 });
        assert!(s.holds() && s.is_due());
        assert_eq!(s.due(), [call_of(1)]);
        // A twin copied behind it: the held call goes in the call.
        s.barrier(CallClass::BufferOnly, &[T]);
        s.hold(call_of(2));
        s.textures = vec![TextureEntry { resource: 0x7000, moved: true, twin: Some(true), ..Default::default() }];
        assert_eq!(s.groups(CallClass::Now(NowWhy::Layout), |_| true), Decision::SendNow { with_owed: 1 });
        assert_eq!(s.join_with(call_of(3)), Ok(join(&[&call_of(2), &call_of(3)])));
    }

    #[test]
    fn a_reset_drops_the_calls_held_and_counts_them() {
        let mut s = regrouping();
        s.barrier(CallClass::BufferOnly, &[T]);
        s.hold(call_of(1));
        s.reset();
        assert!(!s.holds() && !s.is_due());
        s.close();
        assert_eq!(s.totals.dropped.load(Relaxed), 1);
        let [count, ..] = lines(s.totals, 1.0, Mode::On, RATE, numbered);
        assert!(count.ends_with("; calls held at a reset and never recorded 1.0"), "{count}");
    }

    #[test]
    fn a_list_that_does_not_regroup_holds_nothing() {
        let _count = force(Mode::Count);
        let s = Slot::for_list().unwrap();
        assert!(!s.regroups() && !s.holds() && !s.is_due());
        drop(_count);
        let _on = force(Mode::On);
        assert!(Slot::for_list().unwrap().regroups());
    }

    #[test]
    fn a_program_the_fallback_table_keeps_is_blind() {
        assert_eq!(keep_names(None), Vec::<String>::new());
        assert_eq!(keep_names(Some(" CS_Blur , ,PS_Water[00aa],")), ["CS_Blur", "PS_Water[00aa]"]);
        let names = keep_names(Some("CS_Blur,PS_Water[00aa]"));
        assert!(kept_by(&names, "CS_BlurWide[1234]") && kept_by(&names, "x PS_Water[00aa]"));
        assert!(!kept_by(&names, "CS_Blu") && !kept_by(&names, "PS_Water[00ab]") && !kept_by(&[], "CS_Blur"));
        let world = views();
        let kept = |who| ProgramClass { kept: true, ..exact(who) };
        let run = |class: &ProgramClass| {
            let mut s = synced();
            s.shadow.set_table(0, A);
            s.compute_in(Some(&exact(11)), &world);
            s.barrier(CallClass::BufferOnly, &[T]);
            // Exact, it reads B and writes B's neighbour: nothing met.
            s.shadow.set_table(0, B);
            s.compute_in(Some(class), &world)
        };
        assert_eq!(run(&exact(12)), None);
        assert_eq!(run(&kept(12)), Some(Why::Keep));
        // Each kind of command of a kept program.
        let mut s = synced();
        let record = Record { address: 0x9000, bytes: 12, counter: None };
        for kind in 0..4 {
            s.shadow.set_table(0, A);
            s.compute_in(Some(&exact(11)), &world);
            s.barrier(CallClass::BufferOnly, &[T]);
            s.shadow.set_table(0, B);
            let why = match kind {
                0 => s.compute_in(Some(&kept(12)), &world),
                1 => s.draw_in(Kind::Draw, Some(&kept(12)), &world),
                2 => s.indirect_in(Some(record), Some(&kept(12)), &world),
                _ => s.indirect_draw_in(record, Some(&kept(12)), &world),
            };
            assert_eq!(why, Some(Why::Keep), "kind {kind}");
        }
        s.close();
        assert_eq!(s.totals.sends[Why::Keep as usize].load(Relaxed), 4);
        assert_eq!(s.totals.kinds.each_ref().map(|n| n.load(Relaxed)), [1, 0, 5, 2, 0, 0, 0]);
    }

    #[test]
    fn the_budget_owes_only_the_first_calls_of_a_frame() {
        let b = Budget::new(2);
        assert_eq!([b.take(7), b.take(7), b.take(7), b.take(7)], [true, true, false, false]);
        assert_eq!([b.take(8), b.take(8), b.take(8)], [true, true, false]);
        assert!(!Budget::new(0).take(1));
        // On a list: the calls past the budget go where the title made them.
        let budget: &'static Budget = Box::leak(Box::new(Budget::new(1)));
        let mut s = synced();
        s.budget = Some(budget);
        assert_eq!(s.barrier(CallClass::BufferOnly, &[T]), Decision::Owe);
        // (Calls that could not be owed anyway take nothing of it.)
        assert_eq!(s.barrier(CallClass::Empty, &[]), Decision::Nothing);
        assert_eq!(s.barrier(CallClass::BufferOnly, &[T]), Decision::SendNow { with_owed: 1 });
        assert_eq!(s.barrier(CallClass::BufferOnly, &[T]), Decision::SendNow { with_owed: 0 });
        s.close();
        assert_eq!(s.totals.sends[Why::Budget as usize].load(Relaxed), 2);
    }

    #[test]
    fn the_hooks_time_is_scaled_from_the_timed_ones_less_what_timing_reads() {
        // 100 timed hooks of 110 ticks, 10 of them the timing's own: 100
        // ticks each, eight hooks for each timed one, over two frames.
        assert_eq!(tracker_us(11_000.0, 100.0, RATE, 2.0), 100.0 * 100.0 * 8.0 / 1000.0 / 2.0);
        // Never below nothing.
        assert_eq!(tracker_us(500.0, 100.0, RATE, 1.0), 0.0);
        assert_eq!(tracker_us(0.0, 0.0, RATE, 1.0), 0.0);
        // A tick of a third of a nanosecond.
        assert_eq!(tracker_us(3_000.0, 0.0, Rate { ns_a_tick: 0.5, empty: 0.0 }, 1.0), 12.0);
    }

    #[test]
    fn one_hook_in_eight_is_timed_and_its_time_reaches_the_line() {
        let mut clock = Clock::new(12345);
        let mut timed = 0;
        for _ in 0..80_000 {
            let began = clock.start();
            timed += u32::from(began != 0);
            clock.stop(began);
        }
        assert_eq!(clock.timed, timed);
        assert!((9_000..11_000).contains(&timed), "{timed}");
        // No run of 200 hooks goes untimed.
        let mut clock = Clock::new(7);
        let mut longest = 0;
        let mut run = 0;
        for _ in 0..80_000 {
            run = if clock.start() == 0 { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        assert!(longest < 200, "{longest}");
        // A list's time goes to the totals with its counts.
        let mut s = slot();
        (s.clock.ticks, s.clock.timed) = (4_010, 1);
        s.close();
        assert_eq!((s.totals.ticks.load(Relaxed), s.totals.timed.load(Relaxed)), (4_010, 1));
        let [count, ..] = lines(s.totals, 1.0, Mode::Count, RATE, numbered);
        assert!(count.ends_with("; tracker 32.0 us a frame (one hook in 8 timed)"), "{count}");
        // The real clocks give a rate that is a number.
        let rate = rate();
        assert!(rate.ns_a_tick.is_finite() && rate.empty >= 0.0, "{rate:?}");
    }

    #[test]
    fn the_programs_line_names_the_eight_met_most() {
        let s = slot();
        *s.totals.before.lock().unwrap() = (0..10).map(|who| (who, u64::from(who) + 1)).collect();
        *s.totals.at.lock().unwrap() = vec![(3, 4), (2, 4), (track::NOBODY, 9)];
        let [_, programs, ..] = lines(s.totals, 2.0, Mode::Count, RATE, |who| {
            if who == track::NOBODY { "nobody".to_owned() } else { format!("p{who}") }
        });
        assert_eq!(
            programs,
            "drain diet programs: before a send [p9 5.0, p8 4.5, p7 4.0, p6 3.5, p5 3.0, p4 2.5, p3 2.0, p2 1.5, and \
             2 more]; at a send [nobody 4.5, p2 2.0, p3 2.0]"
        );
        // The line took them.
        assert!(s.totals.before.lock().unwrap().is_empty());
    }

    #[allow(unused)]
    fn the_glue_types_are_used(_: Acc, _: Res, _: RootUse) {}
}
