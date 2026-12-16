//! NVIDIA Streamline (`sl.interposer.dll` and its plugins): DLSS frame
//! generation, generated, presented and paced by Streamline itself, with
//! Reflex through Streamline as DLSS-G requires. It is how the layer does
//! DLSS frame generation ([`crate::dlssfg`]); pacing generated frames is
//! what Streamline is for, and the layer has no pacing of its own for them.
//!
//! Set up at the start of every run whose folder has the files, on a card
//! and driver that support DLSS frame generation: Streamline has to be
//! there before the swap chain is made, which is then made through
//! Streamline's factory and is Streamline's proxy (Present, GetBuffer,
//! ResizeBuffers and GetCurrentBackBufferIndex go through it), with frame
//! generation on or off. The integration is Streamline's "manual hooking":
//! the device and queues stay the system's; only the factory, and through
//! it the swap chain, are Streamline's. Where it is not set up (no files,
//! another card, an old driver) the swap chain is the system's, Reflex is
//! the driver's own ([`crate::reflex`]) and DLSS frame generation is not
//! offered.
//!
//! The files are looked for in `LARP_STREAMLINE_DIR`, else in the folder
//! `streamline` beside the program: `sl.interposer.dll` (its signature is
//! checked before it is loaded; it checks its plugins' itself), `sl.common`,
//! `sl.dlss_g`, `sl.reflex`, `sl.pcl` and the model `nvngx_dlssg.dll`.
//! Streamline sets NVIDIA's NGX up in the process with its plugin folders as
//! NGX's model folders, and the layer's own NGX set-up for DLSS upscaling
//! ([`crate::dlss`]) then finds its model only there: with Streamline up and
//! `nvngx_dlss.dll` in `LARP_DLSS_PATH` alone, NGX answers "feature not
//! found" (0xBAD00004). So `LARP_DLSS_PATH` is Streamline's second plugin
//! folder, after its own.
//!
//! Per frame of the title, at its present (`crate::dlssfg`): its camera as
//! Streamline's constants, its depth and motion vectors (the layer's copies
//! of them) and, where the title lays its interface over its picture as
//! planes of their own, its picture without them as the HUD-less colour,
//! tagged on a list of ours that runs before the present; then the present,
//! which Streamline turns into the title's frame and the generated ones,
//! each shown at its time. The frame's number is the one Reflex's markers
//! carry ([`crate::reflex`]), so the constants and the present match.

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::IDXGIFactory2;
use windows::core::Interface;

/// Streamline 2.14.16, the SDK these structures are from.
const SDK_VERSION: u64 = (2 << 48) | (14 << 32) | (16 << 16) | 0xfedc;

const FEATURE_REFLEX: u32 = 3;
const FEATURE_PCL: u32 = 4;
const FEATURE_DLSS_G: u32 = 1000;

/// `PreferenceFlags`.
const DISABLE_CL_STATE_TRACKING: u64 = 1 << 0;
const USE_MANUAL_HOOKING: u64 = 1 << 2;
/// Needed for slSetTagForFrame (tags by frame token); without it every tag is refused.
const USE_FRAME_BASED_RESOURCE_TAGGING: u64 = 1 << 7;

const BUFFER_DEPTH: u32 = 0;
const BUFFER_MOTION_VECTORS: u32 = 1;
const BUFFER_HUDLESS: u32 = 2;

/// `ResourceLifecycle::eOnlyValidNow`: Streamline copies the resource on
/// the list it is tagged with.
const ONLY_VALID_NOW: u32 = 0;

/// `DLSSGFlags::eRetainResourcesWhenOff`.
const RETAIN_RESOURCES_WHEN_OFF: u32 = 1 << 3;
/// `DLSSGFlags::eShowOnlyInterpolatedFrame`: only the generated pictures are
/// shown (a check of what DLSS-G makes; `LARP_DLSSG_ONLY_GENERATED=1`, off by
/// default).
const SHOW_ONLY_INTERPOLATED: u32 = 1 << 0;

fn only_generated() -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var("LARP_DLSSG_ONLY_GENERATED").is_ok_and(|v| v.trim() == "1")) {
        SHOW_ONLY_INTERPOLATED
    } else {
        0
    }
}

const INVALID_FLOAT: f32 = f32::MAX;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid(u32, u16, u16, [u8; 8]);

/// `sl::BaseStructure`.
#[repr(C)]
struct Base {
    next: *mut c_void,
    kind: Guid,
    version: usize,
}

impl Base {
    const fn new(kind: Guid, version: usize) -> Self {
        Base { next: std::ptr::null_mut(), kind, version }
    }
}

#[repr(C)]
struct Preferences {
    base: Base,
    show_console: bool,
    log_level: u32,
    paths_to_plugins: *const *const u16,
    num_paths_to_plugins: u32,
    path_to_logs_and_data: *const u16,
    allocate_callback: *const c_void,
    release_callback: *const c_void,
    log_message_callback: Option<unsafe extern "C" fn(u32, *const c_char)>,
    flags: u64,
    features_to_load: *const u32,
    num_features_to_load: u32,
    application_id: u32,
    engine: u32,
    engine_version: *const c_char,
    project_id: *const c_char,
    render_api: u32,
}

/// `sl::AdapterInfo`.
#[repr(C)]
struct AdapterInfo {
    base: Base,
    device_luid: *mut u8,
    device_luid_size_in_bytes: u32,
    vk_physical_device: *mut c_void,
}

#[repr(C)]
struct Viewport {
    base: Base,
    value: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Extent {
    pub top: u32,
    pub left: u32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
struct Resource {
    base: Base,
    kind: u8,
    native: *mut c_void,
    memory: *mut c_void,
    view: *mut c_void,
    state: u32,
    width: u32,
    height: u32,
    native_format: u32,
    mip_levels: u32,
    array_layers: u32,
    gpu_virtual_address: u64,
    flags: u32,
    usage: u32,
    internal_flags: u16,
    reserved: u16,
}

#[repr(C)]
struct ResourceTag {
    base: Base,
    resource: *mut Resource,
    kind: u32,
    lifecycle: u32,
    extent: Extent,
}

/// `sl::Constants` (version 2). Matrices are row-major, without jitter.
#[repr(C)]
pub(crate) struct Constants {
    base: Base,
    pub view_to_clip: [[f32; 4]; 4],
    pub clip_to_view: [[f32; 4]; 4],
    pub clip_to_lens_clip: [[f32; 4]; 4],
    pub clip_to_prev_clip: [[f32; 4]; 4],
    pub prev_clip_to_clip: [[f32; 4]; 4],
    /// In render pixels.
    pub jitter: [f32; 2],
    pub mvec_scale: [f32; 2],
    pub pinhole_offset: [f32; 2],
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    pub near: f32,
    pub far: f32,
    /// Vertical, radians.
    pub fov: f32,
    pub aspect: f32,
    motion_vectors_invalid_value: f32,
    pub depth_inverted: u8,
    pub camera_motion_included: u8,
    pub motion_vectors_3d: u8,
    pub reset: u8,
    pub orthographic: u8,
    pub motion_vectors_dilated: u8,
    pub motion_vectors_jittered: u8,
    pub min_relative_linear_depth_object_separation: f32,
}

impl Default for Constants {
    fn default() -> Self {
        let identity = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        Constants {
            base: Base::new(Guid(0xdcd35ad7, 0x4e4a, 0x4bad, [0xa9, 0x0c, 0xe0, 0xc4, 0x9e, 0xb2, 0x3a, 0xfe]), 2),
            view_to_clip: identity,
            clip_to_view: identity,
            clip_to_lens_clip: identity,
            clip_to_prev_clip: identity,
            prev_clip_to_clip: identity,
            jitter: [0.0; 2],
            mvec_scale: [1.0; 2],
            pinhole_offset: [0.0; 2],
            position: [0.0; 3],
            up: [0.0, 1.0, 0.0],
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 0.0, 1.0],
            near: INVALID_FLOAT,
            far: INVALID_FLOAT,
            fov: INVALID_FLOAT,
            aspect: INVALID_FLOAT,
            motion_vectors_invalid_value: INVALID_FLOAT,
            depth_inverted: 0,
            camera_motion_included: 1,
            motion_vectors_3d: 0,
            reset: 0,
            orthographic: 0,
            motion_vectors_dilated: 0,
            motion_vectors_jittered: 0,
            min_relative_linear_depth_object_separation: 40.0,
        }
    }
}

/// `sl::DLSSGOptions` (version 5).
#[repr(C)]
struct DlssgOptions {
    base: Base,
    mode: u32,
    num_frames_to_generate: u32,
    flags: u32,
    dynamic_res_width: u32,
    dynamic_res_height: u32,
    num_back_buffers: u32,
    mvec_depth_width: u32,
    mvec_depth_height: u32,
    color_width: u32,
    color_height: u32,
    color_buffer_format: u32,
    mvec_buffer_format: u32,
    depth_buffer_format: u32,
    hudless_buffer_format: u32,
    ui_buffer_format: u32,
    on_error_callback: *const c_void,
    reserved15: u8,
    queue_parallelism_mode: u32,
    enable_user_interface_recomposition: u8,
    dynamic_target_frame_rate: f32,
}

/// `sl::DLSSGState` (version 4).
#[repr(C)]
struct DlssgState {
    base: Base,
    estimated_vram_usage_in_bytes: u64,
    status: u32,
    min_width_or_height: u32,
    num_frames_actually_presented: u32,
    num_frames_to_generate_max: u32,
    reserved4: u8,
    is_vsync_support_available: u8,
    inputs_processing_completion_fence: *mut c_void,
    last_present_inputs_processing_completion_fence_value: u64,
    is_dynamic_mfg_supported: u8,
}

/// `sl::ReflexOptions`.
#[repr(C)]
struct ReflexOptions {
    base: Base,
    mode: u32,
    frame_limit_us: u32,
    use_markers_to_optimize: bool,
    virtual_key: u16,
    id_thread: u32,
}

const _: () = {
    assert!(size_of::<Base>() == 32);
    assert!(size_of::<Preferences>() == 144);
    assert!(size_of::<Viewport>() == 40);
    assert!(size_of::<AdapterInfo>() == 56);
    assert!(size_of::<Resource>() == 112);
    assert!(size_of::<ResourceTag>() == 64);
    assert!(size_of::<Constants>() == 456);
    assert!(size_of::<DlssgOptions>() == 120);
    assert!(size_of::<DlssgState>() == 88);
    assert!(size_of::<ReflexOptions>() == 48);
};

type Token = *const c_void;

struct Api {
    upgrade_interface: unsafe extern "C" fn(*mut *mut c_void) -> i32,
    new_frame_token: unsafe extern "C" fn(*mut Token, *const u32) -> i32,
    set_constants: unsafe extern "C" fn(*const Constants, Token, *const Viewport) -> i32,
    set_tag_for_frame: unsafe extern "C" fn(Token, *const Viewport, *const ResourceTag, u32, *mut c_void) -> i32,
    dlssg_set_options: unsafe extern "C" fn(*const Viewport, *const DlssgOptions) -> i32,
    dlssg_get_state: unsafe extern "C" fn(*const Viewport, *mut DlssgState, *const DlssgOptions) -> i32,
    reflex_set_options: unsafe extern "C" fn(*const ReflexOptions) -> i32,
    reflex_sleep: unsafe extern "C" fn(Token) -> i32,
    pcl_set_marker: unsafe extern "C" fn(u32, Token) -> i32,
}

// SAFETY: function pointers into a library loaded for the whole run.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

/// Whether Streamline is set up: the swap chain is its proxy, Reflex goes
/// through it and DLSS frame generation is there.
pub fn active() -> bool {
    matches!(API.get(), Some(Ok(_)))
}

fn api() -> Option<&'static Api> {
    API.get()?.as_ref().ok()
}

/// For the settings menu and the log: why Streamline is not set up, if it
/// is not.
pub fn status() -> Option<String> {
    match API.get() {
        Some(Err(why)) => Some(why.clone()),
        _ => None,
    }
}

/// Sets Streamline up for `device`: right after the host device is made,
/// before any swap chain.
pub(crate) fn init(device: &ID3D12Device) {
    let found = API.get_or_init(|| {
        // Loaded only for a start with DLSS frame generation on
        // (`LARP_STREAMLINE=1`: always; `=0`: never). With Streamline set up
        // every present goes through its proxy and the driver's present
        // thread (NvPresent64.dll) whether frames are generated or not; a
        // tester's RTX 4070 Ti with its memory 93 % full crashed there after
        // 9 minutes with frame generation off the whole run (a null read in
        // nvwgf2umx.dll on that thread, 12-08). Without it Reflex is the
        // driver's own and FSR still generates frames.
        match std::env::var("LARP_STREAMLINE").ok().as_deref().map(str::trim) {
            Some("0") => return Err("LARP_STREAMLINE=0".to_owned()),
            Some("1") => {}
            _ if !crate::dlssfg::dlss_asked_at_start() => {
                return Err(
                    "DLSS frame generation was off at the start; it is set up at a start with it on, LARP_STREAMLINE=1 sets it up always"
                        .to_owned(),
                );
            }
            _ => {}
        }
        load(device)
    });
    match found {
        Ok(_) => {
            tracing::info!("Streamline: on; DLSS frame generation and Reflex go through it, the swap chain is its proxy");
            keep_generating_unfocused();
            // The driver's own settings for DLSS frame generation: with a
            // count there Streamline generates that many whatever it is
            // asked for (`crate::nvprofile::frame_generation_override`).
            match crate::nvprofile::frame_generation_override() {
                Some(driver) if driver.any() => tracing::warn!(
                    "DLSS frame generation: the NVIDIA driver has settings of its own for this program: {}. With a \
                     count there Streamline generates that many to each frame whatever is chosen in the layer's \
                     menu or settings.ini; with a mode there it is on, off or dynamic by the driver. To have the \
                     layer's setting count: NVIDIA app, Graphics, this program or Global Settings, DLSS Override - \
                     Frame Generation: use the application's setting (or NVIDIA Profile Inspector: the DLSSG \
                     overrides off)",
                    driver.said()
                ),
                Some(_) => tracing::info!("DLSS frame generation: the NVIDIA driver has no settings of its own for this program (its DLSS-FG overrides are off)"),
                None => {}
            }
        }
        Err(why) => tracing::info!(
            "Streamline: not set up ({why}); no DLSS frame generation, Reflex is the driver's own, the swap chain \
             the system's"
        ),
    }
}

/// Whether DLSS-G is kept generating while another program's window is in
/// front (0 not tried yet, 1 done, 2 given up or off).
static FOCUS_HOOK: AtomicU32 = AtomicU32::new(0);

/// Streamline's DLSS-G turns itself off while the foreground window is not
/// the program's own ("DLSS-G disabled: window not focused" in
/// `sl.dlss_g.dll`: it shows one frame a present and says status 0). Its
/// check reads `GetForegroundWindow` through `sl.common.dll`. In the owner's
/// sessions and in testq runs fgh1b and fgh2 every collapse to one frame a
/// present began at the moment the game lost the front (a chat window, a
/// search box, Alt+Tab) and, in the owner's, ended a moment after it was
/// clicked back; the title's frames, the constants, the tags, the memory and
/// the markers were the same through it. This makes that one import answer
/// with the game's window while the game's window is not minimised, so the
/// frames go on being generated while a window of another program is
/// in front (`LARP_FG_BACKGROUND=0` leaves it to Streamline).
fn keep_generating_unfocused() {
    use std::sync::atomic::Ordering::{Acquire, Release};
    if FOCUS_HOOK.load(Acquire) != 0 {
        return;
    }
    if std::env::var("LARP_FG_BACKGROUND").is_ok_and(|v| v.trim() == "0") {
        FOCUS_HOOK.store(2, Release);
        return;
    }
    match patch_streamline_imports(foreground_for_streamline as usize) {
        Ok(found) => {
            FOCUS_HOOK.store(1, Release);
            tracing::info!(
                "Streamline: DLSS-G keeps generating while another program's window is in front (GetForegroundWindow \
                 answers with the game's window in {}; LARP_FG_BACKGROUND=0 off)",
                found.join(", ")
            );
        }
        // Its plugins may not be loaded yet: tried again at the next ask.
        Err(why) => {
            static TRIES: AtomicU32 = AtomicU32::new(0);
            if TRIES.fetch_add(1, Relaxed) >= 3 {
                FOCUS_HOOK.store(2, Release);
                tracing::warn!("Streamline: DLSS-G stops generating while another program's window is in front: {why}");
            }
        }
    }
}

/// Points `GetForegroundWindow` in Streamline's `sl.common` and `sl.pcl`
/// plugins at `to`. Streamline loads the copies NGX keeps for it (folders
/// `sl_common_override_0`, `sl_pcl_override_0`, all of a file name `1B0_...dll`)
/// when their version is the folder's, so they are found by their paths among
/// the process's modules, not by name. The modules patched, as folder names.
fn patch_streamline_imports(to: usize) -> Result<Vec<String>, String> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows_sys::Win32::System::ProcessStatus::EnumProcessModules;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut modules = vec![std::ptr::null_mut(); 1024];
    let mut needed = 0u32;
    // SAFETY: a list of handles of our size for it to fill.
    let listed = unsafe {
        EnumProcessModules(GetCurrentProcess(), modules.as_mut_ptr(), (modules.len() * size_of::<*mut c_void>()) as u32, &mut needed)
    };
    if listed == 0 {
        return Err("the process's modules could not be listed".to_owned());
    }
    modules.truncate(needed as usize / size_of::<*mut c_void>());
    let mut found = Vec::new();
    for module in modules {
        let mut path = [0u16; 520];
        // SAFETY: a loaded module and a buffer of ours.
        let n = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
        let path = String::from_utf16_lossy(&path[..n]).to_ascii_lowercase().replace('/', "\\");
        let plugin = ["sl_common", "sl_pcl", "sl.common", "sl.pcl"].into_iter().find(|p| path.contains(p));
        if let Some(plugin) = plugin
            && let Ok(n) = patch_import_at(module as usize, plugin, c"GetForegroundWindow", to)
        {
            found.push(format!("{plugin} ({n})"));
        }
    }
    if found.is_empty() {
        Err("no loaded plugin of Streamline's imports GetForegroundWindow (sl.common, sl.pcl)".to_owned())
    } else {
        Ok(found)
    }
}

/// What Streamline's `GetForegroundWindow` answers: the real foreground
/// window where it is one of this program's or the game's window is
/// minimised (or not up yet), else the game's window.
unsafe extern "system" fn foreground_for_streamline() -> windows::Win32::Foundation::HWND {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsIconic};
    // SAFETY: plain window queries.
    unsafe {
        let real = GetForegroundWindow();
        let shown = HWND(crate::host::shown_window() as *mut c_void);
        if shown.0.is_null() || IsIconic(shown).as_bool() {
            return real;
        }
        if !real.0.is_null() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(real, Some(&mut pid));
            if pid == std::process::id() {
                return real;
            }
        }
        shown
    }
}

/// Points the import of `function` (from any library) in the image loaded at
/// `base` (`module` for messages) at `to`; how many it changed.
fn patch_import_at(base: usize, module: &str, function: &CStr, to: usize) -> Result<usize, String> {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    // SAFETY: a loaded image's headers and import table, read where its
    // own header says they are.
    unsafe {
        let u32_at = |off: usize| std::ptr::read_unaligned((base + off) as *const u32);
        let nt = u32_at(0x3c) as usize;
        if u32_at(nt) != 0x0000_4550 {
            return Err(format!("{module}: no PE header"));
        }
        // PE32+: the import directory is the second of the optional header's.
        let imports = u32_at(nt + 24 + 120) as usize;
        if imports == 0 {
            return Err(format!("{module}: no imports"));
        }
        let mut changed = 0;
        let mut d = base + imports;
        while std::ptr::read_unaligned((d + 12) as *const u32) != 0 {
            let lookup = std::ptr::read_unaligned(d as *const u32) as usize;
            let first = std::ptr::read_unaligned((d + 16) as *const u32) as usize;
            let mut i = 0;
            while lookup != 0 {
                let entry = std::ptr::read_unaligned((base + lookup + i * 8) as *const u64);
                if entry == 0 {
                    break;
                }
                if entry >> 63 == 0 {
                    let by_name = (base + entry as usize + 2) as *const c_char;
                    if CStr::from_ptr(by_name) == function {
                        let slot = (base + first + i * 8) as *mut usize;
                        let mut old = 0;
                        if VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old) != 0 {
                            std::ptr::write_volatile(slot, to);
                            VirtualProtect(slot.cast(), 8, old, &mut old);
                            changed += 1;
                        }
                    }
                }
                i += 1;
            }
            d += 20;
        }
        if changed == 0 {
            return Err(format!("{module} has no usable import of {}", function.to_string_lossy()));
        }
        Ok(changed)
    }
}

/// The folder of Streamline's files.
fn folder() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("LARP_STREAMLINE_DIR").filter(|d| !d.is_empty()) {
        return Some(dir.into());
    }
    Some(std::env::current_exe().ok()?.parent()?.join("streamline"))
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: Streamline's terminated message, for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    match kind {
        2 => tracing::error!("Streamline: {text}"),
        1 => tracing::warn!("Streamline: {text}"),
        _ => tracing::debug!("Streamline: {text}"),
    }
}

fn load(device: &ID3D12Device) -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let dir = folder().ok_or("no folder for its files")?;
    let interposer = dir.join("sl.interposer.dll");
    if !interposer.is_file() {
        return Err(format!("no {}", interposer.display()));
    }
    verify_signature(&interposer)?;
    let path = wide(interposer.as_os_str());
    // SAFETY: a terminated full path to a signed library.
    let module = unsafe { LoadLibraryW(path.as_ptr()) };
    if module.is_null() {
        return Err(format!("{} would not load", interposer.display()));
    }
    let export = |name: &CStr| {
        // SAFETY: a loaded module and a terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *mut c_void)
            .ok_or_else(|| format!("sl.interposer.dll has no {}", name.to_string_lossy()))
    };
    type Init = unsafe extern "C" fn(*const Preferences, u64) -> i32;
    type SetDevice = unsafe extern "C" fn(*mut c_void) -> i32;
    type FeatureFunction = unsafe extern "C" fn(u32, *const c_char, *mut *mut c_void) -> i32;
    type FeatureSupported = unsafe extern "C" fn(u32, *const AdapterInfo) -> i32;
    type Shutdown = unsafe extern "C" fn() -> i32;
    // SAFETY: each export is Streamline's function of that name, with its
    // signature from the SDK's `sl_core_api.h`.
    let (sl_init, shutdown, supported, set_device, feature_function, upgrade_interface, new_frame_token, set_constants, set_tag_for_frame) = unsafe {
        (
            std::mem::transmute::<*mut c_void, Init>(export(c"slInit")?),
            std::mem::transmute::<*mut c_void, Shutdown>(export(c"slShutdown")?),
            std::mem::transmute::<*mut c_void, FeatureSupported>(export(c"slIsFeatureSupported")?),
            std::mem::transmute::<*mut c_void, SetDevice>(export(c"slSetD3DDevice")?),
            std::mem::transmute::<*mut c_void, FeatureFunction>(export(c"slGetFeatureFunction")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut *mut c_void) -> i32>(export(c"slUpgradeInterface")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Token, *const u32) -> i32>(export(c"slGetNewFrameToken")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const Constants, Token, *const Viewport) -> i32>(export(
                c"slSetConstants",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Token, *const Viewport, *const ResourceTag, u32, *mut c_void) -> i32>(
                export(c"slSetTagForFrame")?,
            ),
        )
    };
    // Kept for the run: Streamline may read the preferences' strings later.
    // Its own folder first, then DLSS's (the module's comment).
    let dlss = std::env::var_os("LARP_DLSS_PATH").filter(|p| !p.is_empty());
    let paths: &'static [*const u16] = Box::leak(
        std::iter::once(dir.as_os_str())
            .chain(dlss.as_deref())
            .map(|p| Box::leak(wide(p).into_boxed_slice()).as_ptr())
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let features: &'static [u32; 3] = &[FEATURE_DLSS_G, FEATURE_REFLEX, FEATURE_PCL];
    let preferences = Preferences {
        base: Base::new(Guid(0x1ca10965, 0xbf8e, 0x432b, [0x8d, 0xa1, 0x67, 0x16, 0xd8, 0x79, 0xfb, 0x14]), 1),
        show_console: false,
        log_level: 1,
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: paths.len() as u32,
        path_to_logs_and_data: std::ptr::null(),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No over-the-air updates: only the signed files in the folder.
        flags: USE_MANUAL_HOOKING | DISABLE_CL_STATE_TRACKING | USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: 0,
        engine_version: c"1.0".as_ptr(),
        project_id: c"6f1a7c9e-2b54-4d3f-9a1e-7c2d5b8e4f31".as_ptr(),
        render_api: 1,
    };
    // SAFETY: preferences of the SDK's layout, alive for the call (its
    // pointers for the run).
    let result = unsafe { sl_init(&preferences, SDK_VERSION) };
    if result != 0 {
        return Err(format!("slInit: result {result} (sl_result.h)"));
    }
    // From here Streamline is initialised: all of it is there, or it is
    // shut down again and the run goes on without it.
    let set_up = || -> Result<Api, String> {
        // Frame generation on this card, system and driver, before anything
        // is made for it: the card the host device is on.
        // SAFETY: the host device.
        let mut luid = unsafe { device.GetAdapterLuid() };
        let adapter = AdapterInfo {
            base: Base::new(Guid(0x0677315f, 0xa746, 0x4492, [0x9f, 0x42, 0xcb, 0x61, 0x42, 0xc9, 0xc3, 0xd4]), 1),
            device_luid: std::ptr::from_mut(&mut luid).cast(),
            device_luid_size_in_bytes: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: an adapter description of the SDK's layout, alive for the call.
        let result = unsafe { supported(FEATURE_DLSS_G, &adapter) };
        if result != 0 {
            return Err(format!(
                "DLSS frame generation is not supported here: slIsFeatureSupported result {result} (sl_result.h: 2 the \
                 driver is too old, 3 the system is, 4 hardware-accelerated GPU scheduling is off, 6 or 7 not on this \
                 card)"
            ));
        }
        // SAFETY: the host device, which lives as long as the process.
        let result = unsafe { set_device(device.as_raw()) };
        if result != 0 {
            return Err(format!("slSetD3DDevice: result {result}"));
        }
        let function = |feature: u32, name: &CStr| {
            let mut f = std::ptr::null_mut();
            // SAFETY: a feature number, a terminated name and the out pointer.
            let result = unsafe { feature_function(feature, name.as_ptr(), &mut f) };
            if result != 0 || f.is_null() {
                Err(format!("{}: result {result} (is its plugin in the folder?)", name.to_string_lossy()))
            } else {
                Ok(f)
            }
        };
        // SAFETY: each is the feature's function of that name, with its
        // signature from the SDK's `sl_dlss_g.h`, `sl_reflex.h` and `sl_pcl.h`.
        let api = unsafe {
            Api {
                upgrade_interface,
                new_frame_token,
                set_constants,
                set_tag_for_frame,
                dlssg_set_options: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const Viewport, *const DlssgOptions) -> i32>(
                    function(FEATURE_DLSS_G, c"slDLSSGSetOptions")?,
                ),
                dlssg_get_state: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*const Viewport, *mut DlssgState, *const DlssgOptions) -> i32,
                >(function(FEATURE_DLSS_G, c"slDLSSGGetState")?),
                reflex_set_options: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const ReflexOptions) -> i32>(function(
                    FEATURE_REFLEX,
                    c"slReflexSetOptions",
                )?),
                reflex_sleep: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Token) -> i32>(function(
                    FEATURE_REFLEX,
                    c"slReflexSleep",
                )?),
                pcl_set_marker: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32, Token) -> i32>(function(
                    FEATURE_PCL,
                    c"slPCLSetMarker",
                )?),
            }
        };
        Ok(api)
    };
    let api = set_up();
    if api.is_err() {
        // SAFETY: Streamline's own shutdown, after its init; nothing of ours holds anything of it.
        unsafe { shutdown() };
    }
    api
}

/// Checks the Authenticode signature of `path` (`WinVerifyTrust`, no
/// prompt, no revocation lookup).
fn verify_signature(path: &std::path::Path) -> Result<(), String> {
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
    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WinVerifyTrust(window: *mut c_void, action: *const Guid, data: *mut TrustData) -> i32;
    }
    const GENERIC_VERIFY_V2: Guid = Guid(0x00aac56b, 0xcd44, 0x11d0, [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee]);
    let name = wide(path.as_os_str());
    let mut file = FileInfo { size: size_of::<FileInfo>() as u32, path: name.as_ptr(), file: std::ptr::null_mut(), subject: std::ptr::null() };
    let mut data = TrustData {
        size: size_of::<TrustData>() as u32,
        policy_callback_data: std::ptr::null_mut(),
        sip_client_data: std::ptr::null_mut(),
        ui_choice: 2,        // WTD_UI_NONE
        revocation_checks: 0, // WTD_REVOKE_NONE
        union_choice: 1,     // WTD_CHOICE_FILE
        file: &mut file,
        state_action: 1, // WTD_STATEACTION_VERIFY
        state_data: std::ptr::null_mut(),
        url_reference: std::ptr::null(),
        provider_flags: 0x10, // WTD_REVOCATION_CHECK_NONE
        ui_context: 0,
        signature_settings: std::ptr::null_mut(),
    };
    // SAFETY: structures of the layouts `wintrust.h` gives, alive for the
    // calls; the state is closed again.
    let status = unsafe {
        let status = WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        data.state_action = 2; // WTD_STATEACTION_CLOSE
        WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        status
    };
    if status != 0 {
        return Err(format!("{} is not validly signed (WinVerifyTrust {:#010x})", path.display(), status as u32));
    }
    Ok(())
}

/// `factory` as Streamline's proxy, through which the swap chain is made;
/// `None` without Streamline or if it refused.
pub(crate) fn upgrade_factory(factory: &IDXGIFactory2) -> Option<IDXGIFactory2> {
    let api = api()?;
    // The proxy takes over this reference.
    let mut raw = factory.clone().into_raw();
    // SAFETY: a DXGI factory's pointer with a reference of its own.
    let result = unsafe { (api.upgrade_interface)(&mut raw) };
    // SAFETY: on success the proxy, else the factory, each with that reference.
    let upgraded = unsafe { IDXGIFactory2::from_raw(raw) };
    if result != 0 {
        tracing::error!(result, "Streamline: slUpgradeInterface refused the factory; the swap chain is the system's and DLSS frame generation shows no frames of its own");
        return None;
    }
    Some(upgraded)
}

fn token(api: &Api, frame: u64) -> Option<Token> {
    let index = frame as u32;
    let mut token: Token = std::ptr::null();
    // SAFETY: the out pointer and the frame's number.
    let result = unsafe { (api.new_frame_token)(&mut token, &index) };
    (result == 0 && !token.is_null()).then_some(token)
}

fn viewport() -> Viewport {
    Viewport { base: Base::new(Guid(0x171b6435, 0x9b3c, 0x4fc8, [0x99, 0x94, 0xfb, 0xe5, 0x25, 0x69, 0xaa, 0xa4]), 1), value: 0 }
}

/// sl_result.h's eWarnOutOfVRAM.
const OUT_OF_VRAM: i32 = 39;

/// Results other than success, said once each per call.
fn said(call: &'static str, result: i32) {
    use std::sync::Mutex;
    static SAID: Mutex<Vec<(&str, i32)>> = Mutex::new(Vec::new());
    if result == 0 {
        return;
    }
    // eWarnOutOfVRAM: frame generation has no room on the card; the
    // streamed textures take a level more (`crate::cardmem::texture_drop`).
    if result == OUT_OF_VRAM {
        crate::cardmem::out_of_card_memory();
    }
    let mut seen = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(call, result)) {
        seen.push((call, result));
        tracing::warn!(result, "Streamline: {call} did not succeed (sl_result.h; said once per result)");
    }
}

/// `ReflexOptions::useMarkersToOptimize`: false, the SDK's own value
/// (`sl_reflex.h`: "This should only be enabled in specific scenarios with
/// subtle caveats. Most integrations should leave unset unless advised
/// otherwise by the Reflex team"). Until 12-15 the layer gave true: the
/// driver then times its sleep by the markers, which here are not an
/// engine's own but stand where the layer finds the title's tick, its
/// submit thread's frame start and its present (`crate::reflex`), a tick or
/// two apart on three threads. `LARP_REFLEX_MARKERS_OPTIMIZE=1`: true, as
/// before.
pub(crate) fn reflex_markers_optimize() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_REFLEX_MARKERS_OPTIMIZE").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_REFLEX_LIMIT=1` (off by default): the frame-rate cap is held by
/// Reflex's own limiter (`ReflexOptions::frameLimitUs`, the cap's interval)
/// while its mode is on through Streamline, and the layer's wait before the
/// game tick (`crate::frame::pace_tick`) stands aside. NVIDIA's DLSS-G guide
/// has a program cap its rate this way ("the application should use
/// slReflexSleep or frameLimitUs"), since Reflex and DLSS-G's pacer know of
/// each other where a wait of our own before the sleep does not. Not the
/// default: the guide does not say whether the limit counts the program's
/// frames or the shown ones while DLSS-G generates, and with the wrong one
/// a cap of 60 at 3x would hold the title to 20. One run with the switch
/// tells (the title's rate in a light scene, cap 60).
pub(crate) fn reflex_limit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_REFLEX_LIMIT").is_ok_and(|v| v.trim() == "1"))
}

/// The limit last given with Reflex's mode, microseconds a frame (0: none),
/// and one more than the mode it went with (0: none given yet).
static LIMIT_GIVEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LIMIT_MODE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The limit last tried with Reflex's mode, taken or refused: one Streamline
/// refused is not given again until the cap changes once more.
static LIMIT_TRIED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The limit Reflex holds now, microseconds a frame; 0: none, the layer's
/// own wait paces.
pub(crate) fn reflex_limit_given() -> u32 {
    LIMIT_GIVEN.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the cap changed since a limit was last tried (the options are
/// then given again). Against the limit tried, not the one taken: after a
/// refusal the limit taken stays the old one, and the options went to
/// Streamline again at every sleep and marker, each with its warning in the
/// log. False without the switch.
pub(crate) fn reflex_limit_stale() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    reflex_limit() && LIMIT_MODE.load(Relaxed) > 1 && LIMIT_TRIED.load(Relaxed) != crate::frame::budget_us()
}

/// Reflex's mode through Streamline: 0 off, 1 low latency, 2 with boost.
/// False if Streamline refused it.
pub(crate) fn reflex_mode(mode: u32) -> bool {
    let Some(api) = api() else { return false };
    let limit = if reflex_limit() && mode != 0 { crate::frame::budget_us() } else { 0 };
    let options = ReflexOptions {
        base: Base::new(Guid(0xf03af81a, 0x6d0b, 0x4902, [0xa6, 0x51, 0xc4, 0x96, 0x5e, 0x21, 0x54, 0x34]), 1),
        mode,
        frame_limit_us: limit,
        use_markers_to_optimize: reflex_markers_optimize(),
        virtual_key: 0,
        id_thread: 0,
    };
    LIMIT_TRIED.store(limit, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: options of the SDK's layout, alive for the call.
    let result = unsafe { (api.reflex_set_options)(&options) };
    said("slReflexSetOptions", result);
    if result == 0 {
        LIMIT_GIVEN.store(limit, std::sync::atomic::Ordering::Relaxed);
        LIMIT_MODE.store(mode + 1, std::sync::atomic::Ordering::Relaxed);
    }
    result == 0
}

/// Reflex's sleep before the simulation of frame `frame`.
pub(crate) fn reflex_sleep(frame: u64) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    // SAFETY: a token Streamline gave.
    let result = unsafe { (api.reflex_sleep)(token) };
    said("slReflexSleep", result);
    result == 0
}

/// A latency marker (`PCLMarker`: 0 simulation start .. 5 present end) for
/// frame `frame`.
pub(crate) fn marker(kind: u32, frame: u64) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    // SAFETY: a marker of the enum and a token Streamline gave.
    let result = unsafe { (api.pcl_set_marker)(kind, token) };
    said("slPCLSetMarker", result);
    result == 0
}

/// The camera of frame `frame`.
pub(crate) fn set_constants(frame: u64, constants: &Constants) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    let viewport = viewport();
    // SAFETY: constants of the SDK's layout and a token Streamline gave.
    let result = unsafe { (api.set_constants)(constants, token, &viewport) };
    said("slSetConstants", result);
    result == 0
}

/// One of frame `frame`'s inputs: a texture of ours in legacy state
/// `state`, and the part of it the frame uses.
pub(crate) struct Tag<'a> {
    pub texture: &'a ID3D12Resource,
    pub state: u32,
    pub extent: Extent,
}

/// Tags frame `frame`'s depth, motion vectors and (if there is one) its
/// HUD-less picture on `list`, which runs before its present: Streamline
/// copies each there.
pub(crate) fn tag(frame: u64, list: &ID3D12GraphicsCommandList, depth: Tag, vectors: Tag, hudless: Option<Tag>) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    let resource = |t: &Tag| {
        // SAFETY: a live texture of ours.
        let desc = unsafe { t.texture.GetDesc() };
        Resource {
            base: Base::new(Guid(0x3a9d70cf, 0x2418, 0x4b72, [0x83, 0x91, 0x13, 0xf8, 0x72, 0x1c, 0x72, 0x61]), 1),
            kind: 0,
            native: t.texture.as_raw(),
            memory: std::ptr::null_mut(),
            view: std::ptr::null_mut(),
            state: t.state,
            width: desc.Width as u32,
            height: desc.Height,
            native_format: desc.Format.0 as u32,
            mip_levels: u32::from(desc.MipLevels),
            array_layers: u32::from(desc.DepthOrArraySize),
            gpu_virtual_address: 0,
            flags: desc.Flags.0 as u32,
            usage: 0,
            internal_flags: 0,
            reserved: 0,
        }
    };
    let mut resources: Vec<(Resource, u32, Extent)> =
        vec![(resource(&depth), BUFFER_DEPTH, depth.extent), (resource(&vectors), BUFFER_MOTION_VECTORS, vectors.extent)];
    if let Some(h) = &hudless {
        resources.push((resource(h), BUFFER_HUDLESS, h.extent));
    }
    let tags: Vec<ResourceTag> = resources
        .iter_mut()
        .map(|(r, kind, extent)| ResourceTag {
            base: Base::new(Guid(0x4c6a5aad, 0xb445, 0x496c, [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53]), 1),
            resource: r,
            kind: *kind,
            lifecycle: ONLY_VALID_NOW,
            extent: *extent,
        })
        .collect();
    let viewport = viewport();
    // SAFETY: tags of the SDK's layout over resources alive for the call;
    // an open list of ours.
    let result = unsafe { (api.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, list.as_raw()) };
    said("slSetTagForFrame", result);
    result == 0
}

/// Clears frame `frame`'s depth, motion-vector and HUD-less tags (null
/// resources): for a frame whose inputs were rejected or missing, so that
/// the tags of an earlier frame are not used for it. As upstream does
/// (larpcity/larp #590): the previous tags may no longer hold what they did.
pub(crate) fn untag(frame: u64) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    let tags: Vec<ResourceTag> = [BUFFER_DEPTH, BUFFER_MOTION_VECTORS, BUFFER_HUDLESS]
        .into_iter()
        .map(|kind| ResourceTag {
            base: Base::new(Guid(0x4c6a5aad, 0xb445, 0x496c, [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53]), 1),
            resource: std::ptr::null_mut(),
            kind,
            lifecycle: ONLY_VALID_NOW,
            extent: Extent { top: 0, left: 0, width: 0, height: 0 },
        })
        .collect();
    let viewport = viewport();
    // SAFETY: null tags of the SDK's layout, alive for the call; no list.
    let result = unsafe { (api.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
    said("slSetTagForFrame", result);
    result == 0
}

/// The DLSS-G options last given: 0 for none yet, else 1 + mode * 8 +
/// frames generated.
static GIVEN: AtomicU32 = AtomicU32::new(0);

/// Whether DLSS-G's resources were kept when it was last switched off:
/// 0 never off after being on, 1 kept, 2 given back.
static KEPT_WHEN_OFF: AtomicU32 = AtomicU32::new(0);

/// DLSS-G's resources while it is off, for the card memory lines: `None`
/// if it was not switched off since it ran, else whether they were kept.
pub(crate) fn dlssg_kept_when_off() -> Option<bool> {
    match KEPT_WHEN_OFF.load(Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Whether DLSS-G keeps its resources while it is off: so it comes back
/// without a stall, but on a card under 10 GB they are given back
/// (STUTTER.md fix 2: up to 0.3-0.7 GB stayed on the 8 GB testers' cards
/// after the step that switched it off), and on any card when it was the
/// memory governor that switched it off ([`off_for_memory`]).
/// `LARP_FG_KEEP_WHEN_OFF=1` keeps them in both cases, `=0` gives them
/// back on every card.
pub(crate) fn keeps_when_off() -> bool {
    keep_when_off()
}

/// [`keeps_when_off`].
fn keep_when_off() -> bool {
    match std::env::var("LARP_FG_KEEP_WHEN_OFF").ok().as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => !crate::cardmem::small_now() && !OFF_FOR_MEMORY.load(Relaxed),
    }
}

/// Whether the off now asked for is the memory governor's
/// (`crate::cardmem` `pressure`): the card was over its budget with the
/// streamed textures at their lowest level, and the governor does not
/// switch frame generation back on, so nothing is saved by keeping its
/// 0.3-0.7 GB for a return. A tester's 12 GB card stayed over its budget
/// from that step to the end of the run with them kept (build 47, 12-14).
static OFF_FOR_MEMORY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says whose the off is: `true` from the memory governor as it asks for
/// frame generation off, `false` when frames are asked for again
/// (`crate::dlssfg::ask`). From any thread.
pub(crate) fn off_for_memory(yes: bool) {
    OFF_FOR_MEMORY.store(yes, Relaxed);
}

/// Whether `slDLSSGSetOptions` took the options: success, or for an off
/// (`on` false) eWarnOutOfVRAM, a warning the SDK gives with the off made.
/// Taken as a failure, the same off went to the SDK again at every
/// present, and it never said whether its resources were kept (a tester's
/// 12 GB card, build 47, 12-14). With that warning an on is given again at
/// the next present, as before: whether the SDK generates frames after it
/// is not known here, and room may be made meanwhile
/// (`crate::cardmem::out_of_card_memory`).
fn options_taken(result: i32, on: bool) -> bool {
    result == 0 || (result == OUT_OF_VRAM && !on)
}

/// DLSS-G on (`count` frames generated to each of the title's) or off,
/// for the presents after this; given only where it changes. Its resources
/// are kept while it is off, so it comes back without a stall; only a
/// `lasting` off (the player's or the memory governor's, not a frame
/// without inputs, a resize or a stuck-present retry) gives them back on a
/// small card ([`keep_when_off`]). Build 33rc1 gave them back on every off:
/// each brief off then cost a ~265 ms remake when it came back on, every
/// few seconds for minutes (testq g33-small).
/// Dynamic frame generation asked for (`crate::dlssfg::ask`), its target in
/// frames a second (0: the screen's refresh), and whether DLSS-G says it has
/// it (0 not yet asked, 1 yes, 2 no).
static DYNAMIC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static DYNAMIC_TARGET: AtomicU32 = AtomicU32::new(0);
static DYNAMIC_SUPPORTED: AtomicU32 = AtomicU32::new(0);

pub(crate) fn set_dynamic(on: bool) {
    DYNAMIC.store(on, Relaxed);
}

pub(crate) fn set_dynamic_target(fps: u32) {
    DYNAMIC_TARGET.store(fps, Relaxed);
}

/// Dynamic asked for and not refused by DLSS-G: (target frames a second).
fn dynamic_now() -> Option<u32> {
    (DYNAMIC.load(Relaxed) && DYNAMIC_SUPPORTED.load(Relaxed) != 2).then(|| DYNAMIC_TARGET.load(Relaxed))
}

/// Whether frame generation runs dynamic now, and its target (for the menu's line).
pub(crate) fn dynamic_status() -> Option<(bool, u32)> {
    DYNAMIC.load(Relaxed).then(|| (DYNAMIC_SUPPORTED.load(Relaxed) != 2, DYNAMIC_TARGET.load(Relaxed)))
}

/// DLSS-G's options with every field at its plain value (off, one frame,
/// nothing retained); callers set what they give.
fn options_base() -> DlssgOptions {
    DlssgOptions {
        base: Base::new(Guid(0xfac5f1cb, 0x2dfd, 0x4f36, [0xa1, 0xe6, 0x3a, 0x9e, 0x86, 0x52, 0x56, 0xc5]), 5),
        mode: 0,
        num_frames_to_generate: 1,
        flags: 0,
        dynamic_res_width: 0,
        dynamic_res_height: 0,
        num_back_buffers: 0,
        mvec_depth_width: 0,
        mvec_depth_height: 0,
        color_width: 0,
        color_height: 0,
        color_buffer_format: 0,
        mvec_buffer_format: 0,
        depth_buffer_format: 0,
        hudless_buffer_format: 0,
        ui_buffer_format: 0,
        on_error_callback: std::ptr::null(),
        reserved15: 2,
        queue_parallelism_mode: 0,
        enable_user_interface_recomposition: 0,
        dynamic_target_frame_rate: 0.0,
    }
}

pub(crate) fn dlssg(on: bool, count: u32, lasting: bool) -> bool {
    let Some(api) = api() else { return false };
    let keep = !lasting || keep_when_off();
    // Bit 64: given with its resources not retained, so a lasting off after
    // a brief one (same mode and count) still reaches the SDK.
    let dynamic = if on { dynamic_now() } else { None };
    // Dynamic and its target (bits 7 up): a change of either is given again.
    let key = (1 + u32::from(on) * 8 + count) | if keep { 0 } else { 64 } | dynamic.map_or(0, |fps| 128 | (fps.min(4095) << 8));
    let given = GIVEN.load(Relaxed);
    if given == key {
        return true;
    }
    // Leaving dynamic for a fixed count: DLSS-G kept generating its dynamic
    // most (3 presented to each frame) through every later fixed 2x, even
    // after an off with its resources retained (user's play, 12-14). One
    // frame of a full off (resources given back) first; the fixed count is
    // given at the next frame's call.
    if on && dynamic.is_none() && given & 128 != 0 && given & 63 > 8 {
        let off = DlssgOptions { mode: 0, flags: 0, num_frames_to_generate: 1, dynamic_target_frame_rate: 0.0, ..options_base() };
        let viewport = viewport();
        // SAFETY: options of the SDK's layout, alive for the call.
        let result = unsafe { (api.dlssg_set_options)(&viewport, &off) };
        said("slDLSSGSetOptions", result);
        if options_taken(result, false) {
            GIVEN.store(1 | 64, Relaxed);
            tracing::info!("frame generation (DLSS-G): leaving dynamic; one frame off with its resources given back before the fixed count");
            return false;
        }
    }
    keep_generating_unfocused();
    let options = DlssgOptions {
        // eOff 0, eOn 1, eDynamic 3.
        mode: if dynamic.is_some() { 3 } else { u32::from(on) },
        num_frames_to_generate: count.max(1),
        flags: if keep { RETAIN_RESOURCES_WHEN_OFF } else { 0 } | only_generated(),
        dynamic_target_frame_rate: dynamic.unwrap_or(0) as f32,
        ..options_base()
    };
    let viewport = viewport();
    // SAFETY: options of the SDK's layout, alive for the call.
    let result = unsafe { (api.dlssg_set_options)(&viewport, &options) };
    said("slDLSSGSetOptions", result);
    if options_taken(result, on) {
        let before = GIVEN.swap(key, Relaxed);
        // On before, or off briefly with its resources still retained.
        let was_on = before & 63 > 8 || (before != 0 && before & 64 == 0);
        tracing::debug!(on, count, keep, "Streamline: DLSS-G options given");
        // said once per change of the mode or target (not at each off-and-on of a frame without inputs)
        static SAID: AtomicU32 = AtomicU32::new(u32::MAX);
        let said = if on { dynamic.map_or(0, |fps| 1 + fps.min(4095)) } else { SAID.load(Relaxed) };
        if SAID.swap(said, Relaxed) != said {
            match dynamic {
                Some(0) => tracing::info!("frame generation (DLSS-G): dynamic, aiming for the screen's refresh rate, up to {} generated to a frame", count),
                Some(fps) => tracing::info!("frame generation (DLSS-G): dynamic, aiming for {fps} frames a second, up to {} generated to a frame", count),
                None if on => tracing::info!("frame generation (DLSS-G): fixed, {count} generated to each frame"),
                None => {}
            }
        }
        if !on && was_on && lasting {
            KEPT_WHEN_OFF.store(if keep { 1 } else { 2 }, Relaxed);
            tracing::info!(
                "frame generation (DLSS-G) off: its resources {}",
                if keep {
                    "kept for its return (LARP_FG_KEEP_WHEN_OFF=0 gives them back)"
                } else if OFF_FOR_MEMORY.load(Relaxed) && !crate::cardmem::small_now() {
                    "given back (the card was over its memory budget; LARP_FG_KEEP_WHEN_OFF=1 keeps them)"
                } else {
                    "given back (a card under 10 GB; LARP_FG_KEEP_WHEN_OFF=1 keeps them)"
                }
            );
        }
    }
    options_taken(result, on)
}

/// DLSS-G's state: its status bits (`DLSSGStatus`, 0 fine), the frames it
/// presented to each of the title's since the last ask, and the most it
/// can generate to one.
pub(crate) fn dlssg_state() -> Option<(u32, u32, u32)> {
    let api = api()?;
    let mut state = DlssgState {
        base: Base::new(Guid(0xcc8ac8e1, 0xa179, 0x44f5, [0x97, 0xfa, 0xe7, 0x41, 0x12, 0xf9, 0xbc, 0x61]), 4),
        estimated_vram_usage_in_bytes: 0,
        status: 0,
        min_width_or_height: 0,
        num_frames_actually_presented: 0,
        num_frames_to_generate_max: 0,
        reserved4: 0,
        is_vsync_support_available: 0,
        inputs_processing_completion_fence: std::ptr::null_mut(),
        last_present_inputs_processing_completion_fence_value: 0,
        is_dynamic_mfg_supported: 0,
    };
    let viewport = viewport();
    // SAFETY: a state of the SDK's layout for it to write; no options.
    let result = unsafe { (api.dlssg_get_state)(&viewport, &mut state, std::ptr::null()) };
    said("slDLSSGGetState", result);
    if result == 0 {
        let supported = if state.is_dynamic_mfg_supported != 0 { 1 } else { 2 };
        if DYNAMIC_SUPPORTED.swap(supported, Relaxed) != supported {
            tracing::info!(
                dynamic = supported == 1,
                most_generated = state.num_frames_to_generate_max,
                vsync = state.is_vsync_support_available != 0,
                "Streamline: DLSS-G says dynamic frame generation is {}",
                if supported == 1 { "there" } else { "not there (the fixed count is given instead)" }
            );
        }
    }
    (result == 0).then_some((state.status, state.num_frames_actually_presented, state.num_frames_to_generate_max))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The import of a function is found by name in a loaded image's table
    /// and pointed at the function it already points at (the program
    /// goes on); a function it does not import is an error.
    #[test]
    fn import_patch_finds_by_name() {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        let kernel = wide(std::ffi::OsStr::new("kernel32.dll"));
        // SAFETY: the system library every program has loaded, and a name it exports.
        let (exe, same) = unsafe {
            (GetModuleHandleW(std::ptr::null()) as usize, GetProcAddress(GetModuleHandleW(kernel.as_ptr()), c"GetCurrentProcessId".as_ptr().cast()))
        };
        let same = same.expect("kernel32 exports it") as usize;
        let n = patch_import_at(exe, "this program", c"GetCurrentProcessId", same).expect("the test program imports it");
        assert!(n >= 1);
        assert_eq!(std::process::id(), unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() });
        assert!(patch_import_at(exe, "this program", c"NoSuchImportAnywhere", same).is_err());
    }
}
