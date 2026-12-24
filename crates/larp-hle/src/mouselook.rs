//! Native 1:1 mouse aiming for retail b99f876b, ported from Darner's
//! `mousehook.rs` (v2026.12.04.01; RVAs from the preferred base
//! `0x140000000`).
//!
//! `look_pull` (`0x140e4e3d0`) fills the `LookInputBlock` both cameras read
//! (`camOrbitAimRigNode::Update`, `camFirstPersonOrFreeCam::Update`) with
//! their heading and pitch deltas in radians. Its entry is hooked
//! (`larp_loader::callhook`) to take its return; when it returns, the raw
//! mouse counts gathered since (`WM_INPUT`) are scaled by the sensitivity
//! and the camera's own zoom scale (`+0x30`, `+0x34`) and added to its
//! heading (`+0x00`) and pitch (`+0x04`).
//!
//! The mouse is captured (hidden, held in the client area, its counts
//! taken) while the window has the focus, F10 is closed and the title is
//! in the world and not on a pause, frontend, shop or modal screen (its
//! globals, as Darner reads them). The weapon wheel gives the mouse back to
//! the right stick (`gameinput::mnk`).
//!
//! While the mouse moves a stick instead ([`set_mouse_on_stick`]: getting
//! into a vehicle, a stick-drag key held; `gameinput::mnk`) the look takes
//! none of its counts ([`take_stick_counts`] has them) and holds the title's
//! own heading and pitch deltas at zero, so the camera stays still under the
//! stick the game's prompt reads.
//!
//! On the title's menus and map the cursor shows and points (Darner's map
//! and fwui hooks, below; the input side is `gameinput::menumouse`): the
//! menu item under it is selected, and the map's cursor follows it, a drag
//! pans the map and the wheel zooms about it.
//!
//! [`vehicle`]: where the player sits (the bindings' `[Vehicle]` and
//! `[Aircraft]`) and the driving camera's auto-centre (`VehicleCamera`),
//! ported from GIMZZY larp 2.0.0, GPL-3.0-or-later.

pub mod vehicle;

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use larp_loader::callhook::{self, Regs};

/// The build these offsets are of.
pub const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
/// The engine's millisecond clock (u32), as `look_pull` reads it.
const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const EXTRA_PAUSE: usize = 0x0745_3ed0;
const UI_MODAL_MGR: usize = 0x09e2_4df8;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;
/// `joaat` hashes of HUD components.
const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c;
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2;
const HUD_SHOP_MENU: u32 = 0x4ce0_2008;

/// Radians per mouse count at a zoom scale of 1 (Darner's default).
const DEFAULT_SENS: f32 = 0.0015;
/// Counts older than this when the look runs again are dropped: the
/// cameras did not run (a cut-scene, a camera cut), and the camera must not
/// jump. 350 ms, not 100 (ported from DelusionalWizard/Delusion d81f6c1,
/// LarpCeption d2f1ae8): a frame or streaming hitch past 100 ms dropped a
/// whole fast swipe, the camera skipping it. A pause, a menu, the map, F10 or
/// a focus change never reach this: they release the capture
/// ([`set_captured`]), which drops the counts on every poll, and raw input
/// adds none while released; the weapon wheel and the mouse on a stick drop
/// them too. This bounds only a capture that stays on while the look does
/// not run.
const STALE_US: u64 = 350_000;
/// A second look camera (the orbit and the first-person camera both run while
/// one blends into the other) gets the counts the first took when it runs in
/// the same frame of the title (the engine clock, [`ENGINE_TIME_MS`],
/// unchanged) within [`BLEND_MAX_US`], or within [`BLEND_US`] by the wall
/// clock alone (also where the engine clock is missing or reads 0). The cap
/// keeps a clock that stands still from handing the same counts out again
/// and again (ported from DelusionalWizard/Delusion d81f6c1, LarpCeption
/// d2f1ae8).
const BLEND_US: u64 = 2_500;
const BLEND_MAX_US: u64 = 45_000;

static BASE: AtomicUsize = AtomicUsize::new(0);
/// The title's image when it is [`BUILD`], with the look hook in or not
/// (a pad player's `bindings.ini`): for [`title_paused`].
static IMAGE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);
static SENS_BITS: AtomicU32 = AtomicU32::new(0);
static INVERT_Y: AtomicBool = AtomicBool::new(false);
static CAPTURED: AtomicBool = AtomicBool::new(false);
static RAW_DX: AtomicI32 = AtomicI32::new(0);
static RAW_DY: AtomicI32 = AtomicI32::new(0);
/// When the look last ran (µs since start), and the block, counts and engine
/// clock (ms) it took them at: a second camera running its look in the same
/// frame of the title (the same engine clock) within 45 ms, or within 2.5 ms,
/// gets the same counts ([`same_tick`]). Under load the two cameras' looks of
/// one frame can lie more than the window apart; by the window alone (once
/// 1.5 ms) the second (often the camera shown)
/// then took only the counts since the first, and the turn came out uneven
/// (user, 2026-12-08: "the mouse camera feels weird").
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
/// When the title's look last ran at all (µs since start; 0: never), for the
/// mouse-and-keyboard diagnostics: a look that runs while the layer reads a
/// menu is the title in play.
static LOOK_RAN_US: AtomicU64 = AtomicU64::new(0);
static LATCH: std::sync::Mutex<(usize, u64, i32, i32, Option<u32>)> = std::sync::Mutex::new((0, 0, 0, 0, None));
/// Second-camera looks since the last count line: within [`BLEND_US`]; later
/// but in the same frame (shared by the engine clock, split by the window
/// alone).
static SHARED_IN_WINDOW: AtomicU32 = AtomicU32::new(0);
static SHARED_BY_FRAME: AtomicU32 = AtomicU32::new(0);
/// The window raw input was registered for.
static RAW_WINDOW: AtomicUsize = AtomicUsize::new(0);
/// The dedicated raw input thread owns the mouse's `WM_INPUT` ([`start_raw_thread`]).
static RAW_THREAD: AtomicBool = AtomicBool::new(false);
/// [`start_raw_thread`] was tried (once a run).
static RAW_THREAD_TRIED: AtomicBool = AtomicBool::new(false);
/// The mouse moves a stick now (`gameinput::mnk`: getting into a vehicle, a stick-drag key
/// held): the look takes none of its counts ([`take_stick_counts`] does) and the title's own
/// look deltas are held at zero, so the camera stays still.
static ON_STICK: AtomicBool = AtomicBool::new(false);
/// A test script's mouse counts (`LARP_MNK_SCRIPT`'s `move`), focus or not.
static SCRIPT_DX: AtomicI32 = AtomicI32::new(0);
static SCRIPT_DY: AtomicI32 = AtomicI32::new(0);

thread_local! {
    /// Active `look_pull` calls on this thread: (real return, block).
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// The look hook is in: the mouse aims 1:1.
pub fn installed() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Installs the look hook if mouse and keyboard is on (`bindings.ini`), its
/// `NativeAim` not off and the image (`blake3_hex`) is [`BUILD`]. Call
/// before the title runs.
pub fn install_for(blake3_hex: &str, base: usize) {
    if blake3_hex == BUILD {
        IMAGE.store(base, Ordering::Release);
    }
    let Some(aim) = crate::modules::gameinput::aim_settings() else { return };
    if blake3_hex == BUILD {
        // SAFETY: the image of [`BUILD`] at `base`, before the title runs.
        unsafe { vehicle::install(base, aim.vehicle_camera) };
    }
    if !aim.native {
        tracing::info!("mouse aiming: through the right stick (NativeAim = 0)");
        return;
    }
    if blake3_hex != BUILD {
        tracing::info!("mouse aiming: through the right stick (no look hook for this build)");
        return;
    }
    // SAFETY: the image of [`BUILD`] at `base`, before the title runs.
    unsafe { install(base, aim.sensitivity, aim.invert_y, aim.menus) };
}

/// Installs the look hook: `base` the title's image, of [`BUILD`];
/// `sensitivity` radians per count (`None`: the default), `invert_y` up and
/// down swapped.
///
/// # Safety
/// `base` is the mapped title image of [`BUILD`], and no title thread runs.
pub unsafe fn install(base: usize, sensitivity: Option<f32>, invert_y: bool, menus: bool) {
    let sens = set_aim(sensitivity, invert_y);
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!("mouse aiming: not in, its return stub was not made: {e}");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` compares the prologue first.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => {
            tracing::info!(
                at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
                sensitivity = sens,
                invert_y,
                "mouse aiming: 1:1 through the title's look (released on its menus, F10 and the weapon wheel)"
            );
            // SAFETY: as this function.
            if menus {
                unsafe { install_menus(base) };
            }
        }
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!("mouse aiming: not in, the look's entry is not the code expected: {e}");
        }
    }
}

/// The look's sensitivity (radians per count; `None`: the default) and
/// whether up and down are swapped, from now on (also live, from a changed
/// `bindings.ini`). Returns the sensitivity taken.
pub fn set_aim(sensitivity: Option<f32>, invert_y: bool) -> f32 {
    let sens = sensitivity.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(DEFAULT_SENS).clamp(0.00005, 0.05);
    SENS_BITS.store(sens.to_bits(), Ordering::Relaxed);
    INVERT_Y.store(invert_y, Ordering::Relaxed);
    sens
}

/// The look's sensitivity now (radians per count), for a script that steers the camera by
/// counts (`crate::bench`).
pub fn sensitivity() -> f32 {
    f32::from_bits(SENS_BITS.load(Ordering::Relaxed))
}

/// Whether the look hook is in (scripted counts reach the camera).
pub fn look_hooked() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// The mouse's scale from one of the look block's zoom fields (`+0x30`, `+0x34`). A field of
/// view ratio (0.02 to 2) as it is; a value above 2 is a magnification (scopes, binoculars:
/// larpcity/larp PR #1290 saw 2 to 4 there), whose look was left at hip-fire speed before, so
/// its inverse; anything else 1. The first few values above 1 are logged, to see what the title
/// keeps there.
fn zoom_scale(z: f32) -> f32 {
    if !z.is_finite() {
        return 1.0;
    }
    if z > 1.0 + 1e-3 {
        static SEEN: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
        let key = (z * 100.0).round() as i32;
        if let Ok(mut seen) = SEEN.lock() {
            if seen.len() < 12 && !seen.contains(&key) {
                seen.push(key);
                println!("mouselook      look zoom field {z:.3}: mouse scale {:.3}", zoom_scale_of(z));
            }
        }
    }
    zoom_scale_of(z)
}

fn zoom_scale_of(z: f32) -> f32 {
    if (0.02..=2.0).contains(&z) {
        z
    } else if z > 2.0 && z <= 50.0 {
        1.0 / z
    } else {
        1.0
    }
}

unsafe extern "C" fn look_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers and return slot.
    let regs = unsafe { &mut *regs };
    let block = regs.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        std::process::abort();
    };
    // SAFETY: the stub's return-address slot.
    unsafe { *slot = ret };
    LOOK_RAN_US.store(now_us(), Ordering::Relaxed);
    if ON_STICK.load(Ordering::Relaxed) {
        // The camera holds: no mouse, and none of the stick the mouse moves now.
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        // SAFETY: `block` is the live `LookInputBlock` the look just filled.
        unsafe {
            (block as *mut u8).cast::<f32>().write_unaligned(0.0);
            (block as *mut u8).add(0x04).cast::<f32>().write_unaligned(0.0);
        }
        return;
    }
    // Radians per count (yaw, pitch) as applied below, for Reflex 2 Frame
    // Warp's calibration (`larp_gpu::framewarp`), while it is on.
    let scale = larp_gpu::framewarp::active().then(|| {
        let sens = f32::from_bits(SENS_BITS.load(Ordering::Relaxed));
        // SAFETY: `block` is the live `LookInputBlock` the look just filled.
        let zoom = |at: usize| zoom_scale(unsafe { (block as *const u8).add(at).cast::<f32>().read_unaligned() });
        let (sx, sy) = (zoom(0x30), zoom(0x34));
        [sens * sx, if INVERT_Y.load(Ordering::Relaxed) { sens * sy } else { -sens * sy }]
    });
    let (dx, dy) = take_delta(block as usize, scale);
    if dx == 0 && dy == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        let base = BASE.load(Ordering::Relaxed);
        let sens = f32::from_bits(SENS_BITS.load(Ordering::Relaxed));
        // SAFETY: `block` is the live `LookInputBlock` the look just filled;
        // the engine clock lies in the image's data.
        unsafe {
            let zoom = |at: usize| zoom_scale((block as *const u8).add(at).cast::<f32>().read_unaligned());
            let (sx, sy) = (zoom(0x30), zoom(0x34));
            // RAGE axes: mouse right turns clockwise (heading down), mouse
            // up (dy < 0) raises the pitch.
            let dh = -(dx as f32) * sens * sx;
            let dp = if INVERT_Y.load(Ordering::Relaxed) { dy as f32 } else { -(dy as f32) } * sens * sy;
            let heading = (block as *mut u8).cast::<f32>();
            let pitch = (block as *mut u8).add(0x04).cast::<f32>();
            let (h, p) = (heading.read_unaligned(), pitch.read_unaligned());
            heading.write_unaligned(if h.is_finite() { h + dh } else { dh });
            pitch.write_unaligned(if p.is_finite() { p + dp } else { dp });
            // As a pad's look would leave it: the input fresh, now.
            let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

/// The counts for one run of the look on `block` (`scale`: radians per
/// count, given while Reflex 2 Frame Warp is on).
fn take_delta(block: usize, scale: Option<[f32; 2]>) -> (i32, i32) {
    let now = now_us();
    let last = LAST_LOOK_US.swap(now, Ordering::Relaxed);
    let scripted = SCRIPT_DX.load(Ordering::Relaxed) != 0 || SCRIPT_DY.load(Ordering::Relaxed) != 0;
    if (!CAPTURED.load(Ordering::Relaxed) && !scripted) || radial_wheel_active() || now.saturating_sub(last) > STALE_US {
        drop_counts();
        return (0, 0);
    }
    let frame_ms = engine_ms();
    let mut latch = LATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_dx, last_dy, last_ms) = *latch;
    if let Some(shared) = same_tick(block, last_block, frame_ms, last_ms, now.saturating_sub(last_us)) {
        (match shared {
            Shared::Window => &SHARED_IN_WINDOW,
            Shared::Frame => &SHARED_BY_FRAME,
        })
        .fetch_add(1, Ordering::Relaxed);
        count_line(now);
        return (last_dx, last_dy);
    }
    let dx = RAW_DX.swap(0, Ordering::AcqRel).saturating_add(SCRIPT_DX.swap(0, Ordering::AcqRel));
    let dy = RAW_DY.swap(0, Ordering::AcqRel).saturating_add(SCRIPT_DY.swap(0, Ordering::AcqRel));
    *latch = (block, now, dx, dy, frame_ms);
    // Only a fresh drain moves Frame Warp's watermark (a second camera reuses the latch).
    if let Some(scale) = scale {
        larp_gpu::framewarp::mark_input_consumed(scale);
    }
    (dx, dy)
}

/// How a second camera's look shares the last hand-out's counts ([`same_tick`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shared {
    /// Within [`BLEND_US`] by the wall clock.
    Window,
    /// Later, but in the same frame by the engine clock (within [`BLEND_MAX_US`]).
    Frame,
}

/// Whether a look on `block` belongs to the same frame as the last hand-out
/// (on `last_block`, `elapsed_us` ago, at the engine clock `last_ms`): it then
/// gets the same counts. The same camera again never does; an engine clock of
/// `None` or 0 does not count as a frame.
fn same_tick(block: usize, last_block: usize, frame_ms: Option<u32>, last_ms: Option<u32>, elapsed_us: u64) -> Option<Shared> {
    if block == last_block || last_block == 0 || elapsed_us >= BLEND_MAX_US {
        return None;
    }
    if elapsed_us < BLEND_US {
        return Some(Shared::Window);
    }
    match (frame_ms, last_ms) {
        (Some(now), Some(last)) if now != 0 && now == last => Some(Shared::Frame),
        _ => None,
    }
}

/// The title's engine clock (ms), the same through one frame's update; None
/// before the hook is in (tests).
fn engine_ms() -> Option<u32> {
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the engine clock lies in the image's data (as `look_returned` reads it).
    (base != 0).then(|| unsafe { ((base + ENGINE_TIME_MS) as *const u32).read_unaligned() })
}

/// Every 30 s at most (and only when some were shared by the frame): how
/// many second-camera looks shared a frame's counts, by the 2.5 ms window and
/// by the engine clock alone.
fn count_line(now: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let last = LAST.load(Ordering::Relaxed);
    if now.saturating_sub(last) < 30_000_000 || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let (window, frame) = (SHARED_IN_WINDOW.swap(0, Ordering::Relaxed), SHARED_BY_FRAME.swap(0, Ordering::Relaxed));
    if frame > 0 {
        tracing::info!(
            within_2_5_ms = window,
            same_frame_later = frame,
            "mouse aiming: a second camera's look shared the frame's mouse counts (same_frame_later: split by the 2.5 ms window alone)"
        );
    }
}

fn drop_counts() {
    for c in [&RAW_DX, &RAW_DY, &SCRIPT_DX, &SCRIPT_DY] {
        c.store(0, Ordering::Relaxed);
    }
    larp_gpu::framewarp::discard_mouse();
}

/// Gives the mouse to a stick (`on`: the camera holds, [`take_stick_counts`] has the counts) or
/// back to the look. Called every poll; a change drops the counts not yet taken.
pub fn set_mouse_on_stick(on: bool) {
    if ON_STICK.swap(on, Ordering::Relaxed) != on {
        drop_counts();
        larp_gpu::framewarp::set_look_locked(on);
        tracing::debug!(on, "mouse aiming: the mouse moves a stick, the camera holds");
    }
}

/// Whether the mouse moves a stick now ([`set_mouse_on_stick`]).
pub fn mouse_on_stick() -> bool {
    ON_STICK.load(Ordering::Relaxed)
}

/// The mouse counts since the last call (raw input while captured, and a test script's), for the
/// stick the mouse moves now.
pub fn take_stick_counts() -> (i32, i32) {
    let dx = RAW_DX.swap(0, Ordering::AcqRel).saturating_add(SCRIPT_DX.swap(0, Ordering::AcqRel));
    let dy = RAW_DY.swap(0, Ordering::AcqRel).saturating_add(SCRIPT_DY.swap(0, Ordering::AcqRel));
    (dx, dy)
}

/// A test script's mouse motion (`LARP_MNK_SCRIPT`'s `move`): counts as raw input's, focus or not.
pub fn add_script_counts(dx: i32, dy: i32) {
    {
        // As raw input's, for Reflex 2 Frame Warp too (`raw_input`).
        let _drain = larp_gpu::framewarp::active().then(|| LATCH.lock().unwrap_or_else(|e| e.into_inner()));
        SCRIPT_DX.fetch_add(dx, Ordering::Relaxed);
        SCRIPT_DY.fetch_add(dy, Ordering::Relaxed);
        larp_gpu::framewarp::record_mouse_counts(dx, dy);
    }
    if (dx != 0 || dy != 0) && !ON_STICK.load(Ordering::Relaxed) {
        vehicle::note_mouse_motion();
    }
}

/// How long ago (ms) the title's look last ran; `None`: never (or no hook).
pub fn look_ran_ms_ago() -> Option<u64> {
    let at = LOOK_RAN_US.load(Ordering::Relaxed);
    (at != 0).then(|| now_us().saturating_sub(at) / 1000)
}

/// Whether the mouse is captured for the look now.
pub fn captured() -> bool {
    CAPTURED.load(Ordering::Relaxed)
}

/// Captures the mouse (`on`) for the look in `hwnd`, or lets it go: held in
/// the client area while captured. Called every poll; the counts gathered
/// while not captured are dropped.
pub fn set_captured(hwnd: *mut std::ffi::c_void, on: bool) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect};
    let was = CAPTURED.swap(on, Ordering::Relaxed);
    if !on {
        RAW_DX.store(0, Ordering::Relaxed);
        RAW_DY.store(0, Ordering::Relaxed);
        if was {
            // SAFETY: releases the clip.
            unsafe { ClipCursor(std::ptr::null()) };
        }
        return;
    }
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a window of this process; plain queries and a clip.
    unsafe {
        if GetClientRect(hwnd, &mut rect) == 0 {
            return;
        }
        let mut tl = POINT { x: rect.left, y: rect.top };
        let mut br = POINT { x: rect.right, y: rect.bottom };
        if ClientToScreen(hwnd, &mut tl) == 0 || ClientToScreen(hwnd, &mut br) == 0 || br.x - tl.x <= 4 || br.y - tl.y <= 4 {
            return;
        }
        let clip = RECT { left: tl.x + 1, top: tl.y + 1, right: br.x - 1, bottom: br.y - 1 };
        ClipCursor(&clip);
    }
}

/// A window message for the look: raw input registered for the window the
/// first time it sends one, and `WM_INPUT`'s counts gathered while
/// captured. Every message goes on to the window. With
/// `LARP_RAWINPUT_THREAD=1` the mouse's raw input goes to a thread of its own
/// instead ([`start_raw_thread`]), and the window's `WM_INPUT` is left alone.
pub fn window_message(hwnd: *mut std::ffi::c_void, message: u32, lparam: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_INPUT, WM_MOUSEMOVE};
    if !installed() || hwnd.is_null() {
        return;
    }
    // The window with the focus (the title's or the one shown in), on its
    // own thread; again only when the focus moves to another of ours.
    // SAFETY: a plain query.
    let foreground = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    if foreground == hwnd && RAW_WINDOW.swap(hwnd as usize, Ordering::Relaxed) != hwnd as usize {
        // The dedicated thread, tried once when switched on; the game window
        // where it is off or did not start.
        let thread = RAW_THREAD.load(Ordering::Acquire)
            || (raw_thread_wanted() && !RAW_THREAD_TRIED.swap(true, Ordering::Relaxed) && start_raw_thread());
        if !thread {
            register_raw(hwnd);
        }
    }
    if message == WM_INPUT && CAPTURED.load(Ordering::Relaxed) && !RAW_THREAD.load(Ordering::Acquire) {
        raw_input(lparam);
    }
    if message == WM_MOUSEMOVE && foreground == hwnd && CAPTURED.load(Ordering::Relaxed) && !RAW_THREAD.load(Ordering::Acquire) {
        take_raw_back(hwnd);
    }
}

/// Raw mouse input taken by an overlay in this process and not given back (one window has it at a
/// time) leaves the look dead for the rest of the run. Looked at once a second at most, and only
/// where the mouse moves over the captured game window: an overlay that is open keeps those
/// messages to itself, so nothing is taken from it. `LARP_RAW_MOUSE_BACK=0` leaves it out.
/// (VODKA 0.9.0 #4069's fault, a form of our own.)
fn take_raw_back(hwnd: *mut std::ffi::c_void) {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    use windows_sys::Win32::UI::Input::{GetRegisteredRawInputDevices, RAWINPUTDEVICE};
    static LOOKED_MS: AtomicU64 = AtomicU64::new(0);
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| !std::env::var("LARP_RAW_MOUSE_BACK").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false"))) {
        return;
    }
    // SAFETY: a plain query.
    let now = unsafe { GetTickCount64() };
    if now.saturating_sub(LOOKED_MS.load(Ordering::Relaxed)) < 1000 {
        return;
    }
    LOOKED_MS.store(now, Ordering::Relaxed);
    let empty = RAWINPUTDEVICE { usUsagePage: 0, usUsage: 0, dwFlags: 0, hwndTarget: std::ptr::null_mut() };
    let mut devices = [empty; 16];
    let mut n = devices.len() as u32;
    // SAFETY: a buffer of `n` entries. (More of them than that: an error, nothing done.)
    let got = unsafe { GetRegisteredRawInputDevices(devices.as_mut_ptr(), &mut n, size_of::<RAWINPUTDEVICE>() as u32) };
    if got == u32::MAX {
        return;
    }
    let ours = devices[..(got as usize).min(devices.len())]
        .iter()
        .map(|d| (d.usUsagePage, d.usUsage, d.hwndTarget as usize))
        .collect::<Vec<_>>();
    if raw_mouse_ours(&ours, hwnd as usize) {
        return;
    }
    tracing::info!("mouse aiming: raw mouse input went to another window of this process (an overlay's); taken back");
    register_raw(hwnd);
}

/// Whether the mouse's raw input (page 1, usage 2) comes to `hwnd`, by the process's registrations
/// (page, usage, window; window 0: the one with the focus).
fn raw_mouse_ours(devices: &[(u16, u16, usize)], hwnd: usize) -> bool {
    devices.iter().any(|&(page, usage, to)| (page, usage) == (1, 2) && (to == hwnd || to == 0))
}

/// `LARP_RAWINPUT_THREAD`: the mouse's raw input on a thread of its own when
/// `1`/`on`/`true`/`yes`; off by default (the game window's, as before).
fn raw_thread_wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| {
        std::env::var("LARP_RAWINPUT_THREAD")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

unsafe extern "system" fn raw_sink(hwnd: windows_sys::Win32::Foundation::HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_INPUT};
    if message == WM_INPUT && CAPTURED.load(Ordering::Relaxed) {
        raw_input(lparam);
    }
    // SAFETY: the default handling of our own window's message (for
    // `WM_INPUT`, the system's cleanup of the input).
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// The mouse's raw input on a thread of its own at the highest priority (a
/// message-only window, `RIDEV_INPUTSINK`), not behind the game window's
/// message loop, which runs once a frame: at 30-40 fps a 1000-8000 Hz mouse's
/// messages waited for it in bursts (ported from DelusionalWizard/Delusion
/// d81f6c1, LarpCeption d2f1ae8; here off unless `LARP_RAWINPUT_THREAD=1`).
/// The counts are gathered as before, only while captured; nothing in how they
/// are scaled or handed out changes. Whether it started.
fn start_raw_thread() -> bool {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_INPUTSINK, RegisterRawInputDevices};
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), &'static str>>(1);
    let spawned = std::thread::Builder::new().name("larp raw mouse".into()).spawn(move || {
        // SAFETY: a message-only window of ours on this thread, and its message loop.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            let instance = GetModuleHandleW(std::ptr::null());
            let class: Vec<u16> = "LarpRawMouse\0".encode_utf16().collect();
            let wc = wm::WNDCLASSW { lpfnWndProc: Some(raw_sink), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
            if wm::RegisterClassW(&wc) == 0 {
                let _ = tx.send(Err("its window class was refused"));
                return;
            }
            let hwnd = wm::CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                wm::HWND_MESSAGE,
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                let _ = tx.send(Err("its window was refused"));
                return;
            }
            let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
            if RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) == 0 {
                wm::DestroyWindow(hwnd);
                let _ = tx.send(Err("raw input was refused"));
                return;
            }
            RAW_THREAD.store(true, Ordering::Release);
            let _ = tx.send(Ok(()));
            let mut msg: wm::MSG = std::mem::zeroed();
            while wm::GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                wm::DispatchMessageW(&msg);
            }
            // The loop ended: back to the game window at its next focus.
            RAW_THREAD.store(false, Ordering::Release);
            RAW_WINDOW.store(0, Ordering::Relaxed);
        }
    });
    if spawned.is_err() {
        tracing::warn!("mouse aiming: raw input thread not spawned; on the game window");
        return false;
    }
    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok(Ok(())) => {
            tracing::info!("mouse aiming: raw mouse input on its own thread (LARP_RAWINPUT_THREAD=1)");
            true
        }
        Ok(Err(why)) => {
            tracing::warn!(why, "mouse aiming: raw input thread did not start; on the game window");
            false
        }
        Err(_) => {
            tracing::warn!("mouse aiming: raw input thread did not answer; on the game window");
            false
        }
    }
}

fn register_raw(hwnd: *mut std::ffi::c_void) {
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    // The mouse (generic desktop page, usage 2), its messages to `hwnd`.
    let rid = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: 0, hwndTarget: hwnd };
    // SAFETY: one device entry for a window of this process, on its thread.
    if unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), "mouse aiming: raw mouse input not registered");
    } else {
        tracing::info!("mouse aiming: raw mouse input registered on the game window");
    }
}

fn raw_input(lparam: isize) {
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
    };
    let mut buf = [0u64; 8];
    let mut size = size_of_val(&buf) as u32;
    // SAFETY: a buffer as large as a mouse's RAWINPUT (48 bytes on x64).
    let read = unsafe {
        GetRawInputData(lparam as HRAWINPUT, RID_INPUT, buf.as_mut_ptr().cast(), &mut size, size_of::<RAWINPUTHEADER>() as u32)
    };
    if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
        return;
    }
    // SAFETY: aligned, and at least the header was read.
    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    if raw.header.dwType != RIM_TYPEMOUSE {
        return;
    }
    // SAFETY: a mouse's input.
    let mouse = unsafe { &raw.data.mouse };
    // Relative motion only (a tablet's absolute positions are left out).
    if mouse.usFlags & MOUSE_MOVE_ABSOLUTE as u16 == 0 {
        {
            // While Reflex 2 Frame Warp is on, under the look's lock: what it
            // records stays in step with what the look drains (`take_delta`).
            let _drain = larp_gpu::framewarp::active().then(|| LATCH.lock().unwrap_or_else(|e| e.into_inner()));
            RAW_DX.fetch_add(mouse.lLastX, Ordering::Relaxed);
            RAW_DY.fetch_add(mouse.lLastY, Ordering::Relaxed);
            larp_gpu::framewarp::record_mouse_counts(mouse.lLastX, mouse.lLastY);
        }
        // A stick's motion is not the camera's (the driving camera's auto-centre).
        if (mouse.lLastX != 0 || mouse.lLastY != 0) && !ON_STICK.load(Ordering::Relaxed) {
            vehicle::note_mouse_motion();
        }
    }
}

/// Whether a HUD component of `hash` shows, in the HUD manager's sorted
/// table (`entries`, `count` 16-byte entries), as the title's
/// `0x1452295a0` judges it.
///
/// # Safety
/// `entries` points at `count` entries of the live table.
unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: inside the table (the caller).
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: pointers checked before each read.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl) || ((vtbl + 0x28) as *const u64).read_unaligned() != (base + HUD_STD_STATE_VFN) as u64 {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2 || ((comp + 0x38) as *const u16).read_unaligned() != 0 {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// The HUD manager's table: (entries, count), where it reads.
///
/// # Safety
/// `base` is the title's image of [`BUILD`].
unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    // SAFETY: the image's data (the caller), pointers checked.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// The weapon / equipment / radio wheel shows (and no pause or shop menu).
pub fn radial_wheel_active() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || map_active() {
        return false;
    }
    // SAFETY: `BASE` is set only for the image of [`BUILD`].
    unsafe {
        let byte = |rva: usize| *((base + rva) as *const u8);
        if byte(UI_FRONTEND_ACTIVE) != 0
            || byte(USER_PAUSE) != 0
            || byte(MENU_PAUSE) != 0
            || byte(SYS_PAUSE) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        let Some((entries, count)) = hud_table(base) else { return false };
        if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU) || hud_comp_visible(base, entries, count, HUD_SHOP_MENU) {
            return false;
        }
        hud_comp_visible(base, entries, count, HUD_QUICK_SELECT)
    }
}

/// Why the mouse is not the look's now, of the title's screens: frontend,
/// pause, no player yet, the pause or shop menu, a modal; `None` in the
/// world (the weapon wheel included).
pub fn menu_or_paused() -> Option<&'static str> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    if map_active() {
        return Some("map");
    }
    // SAFETY: `BASE` is set only for the image of [`BUILD`].
    unsafe { paused_at(base) }
}

/// As [`menu_or_paused`], also without the look hook (mouse and keyboard
/// off in `bindings.ini`, a pad's play): the title's own pause and menu
/// flags; the map only with the hook in. `None` for another build.
pub fn title_paused() -> Option<&'static str> {
    if installed() {
        return menu_or_paused();
    }
    let base = IMAGE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    // SAFETY: `IMAGE` is set only for the image of [`BUILD`].
    unsafe { paused_at(base) }
}

/// The title's pause and menu flags, read from its image at `base`.
///
/// # Safety
/// `base` is the mapped title image of [`BUILD`].
unsafe fn paused_at(base: usize) -> Option<&'static str> {
    // SAFETY: the caller's image.
    unsafe {
        let byte = |rva: usize| *((base + rva) as *const u8);
        if byte(UI_FRONTEND_ACTIVE) != 0 {
            return Some("frontend");
        }
        if byte(USER_PAUSE) != 0 {
            return Some("user_pause");
        }
        if byte(MENU_PAUSE) != 0 {
            return Some("menu_pause");
        }
        if byte(SYS_PAUSE) != 0 {
            return Some("sys_pause");
        }
        if ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0 {
            return Some("no_local_player");
        }
        if let Some((entries, count)) = hud_table(base) {
            if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU) {
                return Some("pause_menu");
            }
            if hud_comp_visible(base, entries, count, HUD_SHOP_MENU) {
                return Some("shop_menu");
            }
            if hud_comp_visible(base, entries, count, HUD_QUICK_SELECT) {
                return None;
            }
        }
        if ((base + EXTRA_PAUSE) as *const u32).read_unaligned() != 0 {
            return Some("extra_pause");
        }
        let modal = ((base + UI_MODAL_MGR) as *const u64).read_unaligned();
        if ptr_ok(modal) && ((modal + 0x14) as *const u32).read_unaligned() != 0 {
            return Some("modal");
        }
    }
    None
}

// ---- The map and the menus (Darner's map and fwui hooks) ----

const MAP_MGR: usize = 0x074f_c260;
const MAP_INPUT_HANDLER_VTABLE: usize = 0x061b_ae50;
const MAP_UPDATE_ENTRY: usize = 0x0232_2ea0;
const MAP_UPDATE_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const MAP_BIND_INPUT: usize = 0x0232_3df0;
const MAP_BIND_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40];
const MAP_UNBIND_INPUT: usize = 0x0232_2a20;
const MAP_UNBIND_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];
const MAP_UNBIND_CHECK: [u8; 10] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0x79, 0x48, 0x00];
const MAP_DTOR_ENTRY: usize = 0x0232_2dc0;
const MAP_DTOR_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];
const MAP_GET_CAM_SITE: usize = 0x0232_2ec3;
const MAP_GET_CAM_TARGET: usize = 0x0232_4020;
const MAP_CENTER_CURSOR_SITE: usize = 0x0232_3392;
const MAP_ADD_TARGET_DELTA: usize = 0x022d_aac0;
const MAP_ADD_TARGET_DELTA_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x60];
const MAP_ZOOM_STEP_PIVOT: usize = 0x022d_af20;
const MAP_ZOOM_STEP_PIVOT_PROLOGUE: [u8; 12] = [0x48, 0x83, 0xec, 0x28, 0x48, 0x83, 0xb9, 0xc0, 0x01, 0x00, 0x00, 0x00];
const MAP_SCREEN_NORM_TO_WORLD: usize = 0x022d_a8c0;
const MAP_SCREEN_NORM_TO_WORLD_PROLOGUE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce];
const MAP_SET_INTERIOR_MODE: usize = 0x022d_a980;
const MAP_SET_INTERIOR_MODE_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48];
const MAP_ON_DRAG_POST: usize = 0x022c_9be0;
const MAP_ON_DRAG_POST_PROLOGUE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x40, 0xc4, 0xe2, 0x79];
const MAP_SET_CURSOR_NORM: usize = 0x0232_46d0;
const MAP_SET_CURSOR_NORM_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50, 0xc5];
const MAP_INIT_CURSOR: usize = 0x0232_4060;
const MAP_INIT_CURSOR_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48, 0x48, 0x89];
const MAP_SET_CURSOR_ACTIVE: usize = 0x0232_40c0;
const MAP_SET_CURSOR_ACTIVE_PROLOGUE: [u8; 8] = [0x48, 0x81, 0xc1, 0x59, 0x01, 0x00, 0x00, 0x45];
const MAP_MARK_PANNED: usize = 0x0232_4120;
const MAP_MARK_PANNED_PROLOGUE: [u8; 8] = [0x38, 0x91, 0x5b, 0x01, 0x00, 0x00, 0x75, 0x01];
const MAP_MGR_RESET_IDLE: usize = 0x022d_dfc0;
const MAP_MGR_RESET_IDLE_PROLOGUE: [u8; 8] = [0xc7, 0x81, 0xb8, 0x04, 0x00, 0x00, 0x00, 0x00];
/// The map counts as open this long after its handler last updated.
const MAP_UPDATE_STALE_US: u64 = 250_000;
/// Map drag: Darner's default 2.5, at which the map follows the cursor 1:1.
const MAP_DRAG_SENS: f32 = 2.5;

const UI_SCREENS_LOOP: usize = 0x022b_f310;
const UI_SCREENS_LOOP_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20];
const FWUI_GET_BOUNDS: usize = 0x0108_abf0;
const FWUI_GET_BOUNDS_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48];
const FWUI_IS_FOCUSABLE_1: usize = 0x0232_f250;
const FWUI_IS_FOCUSABLE_1_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_IS_FOCUSABLE_2: usize = 0x02a2_95f0;
const FWUI_IS_FOCUSABLE_2_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_DYN_LIST_WIDGET: usize = 0x008e_84e0;
const FWUI_DYN_LIST_WIDGET_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_LIST_ITEM_ID0: usize = 0x02a2_bc50;
const FWUI_LIST_ITEM_ID0_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6];
const FWUI_CTRL_PROCESS_FOCUS: usize = 0x0232_e580;
const FWUI_CTRL_PROCESS_FOCUS_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57];
const FWUI_CTRL_SET_TARGET: usize = 0x0232_f300;
const FWUI_CTRL_SET_TARGET_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const FWUI_MGR_PROCESS_FOCUS: usize = 0x02a2_8670;
const FWUI_MGR_PROCESS_FOCUS_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
const FWUI_MGR_SET_TARGET: usize = 0x02a2_8820;
const FWUI_MGR_SET_TARGET_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57];

static MAP_CAM_AFTER: AtomicUsize = AtomicUsize::new(0);
static LIVE_MAP_HANDLER: AtomicUsize = AtomicUsize::new(0);
static LIVE_MAP_CAM: AtomicUsize = AtomicUsize::new(0);
static LAST_MAP_UPDATE_US: AtomicU64 = AtomicU64::new(0);
static MAP_HOOKED: AtomicBool = AtomicBool::new(false);
static MAP_ZOOM_HOOKED: AtomicBool = AtomicBool::new(false);
static MAP_HELPERS_OK: AtomicBool = AtomicBool::new(false);
static MAP_RAYCAST_OK: AtomicBool = AtomicBool::new(false);
static LOGGED_MAP: AtomicBool = AtomicBool::new(false);
/// The menus' and the map's mouse is on (`MenuMouse`, its hooks tried).
static MENUS_ON: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Active `get_map_cam` calls from the map's update on this thread: the real return.
    static MAP_CAM_CALLS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

use crate::modules::gameinput::menumouse::{self as mm, UiMode};

/// What the mouse is for now: the map, a menu, or the world (also with F10
/// open, without the hooks, or while a script plays the pad).
pub fn ui_mode() -> UiMode {
    if !MENUS_ON.load(Ordering::Relaxed)
        || crate::modules::gameinput::f10_open()
        || crate::modules::gameinput::script_playing()
    {
        return UiMode::None;
    }
    if map_active() {
        return UiMode::Map;
    }
    if menu_or_paused().is_some() { UiMode::Menu } else { UiMode::None }
}

/// The wheel zooms the map about the cursor (else the triggers zoom it).
pub fn map_zoom_hooked() -> bool {
    MAP_ZOOM_HOOKED.load(Ordering::Relaxed)
}

fn image_bytes(base: usize, rva: usize, n: usize) -> &'static [u8] {
    // SAFETY: inside the image of [`BUILD`] (its offsets).
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct Vec4([f32; 4]);

#[repr(C)]
struct HitTarget {
    widget: u64,
    slot_idx: i32,
    sub_idx: i32,
    item_id0: i32,
    item_id1: i32,
}

impl HitTarget {
    fn widget(widget: u64) -> Self {
        Self { widget, slot_idx: -1, sub_idx: -1, item_id0: -1, item_id1: -1 }
    }
}

unsafe fn widget_from_holder(holder: u64) -> Option<u64> {
    if !ptr_ok(holder) {
        return None;
    }
    // SAFETY: a widget holder (`0x14530dc70` reads `+0x10`).
    let w = unsafe { ((holder + 0x10) as *const u64).read_unaligned() };
    ptr_ok(w).then_some(w)
}

unsafe fn widget_visible(w: u64) -> bool {
    if !ptr_ok(w) {
        return false;
    }
    // SAFETY: an `fwuiWidget`; as `0x14530e200` reads its visibility.
    unsafe {
        ptr_ok((w as *const u64).read_unaligned())
            && ((w + 0x148) as *const u32).read_unaligned() & 0x400 == 0
            && ((w + 0x153) as *const u8).read() == 1
            && ((w + 0x155) as *const u8).read() == 1
    }
}

unsafe fn map_handler_bound(base: usize, handler: u64) -> bool {
    if base == 0 || !ptr_ok(handler) {
        return false;
    }
    // SAFETY: checked pointer; the handler's vtable, its behaviour active
    // (`+0x3c`) and its input bound (`+0x48`).
    unsafe {
        (handler as *const u64).read_unaligned() == (base + MAP_INPUT_HANDLER_VTABLE) as u64
            && ((handler + 0x3c) as *const u8).read() != 0
            && ptr_ok(((handler + 0x48) as *const u64).read_unaligned())
    }
}

unsafe fn map_active_at(base: usize, handler: u64, cam: u64, recent: bool) -> bool {
    // SAFETY: the handler checked first; the camera a visible widget with a viewport.
    unsafe {
        if !recent || !map_handler_bound(base, handler) {
            return false;
        }
        let cam = if ptr_ok(cam) && cam & 0x0f == 0 {
            cam
        } else {
            match widget_from_holder(((handler + 0x30) as *const u64).read_unaligned()) {
                Some(c) => c,
                None => return false,
            }
        };
        widget_visible(cam) && ptr_ok(((cam + 0x1c0) as *const u64).read_unaligned())
    }
}

/// The title's map is open and updating.
pub fn map_active() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !MAP_HOOKED.load(Ordering::Relaxed) {
        return false;
    }
    let last = LAST_MAP_UPDATE_US.load(Ordering::Acquire);
    let recent = last != 0 && now_us().saturating_sub(last) <= MAP_UPDATE_STALE_US;
    // SAFETY: the image of [`BUILD`].
    unsafe {
        map_active_at(
            base,
            LIVE_MAP_HANDLER.load(Ordering::Acquire) as u64,
            LIVE_MAP_CAM.load(Ordering::Acquire) as u64,
            recent,
        )
    }
}

fn forget_map() {
    LIVE_MAP_HANDLER.store(0, Ordering::Release);
    LIVE_MAP_CAM.store(0, Ordering::Release);
    LAST_MAP_UPDATE_US.store(0, Ordering::Release);
    mm::set_map_cursor_active(false);
}

unsafe extern "C" fn map_update_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let handler = unsafe { (*regs).rcx };
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: checked pointers.
    unsafe {
        if base == 0
            || !ptr_ok(handler)
            || (handler as *const u64).read_unaligned() != (base + MAP_INPUT_HANDLER_VTABLE) as u64
        {
            return;
        }
        if map_handler_bound(base, handler) {
            LIVE_MAP_HANDLER.store(handler as usize, Ordering::Release);
            LAST_MAP_UPDATE_US.store(now_us().max(1), Ordering::Release);
        } else if LIVE_MAP_HANDLER.load(Ordering::Relaxed) == handler as usize {
            forget_map();
        }
    }
}

unsafe extern "C" fn map_bind_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let handler = unsafe { (*regs).rcx };
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: checked pointers.
    unsafe {
        if !map_handler_bound(base, handler) {
            return;
        }
        LIVE_MAP_HANDLER.store(handler as usize, Ordering::Release);
        LAST_MAP_UPDATE_US.store(now_us().max(1), Ordering::Release);
        if let Some(cam) = widget_from_holder(((handler + 0x30) as *const u64).read_unaligned())
            && cam & 0x0f == 0
        {
            LIVE_MAP_CAM.store(cam as usize, Ordering::Release);
        }
    }
}

unsafe extern "C" fn map_unbound(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let handler = unsafe { (*regs).rcx as usize };
    if handler != 0 && LIVE_MAP_HANDLER.load(Ordering::Acquire) == handler {
        forget_map();
    }
}

/// The map re-centres its cursor (`call MAP_SET_CURSOR_NORM` at
/// `0x142323392`): to the mouse's, while the mouse has the map.
unsafe extern "C" fn map_center_cursor_before(regs: *mut Regs) {
    if ui_mode() != UiMode::Map || !mm::map_cursor_active() {
        return;
    }
    // SAFETY: `callhook`'s saved registers.
    let regs = unsafe { &*regs };
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(regs.rcx) || !ptr_ok(regs.rdx) {
        return;
    }
    // SAFETY: `rdx` the call's cursor buffer (`[f32; 4]` on its stack).
    unsafe {
        (regs.rdx as *mut [f32; 2]).write_unaligned(mm::cursor_norm());
        if MAP_HELPERS_OK.load(Ordering::Relaxed) && ((regs.rcx + 0x159) as *const u8).read() == 0 {
            let set_active: unsafe extern "C" fn(u64, u8) = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
            set_active(regs.rcx, 1);
        }
    }
}

unsafe extern "C" fn map_get_cam_before(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers and return slot.
    let regs = unsafe { &mut *regs };
    MAP_CAM_CALLS.with(|c| c.borrow_mut().push(regs.ret));
    regs.ret = MAP_CAM_AFTER.load(Ordering::Relaxed) as u64;
}

unsafe fn ensure_map_cursor(base: usize, handler: u64) {
    if !MAP_HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: a live handler on the map's thread; as `0x1423237a6` starts its cursor.
    unsafe {
        if ((handler + 0x159) as *const u8).read() == 0 {
            let init: unsafe extern "C" fn(u64) = std::mem::transmute(base + MAP_INIT_CURSOR);
            let set_active: unsafe extern "C" fn(u64, u8) = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
            init(handler);
            set_active(handler, 1);
        }
    }
}

unsafe fn after_pan_or_zoom(base: usize, handler: u64, cam: u64) {
    if !MAP_HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: live handler and camera; the helpers' prologues checked.
    unsafe {
        ((cam + 0x48b) as *mut u8).write(2);
        let on_drag_post: unsafe extern "C" fn(u64) = std::mem::transmute(base + MAP_ON_DRAG_POST);
        on_drag_post(cam);
        let mgr = ((base + MAP_MGR) as *const u64).read_unaligned();
        if ptr_ok(mgr) {
            let reset_idle: unsafe extern "C" fn(u64) = std::mem::transmute(base + MAP_MGR_RESET_IDLE);
            reset_idle(mgr);
        }
        let mark_panned: unsafe extern "C" fn(u64, u8) = std::mem::transmute(base + MAP_MARK_PANNED);
        mark_panned(handler, 1);
    }
}

unsafe fn cancel_pan_lerp(cam: u64) {
    // SAFETY: a live camera.
    unsafe {
        if ((cam + 0x350) as *const u32).read_unaligned() != 0 {
            ((cam + 0x350) as *mut u32).write_unaligned(0);
            ((cam + 0x478) as *mut u32).write_unaligned(0);
        }
    }
}

/// A drag as the world's motion under the cursor: both cursor points cast
/// onto the map's plane.
unsafe fn drag_world_delta(base: usize, cam: u64, step: mm::DragStep) -> Option<[f32; 2]> {
    if !MAP_RAYCAST_OK.load(Ordering::Relaxed) || step.prev_norm == step.cur_norm {
        return None;
    }
    let safe = |p: [f32; 2]| (0.02..=0.98).contains(&p[0]) && (0.12..=0.98).contains(&p[1]);
    let (a, b) = if safe(step.prev_norm) && safe(step.cur_norm) {
        (step.prev_norm, step.cur_norm)
    } else {
        let dx = (step.cur_norm[0] - step.prev_norm[0]).clamp(-0.8, 0.8);
        let dy = (step.cur_norm[1] - step.prev_norm[1]).clamp(-0.7, 0.7);
        ([0.5 - 0.5 * dx, 0.5 - 0.5 * dy], [0.5 + 0.5 * dx, 0.5 + 0.5 * dy])
    };
    // SAFETY: a live camera; the cast's prologue checked.
    unsafe {
        let viewport = ((cam + 0x1c0) as *const u64).read_unaligned();
        let plane = ((cam + 0x308) as *const f32).read_unaligned();
        if !ptr_ok(viewport) || !plane.is_finite() {
            return None;
        }
        let to_world: unsafe extern "C" fn(u64, *const [f32; 4], f32, *mut [f32; 4]) -> u8 =
            std::mem::transmute(base + MAP_SCREEN_NORM_TO_WORLD);
        let (pa, pb) = (Vec4([a[0], a[1], 0.0, 0.0]), Vec4([b[0], b[1], 0.0, 0.0]));
        let (mut wa, mut wb) = (Vec4([f32::NAN; 4]), Vec4([f32::NAN; 4]));
        if to_world(viewport, &pa.0, plane, &mut wa.0) == 0 || to_world(viewport, &pb.0, plane, &mut wb.0) == 0 {
            return None;
        }
        let k = MAP_DRAG_SENS / 2.5;
        let (dx, dy) = ((wa.0[0] - wb.0[0]) * k, (wa.0[1] - wb.0[1]) * k);
        (dx.is_finite() && dy.is_finite() && (dx != 0.0 || dy != 0.0) && dx.hypot(dy) <= 8_000.0).then_some([dx, dy])
    }
}

/// Without the cast: pixels rotated by the map's heading over its zoom.
fn drag_pixels_delta(dx: i32, dy: i32, heading_deg: f32, zoom: f32) -> [f32; 2] {
    let (u, v) = (-(dx as f32), dy as f32);
    let zoom = if zoom.is_finite() && zoom > 0.05 { zoom } else { 1.0 };
    let (s, c) = if heading_deg.is_finite() { heading_deg.to_radians().sin_cos() } else { (0.0, 1.0) };
    let k = MAP_DRAG_SENS / zoom;
    [(u * c + v * s) * k, (v * c - u * s) * k]
}

unsafe extern "C" fn map_cam_returned(rax: u64, slot: *mut u64) {
    let Some(ret) = MAP_CAM_CALLS.with(|c| c.borrow_mut().pop()) else {
        std::process::abort();
    };
    // SAFETY: the stub's return-address slot.
    unsafe { *slot = ret };
    let base = BASE.load(Ordering::Acquire);
    let handler = LIVE_MAP_HANDLER.load(Ordering::Acquire) as u64;
    let cam = rax;
    // SAFETY: pointers checked before the map's state is read.
    if base == 0 || !ptr_ok(cam) || cam & 0x0f != 0 || !unsafe { map_active_at(base, handler, cam, true) } {
        let _ = (mm::take_drag(), mm::take_zoom_wheel());
        return;
    }
    LIVE_MAP_CAM.store(cam as usize, Ordering::Release);
    LAST_MAP_UPDATE_US.store(now_us().max(1), Ordering::Release);
    if !LOGGED_MAP.swap(true, Ordering::Relaxed) {
        tracing::info!("menu mouse: the map is open, its cursor follows the mouse");
    }
    if ui_mode() != UiMode::Map {
        let _ = (mm::take_drag(), mm::take_zoom_wheel());
        return;
    }
    // Opening: what is queued waits.
    // SAFETY: a live camera.
    if unsafe { ((cam + 0x450) as *const u32).read_unaligned() } != 0 {
        return;
    }
    let drag = mm::take_drag();
    let wheel = mm::take_zoom_wheel();
    let follow = mm::map_cursor_active();
    if !follow && drag.is_none() && wheel == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: handler and camera live on this, the map's, thread; every
        // function called had its prologue checked at install.
        unsafe {
            if follow && MAP_HELPERS_OK.load(Ordering::Relaxed) {
                ensure_map_cursor(base, handler);
                // Not locked onto a blip or pulled toward one while the mouse points.
                ((cam + 0x48b) as *mut u8).write(2);
                let norm = mm::cursor_norm();
                let set_norm: unsafe extern "C" fn(u64, *const [f32; 2]) =
                    std::mem::transmute(base + MAP_SET_CURSOR_NORM);
                let set_active: unsafe extern "C" fn(u64, u8) = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
                set_norm(handler, &norm);
                set_active(handler, 1);
            }
            if let Some(step) = drag {
                ensure_map_cursor(base, handler);
                cancel_pan_lerp(cam);
                let delta = drag_world_delta(base, cam, step).unwrap_or_else(|| {
                    let heading = ((cam + 0x238) as *const f32).read_unaligned();
                    let zoom = ((cam + 0x314) as *const f32).read_unaligned();
                    drag_pixels_delta(step.dx_px, step.dy_px, heading, zoom)
                });
                if delta.iter().all(|d| d.is_finite()) && delta != [0.0, 0.0] {
                    let d = Vec4([delta[0], delta[1], 0.0, 0.0]);
                    let add: unsafe extern "C" fn(u64, *const [f32; 4]) -> u8 =
                        std::mem::transmute(base + MAP_ADD_TARGET_DELTA);
                    let _ = add(cam, &d.0);
                    after_pan_or_zoom(base, handler, cam);
                }
            }
            if wheel != 0 && MAP_ZOOM_HOOKED.load(Ordering::Relaxed) {
                ensure_map_cursor(base, handler);
                cancel_pan_lerp(cam);
                if ((cam + 0x3cc) as *const u8).read() != 0 {
                    // An interior's map: out of it on a wheel down (unless the title locks it).
                    let mgr = ((base + MAP_MGR) as *const u64).read_unaligned();
                    let locked = ptr_ok(mgr) && ((mgr + 0x486) as *const u8).read() != 0;
                    if wheel < 0 && !locked && MAP_HELPERS_OK.load(Ordering::Relaxed) {
                        let set_interior: unsafe extern "C" fn(u64, u8, u8) =
                            std::mem::transmute(base + MAP_SET_INTERIOR_MODE);
                        let set_active: unsafe extern "C" fn(u64, u8) =
                            std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
                        set_interior(cam, 0, 1);
                        set_active(handler, 1);
                        after_pan_or_zoom(base, handler, cam);
                    }
                } else {
                    let factor = 1.24_f32.powf((wheel as f32 / 120.0).clamp(-12.0, 12.0));
                    if factor.is_finite() && factor > 0.0 {
                        let [x, y] = mm::cursor_norm();
                        let pivot = Vec4([x, y, 0.0, 0.0]);
                        let zoom: unsafe extern "C" fn(u64, f32, *const [f32; 4]) -> u8 =
                            std::mem::transmute(base + MAP_ZOOM_STEP_PIVOT);
                        let _ = zoom(cam, factor, &pivot.0);
                        after_pan_or_zoom(base, handler, cam);
                    }
                }
            }
        }
    });
}

unsafe fn focus_input_active(node: u64) -> bool {
    // SAFETY: checked pointers; as `0x14232f2f0`.
    unsafe {
        ptr_ok(node) && {
            let p = ((node + 0x48) as *const u64).read_unaligned();
            ptr_ok(p) && ((p + 0x20) as *const u8).read() != 0
        }
    }
}

unsafe fn top_root_widget(mut w: u64) -> u64 {
    for _ in 0..16 {
        // SAFETY: checked pointers; the parent at `+0x70`.
        let parent = unsafe { ((w + 0x70) as *const u64).read_unaligned() };
        if !ptr_ok(parent) || parent == w {
            break;
        }
        w = parent;
    }
    w
}

unsafe fn widget_bounds(base: usize, w: u64) -> Option<[f32; 4]> {
    let mut rect = Vec4::default();
    // SAFETY: a live widget; the prologue checked.
    unsafe {
        let get: unsafe extern "C" fn(u64, *mut [f32; 4]) = std::mem::transmute(base + FWUI_GET_BOUNDS);
        get(w, &mut rect.0);
    }
    (rect.0.iter().all(|v| v.is_finite()) && rect.0[2] > 1e-4 && rect.0[3] > 1e-4).then_some(rect.0)
}

/// The area of `rect` (x, y, w, h) if it holds the point.
fn rect_area_at(rect: [f32; 4], px: f32, py: f32) -> Option<f32> {
    let [x, y, w, h] = rect;
    const EPS: f32 = 0.001;
    (w > 0.0 && h > 0.0 && px >= x - EPS && px <= x + w + EPS && py >= y - EPS && py <= y + h + EPS)
        .then_some(w * h)
}

#[derive(Clone, Copy)]
enum Hover {
    /// A focus controller's (`mgr == false`) or a focus manager's widget.
    Widget { mgr: bool, root: u64, widget: u64 },
    /// An item of a list.
    ListItem { mgr: bool, root: u64, list: u64, list_widget: u64, id0: i32 },
}

/// The smallest under the cursor wins.
fn consider(best: &mut Option<(f32, Hover)>, area: f32, hover: Hover) {
    if area > 0.0 && best.is_none_or(|(a, _)| area < a) {
        *best = Some((area, hover));
    }
}

unsafe fn hovered_list_item(base: usize, root: u64, px: f32, py: f32, depth: usize) -> Option<(i32, f32)> {
    // SAFETY: live widgets; the prologues checked.
    unsafe {
        if depth > 5 || !widget_visible(root) {
            return None;
        }
        let count = ((root + 0x16c) as *const i32).read_unaligned();
        let children = ((root + 0x170) as *const u64).read_unaligned();
        if !(1..=512).contains(&count) || !ptr_ok(children) {
            return None;
        }
        let dyn_list: unsafe extern "C" fn(u64) -> u64 = std::mem::transmute(base + FWUI_DYN_LIST_WIDGET);
        let item_id0: unsafe extern "C" fn(u64, i32) -> i32 = std::mem::transmute(base + FWUI_LIST_ITEM_ID0);
        let is_list = dyn_list(root) != 0;
        let mut best: Option<(i32, f32)> = None;
        for i in 0..count as usize {
            let child = ((children + (i * 8) as u64) as *const u64).read_unaligned();
            if !widget_visible(child) {
                continue;
            }
            if let Some((id, area)) = hovered_list_item(base, child, px, py, depth + 1)
                && best.is_none_or(|(_, a)| area < a)
            {
                best = Some((id, area));
            }
            if is_list
                && let Some(bounds) = widget_bounds(base, child)
                && let Some(area) = rect_area_at(bounds, px, py)
                && best.is_none_or(|(_, a)| area < a)
            {
                let id = item_id0(root, i as i32);
                if id != -1 {
                    best = Some((id, area));
                }
            }
        }
        best
    }
}

/// Walks a focus controller's (`mgr == false`) or a sibling focus
/// manager's tree for what is under the cursor; their layouts differ by a
/// few offsets.
#[allow(clippy::too_many_arguments)]
unsafe fn walk_focus(
    base: usize,
    mgr: bool,
    root: u64,
    node: u64,
    px: f32,
    py: f32,
    depth: usize,
    best: &mut Option<(f32, Hover)>,
) {
    let (children_at, count_at, list_at, focusable) =
        if mgr { (0x58, 0x60, 0x198, base + FWUI_IS_FOCUSABLE_2) } else { (0x60, 0x68, 0x1a8, base + FWUI_IS_FOCUSABLE_1) };
    // SAFETY: live focus nodes (checked as they are reached); prologues checked.
    unsafe {
        if depth > 6 || !focus_input_active(node) {
            return;
        }
        let focusable: unsafe extern "C" fn(u64) -> u8 = std::mem::transmute(focusable);
        let count = ((node + count_at) as *const u16).read_unaligned() as usize;
        let children = ((node + children_at) as *const u64).read_unaligned();
        if (1..=256).contains(&count) && ptr_ok(children) {
            for i in 0..count {
                let child = ((children + (i * 8) as u64) as *const u64).read_unaligned();
                if !focus_input_active(child) {
                    continue;
                }
                let Some(w) = widget_from_holder(((child + 0x30) as *const u64).read_unaligned()) else { continue };
                if !widget_visible(w) {
                    continue;
                }
                let sub = ((child + count_at) as *const u16).read_unaligned();
                if sub > 0 {
                    walk_focus(base, mgr, root, child, px, py, depth + 1, best);
                }
                if focusable(child) == 0 {
                    continue;
                }
                if ((child + list_at) as *const u32).read_unaligned() != 0 {
                    if let Some((id0, area)) = hovered_list_item(base, w, px, py, 0) {
                        consider(best, area, Hover::ListItem { mgr, root, list: child, list_widget: w, id0 });
                    }
                } else if sub == 0
                    && let Some(bounds) = widget_bounds(base, w)
                    && let Some(area) = rect_area_at(bounds, px, py)
                {
                    consider(best, area, Hover::Widget { mgr, root, widget: w });
                }
            }
        } else if ((node + list_at) as *const u32).read_unaligned() != 0
            && focusable(node) != 0
            && let Some(w) = widget_from_holder(((node + 0x30) as *const u64).read_unaligned())
            && let Some((id0, area)) = hovered_list_item(base, w, px, py, 0)
        {
            consider(best, area, Hover::ListItem { mgr, root, list: node, list_widget: w, id0 });
        }
    }
}

/// The title's screens take their focus (`0x1422bf310`, `ecx` the count,
/// `rdx` the screens): first, what the cursor moved onto is selected.
unsafe extern "C" fn ui_screens_before(regs: *mut Regs) {
    if ui_mode() != UiMode::Menu {
        return;
    }
    let Some([nx, ny]) = mm::take_hover_if_moved() else { return };
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: `callhook`'s saved registers.
    let regs = unsafe { &*regs };
    let count = regs.rcx as u32 as usize;
    let screens = regs.rdx;
    if base == 0 || !(1..=64).contains(&count) || !ptr_ok(screens) {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the screens' live focus objects, checked as read; every
        // function called had its prologue checked at install.
        unsafe {
            let mut best = None;
            for i in 0..count {
                let wrapper = ((screens + (i * 8) as u64) as *const u64).read_unaligned();
                if !ptr_ok(wrapper) {
                    continue;
                }
                let kind = ((wrapper + 8) as *const u8).read();
                let obj = (wrapper as *const u64).read_unaligned();
                if kind > 1 || !focus_input_active(obj) {
                    continue;
                }
                let Some(root_w) = widget_from_holder(((obj + 0x30) as *const u64).read_unaligned()) else {
                    continue;
                };
                if !widget_visible(root_w) {
                    continue;
                }
                let (px, py) = match widget_bounds(base, top_root_widget(root_w)) {
                    Some([rx, ry, rw, rh]) => (rx + nx * rw, ry + ny * rh),
                    None => (nx, ny),
                };
                walk_focus(base, kind == 1, obj, obj, px, py, 0, &mut best);
            }
            let Some((_, hover)) = best else { return };
            let set_target = |mgr: bool, root: u64, widget: u64| {
                let (at, how) = if mgr { (FWUI_MGR_SET_TARGET, 2) } else { (FWUI_CTRL_SET_TARGET, 3) };
                let f: unsafe extern "C" fn(u64, *const HitTarget, u32) = std::mem::transmute(base + at);
                let target = HitTarget::widget(widget);
                f(root, &target, how);
            };
            match hover {
                Hover::Widget { mgr, root, widget } => set_target(mgr, root, widget),
                Hover::ListItem { mgr, root, list, list_widget, id0 } => {
                    if list != root {
                        set_target(mgr, root, list_widget);
                    }
                    let (current, wanted, how, process) =
                        if mgr { (0x190, 0x178, 2, FWUI_MGR_PROCESS_FOCUS) } else { (0x19c, 0x180, 3, FWUI_CTRL_PROCESS_FOCUS) };
                    if ((list + current) as *const i32).read_unaligned() != id0 {
                        ((list + wanted) as *mut u32).write_unaligned(id0 as u32);
                        ((list + wanted + 4) as *mut u32).write_unaligned(u32::MAX);
                        let f: unsafe extern "C" fn(u64, u32, u8) = std::mem::transmute(base + process);
                        f(list, how, 1);
                    }
                }
            }
        }
    });
}

/// The map's and the menus' hooks, after the look's.
///
/// # Safety
/// As [`install`].
unsafe fn install_menus(base: usize) {
    MENUS_ON.store(true, Ordering::Release);
    let same = |rva: usize, bytes: &[u8]| image_bytes(base, rva, bytes.len()) == bytes;
    // SAFETY (each hook below): the image of [`BUILD`] before the title
    // runs; each entry's prologue (or call site's target) is compared first.
    match unsafe { callhook::hook_entry(base + MAP_UPDATE_ENTRY, &MAP_UPDATE_PROLOGUE, map_update_entered) } {
        Ok(()) => {
            let bind = unsafe { callhook::hook_entry(base + MAP_BIND_INPUT, &MAP_BIND_PROLOGUE, map_bind_entered) };
            let unbind = if same(MAP_UNBIND_INPUT, &MAP_UNBIND_CHECK) {
                unsafe { callhook::hook_entry(base + MAP_UNBIND_INPUT, &MAP_UNBIND_PROLOGUE, map_unbound) }
            } else {
                Ok(())
            };
            let dtor = unsafe { callhook::hook_entry(base + MAP_DTOR_ENTRY, &MAP_DTOR_PROLOGUE, map_unbound) };
            if let Err(e) = bind.and(unbind).and(dtor) {
                tracing::warn!("menu mouse: a map hook is not in ({e}); the map may keep the mouse a moment longer");
            }
            MAP_HOOKED.store(true, Ordering::Release);
        }
        Err(e) => tracing::warn!("menu mouse: no map (its update is not the code expected: {e})"),
    }
    if MAP_HOOKED.load(Ordering::Relaxed) && same(MAP_ADD_TARGET_DELTA, &MAP_ADD_TARGET_DELTA_PROLOGUE) {
        match callhook::after_stub(map_cam_returned) {
            Ok(stub) => {
                MAP_CAM_AFTER.store(stub, Ordering::Relaxed);
                match unsafe {
                    callhook::redirect_call(base + MAP_GET_CAM_SITE, base + MAP_GET_CAM_TARGET, map_get_cam_before)
                } {
                    Ok(()) => {
                        MAP_ZOOM_HOOKED
                            .store(same(MAP_ZOOM_STEP_PIVOT, &MAP_ZOOM_STEP_PIVOT_PROLOGUE), Ordering::Release);
                        MAP_RAYCAST_OK.store(
                            same(MAP_SCREEN_NORM_TO_WORLD, &MAP_SCREEN_NORM_TO_WORLD_PROLOGUE),
                            Ordering::Release,
                        );
                        let helpers = same(MAP_SET_INTERIOR_MODE, &MAP_SET_INTERIOR_MODE_PROLOGUE)
                            && same(MAP_ON_DRAG_POST, &MAP_ON_DRAG_POST_PROLOGUE)
                            && same(MAP_SET_CURSOR_NORM, &MAP_SET_CURSOR_NORM_PROLOGUE)
                            && same(MAP_INIT_CURSOR, &MAP_INIT_CURSOR_PROLOGUE)
                            && same(MAP_SET_CURSOR_ACTIVE, &MAP_SET_CURSOR_ACTIVE_PROLOGUE)
                            && same(MAP_MARK_PANNED, &MAP_MARK_PANNED_PROLOGUE)
                            && same(MAP_MGR_RESET_IDLE, &MAP_MGR_RESET_IDLE_PROLOGUE);
                        MAP_HELPERS_OK.store(helpers, Ordering::Release);
                        if helpers
                            && let Err(e) = unsafe {
                                callhook::redirect_call(
                                    base + MAP_CENTER_CURSOR_SITE,
                                    base + MAP_SET_CURSOR_NORM,
                                    map_center_cursor_before,
                                )
                            }
                        {
                            tracing::warn!("menu mouse: the map's cursor re-centring is not hooked ({e})");
                        }
                        tracing::info!(
                            zoom = map_zoom_hooked(),
                            raycast = MAP_RAYCAST_OK.load(Ordering::Relaxed),
                            helpers,
                            "menu mouse: map cursor, drag and wheel zoom hooked"
                        );
                    }
                    Err(e) => tracing::warn!("menu mouse: no map drag (its call is not the code expected: {e})"),
                }
            }
            Err(e) => tracing::warn!("menu mouse: no map drag (no return stub: {e})"),
        }
    }
    let fwui = same(FWUI_GET_BOUNDS, &FWUI_GET_BOUNDS_PROLOGUE)
        && same(FWUI_IS_FOCUSABLE_1, &FWUI_IS_FOCUSABLE_1_PROLOGUE)
        && same(FWUI_IS_FOCUSABLE_2, &FWUI_IS_FOCUSABLE_2_PROLOGUE)
        && same(FWUI_DYN_LIST_WIDGET, &FWUI_DYN_LIST_WIDGET_PROLOGUE)
        && same(FWUI_LIST_ITEM_ID0, &FWUI_LIST_ITEM_ID0_PROLOGUE)
        && same(FWUI_CTRL_PROCESS_FOCUS, &FWUI_CTRL_PROCESS_FOCUS_PROLOGUE)
        && same(FWUI_CTRL_SET_TARGET, &FWUI_CTRL_SET_TARGET_PROLOGUE)
        && same(FWUI_MGR_PROCESS_FOCUS, &FWUI_MGR_PROCESS_FOCUS_PROLOGUE)
        && same(FWUI_MGR_SET_TARGET, &FWUI_MGR_SET_TARGET_PROLOGUE);
    if !fwui {
        tracing::warn!("menu mouse: no hover-to-select (the menus' code is not as expected)");
    } else {
        match unsafe { callhook::hook_entry(base + UI_SCREENS_LOOP, &UI_SCREENS_LOOP_PROLOGUE, ui_screens_before) } {
            Ok(()) => tracing::info!("menu mouse: hover-to-select on the title's menus hooked"),
            Err(e) => tracing::warn!("menu mouse: no hover-to-select ({e})"),
        }
    }
}

#[cfg(test)]
mod swipe_tests {
    //! Adapted from DelusionalWizard/Delusion d81f6c1 (LarpCeption d2f1ae8).
    use super::{BLEND_MAX_US, BLEND_US, STALE_US, Shared, raw_mouse_ours, same_tick};

    #[test]
    fn the_mouse_is_ours_on_the_game_window_or_the_focus_one() {
        assert!(raw_mouse_ours(&[(1, 6, 9), (1, 2, 7)], 7));
        assert!(raw_mouse_ours(&[(1, 2, 0)], 7));
        assert!(!raw_mouse_ours(&[(1, 2, 9), (1, 6, 7)], 7));
        assert!(!raw_mouse_ours(&[], 7));
    }

    #[test]
    fn a_second_camera_in_the_same_frame_gets_the_same_counts_after_a_slow_frame() {
        // Two cameras 8 ms apart in one frame (a slow frame): the same counts.
        assert_eq!(same_tick(2, 1, Some(5000), Some(5000), 8_000), Some(Shared::Frame));
        // The next frame's look takes fresh counts.
        assert_eq!(same_tick(2, 1, Some(5033), Some(5000), 8_000), None);
        // The same camera again never repeats counts.
        assert_eq!(same_tick(1, 1, Some(5000), Some(5000), 100), None);
        // No hand-out yet.
        assert_eq!(same_tick(2, 0, Some(5000), Some(5000), 100), None);
    }

    #[test]
    fn without_an_engine_clock_only_the_short_window_shares() {
        for (now, last) in [(None, None), (Some(0), Some(0))] {
            assert_eq!(same_tick(2, 1, now, last, 2_000), Some(Shared::Window));
            assert_eq!(same_tick(2, 1, now, last, BLEND_US), None);
            assert_eq!(same_tick(2, 1, now, last, 8_000), None);
        }
        // Within the window, a changed clock still shares (as before).
        assert_eq!(same_tick(2, 1, Some(5001), Some(5000), 1_000), Some(Shared::Window));
    }

    #[test]
    fn a_clock_that_stands_still_shares_no_longer_than_the_cap() {
        assert_eq!(same_tick(2, 1, Some(5000), Some(5000), BLEND_MAX_US - 1), Some(Shared::Frame));
        assert_eq!(same_tick(2, 1, Some(5000), Some(5000), BLEND_MAX_US), None);
        assert_eq!(same_tick(2, 1, Some(5000), Some(5000), 1_000_000), None);
    }

    #[test]
    fn a_hitch_shorter_than_the_stale_limit_keeps_the_swipe() {
        // A 200 ms hitch (a streaming stall at 30 fps): kept now, dropped before (100 ms);
        // a cut-scene's seconds still dropped.
        const { assert!(200_000 <= STALE_US && STALE_US < 1_000_000) };
    }
}
