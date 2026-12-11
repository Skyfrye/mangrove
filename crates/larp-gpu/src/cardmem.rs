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
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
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
    l.figures = crate::host::host().and_then(|h| h.video_memory()).map(|[system, used, _, shared]| {
        let system = emulated_system(system);
        Figures { budget: if asked == 0 { system } else { system.min(asked) }, system, used, shared }
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    if let Some(f) = l.figures {
        SMALL.store(f.system < SMALL_CARD, Relaxed);
    }
    PLACED_SINCE.store(0, Relaxed);
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    if let Some(f) = l.figures {
        give_back(f);
        pressure(f);
    }
    (l.figures, l.heaps)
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

/// Whether give-back mode is on ([`give_back`]): the card's empty heaps
/// are let go at once (no spare kept), and the kept textures are held small.
pub(crate) fn giving_back() -> bool {
    GIVING_BACK.load(Relaxed)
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
    if f.system >= SMALL_CARD || !give_back_on() {
        return;
    }
    let mb = |b: u64| b >> 20;
    let moved = MOVED_SAID.load(Relaxed);
    let goal = f.target().saturating_sub(moved);
    let over = f.used > goal;
    let now = Instant::now();
    let mut g = GIVE_BACK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(began) = g.began else {
        if !over {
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
        let spares = crate::heaps::let_go_card_spares();
        g.spares = spares;
        tracing::warn!(
            used_mb = mb(f.used),
            budget_mb = mb(f.budget),
            "card memory: give-back mode begins (LARP_GIVE_BACK): over the target{} by {} MB for {} s; goal {} MB (the \
             target {} MB less {} MB the system moved off the card); {} MB of empty placed-buffer heaps let go; the \
             streamed textures' heaps compacted at speed, kept textures held small, no copies of title memory on the card, \
             texture levels only after {} s; {}",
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
/// `LARP_PRESSURE_DROP=0` leaves them.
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
    let small = f.system < SMALL_CARD;
    let (limit, after, over) =
        if small { (f.target(), PRESSURE_AFTER_SMALL, "target") } else { (f.budget, PRESSURE_AFTER, "budget") };
    let mut since = OVER_SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if f.used <= limit {
        *since = None;
        return;
    }
    let at = *since.get_or_insert_with(Instant::now);
    if at.elapsed() < after {
        return;
    }
    // Frame generation's step (`LARP_PRESSURE_FG=0` keeps it as set): its
    // targets take 0.3-0.7 GB of the card outside the layer's pools (b28 at
    // 4x: 1,834 MB against 840-1,150 without). A tester's RTX 5050 laptop
    // (8 GB) at 3x went from 37 to 160-220 ms a frame for the rest of the
    // run once the system moved the game's memory off the card (build 29,
    // 12-10). Down to one generated frame, then off, a step each time the
    // card stays over for `after` again. On a small card it goes before the
    // streamed textures' levels (STUTTER.md fix 2), and off gives its
    // resources back there (`crate::streamline` `keep_when_off`); on a large
    // one it goes once they are at their lowest.
    static FG_KEPT: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("LARP_PRESSURE_FG").is_ok_and(|v| v.trim() == "0"));
    let lowest = texture_drop() >= MOST_PRESSURE_DROP;
    let generated = crate::dlssfg::generated_each();
    if (small || lowest) && generated > 0 && !*FG_KEPT {
        let to = if generated > 1 { 1 } else { 0 };
        crate::dlssfg::ask(to);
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
    let level = PRESSURE_DROP.fetch_add(1, Relaxed) + 1;
    *since = Some(Instant::now());
    tracing::warn!(
        used_mb = f.used >> 20,
        budget_mb = f.budget >> 20,
        "card memory: over the {over} for {} s; streamed textures {level} level(s) more below (LARP_PRESSURE_DROP=0 keeps them); {}",
        after.as_secs(),
        detail(&f)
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
    if asked < MOST_TEXTURE_DROP && crate::dlssfg::generated_each() > 0 && (SMALL.load(Relaxed) || NO_ROOM.load(Relaxed)) {
        if !FG_DROP_SAID.swap(true, Relaxed) {
            tracing::info!(
                "card memory: streamed textures a level more below while frames are generated on a card under {} MB",
                SMALL_CARD >> 20
            );
        }
        return asked + 1;
    }
    asked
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

/// The system's budget `system`, or [`emulated`]'s where that is lower.
pub(crate) fn emulated_system(system: u64) -> u64 {
    emulated().map_or(system, |e| system.min(e))
}

/// Whether a card whose system budget is `system` is a small one
/// ([`SMALL_CARD`]), with [`emulated`].
pub(crate) fn small_system(system: u64) -> bool {
    emulated_system(system) < SMALL_CARD
}
/// Whether the system's budget at the last look was under [`SMALL_CARD`].
static SMALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the card was a small one ([`SMALL_CARD`], [`emulated`] counted)
/// at the last look at the system (false before the first).
pub(crate) fn small_now() -> bool {
    SMALL.load(Relaxed)
}
/// Whether Streamline said frame generation had no room on the card.
static NO_ROOM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Streamline said frame generation had no room on the card
/// (eWarnOutOfVRAM): it takes a texture level more from now on.
pub(crate) fn out_of_card_memory() {
    NO_ROOM.store(true, Relaxed);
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
    f.used + grown + bytes <= f.target()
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
    reserve_placement(&PLACED_SINCE, f.used, f.budget / 10 * 8, bytes)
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
        None => figures().is_some_and(|f| *BY_BUDGET.get_or_init(|| f.budget < SHARE_UNDER)),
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
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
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
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

/// Whether the shown window is the active one ([`front`]).
static FRONT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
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
    LINE_ASKED.store(true, Relaxed);
    let state = if active { "in front again" } else { "no longer in front" };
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

    /// A shared-memory rise is a move only near or over the card's budget.
    #[test]
    fn a_move_needs_the_card_near_its_budget() {
        const MB: u64 = 1 << 20;
        assert!(!looks_moved(9210 * MB, 15209 * MB));
        assert!(looks_moved(6829 * MB, 6758 * MB));
        assert!(looks_moved(6300 * MB, 6758 * MB));
        assert!(!looks_moved(6000 * MB, 6758 * MB));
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
