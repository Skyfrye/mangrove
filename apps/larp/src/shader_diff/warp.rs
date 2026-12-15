//! The WARP device (D3D12's software rasterizer on the CPU), and nothing else: this tool
//! never opens the real graphics card, so a translation that loops forever or faults cannot
//! hang the GPU or the screen. A program that runs too long ends its worker process instead.

use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use larp_shader::emit::host::Host;

pub struct Warp {
    /// The host wrapper the translator's own checks use (root signatures, pipelines).
    pub host: Host,
    pub queue: ID3D12CommandQueue,
    pub caps: Caps,
}

#[derive(Debug, Clone, Default)]
pub struct Caps {
    pub adapter: String,
    pub vendor: u32,
    pub software: bool,
    pub shader_model: u32,
    pub wave_ops: bool,
    pub wave_min: u32,
    pub wave_max: u32,
    pub int64: bool,
    pub resource_binding_tier: i32,
    pub typed_uav_load_additional: bool,
    pub atomic_int64_typed: bool,
    pub atomic_int64_group_shared: bool,
    pub mesh_shaders: bool,
    pub native_16bit: bool,
    pub shader_float16: bool,
    pub raytracing_tier: i32,
}

impl std::fmt::Display for Caps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "adapter: {} (vendor {:#x}, software: {})", self.adapter, self.vendor, self.software)?;
        writeln!(f, "shader model: {:#x}", self.shader_model)?;
        writeln!(f, "wave ops: {}, lane counts {}..{}", self.wave_ops, self.wave_min, self.wave_max)?;
        writeln!(f, "int64 shader ops: {}, atomic int64 on typed: {}, on groupshared: {}", self.int64, self.atomic_int64_typed, self.atomic_int64_group_shared)?;
        writeln!(f, "resource binding tier: {}", self.resource_binding_tier)?;
        writeln!(f, "typed UAV load of additional formats: {}", self.typed_uav_load_additional)?;
        writeln!(f, "native 16-bit ops: {}, float16 shader ops: {}", self.native_16bit, self.shader_float16)?;
        writeln!(f, "mesh shaders: {}, raytracing tier: {}", self.mesh_shaders, self.raytracing_tier)
    }
}

fn err(e: windows::core::Error) -> String {
    format!("{} ({:#x})", e.message(), e.code().0)
}

unsafe fn feature<T>(device: &ID3D12Device, f: D3D12_FEATURE, data: &mut T) -> bool {
    // SAFETY: `data` is the feature's structure and its size is passed with it.
    unsafe { device.CheckFeatureSupport(f, (data as *mut T).cast(), size_of::<T>() as u32).is_ok() }
}

impl Warp {
    /// The WARP adapter's device. Fails, rather than falling back to the card, if WARP is not
    /// what the device turns out to be.
    pub fn new() -> Result<Warp, String> {
        Self::open(false)
    }

    /// The machine's real graphics card, for the one kind of run the coordinator allowed: tiny
    /// straight-line known-answer kernels (`shader-diff known --card`).
    pub fn new_card() -> Result<Warp, String> {
        Self::open(true)
    }

    fn open(card: bool) -> Result<Warp, String> {
        // SAFETY: plain DXGI/D3D12 calls with valid out pointers.
        unsafe {
            if std::env::var_os("SHADER_DIFF_LAYER").is_some() {
                let mut dbg: Option<ID3D12Debug> = None;
                match D3D12GetDebugInterface(&mut dbg) {
                    Ok(()) => {
                        if let Some(d) = dbg {
                            d.EnableDebugLayer();
                            eprintln!("debug layer on");
                        }
                    }
                    Err(e) => eprintln!("no debug layer: {}", err(e)),
                }
            }
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
            let adapter: IDXGIAdapter = if card {
                // the first hardware adapter (the discrete card is listed first)
                let mut found: Option<IDXGIAdapter> = None;
                let mut i = 0;
                while let Ok(a) = factory.EnumAdapters1(i) {
                    i += 1;
                    let d = a.GetDesc1().map_err(err)?;
                    if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 && d.VendorId != 0x1414 {
                        found = Some(a.cast().map_err(err)?);
                        break;
                    }
                }
                found.ok_or("no hardware adapter")?
            } else {
                factory.EnumWarpAdapter().map_err(err)?
            };
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            let device = device.ok_or("no device")?;
            let mut caps = Caps::default();
            let luid = device.GetAdapterLuid();
            let a1: IDXGIAdapter1 = factory.EnumAdapterByLuid(luid).map_err(err)?;
            let desc = a1.GetDesc1().map_err(err)?;
            caps.adapter = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_owned();
            caps.vendor = desc.VendorId;
            caps.software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c);
            if card && caps.software {
                return Err("the card request landed on a software adapter".into());
            }
            if !card && !caps.software {
                return Err(format!("the device is not the software adapter ({}): refusing to run", caps.adapter));
            }
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_9 };
            if !feature(&device, D3D12_FEATURE_SHADER_MODEL, &mut sm) {
                sm.HighestShaderModel = D3D_SHADER_MODEL_6_6;
                if !feature(&device, D3D12_FEATURE_SHADER_MODEL, &mut sm) {
                    return Err("WARP reports no shader model 6.6".into());
                }
            }
            caps.shader_model = sm.HighestShaderModel.0 as u32;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!("WARP supports shader model {:#x} only", sm.HighestShaderModel.0));
            }
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
            if feature(&device, D3D12_FEATURE_D3D12_OPTIONS, &mut o) {
                caps.resource_binding_tier = o.ResourceBindingTier.0;
                caps.typed_uav_load_additional = o.TypedUAVLoadAdditionalFormats.as_bool();
            }
            let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            if feature(&device, D3D12_FEATURE_D3D12_OPTIONS1, &mut o1) {
                caps.wave_ops = o1.WaveOps.as_bool();
                caps.wave_min = o1.WaveLaneCountMin;
                caps.wave_max = o1.WaveLaneCountMax;
                caps.int64 = o1.Int64ShaderOps.as_bool();
            }
            let mut o4 = D3D12_FEATURE_DATA_D3D12_OPTIONS4::default();
            if feature(&device, D3D12_FEATURE_D3D12_OPTIONS4, &mut o4) {
                caps.native_16bit = o4.Native16BitShaderOpsSupported.as_bool();
            }
            let mut o9 = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
            if feature(&device, D3D12_FEATURE_D3D12_OPTIONS9, &mut o9) {
                caps.atomic_int64_typed = o9.AtomicInt64OnTypedResourceSupported.as_bool();
                caps.atomic_int64_group_shared = o9.AtomicInt64OnGroupSharedSupported.as_bool();
            }
            let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            if feature(&device, D3D12_FEATURE_D3D12_OPTIONS7, &mut o7) {
                caps.mesh_shaders = o7.MeshShaderTier.0 > 0;
            }
            let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
            if feature(&device, D3D12_FEATURE_D3D12_OPTIONS5, &mut o5) {
                caps.raytracing_tier = o5.RaytracingTier.0;
            }
            let mut o_f16 = D3D12_FEATURE_DATA_D3D12_OPTIONS4::default();
            let _ = feature(&device, D3D12_FEATURE_D3D12_OPTIONS4, &mut o_f16);
            caps.shader_float16 = caps.native_16bit;
            let qd = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&qd).map_err(err)?;
            Ok(Warp { host: Host { device }, queue, caps })
        }
    }

    /// The debug layer's messages so far (`SHADER_DIFF_LAYER=1`).
    pub fn messages(&self) -> String {
        let Ok(q) = self.host.device.cast::<ID3D12InfoQueue>() else { return String::new() };
        let mut text = String::new();
        // SAFETY: each message is read into a buffer of the size the queue asks for.
        unsafe {
            for i in 0..q.GetNumStoredMessages().min(8) {
                let mut len = 0usize;
                let _ = q.GetMessage(i, None, &mut len);
                let mut buf = vec![0u64; len.div_ceil(8)];
                let m = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if q.GetMessage(i, Some(m), &mut len).is_ok() {
                    let m = &*m;
                    let b = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    text.push_str(&String::from_utf8_lossy(b));
                    text.push_str(" | ");
                }
            }
        }
        text
    }

    pub fn device(&self) -> &ID3D12Device {
        &self.host.device
    }
}

/// A committed buffer. `heap`: UPLOAD (mapped, read states), DEFAULT (UAV capable) or READBACK.
pub fn buffer(device: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE) -> Result<ID3D12Resource, String> {
    let props = D3D12_HEAP_PROPERTIES { Type: heap, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(16).next_multiple_of(16),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if heap == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let state = match heap {
        D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
        _ => D3D12_RESOURCE_STATE_COPY_DEST,
    };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: descriptors are initialized and the output pointer is valid.
    unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out) }.map_err(err)?;
    out.ok_or_else(|| "no resource".to_owned())
}

/// Writes `bytes` into an upload buffer.
pub fn fill(resource: &ID3D12Resource, bytes: &[u8]) -> Result<(), String> {
    // SAFETY: an upload buffer of at least `bytes.len()` bytes, mapped for the copy only.
    unsafe {
        let mut p = std::ptr::null_mut();
        resource.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut p)).map_err(err)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
        resource.Unmap(0, None);
    }
    Ok(())
}

/// Reads `len` bytes of a readback buffer.
pub fn read(resource: &ID3D12Resource, len: usize) -> Result<Vec<u8>, String> {
    // SAFETY: a readback buffer of at least `len` bytes, mapped for the read only.
    unsafe {
        let mut p = std::ptr::null_mut();
        resource.Map(0, Some(&D3D12_RANGE { Begin: 0, End: len }), Some(&mut p)).map_err(err)?;
        let out = std::slice::from_raw_parts(p.cast::<u8>(), len).to_vec();
        resource.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        Ok(out)
    }
}

pub fn transition(list: &ID3D12GraphicsCommandList, r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
    use std::mem::ManuallyDrop;
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: the barrier borrows the resource, which the caller keeps alive.
                pResource: ManuallyDrop::new(unsafe { std::mem::transmute_copy(r) }),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
        ..Default::default()
    };
    // SAFETY: the resource is live and in the stated state.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

pub fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }) },
        ..Default::default()
    };
    // SAFETY: a global UAV barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

pub fn gpu_va(r: &ID3D12Resource) -> u64 {
    // SAFETY: a plain query on a live buffer.
    unsafe { r.GetGPUVirtualAddress() }
}

pub fn dev_err(e: windows::core::Error) -> String {
    err(e)
}

/// Runs a closed command list and waits (up to `seconds`) for it. `Err` names a timeout or a
/// removed device.
pub fn execute(warp: &Warp, list: &ID3D12GraphicsCommandList, seconds: u64) -> Result<(), String> {
    use std::time::{Duration, Instant};
    // SAFETY: the list is closed and every resource it names stays live through the wait.
    unsafe {
        let fence: ID3D12Fence = warp.device().CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        warp.queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
        warp.queue.Signal(&fence, 1).map_err(err)?;
        let limit = Instant::now() + Duration::from_secs(seconds);
        while fence.GetCompletedValue() == 0 {
            if Instant::now() > limit {
                return Err("timeout".to_owned());
            }
            if let Err(e) = warp.device().GetDeviceRemovedReason() {
                return Err(format!("device removed: {}", err(e)));
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        warp.device().GetDeviceRemovedReason().map_err(|e| format!("device removed: {}", err(e)))
    }
}
