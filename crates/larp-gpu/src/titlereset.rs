//! The title's upscaler reset, filtered (`LARP_TITLE_RESET_FILTER`, on unless `0`; `0`: every one kept, as before).
//!
//! Inside some interiors (VIrage's Jason's house walk, 12-19, run jh-b61e-1) the title asks its
//! upscaler for a reset on 30-75 % of the frames while its camera moves a few centimetres and about a
//! degree a frame. With the camera held still there it asks none, and outdoors 0-2 a minute. Each such
//! reset throws away DLSS's history (Ray Reconstruction's too: the floors shimmer) and makes DLSS-G
//! show the frame without a generated one (45 presents a second there where the rest of the run has
//! 60). With the filter a reset the title asks is kept only where its camera did cut since the last
//! dispatch: it turned more than [`TURN_DEGREES`], moved more than [`MOVE_METRES`] or its field of view
//! changed by more than a tenth, or there was no camera to compare. A view that close to the last one
//! is what the upscaler's own motion vectors and depth carry across. A/B 12-19 (jh-b61e-1 off, jh-trf-1 on,
//! VIrage's house walk, DLSS RR native, DLSS-G 2x): presents 66.2 -> 80.9 a second, slowest 5 % 25.5 -> 14.3
//! ms, slowest 1 % 29.5 -> 15.7 ms; the kitchen floor's reflection lost its crawling grain, no ghosting seen.
//!
//! [`filtered`] is asked once per upscaler dispatch (DLSS or FSR), on the thread recording it; its
//! answer goes to the upscaler and to frame generation. The first sixteen resets the title asks are
//! logged with the camera's change, on or off (what makes the title ask is not known yet).

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const TURN_DEGREES: f32 = 20.0;
const MOVE_METRES: f32 = 2.0;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_TITLE_RESET_FILTER").map_or(true, |v| v.trim() != "0");
        tracing::info!(
            on,
            "upscaler: the title's resets kept only where its camera cut ({TURN_DEGREES} degrees, {MOVE_METRES} m, a \
             tenth of the field of view) (LARP_TITLE_RESET_FILTER=0: every one kept)"
        );
        on
    })
}

struct Last {
    forward: [f32; 3],
    position: [f32; 3],
    fov: f32,
    planes: [f32; 2],
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);
static ASKED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static DISPATCHES: AtomicU64 = AtomicU64::new(0);

/// Whether the dispatch resets the upscaler's history: `asked`, the title's flag, or with the filter on
/// only where the camera cut. `planes` and `fov` (radians) as the dispatch gives them.
pub(crate) fn filtered(asked: bool, planes: [f32; 2], fov: f32, depth_inverted: bool) -> bool {
    let on = on();
    let pose = crate::dlssfg::camera_pose(planes, fov, depth_inverted);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let change = match (&pose, last.as_ref()) {
        (Some((forward, position, view_fov)), Some(l)) => {
            let facing: f32 = (0..3).map(|i| forward[i] * l.forward[i]).sum();
            let metres = (0..3).map(|i| (position[i] - l.position[i]).powi(2)).sum::<f32>().sqrt();
            let zoomed = (view_fov - l.fov).abs() > 0.1 * l.fov.abs().max(1e-3);
            Some((facing.clamp(-1.0, 1.0).acos().to_degrees(), metres, zoomed))
        }
        _ => None,
    };
    let planes_before = last.as_ref().map(|l| l.planes);
    *last = pose.map(|(forward, position, fov)| Last { forward, position, fov, planes });
    drop(last);
    DISPATCHES.fetch_add(1, Relaxed);
    let keep = if asked {
        ASKED.fetch_add(1, Relaxed);
        let cut = change.is_none_or(|(degrees, metres, zoomed)| degrees > TURN_DEGREES || metres > MOVE_METRES || zoomed);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::info!(
                degrees = ?change.map(|c| c.0),
                metres = ?change.map(|c| c.1),
                zoomed = ?change.map(|c| c.2),
                planes = ?planes,
                planes_before = ?planes_before,
                fov_degrees = fov.to_degrees(),
                position = ?pose.map(|p| p.1),
                cut,
                kept = cut || !on,
                "upscaler: a reset the title asked (the first sixteen said)"
            );
        }
        let keep = cut || !on;
        if !keep {
            DROPPED.fetch_add(1, Relaxed);
        }
        keep
    } else {
        false
    };
    report();
    keep
}

fn report() {
    static LAST_SAID: Mutex<Option<Instant>> = Mutex::new(None);
    let mut said = LAST_SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
        return;
    }
    let first = said.is_none();
    *said = Some(Instant::now());
    drop(said);
    let dispatches = DISPATCHES.swap(0, Relaxed);
    let asked = ASKED.swap(0, Relaxed);
    let dropped = DROPPED.swap(0, Relaxed);
    if first || asked == 0 {
        return;
    }
    tracing::info!(
        dispatches,
        asked,
        dropped,
        on = on(),
        "upscaler: the title's resets since the last such line (dropped: asked where its camera did not cut; LARP_TITLE_RESET_FILTER=0 keeps all)"
    );
}
