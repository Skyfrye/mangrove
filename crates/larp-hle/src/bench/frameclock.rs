//! The frame clock (`LARP_BENCH_FRAME_CLOCK=<ms>`, off by default): VIrage runs that repeat frame for
//! frame, for full-reference picture comparisons (CGVQM) between starts and modes.
//!
//! VIrage (`virage.dll`, injected by its runner) places its camera by wall time: each tick it reads
//! `QueryPerformanceCounter` and puts the camera where the track's path is that many seconds after the
//! flight began. So frame N of a flight shows a different camera in every start, and more so between
//! modes of different frame rates. With this switch:
//!
//! - `virage.dll`'s imports of `QueryPerformanceCounter` are pointed at [`frame_qpc`]: its time is the
//!   count of title frames (the steady patch's stub counts its calls, one per `timer_update`,
//!   `super::steady`) times the step, from the real count at the moment of the patch on. Every reading
//!   is strictly after the one before (one tick on, inside a frame), as VIrage's runner refuses two
//!   events with the same time. The k-th frame of a flight places the camera at k steps in every start.
//! - its import of `CreateFileW` is watched: the flight's camera log (`p<pass>-flight-camera.csv`) is
//!   made on the script thread in the flight's first tick, just before the flight's first camera place.
//!   There the game's times are jumped forward to a base the same in every start (`steady::jump`), the
//!   game's step becomes the fixed step (`steady::fix_step`), and the presented frames from then on are
//!   saved (`larp_gpu::capture::flight_start`, with `LARP_CAPTURE` and `LARP_CAPTURE_FLIGHT=<frames>`).
//!   So the world (sway, water, flicker, clouds) is a function of the flight's frame too.
//!   The base is `LARP_BENCH_FRAME_CLOCK_BASE_MS` (default 90 s; pass n's is 60 s later than pass
//!   n-1's): the time of day follows a jump of the game's time (the clock catches up over the next
//!   seconds, about a clock minute per 2.3 s jumped), so a small jump keeps VIrage's hour. Runs
//!   jh-*-1218 jumped to 1,800,000 ms: their first half swept from VIrage's 12:00 to about 16:00 at
//!   the quarter and sunset by the half.
//!
//! The patch of the timer is the steady bench's (`LARP_BENCH_STEADY`); this switch puts it in by
//! itself. Without the patch (another build of the title) nothing is changed: a frame clock that
//! never moves would hold VIrage still.
//!
//! VIrage's script gate (its `script.rs`, 0.7.2) runs its fiber only for calls from the one thread it
//! pinned, 15 ms apart, and lets another thread take over only 250 ms after its last run, both by
//! `Instant`, which reads the clock here: 15.6 frames. Seen (jh-rrq, 12-18): under DLSS Ray
//! Reconstruction with Reflex on and pacing at the tick, the camera held for 2-13 frames on 61 % of
//! the flight's frames, then jumped; with `LARP_REFLEX=off LARP_PACE_AT_TICK=0` 5 %, as the other
//! modes. Picture runs on this clock want those two off (they change no frame's picture).

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::steady;

/// `LARP_BENCH_FRAME_CLOCK=<ms>`: the step of a title frame in milliseconds (1 to 100), if set.
pub fn step_ms() -> Option<f32> {
    std::env::var("LARP_BENCH_FRAME_CLOCK").ok().and_then(|v| parse_step(&v))
}

/// `LARP_BENCH_FRAME_CLOCK_BASE_MS=<ms>`: the game's times at the first flight's start (default
/// 90,000; a set already past it is left, and said so).
pub fn base_ms() -> u32 {
    parse_base(&std::env::var("LARP_BENCH_FRAME_CLOCK_BASE_MS").unwrap_or_default())
}

/// The base `LARP_BENCH_FRAME_CLOCK_BASE_MS` gives: milliseconds from 1,000 to 3,600,000, else 90,000.
pub fn parse_base(v: &str) -> u32 {
    v.trim().parse::<u32>().ok().filter(|ms| (1_000..=3_600_000).contains(ms)).unwrap_or(90_000)
}

/// The base of the n-th flight (from 0): 60 s after the one before, so a later pass still moves on.
pub fn flight_base(base: u32, n: u32) -> u32 {
    base.saturating_add(60_000u32.saturating_mul(n))
}

/// The step `LARP_BENCH_FRAME_CLOCK` gives: milliseconds from 1 to 100 (`0`, `off` or anything else:
/// none).
pub fn parse_step(v: &str) -> Option<f32> {
    v.trim().parse::<f32>().ok().filter(|ms| (1.0..=100.0).contains(ms))
}

/// The counter value at `frames` title frames: `base_qpc` at `base_frames`, one step's ticks a frame
/// after it (frames before the base count as the base).
pub fn virtual_ticks(base_qpc: i64, base_frames: u64, frames: u64, step_ticks: i64) -> i64 {
    base_qpc.saturating_add((frames.saturating_sub(base_frames) as i64).saturating_mul(step_ticks))
}

/// What a reading returns after `last` was returned: `value`, or one tick after `last` if `value` is
/// not later (readings inside one frame, or from another thread).
pub fn after(last: i64, value: i64) -> i64 {
    if value > last { value } else { last.saturating_add(1) }
}

/// The ticks of one step of `ms` milliseconds at `frequency` ticks a second (at least 1).
pub fn step_ticks(ms: f32, frequency: i64) -> i64 {
    ((f64::from(ms) / 1000.0 * frequency as f64).round() as i64).max(1)
}

/// The pass of a VIrage flight camera log's path (`...\p<pass>-flight-camera.csv`), if it is one.
pub fn flight_log_pass(path: &str) -> Option<u32> {
    let name = path.rsplit(['\\', '/']).next()?.to_ascii_lowercase();
    let pass = name.strip_prefix('p')?.strip_suffix("-flight-camera.csv")?;
    if pass.is_empty() || !pass.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pass.parse().ok()
}

static BASE_QPC: AtomicI64 = AtomicI64::new(0);
static BASE_FRAMES: AtomicU64 = AtomicU64::new(0);
static STEP_TICKS: AtomicI64 = AtomicI64::new(1);
static LAST: AtomicI64 = AtomicI64::new(i64::MIN);
/// `virage.dll`'s own `CreateFileW` (what its import pointed at).
static REAL_CREATE: AtomicUsize = AtomicUsize::new(0);
/// The mapped title image.
static IMAGE: AtomicUsize = AtomicUsize::new(0);
/// Flights begun so far.
static FLIGHTS: AtomicU32 = AtomicU32::new(0);
static ON: AtomicBool = AtomicBool::new(false);

/// `QueryPerformanceCounter` as `virage.dll` sees it with the frame clock.
unsafe extern "system" fn frame_qpc(out: *mut i64) -> i32 {
    if out.is_null() {
        return 0;
    }
    let value =
        virtual_ticks(BASE_QPC.load(Ordering::Acquire), BASE_FRAMES.load(Ordering::Acquire), steady::frames(), STEP_TICKS.load(Ordering::Relaxed));
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = after(last, value);
        match LAST.compare_exchange_weak(last, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => {
                // SAFETY: the caller's out pointer, checked not null.
                unsafe { out.write(next) };
                return 1;
            }
            Err(seen) => last = seen,
        }
    }
}

type CreateFileW = unsafe extern "system" fn(*const u16, u32, u32, *const core::ffi::c_void, u32, u32, isize) -> isize;

/// `CreateFileW` as `virage.dll` sees it with the frame clock: its own, after a look at the name.
unsafe extern "system" fn create_file(
    name: *const u16,
    access: u32,
    share: u32,
    security: *const core::ffi::c_void,
    disposition: u32,
    flags: u32,
    template: isize,
) -> isize {
    if !name.is_null() {
        // SAFETY: a NUL-terminated wide string, the caller's promise to CreateFileW.
        let path = unsafe {
            let mut n = 0;
            while *name.add(n) != 0 && n < 32768 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(name, n))
        };
        if let Some(pass) = flight_log_pass(&path) {
            flight_begins(pass);
        }
    }
    // SAFETY: what the import pointed at before the patch, with the caller's arguments.
    unsafe {
        let real: CreateFileW = std::mem::transmute(REAL_CREATE.load(Ordering::Acquire));
        real(name, access, share, security, disposition, flags, template)
    }
}

/// A VIrage flight's first tick (on the script thread, inside the tick): the game's times to the
/// pass's base, the fixed step, the frames saved from here.
fn flight_begins(pass: u32) {
    let n = FLIGHTS.fetch_add(1, Ordering::AcqRel);
    let ms = step_ms().unwrap_or(16.0);
    let to = flight_base(base_ms(), n);
    // SAFETY: the mapped image; called on the script thread inside the tick (the flight's code).
    unsafe { steady::jump(IMAGE.load(Ordering::Acquire), to, &format!("VIrage flight, pass {pass}")) };
    steady::fix_step(ms);
    let frames = steady::frames();
    larp_gpu::capture::flight_start(pass);
    tracing::info!(
        "bench frame clock: VIrage flight of pass {pass} begins at title frame {frames} (presented {}); game times at {to} ms, fixed step {ms} ms from here (LARP_BENCH_FRAME_CLOCK)",
        larp_gpu::frame::current()
    );
}

/// The import slots (offsets from the image base) of `image` that import `name` by name, from any
/// module. `image` is a PE32+ image as mapped (offsets are RVAs).
pub fn import_slots(image: &[u8], name: &str) -> Vec<usize> {
    let u16_at = |at: usize| image.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |at: usize| image.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    let u64_at = |at: usize| image.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let mut out = Vec::new();
    if u16_at(0) != Some(0x5A4D) {
        return out;
    }
    let Some(nt) = u32_at(0x3C) else { return out };
    if u32_at(nt) != Some(0x4550) || u16_at(nt + 24) != Some(0x20B) {
        return out;
    }
    let Some(dir) = u32_at(nt + 24 + 112 + 8) else { return out };
    if dir == 0 {
        return out;
    }
    for d in 0..4096 {
        let at = dir + d * 20;
        let (Some(oft), Some(module), Some(ft)) = (u32_at(at), u32_at(at + 12), u32_at(at + 16)) else { break };
        if module == 0 && ft == 0 {
            break;
        }
        let names = if oft != 0 { oft } else { ft };
        for i in 0..65536 {
            let Some(thunk) = u64_at(names + i * 8) else { break };
            if thunk == 0 {
                break;
            }
            if thunk & (1 << 63) != 0 {
                continue;
            }
            let by_name = thunk as usize + 2;
            let matches = image.get(by_name..by_name + name.len() + 1).is_some_and(|b| &b[..name.len()] == name.as_bytes() && b[name.len()] == 0);
            if matches {
                out.push(ft + i * 8);
            }
        }
    }
    out
}

/// Points every import of `name` in the module at `base` to `to`; returns what the first pointed
/// at before (0: no such import).
///
/// # Safety
/// `base` is a mapped PE32+ module that stays loaded.
unsafe fn patch_imports(base: usize, name: &str, to: usize) -> usize {
    use windows_sys::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
    // SAFETY: a mapped module: its headers hold its size; every page of the image is mapped.
    let image = unsafe {
        let nt = (base + 0x3C) as *const u32;
        let size = ((base + nt.read_unaligned() as usize + 24 + 56) as *const u32).read_unaligned() as usize;
        std::slice::from_raw_parts(base as *const u8, size)
    };
    let mut first = 0;
    for slot in import_slots(image, name) {
        let at = (base + slot) as *mut usize;
        let mut old: PAGE_PROTECTION_FLAGS = 0;
        // SAFETY: an import slot of the module (8 aligned bytes); made writable for the store.
        unsafe {
            if VirtualProtect(at.cast(), 8, PAGE_READWRITE, &mut old) == 0 {
                continue;
            }
            if first == 0 {
                first = at.read_volatile();
            }
            at.write_volatile(to);
            VirtualProtect(at.cast(), 8, old, &mut old);
        }
    }
    first
}

/// With `LARP_BENCH_FRAME_CLOCK` and the steady patch in: a thread that waits for `virage.dll` and
/// patches its clock and file imports.
pub fn install(base: usize) {
    let Some(ms) = step_ms() else { return };
    if !steady::patched() {
        tracing::warn!("bench frame clock: the steady patch is not in (another title build?); VIrage keeps the wall clock");
        return;
    }
    IMAGE.store(base, Ordering::Release);
    let _ = std::thread::Builder::new().name("bench-frame-clock".into()).spawn(move || {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
        let name: Vec<u16> = "virage.dll".encode_utf16().chain([0]).collect();
        let module = loop {
            // SAFETY: a NUL-terminated name.
            let m = unsafe { GetModuleHandleW(name.as_ptr()) };
            if !m.is_null() {
                break m as usize;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let (mut now, mut frequency) = (0i64, 0i64);
        // SAFETY: plain out pointers.
        unsafe {
            QueryPerformanceFrequency(&mut frequency);
            QueryPerformanceCounter(&mut now);
        }
        BASE_QPC.store(now, Ordering::Release);
        BASE_FRAMES.store(steady::frames(), Ordering::Release);
        STEP_TICKS.store(step_ticks(ms, frequency), Ordering::Release);
        LAST.store(now - 1, Ordering::Release);
        // SAFETY: the module just found, which VIrage keeps loaded for the run.
        let create = unsafe { patch_imports(module, "CreateFileW", create_file as *const () as usize) };
        if create != 0 {
            REAL_CREATE.store(create, Ordering::Release);
        } else {
            // Not patched: nothing to put back (REAL_CREATE is only read through the patch).
            tracing::warn!("bench frame clock: virage.dll imports no CreateFileW; no flight start is seen (no time jump, no capture)");
        }
        // SAFETY: as above.
        let qpc = unsafe { patch_imports(module, "QueryPerformanceCounter", frame_qpc as *const () as usize) };
        ON.store(qpc != 0, Ordering::Release);
        if qpc == 0 {
            tracing::warn!("bench frame clock: virage.dll imports no QueryPerformanceCounter; its clock stays the wall clock");
        } else {
            tracing::info!(
                "bench frame clock: virage.dll's clock is the title's frames times {ms} ms from title frame {} on ({} ticks a frame at {frequency} Hz; LARP_BENCH_FRAME_CLOCK)",
                steady::frames(),
                step_ticks(ms, frequency)
            );
        }
    });
}

/// Whether VIrage's clock is the frame clock.
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_step_is_milliseconds_from_1_to_100() {
        assert_eq!(parse_step("16"), Some(16.0));
        assert_eq!(parse_step(" 16.667 "), Some(16.667));
        assert_eq!(parse_step("0"), None);
        assert_eq!(parse_step("off"), None);
        assert_eq!(parse_step("250"), None);
    }

    #[test]
    fn the_base_is_milliseconds_with_90_s_by_default_and_each_pass_60_s_on() {
        assert_eq!(parse_base(""), 90_000);
        assert_eq!(parse_base("1800000"), 1_800_000);
        assert_eq!(parse_base(" 60000 "), 60_000);
        assert_eq!(parse_base("999"), 90_000);
        assert_eq!(parse_base("4000000"), 90_000);
        assert_eq!(parse_base("x"), 90_000);
        assert_eq!(flight_base(90_000, 0), 90_000);
        assert_eq!(flight_base(90_000, 2), 210_000);
        assert_eq!(flight_base(u32::MAX, 1), u32::MAX);
    }

    #[test]
    fn frame_k_of_a_flight_is_k_steps_whatever_the_base() {
        let step = step_ticks(16.0, 10_000_000);
        assert_eq!(step, 160_000);
        for (base_qpc, base_frames) in [(1_000, 3), (987_654_321, 1200)] {
            let flight = virtual_ticks(base_qpc, base_frames, base_frames + 500, step);
            for k in [0u64, 1, 719, 2875] {
                let t = virtual_ticks(base_qpc, base_frames, base_frames + 500 + k, step);
                assert_eq!(t - flight, k as i64 * 160_000);
            }
        }
        // Frames before the base read as the base.
        assert_eq!(virtual_ticks(77, 10, 4, step), 77);
    }

    #[test]
    fn readings_are_strictly_increasing() {
        assert_eq!(after(100, 200), 200);
        assert_eq!(after(200, 200), 201);
        assert_eq!(after(201, 200), 202);
        assert_eq!(after(i64::MIN, 0), 0);
    }

    #[test]
    fn only_the_flight_camera_log_names_a_flight() {
        assert_eq!(flight_log_pass(r"C:\runs\20261218T0100Z-ab\p1-flight-camera.csv"), Some(1));
        assert_eq!(flight_log_pass("runs/x/P12-Flight-Camera.csv"), Some(12));
        assert_eq!(flight_log_pass(r"C:\runs\x\scenario.jsonl"), None);
        assert_eq!(flight_log_pass(r"C:\runs\x\p-flight-camera.csv"), None);
        assert_eq!(flight_log_pass(r"C:\runs\x\px-flight-camera.csv"), None);
        assert_eq!(flight_log_pass(r"C:\runs\x\p1-flight-camera.csv.tmp"), None);
    }

    /// A PE32+ image with two import descriptors, one name imported twice and one by ordinal.
    fn image() -> Vec<u8> {
        let mut m = vec![0u8; 0x1000];
        m[0] = b'M';
        m[1] = b'Z';
        m[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        m[0x80..0x84].copy_from_slice(&0x4550u32.to_le_bytes());
        m[0x80 + 24..0x80 + 26].copy_from_slice(&0x20Bu16.to_le_bytes());
        // Import directory at 0x400.
        m[0x80 + 24 + 120..0x80 + 24 + 124].copy_from_slice(&0x400u32.to_le_bytes());
        let put32 = |m: &mut Vec<u8>, at: usize, v: u32| m[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |m: &mut Vec<u8>, at: usize, v: u64| m[at..at + 8].copy_from_slice(&v.to_le_bytes());
        // Names (hint, then the name).
        m[0x702..0x702 + 24].copy_from_slice(b"QueryPerformanceCounter\0");
        m[0x722..0x722 + 12].copy_from_slice(b"CreateFileW\0");
        m[0x732..0x732 + 25].copy_from_slice(b"QueryPerformanceCounterX\0");
        // Descriptor 0: names at 0x500, slots at 0x600: QPC, ordinal 7, CreateFileW.
        put32(&mut m, 0x400, 0x500);
        put32(&mut m, 0x40C, 0x7F0);
        put32(&mut m, 0x410, 0x600);
        put64(&mut m, 0x500, 0x700);
        put64(&mut m, 0x508, (1 << 63) | 7);
        put64(&mut m, 0x510, 0x720);
        // Descriptor 1: no name list (slots read as names), QPCX then QPC.
        put32(&mut m, 0x414 + 12, 0x7F0);
        put32(&mut m, 0x414 + 16, 0x680);
        put64(&mut m, 0x680, 0x730);
        put64(&mut m, 0x688, 0x700);
        m
    }

    #[test]
    fn import_slots_are_found_by_name_in_every_descriptor() {
        let m = image();
        assert_eq!(import_slots(&m, "QueryPerformanceCounter"), vec![0x600, 0x688]);
        assert_eq!(import_slots(&m, "CreateFileW"), vec![0x610]);
        assert_eq!(import_slots(&m, "QueryPerformanceCounterX"), vec![0x680]);
        assert!(import_slots(&m, "ReadFile").is_empty());
        let mut bad = m.clone();
        bad[0] = 0;
        assert!(import_slots(&bad, "CreateFileW").is_empty());
        // Cut short: nothing read past the end.
        assert!(import_slots(&m[..0x450], "CreateFileW").is_empty());
    }
}
