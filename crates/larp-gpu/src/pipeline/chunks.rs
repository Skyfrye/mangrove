// SPDX-License-Identifier: GPL-3.0-or-later
//! Ported from DropItLikeItsHot `crates/larp-gpu/src/pipeline/chunks.rs` (1.4.2), by
//! meaning, its core only. The player's globals are those of its
//! `crates/larp-game/src/hooks.rs` (`PlayerPosition`), which credits Menyoo DX12's
//! `rvas.json` for this exe.
//!
//! `LARP_CHUNKS=1` (off by default): pipelines made ahead of their first draw by where
//! the player stands, as a block game loads the chunks around its player.
//!
//! The drawn list (`super::drawn`) keeps the most drawn pipelines of earlier runs from
//! the menu on, up to its caps and while the PC has memory to spare. Every other one is
//! made at its first draw, from its blob, by a worker: its draws are skipped until
//! then, and a depth-only draw holds the frame for it (`make::ready`). A player past the
//! caps (a long save, a PC whose keeping stopped at its memory floor) meets those at
//! every new street. So each first ask in the world for a pipeline that was not made is
//! written down with the cell the player stood in (25 m x 25 m, 8 m high: rooms above
//! and below are cells of their own), in `chunk-pipelines.txt` beside the pipeline
//! blobs, a list that grows with play. While the player moves, the pipelines of the
//! cells around are made by two threads before a draw asks, and kept
//! (`make::chunked`):
//!
//! - near ring (made at once): 50 m on foot, 100 m in a vehicle;
//! - far ring (one thread, only while nothing the title needs is queued): to 100 m on
//!   foot, 150 m in a vehicle.
//!
//! The player's position is read from the title's globals on a thread of this module,
//! every read through `ReadProcessMemory`, so a stale pointer reads as nothing. The ped
//! keeps it packed: x and y within a 32 m sector, then the sector's x and y as two
//! signed 16-bit numbers.
//!
//! Every place a pipeline of the list is used is learned, not only its first: one used
//! again after 300 idle frames is written down in the cell the player stands in then
//! (`make::chunked::used` -> [`note_again`]).
//!
//! Not ported (see `make::chunked` for why the release cannot be): the general set and
//! the making at the menu, the release out of range and under memory pressure, the
//! Atlas, the camera's places in cinematics, the research lists.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::make::chunked;

/// A cell of the world: x, y (25 m), z (8 m).
type Cell = (i32, i32, i32);

const CELL_XY: f32 = 25.0;
const CELL_Z: f32 = 8.0;
const FILE: &str = "chunk-pipelines.txt";

/// The exe the globals below are of (its BLAKE3), the one build this layer runs.
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// The global holding a pointer to the local player's ped.
const PED: usize = 0xAB5_6E38;
/// In the ped: its position, packed ([`unpack`]).
const POSITION_AT: usize = 0x70;
/// The global holding the player's current vehicle, 0 on foot.
const VEHICLE: usize = 0xAB7_60C8;

/// Whether the chunks are on: `LARP_CHUNKS=1`, and started for the exe whose player
/// position is known ([`install`]).
pub(crate) fn on() -> bool {
    wanted() && INSTALLED.load(Relaxed)
}

fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| wanted_from(std::env::var("LARP_CHUNKS").ok().as_deref()))
}

/// `LARP_CHUNKS`: on only when set to `1`.
fn wanted_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

static INSTALLED: AtomicBool = AtomicBool::new(false);
/// The player's position was read once: asks are counted and written down from then.
static STARTED: AtomicBool = AtomicBool::new(false);
/// The player's position now and whether in a vehicle.
static POS: Mutex<Option<([f32; 3], bool)>> = Mutex::new(None);
/// Keys used again after being idle, for [`learn_again`].
static AGAIN: Mutex<Vec<String>> = Mutex::new(Vec::new());

static NOTED: AtomicU64 = AtomicU64::new(0);
static NOTED_AGAIN: AtomicU64 = AtomicU64::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
/// First asks made before they were asked for, not by the chunks (the drawn list's
/// keeping, the workers): not written down, nothing to make ahead.
static MADE_OTHERWISE: AtomicU64 = AtomicU64::new(0);
static NO_POSITION: AtomicU64 = AtomicU64::new(0);
static QUEUED_AHEAD: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Library {
    cells: HashMap<Cell, HashSet<String>>,
    /// The cells each key is in.
    key_cells: HashMap<String, Vec<Cell>>,
    /// Pairs not on disk yet.
    fresh: Vec<(Cell, String)>,
    keys: usize,
}

impl Library {
    /// Adds the pair; whether it is new.
    fn add(&mut self, cell: Cell, key: &str) -> bool {
        if !self.cells.entry(cell).or_default().insert(key.to_owned()) {
            return false;
        }
        self.keys += 1;
        self.key_cells.entry(key.to_owned()).or_default().push(cell);
        true
    }

    /// The library file's pairs (`cx cy cz key` a line; others passed over).
    fn parse(text: &str) -> Library {
        let mut lib = Library::default();
        for line in text.lines() {
            let mut it = line.split_ascii_whitespace();
            let (Some(x), Some(y), Some(z), Some(key)) = (it.next(), it.next(), it.next(), it.next()) else {
                continue;
            };
            let (Ok(x), Ok(y), Ok(z)) = (x.parse(), y.parse(), z.parse()) else {
                continue;
            };
            lib.add((x, y, z), key);
        }
        lib
    }
}

/// The lines appended to the library file for `pairs`.
fn library_lines(pairs: &[(Cell, String)]) -> String {
    pairs.iter().map(|((x, y, z), key)| format!("{x} {y} {z} {key}\n")).collect()
}

static LIBRARY: Mutex<Option<Library>> = Mutex::new(None);

fn with_library<R>(f: impl FnOnce(&mut Library) -> R) -> Option<R> {
    let mut lib = LIBRARY.lock().unwrap_or_else(|e| e.into_inner());
    if lib.is_none() {
        let dir = super::blobs::dir()?;
        let read = std::fs::read_to_string(dir.join(FILE)).map_or_else(|_| Library::default(), |t| Library::parse(&t));
        tracing::info!(cells = read.cells.len(), pairs = read.keys, "pipeline chunks: library read");
        *lib = Some(read);
    }
    lib.as_mut().map(f)
}

/// What a first ask was: `ahead` whether the chunks had it made ahead (or were at it),
/// `made` whether it was made by then.
fn kind_of(ahead: bool, made: bool) -> &'static str {
    match (ahead, made) {
        (true, true) => "ready",
        (true, false) => "late",
        (false, true) => "made_otherwise",
        (false, false) => "not_ahead",
    }
}

/// Whether a first ask of `kind` ([`kind_of`]) is written down with its place: all but
/// those made already by other means, which need no making ahead.
fn written_down(kind: &str) -> bool {
    kind != "made_otherwise"
}

/// A draw asked for the graphics pipeline with `key` for the first time in this run
/// (`make::chunked::first_ask`); `made` whether it was made already, `ahead` whether by
/// the chunks.
pub(crate) fn note(key: &str, made: bool, ahead: bool) {
    if !STARTED.load(Relaxed) {
        return;
    }
    let kind = kind_of(ahead, made);
    let counter = match kind {
        "ready" => &HITS,
        "late" => &LATE,
        "made_otherwise" => &MADE_OTHERWISE,
        _ => &MISSES,
    };
    counter.fetch_add(1, Relaxed);
    if !written_down(kind) {
        return;
    }
    let Some((p, _)) = *POS.lock().unwrap_or_else(|e| e.into_inner()) else {
        NO_POSITION.fetch_add(1, Relaxed);
        return;
    };
    let cell = cell_of(p);
    with_library(|lib| {
        if lib.add(cell, key) {
            lib.fresh.push((cell, key.to_owned()));
            NOTED.fetch_add(1, Relaxed);
        }
    });
}

/// A pipeline was used again after a while idle (`make::chunked::used`).
pub(crate) fn note_again(key: &str) {
    if !STARTED.load(Relaxed) {
        return;
    }
    let mut again = AGAIN.lock().unwrap_or_else(|e| e.into_inner());
    // (The thread takes them four times a second; a stuck thread must not let this grow.)
    if again.len() < 65_536 {
        again.push(key.to_owned());
    }
}

/// Writes down the place of the pipelines used again (on the chunks' thread): only
/// those the library has already, the ones a first ask once found not made.
fn learn_again(p: [f32; 3]) {
    let keys = std::mem::take(&mut *AGAIN.lock().unwrap_or_else(|e| e.into_inner()));
    if keys.is_empty() {
        return;
    }
    let cell = cell_of(p);
    with_library(|lib| learn_again_in(lib, cell, keys));
}

fn learn_again_in(lib: &mut Library, cell: Cell, keys: Vec<String>) {
    for key in keys {
        if lib.key_cells.contains_key(&key) && lib.add(cell, &key) {
            lib.fresh.push((cell, key));
            NOTED_AGAIN.fetch_add(1, Relaxed);
        }
    }
}

/// First asks and uses again written down in this run (tests).
#[cfg(test)]
pub(crate) fn told() -> (u64, u64) {
    (
        HITS.load(Relaxed) + LATE.load(Relaxed) + MISSES.load(Relaxed) + MADE_OTHERWISE.load(Relaxed),
        AGAIN.lock().unwrap_or_else(|e| e.into_inner()).len() as u64,
    )
}

fn horizontal(c: Cell, p: [f32; 3]) -> f32 {
    let mx = c.0 as f32 * CELL_XY + CELL_XY / 2.0;
    let my = c.1 as f32 * CELL_XY + CELL_XY / 2.0;
    ((mx - p[0]).powi(2) + (my - p[1]).powi(2)).sqrt()
}

/// Appends the pairs not on disk yet (every 30 s, and at the run's end).
pub(crate) fn save() {
    if !on() {
        return;
    }
    let Some(dir) = super::blobs::dir() else {
        return;
    };
    let fresh = with_library(|lib| std::mem::take(&mut lib.fresh)).unwrap_or_default();
    if fresh.is_empty() {
        return;
    }
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(FILE))
        .and_then(|mut f| f.write_all(library_lines(&fresh).as_bytes()));
    if let Err(e) = written {
        tracing::warn!(error = %e, "pipeline chunks: library not saved");
        with_library(|lib| lib.fresh.extend(fresh));
    }
}

/// Reads `T` at `at` in this process, or nothing where it is not readable.
fn read<T: Copy + Default>(at: usize) -> Option<T> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if at < 0x10000 {
        return None;
    }
    let mut out = T::default();
    let mut n = 0usize;
    // SAFETY: the copy goes into `out`, of `size_of::<T>()` bytes; the source is checked
    // by the call, which fails on an unreadable page.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), at as *const _, (&mut out as *mut T).cast(), std::mem::size_of::<T>(), &mut n)
    };
    (ok != 0 && n == std::mem::size_of::<T>()).then_some(out)
}

struct Addresses {
    ped: usize,
    position_at: usize,
    vehicle: usize,
}

/// The world position in the ped's packed words: x and y within a 32 m sector
/// ([-32, 0]), z as it is, then the sector's x and y as two signed 16-bit numbers (low
/// half x); world = sector * 32 + local. `None` while the world loads (the sector word
/// 0) or for values no place has.
fn unpack(packed: [u32; 4]) -> Option<[f32; 3]> {
    if packed[3] == 0 {
        return None;
    }
    let local = f32::from_bits;
    let sector_x = f32::from(packed[3] as u16 as i16);
    let sector_y = f32::from((packed[3] >> 16) as u16 as i16);
    let p = [sector_x * 32.0 + local(packed[0]), sector_y * 32.0 + local(packed[1]), local(packed[2])];
    let sane = p.iter().all(|v| v.is_finite() && v.abs() < 50_000.0) && p.iter().any(|v| *v != 0.0);
    sane.then_some(p)
}

/// The player's position and whether they are in a vehicle.
fn position(a: &Addresses) -> Option<([f32; 3], bool)> {
    let ped: usize = read(a.ped)?;
    let p = unpack(read(ped.checked_add(a.position_at)?)?)?;
    let vehicle: usize = read(a.vehicle).unwrap_or(0);
    Some((p, vehicle != 0))
}

fn cell_of(p: [f32; 3]) -> Cell {
    ((p[0] / CELL_XY).floor() as i32, (p[1] / CELL_XY).floor() as i32, (p[2] / CELL_Z).floor() as i32)
}

/// Starts the chunks for the title mapped at `base` (`LARP_CHUNKS=1`): `title` the
/// BLAKE3 of its exe (hex). One line says whether they are on.
pub(crate) fn install(base: usize, title: &str) {
    if !wanted() {
        tracing::info!("pipeline chunks: off (LARP_CHUNKS=1: pipelines made ahead by where the player stands)");
        return;
    }
    if !title.eq_ignore_ascii_case(BUILD) {
        tracing::warn!("pipeline chunks: no player position known for this exe, they stay off");
        return;
    }
    let a = Addresses { ped: base + PED, position_at: POSITION_AT, vehicle: base + VEHICLE };
    if !chunked::start() {
        return;
    }
    INSTALLED.store(true, Relaxed);
    match std::thread::Builder::new().name("larp-chunks".into()).spawn(move || run(a)) {
        Ok(_) => tracing::info!(
            "pipeline chunks: on (LARP_CHUNKS=1); near ring 50 m on foot / 100 m in a vehicle, far ring 100 m / 150 m"
        ),
        Err(e) => {
            INSTALLED.store(false, Relaxed);
            tracing::warn!(error = %e, "pipeline chunks: no thread");
        }
    }
}

/// Whether the rings are scanned again: a new cell (or on foot / in a vehicle changed),
/// or [`RESCAN`] in the same one.
fn rescan_due(last: Option<(Cell, bool)>, now: (Cell, bool), since_last: Duration) -> bool {
    last != Some(now) || since_last >= RESCAN
}
const RESCAN: Duration = Duration::from_secs(5);

fn run(a: Addresses) {
    use windows_sys::Win32::System::Threading::*;
    // SAFETY: a plain call on our own thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    let mut last_cell: Option<(Cell, bool)> = None;
    let mut last_report = Instant::now();
    let mut last_rescan = Instant::now();
    let mut last_saved = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(250));
        if !chunked::in_world() {
            continue;
        }
        let now = Instant::now();
        let got = position(&a);
        if !STARTED.load(Relaxed)
            && let Some((p, car)) = got
        {
            // (Read before asks are counted: a draw's first ask does not read the file.)
            with_library(|_| ());
            STARTED.store(true, Relaxed);
            tracing::info!(
                x = format_args!("{:.1}", p[0]),
                y = format_args!("{:.1}", p[1]),
                z = format_args!("{:.1}", p[2]),
                in_vehicle = car,
                "pipeline chunks: the player's position is read"
            );
        }
        *POS.lock().unwrap_or_else(|e| e.into_inner()) = got;
        if now - last_report >= Duration::from_secs(30) {
            last_report = now;
            report(got);
        }
        let Some((p, car)) = got else { continue };
        learn_again(p);
        // The title is often ended by force: keep what was learned on disk.
        if now - last_saved >= Duration::from_secs(30) {
            last_saved = now;
            save();
        }
        let c = (cell_of(p), car);
        // A new cell, or a while in one (pipelines noted since, by this run).
        if !rescan_due(last_cell, c, now - last_rescan) {
            continue;
        }
        last_cell = Some(c);
        last_rescan = now;
        ahead(p, car);
    }
}

/// The cells of the rings around `p`, by distance from the player to the cell's middle
/// (and 8 m a floor), with whether each is in the near ring: on foot 50 m near (floors
/// two up and down) and 100 m far (one), in a vehicle 100 m and 150 m.
fn ring_cells(p: [f32; 3], car: bool) -> Vec<(f32, bool, Cell)> {
    let (near, far) = if car { (100.0f32, 150.0f32) } else { (50.0, 100.0) };
    let c = cell_of(p);
    let reach = (far / CELL_XY).ceil() as i32 + 1;
    let mut out = Vec::new();
    for dx in -reach..=reach {
        for dy in -reach..=reach {
            let d = horizontal((c.0 + dx, c.1 + dy, 0), p);
            if d > far + CELL_XY * 0.71 {
                continue;
            }
            let is_near = d <= near + CELL_XY * 0.71;
            let dz: i32 = if is_near { 2 } else { 1 };
            for z in -dz..=dz {
                out.push((d + z.unsigned_abs() as f32 * CELL_Z, is_near, (c.0 + dx, c.1 + dy, c.2 + z)));
            }
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// Most keys a pass plans.
const PLAN_MAX: usize = 4000;
/// Most keys a pass hands to the threads: two of them load some 200-400 blobs a second,
/// and a pass comes every cell (about a second in a vehicle).
const PASS_MAX: usize = 1000;

/// The library's keys to make ahead around `p`, each once, in the order they are
/// wanted, [`PLAN_MAX`] at most: the near ring's (`true`), then the far ring's, the
/// nearest cell first.
fn plan(lib: &Library, p: [f32; 3], car: bool) -> Vec<(bool, String)> {
    let mut seen = HashSet::new();
    let mut rings: [Vec<String>; 2] = Default::default();
    for (_, near, cell) in ring_cells(p, car) {
        for key in lib.cells.get(&cell).into_iter().flatten() {
            if seen.insert(key) {
                rings[usize::from(!near)].push(key.clone());
            }
        }
    }
    let [near, far] = rings;
    let mut out: Vec<(bool, String)> = near.into_iter().map(|k| (true, k)).chain(far.into_iter().map(|k| (false, k))).collect();
    out.truncate(PLAN_MAX);
    out
}

/// Hands the pipelines of the cells around `p` to the threads ([`plan`]), [`PASS_MAX`]
/// at most.
fn ahead(p: [f32; 3], car: bool) {
    let plan = with_library(|lib| plan(lib, p, car)).unwrap_or_default();
    let planned = plan.len();
    let got = chunked::set_plan(&plan, PASS_MAX);
    QUEUED_AHEAD.fetch_add(u64::from(got.near + got.far), Relaxed);
    if got.near + got.far > 0 {
        tracing::info!(
            x = format_args!("{:.0}", p[0]),
            y = format_args!("{:.0}", p[1]),
            z = format_args!("{:.0}", p[2]),
            in_vehicle = car,
            planned,
            queued_near = got.near,
            queued_far = got.far,
            made_already = got.made,
            not_the_titles = got.unknown,
            no_blob = got.no_blob,
            no_more_made = got.full,
            "pipeline chunks: ahead"
        );
    }
}

fn report(got: Option<([f32; 3], bool)>) {
    let (cells, pairs) = with_library(|lib| (lib.cells.len(), lib.keys)).unwrap_or((0, 0));
    let [taken, made, kept, kept_mb, refused, held, full, planned] = chunked::counts();
    let (p, car) = got.unwrap_or(([0.0; 3], false));
    tracing::info!(
        position_read = got.is_some(),
        x = format_args!("{:.1}", p[0]),
        y = format_args!("{:.1}", p[1]),
        z = format_args!("{:.1}", p[2]),
        in_vehicle = car,
        library_cells = cells,
        library_pairs = pairs,
        noted_this_run = NOTED.load(Relaxed),
        noted_again = NOTED_AGAIN.load(Relaxed),
        handed_over_in_passes = QUEUED_AHEAD.load(Relaxed),
        still_planned = planned,
        taken_to_make = taken,
        made_ahead = made,
        kept_ahead = kept,
        kept_ahead_blob_mb = kept_mb,
        refused_by_the_host = refused,
        held_for_memory = held,
        no_more_made = full != 0,
        first_asks_ready = HITS.load(Relaxed),
        first_asks_ahead_not_ready = LATE.load(Relaxed),
        first_asks_not_ahead = MISSES.load(Relaxed),
        first_asks_made_otherwise = MADE_OTHERWISE.load(Relaxed),
        first_asks_without_position = NO_POSITION.load(Relaxed),
        "pipeline chunks: since the start"
    );
}

#[cfg(test)]
mod tests;
