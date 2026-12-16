//! The streamed textures' watch: one line every ten seconds, in every build,
//! that says what a player's "textures load late" or "textures look coarse"
//! can come from, so that one ordinary session's log decides between them.
//!
//! A play of 70 minutes (build 48, 12-15) was reported with "texture loading
//! issues" and its log could say only one of the candidates (a level taken
//! off every streamed texture for the run). What it could not say:
//! - how long each thing that takes levels off held (the player's detail,
//!   frames generated on a small card, Streamline's warning, the card over
//!   its limit), and whether the card had room meanwhile;
//! - what the title's own streamer asked for: its bands, the picture size
//!   it streams for (the render's, not the output's, unless
//!   `LARP_STREAM_FOR_OUTPUT=1`), its pool's use against its budget;
//! - how many textures waited for levels the title had asked for, and for
//!   how long; how many came from a kept texture with no read; how many
//!   were read again soon after the kept ones dropped them.
//!
//! The line is counts and figures only: nothing is kept, dropped or asked
//! for differently with it. It is made once a second by the meter's thread
//! ([`second`]) from atomics the other modules keep (`crate::cardmem`,
//! `crate::mips`, `crate::pager`, `crate::dlss`); the handles' lock is
//! taken once a line, for the kept textures' bytes, as the memory line
//! takes it, and no lock of the title's; nothing is done per frame beyond
//! the counting where a band is chosen and a change opens or ends. It is written
//! every [`EVERY`] (`LARP_TEX_WATCH=<seconds>`; `0`: never), and at once
//! when the levels taken off or the render size change.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::cardmem::Levels;

/// How often the line is written.
const EVERY: Duration = Duration::from_secs(10);
/// The least `LARP_TEX_WATCH` takes.
const LEAST: u64 = 2;
/// The most of the time between two calls that is counted to what held at
/// the second: the meter does not run through a load or a pause, and what
/// held before one need not have held through it.
const MOST_STEP_MS: u64 = 5_000;
/// How far under the target the use is for "a level's return had room":
/// what one level of the streamed textures took in the play above (0.3 to
/// 0.5 GB), so a return there had not passed the target. It is the room
/// the limit's levels ask for to go back (`LARP_PRESSURE_BACK=1`).
const ROOM: u64 = crate::cardmem::PRESSURE_BACK_ROOM;

/// `LARP_TEX_WATCH`: how often the line is written; `None`: never.
fn every() -> Option<Duration> {
    static EVERY_ASKED: std::sync::LazyLock<Option<Duration>> = std::sync::LazyLock::new(|| {
        let every = parse(std::env::var("LARP_TEX_WATCH").ok().as_deref());
        match every {
            Some(e) => tracing::info!(
                "texture watch: a line every {} s, and at a change of the levels taken off the streamed textures or of the \
                 render size (LARP_TEX_WATCH=0: none; =<n>: every n s)",
                e.as_secs()
            ),
            None => tracing::info!("texture watch: off (LARP_TEX_WATCH=0)"),
        }
        every
    });
    *EVERY_ASKED
}

/// [`every`] of the variable's value.
fn parse(value: Option<&str>) -> Option<Duration> {
    match value.map(str::trim).and_then(|v| v.parse::<u64>().ok()) {
        Some(0) => None,
        Some(n) => Some(Duration::from_secs(n.max(LEAST))),
        None => Some(EVERY),
    }
}

/// What took levels off, in [`State::held_ms`]'s order.
const REASONS: usize = 5;

/// The time each of [`Levels`]' reasons held in a step of `ms`: the
/// player's detail, frames generated on a small card, Streamline's warning,
/// the card over its limit, the streaming pressure by distance.
fn held(levels: &Levels, ms: u64) -> [u64; REASONS] {
    [levels.player, levels.generated_small, levels.no_room, levels.pressure, levels.by_distance].map(|l| if l > 0 { ms } else { 0 })
}

struct State {
    /// The last call, and the last line.
    stepped: Option<Instant>,
    written: Option<Instant>,
    /// The levels and the sizes the last line said.
    said: Option<(Levels, [u32; 4])>,
    /// Since the start: the ms each reason held ([`held`]), and the ms a
    /// level was off for Streamline's warning or the card over its limit
    /// while the use was [`ROOM`] under the target.
    held_ms: [u64; REASONS],
    room_ms: u64,
    /// Since the last line: the ms it covers, and of them those with the
    /// use past the target and past the budget.
    span_ms: u64,
    over_ms: [u64; 2],
    /// The other modules' counts since the start, as the last line took
    /// them.
    totals: [u64; 16],
    bands: [u64; 5],
    let_go: u64,
    refused: u64,
}

static STATE: Mutex<State> = Mutex::new(State {
    stepped: None,
    written: None,
    said: None,
    held_ms: [0; REASONS],
    room_ms: 0,
    span_ms: 0,
    over_ms: [0; 2],
    totals: [0; 16],
    bands: [0; 5],
    let_go: 0,
    refused: 0,
});

/// Once a second (the meter's lines, `crate::host`): counts what held since
/// the last call and writes the line when it is due.
pub(crate) fn second() {
    let Some(every) = every() else { return };
    let mut s = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    let step = s.stepped.replace(now).map_or(0, |t| now.duration_since(t).as_millis() as u64).min(MOST_STEP_MS);
    let levels = crate::cardmem::levels();
    let figures = crate::cardmem::figures();
    for (total, ms) in s.held_ms.iter_mut().zip(held(&levels, step)) {
        *total += ms;
    }
    s.span_ms += step;
    if let Some(f) = figures {
        if (levels.no_room > 0 || levels.pressure > 0) && f.used.saturating_add(ROOM) <= f.target() {
            s.room_ms += step;
        }
        s.over_ms[0] += if f.used > f.target() { step } else { 0 };
        s.over_ms[1] += if f.used > f.budget { step } else { 0 };
    }
    let (sizes, scales) = crate::dlss::watch();
    let changed = s.said.is_some_and(|said| said != (levels, sizes));
    if !changed && s.written.is_some_and(|t| t.elapsed() < every) {
        return;
    }
    let w = crate::mips::watch();
    let totals = crate::cardmem::watch_totals();
    // Nothing streamed yet (the menus before a world): no line.
    if w.asked_from.iter().sum::<u64>() == 0 && totals[..13].iter().all(|&n| n == 0) {
        return;
    }
    let bands = crate::cardmem::bands();
    let pool = crate::pager::title_pool();
    let refused = pool.map_or(0, |p| p.2);
    let line = line(&Figures {
        why: if changed { "at a change" } else { "" },
        span_ms: s.span_ms,
        card: figures.map(|f| [f.used, f.target(), f.budget, f.system]),
        over_ms: s.over_ms,
        pool: pool.map(|(figures, starved, _)| (figures, starved, refused.saturating_sub(s.refused))),
        sizes,
        scales,
        levels,
        counts: crate::cardmem::watch_counts(),
        held_ms: s.held_ms,
        room_ms: s.room_ms,
        bands: std::array::from_fn(|i| bands[i].saturating_sub(s.bands[i])),
        handles: w,
        let_go: w.let_go.saturating_sub(s.let_go),
        // (The last is a most since the last line, not a count.)
        since: std::array::from_fn(|i| if i == 15 { totals[i] } else { totals[i].saturating_sub(s.totals[i]) }),
        kept: crate::mips::kept_bytes(),
    });
    tracing::info!("{line}");
    (s.written, s.said) = (Some(now), Some((levels, sizes)));
    (s.totals, s.bands, s.let_go, s.refused) = (totals, bands, w.let_go, refused);
    (s.span_ms, s.over_ms) = (0, [0; 2]);
}

/// What a line says.
struct Figures {
    /// "at a change", or nothing.
    why: &'static str,
    /// The ms the line covers, and of them those with the use past the
    /// target and past the budget.
    span_ms: u64,
    over_ms: [u64; 2],
    /// The card's use, the layer's target, the budget the layer goes by and
    /// the system's own, in bytes.
    card: Option<[u64; 4]>,
    /// The title's stream pool: its use, budget and the use's peak, whether
    /// it is starved now, and the hand-outs refused in the span.
    pool: Option<([u64; 3], bool, u64)>,
    /// The render and output size, and the streamer's four scales.
    sizes: [u32; 4],
    scales: Option<[f32; 4]>,
    levels: Levels,
    counts: crate::cardmem::WatchCounts,
    held_ms: [u64; REASONS],
    room_ms: u64,
    /// In the span: the bands chosen, 0 to 3, and those lowered.
    bands: [u64; 5],
    handles: crate::mips::Watch,
    /// In the span: reading changes that ended with their handle.
    let_go: u64,
    /// `crate::cardmem::watch_totals`, in the span.
    since: [u64; 16],
    /// The kept textures' bytes.
    kept: u64,
}

/// The line of `f`.
fn line(f: &Figures) -> String {
    let mb = |b: u64| b >> 20;
    let s = |ms: u64| ms as f64 / 1000.0;
    let card = f.card.map_or_else(
        || "the card: the system reports no figures".to_owned(),
        |[used, target, budget, system]| {
            format!(
                "the card: use {} MB, {} the target by {} (target {}, budget {}{}); past the target {:.0} s and past the \
                 budget {:.0} s of the span",
                mb(used),
                if used > target { "over" } else { "under" },
                mb(used.abs_diff(target)),
                mb(target),
                mb(budget),
                if budget < system { format!(", the system's {}", mb(system)) } else { String::new() },
                s(f.over_ms[0]),
                s(f.over_ms[1]),
            )
        },
    );
    let pool = f.pool.map_or_else(
        || "the title's stream pool: not open".to_owned(),
        |([used, budget, peak], starved, refused)| {
            format!(
                "the title's stream pool: {} of {} MB by its own count (the budget is its constant by console; its most \
                 {}), starved now {}, {refused} hand-outs refused in the span",
                mb(used),
                mb(budget),
                mb(peak),
                if starved { "yes" } else { "no" },
            )
        },
    );
    let size = |w: u32, h: u32| if w == 0 { "not known".to_owned() } else { format!("{w}x{h}") };
    let streamer = match f.scales {
        Some([at_4k, now, scale, squared]) => format!(
            "the title's streamer: viewport scale {now:.4} against {at_4k:.4} at 3840x2160 (ratio {:.3}), s {scale} and s \
             squared {squared} (1: it picks levels for the render size; LARP_STREAM_FOR_OUTPUT=1: for the output's)",
            if at_4k != 0.0 { now / at_4k } else { 0.0 },
        ),
        None => "the title's streamer: its scales are not followed on this build".to_owned(),
    };
    let l = &f.levels;
    let n = &f.counts;
    let (warnings, bounces, passed, resets_held) = (n.warnings, n.bounces, n.passed, n.resets_held);
    // The limit's levels: given back only with the switch.
    let back = if n.back_on {
        format!(
            " ({} given back since the start, {} of the returns undone{})",
            n.back,
            n.back_bounces,
            if n.back_stays { ", they stay for the run" } else { "" }
        )
    } else {
        " (none is given back: LARP_PRESSURE_BACK=1)".to_owned()
    };
    let levels = format!(
        "levels below the title's choice now {}: the player's detail {}, frames generated on a card under 10 GB {}, \
         Streamline's warning {} ({warnings} warnings since the start, {passed} of them passed as not the scene's, \
         {bounces} returns undone{}), the card over its limit {}{back}{}; seconds since the start with each: {:.0}, {:.0}, \
         {:.0}, {:.0}{}; of the seconds with a level off for the warning or the limit, {:.0} had the use {} MB under the \
         target (a return had room); frame resets after which the use stayed past the target {resets_held}",
        l.all,
        l.player,
        l.generated_small,
        l.no_room,
        if n.stays { ", it stays for the run" } else { "" },
        l.pressure,
        if crate::cardmem::stream_pressure_on() { format!(", by distance level {}", l.by_distance) } else { String::new() },
        s(f.held_ms[0]),
        s(f.held_ms[1]),
        s(f.held_ms[2]),
        s(f.held_ms[3]),
        if crate::cardmem::stream_pressure_on() { format!(", by distance {:.0}", s(f.held_ms[4])) } else { String::new() },
        s(f.room_ms),
        mb(ROOM),
    );
    let b = &f.bands;
    let bands = format!(
        "bands the title chose in the span: finest (3) {}, 2: {}, 1: {}, coarsest (0) {}; lowered by the layer {}",
        b[3], b[2], b[1], b[0], b[4]
    );
    let h = &f.handles;
    let handles = format!(
        "mip handles {}, asked from level 0: {}, 1: {}, 2: {}, 3 and more: {}; level sets on their way now: {} handed out \
         (mean age {} ms), {} growing in place by {} levels (mean age {} ms; those show coarser levels than asked \
         meanwhile)",
        h.asked_from.iter().sum::<u64>(),
        h.asked_from[0],
        h.asked_from[1],
        h.asked_from[2],
        h.asked_from[3],
        h.handed.0,
        h.handed.1,
        h.growing.0,
        h.growing.2,
        h.growing.1,
    );
    let c = &f.since;
    let per = |sum: u64, n: u64| if n == 0 { 0.0 } else { sum as f64 / n as f64 };
    let changes = format!(
        "level-set changes in the span: read {} (first loads too), from a kept texture {}, from a shown one {}, levels let \
         go with no read {}; reads complete {}, {:.0} ms after their opening on average, the longest {} ms, {} over 250 \
         ms, {} over 1000 ms; {} ended with their handle before their levels came",
        c[5],
        c[4],
        c[3],
        c[6],
        c[9],
        per(c[10], c[9]),
        c[15],
        c[11],
        c[12],
        f.let_go,
    );
    let kept = format!(
        "kept textures {} MB, dropped in the span {} ({} for their ceiling, {} for the target, {} held small); read again \
         after a drop {}, {} of them within 10 s of it",
        mb(f.kept),
        c[0],
        c[1],
        c[0].saturating_sub(c[1] + c[2]),
        c[2],
        c[7],
        c[8],
    );
    format!(
        "texture watch ({:.0} s{}{}): {card}; {pool}; render {}, output {}; {streamer}; {levels}; {bands}; {handles}; \
         {changes}; {kept}; premises of the mip handles found wrong since the start {}",
        s(f.span_ms),
        if f.why.is_empty() { "" } else { ", " },
        f.why,
        size(f.sizes[0], f.sizes[1]),
        size(f.sizes[2], f.sizes[3]),
        h.premises,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_sets_the_pace_or_turns_it_off() {
        assert_eq!(parse(None), Some(EVERY));
        assert_eq!(parse(Some("")), Some(EVERY));
        assert_eq!(parse(Some("soon")), Some(EVERY));
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some(" 30 ")), Some(Duration::from_secs(30)));
        assert_eq!(parse(Some("1")), Some(Duration::from_secs(LEAST)));
    }

    /// Each reason is counted for the time it held, whatever the others.
    #[test]
    fn the_time_of_a_step_goes_to_what_held_in_it() {
        let none = Levels::default();
        assert_eq!(held(&none, 1000), [0; REASONS]);
        let levels = Levels { no_room: 1, pressure: 2, all: 3, ..none };
        assert_eq!(held(&levels, 1000), [0, 0, 1000, 1000, 0]);
    }

    /// The play of 12-15 as its log would have had it: one level off for
    /// Streamline's warning, at the smaller render size, the use under the
    /// target. The words a reader searches for are there.
    #[test]
    fn the_line_says_the_figures_a_reader_looks_for() {
        const MB: u64 = 1 << 20;
        let line = line(&Figures {
            why: "",
            span_ms: 10_000,
            over_ms: [0, 0],
            card: Some([11_378 * MB, 12_652 * MB, 13_496 * MB, 13_496 * MB]),
            pool: Some(([3_120 * MB, 6_540 * MB, 3_300 * MB], false, 0)),
            sizes: [1712, 960, 2560, 1440],
            scales: Some([1.0, 2.25, 1.0, 1.0]),
            levels: Levels { no_room: 1, all: 1, ..Levels::default() },
            counts: crate::cardmem::WatchCounts { warnings: 1, ..Default::default() },
            held_ms: [0, 0, 3_180_000, 0, 0],
            room_ms: 2_820_000,
            bands: [100, 800, 3_400, 1_200, 5_400],
            handles: crate::mips::Watch {
                asked_from: [12, 9_000, 6_000, 3_456],
                handed: (12, 80),
                growing: (3, 120, 4),
                let_go: 2,
                premises: 0,
            },
            let_go: 2,
            since: [350, 350, 0, 20, 300, 420, 380, 40, 38, 418, 14_630, 6, 0, 600, 0, 410],
            kept: 480 * MB,
        });
        for words in [
            "texture watch (10 s): the card: use 11378 MB, under the target by 1274 (target 12652, budget 13496)",
            "the title's stream pool: 3120 of 6540 MB",
            "render 1712x960, output 2560x1440",
            "viewport scale 2.2500 against 1.0000 at 3840x2160 (ratio 2.250), s 1 and s squared 1",
            "levels below the title's choice now 1: the player's detail 0, frames generated on a card under 10 GB 0, \
             Streamline's warning 1 (1 warnings since the start, 0 of them passed as not the scene's, 0 returns \
             undone), the card over its limit 0 (none is given back: LARP_PRESSURE_BACK=1); seconds",
            "seconds since the start with each: 0, 0, 3180, 0;",
            "2820 had the use 512 MB under the target",
            "finest (3) 1200, 2: 3400, 1: 800, coarsest (0) 100; lowered by the layer 5400",
            "mip handles 18468, asked from level 0: 12, 1: 9000",
            "3 growing in place by 4 levels (mean age 120 ms",
            "read 420 (first loads too), from a kept texture 300, from a shown one 20, levels let go with no read 380",
            "reads complete 418, 35 ms after their opening on average, the longest 410 ms, 6 over 250 ms, 0 over 1000 ms",
            "kept textures 480 MB, dropped in the span 350 (350 for their ceiling, 0 for the target, 0 held small); read \
             again after a drop 40, 38 of them within 10 s",
            "found wrong since the start 0",
        ] {
            assert!(line.contains(words), "{words:?} is not in {line:?}");
        }
    }
}
