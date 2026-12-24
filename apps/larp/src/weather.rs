//! The title's dynamic weather and season schedule, fixed where it locks up
//! (on by default, `LARP_WEATHER_FIX=0` leaves it out; user 12-09 "all the fixes on",
//! not yet checked through a mission in game). Ported from DelusionalWizard/Delusion
//! d81f6c1 (sov87 larp-weather-fix, GPL-3.0-or-later), its season-sync part
//! left out (it needs story conditions written into the table).
//!
//! The title's weather runs on a schedule: weather sets (cycles), each with
//! seasons, each season a list of day patterns, each pattern a day's types
//! with the times they begin (a generic type and its seasonal variant side
//! by side). Scripts force a type, run an overtime transition to it, and
//! hand back to the schedule by shifting it (`day_offset`, `time_offset`) so
//! that it shows the forced type now. Where that goes wrong the weather
//! stays forced or frozen for good, and only a reload clears it:
//!
//! 1. The weather-type native's overtime path passes `persist = 1` whatever
//!    the script asked: the patch passes the script's flag.
//! 2. a. The handoff's lookup scans only the seasonal variants, so a
//!    generic type is never found and the handoff without fallback leaves
//!    the type forced: the detour also looks among the generic types of the
//!    active season and through the generic/seasonal pairs of all loaded
//!    patterns (built at run time from the title's tables). Its day offset
//!    can come out negative (and push the date before 1970): made positive.
//!    b. A handoff without fallback that found nothing falls back to the
//!    dynamic schedule (also when overtime ends into it).
//!    c. `CLEAR_WEATHER_TYPE_PERSIST` during an overtime also clears the
//!    overtime's persist flag.
//! 3. a. The overtime's stage-2 release probes the schedule and sets its
//!    hold timer from the clock without the schedule's shift, while the
//!    title checks the timer in the shifted clock: both in the shifted clock.
//!    b. A hold timer more than a day ahead of the shifted clock (from a and
//!    from saves) is cleared. c. Forecasts include `time_offset`.
//! 4. The day before day 0 is `(0 - 1) % days` unsigned, another day's
//!    pattern: wrapped to the last day.
//! 5. `_RESET_WEATHER_OVERRIDES` is an empty lock/unlock: it clears the
//!    forced type, the freeze and a persisting overtime.
//! 7. In free roam (not on a mission, no atmosphere presets, nothing in
//!    flight) a forced type or freeze still held after a grace period of
//!    running clock is let go (15 s after a mission, 30 s after a save,
//!    120 s otherwise; `LARP_WEATHER_WATCHDOG=0` leaves it out).
//!
//! The source's fix 6 moved the season forward to the story's from a list
//! of story-condition hashes; the title has no table that links the two, so
//! it is not here. Every hook place, call and global is in
//! `larp_game::hooks::Weather`, compared before any of them goes in.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use larp_game::hooks::{Function, Weather};

/// Weather type indices the run-time map covers, and the sets and seasons.
const TYPES: usize = 256;
const SETS: usize = 8;
const SEASONS: usize = 8;

const POST_MISSION_GRACE_SEC: f32 = 15.0;
const POST_SAVE_GRACE_SEC: f32 = 30.0;
const FREE_ROAM_GRACE_SEC: f32 = 120.0;
const RECENT: Duration = Duration::from_secs(600);
const CLOCK_RUNNING: Duration = Duration::from_secs(5);

struct At {
    w: Weather,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

fn at() -> &'static At {
    AT.get().expect("weather hooks placed after the table is known")
}

// The functions as they were (`larp_loader::detour`).
static CLEAR_WEATHER_PERSIST: AtomicUsize = AtomicUsize::new(0);
static RESET_WEATHER_OVERRIDES: AtomicUsize = AtomicUsize::new(0);
static FIND_WEATHER_IN_SEASON: AtomicUsize = AtomicUsize::new(0);
static HANDOFF_TO_DYNAMIC: AtomicUsize = AtomicUsize::new(0);
static EVAL_OFFSET_HOURS: AtomicUsize = AtomicUsize::new(0);
static PREV_DAY_PATTERN: AtomicUsize = AtomicUsize::new(0);
static UPDATE_DYNAMIC: AtomicUsize = AtomicUsize::new(0);
static UPDATE_OVERTIME: AtomicUsize = AtomicUsize::new(0);
static CLOCK_SAVE: AtomicUsize = AtomicUsize::new(0);
static CLOCK_LOAD: AtomicUsize = AtomicUsize::new(0);

static DAY0_WRAPS: AtomicU32 = AtomicU32::new(0);
static WATCHDOG_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// What to call for `f` as it was: its detour's copy, or the function
/// itself when its detour did not go in (a detour that fails leaves the
/// code as it was).
fn original(slot: &AtomicUsize, f: &Function) -> usize {
    match slot.load(Ordering::Acquire) {
        0 => at().base + f.rva,
        o => o,
    }
}

// ---------------------------------------------------------------------------
// The title's layouts
// ---------------------------------------------------------------------------

/// The title's date (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Date {
    weekday: i32,
    day: i32,
    month: i32,
    year: i32,
    hour: i32,
    minute: i32,
    second: i32,
    ms: i32,
}

/// (set, season, day) indices.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DayState {
    cycle: u32,
    season: u32,
    day: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EvalOut {
    prev_type: u32,
    next_type: u32,
    interp: f32,
}

/// A season of a weather set: its hash, its day of the year, its day
/// patterns' indices (40 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct Cycle {
    hash: u32,
    day_of_year: i32,
    days: *const u32,
    count: u16,
    capacity: u16,
    _pad: [u8; 16],
}

/// A weather set: its hash and seasons (24 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct Set {
    hash: u32,
    _pad0: u32,
    cycles: *const Cycle,
    count: u16,
    capacity: u16,
    _pad1: u32,
}

/// A day pattern (80 bytes): generic types (+0x10), their seasonal
/// variants (+0x20) and the fractions of the day they begin at (+0x30).
#[repr(C)]
#[derive(Clone, Copy)]
struct DayPattern {
    _header: [u8; 16],
    generic: *const u32,
    count_generic: u16,
    _cap_g: u16,
    _pad_g: u32,
    seasonal: *const u32,
    count_seasonal: u16,
    _cap_s: u16,
    _pad_s: u32,
    begins: *const f32,
    count_begins: u16,
    _cap_b: u16,
    _pad_b: u32,
    _tail: [u8; 16],
}

const _: () = assert!(size_of::<Date>() == 32);
const _: () = assert!(size_of::<Cycle>() == 40);
const _: () = assert!(size_of::<Set>() == 24);
const _: () = assert!(size_of::<DayPattern>() == 80);
const _: () = assert!(std::mem::offset_of!(DayPattern, seasonal) == 0x20);
const _: () = assert!(std::mem::offset_of!(DayPattern, begins) == 0x30);

/// # Safety
/// `addr` is readable for `T`.
unsafe fn get<T: Copy>(addr: usize) -> T {
    unsafe { (addr as *const T).read_unaligned() }
}

/// # Safety
/// `addr` is writable for `T`.
unsafe fn put<T>(addr: usize, value: T) {
    unsafe { (addr as *mut T).write_unaligned(value) }
}

/// The title's functions the detours call, by the table.
impl At {
    fn g(&self, rva: usize) -> usize {
        self.base + rva
    }

    fn f(&self, f: &Function) -> usize {
        self.base + f.rva
    }

    unsafe fn lock(&self) {
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(self.f(&self.w.calls.lock)) };
        f(self.g(self.w.globals.script_lock));
    }

    unsafe fn unlock(&self) {
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(self.f(&self.w.calls.unlock)) };
        f(self.g(self.w.globals.script_lock));
    }

    unsafe fn ms_per_game_minute(&self) -> i32 {
        let f: extern "system" fn() -> i32 = unsafe { std::mem::transmute(self.f(&self.w.calls.ms_per_game_minute)) };
        f()
    }

    unsafe fn eval_at_date(&self, date: *mut Date, state: *mut DayState, out: *mut EvalOut) {
        let f: extern "system" fn(*mut Date, *mut DayState, *mut EvalOut) -> u64 =
            unsafe { std::mem::transmute(self.f(&self.w.calls.eval_at_date)) };
        f(date, state, out);
    }

    unsafe fn clear_forced(&self) {
        let f: extern "system" fn() -> u64 = unsafe { std::mem::transmute(self.f(&self.w.calls.clear_forced)) };
        f();
    }

    unsafe fn start_overtime(&self, ty: u32, seconds: f32, persist_after: u8) {
        let f: extern "system" fn(u32, f32, u8) = unsafe { std::mem::transmute(self.f(&self.w.calls.start_overtime)) };
        f(ty, seconds, persist_after);
    }

    unsafe fn segment_end(&self, state: *const DayState, fraction: f32) -> f32 {
        let f: extern "system" fn(*const DayState, f32) -> f32 =
            unsafe { std::mem::transmute(self.f(&self.w.calls.segment_end)) };
        f(state, fraction)
    }

    unsafe fn segment_start(&self, state: *const DayState, fraction: f32) -> f32 {
        let f: extern "system" fn(*const DayState, f32) -> f32 =
            unsafe { std::mem::transmute(self.f(&self.w.calls.segment_start)) };
        f(state, fraction)
    }

    unsafe fn time_scale_at(&self, fraction: f32) -> f32 {
        let f: extern "system" fn(f32) -> f32 = unsafe { std::mem::transmute(self.f(&self.w.calls.time_scale_at)) };
        f(fraction)
    }

    unsafe fn day_fraction_to_hms(&self, fraction: f32, h: *mut u32, m: *mut u32, s: *mut u32) {
        let f: extern "system" fn(f32, *mut u32, *mut u32, *mut u32) =
            unsafe { std::mem::transmute(self.f(&self.w.calls.day_fraction_to_hms)) };
        f(fraction, h, m, s);
    }

    unsafe fn diff_seconds(&self, a: *const Date, b: *const Date) -> i32 {
        let f: extern "system" fn(*const Date, *const Date) -> i32 =
            unsafe { std::mem::transmute(self.f(&self.w.calls.diff_seconds)) };
        f(a, b)
    }

    unsafe fn add_seconds(&self, date: *mut Date, seconds: i32) {
        let f: extern "system" fn(*mut Date, i32) -> u64 = unsafe { std::mem::transmute(self.f(&self.w.calls.add_seconds)) };
        f(date, seconds);
    }

    unsafe fn add_days(&self, date: *mut Date, days: i32) {
        let f: extern "system" fn(*mut Date, i32) -> u64 = unsafe { std::mem::transmute(self.f(&self.w.calls.add_days)) };
        f(date, days);
    }

    unsafe fn epoch_seconds(&self, date: *const Date) -> i32 {
        let f: extern "system" fn(*const Date, u32) -> i32 =
            unsafe { std::mem::transmute(self.f(&self.w.calls.epoch_seconds)) };
        f(date, 1970)
    }

    unsafe fn days_since_1970(&self, date: *const Date) -> i32 {
        let f: extern "system" fn(*const Date, u32) -> i32 =
            unsafe { std::mem::transmute(self.f(&self.w.calls.days_since_year)) };
        f(date, 1970)
    }

    /// The clock moved by the schedule's shift (where the title checks the
    /// hold timer, title+0x23710A0).
    unsafe fn shifted_clock(&self) -> Date {
        let g = &self.w.globals;
        unsafe {
            let mut d = get::<Date>(self.g(g.clock));
            self.add_days(&mut d, get::<i32>(self.g(g.day_offset)));
            self.add_seconds(&mut d, (get::<f32>(self.g(g.time_offset)) * 86_400.0) as i32);
            d
        }
    }
}

// ---------------------------------------------------------------------------
// Pure helpers (tested below)
// ---------------------------------------------------------------------------

fn day_fraction(d: &Date) -> f32 {
    let h = d.hour as f32 + d.minute as f32 / 60.0 + d.second as f32 / 3600.0 + d.ms as f32 / 3_600_000.0;
    h / 24.0
}

fn clock_is_valid(c: &Date) -> bool {
    (1970..2600).contains(&c.year)
        && (0..12).contains(&c.month)
        && (1..=31).contains(&c.day)
        && (0..24).contains(&c.hour)
        && (0..60).contains(&c.minute)
        && (0..60).contains(&c.second)
}

/// The day before `day` in a season of `days` days, wrapping at day 0.
fn prev_day(day: u32, days: u32) -> u32 {
    (day % days + days - 1) % days
}

/// A found day offset made non-negative (the schedule repeats every `days`
/// days), and a day further if it would still put the date before 1970.
fn positive_day_offset(mut offset: i32, days: i32, days_since_1970: i32, time_offset: f32) -> i32 {
    offset = offset.rem_euclid(days);
    if days_since_1970 + offset <= 0 && time_offset < 0.0 {
        offset += days;
    }
    offset
}

/// Whether a hold timer is expired or further ahead than a day.
fn hold_is_stale(hold: i32, now: i32) -> bool {
    let (hold, now) = (i64::from(hold), i64::from(now));
    hold < now || hold > now + 86_400
}

/// The title's completion test for an overtime's stage 1.
fn overtime_completes(left_ms: f32, total_ms: f32) -> bool {
    1.0f32 - (left_ms / total_ms).min(1.0) >= 1.0
}

/// In the generic types of `patterns` (the season's days from `first`),
/// the first day that shows `ty` and the begin nearest `now` on it, as
/// (days ahead, fraction of a day from now; within 0.01 is now).
fn find_generic(days: &[&DayPattern], first: usize, ty: u32, now: f32) -> Option<(i32, f32)> {
    let n = days.len();
    for d in 0..n {
        let p = days[(first + d) % n];
        if p.generic.is_null() || p.begins.is_null() || p.count_generic == 0 || p.count_begins < p.count_generic {
            continue;
        }
        let mut best: Option<f32> = None;
        for j in 0..usize::from(p.count_generic) {
            // SAFETY: the title's arrays of their counts.
            if unsafe { *p.generic.add(j) } == ty {
                let begin = unsafe { *p.begins.add(j) };
                if best.is_none_or(|b| (begin - now).abs() < (b - now).abs()) {
                    best = Some(begin);
                }
            }
        }
        if let Some(begin) = best {
            let mut diff = begin - now;
            if diff.abs() < 0.01 {
                diff = 0.0;
            }
            return Some((d as i32, diff));
        }
    }
    None
}

/// The generic/seasonal pairs of the loaded day patterns, by set and
/// season: which generic type a seasonal one is a variant of, and which
/// seasonal variant a generic type has in each season.
struct SeasonMap {
    key: (usize, usize, u16, u16),
    generic_of: [i16; TYPES],
    seasonal_of: Box<[[i16; SETS * SEASONS]; TYPES]>,
}

impl SeasonMap {
    /// # Safety
    /// `sets` holds `set_count` sets and `patterns` `pattern_count`
    /// patterns, each with the arrays its counts say.
    unsafe fn build(sets: *const Set, set_count: u16, patterns: *const DayPattern, pattern_count: u16) -> Self {
        let mut map = SeasonMap {
            key: (sets as usize, patterns as usize, set_count, pattern_count),
            generic_of: [-1; TYPES],
            seasonal_of: Box::new([[-1; SETS * SEASONS]; TYPES]),
        };
        if sets.is_null() || patterns.is_null() {
            return map;
        }
        for ci in 0..usize::from(set_count).min(SETS) {
            let set = unsafe { *sets.add(ci) };
            if set.cycles.is_null() {
                continue;
            }
            for si in 0..usize::from(set.count).min(SEASONS) {
                let cyc = unsafe { *set.cycles.add(si) };
                if cyc.days.is_null() {
                    continue;
                }
                for d in 0..usize::from(cyc.count) {
                    let pi = unsafe { *cyc.days.add(d) } as usize;
                    if pi >= usize::from(pattern_count) {
                        continue;
                    }
                    let p = unsafe { *patterns.add(pi) };
                    if p.generic.is_null() || p.seasonal.is_null() {
                        continue;
                    }
                    for j in 0..usize::from(p.count_generic.min(p.count_seasonal)) {
                        let a = unsafe { *p.generic.add(j) } as usize;
                        let b = unsafe { *p.seasonal.add(j) } as usize;
                        if a < TYPES && b < TYPES {
                            if map.generic_of[b] < 0 {
                                map.generic_of[b] = a as i16;
                            }
                            let slot = &mut map.seasonal_of[a][ci * SEASONS + si];
                            if *slot < 0 {
                                *slot = b as i16;
                            }
                        }
                    }
                }
            }
        }
        map
    }

    /// The variant of `ty` to look for in season (ci, si), and the generic
    /// type to look for among the season's generic types when it has none.
    fn candidates(&self, ty: i32, ci: usize, si: usize) -> (Option<i32>, Option<i32>) {
        if !(0..TYPES as i32).contains(&ty) || ci >= SETS || si >= SEASONS {
            return (None, None);
        }
        let slot = ci * SEASONS + si;
        let direct = self.seasonal_of[ty as usize][slot];
        if direct >= 0 {
            return (Some(i32::from(direct)), None);
        }
        let generic = self.generic_of[ty as usize];
        if generic < 0 {
            return (None, None);
        }
        let via = self.seasonal_of[generic as usize][slot];
        if via >= 0 { (Some(i32::from(via)), None) } else { (None, Some(i32::from(generic))) }
    }
}

static SEASON_MAP: Mutex<Option<SeasonMap>> = Mutex::new(None);

// ---------------------------------------------------------------------------
// The title's tables
// ---------------------------------------------------------------------------

/// The active season of the loaded tables, if they are there.
struct Active {
    ci: usize,
    si: usize,
    cycle: Cycle,
}

unsafe fn active(t: &At) -> Option<Active> {
    let g = &t.w.globals;
    unsafe {
        let set_count = get::<u16>(t.g(g.weather_set_count));
        let pattern_count = get::<u16>(t.g(g.day_pattern_count));
        let sets = get::<*const Set>(t.g(g.weather_sets));
        let patterns = get::<*const DayPattern>(t.g(g.day_patterns));
        if set_count == 0 || pattern_count == 0 || sets.is_null() || patterns.is_null() {
            return None;
        }
        let ci = get::<u32>(t.g(g.cycle)) as usize;
        let si = get::<u32>(t.g(g.season)) as usize;
        if ci >= usize::from(set_count) {
            return None;
        }
        let set = *sets.add(ci);
        if set.cycles.is_null() || si >= usize::from(set.count) {
            return None;
        }
        let cycle = *set.cycles.add(si);
        (!cycle.days.is_null() && cycle.count > 0).then_some(Active { ci, si, cycle })
    }
}

/// Runs `f` with the season map of the loaded tables (built again when
/// the tables move).
unsafe fn with_season_map<R>(t: &At, f: impl FnOnce(&SeasonMap) -> R) -> R {
    let g = &t.w.globals;
    let (sets, patterns, set_count, pattern_count) = unsafe {
        (
            get::<*const Set>(t.g(g.weather_sets)),
            get::<*const DayPattern>(t.g(g.day_patterns)),
            get::<u16>(t.g(g.weather_set_count)),
            get::<u16>(t.g(g.day_pattern_count)),
        )
    };
    let key = (sets as usize, patterns as usize, set_count, pattern_count);
    let mut map = SEASON_MAP.lock().unwrap_or_else(|e| e.into_inner());
    if map.as_ref().is_none_or(|m| m.key != key) {
        // SAFETY: the title's loaded tables, with their counts.
        *map = Some(unsafe { SeasonMap::build(sets, set_count, patterns, pattern_count) });
        tracing::debug!(sets = set_count, patterns = pattern_count, "weather: generic/seasonal pairs read from the title's day patterns");
    }
    f(map.as_ref().expect("built above"))
}

/// The active season's generic types searched for `ty` from today.
unsafe fn find_in_active_generic(t: &At, a: &Active, ty: i32) -> Option<(i32, f32)> {
    if ty < 0 {
        return None;
    }
    let g = &t.w.globals;
    unsafe {
        let clock = get::<Date>(t.g(g.clock));
        if !clock_is_valid(&clock) {
            return None;
        }
        let patterns = get::<*const DayPattern>(t.g(g.day_patterns));
        let count = usize::from(get::<u16>(t.g(g.day_pattern_count)));
        let n = usize::from(a.cycle.count);
        let mut days = Vec::with_capacity(n);
        for d in 0..n {
            let pi = *a.cycle.days.add(d) as usize;
            if pi >= count {
                return None;
            }
            days.push(&*patterns.add(pi));
        }
        let first = (t.days_since_1970(&clock).max(0) as usize) % n;
        find_generic(&days, first, ty as u32, day_fraction(&clock))
    }
}

fn preset_count(t: &At) -> u32 {
    // SAFETY: the title's global, a pointer to its preset map or null.
    unsafe {
        let map = get::<usize>(t.g(t.w.globals.preset_map));
        if map == 0 { 0 } else { get::<u32>(map + 4) }
    }
}

// ---------------------------------------------------------------------------
// The detours
// ---------------------------------------------------------------------------

/// Fix 2a: generic types found too, and the day offset non-negative.
extern "system" fn find_weather_in_season(ty: i32, day_out: *mut i32, time_out: *mut f32) -> u8 {
    let t = at();
    let orig: extern "system" fn(i32, *mut i32, *mut f32) -> u8 =
        unsafe { std::mem::transmute(original(&FIND_WEATHER_IN_SEASON, &t.w.find_weather_in_season)) };
    let mut found = orig(ty, day_out, time_out);
    if day_out.is_null() || time_out.is_null() {
        return found;
    }
    // SAFETY: the title's tables and globals; its out pointers.
    unsafe {
        let Some(a) = active(t) else { return found };
        if found == 0 {
            if let Some((d, f)) = find_in_active_generic(t, &a, ty) {
                (*day_out, *time_out) = (d, f);
                found = 1;
                tracing::debug!("weather: type {ty} found among the season's generic types (set {}, season {})", a.ci, a.si);
            }
        }
        if found == 0 {
            let (variant, generic) = with_season_map(t, |m| m.candidates(ty, a.ci, a.si));
            if let Some(v) = variant.filter(|&v| v != ty) {
                found = orig(v, day_out, time_out);
                if found != 0 {
                    tracing::debug!("weather: type {ty} found as its season's variant {v} (set {}, season {})", a.ci, a.si);
                }
            } else if let Some(gen_ty) = generic {
                if let Some((d, f)) = find_in_active_generic(t, &a, gen_ty) {
                    (*day_out, *time_out) = (d, f);
                    found = 1;
                    tracing::debug!("weather: type {ty} found as generic type {gen_ty} (set {}, season {})", a.ci, a.si);
                }
            }
        }
        if found != 0 {
            let clock = get::<Date>(t.g(t.w.globals.clock));
            let since = if clock_is_valid(&clock) { t.days_since_1970(&clock) } else { 1 };
            *day_out = positive_day_offset(*day_out, i32::from(a.cycle.count), since, *time_out);
        }
    }
    found
}

/// Fix 2b: a handoff without fallback that leaves the type forced falls
/// back to the dynamic schedule.
extern "system" fn handoff_to_dynamic(ty: i32, allow_fallback: u8) {
    let t = at();
    let orig: extern "system" fn(i32, u8) =
        unsafe { std::mem::transmute(original(&HANDOFF_TO_DYNAMIC, &t.w.handoff_to_dynamic)) };
    orig(ty, allow_fallback);
    let g = &t.w.globals;
    // SAFETY: the title's globals and functions, on its weather's thread.
    unsafe {
        if allow_fallback == 0 && get::<i32>(t.g(g.forced_type)) >= 0 && get::<i32>(t.g(g.overtime_type)) == -1 {
            tracing::debug!("weather: type {ty} not in the schedule, handed back with fallback");
            orig(ty, 1);
            if get::<i32>(t.g(g.forced_type)) >= 0 && get::<i32>(t.g(g.overtime_type)) == -1 {
                t.clear_forced();
            }
        }
    }
}

/// Fix 2c: `CLEAR_WEATHER_TYPE_PERSIST` during an overtime also clears the
/// overtime's persist flag.
extern "system" fn clear_weather_persist() {
    let t = at();
    let g = &t.w.globals;
    // SAFETY: the title's globals; the native holds the script lock.
    unsafe {
        let over = get::<i32>(t.g(g.overtime_type));
        if get::<i32>(t.g(g.forced_type)) < 0 && over != -1 && get::<u8>(t.g(g.persist_after_overtime)) == 1 {
            put::<u8>(t.g(g.persist_after_overtime), 0);
            tracing::debug!("weather: overtime to type {over} no longer persists");
        }
    }
    let orig: extern "system" fn() =
        unsafe { std::mem::transmute(original(&CLEAR_WEATHER_PERSIST, &t.w.clear_weather_persist)) };
    orig();
}

/// Fix 5: `_RESET_WEATHER_OVERRIDES` clears the forced type, the freeze
/// and a persisting overtime.
extern "system" fn reset_weather_overrides(ctx: usize) -> i64 {
    let t = at();
    let orig: extern "system" fn(usize) -> i64 =
        unsafe { std::mem::transmute(original(&RESET_WEATHER_OVERRIDES, &t.w.reset_weather_overrides)) };
    let ret = orig(ctx);
    // A negative argument count (ctx+0x10) asks for the native's id.
    if ctx == 0 || unsafe { get::<i32>(ctx + 0x10) } < 0 {
        return ret;
    }
    let g = &t.w.globals;
    // SAFETY: the title's lock (recursive), globals and functions, on the script thread.
    unsafe {
        t.lock();
        let forced = get::<i32>(t.g(g.forced_type));
        let over = get::<i32>(t.g(g.overtime_type));
        let frozen = get::<u8>(t.g(g.frozen));
        let persists = over != -1 && get::<u8>(t.g(g.persist_after_overtime)) == 1;
        if forced >= 0 || frozen != 0 || persists {
            put::<u8>(t.g(g.frozen), 0);
            if persists {
                put::<u8>(t.g(g.persist_after_overtime), 0);
            }
            clear_weather_persist();
            if get::<i32>(t.g(g.forced_type)) >= 0 && get::<i32>(t.g(g.overtime_type)) == -1 {
                t.clear_forced();
            }
            tracing::debug!("weather: _RESET_WEATHER_OVERRIDES let go of type {forced} (frozen {frozen})");
        }
        t.unlock();
    }
    ret
}

/// Fix 4: the day before day 0 is the season's last day.
extern "system" fn prev_day_pattern(state: *const DayState) -> usize {
    let t = at();
    let orig: extern "system" fn(*const DayState) -> usize =
        unsafe { std::mem::transmute(original(&PREV_DAY_PATTERN, &t.w.prev_day_pattern)) };
    if state.is_null() {
        return orig(state);
    }
    let g = &t.w.globals;
    // SAFETY: the title's state and tables, bounds checked.
    unsafe {
        let s = *state;
        let set_count = get::<u16>(t.g(g.weather_set_count));
        let sets = get::<*const Set>(t.g(g.weather_sets));
        let patterns = get::<usize>(t.g(g.day_patterns));
        let pattern_count = get::<u16>(t.g(g.day_pattern_count));
        if sets.is_null() || patterns == 0 || s.cycle >= u32::from(set_count) {
            return orig(state);
        }
        let set = *sets.add(s.cycle as usize);
        if set.cycles.is_null() || s.season >= u32::from(set.count) {
            return orig(state);
        }
        let cyc = *set.cycles.add(s.season as usize);
        if cyc.days.is_null() || cyc.count == 0 {
            return orig(state);
        }
        if s.day == 0 {
            let n = DAY0_WRAPS.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::debug!("weather: the day before day 0 wrapped to the season's last ({n}x)");
            }
        }
        let pi = *cyc.days.add(prev_day(s.day, u32::from(cyc.count)) as usize) as usize;
        if pi >= usize::from(pattern_count) {
            return orig(state);
        }
        patterns + pi * size_of::<DayPattern>()
    }
}

/// Fix 3c: forecasts in the shifted schedule, as the update evaluates it.
extern "system" fn eval_offset_hours(hours: f32, out: *mut EvalOut) {
    let t = at();
    let shift = unsafe { get::<f32>(t.g(t.w.globals.time_offset)) } * 24.0;
    let orig: extern "system" fn(f32, *mut EvalOut) =
        unsafe { std::mem::transmute(original(&EVAL_OFFSET_HOURS, &t.w.eval_offset_hours)) };
    orig(hours + shift, out);
}

/// Fix 3a: the overtime's stage-2 release probed and its hold timer set in
/// the shifted clock; also fix 2b where stage 1 ends into a handoff that
/// left the type forced.
extern "system" fn update_overtime(allow_complete: u8) -> u8 {
    let t = at();
    let orig: extern "system" fn(u8) -> u8 =
        unsafe { std::mem::transmute(original(&UPDATE_OVERTIME, &t.w.update_overtime)) };
    let g = &t.w.globals;
    // SAFETY: the title's globals and functions, on its weather's thread.
    unsafe {
        let over_before = get::<i32>(t.g(g.overtime_type));
        if over_before == -1 {
            return 0;
        }
        // No 0/0 when the duration is 0 or NaN.
        let mut total = get::<f32>(t.g(g.overtime_ms));
        if !(total > 0.0) {
            total = 1.0;
            put::<f32>(t.g(g.overtime_ms), total);
            put::<f32>(t.g(g.overtime_left_ms), 0.0);
        }
        let persisted = get::<u8>(t.g(g.persist_after_overtime));
        let release = get::<u8>(t.g(g.release_pending));

        if allow_complete == 0 || release != 1 {
            let done = orig(allow_complete);
            if done != 0
                && allow_complete != 0
                && release == 0
                && persisted == 0
                && get::<i32>(t.g(g.forced_type)) >= 0
                && get::<i32>(t.g(g.overtime_type)) == -1
            {
                let handoff: extern "system" fn(i32, u8) =
                    std::mem::transmute(original(&HANDOFF_TO_DYNAMIC, &t.w.handoff_to_dynamic));
                handoff(over_before, 1);
                if get::<i32>(t.g(g.forced_type)) >= 0 && get::<i32>(t.g(g.overtime_type)) == -1 {
                    t.clear_forced();
                }
                tracing::debug!("weather: overtime to type {over_before} ended, handed back to the schedule");
            }
            return done;
        }

        let left = get::<f32>(t.g(g.overtime_left_ms)) - 1000.0 * get::<f32>(t.g(g.frame_seconds));
        if !overtime_completes(left, total) {
            return orig(allow_complete);
        }
        // Stage 1 ends as the title's; its stage 2 is ours.
        let release_minutes = get::<f32>(t.g(g.release_minutes));
        put::<u8>(t.g(g.release_pending), 0);
        if orig(allow_complete) == 0 {
            put::<u8>(t.g(g.release_pending), 1);
            return 0;
        }
        let clock = get::<Date>(t.g(g.clock));
        if !clock_is_valid(&clock) {
            return 1;
        }
        let ms = match t.ms_per_game_minute() {
            ms if ms > 0 => ms,
            _ => 5000,
        };
        let game_seconds = release_minutes * 60_000.0 / ms as f32;
        let scale = match get::<f32>(t.g(g.clock_time_scale)) {
            s if s > 0.0 => s,
            _ => 1.0,
        };
        let day_offset = get::<i32>(t.g(g.day_offset));
        let shift_seconds = (get::<f32>(t.g(g.time_offset)) * 86_400.0) as i32;

        let mut probe = clock;
        t.add_seconds(&mut probe, (scale * game_seconds) as i32);
        let later_scale = t.time_scale_at(day_fraction(&probe));
        if later_scale > scale {
            probe = clock;
            t.add_seconds(&mut probe, (later_scale * game_seconds) as i32);
        }
        t.add_seconds(&mut probe, shift_seconds);
        let mut state = DayState::default();
        let mut out = EvalOut::default();
        t.eval_at_date(&mut probe, &mut state, &mut out);

        t.start_overtime(out.next_type, release_minutes, 0);
        put::<u8>(t.g(g.release_pending), 0);
        put::<i32>(t.g(g.hold_until), 0);

        if out.interp < 1.0 {
            let fraction = day_fraction(&probe);
            let end = t.segment_end(&state, fraction);
            let start = t.segment_start(&state, fraction);
            let hold = (start + get::<f32>(t.g(g.transition_fraction)) * (end - start)).clamp(0.0, 0.9999);
            let (mut h, mut m, mut s) = (0u32, 0u32, 0u32);
            t.day_fraction_to_hms(hold, &mut h, &mut m, &mut s);
            let mut now = clock;
            t.add_days(&mut now, day_offset);
            t.add_seconds(&mut now, shift_seconds);
            let mut until = Date { hour: h.min(23) as i32, minute: m.min(59) as i32, second: s.min(59) as i32, ms: 0, ..now };
            if t.diff_seconds(&now, &until) < 0 {
                t.add_days(&mut until, 1);
            }
            put::<i32>(t.g(g.hold_until), t.epoch_seconds(&until));
        }
        tracing::debug!(
            "weather: overtime released to type {} in the shifted clock (hold until {})",
            out.next_type,
            get::<i32>(t.g(g.hold_until))
        );
    }
    1
}

extern "system" fn clock_save(buffer: usize) -> i64 {
    let t = at();
    let orig: extern "system" fn(usize) -> i64 = unsafe { std::mem::transmute(original(&CLOCK_SAVE, &t.w.clock_save)) };
    let ret = orig(buffer);
    watchdog().lock().unwrap_or_else(|e| e.into_inner()).saved_at = Some(Instant::now());
    ret
}

extern "system" fn clock_load(buffer: usize) -> u64 {
    let t = at();
    let orig: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(original(&CLOCK_LOAD, &t.w.clock_load)) };
    let ret = orig(buffer);
    let mut wd = watchdog().lock().unwrap_or_else(|e| e.into_inner());
    wd.held_seconds = 0.0;
    wd.mission_ended_at = None;
    ret
}

/// The free-roam watchdog's state (fix 7), on the game thread.
struct Watchdog {
    was_on_mission: u8,
    had_presets: u32,
    mission_ended_at: Option<Instant>,
    saved_at: Option<Instant>,
    clock_second: i32,
    clock_moved_at: Option<Instant>,
    last_tick: Option<Instant>,
    held_seconds: f32,
    held_type: i32,
    held_frozen: u8,
}

fn watchdog() -> &'static Mutex<Watchdog> {
    static W: OnceLock<Mutex<Watchdog>> = OnceLock::new();
    W.get_or_init(|| {
        Mutex::new(Watchdog {
            was_on_mission: 0,
            had_presets: 0,
            mission_ended_at: None,
            saved_at: None,
            clock_second: -1,
            clock_moved_at: None,
            last_tick: None,
            held_seconds: 0.0,
            held_type: -2,
            held_frozen: 0,
        })
    })
}

/// The grace a held lock gets in free roam, and why it ends.
fn grace(after_mission: bool, after_save: bool) -> (f32, &'static str) {
    if after_mission {
        (POST_MISSION_GRACE_SEC, "15 s after a mission")
    } else if after_save {
        (POST_SAVE_GRACE_SEC, "30 s after a save")
    } else {
        (FREE_ROAM_GRACE_SEC, "120 s of free roam")
    }
}

unsafe fn release_lock(t: &At, why: &str) {
    let g = &t.w.globals;
    unsafe {
        t.lock();
        let forced = get::<i32>(t.g(g.forced_type));
        let frozen = get::<u8>(t.g(g.frozen));
        put::<u8>(t.g(g.frozen), 0);
        put::<i32>(t.g(g.override_type), -1);
        put::<u8>(t.g(g.release_pending), 0);
        if get::<i32>(t.g(g.overtime_type)) != -1 && get::<u8>(t.g(g.persist_after_overtime)) == 1 {
            put::<u8>(t.g(g.persist_after_overtime), 0);
        }
        if get::<i32>(t.g(g.forced_type)) >= 0 {
            clear_weather_persist();
            if get::<i32>(t.g(g.forced_type)) >= 0 && get::<i32>(t.g(g.overtime_type)) == -1 {
                t.clear_forced();
            }
        }
        t.unlock();
        tracing::info!("weather: let go of a held weather in free roam (type {forced}, frozen {frozen}) after {why}");
    }
}

/// Whether the title's weather update runs through [`update_dynamic`].
pub(crate) fn updates_hooked() -> bool {
    UPDATE_DYNAMIC.load(Ordering::Acquire) != 0
}

/// Fix 3b (a stale hold timer cleared before the update), fix 7 (the
/// free-roam watchdog after it) and the falling rain (`crate::rain`).
extern "system" fn update_dynamic() {
    update_dynamic_fixed();
    // SAFETY: on the title's weather thread, right after its update.
    unsafe { crate::rain::tick() };
}

fn update_dynamic_fixed() {
    let t = at();
    let g = &t.w.globals;
    // SAFETY: the title's globals and functions, on its weather's thread.
    unsafe {
        let hold = get::<i32>(t.g(g.hold_until));
        if hold > 0 && clock_is_valid(&get::<Date>(t.g(g.clock))) {
            let now = t.epoch_seconds(&t.shifted_clock());
            if hold_is_stale(hold, now) {
                put::<i32>(t.g(g.hold_until), 0);
                tracing::debug!("weather: hold timer {:+} h from the shifted clock cleared", (i64::from(hold) - i64::from(now)) / 3600);
            }
        }
    }
    let orig: extern "system" fn() = unsafe { std::mem::transmute(original(&UPDATE_DYNAMIC, &t.w.update_dynamic)) };
    orig();

    if !WATCHDOG_ON.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: as above.
    unsafe {
        let clock = get::<Date>(t.g(g.clock));
        if active(t).is_none() || !clock_is_valid(&clock) {
            return;
        }
        let now = Instant::now();
        let on_mission = get::<u8>(t.g(g.on_mission));
        let presets = preset_count(t);
        let paused = get::<u8>(t.g(g.clock_paused));
        let forced = get::<i32>(t.g(g.forced_type));
        let over = get::<i32>(t.g(g.overtime_type));
        let persists = get::<u8>(t.g(g.persist_after_overtime));
        let releasing = get::<u8>(t.g(g.release_pending)) != 0 || (over != -1 && persists == 0);
        let frozen = get::<u8>(t.g(g.frozen));
        let scripted = get::<i32>(t.g(g.script_from)) != -1 && get::<i32>(t.g(g.script_to)) != -1;

        let mut release: Option<&'static str> = None;
        {
            let mut wd = watchdog().lock().unwrap_or_else(|e| e.into_inner());
            let step = wd.last_tick.map_or(0.0, |p| now.saturating_duration_since(p).as_secs_f32().min(0.25));
            wd.last_tick = Some(now);
            let second = clock.hour * 3600 + clock.minute * 60 + clock.second;
            if second != wd.clock_second {
                wd.clock_second = second;
                wd.clock_moved_at = Some(now);
            }
            let running = paused == 0 && wd.clock_moved_at.is_some_and(|m| now.saturating_duration_since(m) < CLOCK_RUNNING);
            if (wd.was_on_mission != 0 && on_mission == 0) || (wd.had_presets > 0 && presets == 0) {
                wd.mission_ended_at = Some(now);
                wd.held_seconds = 0.0;
            }
            wd.was_on_mission = on_mission;
            wd.had_presets = presets;

            let held = forced >= 0 || frozen != 0;
            let free_roam = on_mission == 0 && presets == 0 && !releasing && !scripted;
            if held && free_roam {
                if forced != wd.held_type || frozen != wd.held_frozen {
                    (wd.held_type, wd.held_frozen, wd.held_seconds) = (forced, frozen, 0.0);
                }
                let recent = |at: Option<Instant>| at.is_some_and(|a| now.saturating_duration_since(a) < RECENT);
                let (limit, why) = grace(recent(wd.mission_ended_at), recent(wd.saved_at));
                if running {
                    wd.held_seconds += step;
                    if wd.held_seconds >= limit {
                        (wd.held_type, wd.held_frozen, wd.held_seconds) = (-2, 0, 0.0);
                        wd.mission_ended_at = None;
                        release = Some(why);
                    }
                }
            } else {
                (wd.held_type, wd.held_frozen, wd.held_seconds) = (-2, 0, 0.0);
            }
        }
        if let Some(why) = release {
            release_lock(t, why);
        }
    }
}

// ---------------------------------------------------------------------------
// Placing
// ---------------------------------------------------------------------------

fn switch(name: &str) -> Option<bool> {
    let v = std::env::var(name).ok()?;
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Places the weather fixes in the image at `base` when `LARP_WEATHER_FIX=1`
/// and the build has a weather table: every place and every called
/// function is compared first, and any difference leaves all of them out.
/// Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    if switch("LARP_WEATHER_FIX") == Some(false) {
        tracing::info!("weather: fixes off (LARP_WEATHER_FIX=0)");
        return;
    }
    let Some(w) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.weather) else {
        tracing::warn!("weather: no weather table for this build, fixes left out");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`; reads of its code.
    let differs = |rva: usize, bytes: &[u8]| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, bytes.len()) } != bytes;
    let c = &w.calls;
    let detours: [(&str, Function, usize, &AtomicUsize); 10] = [
        ("clear_weather_persist", w.clear_weather_persist, clear_weather_persist as *const () as usize, &CLEAR_WEATHER_PERSIST),
        ("reset_weather_overrides", w.reset_weather_overrides, reset_weather_overrides as *const () as usize, &RESET_WEATHER_OVERRIDES),
        ("find_weather_in_season", w.find_weather_in_season, find_weather_in_season as *const () as usize, &FIND_WEATHER_IN_SEASON),
        ("handoff_to_dynamic", w.handoff_to_dynamic, handoff_to_dynamic as *const () as usize, &HANDOFF_TO_DYNAMIC),
        ("eval_offset_hours", w.eval_offset_hours, eval_offset_hours as *const () as usize, &EVAL_OFFSET_HOURS),
        ("prev_day_pattern", w.prev_day_pattern, prev_day_pattern as *const () as usize, &PREV_DAY_PATTERN),
        ("update_dynamic", w.update_dynamic, update_dynamic as *const () as usize, &UPDATE_DYNAMIC),
        ("update_overtime", w.update_overtime, update_overtime as *const () as usize, &UPDATE_OVERTIME),
        ("clock_save", w.clock_save, clock_save as *const () as usize, &CLOCK_SAVE),
        ("clock_load", w.clock_load, clock_load as *const () as usize, &CLOCK_LOAD),
    ];
    let calls = [
        ("lock", c.lock),
        ("unlock", c.unlock),
        ("ms_per_game_minute", c.ms_per_game_minute),
        ("eval_at_date", c.eval_at_date),
        ("clear_forced", c.clear_forced),
        ("start_overtime", c.start_overtime),
        ("segment_end", c.segment_end),
        ("segment_start", c.segment_start),
        ("time_scale_at", c.time_scale_at),
        ("day_fraction_to_hms", c.day_fraction_to_hms),
        ("diff_seconds", c.diff_seconds),
        ("add_seconds", c.add_seconds),
        ("add_days", c.add_days),
        ("epoch_seconds", c.epoch_seconds),
        ("days_since_year", c.days_since_year),
    ];
    let mut mismatched = Vec::new();
    if differs(w.overtime_persist.rva, w.overtime_persist.old) {
        mismatched.push(("overtime_persist", w.overtime_persist.rva));
    }
    for (name, f, ..) in &detours {
        if differs(f.rva, f.entry) {
            mismatched.push((*name, f.rva));
        }
    }
    for (name, f) in &calls {
        if differs(f.rva, f.entry) {
            mismatched.push((*name, f.rva));
        }
    }
    if !mismatched.is_empty() {
        for (name, rva) in &mismatched {
            tracing::warn!("weather: {name} at title+{rva:#x} is not the code the table names");
        }
        tracing::warn!("weather: fixes left out ({} places differ)", mismatched.len());
        return;
    }
    let _ = AT.set(At { w, base });
    // The bench mode holds a weather of its own for the whole run.
    WATCHDOG_ON.store(switch("LARP_WEATHER_WATCHDOG") != Some(false) && !larp_gpu::bench::on(), Ordering::Relaxed);

    let p = w.overtime_persist;
    // SAFETY: compared above; the same length, whole instructions; no title code runs yet.
    if let Err(e) = unsafe { larp_loader::patch(base + p.rva, p.old, p.new) } {
        tracing::warn!("weather: overtime persist flag at title+{:#x} not patched: {e}; fixes left out", p.rva);
        return;
    }
    let mut placed = 1;
    for (name, f, hook, slot) in detours {
        // SAFETY: compared above; the table's prologues are whole instructions with no
        // relative branch and no branch into them (checked against the image); each hook
        // has its function's signature; no title code runs yet.
        match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, slot) } {
            Ok(()) => placed += 1,
            // The code stays as it was; the other hooks call it as it is (`original`).
            Err(e) => tracing::warn!("weather: {name} at title+{:#x} not detoured: {e}", f.rva),
        }
    }
    tracing::info!(
        "weather: dynamic weather fixes placed ({placed}/11; free-roam watchdog {}) (on by default; LARP_WEATHER_FIX=0 leaves them out)",
        if WATCHDOG_ON.load(Ordering::Relaxed) { "on, LARP_WEATHER_WATCHDOG=0 leaves it out" } else { "off" }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(generic: &[u32], seasonal: &[u32], begins: &[f32]) -> DayPattern {
        DayPattern {
            _header: [0; 16],
            generic: generic.as_ptr(),
            count_generic: generic.len() as u16,
            _cap_g: 0,
            _pad_g: 0,
            seasonal: seasonal.as_ptr(),
            count_seasonal: seasonal.len() as u16,
            _cap_s: 0,
            _pad_s: 0,
            begins: begins.as_ptr(),
            count_begins: begins.len() as u16,
            _cap_b: 0,
            _pad_b: 0,
            _tail: [0; 16],
        }
    }

    #[test]
    fn the_day_before_day_0_is_the_last() {
        assert_eq!(prev_day(0, 7), 6);
        assert_eq!(prev_day(1, 7), 0);
        assert_eq!(prev_day(6, 7), 5);
        assert_eq!(prev_day(0, 1), 0);
        // The title's own: (0 - 1) % 7 unsigned is 3, not 6.
        assert_eq!(0u32.wrapping_sub(1) % 7, 3);
    }

    #[test]
    fn day_offsets_are_made_non_negative() {
        assert_eq!(positive_day_offset(-2, 7, 100, 0.1), 5);
        assert_eq!(positive_day_offset(3, 7, 100, -0.1), 3);
        assert_eq!(positive_day_offset(-7, 7, 100, 0.0), 0);
        // On 1970-01-01 a day ahead keeps a negative time offset after 1970.
        assert_eq!(positive_day_offset(0, 7, 0, -0.2), 7);
    }

    #[test]
    fn holds_out_of_the_day_ahead_are_stale() {
        assert!(hold_is_stale(99, 100));
        assert!(!hold_is_stale(100, 100));
        assert!(!hold_is_stale(100 + 86_400, 100));
        assert!(hold_is_stale(100 + 86_401, 100));
        assert!(!hold_is_stale(i32::MAX, i32::MAX - 10));
    }

    #[test]
    fn the_overtime_completes_as_the_titles() {
        assert!(overtime_completes(0.0, 1000.0));
        assert!(overtime_completes(-5.0, 1000.0));
        assert!(!overtime_completes(1.0, 1000.0));
    }

    #[test]
    fn day_fractions_and_valid_clocks() {
        let d = Date { day: 1, year: 2026, hour: 18, ..Date::default() };
        assert_eq!(day_fraction(&d), 0.75);
        assert!(clock_is_valid(&d));
        assert!(!clock_is_valid(&Date::default()));
        assert!(!clock_is_valid(&Date { hour: 24, ..d }));
    }

    #[test]
    fn generic_types_are_found_from_today_nearest_now() {
        let (g0, s0, b0) = ([1u32, 2, 1], [11u32, 12, 11], [0.0f32, 0.3, 0.6]);
        let (g1, s1, b1) = ([3u32], [13u32], [0.0f32]);
        let (p0, p1) = (pattern(&g0, &s0, &b0), pattern(&g1, &s1, &b1));
        let days = [&p1, &p0];
        // From day 0 (p1): type 1 is on the next day, nearest 0.5 at 0.6.
        let (d, f) = find_generic(&days, 0, 1, 0.5).unwrap();
        assert_eq!(d, 1);
        assert!((f - 0.1).abs() < 1e-6);
        // From day 1 (p0) it is today; within 0.01 of now is now.
        assert_eq!(find_generic(&days, 1, 1, 0.595), Some((0, 0.0)));
        // Seasonal types are not generic ones.
        assert_eq!(find_generic(&days, 0, 11, 0.5), None);
    }

    #[test]
    fn the_season_map_pairs_generic_and_seasonal_types() {
        // Set 0: seasons 0 and 1; set 1: season 0. Type 1 is 11 in set 0
        // season 0, 21 in set 0 season 1, missing in set 1.
        let (g, s0, s1, b) = ([1u32, 2], [11u32, 12], [21u32, 22], [0.0f32, 0.5]);
        let (g2, s2, b2) = ([3u32], [33u32], [0.0f32]);
        let patterns = [pattern(&g, &s0, &b), pattern(&g, &s1, &b), pattern(&g2, &s2, &b2)];
        let (d0, d1, d2) = ([0u32, 0], [1u32], [2u32, 9]);
        let cycle = |days: &[u32]| Cycle { hash: 0, day_of_year: 0, days: days.as_ptr(), count: days.len() as u16, capacity: 0, _pad: [0; 16] };
        let set0 = [cycle(&d0), cycle(&d1)];
        let set1 = [cycle(&d2)];
        let set = |c: &[Cycle]| Set { hash: 0, _pad0: 0, cycles: c.as_ptr(), count: c.len() as u16, capacity: 0, _pad1: 0 };
        let sets = [set(&set0), set(&set1)];
        // SAFETY: arrays of their counts; day 9 is past the patterns and skipped.
        let m = unsafe { SeasonMap::build(sets.as_ptr(), 2, patterns.as_ptr(), 3) };
        assert_eq!(m.candidates(1, 0, 0), (Some(11), None));
        assert_eq!(m.candidates(1, 0, 1), (Some(21), None));
        // A seasonal type from another season maps through its generic type.
        assert_eq!(m.candidates(11, 0, 1), (Some(21), None));
        // Set 1 has no variant of type 1: look for the generic type there.
        assert_eq!(m.candidates(11, 1, 0), (None, Some(1)));
        assert_eq!(m.candidates(99, 0, 0), (None, None));
        assert_eq!(m.candidates(-1, 0, 0), (None, None));
        assert_eq!(m.candidates(1, SETS, 0), (None, None));
    }

    #[test]
    fn grace_is_shortest_after_a_mission() {
        assert_eq!(grace(true, true).0, POST_MISSION_GRACE_SEC);
        assert_eq!(grace(false, true).0, POST_SAVE_GRACE_SEC);
        assert_eq!(grace(false, false).0, FREE_ROAM_GRACE_SEC);
    }
}
