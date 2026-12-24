//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`larp run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::RayReconstruction
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`larp run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
    /// The PC's memory shared with the card in use, by the system's count.
    pub(crate) shared: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`]; with `LARP_STREAM_PRESSURE=1` a
    /// thirty-second, at least [`MARGIN_LEAST_PRESSURE`] (larpcity/larp #5690:
    /// a sixteenth held a 6 GB card at 4.7-4.8 GB of a budget of 5226 MB that
    /// never moved, with streamed textures thinned for want of room).
    pub(crate) fn target(&self) -> u64 {
        if let Some(m) = margin_switch() {
            return self.budget.saturating_sub(m);
        }
        let (divisor, least) =
            if stream_pressure_on() { (32, MARGIN_LEAST_PRESSURE) } else { (16, MARGIN_LEAST) };
        self.budget.saturating_sub((self.budget / divisor).max(least))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// `LARP_CARD_MARGIN_MB=<n>` (off by default: a sixteenth of the budget, at
/// least [`MARGIN_LEAST`]): the margin between the system's budget and the
/// target is n MB. For a laptop whose desktop runs on the processor's GPU,
/// where little else wants the card (an RTX 5050 laptop's 6,311 MB budget
/// leaves 395 MB unused by the rule). Said once.
fn margin_switch() -> Option<u64> {
    static MB: std::sync::LazyLock<Option<u64>> = std::sync::LazyLock::new(|| {
        let mb = std::env::var("LARP_CARD_MARGIN_MB").ok()?.trim().parse::<u64>().ok()?;
        tracing::info!("card memory: LARP_CARD_MARGIN_MB={mb}: the target is the system's budget less {mb} MB");
        Some(mb << 20)
    });
    *MB
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The least margin with `LARP_STREAM_PRESSURE=1`.
const MARGIN_LEAST_PRESSURE: u64 = 160 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0 });

/// The figures of a system budget `system` (`asked`: the launch's, 0 for
/// none). `None` for a budget of zero (seen under Wine and on some drivers
/// early on): it sets no limit, and as a target of 0 it would read as always
/// over, thinning textures and refusing every growth (ported from
/// larpcity/larp bde4e376 and funkyraptorzz/funk-larp 72572227).
fn figures_of(system: u64, used: u64, shared: u64, asked: u64) -> Option<Figures> {
    if system == 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("card memory: the system reports a budget of zero; no limit is taken from it"));
        return None;
    }
    Some(Figures { budget: if asked == 0 { system } else { system.min(asked) }, system, used, shared })
}

#[cfg(test)]
mod zero_budget_tests {
    #[test]
    fn a_budget_of_zero_gives_no_figures() {
        assert!(super::figures_of(0, 4 << 30, 0, 0).is_none());
        assert!(super::figures_of(0, 4 << 30, 0, 6 << 30).is_none());
        let f = super::figures_of(8 << 30, 1 << 30, 0, 6 << 30).unwrap();
        assert_eq!((f.budget, f.system, f.used), (6 << 30, 8 << 30, 1 << 30));
    }
}

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none.
fn look() -> (Option<Figures>, u64) {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l.figures, l.heaps);
    }
    let asked = ASKED.load(Relaxed);
    l.figures = crate::host::host().and_then(|h| h.video_memory()).and_then(|[system, used, _, shared]| {
        figures_of(emulated_system(system), used + emulated_extra(), shared, asked)
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    if let Some(f) = l.figures {
        SMALL.store(small_next(small_hold_on().then(|| SMALL.load(Relaxed)), f.system), Relaxed);
    }
    PLACED_SINCE.store(0, Relaxed);
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    if let Some(f) = l.figures {
        reset_watch(f);
        give_back(f);
        // (`LARP_COMMIT_PRESSURE_HEAPS=1`: the commit level is looked at once a second; a change cuts the heaps kept.)
        let _ = crate::commitpressure::heap_level();
        // (A frame reset's window holds the allocator's switch too, and lets it go when it
        // ends: the spill trim leaves it alone for as long, and takes it again after.)
        crate::spilltrim::look(f, GIVING_BACK.load(Relaxed) || reset_window());
        pressure(f);
        no_room_look(f);
        pressure_back_look(f);
    }
    (l.figures, l.heaps)
}

/// `LARP_RESET_ROOM` (on; `=0` off; `=hold`: on, and [`pressure`]'s steps
/// wait for as long as the reset's window runs, [`reset_holds_steps`]): the
/// title's frame reset is watched ([`frame_reset`]).
fn reset_room_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_RESET_ROOM").map_or(true, |v| v.trim() != "0");
        tracing::info!(
            on,
            "card memory: the title's frame reset watched: empty heaps let go as it begins, held small while the use \
             is past the target after it, and no texture level or frame generation step in the {} s after it began \
             (LARP_RESET_ROOM=0: as any other moment; =hold: no step for as long as the use stays past the target \
             after it, as from 12-14 to 12-15)",
            RESET_GRACE.as_secs()
        );
        on
    });
    *ON
}

/// `LARP_RESET_ROOM=hold`: [`pressure`]'s steps wait for as long as a frame
/// reset's window runs, as they did from 12-14 to 12-15 ([`steps_wait`]).
fn reset_holds_steps() -> bool {
    static HOLD: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_RESET_ROOM").is_ok_and(|v| v.trim().eq_ignore_ascii_case("hold")));
    *HOLD
}

/// Whether [`pressure`]'s steps wait for a frame reset: while one began
/// less than [`RESET_GRACE`] ago (`recent`), the time its old and new
/// targets may be on the card at once.
///
/// Not for as long as its window runs (`window`): that stays open while the
/// use is past the target ([`reset_watch`]), so on a card the new render
/// size does not fit it never ends, and from 12-14 to 12-15 such a card got
/// no texture level and no frame generation step for the rest of the run
/// after any change of render size or upscaler in the menu, where
/// [`frame_reset`] says "a scene that does not fit is answered then as
/// before". On a card under [`SMALL_CARD`] the steps' limit is the target
/// itself, so there what kept the window open was the steps' own reason:
/// after a reset they could not run before the use had been at or under
/// the target once. `hold`: as then ([`reset_holds_steps`]).
fn steps_wait(hold: bool, window: bool, recent: bool) -> bool {
    if hold { window } else { recent }
}

/// How long after the title's frame reset its peak is taken for the reset's
/// ([`frame_reset`]).
const RESET_GRACE: Duration = Duration::from_secs(20);

/// The title's last frame reset while its window runs ([`frame_reset`]),
/// the most the card's use reached in it, and whether passing the budget
/// was said.
struct Reset {
    at: Option<Instant>,
    peak: u64,
    over_said: bool,
    /// Said that the window stays open past [`RESET_GRACE`].
    past_said: bool,
}

static RESET: Mutex<Reset> = Mutex::new(Reset { at: None, peak: 0, over_said: false, past_said: false });
/// A frame reset's window runs.
static RESET_WINDOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The window runs and the use is past the target: [`giving_back`] holds.
static RESET_TIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The title's frame reset begins (`crate::dlss::resetting`): it makes
/// every target, pool and pass again. Until the old set is freed
/// (`crate::resource::reset_let_go`, and the title's own releases) both may
/// be on the card for a few frames, and a frame reset is the one moment the
/// use jumps by gigabytes: sw47 (16 GB card, 12-14) passed its budget by
/// 2.6-4.2 GB at five resets in three minutes, for 3-10 s each. The pressure
/// of [`pressure`] needs [`PRESSURE_AFTER`] over the budget without a break
/// and answers with the streamed textures' levels and frame generation,
/// which stay down for the run (a tester's 12 GB card: textures at their
/// lowest and frame generation off after menu changes); it saw none of
/// those peaks, and they were not the scene's demand.
///
/// So for [`RESET_GRACE`] after a reset:
/// - the card's empty heaps of placed buffers go at once, and the streamed
///   textures' allocator keeps no empty heap (`crate::texheap::give_back`):
///   room for the new set before its first frame;
/// - while the use is past the target, the layer holds what it can let go
///   at once ([`giving_back`]: kept textures small, no copy of title memory
///   made on the card, no spare heap kept);
/// - [`pressure`] takes no step: the over-budget time starts again when
///   those [`RESET_GRACE`] have passed, and a scene that does not fit is
///   answered then as before ([`steps_wait`]).
///
/// The window itself stays open past them for as long as the use is past
/// the target (the layer goes on holding what it can let go); that is said
/// once, with the steps running again. The window's most is said when it
/// ends, and the budget passed when it is.
pub(crate) fn frame_reset() {
    if !reset_room_on() {
        return;
    }
    let spares = let_go_spares();
    {
        let mut r = RESET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        r.at = Some(Instant::now());
        r.peak = 0;
        r.over_said = false;
        r.past_said = false;
    }
    RESET_AT.store(now_ms().max(1), Relaxed);
    RESET_WINDOW.store(true, Relaxed);
    crate::texheap::give_back(true);
    tracing::debug!("card memory: the title's frame reset begins: {} MB of empty placed-buffer heaps let go", spares >> 20);
}

/// The card's empty heaps of placed buffers, let go: their bytes.
fn let_go_spares() -> u64 {
    crate::heaps::let_go_card_spares()
}

/// Whether a frame reset's window runs ([`frame_reset`]).
fn reset_window() -> bool {
    RESET_WINDOW.load(Relaxed)
}

/// When the title's last frame reset began ([`frame_reset`]), by
/// [`now_ms`]; 0: none yet.
static RESET_AT: AtomicU64 = AtomicU64::new(0);
/// How long ago the title's last frame reset began, in ms ([`RESET_AT`];
/// none noted with `LARP_RESET_ROOM=0`).
pub fn reset_ago_ms() -> Option<u64> {
    let at = RESET_AT.load(Relaxed);
    (at != 0).then(|| now_ms().saturating_sub(at))
}

/// Frame resets whose window stayed open past [`RESET_GRACE`] (the use
/// still past the target), since the start.
static RESET_HELD_PAST: AtomicU64 = AtomicU64::new(0);

/// Whether a frame reset began less than [`RESET_GRACE`] before `now`
/// ([`now_ms`]): the time its old and new targets may be on the card at
/// once. Not [`reset_window`], which stays open for as long as the use is
/// past the target after it ([`reset_watch`]), without an end on a card
/// the new size does not fit.
fn reset_recent(now: u64) -> bool {
    let at = RESET_AT.load(Relaxed);
    at != 0 && now.saturating_sub(at) < RESET_GRACE.as_millis() as u64
}

/// Each look while a frame reset's window runs ([`frame_reset`]).
fn reset_watch(f: Figures) {
    if !reset_window() {
        return;
    }
    let mb = |b: u64| b >> 20;
    let mut r = RESET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(at) = r.at else { return };
    r.peak = r.peak.max(f.used);
    let tight = f.used > f.target();
    if tight && !RESET_TIGHT.swap(true, Relaxed) {
        // Past the target again: what came empty since goes too.
        let _ = let_go_spares();
    } else if !tight {
        RESET_TIGHT.store(false, Relaxed);
    }
    if f.used > f.budget && !r.over_said {
        r.over_said = true;
        tracing::warn!(
            used_mb = mb(f.used),
            budget_mb = mb(f.budget),
            "card memory: over the budget by {} MB {:.1} s into the title's frame reset (its old and new targets on the \
             card at once): kept textures held small, empty heaps let go, no copies of title memory on the card while \
             past the target; no texture level or frame generation step for it (LARP_RESET_ROOM=0: as any other moment); \
             {}",
            mb(f.used - f.budget),
            at.elapsed().as_secs_f32(),
            detail(&f)
        );
    }
    if at.elapsed() < RESET_GRACE {
        return;
    }
    if tight {
        // The new size does not fit as it is: the window stays, the steps
        // do not wait for it ([`steps_wait`]).
        if !r.past_said {
            r.past_said = true;
            RESET_HELD_PAST.fetch_add(1, Relaxed);
            tracing::warn!(
                used_mb = mb(f.used),
                budget_mb = mb(f.budget),
                "card memory: the title's frame reset {} s ago and the use is still {} MB past the target: kept textures \
                 stay held small and no copies of title memory are made on the card while that lasts; {} (said once a \
                 reset); {}",
                at.elapsed().as_secs(),
                mb(f.used - f.target()),
                if reset_holds_steps() {
                    "no texture level or frame generation step is taken while it lasts (LARP_RESET_ROOM=hold)"
                } else {
                    "the texture level and frame generation steps for a card over its limit run again from now \
                     (LARP_RESET_ROOM=hold: they wait for as long as this lasts, as from 12-14 to 12-15)"
                },
                detail(&f)
            );
        }
        return;
    }
    r.at = None;
    RESET_WINDOW.store(false, Relaxed);
    RESET_TIGHT.store(false, Relaxed);
    if !GIVING_BACK.load(Relaxed) {
        crate::texheap::give_back(false);
    }
    tracing::info!(
        "card memory: the title's frame reset {} s ago: the most in use since {} MB of a budget of {} MB{}; now {} MB",
        at.elapsed().as_secs(),
        mb(r.peak),
        mb(f.budget),
        if r.peak > f.budget { " (over it)" } else { "" },
        mb(f.used)
    );
}

/// Whether give-back mode may run (`LARP_GIVE_BACK=1`; off by default until
/// a run shows it): on a card under [`SMALL_CARD`] only.
fn give_back_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_GIVE_BACK").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "card memory: give-back mode on (LARP_GIVE_BACK=1): on a card under {} MB, over the target for {} s, the \
                 layer gives memory back until the use is under the target less what the system moved off the card",
                SMALL_CARD >> 20,
                PRESSURE_AFTER_SMALL.as_secs()
            );
        }
        on
    });
    *ON
}

/// Give-back mode ([`give_back`]) is on.
static GIVING_BACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Give-back mode is on and the use is still over its goal.
static URGENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether give-back mode is on ([`give_back`]), or a frame reset's peak is
/// past the target ([`frame_reset`]): the card's empty heaps are let go at
/// once (no spare kept), and the kept textures are held small.
pub(crate) fn giving_back() -> bool {
    GIVING_BACK.load(Relaxed) || RESET_TIGHT.load(Relaxed)
}

/// Whether give-back mode is on and the use is still over its goal: the
/// streamed textures' heaps are compacted urgently (`crate::texevents`
/// `compact`).
pub(crate) fn give_back_urgent() -> bool {
    URGENT.load(Relaxed)
}

/// How long give-back mode runs before the streamed textures' levels are
/// stepped down ([`pressure`]): those are the last lever (b21-vs-later.md
/// 4.3), what the layer holds free is given back first.
const GIVE_BACK_FIRST: Duration = Duration::from_secs(6);
/// How long the use stays under the target before give-back mode ends.
const GIVE_BACK_UNDER: Duration = Duration::from_secs(10);
/// How often give-back mode says its progress while over its goal.
const GIVE_BACK_LINE: Duration = Duration::from_secs(5);

/// The layer's own card memory at a moment of give-back mode, for its lines.
#[derive(Clone, Copy, Default)]
struct Held {
    used: u64,
    /// The streamed textures' heaps.
    texture_heaps: u64,
    /// The heaps of placed buffers (`crate::heaps`) on the card.
    buffer_heaps: u64,
    /// Free in the layer's heaps on the card (both of the above).
    free: u64,
    /// On the card outside the layer's pools.
    outside: i64,
}

impl Held {
    fn now(f: &Figures) -> Held {
        use crate::hostmem::Place;
        let a = crate::hostmem::now();
        Held {
            used: f.used,
            texture_heaps: crate::texheap::bytes().map_or(0, |[heaps, _]| heaps),
            buffer_heaps: crate::hostmem::heaps_of_pieces(Place::Card),
            free: a.free[Place::Card as usize],
            outside: f.used as i64 - a.total(Place::Card) as i64,
        }
    }

    /// "a -> b" of each figure, from `self` to `to`.
    fn change(&self, to: &Held) -> String {
        let mb = |b: u64| b >> 20;
        format!(
            "streamed textures' heaps {} -> {} MB, placed buffers' heaps {} -> {} MB, free in the layer's heaps {} -> {} MB, \
             outside the layer's pools {} -> {} MB",
            mb(self.texture_heaps),
            mb(to.texture_heaps),
            mb(self.buffer_heaps),
            mb(to.buffer_heaps),
            mb(self.free),
            mb(to.free),
            self.outside >> 20,
            to.outside >> 20,
        )
    }
}

/// Give-back mode's state.
struct GiveBack {
    /// Over the goal since, while not in the mode.
    over_since: Option<Instant>,
    /// In the mode since.
    began: Option<Instant>,
    /// Under the goal since, in the mode.
    under_since: Option<Instant>,
    /// "back under the budget" said since the use last went over the goal.
    back_said: bool,
    /// The last progress line.
    line_at: Option<Instant>,
    /// At the start of the mode, and the most used since.
    at_start: Held,
    peak: u64,
    /// Bytes of empty heaps let go at the start.
    spares: u64,
}

static GIVE_BACK: Mutex<GiveBack> = Mutex::new(GiveBack {
    over_since: None,
    began: None,
    under_since: None,
    back_said: false,
    line_at: None,
    at_start: Held { used: 0, texture_heaps: 0, buffer_heaps: 0, free: 0, outside: 0 },
    peak: 0,
    spares: 0,
});

/// Give-back mode (`LARP_GIVE_BACK=1`, [`give_back_on`]; BACKLOG 1m,
/// rework/stutter/b21-vs-later.md 4.3). Once a small card's use is over the
/// budget the system moves the game's memory to the PC's and keeps it there
/// while the use stays over: the steps of [`pressure`] make the title let
/// textures go, but their bytes stay free in the layer's heaps (a tester's
/// RTX 5050 laptop, build 29: 967 MB free in them with 560 MB to give back,
/// 130-160 ms a frame to the end of the run). Over the target, less what the
/// system moved, for [`PRESSURE_AFTER_SMALL`], the mode begins:
/// - the card's empty heaps of placed buffers go, the spare too, and no
///   spare is kept while it runs (`crate::heaps`, `crate::ownedslab`); the
///   allocator of the streamed textures keeps no empty heap
///   (`crate::texheap`);
/// - the streamed textures' heaps are compacted at speed while the use is
///   over the goal (`crate::texevents` `compact`), each heap let go as it
///   empties;
/// - the kept textures are held small, with the free space they keep at the
///   reserve only (`crate::mips` `Store::trim`): dropping every kept texture
///   each frame frees nothing the system sees;
/// - no copy of title memory is made on the card ([`may_place`]);
/// - frame generation steps as before; the streamed textures' levels only
///   after [`GIVE_BACK_FIRST`].
///
/// "back under the budget" is said when the use reaches the goal, and the
/// mode ends after [`GIVE_BACK_UNDER`] under the target.
fn give_back(f: Figures) {
    // A card that is not small has the mode as its idle step
    // (`LARP_PRESSURE_IDLE=1`, [`pressure_idle_on`]).
    let small = small_of(f);
    if !(if small { give_back_on() } else { pressure_idle_on() }) {
        return;
    }
    let switch = if small { "LARP_GIVE_BACK" } else { "LARP_PRESSURE_IDLE" };
    let mb = |b: u64| b >> 20;
    let moved = if small { MOVED_SAID.load(Relaxed) } else { 0 };
    let goal = f.target().saturating_sub(moved);
    let over = f.used > goal;
    let now = Instant::now();
    let mut g = GIVE_BACK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(began) = g.began else {
        // The idle step begins over the budget, the limit [`pressure`]
        // steps by on such a card, and not while it rests ([`IDLE_REST`]).
        let begins = if small { over } else { f.used > f.budget && !idle_rests(now_ms()) };
        if !begins {
            g.over_since = None;
            return;
        }
        let since = *g.over_since.get_or_insert(now);
        if since.elapsed() < PRESSURE_AFTER_SMALL {
            return;
        }
        g.over_since = None;
        g.began = Some(now);
        g.under_since = None;
        g.back_said = false;
        g.line_at = Some(now);
        g.at_start = Held::now(&f);
        g.peak = f.used;
        GIVING_BACK.store(true, Relaxed);
        URGENT.store(true, Relaxed);
        crate::texheap::give_back(true);
        if crate::texheap::keep_empty_asked() {
            crate::texheap::keep_empty(crate::texheap::keep_empty_ceiling(f.target().saturating_sub(f.used)));
        }
        let spares = crate::heaps::let_go_card_spares();
        g.spares = spares;
        tracing::warn!(
            used_mb = mb(f.used),
            budget_mb = mb(f.budget),
            "card memory: give-back mode begins ({switch}): over the {}{} by {} MB for {} s; goal {} MB (the \
             target {} MB less {} MB the system moved off the card); {} MB of empty placed-buffer heaps let go; the \
             streamed textures' heaps compacted at speed, kept textures held small, no copies of title memory on the card, \
             texture levels only after {} s; {}",
            if small { "target" } else { "budget, and the target" },
            if moved > 0 { " less what was moved" } else { "" },
            mb(f.used - goal),
            PRESSURE_AFTER_SMALL.as_secs(),
            mb(goal),
            mb(f.target()),
            mb(moved),
            mb(spares),
            GIVE_BACK_FIRST.as_secs(),
            detail(&f)
        );
        return;
    };
    g.peak = g.peak.max(f.used);
    // The idle step of a card that is not small ends after [`IDLE_MOST`]
    // over the goal: what was idle is given by then, the rest of the use is
    // not the layer's to give, and the mode's cost (no copy of title memory
    // on the card, kept textures small, compaction's copies) is not paid
    // for the rest of the run. [`pressure`]'s steps go on as without it.
    if !small && over && began.elapsed() >= IDLE_MOST {
        g.began = None;
        g.under_since = None;
        GIVING_BACK.store(false, Relaxed);
        URGENT.store(false, Relaxed);
        IDLE_ENDED.store(now_ms().max(1), Relaxed);
        crate::texheap::give_back(false);
        let held = Held::now(&f);
        tracing::warn!(
            used_mb = mb(f.used),
            budget_mb = mb(f.budget),
            "card memory: the idle step ends after {} s with the use still {} MB over the target (LARP_PRESSURE_IDLE): \
             what the layer held idle is given back ({} MB under the start's {} MB; since the start: {}); the rest is \
             the scene's, and the step rests for {} s; {}",
            began.elapsed().as_secs(),
            mb(f.used - goal),
            (g.at_start.used as i64 - f.used as i64) >> 20,
            mb(g.at_start.used),
            g.at_start.change(&held),
            IDLE_REST.as_secs(),
            crate::texevents::compact::summary()
        );
        return;
    }
    URGENT.store(over, Relaxed);
    if over {
        g.under_since = None;
        if g.back_said {
            // Over again: said once more when it is back.
            g.back_said = false;
            tracing::info!(
                "card memory: give-back mode: over the goal again ({} MB of {} MB), {} s in",
                mb(f.used),
                mb(goal),
                began.elapsed().as_secs()
            );
        }
        if g.line_at.is_none_or(|t| t.elapsed() >= GIVE_BACK_LINE) {
            g.line_at = Some(now);
            let held = Held::now(&f);
            tracing::info!(
                "card memory: giving back, {} s in: local {} MB, goal {} MB ({} MB to go), the most {} MB; since the \
                 start: {}; {}",
                began.elapsed().as_secs(),
                mb(f.used),
                mb(goal),
                mb(f.used - goal),
                mb(g.peak),
                g.at_start.change(&held),
                crate::texevents::compact::summary()
            );
        }
        return;
    }
    if !g.back_said {
        g.back_said = true;
        let held = Held::now(&f);
        tracing::warn!(
            used_mb = mb(f.used),
            budget_mb = mb(f.budget),
            "card memory: back under the budget after {:.1} s of give-back mode: local {} MB, goal {} MB, target {} MB, \
             budget {} MB; {} MB under the most ({} MB), {} MB under the start ({} MB, of it {} MB of empty heaps let \
             go at once); since the start: {}; {}",
            began.elapsed().as_secs_f32(),
            mb(f.used),
            mb(goal),
            mb(f.target()),
            mb(f.budget),
            mb(g.peak.saturating_sub(f.used)),
            mb(g.peak),
            (g.at_start.used as i64 - f.used as i64) >> 20,
            mb(g.at_start.used),
            mb(g.spares),
            g.at_start.change(&held),
            crate::texevents::compact::summary()
        );
    }
    let under = *g.under_since.get_or_insert(now);
    if under.elapsed() >= GIVE_BACK_UNDER && f.used <= f.target() {
        g.began = None;
        g.under_since = None;
        GIVING_BACK.store(false, Relaxed);
        URGENT.store(false, Relaxed);
        crate::texheap::give_back(false);
        tracing::info!(
            "card memory: give-back mode ends: under the target for {} s ({} s in all); local {} MB of a budget of {} MB",
            GIVE_BACK_UNDER.as_secs(),
            began.elapsed().as_secs(),
            mb(f.used),
            mb(f.budget)
        );
    }
}

/// `LARP_PRESSURE_IDLE=1` (off by default): the idle step of a card that is
/// not small ([`SMALL_CARD`]), a 12 GB one above all.
///
/// A tester's RTX 4070 Ti (12 GB, a budget of about 10.5 GB, build 53,
/// 12-16) stood over its budget in 431 of 582 ten-second spans of a
/// 98-minute play that ended with the device removed, with two texture
/// levels taken for it and frame generation switched off. Through all of
/// it the layer's own heaps on the card held 1.2 to 2.7 GB free (0.4 to
/// 1.2 GB of it in the streamed textures' heaps, the rest in the placed
/// buffers'): part-filled heaps, which [`crate::spilltrim`] does not
/// touch (it lets empty ones go: 512 MB in the whole play), with the
/// compaction that empties them off on a card over 10 GB
/// (`crate::texevents::compact`). The card was over by 0 to 0.7 GB.
///
/// With the switch such a card over its budget for
/// [`PRESSURE_AFTER_SMALL`] runs give-back mode ([`give_back`]) as a small
/// card does, until the use stayed under the target for
/// [`GIVE_BACK_UNDER`]: empty heaps and spares go, the streamed textures'
/// heaps are compacted at speed and each let go as it empties, kept
/// textures are held small, no copy of title memory is made on the card.
/// The texture levels wait [`GIVE_BACK_FIRST`] for it: what is idle goes
/// before what shows. Unlike the small card's mode it ends after
/// [`IDLE_MOST`] if the use is still over the target, and rests
/// [`IDLE_REST`] before it may begin again.
pub(crate) fn pressure_idle_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_PRESSURE_IDLE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "card memory: idle step on (LARP_PRESSURE_IDLE=1): a card with a budget of {} MB or more, over it for \
                 {} s, gives back what the layer holds idle (empty heaps, spares, the streamed textures' heaps \
                 compacted, kept textures small) before a texture level more is taken; for {} s at most, then a rest \
                 of {} s",
                SMALL_CARD >> 20,
                PRESSURE_AFTER_SMALL.as_secs(),
                IDLE_MOST.as_secs(),
                IDLE_REST.as_secs()
            );
        }
        on
    });
    *ON
}

/// The longest the idle step runs with the use still over the target
/// ([`pressure_idle_on`]), and its rest before it may begin again.
const IDLE_MOST: Duration = Duration::from_secs(45);
const IDLE_REST: Duration = Duration::from_secs(120);
/// When the idle step last ended over the target, by [`now_ms`]; 0: never.
static IDLE_ENDED: AtomicU64 = AtomicU64::new(0);

/// Whether the idle step rests at `now` ([`now_ms`]).
fn idle_rests(now: u64) -> bool {
    idle_rests_at(now, IDLE_ENDED.load(Relaxed))
}

/// [`idle_rests`] of a step that ended over the target at `ended` (0: none
/// did).
fn idle_rests_at(now: u64, ended: u64) -> bool {
    ended != 0 && now.saturating_sub(ended) < IDLE_REST.as_millis() as u64
}

/// Whether give-back mode began less than [`GIVE_BACK_FIRST`] ago: the
/// streamed textures' levels wait.
fn give_back_young() -> bool {
    giving_back()
        && GIVE_BACK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .began
            .is_some_and(|b| b.elapsed() < GIVE_BACK_FIRST)
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// The texture detail the player asked for (`larp_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/larp` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// Levels taken off because the card stayed over its budget
/// ([`pressure`]), 0 to [`MOST_PRESSURE_DROP`].
static PRESSURE_DROP: AtomicU64 = AtomicU64::new(0);
/// The most [`PRESSURE_DROP`] and the levels in all go: band 0 (the
/// coarsest of four) stays.
const MOST_PRESSURE_DROP: u32 = 3;
/// How long the use stays over the budget before a level more is taken.
const PRESSURE_AFTER: Duration = Duration::from_secs(4);
/// As [`PRESSURE_AFTER`] on a card under [`SMALL_CARD`], where the use is
/// held under the target instead of the budget.
const PRESSURE_AFTER_SMALL: Duration = Duration::from_secs(2);
/// When the use went over the budget, while it stays there.
static OVER_SINCE: Mutex<Option<Instant>> = Mutex::new(None);

/// The card stayed over its budget for [`PRESSURE_AFTER`]: the system
/// moves resources out to the PC's memory, every frame reads them over the
/// bus, and the title stays slow for the rest of the scene. A tester's
/// 8 GB laptop went to 5 fps entering the club and stayed there (12-09).
/// The streamed textures are asked a level lower, up to three in all;
/// `LARP_PRESSURE_DROP=0` leaves them. They stay lower to the end of the
/// run unless `LARP_PRESSURE_BACK=1` ([`PressureBack`]).
fn pressure(f: Figures) {
    static OFF: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_PRESSURE_DROP").is_ok_and(|v| v.trim() == "0"));
    if *OFF {
        return;
    }
    // On a card under [`SMALL_CARD`] the levels go as the use passes the
    // target, before the budget: a tester's 8 GB laptop on build 27 held
    // 6.4-6.5 GB of a 6.6 GB budget for 18 minutes, then went over it in
    // one load and the card took 130 ms a frame within 5 s, before 4 s over
    // the budget had passed (12-10).
    let small = small_of(f);
    let (limit, after, over) =
        if small { (f.target(), PRESSURE_AFTER_SMALL, "target") } else { (f.budget, PRESSURE_AFTER, "budget") };
    let mut since = OVER_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // A frame reset's peak is its old and new targets at once, not the
    // scene's demand ([`frame_reset`]): the time over starts after it
    // ([`steps_wait`]: after its first seconds, not after its window).
    if f.used <= limit || steps_wait(reset_holds_steps(), reset_window(), reset_recent(now_ms())) {
        *since = None;
        return;
    }
    let at = *since.get_or_insert_with(Instant::now);
    if at.elapsed() < after {
        return;
    }
    // The card was over for a step's time, whatever the step is: a return
    // of a level a moment ago did not hold ([`PressureBack`]).
    PRESSURE_BACK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).over(now_ms());
    // Frame generation's step (`LARP_PRESSURE_FG=0` keeps it as set): its
    // targets take 0.3-0.7 GB of the card outside the layer's pools (b28 at
    // 4x: 1,834 MB against 840-1,150 without). A tester's RTX 5050 laptop
    // (8 GB) at 3x went from 37 to 160-220 ms a frame for the rest of the
    // run once the system moved the game's memory off the card (build 29,
    // 12-10). Down to one generated frame, then off, a step each time the
    // card stays over for `after` again. On a small card it goes before the
    // streamed textures' levels (STUTTER.md fix 2); on a large one it goes
    // once they are at their lowest. This off gives its resources back on
    // both (`crate::streamline` `keep_when_off`).
    //
    // That was the rule to 12-18 (`LARP_PRESSURE_FG=1`). A 16 GB tester's
    // frame generation went off twice in one session, the tester turning it
    // back on between (build 59): the player's frame generation is theirs
    // (owner 12-18). By default ([`FgStep::SmallTo2x`]) a card of
    // [`SMALL_CARD`] or more keeps it as set; a smaller one goes down to one
    // generated frame at most and is never switched off.
    // `LARP_PRESSURE_FG=0`: never touched.
    static FG_STEP: std::sync::LazyLock<FgStep> =
        std::sync::LazyLock::new(|| fg_step_of(std::env::var("LARP_PRESSURE_FG").ok().as_deref()));
    // With `LARP_STREAM_PRESSURE=1` the card past its target thins by distance
    // ([`Pressure`]), to [`CARD_OVER_MOST`] at most: that is its lowest.
    let lowest = texture_drop() >= MOST_PRESSURE_DROP || (stream_pressure_on() && pressure_level() >= CARD_OVER_MOST);
    let generated = crate::dlssfg::generated_each();
    if let Some(to) = fg_step_to(*FG_STEP, small, lowest, generated) {
        if to == 0 {
            // This off gives frame generation's resources back on any card
            // (`crate::streamline` `keep_when_off`): nothing here asks for
            // it again.
            crate::dlssfg::ask_off_for_memory();
        } else {
            crate::dlssfg::ask(to);
        }
        *since = Some(Instant::now());
        tracing::warn!(
            used_mb = f.used >> 20,
            budget_mb = f.budget >> 20,
            "card memory: over the {over} for {} s{}; frame generation {} (LARP_PRESSURE_FG=0 keeps it); {}",
            after.as_secs(),
            if lowest { " with the streamed textures at their lowest level" } else { "" },
            if to == 1 { "down to one generated frame (2x)" } else { "switched off" },
            detail(&f)
        );
        return;
    }
    if lowest {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                used_mb = f.used >> 20,
                budget_mb = f.budget >> 20,
                "card memory: over the {over} for {} s with the streamed textures at their lowest level: nothing more \
                 to take off (said once); {}",
                after.as_secs(),
                detail(&f)
            );
        }
        return;
    }
    // Give-back mode first ([`give_back`]): the levels wait while it is
    // young, then go as before if the use is still over.
    if give_back_young() {
        return;
    }
    // The streaming pressure by distance does this work (`LARP_STREAM_PRESSURE=1`).
    if stream_pressure_on() {
        return;
    }
    let level = PRESSURE_DROP.fetch_add(1, Relaxed) + 1;
    *since = Some(Instant::now());
    tracing::warn!(
        used_mb = f.used >> 20,
        budget_mb = f.budget >> 20,
        "card memory: over the {over} for {} s; streamed textures {level} level(s) more below (LARP_PRESSURE_DROP=0 keeps them), \
         {}; {}",
        after.as_secs(),
        if pressure_back_on() {
            "until the use stays under the target for a calm (LARP_PRESSURE_BACK=1)"
        } else {
            "to the end of the run (LARP_PRESSURE_BACK=1: until the use stays under the target for a calm)"
        },
        detail(&f)
    );
}

/// What [`pressure`] does to frame generation (`LARP_PRESSURE_FG`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FgStep {
    /// `0`: never touched.
    Never,
    /// Unset (the default from 12-18): a card under [`SMALL_CARD`] goes down
    /// to one generated frame at most, never off; a larger one keeps it.
    SmallTo2x,
    /// `1`: the rule before 12-18: down to one generated frame, then off, on a
    /// small card first and on a large one once the streamed textures are at
    /// their lowest.
    Old,
}

fn fg_step_of(v: Option<&str>) -> FgStep {
    match v.map(str::trim) {
        Some("0") => FgStep::Never,
        Some("1") => FgStep::Old,
        _ => FgStep::SmallTo2x,
    }
}

/// The frames generated [`pressure`] asks for now (0: off), or `None` to
/// leave frame generation as it is; `generated` is what it generates now.
fn fg_step_to(step: FgStep, small: bool, lowest: bool, generated: u32) -> Option<u32> {
    match step {
        _ if generated == 0 => None,
        FgStep::Never => None,
        FgStep::SmallTo2x => (small && generated > 1).then_some(1),
        FgStep::Old => (small || lowest).then_some(if generated > 1 { 1 } else { 0 }),
    }
}

/// The return of the levels [`pressure`] took: `LARP_PRESSURE_BACK=1`, off
/// by default.
///
/// [`pressure`] takes a level each time the card stays over its limit and
/// none comes back: one bad moment (a load, a scene, another program on the
/// card) leaves every streamed texture coarser for the rest of the run,
/// however much room the card has after. It is the fault [`NoRoom`] had,
/// with the same answer:
/// - a level goes back when no step was due for a calm of
///   [`PRESSURE_CALM_MS`] in which every look found the use
///   [`PRESSURE_BACK_ROOM`] under the target ([`pressure_back_look`]), one
///   level a calm;
/// - the card over its limit for a step's time within
///   [`PRESSURE_BOUNCE_MS`] of a return doubles the calm asked for, and
///   after [`PRESSURE_MOST_BOUNCES`] such returns the levels stay for the
///   run, as they do without the switch.
///
/// Off by default: a return is the picture's gain and may be the speed's
/// loss (the card over its limit again is frames read over the bus until
/// the next step), and no play has shown how often a card has the room.
/// `crate::texwatch`'s line counts the seconds a return had room, with the
/// switch off too. Frame generation's steps are not returned: its off gave
/// its resources back, and asking for it again is the player's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PressureBack {
    /// The last time the card was over its limit for a step's time, in ms.
    over: u64,
    /// Every look since found room, in ms; none: the last did not.
    room_since: Option<u64>,
    /// The last return of a level not yet judged, in ms.
    returned: Option<u64>,
    /// Returns undone by the card over its limit soon after.
    bounces: u32,
    /// Levels given back since the start.
    returns: u32,
}

/// The calm before a level goes back ([`PressureBack`]), doubled by each
/// bounce: twice [`NoRoom`]'s, as what was measured here is the card over
/// its limit for seconds, not a warning.
const PRESSURE_CALM_MS: u64 = 60_000;
/// The card over its limit this soon after a return is a bounce.
const PRESSURE_BOUNCE_MS: u64 = 300_000;
/// Past this many bounces the levels stay for the run.
const PRESSURE_MOST_BOUNCES: u32 = 2;
/// How far under the target the use is for a level to go back: a level of
/// every streamed texture is the title's to stream again, 0.3 to 0.5 GB by
/// the one play that shows it (the 16 GB card's [`NoRoom`] names, at 1440
/// lines of output; not measured on a small card). A return that fills the
/// card again is a bounce.
pub(crate) const PRESSURE_BACK_ROOM: u64 = 512 << 20;

impl PressureBack {
    const NEW: PressureBack = PressureBack { over: 0, room_since: None, returned: None, bounces: 0, returns: 0 };

    /// The card was over its limit for a step's time at `now` (ms).
    pub(crate) fn over(&mut self, now: u64) {
        self.over = now;
        self.room_since = None;
        // Once for a return: the card over for long is here at every look.
        if self.returned.take().is_some_and(|at| now.saturating_sub(at) <= PRESSURE_BOUNCE_MS) {
            self.bounces += 1;
        }
    }

    /// A look at the card at `now` (ms) with `levels` taken by
    /// [`pressure`]; `room`: the use is [`PRESSURE_BACK_ROOM`] under the
    /// target. True: one level goes back now.
    pub(crate) fn look(&mut self, now: u64, room: bool, levels: u32) -> bool {
        if levels == 0 || self.for_the_run() {
            return false;
        }
        if !room {
            self.room_since = None;
            return false;
        }
        let since = *self.room_since.get_or_insert(now);
        let calm = PRESSURE_CALM_MS << self.bounces;
        if now.saturating_sub(since) < calm || now.saturating_sub(self.over) < calm {
            return false;
        }
        // The next level waits for a calm of its own, from here.
        self.room_since = Some(now);
        self.returned = Some(now);
        self.returns += 1;
        true
    }

    /// The returns were undone too often: the levels stay.
    pub(crate) fn for_the_run(&self) -> bool {
        self.bounces > PRESSURE_MOST_BOUNCES
    }
}

static PRESSURE_BACK: Mutex<PressureBack> = Mutex::new(PressureBack::NEW);

/// `LARP_PRESSURE_BACK=1` ([`PressureBack`]).
fn pressure_back_on() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_PRESSURE_BACK").is_ok_and(|v| v.trim() == "1"));
    *ON
}

/// Each look at the card: a level [`pressure`] took goes back when the card
/// has had room for a calm ([`PressureBack`]).
fn pressure_back_look(f: Figures) {
    let levels = PRESSURE_DROP.load(Relaxed) as u32;
    if levels == 0 || !pressure_back_on() {
        return;
    }
    let room = f.used.saturating_add(PRESSURE_BACK_ROOM) <= f.target();
    let (back, state) = {
        let mut s = PRESSURE_BACK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let back = s.look(now_ms(), room, levels);
        if back {
            // Under the lock: [`pressure`] takes its levels on this thread's
            // looks too, but nothing says it always will.
            let _ = PRESSURE_DROP.fetch_update(Relaxed, Relaxed, |v| v.checked_sub(1));
        }
        (back, *s)
    };
    if !back {
        return;
    }
    tracing::info!(
        "card memory: the card was not over its limit for {} s and the use stayed {} MB under the target: one of the {levels} \
         texture level(s) taken for a card over its limit is back (LARP_PRESSURE_BACK=1; local {} MB of a budget of {} MB, \
         target {}); the card over its limit within {} s takes a level again and asks for a longer calm{}",
        (PRESSURE_CALM_MS << state.bounces) / 1000,
        PRESSURE_BACK_ROOM >> 20,
        f.used >> 20,
        f.budget >> 20,
        f.target() >> 20,
        PRESSURE_BOUNCE_MS / 1000,
        if state.bounces == PRESSURE_MOST_BOUNCES { ", and then the levels stay for the run" } else { "" },
    );
}

/// What the over-target lines say besides (STUTTER.md log line 4): the
/// card's own memory in use and the budget, the PC's shared in use, the
/// free space in the layer's heaps (the streamed textures' and the rest,
/// placed buffers'), what is on the card outside the layer's pools, and
/// frame generation's state.
fn detail(f: &Figures) -> String {
    use crate::hostmem::Place;
    let mb = |b: u64| b >> 20;
    let a = crate::hostmem::now();
    let ours = a.total(Place::Card);
    let free = a.free[Place::Card as usize];
    let generated = crate::dlssfg::generated_each();
    let fg = if generated > 0 {
        format!("on, {} generated to each frame", generated)
    } else {
        match crate::streamline::dlssg_kept_when_off() {
            Some(true) => "off, its resources kept".to_owned(),
            Some(false) => "off, its resources given back".to_owned(),
            None => "off".to_owned(),
        }
    };
    format!(
        "local {} MB of a budget of {} MB (target {}), non-local {} MB; free in the layer's heaps {} MB (streamed \
         textures' {}, placed buffers' {}); outside the layer's pools {} MB; frame generation {fg}",
        mb(f.used),
        mb(f.budget),
        mb(f.target()),
        mb(f.shared),
        mb(free),
        mb(a.streamed_free),
        mb(free.saturating_sub(a.streamed_free)),
        (f.used as i64 - ours as i64) / (1 << 20),
    )
}

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    let pressure = PRESSURE_DROP.load(Relaxed) as u32;
    (texture_drop_asked() + pressure).min(MOST_PRESSURE_DROP)
}

/// [`texture_drop`] without what [`pressure`] took.
fn texture_drop_asked() -> u32 {
    let asked = TEXTURE_DROP.load(Relaxed) as u32;
    // Frame generation's own textures (DLSS's about 1 GB at 1080p) on a
    // card under [`SMALL_CARD`]: a level more, so the title's streamed
    // textures make room. A tester's RTX 5050 laptop (8 GB, a level down
    // already) at 95 % of its memory went from 30 to 16 fps with DLSS
    // frame generation on, with freezes of 1.7 and 6 s (12-08).
    //
    // On any card, the same level while Streamline says frame generation
    // has no room ([`NoRoom`]: taken and given back there, with its lines).
    let small = SMALL.load(Relaxed);
    if level_for_generated(asked, crate::dlssfg::generated_each(), small, NO_ROOM.load(Relaxed)) {
        if small && !FG_DROP_SAID.swap(true, Relaxed) {
            tracing::info!(
                "card memory: streamed textures a level more below while frames are generated on a card under {} MB",
                SMALL_CARD >> 20
            );
        }
        return asked + 1;
    }
    asked
}

/// Whether frames generated take a level more ([`texture_drop_asked`]): with
/// `asked` levels of the player's below the most, `generated` frames to
/// each, on a `small` card or with Streamline's warning holding (`no_room`).
fn level_for_generated(asked: u32, generated: u32, small: bool, no_room: bool) -> bool {
    asked < MOST_TEXTURE_DROP && generated > 0 && (small || no_room)
}

/// The levels below the title's choice now, by what took them
/// (`crate::texwatch`'s line).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Levels {
    /// The player's texture detail ([`ask_texture_drop`]).
    pub(crate) player: u32,
    /// Frames generated on a card under [`SMALL_CARD`].
    pub(crate) generated_small: u32,
    /// Streamline's warning ([`NoRoom`]), on a card that is not small.
    pub(crate) no_room: u32,
    /// The card over its limit ([`pressure`]).
    pub(crate) pressure: u32,
    /// What every band loses ([`texture_drop`]): their sum, at most
    /// [`MOST_PRESSURE_DROP`].
    pub(crate) all: u32,
    /// The streaming pressure by distance ([`pressure_level`]), which
    /// thins far bands beside (`LARP_STREAM_PRESSURE=1`).
    pub(crate) by_distance: u32,
}

/// [`Levels`] of these: the player's levels, frames generated to each,
/// whether the card is small, whether Streamline's warning holds, the
/// levels [`pressure`] took and the streaming pressure's level.
fn levels_of(asked: u32, generated: u32, small: bool, no_room: bool, pressure: u32, by_distance: u32) -> Levels {
    let extra = level_for_generated(asked, generated, small, no_room);
    let generated_small = u32::from(extra && small);
    let no_room = u32::from(extra && !small);
    Levels {
        player: asked,
        generated_small,
        no_room,
        pressure,
        all: (asked + generated_small + no_room + pressure).min(MOST_PRESSURE_DROP),
        by_distance,
    }
}

/// The levels below the title's choice now ([`Levels`]).
pub(crate) fn levels() -> Levels {
    levels_of(
        TEXTURE_DROP.load(Relaxed) as u32,
        crate::dlssfg::generated_each(),
        SMALL.load(Relaxed),
        NO_ROOM.load(Relaxed),
        PRESSURE_DROP.load(Relaxed) as u32,
        if stream_pressure_on() { pressure_level() } else { 0 },
    )
}

/// For `crate::texwatch`'s line, since the start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WatchCounts {
    /// Streamline's warnings of no room, every one ([`out_of_card_memory`]).
    pub(crate) warnings: u64,
    /// Those that took nothing, as at a moment that is not the scene's.
    pub(crate) passed: u64,
    /// The returns of the level taken for the warning that a warning undid
    /// ([`NoRoom`]), and whether the level now stays for the run.
    pub(crate) bounces: u32,
    pub(crate) stays: bool,
    /// The frame resets whose window stayed open past [`RESET_GRACE`].
    pub(crate) resets_held: u64,
    /// [`PressureBack`]: whether its switch is on, the levels given back,
    /// the returns undone and whether the levels now stay for the run.
    pub(crate) back_on: bool,
    pub(crate) back: u32,
    pub(crate) back_bounces: u32,
    pub(crate) back_stays: bool,
}

/// [`WatchCounts`] now.
pub(crate) fn watch_counts() -> WatchCounts {
    let s = *NO_ROOM_STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let b = *PRESSURE_BACK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    WatchCounts {
        warnings: NO_ROOM_WARNINGS.load(Relaxed),
        passed: NO_ROOM_PASSED.load(Relaxed),
        bounces: s.bounces,
        stays: s.for_the_run(),
        resets_held: RESET_HELD_PAST.load(Relaxed),
        back_on: pressure_back_on(),
        back: b.returns,
        back_bounces: b.bounces,
        back_stays: b.for_the_run(),
    }
}

/// `LARP_STREAM_PRESSURE=1` (off by default until a run on a small card checks
/// the picture): the streaming pressure of larpcity/larp #5690, beside our
/// own. It is stepped every frame ([`pressure_tick`], from `crate::frame`),
/// driven by the pager's refusals ([`crate::pager::pressure_sample`]) as well
/// as the card past its target, and thins by distance ([`band_drop`]): the far
/// bands first, the nearest last. The card past its target alone stops at
/// level [`CARD_OVER_MOST`]. With it on, the target leaves a thirty-second of
/// the budget (at least 160 MB), not a sixteenth (at least 256 MB), and
/// [`pressure`]'s uniform levels no longer rise: this does their work (its
/// frame generation steps stay). Cards with room stay at level 0.
///
/// Ported from larpcity/larp #5690 (f5fb9e26, Székely Dániel), GPL-3.0.
pub(crate) fn stream_pressure_on() -> bool {
    #[cfg(test)]
    if let Some(on) = STREAM_PRESSURE_FOR_TEST.with(std::cell::Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_STREAM_PRESSURE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "card memory: streaming pressure by distance on (LARP_STREAM_PRESSURE=1): stepped every frame by the \
                 pool's refusals and the card past its target, far bands thinned first"
            );
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    /// [`stream_pressure_on`] for the tests on this thread.
    static STREAM_PRESSURE_FOR_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The levels below the title's choice for a texture the title put in `band`
/// (0 the coarsest, 3 the finest and nearest): the player's texture detail
/// and our own pressure's ([`texture_drop`]), or the streaming pressure's by
/// distance ([`Pressure`], with `LARP_STREAM_PRESSURE=1`) where that asks for
/// more. Called at every band the title chooses; the pressure is stepped by
/// the frame ([`pressure_tick`]), not here: the title chooses bands only when
/// it looks at a texture again, which may be seldom.
pub fn band_drop(band: u32) -> u32 {
    let all = texture_drop();
    let drop = if stream_pressure_on() {
        BAND_CALLS.fetch_add(1, Relaxed);
        all.max(adaptive_drop(PRESSURE_LEVEL.load(Relaxed) as u32, band))
    } else {
        all
    };
    count_band(band, drop);
    drop
}

/// The bands the title chose since the start, 0 (the coarsest) to 3, and
/// those of them the layer lowered ([`band_drop`]): for `crate::texwatch`'s
/// line, which says what the title's streamer asks for at a render size
/// and how much of it the layer took off.
static BANDS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// [`BANDS`]' place for the bands lowered.
const BANDS_LOWERED: usize = 4;

thread_local! {
    /// [`BANDS`] of this thread not yet added to it, and how many.
    static BANDS_HERE: std::cell::Cell<([u32; 5], u32)> = const { std::cell::Cell::new(([0; 5], 0)) };
}

/// How many bands a thread counts before it adds them to [`BANDS`]: the
/// title chooses thousands a frame, on its streaming threads, and one
/// shared counter written at each would be a cache line passed between
/// them.
const BANDS_BATCH: u32 = 64;

/// Counts a band the title chose and whether `drop` lowered it.
fn count_band(band: u32, drop: u32) {
    BANDS_HERE.with(|here| {
        let (mut bands, mut n) = here.get();
        bands[band.min(3) as usize] += 1;
        bands[BANDS_LOWERED] += u32::from(drop > 0 && band > 0);
        n += 1;
        if n >= BANDS_BATCH {
            for (total, b) in BANDS.iter().zip(bands) {
                total.fetch_add(u64::from(b), Relaxed);
            }
            (bands, n) = ([0; 5], 0);
        }
        here.set((bands, n));
    });
}

/// [`BANDS`]: the bands chosen since the start (0 to 3) and those lowered.
/// A thread's last few (under [`BANDS_BATCH`]) are not in it yet.
pub(crate) fn bands() -> [u64; 5] {
    std::array::from_fn(|i| BANDS[i].load(Relaxed))
}

/// Bands chosen since the start, for the pressure's periodic line.
static BAND_CALLS: AtomicU64 = AtomicU64::new(0);

/// The levels the streaming pressure `level` takes off a texture in `band`:
/// the farthest bands first, the nearest last, so what is in front of the
/// camera keeps its detail longest.
///
/// | level | bands 0-1 (far) | band 2 | band 3 (near) |
/// |-------|-----------------|--------|---------------|
/// | 0     | 0               | 0      | 0             |
/// | 1     | 1               | 0      | 0             |
/// | 2     | 1               | 1      | 0             |
/// | 3     | 2               | 1      | 1             |
/// | 4     | 2               | 2      | 2             |
pub(crate) fn adaptive_drop(level: u32, band: u32) -> u32 {
    let far = band <= 1;
    match level {
        0 => 0,
        1 => u32::from(far),
        2 => u32::from(band <= 2),
        3 => 1 + u32::from(far),
        _ => MOST_TEXTURE_DROP,
    }
}

/// The streaming pressure: how far the streamed textures are thinned below
/// the title's choice, by distance ([`adaptive_drop`]).
///
/// Stepped once a frame: up one level after [`RAISE_FRAMES`] frames in a row
/// with refusals at the pool's budget or the card's use past its target; down
/// one after a calm of [`LOWER_FRAMES`] frames (no refusals, the pool under
/// nine tenths of its budget, the card under its target), the calm asked for
/// doubling each time a lowering is undone soon after ([`BOUNCE_FRAMES`]), up
/// to [`MOST_BOUNCES`] doublings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressure {
    pub(crate) level: u32,
    /// Frames in a row under pressure, and calm.
    hot: u32,
    calm: u32,
    /// Lowerings undone soon after, which lengthen the calm asked for.
    bounces: u32,
    /// Frames since the last lowering (saturating).
    since_lower: u32,
}

/// One frame's figures for [`Pressure::step`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    /// Hand-outs refused at the pool's budget or for room since the last step.
    pub(crate) refused: u64,
    /// The pool's use in thousandths of its budget.
    pub(crate) pool_milli: u64,
    /// The card's use is past the layer's target.
    pub(crate) card_over: bool,
}

pub(crate) const MOST_PRESSURE: u32 = 4;
/// The most the card past its target raises the pressure to (far and middle
/// bands thinned, the nearest whole).
const CARD_OVER_MOST: u32 = 2;
const RAISE_FRAMES: u32 = 8;
const LOWER_FRAMES: u32 = 450;
const BOUNCE_FRAMES: u32 = 300;
const MOST_BOUNCES: u32 = 3;

impl Default for Pressure {
    fn default() -> Self {
        Self::NEW
    }
}

impl Pressure {
    /// At level 0, with no lowering behind it.
    const NEW: Pressure = Pressure { level: 0, hot: 0, calm: 0, bounces: 0, since_lower: u32::MAX };

    /// Steps by one frame's figures; the new level if it changed.
    pub(crate) fn step(&mut self, s: Sample) -> Option<u32> {
        self.since_lower = self.since_lower.saturating_add(1);
        // The card past its target raises only to CARD_OVER_MOST and holds
        // there: much of its use is no streamed texture's (the runtime's, the
        // title's targets and geometry), and thinning the near ones for it
        // would leave them blurred for good. Refusals raise to the top.
        let card_pressed = s.card_over && self.level < CARD_OVER_MOST;
        let pressed = s.refused > 0 || card_pressed;
        if pressed {
            self.calm = 0;
            self.hot += 1;
            if self.hot >= RAISE_FRAMES && self.level < MOST_PRESSURE {
                self.hot = 0;
                if self.since_lower <= BOUNCE_FRAMES {
                    self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
                }
                self.level += 1;
                return Some(self.level);
            }
            return None;
        }
        self.hot = 0;
        if s.pool_milli >= 900 || (s.card_over && self.level <= CARD_OVER_MOST) {
            // Full but taking what it asks: hold.
            self.calm = 0;
            return None;
        }
        self.calm += 1;
        if self.level > 0 && self.calm >= LOWER_FRAMES << self.bounces {
            self.calm = 0;
            self.level -= 1;
            self.since_lower = 0;
            if self.level == 0 {
                self.bounces = self.bounces.saturating_sub(1);
            }
            return Some(self.level);
        }
        None
    }
}

/// [`Pressure::level`], read at every band.
static PRESSURE_LEVEL: AtomicU64 = AtomicU64::new(0);
/// The frame the pressure was last stepped in.
static PRESSURE_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
/// The pressure and the refusal count at its last step.
static STREAM_PRESSURE: Mutex<(Pressure, u64)> = Mutex::new((Pressure::NEW, 0));

/// Steps the streaming pressure once for the title's frame `frame`; called as
/// the frame begins (`crate::frame`). Nothing without `LARP_STREAM_PRESSURE=1`;
/// a second call for the same frame does nothing.
pub(crate) fn pressure_tick(frame: u64) {
    if !stream_pressure_on() {
        return;
    }
    let last = PRESSURE_FRAME.load(Relaxed);
    if last == frame || PRESSURE_FRAME.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let Some((refused_total, used, budget)) = crate::pager::pressure_sample() else { return };
    let Ok(mut g) = STREAM_PRESSURE.try_lock() else { return };
    let (p, seen) = &mut *g;
    let refused = refused_total.saturating_sub(*seen);
    *seen = refused_total;
    let card_over = figures().is_some_and(|f| f.used > f.target());
    let pool_milli = if budget == 0 { 0 } else { (u128::from(used) * 1000 / u128::from(budget)) as u64 };
    if frame % 600 == 0 {
        tracing::debug!(
            level = p.level,
            pool_mb = used >> 20,
            budget_mb = budget >> 20,
            refused,
            card_over,
            bands = BAND_CALLS.load(Relaxed),
            "streaming pressure"
        );
    }
    if let Some(level) = p.step(Sample { refused, pool_milli, card_over }) {
        PRESSURE_LEVEL.store(u64::from(level), Relaxed);
        tracing::info!(
            level,
            pool_mb = used >> 20,
            budget_mb = budget >> 20,
            refused,
            card_over,
            "streaming pressure: far streamed textures thinned to level {level} of {MOST_PRESSURE} (0: as the title \
             chooses); the nearest keep their detail longest"
        );
    }
}

/// The streaming pressure's level now, for the menu and the panel.
pub fn pressure_level() -> u32 {
    PRESSURE_LEVEL.load(Relaxed) as u32
}

/// The system's budget under which frame generation takes a texture level
/// more ([`texture_drop`]): 8 GB cards and laptops' (a 12 GB card's budget
/// is about 11.5 GB).
pub(crate) const SMALL_CARD: u64 = 10 << 30;

/// `LARP_EMULATE_CARD_MB=<n>` (a test switch): the system's budget is taken
/// as n MB where it is larger, so that a large card's run budgets, drops
/// levels and sizes the texture heaps as a card of that budget does (an
/// 8 GB laptop's is about 7142: `LARP_EMULATE_CARD_MB=7142`). Unlike
/// `--card-budget` it makes the card a small one ([`SMALL_CARD`]). The
/// card's use stays the real card's: nothing is moved out to the PC's
/// memory here, so frame times are not an 8 GB card's. Said once.
fn emulated() -> Option<u64> {
    static MB: std::sync::LazyLock<Option<u64>> = std::sync::LazyLock::new(|| {
        let mb = std::env::var("LARP_EMULATE_CARD_MB").ok()?.trim().parse::<u64>().ok().filter(|&mb| mb >= 1024)?;
        tracing::info!(
            "card memory: LARP_EMULATE_CARD_MB={mb}: the system's budget is taken as {mb} MB where it is larger (a test of a smaller card; the card's use is still this card's)"
        );
        Some(mb << 20)
    });
    *MB
}

/// `LARP_EMULATE_CARD_EXTRA_MB=<n>` (a test switch, with [`emulated`]): n MB
/// added to the card's use as the layer reads it, so that a short bench run
/// stands where a long play stood. A tester's 12 GB card held 1.5-2 GB more
/// after 98 minutes than at 10 (build 53, 12-16): the layer's free heap
/// space, texture objects, geometry and what no pool names grew. Only the
/// layer's steps see it; the card is not filled. Said once.
fn emulated_extra() -> u64 {
    static MB: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
        let mb = std::env::var("LARP_EMULATE_CARD_EXTRA_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
        if mb > 0 {
            tracing::info!(
                "card memory: LARP_EMULATE_CARD_EXTRA_MB={mb}: {mb} MB added to the card's use as the layer reads it (a test of a long play's use; the card is not filled)"
            );
        }
        mb << 20
    });
    *MB
}

/// The system's budget `system`, or [`emulated`]'s where that is lower.
pub(crate) fn emulated_system(system: u64) -> u64 {
    emulated().map_or(system, |e| system.min(e))
}

/// Whether a card whose system budget is `system` is a small one
/// ([`SMALL_CARD`]), with [`emulated`].
pub(crate) fn small_system(system: u64) -> bool {
    emulated_system(system) < SMALL_CARD
}
/// Whether the system's budget at the last look was under [`SMALL_CARD`]
/// (with [`small_hold_on`]: [`small_next`]'s answer).
static SMALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `LARP_SMALL_HOLD=1` (off by default; read once, said once; the launcher
/// sets it on a card of 10 to 12.5 GB with `LARP_AUTO_12GB=1`): the card is
/// a large one, and takes the small card's steps ([`SMALL_CARD`]) only while
/// the system's budget is under [`SMALL_BECOMES_UNDER`], back to the large
/// card's at [`SMALL_CARD`] again.
///
/// The system's budget for the game moves with what other programs hold of
/// the card, and a 12 GB card's sits just over the line: a tester's was
/// 10,514 MB, so 0.3 GB held by a browser or a call makes it a small card for
/// as long as they hold it: the small card's steps (levels at the target
/// after 2 s, frame generation off first), and while frames are generated a
/// texture level more ([`texture_drop_asked`]). On the owner's PC with the
/// card emulated as 12 GB, budgets of 10,103-10,186 MB (12-18) took that
/// level from the first minute of every run, and other programs' 0.8 GB for
/// 8 minutes (cmb-c-base, budget 9,387 MB) lowered the target under the use:
/// frame generation off and two levels within 70 s. With the switch such a
/// dip leaves the large card's steps (the idle step and a level when the use
/// stays over the budget, frame generation only at the lowest level).
/// `crate::spilltrim`'s window (off by default) still reads the budget.
fn small_hold_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = std::env::var("LARP_SMALL_HOLD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "card memory: a large card here: the small card's steps only while the system's budget is under {} MB, \
                 the large card's again from {} MB (LARP_SMALL_HOLD=1)",
                SMALL_BECOMES_UNDER >> 20,
                SMALL_CARD >> 20
            );
        }
        on
    });
    *ON
}

/// With [`small_hold_on`]: the budget under which a large card takes the
/// small card's steps.
const SMALL_BECOMES_UNDER: u64 = SMALL_CARD - (1 << 30);

/// Whether the card is small at a look that read the budget `system`:
/// `held` is `None` without [`small_hold_on`] (under [`SMALL_CARD`], as
/// ever), else whether it was small at the last look (false before the
/// first): a large card becomes small under [`SMALL_BECOMES_UNDER`], a small
/// one large at [`SMALL_CARD`].
fn small_next(held: Option<bool>, system: u64) -> bool {
    match held {
        Some(false) => system < SMALL_BECOMES_UNDER,
        None | Some(true) => system < SMALL_CARD,
    }
}

/// Whether the card is small for the steps at a look that gave `f`: with
/// [`small_hold_on`] what the look set ([`SMALL`], from `f` already), else
/// `f`'s budget under [`SMALL_CARD`].
fn small_of(f: Figures) -> bool {
    if small_hold_on() { SMALL.load(Relaxed) } else { f.system < SMALL_CARD }
}

#[cfg(test)]
mod small_hold_tests {
    use super::{SMALL_BECOMES_UNDER, SMALL_CARD, small_next};

    const fn mb(m: u64) -> u64 {
        m << 20
    }

    #[test]
    fn without_the_hold_each_look_reads_the_line() {
        assert!(small_next(None, mb(9387)));
        assert!(!small_next(None, mb(10514)));
        assert!(small_next(None, SMALL_CARD - 1));
        assert!(!small_next(None, SMALL_CARD));
    }

    #[test]
    fn a_held_card_takes_the_small_steps_under_9_gib_and_leaves_them_at_10() {
        // A 12 GB card through a dip to 9,387 MB: still large.
        assert!(!small_next(Some(false), mb(10514)));
        assert!(!small_next(Some(false), mb(9387)));
        assert!(!small_next(Some(false), SMALL_BECOMES_UNDER));
        // Under 9 GiB it takes the small card's steps, and keeps them up to the line.
        assert!(small_next(Some(false), SMALL_BECOMES_UNDER - 1));
        assert!(small_next(Some(true), mb(9387)));
        assert!(small_next(Some(true), SMALL_CARD - 1));
        assert!(!small_next(Some(true), SMALL_CARD));
        // An 8 GB card (a tester's laptop: a budget of 6.6 GB) is small from the first look.
        assert!(small_next(Some(false), mb(6600)));
    }
}

/// Whether the card was a small one ([`SMALL_CARD`], [`emulated`] counted)
/// at the last look at the system (false before the first).
pub(crate) fn small_now() -> bool {
    SMALL.load(Relaxed)
}
/// Whether the texture level taken for Streamline's eWarnOutOfVRAM holds
/// now ([`NoRoom`]).
static NO_ROOM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The texture level taken because Streamline said frame generation had no
/// room on the card (eWarnOutOfVRAM, [`out_of_card_memory`]), while the
/// reason lasts.
///
/// It was taken at the first such warning and kept for the run. A play on a
/// 16 GB card (build 48, 12-15) got one warning 70 ms after the game came
/// back in front, with the system's budget still the one of a window behind
/// (13,387 MB against 13,761 MB before and 13,791 MB 1.6 s after; 13,053 MB
/// in use), and every streamed texture stayed a level coarser for the 53
/// minutes left, through 47 minutes with the use 0.7 to 1.8 GB under the
/// budget (1.3 GB at the median). So:
/// - a warning at a moment that is not the scene's demand takes nothing
///   (`transient`: the game not in front or in front for less than
///   [`FRONT_SETTLE`], the [`RESET_GRACE`] after a frame reset began):
///   DLSS-G's state is asked every frame, so a shortage that lasts warns
///   again;
/// - the level goes back when no warning came for a calm of
///   [`NO_ROOM_CALM_MS`] in which every look found the use
///   [`NO_ROOM_BACK`] under the target ([`no_room_look`]);
/// - a warning within [`NO_ROOM_BOUNCE_MS`] of a return doubles the calm
///   asked for, and after [`NO_ROOM_MOST_BOUNCES`] such returns the level
///   stays for the run, as it did: a card the level's return fills again
///   is not flipped between sharp and coarse without end.
///
/// A card under [`SMALL_CARD`] has its level for generated frames whatever
/// Streamline says ([`texture_drop_asked`]); nothing here changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NoRoom {
    /// The level is taken.
    held: bool,
    /// The last warning counted, in ms.
    warned: u64,
    /// Every look since found room, in ms; none: the last did not.
    room_since: Option<u64>,
    /// The last return of the level, in ms.
    returned: Option<u64>,
    /// Returns undone by a warning soon after.
    bounces: u32,
}

/// The calm before the level goes back ([`NoRoom`]), doubled by each bounce.
const NO_ROOM_CALM_MS: u64 = 30_000;
/// A warning this soon after a return is a bounce.
const NO_ROOM_BOUNCE_MS: u64 = 300_000;
/// Past this many bounces the level stays for the run.
const NO_ROOM_MOST_BOUNCES: u32 = 2;
/// How far under the target the use is for the level to go back: the
/// level's return is the title's to stream, bounded by its own stream
/// budget, and a return that fills the card again is a bounce.
const NO_ROOM_BACK: u64 = 256 << 20;
/// How long after the game comes back in front a warning is the window
/// change's: the system gave the budget back 1.6 s after the return in the
/// play [`NoRoom`] names, and in 24 of its 25 returns the budget stood 45 to
/// 890 MB under what it was when the game left the front.
const FRONT_SETTLE: Duration = Duration::from_secs(5);

impl NoRoom {
    const NEW: NoRoom = NoRoom { held: false, warned: 0, room_since: None, returned: None, bounces: 0 };

    /// A warning at `now` (ms); `transient`: at a moment that is not the
    /// scene's demand. True: the level is taken by it.
    pub(crate) fn warn(&mut self, now: u64, transient: bool) -> bool {
        if transient {
            return false;
        }
        self.warned = now;
        self.room_since = None;
        if self.held {
            return false;
        }
        self.held = true;
        if self.returned.is_some_and(|at| now.saturating_sub(at) <= NO_ROOM_BOUNCE_MS) {
            self.bounces += 1;
        }
        true
    }

    /// A look at the card at `now` (ms), `room`: the use is
    /// [`NO_ROOM_BACK`] under the target. True: the level goes back now.
    pub(crate) fn look(&mut self, now: u64, room: bool) -> bool {
        if !self.held || self.for_the_run() {
            return false;
        }
        if !room {
            self.room_since = None;
            return false;
        }
        let since = *self.room_since.get_or_insert(now);
        let calm = NO_ROOM_CALM_MS << self.bounces;
        if now.saturating_sub(since) < calm || now.saturating_sub(self.warned) < calm {
            return false;
        }
        self.held = false;
        self.room_since = None;
        self.returned = Some(now);
        true
    }

    /// The level's returns were undone too often: it stays.
    pub(crate) fn for_the_run(&self) -> bool {
        self.bounces > NO_ROOM_MOST_BOUNCES
    }
}

static NO_ROOM_STATE: Mutex<NoRoom> = Mutex::new(NoRoom::NEW);
/// Warnings that took nothing, as at a moment that is not the scene's.
static NO_ROOM_PASSED: AtomicU64 = AtomicU64::new(0);
/// Every warning, whatever it did and whatever `LARP_NO_ROOM_LEVEL` says:
/// the lines here are said once or at a level's change, so the log alone
/// did not say whether one warning came or a thousand
/// (`crate::texwatch`'s line).
static NO_ROOM_WARNINGS: AtomicU64 = AtomicU64::new(0);

/// `LARP_NO_ROOM_LEVEL`: what Streamline's eWarnOutOfVRAM does to the
/// streamed textures ([`NoRoom`]). Unset: a level more while the reason
/// lasts. `run`: a level more from the first warning to the end of the run,
/// as before 12-15. `0`: nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NoRoomRule {
    WhileItLasts,
    ForTheRun,
    Never,
}

fn no_room_rule() -> NoRoomRule {
    static RULE: std::sync::LazyLock<NoRoomRule> =
        std::sync::LazyLock::new(|| match std::env::var("LARP_NO_ROOM_LEVEL").as_deref().map(str::trim) {
            Ok("0") => NoRoomRule::Never,
            Ok("run") => NoRoomRule::ForTheRun,
            _ => NoRoomRule::WhileItLasts,
        });
    *RULE
}

/// Milliseconds since the first call: the clock of [`NoRoom`] and of the
/// kept textures' drops (`crate::mips`).
pub(crate) fn now_ms() -> u64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64
}

/// When the shown window last became the active one or stopped being it
/// ([`front`]), by [`now_ms`]; 0: never.
static FRONT_AT: AtomicU64 = AtomicU64::new(0);

/// Whether this moment's card figures are not the scene's demand: another
/// window is in front (the system cuts the budget), the game came back less
/// than [`FRONT_SETTLE`] ago, or a frame reset began less than
/// [`RESET_GRACE`] ago (its old and new targets on the card at once,
/// [`frame_reset`]).
///
/// The reset's part ends with the time, not with [`reset_window`]: that
/// stays open while the use is past the target, and [`pressure`] takes no
/// step in it, so on a card the new render size does not fit (a 12 GB one
/// past its target from the reset on) Streamline's warning is the one
/// answer left, and it took a level there before 12-15.
fn transient_now(now: u64) -> bool {
    transient(now, FRONT.load(Relaxed), FRONT_AT.load(Relaxed), reset_recent(now))
}

/// [`transient_now`] of these: whether the game is in front, when that last
/// changed (0: never), and whether a frame reset began a moment ago.
fn transient(now: u64, front: bool, front_changed: u64, reset_recent: bool) -> bool {
    !front || (front_changed != 0 && now.saturating_sub(front_changed) < FRONT_SETTLE.as_millis() as u64) || reset_recent
}

/// Streamline said frame generation had no room on the card
/// (eWarnOutOfVRAM): the streamed textures take a level more while that
/// lasts ([`NoRoom`]; `LARP_NO_ROOM_LEVEL`).
pub(crate) fn out_of_card_memory() {
    NO_ROOM_WARNINGS.fetch_add(1, Relaxed);
    let rule = no_room_rule();
    if rule == NoRoomRule::Never {
        return;
    }
    if rule == NoRoomRule::ForTheRun {
        if !NO_ROOM.swap(true, Relaxed) {
            tracing::warn!(
                "card memory: Streamline said frame generation has no room on the card (eWarnOutOfVRAM): streamed \
                 textures a level more below while frames are generated, to the end of the run (LARP_NO_ROOM_LEVEL=run)"
            );
        }
        return;
    }
    let now = now_ms();
    let transient = transient_now(now);
    // The flag changes under the state's lock, here and in
    // [`no_room_look`]: set after it, a look on another thread that gave
    // the level back between the two cleared the flag of a level the state
    // held again, and no later warning took it (the state held it already).
    let (taken, stays) = {
        let mut s = NO_ROOM_STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let taken = s.warn(now, transient);
        if taken {
            NO_ROOM.store(true, Relaxed);
        }
        (taken, s.for_the_run())
    };
    if transient {
        if NO_ROOM_PASSED.fetch_add(1, Relaxed) == 0 {
            tracing::info!(
                "card memory: Streamline said frame generation has no room on the card (eWarnOutOfVRAM) while the \
                 game is not in front, came back less than {} s ago or a frame reset began less than {} s ago: the \
                 budget of that moment is not the scene's, so no texture level is taken for it (said once; \
                 LARP_NO_ROOM_LEVEL=run: a level for the run at the first warning)",
                FRONT_SETTLE.as_secs(),
                RESET_GRACE.as_secs()
            );
        }
        return;
    }
    if taken {
        let f = figures();
        let how_long = if stays {
            format!(
                "to the end of the run: its return was undone by a warning {} times",
                NO_ROOM_MOST_BOUNCES + 1
            )
        } else {
            format!("until no warning came for a calm with the use {} MB under the target", NO_ROOM_BACK >> 20)
        };
        tracing::warn!(
            "card memory: Streamline said frame generation has no room on the card (eWarnOutOfVRAM): streamed textures \
             a level more below while frames are generated, {how_long} (LARP_NO_ROOM_LEVEL=0: no level; =run: to the \
             end of the run){}{}",
            if small_now() { "; a card under 10 GB of budget has that level for generated frames whatever is said here" } else { "" },
            f.map_or(String::new(), |f| format!("; {}", detail(&f)))
        );
    }
}

/// Each look at the card: the level taken for Streamline's warning goes
/// back when its reason is gone ([`NoRoom`]).
fn no_room_look(f: Figures) {
    if !NO_ROOM.load(Relaxed) || no_room_rule() != NoRoomRule::WhileItLasts {
        return;
    }
    let room = f.used.saturating_add(NO_ROOM_BACK) <= f.target();
    let (back, state) = {
        let mut s = NO_ROOM_STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let back = s.look(now_ms(), room);
        if back {
            // Under the lock, as where it is set ([`out_of_card_memory`]).
            NO_ROOM.store(false, Relaxed);
        }
        (back, *s)
    };
    if !back {
        return;
    }
    tracing::info!(
        "card memory: no warning of Streamline's for {} s and the use {} MB under the target: the streamed textures' \
         level taken for it is back (local {} MB of a budget of {} MB, target {}); a warning within {} s takes it \
         again for a longer calm{}{}",
        (NO_ROOM_CALM_MS << state.bounces) / 1000,
        (f.target() - f.used) >> 20,
        f.used >> 20,
        f.budget >> 20,
        f.target() >> 20,
        NO_ROOM_BOUNCE_MS / 1000,
        if state.bounces == NO_ROOM_MOST_BOUNCES { ", and then it stays for the run" } else { "" },
        if small_now() { "; a card under 10 GB of budget keeps its level for generated frames all the same" } else { "" }
    );
}

static FG_DROP_SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        "not in effect: the title's band choice is not the layer's on this build".to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    let placed = if grow_counts_copies() { PLACED_SINCE.load(Relaxed) } else { 0 };
    fits_growth(f.target(), f.used, grown, placed, bytes)
}

/// Whether `bytes` more fit under `target` with the card's `used` bytes at the look, what the textures' heaps
/// `grown` by and the copies `placed` since; no sum wraps.
fn fits_growth(target: u64, used: u64, grown: u64, placed: u64, bytes: u64) -> bool {
    u128::from(used) + u128::from(grown) + u128::from(placed) + u128::from(bytes) <= u128::from(target)
}

/// `LARP_GROW_COUNTS_COPIES=1` (off by default): [`may_grow`] counts the copies of title memory [`may_place`] let
/// onto the card since the look, as [`may_place`] counts them: both land on the card before the next look shows
/// them in the use, so a load that admitted copies and grew the streamed textures' heaps between two looks could
/// plan past the target. Port of clearfieldswimming_com/leonida/mandy bd52767f38 (GPL-3.0), without its counter.
fn grow_counts_copies() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_GROW_COUNTS_COPIES").is_ok_and(|v| v.trim() == "1"))
}

#[cfg(test)]
#[test]
fn a_growth_counts_the_copies_placed_since_the_look() {
    let (target, used, grown) = (6_000u64 << 20, 5_000u64 << 20, 200u64 << 20);
    let room = target - used - grown;
    assert!(fits_growth(target, used, grown, 0, room), "the line itself fits");
    assert!(!fits_growth(target, used, grown, 0, room + 1));
    assert!(!fits_growth(target, used, grown, 1, room), "a copy placed since takes its share");
    assert!(fits_growth(target, used, grown, 300 << 20, room - (300 << 20)));
    assert!(!fits_growth(u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX), "no sum wraps");
    assert!(fits_growth(u64::MAX, u64::MAX, 0, 0, 0));
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget. Copies are made as the world loads,
/// before its textures and targets are on the card: the fifth is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    let Some(f) = figures() else { return true };
    if giving_back() {
        return false;
    }
    let generating = crate::dlssfg::generation_asked() || crate::dlssfg::generated_each() > 0;
    reserve_placement(&PLACED_SINCE, f.used, placement_limit(f.budget, generating && generation_room()), bytes)
}

/// The use copies may fill the card to: four fifths of the budget, less
/// [`GENERATION_ROOM`] on a card under [`ROOM_UNDER`] that generates
/// frames. Copies are made as the world loads, before frame generation
/// makes its surfaces, and no pool of ours counts those: a tester's 8 GB
/// laptop with DLSS-G ran 480 MB over its budget (build 35). As vodka
/// (skuza-oss/vodka 9ce1d88, GPL-3.0) leaves room for it.
fn placement_limit(budget: u64, generating: bool) -> u64 {
    let limit = budget / 10 * 8;
    if generating && budget < ROOM_UNDER { limit.saturating_sub(GENERATION_ROOM) } else { limit }
}

/// What [`placement_limit`] keeps free for frame generation's surfaces.
const GENERATION_ROOM: u64 = 512 << 20;

/// The budget under which [`placement_limit`] keeps that room: the 12 GB
/// cards (a budget of 10.2 to 11.3 GiB) with the 8 GB ones. It hung on
/// [`SHARE_UNDER`], which is the alias pool's question and left a 12 GB
/// card none: a tester's, with a budget of 10,514 MB, went over it with
/// frames generated and stayed there (build 47, 12-14). A 16 GB card (a
/// budget of 14 GiB and up) keeps none, as before.
const ROOM_UNDER: u64 = 13 << 30;

/// Whether that room is kept (`LARP_FG_ROOM=0`: not).
fn generation_room() -> bool {
    static ROOM: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_FG_ROOM").as_deref() != Ok("0"));
    *ROOM
}

/// Takes `bytes` of what may be placed between two looks (`placed`, with
/// `used` at the look, under `limit`) in one step: the test and the count
/// were two, so racing copies could each pass the test on the same last
/// bytes and together place past the limit. `false` takes nothing.
fn reserve_placement(placed: &AtomicU64, used: u64, limit: u64, bytes: u64) -> bool {
    placed
        .fetch_update(Relaxed, Relaxed, |current| {
            let next = current.checked_add(bytes)?;
            (next <= limit.checked_sub(used)?).then_some(next)
        })
        .is_ok()
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `LARP_ALIAS_SHARE=1` or `0` says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("LARP_ALIAS_SHARE").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static BY_BUDGET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_BUDGET.get() {
        Some(&share) => share,
        None => figures().is_some_and(|f| {
            *BY_BUDGET.get_or_init(|| f.budget < SHARE_UNDER || crate::commitpressure::share_under_pressure())
        }),
    })
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
const SHARE_UNDER: u64 = 10 << 30;

/// The bytes [`may_place`] allowed since the last look at the system.
static PLACED_SINCE: AtomicU64 = AtomicU64::new(0);

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
/// Of [`KEPT_DROPPED`]: those dropped for the kept textures' own ceiling
/// (`LARP_KEPT_MIPS_MB`), and those held small in a frame reset's window or
/// give-back mode; the rest were dropped for the target (`crate::mips`
/// `Store::trim`).
pub(crate) const KEPT_DROPPED_CEILING: usize = 9;
pub(crate) const KEPT_DROPPED_SMALL: usize = 10;
/// Changes of a streamed texture's level set answered from a texture on the
/// card (one shown, one kept), and those not found that bring levels, which
/// the title reads (`crate::mips` `Store::find`; first loads are among
/// them). [`NOT_FOUND_NO_READ`]: those not found that only let levels go,
/// made by copies on the card.
pub(crate) const FOUND_SHOWN: usize = 11;
pub(crate) const FOUND_KEPT: usize = 12;
pub(crate) const NOT_FOUND: usize = 13;
/// Of [`NOT_FOUND`]: those of a texture dropped from the kept ones before
/// ([`back_after_drop`]), the ms since their drops, and those within
/// [`BACK_SOON_MS`] of it.
const BACK: usize = 14;
const BACK_MS: usize = 15;
const BACK_SOON: usize = 16;
/// Changes that read levels, complete ([`read_change_done`]): their count,
/// the ms from their opening, and those over [`READ_SLOW_MS`] and
/// [`READ_VERY_SLOW_MS`].
const READ_DONE: usize = 17;
const READ_DONE_MS: usize = 18;
const READ_SLOW: usize = 19;
const READ_VERY_SLOW: usize = 20;
/// Changes not found on the card that bring no level (the title lets
/// levels go): made by copies on the card with no read, so nothing shows
/// late for them. A play's 400 new host textures a second (12-15) are of
/// both kinds, and only [`NOT_FOUND`]'s can sharpen late.
pub(crate) const NOT_FOUND_NO_READ: usize = 21;
const COUNTS: usize = 22;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// [`COUNT`] since the start, never reset: `crate::texwatch` takes its own
/// differences, at its own pace.
static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// The longest of [`READ_DONE`] since the last line, in ms.
static READ_MOST_MS: AtomicU64 = AtomicU64::new(0);
/// The same since `crate::texwatch`'s last line.
static READ_MOST_MS_WATCH: AtomicU64 = AtomicU64::new(0);

/// What `crate::texwatch`'s line says of the counts, all since the start
/// but the last: kept textures dropped (all, for the ceiling, held small),
/// level-set changes found (shown, kept), not found and read, not found
/// with no read, read ones of a texture dropped before (all, within
/// [`BACK_SOON_MS`]), reading changes complete (their count, their ms, over
/// [`READ_SLOW_MS`], over [`READ_VERY_SLOW_MS`]), looks (all, over the
/// target), and the longest reading change since the last call, in ms.
pub(crate) fn watch_totals() -> [u64; 16] {
    let t = |i: usize| TOTAL[i].load(Relaxed);
    [
        t(KEPT_DROPPED),
        t(KEPT_DROPPED_CEILING),
        t(KEPT_DROPPED_SMALL),
        t(FOUND_SHOWN),
        t(FOUND_KEPT),
        t(NOT_FOUND),
        t(NOT_FOUND_NO_READ),
        t(BACK),
        t(BACK_SOON),
        t(READ_DONE),
        t(READ_DONE_MS),
        t(READ_SLOW),
        t(READ_VERY_SLOW),
        t(LOOKS),
        t(LOOKS_OVER),
        READ_MOST_MS_WATCH.swap(0, Relaxed),
    ]
}

/// A texture asked for again this soon after it was dropped from the kept
/// ones would have been answered with no read by a larger cache.
const BACK_SOON_MS: u64 = 10_000;
/// A change that reads levels is slow past this: the handle shows its
/// coarser texture meanwhile (15 frames at 60 a second).
const READ_SLOW_MS: u64 = 250;
const READ_VERY_SLOW_MS: u64 = 1000;

/// A change of a streamed texture's level set that brings levels was not
/// found on the card, `ms` after its texture was dropped from the kept ones
/// (`crate::mips` `Store::find`): the title reads its levels again.
pub(crate) fn back_after_drop(ms: u64) {
    add(BACK, 1);
    add(BACK_MS, ms);
    if ms <= BACK_SOON_MS {
        add(BACK_SOON, 1);
    }
}

/// A change that read levels is complete, `took` after it was opened
/// (`crate::mips` `complete`): for that long the handle showed the texture
/// it had before, where it had one.
pub(crate) fn read_change_done(took: Duration) {
    let ms = took.as_millis() as u64;
    add(READ_DONE, 1);
    add(READ_DONE_MS, ms);
    if ms > READ_SLOW_MS {
        add(READ_SLOW, 1);
    }
    if ms > READ_VERY_SLOW_MS {
        add(READ_VERY_SLOW, 1);
    }
    READ_MOST_MS.fetch_max(ms, Relaxed);
    READ_MOST_MS_WATCH.fetch_max(ms, Relaxed);
}

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
    TOTAL[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        format!(
            "; the streamed textures' heaps: {blocks} of {} MB, {} MB in heaps of one texture",
            mb(crate::texheap::block()),
            mb(all.saturating_sub(pooled))
        )
    });
    let read_most = READ_MOST_MS.swap(0, Relaxed);
    let per = |sum: u64, n: u64| if n == 0 { 0.0 } else { sum as f64 / n as f64 };
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped \
         ({} MB): {} for the kept textures' own ceiling (LARP_KEPT_MIPS_MB), {} for the target, {} held small in a frame \
         reset or give-back mode; {} textures placed in a heap made past the target, {} given a heap of their own; of {} \
         streamed textures placed {} on 4 KiB, {} MB less than at 64 KiB; level-set changes answered from a texture on \
         the card {} ({} shown, {} kept), not found there and made by copies on the card with no read (levels let go) \
         {}, not found and read {} (first loads too), of the read ones {} of a texture dropped from the kept ones \
         before ({:.1} s after its drop on average, {} within {} s: a larger cache had answered those with no read); \
         changes that read levels complete {}, {:.0} ms after their opening on average, the longest {} ms, {} over {} \
         ms, {} over {} ms (the texture shows its coarser levels meanwhile)",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[KEPT_DROPPED_CEILING],
        c[KEPT_DROPPED].saturating_sub(c[KEPT_DROPPED_CEILING] + c[KEPT_DROPPED_SMALL]),
        c[KEPT_DROPPED_SMALL],
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
        c[FOUND_SHOWN] + c[FOUND_KEPT],
        c[FOUND_SHOWN],
        c[FOUND_KEPT],
        c[NOT_FOUND_NO_READ],
        c[NOT_FOUND],
        c[BACK],
        per(c[BACK_MS], c[BACK]) / 1000.0,
        c[BACK_SOON],
        BACK_SOON_MS / 1000,
        c[READ_DONE],
        per(c[READ_DONE_MS], c[READ_DONE]),
        read_most,
        c[READ_SLOW],
        READ_SLOW_MS,
        c[READ_VERY_SLOW],
        READ_VERY_SLOW_MS,
    )
}

/// Whether the shown window is the active one ([`front`]).
static FRONT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Milliseconds the shown window spent behind other windows in the stretches
/// that ended ([`front`]); [`behind_ms`] adds the current one.
static BEHIND_MS: AtomicU64 = AtomicU64::new(0);

/// Milliseconds the shown window has spent behind other windows since the
/// start, the current stretch included. Windows runs a process whose window is
/// behind others slower (12-21: the same street stop took 17% more processor
/// time a frame, 21.0 -> 25.7 ms, with a browser in front), so a timing taken
/// then is not a player's; the bench says how much of a hold it was.
pub fn behind_ms() -> u64 {
    let ended = BEHIND_MS.load(Relaxed);
    if FRONT.load(Relaxed) {
        ended
    } else {
        ended + now_ms().saturating_sub(FRONT_AT.load(Relaxed))
    }
}
/// A change the account's line follows at once ([`second`]).
static LINE_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The shown window became the active one or stopped being it (its
/// procedure's `WM_ACTIVATE`): said with the card's memory at that moment,
/// and the account's line follows. With another window in front the system
/// cuts this process's budget and may move what it has on the card out to
/// the PC's memory; a tester's 8 GB laptop at its budget ran at 5 to 7 fps
/// from an Alt+Tab on (12-10), and the log had neither the moment nor the
/// figures.
pub(crate) fn front(active: bool) {
    if FRONT.swap(active, Relaxed) == active {
        return;
    }
    let now = now_ms().max(1);
    if active {
        // A stretch behind others ends: added up for [`behind_ms`].
        BEHIND_MS.fetch_add(now.saturating_sub(FRONT_AT.load(Relaxed)), Relaxed);
    }
    FRONT_AT.store(now, Relaxed);
    LINE_ASKED.store(true, Relaxed);
    let state = if active { "in front again" } else { "no longer in front" };
    tracing::info!("window: the game is {state}; the front is held by {}", foreground_owner());
    match crate::host::host().and_then(|h| h.video_memory_groups()) {
        Some([own, shared]) => tracing::info!(
            "window: the game is {state}; the card's own memory in use {} MB of a budget of {} MB ({} MB reserved), the \
             PC's shared with the card in use {} MB",
            own[1] >> 20,
            own[0] >> 20,
            own[3] >> 20,
            shared[1] >> 20
        ),
        None => tracing::info!("window: the game is {state}"),
    }
}

/// Who has the front now: the process id and its program ("this game" for
/// ours), for a log line (asked at a change only). Never the window's
/// title: reading the title of one of this process's windows sends it a
/// message and waits for the thread that owns it, a title thread that may
/// be waiting for the very present asking (build 35: a 4070 SUPER froze
/// at a frame-generation change and the title's watchdog ended the run),
/// and other programs' titles (a browser tab, a chat channel) are the
/// player's own business, not the log's.
pub(crate) fn foreground_owner() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    // SAFETY: window and process queries with buffers of ours; none of
    // them sends a window a message.
    unsafe {
        let w = GetForegroundWindow();
        if w.0.is_null() {
            return "no window has the front".to_owned();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return format!("pid {pid}, this game");
        }
        let mut program = String::new();
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !h.is_null() {
            let mut buf = [0u16; 260];
            let mut len = buf.len() as u32;
            if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
                let full = String::from_utf16_lossy(&buf[..len as usize]);
                program = full.rsplit(['\\', '/']).next().unwrap_or("").to_owned();
            }
            CloseHandle(h);
        }
        format!("pid {pid} {program}")
    }
}

/// What [`reserve`] asked the system to hold, in bytes (0: nothing yet),
/// and how often it asked.
static RESERVED: AtomicU64 = AtomicU64::new(0);
static RESERVE_ASKS: AtomicU64 = AtomicU64::new(0);

/// Reserves the card's own memory the system lets this process reserve
/// (`own`: the budget, the use, what can be reserved and what is), so its
/// budget is held at that while another window is in front and less of
/// what is on the card is moved out. Asked once, and again (every tenth
/// second, 20 times at most) while the system reports less than was
/// asked. `LARP_CARD_RESERVE=0` reserves nothing.
fn reserve(own: [u64; 4]) {
    static OFF: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_CARD_RESERVE").is_ok_and(|v| v.trim() == "0"));
    if *OFF {
        return;
    }
    let [_, _, available, reserved] = own;
    let asked = RESERVED.load(Relaxed);
    let want = if asked == 0 { available } else { asked };
    if want == 0 || (asked != 0 && reserved >= asked) {
        return;
    }
    let asks = RESERVE_ASKS.fetch_add(1, Relaxed);
    if asked != 0 && (asks % 10 != 0 || asks > 200) {
        return;
    }
    let held = crate::host::host().is_some_and(|h| h.reserve_video_memory(want));
    if asked == 0 {
        if held {
            RESERVED.store(want, Relaxed);
            tracing::info!(
                "card memory: {} MB reserved for when the game is not in front (LARP_CARD_RESERVE=0: none)",
                want >> 20
            );
        } else {
            // Not asked again: the system refuses reservations here.
            RESERVED.store(u64::MAX, Relaxed);
            tracing::info!("card memory: the system refused a reservation of {} MB", want >> 20);
        }
    }
}

/// The least of the PC's shared memory in use beyond the layer's own
/// there, and how far over it the use stood when last said.
static MOVED_LEAST: AtomicU64 = AtomicU64::new(u64::MAX);
static MOVED_SAID: AtomicU64 = AtomicU64::new(0);
/// The step of [`MOVED_SAID`].
const MOVED_STEP: u64 = 256 << 20;
/// How near its budget the card's own use is when a rise of the PC's
/// shared memory is taken for a move off the card ([`looks_moved`]).
const MOVED_ROOM: u64 = 512 << 20;

/// Whether a rise of the PC's shared memory beyond the layer's own, with the
/// card's own memory at `own_use` of `own_budget`, is the system moving the
/// game's memory off the card: only near or over the budget. With room left
/// it is memory the driver, the runtime or NGX keep in the PC (every walk on
/// a 16 GB card showed 260-390 MB of it at world entry with 6 GB free).
fn looks_moved(own_use: u64, own_budget: u64) -> bool {
    own_use.saturating_add(MOVED_ROOM) >= own_budget
}

/// Once a second, with the system's figures (`Host::video_memory_groups`)
/// and the bytes the layer itself keeps in the PC's memory: reserves
/// ([`reserve`]) and watches what the system moved off the card. The PC's
/// shared memory in use beyond the layer's own is the driver's and what
/// the system moved out; when that rises by [`MOVED_STEP`] over its least
/// it is said (and when it comes back). True: the account's line is due
/// now (a move, or the window's change of [`front`]).
pub(crate) fn second(groups: Option<[[u64; 4]; 2]>, own_in_pc: u64) -> bool {
    let asked = LINE_ASKED.swap(false, Relaxed);
    let Some([own, shared]) = groups else {
        return asked;
    };
    reserve(own);
    let beyond = shared[1].saturating_sub(own_in_pc);
    let least = MOVED_LEAST.fetch_min(beyond, Relaxed).min(beyond);
    let over = beyond - least;
    let said = MOVED_SAID.load(Relaxed);
    let front = if FRONT.load(Relaxed) { "in front" } else { "not in front" };
    if over >= said + MOVED_STEP && !looks_moved(own[1], own[0]) {
        // (The new floor: a later move is measured from here.)
        MOVED_LEAST.store(beyond.saturating_sub(said), Relaxed);
        tracing::info!(
            "card memory: the PC's shared memory beyond the layer's own rose by {} MB with the card's own at {} MB of a budget of {} MB: room left, so not a move off the card (the driver's or the runtime's memory); the game is {front}",
            over >> 20,
            own[1] >> 20,
            own[0] >> 20
        );
        return asked;
    }
    if over >= said + MOVED_STEP {
        MOVED_SAID.store(over, Relaxed);
        tracing::warn!(
            "card memory: the system moved about {} MB of the game's off the card into the PC's memory (every frame \
             reads it over the bus: the card's time a frame rises); the card's own in use {} MB of a budget of {} MB, \
             the PC's shared {} MB; the game is {front}; streamed textures {} of {} levels below{}",
            over >> 20,
            own[1] >> 20,
            own[0] >> 20,
            shared[1] >> 20,
            texture_drop(),
            MOST_PRESSURE_DROP,
            if crate::dlssfg::generated_each() == 0 {
                ""
            } else if crate::streamline::keeps_when_off() {
                "; frame generation is on and takes 0.3-0.7 GB of the card; off, it keeps that for its return (LARP_FG_KEEP_WHEN_OFF=0 gives it back)"
            } else {
                "; frame generation is on and takes 0.3-0.7 GB of the card; off, it gives that back"
            }
        );
        return true;
    }
    if said != 0 && over + MOVED_STEP <= said {
        MOVED_SAID.store(over, Relaxed);
        tracing::info!(
            "card memory: {} MB of what the system had moved off the card is back ({} MB still out); the card's own \
             in use {} MB of a budget of {} MB; the game is {front}",
            (said - over) >> 20,
            over >> 20,
            own[1] >> 20,
            own[0] >> 20
        );
        return true;
    }
    asked
}

#[cfg(test)]
mod placement_budget_tests {
    use super::*;

    /// The idle step rests for [`IDLE_REST`] after it ended over the
    /// target, and not where it never did.
    #[test]
    fn the_idle_step_rests_after_it_ended_over_the_target() {
        let rest = IDLE_REST.as_millis() as u64;
        assert!(!idle_rests_at(5_000, 0));
        assert!(idle_rests_at(5_000, 5_000));
        assert!(idle_rests_at(5_000 + rest - 1, 5_000));
        assert!(!idle_rests_at(5_000 + rest, 5_000));
        // The step is shorter than its rest: a card it cannot help is in
        // the mode for under a third of the time.
        assert!(IDLE_MOST * 2 < IDLE_REST);
        // And longer than the texture levels wait for it.
        assert!(IDLE_MOST > GIVE_BACK_FIRST);
    }

    /// A shared-memory rise is a move only near or over the card's budget.
    #[test]
    fn a_move_needs_the_card_near_its_budget() {
        const MB: u64 = 1 << 20;
        assert!(!looks_moved(9210 * MB, 15209 * MB));
        assert!(looks_moved(6829 * MB, 6758 * MB));
        assert!(looks_moved(6300 * MB, 6758 * MB));
        assert!(!looks_moved(6000 * MB, 6758 * MB));
    }


    const PRESSED: Sample = Sample { refused: 1000, pool_milli: 1000, card_over: false };
    const CALM: Sample = Sample { refused: 0, pool_milli: 700, card_over: false };

    fn run(p: &mut Pressure, s: Sample, frames: u32) -> Vec<u32> {
        (0..frames).filter_map(|_| p.step(s)).collect()
    }

    // The tests below are of larpcity/larp #5690 (f5fb9e26), adapted.
    #[test]
    fn far_bands_are_thinned_first_and_the_nearest_last() {
        for level in 0..=MOST_PRESSURE {
            for band in 0..3 {
                assert!(adaptive_drop(level, band) >= adaptive_drop(level, band + 1), "level {level} band {band}");
            }
            if level < MOST_PRESSURE {
                for band in 0..=3 {
                    assert!(adaptive_drop(level, band) <= adaptive_drop(level + 1, band));
                }
            }
        }
        assert_eq!((0..=3).map(|b| adaptive_drop(0, b)).collect::<Vec<_>>(), [0, 0, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(1, b)).collect::<Vec<_>>(), [1, 1, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(MOST_PRESSURE, b)).collect::<Vec<_>>(), [2, 2, 2, 2]);
    }

    #[test]
    fn a_card_with_room_is_never_thinned() {
        let mut p = Pressure::default();
        assert!(run(&mut p, CALM, 10_000).is_empty());
        assert!(run(&mut p, Sample { refused: 0, pool_milli: 950, card_over: false }, 10_000).is_empty());
        assert_eq!(p.level, 0);
    }

    #[test]
    fn refusals_raise_fast_and_calm_lowers_slowly() {
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES * MOST_PRESSURE), [1, 2, 3, 4]);
        assert!(run(&mut p, PRESSED, 1000).is_empty(), "held at the most");
        assert!(run(&mut p, Sample { refused: 0, pool_milli: 990, card_over: false }, 10_000).is_empty());
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES - 1), Vec::<u32>::new());
        assert_eq!(run(&mut p, CALM, 1), [3]);
        let mut q = Pressure::default();
        assert_eq!(run(&mut q, Sample { refused: 0, pool_milli: 500, card_over: true }, RAISE_FRAMES), [1]);
    }

    #[test]
    fn the_card_past_its_target_thins_far_bands_only_and_holds() {
        const OVER: Sample = Sample { refused: 0, pool_milli: 500, card_over: true };
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, OVER, 100_000), (1..=CARD_OVER_MOST).collect::<Vec<_>>());
        let hot = Sample { refused: 5, pool_milli: 1000, card_over: true };
        assert_eq!(run(&mut p, hot, RAISE_FRAMES * 2), [3, 4]);
        let levels = run(&mut p, OVER, 1_000_000);
        assert_eq!(levels.last(), Some(&CARD_OVER_MOST));
        assert!(levels.iter().all(|&l| l >= CARD_OVER_MOST));
    }

    #[test]
    fn a_lowering_undone_soon_after_asks_for_a_longer_calm() {
        let mut p = Pressure::default();
        run(&mut p, PRESSED, RAISE_FRAMES * 2);
        assert_eq!(p.level, 2);
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES), [1]);
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES), [2]);
        assert_eq!(p.bounces, 1);
        assert!(run(&mut p, CALM, LOWER_FRAMES * 2 - 1).is_empty());
        assert_eq!(run(&mut p, CALM, 1), [1]);
        for _ in 0..10 {
            run(&mut p, PRESSED, RAISE_FRAMES);
            run(&mut p, CALM, LOWER_FRAMES << MOST_BOUNCES);
        }
        assert!(p.bounces <= MOST_BOUNCES);
    }

    #[test]
    fn the_target_margin_follows_the_switch() {
        let f = |budget: u64| Figures { budget, system: budget, used: 0, shared: 0 };
        let on = |v| STREAM_PRESSURE_FOR_TEST.with(|c| c.set(v));
        on(Some(false));
        assert_eq!(f(5226 << 20).target(), (5226 << 20) - (5226 << 20) / 16);
        assert_eq!(f(2048 << 20).target(), (2048 - 256) << 20);
        on(Some(true));
        // A 6 GB laptop's budget: 5226 MB, the target 163 MB under it.
        assert_eq!(f(5226 << 20).target() >> 20, 5226 - 5226 / 32 - 1);
        assert_eq!(f(4096 << 20).target(), (4096 - 160) << 20);
        assert_eq!(f(16 << 30).target(), (16 << 30) - (512 << 20));
        // Off: the bands are the title's choice less the texture detail only.
        on(Some(false));
        assert_eq!(band_drop(0), texture_drop());
        on(None);
    }
    /// Eight copies racing for the last eight bytes: one takes them.
    #[test]
    fn only_one_racing_request_can_take_the_last_bytes() {
        let placed = AtomicU64::new(0);
        let barrier = std::sync::Barrier::new(8);
        let winners = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        reserve_placement(&placed, 16, 24, 8)
                    })
                })
                .collect();
            workers.into_iter().map(|w| usize::from(w.join().unwrap())).sum::<usize>()
        });
        assert_eq!(winners, 1);
        assert_eq!(placed.load(Relaxed), 8);
        assert!(!reserve_placement(&placed, 25, 24, 0), "use past the limit: nothing");
        assert!(!reserve_placement(&placed, 0, u64::MAX, u64::MAX), "no overflow");
        assert_eq!(placed.load(Relaxed), 8);
    }
}

#[cfg(test)]
mod no_room_tests {
    use super::{
        NO_ROOM_BOUNCE_MS, NO_ROOM_CALM_MS, NO_ROOM_MOST_BOUNCES, NoRoom, PRESSURE_BOUNCE_MS, PRESSURE_CALM_MS,
        PRESSURE_MOST_BOUNCES, PressureBack,
    };

    const S: u64 = 1000;

    /// The level is given back at the first look of `looks` (ms, with
    /// room) that gives it back.
    fn back_at(n: &mut NoRoom, looks: impl Iterator<Item = u64>) -> Option<u64> {
        looks.into_iter().find(|&at| n.look(at, true))
    }

    /// The play of 12-15 on a 16 GB card: one warning as the game comes
    /// back in front takes nothing, and nothing is given back later.
    #[test]
    fn a_warning_of_a_window_change_takes_no_level() {
        let mut n = NoRoom::NEW;
        assert!(!n.warn(1_048 * S, true));
        assert_eq!(n, NoRoom::NEW);
        assert!(!n.look(1_100 * S, true));
        assert!(!n.look(5_000 * S, true));
    }

    /// A warning in play takes the level once; it holds while warnings
    /// come or the card has no room, and goes back after a calm with room.
    #[test]
    fn the_level_lasts_as_long_as_its_reason() {
        let mut n = NoRoom::NEW;
        assert!(n.warn(100 * S, false));
        assert!(!n.warn(101 * S, false), "taken once");
        // Room, but a warning every second: held.
        for at in 102..400 {
            assert!(!n.look(at * S, true));
            assert!(!n.warn(at * S, false));
        }
        // No warning, no room: held.
        assert!((400..1000).all(|at| !n.look(at * S, false)), "no room: held");
        // Room from 1000 s on: back one calm later, not before.
        assert_eq!(back_at(&mut n, (1000..2000).map(|at| at * S)), Some(1000 * S + NO_ROOM_CALM_MS));
        assert!(!n.look(3000 * S, true), "nothing more to give back");
        // A look without room starts the calm again.
        let mut n = NoRoom::NEW;
        assert!(n.warn(0, false));
        assert!(!n.look(10 * S, true));
        assert!(!n.look(25 * S, false));
        assert!(!n.look(26 * S, true));
        assert!(!n.look(26 * S + NO_ROOM_CALM_MS - 1, true));
        assert!(n.look(26 * S + NO_ROOM_CALM_MS, true));
    }

    /// A warning soon after a return doubles the calm; after the most
    /// bounces the level stays for the run. A warning long after a return
    /// is no bounce.
    #[test]
    fn returns_undone_soon_ask_for_longer_and_then_stay() {
        let mut n = NoRoom::NEW;
        let mut now = 0;
        assert!(n.warn(now, false));
        for bounce in 0..=NO_ROOM_MOST_BOUNCES {
            let calm = NO_ROOM_CALM_MS << bounce;
            assert!(!n.look(now + 1, true));
            assert!(!n.look(now + calm, true), "the calm counts from the first look with room");
            assert!(n.look(now + 1 + calm, true), "bounce {bounce}");
            now += 1 + calm + 10 * S;
            assert!(n.warn(now, false), "taken again");
        }
        assert!(n.for_the_run());
        assert!((1..10_000).all(|s| !n.look(now + s * S, true)));
        // Long after a return: the first calm again.
        let mut n = NoRoom::NEW;
        assert!(n.warn(0, false));
        assert!(!n.look(1, true));
        assert!(n.look(1 + NO_ROOM_CALM_MS, true));
        let later = 1 + NO_ROOM_CALM_MS + NO_ROOM_BOUNCE_MS + 1;
        assert!(n.warn(later, false));
        assert!(!n.look(later + 1, true));
        assert!(n.look(later + 1 + NO_ROOM_CALM_MS, true));
        assert!(!n.for_the_run());
    }

    /// The moments that are not the scene's demand: another window in
    /// front, the 5 s after the game came back, and the 20 s after a frame
    /// reset began. A reset's window that stays open past those 20 s (the
    /// use still past the target) is the scene's demand again.
    #[test]
    fn a_moment_is_transient_for_a_bounded_time() {
        use super::{FRONT_SETTLE, transient};
        let settle = FRONT_SETTLE.as_millis() as u64;
        // In front since the start, no reset: the scene's.
        assert!(!transient(1_000, true, 0, false));
        // Another window in front, for however long.
        assert!(transient(1_000, false, 500, false));
        assert!(transient(900_000, false, 500, false));
        // Back in front: transient for the settle time only.
        assert!(transient(10_000 + settle - 1, true, 10_000, false));
        assert!(!transient(10_000 + settle, true, 10_000, false));
        // A frame reset a moment ago; not one long ago.
        assert!(transient(50_000, true, 10_000, true));
        assert!(!transient(50_000, true, 10_000, false));
    }

    /// The levels below the title's choice by what took them: frames
    /// generated take one on a small card whatever Streamline says, on
    /// another card only while its warning holds, and none past the
    /// player's own two.
    #[test]
    fn the_levels_are_told_apart_by_what_took_them() {
        use super::{Levels, levels_of};
        let none = Levels::default();
        assert_eq!(levels_of(0, 0, false, false, 0, 0), none);
        // No frames generated: a warning held takes nothing.
        assert_eq!(levels_of(0, 0, false, true, 0, 0), none);
        assert_eq!(levels_of(0, 1, false, true, 0, 0), Levels { no_room: 1, all: 1, ..none });
        assert_eq!(levels_of(0, 1, true, true, 0, 0), Levels { generated_small: 1, all: 1, ..none });
        assert_eq!(levels_of(1, 3, true, false, 1, 0), Levels { player: 1, generated_small: 1, pressure: 1, all: 3, ..none });
        // The player's two already: none more for generated frames.
        assert_eq!(levels_of(2, 1, true, true, 0, 0), Levels { player: 2, all: 2, ..none });
        // Never more than three in all.
        assert_eq!(levels_of(2, 1, false, false, 3, 2).all, 3);
    }

    /// A level [`pressure`] took goes back after a calm with room, one a
    /// calm, and not while the card was over its limit a moment ago.
    #[test]
    fn a_level_taken_for_the_limit_goes_back_after_a_calm_with_room() {
        let mut b = PressureBack::NEW;
        // Nothing taken: nothing to give back, however calm.
        assert!(!b.look(0, true, 0));
        assert!(!b.look(10 * PRESSURE_CALM_MS, true, 0));
        b.over(1_000_000);
        // Room from the step on, but the calm is counted from the step.
        assert!(!b.look(1_000_000, true, 2));
        assert!(!b.look(1_000_000 + PRESSURE_CALM_MS - 1, true, 2));
        assert!(b.look(1_000_000 + PRESSURE_CALM_MS, true, 2));
        assert_eq!(b.returns, 1);
        // The second level has a calm of its own.
        assert!(!b.look(1_000_000 + PRESSURE_CALM_MS + 1, true, 1));
        assert!(!b.look(1_000_000 + 2 * PRESSURE_CALM_MS - 1, true, 1));
        assert!(b.look(1_000_000 + 2 * PRESSURE_CALM_MS, true, 1));
        assert_eq!(b.returns, 2);
        assert_eq!(b.bounces, 0);
    }

    /// A look without room starts the calm again.
    #[test]
    fn the_calm_of_a_return_starts_again_when_the_room_is_gone() {
        let mut b = PressureBack::NEW;
        b.over(0);
        assert!(!b.look(0, true, 1));
        assert!(!b.look(PRESSURE_CALM_MS - 5, false, 1));
        assert!(!b.look(PRESSURE_CALM_MS, true, 1));
        assert!(!b.look(2 * PRESSURE_CALM_MS - 1, true, 1));
        assert!(b.look(2 * PRESSURE_CALM_MS, true, 1));
    }

    /// The card over its limit soon after a return doubles the calm, once a
    /// return however many looks find it over, and after the third the
    /// levels stay; over its limit long after a return is no bounce.
    #[test]
    fn returns_the_card_did_not_hold_end_the_returns() {
        let mut b = PressureBack::NEW;
        let mut now = 0;
        b.over(now);
        for bounce in 0..=PRESSURE_MOST_BOUNCES {
            let calm = PRESSURE_CALM_MS << bounce;
            assert!(!b.look(now, true, 1), "bounce {bounce}");
            assert!(!b.look(now + calm - 1, true, 1), "bounce {bounce}");
            now += calm;
            assert!(b.look(now, true, 1), "bounce {bounce}");
            assert!(!b.for_the_run());
            // Over the limit 10 s after: every look of it, one bounce.
            b.over(now + 10_000);
            b.over(now + 10_016);
            now += 10_032;
            b.over(now);
            assert_eq!(b.bounces, bounce + 1);
        }
        assert!(b.for_the_run());
        assert!(!b.look(now + 100 * PRESSURE_CALM_MS, true, 1));

        let mut b = PressureBack::NEW;
        b.over(0);
        assert!(!b.look(0, true, 1));
        assert!(b.look(PRESSURE_CALM_MS, true, 1));
        b.over(PRESSURE_CALM_MS + PRESSURE_BOUNCE_MS + 1);
        assert_eq!(b.bounces, 0);
    }

    /// The steps for a card over its limit wait for a frame reset's first
    /// seconds, not for its window: a window that stays open (the use past
    /// the target from the reset on) does not hold them. `hold` is the
    /// behaviour from 12-14 to 12-15.
    #[test]
    fn the_steps_wait_for_a_reset_s_first_seconds_only() {
        use super::steps_wait;
        // In the first seconds: the window runs and the reset is recent.
        assert!(steps_wait(false, true, true));
        // Past them with the window still open (a card the new size does
        // not fit): the steps run.
        assert!(!steps_wait(false, true, false));
        // No reset, or one whose window ended.
        assert!(!steps_wait(false, false, false));
        // `LARP_RESET_ROOM=hold`: for as long as the window runs.
        assert!(steps_wait(true, true, false));
        assert!(!steps_wait(true, false, false));
    }

    /// A warning at a transient moment does not hold a level that is
    /// taken, nor take it.
    #[test]
    fn transient_warnings_change_nothing() {
        let mut n = NoRoom::NEW;
        assert!(n.warn(0, false));
        assert!(!n.look(1, true));
        assert!(!n.warn(NO_ROOM_CALM_MS, true));
        assert!(n.look(1 + NO_ROOM_CALM_MS, true));
    }
}

#[cfg(test)]
mod placement_tests {
    use super::{GENERATION_ROOM, ROOM_UNDER, placement_limit};

    #[test]
    fn generation_keeps_room_on_cards_of_twelve_gb_and_under() {
        let small = 6404 << 20; // a tester's 8 GB laptop's budget
        assert_eq!(placement_limit(small, false), small / 10 * 8);
        assert_eq!(placement_limit(small, true), small / 10 * 8 - GENERATION_ROOM);
        let twelve = 10514 << 20; // a tester's 12 GB card's budget
        assert_eq!(placement_limit(twelve, false), twelve / 10 * 8);
        assert_eq!(placement_limit(twelve, true), twelve / 10 * 8 - GENERATION_ROOM);
        let large = 15 << 30;
        assert_eq!(placement_limit(large, true), large / 10 * 8);
        assert_eq!(placement_limit(ROOM_UNDER, true), ROOM_UNDER / 10 * 8);
        assert_eq!(placement_limit(256 << 20, true), 0);
    }
}

#[cfg(test)]
mod fg_step_tests {
    use super::{FgStep, fg_step_of, fg_step_to};

    /// The player's frame generation is theirs (owner 12-18): by default a
    /// large card's is never touched and a small card's is never switched
    /// off; `LARP_PRESSURE_FG=1` is the rule before.
    #[test]
    fn memory_pressure_keeps_the_players_frame_generation() {
        let d = fg_step_of(None);
        assert_eq!(d, FgStep::SmallTo2x);
        assert_eq!(fg_step_of(Some(" 1 ")), FgStep::Old);
        assert_eq!(fg_step_of(Some("0")), FgStep::Never);
        // A 16 GB card with the textures at their lowest, at 3x and at 2x.
        assert_eq!(fg_step_to(d, false, true, 2), None);
        assert_eq!(fg_step_to(d, false, true, 1), None);
        // A small card: down to 2x, never off.
        assert_eq!(fg_step_to(d, true, false, 3), Some(1));
        assert_eq!(fg_step_to(d, true, true, 1), None);
        assert_eq!(fg_step_to(d, true, true, 0), None);
        // As before 12-18.
        assert_eq!(fg_step_to(FgStep::Old, false, true, 2), Some(1));
        assert_eq!(fg_step_to(FgStep::Old, false, true, 1), Some(0));
        assert_eq!(fg_step_to(FgStep::Old, false, false, 2), None);
        assert_eq!(fg_step_to(FgStep::Never, true, true, 3), None);
    }
}
