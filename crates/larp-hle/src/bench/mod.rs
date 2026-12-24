//! Bench mode (`LARP_BENCH=<scenario>`): a test that repeats exactly. Once the player is in the
//! world, the title is driven through its own script natives (no input script): the clock set
//! and paused, a fixed weather and no wind, no new peds or traffic, the player invincible and
//! frozen; then a list of fixed stops, each a scripted camera at a fixed position and rotation
//! held for a fixed time, and camera flights along fixed paths one step per game frame. Frame
//! times are kept per stop and logged with markers, captures are labelled per stop, and the
//! title ends when the list is done.
//!
//! Scenarios ([`scenario`]): `LARP_BENCH=docks` (the stops around the docks save),
//! `LARP_BENCH=survey` (views around the start, to place stops from) or a scenario file's path.
//! Other switches: `LARP_BENCH_DIR=<folder>` where the summary (`bench-<scenario>.txt`) and the
//! captures (`bench-<stop>-<i>.png`, 3 consecutive presented frames after each hold, at half
//! size) go (default `LARP_CAPTURE`); `LARP_BENCH_QUIT=0` keeps the title running at the end;
//! `LARP_BENCH_CAM=<hash or name>` a camera type to try first; `LARP_BENCH_CAM_MODE=gameplay`
//! steers the gameplay camera (through the mouse look) instead of a script camera;
//! `LARP_BENCH_ANGLES=degrees|radians` says how the title takes camera rotations (default: found
//! from the gameplay camera, radians where that does not tell).
//!
//! Log lines (target `larp_hle::bench`): `stop <name> settle`, `stop <name> begin`, `stop <name>
//! end: <frames> frames, median ... ms` (times between presents inside the hold), `flight <name>
//! begin/end`, `capture <label> frames <n>..`, `done`.
//!
//! How natives are called ([`natives`]): their handlers are found in the mapped image by shape
//! and called with a call context of cells, from inside a native call the title's own scripts
//! make: the entry of PLAYER_PED_ID, which scripts call every frame, is hooked (as Kerosene's
//! ViceHook SDK does it, ACDevkit/Kerosene, MIT), so every call runs on the script thread with
//! a script running, the way the title's scripts call them. Native ids and signatures: the GTA VI
//! NativeDB (ScriptHook VI's, CC BY 4.0) as Kerosene's `natives.h` carries it.

pub mod frameclock;
pub mod natives;
pub mod scenario;
pub mod steady;

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use larp_loader::callhook::{self, Regs};

use natives::{Args, as_vec3, id, joaat};
use scenario::{Scenario, Step, View, along};

/// The bench, once installed.
static BENCH: Mutex<Option<Bench>> = Mutex::new(None);
/// Light mode's natives (`crate::light`): id to handler, once the tick is in for it.
static LIGHT_TABLE: std::sync::OnceLock<HashMap<u64, usize>> = std::sync::OnceLock::new();
/// Light mode's density calls made (the first is logged).
static LIGHT_CALLS: AtomicU64 = AtomicU64::new(0);
/// Callbacks other features run on the game's script thread each frame, inside the tick
/// (the money menu's queued action), and whether one asked for the tick to be put in.
static TICK_CALLBACKS: Mutex<Vec<fn()>> = Mutex::new(Vec::new());
static TICK_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What others add to a stop's end line (each text empty or begun with "; ").
static END_TEXTS: Mutex<Vec<fn() -> String>> = Mutex::new(Vec::new());

/// Adds `text` to every stop's end line.
pub fn add_end_text(text: fn() -> String) {
    END_TEXTS.lock().unwrap_or_else(|e| e.into_inner()).push(text);
}

/// Asks for the tick to be put in by [`install`] (call before it), as Light mode does.
pub fn want_tick() {
    TICK_WANTED.store(true, Ordering::Relaxed);
}

/// Runs `f` on the game's script thread once per game frame, inside the tick. Needs
/// [`want_tick`] before [`install`].
pub fn on_tick(f: fn()) {
    TICK_CALLBACKS.lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

/// The speedometer's natives ([`natives::id::SPEEDO`]): id to handler, once the tick is in.
static SPEEDO_TABLE: std::sync::OnceLock<HashMap<u64, usize>> = std::sync::OnceLock::new();

/// Calls the speedometer's native `native` with `args` on the script thread (inside the tick
/// only, see [`on_tick`]); `None` where this build has no such native.
pub(crate) fn speedo_native(native: u64, args: &Args) -> Option<[u64; 4]> {
    if !INSIDE.with(Cell::get) {
        return None;
    }
    let &entry = SPEEDO_TABLE.get()?.get(&native)?;
    // SAFETY: a handler from the scan of the mapped title, on the script thread inside a
    // script's native call (the tick); the caller passes the cells its signature lists.
    Some(unsafe { natives::invoke(entry, &args.0) })
}

/// The script reference of the live entity at `entity`, inside the tick only.
pub(crate) fn script_reference(entity: usize) -> Option<[u64; 2]> {
    if !INSIDE.with(Cell::get) {
        return None;
    }
    pool::reference(IMAGE.load(Ordering::Acquire), entity)
}

/// The title image's base, for [`pool`].
static IMAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The title's vehicles, read from its own entity pool: the way SixM's `pool.rs` reads it
/// (traidy2222/sixm; a read-only copy, its addresses and pool layout). The three routines'
/// first bytes are compared before anything is called.
mod pool {
    const LOCK: (usize, [u8; 8]) = (0x4B40, [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53]);
    const UNLOCK: (usize, [u8; 8]) = (0x4D9_DAB0, [0x48, 0x8B, 0x01, 0xFF, 0x49, 0x10, 0x75, 0x2A]);
    /// `(object, out reference, 2)`: the script reference of an entity.
    const GUID_OF: (usize, [u8; 8]) = (0x1FB_BAC0, [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0xC5]);
    const NATIVE_LOCK: usize = 0xAAD_44E0;
    /// Entity pools by kind; 2 holds the vehicles.
    const POOLS: usize = 0xABB_E7C0;
    const VEHICLES: usize = 2;
    const MOST: usize = 4096;

    /// The reference of the live entity at `entity`; none where the image is not the build.
    pub fn reference(base: usize, entity: usize) -> Option<[u64; 2]> {
        if base == 0 || entity == 0 {
            return None;
        }
        // SAFETY: inside the mapped image (the natives were found in it).
        let same = |f: (usize, [u8; 8])| unsafe { std::slice::from_raw_parts((base + f.0) as *const u8, 8) } == f.1;
        if !(same(LOCK) && same(UNLOCK) && same(GUID_OF)) {
            return None;
        }
        let mut guid = [0u64; 2];
        // SAFETY: this build's routines (compared above), on the script thread, under the lock
        // natives take; the caller's live entity.
        unsafe {
            let lock: extern "win64" fn(usize) = std::mem::transmute(base + LOCK.0);
            let unlock: extern "win64" fn(usize) = std::mem::transmute(base + UNLOCK.0);
            let guid_of: extern "win64" fn(usize, *mut u64, u32) = std::mem::transmute(base + GUID_OF.0);
            lock(base + NATIVE_LOCK);
            guid_of(entity, guid.as_mut_ptr(), 2);
            unlock(base + NATIVE_LOCK);
        }
        (guid[0] | guid[1] != 0).then_some(guid)
    }

    /// Every vehicle's reference; none where the image is not the build these offsets are of.
    pub fn vehicles(base: usize) -> Vec<[u64; 2]> {
        let mut found = Vec::new();
        if base == 0 {
            return found;
        }
        // SAFETY: inside the mapped image (the bench's natives were found in it).
        let same = |f: (usize, [u8; 8])| unsafe { std::slice::from_raw_parts((base + f.0) as *const u8, 8) } == f.1;
        if !(same(LOCK) && same(UNLOCK) && same(GUID_OF)) {
            return found;
        }
        // SAFETY: this build's routines (compared above), on the script thread; the pool is
        // read under the lock natives take, its count bounded.
        unsafe {
            let lock: extern "win64" fn(usize) = std::mem::transmute(base + LOCK.0);
            let unlock: extern "win64" fn(usize) = std::mem::transmute(base + UNLOCK.0);
            let guid_of: extern "win64" fn(usize, *mut u64, u32) = std::mem::transmute(base + GUID_OF.0);
            lock(base + NATIVE_LOCK);
            let pool = *((base + POOLS + VEHICLES * 8) as *const usize);
            if pool != 0 {
                let items = *(pool as *const usize);
                let size = *((pool + 8) as *const u32) as usize;
                let capacity = (*((pool + 12) as *const u32) as usize).min(MOST);
                let flags = *((pool + 40) as *const *const u32);
                let mask = *((pool + 48) as *const u32);
                if size > 0 && items != 0 && !flags.is_null() && mask != 0 {
                    for i in 0..capacity {
                        if *flags.add(i) & mask != mask {
                            continue;
                        }
                        let mut guid = [0u64; 2];
                        guid_of(items + i * size, guid.as_mut_ptr(), 2);
                        if guid[0] | guid[1] != 0 {
                            found.push(guid);
                        }
                    }
                }
            }
            unlock(base + NATIVE_LOCK);
        }
        found
    }
}

/// The game frame the bench last stepped on.
static LAST_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

thread_local! {
    /// The bench is calling natives on this thread (its own calls of hooked natives pass).
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

/// Camera types tried for the script camera, by name (GTA V and RDR2 use these).
const CAMERA_NAMES: &[&str] = &[
    "DEFAULT_SCRIPTED_CAMERA",
    "DEFAULT_SCRIPTED_FLY_CAMERA",
    "DEFAULT_ANIMATED_CAMERA",
    "DEFAULT_SPLINE_CAMERA",
    "TIMED_SPLINE_CAMERA",
    "CUSTOM_TIMED_SPLINE_CAMERA",
    "SMOOTHED_SPLINE_CAMERA",
    "ROUNDED_SPLINE_CAMERA",
];

/// Camera types the title's scripts asked for (CREATE_CAMERA's first cell), tried first.
static TITLE_CAMERAS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Puts the tick in for the bench if `LARP_BENCH` names a scenario, and for Light mode's
/// people and cars if it is on at the start (`crate::light`): the native table and the tick
/// hook, one for both.
///
/// # Safety
/// `base` is the mapped title image, and no title thread runs yet.
pub unsafe fn install(base: usize) {
    // The steady clock's patch (`LARP_BENCH_STEADY=1` in bench mode; nothing otherwise), and the
    // frame clock for VIrage runs (`LARP_BENCH_FRAME_CLOCK=<ms>`, which puts the patch in by itself).
    if larp_gpu::bench::on() || frameclock::step_ms().is_some() {
        // SAFETY: the caller's promise.
        unsafe { steady::install(base) };
        frameclock::install(base);
    }
    // Light mode's people and cars, or a density switch (`crate::light`).
    let light = crate::light::on() || crate::light::density_switched();
    let scenario = if larp_gpu::bench::on() {
        let value = std::env::var("LARP_BENCH").unwrap_or_default();
        match Scenario::named(&value) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::error!("bench: no scenario `{value}`: {e}; the bench is off");
                None
            }
        }
    } else {
        None
    };
    if scenario.is_none() && !light && !TICK_WANTED.load(Ordering::Relaxed) {
        return;
    }
    IMAGE.store(base, Ordering::Relaxed);
    // SAFETY: the caller's promise.
    let Some(table) = (unsafe { tick_in(base, scenario.is_some()) }) else {
        if light {
            tracing::warn!("light mode: people and cars are not lowered this run (no tick, above)");
        }
        return;
    };
    let _ = SPEEDO_TABLE.set(id::SPEEDO.iter().filter_map(|n| Some((n.1, *table.get(&n.1)?))).collect());
    if light {
        let missing: Vec<&str> =
            crate::light::NATIVES.iter().filter(|n| !table.contains_key(n)).map(|&n| id::name(n)).collect();
        if missing.is_empty() {
            let _ = LIGHT_TABLE.set(crate::light::NATIVES.iter().map(|n| (*n, table[n])).collect());
            crate::light::ticking();
            if scenario.is_some() {
                tracing::info!("light mode: the bench holds people and cars at none itself unless its scene says traffic 1; ours run only then");
            }
        } else {
            tracing::warn!("light mode: natives not in this build: {}; people and cars are not lowered", missing.join(", "));
        }
    }
    if let Some(scenario) = scenario {
        let drive: &[(&str, u64)] = if scenario.drives() { id::DRIVE } else { &[] };
        let missing: Vec<&str> = id::ALL.iter().chain(drive).filter(|n| !table.contains_key(&n.1)).map(|n| n.0).collect();
        if !missing.is_empty() {
            tracing::error!("bench: natives not in this build: {}; the bench is off", missing.join(", "));
            return;
        }
        let steps = scenario.steps.len();
        let name = scenario.name.clone();
        tracing::info!("bench: scenario {name}: {steps} steps");
        *BENCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(Bench::new(table, scenario));
    }
}

/// The native table and the tick hook on PLAYER_PED_ID's entry (and, for the bench, the watch
/// of the title's camera types); the table of the natives found, `None` with the tick not in.
///
/// # Safety
/// As [`install`].
unsafe fn tick_in(base: usize, bench: bool) -> Option<HashMap<u64, usize>> {
    let who = if bench {
        "bench"
    } else if crate::light::on() {
        "light mode"
    } else {
        "game tick"
    };
    // SAFETY: the caller's mapped image; its headers give its size.
    let image = unsafe {
        let pe = ((base + 0x3C) as *const u32).read_unaligned() as usize;
        let size = ((base + pe + 0x18 + 56) as *const u32).read_unaligned() as usize;
        std::slice::from_raw_parts(base as *const u8, size)
    };
    let began = Instant::now();
    let scan = match natives::scan(image) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("{who}: the native handlers were not found ({e}); no tick");
            return None;
        }
    };
    let table: HashMap<u64, usize> = id::ALL
        .iter()
        .chain(id::DRIVE)
        .chain(id::SPEEDO)
        .filter_map(|n| scan.handlers.get(&n.1).map(|&h| (n.1, base + h as usize)))
        .collect();
    tracing::info!(
        "{who}: {} native handlers found ({} repeated) in {} ms",
        scan.handlers.len(),
        scan.repeated,
        began.elapsed().as_millis()
    );
    // The tick: PLAYER_PED_ID's entry (`push rsi; push rdi; push rbx; sub rsp, imm8`).
    let Some(&tick) = table.get(&id::PLAYER_PED_ID) else {
        tracing::error!("{who}: PLAYER_PED_ID not found; no tick");
        return None;
    };
    // SAFETY: inside the image's code.
    let prologue: [u8; 7] = unsafe { (tick as *const [u8; 7]).read_unaligned() };
    if prologue[..6] != [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC] {
        tracing::error!("{who}: PLAYER_PED_ID's entry is not as expected ({prologue:02x?}); no tick");
        return None;
    }
    // SAFETY: the caller's promise; `hook_entry` compares the bytes first.
    if let Err(e) = unsafe { callhook::hook_entry(tick, &prologue, ticked) } {
        tracing::error!("{who}: the tick hook is not in: {e}");
        return None;
    }
    if !bench {
        tracing::info!(
            "{who}: ticks on PLAYER_PED_ID (t+{:#x}); natives after Kerosene (ACDevkit, MIT) and the GTA VI NativeDB (CC BY 4.0)",
            tick - base
        );
        return Some(table);
    }
    // The camera types the title's scripts make (to try them for the bench camera).
    let create = table[&id::CREATE_CAMERA];
    // SAFETY: inside the image's code.
    let head: [u8; 6] = unsafe { (create as *const [u8; 6]).read_unaligned() };
    if head == [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28] {
        // SAFETY: as above.
        if let Err(e) = unsafe { callhook::hook_entry(create, &head, camera_created) } {
            tracing::warn!("bench: the title's camera types are not watched: {e}");
        }
    }
    tracing::info!(
        "bench: ticks on PLAYER_PED_ID (t+{:#x}); natives after Kerosene (ACDevkit, MIT) and the GTA VI NativeDB (CC BY 4.0)",
        tick - base
    );
    Some(table)
}

/// Light mode's people and cars for this frame (`crate::light::densities`), on the script
/// thread inside the tick; nothing while the bench is in (it holds them at none).
fn light_step() {
    let Some(table) = LIGHT_TABLE.get() else { return };
    let calls = crate::light::densities();
    if calls.iter().all(Option::is_none) {
        return;
    }
    // A bench that holds people and cars at none calls its own; one that leaves them to the
    // title (`traffic 1`) lets ours run, so their cost can be measured.
    if BENCH.try_lock().map_or(true, |b| b.as_ref().is_some_and(|b| !b.scen.traffic)) {
        return;
    }
    for (native, value) in calls.into_iter().flatten() {
        let Some(&entry) = table.get(&native) else { continue };
        // SAFETY: a handler from the scan of the mapped title, on the script thread inside a
        // script's native call (the tick), with the one float cell each of these takes.
        unsafe { natives::invoke(entry, &Args::new().float(value).0) };
    }
    if LIGHT_CALLS.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::info!(
            "light mode: people and cars lowered from frame {} on (population multipliers each frame)",
            larp_gpu::frame::current()
        );
    }
}

/// At PLAYER_PED_ID's entry, on the script thread: one bench step per game frame.
unsafe extern "C" fn ticked(_regs: *mut Regs) {
    if INSIDE.with(Cell::get) {
        return;
    }
    let frame = larp_gpu::frame::current();
    let before = LAST_FRAME.swap(frame, Ordering::AcqRel);
    if before == frame {
        return;
    }
    if before == u64::MAX {
        tracing::info!("bench: first tick (a title script called PLAYER_PED_ID) at frame {frame}");
    }
    INSIDE.with(|c| c.set(true));
    let _ = std::panic::catch_unwind(|| {
        if let Ok(mut guard) = BENCH.try_lock()
            && let Some(bench) = guard.as_mut()
        {
            bench.step(frame);
        }
        light_step();
        let callbacks: Vec<fn()> = TICK_CALLBACKS.try_lock().map(|c| c.clone()).unwrap_or_default();
        for f in callbacks {
            f();
        }
    });
    INSIDE.with(|c| c.set(false));
}

/// At CREATE_CAMERA's entry: the camera type a title script asks for, kept (first 32).
unsafe extern "C" fn camera_created(regs: *mut Regs) {
    if INSIDE.with(Cell::get) {
        return;
    }
    // SAFETY: the handler's argument is its call context; its first cell the camera type.
    let hash = unsafe {
        let ctx = (*regs).rcx as *const *const u32;
        if ctx.is_null() {
            return;
        }
        let args = ctx.read();
        if args.is_null() {
            return;
        }
        args.read()
    };
    let mut seen = TITLE_CAMERAS.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 32 && !seen.contains(&hash) {
        seen.push(hash);
        tracing::info!("bench: a title script makes a camera of type {hash:#010x}");
    }
}

/// How the bench camera is shown.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Camera {
    /// Not chosen yet.
    None,
    /// A script camera (its handle).
    Script(i32),
    /// The gameplay camera behind the frozen player, steered through the mouse look.
    Gameplay,
}

#[derive(Debug)]
enum Phase {
    /// Until the world has been up for the scenario's `start` seconds.
    Waiting,
    /// Trying camera type `index` of the list; `cam` made at `frame`.
    Trying { index: usize, cam: i32, frame: u64 },
    /// At step `index`.
    Step { index: usize, stage: Stage, since: Instant },
    /// After the last step, while the pictures of a flight saved whole are written.
    Draining { since: Instant },
    Done,
}

#[derive(Debug)]
enum Stage {
    Settle,
    Hold { frame: u64, draws: u64 },
    /// A capture of frames from `first` on.
    Capture { first: u64 },
    /// A flight at frame `k` of its path.
    Fly { k: u32, frame: u64, draws: u64 },
}

/// Frame-time figures of a window, in milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub frames: usize,
    pub median: f64,
    pub avg: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

/// The figures of `times` (microseconds between presents).
pub fn stats(times: &[u32]) -> Option<Stats> {
    if times.is_empty() {
        return None;
    }
    let mut s = times.to_vec();
    s.sort_unstable();
    let q = |share: f64| f64::from(s[((s.len() - 1) as f64 * share).round() as usize]) / 1e3;
    Some(Stats {
        frames: s.len(),
        median: q(0.5),
        avg: s.iter().map(|&t| f64::from(t)).sum::<f64>() / s.len() as f64 / 1e3,
        p95: q(0.95),
        p99: q(0.99),
        max: q(1.0),
    })
}

struct Bench {
    table: HashMap<u64, usize>,
    scen: Scenario,
    phase: Phase,
    camera: Camera,
    /// Camera types to try, in order.
    candidates: Vec<(String, u32)>,
    ped: [u64; 2],
    /// The player's position when the bench began (`rel` positions start here).
    origin: [f32; 3],
    /// Camera rotations are in degrees (else radians).
    degrees: bool,
    called: Vec<u64>,
    world_since: Option<Instant>,
    /// Since when the world has been drawn with a player (whatever the screen natives say).
    drawn_since: Option<Instant>,
    said_loose: bool,
    draw_rate: (Instant, u64, u64, f64),
    last_wait_note: Instant,
    last_check: Instant,
    started: Instant,
    lines: Vec<String>,
    /// A drive's vehicle (zero: none yet), where it was a second ago, and the seconds it stood.
    car: [u64; 2],
    /// Where the current drive step wants the player (a kind of vehicle or `foot`), and the
    /// vehicles the player has left.
    place: Option<String>,
    cars_left: Vec<[u64; 2]>,
    left_at: Option<Instant>,
    car_at: [f32; 3],
    car_checked: Instant,
    car_stood: u32,
    /// Seconds in a row the vehicle has not moved at all, pushes or not: the game stands (a dialog).
    car_frozen: u32,
    /// Seconds into the current step at its last repeated clear.
    cleared: f32,
    /// The steady clock moves the game's times to each step's base (`steady`).
    steady: bool,
    /// A flight was saved whole (the end waits for its pictures).
    saved_whole: bool,
}

fn wrap180(a: f32) -> f32 {
    let mut a = a % 360.0;
    if a > 180.0 {
        a -= 360.0;
    } else if a < -180.0 {
        a += 360.0;
    }
    a
}

/// The direction a camera at (pitch, yaw) in degrees looks along (GTA axes: yaw 0 is +y, 90 is -x).
fn forward(pitch: f32, yaw: f32) -> [f32; 3] {
    let (p, y) = (pitch.to_radians(), yaw.to_radians());
    [-y.sin() * p.cos(), y.cos() * p.cos(), p.sin()]
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn show(v: [f32; 3]) -> String {
    format!("{:.2} {:.2} {:.2}", v[0], v[1], v[2])
}

/// Frames a flight saved whole takes past its own: the pictures come a few presents behind the
/// game frame that placed the camera.
const WHOLE_MARGIN: u64 = 8;

/// Whether the repeated clear is due: `every` seconds since the last (`last`, seconds into the
/// stage), while settling, or in the timed part too with `in_hold`.
fn repeat_due(every: f32, last: f32, held: f32, timed: bool, in_hold: bool) -> bool {
    every > 0.0 && (!timed || in_hold) && held >= last + every
}

impl Bench {
    fn new(table: HashMap<u64, usize>, scen: Scenario) -> Bench {
        let now = Instant::now();
        let mut candidates = Vec::new();
        if let Ok(v) = std::env::var("LARP_BENCH_CAM") {
            let v = v.trim();
            let hash = u32::from_str_radix(v.trim_start_matches("0x"), 16).ok().filter(|_| v.starts_with("0x"));
            candidates.push((v.to_owned(), hash.unwrap_or_else(|| joaat(v))));
        }
        candidates.extend(CAMERA_NAMES.iter().map(|n| (n.to_string(), joaat(n))));
        Bench {
            table,
            scen,
            phase: Phase::Waiting,
            camera: Camera::None,
            candidates,
            ped: [0; 2],
            origin: [0.0; 3],
            degrees: true,
            called: Vec::new(),
            world_since: None,
            drawn_since: None,
            said_loose: false,
            draw_rate: (now, larp_gpu::frame::draws(), larp_gpu::frame::current(), 0.0),
            last_wait_note: now,
            last_check: now,
            started: now,
            lines: Vec::new(),
            car: [0; 2],
            place: None,
            cars_left: Vec::new(),
            left_at: None,
            car_at: [0.0; 3],
            car_checked: now,
            car_stood: 0,
            car_frozen: 0,
            cleared: 0.0,
            steady: false,
            saved_whole: false,
        }
    }

    /// Calls native `id` with `args`.
    fn call(&mut self, id: u64, args: Args) -> [u64; 4] {
        let Some(&entry) = self.table.get(&id) else { return [0; 4] };
        if !self.called.contains(&id) {
            self.called.push(id);
            tracing::info!("bench: first call of {} ({id:#018x})", id::name(id));
        }
        // SAFETY: a handler from the scan of the mapped title, on the script thread inside a
        // script's native call (the tick), with the cells the NativeDB gives it.
        unsafe { natives::invoke(entry, &args.0) }
    }

    fn int(&mut self, id: u64, args: Args) -> i32 {
        self.call(id, args)[0] as i32
    }

    fn vec(&mut self, id: u64, args: Args) -> [f32; 3] {
        as_vec3(self.call(id, args))
    }

    fn deg(&self, v: f32) -> f32 {
        if self.degrees { v } else { v.to_degrees() }
    }

    fn game_angle(&self, deg: f32) -> f32 {
        if self.degrees { deg } else { deg.to_radians() }
    }

    fn step(&mut self, frame: u64) {
        let now = Instant::now();
        // The host's draws a frame over the last second (the world draws thousands).
        if now.duration_since(self.draw_rate.0) >= Duration::from_secs(1) {
            let draws = larp_gpu::frame::draws();
            let rate = draws.saturating_sub(self.draw_rate.1) as f64 / frame.saturating_sub(self.draw_rate.2).max(1) as f64;
            self.draw_rate = (now, draws, frame, rate);
        }
        if !matches!(self.phase, Phase::Waiting | Phase::Done) {
            self.hold_conditions();
            if self.steady {
                // The paused clock still follows a jump of the game's time (run st-dlaa-1: 22:00
                // read 01:43 after a jump of 519 s), one frame after it: set it every frame.
                let (ch, cm) = self.scen.clock;
                self.call(id::SET_CLOCK_TIME, Args::new().int(ch).int(cm).int(0).bool(false));
            }
        }
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Waiting => self.phase = self.wait(now),
            Phase::Trying { index, cam, frame: made } => self.phase = self.try_camera(index, cam, made, frame),
            Phase::Step { index, stage, since } => self.phase = self.run(index, stage, since, frame, now),
            Phase::Draining { since } => {
                self.phase = if now.duration_since(since) >= Duration::from_secs(5) { self.finish() } else { Phase::Draining { since } };
            }
            Phase::Done => {}
        }
    }

    fn wait(&mut self, now: Instant) -> Phase {
        if now.duration_since(self.last_check) < Duration::from_millis(250) {
            return Phase::Waiting;
        }
        self.last_check = now;
        let ped = self.call(id::PLAYER_PED_ID, Args::new());
        let loading = self.int(id::GET_IS_LOADING_SCREEN_ACTIVE, Args::new()) != 0;
        let faded_in = self.int(id::IS_SCREEN_FADED_IN, Args::new()) != 0;
        let drawn = self.draw_rate.3 >= 1000.0 && (ped[0] | ped[1]) != 0;
        // The world drawn with a player for 40 s also counts, whatever the two screen natives say
        // (in case they mean something else in this title).
        if !drawn {
            self.drawn_since = None;
        }
        let long_drawn = drawn && now.duration_since(*self.drawn_since.get_or_insert(now)) >= Duration::from_secs(40);
        if long_drawn && (loading || !faded_in) && !self.said_loose {
            self.said_loose = true;
            tracing::info!("bench: the world has been drawn for 40 s (loading screen {loading}, faded in {faded_in}): taken as up");
        }
        let world = drawn && ((!loading && faded_in) || long_drawn);
        if now.duration_since(self.last_wait_note) >= Duration::from_secs(10) {
            self.last_wait_note = now;
            tracing::info!(
                "bench: waiting for the world: {:.0} draws a frame, loading screen {loading}, faded in {faded_in}, player {}",
                self.draw_rate.3,
                (ped[0] | ped[1]) != 0
            );
        }
        if !world {
            if self.world_since.take().is_some() {
                tracing::info!("bench: the world went away again; waiting");
            }
            return Phase::Waiting;
        }
        let since = *self.world_since.get_or_insert(now);
        if now.duration_since(since).as_secs_f32() < self.scen.start {
            return Phase::Waiting;
        }
        self.ped = [ped[0], ped[1]];
        self.setup();
        if self.scen.drives() {
            tracing::info!("bench: a drive: the gameplay camera as the title runs it, the player not frozen");
            self.camera = Camera::Gameplay;
            return self.begin_step(0, now);
        }
        if std::env::var("LARP_BENCH_CAM_MODE").is_ok_and(|v| v.trim() == "gameplay") {
            self.use_gameplay_camera("LARP_BENCH_CAM_MODE=gameplay");
            return self.begin_step(0, now);
        }
        self.next_candidate(0)
    }

    /// The fixed conditions, once: clock, weather, wind, no wanted level or random cops and
    /// boats, the player invincible and frozen. Logs what the title had before.
    fn setup(&mut self) {
        let (h, m) = (self.int(id::GET_CLOCK_HOURS, Args::new()), self.int(id::GET_CLOCK_MINUTES, Args::new()));
        let ped = self.ped;
        self.origin = self.vec(id::GET_ENTITY_COORDS, Args::new().entity(ped).bool(false));
        let heading = f32::from_bits(self.call(id::GET_ENTITY_HEADING, Args::new().entity(ped))[0] as u32);
        let cam = self.vec(id::GET_GAMEPLAY_CAM_COORD, Args::new());
        let rot = self.vec(id::GET_GAMEPLAY_CAM_ROT, Args::new().int(2));
        // Degrees or radians: which reading of the gameplay camera's rotation looks at the player.
        let to = {
            let d = [self.origin[0] - cam[0], self.origin[1] - cam[1], self.origin[2] + 0.4 - cam[2]];
            let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-4);
            [d[0] / l, d[1] / l, d[2] / l]
        };
        let dot = |f: [f32; 3]| f[0] * to[0] + f[1] * to[1] + f[2] * to[2];
        let as_deg = dot(forward(rot[0], rot[2]));
        let as_rad = dot(forward(rot[0].to_degrees(), rot[2].to_degrees()));
        // The title takes radians. With the camera's rotation near 0 both readings look the same way,
        // so a tie says nothing: degrees only where that reading is clearly the better one.
        // `LARP_BENCH_ANGLES=degrees|radians` decides it outright.
        self.degrees = match std::env::var("LARP_BENCH_ANGLES").ok().as_deref().map(str::trim) {
            Some("degrees") => true,
            Some("radians") => false,
            _ => as_deg > as_rad + 0.2,
        };
        tracing::info!(
            "bench: in the world after {:.1} s; the clock was {h:02}:{m:02}; player at {} heading {heading:.2}; \
             gameplay camera at {} rot {} (rotations read as {}: toward the player {as_deg:.2} as degrees, {as_rad:.2} as radians)",
            self.started.elapsed().as_secs_f32(),
            show(self.origin),
            show(cam),
            show(rot),
            if self.degrees { "degrees" } else { "radians" }
        );
        let (ch, cm) = self.scen.clock;
        self.call(id::SET_CLOCK_TIME, Args::new().int(ch).int(cm).int(0).bool(false));
        self.call(id::PAUSE_CLOCK, Args::new().bool(!self.scen.clock_runs).bool(false));
        self.set_weather();
        let wind = self.scen.wind;
        self.call(id::SET_WIND_SPEED, Args::new().float(wind));
        self.call(id::SET_MAX_WANTED_LEVEL, Args::new().int(0));
        self.call(id::SET_CREATE_RANDOM_COPS, Args::new().bool(false));
        self.call(id::SET_RANDOM_BOATS, Args::new().bool(false));
        self.call(id::SET_ENTITY_INVINCIBLE, Args::new().entity(ped).bool(true));
        if !self.scen.drives() {
            self.call(id::FREEZE_ENTITY_POSITION, Args::new().entity(ped).bool(true));
        }
        let (h2, m2) = (self.int(id::GET_CLOCK_HOURS, Args::new()), self.int(id::GET_CLOCK_MINUTES, Args::new()));
        tracing::info!(
            "bench: conditions set: clock {ch:02}:{cm:02} paused (reads {h2:02}:{m2:02}), weather {}{} ({:#010x}), wind {}, \
             no peds or traffic made, player invincible and frozen",
            self.scen.weather,
            if self.scen.weather_forced { " forced" } else { "" },
            joaat(&self.scen.weather),
            self.scen.wind
        );
        if self.scen.steady > 0.0 {
            if steady::patched() {
                steady::fix_step(self.scen.steady);
                tracing::info!("bench steady: a fixed step of {} ms every frame from now on", self.scen.steady);
            } else {
                tracing::warn!("bench steady: the scenario asks for a fixed step but LARP_BENCH_STEADY=1 is not set (or the patch failed): the title's real time steps");
            }
            self.steady = true;
        }
    }

    fn set_weather(&mut self) {
        let hash = joaat(&self.scen.weather);
        // SET_WEATHER_TYPE(type, persist, force, ..., blend 0): as Kerosene's Time & Weather applies
        // one. With `force` clear a blend of 0 only moves the schedule to a day that shows the type
        // (nothing where the season has none); set, the type itself is forced.
        let force = self.scen.weather_forced;
        self.call(id::SET_WEATHER_TYPE, Args::new().uint(hash).bool(true).bool(force).bool(true).float(0.0).bool(false).bool(false));
    }

    /// Every frame once begun: no new peds or vehicles.
    fn hold_conditions(&mut self) {
        if self.scen.traffic {
            return;
        }
        for n in [
            id::SET_PED_DENSITY_MULTIPLIER_THIS_FRAME,
            id::SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME,
            id::SET_AMBIENT_PED_DENSITY_MULTIPLIER_THIS_FRAME,
            id::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME,
            id::SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME,
            id::SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME,
        ] {
            self.call(n, Args::new().float(0.0));
        }
    }

    /// The first step's view, where camera types are tried.
    fn first_view(&self) -> View {
        match &self.scen.steps[0] {
            Step::Stop { view, .. } => view.at(self.origin),
            Step::Flight { points, .. } => points[0].at(self.origin),
            Step::Drive { .. } => View { pos: self.origin, rel: false, pitch: 0.0, yaw: 0.0 },
        }
    }

    /// The player at the wheel of the nearest vehicle, which is told to drive around; false
    /// while there is none.
    fn seat(&mut self) -> bool {
        if self.car != [0; 2] || self.place.as_deref() == Some("foot") {
            return true;
        }
        // Two seconds after leaving a vehicle: the leave is done before the next seat.
        if self.left_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return false;
        }
        let ped = self.ped;
        let want = self.place.clone();
        let at = self.vec(id::GET_ENTITY_COORDS, Args::new().entity(ped).bool(false));
        // The nearest vehicle of the title's pool whose driver's seat is empty. (The title's own
        // search by place, GET_CLOSEST_VEHICLE, read a missing seat record and faulted: run
        // cam-explore-b2, title +0x4AAD563.)
        let mut best: Option<([u64; 2], f32)> = None;
        for car in pool::vehicles(IMAGE.load(Ordering::Relaxed)) {
            let d = dist(at, self.vec(id::GET_ENTITY_COORDS, Args::new().entity(car).bool(false)));
            if d > 400.0 || best.is_some_and(|b| b.1 <= d) || self.cars_left.contains(&car) {
                continue;
            }
            if let Some(want) = &want
                && self.kind_of(car) != *want
            {
                continue;
            }
            let driver = self.call(id::GET_PED_IN_VEHICLE_SEAT, Args::new().entity(car).int(-1));
            if driver[0] | driver[1] == 0 {
                best = Some((car, d));
            }
        }
        let Some((car, _)) = best else {
            tracing::info!(
                "bench: drive: no {} with an empty driver's seat within 400 m of {}",
                want.as_deref().unwrap_or("vehicle"),
                show(at)
            );
            return false;
        };
        let kind = self.kind_of(car);
        let model = self.call(id::GET_ENTITY_MODEL, Args::new().entity(car))[0];
        self.car = car;
        self.car_at = self.vec(id::GET_ENTITY_COORDS, Args::new().entity(car).bool(false));
        self.call(id::FREEZE_ENTITY_POSITION, Args::new().entity(ped).bool(false));
        self.call(id::SET_ENTITY_VISIBLE, Args::new().entity(ped).bool(true));
        self.call(id::SET_PED_INTO_VEHICLE, Args::new().entity(ped).entity(car).int(-1));
        self.call(id::SET_VEHICLE_ENGINE_ON, Args::new().entity(car).bool(true).bool(true).bool(false));
        self.call(id::TASK_VEHICLE_DRIVE_WANDER, Args::new().entity(ped).entity(car).float(12.0).int(786_603).int(0));
        tracing::info!(
            "bench: drive: vehicle {:#x}:{:#x} (a {kind}, model {model:#x}) at {} ({:.1} m from the player): the player put at its wheel, told to drive around",
            car[0],
            car[1],
            show(self.car_at),
            dist(at, self.car_at)
        );
        true
    }

    /// What kind of vehicle `car` is, by the title's own model tests: car, boat, heli, plane,
    /// or other (none of the four: bikes among them).
    fn kind_of(&mut self, car: [u64; 2]) -> String {
        let model = self.call(id::GET_ENTITY_MODEL, Args::new().entity(car))[0];
        if let Some(kind) = self.scen.kinds.iter().find(|k| k.1.contains(&model)) {
            return kind.0.clone();
        }
        for (kind, native) in [
            ("car", id::IS_THIS_MODEL_A_CAR),
            ("boat", id::IS_THIS_MODEL_A_BOAT),
            ("heli", id::IS_THIS_MODEL_A_HELI),
            ("plane", id::IS_THIS_MODEL_A_PLANE),
        ] {
            if self.call(native, Args::new().u64(model))[0] & 0xFF != 0 {
                return kind.to_owned();
            }
        }
        "other".to_owned()
    }

    /// The player for a step that names a place: out of the vehicle for `foot`, into the
    /// nearest vehicle of another kind for a kind the current one is not.
    fn go_to(&mut self, place: &str) {
        let (ped, car) = (self.ped, self.car);
        let here = if car == [0; 2] { "foot".to_owned() } else { self.kind_of(car) };
        self.place = Some(place.to_owned());
        if here == place {
            return;
        }
        if car != [0; 2] {
            // 16: out at once, no animation (the vehicle is moving).
            self.call(id::TASK_LEAVE_VEHICLE, Args::new().entity(ped).entity(car).int(16).entity([0; 2]).u64(0).int(0));
            self.cars_left.push(car);
            self.left_at = Some(Instant::now());
            self.car = [0; 2];
            tracing::info!("bench: drive: the player told to leave the {here} (for {place})");
        }
    }

    /// Once a second in a drive: the vehicle found if there was none, where it and the player
    /// are, and a push forward when it has stood for three seconds.
    fn drive_tick(&mut self, now: Instant) {
        if now.duration_since(self.car_checked) < Duration::from_secs(1) {
            return;
        }
        self.car_checked = now;
        if !self.seat() {
            return;
        }
        let (ped, car) = (self.ped, self.car);
        if car == [0; 2] {
            let player = self.vec(id::GET_ENTITY_COORDS, Args::new().entity(ped).bool(false));
            let cam = self.vec(id::GET_FINAL_RENDERED_CAM_COORD, Args::new());
            tracing::info!("bench: drive: on foot at {}; camera {:.2} m from the player", show(player), dist(cam, player));
            return;
        }
        let at = self.vec(id::GET_ENTITY_COORDS, Args::new().entity(car).bool(false));
        let player = self.vec(id::GET_ENTITY_COORDS, Args::new().entity(ped).bool(false));
        let moved = dist(at, self.car_at);
        self.car_at = at;
        self.car_stood = if moved < 1.0 { self.car_stood + 1 } else { 0 };
        // A push gives it 10 m/s, so a vehicle at the same place for ten seconds is a game that
        // stands (a "couldn't save" screen, 12-22): the stop's frame times are not a drive's.
        self.car_frozen = if moved < 0.01 { self.car_frozen + 1 } else { 0 };
        if self.car_frozen == 10 {
            tracing::warn!("bench: drive: THE GAME STANDS: the vehicle has not moved at all for 10 s, pushes included; the frame times from here are not a drive's");
        }
        let cam = self.vec(id::GET_FINAL_RENDERED_CAM_COORD, Args::new());
        tracing::info!(
            "bench: drive: vehicle at {} moved {moved:.1} m in a second; player {:.1} m from it; camera {:.2} m from the player, {:+.2} m above",
            show(at),
            dist(at, player),
            dist(cam, player),
            cam[2] - player[2]
        );
        if self.car_stood >= 3 {
            self.car_stood = 0;
            tracing::info!("bench: drive: the vehicle stood for 3 s: pushed forward and told to drive around again");
            self.call(id::SET_VEHICLE_FORWARD_SPEED, Args::new().entity(car).float(10.0).bool(false));
            self.call(id::TASK_VEHICLE_DRIVE_WANDER, Args::new().entity(ped).entity(car).float(12.0).int(786_603).int(0));
        }
    }

    /// Makes a script camera of candidate `index` (or the next that makes one) at the first view.
    fn next_candidate(&mut self, mut index: usize) -> Phase {
        // The title's own camera types first, once they are known.
        let title: Vec<u32> = TITLE_CAMERAS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for h in title {
            if !self.candidates.iter().any(|c| c.1 == h) {
                self.candidates.insert(index.min(self.candidates.len()), (format!("title {h:#010x}"), h));
            }
        }
        let view = self.first_view();
        self.place_player(view, false);
        while index < self.candidates.len() {
            let (name, hash) = self.candidates[index].clone();
            let cam = self.int(id::CREATE_CAMERA, Args::new().uint(hash).bool(false));
            if cam < 0 {
                tracing::info!("bench: no camera of type {name} ({hash:#010x})");
                index += 1;
                continue;
            }
            tracing::info!("bench: camera {cam} of type {name} ({hash:#010x}) made; checking that it renders");
            self.aim_script(cam, view);
            let fov = self.scen.fov;
            self.call(id::SET_CAM_FOV, Args::new().int(cam).float(fov));
            self.call(id::SET_CAM_ACTIVE, Args::new().int(cam).bool(true));
            self.call(id::RENDER_SCRIPT_CAMS, Args::new().bool(true).bool(false).int(0).bool(true).bool(false).int(0));
            return Phase::Trying { index, cam, frame: larp_gpu::frame::current() };
        }
        self.use_gameplay_camera("no script camera type rendered");
        self.begin_step(0, Instant::now())
    }

    fn try_camera(&mut self, index: usize, cam: i32, made: u64, frame: u64) -> Phase {
        let view = self.first_view();
        self.aim_script(cam, view);
        if frame < made + 20 {
            return Phase::Trying { index, cam, frame: made };
        }
        let at = self.vec(id::GET_FINAL_RENDERED_CAM_COORD, Args::new());
        let rot = self.vec(id::GET_FINAL_RENDERED_CAM_ROT, Args::new().int(2));
        let rendering = self.int(id::IS_CAM_RENDERING, Args::new().int(cam)) != 0;
        let off = dist(at, view.pos);
        if off < 1.0 {
            tracing::info!(
                "bench: script camera {cam} renders (type {}, rendered at {} rot {}, {off:.2} m off, IS_CAM_RENDERING {rendering})",
                self.candidates[index].0,
                show(at),
                show(rot)
            );
            self.camera = Camera::Script(cam);
            return self.begin_step(0, Instant::now());
        }
        tracing::info!(
            "bench: camera {cam} of type {} does not render (the rendered camera is at {} rot {}, {off:.1} m off; IS_CAM_RENDERING {rendering})",
            self.candidates[index].0,
            show(at),
            show(rot)
        );
        self.call(id::SET_CAM_ACTIVE, Args::new().int(cam).bool(false));
        self.call(id::DESTROY_CAM, Args::new().int(cam).bool(false));
        self.call(id::RENDER_SCRIPT_CAMS, Args::new().bool(false).bool(false).int(0).bool(true).bool(false).int(0));
        self.next_candidate(index + 1)
    }

    fn use_gameplay_camera(&mut self, why: &str) {
        let hooked = crate::mouselook::look_hooked();
        tracing::info!(
            "bench: the gameplay camera behind the frozen player is the bench camera ({why}); steered through the mouse look: {}",
            if hooked { "yes" } else { "no, the look hook is not in: its rotation is the title's" }
        );
        self.camera = Camera::Gameplay;
    }

    /// The script camera at `view`.
    fn aim_script(&mut self, cam: i32, view: View) {
        let rot = [self.game_angle(view.pitch), 0.0, self.game_angle(view.yaw)];
        self.call(id::SET_CAM_COORD, Args::new().int(cam).vec3(view.pos).bool(false));
        self.call(id::SET_CAM_ROT, Args::new().int(cam).vec3(rot).int(2).bool(false));
    }

    /// The player for `view`: with a script camera hidden just under it (streaming follows the
    /// player), with the gameplay camera 3 m ahead of it facing the view's way.
    fn place_player(&mut self, view: View, teleport_only: bool) {
        let ped = self.ped;
        let (pos, visible) = match self.camera {
            Camera::Gameplay => {
                let f = forward(0.0, view.yaw);
                ([view.pos[0] + f[0] * 3.0, view.pos[1] + f[1] * 3.0, view.pos[2] - 0.6], true)
            }
            _ => ([view.pos[0], view.pos[1], view.pos[2] - 1.5], false),
        };
        self.call(id::SET_ENTITY_COORDS_NO_OFFSET, Args::new().entity(ped).vec3(pos).bool(false).bool(false).bool(false).float(-1.0));
        if teleport_only {
            return;
        }
        let heading = view.yaw;
        self.call(id::SET_ENTITY_HEADING, Args::new().entity(ped).float(heading));
        self.call(id::FREEZE_ENTITY_POSITION, Args::new().entity(ped).bool(true));
        self.call(id::SET_ENTITY_VISIBLE, Args::new().entity(ped).bool(visible));
        self.call(id::REQUEST_COLLISION_AT_COORD, Args::new().vec3(pos));
        self.call(id::SET_FOCUS_POS_AND_VEL, Args::new().vec3(view.pos).vec3([0.0; 3]));
    }

    /// The bench camera at `view` (each frame: the gameplay camera is steered a step).
    fn aim(&mut self, view: View) {
        match self.camera {
            Camera::Script(cam) => self.aim_script(cam, view),
            Camera::Gameplay => {
                let rot = self.vec(id::GET_GAMEPLAY_CAM_ROT, Args::new().int(2));
                let (pitch, yaw) = (self.deg(rot[0]), self.deg(rot[2]));
                let sens = crate::mouselook::sensitivity();
                let sens = if sens > 0.0 { sens } else { 0.0015 };
                // Half the error a frame: the look's heading change is -dx * sens, its pitch's -dy * sens.
                let dh = wrap180(view.yaw - yaw).to_radians() * 0.5;
                let dp = (view.pitch - pitch).to_radians() * 0.5;
                let (dx, dy) = ((-dh / sens).round().clamp(-4000.0, 4000.0) as i32, (-dp / sens).round().clamp(-4000.0, 4000.0) as i32);
                if dx != 0 || dy != 0 {
                    crate::mouselook::add_script_counts(dx, dy);
                }
            }
            Camera::None => {}
        }
    }

    fn begin_step(&mut self, index: usize, now: Instant) -> Phase {
        let Some(step) = self.scen.steps.get(index).cloned() else {
            if self.saved_whole {
                tracing::info!("bench: 5 s for the pictures of the flights saved whole to be written");
                return Phase::Draining { since: now };
            }
            return self.finish();
        };
        self.cleared = 0.0;
        let scale = self.scen.time_scale.get(index).copied().unwrap_or(1.0);
        let before = if index == 0 { 1.0 } else { self.scen.time_scale.get(index - 1).copied().unwrap_or(1.0) };
        if scale != before {
            self.call(id::SET_TIME_SCALE, Args::new().float(scale));
            tracing::info!("bench: SET_TIME_SCALE {scale}");
        }
        if let Some(Some(probe)) = self.scen.probes.get(index) {
            larp_gpu::perfprobe::set(probe);
        }
        if let Some(&Some(part)) = self.scen.upscaler_scale.get(index) {
            tracing::info!("bench: the upscaler's render part {part} is asked for");
            larp_gpu::dlss::ask_scale(f64::from(part));
        }
        // (nothing in a run without `LARP_MESHVS=1`)
        if let Some(Some(words)) = self.scen.meshvs.get(index) {
            larp_gpu::meshvs::set(words);
        }
        if let Step::Drive { name, place, cam } = &step {
            if let Some(place) = place {
                self.go_to(place);
            }
            self.seat();
            match crate::settings::vehcam::parse(cam) {
                Ok(command) => crate::settings::vehcam::bench(command),
                Err(e) => tracing::warn!("bench: drive {name}: {e}"),
            }
            tracing::info!("bench: drive {name} settle ({:.1} s): camera command `{cam}`", self.scen.settle);
            return Phase::Step { index, stage: Stage::Settle, since: now };
        }
        let view = match &step {
            Step::Stop { view, .. } => view.at(self.origin),
            Step::Flight { points, .. } => points[0].at(self.origin),
            Step::Drive { .. } => unreachable!(),
        };
        self.place_player(view, false);
        self.aim(view);
        self.set_weather();
        if self.scen.clear > 0.0 {
            let r = self.scen.clear;
            let flags = self.scen.clear_flags.get(index).copied().unwrap_or(0);
            self.call(id::CLEAR_AREA, Args::new().vec3(view.pos).float(r).u64(flags));
            if flags != 0 {
                tracing::info!("bench: CLEAR_AREA radius {r} flags {flags:#x}");
            }
        }
        let (h, m) = (self.int(id::GET_CLOCK_HOURS, Args::new()), self.int(id::GET_CLOCK_MINUTES, Args::new()));
        let (kind, name) = match &step {
            Step::Stop { name, .. } => ("stop", name),
            Step::Flight { name, .. } => ("flight", name),
            Step::Drive { .. } => unreachable!(),
        };
        tracing::info!(
            "bench: {kind} {name} settle ({:.1} s) at {} pitch {:.1} yaw {:.1}; clock {h:02}:{m:02}",
            self.scen.settle,
            show(view.pos),
            view.pitch,
            view.yaw
        );
        Phase::Step { index, stage: Stage::Settle, since: now }
    }

    fn run(&mut self, index: usize, stage: Stage, since: Instant, frame: u64, now: Instant) -> Phase {
        let step = self.scen.steps[index].clone();
        let held = now.duration_since(since).as_secs_f32();
        // A stop's camera is set every frame (the gameplay camera is steered a step each).
        match (&step, &stage) {
            (Step::Stop { view, .. }, _) => {
                let v = view.at(self.origin);
                self.aim(v);
            }
            (Step::Flight { points, .. }, Stage::Settle) => {
                let v = points[0].at(self.origin);
                self.aim(v);
            }
            (Step::Drive { .. }, _) => self.drive_tick(now),
            _ => {}
        }
        self.phase_stage(index, &step, stage, since, frame, now, held)
    }

    #[allow(clippy::too_many_arguments)]
    fn phase_stage(&mut self, index: usize, step: &Step, stage: Stage, since: Instant, frame: u64, now: Instant, held: f32) -> Phase {
        let name = match step {
            Step::Stop { name, .. } | Step::Flight { name, .. } | Step::Drive { name, .. } => name.clone(),
        };
        // The clear repeated (`clear_every`): while settling, and with `clear_hold` through the hold
        // or the flight too; at the step's first view.
        let timed = !matches!(stage, Stage::Settle);
        if self.scen.clear > 0.0 && repeat_due(self.scen.clear_every, self.cleared, held, timed, self.scen.clear_hold) {
            self.cleared = held;
            let view = match step {
                Step::Stop { view, .. } => Some(view.at(self.origin)),
                Step::Flight { points, .. } => Some(points[0].at(self.origin)),
                Step::Drive { .. } => None,
            };
            if let Some(view) = view {
                let flags = self.scen.clear_flags.get(index).copied().unwrap_or(0);
                self.call(id::CLEAR_AREA, Args::new().vec3(view.pos).float(self.scen.clear).u64(flags));
            }
        }
        match stage {
            Stage::Settle => {
                if held < self.scen.settle {
                    return Phase::Step { index, stage: Stage::Settle, since };
                }
                self.cleared = 0.0;
                larp_gpu::bench::begin();
                cpu_begin();
                larp_gpu::pathstamps::begin();
                larp_gpu::perfprobe::census_reset();
                larp_gpu::meshvs::reset();
                let draws = larp_gpu::frame::draws();
                match step {
                    Step::Stop { .. } | Step::Drive { .. } => {
                        if let Some(dir) = std::env::var_os("LARP_BENCH_DIR") {
                            larp_loader::cpuwall_begin(&name, std::path::Path::new(&dir), larp_gpu::bench::since_present_us);
                        }
                        larp_loader::frame_load_window_begin();
                        larp_loader::cpu_sample_window(Some(&name));
                        tracing::info!("bench: stop {name} begin (hold {:.1} s)", self.scen.hold);
                        Phase::Step { index, stage: Stage::Hold { frame, draws }, since: now }
                    }
                    Step::Flight { frames, .. } => {
                        tracing::info!("bench: flight {name} begin ({frames} frames, one step a game frame)");
                        Phase::Step { index, stage: Stage::Fly { k: 0, frame, draws }, since: now }
                    }
                }
            }
            Stage::Hold { frame: f0, draws } => {
                if held < self.scen.hold {
                    return Phase::Step { index, stage: Stage::Hold { frame: f0, draws }, since };
                }
                self.end_window("stop", &name, f0, draws, frame);
                self.jump_time(index, "a stop's pictures");
                match larp_gpu::bench::burst(&name) {
                    Some(first) => {
                        tracing::info!("bench: capture {name} frames {first}..{}", first + larp_gpu::bench::BURST_FRAMES - 1);
                        Phase::Step { index, stage: Stage::Capture { first }, since: now }
                    }
                    None => self.begin_step(index + 1, now),
                }
            }
            Stage::Capture { first } => {
                let done = larp_gpu::bench::presented_frames() >= first + larp_gpu::bench::BURST_FRAMES + 1;
                if done || held > 3.0 {
                    return self.begin_step(index + 1, now);
                }
                Phase::Step { index, stage: Stage::Capture { first }, since }
            }
            Stage::Fly { k, frame: f0, draws } => {
                let Step::Flight { frames, captures, points, all, .. } = step else { unreachable!() };
                let pts: Vec<View> = points.iter().map(|p| p.at(self.origin)).collect();
                if k == 0 {
                    self.jump_time(index, "a flight's first frame");
                }
                // A flight saved whole: one burst from its first frame on, with a few frames of
                // margin either side for the pictures' delay behind the game frame.
                if *all && k == 0 {
                    let len = u64::from(*frames) + WHOLE_MARGIN;
                    if let Some(first) = larp_gpu::bench::burst_of(&name, len) {
                        self.saved_whole = true;
                        tracing::info!("bench: capture {name} frames {first}..{} (the flight saved whole)", first + len - 1);
                    }
                }
                let v = along(&pts, k as f32 / (*frames - 1) as f32);
                if k % 8 == 0 {
                    self.place_player(v, true);
                    self.call(id::SET_FOCUS_POS_AND_VEL, Args::new().vec3(v.pos).vec3([0.0; 3]));
                }
                self.aim(v);
                if !*all
                    && captures.contains(&k)
                    && let Some(first) = larp_gpu::bench::burst(&format!("{name}-{k:04}"))
                {
                    tracing::info!("bench: capture {name}-{k:04} frames {first}..{}", first + larp_gpu::bench::BURST_FRAMES - 1);
                }
                if k + 1 >= *frames {
                    self.end_window("flight", &name, f0, draws, frame);
                    return self.begin_step(index + 1, now);
                }
                Phase::Step { index, stage: Stage::Fly { k: k + 1, frame: f0, draws }, since }
            }
        }
    }

    /// With the steady clock: the game's times forward to step `index`'s base (`steady::jump`).
    fn jump_time(&mut self, index: usize, why: &str) {
        if self.steady {
            // SAFETY: the mapped image the natives were found in; inside the tick.
            unsafe { steady::jump(IMAGE.load(Ordering::Relaxed), steady::base_ms(index), why) };
        }
    }

    fn end_window(&mut self, kind: &str, name: &str, f0: u64, d0: u64, frame: u64) {
        let times = larp_gpu::bench::end();
        larp_gpu::pathstamps::end(name);
        larp_loader::cpuwall_end();
        if let Some(dir) = std::env::var_os("LARP_BENCH_DIR") {
            larp_gpu::perfprobe::census_dump(std::path::Path::new(&dir), name, frame.saturating_sub(f0));
            larp_gpu::meshvs::dump(std::path::Path::new(&dir), name, frame.saturating_sub(f0));
            // (every frame's time, one a line: what a stop's slowest frames have in common)
            let all: String = times.iter().map(|t| format!("{t}\n")).collect();
            let _ = std::fs::write(std::path::Path::new(&dir).join(format!("frames-{name}.txt")), all);
        }
        let draws = (larp_gpu::frame::draws().saturating_sub(d0)) as f64 / frame.saturating_sub(f0).max(1) as f64;
        let cpu = cpu_text(frame.saturating_sub(f0)) + &larp_loader::frame_load_window_end();
        let cpu = END_TEXTS.lock().unwrap_or_else(|e| e.into_inner()).iter().fold(cpu, |t, f| t + &f());
        larp_loader::cpu_sample_window(None);
        let line = match stats(&times) {
            Some(s) => format!(
                "{kind} {name} end: {} frames, median {:.2} ms, avg {:.2}, 95% {:.2}, 99% {:.2}, longest {:.2}; {draws:.0} draws a frame{cpu}",
                s.frames, s.median, s.avg, s.p95, s.p99, s.max
            ),
            None => format!("{kind} {name} end: no frames presented"),
        };
        tracing::info!("bench: {line}");
        self.lines.push(line);
    }

    fn finish(&mut self) -> Phase {
        if self.steady {
            self.steady = false;
            steady::end();
        }
        if let Camera::Script(cam) = self.camera {
            self.call(id::SET_CAM_ACTIVE, Args::new().int(cam).bool(false));
            self.call(id::DESTROY_CAM, Args::new().int(cam).bool(false));
            self.call(id::RENDER_SCRIPT_CAMS, Args::new().bool(false).bool(false).int(0).bool(true).bool(false).int(0));
        }
        self.call(id::CLEAR_FOCUS, Args::new());
        let dir = std::env::var_os("LARP_BENCH_DIR")
            .or_else(|| std::env::var_os("LARP_CAPTURE"))
            .filter(|d| !d.is_empty())
            .map(PathBuf::from);
        if let Some(dir) = dir {
            let _ = std::fs::create_dir_all(&dir);
            let file = dir.join(format!("bench-{}.txt", self.scen.name));
            let mut text = format!(
                "# bench {}: camera {:?}, origin {}, {:.1} s\n",
                self.scen.name,
                self.camera,
                show(self.origin),
                self.started.elapsed().as_secs_f32()
            );
            for l in &self.lines {
                text.push_str(l);
                text.push('\n');
            }
            match std::fs::write(&file, text) {
                Ok(()) => tracing::info!("bench: summary in {}", file.display()),
                Err(e) => tracing::warn!("bench: summary not written to {}: {e}", file.display()),
            }
        }
        tracing::info!("bench: done ({} steps, {:.1} s)", self.scen.steps.len(), self.started.elapsed().as_secs_f32());
        if std::env::var("LARP_BENCH_QUIT").map_or(true, |v| v.trim() != "0") {
            crate::modules::lifecycle::end_title("bench done", Box::new(|| {}));
        }
        Phase::Done
    }
}

/// The process's processor time (user and kernel, 100 ns units) at the
/// window's begin ([`cpu_begin`]), for [`cpu_text`].
static CPU_AT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The process's user and kernel time now (100 ns units), and the clock
/// (100 ns units since an arbitrary start).
fn process_times() -> Option<(u64, u64, u64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the current process's pseudo handle and four FILETIMEs.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    let n = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    // (From 1: 0 at the begin is a window never begun, `cpu_text`.)
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let clock = START.get_or_init(Instant::now).elapsed().as_nanos() as u64 / 100 + 1;
    (ok != 0).then(|| (n(user), n(kernel), clock))
}

/// A window begins: the process's times now.
fn cpu_begin() {
    if let Some((user, kernel, clock)) = process_times() {
        for (slot, v) in CPU_AT.iter().zip([user, kernel, clock]) {
            slot.store(v, Ordering::Relaxed);
        }
    }
    BEHIND_AT.store(larp_gpu::cardmem::behind_ms(), Ordering::Relaxed);
}

/// [`larp_gpu::cardmem::behind_ms`] when the window began ([`cpu_begin`]).
static BEHIND_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The window's processor time a frame, every thread of the process added up
/// (the whole work the PC does for the game), as `; process CPU <ms> a frame
/// (<threads> threads busy), kernel <ms>`; empty without a begin.
fn cpu_text(frames: u64) -> String {
    let (Some((user, kernel, clock)), true) = (process_times(), frames > 0) else {
        return String::new();
    };
    let [u0, k0, c0] = [0, 1, 2].map(|i| CPU_AT[i].load(Ordering::Relaxed));
    if c0 == 0 || clock <= c0 {
        return String::new();
    }
    let behind = larp_gpu::cardmem::behind_ms().saturating_sub(BEHIND_AT.load(Ordering::Relaxed));
    cpu_line(user.saturating_sub(u0), kernel.saturating_sub(k0), clock - c0, frames) + &behind_text(behind, clock - c0)
}

/// `; behind other windows <n>% of the hold` when the game's window spent at
/// least 1% of the window (`wall`, 100 ns units) behind others for `behind_ms`
/// milliseconds; empty otherwise.
fn behind_text(behind_ms: u64, wall: u64) -> String {
    let pct = behind_ms as f64 * 1e4 / wall.max(1) as f64 * 100.0;
    if pct < 1.0 {
        return String::new();
    }
    format!("; behind other windows {:.0}% of the hold (Windows runs it slower: not a player's timing)", pct.min(100.0))
}

/// [`cpu_text`]'s words from the window's user and kernel time, its length
/// (all three in 100 ns units) and its frames.
fn cpu_line(user: u64, kernel: u64, wall: u64, frames: u64) -> String {
    let ms = |t: u64| t as f64 / 1e4 / frames as f64;
    format!(
        "; process CPU {:.2} ms a frame ({:.2} threads busy), kernel {:.2}",
        ms(user + kernel),
        (user + kernel) as f64 / wall as f64,
        ms(kernel)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_process_cpu_words() {
        // 2 s of user and 0.5 s of kernel time over 1 s and 100 frames.
        assert_eq!(cpu_line(20_000_000, 5_000_000, 10_000_000, 100), "; process CPU 25.00 ms a frame (2.50 threads busy), kernel 5.00");
        assert_eq!(behind_text(0, 100_000_000), "");
        assert_eq!(behind_text(50, 100_000_000), "");
        assert_eq!(behind_text(5_000, 100_000_000), "; behind other windows 50% of the hold (Windows runs it slower: not a player's timing)");
        // The first window's begin is a begin (its clock is not 0).
        assert!(process_times().is_some_and(|(_, _, clock)| clock > 0));
    }

    #[test]
    fn stats_of_a_window() {
        let s = stats(&[20_000, 10_000, 30_000, 40_000]).unwrap();
        assert_eq!(s.frames, 4);
        assert_eq!(s.max, 40.0);
        assert_eq!(s.avg, 25.0);
        assert!(stats(&[]).is_none());
    }

    #[test]
    fn the_clear_repeats_only_where_asked() {
        assert!(!repeat_due(0.0, 0.0, 5.0, false, true));
        assert!(repeat_due(1.0, 0.0, 1.0, false, false));
        assert!(!repeat_due(1.0, 1.0, 1.5, false, false));
        assert!(!repeat_due(1.0, 0.0, 2.0, true, false));
        assert!(repeat_due(1.0, 0.0, 2.0, true, true));
    }

    #[test]
    fn forward_follows_gta_axes() {
        let f = forward(0.0, 0.0);
        assert!(f[1] > 0.99);
        let f = forward(0.0, 90.0);
        assert!(f[0] < -0.99);
        assert!(forward(90.0, 0.0)[2] > 0.99);
        assert_eq!(wrap180(350.0), -10.0);
    }
}
