//! `LARP_EMULATE_CARD_BALLAST_MB=<n>|auto` (a test switch, off by default):
//! a large card made to behave as a small one for real.
//!
//! `LARP_EMULATE_CARD_MB` only lowers the budget the layer goes by: the
//! card's memory stays a 16 GB card's, nothing is ever moved out to the PC's
//! memory, so the frame times are not an 8 GB card's. Here n MB of the
//! card's own memory are taken at the device's start in committed buffers
//! of 256 MB at the highest residency priority and held to the end, so the
//! system has that much less to place the title's and the layer's memory
//! in, and moves the rest out (to the PC's memory) as it would on the small
//! card. `auto`: the system's budget at the start less `LARP_EMULATE_CARD_MB`
//! (`LARP_EMULATE_CARD_MB=6311 LARP_EMULATE_CARD_BALLAST_MB=auto`: an RTX 5050
//! laptop's budget). The system's figures the layer reads (`Host::
//! video_memory`, `Host::video_memory_groups`) have the ballast taken off
//! the card's budget and use, as another program's memory would be.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;

const CHUNK: u64 = 256 << 20;

/// Bytes held by the ballast (0: none).
static BYTES: AtomicU64 = AtomicU64::new(0);
/// The ballast's buffers, held to the end of the process.
static HELD: Mutex<Vec<ID3D12Resource>> = Mutex::new(Vec::new());

/// Bytes the ballast holds on the card (0 without the switch).
pub(crate) fn bytes() -> u64 {
    BYTES.load(Relaxed)
}

/// `v` (the system's budget or use of the card's own memory) with the
/// ballast taken off.
pub(crate) fn less(v: u64) -> u64 {
    v.saturating_sub(bytes())
}

fn local_budget(device: &ID3D12Device) -> Option<(u64, u64)> {
    // SAFETY: plain queries on live objects.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter3 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()?;
        Some((info.Budget, info.CurrentUsage))
    }
}

/// Takes the ballast where the switch asks for one; once, at the device's start.
pub(crate) fn make(device: &ID3D12Device) {
    let Ok(v) = std::env::var("LARP_EMULATE_CARD_BALLAST_MB") else {
        return;
    };
    let v = v.trim();
    let start = local_budget(device);
    let want_mb = if v.eq_ignore_ascii_case("auto") {
        let target = std::env::var("LARP_EMULATE_CARD_MB").ok().and_then(|t| t.trim().parse::<u64>().ok());
        match (target, start) {
            (Some(t), Some((budget, _))) => (budget >> 20).saturating_sub(t),
            _ => {
                tracing::warn!(
                    "card memory: LARP_EMULATE_CARD_BALLAST_MB=auto needs LARP_EMULATE_CARD_MB and the system's \
                     budget: no ballast"
                );
                return;
            }
        }
    } else {
        v.parse::<u64>().unwrap_or(0)
    };
    let chunks = (want_mb << 20) / CHUNK;
    if chunks == 0 {
        return;
    }
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: CHUNK,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        Alignment: 0,
    };
    let device1: Option<ID3D12Device1> = windows::core::Interface::cast(device).ok();
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    for _ in 0..chunks {
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions; the out pointer is ours.
        let made = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)
        };
        let Some(r) = made.ok().and(r) else {
            break;
        };
        if let (Some(d1), Ok(p)) = (&device1, windows::core::Interface::cast::<ID3D12Pageable>(&r)) {
            let objects = [Some(p)];
            let priorities = [D3D12_RESIDENCY_PRIORITY_MAXIMUM];
            // SAFETY: one live pageable and its priority.
            let _ = unsafe { d1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) };
        }
        held.push(r);
    }
    let bytes = held.len() as u64 * CHUNK;
    BYTES.store(bytes, Relaxed);
    let after = local_budget(device);
    tracing::warn!(
        "card memory: LARP_EMULATE_CARD_BALLAST_MB={v}: {} MB of the card's own memory held at the highest residency \
         priority (a test of a smaller card: the system moves what does not fit to the PC's memory); the system's \
         budget and use before {:?} MB, after {:?} MB; the layer reads both less the ballast",
        bytes >> 20,
        start.map(|(b, u)| (b >> 20, u >> 20)),
        after.map(|(b, u)| (b >> 20, u >> 20)),
    );
}
