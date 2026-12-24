//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let asked = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    ASKED_US.store(asked.as_micros() as u64, Ordering::Relaxed);
    let interval = with_cap(asked);
    tracing::info!(?asked, ?interval, "frame interval: asked by the title");
    start_clock(interval);
    S_OK
}

/// The frame-rate cap's interval when it is above the title's 60 (`frame_rate` 90 or 120), in
/// microseconds; 0: the title's own interval. The title takes a cap above 60 into its settings
/// (and its game clock's least step) but still asks for a sixtieth of a second a frame.
static CAP_US: AtomicU64 = AtomicU64::new(0);
/// The interval the title last asked for, in microseconds (0: none yet).
static ASKED_US: AtomicU64 = AtomicU64::new(0);

/// The title's settings were applied with a frame-rate cap of `fps` a second (at the start and
/// at each change in its menus or ours): above 60, the clock ticks at it.
pub fn set_rate_cap(fps: u32) {
    let cap = if fps > 60 { 1_000_000 / u64::from(fps) } else { 0 };
    if CAP_US.swap(cap, Ordering::Relaxed) == cap {
        return;
    }
    tracing::info!(fps, "frame interval: the frame-rate cap {}", if cap == 0 { "is the title's own" } else { "is above 60: the clock ticks at it" });
    let asked = ASKED_US.load(Ordering::Relaxed);
    if asked != 0 {
        start_clock(with_cap(Duration::from_micros(asked)));
    }
}

/// `asked`, or the cap's interval where that is shorter.
fn with_cap(asked: Duration) -> Duration {
    match CAP_US.load(Ordering::Relaxed) {
        0 => asked,
        cap => asked.min(Duration::from_micros(cap)),
    }
}

/// The clock ticks every `interval` from now.
fn start_clock(interval: Duration) {
    // A new interval starts from now, after the last tick handed out.
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    let first = first.max(TICK_PACED.load(Ordering::Relaxed));
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
}

/// The clock's interval now (a sixtieth before the title set one).
fn clock_interval() -> Duration {
    clock().as_ref().map_or(SIXTIETH, |c| c.interval)
}

/// The clock's interval, microseconds: a frame's budget (what the frame-rate setting asks).
pub(crate) fn budget_us() -> u32 {
    clock_interval().as_micros().min(u128::from(u32::MAX)) as u32
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Draws run on the host so far (what the frame line's draws/frame counts):
/// a loading screen draws a few a frame, the world thousands.
pub fn draws() -> u64 {
    crate::draw::drawn()
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration) {
    next_tick_after(last(kind))
}

/// [`next_tick`] for the waits whose last tick `last` holds.
fn next_tick_after(last: &AtomicU64) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: SIXTIETH,
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last.load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

/// Pacing at the game tick (`LARP_PACE_AT_TICK`, on unless `0`): the frame clock's wait is
/// made where the title's update thread begins a game tick, just before the tick reads the pads,
/// in place of the blocking waits for the flip and vblank before each present. Paced there, a
/// built frame goes on to the card and the display at once; paced at the present (the console's
/// way, where its display takes frames as they come), every frame waited there a tick, and the
/// update thread ran up to a frame or two ahead of it, so a press reached the screen two to three
/// frames late (at 60 a second, 35 to 50 ms more than needed). As NVIDIA Reflex's frame limit
/// does, and with or without Reflex. Where no game tick runs (the loading screens, the title's
/// menus before the world) the waits before the present pace as before.
fn pace_at_tick() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PACE_AT_TICK").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "frame pacing: at the game tick, before it reads the pads (LARP_PACE_AT_TICK=0: at the present, as before)");
        on
    })
}

/// The last tick a game tick began on.
static TICK_PACED: AtomicU64 = AtomicU64::new(0);
/// When a game tick was last paced, in microseconds since [`START`] (0: never).
static PACED_AT_US: AtomicU64 = AtomicU64::new(0);
static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

/// The title's update thread is about to run a game tick: with pacing at the tick on, it waits
/// for the frame clock's next tick here. A tick begun late (the frame before took longer than a
/// tick) begins at once, on the tick that passed.
pub fn pace_tick() {
    if !pace_at_tick() {
        return;
    }
    if crate::reflex::limits() {
        // Reflex's own limiter holds the cap in its sleep, which follows
        // (`LARP_REFLEX_LIMIT=1`): no wait of ours, and the waits before the
        // present do not pace either.
        PACED_AT_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    let _zone = larp_tracy::zone!("frame pacing: the wait before the game tick");
    let (mut tick, mut wait) = next_tick_after(&TICK_PACED);
    if tick > TICK_PACED.load(Ordering::Relaxed) + 1 {
        tick -= 1;
        wait = Duration::ZERO;
    }
    crate::framewaits::slept(wait.as_micros() as u64);
    // Smoothing (`LARP_PACE_SMOOTH`): a tick begins no sooner than the target after the one before.
    // The adaptive one (`LARP_PACE_ADAPT`) holds it to the mean interval instead.
    let extra = crate::pacesmooth::extra_wait(wait, clock_interval()).max(crate::paceadapt::extra_wait(wait, clock_interval()));
    let total = wait + extra;
    crate::longframe::add(crate::longframe::Item::PaceWait, total.as_micros() as u64);
    if !total.is_zero() {
        std::thread::sleep(total);
    }
    if !extra.is_zero() {
        // Past the tick the clock would have begun on: the one now.
        let (now_tick, _) = next_tick_after(&TICK_PACED);
        tick = tick.max(now_tick.saturating_sub(1));
    }
    crate::pacesmooth::began();
    crate::paceadapt::began();
    TICK_PACED.fetch_max(tick, Ordering::Relaxed);
    PACED_AT_US.store(now_us(), Ordering::Relaxed);
}

/// Per wait kind, when a wait was last let through (microseconds since [`START`]). Let through,
/// a wait still keeps half the clock's interval from the one before: presents of a loading
/// screen's own beside the ticks (at a change of the game's state; one run went to 128 a second
/// there) come no faster than twice the cap. Counting one present a tick instead held every
/// present that came close after another to the next tick (12-09 lagCB2: 31 to 65 ms from the
/// pad read to the present, as against 23 to 29).
static LET_THROUGH_US: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A game tick was paced lately (within four of the clock's intervals): the waits before the
/// present do not pace too.
fn paced_at_tick() -> bool {
    let at = PACED_AT_US.load(Ordering::Relaxed);
    at != 0 && now_us().saturating_sub(at) < 4 * clock_interval().as_micros() as u64
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    larp_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait) = next_tick(kind);
    // Paced at the game tick: the flip and vblank waits before the present end at once.
    if !origin && paced_at_tick() {
        let half = clock_interval().as_micros() as u64 / 2;
        let through = &LET_THROUGH_US[(kind as usize).min(2)];
        let gap = now_us().saturating_sub(through.load(Ordering::Relaxed));
        if gap < half {
            std::thread::sleep(Duration::from_micros(half - gap));
        }
        through.store(now_us(), Ordering::Relaxed);
        last(kind).fetch_max(tick.saturating_sub(1), Ordering::Relaxed);
        return S_OK;
    }
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if limit < clock_interval() {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    if limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    crate::framewaits::slept(wait.min(limit).as_micros() as u64);
    let hr = if wait > limit {
        std::thread::sleep(limit);
        TIMEOUT
    } else {
        std::thread::sleep(wait);
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        larp_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::threadcpu::start_once();
        crate::cardmem::pressure_tick(frame);
        crate::stall::start();
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}
