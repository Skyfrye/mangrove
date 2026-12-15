//! NVIDIA DLSS Ray Reconstruction in place of the title's upscaler and of
//! the denoisers of its traced light (`LARP_DLSS_RR=1`, or "dlss rr" as the
//! settings' upscaler).
//!
//! Ray Reconstruction (NGX's DLSS-D feature) is evaluated where DLSS's super
//! resolution is (`crate::dlss` `dispatch`): at the title's FidelityFX
//! upscale dispatch, in its list, with the same colour, depth, motion
//! vectors, jitter, render and output sizes. What it takes besides, its
//! guides, a pass of ours ([`guides`]) writes just before the evaluation,
//! at the render size, from the title's own buffers (NVIDIA's DLSS-RR
//! integration guide, 310.x, sections 3.4 and the appendix):
//!
//! - diffuse albedo: the G-buffer's first target, which the title's
//!   deferred programs write as the base colour less the metal's part, read
//!   through an sRGB view where the target has one (the guide wants linear
//!   values; the sRGB formats it does not take are ours to decode).
//! - normals and roughness: the G-buffer's second target, which the
//!   deferred programs write as one minus the roughness in red and the
//!   world-space shading normal in green, blue and alpha (a 24-bit word of
//!   two 12-bit octahedral halves, the first axis high); written as the
//!   world normal with the linear roughness packed in alpha
//!   (`DLSS.Roughness.Mode` packed). World space is what the guide asks for
//!   when Ray Reconstruction finds the reflections' motion itself.
//! - specular albedo: the G-buffer's third target holds the reflectance at
//!   normal incidence as `sqrt(1 - sqrt(1 - F0))` per channel; turned into
//!   the share of light reflected towards the eye by NVIDIA's fit of the
//!   split sum (the guide's `EnvBRDFApprox2`, with the roughness squared and
//!   the angle between the normal and the eye from the camera).
//! - the reflections' hit distance: the opaque reflections' ray lengths the
//!   title's tracer (`RaytraceVBuffer`) writes at half the render size and
//!   its temporal resolve (`CS_TemporalResolve2_Opaque`) reads: their
//!   magnitude where the ray mask says the texel was traced (not -1, not
//!   culled by the ray budget), the guide's 65504 for a miss, the sky and
//!   every texel not traced. Taken by a pass of ours right after that
//!   resolve ([`reflections_resolved`]), since the half-size textures are
//!   the tracer's scratch later in the frame.
//! - the camera: world to view and view to clip space from the title's
//!   camera as frame generation reads it (`crate::dlssfg` `camera_now`);
//!   without it neither matrices nor hit distances are given.
//! - sky pixels (depth at the far plane) get the guide's defaults: diffuse
//!   0.5, specular 0, normal and roughness 0, hit distance 65504.
//!
//! - glass: where the title's glass reflections' resolve
//!   (`CS_TemporalResolve1_Alpha`) has an alpha surface (its `R32G32_UINT`
//!   alpha surfaces at the render size, `y` not 0), taken by a pass right
//!   after that resolve ([`glass_resolved`]). There the albedos and
//!   roughness are blended towards the glass's (no diffuse, smooth, the
//!   reflectance of glass, F0 0.04), as the guide advises for strongly
//!   reflecting windows (3.4.1), so the window's reflection is not taken
//!   for light on what is behind it (which dimmed and smeared it); the
//!   normal, depth and hit distance stay the surface behind's, as the
//!   guide asks when they must agree (no specular motion vectors).
//!   `LARP_DLSS_RR_GLASS=<0..1>` (default 0.75), 0 for the surface
//!   behind's guides only.
//!
//! Which G-buffer targets: the ones the deferred programs (pixel programs
//! whose container names `Deferred` and not `TL_PS_`, [`role`]) drew to,
//! the largest set by size and count of this frame or the one before
//! ([`gbuffer_drawn`]: the main set of six is drawn before the frame wait,
//! a set of three whose third target is no reflectance after it), and only
//! when they are of the render size. A frame without them gets
//! stand-ins (grey albedo, a normal facing the eye, roughness 0.5, F0 0.04).
//! Read at the evaluation: on a card with room the alias pool's members keep
//! memory of their own (`crate::cardmem::share_pool`); where they share, a
//! later pass of the frame may have written over the G-buffer.
//!
//! # The title's denoisers
//!
//! Ray Reconstruction wants the traced light before any denoiser. The
//! title's are temporal resolves and spatial filters between its tracing
//! and the lit colour. Each temporal resolve has a constant that, at 0,
//! takes the path a pixel with no history takes (read in each program's
//! code); held at 0 for that program alone (`larp_shader::emit`
//! `hold_program_constants`), its output is this frame's signal and
//! nothing of earlier frames. Held from the start, when Ray Reconstruction
//! answers then ([`start`]); each by its own switch (`LARP_DLSS_RR_RAW_*`,
//! [`RAW`]):
//!
//! - `reflections` (kept by default since 12-10: held, fewer samples
//!   reached Ray Reconstruction and motion showed more artifacts):
//!   `CS_TemporalResolve2_Opaque`
//!   (`71883e40620a567a`): the opaque reflections become a 5x5
//!   distance-weighted mean of this frame's traced and screen-space samples.
//! - `glass` (kept by default): `CS_TemporalResolve1_Alpha`
//!   (`34992f2b65a789a5`): the glass reflections become the neighbourhood
//!   mean of this frame's. Kept: a glass pixel's colour is its reflection
//!   over what is behind, which Ray Reconstruction cannot take apart, and
//!   held, the doors came out dimmer and softer.
//! - `gi` (kept by default): `CS_ScreenProbes_TemporalResolve_ReflectiveCaustics`
//!   (`34fb51b8a0312e82`): the screen probes' history weight is 0. Kept
//!   until judged in motion: held (with `gi_filter`), stills showed no
//!   breakage, but the probes are interpolated over the screen, so their
//!   noise is not the per-pixel noise Ray Reconstruction is made for.
//! - `gi_filter` (kept by default): the probe-space history inside
//!   `CS_ScreenProbes_RadianceSpatialFilter` (`8cb27ccf2d50c606`); its
//!   spatial filter stays.
//!
//! The spatial filters after the reflections' resolve
//! (`CS_SpatialFilter_*`) run as before: whether one writes in place or
//! into a texture of its own that the composition then reads was not
//! found, so leaving one idle could leave the composition a stale texture.
//! The shadows' denoiser (`DenoiseShadowMaskLDSPacked`) is left too: the
//! sun's mask is traced on a checkerboard and at fractions of the size,
//! which the denoiser fills in, and the lit colour has the mask applied
//! before Ray Reconstruction sees it.
//!
//! # Switches
//!
//! - `LARP_DLSS_RR`: `1` takes Ray Reconstruction wherever DLSS would
//!   answer (the default upscaler, or `dlss` asked); `0` never takes it by
//!   default. Unset: the default ([`by_default`]).
//! - `LARP_DLSS_RR_RAW`: `all`, `none`, or a list of the names above, for
//!   the title's denoisers held off; `LARP_DLSS_RR_RAW_<NAME>=0|1` (upper
//!   case) decides one. Default: [`RAW`].
//! - `LARP_DLSS_RR_PRESET`: NGX's preset for Ray Reconstruction, `D`, `E`,
//!   `F` or its number, `0` NVIDIA's own pick; default `F`, the newest model
//!   (DLSS 4.5's second-gen transformer, DLLs from 310.7), NVIDIA's pick when
//!   the DLL can't make it.
//! - `LARP_DLSS_RR_HIT=0`: no hit distances (nor matrices).
//! - `LARP_DLSS_RR_GLASS=<0..1>`: the glass guides' blend (above).
//! - `LARP_DLSS_RR_SHOW=<guide>[,<guide>...][@<from s>/<each s>]`: a guide
//!   over the output after the evaluation, to look at in captures
//!   (`albedo`, `normals`, `roughness`, `specular`, `hit`; `glass` tints
//!   the picture red where the glass guides apply); with `@`, from
//!   that many seconds after the first evaluation, each for that many
//!   seconds in turn, then the picture again.
//!
//! Integration after NVIDIA's DLSS-RR integration guide (310.x) and its
//! NGX headers; the guides and switches after our AnyXbox commits 34396353
//! and f6ff3be4 (VIctory's guides), the history holds after 2a8f7503.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::descriptor::{RtvRecord, View};
use crate::dlssfg::CameraNow;
use crate::host::HostList;
use crate::object::This;

/// What [`role`] notes of a pipeline's draws or dispatches.
pub(crate) const GBUFFER: u8 = 1;
pub(crate) const REFLECTIONS: u8 = 2;
pub(crate) const GLASS: u8 = 3;

/// `CS_TemporalResolve2_Opaque`: the opaque reflections' temporal resolve,
/// whose dispatch the hit distances are taken at.
const REFLECTIONS_RESOLVE: &str = "71883e40620a567a";
/// Where it reads the tracer's hit distances (x) and ray mask: dwords into
/// the table of its root parameter 1, both at half the render size.
pub(crate) const HIT_TABLE: (usize, u32) = (1, 16);
pub(crate) const MASK_TABLE: (usize, u32) = (1, 48);
/// `CS_TemporalResolve1_Alpha`: the glass reflections' temporal resolve,
/// whose dispatch the glass is taken at.
const GLASS_RESOLVE: &str = "34992f2b65a789a5";
/// Where it reads the alpha surfaces (`R32G32_UINT` at the render size,
/// `y` not 0 where a glass surface is): dwords into the table of its root
/// parameter 0.
pub(crate) const ALPHA_TABLE: (usize, u32) = (0, 936);

/// A title denoiser whose history is held off for Ray Reconstruction: the
/// switch's name, the program and its name, and the hold, as
/// `LARP_SHADER_CONSTANT_OF` takes it.
struct Raw {
    name: &'static str,
    program: &'static str,
    title: &'static str,
    hold: &'static str,
    /// Held when nothing says.
    default: bool,
}

/// The title's denoisers Ray Reconstruction can take the place of.
const RAW: [Raw; 4] = [
    Raw {
        name: "reflections",
        program: REFLECTIONS_RESOLVE,
        title: "CS_TemporalResolve2_Opaque",
        hold: "0_1032@628=0",
        // Kept since 12-10: held, Ray Reconstruction got this frame's
        // samples alone (a quarter of the pixels traced, on a
        // checkerboard) and showed more ghosting and artifacts in motion
        // (walks rrd50/rrhit0 against rrnone50, the user's eyes).
        default: false,
    },
    Raw {
        name: "glass",
        program: "34992f2b65a789a5",
        title: "CS_TemporalResolve1_Alpha",
        hold: "0_1032@628=0",
        // Kept: a glass pixel's colour is its reflection over what is
        // behind, one value Ray Reconstruction cannot take apart; held, the
        // glass doors came out dimmer and softer than with the title's own
        // resolve and the glass guides.
        default: false,
    },
    Raw {
        name: "gi",
        program: "34fb51b8a0312e82",
        title: "CS_ScreenProbes_TemporalResolve_ReflectiveCaustics",
        hold: "1_224@32=0",
        default: false,
    },
    Raw {
        name: "gi_filter",
        program: "8cb27ccf2d50c606",
        title: "CS_ScreenProbes_RadianceSpatialFilter (its probe history)",
        hold: "1_128@32=0",
        default: false,
    },
];

/// Whether Ray Reconstruction answers by default (`LARP_DLSS_RR` unset)
/// on a card of NVIDIA's RTX 40 series or later.
const DEFAULT_ON_RTX40: bool = false;

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn parse_switch(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => Some(true),
        "0" | "off" | "no" | "false" => Some(false),
        _ => None,
    }
}

/// `LARP_DLSS_RR`: on, off, or unset (the default).
pub(crate) fn switch() -> Option<bool> {
    static SWITCH: OnceLock<Option<bool>> = OnceLock::new();
    *SWITCH.get_or_init(|| var("LARP_DLSS_RR").and_then(|v| parse_switch(&v)))
}

/// Whether Ray Reconstruction is taken where DLSS answers by default: the
/// switch, else on an RTX 40 card or later where [`DEFAULT_ON_RTX40`], or in
/// the Series S mode on such a card with room ([`crate::dlss::roomy_card`]):
/// crisp1 (12-11) measured it there at no frame cost (+620 MB) with the
/// sharpest water reflections; the user made it the default (12-11). Not in
/// the Series X mode: it steadied the traced light's speckle on sunlit floors
/// but cost about 2.5 ms a frame there (mem2 25.1 against mem5 27.4 ms), too
/// much for the user (12-14).
pub(crate) fn by_default() -> bool {
    static CARD: OnceLock<bool> = OnceLock::new();
    switch().unwrap_or_else(|| {
        let series_s_roomy =
            crate::console::current() == crate::console::Console::SeriesS && crate::dlss::roomy_card();
        (DEFAULT_ON_RTX40 || series_s_roomy)
            && *CARD.get_or_init(|| crate::host::host().and_then(|h| h.adapter_name()).is_some_and(|n| rtx40_or_later(&n)))
    })
}

/// Whether a card's name is one of NVIDIA's RTX 40 series or later (the
/// GeForce numbers 4050 and up, and the workstation cards of those
/// generations).
fn rtx40_or_later(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    if !name.contains("RTX") {
        return false;
    }
    if name.contains(" ADA") || name.contains("BLACKWELL") {
        return true;
    }
    name.split(|c: char| !c.is_ascii_digit())
        .filter(|n| n.len() == 4)
        .filter_map(|n| n.parse::<u32>().ok())
        .any(|n| (4000..10000).contains(&n) && n % 1000 >= 50)
}

/// The denoisers held off, by [`RAW`]'s order: `LARP_DLSS_RR_RAW` (`all`,
/// `none` or names), then each one's own switch.
fn raw_wanted() -> [bool; 4] {
    raw_from(var("LARP_DLSS_RR_RAW").as_deref(), |name| var(&format!("LARP_DLSS_RR_RAW_{}", name.to_ascii_uppercase())))
}

fn raw_from(all: Option<&str>, one: impl Fn(&str) -> Option<String>) -> [bool; 4] {
    let mut wanted = RAW.map(|r| r.default);
    if let Some(all) = all {
        let all = all.to_ascii_lowercase();
        let names: Vec<&str> = all.split([',', ' ', '+']).map(str::trim).filter(|n| !n.is_empty()).collect();
        for (i, r) in RAW.iter().enumerate() {
            wanted[i] = match names.as_slice() {
                ["all"] | ["1"] => true,
                ["none"] | ["0"] => false,
                list => list.contains(&r.name),
            };
        }
    }
    for (i, r) in RAW.iter().enumerate() {
        if let Some(on) = one(r.name).and_then(|v| parse_switch(&v)) {
            wanted[i] = on;
        }
    }
    wanted
}

/// The newest Ray Reconstruction model: DLSS 4.5's second-gen transformer, NGX preset F.
pub(crate) const NEWEST_PRESET: u32 = 6;

/// The DLL could not make [`NEWEST_PRESET`]: NVIDIA's pick from then on.
static NEWEST_REFUSED: AtomicBool = AtomicBool::new(false);

/// `LARP_DLSS_RR_PRESET` as set: a letter (`D` is 4) or the number (0: NVIDIA's pick).
fn preset_set() -> Option<u32> {
    static PRESET: OnceLock<Option<u32>> = OnceLock::new();
    *PRESET.get_or_init(|| var("LARP_DLSS_RR_PRESET").map(|v| parse_preset(&v)))
}

/// The preset asked for: `LARP_DLSS_RR_PRESET`, else the newest model (F), else (refused by
/// the DLL) NVIDIA's pick.
pub(crate) fn preset() -> u32 {
    preset_or(preset_set(), NEWEST_REFUSED.load(Relaxed))
}

fn preset_or(set: Option<u32>, newest_refused: bool) -> u32 {
    match set {
        Some(p) => p,
        None if newest_refused => 0,
        None => NEWEST_PRESET,
    }
}

/// Making the feature with the newest model failed: whether to try NVIDIA's pick (only when the
/// preset was not set by hand), which [`preset`] then answers.
pub(crate) fn refuse_newest() -> bool {
    if preset_set().is_some() || NEWEST_REFUSED.swap(true, Relaxed) {
        return false;
    }
    tracing::warn!("DLSS Ray Reconstruction: the DLL did not make preset F (the newest model); NVIDIA's pick instead");
    true
}

fn parse_preset(v: &str) -> u32 {
    match v.parse::<u32>() {
        Ok(n) => n,
        Err(_) => match v.to_ascii_uppercase().as_bytes() {
            [c @ b'A'..=b'O'] => u32::from(c - b'A') + 1,
            _ => 0,
        },
    }
}

pub(crate) fn preset_name(preset: u32) -> String {
    match preset {
        0 => "NVIDIA's default".to_owned(),
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// `LARP_DLSS_RR_HIT`: hit distances given (default) or not.
fn hits_wanted() -> bool {
    static HITS: OnceLock<bool> = OnceLock::new();
    *HITS.get_or_init(|| var("LARP_DLSS_RR_HIT").and_then(|v| parse_switch(&v)).unwrap_or(true))
}

/// `LARP_DLSS_RR_GLASS=<0..1>`: how far the guides of glass pixels are
/// blended towards the glass (module comment); 0: the surface behind's.
fn glass_weight() -> f32 {
    static GLASS: OnceLock<f32> = OnceLock::new();
    *GLASS.get_or_init(|| parse_glass(var("LARP_DLSS_RR_GLASS").as_deref()))
}

fn parse_glass(v: Option<&str>) -> f32 {
    match v.map(str::trim) {
        None | Some("") => GLASS_DEFAULT,
        Some(v) => match parse_switch(v) {
            Some(false) => 0.0,
            Some(true) if v != "1" => GLASS_DEFAULT,
            _ => v.parse::<f32>().map_or(GLASS_DEFAULT, |w| w.clamp(0.0, 1.0)),
        },
    }
}

/// [`glass_weight`]'s default.
const GLASS_DEFAULT: f32 = 0.75;

/// The guides [`SHOW`] can show, by the shader's numbers (1 on).
const GUIDE_NAMES: [&str; 6] = ["albedo", "normals", "roughness", "specular", "hit", "glass"];

/// `LARP_DLSS_RR_SHOW`: the guides to show, and when.
#[derive(Debug, Clone, PartialEq)]
struct Show {
    guides: Vec<u32>,
    /// Seconds from the first evaluation, and each guide's seconds; none:
    /// the first guide all the time.
    timed: Option<(f32, f32)>,
}

fn parse_show(v: &str) -> Option<Show> {
    let (list, when) = match v.split_once('@') {
        Some((list, when)) => (list, Some(when)),
        None => (v, None),
    };
    let guides: Vec<u32> = list
        .split(',')
        .filter_map(|g| GUIDE_NAMES.iter().position(|n| n.eq_ignore_ascii_case(g.trim())))
        .map(|i| i as u32 + 1)
        .collect();
    if guides.is_empty() {
        return None;
    }
    let timed = match when {
        Some(w) => {
            let (from, each) = w.split_once('/')?;
            Some((from.trim().parse().ok()?, each.trim().parse().ok().filter(|e: &f32| *e > 0.0)?))
        }
        None => None,
    };
    Some(Show { guides, timed })
}

fn show() -> Option<&'static Show> {
    static SHOW: OnceLock<Option<Show>> = OnceLock::new();
    SHOW.get_or_init(|| {
        let v = var("LARP_DLSS_RR_SHOW")?;
        let show = parse_show(&v);
        if show.is_none() {
            tracing::warn!("LARP_DLSS_RR_SHOW={v}: expected guides ({}) and @<from s>/<each s>", GUIDE_NAMES.join(", "));
        }
        show
    })
    .as_ref()
}

/// The guide to show at `seconds` after the first evaluation (0: none).
fn showing(show: &Show, seconds: f32) -> u32 {
    match show.timed {
        None => show.guides[0],
        Some((from, each)) if seconds >= from => {
            let slot = ((seconds - from) / each) as usize;
            show.guides.get(slot).copied().unwrap_or(0)
        }
        Some(_) => 0,
    }
}

/// Whether NGX has Ray Reconstruction in this run (`crate::dlss` `prepare`),
/// or why not.
static AVAILABLE: OnceLock<Result<(), String>> = OnceLock::new();
/// Mirrors [`AVAILABLE`]'s yes, for the draw paths.
static WATCHING: AtomicBool = AtomicBool::new(false);

/// What NGX said of Ray Reconstruction at its start.
pub(crate) fn set_available(answer: Result<(), String>) {
    WATCHING.store(answer.is_ok(), Relaxed);
    let _ = AVAILABLE.set(answer);
}

pub(crate) fn available() -> bool {
    WATCHING.load(Relaxed) && GIVEN_UP.get().is_none()
}

pub(crate) fn why_not() -> Option<&'static str> {
    match AVAILABLE.get() {
        Some(Err(why)) => Some(why),
        Some(Ok(())) => GIVEN_UP.get().map(String::as_str),
        None => Some("NGX not started"),
    }
}

/// Why Ray Reconstruction was given up for the run (its feature or our
/// pass failed): DLSS's super resolution answers in its place.
static GIVEN_UP: OnceLock<String> = OnceLock::new();

pub(crate) fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::error!("DLSS Ray Reconstruction given up for the run; DLSS super resolution answers: {why}");
    }
}

/// Whether the title's denoisers' history was held off at the start
/// ([`start`]), and which.
static HELD: OnceLock<Vec<&'static str>> = OnceLock::new();

/// The start, before the title runs: where Ray Reconstruction answers at
/// the start (`answers`), the title's denoisers asked for ([`RAW`]) are held
/// off for the run. The lines to print.
pub(crate) fn start(answers: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(Err(why)) = AVAILABLE.get() {
        lines.push(format!("not there: {why}"));
        return lines;
    }
    if !answers {
        lines.push("off (LARP_DLSS_RR=1, or \"dlss rr\" as the settings' upscaler, turns it on)".to_owned());
        return lines;
    }
    let wanted = raw_wanted();
    let held: Vec<&Raw> = RAW.iter().zip(wanted).filter(|(_, w)| *w).map(|(r, _)| r).collect();
    let kept: Vec<&str> = RAW.iter().zip(wanted).filter(|(_, w)| !*w).map(|(r, _)| r.name).collect();
    let entries: Vec<String> = held.iter().map(|r| format!("{}:{}", r.program, r.hold)).collect();
    let names: Vec<&'static str> = held.iter().map(|r| r.name).collect();
    if !entries.is_empty() {
        match larp_shader::emit::hold_program_constants(&entries.join(",")) {
            Ok(_) => {
                let _ = HELD.set(names.clone());
                for r in &held {
                    tracing::info!(program = r.program, name = r.title, hold = r.hold, "DLSS Ray Reconstruction: a denoiser of the title's holds no history");
                }
            }
            Err(why) => lines.push(format!("the title's denoisers could not be held off ({why}): they run as before")),
        }
    }
    lines.push(format!(
        "answers at the start, preset {}; raw traced light in the colour (the title's history held off): {}; the \
         title's own kept: {}",
        preset_name(preset()),
        if HELD.get().is_some() { names.join(", ") } else { "none".to_owned() },
        if kept.is_empty() { "none".to_owned() } else { kept.join(", ") },
    ));
    lines
}

/// What DLSS Ray Reconstruction notes of a pipeline's draws or dispatches,
/// from its shaders (stage, hash as logged, container): [`GBUFFER`] for the
/// title's deferred pixel programs, [`REFLECTIONS`] for the opaque
/// reflections' temporal resolve; 0 for the rest, and for all where NGX has
/// no Ray Reconstruction.
pub(crate) fn role<'a>(shaders: impl Iterator<Item = (&'static str, &'a str, &'a [u8])>) -> u8 {
    if !WATCHING.load(Relaxed) {
        return 0;
    }
    for (stage, hash, container) in shaders {
        if stage == "compute" && hash == REFLECTIONS_RESOLVE {
            return REFLECTIONS;
        }
        if stage == "compute" && hash == GLASS_RESOLVE {
            return GLASS;
        }
        if stage == "pixel" && deferred(container) {
            return GBUFFER;
        }
    }
    0
}

/// Whether a pixel program's container names it one of the title's
/// deferred (G-buffer) programs.
fn deferred(container: &[u8]) -> bool {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    has(b"Deferred") && !has(b"TL_PS_")
}

/// The G-buffer targets the deferred programs drew to in a frame: the
/// first three (title texture, view format), the count, the size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GBuffer {
    frame: u64,
    targets: [(usize, u32); 3],
    count: usize,
    size: [u32; 2],
}

static GBUFFER_SET: Mutex<Option<GBuffer>> = Mutex::new(None);
/// The frame, first target and count last noted: most draws change
/// nothing, and take no lock.
static LAST_NOTED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A draw of a deferred program ([`role`]) with `views` as its targets: kept
/// while it is the largest set (by size, then count) of this frame or the
/// one before, so that a smaller set drawn later (a set of three whose third
/// target is not the reflectance) leaves it. The one before too: the title
/// draws its main set of six before its frame wait, where the frame count
/// moves, and a set of three after it, before the upscale the guides are
/// made at; held to this frame alone, the guides could take the three's
/// (its first two targets are the six's, its third an `R16G16_FLOAT`).
pub(crate) fn gbuffer_drawn(views: &[RtvRecord], depth: usize) {
    if views.len() < 3 || views[0].resource.is_null() {
        return;
    }
    if views.len() >= 6 && depth != 0 {
        GBUFFER_DEPTH.store(depth, Relaxed);
    }
    let frame = crate::frame::current();
    let key = [frame, views[0].resource as u64, views.len() as u64];
    if LAST_NOTED.iter().zip(key).all(|(l, k)| l.load(Relaxed) == k) {
        return;
    }
    for (l, k) in LAST_NOTED.iter().zip(key) {
        l.store(k, Relaxed);
    }
    let Some(first) = crate::resource::host_resource(views[0].resource) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { first.GetDesc() };
    let format = |v: &RtvRecord| v.desc().map_or(0, |d| d.Format.0 as u32);
    let new = GBuffer {
        frame,
        targets: [0, 1, 2].map(|i| (views[i].resource as usize, format(&views[i]))),
        count: views.len(),
        size: [desc.Width as u32, desc.Height],
    };
    say_gbuffer(&new);
    let mut set = GBUFFER_SET.lock().unwrap_or_else(|e| e.into_inner());
    let area = |g: &GBuffer| u64::from(g.size[0]) * u64::from(g.size[1]);
    if let Some(kept) = set.as_ref()
        && kept.frame + 1 >= frame
        && (area(kept), kept.count) > (area(&new), new.count)
    {
        return;
    }
    *set = Some(new);
}

/// The first few sets drawn, with their formats (which target is which is
/// read from here) and title textures (which sets share targets).
fn say_gbuffer(g: &GBuffer) {
    static SAID: AtomicUsize = AtomicUsize::new(0);
    static LAST: Mutex<Option<[usize; 3]>> = Mutex::new(None);
    let targets = g.targets.map(|(t, _)| t);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if *last == Some(targets) {
            return;
        }
        *last = Some(targets);
    }
    if SAID.fetch_add(1, Relaxed) >= 6 {
        return;
    }
    tracing::info!(
        count = g.count,
        size = format_args!("{}x{}", g.size[0], g.size[1]),
        formats = ?g.targets.map(|(_, f)| f),
        targets = ?targets.map(|t| format_args!("{t:x}").to_string()),
        "DLSS Ray Reconstruction: deferred programs drew to targets (albedo, normals and roughness, reflectance as the guides take them)"
    );
}

/// The G-buffer of this frame or the one before ([`gbuffer_drawn`]), if
/// its size is `render`.
fn gbuffer_now(render: [u32; 2]) -> Option<GBuffer> {
    let set = *GBUFFER_SET.lock().unwrap_or_else(|e| e.into_inner());
    set.filter(|g| g.frame + 1 >= crate::frame::current() && g.size == render)
}

/// The frame of the last Ray Reconstruction evaluation's guides (0: none):
/// the hit distances are taken only while it evaluates.
static LAST_GUIDES: AtomicU64 = AtomicU64::new(0);
/// The frame whose hit distances [`reflections_resolved`] last took.
static HITS_TAKEN: AtomicU64 = AtomicU64::new(0);
/// When the first guides were made, for the timed show.
static FIRST_GUIDES: OnceLock<Instant> = OnceLock::new();

/// Since the last report: guide passes, of them with the title's G-buffer,
/// with hit distances, with the camera; hit distance passes; resolves
/// whose views were not found; shows.
static GUIDE_PASSES: AtomicU64 = AtomicU64::new(0);
static WITH_GBUFFER: AtomicU64 = AtomicU64::new(0);
static WITH_HITS: AtomicU64 = AtomicU64::new(0);
static WITH_CAMERA: AtomicU64 = AtomicU64::new(0);
static HIT_PASSES: AtomicU64 = AtomicU64::new(0);
static HIT_MISSED: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
/// Guide passes by how many frames before the resolve's snapshot was
/// counted: 0, 1, more.
static HIT_LAG: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

const COMMON: &str = r#"
cbuffer Set : register(b0) {
    uint width; uint height; uint half_width; uint half_height;
    float tan_x; float tan_y; uint flags; uint show;
    float3 right; float default_roughness;
    float3 up; float far_hit;
    float3 forward; uint out_width;
    uint out_height; float glass; uint unused1; uint unused2;
};
#define HAS_ALBEDO 1u
#define HAS_NORMALS 2u
#define HAS_SPECULAR 4u
#define HAS_HIT 8u
#define HAS_CAMERA 16u
#define DEPTH_INVERTED 32u
#define HAS_GLASS 64u
"#;

/// The guides, at the render size (module comment).
const GUIDE: &str = r#"
Texture2D<float> depth : register(t0);
Texture2D<float4> albedo : register(t1);
Texture2D<float4> gnormals : register(t2);
Texture2D<float4> gspecular : register(t3);
Texture2D<float> hit_half : register(t4);
Texture2D<float> glass_mask : register(t5);
RWTexture2D<float4> normals : register(u0);
RWTexture2D<float4> diffuse : register(u1);
RWTexture2D<float4> specular : register(u2);
RWTexture2D<float> hit : register(u3);

// The deferred programs' normal: green, blue, alpha hold a 24-bit word of
// two 12-bit octahedral halves (round down(e * 2047.5 + 2047.5)), the first
// axis high. In the world.
float3 title_normal(float4 t) {
    uint3 b = uint3(round(saturate(t.gba) * 255.0));
    uint w = b.x | (b.y << 8) | (b.z << 16);
    float2 e = (float2(uint2(w >> 12, w & 0xfffu)) + 0.5) / 2047.5 - 1.0;
    float3 v = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (v.z < 0.0) {
        float2 s = float2(e.x >= 0.0 ? 1.0 : -1.0, e.y >= 0.0 ? 1.0 : -1.0);
        v.xy = (1.0 - abs(e.yx)) * s;
    }
    return normalize(v);
}

// The reflectance at normal incidence, stored as sqrt(1 - sqrt(1 - F0)).
float3 title_f0(float4 t) {
    float3 x = 1.0 - saturate(t.rgb) * saturate(t.rgb);
    return 1.0 - x * x;
}

// NVIDIA's DLSS-RR integration guide, appendix: the split sum's lookup,
// fitted; alpha is the roughness squared.
float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = abs(NoV);
    float4 X;
    X.x = 1.f;
    X.y = NoV;
    X.z = NoV * NoV;
    X.w = NoV * X.z;
    float4 Y;
    Y.x = 1.f;
    Y.y = alpha;
    Y.z = alpha * alpha;
    Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707, 9.0632f, -9.04756);
    float3x3 M4 = float3x3(1.f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50);
    return mad(SpecularColor, max(0, scale), max(0, bias));
}

[numthreads(8, 8, 1)]
void guide(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int3 p = int3(at.xy, 0);
    float d = depth.Load(p);
    bool sky = (flags & DEPTH_INVERTED) != 0u ? d <= 0.0 : d >= 1.0;
    if (sky) {
        normals[at.xy] = float4(0.0, 0.0, 0.0, 0.0);
        diffuse[at.xy] = float4(0.5, 0.5, 0.5, 1.0);
        specular[at.xy] = float4(0.0, 0.0, 0.0, 1.0);
        hit[at.xy] = 65504.0;
        return;
    }
    float2 ndc = float2((float(at.x) + 0.5) / float(width) * 2.0 - 1.0, 1.0 - (float(at.y) + 0.5) / float(height) * 2.0);
    // Towards the eye.
    float3 eye = (flags & HAS_CAMERA) != 0u
        ? -normalize(forward + right * (ndc.x * tan_x) + up * (ndc.y * tan_y))
        : float3(0.0, 0.0, 1.0);
    float4 g = gnormals.Load(p);
    bool has_normals = (flags & HAS_NORMALS) != 0u;
    float3 n = has_normals ? title_normal(g) : eye;
    float r = has_normals ? saturate(1.0 - g.r) : default_roughness;
    float3 a = (flags & HAS_ALBEDO) != 0u ? saturate(albedo.Load(p).rgb) : float3(0.5, 0.5, 0.5);
    float3 f0 = (flags & HAS_SPECULAR) != 0u ? title_f0(gspecular.Load(p)) : float3(0.04, 0.04, 0.04);
    float nov = (flags & HAS_CAMERA) != 0u ? dot(n, eye) : 1.0;
    float3 s = saturate(EnvBRDFApprox2(f0, r * r, nov));
    // Glass over the surface (NVIDIA's guide, 3.4.1): albedos and
    // roughness blended towards the glass's (no diffuse, smooth, the
    // reflectance of glass), so its reflections are not taken for light on
    // what is behind; the normal, depth and hit distance stay the surface
    // behind's, as the depth is.
    float w = (flags & HAS_GLASS) != 0u ? saturate(glass_mask.Load(p)) * glass : 0.0;
    if (w > 0.0) {
        float glass_nov = (flags & HAS_CAMERA) != 0u ? abs(dot(n, eye)) : 1.0;
        a = lerp(a, float3(0.0, 0.0, 0.0), w);
        r = lerp(r, 0.0, w);
        s = lerp(s, saturate(EnvBRDFApprox2(float3(0.04, 0.04, 0.04), 0.0, glass_nov)), w);
    }
    normals[at.xy] = float4(n, r);
    diffuse[at.xy] = float4(a, 1.0);
    specular[at.xy] = float4(s, 1.0);
    float h = far_hit;
    if ((flags & HAS_HIT) != 0u) h = hit_half.Load(int3(min(at.xy >> 1, uint2(half_width, half_height) - 1u), 0));
    hit[at.xy] = h;
}
"#;

/// The reflections' hit distances at half the render size, from the
/// tracer's lengths and ray mask (module comment).
const DECODE: &str = r#"
Texture2D<float4> title_hit : register(t5);
Texture2D<uint> title_mask : register(t6);
RWTexture2D<float> hit_out : register(u0);

[numthreads(8, 8, 1)]
void decode(uint3 at : SV_DispatchThreadID) {
    if (at.x >= half_width || at.y >= half_height) return;
    int3 h = int3(at.xy, 0);
    uint m = title_mask.Load(h);
    float d = far_hit;
    // Traced: not -1 (no ray), not culled by the ray budget (bit 29).
    if (m != 0xffffffffu && (m & (1u << 29)) == 0u) {
        float x = abs(title_hit.Load(h).x);
        // 0 and 10000 are misses.
        if (x > 0.0 && x < 9999.0) d = min(x, 65504.0);
    }
    hit_out[at.xy] = d;
}
"#;

/// The glass at the render size, from the alpha surfaces the glass
/// reflections' resolve reads.
const GLASS_TAKE: &str = r#"
Texture2D<uint2> alpha_surface : register(t7);
RWTexture2D<float> glass_out : register(u0);

[numthreads(8, 8, 1)]
void take_glass(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    glass_out[at.xy] = alpha_surface.Load(int3(at.xy, 0)).y != 0u ? 1.0 : 0.0;
}
"#;

/// A guide over the output (`LARP_DLSS_RR_SHOW`).
const SHOW: &str = r#"
Texture2D<float4> g_normals : register(t0);
Texture2D<float4> g_diffuse : register(t1);
Texture2D<float4> g_specular : register(t2);
Texture2D<float> g_hit : register(t3);
Texture2D<float> g_glass : register(t4);
RWTexture2D<float4> output : register(u0);

[numthreads(8, 8, 1)]
void show_guide(uint3 at : SV_DispatchThreadID) {
    if (at.x >= out_width || at.y >= out_height) return;
    float2 f = (float2(at.xy) + 0.5) * float2(width, height) / float2(out_width, out_height);
    int3 q = int3(min(uint2(f), uint2(width, height) - 1u), 0);
    float3 v = float3(0.0, 0.0, 0.0);
    if (show == 1u) {
        v = g_diffuse.Load(q).rgb;
    } else if (show == 2u) {
        float3 n = g_normals.Load(q).xyz;
        v = dot(n, n) > 0.0 ? n * 0.5 + 0.5 : float3(0.0, 0.0, 0.0);
    } else if (show == 3u) {
        v = g_normals.Load(q).www;
    } else if (show == 4u) {
        v = g_specular.Load(q).rgb;
    } else if (show == 5u) {
        float h = g_hit.Load(q);
        v = h >= 65000.0 ? float3(1.0, 0.0, 1.0) : saturate(log2(1.0 + h) / 8.0).xxx;
    } else if (show == 6u) {
        // The glass over the picture: tinted red where it is.
        float m = saturate(g_glass.Load(q));
        float4 c = output[at.xy];
        output[at.xy] = float4(c.rgb * lerp(float3(1.0, 1.0, 1.0), float3(2.0, 0.25, 0.25), m), c.a);
        return;
    }
    output[at.xy] = float4(v, 1.0);
}
"#;

/// The kernels, by [`Pass::pipelines`]' order.
#[derive(Clone, Copy)]
enum Kernel {
    Guide = 0,
    Decode = 1,
    Show = 2,
    Glass = 3,
}

/// The constants, as `Set` lays them out (24 dwords).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Set {
    size: [u32; 2],
    half: [u32; 2],
    tan: [f32; 2],
    flags: u32,
    show: u32,
    right: [f32; 3],
    roughness: f32,
    up: [f32; 3],
    far_hit: f32,
    forward: [f32; 3],
    out_width: u32,
    out_height: u32,
    glass: f32,
    unused: [u32; 2],
}
const CONSTANTS: u32 = (size_of::<Set>() / 4) as u32;
const _: () = assert!(CONSTANTS == 24);

const HAS_ALBEDO: u32 = 1;
const HAS_NORMALS: u32 = 2;
const HAS_SPECULAR: u32 = 4;
const HAS_HIT: u32 = 8;
const HAS_CAMERA: u32 = 16;
const DEPTH_INVERTED: u32 = 32;
const HAS_GLASS: u32 = 64;

/// The guide's value for a miss and for the sky.
const FAR_HIT: f32 = 65504.0;

/// A pass's table: eight shader views (t0..t7), then four unordered access
/// views (u0..u3); a ring of slots of [`GROUP`] views.
const SRVS: u32 = 8;
const UAVS: u32 = 4;
const GROUP: u32 = 16;
const VIEWS: u32 = 1024;

/// Our textures: the guides at the render size, and the hit distances at
/// half of it.
#[derive(Clone)]
struct Guides4 {
    size: [u32; 2],
    normals: ID3D12Resource,
    diffuse: ID3D12Resource,
    specular: ID3D12Resource,
    hit: ID3D12Resource,
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipelines: [OnceLock<Option<ID3D12PipelineState>>; 4],
    guides: Mutex<Option<Guides4>>,
    half: Mutex<Option<([u32; 2], ID3D12Resource)>>,
    glass: Mutex<Option<([u32; 2], ID3D12Resource)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its pass's heap or root signature ({e})"))).ok())
        .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: SRVS,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: UAVS,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: SRVS,
            },
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters and
        // ranges; the blob's bytes are used before it is dropped; plain heap
        // creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipelines: [const { OnceLock::new() }; 4],
                guides: Mutex::new(None),
                half: Mutex::new(None),
                glass: Mutex::new(None),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device, kernel: Kernel) -> Option<&ID3D12PipelineState> {
        self.pipelines[kernel as usize]
            .get_or_init(|| {
                let (source, entry) = match kernel {
                    Kernel::Guide => (GUIDE, windows::core::s!("guide")),
                    Kernel::Decode => (DECODE, windows::core::s!("decode")),
                    Kernel::Show => (SHOW, windows::core::s!("show_guide")),
                    Kernel::Glass => (GLASS_TAKE, windows::core::s!("take_glass")),
                };
                let made = crate::host::compile(&format!("{COMMON}{source}"), entry, windows::core::s!("cs_5_1")).and_then(|code| {
                    // SAFETY: the description points at the live code and
                    // root signature through the call.
                    unsafe {
                        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::transmute_copy(&self.root),
                            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                            ..Default::default()
                        })
                    }
                });
                made.map_err(|e| give_up(format!("its pass's program ({e})"))).ok()
            })
            .as_ref()
    }

    /// The first slot of a free group of the ring, and its GPU handle.
    fn group(&self) -> (usize, D3D12_GPU_DESCRIPTOR_HANDLE) {
        let slot = self.next.fetch_add(1, Relaxed) % (VIEWS / GROUP) * GROUP;
        (
            self.cpu + (slot * self.step) as usize,
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + u64::from(slot * self.step) },
        )
    }

    /// Our guide textures for `size`: the ones there are, else new ones.
    fn guides(&self, device: &ID3D12Device, size: [u32; 2]) -> Option<Guides4> {
        let mut slot = self.guides.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = slot.as_ref().filter(|g| g.size == size) {
            return Some(g.clone());
        }
        let made = Guides4 {
            size,
            normals: texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT, "normals and roughness")?,
            diffuse: texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT, "diffuse albedo")?,
            specular: texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT, "specular albedo")?,
            hit: texture(device, size, DXGI_FORMAT_R16_FLOAT, "hit distance")?,
        };
        tracing::info!(size = format_args!("{}x{}", size[0], size[1]), "DLSS Ray Reconstruction: guide textures made for the render size");
        *slot = Some(made.clone());
        Some(made)
    }

    /// Our half-size hit distance texture for `size`.
    fn half(&self, device: &ID3D12Device, size: [u32; 2]) -> Option<ID3D12Resource> {
        let mut slot = self.half.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((s, t)) = slot.as_ref()
            && *s == size
        {
            return Some(t.clone());
        }
        let made = texture(device, size, DXGI_FORMAT_R16_FLOAT, "half-size hit distance")?;
        *slot = Some((size, made.clone()));
        Some(made)
    }

    /// Our glass texture for `size`.
    fn glass(&self, device: &ID3D12Device, size: [u32; 2]) -> Option<ID3D12Resource> {
        let mut slot = self.glass.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((s, t)) = slot.as_ref()
            && *s == size
        {
            return Some(t.clone());
        }
        let made = texture(device, size, DXGI_FORMAT_R8_UNORM, "glass")?;
        *slot = Some((size, made.clone()));
        Some(made)
    }
}

/// A texture of ours that shaders write and read, resting in the common
/// layout.
fn texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, what: &str) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture; the common state is the common
    // layout.
    let result = unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    match (result, made) {
        (Ok(()), Some(t)) => {
            crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &t);
            Some(t)
        }
        (result, _) => {
            give_up(format!("a texture for the {what} ({}x{}: {result:?})", size[0], size[1]));
            None
        }
    }
}

/// A format shaders can read of a texture of format `own` that a view of
/// the title's names in `viewed` (0: none): a typed texture's own; a
/// typeless one's in the view's format, else in the float (`uint`: the
/// unsigned integer) format of its size; a depth format's first plane.
fn read_format(own: u32, viewed: u32, uint: bool) -> u32 {
    let typed = |f: u32| match f {
        // R32G32B32A32, R16G16B16A16, R32G32, R10G10B10A2, R8G8B8A8,
        // R16G16, R32, R8G8, R16, R8 typeless.
        1 => if uint { 3 } else { 2 },
        9 => if uint { 12 } else { 10 },
        15 => if uint { 17 } else { 16 },
        23 => if uint { 25 } else { 24 },
        27 => if uint { 30 } else { 28 },
        33 => if uint { 36 } else { 34 },
        39 => if uint { 42 } else { 41 },
        47 => if uint { 50 } else { 49 },
        53 => if uint { 57 } else { 54 },
        60 => if uint { 62 } else { 61 },
        // Depth: its plane as shaders read it.
        40 => 41,
        19 | 20 => 21,
        44 | 45 => 46,
        55 => 56,
        other => other,
    };
    let typeless = matches!(own, 1 | 9 | 15 | 23 | 27 | 33 | 39 | 47 | 53 | 60 | 19 | 44);
    match (typeless, viewed) {
        (true, v) if v != 0 => typed(v),
        _ => typed(own),
    }
}

/// A shader view of `resource` (none: a null view) in `format`, first mip,
/// first plane, at `at`.
fn srv(device: &ID3D12Device, resource: Option<&ID3D12Resource>, format: u32, at: usize) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT(format as i32),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
        },
    };
    let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at };
    // SAFETY: a slot of our heap; a live resource or none.
    unsafe { device.CreateShaderResourceView(resource, Some(&desc), handle) };
    crate::shows::wrote(handle, resource, "as a view of DLSS Ray Reconstruction's pass");
}

/// An unordered access view of `resource` (none: a null view) at `at`.
fn uav(device: &ID3D12Device, resource: Option<&ID3D12Resource>, format: u32, at: usize) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT(format as i32),
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at };
    // SAFETY: a slot of our heap; a live resource or none.
    unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), handle) };
    crate::shows::wrote(handle, resource, "as a view DLSS Ray Reconstruction's pass writes");
}

/// The shader views of a pass: `given` by register, null views elsewhere
/// (unsigned for t6 and t7, the ray mask's and alpha surfaces' registers).
fn srvs(device: &ID3D12Device, base: usize, step: u32, given: &[(u32, &ID3D12Resource, u32)]) {
    for t in 0..SRVS {
        let at = base + (t * step) as usize;
        match given.iter().find(|(r, _, _)| *r == t) {
            Some((_, resource, format)) => srv(device, Some(resource), *format, at),
            None => srv(
                device,
                None,
                match t {
                    6 => DXGI_FORMAT_R32_UINT.0 as u32,
                    7 => DXGI_FORMAT_R32G32_UINT.0 as u32,
                    _ => DXGI_FORMAT_R32_FLOAT.0 as u32,
                },
                at,
            ),
        }
    }
}

/// The unordered access views of a pass: `given` by register, null views
/// elsewhere.
fn uavs(device: &ID3D12Device, base: usize, step: u32, given: &[(u32, &ID3D12Resource, u32)]) {
    for u in 0..UAVS {
        let at = base + ((SRVS + u) * step) as usize;
        match given.iter().find(|(r, _, _)| *r == u) {
            Some((_, resource, format)) => uav(device, Some(resource), *format, at),
            None => uav(device, None, DXGI_FORMAT_R32_FLOAT.0 as u32, at),
        }
    }
}

/// Whether a resource is a 2D texture.
fn flat(texture: &ID3D12Resource) -> bool {
    // SAFETY: a live resource.
    unsafe { texture.GetDesc() }.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
}

fn format_of(texture: &ID3D12Resource) -> (u32, [u32; 2]) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc.Format.0 as u32, [desc.Width as u32, desc.Height])
}

/// Records one dispatch of `kernel` on `list` with `set`, the views in the
/// group at `table`, `groups` groups.
fn record(
    list: &HostList,
    pass: &Pass,
    pipeline: &ID3D12PipelineState,
    table: D3D12_GPU_DESCRIPTOR_HANDLE,
    set: &Set,
    groups: [u32; 2],
    barriers: [&[crate::barriers::Texture]; 2],
) {
    let l = &list.list;
    // SAFETY: an open list; our heap, root signature and pipeline, live as
    // long as the process; constants of the root signature's count; the
    // textures the barriers name, which the caller keeps.
    unsafe {
        crate::barriers::record_textures(l, barriers[0]);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, std::ptr::from_ref(set).cast(), 0);
        l.SetComputeRootDescriptorTable(1, table);
        l.Dispatch(groups[0].div_ceil(8), groups[1].div_ceil(8), 1);
        crate::barriers::record_textures(l, barriers[1]);
    }
}

/// The opaque reflections' temporal resolve was dispatched on `list`
/// ([`REFLECTIONS`]), with `views` the title's views at [`HIT_TABLE`] and
/// [`MASK_TABLE`] of its tables: while Ray Reconstruction evaluates, the
/// tracer's hit distances are taken into our half-size texture by a pass
/// right behind it, and the title's state is set again by its next draw or
/// dispatch.
pub(crate) fn reflections_resolved(list: &HostList, state: &mut crate::draw::State, views: [Option<View>; 2]) {
    let frame = crate::frame::current();
    if !hits_wanted() || GIVEN_UP.get().is_some() || frame.saturating_sub(LAST_GUIDES.load(Relaxed)) > 2 {
        return;
    }
    let resolved = views.map(|v| match v {
        Some(View::Shader(resource, words)) => {
            let host = crate::dlss::input_resource(list, resource as This)?;
            let viewed = words.map_or(0, |w| crate::resource::pc_format(w[0]));
            Some((host.clone(), viewed))
        }
        _ => None,
    });
    let [Some((hit, hit_viewed)), Some((mask, mask_viewed))] = resolved else {
        HIT_MISSED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS Ray Reconstruction: the reflections' resolve names no textures where its hit distances and ray mask were read; no hit distances (said once; counted)");
        }
        return;
    };
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let Some(pass) = pass(device) else { return };
    let Some(pipeline) = pass.pipeline(device, Kernel::Decode) else { return };
    let (hit_format, hit_size) = format_of(&hit);
    let (mask_format, mask_size) = format_of(&mask);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        // SAFETY: live resources.
        let [h, m] = [&hit, &mask].map(|t| unsafe { t.GetDesc() });
        tracing::info!(
            hit = format!("{:?} {}x{} format {} viewed {} mips {} layers {}", h.Dimension, h.Width, h.Height, h.Format.0, hit_viewed, h.MipLevels, h.DepthOrArraySize),
            mask = format!("{:?} {}x{} format {} viewed {} mips {} layers {}", m.Dimension, m.Width, m.Height, m.Format.0, mask_viewed, m.MipLevels, m.DepthOrArraySize),
            "DLSS Ray Reconstruction: the reflections' hit distances and ray mask as the resolve reads them"
        );
    }
    if !flat(&hit) || !flat(&mask) {
        HIT_MISSED.fetch_add(1, Relaxed);
        return;
    }
    // Both at half the render size; where a texture is larger (made for a
    // larger render), its top left corner.
    let size = [hit_size[0].min(mask_size[0]), hit_size[1].min(mask_size[1])];
    let Some(half) = pass.half(device, size) else { return };
    let (base, table) = pass.group();
    srvs(device, base, pass.step, &[(5, &hit, read_format(hit_format, hit_viewed, false)), (6, &mask, read_format(mask_format, mask_viewed, true))]);
    uavs(device, base, pass.step, &[(0, &half, DXGI_FORMAT_R16_FLOAT.0 as u32)]);
    let set = Set { half: size, far_hit: FAR_HIT, ..Default::default() };
    let [there, back] = crate::barriers::written_by_compute(&half);
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's hit distances");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS Ray Reconstruction (ours): the reflections' hit distances taken".to_owned());
    record(list, pass, pipeline, table, &set, size, [&[there], &[back]]);
    list.keep(&half);
    list.keep(&hit);
    list.keep(&mask);
    state.after_foreign(list);
    HITS_TAKEN.store(frame, Relaxed);
    HIT_PASSES.fetch_add(1, Relaxed);
}

/// Frame of the last glass taken ([`glass_resolved`]).
static GLASS_TAKEN: AtomicU64 = AtomicU64::new(0);
static GLASS_PASSES: AtomicU64 = AtomicU64::new(0);
static WITH_GLASS: AtomicU64 = AtomicU64::new(0);
/// Since the last report: guide passes with a G-buffer set of fewer than
/// six targets, and of six or more.
static GBUFFER_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The glass reflections' temporal resolve was dispatched on `list`
/// ([`GLASS`]), with `view` the title's view at [`ALPHA_TABLE`]: while Ray
/// Reconstruction evaluates with glass guides, where glass is is taken into
/// our texture by a pass right behind it.
pub(crate) fn glass_resolved(list: &HostList, state: &mut crate::draw::State, view: Option<View>) {
    let frame = crate::frame::current();
    if glass_weight() <= 0.0 || GIVEN_UP.get().is_some() || frame.saturating_sub(LAST_GUIDES.load(Relaxed)) > 2 {
        return;
    }
    let Some(View::Shader(resource, words)) = view else { return };
    let Some(alpha) = crate::dlss::input_resource(list, resource as This).cloned() else { return };
    let viewed = words.map_or(0, |w| crate::resource::pc_format(w[0]));
    let (own, size) = format_of(&alpha);
    let format = read_format(own, viewed, true);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(
            size = format_args!("{}x{}", size[0], size[1]),
            format = own,
            viewed,
            "DLSS Ray Reconstruction: the alpha surfaces as the glass reflections' resolve reads them"
        );
    }
    if !flat(&alpha) || format != DXGI_FORMAT_R32G32_UINT.0 as u32 {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let Some(pass) = pass(device) else { return };
    let Some(pipeline) = pass.pipeline(device, Kernel::Glass) else { return };
    let Some(glass) = pass.glass(device, size) else { return };
    let (base, table) = pass.group();
    srvs(device, base, pass.step, &[(7, &alpha, format)]);
    uavs(device, base, pass.step, &[(0, &glass, DXGI_FORMAT_R8_UNORM.0 as u32)]);
    let set = Set { size, ..Default::default() };
    let [there, back] = crate::barriers::written_by_compute(&glass);
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's glass");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS Ray Reconstruction (ours): the glass taken".to_owned());
    record(list, pass, pipeline, table, &set, size, [&[there], &[back]]);
    list.keep(&glass);
    list.keep(&alpha);
    state.after_foreign(list);
    GLASS_TAKEN.store(frame, Relaxed);
    GLASS_PASSES.fetch_add(1, Relaxed);
}

/// What the evaluation takes besides the upscaler's inputs.
pub(crate) struct Guides {
    pub(crate) normals: ID3D12Resource,
    pub(crate) diffuse: ID3D12Resource,
    pub(crate) specular: ID3D12Resource,
    /// None: no hit distances this frame.
    pub(crate) hit: Option<ID3D12Resource>,
    /// World to view, then view to clip, row-major; none without the
    /// camera.
    pub(crate) matrices: Option<[f32; 32]>,
}

/// Records the guides' pass into `list` right before an evaluation at the
/// render size `render`, with `depth` the host texture of the dispatch's
/// depth and `camera` the title's (module comment); the title's state is
/// set again by its next draw or dispatch. None if the pass cannot run (it
/// is then given up for the run).
pub(crate) fn guides(
    list: &HostList,
    state: &mut crate::draw::State,
    depth: &ID3D12Resource,
    render: [u32; 2],
    depth_inverted: bool,
    camera: Option<&CameraNow>,
) -> Option<Guides> {
    let frame = crate::frame::current();
    LAST_GUIDES.store(frame, Relaxed);
    FIRST_GUIDES.get_or_init(Instant::now);
    let host = crate::host::host()?;
    let device = &host.device;
    let pass = pass(device)?;
    let pipeline = pass.pipeline(device, Kernel::Guide)?;
    let ours = pass.guides(device, render)?;
    let mut flags = if depth_inverted { DEPTH_INVERTED } else { 0 };
    let mut reads: Vec<(u32, ID3D12Resource, u32)> = Vec::with_capacity(5);
    let (depth_format, _) = format_of(depth);
    reads.push((0, depth.clone(), read_format(depth_format, 0, false)));
    if let Some(g) = gbuffer_now(render) {
        for (i, (resource, viewed)) in g.targets.into_iter().enumerate() {
            let Some(texture) = crate::dlss::input_resource(list, resource as This) else { continue };
            let (own, size) = format_of(texture);
            if size != render || !flat(texture) {
                continue;
            }
            reads.push((i as u32 + 1, texture.clone(), read_format(own, viewed, false)));
            flags |= [HAS_ALBEDO, HAS_NORMALS, HAS_SPECULAR][i];
        }
        WITH_GBUFFER.fetch_add(1, Relaxed);
        WITH_GBUFFER_EVER.fetch_add(1, Relaxed);
        GBUFFER_COUNTS[usize::from(g.count >= 6)].fetch_add(1, Relaxed);
    }
    let mut set = Set { size: render, roughness: 0.5, far_hit: FAR_HIT, ..Default::default() };
    if let Some(c) = camera {
        flags |= HAS_CAMERA;
        (set.tan, set.right, set.up, set.forward) = (c.tan_half, c.right, c.up, c.forward);
        WITH_CAMERA.fetch_add(1, Relaxed);
    }
    let half = pass.half.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // The frame count moves at the title's frame waits, which fall between
    // its reflection resolve and its upscale: the resolve of this picture
    // was counted in this frame or the one before (the snapshot read here
    // is the last one recorded before this, in the lists' order).
    let lag = frame.saturating_sub(HITS_TAKEN.load(Relaxed));
    HIT_LAG[lag.min(2) as usize].fetch_add(1, Relaxed);
    let hits = camera.is_some() && hits_wanted() && lag <= 1;
    if hits && let Some((size, half)) = half {
        flags |= HAS_HIT;
        set.half = size;
        reads.push((4, half, DXGI_FORMAT_R16_FLOAT.0 as u32));
        WITH_HITS.fetch_add(1, Relaxed);
    }
    let glass = pass.glass.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if glass_weight() > 0.0
        && frame.saturating_sub(GLASS_TAKEN.load(Relaxed)) <= 1
        && let Some((_, glass)) = glass
    {
        flags |= HAS_GLASS;
        set.glass = glass_weight();
        reads.push((5, glass, DXGI_FORMAT_R8_UNORM.0 as u32));
        WITH_GLASS.fetch_add(1, Relaxed);
    }
    set.flags = flags;
    let (base, table) = pass.group();
    let given: Vec<(u32, &ID3D12Resource, u32)> = reads.iter().map(|(r, t, f)| (*r, t, *f)).collect();
    srvs(device, base, pass.step, &given);
    let rgba16 = DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32;
    let writes = [
        (0, &ours.normals, rgba16),
        (1, &ours.diffuse, rgba16),
        (2, &ours.specular, rgba16),
        (3, &ours.hit, DXGI_FORMAT_R16_FLOAT.0 as u32),
    ];
    uavs(device, base, pass.step, &writes);
    let barriers = writes.map(|(_, t, _)| crate::barriers::written_by_compute(t));
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's guides");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS Ray Reconstruction (ours): the guides written".to_owned());
    record(list, pass, pipeline, table, &set, render, [&barriers.map(|b| b[0]), &barriers.map(|b| b[1])]);
    for (_, t, _) in &reads {
        list.keep(t);
    }
    for (_, t, _) in &writes {
        list.keep(*t);
    }
    state.after_foreign(list);
    GUIDE_PASSES.fetch_add(1, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    note_progress();
    let matrices = camera.map(|c| {
        let mut m = [0.0f32; 32];
        for (i, v) in c.world_to_view.iter().flatten().chain(c.view_to_clip.iter().flatten()).enumerate() {
            m[i] = *v;
        }
        m
    });
    let hit = hits.then(|| ours.hit.clone());
    Some(Guides { normals: ours.normals, diffuse: ours.diffuse, specular: ours.specular, hit, matrices })
}

/// After an evaluation into `output` (the host texture of the title's
/// output, in the unordered access layout): with `LARP_DLSS_RR_SHOW`, the
/// guide it asks for now written over it.
pub(crate) fn show_over(list: &HostList, state: &mut crate::draw::State, output: &ID3D12Resource, render: [u32; 2], upscale: [u32; 2]) {
    let Some(show) = show() else { return };
    let seconds = FIRST_GUIDES.get().map_or(0.0, |t| t.elapsed().as_secs_f32());
    let guide = showing(show, seconds);
    if guide == 0 {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let Some(pass) = pass(device) else { return };
    let Some(pipeline) = pass.pipeline(device, Kernel::Show) else { return };
    let Some(ours) = pass.guides.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|g| g.size == render) else { return };
    let (own, _) = format_of(output);
    let format = read_format(own, 0, false);
    // The glass tint reads the picture too.
    if !writable(device, format, guide == 6) {
        return;
    }
    let glass = pass.glass.lock().unwrap_or_else(|e| e.into_inner()).clone().map(|(_, g)| g);
    let (base, table) = pass.group();
    let rgba16 = DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32;
    srvs(
        device,
        base,
        pass.step,
        &[(0, &ours.normals, rgba16), (1, &ours.diffuse, rgba16), (2, &ours.specular, rgba16), (3, &ours.hit, DXGI_FORMAT_R16_FLOAT.0 as u32)]
            .into_iter()
            .chain(glass.as_ref().map(|g| (4, g, DXGI_FORMAT_R8_UNORM.0 as u32)))
            .collect::<Vec<_>>(),
    );
    uavs(device, base, pass.step, &[(0, output, format)]);
    let set = Set { size: render, show: guide, out_width: upscale[0], out_height: upscale[1], ..Default::default() };
    let [before, after] = crate::barriers::unordered_around(output);
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's guide shown");
    record(list, pass, pipeline, table, &set, upscale, [&[before], &[after]]);
    list.keep(&ours.normals);
    list.keep(&ours.diffuse);
    list.keep(&ours.specular);
    list.keep(&ours.hit);
    if let Some(g) = &glass {
        list.keep(g);
    }
    state.after_foreign(list);
    SHOWN.fetch_add(1, Relaxed);
}

/// Whether shaders on the host can store to `format` through a typed
/// unordered access view (`load`: and load from it).
fn writable(device: &ID3D12Device, format: u32, load: bool) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT(format as i32), ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
        && (!load || support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 != 0)
}

/// For the settings menu, after "DLSS Ray Reconstruction answers.": what of
/// the title's it takes.
pub(crate) fn status() -> String {
    let mut said = Vec::new();
    match HELD.get() {
        Some(held) => said.push(format!("Title denoisers off: {}.", held.join(", "))),
        None => said.push("Title denoisers kept (they are held off only when it answers at the start).".to_owned()),
    }
    if LAST_GUIDES.load(Relaxed) != 0 && WITH_GBUFFER_EVER.load(Relaxed) == 0 {
        said.push("No G-buffer seen: stand-in guides.".to_owned());
    }
    if glass_weight() > 0.0 {
        said.push(format!("Glass guides blended {:.0}% towards the glass.", glass_weight() * 100.0));
    }
    said.join(" ")
}

/// For the settings menu while another upscaler answers: the title's
/// denoisers held off at the start stay so until the next start.
pub(crate) fn status_elsewhere() -> String {
    match HELD.get() {
        Some(held) => format!("The title's {} denoisers stay off until the next start.", held.join(", ")),
        None => String::new(),
    }
}

/// Guide passes that had the G-buffer, since the start.
static WITH_GBUFFER_EVER: AtomicU64 = AtomicU64::new(0);

// The colour before transparency (`DLSSD.ColorBeforeTransparency`, with
// the upscaler's colour as `DLSSD.ColorAfterTransparency`), after
// rickestrickster/larp's `dlssrr.rs` (GPL; its `snapshot_before_transparency`):
// what glass, particles and other forward draws add over the lit opaque
// scene is told apart, so Ray Reconstruction does not take them into the
// history of the surfaces behind (ghosting and smears in motion). Taken by
// a copy of the title's colour target at the first draw after an
// evaluation that sets a single target with the G-buffer's depth (the
// title's forward and transparent passes; its deferred programs set six
// and its lighting is compute). Bound only where the copy's texture is the
// one the upscaler is given as its colour. Off by default
// (`LARP_DLSS_RR_TRANSPARENCY=1` on): in rrbt50 (12-10) 40-80 % of the
// evaluations found a copy, and the copy is not tied to the evaluation's
// own frame (the recording threads can take the next frame's first); it
// wants a frame match before it is on.

/// The G-buffer's depth (the title's resource) of its main set of six.
static GBUFFER_DEPTH: AtomicUsize = AtomicUsize::new(0);
/// Set at each evaluation: the next single-target draw with the G-buffer's
/// depth is copied.
static BEFORE_ARMED: AtomicBool = AtomicBool::new(false);
/// The last copy: the host texture it was taken from (raw) and ours.
static BEFORE_TAKEN: Mutex<Option<(usize, ID3D12Resource)>> = Mutex::new(None);
/// Our textures (two, taken in turn), by the size and format they were made for.
static BEFORE_POOL: Mutex<Option<(u64, u32, i32, [ID3D12Resource; 2])>> = Mutex::new(None);
static BEFORE_NEXT: AtomicUsize = AtomicUsize::new(0);
/// Copies taken, bound at an evaluation, and evaluations without one (or
/// with one of another texture).
static BEFORE_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn before_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| var("LARP_DLSS_RR_TRANSPARENCY").and_then(|v| parse_switch(&v)).unwrap_or(false))
}

/// Whether a draw setting a single target with a depth should be offered
/// to [`before_transparency`] (one load; true only while Ray
/// Reconstruction evaluates).
#[inline]
pub(crate) fn taking_before_transparency() -> bool {
    BEFORE_ARMED.load(Relaxed)
}

/// The title set `color` (its resource) as its only target with `depth`:
/// the first such set with the G-buffer's depth after an evaluation is
/// copied into a texture of ours, recorded here in `list`.
pub(crate) fn before_transparency(list: &HostList, color: usize, depth: usize) {
    use windows::core::Interface;
    if depth != GBUFFER_DEPTH.load(Relaxed) {
        return;
    }
    let Some(texture) = crate::resource::host_resource(color as This) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    let format = match desc.Format {
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
        _ => return,
    };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.MipLevels != 1
        || desc.SampleDesc.Count != 1
    {
        return;
    }
    let Some(host_texture) = crate::resource::host_copy(color as This) else { return };
    let Some(layout) = list
        .stated_layout(&host_texture)
        .or_else(|| list.layout_of_now(&host_texture, 0))
        .filter(|&l| l != crate::barriers::LAYOUT_UNDEFINED)
    else {
        return;
    };
    // One copy for each evaluation.
    if !BEFORE_ARMED.swap(false, Relaxed) {
        return;
    }
    let Some(device) = crate::host::host().map(|h| &h.device) else { return };
    let snap = {
        let mut pool = BEFORE_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.as_ref().is_none_or(|p| (p.0, p.1, p.2) != (desc.Width, desc.Height, format.0)) {
            let size = [desc.Width as u32, desc.Height];
            let made = (|| Some([0, 1].map(|_| copy_texture(device, size, format)).into_iter().collect::<Option<Vec<_>>>()?))();
            let Some(made) = made.and_then(|v| <[ID3D12Resource; 2]>::try_from(v).ok()) else { return };
            *pool = Some((desc.Width, desc.Height, format.0, made));
        }
        let at = BEFORE_NEXT.fetch_add(1, Relaxed) % 2;
        pool.as_ref().map(|p| p.3[at].clone())
    };
    let Some(snap) = snap else { return };
    let [to, back] = crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    let [into, out] = crate::barriers::copied_into(&snap);
    crate::barriers::record_textures(&list.list, &[to, into]);
    // SAFETY: an open list; the source in a copy-source layout, ours a copy's
    // destination; same size, one level, formats of one family.
    unsafe { list.list.CopyResource(&snap, texture) };
    crate::barriers::record_textures(&list.list, &[back, out]);
    list.keep(&snap);
    list.hold(Box::new(host_texture));
    *BEFORE_TAKEN.lock().unwrap_or_else(|e| e.into_inner()) = Some((texture.as_raw() as usize, snap));
    if BEFORE_COUNTS[0].fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = desc.Format.0,
            "DLSS Ray Reconstruction: the colour before transparency taken (the first draw with one target and \
             the G-buffer's depth after an evaluation)"
        );
    }
}

/// At an evaluation with `color` (the host texture, raw) as its colour:
/// the copy taken before transparency if it is of that texture. Arms the
/// next copy.
pub(crate) fn before_transparency_for(color: *mut core::ffi::c_void) -> Option<ID3D12Resource> {
    if !before_wanted() {
        return None;
    }
    BEFORE_ARMED.store(true, Relaxed);
    let taken = BEFORE_TAKEN.lock().unwrap_or_else(|e| e.into_inner()).take();
    match taken {
        Some((source, snap)) if source == color as usize => {
            if BEFORE_COUNTS[1].fetch_add(1, Relaxed) == 0 {
                tracing::info!("DLSS Ray Reconstruction: the colour before transparency given (DLSSD.ColorBeforeTransparency)");
            }
            Some(snap)
        }
        other => {
            if BEFORE_COUNTS[2].fetch_add(1, Relaxed) == 0 {
                tracing::info!(
                    copied_from_another = other.is_some(),
                    "DLSS Ray Reconstruction: an evaluation without the colour before transparency (said once; counted)"
                );
            }
            None
        }
    }
}

fn copy_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture, in the common layout.
    let result = unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    match (result, made) {
        (Ok(()), Some(t)) => {
            crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &t);
            Some(t)
        }
        (result, _) => {
            tracing::warn!("DLSS Ray Reconstruction: no texture for the colour before transparency ({result:?})");
            None
        }
    }
}

/// The report's line (diagnostics builds), once guides were made.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if LAST_GUIDES.load(Relaxed) == 0 {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    tracing::debug!(
        "  DLSS Ray Reconstruction per frame: {:.2} guide passes, {:.2} with the G-buffer, {:.2} with hit distances, \
         {:.2} with the camera; {:.2} hit distance passes, {:.2} resolves without their views; {:.2} guides shown{}",
        per(&GUIDE_PASSES),
        per(&WITH_GBUFFER),
        per(&WITH_HITS),
        per(&WITH_CAMERA),
        per(&HIT_PASSES),
        per(&HIT_MISSED),
        per(&SHOWN),
        GIVEN_UP.get().map_or(String::new(), |why| format!("; given up: {why}")),
    );
}

/// Without diagnostics (no report): a line every 10 s of how the guides
/// stood in that time.
#[cfg(not(feature = "diagnostics"))]
fn note_progress() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            Some(t) if now.duration_since(t).as_secs() < 10 => return,
            _ => *last = Some(now),
        }
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed);
    tracing::info!(
        guide_passes = take(&GUIDE_PASSES),
        with_gbuffer = take(&WITH_GBUFFER),
        gbuffer_sets_small_main = ?GBUFFER_COUNTS.each_ref().map(take),
        with_hits = take(&WITH_HITS),
        with_camera = take(&WITH_CAMERA),
        hit_passes = take(&HIT_PASSES),
        resolves_without_views = take(&HIT_MISSED),
        shown = take(&SHOWN),
        hit_lag = ?HIT_LAG.each_ref().map(take),
        glass_passes = take(&GLASS_PASSES),
        with_glass = take(&WITH_GLASS),
        before_transparency_taken_given_missed = ?BEFORE_COUNTS.each_ref().map(take),
        "DLSS Ray Reconstruction: since the last such line"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rr_preset_newest_by_default() {
        assert_eq!(preset_or(None, false), 6, "F, the newest model");
        assert_eq!(preset_or(None, true), 0, "NVIDIA's pick when the DLL refuses F");
        assert_eq!(preset_or(Some(4), false), 4, "D set by hand");
        assert_eq!(preset_or(Some(0), false), 0, "NVIDIA's pick set by hand");
        assert_eq!(parse_preset("f"), 6);
    }

    use super::*;

    #[test]
    fn cards() {
        assert!(rtx40_or_later("NVIDIA GeForce RTX 5080"));
        assert!(rtx40_or_later("NVIDIA GeForce RTX 4060 Laptop GPU"));
        assert!(rtx40_or_later("NVIDIA RTX 4000 Ada Generation"));
        assert!(!rtx40_or_later("NVIDIA GeForce RTX 3090"));
        assert!(!rtx40_or_later("NVIDIA GeForce RTX 2080 Ti"));
        assert!(!rtx40_or_later("AMD Radeon RX 7900 XTX"));
        assert!(!rtx40_or_later("NVIDIA RTX A6000"));
    }

    #[test]
    fn raw_switches() {
        let none = |_: &str| None;
        assert_eq!(raw_from(None, none), [false; 4]);
        assert_eq!(raw_from(Some("all"), none), [true; 4]);
        assert_eq!(raw_from(Some("none"), none), [false; 4]);
        assert_eq!(raw_from(Some("gi, glass"), none), [false, true, true, false]);
        let one = |name: &str| (name == "reflections").then(|| "0".to_owned());
        assert_eq!(raw_from(Some("all"), one), [false, true, true, true]);
        // Every hold parses as `LARP_SHADER_CONSTANT_OF` takes it.
        for r in &RAW {
            let parsed = larp_shader::emit::parse_program_constants(&format!("{}:{}", r.program, r.hold));
            assert_eq!(parsed.len(), 1, "{}", r.name);
        }
    }

    #[test]
    fn presets_and_show() {
        assert_eq!(parse_preset("D"), 4);
        assert_eq!(parse_preset("f"), 6);
        assert_eq!(parse_preset("5"), 5);
        assert_eq!(parse_preset("?"), 0);
        let s = parse_show("albedo,normals,hit@60/4").unwrap();
        assert_eq!(s.guides, vec![1, 2, 5]);
        assert_eq!(showing(&s, 10.0), 0);
        assert_eq!(showing(&s, 61.0), 1);
        assert_eq!(showing(&s, 65.0), 2);
        assert_eq!(showing(&s, 69.0), 5);
        assert_eq!(showing(&s, 73.0), 0);
        assert_eq!(parse_show("specular").unwrap().timed, None);
        assert!(parse_show("nothing").is_none());
        assert_eq!(parse_show("glass").unwrap().guides, vec![6]);
    }

    #[test]
    fn glass_switch() {
        assert_eq!(parse_glass(None), GLASS_DEFAULT);
        assert_eq!(parse_glass(Some("0")), 0.0);
        assert_eq!(parse_glass(Some("off")), 0.0);
        assert_eq!(parse_glass(Some("on")), GLASS_DEFAULT);
        assert_eq!(parse_glass(Some("1")), 1.0);
        assert_eq!(parse_glass(Some("0.5")), 0.5);
        assert_eq!(parse_glass(Some("7")), 1.0);
    }

    #[test]
    fn formats() {
        // Typed: its own; typeless: the view's, else float or uint.
        assert_eq!(read_format(28, 29, false), 28);
        assert_eq!(read_format(27, 29, false), 29);
        assert_eq!(read_format(27, 0, false), 28);
        assert_eq!(read_format(39, 0, true), 42);
        assert_eq!(read_format(39, 41, false), 41);
        assert_eq!(read_format(42, 0, true), 42);
        // Depth: the plane shaders read.
        assert_eq!(read_format(40, 0, false), 41);
        assert_eq!(read_format(20, 0, false), 21);
        assert_eq!(read_format(44, 0, false), 46);
    }
}
