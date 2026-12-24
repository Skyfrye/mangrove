//! AMD FSR frame generation: the second of [`crate::dlssfg`]'s two
//! generators, through AMD's runtime ([`crate::ffx`]), which runs the newest
//! version the card has (FSR 4's frame generation on the cards that have
//! it, else FSR 3.1's frame interpolation). It generates one frame to each
//! of the title's.
//!
//! It is driven by hand (`frame-interpolation-api.md`, "Dispatch frame
//! generation"): AMD's replacement swap chain is not made, since
//! [`crate::dlssfg`] shows and paces the pictures itself. The configuration
//! and the preparation name `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`
//! (the generation has no flags), which keeps the
//! context off the swap chain, as AMD's sample does where it has no
//! replacement swap chain (`fsrapirendermodule.cpp`).
//!
//! A frame of the title's is given to it by three calls, in the order FSR 4
//! requires (`frame-interpolation-ml.md`, "Call order"), all recorded at the
//! title's present on [`crate::dlssfg`]'s list, on the graphics queue
//! (no asynchronous work): the configuration; the preparation, with the
//! frame's depth, motion vectors, jitter and camera, as the title gives
//! them to its own FidelityFX upscaler; and the generation, with the
//! title's picture in and the frame before it out. The three name one
//! frame number, one more than the last frame's: any other step, or a
//! reset, starts the generation anew.
//!
//! The context is not thread-safe (`frame-interpolation-api.md`, "Thread
//! safety"): it is made, used and destroyed under [`crate::dlssfg`]'s lock
//! of its presenting side.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows::core::Interface;

use crate::ffx::{self, Header, OK, Resource};

/// `FfxApiCreateContextFramegenerationFlags`.
const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

/// `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`.
const NO_SWAP_CHAIN: u32 = 1 << 3;

/// `FFX_FRAMEGENERATION_FLAG_DRAW_DEBUG_VIEW`: the generated picture holds
/// the runtime's debug views instead (only with `LARP_FSR_FG_DIAG`).
const DRAW_DEBUG_VIEW: u32 = 1 << 2;

/// `FFX_FRAMEGENERATION_VERSION`: the headers these descriptions are from
/// (4.0.2).
const HEADERS_VERSION: u32 = (4 << 22) | 2;

/// `FfxApiBackbufferTransferFunction`.
const TRANSFER_SRGB: u32 = 0;
const TRANSFER_PQ: u32 = 1;
const TRANSFER_SCRGB: u32 = 2;

/// `ffxCreateContextDescFrameGeneration`.
#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

/// `ffxCreateContextDescFrameGenerationVersion`.
#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

/// `ffxConfigureDescFrameGeneration`.
#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

/// `ffxDispatchDescFrameGenerationPrepareV2`.
#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

/// `ffxDispatchDescFrameGeneration`.
#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

/// `FfxApiEffectMemoryUsage` and `ffxQueryDescFrameGenerationGetGPUMemoryUsage`.
#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct MemoryQuery {
    header: Header,
    usage: *mut MemoryUsage,
}

// The headers' layouts on x64.
const _: () = {
    assert!(std::mem::size_of::<Resource>() == 48);
    assert!(std::mem::size_of::<CreateDesc>() == 40);
    assert!(std::mem::size_of::<Configure>() == 144);
    assert!(std::mem::size_of::<Prepare>() == 232);
    assert!(std::mem::size_of::<Generate>() == 312);
};

/// The context's creation flags for these inputs and pictures; a context
/// is made again when they change.
pub(crate) fn flags(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool, picture: DXGI_FORMAT) -> u32 {
    let mut flags = 0;
    for (on, flag) in [
        (depth_inverted, DEPTH_INVERTED),
        (vectors_jittered, MOTION_VECTORS_JITTERED),
        (vectors_at_output, MOTION_VECTORS_AT_OUTPUT),
        (hdr(picture), HIGH_DYNAMIC_RANGE),
    ] {
        if on {
            flags |= flag;
        }
    }
    flags
}

/// The swap chain's colour space is left at DXGI's default, which for a
/// half-float picture is linear scRGB; a 10-bit picture is HDR10 (PQ)
/// while `crate::hdr` has the swap chain in that colour space.
fn hdr(picture: DXGI_FORMAT) -> bool {
    picture == DXGI_FORMAT_R16G16B16A16_FLOAT || (picture == DXGI_FORMAT_R10G10B10A2_UNORM && crate::hdr::hdr_active())
}

/// The picture's transfer function and luminance range for frame
/// generation: scRGB's 1.0 is 80 nits, so a range of 0 to 80 leaves its
/// values as they are in the runtime's linear colour; PQ spans 0 to 10000.
fn transfer_and_luminance(picture: DXGI_FORMAT) -> (u32, [f32; 2]) {
    if picture == DXGI_FORMAT_R10G10B10A2_UNORM && crate::hdr::hdr_active() {
        (TRANSFER_PQ, [0.0, 10000.0])
    } else if picture == DXGI_FORMAT_R16G16B16A16_FLOAT {
        (TRANSFER_SCRGB, [0.0, 80.0])
    } else {
        (TRANSFER_SRGB, [0.0, 0.0])
    }
}

/// Why a context for pictures of `size` in the runtime's surface format
/// `format`, from inputs of `render` at most, is not asked of the runtime,
/// if it is not: a size of nothing, inputs larger than the pictures or a
/// format the runtime has no name for (0). What it would make of such a
/// description it does not always return as an error. Port of vodka
/// ad61e45, GPL-3.0, with the device-removed checks in `make` and `generate`.
fn unfit_context(size: [u32; 2], render: [u32; 2], format: u32) -> Option<String> {
    let [w, h] = size;
    let [rw, rh] = render;
    if w == 0 || h == 0 || rw == 0 || rh == 0 {
        return Some(format!("a size of nothing (pictures {w}x{h}, inputs {rw}x{rh})"));
    }
    if rw > w || rh > h {
        return Some(format!("inputs of {rw}x{rh}, larger than the pictures of {w}x{h}"));
    }
    if format == 0 {
        return Some("a picture format the runtime has no name for".to_owned());
    }
    None
}

/// Why a frame is not given to a context made for pictures of `size` and
/// inputs of `max_render` at most, if it is not: its pictures and inputs
/// are not of the sizes the context was made for, or its depth or motion
/// vector texture is smaller than the part of it the frame uses (the
/// runtime would read outside it).
fn unfit_frame(
    size: [u32; 2],
    max_render: [u32; 2],
    frame: [u32; 2],
    render: [u32; 2],
    depth: [u32; 2],
    vectors: [u32; 2],
    picture: [u32; 2],
    output: [u32; 2],
) -> Option<String> {
    let fits = |inner: [u32; 2], outer: [u32; 2]| inner[0] <= outer[0] && inner[1] <= outer[1];
    let text = |s: [u32; 2]| format!("{}x{}", s[0], s[1]);
    if frame != size || picture != size || output != size {
        return Some(format!(
            "pictures of {} (ours {} and {}) given to a context made for {}",
            text(frame),
            text(picture),
            text(output),
            text(size)
        ));
    }
    if render[0] == 0 || render[1] == 0 || !fits(render, max_render) {
        return Some(format!("inputs of {} given to a context made for {} at most", text(render), text(max_render)));
    }
    if !fits(render, depth) || !fits(render, vectors) {
        return Some(format!(
            "inputs of {} in a depth texture of {} and a motion vector texture of {}",
            text(render),
            text(depth),
            text(vectors)
        ));
    }
    None
}

/// `LARP_FSR_FG_DIAG=<file>`, a diagnostic (off unless set): a
/// generation's inputs, as the runtime is given them, are logged (its
/// first and every 1800th: the sizes and formats of its textures, the
/// render and display sizes, jitter, the vectors' scale, the camera's
/// planes, field of view and axes); and the file, read at most every
/// quarter second, picks a mode by the words in it ([`mode_of`]): `zero`
/// gives the runtime the vectors at scale zero (no motion: what it
/// generates then comes of depth, the two pictures and its own optical
/// flow), `debug` asks it for its debug view in the generated pictures,
/// `off` turns `crate::fsrvec`'s pass off (`LARP_FSR_FG_STILL_VECTORS`);
/// none of them (or no file) runs as without the switch. Each change of mode is
/// logged. Made to find where FSR's generated pictures go wrong on a still
/// screen (a scooter's shadow in strips, 12-19). None: unset; else the
/// mode.
fn diag() -> Option<u32> {
    static FILE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    static STATE: std::sync::Mutex<(Option<std::time::Instant>, u32)> = std::sync::Mutex::new((None, 0));
    let path = FILE
        .get_or_init(|| {
            let file = std::env::var_os("LARP_FSR_FG_DIAG").filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
            if let Some(file) = &file {
                tracing::info!(
                    file = %file.display(),
                    "FSR frame generation diagnostics (LARP_FSR_FG_DIAG): generations' inputs are logged; the \
                     file's words pick a mode: zero (the vectors at scale zero), debug (the runtime's debug view)"
                );
            }
            file
        })
        .as_ref()?;
    let mut state = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.0.is_none_or(|read| read.elapsed() >= std::time::Duration::from_millis(250)) {
        state.0 = Some(std::time::Instant::now());
        let mode = mode_of(&std::fs::read_to_string(path).unwrap_or_default());
        if mode != state.1 {
            tracing::info!(
                zero = mode & DIAG_ZERO != 0,
                debug = mode & DIAG_DEBUG != 0,
                still_vectors_off = mode & DIAG_OFF != 0,
                "FSR frame generation diagnostics: the mode changes"
            );
            state.1 = mode;
        }
    }
    Some(state.1)
}

/// [`diag`]'s modes.
const DIAG_ZERO: u32 = 1;
const DIAG_DEBUG: u32 = 2;
/// The word `off`: `crate::fsrvec`'s pass is off while it is there.
const DIAG_OFF: u32 = 4;

/// Whether [`diag`]'s file turns `crate::fsrvec`'s pass off now.
pub(crate) fn diag_turns_off_still_vectors() -> bool {
    diag().is_some_and(|mode| mode & DIAG_OFF != 0)
}

/// The mode the words of [`diag`]'s file pick.
fn mode_of(words: &str) -> u32 {
    let has = |word: &str| words.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w.eq_ignore_ascii_case(word));
    (if has("zero") { DIAG_ZERO } else { 0 })
        | (if has("debug") { DIAG_DEBUG } else { 0 })
        | (if has("off") { DIAG_OFF } else { 0 })
}

/// A texture's width, height and format, for a log.
fn described(texture: &ID3D12Resource) -> String {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    format!("{}x{} format {}", desc.Width, desc.Height, desc.Format.0)
}

/// The width and height of a texture.
fn dims(texture: &ID3D12Resource) -> [u32; 2] {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    [u32::try_from(desc.Width).unwrap_or(u32::MAX), desc.Height]
}

/// A frame generation context of the runtime's.
pub(crate) struct Context {
    handle: ffx::Context,
    /// The pictures' size and the largest inputs it was made for.
    size: [u32; 2],
    max_render: [u32; 2],
    /// Its creation flags ([`flags`]).
    flags: u32,
    /// The number of the next frame given to it.
    next: AtomicU64,
    /// The version the runtime runs for it, as it names it.
    pub(crate) provider: String,
    /// The card memory it took, in bytes (0: not said).
    pub(crate) memory: u64,
}

// SAFETY: the runtime's handle, used under [`crate::dlssfg`]'s lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(api) = ffx::api() else { return };
        // Every list of ours that named the context has run (as for NGX's
        // feature, `crate::dlssfg`). The SDK's shutdown configures the
        // context off first to flush its replacement swap chain's work,
        // which there is none of here.
        // SAFETY: a context the runtime made.
        let result = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
        if result != OK {
            tracing::warn!(result, "FSR frame generation: the context could not be destroyed");
        }
    }
}

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// The swap chain the pictures are shown on.
    pub swap_chain: *mut c_void,
    /// Our copies of the frame's depth and motion vectors, in the state of
    /// a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated one's
    /// texture, in the state of unordered access. Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub output: &'a ID3D12Resource,
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    /// As the title gives them to its upscaler: jitter in render pixels,
    /// the motion vectors' scale to pixels, the two plane distances in its
    /// order and the vertical field of view in radians.
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub frame_ms: f32,
    pub reset: bool,
    /// The camera in the world: its position and its unit axes.
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    /// The picture without the title's interface (`crate::hudless`), in the
    /// state of a shader's read outside the pixel stage; none: not given.
    pub hudless: Option<&'a ID3D12Resource>,
}

impl Context {
    /// A context for pictures of `size` and `format`, from inputs of
    /// `render` at most, with creation `flags` ([`flags`]).
    pub(crate) fn make(size: [u32; 2], format: DXGI_FORMAT, render: [u32; 2], flags: u32) -> Result<Context, String> {
        let api = ffx::api().ok_or("no FidelityFX runtime")?;
        if ffx::device_removed() {
            return Err("the host device is removed".to_owned());
        }
        if let Some(why) = unfit_context(size, render, ffx::surface_format(format)) {
            return Err(format!("the context is not asked for: {why}"));
        }
        let mut backend = ffx::backend().ok_or("no host device")?;
        let mut version =
            CreateVersion { header: Header { kind: ffx::CREATE_FRAMEGENERATION_VERSION, next: &mut backend.header }, version: HEADERS_VERSION };
        let mut desc = CreateDesc {
            header: Header { kind: ffx::CREATE_FRAMEGENERATION, next: &mut version.header },
            flags,
            display: size,
            max_render: render,
            format: ffx::surface_format(format),
        };
        let mut handle: ffx::Context = std::ptr::null_mut();
        // SAFETY: a chain of descriptions that live until the call returns;
        // no allocation callbacks.
        let result = unsafe { (api.create)(&mut handle, &mut desc.header, std::ptr::null()) };
        if result != OK || handle.is_null() {
            return Err(format!("the context could not be made (FidelityFX {result})"));
        }
        let provider = ffx::provider(&mut handle).unwrap_or_else(|| "?".to_owned());
        let mut usage = MemoryUsage::default();
        let mut query = MemoryQuery { header: Header::new(ffx::QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE), usage: &mut usage };
        // SAFETY: a context the runtime made; it writes the usage.
        let memory = if unsafe { (api.query)(&mut handle, &mut query.header) } == OK { usage.total } else { 0 };
        Ok(Context { handle, size, max_render: render, flags, next: AtomicU64::new(0), provider, memory })
    }

    /// Records the generation of the frame before `f`'s picture on `list`;
    /// Err: the call that failed and its code.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        let api = ffx::api().ok_or("no FidelityFX runtime")?;
        if ffx::device_removed() {
            return Err("the host device is removed".to_owned());
        }
        let unfit = unfit_frame(
            self.size,
            self.max_render,
            f.size,
            f.render,
            dims(f.depth),
            dims(f.vectors),
            dims(f.picture),
            dims(f.output),
        );
        if let Some(why) = unfit {
            return Err(format!("the frame is not given to the context: {why}"));
        }
        let frame = self.next.fetch_add(1, Relaxed);
        let diag = diag();
        let vectors_scale = if diag.is_some_and(|mode| mode & DIAG_ZERO != 0) {
            [0.0, 0.0]
        } else {
            f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v })
        };
        let debug = if diag.is_some_and(|mode| mode & DIAG_DEBUG != 0) { DRAW_DEBUG_VIEW } else { 0 };
        if diag.is_some() && frame % 1800 == 0 {
            tracing::info!(
                frame,
                display = format_args!("{}x{}", self.size[0], self.size[1]),
                max_render = format_args!("{}x{}", self.max_render[0], self.max_render[1]),
                render = format_args!("{}x{}", f.render[0], f.render[1]),
                flags = format_args!("{:#x}", self.flags),
                depth = %described(f.depth),
                vectors = %described(f.vectors),
                picture = %described(f.picture),
                output = %described(f.output),
                hudless = %f.hudless.map_or_else(|| "none".to_owned(), described),
                format = f.format.0,
                vectors_scale = ?vectors_scale,
                jitter = ?f.jitter,
                near = f.planes[0],
                far = f.planes[1],
                fov = f.fov,
                frame_ms = f.frame_ms,
                reset = f.reset,
                position = ?f.position,
                up = ?f.up,
                right = ?f.right,
                forward = ?f.forward,
                provider = %self.provider,
                "FSR frame generation diagnostics: a generation's inputs, as the runtime is given them (its first \
                 and every 1800th)"
            );
        }
        let rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let mut handle = self.handle;
        let configure = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: f.swap_chain,
            present_callback: std::ptr::null(),
            present_callback_context: std::ptr::null_mut(),
            generation_callback: std::ptr::null(),
            generation_callback_context: std::ptr::null_mut(),
            enabled: true,
            allow_async: false,
            hudless: f.hudless.map_or(Resource::NONE, |t| ffx::resource(t, ffx::STATE_COMPUTE_READ)),
            flags: NO_SWAP_CHAIN | debug,
            only_generated: false,
            rect,
            frame,
        };
        // SAFETY: a context the runtime made and a description that lives
        // until the call returns.
        let result = unsafe { (api.configure)(&mut handle, &configure.header) };
        if result != OK {
            return Err(format!("configuring returned FidelityFX {result}"));
        }
        let prepare = Prepare {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION_PREPARE_V2),
            frame,
            flags: NO_SWAP_CHAIN | debug,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter,
            vectors_scale,
            frame_ms: f.frame_ms,
            reset: f.reset,
            near: f.planes[0],
            far: f.planes[1],
            fov: f.fov,
            // As AMD's sample: the runtime's own unit.
            meters: 0.0,
            depth: ffx::resource(f.depth, ffx::STATE_COMPUTE_READ),
            vectors: ffx::resource(f.vectors, ffx::STATE_COMPUTE_READ),
            position: f.position,
            up: f.up,
            right: f.right,
            forward: f.forward,
        };
        // SAFETY: as above; an open list of ours and live textures.
        let result = unsafe { (api.dispatch)(&mut handle, &prepare.header) };
        if result != OK {
            return Err(format!("the preparation returned FidelityFX {result}"));
        }
        let mut outputs = [Resource::NONE; 4];
        outputs[0] = ffx::resource(f.output, ffx::STATE_UNORDERED_ACCESS);
        let (transfer, luminance) = transfer_and_luminance(f.format);
        let generate = Generate {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION),
            list: list.as_raw(),
            picture: ffx::resource(f.picture, ffx::STATE_COMPUTE_READ),
            outputs,
            count: 1,
            reset: f.reset,
            transfer,
            luminance,
            rect,
            frame,
        };
        // SAFETY: as above.
        let result = unsafe { (api.dispatch)(&mut handle, &generate.header) };
        if result != OK {
            return Err(format!("the generation returned FidelityFX {result}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{unfit_context, unfit_frame};

    #[test]
    fn a_context_is_asked_only_for_sizes_and_a_format_it_can_take() {
        // The run that crashed: 2560x1440 pictures (R8G8B8A8_UNORM, 10 to
        // the runtime) from FSR Quality's 1712x960.
        assert_eq!(unfit_context([2560, 1440], [1712, 960], 10), None);
        assert_eq!(unfit_context([2560, 1440], [2560, 1440], 10), None);
        assert!(unfit_context([0, 1440], [1712, 960], 10).is_some());
        assert!(unfit_context([2560, 1440], [1712, 0], 10).is_some());
        assert!(unfit_context([1712, 960], [2560, 1440], 10).is_some());
        assert!(unfit_context([2560, 1440], [1712, 960], 0).is_some());
    }

    #[test]
    fn a_frame_is_given_only_as_the_context_was_made() {
        let (size, render) = ([2560, 1440], [1712, 960]);
        // Inputs in textures of the render size or larger (the part the
        // frame uses at their top left), motion vectors at either size.
        assert_eq!(unfit_frame(size, render, size, render, render, render, size, size), None);
        assert_eq!(unfit_frame(size, render, size, render, size, size, size, size), None);
        assert_eq!(unfit_frame(size, render, size, [1280, 720], render, render, size, size), None);
        // Pictures of another size than the context's, or ours not of it.
        assert!(unfit_frame(size, render, [3840, 2160], render, render, render, size, size).is_some());
        assert!(unfit_frame(size, render, size, render, render, render, [3840, 2160], size).is_some());
        assert!(unfit_frame(size, render, size, render, render, render, size, render).is_some());
        // Inputs past the most the context was made for, or of nothing.
        assert!(unfit_frame(size, render, size, [1968, 1104], size, size, size, size).is_some());
        assert!(unfit_frame(size, render, size, [0, 960], render, render, size, size).is_some());
        // A depth or motion vector texture smaller than the part used.
        assert!(unfit_frame(size, render, size, render, [1280, 720], render, size, size).is_some());
        assert!(unfit_frame(size, render, size, render, render, [1712, 720], size, size).is_some());
    }
}

#[cfg(test)]
mod diag_tests {
    use super::{DIAG_DEBUG, DIAG_OFF, DIAG_ZERO, mode_of};

    #[test]
    fn the_diagnostic_files_words_pick_its_mode() {
        assert_eq!(mode_of(""), 0);
        assert_eq!(mode_of("plain\n"), 0);
        assert_eq!(mode_of("zero\n"), DIAG_ZERO);
        assert_eq!(mode_of("debug"), DIAG_DEBUG);
        assert_eq!(mode_of("zero debug\r\n"), DIAG_ZERO | DIAG_DEBUG);
        assert_eq!(mode_of("Debug,ZERO"), DIAG_ZERO | DIAG_DEBUG);
        assert_eq!(mode_of("off\n"), DIAG_OFF);
        assert_eq!(mode_of("plain off debug"), DIAG_OFF | DIAG_DEBUG);
        // Whole words only.
        assert_eq!(mode_of("zeroed debugging"), 0);
    }
}
