//! The settings sweep: a test of what each option does to the picture,
//! with `LARP_SETTINGS_SWEEP=1` (off by default; for test runs, not for
//! players).
//!
//! Once the world is up and has been for a while (its pipelines made: a
//! run after a warm one), every option this run can change while the game runs is set in turn to
//! its lowest choice, its highest and its lowest again, each held a moment
//! and then captured, and is given its value back. The change goes the way
//! the menu's does ([`super::give`]: the layer's own options at once, the
//! title's fields through its settings manager, the restart list's by its
//! frame reset), without the file. The captures are PNG files in the
//! capture folder (`LARP_CAPTURE=<folder>`; each taken as by the capture
//! key, `larp_gpu::capture::key`, then renamed): `sw<n>-<key>-lo`, `-hi`
//! and `-lo2`. Three captures at one setting, the
//! same moments apart, measure the noise (`sw<n>-noise-a`, `-b`, `-c`): at
//! the start, every 15 options and at the end.
//!
//! The log (`sweep          ...` lines): the plan, with the options left
//! out and why (taken only at a start, fixed by the environment); a line
//! before each change, which names the option a crash comes after; and one
//! line per option: its key, kind, values, captures, how long the title
//! took each change and the average frame time (`ms=`) before it, in the
//! second half of each step's hold and after the value is back: a cost
//! that stays after the value is back is one a restart was needed for.
//!
//! The title's idle camera cuts between views after a while without input:
//! before each option the right stick turns the camera a little right and
//! back ([`right_stick`], through the scripted pad, `LARP_INPUT_SCRIPT`).
//!
//! Switches: `LARP_SETTINGS_SWEEP_ONLY=<key>,...` sweeps only those,
//! `LARP_SETTINGS_SWEEP_SKIP=<key>,...` all but those (a run after one a
//! change crashed); `LARP_SETTINGS_SWEEP_AFTER=<s>`: seconds in the world
//! before it begins (60); `LARP_SETTINGS_SWEEP_GO=<file>`: it begins only
//! once that file exists, too; `LARP_SETTINGS_SWEEP_PICK=<key>:<low>:<high>,...`
//! sweeps an option between those two choices (by their text) instead of
//! its first and last; `LARP_SETTINGS_SWEEP_RESET=1`: each change
//! of a live field (one the title takes without its frame reset) is
//! followed by the frame reset, as a restart-list field's is; `LARP_SETTINGS_SWEEP_SETTLE_MS`: how long each
//! value is held before its capture (2500; options of texture streaming
//! and detail distances 2.4 times that); `LARP_SETTINGS_SWEEP_CLOSE=0`
//! leaves the game running when it is done (else it is closed as by the
//! window's close button); `LARP_SETTINGS_SWEEP_ONCE=1`: one change per
//! option, to its highest, which stays (no low, no value back).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use larp_game::settings::{Target, When};

use super::{Pick, state};

/// The sweep runs: [`right_stick`] is asked.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// When the last camera nudge began, and whether it goes left first.
static NUDGE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
/// Each half of a nudge: right, then left as long (or left, then right:
/// every other nudge, so that what the camera's easing keeps of one is
/// given back by the next and the view does not wander over a sweep).
const NUDGE_HALF: Duration = Duration::from_millis(150);
const NUDGE_X: f32 = 0.5;
/// After a nudge, for the camera to come to rest.
const NUDGE_REST: Duration = Duration::from_millis(2500);
/// Noise captures every this many options.
const NOISE_EVERY: usize = 15;

/// The right stick the sweep holds now, over the pad's: a camera nudge.
pub(crate) fn right_stick() -> Option<(f32, f32)> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let (at, left_first) = (*NUDGE.lock().unwrap_or_else(|e| e.into_inner()))?;
    let x = if left_first { -NUDGE_X } else { NUDGE_X };
    let t = at.elapsed();
    if t < NUDGE_HALF {
        Some((x, 0.0))
    } else if t < 2 * NUDGE_HALF {
        Some((-x, 0.0))
    } else {
        None
    }
}

fn nudge() {
    {
        let mut nudge = NUDGE.lock().unwrap_or_else(|e| e.into_inner());
        let left_first = nudge.is_some_and(|(_, left)| !left);
        *nudge = Some((Instant::now(), left_first));
    }
    std::thread::sleep(2 * NUDGE_HALF + NUDGE_REST);
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn keys(name: &str) -> Vec<String> {
    var(name).map_or_else(Vec::new, |v| v.split(',').map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()).collect())
}

fn number(name: &str, default: u64) -> u64 {
    var(name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Starts the sweep's thread if `LARP_SETTINGS_SWEEP=1`.
pub(crate) fn start() {
    if var("LARP_SETTINGS_SWEEP").as_deref() != Some("1") {
        return;
    }
    let spawned = std::thread::Builder::new().name("larp: settings sweep".into()).spawn(run);
    if let Err(e) = spawned {
        println!("sweep          not started: no thread ({e})");
    }
}

/// How an option is changed while the game runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    /// A field of the title's, at once.
    Live,
    /// One of the layer's own options, at once.
    Layer,
    /// A field of the title's restart list, by its frame reset.
    Reset,
    /// One of the layer's own options that asks for the title's frame reset.
    LayerReset,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Live => "live",
            Kind::Layer => "layer",
            Kind::Reset => "reset",
            Kind::LayerReset => "layer-reset",
        }
    }
}

struct Item {
    /// Index into the state's options.
    o: usize,
    key: &'static str,
    kind: Kind,
    lo: usize,
    hi: usize,
    /// Held longer before a capture: texture streaming and detail
    /// distances take a while to show.
    slow: bool,
}

/// The options to sweep in their order (the title's live fields, the
/// layer's, the restart list's, frame generation's, the layer's that
/// reset), and those left out with why.
fn plan() -> Option<(Vec<Item>, Vec<String>)> {
    let guard = state();
    let s = guard.as_ref()?;
    let (only, skip) = (keys("LARP_SETTINGS_SWEEP_ONLY"), keys("LARP_SETTINGS_SWEEP_SKIP"));
    let picks = keys("LARP_SETTINGS_SWEEP_PICK");
    let (mut items, mut left) = (Vec::new(), Vec::new());
    for (i, o) in s.opts.iter().enumerate() {
        let key = o.def.key;
        if (!only.is_empty() && !only.iter().any(|k| k == key)) || skip.iter().any(|k| k == key) {
            continue;
        }
        if o.def.at_launch() {
            left.push(format!("{key} (start: given at the launch by {})", o.def.env.unwrap_or_default()));
            continue;
        }
        if let Some((text, _)) = &o.env {
            left.push(format!("{key} (fixed by {}={text})", o.def.env.unwrap_or_default()));
            continue;
        }
        let in_block = o.def.target.in_block();
        let kind = match o.when(s.live) {
            When::Start(why) => {
                left.push(format!("{key} (start: {why})"));
                continue;
            }
            When::Now if in_block => Kind::Live,
            When::Now => Kind::Layer,
            When::Reset if in_block => Kind::Reset,
            When::Reset => Kind::LayerReset,
        };
        // A mode's custom choice (-1) puts nothing.
        let usable: Vec<usize> = (0..o.def.choices.len())
            .filter(|&c| !matches!(o.def.target, Target::Preset { .. }) || o.def.choices[c].value >= 0.0)
            .collect();
        let (Some(&(mut lo)), Some(&(mut hi))) = (usable.first(), usable.last()) else { continue };
        // LARP_SETTINGS_SWEEP_PICK=<key>:<low choice>:<high choice>,...: other ends for an option.
        for pick in &picks {
            let mut parts = pick.split(':');
            if parts.next() != Some(key) {
                continue;
            }
            let find = |text: Option<&str>| usable.iter().copied().find(|&c| Some(o.def.choices[c].text) == text);
            if let (Some(l), Some(h)) = (find(parts.next()), find(parts.next())) {
                (lo, hi) = (l, h);
            }
        }
        if lo == hi {
            left.push(format!("{key} (one choice)"));
            continue;
        }
        let slow = ["tex", "lod", "decoration", "imposter", "hd_count", "streaming", "upgrades"]
            .iter()
            .any(|w| key.contains(w));
        items.push(Item { o: i, key, kind, lo, hi, slow });
    }
    // The riskiest last: among the frame reset's, the shadows' (a frame
    // reset after a change made in the title's Settings screen crashed in
    // the shadow cascades' jobs, tester log of 2026-12-06 20:33); then
    // frame generation (what it could break is the presentation itself),
    // then the upscaler's (a change of its mode left upstream's runs at a
    // few frames a second until a restart, their issue #1680). A crash ends
    // the run: what comes after it is left for a run with
    // LARP_SETTINGS_SWEEP_SKIP. The global illumination's at the very end:
    // after its ultra the picture stayed wrong (black squares on glass, a
    // dark sea) to the end of run sw1, 2026-12-08.
    items.sort_by_key(|it| match (it.kind, it.key.starts_with("frame_gen"), it.key.contains("shadow")) {
        _ if it.key == "global_illumination_quality" => 7,
        (Kind::LayerReset, ..) => 6,
        (_, true, _) => 5,
        (Kind::Reset, _, true) => 4,
        (kind, ..) => kind as u8,
    });
    Some((items, left))
}

/// Waits until the host has drawn the world (1000 draws a frame or more)
/// for `after`, the title's settings manager was seen and, with
/// `LARP_SETTINGS_SWEEP_GO=<file>`, that file exists (the harness makes it
/// once the log says the host's pipelines are all made: a run on a cold
/// cache). Says how it waits every 30 s.
fn wait_for_world(after: Duration) {
    let go = std::env::var_os("LARP_SETTINGS_SWEEP_GO").filter(|g| !g.is_empty()).map(PathBuf::from);
    let mut last = (larp_gpu::frame::draws(), larp_gpu::frame::current());
    let mut world = None::<Instant>;
    let mut said = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let now = Instant::now();
        let (draws, frame) = (larp_gpu::frame::draws(), larp_gpu::frame::current());
        let rate = draws.saturating_sub(last.0) as f64 / frame.saturating_sub(last.1).max(1) as f64;
        last = (draws, frame);
        if rate >= 1000.0 {
            world.get_or_insert(now);
        } else {
            world = None;
        }
        let manager = super::manager_busy().is_some();
        let in_world = world.map_or(Duration::ZERO, |w| now - w);
        let go = go.as_ref().is_none_or(|g| g.exists());
        if in_world >= after && manager && go {
            println!("sweep          begins: {rate:.0} draws a frame for {:.0} s", in_world.as_secs_f64());
            return;
        }
        if said.elapsed() >= Duration::from_secs(30) {
            said = now;
            println!(
                "sweep          waits: {rate:.0} draws a frame for {:.0} s (needs {} s), the settings manager {}{}",
                in_world.as_secs_f64(),
                after.as_secs(),
                if manager { "seen" } else { "not seen yet" },
                if go { "" } else { ", no go file yet (LARP_SETTINGS_SWEEP_GO)" }
            );
        }
    }
}

/// The capture folder (`LARP_CAPTURE`).
fn folder() -> Option<PathBuf> {
    std::env::var_os("LARP_CAPTURE").filter(|f| !f.is_empty()).map(PathBuf::from)
}

/// The frames the capture folder holds (`frame-<n>.png`).
fn frames_in(folder: &Path) -> HashSet<u64> {
    std::fs::read_dir(folder)
        .map(|d| {
            d.flatten()
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    name.strip_prefix("frame-")?.strip_suffix(".png")?.parse().ok()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Captures a frame three presents on, as the capture key does
/// (`larp_gpu::capture::key`), and names its picture `<name>.png` once it
/// is written whole (its last chunk there).
fn capture(name: &str) -> Result<(), String> {
    const END: [u8; 8] = [0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82];
    let Some(folder) = folder() else {
        return Err("no capture folder (LARP_CAPTURE)".into());
    };
    let before = frames_in(&folder);
    larp_gpu::capture::key();
    let t0 = Instant::now();
    loop {
        if t0.elapsed() > Duration::from_secs(8) {
            return Err(format!("{name}: no picture in 8 s"));
        }
        std::thread::sleep(Duration::from_millis(20));
        // The newest new one; one saved for its number (a power of two)
        // only if it is the only one.
        let new: Vec<u64> = frames_in(&folder).difference(&before).copied().collect();
        let Some(&frame) = new.iter().filter(|n| !n.is_power_of_two()).max().or(new.iter().max()) else {
            continue;
        };
        let from = folder.join(format!("frame-{frame}.png"));
        if !std::fs::read(&from).is_ok_and(|b| b.len() > 8 && b[b.len() - 8..] == END) {
            continue;
        }
        return std::fs::rename(&from, folder.join(format!("{name}.png")))
            .map_err(|e| format!("{name}: frame {frame} not renamed ({e})"));
    }
}

/// Gives option `o` the value `to` as the menu does, and waits for the
/// title to make it current: taken by the settings manager's update
/// condition, then neither a pending nor a restart-pending block left (the
/// update's commit, or the frame reset). How long that took.
fn give(o: usize, to: Pick) -> Result<Duration, String> {
    let t0 = Instant::now();
    {
        let mut guard = state();
        let s = guard.as_mut().ok_or("no settings")?;
        super::give(s, o, to);
    }
    let in_block = state().as_ref().is_some_and(|s| s.opts[o].def.target.in_block());
    if !in_block {
        return Ok(t0.elapsed());
    }
    while state().as_ref().is_some_and(|s| s.opts[o].queued.is_some()) {
        if t0.elapsed() > Duration::from_secs(10) {
            return Err("not taken by the settings manager in 10 s".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // The set follows the take on the title's thread: two frames on, its
    // flags are raised if it took a change.
    let frame = larp_gpu::frame::current();
    while larp_gpu::frame::current() < frame + 2 && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    while super::manager_busy() == Some(true) {
        if t0.elapsed() > Duration::from_secs(30) {
            return Err("the settings manager still holds it after 30 s".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(t0.elapsed())
}

/// Has the title run its frame reset from the settings it holds now and
/// waits for it (`LARP_SETTINGS_SWEEP_RESET=1`: does a live field the
/// title takes at once without a visible change show one after the frame
/// reset makes its targets and passes again?). How long it took.
fn frame_reset() -> Result<Duration, String> {
    let t0 = Instant::now();
    if !super::ask_frame_reset() {
        return Err("no frame reset: it is not hooked".into());
    }
    while super::frame_reset_asked() {
        if t0.elapsed() > Duration::from_secs(10) {
            return Err("the frame reset not run in 10 s".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let frame = larp_gpu::frame::current();
    while larp_gpu::frame::current() < frame + 2 && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(t0.elapsed())
}

/// The option's value now, its text, and a choice's text.
fn running(o: usize) -> (Pick, String) {
    let guard = state();
    match guard.as_ref() {
        Some(s) => (s.opts[o].running, s.opts[o].text(s.opts[o].running)),
        None => (None, "?".into()),
    }
}

fn choice_text(o: usize, c: usize) -> String {
    let guard = state();
    guard.as_ref().map_or_else(|| "?".into(), |s| s.opts[o].text(Some(c)))
}

/// Three captures at one setting, as far apart as an option's.
fn noise(n: usize, settle: Duration) {
    nudge();
    let mut caps = Vec::new();
    let mut notes = Vec::new();
    for step in ["a", "b", "c"] {
        std::thread::sleep(settle);
        let name = format!("sw{n:03}-noise-{step}");
        if let Err(e) = capture(&name) {
            notes.push(e);
        }
        caps.push(name);
    }
    println!(
        "sweep          {n:03} key=noise kind=noise lo=- hi=- orig=- caps={} notes={}",
        caps.join(","),
        if notes.is_empty() { "-".to_owned() } else { notes.join("; ") }
    );
}

/// One option: lowest, highest, lowest again, each captured; then its value
/// back.
/// The average time between presents over `d` (slept), ms: what a change
/// costs while it holds, and whether it is given back with the value (the
/// `ms=` field: before, each step, after the value back).
fn ms_over(d: Duration) -> f64 {
    let (f0, t0) = (larp_gpu::bench::presented_frames(), Instant::now());
    std::thread::sleep(d);
    let frames = larp_gpu::bench::presented_frames().saturating_sub(f0).max(1);
    t0.elapsed().as_secs_f64() * 1e3 / frames as f64
}

fn one(n: usize, it: &Item, settle: Duration) {
    nudge();
    let mut ms = vec![ms_over(Duration::from_secs(2))];
    let (orig, orig_text) = running(it.o);
    let hold = match (it.slow, it.kind) {
        (true, _) => settle.mul_f64(2.4),
        (false, Kind::Reset | Kind::LayerReset) => settle + Duration::from_secs(1),
        _ => settle,
    };
    let (mut caps, mut took, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    let reset = it.kind == Kind::Live && var("LARP_SETTINGS_SWEEP_RESET").as_deref() == Some("1");
    // `LARP_SETTINGS_SWEEP_ONCE=1`: one change only, to the highest, which
    // stays (one frame reset at most for a restart-list field).
    let once = var("LARP_SETTINGS_SWEEP_ONCE").as_deref() == Some("1");
    let steps: &[(&str, usize)] =
        if once { &[("hi", it.hi)] } else { &[("lo", it.lo), ("hi", it.hi), ("lo2", it.lo)] };
    for &(step, c) in steps {
        println!("sweep          {n:03} {} -> {} ({step})", it.key, choice_text(it.o, c));
        match give(it.o, Some(c)).and_then(|t| if reset { frame_reset().map(|r| t + r) } else { Ok(t) }) {
            Ok(t) => took.push(format!("{:.2}", t.as_secs_f64())),
            Err(e) => {
                took.push("-".into());
                notes.push(format!("{step}: {e}"));
            }
        }
        // The first half settles; the second is measured.
        std::thread::sleep(hold / 2);
        ms.push(ms_over(hold / 2));
        let name = format!("sw{n:03}-{}-{step}", it.key);
        if let Err(e) = capture(&name) {
            notes.push(e);
        }
        caps.push(name);
    }
    if !once {
        println!("sweep          {n:03} {} -> {orig_text} (back)", it.key);
        if let Err(e) = give(it.o, orig).and_then(|t| if reset { frame_reset().map(|r| t + r) } else { Ok(t) }) {
            notes.push(format!("back: {e}"));
        }
        std::thread::sleep(hold / 2);
        ms.push(ms_over(hold / 2));
    }
    println!(
        "sweep          {n:03} key={} kind={}{} lo={} hi={} orig={} caps={} took={} ms={} notes={}",
        it.key,
        it.kind.name(),
        if reset { "+reset" } else { "" },
        choice_text(it.o, it.lo).replace(' ', "_"),
        choice_text(it.o, it.hi).replace(' ', "_"),
        orig_text.replace(' ', "_"),
        caps.join(","),
        took.join("/"),
        ms.iter().map(|m| format!("{m:.1}")).collect::<Vec<_>>().join("/"),
        if notes.is_empty() { "-".to_owned() } else { notes.join("; ") }
    );
}

fn run() {
    larp_tracy::thread_name("larp: settings sweep");
    let after = Duration::from_secs(number("LARP_SETTINGS_SWEEP_AFTER", 60));
    let settle = Duration::from_millis(number("LARP_SETTINGS_SWEEP_SETTLE_MS", 2500));
    println!(
        "sweep          on (LARP_SETTINGS_SWEEP=1): waits for the world ({} s in it); \
         each value held {} ms before its capture; captures {}",
        after.as_secs(),
        settle.as_millis(),
        if folder().is_some() {
            "to LARP_CAPTURE"
        } else {
            "NONE: LARP_CAPTURE is not set, the sweep sets values but saves no pictures"
        }
    );
    if !crate::modules::gameinput::script_playing() {
        println!("sweep          no input script (LARP_INPUT_SCRIPT): no camera nudges; the idle camera may cut between views");
    }
    wait_for_world(after);
    let Some((items, left)) = plan() else {
        println!("sweep          no settings: nothing swept");
        return;
    };
    if state().as_ref().is_some_and(|s| !s.live) {
        println!("sweep          no hook of the settings manager's update: the title's fields cannot change while it runs");
    }
    let count = |k: Kind| items.iter().filter(|it| it.kind == k).count();
    println!(
        "sweep          plan: {} options ({} live, {} layer, {} by the frame reset, {} layer by the frame reset); \
         left out {}: {}",
        items.len(),
        count(Kind::Live),
        count(Kind::Layer),
        count(Kind::Reset),
        count(Kind::LayerReset),
        left.len(),
        left.join(", ")
    );
    ACTIVE.store(true, Ordering::Relaxed);
    let t0 = Instant::now();
    let mut n = 0;
    for _ in 0..3 {
        noise(n, settle);
        n += 1;
    }
    for (i, it) in items.iter().enumerate() {
        if i > 0 && i % NOISE_EVERY == 0 {
            noise(n, settle);
            n += 1;
        }
        one(n, it, settle);
        n += 1;
    }
    for _ in 0..2 {
        noise(n, settle);
        n += 1;
    }
    ACTIVE.store(false, Ordering::Relaxed);
    println!("sweep          done: {} options in {:.0} s", items.len(), t0.elapsed().as_secs_f64());
    if var("LARP_SETTINGS_SWEEP_CLOSE").as_deref() != Some("0") {
        std::thread::sleep(Duration::from_secs(2));
        crate::modules::lifecycle::end_title("the settings sweep is done", Box::new(|| {}));
    }
}
