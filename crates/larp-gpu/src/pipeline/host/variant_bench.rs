//! `larp variant-bench`: how long the host's driver takes to create listed
//! pipelines, one call at a time, in an order a plan gives. No title runs.
//!
//! The question it is for: a start queues some 100,000 pipelines, most of
//! them a shader set of another with a different graphics state (blend,
//! targets, depth-stencil, depth bias). Does the driver compile each of them
//! in full, or is the second to Nth state of one shader set made from what
//! the first left in the process? That decides the order a first start
//! should make them in.
//!
//! What it does, in this order:
//! - reads the plan (a tab-separated file: step, the record's place in
//!   `created-pipelines.bin`, its key or `-`, a label, and optionally changes
//!   to its state, [`mutate`]) and those records and their containers from
//!   the folder given (read only);
//! - translates the containers in this process (`larp_shader::emit::translate`,
//!   what the shader cache keeps), with the host's wave width and view heap
//!   limit given as arguments and checked against the device afterwards. No
//!   replacement shader is applied; no cache is read or written;
//! - makes a D3D12 device of its own, as `crate::host` makes the game's but
//!   with nothing else: no window, no swap chain, no queue, and not the
//!   NVIDIA driver profile's write (`crate::nvprofile`), so `crate::host::host`
//!   is never called here (a record with a render target format that asks
//!   the host, `crate::resource::target_format`, is left out);
//! - creates each pipeline as [`super::HostPipeline::new`] does: the root
//!   signature the translated shaders' bindings define, the same description,
//!   through `blobs::pipeline` with no cache folder set, so the host is never
//!   given a cached blob and nothing is written. The blob's name it works out
//!   is that of the game's (`blobs::name`): compared with a names file it
//!   shows that code, root signature and state are the game's;
//! - then asks the pipeline's cached blob (as the game does for its file) and
//!   releases the pipeline (as the game does with one nothing asked for),
//!   unless told to keep it.
//!
//! Each creation is a row of the output: the wall time of the root
//! signature and name, of the host's creation call, of `GetCachedBlob` and of
//! the release, the calling thread's and the process's CPU time over the
//! creation call (in clock ticks and in processor cycles), the blob's length
//! and hash. The system's load is sampled
//! beside it. Whether the driver's own cache on disk is cold is the caller's
//! business: it is kept per program, so a copy of the program under a new
//! name starts cold.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use larp_shader::emit::HostShader;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
use windows::core::Interface;

use super::super::{blobs, created};
use super::{
    GraphicsState, QUADS, RECTANGLES, ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE, code_bytes,
    graphics_depth_bounds_pipeline, host_blend, mesh_pipeline, root_signature, with_cached,
};

/// What `larp variant-bench` is given.
pub struct Args {
    /// The folder of `created-pipelines.bin` and `created-shaders.bin`; only read.
    pub pipelines: PathBuf,
    /// The plan: lines of `step <tab> record <tab> key or - <tab> label [<tab> changes]`.
    pub plan: PathBuf,
    /// The rows written (and `<out>.load.tsv`, `<out>.translate.tsv`).
    pub out: PathBuf,
    /// 0: the plan's steps one after the other, the lines of one step at the
    /// same moment on a thread each. n: n threads take the plan's lines in
    /// order, as the game's workers take its queue.
    pub workers: usize,
    /// Keep every pipeline until the end instead of releasing it once made.
    pub keep: bool,
    /// Do not ask for the cached blob.
    pub no_blob: bool,
    /// Turn Direct3D's and the driver's shader caches off first
    /// (`ID3D12Device9::ShaderCacheControl`; needs developer mode).
    pub no_driver_cache: bool,
    /// The driver's background work (`ID3D12Device6::SetBackgroundProcessingMode`):
    /// 0 allowed (as with nothing set), 1 with intrusive measurements, 2
    /// none, 3 no profiling by the system (2 and 3 need developer mode).
    pub background_mode: Option<i32>,
    /// Every blob is written here, named by its creation's place in the plan.
    pub blobs: Option<PathBuf>,
    /// Make pipelines with a depth bias without it, with the flag that lets a
    /// list set it, where the device says it can.
    pub dynamic_bias: bool,
    /// How long the process's CPU time is watched after the last creation.
    pub settle_ms: u64,
    /// Written when the plan is read and its shaders are translated; then,
    /// with `go`, nothing of D3D12 is touched until that file exists.
    pub ready: Option<PathBuf>,
    pub go: Option<PathBuf>,
    /// The host's widest wave and its view heap's null slot, as the game
    /// finds them: the translation follows both. Checked against the device.
    pub wave: u32,
    pub view_null_slot: u32,
    /// Threads translating.
    pub jobs: usize,
    /// Stop before the device: the plan read, the shaders translated.
    pub dry: bool,
}

/// One line of the plan.
#[derive(Clone)]
struct Entry {
    step: u64,
    index: usize,
    key: String,
    label: String,
    changes: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Graphics,
    Mesh,
    Compute,
}

impl Kind {
    fn text(self) -> &'static str {
        match self {
            Kind::Graphics => "graphics",
            Kind::Mesh => "mesh",
            Kind::Compute => "compute",
        }
    }
}

/// One line of the plan, ready to be created.
struct Item {
    entry: Entry,
    kind: Kind,
    /// Its translated stages in the description's order, with the stage's
    /// name and container hash.
    stages: Vec<(Arc<HostShader>, D3D12_SHADER_VISIBILITY, &'static str, String)>,
    g: Option<Box<GraphicsState>>,
    /// The geometry stage of a rectangle pipeline.
    rect_gs: Option<Vec<u8>>,
    /// Why it is not created.
    skip: Option<String>,
}

// SAFETY: the state's input elements point into its own names, and the
// stages are shared read-only (as `make::Pending` holds the same).
unsafe impl Send for Item {}
// SAFETY: as above.
unsafe impl Sync for Item {}

/// What the device says it can do.
struct Caps {
    mesh: bool,
    depth_bounds: bool,
    dynamic_bias: bool,
}

/// One creation's row.
#[derive(Default)]
struct Row {
    seq: usize,
    thread: usize,
    status: String,
    name: String,
    start_us: u64,
    prep_us: u64,
    create_us: u64,
    blob_us: u64,
    release_us: u64,
    thread_cpu_us: u64,
    process_cpu_us: u64,
    thread_cycles: u64,
    process_cycles: u64,
    blob_len: usize,
    blob_hash: String,
    in_flight: u64,
}

fn filetime(t: &windows_sys::Win32::Foundation::FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) / 10
}

/// The calling thread's CPU time (kernel and user), in microseconds.
fn thread_cpu_us() -> u64 {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let mut t = [windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: a query of this thread into four of our own structures.
    unsafe { GetThreadTimes(GetCurrentThread(), created, exited, kernel, user) };
    filetime(&t[2]) + filetime(&t[3])
}

/// The process's CPU time (kernel and user, every thread), in microseconds.
fn process_cpu_us() -> u64 {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut t = [windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: a query of this process into four of our own structures.
    unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) };
    filetime(&t[2]) + filetime(&t[3])
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: windows_sys::Win32::Foundation::HANDLE, cycles: *mut u64) -> i32;
    fn QueryProcessCycleTime(process: windows_sys::Win32::Foundation::HANDLE, cycles: *mut u64) -> i32;
}

/// The processor cycles the calling thread has run for (the time stamp
/// counter's; [`cycles_per_us`] turns them into time): finer than
/// [`thread_cpu_us`], which counts in clock ticks of some 15 ms.
fn thread_cycles() -> u64 {
    let mut cycles = 0;
    // SAFETY: a query of this thread into our own number.
    unsafe { QueryThreadCycleTime(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut cycles) };
    cycles
}

/// As [`thread_cycles`], of every thread of the process.
fn process_cycles() -> u64 {
    let mut cycles = 0;
    // SAFETY: a query of this process into our own number.
    unsafe { QueryProcessCycleTime(windows_sys::Win32::System::Threading::GetCurrentProcess(), &mut cycles) };
    cycles
}

/// The time stamp counter's cycles in a microsecond, measured over 200 ms.
fn cycles_per_us() -> f64 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: reads the time stamp counter.
        let (began, from) = (Instant::now(), unsafe { core::arch::x86_64::_rdtsc() });
        std::thread::sleep(Duration::from_millis(200));
        // SAFETY: as above.
        let to = unsafe { core::arch::x86_64::_rdtsc() };
        (to - from) as f64 / began.elapsed().as_micros().max(1) as f64
    }
    #[cfg(not(target_arch = "x86_64"))]
    0.0
}

/// The system's idle and total (kernel, which holds idle, and user) CPU
/// time over every processor, in microseconds.
fn system_cpu_us() -> (u64, u64) {
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let mut t = [windows_sys::Win32::Foundation::FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 3];
    let [idle, kernel, user] = &mut t;
    // SAFETY: a query into three of our own structures.
    unsafe { GetSystemTimes(idle, kernel, user) };
    (filetime(&t[0]), filetime(&t[1]) + filetime(&t[2]))
}

/// `wait=<ms>` among a line's changes: the creation's thread sleeps that
/// long first (for creations a known time apart).
fn pause_of(changes: &str) -> Option<Duration> {
    changes.split(';').find_map(|c| c.trim().strip_prefix("wait=")?.trim().parse().ok()).map(Duration::from_millis)
}

/// Changes to a record's state, `name=value` between semicolons: for a
/// creation that differs from another in one field alone, where the title
/// made no such pair. Numbers are D3D12's own.
fn mutate(g: &mut GraphicsState, changes: &str) -> Result<(), String> {
    for change in changes.split(';').map(str::trim).filter(|c| !c.is_empty()) {
        let (name, value) = change.split_once('=').ok_or_else(|| format!("no `=` in `{change}`"))?;
        let numbers: Vec<&str> = value.split(',').map(str::trim).collect();
        let int = |i: usize| -> Result<i64, String> {
            let text = numbers.get(i).ok_or_else(|| format!("`{change}`: a value is missing"))?;
            match text.strip_prefix("0x") {
                Some(hex) => i64::from_str_radix(hex, 16),
                None => text.parse::<i64>(),
            }
            .map_err(|e| format!("`{change}`: {e}"))
        };
        let float = |i: usize| -> Result<f32, String> {
            numbers.get(i).ok_or_else(|| format!("`{change}`: a value is missing"))?.parse::<f32>().map_err(|e| format!("`{change}`: {e}"))
        };
        let target = |name: &str| name.strip_prefix("blend").and_then(|n| n.parse::<usize>().ok()).filter(|&n| n < 8);
        match name.trim() {
            "cull" => g.rasterizer.CullMode = D3D12_CULL_MODE(int(0)? as i32),
            "ccw" => g.rasterizer.FrontCounterClockwise = (int(0)? != 0).into(),
            "depthclip" => g.rasterizer.DepthClipEnable = (int(0)? != 0).into(),
            "conservative" => g.rasterizer.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE(int(0)? as i32),
            "bias" => {
                g.rasterizer.DepthBias = int(0)? as i32;
                g.rasterizer.DepthBiasClamp = float(1)?;
                g.rasterizer.SlopeScaledDepthBias = float(2)?;
            }
            "depthenable" => g.depth.DepthEnable = (int(0)? != 0).into(),
            "depthwrite" => g.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK(int(0)? as i32),
            "depthfunc" => g.depth.DepthFunc = D3D12_COMPARISON_FUNC(int(0)? as i32),
            "stencil" => g.depth.StencilEnable = (int(0)? != 0).into(),
            "stencilread" => g.depth.StencilReadMask = int(0)? as u8,
            "stencilwrite" => g.depth.StencilWriteMask = int(0)? as u8,
            "stencilfront" | "stencilback" => {
                let face = D3D12_DEPTH_STENCILOP_DESC {
                    StencilFailOp: D3D12_STENCIL_OP(int(0)? as i32),
                    StencilDepthFailOp: D3D12_STENCIL_OP(int(1)? as i32),
                    StencilPassOp: D3D12_STENCIL_OP(int(2)? as i32),
                    StencilFunc: D3D12_COMPARISON_FUNC(int(3)? as i32),
                };
                if name.trim() == "stencilfront" { g.depth.FrontFace = face } else { g.depth.BackFace = face }
            }
            "dsv" => g.depth_format = DXGI_FORMAT(int(0)? as i32),
            "targets" => {
                // Every target's format, in order; `targets=` alone: none.
                let formats: Vec<i64> = (0..numbers.len()).filter(|&i| !numbers[i].is_empty()).map(&int).collect::<Result<_, _>>()?;
                if formats.len() > 8 {
                    return Err(format!("`{change}`: more than 8 targets"));
                }
                g.targets = D3D12_RT_FORMAT_ARRAY::default();
                g.targets.NumRenderTargets = formats.len() as u32;
                for (i, f) in formats.iter().enumerate() {
                    g.targets.RTFormats[i] = DXGI_FORMAT(*f as i32);
                }
            }
            "independent" => g.blend.IndependentBlendEnable = (int(0)? != 0).into(),
            "samplemask" => g.sample_mask = int(0)? as u32,
            // Not of the state: a pause before the creation ([`pause_of`]).
            "wait" => {
                int(0)?;
            }
            other => match target(other) {
                // enable, source, destination, op, source alpha, destination alpha, alpha op, write mask
                Some(n) => {
                    let t = &mut g.blend.RenderTarget[n];
                    t.BlendEnable = (int(0)? != 0).into();
                    t.SrcBlend = D3D12_BLEND(int(1)? as i32);
                    t.DestBlend = D3D12_BLEND(int(2)? as i32);
                    t.BlendOp = D3D12_BLEND_OP(int(3)? as i32);
                    t.SrcBlendAlpha = D3D12_BLEND(int(4)? as i32);
                    t.DestBlendAlpha = D3D12_BLEND(int(5)? as i32);
                    t.BlendOpAlpha = D3D12_BLEND_OP(int(6)? as i32);
                    t.RenderTargetWriteMask = int(7)? as u8;
                }
                None => return Err(format!("`{change}`: no such field")),
            },
        }
    }
    Ok(())
}

/// The root signature the translated stages' bindings define: the same
/// parameters in the same order as [`super::HostPipeline::new`] makes them.
fn root_of(
    device: &ID3D12Device,
    stages: &[(Arc<HostShader>, D3D12_SHADER_VISIBILITY, &'static str, String)],
    compute: bool,
) -> windows::core::Result<(ID3D12RootSignature, Vec<u8>)> {
    let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
    let mut ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
    let mut samplers = Vec::new();
    let mut table_cbv_params: Vec<usize> = Vec::new();
    for (t, visibility, _, _) in stages {
        let visibility = *visibility;
        let dwords = t.user_data_dwords();
        if dwords > 0 {
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: USER_DATA_SPACE, Num32BitValues: dwords },
                },
                ShaderVisibility: visibility,
            });
        }
        for (slots, kind) in [
            (&t.root_cbvs, D3D12_ROOT_PARAMETER_TYPE_CBV),
            (&t.root_srvs, D3D12_ROOT_PARAMETER_TYPE_SRV),
            (&t.root_uavs, D3D12_ROOT_PARAMETER_TYPE_UAV),
        ] {
            for &slot in slots {
                let uav = kind == D3D12_ROOT_PARAMETER_TYPE_UAV;
                let tabled = if uav {
                    !(slot == larp_shader::emit::SLOT_FAULTS
                        || slot == larp_shader::emit::sites::SLOT_RT_COUNTS
                        || crate::rt::is_positions_slot(slot))
                } else {
                    kind == D3D12_ROOT_PARAMETER_TYPE_SRV && slot == larp_shader::emit::SLOT_TABLES
                };
                if tabled {
                    ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                        RangeType: if uav { D3D12_DESCRIPTOR_RANGE_TYPE_UAV } else { D3D12_DESCRIPTOR_RANGE_TYPE_SRV },
                        NumDescriptors: 1,
                        BaseShaderRegister: u32::from(slot),
                        RegisterSpace: ROOT_CBV_SPACE,
                        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                        OffsetInDescriptorsFromTableStart: 0,
                    }));
                    let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().expect("just pushed");
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: range },
                        },
                        ShaderVisibility: visibility,
                    });
                    continue;
                }
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: kind,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                            ShaderRegister: u32::from(slot),
                            RegisterSpace: ROOT_CBV_SPACE,
                            Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                        },
                    },
                    ShaderVisibility: visibility,
                });
            }
        }
        // The tables' constant views as root constant buffers, and the bindings promoted
        // out of tables, as `HostPipeline::new` makes them.
        for (n, _) in t.table_cbvs.iter().enumerate() {
            table_cbv_params.push(params.len());
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: n as u32,
                        RegisterSpace: larp_shader::emit::TABLE_CBV_SPACE,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                    },
                },
                ShaderVisibility: visibility,
            });
        }
        let promoted = &t.promoted;
        let tables = promoted
            .views
            .iter()
            .map(|&(reg, _, _)| (D3D12_DESCRIPTOR_RANGE_TYPE_SRV, reg, 1u8))
            .chain(promoted.uavs.iter().map(|&(reg, _, _)| (D3D12_DESCRIPTOR_RANGE_TYPE_UAV, reg, 1u8)))
            .chain(promoted.samplers.iter().map(|&(reg, _, _, count)| (D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER, reg, count)));
        for (kind, reg, count) in tables {
            let is_sampler = kind == D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER;
            ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                RangeType: kind,
                NumDescriptors: u32::from(count),
                BaseShaderRegister: u32::from(reg),
                RegisterSpace: larp_shader::emit::PROMOTED_TABLE_SRV_SPACE,
                Flags: if is_sampler {
                    D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                } else {
                    D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
                },
                OffsetInDescriptorsFromTableStart: 0,
            }));
            let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().expect("just pushed");
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: range },
                },
                ShaderVisibility: visibility,
            });
        }
        for (n, s) in t.static_samplers.iter().enumerate() {
            let s = larp_shader::emit::StaticSampler { filter: crate::sampler::host_filter(s.filter), ..*s };
            samplers.push(D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER(s.filter as i32),
                AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                MipLODBias: s.mip_lod_bias,
                MaxAnisotropy: s.max_anisotropy,
                ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                MinLOD: s.min_lod,
                MaxLOD: s.max_lod,
                ShaderRegister: n as u32,
                RegisterSpace: SAMPLER_SPACE,
                ShaderVisibility: visibility,
            });
        }
    }
    // Past 64 dwords the tables' constant views go through one-view tables (as the game).
    let size = |params: &[D3D12_ROOT_PARAMETER1]| -> u32 {
        params
            .iter()
            .map(|p| match p.ParameterType {
                // SAFETY: the union's member for its type.
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => unsafe { p.Anonymous.Constants.Num32BitValues },
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => 1,
                _ => 2,
            })
            .sum()
    };
    if size(&params) > 64 {
        for &at in &table_cbv_params {
            // SAFETY: a root descriptor parameter pushed above.
            let register = unsafe { params[at].Anonymous.Descriptor.ShaderRegister };
            ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                NumDescriptors: 1,
                BaseShaderRegister: register,
                RegisterSpace: larp_shader::emit::TABLE_CBV_SPACE,
                Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                OffsetInDescriptorsFromTableStart: 0,
            }));
            let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().expect("just pushed");
            params[at].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
            params[at].Anonymous = D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: range },
            };
        }
    }
    root_signature(device, &params, &samplers, compute)
}

/// Creations under way now.
static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);

/// What is kept until the end with [`Args::keep`].
type Kept = Mutex<Vec<(ID3D12PipelineState, ID3D12RootSignature)>>;

/// Creates `item`'s pipeline as the game does, timed.
fn create(device: &ID3D12Device, item: &Item, seq: usize, caps: &Caps, args: &Args, kept: &Kept, epoch: Instant) -> Row {
    if let Some(pause) = pause_of(&item.entry.changes) {
        std::thread::sleep(pause);
    }
    let mut row = Row { start_us: epoch.elapsed().as_micros() as u64, ..Row::default() };
    if let Some(why) = &item.skip {
        row.status = format!("skipped: {why}");
        return row;
    }
    if item.kind == Kind::Mesh && !caps.mesh {
        row.status = "skipped: the device has no mesh shaders".to_owned();
        return row;
    }
    let began = Instant::now();
    let compute = item.kind == Kind::Compute;
    let (root, root_blob) = match root_of(device, &item.stages, compute) {
        Ok(root) => root,
        Err(e) => {
            row.status = format!("root signature refused: {e}");
            return row;
        }
    };
    let code = |i: usize| {
        item.stages.get(i).map_or(D3D12_SHADER_BYTECODE::default(), |(t, ..)| D3D12_SHADER_BYTECODE {
            pShaderBytecode: t.dxil.as_ptr().cast(),
            BytecodeLength: t.dxil.len(),
        })
    };
    // What the creation call is, by kind, and the pipeline's name on disk.
    let run = |name: &str, call: &dyn Fn() -> windows::core::Result<ID3D12PipelineState>, row: &mut Row| {
        row.name = name.to_owned();
        row.prep_us = began.elapsed().as_micros() as u64;
        row.in_flight = IN_FLIGHT.fetch_add(1, Relaxed);
        let (thread, process) = (thread_cpu_us(), process_cpu_us());
        let (cycles, all_cycles) = (thread_cycles(), process_cycles());
        let creating = Instant::now();
        let made = call();
        row.create_us = creating.elapsed().as_micros() as u64;
        row.thread_cycles = thread_cycles().saturating_sub(cycles);
        row.process_cycles = process_cycles().saturating_sub(all_cycles);
        row.thread_cpu_us = thread_cpu_us().saturating_sub(thread);
        row.process_cpu_us = process_cpu_us().saturating_sub(process);
        IN_FLIGHT.fetch_sub(1, Relaxed);
        made
    };
    let made = if compute {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: code(0),
            ..Default::default()
        };
        let name = blobs::name("compute", &root_blob, &[&code_bytes(&code(0))], "");
        run(
            &name,
            // SAFETY: the description points at live data.
            &|| blobs::pipeline(device, &name, "compute", |cached| unsafe {
                device.CreateComputePipelineState(&*with_cached(&desc, cached, |d, c| d.CachedPSO = c))
            }),
            &mut row,
        )
    } else {
        let Some(g) = item.g.as_deref() else {
            row.status = "skipped: no graphics state".to_owned();
            return row;
        };
        let depth_bounds = g.depth_bounds && caps.depth_bounds;
        let form = g.host_form(args.dynamic_bias && caps.dynamic_bias);
        let state = g.host_text(&form, false);
        if item.kind == Kind::Mesh {
            let name = blobs::name("mesh triangles", &root_blob, &[&code_bytes(&code(0)), &code_bytes(&code(1))], &state);
            run(
                &name,
                &|| mesh_pipeline(device, &root, code(0), code(1), g, &form, g.sample_mask, depth_bounds, &name),
                &mut row,
            )
        } else {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                // SAFETY: a borrowed pointer the description never releases.
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                VS: code(0),
                PS: code(1),
                GS: item.rect_gs.as_ref().map_or(D3D12_SHADER_BYTECODE::default(), |gs| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: gs.as_ptr().cast(),
                    BytecodeLength: gs.len(),
                }),
                BlendState: host_blend(&g.blend, &g.targets),
                SampleMask: g.sample_mask,
                RasterizerState: form.rasterizer,
                DepthStencilState: g.depth,
                InputLayout: D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: g.inputs.as_ptr(), NumElements: g.inputs.len() as u32 },
                IBStripCutValue: g.strip_cut,
                PrimitiveTopologyType: match g.topology.0 {
                    RECTANGLES | QUADS => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                    _ => g.topology,
                },
                NumRenderTargets: g.targets.NumRenderTargets,
                RTVFormats: g.targets.RTFormats,
                DSVFormat: g.depth_format,
                SampleDesc: g.samples,
                Flags: form.flags,
                ..Default::default()
            };
            let name = match &item.rect_gs {
                Some(gs) => {
                    blobs::name("graphics rectangles", &root_blob, &[&code_bytes(&code(0)), &code_bytes(&code(1)), &gs[..]], &state)
                }
                None => blobs::name("graphics", &root_blob, &[&code_bytes(&code(0)), &code_bytes(&code(1))], &state),
            };
            run(
                &name,
                &|| {
                    if depth_bounds {
                        return graphics_depth_bounds_pipeline(device, &root, &desc, g.depth1(), &name);
                    }
                    // SAFETY: the description points at live data.
                    blobs::pipeline(device, &name, "graphics", |cached| unsafe {
                        device.CreateGraphicsPipelineState(&*with_cached(&desc, cached, |d, c| d.CachedPSO = c))
                    })
                },
                &mut row,
            )
        }
    };
    let pso = match made {
        Ok(pso) => pso,
        Err(e) => {
            row.status = format!("refused: {e}").replace(['\t', '\n', '\r'], " ");
            return row;
        }
    };
    row.status = "ok".to_owned();
    if !args.no_blob {
        let asking = Instant::now();
        // SAFETY: a live pipeline.
        let blob = unsafe { pso.GetCachedBlob() };
        row.blob_us = asking.elapsed().as_micros() as u64;
        match blob {
            Ok(blob) => {
                // SAFETY: the blob's own bytes, alive until it is released.
                let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
                row.blob_len = bytes.len();
                row.blob_hash = blake3::hash(bytes).to_hex()[..16].to_owned();
                if let Some(dir) = &args.blobs {
                    let _ = std::fs::write(dir.join(format!("{seq:06}.bin")), bytes);
                }
            }
            Err(e) => row.status = format!("ok, no blob: {e}").replace(['\t', '\n', '\r'], " "),
        }
    }
    if args.keep {
        kept.lock().unwrap_or_else(|e| e.into_inner()).push((pso, root));
    } else {
        let releasing = Instant::now();
        drop(pso);
        drop(root);
        row.release_us = releasing.elapsed().as_micros() as u64;
    }
    row
}

/// Reads the plan's lines.
fn read_plan(path: &std::path::Path) -> anyhow::Result<Vec<Entry>> {
    let text = std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let mut plan = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        anyhow::ensure!(fields.len() >= 4, "{}:{}: expects step, record, key, label", path.display(), n + 1);
        plan.push(Entry {
            step: fields[0].trim().parse().map_err(|e| anyhow::anyhow!("{}:{}: step: {e}", path.display(), n + 1))?,
            index: fields[1].trim().parse().map_err(|e| anyhow::anyhow!("{}:{}: record: {e}", path.display(), n + 1))?,
            key: fields[2].trim().to_owned(),
            label: fields[3].trim().to_owned(),
            changes: fields.get(4).map(|c| c.trim().to_owned()).unwrap_or_default(),
        });
    }
    anyhow::ensure!(!plan.is_empty(), "{}: no line", path.display());
    Ok(plan)
}

/// The formats `crate::resource::target_format` asks the host device about.
const ASKS_THE_HOST: [u32; 3] = [86, 115, 67];

/// `larp variant-bench`.
pub fn run(args: Args) -> anyhow::Result<()> {
    let epoch = Instant::now();
    let plan = read_plan(&args.plan)?;
    let list = created::list_in(&args.pipelines);
    anyhow::ensure!(!list.is_empty(), "{}: no created-pipelines.bin, or none of its records reads", args.pipelines.display());
    let containers = created::containers_in(&args.pipelines);
    println!("plan: {} lines; list: {} records, {} containers; read in {} ms", plan.len(), list.len(), containers.len(), epoch.elapsed().as_millis());

    // The translator's settings the game takes from its device.
    larp_shader::emit::set_host_max_wave(args.wave);
    crate::descriptor::translate_as_host(args.view_null_slot);

    // The shaders the plan needs, translated once each.
    let mut wanted: Vec<(&'static str, String)> = Vec::new();
    for e in &plan {
        let record = list.get(e.index).ok_or_else(|| anyhow::anyhow!("the plan names record {}, the list has {}", e.index, list.len()))?;
        for (stage, hash) in &record.shaders {
            if !wanted.iter().any(|(_, h)| h == hash) {
                wanted.push((*stage, hash.clone()));
            }
        }
    }
    let translating = Instant::now();
    let next = AtomicUsize::new(0);
    let translated: Mutex<HashMap<String, (Result<Arc<HostShader>, String>, u64)>> = Mutex::new(HashMap::new());
    std::thread::scope(|scope| {
        for _ in 0..args.jobs.max(1) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    let Some((_, hash)) = wanted.get(i) else { break };
                    let began = Instant::now();
                    let made = match containers.get(hash) {
                        None => Err("its container is not stored".to_owned()),
                        Some(container) => {
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| larp_shader::emit::translate(container))) {
                                Ok(Ok(host)) => Ok(Arc::new(host)),
                                Ok(Err(e)) => Err(e.to_string()),
                                Err(_) => Err("the translation panicked".to_owned()),
                            }
                        }
                    };
                    let ms = began.elapsed().as_millis() as u64;
                    translated.lock().unwrap_or_else(|e| e.into_inner()).insert(hash.clone(), (made, ms));
                }
            });
        }
    });
    let translated = translated.into_inner().unwrap_or_else(|e| e.into_inner());
    {
        let mut out = std::fs::File::create(args.out.with_extension("translate.tsv"))?;
        writeln!(out, "stage\thash\tms\tdxil_bytes\tstatus\tdxil_hash")?;
        for (stage, hash) in &wanted {
            let (made, ms) = &translated[hash];
            let (bytes, status, code) = match made {
                Ok(host) => (host.dxil.len(), "ok".to_owned(), blake3::hash(&host.dxil).to_hex()[..16].to_owned()),
                Err(e) => (0, e.replace(['\t', '\n', '\r'], " "), "-".to_owned()),
            };
            writeln!(out, "{stage}\t{hash}\t{ms}\t{bytes}\t{status}\t{code}")?;
        }
    }
    println!(
        "translated {} shaders in {} ms on {} threads ({} failed)",
        wanted.len(),
        translating.elapsed().as_millis(),
        args.jobs.max(1),
        translated.values().filter(|t| t.0.is_err()).count()
    );

    // Each line of the plan, ready.
    let mut items = Vec::new();
    for e in &plan {
        let record = &list[e.index];
        let mut item = Item { entry: e.clone(), kind: Kind::Graphics, stages: Vec::new(), g: None, rect_gs: None, skip: None };
        let find = |stage: &str| record.shaders.iter().find(|(s, _)| *s == stage);
        let order: Vec<(&(&'static str, String), D3D12_SHADER_VISIBILITY)> = match (find("compute"), find("mesh"), find("vertex")) {
            (Some(cs), ..) if record.shaders.len() == 1 => {
                item.kind = Kind::Compute;
                vec![(cs, D3D12_SHADER_VISIBILITY_ALL)]
            }
            (_, Some(ms), _) => {
                item.kind = Kind::Mesh;
                [Some((ms, D3D12_SHADER_VISIBILITY_MESH)), find("pixel").map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL))].into_iter().flatten().collect()
            }
            (_, None, Some(vs)) => {
                [Some((vs, D3D12_SHADER_VISIBILITY_VERTEX)), find("pixel").map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL))].into_iter().flatten().collect()
            }
            _ => {
                item.skip = Some("no vertex, mesh or compute stage".to_owned());
                Vec::new()
            }
        };
        if record.shaders.iter().any(|(s, _)| !matches!(*s, "vertex" | "pixel" | "mesh" | "compute")) {
            item.skip = Some("a stage that is not translated".to_owned());
        }
        for ((stage, hash), visibility) in order {
            match &translated[hash].0 {
                Ok(host) => item.stages.push((host.clone(), visibility, *stage, hash.clone())),
                Err(e) => item.skip = Some(format!("{stage} {hash} does not translate: {e}")),
            }
        }
        if item.kind != Kind::Compute && item.skip.is_none() {
            if record.raw_targets().iter().any(|f| ASKS_THE_HOST.contains(f)) {
                item.skip = Some("a render target format the game asks its device about".to_owned());
            } else {
                match record.graphics() {
                    None => item.skip = Some("no graphics state (a plain description)".to_owned()),
                    Some(mut g) => {
                        let key = super::super::make::key_of(record.shaders.iter().map(|(s, h)| (*s, h.as_str())), Some(&*g));
                        if e.key != "-" && e.key != key {
                            item.skip = Some(format!("the record's key is {key}, the plan says {}", e.key));
                        }
                        if let Err(why) = mutate(&mut g, &e.changes) {
                            anyhow::bail!("the plan's changes for record {}: {why}", e.index);
                        }
                        if g.targets.RTFormats.iter().any(|f| ASKS_THE_HOST.contains(&(f.0 as u32))) {
                            item.skip = Some("a render target format the game asks its device about".to_owned());
                        }
                        if item.kind == Kind::Graphics && g.topology.0 == RECTANGLES && item.skip.is_none() {
                            let ps = item.stages.get(1).map(|(t, ..)| &t.dxil[..]);
                            match larp_shader::emit::rect_list_gs(&item.stages[0].0.dxil, ps) {
                                Ok(gs) => item.rect_gs = Some(gs),
                                Err(e) => item.skip = Some(format!("rectangle geometry stage not made: {e}")),
                            }
                        }
                        item.g = Some(g);
                    }
                }
            }
        }
        items.push(item);
    }
    let skipped = items.iter().filter(|i| i.skip.is_some()).count();
    println!("ready: {} lines, {} of them skipped; {} ms since the start", items.len(), skipped, epoch.elapsed().as_millis());
    if let Some(ready) = &args.ready {
        std::fs::write(ready, format!("{}\n", std::process::id()))?;
    }
    if args.dry {
        for item in items.iter().filter(|i| i.skip.is_some()) {
            println!("skipped: record {} ({}): {}", item.entry.index, item.entry.label, item.skip.as_deref().unwrap_or_default());
        }
        return Ok(());
    }
    if let Some(go) = &args.go {
        while !go.exists() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    // The system's load beside the rows, sampled from before the device.
    let stop = Arc::new(AtomicBool::new(false));
    let sampler = {
        let (stop, path) = (stop.clone(), args.out.with_extension("load.tsv"));
        std::thread::Builder::new().name("variant-bench load".into()).spawn(move || {
            let Ok(mut out) = std::fs::File::create(path) else { return };
            let _ = writeln!(out, "t_us\tsystem_busy_pct\tprocess_cpu_pct_of_one");
            let (mut idle, mut total) = system_cpu_us();
            let mut process = process_cpu_us();
            let mut at = Instant::now();
            while !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(200));
                let (i, t) = system_cpu_us();
                let p = process_cpu_us();
                let wall = at.elapsed().as_micros().max(1) as f64;
                at = Instant::now();
                let busy = 100.0 * (1.0 - i.saturating_sub(idle) as f64 / t.saturating_sub(total).max(1) as f64);
                let _ = writeln!(out, "{}\t{busy:.1}\t{:.1}", epoch.elapsed().as_micros(), 100.0 * p.saturating_sub(process) as f64 / wall);
                (idle, total, process) = (i, t, p);
            }
        })?
    };

    // The device: as `crate::host` makes the game's, and nothing else.
    let device_began = Instant::now();
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain D3D12 object creation.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)? };
    let device = device.ok_or_else(|| anyhow::anyhow!("no D3D12 device"))?;
    let device_ms = device_began.elapsed().as_millis();
    crate::background::confine();
    // SAFETY: plain queries, each into its own structure of the given size.
    let (adapter, wave, caps, uncapped) = unsafe {
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()))
            .and_then(|adapter| adapter.GetDesc1())
            .map(|d| {
                let name = String::from_utf16_lossy(&d.Description);
                format!("{} vendor {:#06x} device {:#06x} revision {}", name.trim_end_matches('\0'), d.VendorId, d.DeviceId, d.Revision)
            })
            .unwrap_or_else(|e| format!("unknown ({e})"));
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        let wave = device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
            .is_ok()
            .then_some(o1.WaveLaneCountMax);
        let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        let mesh = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, (&raw mut o7).cast(), size_of_val(&o7) as u32).is_ok()
            && device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32).is_ok()
            && o7.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
            && model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
        let mut o2 = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
        let depth_bounds = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS2, (&raw mut o2).cast(), size_of_val(&o2) as u32).is_ok()
            && o2.DepthBoundsTestSupported.as_bool();
        let mut o16 = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        let dynamic_bias = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut o16).cast(), size_of_val(&o16) as u32).is_ok()
            && o16.DynamicDepthBiasSupported.as_bool();
        // As `crate::descriptor::host::probe_view_limit` asks: whether a
        // view heap of 2^21 is made (then the game's null slot is its last).
        let uncapped = device
            .CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1 << 21,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .is_ok();
        (adapter, wave, Caps { mesh, depth_bounds, dynamic_bias }, uncapped)
    };
    println!(
        "device: {adapter}; made in {device_ms} ms; widest wave {wave:?}; view heap of 2^21 made: {uncapped}; mesh shaders: {}; depth bounds: {}; dynamic depth bias: {}",
        caps.mesh, caps.depth_bounds, caps.dynamic_bias
    );
    anyhow::ensure!(wave == Some(args.wave), "the device's widest wave is {wave:?}, the shaders were translated for {} (--wave)", args.wave);
    let null_slot = if uncapped { (1u32 << 21) - 1 } else { 999_999 };
    anyhow::ensure!(
        null_slot == args.view_null_slot,
        "the game's view heap on this device ends at slot {null_slot}, the shaders were translated for {} (--view-null-slot)",
        args.view_null_slot
    );
    if args.no_driver_cache {
        // SAFETY: a plain call on a live device.
        unsafe {
            device.cast::<ID3D12Device9>()?.ShaderCacheControl(
                D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_D3D_CACHE_FOR_DRIVER
                    | D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_D3D_CONVERSIONS
                    | D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_DRIVER_MANAGED,
                D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE,
            )?
        };
        println!("shader caches turned off (ID3D12Device9::ShaderCacheControl)");
    }
    if let Some(mode) = args.background_mode {
        // SAFETY: a plain call on a live device.
        unsafe {
            device.cast::<ID3D12Device6>()?.SetBackgroundProcessingMode(
                D3D12_BACKGROUND_PROCESSING_MODE(mode),
                D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
                None,
                None,
            )?
        };
        println!("background processing mode {mode} (ID3D12Device6::SetBackgroundProcessingMode)");
    }
    if let Some(dir) = &args.blobs {
        std::fs::create_dir_all(dir)?;
    }

    let per_us = cycles_per_us();

    // The creations.
    let kept: Kept = Mutex::new(Vec::new());
    let rows: Mutex<Vec<(usize, Row)>> = Mutex::new(Vec::new());
    let process_before = process_cpu_us();
    let creating = Instant::now();
    if args.workers > 0 {
        let next = AtomicUsize::new(0);
        let gate = Barrier::new(args.workers);
        std::thread::scope(|scope| {
            for thread in 0..args.workers {
                let (next, gate, items, device, caps, args, kept, rows) = (&next, &gate, &items, &device, &caps, &args, &kept, &rows);
                scope.spawn(move || {
                    gate.wait();
                    loop {
                        let i = next.fetch_add(1, Relaxed);
                        let Some(item) = items.get(i) else { break };
                        let mut row = create(device, item, i, caps, args, kept, epoch);
                        row.thread = thread;
                        rows.lock().unwrap_or_else(|e| e.into_inner()).push((i, row));
                    }
                });
            }
        });
    } else {
        // The lines of one step at the same moment, a thread each; threads
        // that live for the whole run.
        let mut steps: Vec<Vec<usize>> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            match steps.last_mut() {
                Some(step) if items[step[0]].entry.step == item.entry.step => step.push(i),
                _ => steps.push(vec![i]),
            }
        }
        let widest = steps.iter().map(Vec::len).max().unwrap_or(1);
        std::thread::scope(|scope| {
            let mut senders = Vec::new();
            let (done, finished) = std::sync::mpsc::channel::<()>();
            for thread in 0..widest {
                let (send, jobs) = std::sync::mpsc::channel::<(usize, Arc<Barrier>)>();
                senders.push(send);
                let (items, device, caps, args, kept, rows, done) = (&items, &device, &caps, &args, &kept, &rows, done.clone());
                scope.spawn(move || {
                    while let Ok((i, gate)) = jobs.recv() {
                        gate.wait();
                        let mut row = create(device, &items[i], i, caps, args, kept, epoch);
                        row.thread = thread;
                        rows.lock().unwrap_or_else(|e| e.into_inner()).push((i, row));
                        let _ = done.send(());
                    }
                });
            }
            for step in &steps {
                let gate = Arc::new(Barrier::new(step.len()));
                for (thread, &i) in step.iter().enumerate() {
                    let _ = senders[thread].send((i, gate.clone()));
                }
                for _ in step {
                    let _ = finished.recv();
                }
            }
            drop(senders);
        });
    }
    let wall_ms = creating.elapsed().as_millis();
    let process_during = process_cpu_us() - process_before;
    // What the process goes on doing with nothing asked of it.
    std::thread::sleep(Duration::from_millis(args.settle_ms));
    let process_settle = process_cpu_us() - process_before - process_during;
    stop.store(true, Relaxed);
    let _ = sampler.join();

    let mut rows = rows.into_inner().unwrap_or_else(|e| e.into_inner());
    rows.sort_by_key(|(i, _)| *i);
    let mut out = std::io::BufWriter::new(std::fs::File::create(&args.out)?);
    writeln!(out, "# program\t{}", std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default())?;
    writeln!(out, "# device\t{adapter}")?;
    writeln!(
        out,
        "# workers\t{}\tkeep\t{}\tblob\t{}\tdriver_cache_off\t{}\tdynamic_bias\t{}\twave\t{}\tview_null_slot\t{}",
        args.workers,
        args.keep,
        !args.no_blob,
        args.no_driver_cache,
        args.dynamic_bias && caps.dynamic_bias,
        args.wave,
        args.view_null_slot
    )?;
    writeln!(
        out,
        "# background\tmode\t{}\tLARP_BACKGROUND_CORES\t{}",
        args.background_mode.map_or("unset".to_owned(), |m| m.to_string()),
        std::env::var("LARP_BACKGROUND_CORES").unwrap_or_else(|_| "unset".to_owned())
    )?;
    writeln!(out, "# caps\tmesh\t{}\tdepth_bounds\t{}\tdynamic_depth_bias\t{}", caps.mesh, caps.depth_bounds, caps.dynamic_bias)?;
    writeln!(out, "# cycles_per_us\t{per_us:.1}")?;
    writeln!(
        out,
        "# totals\tcreations_wall_ms\t{wall_ms}\tprocess_cpu_ms_during\t{}\tprocess_cpu_ms_in_settle\t{}\tsettle_ms\t{}\tdevice_ms\t{device_ms}",
        process_during / 1000,
        process_settle / 1000,
        args.settle_ms
    )?;
    writeln!(
        out,
        "seq\tstep\tthread\trecord\tkey\tlabel\tchanges\tkind\tstatus\tname\tstart_us\tprep_us\tcreate_us\tblob_us\trelease_us\tthread_cpu_us\tprocess_cpu_us\tblob_len\tblob_hash\tin_flight\tshaders\tdxil_bytes\tthread_cycles\tprocess_cycles"
    )?;
    let (mut ok, mut sum_us) = (0u64, 0u64);
    for (i, row) in &mut rows {
        row.seq = *i;
        let item = &items[*i];
        if row.status.starts_with("ok") {
            ok += 1;
            sum_us += row.create_us;
        }
        let shaders: Vec<String> = item.stages.iter().map(|(_, _, stage, hash)| format!("{stage}:{hash}")).collect();
        let bytes: Vec<String> = item.stages.iter().map(|(t, ..)| t.dxil.len().to_string()).collect();
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            row.seq,
            item.entry.step,
            row.thread,
            item.entry.index,
            item.entry.key,
            item.entry.label,
            item.entry.changes,
            item.kind.text(),
            row.status,
            row.name,
            row.start_us,
            row.prep_us,
            row.create_us,
            row.blob_us,
            row.release_us,
            row.thread_cpu_us,
            row.process_cpu_us,
            row.blob_len,
            row.blob_hash,
            row.in_flight,
            shaders.join(","),
            bytes.join(","),
            row.thread_cycles,
            row.process_cycles
        )?;
    }
    out.flush()?;
    println!(
        "created {ok} of {} in {wall_ms} ms of wall time ({} ms in the creation calls); the process's CPU: {} ms during, {} ms in the {} ms after",
        rows.len(),
        sum_us / 1000,
        process_during / 1000,
        process_settle / 1000,
        args.settle_ms
    );
    drop(kept);
    Ok(())
}
