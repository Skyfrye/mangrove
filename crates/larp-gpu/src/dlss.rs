//! NVIDIA DLSS or AMD FSR in place of the title's FidelityFX upscaler
//! (on by default; `LARP_UPSCALER=off` leaves the title as it is).
//!
//! The title calls FidelityFX through four imports of
//! `amd_fidelityfx_loader_xbox.dll`; `apps/larp` puts [`create_context`],
//! [`destroy_context`], [`query`] and [`dispatch`] in their slots, so the
//! console's FidelityFX code never runs. The descriptions are FidelityFX's
//! public API (`ffx_api.h`, `ffx_upscale.h`): a context is an object of
//! ours, made for DLSS or for FSR ([`crate::fsr`]) as the upscaler taken
//! when the title makes it. On a DLSS context the jitter queries are
//! answered as FSR answers them, and a dispatch is a DLSS evaluation
//! recorded into the title's host list where the dispatch stands; on an
//! FSR context both are AMD's runtime's. The title picks the FidelityFX path
//! only on a Series S; `apps/larp` detours its pick, after [`prepare`]
//! or [`crate::fsr::prepare`] said one of the two is ready.
//!
//! Which upscaler answers (the title's own, DLSS or FSR), and at what part
//! of the output size the title renders for DLSS or FSR, is asked for at any
//! time ([`ask_upscaler`], [`ask_scale`]: the layer's settings) and taken up
//! where the title takes up its own
//! settings: at its start and at its frame reset, which makes the
//! render-size targets, the upscaler and its context again from sizes it
//! asks for anew: every reset
//! destroys the title's FidelityFX context and makes it again (its callback
//! 18, "FidelityFX upscaler (FSR)"), so a change between DLSS and FSR is
//! a context of the other kind. The reset's
//! callback that sets those sizes is detoured ([`resetting`]) and what is
//! asked is taken there, so every size the reset reads is the new one and
//! none read before it is; outside a reset the title is answered as it was
//! at the last. A change asks the title for the reset by the request its
//! own settings raise, on the title's render thread as it begins a frame
//! ([`render_frame_begins`]). The thread matters: the render thread tests
//! the request twice at a frame's end, before and after it lets the update
//! thread go on. A reset found at the first test runs while the update
//! thread waits; one found only at the second runs while the update thread
//! builds the next frame, which is then recorded with pointers the reset
//! freed (the cascade shadows' shader instance, for one). Raised on the
//! render thread at its frame's begin, the request is there at the first test.
//!
//! NGX is called by function pointer from the driver's core library
//! (`_nvngx.dll`), not linked: nothing of NVIDIA's is part of this program.
//! Its parameter maps are a C++ interface, called through its table of
//! virtual functions, whose layout is checked at start ([`Layout`]).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::object::This;

/// The title's upscaler is answered by DLSS or FSR where the host has one
/// (checked when the title loads; with neither, the title keeps its own).
/// `LARP_UPSCALER=off` leaves the title's own, unhooked.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_UPSCALER").map_or(true, |v| !v.trim().eq_ignore_ascii_case("off")))
}

/// The upscalers: the title's own (TAA2), DLSS, FSR, DLSS Ray
/// Reconstruction (DLSS that also takes the place of the denoisers of the
/// title's traced light, `crate::rr`).
pub const OWN: u32 = 0;
pub const DLSS: u32 = 1;
pub const FSR: u32 = 2;
pub const DLSS_RR: u32 = 3;
/// Asked for: the default ([`ask_upscaler`]).
const DEFAULT: u32 = u32::MAX;

/// What is asked for: the upscaler, and the render size as a part of the
/// output size (an `f32`'s bits; 0, the default, the console's render
/// size: [`CONSOLE_RENDER_HEIGHT`]).
static ASKED_UPSCALER: AtomicU32 = AtomicU32::new(DEFAULT);
static ASKED_SCALE: AtomicU32 = AtomicU32::new(0);
/// The least render part each side while the scale is the console's (0):
/// thousandths, 0 none ([`ask_floor`]).
static ASKED_FLOOR: AtomicU32 = AtomicU32::new(0);

/// The render height of the title's own upscaler on its consoles: 0.6667
/// of its 2160-line output. A scale of 0 asks for this many lines, or the
/// whole output where it has fewer (DLSS then only anti-aliases, DLAA).
pub const CONSOLE_RENDER_HEIGHT: i32 = 1440;

/// What the title is answered with: the scale's bits, the upscaler above
/// them ([`UPSCALER_SHIFT`]); nothing until the title first asks.
static TAKEN: AtomicU64 = AtomicU64::new(NOT_TAKEN);
const NOT_TAKEN: u64 = u64::MAX;
const UPSCALER_SHIFT: u32 = 32;
/// The floor's thousandths ([`ASKED_FLOOR`]) in what is taken, above the
/// upscaler's byte.
const FLOOR_SHIFT: u32 = 40;

/// Why DLSS, FSR and DLSS Ray Reconstruction, by their number less one,
/// cannot answer in this run.
static MISSING: [OnceLock<String>; 3] = [const { OnceLock::new() }; 3];

/// The title's request for its frame reset (`g_frame_reset_request`, a
/// byte), as an address; 0 where the reset is not hooked, and what is asked
/// later than the start is then for the next start.
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

/// The title's render thread tells its frames' begins
/// ([`render_frame_begins`]); without them the request is not raised.
static RENDER_THREAD: AtomicBool = AtomicBool::new(false);

/// Why neither DLSS nor FSR answers in this run, where neither can.
static NOT_USED: OnceLock<String> = OnceLock::new();

/// Both sides of the title's render size are multiples of this: it makes
/// targets of a half, a quarter and a sixteenth of the size rounding down
/// and counts the 16-pixel tiles they hold rounding up.
const GRID: i32 = 16;

/// The most tiles of [`GRID`] pixels a side of the render size has. The title's tiled
/// lighting lists a tile as `y << 8 | x` with nothing of `x` masked (CS_WriteRasterClassificationResults,
/// b8f3f7979d6bbc50, its stores at 0x1060): tile 256 of a row is listed as tile 0 of another,
/// so past pixel 4096 no tile is lit (native 5120x1440 was dark right of x = 4096). Port of
/// larpcity larp b6326a02 (#6127), GPL-3.0.
const MAX_TILES: i32 = 256;

/// Whether `upscaler` can answer in this run.
fn ready(upscaler: u32) -> bool {
    match upscaler {
        DLSS => NGX.get().is_some(),
        FSR => crate::fsr::ready(),
        DLSS_RR => NGX.get().is_some() && crate::rr::available(),
        _ => true,
    }
}

fn name(upscaler: u32) -> &'static str {
    match upscaler {
        DLSS => "DLSS",
        FSR => "FSR",
        DLSS_RR => "DLSS Ray Reconstruction",
        _ => "the title's own",
    }
}

/// The upscaler of what is asked or taken.
fn upscaler_of(taken: u64) -> u32 {
    ((taken >> UPSCALER_SHIFT) & 0xFF) as u32
}

/// The upscaler asked for, as it can answer: the default is DLSS where it
/// is ready (with Ray Reconstruction where that is ready and taken by
/// default, `crate::rr::by_default`), else FSR where it is, else the
/// title's own. DLSS asked is Ray Reconstruction where `LARP_DLSS_RR=1`;
/// Ray Reconstruction asked is DLSS where it is not ready or
/// `LARP_DLSS_RR=0`. One asked that is not ready leaves the title's own
/// ([`status`] says why).
fn asked_upscaler() -> u32 {
    let rr_ready = || ready(DLSS_RR);
    match ASKED_UPSCALER.load(Relaxed) {
        DEFAULT => match [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(OWN) {
            DLSS if crate::rr::by_default() && rr_ready() => DLSS_RR,
            u => u,
        },
        DLSS if crate::rr::switch() == Some(true) && rr_ready() => DLSS_RR,
        DLSS_RR if crate::rr::switch() == Some(false) || !rr_ready() => {
            if ready(DLSS) {
                DLSS
            } else {
                OWN
            }
        }
        u if ready(u) => u,
        _ => OWN,
    }
}

fn asked_for() -> u64 {
    u64::from(ASKED_SCALE.load(Relaxed))
        | u64::from(asked_upscaler()) << UPSCALER_SHIFT
        | u64::from(ASKED_FLOOR.load(Relaxed) & 0xFFFF) << FLOOR_SHIFT
}

/// The floor's part in what is taken.
fn floor_of(taken: u64) -> f64 {
    f64::from(((taken >> FLOOR_SHIFT) & 0xFFFF) as u32) / 1000.0
}

/// Asks for an upscaler: [`OWN`], [`DLSS`], [`FSR`] or [`DLSS_RR`]; `None`
/// (or any other number) for the default. From any thread, taken at the
/// title's frame reset (module comment).
pub fn ask_upscaler(which: Option<u32>) {
    let which = which.filter(|w| matches!(*w, OWN | DLSS | FSR | DLSS_RR)).unwrap_or(DEFAULT);
    ASKED_UPSCALER.store(which, Relaxed);
}

/// `upscaler` ([`DLSS`], [`FSR`] or [`DLSS_RR`]) cannot answer in this
/// run: why, for [`status`].
pub fn missing(upscaler: u32, why: &str) {
    if let Some(slot) = upscaler.checked_sub(1).and_then(|i| MISSING.get(i as usize)) {
        let _ = slot.set(why.to_owned());
    }
}

/// Asks for a render size of `scale` of the output size (to the title's
/// grid: [`render_size`]); from any thread, taken at the title's frame
/// reset.
pub fn ask_scale(scale: f64) {
    ASKED_SCALE.store((scale as f32).to_bits(), Relaxed);
}

/// Asks for a least render part each side while the scale asked is the
/// console's (0): `floor` of the output's (0 none), kept below a larger
/// console render size. Taken as [`ask_scale`] (Light mode,
/// `render_scale_floor`).
pub fn ask_floor(floor: f64) {
    ASKED_FLOOR.store((floor.clamp(0.0, 1.0) * 1000.0).round() as u32, Relaxed);
}

/// The title's frame reset is hooked ([`resetting`] is called from it) and
/// its request is the byte at `request`.
pub fn reset_hooked(request: usize) {
    RESET_REQUEST.store(request, Relaxed);
}

/// The begin of the render thread's frames is hooked
/// ([`render_frame_begins`] is called from it).
pub fn render_thread_hooked() {
    RENDER_THREAD.store(true, Relaxed);
}

/// Neither DLSS nor FSR can answer in this run: why, for [`status`].
pub fn not_used(why: &str) {
    let _ = NOT_USED.set(why.to_owned());
}

/// What is asked for is taken while the title runs.
pub fn live() -> bool {
    NOT_USED.get().is_none() && RESET_REQUEST.load(Relaxed) != 0 && RENDER_THREAD.load(Relaxed)
}

/// For the settings menu: how the upscaler stands against what was asked
/// for: which answers (and FSR's version), why one asked is not there, or
/// when what is asked is taken; empty with nothing to say.
pub fn status() -> String {
    if let Some(why) = NOT_USED.get() {
        return format!("Not there: {why}.");
    }
    let mut said = Vec::new();
    let asked = ASKED_UPSCALER.load(Relaxed);
    if matches!(asked, DLSS | FSR) && !ready(asked) {
        let why = MISSING[asked as usize - 1].get().map_or("not readied", String::as_str);
        said.push(format!("{} not there: {why}.", name(asked)));
    }
    if asked == DLSS_RR && !ready(DLSS_RR) {
        let why = crate::rr::why_not().or(MISSING[DLSS_RR as usize - 1].get().map(String::as_str));
        said.push(format!("{} not there: {}.", name(DLSS_RR), why.unwrap_or("not readied")));
    }
    match TAKEN.load(Relaxed) {
        taken if taken != NOT_TAKEN && taken != asked_for() => {
            said.push(if live() { "Waits for the title's frame reset." } else { "Taken at the next start." }.to_owned());
        }
        taken => match upscaler_of(if taken == NOT_TAKEN { asked_for() } else { taken }) {
            DLSS => said.push("DLSS answers.".to_owned()),
            FSR => said.push(crate::fsr::version().map_or("FSR answers.".to_owned(), |v| format!("FSR {v} answers."))),
            DLSS_RR => said.push(format!("DLSS Ray Reconstruction answers. {}", crate::rr::status())),
            _ => {}
        },
    }
    if upscaler() != DLSS_RR {
        said.push(crate::rr::status_elsewhere());
    }
    said.retain(|s| !s.is_empty());
    said.join(" ")
}

/// What the title is answered with: at its first question what is asked,
/// from then on what its last frame reset took ([`resetting`]).
fn taken() -> u64 {
    let asked = asked_for();
    match TAKEN.compare_exchange(NOT_TAKEN, asked, Relaxed, Relaxed) {
        Ok(_) => asked,
        Err(taken) => taken,
    }
}

/// The title's render thread begins a frame: while what is asked is not
/// what the title was answered with, its request for the frame reset is
/// raised, here and on this thread so that the frame's end finds it at its
/// first test (module comment), and at every frame until the reset has
/// taken it.
pub fn render_frame_begins() {
    let request = RESET_REQUEST.load(Relaxed);
    let taken = TAKEN.load(Relaxed);
    let scale_waits = own_scale_waits(upscaler_of(taken), OWN_SCALE.load(Relaxed), OWN_TAKEN.load(Relaxed));
    if request != 0 && taken != NOT_TAKEN && (taken != asked_for() || scale_waits) {
        // SAFETY: the title's global in its mapped image, a byte its own
        // code sets to 1 (`frame_reset_request`) and reads on its update
        // and render threads.
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

/// The upscaler that answers as the title was last told, or as asked
/// before it was told anything (for the settings menu): [`OWN`], [`DLSS`],
/// [`FSR`] or [`DLSS_RR`].
pub(crate) fn upscaler() -> u32 {
    upscaler_of(match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    })
}

/// DLSS or FSR answers as the title was last told, or as asked before it
/// was told anything (for the settings menu).
pub(crate) fn on() -> bool {
    upscaler() != OWN
}

/// The title's frame reset is about to set its output and render size, the
/// first thing it makes again: what is asked is taken from here on.
pub fn resetting() {
    crate::slotfree::frame_reset();
    crate::hostmem::frame_reset(crate::host::now_ms());
    // The old alias pool is given back by now: its host copies go at once.
    crate::resource::reset_let_go();
    crate::cardmem::frame_reset();
    OWN_TAKEN.store(OWN_SCALE.load(Relaxed), Relaxed);
    // The sizes are made again: the streamer's scale too, at the next dispatch.
    set_stream_scale(1.0);
    let asked = asked_for();
    let was = TAKEN.swap(asked, Relaxed);
    if was != asked {
        tracing::info!(
            upscaler = name(upscaler_of(asked)),
            scale = f32::from_bits(asked as u32),
            "upscaler: the settings' choice taken at the title's frame reset"
        );
    }
}

/// DLSS or FSR answers in place of the title's own upscaler (for the
/// detour of its pick): the layer answers the title's FidelityFX path.
pub fn answers() -> bool {
    upscaler_of(taken()) != OWN
}

/// The title's render scale as the settings set it, for its own temporal
/// (port of larpcity larp acbe232e (#5288), GPL-3.0)
/// upscaler (TAA2): the numerator in the high half, the denominator in the
/// low; 0 while the settings leave it at the title's, which is two thirds
/// of the output whatever the scale says.
static OWN_SCALE: AtomicU64 = AtomicU64::new(0);
/// [`OWN_SCALE`] as the title's last frame reset took it.
static OWN_TAKEN: AtomicU64 = AtomicU64::new(0);

/// Whether the title's own upscaler, answering, still has its sizes from
/// another render scale than the settings ask: its frame reset is then
/// asked for ([`render_frame_begins`]). The title's settings manager asks
/// for one only when the value in its block changes, and the console
/// default leaves the block as it was (1/1 to the console default changes
/// nothing there).
fn own_scale_waits(upscaler: u32, scale: u64, taken: u64) -> bool {
    upscaler == OWN && scale != taken
}

/// Asks for a render size of `numerator / denominator` of the output size
/// on the title's own upscaler, or (`None`) for the title's own two thirds.
/// From any thread, taken at the title's next frame reset.
pub fn ask_own_scale(ratio: Option<(u32, u32)>) {
    let packed = match ratio {
        Some((n, d)) if n > 0 && d > 0 && n <= d => u64::from(n) << 32 | u64::from(d),
        _ => 0,
    };
    OWN_SCALE.store(packed, Relaxed);
}

/// The render size and the size it resolves to for an output of `width` x
/// `height` on the title's own upscaler, if the settings set its render
/// scale: each render side the output's times the scale as the title works
/// it out (`numerator * side / denominator`, rounding down), resolved to
/// the whole output as FidelityFX's is.
pub fn own_sizes(width: i32, height: i32) -> Option<((i32, i32), (i32, i32))> {
    own_sizes_at(OWN_SCALE.load(Relaxed), width, height)
}

fn own_sizes_at(packed: u64, width: i32, height: i32) -> Option<((i32, i32), (i32, i32))> {
    if packed == 0 || width <= 0 || height <= 0 {
        return None;
    }
    let (n, d) = (i64::from((packed >> 32) as u32), i64::from(packed as u32));
    let side = |output: i32| ((n * i64::from(output)) / d).clamp(1, i64::from(output)) as i32;
    Some(((side(width), side(height)), (width, height)))
}

#[cfg(test)]
mod own_scale_tests {
    use super::{DLSS, OWN, own_scale_waits, own_sizes_at};

    #[test]
    fn a_scale_change_the_block_does_not_show_still_resets_the_frame() {
        // 1/1 to the console default: the title's block holds 1/1 both ways.
        assert!(own_scale_waits(OWN, 0, packed(1, 1)));
        assert!(own_scale_waits(OWN, packed(1, 1), 0));
        assert!(!own_scale_waits(OWN, packed(1, 1), packed(1, 1)));
        // DLSS or FSR answering: the own upscaler's scale is not used.
        assert!(!own_scale_waits(DLSS, packed(1, 1), 0));
    }

    fn packed(n: u64, d: u64) -> u64 {
        n << 32 | d
    }

    #[test]
    fn the_titles_own_two_thirds_is_kept_while_nothing_is_set() {
        assert_eq!(own_sizes_at(0, 2560, 1440), None);
    }

    #[test]
    fn one_to_one_renders_the_whole_output() {
        assert_eq!(own_sizes_at(packed(1, 1), 2560, 1440), Some(((2560, 1440), (2560, 1440))));
    }

    #[test]
    fn a_part_is_of_the_output_not_of_two_thirds_of_it() {
        // 2/3 of 1440p, not 2/3 of the title's 1706x960.
        assert_eq!(own_sizes_at(packed(2, 3), 2560, 1440), Some(((1706, 960), (2560, 1440))));
        assert_eq!(own_sizes_at(packed(1, 2), 2560, 1440), Some(((1280, 720), (2560, 1440))));
        assert_eq!(own_sizes_at(packed(29, 30), 3840, 2160), Some(((3712, 2088), (3840, 2160))));
    }

    #[test]
    fn no_output_size_is_left_to_the_title() {
        assert_eq!(own_sizes_at(packed(1, 1), 0, 1440), None);
    }
}

/// Whether DLSS or FSR would answer the title's upscaler were it made now, with nothing
/// taken (unlike [`answers`]). Without one the title's own FSR 4 runs, and its console build
/// takes only its console's output size: on a Series S, an output of 2560x1440 stopped it
/// ("Shipping FSR4 configuration mismatch: maxUpscaleSize must be 1920x1080", then a divide
/// by zero; a tester's crash, 2026-12-08, with the DLSS and FSR files missing).
pub fn would_answer() -> bool {
    wanted() && NOT_USED.get().is_none() && upscaler_of(asked_for()) != OWN
}

/// Where the title's texture streamer reads its upscaler's scale, a float of
/// ours its code was aimed at (`apps/larp` `hooks::stream_for_output`); 0,
/// not aimed.
static STREAM_SCALE_AT: AtomicUsize = AtomicUsize::new(0);
/// The title's s and s squared as the streamer last made them (two `f32`),
/// for the log; 0, not known.
static STREAM_SCALES: AtomicUsize = AtomicUsize::new(0);

/// The streamer's scale is read at `at` (an `f32` of ours, written here);
/// `scales` is where the title keeps s and s squared.
pub fn stream_scale_at(at: usize, scales: usize) {
    STREAM_SCALE_AT.store(at, Relaxed);
    STREAM_SCALES.store(scales, Relaxed);
    set_stream_scale(1.0);
}

/// The texture streamer's scale: the output's width over the render's on
/// the path DLSS or FSR answers, 1 on the title's own.
///
/// The streamer picks each texture's levels for the render viewport's
/// projected size (`tex_stream` at title+0x770B10: the viewport's projected
/// scale over the one at 3840x2160, times s squared). Its s is exp2(-the
/// samplers' global mip bias) by its code (title+0xB18F96), but 1 wherever
/// `texture_streaming_quality` is set (title+0x21F9650 sets the flag the code
/// tests, and the title's settings always set it): the textures stream for
/// the render size, while the samplers are biased for the output's (-2 at
/// half each side), so the levels they ask for are not there and textures
/// stay as a render of that size draws them: at 960x544 for a 1080p
/// output, one level under a native 1080p picture (s and s squared read 1
/// and 1 in the 12-10 runs with the samplers' bias at -2). With s the
/// output over the render they stream as for a native picture of the
/// output's size (2 and 4 read back with `LARP_STREAM_FOR_OUTPUT=1`). No
/// visible change in the one view compared, near surfaces already at their
/// top level.
/// `LARP_STREAM_FINER=<levels>` (0 to 2; unset or 0: none): the streamer's scale times
/// `2^levels`, on the path DLSS or FSR answers (owner 12-19: "far away blurryness"). The title's
/// samplers ask for one level finer than the render size's own (its upscaler bias, `log2(render /
/// output) - 1`: -1 at native, `crate::sampler`), but its streamer loads levels for the render
/// size alone, so mid and far textures sit a level coarser than the samplers ask for and the bias
/// is lost. 1 streams the level they ask for. The title's pool budget stays its own: the
/// streamer chooses within it.
pub fn stream_finer() -> f32 {
    static FINER: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *FINER.get_or_init(|| {
        let levels = stream_finer_levels();
        if levels > 0.0 {
            tracing::info!(levels, "texture streamer: levels {levels} finer than the render size's (LARP_STREAM_FINER)");
        }
        levels.exp2()
    })
}

/// `LARP_STREAM_FINER` as levels, 0 to 2.
pub fn stream_finer_levels() -> f32 {
    std::env::var("LARP_STREAM_FINER")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map_or(0.0, |v| v.clamp(0.0, 2.0))
}

fn set_stream_scale(scale: f32) {
    let at = STREAM_SCALE_AT.load(Relaxed);
    if at != 0 {
        // SAFETY: a float of ours (`stream_scale_at`), read by the title's
        // streamer; an aligned 32-bit store.
        unsafe { (at as *mut f32).write_volatile(scale) };
    }
}

/// The render size on the path DLSS or FSR answers for an output of `width` x
/// `height`: each side the scale taken of the output's, to the nearest
/// line of the title's grid ([`GRID`]) that is not past the output's.
pub fn render_size(width: i32, height: i32) -> (i32, i32) {
    let taken = taken();
    let asked = scale_for(f64::from(f32::from_bits(taken as u32)), height).max(floor_for(taken));
    let scale = lit_scale(width, height, asked);
    if scale < asked {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                asked,
                scale,
                output = format_args!("{width}x{height}"),
                "upscaler: the render size is held to 4096 pixels a side, the most the title's tiled lighting \
                 reaches (said once)"
            );
        }
    }
    let (w, h) = sized(width, height, scale);
    crate::sampler::upscaled(w, width);
    (w, h)
}

/// [`render_size`] for a `scale`: native (1.0) renders the output rectangle itself, a
/// 1080-line output included (to the grid it rendered 1072 lines and was scaled back up);
/// a scaled size keeps whole 16x16 tiles. Port of vodka b419376, GPL-3.0.
fn sized(width: i32, height: i32, scale: f64) -> (i32, i32) {
    if scale >= 1.0 {
        return (width.max(1), height.max(1));
    }
    let side = |output: i32| {
        let lines = (f64::from(output) * scale / f64::from(GRID) + 0.5).floor() as i32;
        lines.min(output / GRID).max(1) * GRID
    };
    (side(width), side(height))
}

/// `scale`, or the largest one that keeps both sides of the render size within [`MAX_TILES`]:
/// one scale for the two, so the picture keeps its shape.
fn lit_scale(width: i32, height: i32, scale: f64) -> f64 {
    let longest = f64::from(width.max(height).max(1));
    scale.min(f64::from(MAX_TILES * GRID) / longest)
}

/// The part of an output `height` lines high that `scale` asks for: the
/// scale itself, or for 0 the console mode: on a Series S half of
/// each side ([`SERIES_S_SCALE`]), on a Series X the console's render
/// height's part, at most all.
/// The floor taken ([`ask_floor`]), for the console mode alone: a scale
/// asked for is the player's.
fn floor_for(taken: u64) -> f64 {
    if f32::from_bits(taken as u32) > 0.0 { 0.0 } else { floor_of(taken) }
}

fn scale_for(scale: f64, height: i32) -> f64 {
    if scale > 0.0 {
        return scale;
    }
    if crate::console::current() == crate::console::Console::SeriesS {
        // Half on every card since 12-17: two thirds on cards of 11.5 GB or more (12-11 to 12-17)
        // was above the console's own ("nothing should be above the console", the user).
        return SERIES_S_SCALE;
    }
    (f64::from(CONSOLE_RENDER_HEIGHT) / f64::from(height.max(1))).min(1.0)
}

/// The Series S's render size in the console mode as a part of its output's,
/// each side: half, what its title's own FidelityFX context asks for
/// (960x544 at a 1920x1080 output, DLSS's performance). Two thirds
/// (1280x720, from 12-08 to 12-10, chosen because half looked soft) put a
/// tester's 8 GB laptop card over its budget in the first seconds of the
/// world: 135 ms a frame, where the same PC ran 35 ms at half the day
/// before. The user took half back (12-10); the Upscaler mode setting has
/// quality (two thirds) for a card with room.
const SERIES_S_SCALE: f64 = 0.5;

// FidelityFX API constants (`ffx_api.h`, `ffx_upscale.h`).
const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;
const FFX_UNKNOWN_DESCTYPE: u32 = 2;
const FFX_PARAMETER: u32 = 6;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const QUERY_PHASE_COUNT: u64 = 0x0001_0004;
const QUERY_JITTER_OFFSET: u64 = 0x0001_0005;
const QUERY_GPU_MEMORY: u64 = 0x0001_0008;
/// `FFX_UPSCALE_ENABLE_*` create flags.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

// NGX constants (`nvsdk_ngx_defs.h`).
const NGX_VERSION_API: u32 = 0x15;
const NGX_ENGINE_CUSTOM: i32 = 0;
const NGX_FEATURE_SUPER_SAMPLING: i32 = 1;
/// `NVSDK_NGX_Feature_RayReconstruction` (DLSS-D).
const NGX_FEATURE_RAY_RECONSTRUCTION: i32 = 13;
const DLSS_IS_HDR: i32 = 1 << 0;
const DLSS_MV_LOW_RES: i32 = 1 << 1;
const DLSS_MV_JITTERED: i32 = 1 << 2;
const DLSS_DEPTH_INVERTED: i32 = 1 << 3;
const DLSS_AUTO_EXPOSURE: i32 = 1 << 6;
/// `NVSDK_NGX_DLSS_Hint_Render_Preset_K`: the transformer model's default
/// for DLAA, Quality and Balanced.
const PRESET_M: u32 = 13;

/// `NVSDK_NGX_SUCCEED`.
pub(crate) fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

// The core's exports (`nvsdk_ngx.h`; `__cdecl`, the Win64 convention).
type InitProjectId = unsafe extern "C" fn(
    project: *const u8,
    engine: i32,
    engine_version: *const u8,
    data_path: *const u16,
    device: *mut c_void,
    version: u32,
    info: *const CommonInfo,
) -> u32;
pub(crate) type GetParams = unsafe extern "C" fn(out: *mut *mut Params) -> u32;
pub(crate) type DestroyParams = unsafe extern "C" fn(params: *mut Params) -> u32;
pub(crate) type CreateFeature =
    unsafe extern "C" fn(list: *mut c_void, feature: i32, params: *mut Params, handle: *mut *mut c_void) -> u32;
pub(crate) type EvaluateFeature =
    unsafe extern "C" fn(list: *mut c_void, handle: *const c_void, params: *const Params, progress: *const c_void) -> u32;
pub(crate) type ReleaseFeature = unsafe extern "C" fn(handle: *mut c_void) -> u32;
type LogCallback = unsafe extern "C" fn(message: *const u8, level: u32, feature: i32);

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct CommonInfo {
    paths: *const *const u16,
    path_count: u32,
    internal: *mut c_void,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

/// `NVSDK_NGX_Parameter`: a C++ object, its virtual function table first.
#[repr(C)]
pub(crate) struct Params {
    vtable: *const usize,
}

/// Where each `Set` and `Get` overload of `NVSDK_NGX_Parameter` is in its
/// table. Declared: `Set` for u64, f32, f64, u32, i32, D3D11, D3D12,
/// pointer, the same eight `Get`, then `Reset`. MSVC places the overloads
/// of one name in reverse order of declaration; which layout the core has
/// is found at start ([`probe`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_d3d12: usize,
    set_ptr: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
    get_ptr: usize,
    name: &'static str,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        set_u32: 4,
        set_i32: 3,
        set_f32: 6,
        set_d3d12: 1,
        set_ptr: 0,
        get_u32: 12,
        get_i32: 11,
        get_f32: 14,
        get_ptr: 8,
        name: "overloads in reverse order",
    },
    Layout {
        set_u32: 3,
        set_i32: 4,
        set_f32: 1,
        set_d3d12: 6,
        set_ptr: 7,
        get_u32: 11,
        get_i32: 12,
        get_f32: 9,
        get_ptr: 15,
        name: "overloads in declared order",
    },
];

/// A parameter map of NGX's and the layout of its table.
#[derive(Clone, Copy)]
pub(crate) struct Map {
    pub(crate) params: *mut Params,
    pub(crate) layout: Layout,
}

impl Map {
    fn slot(&self, index: usize) -> usize {
        // SAFETY: a live map from the core; its table has 17 entries and
        // every index here is below that.
        unsafe { (*self.params).vtable.add(index).read() }
    }

    pub(crate) fn set_u32(&self, name: &std::ffi::CStr, value: u32) {
        // SAFETY: the table's entry for this overload ([`Layout`]).
        let f: unsafe extern "C" fn(*mut Params, *const u8, u32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_u32)) };
        // SAFETY: a live map and a terminated name.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_i32(&self, name: &std::ffi::CStr, value: i32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, i32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_i32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_f32(&self, name: &std::ffi::CStr, value: f32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, f32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_f32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// `SetVoidPointer`: a pointer NGX reads through during the calls that
    /// follow (DLSS Ray Reconstruction's matrices).
    pub(crate) fn set_ptr(&self, name: &std::ffi::CStr, value: *const c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *const c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_ptr)) };
        // SAFETY: as `set_u32`; the caller keeps what it points at alive
        // through the evaluation.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_resource(&self, name: &std::ffi::CStr, value: *mut c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *mut c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_d3d12)) };
        // SAFETY: as `set_u32`; NGX holds no reference to the resource.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// A `Get` overload into eight bytes (wider than any of the kinds read).
    fn get(&self, index: usize, name: &std::ffi::CStr) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: the table's entry; every overload takes a pointer to at
        // most eight bytes.
        let f: unsafe extern "C" fn(*const Params, *const u8, *mut u64) -> u32 =
            unsafe { std::mem::transmute(self.slot(index)) };
        // SAFETY: a live map, a terminated name and eight writable bytes.
        let result = unsafe { f(self.params, name.as_ptr().cast(), &mut out) };
        succeeded(result).then_some(out)
    }

    pub(crate) fn get_i32(&self, name: &std::ffi::CStr) -> Option<i32> {
        self.get(self.layout.get_i32, name).map(|v| v as u32 as i32)
    }

    pub(crate) fn get_u32(&self, name: &std::ffi::CStr) -> Option<u32> {
        self.get(self.layout.get_u32, name).map(|v| v as u32)
    }
}

/// The core's functions and what init gave.
pub(crate) struct Ngx {
    pub(crate) allocate: GetParams,
    pub(crate) destroy: DestroyParams,
    pub(crate) create: CreateFeature,
    pub(crate) evaluate: EvaluateFeature,
    pub(crate) release: ReleaseFeature,
    pub(crate) layout: Layout,
    negate_jitter: bool,
}

// SAFETY: function pointers into the core, and plain values.
unsafe impl Send for Ngx {}
// SAFETY: as above; calls into NGX go under [`LOCK`].
unsafe impl Sync for Ngx {}

static NGX: OnceLock<Ngx> = OnceLock::new();

/// NGX's calls are not thread-safe: every one goes under this.
static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// NGX's core once [`prepare`] made it ready (Reflex 2 Frame Warp's
/// feature, `crate::framewarp`, is made through it).
pub(crate) fn ngx() -> Option<&'static Ngx> {
    NGX.get()
}

/// A UTF-16 string, terminated.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The folders the registry names for NGX's core, in the order NVIDIA's
/// own loader reads them (`nvsdk_ngx_loader.h`): the driver's keys (a
/// driver installed into the driver store), then the older location, which
/// is the one Wine and Proton set. The loader's first source, a query of
/// the adapter for the same path, is not made.
fn core_folders() -> Vec<String> {
    [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ]
    .into_iter()
    .filter_map(|(key, value)| registry_text(key, value))
    .collect()
}

/// A text value under `HKEY_LOCAL_MACHINE`.
fn registry_text(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut buffer = vec![0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: terminated strings and a buffer of `bytes` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// Loads NGX's core: from the registry's folders, else by name.
fn load_core() -> Result<(usize, String), String> {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let mut tried = Vec::new();
    let named = core_folders().into_iter().map(|folder| format!(r"{}\_nvngx.dll", folder.trim_end_matches('\\')));
    for path in named.chain(["_nvngx.dll".to_owned(), "nvngx.dll".to_owned()]) {
        let w = wide(&path);
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        if !module.is_null() {
            return Ok((module as usize, path));
        }
        tried.push(path);
    }
    Err(format!("no NGX core ({})", tried.join(", ")))
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the NGX core has no {}", name.to_string_lossy())),
    }
}

/// NGX's own log lines (`LARP_DLSS_LOG=1`).
unsafe extern "C" fn ngx_log(message: *const u8, _level: u32, _feature: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: NGX passes a terminated string, valid for the call.
    let text = unsafe { std::ffi::CStr::from_ptr(message.cast()) };
    tracing::debug!("NGX: the library says: {}", text.to_string_lossy().trim_end());
}

/// Which layout the core's parameter maps have: an integer and a float set
/// and read back on a map of its own. None if neither layout reads them.
/// With it, whether a pointer is read back as set (DLSS Ray
/// Reconstruction's matrices go as pointers).
fn probe(allocate: GetParams, destroy: DestroyParams) -> Option<(Layout, bool)> {
    for layout in LAYOUTS {
        let mut params = std::ptr::null_mut();
        // SAFETY: the core's export; it writes the map's pointer.
        if !succeeded(unsafe { allocate(&mut params) }) || params.is_null() {
            return None;
        }
        let map = Map { params, layout };
        map.set_u32(c"larp.probe.u32", 0x1234_5678);
        map.set_f32(c"larp.probe.f32", 2.5);
        // A pointer of ours, read back by its own overload.
        static PROBE: u64 = 0;
        let pointer = (&raw const PROBE).cast::<c_void>();
        map.set_ptr(c"larp.probe.ptr", pointer);
        let whole = map.get_u32(c"larp.probe.u32") == Some(0x1234_5678)
            && map.get(layout.get_f32, c"larp.probe.f32").map(|v| v as u32) == Some(2.5f32.to_bits());
        let pointers = map.get(layout.get_ptr, c"larp.probe.ptr") == Some(pointer as u64);
        // SAFETY: a map from `allocate`.
        unsafe { destroy(params) };
        if whole {
            return Some((layout, pointers));
        }
    }
    None
}

/// The DLSS model asked for (the settings' "DLSS model", `LARP_DLSS_PRESET`):
/// a preset's number (A 1 .. O 15), or 0 for [`auto_preset`]. Taken by the next
/// dispatch: a feature of another preset is made again ([`preset_for`]).
static ASKED_PRESET: AtomicU32 = AtomicU32::new(0);

/// Asks for a DLSS preset: its number (E 5, J 10, K 11, L 12, M 13), 0 for the
/// card's own choice ([`auto_preset`]). From any thread.
pub fn ask_preset(preset: u32) {
    ASKED_PRESET.store(if preset <= 15 { preset } else { 0 }, Relaxed);
}

/// The preset asked, 0 for auto (for the start's line).
fn preset() -> u32 {
    ASKED_PRESET.load(Relaxed)
}

const PRESET_K: u32 = 11;
const PRESET_L: u32 = 12;

/// The card's RTX generation from its name: 20, 30, 40 or 50 (0: not known).
/// "GeForce RTX 4070 Ti" 40, "RTX 3070 Laptop GPU" 30, "RTX A4000" (Ampere) 30,
/// "Quadro RTX 5000" (Turing) 20, "RTX 4000 Ada Generation" 40, "RTX PRO 6000
/// Blackwell" 50.
fn rtx_generation(name: &str) -> u32 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("blackwell") {
        return 50;
    }
    if lower.contains(" ada") {
        return 40;
    }
    if lower.contains("quadro rtx") {
        return 20;
    }
    let Some(at) = lower.find("rtx") else { return 0 };
    let rest = lower[at + 3..].trim_start();
    let token: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    if let Some(digits) = token.strip_prefix('a')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        return 30;
    }
    let digits: String = token.chars().take_while(|c| c.is_ascii_digit()).collect();
    match (digits.len(), digits.get(..2).and_then(|d| d.parse::<u32>().ok())) {
        (4, Some(g @ (20 | 30 | 40 | 50))) => g,
        _ => 0,
    }
}

/// This card's RTX generation ([`rtx_generation`] of the host's adapter).
pub(crate) fn card_generation() -> u32 {
    static GEN: OnceLock<u32> = OnceLock::new();
    *GEN.get_or_init(|| {
        let name = crate::host::host().and_then(|h| h.adapter_name()).unwrap_or_default();
        let generation = rtx_generation(&name);
        tracing::info!(card = %name, generation, "DLSS model: the card's RTX generation for the auto choice");
        generation
    })
}

/// The preset auto picks for a render `scale` of the output (each side):
/// NVIDIA's "Recommended" on RTX 40 and 50 cards (their tensor cores run the
/// second transformer generation's FP8): K at quality, balanced and native, M at
/// performance, L at ultra performance; K on RTX 20 and 30 cards (without FP8 the
/// second generation costs them 17-25 % or more: reviews of DLSS 4.5, 2026-01)
/// and on cards of no known generation.
fn auto_preset(scale: f64) -> u32 {
    match card_generation() {
        40 | 50 if scale < 0.4 => PRESET_L,
        40 | 50 if scale < 0.55 => PRESET_M,
        _ => PRESET_K,
    }
}

/// The preset a feature of `render` for `output` is made with: the one asked,
/// or auto's ([`auto_preset`]).
fn preset_for(render: [u32; 2], output: [u32; 2]) -> u32 {
    match ASKED_PRESET.load(Relaxed) {
        0 => auto_preset(f64::from(render[1]) / f64::from(output[1].max(1))),
        asked => asked,
    }
}

/// For the settings menu: the preset the last feature was made with.
static MADE_PRESET: AtomicU32 = AtomicU32::new(0);

/// For the settings menu: the DLSS model in use and why.
pub fn preset_status() -> String {
    let made = MADE_PRESET.load(Relaxed);
    let asked = ASKED_PRESET.load(Relaxed);
    let card = match card_generation() {
        0 => "a card of no known RTX generation".to_owned(),
        g => format!("an RTX {g} card"),
    };
    match (made, asked) {
        (0, _) => String::new(),
        (m, 0) => format!("Preset {} in use (auto for {card} at this render size).", preset_name(m)),
        (m, a) if m == a => format!("Preset {} in use.", preset_name(m)),
        (_, a) => format!("Preset {} from the next frame.", preset_name(a)),
    }
}

fn preset_name(preset: u32) -> String {
    match preset {
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// Makes NGX ready on the host device, before the title runs: loads the
/// core, initialises it with a project identifier, asks whether DLSS is
/// there and checks the parameter maps' layout. Ok: the line to print;
/// Err: why DLSS is not used.
pub fn prepare() -> Result<String, String> {
    let _zone = larp_tracy::zone!("upscaler: prepare");
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let (module, core) = load_core()?;
    let init = export(module, c"NVSDK_NGX_D3D12_Init_ProjectID")?;
    let get_capability = export(module, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?;
    let allocate = export(module, c"NVSDK_NGX_D3D12_AllocateParameters")?;
    let destroy = export(module, c"NVSDK_NGX_D3D12_DestroyParameters")?;
    let create = export(module, c"NVSDK_NGX_D3D12_CreateFeature")?;
    let evaluate = export(module, c"NVSDK_NGX_D3D12_EvaluateFeature")?;
    let release = export(module, c"NVSDK_NGX_D3D12_ReleaseFeature")?;
    // SAFETY: the core's exports, of these signatures (`nvsdk_ngx.h`).
    let (init, get_capability, allocate, destroy, create, evaluate, release): (
        InitProjectId,
        GetParams,
        GetParams,
        DestroyParams,
        CreateFeature,
        EvaluateFeature,
        ReleaseFeature,
    ) = unsafe {
        (
            std::mem::transmute::<usize, InitProjectId>(init),
            std::mem::transmute::<usize, GetParams>(get_capability),
            std::mem::transmute::<usize, GetParams>(allocate),
            std::mem::transmute::<usize, DestroyParams>(destroy),
            std::mem::transmute::<usize, CreateFeature>(create),
            std::mem::transmute::<usize, EvaluateFeature>(evaluate),
            std::mem::transmute::<usize, ReleaseFeature>(release),
        )
    };
    // The model's folder, searched after the program's own; then the folder
    // of a Reflex 2 Frame Warp library the player has (`crate::framewarp`:
    // found and signed by NVIDIA, else none).
    let model = std::env::var("LARP_DLSS_PATH").ok().filter(|p| !p.trim().is_empty());
    let latewarp = crate::framewarp::latewarp_search_dir();
    // Kept for the run: NGX may look in the folders after init returns.
    let paths: &'static [*const u16] = Box::leak(
        model
            .iter()
            .chain(latewarp.iter())
            .map(|p| Box::leak(wide(p).into_boxed_slice()).as_ptr())
            .collect(),
    );
    let log = std::env::var_os("LARP_DLSS_LOG").is_some_and(|v| v == "1");
    let info: &'static CommonInfo = Box::leak(Box::new(CommonInfo {
        paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() },
        path_count: paths.len() as u32,
        internal: std::ptr::null_mut(),
        log: log.then_some(ngx_log as LogCallback),
        log_level: u32::from(log),
        other_sinks_off: false,
    }));
    // NGX writes its own files (logs) under this folder.
    let data = wide(&std::env::temp_dir().to_string_lossy());
    // A project identifier of ours (GUID form), engine "custom".
    const PROJECT: &std::ffi::CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
    // SAFETY: the export, with terminated strings, the live host device and
    // an information block that outlives the call.
    let result = unsafe {
        init(
            PROJECT.as_ptr().cast(),
            NGX_ENGINE_CUSTOM,
            c"1.0".as_ptr().cast(),
            data.as_ptr(),
            host.device.as_raw(),
            NGX_VERSION_API,
            info,
        )
    };
    if !succeeded(result) {
        return Err(format!("NGX init refused ({result:#x}; core {core})"));
    }
    let (layout, pointers) = probe(allocate, destroy).ok_or("NGX's parameter maps have neither known layout")?;
    let mut caps = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { get_capability(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!("NGX gave no capability parameters ({result:#x})"));
    }
    let map = Map { params: caps, layout };
    let available = map.get_i32(c"SuperSampling.Available");
    let old_driver = map.get_i32(c"SuperSampling.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSampling.FeatureInitResult");
    let rr_available = map.get_i32(c"SuperSamplingDenoising.Available");
    let rr_old_driver = map.get_i32(c"SuperSamplingDenoising.NeedsUpdatedDriver");
    let rr_init_result = map.get_i32(c"SuperSamplingDenoising.FeatureInitResult");
    // SAFETY: a map from `get_capability`, which the caller destroys.
    unsafe { destroy(caps) };
    let rr = if !pointers {
        Err("Ray Reconstruction: NGX's parameter maps did not read a pointer back as set".to_owned())
    } else if rr_old_driver.is_some_and(|v| v != 0) {
        Err("Ray Reconstruction needs a newer driver".to_owned())
    } else if rr_available != Some(1) {
        Err(format!(
            "Ray Reconstruction is not available (SuperSamplingDenoising.Available {rr_available:?}, FeatureInitResult              {rr_init_result:?}; its model, nvngx_dlssd.dll, is looked for in {})",
            model.as_deref().unwrap_or("the program's folder: LARP_DLSS_PATH unset")
        ))
    } else {
        Ok(())
    };
    if old_driver.is_some_and(|v| v != 0) {
        return Err("DLSS needs a newer driver".to_owned());
    }
    if available != Some(1) {
        return Err(format!(
            "DLSS is not available (SuperSampling.Available {available:?}, FeatureInitResult {init_result:?}; \
             model folder {})",
            model.as_deref().unwrap_or("none: LARP_DLSS_PATH unset")
        ));
    }
    if let Err(why) = &rr {
        missing(DLSS_RR, why);
    }
    let rr_line = match &rr {
        Ok(()) => format!("; Ray Reconstruction there (preset {})", crate::rr::preset_name(crate::rr::preset())),
        Err(why) => format!("; {why}"),
    };
    crate::rr::set_available(rr);
    let preset = preset();
    let negate_jitter = std::env::var("LARP_DLSS_JITTER").as_deref() == Ok("negate");
    let _ = NGX.set(Ngx {
        allocate,
        destroy,
        create,
        evaluate,
        release,
        layout,
        negate_jitter,
    });
    Ok(format!(
        "NGX core {core}, model folder {}, preset {}, parameter maps with {}{}{rr_line}",
        model.as_deref().unwrap_or("none (the program's own)"),
        if preset == 0 { "auto (by card)".to_owned() } else { preset_name(preset) },
        layout.name,
        if negate_jitter { ", jitter negated (LARP_DLSS_JITTER=negate)" } else { "" }
    ))
}

/// At the start, after [`prepare`] and before the title runs: where DLSS
/// Ray Reconstruction answers as asked, the title's denoisers it takes the
/// place of are held off for the run (`crate::rr::start`). The lines to
/// print.
pub fn rr_start() -> Vec<String> {
    if NGX.get().is_none() {
        return Vec::new();
    }
    crate::rr::start(asked_upscaler() == DLSS_RR)
}

/// The title's mode pick went through the detour: `picked` is what the
/// title's function gave, `answered` what the title is told.
pub fn mode_picked(picked: u32, answered: u32) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if picked != answered && !SAID.swap(true, Relaxed) {
        tracing::debug!(picked, answered, "upscaler: the title's mode pick answered with FidelityFX in place of its own, run by DLSS or FSR");
    }
    FORCED.fetch_add(u64::from(picked != answered), Relaxed);
}

/// A DLSS feature and the parameter map it is evaluated with. Released
/// when the last share goes: the context's, and each host list's that
/// evaluated it ([`crate::host::HostList::hold`]), let go once it has run.
struct Feature {
    handle: usize,
    params: usize,
    /// Render and output size it was made for.
    render: [u32; 2],
    output: [u32; 2],
    /// Made to find the exposure itself (the context's flag, or a dispatch
    /// without an exposure texture).
    auto_exposure: bool,
    /// Ray Reconstruction's (`crate::rr`), not super resolution's.
    rr: bool,
    /// Super resolution's preset ([`preset_for`]; 0 for Ray Reconstruction's).
    preset: u32,
    /// Ray Reconstruction's matrices, world to view then view to clip:
    /// NGX is given pointers into them and reads them in the evaluation.
    matrices: Mutex<[f32; 32]>,
    /// When this feature last evaluated, in [`crate::host::now_us`]'s microseconds; 0 before
    /// its first evaluation ([`gap_resets`]).
    last_evaluation_us: AtomicU64,
}

/// The longest gap between two evaluations of a feature whose history is kept
/// (`LARP_DLSS_GAP_RESET=1`): a pause or a load can sit between two dispatches while
/// the title still reports a normal frame time.
const MAX_HISTORY_GAP_US: u64 = 1_000_000;

/// `LARP_DLSS_GAP_RESET=1` (read once; off by default): a DLSS evaluation more than a second
/// after the feature's last restarts its history, as the title's own reset flag would.
/// Off, only the title's flag does.
fn gap_reset_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_DLSS_GAP_RESET").is_some_and(|v| v == "1"))
}

/// The white over the scene's mean that `LARP_DLSS_TONE=1` gives super resolution's colour
/// range. Steady night bench, preset M at a render scale of 0.5 against K at native (12-18,
/// sweep frames 60/147/265/321, 8-bit mean): untoned +4.3/+8.5/+5.1/+5.2 %; 4 (Ray
/// Reconstruction's `LARP_DLSS_RR_TONE=1`) -3.6/-1.6/-4.7/-2.8 %; 10 -0.7/+1.3/-2.4/-1.6 %,
/// as close as K itself at 0.5 (-1.4/-2.1/-1.0/-1.8 %).
const SUPER_TONE_WHITE: f32 = 10.0;

/// `LARP_DLSS_TONE` (read once; off by default): super resolution under presets M and L
/// ([`tones_preset`]) given the colour in a range that ends at 1, `c / (w + max(c))` with the
/// white `w` this factor times the scene's mean luminance, and its output given the range
/// back (`crate::rr::tone_in_super`, `crate::rr::tone_out`): `0` off, `1` on at
/// [`SUPER_TONE_WHITE`], another number that factor.
///
/// Why (12-18, bench-1218 steady night bench): M at a render scale of 0.5 came out 4-5 %
/// brighter in 8-bit level (lit areas 10-13 %) than preset K at native, and K at 0.5 as dark
/// as K at native, so the preset, not the scale. Over nine recorded frames of a held camera K
/// at native gave back 0.85 of the light it was given in pixels of 0.03-0.1 and 0.74 in
/// pixels of 0.1-0.3 (a mean taken in a compressed range, as with its auto-exposure); M at
/// 0.5 gave back 0.95 and 0.93 (a mean of linear light, which also keeps the sparks of thin
/// lit things such as railings, which then glow). The title's FidelityFX on the console
/// takes its mean in a compressed range too.
fn super_tone_factor() -> Option<f32> {
    static TONE: OnceLock<Option<f32>> = OnceLock::new();
    *TONE.get_or_init(|| crate::rr::parse_factor(std::env::var("LARP_DLSS_TONE").ok().as_deref(), false, SUPER_TONE_WHITE))
}

/// Whether super resolution of `preset` takes the compressed range of `LARP_DLSS_TONE`:
/// the second transformer's presets, M and L, which average linear light. K (and the older
/// models) compress the range themselves.
fn tones_preset(preset: u32) -> bool {
    matches!(preset, PRESET_M | PRESET_L)
}

/// The white over the scene's mean for a super resolution evaluation of `preset`
/// ([`super_tone_factor`], [`tones_preset`]); none: the colour as the title gives it.
fn super_tone(preset: u32) -> Option<f32> {
    // A test (`LARP_DLSS_TONE_ALL=1`): the range for K too, to see whether its dots on rain come from bright drops.
    static ALL: OnceLock<bool> = OnceLock::new();
    if *ALL.get_or_init(|| std::env::var("LARP_DLSS_TONE_ALL").is_ok_and(|v| v.trim() == "1")) {
        return super_tone_factor();
    }
    super_tone_of(super_tone_factor(), preset)
}

fn super_tone_of(factor: Option<f32>, preset: u32) -> Option<f32> {
    factor.filter(|_| tones_preset(preset))
}

/// Evaluations whose colour was given in the compressed range, and those the switch asked
/// for that ran without it (a pass or texture that could not be made, said by `crate::rr`).
static SUPER_TONED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counts a `LARP_DLSS_TONE` evaluation (`toned`: the range given), and says the first.
fn note_super_tone(preset: u32, factor: f32, toned: bool) {
    if SUPER_TONED[usize::from(!toned)].fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            preset = %preset_name(preset),
            white_over_mean = factor,
            toned,
            "DLSS: super resolution given the colour in a range that ends at 1 and its output the range back \
             (LARP_DLSS_TONE; the white this factor times the scene's mean), as preset K and the console's FidelityFX \
             take their mean"
        );
    }
}

/// Whether an evaluation at `now_us` comes more than [`MAX_HISTORY_GAP_US`] after the one at
/// `last_us` (0: none yet, a new feature has no history to restart).
fn gap_resets(last_us: u64, now_us: u64) -> bool {
    last_us != 0 && now_us.saturating_sub(last_us) > MAX_HISTORY_GAP_US
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = NGX.get() else { return };
        let _held = lock();
        // SAFETY: a handle and a map from the core, used by nothing that is
        // still to run (every list that evaluated it held a share).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = format_args!("{result:#x}"), "DLSS: a feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
        RELEASED.fetch_add(1, Relaxed);
    }
}

/// A context the title made.
struct Context {
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    feature: Mutex<Option<Arc<Feature>>>,
    /// What the last feature that could not be made was asked for (render
    /// and output size, auto exposure): not tried again as long as the
    /// title asks the same.
    refused: Mutex<Option<([u32; 2], [u32; 2], bool, bool)>>,
    /// Made for FSR: the runtime's side ([`crate::fsr`]); none, for DLSS.
    fsr: Option<crate::fsr::Context>,
    /// Made for DLSS Ray Reconstruction ([`DLSS_RR`]).
    rr: bool,
}

/// Since the start: features made and released, the detour's answers that
/// were not the title's.
static CREATED: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
static FORCED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: evaluations, failed evaluations or creations,
/// resets asked, dispatches with nothing recorded (no host list or
/// resource), dispatches without an exposure texture, queries by type
/// (phase count, jitter, memory, other), and descriptions not known.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
/// Of them, Ray Reconstruction's.
static RR_EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static NO_EXPOSURE: AtomicU64 = AtomicU64::new(0);
static QUERIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The last dispatch's render and output size.
static SIZES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// The jitter passed since the last report: x and y, least and most.
static JITTER: Mutex<Option<[f32; 4]>> = Mutex::new(None);
/// Diagnostics: the pre-exposure passed since the last report, least and
/// most, and how many were not finite.
#[cfg(feature = "diagnostics")]
static PRE_EXPOSURE: Mutex<Option<([f32; 2], u64)>> = Mutex::new(None);

/// Diagnostics: what a dispatch asks, as far as it stays the same from
/// frame to frame: the five resources (colour, depth, motion vectors,
/// exposure, output), the render and output sizes, a reset, and whether
/// the pre-exposure and the frame's time are finite and above 0.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Asked {
    resources: [usize; 5],
    sizes: [u32; 4],
    reset: bool,
    sound: [bool; 2],
}

/// Diagnostics: a line at each dispatch that asks something other than the
/// one before it ([`Asked`]), the first 200: the log then has the frame at
/// which the title changed a resource, asked a reset or passed a value no
/// evaluation can use (a picture that goes black and stays so after a
/// change of scene is one of these, or is not the upscaler's).
#[cfg(feature = "diagnostics")]
fn asked(now: Asked, pre_exposure: f32, frame_ms: f32) {
    static LAST: Mutex<Option<Asked>> = Mutex::new(None);
    static SAID: AtomicU64 = AtomicU64::new(0);
    {
        let mut p = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner());
        let p = p.get_or_insert(([f32::MAX, f32::MIN], 0));
        if pre_exposure.is_finite() {
            p.0 = [p.0[0].min(pre_exposure), p.0[1].max(pre_exposure)];
        } else {
            p.1 += 1;
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(now) {
        return;
    }
    let first = last.is_none();
    *last = Some(now);
    drop(last);
    if first || SAID.fetch_add(1, Relaxed) >= 200 {
        return;
    }
    let [colour, depth, vectors, exposure, output] = now.resources;
    tracing::debug!(
        frame = crate::frame::current(),
        colour = format_args!("{colour:#x}"),
        depth = format_args!("{depth:#x}"),
        motion_vectors = format_args!("{vectors:#x}"),
        exposure = format_args!("{exposure:#x}"),
        output = format_args!("{output:#x}"),
        render = format_args!("{}x{}", now.sizes[0], now.sizes[1]),
        upscale = format_args!("{}x{}", now.sizes[2], now.sizes[3]),
        reset = now.reset,
        pre_exposure,
        frame_ms,
        "upscaler: a dispatch asks other than the one before it"
    );
}

fn header_type(desc: *const u8) -> u64 {
    // SAFETY: the title passes a description, its type first.
    unsafe { desc.cast::<u64>().read_unaligned() }
}

fn read<T: Copy>(desc: *const u8, offset: usize) -> T {
    // SAFETY: a field of the description the title passed, by the layout
    // of `ffx_upscale.h`.
    unsafe { desc.add(offset).cast::<T>().read_unaligned() }
}

/// `ffxCreateContext(context, description, allocator)`: a context for the
/// upscaler taken ([`upscaler_of`]), fixed for its life; with the title's
/// own taken (the title took the FidelityFX path itself), for the default.
/// A context is written whatever the runtime answered: the title does not
/// test the result (`gctx_ffx_fsr_create_context_q`).
pub extern "system" fn create_context(context: *mut *mut c_void, desc: *const u8, _alloc: *const c_void) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: create context");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != CREATE_UPSCALE {
        once_unknown("create", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let upscaler = match upscaler_of(taken()) {
        OWN => [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(DLSS),
        u => u,
    };
    let (fsr, code) = match upscaler {
        FSR => {
            let (fsr, code) = crate::fsr::create(desc);
            (Some(fsr), code)
        }
        _ => (None, FFX_OK),
    };
    let ctx = Context {
        flags: read(desc, 0x10),
        max_render: [read(desc, 0x14), read(desc, 0x18)],
        max_upscale: [read(desc, 0x1C), read(desc, 0x20)],
        feature: Mutex::new(None),
        refused: Mutex::new(None),
        fsr,
        rr: upscaler == DLSS_RR,
    };
    tracing::info!(
        upscaler = name(upscaler),
        flags = format_args!("{:#x}", ctx.flags),
        hdr = ctx.flags & FFX_HDR != 0,
        depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0,
        auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0,
        max_render = format_args!("{}x{}", ctx.max_render[0], ctx.max_render[1]),
        max_upscale = format_args!("{}x{}", ctx.max_upscale[0], ctx.max_upscale[1]),
        "upscaler: the title made its FidelityFX context"
    );
    // SAFETY: the title's slot for the context.
    unsafe { context.write(Box::into_raw(Box::new(ctx)).cast()) };
    code
}

/// `ffxDestroyContext(context, allocator)`.
pub extern "system" fn destroy_context(context: *mut *mut c_void, _alloc: *const c_void) -> u32 {
    if context.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`; the title destroys it once.
    drop(unsafe { Box::from_raw(ctx.cast::<Context>()) });
    // SAFETY: the title's slot.
    unsafe { context.write(std::ptr::null_mut()) };
    tracing::debug!("upscaler: the title destroyed its FidelityFX context");
    FFX_OK
}

/// The jitter phase count answered to the title's FidelityFX query (`LARP_JITTER_PHASES`, 8 to 16;
/// unset: FSR's, 8 times the ratio of pixel areas, so 8 at native). The title does not take our
/// offsets: it makes its own R2 (plastic-number) sequence and only takes its length from this
/// answer. Cut at 8 terms that sequence's x lands on 4 places in pairs (0 / -0.02, 0.25 / 0.23,
/// 0.49 / 0.47, -0.26 / -0.28 of a pixel; logged 12-19), so the upscaler sees half the
/// horizontal sub-pixel places it does vertically. A longer cycle spreads them.
/// 12-20 house floor (jit.sh, jit2.sh): 16 changed the reflection patch's popping by -2 % and the
/// still floor not at all; at 32 both runs' gameplay cameras faced elsewhere at the floor stop
/// (ceiling, the player's neck) and the still flight flickered more: kept to 16 at most.
fn jitter_phases(default: i32) -> i32 {
    static ASKED: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        let v = std::env::var("LARP_JITTER_PHASES").ok().and_then(|t| t.trim().parse::<i32>().ok()).filter(|n| (8..=16).contains(n));
        if let Some(n) = v {
            tracing::info!("upscaler: the jitter phase count answered to the title is {n} (LARP_JITTER_PHASES; unset: 8 times the ratio of pixel areas)");
        }
        v
    });
    asked.unwrap_or(default)
}

/// FSR's Halton number (`ffx_fsr3upscaler.cpp` `halton`).
fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current = (current as f32 / base as f32).floor() as i32;
    }
    result
}

/// `ffxQuery(context, description)`: on an FSR context the runtime's
/// answer ([`crate::fsr::query`]), else answered here.
pub extern "system" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = if context.is_null() { std::ptr::null_mut() } else { unsafe { context.read() } };
    if !ctx.is_null() {
        // SAFETY: made by `create_context`, alive until the title destroys
        // it.
        let ctx = unsafe { &*ctx.cast::<Context>() };
        if let Some(fsr) = &ctx.fsr
            && let Some(code) = crate::fsr::query(fsr, desc)
        {
            let i = match header_type(desc) {
                QUERY_PHASE_COUNT => 0,
                QUERY_JITTER_OFFSET => 1,
                _ => 2,
            };
            QUERIES[i].fetch_add(1, Relaxed);
            return code;
        }
    }
    let desc = desc.cast_const();
    match header_type(desc) {
        QUERY_PHASE_COUNT => {
            QUERIES[0].fetch_add(1, Relaxed);
            let render: u32 = read(desc, 0x10);
            let display: u32 = read(desc, 0x14);
            let out: *mut i32 = read(desc, 0x18);
            if render == 0 || out.is_null() {
                return FFX_PARAMETER;
            }
            // As FSR: 8 times the ratio of pixel areas.
            let count = jitter_phases((8.0f32 * (display as f32 / render as f32).powf(2.0)) as i32);
            // SAFETY: the title's out pointer.
            unsafe { out.write(count) };
            FFX_OK
        }
        QUERY_JITTER_OFFSET => {
            QUERIES[1].fetch_add(1, Relaxed);
            let index: i32 = read(desc, 0x10);
            let count: i32 = read(desc, 0x14);
            let (x, y): (*mut f32, *mut f32) = (read(desc, 0x18), read(desc, 0x20));
            if count <= 0 || x.is_null() || y.is_null() {
                return FFX_PARAMETER;
            }
            let i = index.rem_euclid(count) + 1;
            // SAFETY: the title's out pointers.
            unsafe {
                x.write(halton(i, 2) - 0.5);
                y.write(halton(i, 3) - 0.5);
            }
            FFX_OK
        }
        QUERY_GPU_MEMORY => {
            QUERIES[2].fetch_add(1, Relaxed);
            let out: *mut u64 = read(desc, 0x10);
            if out.is_null() {
                return FFX_PARAMETER;
            }
            // SAFETY: `FfxApiEffectMemoryUsage`: total, aliasable.
            unsafe {
                out.write_unaligned(0);
                out.add(1).write_unaligned(0);
            }
            FFX_OK
        }
        other => {
            QUERIES[3].fetch_add(1, Relaxed);
            once_unknown("query", other);
            FFX_UNKNOWN_DESCTYPE
        }
    }
}

fn once_unknown(call: &str, kind: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(call, kind = format_args!("{kind:#x}"), "DLSS: a FidelityFX description of a kind not answered (said once)");
    }
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = format_args!("{result:#x}"),
            "DLSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// The perf-quality value for a render-to-output ratio. A size on the
/// title's grid ([`GRID`]) lies a little to either side of its mode's
/// ratio.
fn perf_quality(ratio: f32) -> i32 {
    match ratio {
        r if r >= 0.98 => 5,  // DLAA
        r if r >= 0.65 => 2,  // MaxQuality (0.667)
        r if r >= 0.57 => 1,  // Balanced (0.58)
        r if r >= 0.49 => 0,  // MaxPerf (0.5)
        _ => 3,               // UltraPerformance (0.333)
    }
}

/// Ray Reconstruction's preset hints, one per quality mode.
const RR_PRESET_HINTS: [&std::ffi::CStr; 6] = [
    c"RayReconstruction.Hint.Render.Preset.DLAA",
    c"RayReconstruction.Hint.Render.Preset.Quality",
    c"RayReconstruction.Hint.Render.Preset.Balanced",
    c"RayReconstruction.Hint.Render.Preset.Performance",
    c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
    c"RayReconstruction.Hint.Render.Preset.UltraQuality",
];

/// Makes a feature on `list` for a render size up to `render` and an output
/// of `output`.
fn make_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    rr: bool,
    preset: u32,
) -> Option<Feature> {
    let _zone = larp_tracy::zone!("upscaler: make the feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        once_failed("allocating a parameter map", result);
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let quality = perf_quality(render[0] as f32 / output[0].max(1) as f32);
    let mut flags = 0;
    if ctx.flags & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ctx.flags & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if ctx.flags & FFX_MV_JITTERED != 0 {
        flags |= DLSS_MV_JITTERED;
    }
    if ctx.flags & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    if rr {
        // `NGX_D3D12_CREATE_DLSSD_EXT`: the unified denoiser, roughness in
        // the normals' alpha, the hardware depth as given.
        map.set_i32(c"DLSS.Denoise.Mode", 1);
        map.set_u32(c"DLSS.Roughness.Mode", 1);
        map.set_u32(c"DLSS.Use.HW.Depth", 1);
        for hint in RR_PRESET_HINTS {
            map.set_u32(hint, crate::rr::preset());
        }
    } else {
        for hint in [
            c"DLSS.Hint.Render.Preset.DLAA",
            c"DLSS.Hint.Render.Preset.Quality",
            c"DLSS.Hint.Render.Preset.Balanced",
            c"DLSS.Hint.Render.Preset.Performance",
            c"DLSS.Hint.Render.Preset.UltraPerformance",
            c"DLSS.Hint.Render.Preset.UltraQuality",
        ] {
            map.set_u32(hint, preset);
        }
    }
    let mut handle = std::ptr::null_mut();
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the DLSS feature is made");
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let feature = if rr { NGX_FEATURE_RAY_RECONSTRUCTION } else { NGX_FEATURE_SUPER_SAMPLING };
    let mut result = unsafe { (ngx.create)(list, feature, params, &mut handle) };
    if rr && (!succeeded(result) || handle.is_null()) && crate::rr::refuse_newest() {
        // The newest model (F) not in this DLL: NVIDIA's pick.
        for hint in RR_PRESET_HINTS {
            map.set_u32(hint, crate::rr::preset());
        }
        handle = std::ptr::null_mut();
        // SAFETY: as above.
        result = unsafe { (ngx.create)(list, feature, params, &mut handle) };
    }
    memory("right after the DLSS feature is made");
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        once_failed(if rr { "creating the Ray Reconstruction feature" } else { "creating the feature" }, result);
        if rr {
            crate::rr::give_up(format!("NGX did not make its feature ({result:#x})"));
        }
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    if !rr {
        MADE_PRESET.store(preset, Relaxed);
    }
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = if rr { crate::rr::preset_name(crate::rr::preset()) } else { preset_name(preset) },
        flags = format_args!("{flags:#x}"),
        "{}",
        if rr { "DLSS: Ray Reconstruction feature made" } else { "DLSS: feature made" }
    );
    Some(Feature {
        handle: handle as usize,
        params: params as usize,
        render,
        output,
        auto_exposure,
        rr,
        preset: if rr { 0 } else { preset },
        matrices: Mutex::new([0.0; 32]),
        last_evaluation_us: AtomicU64::new(0),
    })
}

/// A title resource's host copy, made readable as a draw's shader view is
/// (`draw.rs` `readable`): the title hands its upscaler inputs in a layout
/// shaders read them in.
fn input(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    input_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`input`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn input_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    if resource.is_null() {
        return None;
    }
    let aliased = crate::resource::alias_of(resource).is_some_and(|source| crate::texture::alias(list, resource, source));
    #[cfg(feature = "diagnostics")]
    if !aliased
        && let Some(t) = crate::resource::host_resource(resource)
        && crate::texture::title_written(t)
    {
        crate::texture::used(resource);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = aliased;
    crate::list::uses(list, resource, NON_PIXEL_SHADER_RESOURCE);
    crate::resource::host_resource(resource)
}

/// The output's host copy: the title hands its upscaler an output in the
/// unordered access layout.
fn output(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    output_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`output`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn output_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const UNORDERED_ACCESS: u32 = 0x8;
    if resource.is_null() {
        return None;
    }
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    crate::resource::host_resource(resource)
}

/// Which of the title's FidelityFX masks DLSS takes as its bias-current-colour mask
/// (`LARP_DLSS_BIAS_MASK`: `reactive`, the default, or `composition`; `none`, `0` or `off`, none):
/// where it is set, DLSS leans on the frame's own colour over its history, as the console's
/// FidelityFX does with the title's reactive mask. The reactive mask is the default since 12-15:
/// it is the one of the two that lowers the history's weight in FidelityFX, and DLSS's one input
/// of that kind takes the same 0-1 meaning; the transparency-and-composition mask mostly steers
/// FidelityFX's locks, which DLSS has none of. (No A/B ever recorded a reason against; 12-08's
/// "moving shadows ghost at times" was the reason to try it.) In every logged run (17, 12-09 and
/// 12-10) the title passed neither mask, so this changes nothing there: a mask the title names is
/// given, none is not made up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BiasMask {
    Reactive,
    Composition,
}

fn bias_mask() -> Option<BiasMask> {
    static ON: std::sync::OnceLock<Option<BiasMask>> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LARP_DLSS_BIAS_MASK").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "none" | "0" | "off" => None,
        "composition" => Some(BiasMask::Composition),
        _ => Some(BiasMask::Reactive),
    })
}

/// `LARP_DLSS_EXPOSURE_SCALE=<1/64..64>` (read once; 1 by default): super resolution's exposure times this. Why: the
/// title asks for the upscaler's own exposure, one for the whole frame, so at night the lamps set it and DLSS model K
/// takes the grain of a dark road for noise once the camera moves (r67-road-k against r67-road-rr, 12-22).
fn exposure_scale() -> f32 {
    static VALUE: OnceLock<f32> = OnceLock::new();
    *VALUE.get_or_init(|| {
        let asked = std::env::var("LARP_DLSS_EXPOSURE_SCALE").ok().and_then(|v| v.trim().parse::<f32>().ok());
        asked.filter(|v| v.is_finite() && *v > 0.0).map_or(1.0, |v| v.clamp(1.0 / 64.0, 64.0))
    })
}

/// `LARP_DLSS_BIAS_TEST=<0..1>` (read once; none by default): that value as DLSS's bias mask over the whole frame.
fn bias_test() -> Option<f32> {
    static VALUE: OnceLock<Option<f32>> = OnceLock::new();
    *VALUE.get_or_init(|| std::env::var("LARP_DLSS_BIAS_TEST").ok()?.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0))
}

/// Whether an upscaler can be given a dispatch of these sizes: none of the
/// render or output sides is zero (a minimised window, a load, a resolution
/// change). A dispatch with one records nothing: the runtimes' answer to it
/// is not known.
pub(crate) fn sizes_usable(render: [u32; 2], upscale: [u32; 2]) -> bool {
    !render.contains(&0) && !upscale.contains(&0)
}

/// A dispatch left out for its sizes ([`sizes_usable`], `crate::fsr`'s limit),
/// said once; the caller counts it with those that recorded nothing. The
/// output keeps what it had.
pub(crate) fn refuse_sizes(upscaler: &str, render: [u32; 2], upscale: [u32; 2]) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(
            upscaler,
            render = format_args!("{}x{}", render[0], render[1]),
            upscale = format_args!("{}x{}", upscale[0], upscale[1]),
            "upscaler: a dispatch of sizes the upscaler cannot take recorded nothing, and the output keeps what it had \
             (said once; counted)"
        );
    }
}

/// `ffxDispatch(context, description)`: on an FSR context the runtime's
/// dispatch ([`crate::fsr::dispatch`]), else DLSS evaluated where the
/// title's list stands.
pub extern "system" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: evaluate");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != DISPATCH_UPSCALE {
        once_unknown("dispatch", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`, alive until the title destroys it.
    let ctx = unsafe { &*ctx.cast::<Context>() };
    let title_list = read::<usize>(desc, 0x10) as This;
    // `FfxApiResource`: the resource first, 0x30 bytes each.
    let resource = |offset: usize| read::<usize>(desc, offset) as This;
    let (color, depth, vectors, exposure, out) =
        (resource(0x18), resource(0x48), resource(0x78), resource(0xA8), resource(0x138));
    // FidelityFX's two masks: reactive (where the history should count less: particles, blended
    // surfaces) and transparency-and-composition. DLSS has one such input, its bias-current-colour
    // mask ([`bias_mask`]); without it the title's masks go unread under DLSS.
    let (reactive, composition) = (resource(0xD8), resource(0x108));
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                reactive = !reactive.is_null(),
                composition = !composition.is_null(),
                bias_mask = ?bias_mask(),
                "upscaler: the title's FidelityFX masks at its first dispatch (under DLSS the one named by bias_mask is its \
                 bias-current-colour mask; Reactive by default, as the console's FidelityFX reads it; \
                 LARP_DLSS_BIAS_MASK=none for none)"
            );
        }
    }
    let mut jitter: [f32; 2] = [read(desc, 0x168), read(desc, 0x16C)];
    if ctx.fsr.is_none() && NGX.get().is_some_and(|ngx| ngx.negate_jitter) {
        jitter = [-jitter[0], -jitter[1]];
    }
    let scale: [f32; 2] = [read(desc, 0x170), read(desc, 0x174)];
    let render: [u32; 2] = [read(desc, 0x178), read(desc, 0x17C)];
    let upscale: [u32; 2] = [read(desc, 0x180), read(desc, 0x184)];
    let frame_ms: f32 = read(desc, 0x190);
    let pre_exposure: f32 = read(desc, 0x194);
    let reset = read::<u8>(desc, 0x198) != 0;
    let dispatch_flags: u32 = read(desc, 0x1AC);
    if dispatch_flags != 0 && ctx.fsr.is_none() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(flags = format_args!("{dispatch_flags:#x}"), "DLSS: a dispatch has FidelityFX flags DLSS has no input for (said once)");
        }
    }
    for (i, v) in render.iter().chain(&upscale).enumerate() {
        SIZES[i].store(*v, Relaxed);
    }
    if render[0] > 0 && upscale[0] > 0 {
        set_stream_scale((upscale[0] as f32 / render[0] as f32 * stream_finer()).clamp(1.0, 4.0));
    }
    seen(jitter, scale, render, reset);
    {
        let mut j = JITTER.lock().unwrap_or_else(|e| e.into_inner());
        let j = j.get_or_insert([f32::MAX, f32::MIN, f32::MAX, f32::MIN]);
        *j = [j[0].min(jitter[0]), j[1].max(jitter[0]), j[2].min(jitter[1]), j[3].max(jitter[1])];
    }
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                jitter = format_args!("{} {}", jitter[0], jitter[1]),
                motion_scale = format_args!("{} {}", scale[0], scale[1]),
                frame_ms,
                pre_exposure,
                reset,
                exposure_given = !exposure.is_null(),
                upscaler = if ctx.fsr.is_some() { "FSR" } else { "DLSS" },
                "upscaler: the title's first upscaler dispatch"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    asked(
        Asked {
            resources: [color, depth, vectors, exposure, out].map(|r| r as usize),
            sizes: [render[0], render[1], upscale[0], upscale[1]],
            reset,
            sound: [pre_exposure.is_finite() && pre_exposure > 0.0, frame_ms.is_finite() && frame_ms > 0.0],
        },
        pre_exposure,
        frame_ms,
    );
    if let Some(fsr) = &ctx.fsr {
        return crate::fsr::dispatch(fsr, ctx.flags, desc, title_list);
    }
    let Some(ngx) = NGX.get() else { return FFX_ERROR };
    // Before anything is recorded and before the feature is looked for: a side
    // of zero refuses this dispatch only. Answered as the FidelityFX API
    // answers a bad parameter, which the title handles.
    if !sizes_usable(render, upscale) {
        SKIPPED.fetch_add(1, Relaxed);
        refuse_sizes("DLSS", render, upscale);
        return FFX_PARAMETER;
    }
    let mut code = FFX_ERROR;
    let mut ran = false;
    let (title_depth, title_vectors) = (depth, vectors);
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        let found = (input(list, color), input(list, depth), input(list, vectors), output(list, out));
        let (Some(color), Some(depth), Some(vectors), Some(out)) = found else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    colour = found.0.is_some(),
                    depth = found.1.is_some(),
                    motion_vectors = found.2.is_some(),
                    output = found.3.is_some(),
                    "DLSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                     output keeps what it had (said once; counted)"
                );
            }
            return;
        };
        let exposure = input(list, exposure);
        let bias = match bias_mask() {
            Some(BiasMask::Reactive) => input(list, reactive),
            Some(BiasMask::Composition) => input(list, composition),
            None => None,
        };
        if exposure.is_none() {
            NO_EXPOSURE.fetch_add(1, Relaxed);
        }
        // The card's time of NGX's passes (its evaluation, and a feature made
        // on this list) in a stretch of its own: unmarked, it went to the
        // title's dispatch ahead of it. On 12-10 the ~0.7 ms of CS_MainBlur
        // (03c01507) in LARP_CARD_TIMES was DLSS's 14 passes; the blur's own
        // dispatch is ~30 us in Nsight.
        crate::cardzones::mark(list, 0x4e47_5845_0000_0003, || std::borrow::Cow::Borrowed("layer: DLSS (NGX) evaluation"));
        let raw = list.list.as_raw();
        let wanted_render = feature_render(ctx.max_render, render, upscale);
        // Ray Reconstruction where the context was made for it, until it is
        // given up for the run (super resolution then).
        let wants_rr = ctx.rr && crate::rr::available();
        // The feature for these sizes, made on this list if it is not yet.
        // NGX's creation records into the list (`make_feature`), failed or
        // not: the list's state is NGX's from then on.
        let mut made_here = false;
        let (feature, old) = {
            let mut slot = ctx.feature.lock().unwrap_or_else(|e| e.into_inner());
            // With no exposure texture the feature finds the exposure (Ray
            // Reconstruction takes none: NVIDIA's guide, 3.7).
            let auto_exposure = !wants_rr && (ctx.flags & FFX_AUTO_EXPOSURE != 0 || exposure.is_none());
            let preset = if wants_rr { 0 } else { preset_for(wanted_render, upscale) };
            let fits = slot.as_ref().is_some_and(|f| {
                f.output == upscale
                    && render[0] <= f.render[0]
                    && render[1] <= f.render[1]
                    && (f.auto_exposure || !auto_exposure)
                    && f.rr == wants_rr
                    && f.preset == preset
            });
            let asked = (wanted_render, upscale, auto_exposure, wants_rr);
            let mut refused = ctx.refused.lock().unwrap_or_else(|e| e.into_inner());
            if fits {
                (slot.clone(), None)
            } else if *refused == Some(asked) {
                (None, slot.take())
            } else {
                made_here = true;
                let made = {
                    let _held = lock();
                    make_feature(ngx, ctx, raw, wanted_render, upscale, auto_exposure, wants_rr, preset)
                };
                *refused = made.is_none().then_some(asked);
                let feature = made.map(Arc::new);
                let old = std::mem::replace(&mut *slot, feature.clone());
                (feature, old)
            }
        };
        // The context's share of a feature replaced goes outside the lock.
        drop(old);
        let Some(feature) = feature else {
            if made_here {
                // A failed creation may have set heaps, a root signature or
                // a pipeline of NGX's: the title's next draw sets its own.
                state.after_foreign(list);
            }
            return;
        };
        // Ray Reconstruction's guides, written by a pass of ours just
        // before the evaluation (`crate::rr`).
        let planes: [f32; 2] = [read(desc, 0x19C), read(desc, 0x1A0)];
        let fov: f32 = read(desc, 0x1A4);
        let depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0;
        // The title's reset, kept only where its camera cut (`LARP_TITLE_RESET_FILTER`, on unless `0`): for the
        // evaluation and for frame generation.
        let reset = crate::titlereset::filtered(reset, planes, fov, depth_inverted);
        let guides = if feature.rr {
            // SAFETY: the host texture of the title's depth, alive while the
            // title's resource is, through this call.
            let depth_texture = unsafe { ID3D12Resource::from_raw_borrowed(&depth) };
            let camera = crate::dlssfg::camera_now(planes, fov, depth_inverted);
            let made = depth_texture.and_then(|d| crate::rr::guides(list, state, d, render, depth_inverted, camera.as_ref()));
            if made.is_none() {
                // Nothing to evaluate with: the output keeps what it had,
                // and super resolution answers from the next dispatch.
                crate::rr::give_up("its guides could not be made".to_owned());
                SKIPPED.fetch_add(1, Relaxed);
                state.after_foreign(list);
                return;
            }
            made
        } else {
            None
        };
        // A test: the same mask value everywhere, to see what a mask can do (`LARP_DLSS_BIAS_TEST=<0..1>`).
        let even = if bias.is_none() && !feature.rr { bias_test().and_then(|v| crate::rr::even_mask(list, render, v)) } else { None };
        if let Some(t) = &even {
            list.keep(t);
        }
        let bias = bias.or(even.as_ref().map(|t| t.as_raw()));
        // A long gap since this feature's last evaluation restarts its history (off by default).
        // The stamp is taken on every evaluation, the title's own resets included.
        let now_us = crate::host::now_us().max(1);
        let last_us = feature.last_evaluation_us.swap(now_us, Relaxed);
        let reset = reset || (gap_reset_on() && gap_resets(last_us, now_us));
        // The colour before transparency, where taken (`crate::rr`).
        let before = if guides.is_some() { crate::rr::before_transparency_for(color) } else { None };
        // Ray Reconstruction's colour with the gaps in foliage held, and in a
        // range that ends at 1, where asked (`crate::rr::tone_in`): ours to
        // give it, and maybe its output.
        let toned = if feature.rr {
            // SAFETY: the host textures of the title's colour, output and
            // depth, alive while the title's resources are, through this call.
            let (c, o, d) = unsafe {
                (
                    ID3D12Resource::from_raw_borrowed(&color),
                    ID3D12Resource::from_raw_borrowed(&out),
                    ID3D12Resource::from_raw_borrowed(&depth),
                )
            };
            c.zip(o).and_then(|(c, o)| {
                crate::rr::tone_in(list, state, c, o, d, depth_inverted, render, upscale, reset)
            })
        } else {
            // Super resolution's colour in a range that ends at 1 under the
            // presets that average linear light (`LARP_DLSS_TONE`), with the
            // gaps in foliage and lone bright pixels held where asked
            // (`LARP_DLSS_GAPS`, `LARP_DLSS_SPARKS`).
            let factor = super_tone(feature.preset);
            // SAFETY: the host textures of the title's colour, output and
            // depth, alive while the title's resources are, through this call.
            let (c, o, d) = unsafe {
                (
                    ID3D12Resource::from_raw_borrowed(&color),
                    ID3D12Resource::from_raw_borrowed(&out),
                    ID3D12Resource::from_raw_borrowed(&depth),
                )
            };
            let toned = c
                .zip(o)
                .and_then(|(c, o)| crate::rr::tone_in_super(list, state, c, o, d, depth_inverted, render, upscale, reset, factor));
            if let Some(factor) = factor {
                note_super_tone(feature.preset, factor, toned.is_some());
            }
            toned
        };
        let given_color = toned.as_ref().and_then(|t| t.colour.as_ref()).map_or(color, |c| c.as_raw());
        let given_out = toned.as_ref().and_then(|t| t.output.as_ref()).map_or(out, |o| o.as_raw());
        let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
        let result = {
            let _held = lock();
            let mut matrices = feature.matrices.lock().unwrap_or_else(|e| e.into_inner());
            map.set_resource(c"Color", given_color);
            map.set_resource(c"Output", given_out);
            map.set_resource(c"Depth", depth);
            map.set_resource(c"MotionVectors", vectors);
            map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", bias.unwrap_or(std::ptr::null_mut()));
            map.set_u32(c"DLSS.Input.Bias.Current.Color.Subrect.Base.X", 0);
            map.set_u32(c"DLSS.Input.Bias.Current.Color.Subrect.Base.Y", 0);
            map.set_resource(
                c"ExposureTexture",
                if feature.rr { std::ptr::null_mut() } else { exposure.unwrap_or(std::ptr::null_mut()) },
            );
            if let Some(g) = &guides {
                map.set_resource(c"DLSS.Input.DiffuseAlbedo", g.diffuse.as_raw());
                map.set_resource(c"DLSS.Input.SpecularAlbedo", g.specular.as_raw());
                map.set_resource(c"GBuffer.Normals", g.normals.as_raw());
                map.set_resource(c"GBuffer.Roughness", std::ptr::null_mut());
                map.set_resource(c"DLSSD.SpecularHitDistance", g.hit.as_ref().map_or(std::ptr::null_mut(), |h| h.as_raw()));
                map.set_resource(c"DLSSD.ColorBeforeTransparency", before.as_ref().map_or(std::ptr::null_mut(), |b| b.as_raw()));
                map.set_resource(c"DLSSD.ColorAfterTransparency", if before.is_some() { color } else { std::ptr::null_mut() });
                if let Some(b) = &before {
                    list.keep(b);
                }
                for base in [
                    c"DLSS.Input.DiffuseAlbedo.Subrect.Base.X",
                    c"DLSS.Input.DiffuseAlbedo.Subrect.Base.Y",
                    c"DLSS.Input.SpecularAlbedo.Subrect.Base.X",
                    c"DLSS.Input.SpecularAlbedo.Subrect.Base.Y",
                    c"DLSS.Input.Normals.Subrect.Base.X",
                    c"DLSS.Input.Normals.Subrect.Base.Y",
                    c"DLSS.Input.Roughness.Subrect.Base.X",
                    c"DLSS.Input.Roughness.Subrect.Base.Y",
                    c"DLSSD.SpecularHitDistance.Subrect.Base.X",
                    c"DLSSD.SpecularHitDistance.Subrect.Base.Y",
                ] {
                    map.set_u32(base, 0);
                }
                match g.matrices {
                    Some(m) => {
                        *matrices = m;
                        map.set_ptr(c"WorldToViewMatrix", matrices[..16].as_ptr().cast());
                        map.set_ptr(c"ViewToClipMatrix", matrices[16..].as_ptr().cast());
                    }
                    None => {
                        map.set_ptr(c"WorldToViewMatrix", std::ptr::null());
                        map.set_ptr(c"ViewToClipMatrix", std::ptr::null());
                    }
                }
            }
            let safe_jitter = sanitize_jitter(jitter);
            let safe_scale = sanitize_mv_scale(scale);
            let (safe_pre_exposure, safe_frame_ms) = sanitize_scalars(pre_exposure, frame_ms);
            map.set_f32(c"Jitter.Offset.X", safe_jitter[0]);
            map.set_f32(c"Jitter.Offset.Y", safe_jitter[1]);
            map.set_f32(c"MV.Scale.X", safe_scale[0]);
            map.set_f32(c"MV.Scale.Y", safe_scale[1]);
            map.set_i32(c"Reset", i32::from(reset));
            map.set_f32(c"Sharpness", 0.0);
            map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
            map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
            map.set_f32(c"DLSS.Pre.Exposure", safe_pre_exposure);
            map.set_f32(c"DLSS.Exposure.Scale", if feature.rr { 1.0 } else { exposure_scale() });
            map.set_f32(c"FrameTimeDeltaInMsec", safe_frame_ms);
            // SAFETY: an open host list, a live feature and its map; the
            // matrices it points at are held through the call.
            // (The limit-study probe's `flag=nodlss`: the evaluation left out, its output as it was.)
            // The card's time by what ran: NVIDIA's evaluation apart from our passes before it.
            crate::cardzones::own(
                list,
                if feature.rr { "layer: DLSS Ray Reconstruction's evaluation (NGX)" } else { "layer: DLSS evaluation (NGX)" },
            );
            let result = if crate::perfprobe::nodlss() {
                1
            } else {
                unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) }
            };
            drop(matrices);
            result
        };
        // NGX left the list in a state of its own.
        state.after_foreign(list);
        let rr = feature.rr;
        // The list's run needs the feature: released only after it.
        list.hold(Box::new(feature));
        // The output given its range back, and the tone passes' turn, whatever
        // the evaluation did (`crate::rr::tone_out`).
        if let Some(t) = &toned
            // SAFETY: the host texture of the title's output, alive while the
            // title's resource is, through this call.
            && let Some(output) = unsafe { ID3D12Resource::from_raw_borrowed(&out) }
        {
            crate::rr::tone_out(list, state, t, output, upscale, succeeded(result));
        }
        if succeeded(result) {
            EVALUATED.fetch_add(1, Relaxed);
            RESETS.fetch_add(u64::from(reset), Relaxed);
            code = FFX_OK;
            if rr {
                RR_EVALUATED.fetch_add(1, Relaxed);
                crate::rr::evaluated(pre_exposure);
            }
            crate::sharpen::record(list, state, out, ctx.flags & FFX_HDR != 0);
            if rr
                // SAFETY: the host texture of the title's output, alive while
                // the title's resource is, through this call.
                && let Some(output) = unsafe { ID3D12Resource::from_raw_borrowed(&out) }
            {
                // SAFETY: as the output: the host texture of the title's colour.
                let given = unsafe { ID3D12Resource::from_raw_borrowed(&color) };
                crate::rr::show_over(list, state, output, given, render, upscale);
            }
            // The frame's depth, motion vectors and camera, for the frame
            // generated at its present.
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: title_depth,
                    vectors: title_vectors,
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset,
                    planes,
                    fov,
                    depth_inverted,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            );
        } else {
            once_failed("evaluating", result);
        }
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                list = format_args!("{:#x}", title_list as usize),
                "DLSS: a dispatch recorded nothing; the list the title named has no host list, and the output keeps \
                 what it had (said once; counted)"
            );
        }
    }
    code
}

// SAFETY: two integers that name NGX objects; they are used under `LOCK`.
unsafe impl Send for Feature {}
// SAFETY: as above.
unsafe impl Sync for Feature {}

/// The render size a DLSS feature is made for: the context's largest
/// render size, held to the output (an upscaler never renders more than it
/// shows, and NGX refuses a feature whose render size is larger than its
/// output), and never smaller than this dispatch's render size.
///
/// Ported from larpcity/larp ed28be4c (#6894).
fn feature_render(max_render: [u32; 2], render: [u32; 2], output: [u32; 2]) -> [u32; 2] {
    std::array::from_fn(|i| max_render[i].min(output[i]).max(render[i]))
}

#[cfg(test)]
#[test]
fn a_feature_renders_at_most_the_output_and_at_least_the_dispatch() {
    // The usual case: the context's largest render size, under the output.
    assert_eq!(feature_render([1707, 960], [1280, 720], [2560, 1440]), [1707, 960]);
    // A context declared larger than its output: held to the output.
    assert_eq!(feature_render([3840, 2160], [1707, 960], [2560, 1440]), [2560, 1440]);
    // A dispatch past the context's largest: the dispatch's size.
    assert_eq!(feature_render([1280, 720], [1707, 960], [2560, 1440]), [1707, 960]);
    // Native: the output.
    assert_eq!(feature_render([2560, 1440], [2560, 1440], [2560, 1440]), [2560, 1440]);
}

/// The report's line (diagnostics builds): what was counted since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if NGX.get().is_none() && !crate::fsr::ready() {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    let jitter = JITTER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let jitter = jitter.map_or("none".to_owned(), |j| format!("x {:.3}..{:.3}, y {:.3}..{:.3}", j[0], j[1], j[2], j[3]));
    let s: Vec<u32> = SIZES.iter().map(|v| v.load(Relaxed)).collect();
    let pre = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let pre = pre.map_or("none".to_owned(), |(p, bad)| format!("{}..{}, {bad} not finite", p[0], p[1]));
    let fsr = crate::fsr::report(frames);
    tracing::debug!(
        "  upscaler (LARP_UPSCALER) per frame: DLSS {:.2} evaluated ({:.2} Ray Reconstruction), {:.2} failed, {:.2} resets, {:.2} dispatches \
         with nothing recorded (no host list or resource), {:.2} without an exposure texture; {fsr}; queries {:.2} \
         phase counts, {:.2} jitters, {:.2} memory, {:.2} other; jitter passed {jitter}; pre-exposure passed {pre}; \
         last render {}x{}, output {}x{}; since the start {} DLSS features made, {} released, {} mode picks answered \
         with FidelityFX",
        per(&EVALUATED),
        per(&RR_EVALUATED),
        per(&FAILED),
        per(&RESETS),
        per(&SKIPPED),
        per(&NO_EXPOSURE),
        per(&QUERIES[0]),
        per(&QUERIES[1]),
        per(&QUERIES[2]),
        per(&QUERIES[3]),
        s[0],
        s[1],
        s[2],
        s[3],
        CREATED.load(Relaxed),
        RELEASED.load(Relaxed),
        FORCED.load(Relaxed),
    );
}

/// What the title gives its upscaler, said in a release build too: its
/// first 64 jitter offsets in a row (the sequence and its length, which the
/// title makes itself: it asks no FidelityFX query), and every 1800
/// dispatches the resets, the jitter's range, the motion vectors' scale and
/// the render size of that stretch.
fn seen(jitter: [f32; 2], scale: [f32; 2], render: [u32; 2], reset: bool) {
    struct Seen {
        first: Vec<[f32; 2]>,
        count: u64,
        resets: u64,
        range: [f32; 4],
    }
    static SEEN: Mutex<Seen> =
        Mutex::new(Seen { first: Vec::new(), count: 0, resets: 0, range: [f32::MAX, f32::MIN, f32::MAX, f32::MIN] });
    const FIRST: usize = 64;
    const SPAN: u64 = 1800;
    let mut s = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if s.first.len() < FIRST {
        s.first.push(jitter);
        if s.first.len() == FIRST {
            let list: Vec<String> = s.first.iter().map(|j| format!("{:.4},{:.4}", j[0], j[1])).collect();
            tracing::info!("upscaler: the title's first {FIRST} jitter offsets (x,y): {}", list.join(" "));
        }
    }
    s.count += 1;
    s.resets += u64::from(reset);
    s.range = [s.range[0].min(jitter[0]), s.range[1].max(jitter[0]), s.range[2].min(jitter[1]), s.range[3].max(jitter[1])];
    if s.count % SPAN == 0 {
        tracing::info!(
            dispatches = SPAN,
            resets = s.resets,
            jitter = format_args!("x {:.3}..{:.3}, y {:.3}..{:.3}", s.range[0], s.range[1], s.range[2], s.range[3]),
            motion_scale = format_args!("{} {}", scale[0], scale[1]),
            render = format_args!("{}x{}", render[0], render[1]),
            streamer_scales = %streamer_scales(),
            "upscaler: the title's dispatches of the last stretch"
        );
        s.resets = 0;
        s.range = [f32::MAX, f32::MIN, f32::MAX, f32::MIN];
    }
}

/// The texture streamer's s and s squared now, or "not followed".
fn streamer_scales() -> String {
    match STREAM_SCALES.load(Relaxed) {
        0 => "not followed".to_owned(),
        // SAFETY: two floats of the title's mapped image (`stream_scale_at`).
        at => unsafe {
            format!("{} {}", (at as *const f32).read_volatile(), (at as *const f32).add(1).read_volatile())
        },
    }
}

/// For `crate::texwatch`'s line: the last dispatch's render and output size
/// (zeros before the first on the path DLSS or FSR answers), and what the
/// title's texture streamer scales its bands by, as the title holds them
/// now: the projected scale at 3840x2160, the streaming viewport's, s and s
/// squared (`larp_game::hooks` `MipCounts::scales`: s and s squared are at
/// [`STREAM_SCALES`], the two before them the eight bytes below). The
/// viewport's over the one at 3840x2160 says what picture size the title
/// streams for; s is 1 unless the streamer is aimed at the output
/// ([`set_stream_scale`]). `None`: not followed on this build.
pub(crate) fn watch() -> ([u32; 4], Option<[f32; 4]>) {
    let sizes = std::array::from_fn(|i| SIZES[i].load(Relaxed));
    let scales = match STREAM_SCALES.load(Relaxed) {
        0 => None,
        // SAFETY: four floats of the title's mapped image (`stream_scale_at`
        // names the third), written by its streaming tick and read here as
        // figures for a log line.
        at => Some(unsafe { ((at - 8) as *const [f32; 4]).read_volatile() }),
    };
    (sizes, scales)
}

/// Replaces non-finite jitter offsets with `0.0` before passing to NGX.
fn sanitize_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v } else { 0.0 })
}

/// Replaces zero (`±0.0`) or non-finite motion-vector scale components with `1.0`
/// before passing to NGX, preserving valid negative scales.
fn sanitize_mv_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

/// Replaces non-positive/non-finite pre-exposure and negative/non-finite frame deltas.
fn sanitize_scalars(pre_exposure: f32, frame_ms: f32) -> (f32, f32) {
    let pre = if pre_exposure.is_finite() && pre_exposure > 0.0 { pre_exposure } else { 1.0 };
    let delta = if frame_ms.is_finite() && frame_ms >= 0.0 { frame_ms } else { 16.667 };
    (pre, delta)
}

#[cfg(test)]
mod preset_tests {
    use super::{lit_scale, rtx_generation, sanitize_jitter, sanitize_mv_scale, sanitize_scalars, sized};

    #[test]
    fn native_renders_the_output_itself_and_scaled_sizes_whole_tiles() {
        assert_eq!(sized(1920, 1080, 1.0), (1920, 1080));
        assert_eq!(sized(2560, 1440, 1.0), (2560, 1440));
        for (width, height) in [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
            for scale in [0.77, 0.667, 0.58, 0.5, 1.0 / 3.0] {
                let (w, h) = sized(width, height, scale);
                assert_eq!((w % 16, h % 16), (0, 0));
                assert!(w <= width && h <= height);
            }
        }
    }

    /// larpcity larp b6326a02's case: 5120x1440 at native renders 4096x1152; 2560x1440 keeps
    /// its scale.
    #[test]
    fn render_size_stays_within_the_lit_tiles() {
        let scale = lit_scale(5120, 1440, 1.0);
        assert_eq!(((5120.0 * scale) as i32, (1440.0 * scale) as i32), (4096, 1152));
        assert_eq!(lit_scale(2560, 1440, 1.0), 1.0);
        assert_eq!(lit_scale(7680, 4320, 0.5), 0.5);
    }

    #[test]
    fn sanitizes_nonfinite_and_out_of_range_dlss_scalars() {
        assert_eq!(sanitize_jitter([0.25, -0.5]), [0.25, -0.5]);
        assert_eq!(sanitize_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
        assert_eq!(sanitize_jitter([f32::NEG_INFINITY, 0.125]), [0.0, 0.125]);

        assert_eq!(sanitize_mv_scale([1.0, 2.0]), [1.0, 2.0]);
        assert_eq!(sanitize_mv_scale([-1.0, -0.5]), [-1.0, -0.5]);
        assert_eq!(sanitize_mv_scale([0.0, -0.0]), [1.0, 1.0]);
        assert_eq!(sanitize_mv_scale([f32::NAN, f32::INFINITY]), [1.0, 1.0]);
        assert_eq!(sanitize_mv_scale([f32::NEG_INFINITY, -0.25]), [1.0, -0.25]);

        assert_eq!(sanitize_scalars(2.5, 8.3), (2.5, 8.3));
        assert_eq!(sanitize_scalars(1.0, 0.0), (1.0, 0.0));
        assert_eq!(sanitize_scalars(0.0, -1.0), (1.0, 16.667));
        assert_eq!(sanitize_scalars(-0.5, f32::NAN), (1.0, 16.667));
        assert_eq!(sanitize_scalars(f32::NAN, f32::INFINITY), (1.0, 16.667));
        assert_eq!(sanitize_scalars(f32::INFINITY, f32::NEG_INFINITY), (1.0, 16.667));
    }

    #[test]
    fn cards_by_generation() {
        for (name, generation) in [
            ("NVIDIA GeForce RTX 4070 Ti", 40),
            ("NVIDIA GeForce RTX 5080", 50),
            ("NVIDIA GeForce RTX 3070 Laptop GPU", 30),
            ("NVIDIA GeForce RTX 2060 SUPER", 20),
            ("NVIDIA GeForce RTX 5050 Laptop GPU", 50),
            ("NVIDIA RTX A4000", 30),
            ("Quadro RTX 5000", 20),
            ("NVIDIA RTX 4000 Ada Generation", 40),
            ("NVIDIA RTX PRO 6000 Blackwell Workstation Edition", 50),
            ("AMD Radeon RX 7900 XTX", 0),
            ("NVIDIA GeForce GTX 1080 Ti", 0),
        ] {
            assert_eq!(rtx_generation(name), generation, "{name}");
        }
    }
}

#[cfg(test)]
mod gap_tests {
    use super::{MAX_HISTORY_GAP_US, gap_resets};

    #[test]
    fn a_gap_over_one_second_resets_and_a_first_evaluation_does_not() {
        assert!(!gap_resets(0, 5_000_000), "no evaluation yet");
        assert!(!gap_resets(1, 1 + 16_000));
        assert!(!gap_resets(1_000, 1_000 + MAX_HISTORY_GAP_US), "exactly one second");
        assert!(gap_resets(1_000, 1_000 + MAX_HISTORY_GAP_US + 1));
        assert!(!gap_resets(2_000, 1_000), "a clock that went back");
    }
}

#[cfg(test)]
mod tone_tests {
    use super::{PRESET_K, PRESET_L, PRESET_M, SUPER_TONE_WHITE, super_tone_of, tones_preset};
    use crate::rr::parse_factor;

    /// `LARP_DLSS_TONE`'s values: unset, empty or `0` off (the default), `1` on at the
    /// white over the mean, another number that factor.
    #[test]
    fn tone_switch_is_off_by_default_and_takes_a_factor() {
        let read = |v: Option<&str>| parse_factor(v, false, SUPER_TONE_WHITE);
        assert_eq!(read(None), None);
        assert_eq!(read(Some("")), None);
        assert_eq!(read(Some("0")), None);
        assert_eq!(read(Some("off")), None);
        assert_eq!(read(Some("1")), Some(SUPER_TONE_WHITE));
        assert_eq!(read(Some("on")), Some(SUPER_TONE_WHITE));
        assert_eq!(read(Some("6")), Some(6.0));
        assert_eq!(read(Some("2.5")), Some(2.5));
        assert_eq!(read(Some("-3")), None);
    }

    /// Only the presets that average linear light (M, L) take the range; K, J, E, the
    /// unknown and auto's 0 keep the title's colour.
    #[test]
    fn only_the_second_transformer_presets_are_toned() {
        assert!(tones_preset(PRESET_M) && tones_preset(PRESET_L));
        for preset in [0, 5, 10, PRESET_K, 14, 15] {
            assert!(!tones_preset(preset), "preset {preset}");
        }
        assert_eq!(super_tone_of(Some(4.0), PRESET_M), Some(4.0));
        assert_eq!(super_tone_of(Some(4.0), PRESET_K), None);
        assert_eq!(super_tone_of(None, PRESET_M), None);
    }
}
