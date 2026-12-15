//! NVIDIA Reflex 2 Frame Warp (`nvngx_latewarp.dll`, NGX feature 15), for
//! players who have NVIDIA's library: the settings' "NVIDIA Reflex 2 Frame
//! Warp" (`frame_warp`, `LARP_FRAME_WARP`, off by default).
//!
//! At each present the frame's picture (the first plane, the planes over it
//! left as they are) is turned to the camera the newest mouse and pad input
//! would give, by NVIDIA's latewarp kernel, from the frame's depth and the
//! camera it was drawn with (the upscaler dispatch's, `crate::dlssfg`). Only
//! the motion newer than the rendered view is estimated: the look latch and
//! the pad polls publish watermarks of what the frame's camera took
//! (`larp_hle::mouselook`, `larp_hle::modules::gameinput`), online
//! calibrators learn radians per input unit from the camera's own turns,
//! and the turn is kept inside a radial budget (1.9 degrees at most) with
//! an orbit pivot inferred from recent camera positions.
//!
//! The library is NVIDIA's and not part of Mangrove: it is looked for
//! ([`latewarp_search_dir`]) at `LARP_LATEWARP_DLL`, in the game's folder,
//! the Mangrove folder, its `bin\` and `mangrove-run\`, and used only when
//! its Authenticode signature is valid and its signer is NVIDIA Corporation;
//! NGX's core loads it from its folder. Frame Warp runs only on RTX cards,
//! with the layer's upscaler (DLSS or FSR: its dispatch gives the depth and
//! the camera), turns Reflex on while it runs (`crate::reflex`), and stays
//! off while frame generation runs (frame generation wins). A change from
//! the menu takes effect at once.
//!
//! Ported from vodka (skuza-oss/vodka, GPL-3.0), `crates/larp-gpu/src/framewarp.rs`
//! at ad61e45 (3c70b8f, a207513, 360e65a, a1070b5, 09a4fe7): the pose
//! tracker, calibrators, orbit, camera geometry, the NGX feature and the GPU
//! timer are vodka's; the library's search and signature check, the gating
//! and the present's copy are ours. NGX parameter names checked against
//! NVIDIA's Reflex 2 sample and the library's own strings: vodka's
//! `Latewarp.MatrixBuffer` is in neither and is not set here.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::dlssfg::View;
use crate::host::{Host, HostList, transition};

/// NVIDIA NGX Feature ID 15 (`NVSDK_NGX_Feature_Reserved15` = Reflex 2 Latewarp).
const NGX_FEATURE_LATEWARP: i32 = 15;

/// The library's file name.
pub const DLL: &str = "nvngx_latewarp.dll";

/// The note's words where the library is not found (the menu and the launcher).
pub const MISSING_NOTE: &str = "Needs nvngx_latewarp.dll in the game's folder (not included with Mangrove).";

/// The signer the library must carry.
const SIGNER: &str = "NVIDIA Corporation";

/// Selection mode (`settings.ini` `frame_warp`, `LARP_FRAME_WARP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// Off (default): nothing of Frame Warp runs.
    Off = 0,
    /// On: NVIDIA Reflex 2 Frame Warp where the library is there.
    On = 1,
}

impl Mode {
    pub fn from_u8(v: u8) -> Self {
        if v == 0 { Self::Off } else { Self::On }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" | "disabled" | "default" => Some(Self::Off),
            "1" | "on" | "true" | "yes" | "enabled" | "reflex2" | "reflex 2" | "latewarp" => Some(Self::On),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::On => "Reflex 2",
        }
    }
}

/// Active mode (`Off` by default).
static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
static ENV_INIT: OnceLock<()> = OnceLock::new();

/// Tunables (from `LARP_FRAME_WARP_*` once).
/// Default 1.9 deg keeps `nvngx_latewarp.dll` under 2.0 deg of rotation.
static MAX_DEG_BITS: AtomicU32 = AtomicU32::new(1.9f32.to_bits());
static INPUT_DELAY_MS_BITS: AtomicU32 = AtomicU32::new(0.0f32.to_bits());

/// Lock states:
/// - `BLOCK_LOCKED`: the mouse moves a stick and the camera holds (`larp_hle::mouselook`).
/// - `MENU_LOCKED`: the layer's menu (F10) takes the input (`larp_hle::modules::gameinput`).
static BLOCK_LOCKED: AtomicBool = AtomicBool::new(false);
static MENU_LOCKED: AtomicBool = AtomicBool::new(false);
static FIRST_PERSON: AtomicBool = AtomicBool::new(false);
static VEHICLE: AtomicBool = AtomicBool::new(false);
static TRACE: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(1);

pub fn set_vehicle(on: bool) {
    VEHICLE.store(on, Ordering::Relaxed);
}

#[inline]
fn look_locked() -> bool {
    BLOCK_LOCKED.load(Ordering::Acquire) || MENU_LOCKED.load(Ordering::Acquire)
}

/// Live telemetry (lock-free reads for the menu's status).
static LAST_GPU_US: AtomicU32 = AtomicU32::new(0);
static LAST_AGE_MS_X10: AtomicU32 = AtomicU32::new(0);
static LAST_WARP_DEG_X100: AtomicU32 = AtomicU32::new(0);
static TRUSTED_NOW: AtomicBool = AtomicBool::new(false);
static WARPED_FRAMES: AtomicU64 = AtomicU64::new(0);
static SKIPPED_FRAMES: AtomicU64 = AtomicU64::new(0);
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);

/// Optional tuning from `LARP_FRAME_WARP_TRACE`, `_MAX_DEG`, `_INPUT_DELAY_MS`, once.
pub fn init_from_env() {
    ENV_INIT.get_or_init(|| {
        TRACE.store(std::env::var("LARP_FRAME_WARP_TRACE").as_deref() == Ok("1"), Ordering::Relaxed);
        if let Ok(v) = std::env::var("LARP_FRAME_WARP_MAX_DEG")
            && let Ok(deg) = v.trim().parse::<f32>()
            && deg.is_finite()
        {
            MAX_DEG_BITS.store(deg.clamp(0.5, 15.0).to_bits(), Ordering::Relaxed);
        }
        if let Ok(v) = std::env::var("LARP_FRAME_WARP_INPUT_DELAY_MS")
            && let Ok(ms) = v.trim().parse::<f32>()
            && ms.is_finite()
        {
            INPUT_DELAY_MS_BITS.store(ms.clamp(0.0, 50.0).to_bits(), Ordering::Relaxed);
        }
    });
}

/// The settings' value, at the start and from the menu (taken at once).
pub fn set_mode(mode: Mode) {
    init_from_env();
    let prev = MODE.swap(mode as u8, Ordering::AcqRel);
    if prev != mode as u8 {
        GENERATION.fetch_add(1, Ordering::AcqRel);
        tracing::info!(mode = mode.label(), "frame warp: mode changed");
        if mode == Mode::Off {
            TRUSTED_NOW.store(false, Ordering::Relaxed);
            HELD.store(Held::Unknown as u8, Ordering::Relaxed);
        }
    }
}

/// Current mode.
#[inline]
pub fn mode() -> Mode {
    init_from_env();
    Mode::from_u8(MODE.load(Ordering::Relaxed))
}

/// Fast-path check: the player has Frame Warp on.
#[inline]
pub fn active() -> bool {
    MODE.load(Ordering::Relaxed) != Mode::Off as u8
}

/// Whether `dlssfg::dispatched` should copy the frame's depth and read its
/// camera for Frame Warp: on, the library usable and an RTX card.
#[inline]
pub(crate) fn wants_inputs() -> bool {
    active() && library_ok() && rtx_card()
}

/// Whether Reflex is to be on for Frame Warp (`crate::reflex`): it would warp
/// the next present.
pub(crate) fn wants_reflex() -> bool {
    active() && held_off().is_none()
}

// ============================================================================
// 0. Why Frame Warp does not run, said once per change
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Held {
    Unknown = 0,
    Running = 1,
    NoLibrary = 2,
    Refused = 3,
    NotRtx = 4,
    FrameGeneration = 5,
    NoUpscaler = 6,
    NoNgx = 7,
    Failed = 8,
}

static HELD: AtomicU8 = AtomicU8::new(Held::Unknown as u8);
/// The feature could not be made or evaluated: not tried again this run.
static FAILED: AtomicBool = AtomicBool::new(false);

/// Why Frame Warp cannot warp the next present (the player's mode aside).
fn held_off() -> Option<Held> {
    let d = discovery();
    if d.found.is_none() {
        return Some(Held::NoLibrary);
    }
    if !d.usable {
        return Some(Held::Refused);
    }
    if !rtx_card() {
        return Some(Held::NotRtx);
    }
    if crate::dlssfg::generation_wanted() {
        return Some(Held::FrameGeneration);
    }
    if !crate::dlss::on() {
        return Some(Held::NoUpscaler);
    }
    if crate::dlss::ngx().is_none() {
        return Some(Held::NoNgx);
    }
    if FAILED.load(Ordering::Relaxed) {
        return Some(Held::Failed);
    }
    None
}

/// Says a change of whether Frame Warp runs, and why not.
fn note_held(now: Held) {
    if HELD.swap(now as u8, Ordering::Relaxed) == now as u8 {
        return;
    }
    let why = match now {
        Held::Unknown => return,
        Held::Running => "on: warping each present to the latest aim (Reflex on with it)",
        Held::NoLibrary => "off: nvngx_latewarp.dll was not found (see the start's line)",
        Held::Refused => "off: nvngx_latewarp.dll was refused (see the start's line)",
        Held::NotRtx => "off: RTX cards only",
        Held::FrameGeneration => "off while frame generation is on: frame generation wins",
        Held::NoUpscaler => "off: needs the layer's upscaler (DLSS or FSR), whose dispatch gives the depth and camera",
        Held::NoNgx => "off: NVIDIA's NGX is not set up in this run (see the dlss lines)",
        Held::Failed => "off for the run: NVIDIA's feature failed (see the line before)",
    };
    tracing::info!("frame warp: {why}");
}

/// For the settings menu: how the option stands now.
pub fn status() -> String {
    let d = discovery();
    if d.found.is_none() {
        return MISSING_NOTE.to_owned();
    }
    if !d.usable {
        return format!("nvngx_latewarp.dll was refused: {}.", d.refused.as_deref().unwrap_or("see the log"));
    }
    if !active() {
        return String::new();
    }
    match held_off() {
        Some(Held::NotRtx) => return "RTX cards only.".to_owned(),
        Some(Held::FrameGeneration) => return "Off while frame generation is on: frame generation wins.".to_owned(),
        Some(Held::NoUpscaler) => return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned(),
        Some(Held::NoNgx) => return "NVIDIA's NGX is not set up in this run (see the log).".to_owned(),
        Some(Held::Failed) => return "NVIDIA's feature failed; off until the next start (see the log).".to_owned(),
        _ => {}
    }
    if !TRUSTED_NOW.load(Ordering::Relaxed) {
        return "On, Reflex on with it (learning the camera's turn from your input...).".to_owned();
    }
    let gpu_us = LAST_GPU_US.load(Ordering::Relaxed);
    let age = LAST_AGE_MS_X10.load(Ordering::Relaxed) as f32 / 10.0;
    let deg = LAST_WARP_DEG_X100.load(Ordering::Relaxed) as f32 / 100.0;
    if gpu_us > 0 {
        format!("On, Reflex on with it: {gpu_us} us of the card, input age {age:.1} ms, {deg:.2} deg.")
    } else {
        "On, Reflex on with it.".to_owned()
    }
}

// ============================================================================
// 1. Live Raw Mouse + Controller Input Tracker & Online Camera Calibration
// ============================================================================

/// Fixed-point scale for integrated controller stick units (`sx * dt`, 1e-6 precision).
const STICK_SCALE: f64 = 1_000_000.0;

/// Monotonic cumulative shaped right-stick integral (`sx * dt`, `sy * dt` * `STICK_SCALE`).
static LIVE_STICK_X: AtomicI64 = AtomicI64::new(0);
static LIVE_STICK_Y: AtomicI64 = AtomicI64::new(0);

static EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
fn now_ns() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Snapshot of consumed raw mouse + stick totals captured right beside a frame's
/// camera in `dlssfg::dispatched()`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ConsumedInput {
    mouse_ts: u64,
    stick_ts: u64,
    scale: [f64; 2],
    generation: u64,
    first: bool,
    vehicle: bool,
    frame_ns: u64,
    pub(crate) mouse_x: i64,
    pub(crate) mouse_y: i64,
    pub(crate) stick_x: i64,
    pub(crate) stick_y: i64,
}

/// Snapshot both axes and both devices under one lock at viewport capture.
pub(crate) fn snapshot_consumed() -> ConsumedInput {
    if !active() {
        return ConsumedInput::default();
    }
    let tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    ConsumedInput {
        generation: GENERATION.load(Ordering::Acquire),
        first: FIRST_PERSON.load(Ordering::Relaxed),
        vehicle: VEHICLE.load(Ordering::Relaxed),
        frame_ns: now_ns(),
        ..tracker.consumed
    }
}

/// From `larp_hle::mouselook`'s raw input thread on every `WM_INPUT` mouse
/// motion the look takes.
#[inline]
pub fn record_mouse_counts(dx: i32, dy: i32) {
    if !active() || (dx == 0 && dy == 0) || look_locked() {
        return;
    }
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    let (x, y) = tracker.live_mouse;
    tracker.push_mouse(now_ns(), x + i64::from(dx), y + i64::from(dy));
}

/// The look took the counts so far, at `scale` radians per count (yaw, pitch).
pub fn mark_input_consumed(scale: [f32; 2]) {
    if active() {
        let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
        tracker.consumed.scale = scale.map(f64::from);
        tracker.consume_mouse(now_ns());
    }
}

/// The look dropped the counts so far (the camera did not take them).
pub fn discard_mouse() {
    if active() {
        let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
        if tracker.live_mouse != (tracker.consumed.mouse_x, tracker.consumed.mouse_y) {
            tracker.consume_mouse(now_ns());
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// From `larp_hle::mouselook` when the camera stops or starts taking the look.
#[inline]
pub fn set_look_locked(locked: bool) {
    if BLOCK_LOCKED.swap(locked, Ordering::AcqRel) != locked {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}

/// From `larp_hle::modules::gameinput` while the layer's menu takes the input.
#[inline]
pub fn set_menu_locked(locked: bool) {
    if MENU_LOCKED.swap(locked, Ordering::AcqRel) != locked {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}

/// From `larp_hle::settings::firstperson` when the view switches.
#[inline]
pub fn set_first_person(on: bool) {
    FIRST_PERSON.store(on, Ordering::Relaxed);
}

/// From `larp_hle::modules::gameinput` at each pad poll (`rx`, `ry` in
/// `-1.0..=1.0`, up positive).
pub fn record_stick(rx: f32, ry: f32) {
    if !active() || look_locked() {
        return;
    }
    let ts = now_ns();
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    let (sx, sy) = tracker.integrate_stick(ts, rx, ry);
    tracker.consumed.stick_x = sx;
    tracker.consumed.stick_y = sy;
    tracker.consumed.stick_ts = ts;
}

/// Radial deadzone + gentle quadratic curve for analog stick input.
fn stick_curve(rx: f32, ry: f32) -> (f64, f64) {
    const DEADZONE: f64 = 0.12;
    let x = f64::from(rx);
    let y = f64::from(ry);
    let mag = (x * x + y * y).sqrt();
    if mag <= DEADZONE || !mag.is_finite() {
        return (0.0, 0.0);
    }
    let norm = ((mag - DEADZONE) / (1.0 - DEADZONE)).min(1.0);
    let shaped = norm * (0.45 + 0.55 * norm);
    let scale = shaped / mag;
    (x * scale, y * scale)
}

/// Median-window online axis calibrator with trust gate (vodka's, there
/// ported from `chasmlol/reflex2-framewarp-reshade`).
const CAL_WINDOW: usize = 15;
const CAL_MIN_SAMPLES: usize = 8;
const TRUST_MOST: i32 = 24;
const TRUST_ON: i32 = 10;
const TRUST_CUT: i32 = 3;

#[derive(Clone, Debug)]
pub(crate) struct AxisCalibrator {
    /// Learned radians per input unit (signed: automatically captures axis sign & Y-invert).
    per_unit: f64,
    known: bool,
    window: [f64; CAL_WINDOW],
    count: usize,
    next: usize,
    trust: i32,
    min_delta: f64,
    max_delta: f64,
    min_abs_per_unit: f64,
}

impl AxisCalibrator {
    fn new(min_delta: f64, max_delta: f64, min_abs_per_unit: f64) -> Self {
        Self {
            per_unit: 0.0,
            known: false,
            window: [0.0; CAL_WINDOW],
            count: 0,
            next: 0,
            trust: 0,
            min_delta,
            max_delta,
            min_abs_per_unit,
        }
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn is_trusted(&self) -> bool {
        self.known && self.trust >= TRUST_ON
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn per_unit(&self) -> f64 {
        if self.is_trusted() { self.per_unit } else { 0.0 }
    }

    fn reset(&mut self) {
        *self = Self::new(self.min_delta, self.max_delta, self.min_abs_per_unit);
    }

    fn observe_mouse(&mut self, delta: f64, angle: f64, scale: f64, old: f64) {
        if (delta != 0.0 || self.known)
            && scale.is_finite()
            && scale.abs() >= self.min_abs_per_unit
            && (!self.known || (scale - old).abs() > 0.04 * old.abs())
        {
            self.reset();
            self.per_unit = scale;
            self.known = true;
            self.trust = 5;
        }
        self.measure(delta, angle);
    }

    fn weighted_scale(&self) -> f64 {
        if !self.known {
            return 0.0;
        }
        let weight = (self.trust as f64 / TRUST_ON as f64).clamp(0.0, 1.0);
        self.per_unit * weight * weight * (3.0 - 2.0 * weight)
    }

    /// Updates calibration from one observed frame transition (`delta` input units
    /// produced `angle` radians of camera rotation).
    pub(crate) fn measure(&mut self, delta: f64, angle: f64) {
        if delta.abs() < 1e-9 {
            // Camera turned on its own (cutscene, auto-center, vehicle, smoothing tail).
            if angle.abs() > 0.01 {
                self.trust = (self.trust - TRUST_CUT).max(0);
            }
            return;
        }
        if self.known {
            let told = self.per_unit * delta;
            let off = (angle - told).abs();
            // Tolerance: up to 1.5 units + 20% of predicted turn (allows minor frame jitter
            // while rejecting wrong sensitivity, ADS zoom changes, or heavy 3P lag).
            let tol = (1.5 * self.per_unit.abs()).min(0.0025) + 0.20 * told.abs();
            if off <= tol {
                self.trust = (self.trust + 1).min(TRUST_MOST);
            } else {
                self.trust = (self.trust - TRUST_CUT).max(0);
            }
        }
        if delta.abs() < self.min_delta || delta.abs() > self.max_delta {
            return;
        }
        self.window[self.next] = angle / delta;
        self.next = (self.next + 1) % CAL_WINDOW;
        self.count = (self.count + 1).min(CAL_WINDOW);
        if self.count < CAL_MIN_SAMPLES {
            return;
        }
        let mut sorted = [0.0f64; CAL_WINDOW];
        sorted[..self.count].copy_from_slice(&self.window[..self.count]);
        sorted[..self.count].sort_by(f64::total_cmp);
        let middle = sorted[self.count / 2];
        let agree = sorted[..self.count].iter().filter(|&&v| (v - middle).abs() <= 0.15 * middle.abs()).count();
        if middle.abs() >= self.min_abs_per_unit && agree * 10 >= self.count * 6 {
            // A smoothed camera can lag input by several frames. Do not let
            // that transient reverse a known mouse axis or amplify it wildly.
            if self.known && self.min_delta >= 1.0 && !(0.15..=3.0).contains(&(middle / self.per_unit)) {
                return;
            }
            self.per_unit = middle;
            self.known = true;
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct MouseSample {
    ts_ns: u64,
    x: i64,
    y: i64,
}

struct PoseTracker {
    consumed: ConsumedInput,
    live_mouse: (i64, i64),
    correction: [f64; 2],
    orbit: Orbit,
    latest: Option<(View, ConsumedInput)>,
    budget: f64,
    mouse_history: VecDeque<MouseSample>,
    stick_last_ts_ns: u64,
    stick_rx: f32,
    stick_ry: f32,
    /// Online calibrators for raw mouse counts (yaw from dx, pitch from dy).
    mouse_yaw: AxisCalibrator,
    mouse_pitch: AxisCalibrator,
    /// Online calibrators for integrated stick units (`sx*dt`, `sy*dt`).
    stick_yaw: AxisCalibrator,
    stick_pitch: AxisCalibrator,
    /// Previous real rendered camera & its consumed input snapshot.
    prev_view: Option<View>,
    prev_consumed: Option<ConsumedInput>,
}

impl PoseTracker {
    fn new() -> Self {
        Self {
            consumed: ConsumedInput::default(),
            live_mouse: (0, 0),
            correction: [0.0; 2],
            orbit: Orbit::default(),
            latest: None,
            budget: 0.7,
            mouse_history: VecDeque::with_capacity(512),
            stick_last_ts_ns: 0,
            stick_rx: 0.0,
            stick_ry: 0.0,
            mouse_yaw: AxisCalibrator::new(6.0, 4000.0, 2e-5),
            mouse_pitch: AxisCalibrator::new(6.0, 4000.0, 2e-5),
            stick_yaw: AxisCalibrator::new(0.004, 1.0, 0.25),
            stick_pitch: AxisCalibrator::new(0.004, 1.0, 0.25),
            prev_view: None,
            prev_consumed: None,
        }
    }

    fn consume_mouse(&mut self, ts: u64) {
        (self.consumed.mouse_x, self.consumed.mouse_y) = self.live_mouse;
        self.consumed.mouse_ts = ts;
    }

    fn push_mouse(&mut self, ts_ns: u64, x: i64, y: i64) {
        self.live_mouse = (x, y);
        if self.mouse_history.len() >= 512 {
            self.mouse_history.pop_front();
        }
        self.mouse_history.push_back(MouseSample { ts_ns, x, y });
    }

    fn live_mouse_at(&self, target: u64, base: ConsumedInput) -> (i64, i64) {
        self.mouse_history
            .iter()
            .rev()
            .find(|s| s.ts_ns <= target && s.ts_ns > base.mouse_ts)
            .map_or((base.mouse_x, base.mouse_y), |s| (s.x, s.y))
    }

    fn integrate_stick(&mut self, ts_ns: u64, rx: f32, ry: f32) -> (i64, i64) {
        let prev_ts = self.stick_last_ts_ns;
        self.stick_last_ts_ns = ts_ns;
        let prev_rx = self.stick_rx;
        let prev_ry = self.stick_ry;
        self.stick_rx = rx;
        self.stick_ry = ry;
        if prev_ts == 0 || ts_ns <= prev_ts {
            return (LIVE_STICK_X.load(Ordering::Acquire), LIVE_STICK_Y.load(Ordering::Acquire));
        }
        let dt = ((ts_ns - prev_ts) as f64 * 1e-9).min(0.05);
        let (sx, sy) = stick_curve(prev_rx, prev_ry);
        let dx = (sx * dt * STICK_SCALE).round() as i64;
        let dy = (sy * dt * STICK_SCALE).round() as i64;
        let nx = if dx != 0 { LIVE_STICK_X.fetch_add(dx, Ordering::AcqRel) + dx } else { LIVE_STICK_X.load(Ordering::Acquire) };
        let ny = if dy != 0 { LIVE_STICK_Y.fetch_add(dy, Ordering::AcqRel) + dy } else { LIVE_STICK_Y.load(Ordering::Acquire) };
        (nx, ny)
    }

    fn predict(&mut self, view: &View, c: ConsumedInput, now: u64, delay: u64, reset: bool) -> Prediction {
        let prev = self.prev_view.zip(self.prev_consumed);
        self.prev_view = Some(*view);
        self.prev_consumed = Some(c);
        let Some((v, p)) = prev else { return Prediction::default() };
        let (yaw, pitch, jump) = observed_camera_delta(&v, view);
        let dt = c.frame_ns.saturating_sub(p.frame_ns);
        if reset
            || !c.compatible(p)
            || dt == 0
            || dt > 120_000_000
            || yaw.hypot(pitch) > 0.61
            || jump > 6.0
            || (v.fov - view.fov).abs() > 0.12
            || dot3(axis(&v, 1), axis(view, 1)) < 0.9
        {
            self.orbit = Orbit::default();
            self.correction = [0.0; 2];
            for a in [&mut self.mouse_yaw, &mut self.mouse_pitch, &mut self.stick_yaw, &mut self.stick_pitch] {
                a.reset();
            }
            return Prediction::default();
        }
        let mouse = [(c.mouse_x - p.mouse_x) as f64, (c.mouse_y - p.mouse_y) as f64];
        let stick = [(c.stick_x - p.stick_x) as f64 / STICK_SCALE, (c.stick_y - p.stick_y) as f64 / STICK_SCALE];
        let observed = [yaw, pitch];
        let error = [yaw - self.correction[0], pitch - self.correction[1]];
        if stick == [0.0; 2] {
            self.mouse_yaw.observe_mouse(mouse[0], yaw, c.scale[0], p.scale[0]);
            self.mouse_pitch.observe_mouse(mouse[1], pitch, c.scale[1], p.scale[1]);
        }
        if mouse == [0.0; 2] {
            self.stick_yaw.measure(stick[0], yaw);
            self.stick_pitch.measure(stick[1], pitch);
        }
        let input_turn = mouse != [0.0; 2] || stick != [0.0; 2];
        if !c.first && !c.vehicle {
            self.orbit.observe(&v, view, input_turn);
        }
        // Prefer a newer validated viewport if the render thread has advanced.
        // Its consumed watermark replaces the old one for the residual only.
        let newer = self.latest.filter(|(n, b)| {
            let (x, y, d) = observed_camera_delta(view, n);
            delay == 0
                && b.compatible(c)
                && b.frame_ns > c.frame_ns
                && b.frame_ns <= now
                && b.frame_ns - c.frame_ns < 55_000_000
                && (n.fov - view.fov).abs() < 0.015
                && (b.mouse_x != c.mouse_x || b.mouse_y != c.mouse_y || b.stick_x != c.stick_x || b.stick_y != c.stick_y)
                && x.hypot(y) < 0.15
                && d < 0.6
                && dot3(axis(n, 1), axis(view, 1)) > 0.99
        });
        let (base, b) = newer.unwrap_or((*view, c));
        let (lx, ly, _) = observed_camera_delta(view, &base);
        let (mx, my) = if delay == 0 { self.live_mouse } else { self.live_mouse_at(now.saturating_sub(delay), b) };
        let remaining = [(mx - b.mouse_x) as f64, (my - b.mouse_y) as f64];
        let mut pad = [(self.consumed.stick_x - b.stick_x) as f64 / STICK_SCALE, (self.consumed.stick_y - b.stick_y) as f64 / STICK_SCALE];
        let elapsed = now.saturating_sub(self.stick_last_ts_ns);
        if self.stick_last_ts_ns != 0 && elapsed < 50_000_000 {
            let (sx, sy) = stick_curve(self.stick_rx, self.stick_ry);
            let seconds = elapsed.min(35_000_000) as f64 * 1e-9;
            pad[0] += sx * seconds;
            pad[1] += sy * seconds;
        }
        let use_mouse = remaining != [0.0; 2]
            || (pad == [0.0; 2] && (mouse != [0.0; 2] || (stick == [0.0; 2] && b.mouse_ts >= b.stick_ts)));
        let (axes, units, ts) = if use_mouse {
            ([&self.mouse_yaw, &self.mouse_pitch], remaining, b.mouse_ts)
        } else {
            ([&self.stick_yaw, &self.stick_pitch], pad, b.stick_ts)
        };
        let mut raw = [lx, ly];
        if ts > 0 && now.saturating_sub(ts) < 100_000_000 {
            for i in 0..2 {
                raw[i] += axes[i].weighted_scale() * units[i];
            }
        }
        // Reduce the spatial budget at longer native frame intervals. Smooth
        // changes to the correction, never the underlying rendered camera.
        let seconds = dt as f64 * 1e-9;
        let response = if c.first {
            0.006
        } else if c.vehicle {
            0.022
        } else {
            0.013
        };
        let alpha = 1.0 - (-seconds / response).exp();
        let time_gain = (0.0167 / seconds).clamp(0.45, 1.0);
        self.budget += (time_gain - self.budget) * 0.2;
        let profile = if c.first {
            1.0
        } else if c.vehicle {
            0.36
        } else {
            0.68
        };
        let zoom = (view.fov as f64 / 0.95).clamp(0.45, 1.0);
        let limit = (f32::from_bits(MAX_DEG_BITS.load(Ordering::Relaxed)) as f64).to_radians() * profile * self.budget * zoom;
        let goal = radial_clamp(raw, limit);
        for i in 0..2 {
            let old = self.correction[i];
            let weight = if old * goal[i] < 0.0 || goal[i] == 0.0 { alpha.max(0.88) } else { alpha };
            self.correction[i] += (goal[i] - old) * weight;
        }
        let mag = self.correction[0].hypot(self.correction[1]);
        if mag > limit {
            self.correction = self.correction.map(|x| x * limit / mag);
        }
        let trusted = newer.is_some()
            || [&self.mouse_yaw, &self.mouse_pitch, &self.stick_yaw, &self.stick_pitch].iter().any(|a| a.weighted_scale() != 0.0);
        Prediction {
            turn: self.correction,
            radius: self.orbit.effective(),
            trusted,
            age_ms: if ts == 0 { 0.0 } else { (now.saturating_sub(ts) as f64 * 1e-6).min(100.0) },
            observed,
            error,
            raw,
            newer: newer.is_some(),
        }
    }
}

impl ConsumedInput {
    fn compatible(self, other: Self) -> bool {
        self.generation == other.generation && self.first == other.first && self.vehicle == other.vehicle
    }
}

/// The newest validated camera and its input watermark, at each upscaler dispatch.
pub(crate) fn publish_view(view: Option<View>, c: ConsumedInput) {
    let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
    tracker.latest = view.map(|v| (v, c));
}

#[derive(Default)]
struct Prediction {
    turn: [f64; 2],
    radius: f64,
    age_ms: f64,
    trusted: bool,
    observed: [f64; 2],
    error: [f64; 2],
    raw: [f64; 2],
    newer: bool,
}

fn radial_clamp(turn: [f64; 2], limit: f64) -> [f64; 2] {
    let mag = turn[0].hypot(turn[1]);
    if !mag.is_finite() || mag < 1e-10 {
        return [0.0; 2];
    }
    turn.map(|x| x * soft_clamp(mag, limit) / mag)
}

fn axis(v: &View, row: usize) -> [f64; 3] {
    std::array::from_fn(|i| v.to_world[row][i])
}

// For an orbit around a fixed pivot, position = pivot + radius * camera_back.
// Reject poorly explained translation and inconsistent radius estimates.
#[derive(Default)]
struct Orbit {
    radius: f64,
    confidence: f64,
}

impl Orbit {
    fn observe(&mut self, prev: &View, cur: &View, driven: bool) {
        let back = std::array::from_fn(|i| cur.to_world[2][i] - prev.to_world[2][i]);
        let moved = std::array::from_fn(|i| cur.to_world[3][i] - prev.to_world[3][i]);
        let angle_sq = dot3(back, back);
        if !driven || angle_sq < 0.003_f64.powi(2) {
            if dot3(moved, moved) > 0.0004 {
                self.confidence *= 0.65;
            }
            return;
        }
        let r = dot3(moved, back) / angle_sq;
        let residual = std::array::from_fn(|i| moved[i] - r * back[i]);
        if !(0.45..=6.0).contains(&r) || dot3(residual, residual) > 0.12 * dot3(moved, moved) {
            self.confidence *= 0.55;
        } else if self.confidence < 0.05 {
            self.radius = r;
            self.confidence = 0.1;
        } else if (r - self.radius).abs() > 0.35 * self.radius {
            self.confidence *= 0.5;
        } else {
            self.radius += (r - self.radius) * 0.18;
            self.confidence = (self.confidence + 0.14).min(1.0);
        }
    }

    fn effective(&self) -> f64 {
        self.radius * ((self.confidence - 0.25) / 0.75).clamp(0.0, 1.0)
    }
}

static POSE: LazyPose = LazyPose::new();

struct LazyPose(OnceLock<Mutex<PoseTracker>>);
impl LazyPose {
    const fn new() -> Self {
        Self(OnceLock::new())
    }
    fn get(&self) -> &Mutex<PoseTracker> {
        self.0.get_or_init(|| Mutex::new(PoseTracker::new()))
    }
    fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, PoseTracker>> {
        self.get().lock()
    }
}

// ============================================================================
// 2. Camera Geometry & Matrix Helpers
// ============================================================================

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

#[inline]
fn norm3(v: [f64; 3]) -> [f64; 3] {
    let l = dot3(v, v).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { [0.0, 0.0, 0.0] }
}

/// Rodrigues rotation of `v` around unit axis `k` by `angle` radians.
fn rotate_axis(v: [f64; 3], k: [f64; 3], angle: f64) -> [f64; 3] {
    let (s, c) = angle.sin_cos();
    let kxv = cross3(k, v);
    let kdv = dot3(k, v);
    [
        v[0] * c + kxv[0] * s + k[0] * kdv * (1.0 - c),
        v[1] * c + kxv[1] * s + k[1] * kdv * (1.0 - c),
        v[2] * c + kxv[2] * s + k[2] * kdv * (1.0 - c),
    ]
}

/// Soft-knee clamp so fast flicks saturate smoothly below `limit`.
#[inline]
pub(crate) fn soft_clamp(x: f64, limit: f64) -> f64 {
    if limit <= 0.0 {
        return 0.0;
    }
    let knee = limit * 0.75;
    let a = x.abs();
    if a <= knee {
        x
    } else {
        let excess = a - knee;
        let span = limit - knee;
        let out = knee + span * (excess / (excess + span));
        out.copysign(x)
    }
}

/// Yaw around world Z and pitch from elevation, matching orbit_view.
pub(crate) fn observed_camera_delta(prev: &View, cur: &View) -> (f64, f64, f64) {
    let f_prev = [-prev.to_world[2][0], -prev.to_world[2][1], -prev.to_world[2][2]];
    let f_cur = axis(cur, 2).map(|x| -x);
    let dyaw = (f_prev[1] * f_cur[0] - f_prev[0] * f_cur[1]).atan2(f_prev[0] * f_cur[0] + f_prev[1] * f_cur[1]);
    let elevation = |f: [f64; 3]| f[2].atan2(f[0].hypot(f[1]));
    let dpitch = elevation(f_cur) - elevation(f_prev);
    let dx = cur.to_world[3][0] - prev.to_world[3][0];
    let dy = cur.to_world[3][1] - prev.to_world[3][1];
    let dz = cur.to_world[3][2] - prev.to_world[3][2];
    (dyaw, dpitch, (dx * dx + dy * dy + dz * dz).sqrt())
}

/// Builds a target [`View`] rotated from `rendered` by `(yaw_right_rad, pitch_up_rad)`.
#[cfg(test)]
fn build_target_view(rendered: &View, yaw: f64, pitch: f64) -> View {
    orbit_view(rendered, yaw, pitch, 0.0)
}

fn orbit_view(rendered: &View, yaw_right_rad: f64, pitch_up_rad: f64, radius: f64) -> View {
    let right0 = [rendered.to_world[0][0], rendered.to_world[0][1], rendered.to_world[0][2]];
    let back0 = [rendered.to_world[2][0], rendered.to_world[2][1], rendered.to_world[2][2]];
    let fwd0 = [-back0[0], -back0[1], -back0[2]];
    let pos0 = [rendered.to_world[3][0], rendered.to_world[3][1], rendered.to_world[3][2]];

    let w_up = [0.0, 0.0, 1.0]; // Z-up even at steep pitch.
    let yaw_angle = -yaw_right_rad;
    let right1 = norm3(rotate_axis(right0, w_up, yaw_angle));
    let fwd1 = norm3(rotate_axis(fwd0, w_up, yaw_angle));

    let cur_pitch = dot3(fwd1, w_up).clamp(-1.0, 1.0).asin();
    const MAX_PITCH: f64 = 1.48;
    let bound = MAX_PITCH.max(cur_pitch.abs());
    let clamped_dp = (cur_pitch + pitch_up_rad).clamp(-bound, bound) - cur_pitch;

    let fwd2 = norm3(rotate_axis(fwd1, right1, clamped_dp));
    let up2 = norm3(cross3(right1, fwd2));
    let right2 = norm3(cross3(fwd2, up2));
    let back2 = [-fwd2[0], -fwd2[1], -fwd2[2]];

    // Keep the inferred pivot stationary. Bound translation at 5 cm even
    // if a noisy radius estimate coincides with a fast turn.
    let shift: [f64; 3] = std::array::from_fn(|i| radius * (back2[i] - back0[i]));
    let gain = 0.05 / dot3(shift, shift).sqrt().max(0.05);
    let pos0: [f64; 3] = std::array::from_fn(|i| pos0[i] + gain * shift[i]);
    let to_world = [
        [right2[0], right2[1], right2[2], 0.0],
        [up2[0], up2[1], up2[2], 0.0],
        [back2[0], back2[1], back2[2], 0.0],
        [pos0[0], pos0[1], pos0[2], 1.0],
    ];
    let from_world = [
        [right2[0], up2[0], back2[0], 0.0],
        [right2[1], up2[1], back2[1], 0.0],
        [right2[2], up2[2], back2[2], 0.0],
        [-dot3(pos0, right2), -dot3(pos0, up2), -dot3(pos0, back2), 1.0],
    ];
    View {
        to_world,
        from_world,
        to_clip: rendered.to_clip,
        from_clip: rendered.from_clip,
        near: rendered.near,
        far: rendered.far,
        fov: rendered.fov,
        aspect: rendered.aspect,
    }
}

#[inline]
fn to_f32_16(m: &[[f64; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for r in 0..4 {
        for c in 0..4 {
            out[r * 4 + c] = m[r][c] as f32;
        }
    }
    out
}

// ============================================================================
// 3. The library: where it is looked for, its version and its signature
// ============================================================================

/// The game's folder (where the title's program is), from the run.
static GAME_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The run's game folder, before NGX is set up (`apps/larp` `run`).
pub fn set_game_dir(dir: &Path) {
    *GAME_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
}

/// The run folder's name in the game's folder (`apps/larp` `play::RUN_FOLDER`).
const RUN_FOLDER: &str = "mangrove-run";

/// The places the library is looked for, in order, each with what it is:
/// `LARP_LATEWARP_DLL` (the file, or a folder with it), the game's folder,
/// the Mangrove folder (beside mangrove.exe), its `bin\`, and the game's
/// `mangrove-run\`. The launcher's Settings page looks in the same places.
pub fn candidates(env: Option<&str>, game_dir: Option<&Path>, mangrove_dir: Option<&Path>) -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    if let Some(v) = env.map(str::trim).map(|v| v.trim_matches('"')).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        out.push((if p.is_dir() { p.join(DLL) } else { p }, "LARP_LATEWARP_DLL"));
    }
    if let Some(g) = game_dir {
        out.push((g.join(DLL), "the game's folder"));
    }
    if let Some(m) = mangrove_dir {
        out.push((m.join(DLL), "the Mangrove folder"));
        out.push((m.join("bin").join(DLL), "Mangrove's bin folder"));
    }
    if let Some(g) = game_dir {
        out.push((g.join(RUN_FOLDER).join(DLL), "mangrove-run"));
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    out.retain(|(p, _)| {
        let key = PathBuf::from(p.to_string_lossy().to_ascii_lowercase());
        let new = !seen.contains(&key);
        seen.push(key);
        new
    });
    out
}

/// The first of `candidates` that is a file.
pub fn first_found(candidates: &[(PathBuf, &'static str)]) -> Option<(PathBuf, &'static str)> {
    candidates.iter().find(|(p, _)| p.is_file()).cloned()
}

/// The Mangrove folder in the game's process: `LARP_MANGROVE_DIR` (the
/// launcher's), else this program's folder (its parent when it is `bin`), not
/// the run folder.
fn mangrove_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("LARP_MANGROVE_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    let name = dir.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match name.as_str() {
        "bin" => dir.parent().map(Path::to_path_buf),
        RUN_FOLDER => None,
        _ => Some(dir),
    }
}

/// What the start found of the library.
struct Discovery {
    /// Where it was looked for, in order.
    looked: Vec<(PathBuf, &'static str)>,
    /// The copy found, and the place's name.
    found: Option<(PathBuf, &'static str)>,
    version: Option<String>,
    /// Found, valid and signed by NVIDIA Corporation.
    usable: bool,
    /// Why a found copy is not used.
    refused: Option<String>,
}

fn discovery() -> &'static Discovery {
    static D: OnceLock<Discovery> = OnceLock::new();
    /// Before the run named the game's folder: nothing looked at yet, nothing kept.
    static NOT_YET: Discovery = Discovery { looked: Vec::new(), found: None, version: None, usable: false, refused: None };
    let game = GAME_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if game.is_none() && D.get().is_none() {
        return &NOT_YET;
    }
    D.get_or_init(|| {
        let env = std::env::var("LARP_LATEWARP_DLL").ok();
        let looked = candidates(env.as_deref(), game.as_deref(), mangrove_dir().as_deref());
        let found = first_found(&looked);
        let d = match &found {
            None => Discovery { looked, found, version: None, usable: false, refused: None },
            Some((path, _)) => {
                let version = file_version(path);
                let refused = match verify_signer(path) {
                    Ok(signer) if signer == SIGNER => others_refused(path),
                    Ok(signer) => Some(format!("signed by \"{signer}\", not by {SIGNER}")),
                    Err(why) => Some(why),
                };
                Discovery { looked, found, version, usable: refused.is_none(), refused }
            }
        };
        say_discovery(&d);
        d
    })
}

/// Other copies NGX's core could load in place of the one found: the
/// program's folder and the DLSS model folder (`LARP_DLSS_PATH`), which it
/// searches too. Each that is there must pass the same check.
fn others_refused(chosen: &Path) -> Option<String> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.push(d);
    }
    if let Some(d) = std::env::var_os("LARP_DLSS_PATH").filter(|d| !d.is_empty()) {
        dirs.push(PathBuf::from(d));
    }
    let same = |a: &Path, b: &Path| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
    for dir in dirs {
        let other = dir.join(DLL);
        if !other.is_file() || same(&other, chosen) {
            continue;
        }
        match verify_signer(&other) {
            Ok(signer) if signer == SIGNER => {}
            Ok(signer) => return Some(format!("another copy NGX would also see, {}, is signed by \"{signer}\"", other.display())),
            Err(why) => return Some(format!("another copy NGX would also see is refused: {why}")),
        }
    }
    None
}

/// The start's one line on the library.
fn say_discovery(d: &Discovery) {
    let looked = || d.looked.iter().map(|(p, what)| format!("{what}: {}", p.display())).collect::<Vec<_>>().join("; ");
    match &d.found {
        None => tracing::info!(
            "frame warp: nvngx_latewarp.dll not found (looked in {}); NVIDIA Reflex 2 Frame Warp cannot run (the library is NVIDIA's, not included with Mangrove)",
            looked()
        ),
        Some((path, what)) if d.usable => tracing::info!(
            "frame warp: nvngx_latewarp.dll found in {what} ({}), version {}, signature OK ({SIGNER})",
            path.display(),
            d.version.as_deref().unwrap_or("unknown")
        ),
        Some((path, what)) => tracing::warn!(
            "frame warp: nvngx_latewarp.dll found in {what} ({}), version {}, refused: {}; Frame Warp stays off",
            path.display(),
            d.version.as_deref().unwrap_or("unknown"),
            d.refused.as_deref().unwrap_or("?")
        ),
    }
}

/// Whether the library was found and passed the check.
fn library_ok() -> bool {
    discovery().usable
}

/// The library's folder, for NGX's search list (`dlss::prepare`), when it
/// was found and passed the check; the start's line on it is said here.
pub(crate) fn latewarp_search_dir() -> Option<String> {
    let d = discovery();
    if !d.usable {
        return None;
    }
    d.found.as_ref().and_then(|(p, _)| p.parent().map(|dir| dir.to_string_lossy().into_owned()))
}

/// Says the start's line on the library where NGX is not set up (`apps/larp`).
pub fn log_discovery() {
    let _ = discovery();
}

/// An RTX card: NVIDIA's, with RTX in its name.
fn rtx_card() -> bool {
    static RTX: OnceLock<bool> = OnceLock::new();
    if let Some(&known) = RTX.get() {
        return known;
    }
    let Some(name) = crate::host::host().and_then(|h| h.adapter_name()) else { return false };
    *RTX.get_or_init(|| {
        let upper = name.to_ascii_uppercase();
        upper.contains("NVIDIA") && upper.contains("RTX")
    })
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    s.encode_wide().chain(Some(0)).collect()
}

/// The file version of `path` (`310.2.0.0`).
pub fn file_version(path: &Path) -> Option<String> {
    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(file: *const u16, handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(file: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32;
        fn VerQueryValueW(block: *const c_void, sub: *const u16, buffer: *mut *mut c_void, len: *mut u32) -> i32;
    }
    let name = wide(path.as_os_str());
    let mut handle = 0;
    // SAFETY: a terminated path.
    let size = unsafe { GetFileVersionInfoSizeW(name.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: a buffer of `size` bytes.
    if unsafe { GetFileVersionInfoW(name.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let root: Vec<u16> = "\\".encode_utf16().chain(Some(0)).collect();
    let mut info: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: the block just read; the answer points into it.
    if unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut len) } == 0 || info.is_null() || len < 16 {
        return None;
    }
    // `VS_FIXEDFILEINFO`: signature, structure version, file version (MS, LS).
    // SAFETY: at least 16 bytes there (`len`), inside `data`.
    let words = unsafe { std::slice::from_raw_parts(info.cast::<u32>(), 4) };
    if words[0] != 0xFEEF_04BD {
        return None;
    }
    let (ms, ls) = (words[2], words[3]);
    Some(format!("{}.{}.{}.{}", ms >> 16, ms & 0xFFFF, ls >> 16, ls & 0xFFFF))
}

/// Checks the Authenticode signature of `path` (`WinVerifyTrust`, no
/// prompt, no revocation lookup) and gives its signer's name (the signing
/// certificate's subject, `CertGetNameStringW` simple display name).
pub fn verify_signer(path: &Path) -> Result<String, String> {
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    #[repr(C)]
    struct FileInfo {
        size: u32,
        path: *const u16,
        file: *mut c_void,
        subject: *const Guid,
    }
    #[repr(C)]
    struct TrustData {
        size: u32,
        policy_callback_data: *mut c_void,
        sip_client_data: *mut c_void,
        ui_choice: u32,
        revocation_checks: u32,
        union_choice: u32,
        file: *mut FileInfo,
        state_action: u32,
        state_data: *mut c_void,
        url_reference: *const u16,
        provider_flags: u32,
        ui_context: u32,
        signature_settings: *mut c_void,
    }
    /// `CRYPT_PROVIDER_SGNR`, as far as its certificate chain.
    #[repr(C)]
    struct ProviderSigner {
        size: u32,
        verify_as_of: [u32; 2],
        certs: u32,
        chain: *const ProviderCert,
    }
    /// `CRYPT_PROVIDER_CERT`, as far as its certificate.
    #[repr(C)]
    struct ProviderCert {
        size: u32,
        cert: *const c_void,
    }
    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WinVerifyTrust(window: *mut c_void, action: *const Guid, data: *mut TrustData) -> i32;
        fn WTHelperProvDataFromStateData(state: *mut c_void) -> *mut c_void;
        fn WTHelperGetProvSignerFromChain(data: *mut c_void, signer: u32, counter: i32, counter_index: u32) -> *const ProviderSigner;
    }
    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CertGetNameStringW(cert: *const c_void, kind: u32, flags: u32, para: *const c_void, name: *mut u16, len: u32) -> u32;
    }
    const GENERIC_VERIFY_V2: Guid = Guid(0x00aac56b, 0xcd44, 0x11d0, [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee]);
    const CERT_NAME_SIMPLE_DISPLAY_TYPE: u32 = 4;
    let name = wide(path.as_os_str());
    let mut file = FileInfo { size: size_of::<FileInfo>() as u32, path: name.as_ptr(), file: std::ptr::null_mut(), subject: std::ptr::null() };
    let mut data = TrustData {
        size: size_of::<TrustData>() as u32,
        policy_callback_data: std::ptr::null_mut(),
        sip_client_data: std::ptr::null_mut(),
        ui_choice: 2,         // WTD_UI_NONE
        revocation_checks: 0, // WTD_REVOKE_NONE
        union_choice: 1,      // WTD_CHOICE_FILE
        file: &mut file,
        state_action: 1, // WTD_STATEACTION_VERIFY
        state_data: std::ptr::null_mut(),
        url_reference: std::ptr::null(),
        provider_flags: 0x10, // WTD_REVOCATION_CHECK_NONE
        ui_context: 0,
        signature_settings: std::ptr::null_mut(),
    };
    // SAFETY: structures of the layouts `wintrust.h` gives, alive for the
    // calls; the provider data is read only while the state is open, and
    // the state is closed again.
    unsafe {
        let status = WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        let signer = if status != 0 {
            Err(format!("not validly signed (WinVerifyTrust {:#010x})", status as u32))
        } else {
            let provider = WTHelperProvDataFromStateData(data.state_data);
            let sgnr = if provider.is_null() { std::ptr::null() } else { WTHelperGetProvSignerFromChain(provider, 0, 0, 0) };
            let cert = if sgnr.is_null() || (*sgnr).certs == 0 || (*sgnr).chain.is_null() { std::ptr::null() } else { (*(*sgnr).chain).cert };
            if cert.is_null() {
                Err("signed, but its signer's certificate could not be read".to_owned())
            } else {
                let mut buf = [0u16; 256];
                let n = CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, std::ptr::null(), buf.as_mut_ptr(), buf.len() as u32);
                let n = (n as usize).saturating_sub(1).min(buf.len());
                Ok(String::from_utf16_lossy(&buf[..n]))
            }
        };
        data.state_action = 2; // WTD_STATEACTION_CLOSE
        WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        signer
    }
}

// ============================================================================
// 4. The NGX feature
// ============================================================================

struct NgxLatewarpState {
    params: *mut crate::dlss::Params,
    handle: *mut c_void,
    width: u32,
    height: u32,
    frame_id: u32,
    /// Stable storage for the 4 camera matrices passed by pointer to NGX Evaluate.
    mats: [[f32; 16]; 4],
    failed: bool,
}

// SAFETY: accessed under the engine's mutex and `dlss::lock()`.
unsafe impl Send for NgxLatewarpState {}

impl NgxLatewarpState {
    fn new() -> Option<Self> {
        if !library_ok() {
            return None;
        }
        let ngx = crate::dlss::ngx()?;
        let _guard = crate::dlss::lock();
        let mut params = std::ptr::null_mut();
        // SAFETY: NGX core export, writes a parameter map's pointer.
        let r = unsafe { (ngx.allocate)(&mut params) };
        if !crate::dlss::succeeded(r) || params.is_null() {
            tracing::warn!(result = format_args!("{r:#x}"), "frame warp (Reflex 2): AllocateParameters failed");
            return None;
        }
        tracing::info!("frame warp: NVIDIA Reflex 2 NGX parameters made (feature 15, 4-matrix path)");
        Some(Self { params, handle: std::ptr::null_mut(), width: 0, height: 0, frame_id: 0, mats: [[0.0; 16]; 4], failed: false })
    }

    fn release_feature(&mut self) {
        if !self.handle.is_null()
            && let Some(ngx) = crate::dlss::ngx()
        {
            let _guard = crate::dlss::lock();
            // SAFETY: a handle `ngx.create` made.
            unsafe { (ngx.release)(self.handle) };
        }
        self.handle = std::ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        hudless: &ID3D12Resource,
        depth: &ID3D12Resource,
        output: &ID3D12Resource,
        out_size: [u32; 2],
        depth_size: [u32; 2],
        depth_inverted: bool,
        target: &View,
        rendered: &View,
    ) -> bool {
        if self.failed {
            return false;
        }
        let Some(ngx) = crate::dlss::ngx() else {
            self.failed = true;
            return false;
        };
        let _guard = crate::dlss::lock();
        let map = crate::dlss::Map { params: self.params, layout: ngx.layout };

        if self.handle.is_null() || self.width != out_size[0] || self.height != out_size[1] {
            if !self.handle.is_null() {
                // SAFETY: the present's list waits on nothing of the old feature (sizes change only after a settle).
                unsafe { (ngx.release)(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            map.set_u32(c"Latewarp.Output.Width", out_size[0]);
            map.set_u32(c"Latewarp.Output.Height", out_size[1]);
            let mut handle = std::ptr::null_mut();
            // SAFETY: an open list, feature 15, a live map.
            let r = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_LATEWARP, self.params, &mut handle) };
            if !crate::dlss::succeeded(r) || handle.is_null() {
                tracing::warn!(
                    result = format_args!("{r:#x}"),
                    width = out_size[0],
                    height = out_size[1],
                    "frame warp (Reflex 2): CreateFeature(15) failed"
                );
                self.failed = true;
                return false;
            }
            self.handle = handle;
            self.width = out_size[0];
            self.height = out_size[1];
            tracing::info!(width = out_size[0], height = out_size[1], "frame warp (Reflex 2): NGX feature 15 made");
        }

        // The 4 row-major camera matrices (`Latewarp.WorldToViewMatrix` ..).
        self.mats[0] = to_f32_16(&target.from_world);
        self.mats[1] = to_f32_16(&target.to_clip);
        self.mats[2] = to_f32_16(&rendered.from_world);
        self.mats[3] = to_f32_16(&rendered.to_clip);

        map.set_resource(c"Latewarp.HudlessColor", hudless.as_raw());
        map.set_resource(c"Depth", depth.as_raw());
        map.set_resource(c"Output", output.as_raw());
        map.set_resource(c"Latewarp.Backbuffer", std::ptr::null_mut());
        map.set_resource(c"Latewarp.UIColorAlpha", std::ptr::null_mut());
        map.set_resource(c"MotionVectors", std::ptr::null_mut());
        map.set_resource(c"Latewarp.NoWarpMask", std::ptr::null_mut());

        map.set_ptr(c"Latewarp.WorldToViewMatrix", self.mats[0].as_ptr().cast());
        map.set_ptr(c"Latewarp.ViewToClipMatrix", self.mats[1].as_ptr().cast());
        map.set_ptr(c"Latewarp.PrevRenderedWorldToViewMatrix", self.mats[2].as_ptr().cast());
        map.set_ptr(c"Latewarp.PrevRenderedViewToClipMatrix", self.mats[3].as_ptr().cast());

        let set_rect = |names: [&std::ffi::CStr; 4], w: u32, h: u32| {
            map.set_u32(names[0], 0);
            map.set_u32(names[1], 0);
            map.set_u32(names[2], w);
            map.set_u32(names[3], h);
        };
        set_rect(
            [
                c"Latewarp.HudlessColor.Subrect.Base.X",
                c"Latewarp.HudlessColor.Subrect.Base.Y",
                c"Latewarp.HudlessColor.Subrect.Width",
                c"Latewarp.HudlessColor.Subrect.Height",
            ],
            out_size[0],
            out_size[1],
        );
        set_rect(
            [
                c"Latewarp.Output.Subrect.Base.X",
                c"Latewarp.Output.Subrect.Base.Y",
                c"Latewarp.Output.Subrect.Width",
                c"Latewarp.Output.Subrect.Height",
            ],
            out_size[0],
            out_size[1],
        );
        set_rect(
            [
                c"Latewarp.Depth.Subrect.Base.X",
                c"Latewarp.Depth.Subrect.Base.Y",
                c"Latewarp.Depth.Subrect.Width",
                c"Latewarp.Depth.Subrect.Height",
            ],
            depth_size[0],
            depth_size[1],
        );

        map.set_i32(c"Latewarp.DepthInverted", i32::from(depth_inverted));
        map.set_i32(c"Latewarp.IsRenderedFrame", 0);
        map.set_u32(c"Latewarp.EvalFlags", 0);
        map.set_u32(c"Latewarp.UsePremultiplyUIAlpha", 0);
        self.frame_id = self.frame_id.wrapping_add(1);
        map.set_u32(c"Latewarp.FrameID", self.frame_id);

        // SAFETY: inputs in NON_PIXEL_SHADER_RESOURCE, output in UNORDERED_ACCESS,
        // `self.mats` lives through the call.
        let r = unsafe { (ngx.evaluate)(list.as_raw(), self.handle, self.params, std::ptr::null()) };
        if !crate::dlss::succeeded(r) {
            tracing::warn!(result = format_args!("{r:#x}"), "frame warp (Reflex 2): EvaluateFeature failed");
            self.failed = true;
            return false;
        }
        true
    }
}

impl Drop for NgxLatewarpState {
    fn drop(&mut self) {
        self.release_feature();
        if !self.params.is_null()
            && let Some(ngx) = crate::dlss::ngx()
        {
            let _guard = crate::dlss::lock();
            // SAFETY: a map `ngx.allocate` made.
            unsafe { (ngx.destroy)(self.params) };
        }
    }
}

// ============================================================================
// 5. GPU Timestamp Timer & Frame Warp Engine
// ============================================================================

struct GpuTimer {
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    ptr: *const u64,
    freq: u64,
    has_sample: bool,
}

// SAFETY: accessed under the engine's mutex.
unsafe impl Send for GpuTimer {}

impl GpuTimer {
    fn new(host: &Host) -> Option<Self> {
        let freq = host.graphics_timestamp_frequency()?;
        let qdesc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 };
        let mut heap: Option<ID3D12QueryHeap> = None;
        // SAFETY: a live device and a query heap's description.
        unsafe { host.device.CreateQueryHeap(&qdesc, &mut heap) }.ok()?;
        let heap = heap?;
        let rheap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let rdesc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut readback: Option<ID3D12Resource> = None;
        // SAFETY: a plain readback buffer, mapped for good.
        unsafe { host.device.CreateCommittedResource(&rheap, D3D12_HEAP_FLAG_NONE, &rdesc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback) }
            .ok()?;
        let readback = readback?;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: 16 };
        // SAFETY: a persistent mapping of the readback buffer.
        unsafe { readback.Map(0, Some(&range), Some(&mut ptr)) }.ok()?;
        Some(Self { heap, readback, ptr: ptr.cast::<u64>(), freq, has_sample: false })
    }

    fn read_last_us(&self) -> Option<u32> {
        if !self.has_sample || self.freq == 0 {
            return None;
        }
        // SAFETY: the mapped readback buffer holds 2 u64 timestamps.
        let (t0, t1) = unsafe { (*self.ptr, *self.ptr.add(1)) };
        if t1 > t0 {
            let us = ((t1 - t0) as f64 * 1_000_000.0 / self.freq as f64).round() as u32;
            (us <= 50_000).then_some(us)
        } else {
            None
        }
    }

    unsafe fn begin(&self, list: &ID3D12GraphicsCommandList) {
        unsafe {
            list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
        }
    }

    unsafe fn end(&mut self, list: &ID3D12GraphicsCommandList) {
        unsafe {
            list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &self.readback, 0);
        }
        self.has_sample = true;
    }
}

/// Inputs taken from `dlssfg` for a single presenting frame.
pub(crate) struct WarpFrameInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) depth_size: [u32; 2],
    pub(crate) depth_inverted: bool,
    pub(crate) reset: bool,
    pub(crate) view: View,
    pub(crate) consumed: ConsumedInput,
}

/// The state our copy of the picture rests in between presents.
const SOURCE_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

struct FrameWarpEngine {
    ngx: Option<NgxLatewarpState>,
    ngx_tried: bool,
    /// Our typed copy of the picture (NGX reads it; the title's may be typeless).
    source: Option<ID3D12Resource>,
    output: Option<ID3D12Resource>,
    out_size: [u32; 2],
    out_fmt: DXGI_FORMAT,
    timer: Option<GpuTimer>,
    frame_counter: u64,
    last_log: Option<Instant>,
}

// SAFETY: accessed under the engine's mutex.
unsafe impl Send for FrameWarpEngine {}

impl FrameWarpEngine {
    fn new() -> Self {
        Self {
            ngx: None,
            ngx_tried: false,
            source: None,
            output: None,
            out_size: [0, 0],
            out_fmt: DXGI_FORMAT_UNKNOWN,
            timer: None,
            frame_counter: 0,
            last_log: None,
        }
    }

    fn ensure_textures(&mut self, size: [u32; 2], fmt: DXGI_FORMAT) -> bool {
        if self.output.is_some() && self.source.is_some() && self.out_size == size && self.out_fmt == fmt {
            return true;
        }
        self.output = None;
        self.source = None;
        let desc = |format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
            ..Default::default()
        };
        let Some(source) = crate::dlssfg::texture(&desc(fmt, D3D12_RESOURCE_FLAG_NONE), SOURCE_REST) else { return false };
        let Some(output) =
            crate::dlssfg::texture(&desc(uav_compatible_format(fmt), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_RESOURCE_STATE_COPY_SOURCE)
        else {
            return false;
        };
        self.source = Some(source);
        self.output = Some(output);
        self.out_size = size;
        self.out_fmt = fmt;
        true
    }

    fn before_resize(&mut self) {
        if let Some(ref mut ngx) = self.ngx {
            ngx.release_feature();
        }
        self.source = None;
        self.output = None;
        self.out_size = [0, 0];
    }
}

fn engine() -> &'static Mutex<FrameWarpEngine> {
    static ENG: OnceLock<Mutex<FrameWarpEngine>> = OnceLock::new();
    ENG.get_or_init(|| Mutex::new(FrameWarpEngine::new()))
}

/// Lets go of the size-bound textures and the feature before the swap
/// chain's buffers are made again (every submission waited for).
pub(crate) fn before_resize() {
    if !active() {
        return;
    }
    if let Ok(mut eng) = engine().lock() {
        eng.before_resize();
    }
}

fn uav_compatible_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

/// The present's picture is stretched to the window (`crate::host`): Frame
/// Warp leaves such a frame as it is (said once).
pub(crate) fn stretched(own: (u32, u32), window: (u32, u32)) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if active() && !SAID.swap(true, Ordering::Relaxed) {
        tracing::info!(
            picture = ?own,
            window = ?window,
            "frame warp: a picture stretched to the window is not warped (said once)"
        );
    }
}

/// At the present of `shown` (the title's picture, of `size` and in a
/// layout a copy reads, the swap chain's `format`) on `copy`, a list of
/// ours: the picture warped to the latest aim, in COPY_SOURCE, for the
/// caller to copy to the back buffer before the planes over it; `None` to
/// show `shown` as it is. Holds what the list reads until it has run.
pub(crate) fn present(host: &Host, copy: &HostList, shown: &ID3D12Resource, size: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    if !active() {
        return None;
    }
    let held = held_off();
    // Frame generation's inputs are its own; else taken at every present
    // while on, so a frame's inputs never stand for a later one.
    let inputs = if held == Some(Held::FrameGeneration) { None } else { crate::dlssfg::take_for_framewarp() };
    if let Some(why) = held {
        note_held(why);
        return None;
    }
    let Some(inputs) = inputs else {
        NO_INPUTS.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let warped = record_warp(host, &copy.list, shown, size, format, &inputs);
    if FAILED.load(Ordering::Relaxed) {
        note_held(Held::Failed);
    } else {
        note_held(Held::Running);
    }
    let (output, source) = warped?;
    copy.hold(Box::new((inputs.depth, output.clone(), source)));
    Some(output)
}

/// Records Frame Warp on `list`: `shown` copied into our typed copy, which
/// NVIDIA's kernel warps into our output (left in COPY_SOURCE). `None`
/// where the turn is too small to warp or the feature is not there.
fn record_warp(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    shown: &ID3D12Resource,
    out_size: [u32; 2],
    color_fmt: DXGI_FORMAT,
    inputs: &WarpFrameInputs,
) -> Option<(ID3D12Resource, ID3D12Resource)> {
    let now = now_ns();
    let delay_ns = (f32::from_bits(INPUT_DELAY_MS_BITS.load(Ordering::Relaxed)) as f64 * 1_000_000.0) as u64;

    let c = inputs.consumed;
    let pred = {
        let mut tracker = POSE.lock().unwrap_or_else(|e| e.into_inner());
        let reset = inputs.reset
            || look_locked()
            || c.generation != GENERATION.load(Ordering::Acquire)
            || c.first != FIRST_PERSON.load(Ordering::Relaxed)
            || c.vehicle != VEHICLE.load(Ordering::Relaxed);
        tracker.predict(&inputs.view, c, now, delay_ns, reset)
    };
    TRUSTED_NOW.store(pred.trusted, Ordering::Relaxed);
    let [dyaw, dpitch] = pred.turn;
    let turn_deg = dyaw.hypot(dpitch).to_degrees();
    let age_ms = pred.age_ms;
    LAST_AGE_MS_X10.store((age_ms * 10.0).round() as u32, Ordering::Relaxed);
    LAST_WARP_DEG_X100.store((turn_deg * 100.0).round() as u32, Ordering::Relaxed);
    if TRACE.load(Ordering::Relaxed) {
        tracing::info!(frame_ns = c.frame_ns, mouse_ns = c.mouse_ts, pad_ns = c.stick_ts,
            first = c.first, vehicle = c.vehicle, observed = ?pred.observed, raw = ?pred.raw,
            applied = ?pred.turn, next_frame_residual = ?pred.error, radius = pred.radius,
            newer = pred.newer, age_ms, "frame warp: camera trace (radians)");
    }

    if turn_deg < 0.02 {
        return None;
    }

    let mut eng = engine().lock().unwrap_or_else(|e| e.into_inner());
    if !eng.ngx_tried {
        eng.ngx_tried = true;
        eng.ngx = NgxLatewarpState::new();
        if eng.ngx.is_none() {
            FAILED.store(true, Ordering::Relaxed);
        }
    }
    eng.ngx.as_ref()?;
    if !eng.ensure_textures(out_size, color_fmt) {
        return None;
    }
    let output = eng.output.clone()?;
    let source = eng.source.clone()?;

    let target_view = orbit_view(&inputs.view, dyaw, dpitch, pred.radius);

    eng.frame_counter = eng.frame_counter.wrapping_add(1);
    if eng.timer.is_none() {
        eng.timer = GpuTimer::new(host);
    }
    if let Some(ref timer) = eng.timer
        && let Some(us) = timer.read_last_us()
    {
        LAST_GPU_US.store(us, Ordering::Relaxed);
    }
    let time_this = eng.frame_counter % 8 == 1 && eng.timer.is_some();

    // SAFETY: an open list of ours; `shown` in a layout a copy reads (the
    // caller's bracket); our two textures in their states of rest, restored below.
    unsafe {
        list.ResourceBarrier(&[
            transition(&source, SOURCE_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ]);
        list.CopyResource(&source, shown);
        list.ResourceBarrier(&[transition(&source, D3D12_RESOURCE_STATE_COPY_DEST, SOURCE_REST)]);
        if time_this && let Some(ref timer) = eng.timer {
            timer.begin(list);
        }
    }

    let ok = eng.ngx.as_mut().is_some_and(|ngx| {
        ngx.evaluate(list, &source, &inputs.depth, &output, out_size, inputs.depth_size, inputs.depth_inverted, &target_view, &inputs.view)
    });

    // SAFETY: as above; `output` back in COPY_SOURCE for the caller.
    unsafe {
        if time_this && let Some(ref mut timer) = eng.timer {
            timer.end(list);
        }
        list.ResourceBarrier(&[transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
    }

    if !ok {
        FAILED.store(true, Ordering::Relaxed);
        SKIPPED_FRAMES.fetch_add(1, Ordering::Relaxed);
        return None;
    }

    let warped = WARPED_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if eng.last_log.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5)) {
        eng.last_log = Some(Instant::now());
        tracing::info!(
            gpu_us = LAST_GPU_US.load(Ordering::Relaxed),
            age_ms = format_args!("{age_ms:.1}"),
            warp_deg = format_args!("{turn_deg:.2}"),
            warped,
            no_inputs = NO_INPUTS.load(Ordering::Relaxed),
            first_person = FIRST_PERSON.load(Ordering::Relaxed),
            "frame warp (Reflex 2): telemetry"
        );
    }

    Some((output, source))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_view(pos: [f64; 3], yaw_right: f64, pitch_up: f64) -> View {
        let base = View {
            to_world: [[1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, -1.0, 0.0, 0.0], [pos[0], pos[1], pos[2], 1.0]],
            from_world: [[1.0, 0.0, 0.0, 0.0], [0.0, 0.0, -1.0, 0.0], [0.0, 1.0, 0.0, 0.0], [-pos[0], -pos[2], pos[1], 1.0]],
            to_clip: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.7777778, 0.0, 0.0], [0.0, 0.0, 0.0001, -1.0], [0.0, 0.0, 0.1, 0.0]],
            from_clip: [[1.0, 0.0, 0.0, 0.0], [0.0, 0.5625, 0.0, 0.0], [0.0, 0.0, 0.0, 10.0], [0.0, 0.0, -1.0, 0.001]],
            near: 0.1,
            far: 1000.0,
            fov: 1.0,
            aspect: 16.0 / 9.0,
        };
        if yaw_right == 0.0 && pitch_up == 0.0 { base } else { build_target_view(&base, yaw_right, pitch_up) }
    }

    #[test]
    fn mode_parser_handles_aliases_and_defaults_off() {
        assert_eq!(Mode::parse("off"), Some(Mode::Off));
        assert_eq!(Mode::parse("0"), Some(Mode::Off));
        assert_eq!(Mode::parse("default"), Some(Mode::Off));
        assert_eq!(Mode::parse("on"), Some(Mode::On));
        assert_eq!(Mode::parse(" ON "), Some(Mode::On));
        assert_eq!(Mode::parse("1"), Some(Mode::On));
        assert_eq!(Mode::parse("reflex2"), Some(Mode::On));
        assert_eq!(Mode::parse("bogus"), None);
        assert_eq!(MODE.load(Ordering::Relaxed), Mode::Off as u8);
    }

    #[test]
    fn axis_calibrator_learns_scale_and_gates_trust() {
        let mut cal = AxisCalibrator::new(6.0, 4000.0, 2e-5);
        assert!(!cal.is_trusted());
        let true_scale = 0.0018_f64;
        for _ in 0..20 {
            cal.measure(20.0, 20.0 * true_scale);
        }
        assert!(cal.is_trusted());
        assert!((cal.per_unit() - true_scale).abs() < 1e-6);
        // Sudden unpredicted camera jump (cutscene / smoothing mismatch) cuts trust.
        for _ in 0..5 {
            cal.measure(20.0, 20.0 * true_scale * 2.5);
        }
        assert!(!cal.is_trusted());
    }

    #[test]
    fn target_view_rotation_matches_observed_delta() {
        let v0 = test_view([10.0, 20.0, 1.8], 0.0, 0.0);
        let v1 = build_target_view(&v0, 0.03, 0.015);
        let (dyaw, dpitch, pos_jump) = observed_camera_delta(&v0, &v1);
        assert!((dyaw - 0.03).abs() < 1e-5, "dyaw={dyaw}");
        assert!((dpitch - 0.015).abs() < 1e-5, "dpitch={dpitch}");
        assert!(pos_jump < 1e-9);
    }

    #[test]
    fn diagonal_turn_respects_radial_limit() {
        let limit = 1.9_f64.to_radians();
        let [x, y] = radial_clamp([0.2, -0.1], limit);
        assert!(x.hypot(y) < limit && x.hypot(y) > 0.95 * limit);
        assert!((x + 2.0 * y).abs() < 1e-10);
        assert_eq!(radial_clamp([f64::NAN, 0.0], limit), [0.0; 2]);
    }

    #[test]
    fn orbit_preserves_pivot_and_rejects_unrelated_translation() {
        let mut v = test_view([15.0, 10.0, 2.0], 0.0, 0.0);
        let mut orbit = Orbit::default();
        for _ in 0..12 {
            let next = orbit_view(&v, 0.01, 0.003, 3.0);
            for i in 0..3 {
                let pivot = |v: &View| v.to_world[3][i] - 3.0 * v.to_world[2][i];
                assert!((pivot(&v) - pivot(&next)).abs() < 1e-9);
                assert!((dot3(axis(&next, 3), axis(&next, i)) + next.from_world[3][i]).abs() < 1e-9);
            }
            orbit.observe(&v, &next, true);
            v = next;
        }
        assert!((orbit.effective() - 3.0).abs() < 1e-8);
        let mut bad = orbit_view(&v, 0.01, 0.0, 0.0);
        bad.to_world[3][2] += 0.5;
        for _ in 0..3 {
            orbit.observe(&v, &bad, true);
        }
        assert_eq!(orbit.effective(), 0.0);
        let far = orbit_view(&v, 0.2, 0.1, 5.5);
        assert!(observed_camera_delta(&v, &far).2 <= 0.050001);
    }

    #[test]
    fn steep_pitch_and_yaw_wrap_use_world_z() {
        let v = test_view([0.0; 3], 3.13, -1.16);
        let next = build_target_view(&v, 0.04, -0.01);
        let (yaw, pitch, _) = observed_camera_delta(&v, &next);
        assert!((yaw - 0.04).abs() < 1e-8 && (pitch + 0.01).abs() < 1e-8);
    }

    #[test]
    fn delayed_input_never_rewinds_past_the_consumed_packet() {
        let mut t = PoseTracker::new();
        t.push_mouse(10, 3, 5);
        t.consume_mouse(11);
        let base = t.consumed;
        t.push_mouse(12, 10, 20);
        t.push_mouse(13, 20, 30);
        assert_eq!(t.live_mouse_at(5, base), (3, 5));
        assert_eq!(t.live_mouse_at(12, base), (10, 20));
        assert_eq!(t.live_mouse_at(14, base), (20, 30));
        assert_eq!((t.consumed.mouse_x, t.consumed.mouse_y), (3, 5));
    }

    #[test]
    fn newer_view_consumes_its_input_once_and_cuts_clear_prediction() {
        let mut tracker = PoseTracker::new();
        let v = test_view([0.0; 3], 0.0, 0.0);
        let c = ConsumedInput { first: true, frame_ns: 10_000_000, mouse_ts: 9_000_000, scale: [0.001, -0.001], ..Default::default() };
        tracker.predict(&v, c, c.frame_ns, 0, false);
        let c2 = ConsumedInput { frame_ns: 30_000_000, mouse_ts: 29_000_000, mouse_x: 10, ..c };
        let c3 = ConsumedInput { frame_ns: 50_000_000, mouse_ts: 49_000_000, mouse_x: 20, ..c };
        tracker.latest = Some((build_target_view(&v, 0.02, 0.0), c3));
        tracker.push_mouse(48_000_000, 20, 0);
        let pred = tracker.predict(&build_target_view(&v, 0.01, 0.0), c2, 51_000_000, 0, false);
        assert!(pred.newer && (pred.raw[0] - 0.01).abs() < 1e-8);
        assert!(pred.turn[0] > 0.0 && pred.radius == 0.0);
        assert_eq!(tracker.predict(&v, c3, 52_000_000, 0, true).turn, [0.0; 2]);
    }

    #[test]
    fn confidence_and_zoom_recalibrate_without_an_on_off_threshold() {
        let mut a = AxisCalibrator::new(6.0, 4000.0, 2e-5);
        a.observe_mouse(10.0, 0.01, 0.001, 0.0);
        assert!(a.weighted_scale() > 0.0 && a.weighted_scale() < 0.001);
        a.observe_mouse(10.0, -0.005, -0.0005, 0.001);
        assert!(a.weighted_scale() < 0.0 && a.weighted_scale() > -0.0005);
    }

    #[test]
    fn soft_clamp_stays_below_gather_threshold() {
        let lim = 1.9_f64.to_radians();
        assert!((soft_clamp(0.01, lim) - 0.01).abs() < 1e-9);
        assert!(soft_clamp(0.5, lim) < lim);
        assert!(soft_clamp(-0.5, lim) > -lim);
    }

    #[test]
    fn library_is_looked_for_in_the_order_given() {
        let game = Path::new(r"C:\Games\Game");
        let man = Path::new(r"D:\Mangrove");
        let c = candidates(Some(r"E:\nv\nvngx_latewarp.dll"), Some(game), Some(man));
        let places: Vec<&str> = c.iter().map(|(_, what)| *what).collect();
        assert_eq!(places, ["LARP_LATEWARP_DLL", "the game's folder", "the Mangrove folder", "Mangrove's bin folder", "mangrove-run"]);
        assert_eq!(c[0].0, PathBuf::from(r"E:\nv\nvngx_latewarp.dll"));
        assert_eq!(c[1].0, game.join(DLL));
        assert_eq!(c[3].0, man.join("bin").join(DLL));
        assert_eq!(c[4].0, game.join("mangrove-run").join(DLL));
        // Unset or empty variable, no Mangrove folder: the game's two places alone.
        let c = candidates(Some("  "), Some(game), None);
        assert_eq!(c.len(), 2);
        // The same folder twice is looked in once.
        assert_eq!(candidates(None, Some(game), Some(game)).len(), 3);
        assert!(first_found(&candidates(None, Some(Path::new(r"Z:\nowhere-at-all")), None)).is_none());
    }

    #[test]
    fn an_unsigned_file_is_refused() {
        let dir = std::env::temp_dir().join(format!("larp-framewarp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join(DLL);
        std::fs::write(&fake, b"MZ not a real library").unwrap();
        assert!(verify_signer(&fake).is_err());
        assert!(file_version(&fake).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With `LARP_LATEWARP_DLL` naming NVIDIA's library (never part of the
    /// tree): its signature checks out as NVIDIA Corporation's and its
    /// version reads. Read only, never loaded.
    #[test]
    fn nvidia_library_passes_when_one_is_named() {
        let Some(path) = std::env::var_os("LARP_LATEWARP_DLL").map(PathBuf::from).filter(|p| p.is_file()) else { return };
        assert_eq!(verify_signer(&path).as_deref(), Ok(SIGNER));
        assert!(file_version(&path).is_some_and(|v| v.split('.').count() == 4));
    }
}
