//! `larp swapprobe`: what a swap chain's making takes of the card's memory
//! on this PC, outside the game (a device, a queue, a window and swap
//! chains of a few kinds, the system's figures printed around each step).
//! The game's census (`LARP_PIECES_CENSUS=1`) showed 630 MB of the card
//! taken inside `CreateSwapChainForHwnd`; this tells the driver's share
//! from the layer's.

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

fn figures(adapter: &IDXGIAdapter3) -> (u64, u64) {
    let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: plain queries into our structures.
    unsafe {
        let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own);
        let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared);
    }
    (own.CurrentUsage >> 20, shared.CurrentUsage >> 20)
}

/// The command: 0 when it ran.
pub fn command() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(e) => {
            println!("swapprobe: failed: {e}");
            1
        }
    }
}

fn run() -> windows::core::Result<()> {
    let Some(adapter1) = crate::host::fastest_adapter() else {
        println!("swapprobe: no adapter");
        return Ok(());
    };
    let adapter: IDXGIAdapter3 = adapter1.cast()?;
    let say = |what: &str| {
        let (own, shared) = figures(&adapter);
        println!("swapprobe: {what}: the card's own in use {own} MB, the PC's shared {shared} MB");
    };
    say("at the start");
    if std::env::var_os("PROBE_DRED").is_some() {
        let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
        // SAFETY: plain query before the device is made.
        unsafe {
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_OFF);
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                println!("swapprobe: DRED page faults on");
            }
        }
    }
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation.
    unsafe { D3D12CreateDevice(&adapter1, D3D_FEATURE_LEVEL_12_0, &mut device)? };
    let device = device.ok_or_else(windows::core::Error::empty)?;
    say("device made");
    // SAFETY: plain creation.
    let queue: ID3D12CommandQueue = unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?
    };
    say("queue made");
    pipelines(&device, &say);
    let hwnd = crate::host::window(1920, 1080)?;
    say("window made");
    // SAFETY: plain creation.
    let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))? };
    say("factory made");
    let kinds: [(&str, u32, u32, u32, DXGI_FORMAT, u32); 6] = [
        ("1920x1080 RGBA8, 3 buffers, tearing", 1920, 1080, 3, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32),
        ("again the same", 1920, 1080, 3, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32),
        ("1920x1080 RGBA8, 2 buffers, no flags", 1920, 1080, 2, DXGI_FORMAT_R8G8B8A8_UNORM, 0),
        ("1280x720 RGBA8, 3 buffers, tearing", 1280, 720, 3, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32),
        ("3840x2160 RGBA8, 3 buffers, tearing", 3840, 2160, 3, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32),
        ("1920x1080 RGB10A2, 3 buffers, tearing", 1920, 1080, 3, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32),
    ];
    for (name, width, height, buffers, format, flags) in kinds {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: buffers,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Flags: flags,
            ..Default::default()
        };
        say(&format!("before a swap chain {name}"));
        // SAFETY: plain creation for our window.
        let chain = unsafe { factory.CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None)? };
        say(&format!("after a swap chain {name}"));
        // SAFETY: our swap chain.
        let presented = unsafe { chain.Present(0, DXGI_PRESENT(0)) };
        std::thread::sleep(std::time::Duration::from_millis(300));
        say(&format!("after its first present ({presented:?})"));
        // PROBE_HOLD=<s>: held that long after the first swap chain's first
        // present, for a look at the process from outside (its modules).
        if let Some(secs) = std::env::var("PROBE_HOLD").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
            println!("swapprobe: holding {secs} s");
            std::thread::sleep(std::time::Duration::from_secs(secs));
            // SAFETY: an env change in a single-threaded probe, once.
            unsafe { std::env::remove_var("PROBE_HOLD") };
        }
        drop(chain);
        std::thread::sleep(std::time::Duration::from_millis(500));
        say("after it was let go");
    }
    Ok(())
}

/// Compute pipelines of a program each (a constant apart; `PROBE_PIPELINES`
/// of them, 200 by default; `PROBE_UNROLL` steps of arithmetic unrolled in
/// each, 1 by default, for larger programs), with the figures at 1, 10, 100,
/// 1,000, 5,000, 10,000 and the last.
fn pipelines(device: &ID3D12Device, say: &dyn Fn(&str)) {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 1 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        ..Default::default()
    };
    let mut blob: Option<ID3DBlob> = None;
    // SAFETY: plain serialization of our description.
    let root: ID3D12RootSignature = unsafe {
        if D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).is_err() {
            println!("swapprobe: no root signature");
            return;
        }
        let Some(blob) = blob else { return };
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        match device.CreateRootSignature(0, bytes) {
            Ok(r) => r,
            Err(e) => {
                println!("swapprobe: no root signature: {e}");
                return;
            }
        }
    };
    let count: u32 = std::env::var("PROBE_PIPELINES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(200);
    let unroll: u32 = std::env::var("PROBE_UNROLL").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1);
    let started = std::time::Instant::now();
    let mut code_bytes = 0usize;
    for n in 1..=count {
        let source = format!(
            "cbuffer C : register(b0) {{ uint k; }}; RWByteAddressBuffer o : register(u0);
             [numthreads(64, 1, 1)] void main(uint i : SV_DispatchThreadID) {{ uint v = i * k + {n}u;
             [unroll] for (uint j = 0; j < {unroll}u; j++) {{ v = v * 1664525u + 1013904223u + o.Load((v & 1023u) * 4); }}
             o.Store(i * 4, v); }}"
        );
        let mut code: Option<ID3DBlob> = None;
        // SAFETY: our source; out pointers ours.
        let compiled = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                windows::core::PCSTR::null(),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
                0,
                0,
                &mut code,
                None,
            )
        };
        let Some(code) = code.filter(|_| compiled.is_ok()) else {
            println!("swapprobe: the program did not compile");
            return;
        };
        // SAFETY: a live blob.
        code_bytes += unsafe { code.GetBufferSize() };
        let pso = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                // SAFETY: the blob lives through the call.
                pShaderBytecode: unsafe { code.GetBufferPointer() },
                BytecodeLength: unsafe { code.GetBufferSize() },
            },
            ..Default::default()
        };
        // SAFETY: plain creation; the pipeline is kept (leaked) as the game keeps its pipelines.
        let made: windows::core::Result<ID3D12PipelineState> = unsafe { device.CreateComputePipelineState(&pso) };
        match made {
            Ok(p) => std::mem::forget(p),
            Err(e) => {
                println!("swapprobe: pipeline {n} refused: {e}");
                return;
            }
        }
        if [1, 10, 100, 1000, 5000, 10000].contains(&n) || n == count {
            say(&format!(
                "after {n} compute pipelines ({} KB of bytecode, {:.1} s)",
                code_bytes >> 10,
                started.elapsed().as_secs_f64()
            ));
        }
    }
}
