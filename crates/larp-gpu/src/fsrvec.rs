//! `LARP_FSR_FG_STILL_VECTORS=1` (off unless set): the motion vectors
//! FSR's frame generation is given are held at zero where a colour stands
//! still on the screen while the surface under it moves.
//!
//! FSR 3.1's frame generation moves each pixel of the title's two frames
//! along the title's motion vectors to the time between them. The vectors
//! are right (`LARP_FG_VECTORS_CHECK`: still surfaces 0.01 to 0.04 px from
//! the camera's motion of 5 to 30 px), but a vector is the surface's motion,
//! and what lies on a surface without moving with it goes along with it: the
//! shadow of the player's vehicle stays where it is on the screen while the
//! road under it moves, and every generated picture smears and streaks the
//! shadow's edges (12-19, fsd-a: with the vectors given at scale zero the
//! edges stay clean and the road blurs instead). FSR 3.1's frame generation
//! takes no mask, only depth, vectors and the camera, so the vectors it is
//! given are what can be changed.
//!
//! The pass ([`record`]) runs on [`crate::dlssfg`]'s list before FSR's
//! preparation, over our copy of the frame's vectors, and writes the vectors
//! FSR is given into a texture of ours. At each vector, A (the title's frame
//! before, a copy of ours made at the end of the last pass) and B (this
//! frame) are compared in a neighbourhood, nine luminance taps two pixels
//! apart: unmoved (B against A at the same place) and moved (B against A
//! where the vector says the surface was). Where moving is clearly worse,
//! the moved difference more than twice the unmoved and more than [`MARGIN`]
//! over it, the vector is held at zero (in full from twice the margin, in
//! part between): FSR then keeps that colour where it is, as both frames
//! have it. Elsewhere, and for vectors under half a pixel, the vector is
//! FSR's as before. A surface that moves with its vector (the road, its
//! grain inside the shadow, a pole across the sky) matches better moved and
//! keeps its vector; noise and shimmer change both differences alike and do
//! not reach the margin.
//!
//! What the test finds is a scatter of vectors along such an edge, and
//! vectors held one by one tore the shadow's edge into crisp fragments
//! (12-19 fsv-c: the smear gone, fragments instead). So the test writes how
//! much each vector is to be held into a mask of ours, and the mask is
//! spread before the vectors are scaled by it: two more passes, across and
//! down, take the most of it within [`RADIUS`] vectors, falling off with the
//! distance (a cone), so that a band along the edge is held as one, its
//! sides easing back into the vectors' motion. The vectors FSR is given are
//! the title's times one less the spread mask.
//!
//! Each pass counts the vectors held in full and takes the card's time at
//! its start and end; both are read back some frames later and said every
//! [`SAID_EVERY`] passes (share of vectors held per frame, mean and most;
//! the card's time of the pass, mean and most). With a reset, or without the
//! title's frame just before, the vectors go to FSR as they are. FSR's path
//! only: Streamline's DLSS-G takes the title's vectors itself.
//!
//! With `LARP_FSR_FG_DIAG` set, the word `off` in its file turns the pass
//! off while it is there (A is still kept), for side-by-side pictures in
//! one run.
//!
//! Compiled by `D3DCompile` at the first pass (`crate::host::compile`,
//! cs_5_1). A failure (the compiler, the host's objects, a format the host
//! cannot sample or store) is said once and gives the pass up for the run:
//! FSR is given the title's vectors.

use std::any::Any;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

/// Vectors a group covers, each way.
const GROUP: u32 = 8;

/// Views in our heap, used as a ring of frames of [`SLOT`] views each (four
/// for each of the three passes), which last until their list has run.
const VIEWS: u32 = 192;
const SLOT: u32 = 12;

/// Passes whose count and times are read back, in turn: a pass's are read
/// when its place comes round again, long after its list has run.
const RING: u32 = 16;
/// Bytes of the read-back buffer per pass: the count's running total (4,
/// then 4 unused) and the two timestamps (8 each).
const STRIDE: u64 = 32;

/// How much the moved difference must be over twice the unmoved (a mean
/// over the nine taps, in the picture's values: their square roots for a
/// floating-point picture) for a vector to be held at all; held in full
/// from twice it.
const MARGIN: f32 = 8.0 / 255.0;
/// Vectors shorter than this (in pixels of the vectors) are left as they are.
const SMALL: f32 = 0.5;
/// How far the mask is spread, in vectors each way (its cone falls to zero
/// one past it).
const RADIUS: f32 = 12.0;

/// How often the counts and times are said, in passes.
const SAID_EVERY: u64 = 600;

/// The rest state of our textures, and of the title's picture and our copy
/// of its vectors when the pass is recorded: a shader's read outside the
/// pixel stage.
const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

static GIVEN_UP: OnceLock<String> = OnceLock::new();
/// Passes recorded, and frames without one (a reset, no frame just before,
/// or the pass turned off by the diagnostic file), since the start.
static PASSES: AtomicU64 = AtomicU64::new(0);
static WAITED: AtomicU64 = AtomicU64::new(0);

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!(
            "FSR frame generation still vectors (LARP_FSR_FG_STILL_VECTORS): given up for the run; FSR is given the \
             title's vectors: {why}"
        );
    }
}

/// `LARP_FSR_FG_STILL_VECTORS`: `1` or `on` runs the pass; anything else,
/// or unset, does not.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_FSR_FG_STILL_VECTORS").is_ok_and(|v| matches!(v.trim(), "1" | "on"));
        tracing::info!(
            on,
            "FSR frame generation still vectors (LARP_FSR_FG_STILL_VECTORS, off unless set): where a colour stands \
             still on the screen while the surface under it moves (a vehicle's shadow on the road), FSR is given no \
             motion there"
        );
        on
    })
}

/// The shader's constants in their order (read by the shader alone, from
/// the bytes).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Constants {
    vsize: [f32; 2],
    vinv: [f32; 2],
    pinv: [f32; 2],
    scale: [f32; 2],
    margin: f32,
    small: f32,
    roots: u32,
    radius: f32,
}

const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;
const _: () = assert!(CONSTANTS == 12);

/// The test: how much each vector is to be held, into the mask.
const SOURCE: &str = r#"
Texture2D<float4> A : register(t0);
Texture2D<float4> B : register(t1);
Texture2D<float2> V : register(t2);
RWTexture2D<float> M : register(u0);
SamplerState L : register(s0);
cbuffer C : register(b0)
{
    float2 vsize;
    float2 vinv;
    float2 pinv;
    float2 scale;
    float margin;
    float small;
    uint roots;
    float radius;
};

float lum(float3 c)
{
    float y = max(dot(c, float3(0.299, 0.587, 0.114)), 0.0);
    return roots != 0u ? sqrt(y) : y;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x < (uint)vsize.x && id.y < (uint)vsize.y)
    {
        float2 v = V.Load(int3(id.xy, 0));
        // In pixels of the vectors, toward the frame before; then in parts of the screen.
        float2 px = v * scale;
        float2 m = px * vinv;
        float2 uv = (float2(id.xy) + 0.5) * vinv;
        float w = 0.0;
        [branch] if (all(isfinite(px)) && dot(px, px) > small * small)
        {
            float e0 = 0.0;
            float e1 = 0.0;
            [unroll] for (int j = -1; j <= 1; j++)
            {
                [unroll] for (int i = -1; i <= 1; i++)
                {
                    float2 o = float2(i, j) * 2.0 * pinv;
                    float b = lum(B.SampleLevel(L, uv + o, 0.0).rgb);
                    e0 += abs(b - lum(A.SampleLevel(L, uv + o, 0.0).rgb));
                    e1 += abs(b - lum(A.SampleLevel(L, uv + o + m, 0.0).rgb));
                }
            }
            e0 *= 1.0 / 9.0;
            e1 *= 1.0 / 9.0;
            w = saturate((e1 - 2.0 * e0 - margin) / margin);
        }
        M[id.xy] = w;
    }
}
"#;

/// The spread across: the most of the mask within the radius, falling off
/// with the distance.
const ACROSS: &str = r#"
Texture2D<float> S : register(t0);
RWTexture2D<float> D : register(u0);
cbuffer C : register(b0)
{
    float2 vsize;
    float2 vinv;
    float2 pinv;
    float2 scale;
    float margin;
    float small;
    uint roots;
    float radius;
};

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= (uint)vsize.x || id.y >= (uint)vsize.y)
        return;
    int r = (int)radius;
    int last = (int)vsize.x - 1;
    float m = 0.0;
    for (int k = -r; k <= r; k++)
    {
        int x = clamp((int)id.x + k, 0, last);
        m = max(m, S.Load(int3(x, id.y, 0)) * (1.0 - abs((float)k) / (radius + 1.0)));
    }
    D[id.xy] = m;
}
"#;

/// The spread down, likewise; then the vectors FSR is given, scaled by one
/// less the spread mask, and the count of those held in full.
const DOWN: &str = r#"
Texture2D<float> S : register(t0);
Texture2D<float2> V : register(t1);
RWTexture2D<float2> O : register(u0);
RWByteAddressBuffer N : register(u1);
cbuffer C : register(b0)
{
    float2 vsize;
    float2 vinv;
    float2 pinv;
    float2 scale;
    float margin;
    float small;
    uint roots;
    float radius;
};

groupshared uint held;

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex)
{
    if (gi == 0u)
        held = 0u;
    GroupMemoryBarrierWithGroupSync();
    if (id.x < (uint)vsize.x && id.y < (uint)vsize.y)
    {
        int r = (int)radius;
        int last = (int)vsize.y - 1;
        float m = 0.0;
        for (int k = -r; k <= r; k++)
        {
            int y = clamp((int)id.y + k, 0, last);
            m = max(m, S.Load(int3(id.x, y, 0)) * (1.0 - abs((float)k) / (radius + 1.0)));
        }
        O[id.xy] = V.Load(int3(id.xy, 0)) * (1.0 - saturate(m));
        if (m >= 0.999)
            InterlockedAdd(held, 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0u && held != 0u)
        N.InterlockedAdd(0, held);
}
"#;

/// Our textures: the title's frame before (A), like its pictures; the
/// vectors FSR is given, like our copy of the title's; the mask and its
/// spread across, of the vectors' size; what they were made for; and the
/// title's frame A is of (0: none).
struct Held {
    before: ID3D12Resource,
    out: ID3D12Resource,
    mask: ID3D12Resource,
    across: ID3D12Resource,
    made_for: (u64, u32, DXGI_FORMAT),
    vmade_for: (u64, u32, DXGI_FORMAT),
    frame: u64,
}

/// What was read back so far and is still to be said.
#[derive(Default)]
struct Tally {
    /// For each place of the ring: the pass recorded there (0: none yet)
    /// and the vectors it went over.
    pass: [u64; RING as usize],
    vectors: [u64; RING as usize],
    /// The last pass whose total was read, and that total.
    last: Option<(u64, u32)>,
    /// Since the last said: passes with a share, its sum and most; passes
    /// with a time, its sum and most (ms).
    shares: u64,
    share_sum: f64,
    share_most: f64,
    timed: u64,
    ms_sum: f64,
    ms_most: f64,
}

/// What the pass records with: the heap of its views, the root signature,
/// the three pipelines (made at the first pass, None if they could not be), the
/// count, the timestamps and their read-back, and our textures.
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipeline: OnceLock<Option<[ID3D12PipelineState; 3]>>,
    counter: ID3D12Resource,
    times: ID3D12QueryHeap,
    readback: ID3D12Resource,
    /// The read-back buffer, mapped for as long as the process lives.
    mapped: usize,
    held: Mutex<(Option<Held>, Tally)>,
}

// SAFETY: D3D12 objects are free-threaded; the mapped address is only read
// under `held`'s lock.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its heap, buffers or root signature ({e})"))).ok())
        .as_ref()
}

/// A buffer of `bytes` on a heap of `kind`, in `state`.
fn buffer(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    bytes: u64,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    let made = made.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &made);
    Ok(made)
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        // t0..t2, then u0; u1 (the count) as a root view.
        let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 3, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 3)];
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
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters, ranges and
        // sampler; the blob's bytes are used before it is dropped; plain
        // creation of heaps and buffers, and a map of a read-back buffer kept
        // for the process's life.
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
            let counter = buffer(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                256,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            )?;
            let readback = buffer(
                device,
                D3D12_HEAP_TYPE_READBACK,
                u64::from(RING) * STRIDE,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            let mut times: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: RING * 2, NodeMask: 0 },
                &mut times,
            )?;
            let times = times.ok_or_else(windows::core::Error::empty)?;
            let mut mapped = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut mapped))?;
            if mapped.is_null() {
                return Err(windows::core::Error::empty());
            }
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipeline: OnceLock::new(),
                counter,
                times,
                readback,
                mapped: mapped as usize,
                held: Mutex::new((None, Tally::default())),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device) -> Option<&[ID3D12PipelineState; 3]> {
        self.pipeline
            .get_or_init(|| {
                let made = [SOURCE, ACROSS, DOWN].map(|source| self.make(device, source));
                match made {
                    [Ok(test), Ok(across), Ok(down)] => Some([test, across, down]),
                    [a, b, c] => {
                        let e = [a.err(), b.err(), c.err()].into_iter().flatten().next();
                        give_up(format!("its pipelines ({e:?})"));
                        None
                    }
                }
            })
            .as_ref()
    }

    fn make(&self, device: &ID3D12Device, source: &str) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let code = crate::host::compile(source, s!("main"), s!("cs_5_1"))?;
        // SAFETY: the description points at the live code and root
        // signature through the call.
        unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
        }
    }

    /// The count's running total and the two timestamps of the pass last
    /// recorded at `place`.
    fn read(&self, place: u32) -> (u32, u64, u64) {
        let at = self.mapped + (u64::from(place) * STRIDE) as usize;
        // SAFETY: inside the mapped read-back buffer, which lives as long as
        // the process; values the card wrote long before (or zeros).
        unsafe {
            (
                (at as *const u32).read_unaligned(),
                ((at + 8) as *const u64).read_unaligned(),
                ((at + 16) as *const u64).read_unaligned(),
            )
        }
    }
}

/// A texture of ours like `desc` (one level), of `format` and with `flags`,
/// in [`REST`].
fn texture(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let made_desc = D3D12_RESOURCE_DESC {
        MipLevels: 1,
        Alignment: 0,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Format: format,
        Flags: flags,
        ..*desc
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    let result = unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &made_desc, REST, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(t)) => {
            crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &t);
            crate::residency::set_resource(device, &t, crate::residency::Priority::Critical);
            Some(t)
        }
        (result, _) => {
            give_up(format!("a texture of {}x{}, format {} ({result:?})", desc.Width, desc.Height, format.0));
            None
        }
    }
}

/// Whether shaders on the host can sample `format`.
fn sampled(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    support(device, format).is_some_and(|(one, _)| one & D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE.0 != 0)
}

/// Whether shaders on the host can store to `format` through a typed
/// unordered access view.
fn stored(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    support(device, format).is_some_and(|(one, two)| {
        one & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0 && two & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
    })
}

fn support(device: &ID3D12Device, format: DXGI_FORMAT) -> Option<(i32, i32)> {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok().then_some((support.Support1.0, support.Support2.0))
}

/// The format the motion vectors are read and written in: theirs, or the
/// float format of their typeless one; None for any other.
fn vectors_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R32G32_FLOAT => Some(format),
        DXGI_FORMAT_R16G16_TYPELESS => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS => Some(DXGI_FORMAT_R32G32_FLOAT),
        _ => None,
    }
}

/// Whether a picture of `format` holds floating-point values (scene or
/// scRGB), whose luminance the pass compares by square roots.
fn floating(format: DXGI_FORMAT) -> bool {
    matches!(format, DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R11G11B10_FLOAT | DXGI_FORMAT_R32G32B32A32_FLOAT)
}

/// The first subresource of `texture`, as a copy's location.
fn location(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    }
}

/// What one pass gives: the vectors FSR is to be given instead of the
/// title's (in [`REST`]), if the pass ran; and what the list names of ours,
/// to keep until it has run.
pub(crate) struct Recorded {
    pub vectors: Option<ID3D12Resource>,
    pub keep: Box<dyn Any + Send>,
}

/// Before FSR's preparation of the frame whose picture is `kept` (the
/// title's frame `title_frame`, in [`REST`]), with `vectors` (our copy of
/// the frame's motion vectors, of which `vectors_size` is used, in [`REST`])
/// times `vectors_scale` in pixels of the vectors: the pass where A, the
/// title's frame just before, is held, there is no `reset` and the
/// diagnostic file does not turn it off; then `kept` is held as the next
/// frame's A. `frequency`: the graphics queue's timestamp frequency. Every
/// texture is left in the state it came in. None when the switch is off or
/// the pass is given up.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    kept: &ID3D12Resource,
    vectors: &ID3D12Resource,
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    reset: bool,
    title_frame: u64,
    frequency: Option<u64>,
) -> Option<Recorded> {
    if !on() || GIVEN_UP.get().is_some() {
        return None;
    }
    let pass = pass(device)?;
    let [test, spread_across, spread_down] = pass.pipeline(device)?;
    // SAFETY: live resources.
    let (desc, vdesc) = unsafe { (kept.GetDesc(), vectors.GetDesc()) };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || vdesc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        give_up("the picture or the vectors are not two-dimensional textures".to_owned());
        return None;
    }
    if !sampled(device, desc.Format) {
        give_up(format!("the pictures' format {} cannot be sampled by shaders on this host", desc.Format.0));
        return None;
    }
    let Some(vformat) = vectors_format(vdesc.Format) else {
        give_up(format!("the motion vectors' format {} is not read", vdesc.Format.0));
        return None;
    };
    if !stored(device, vformat) {
        give_up(format!("the vectors' format {} cannot be stored by shaders on this host", vformat.0));
        return None;
    }
    let (vw, vh) = (vectors_size[0].min(vdesc.Width as u32), vectors_size[1].min(vdesc.Height));
    if vw == 0 || vh == 0 {
        return None;
    }
    let made_for = (desc.Width, desc.Height, desc.Format);
    let vmade_for = (vdesc.Width, vdesc.Height, vformat);
    let mut guard = pass.held.lock().unwrap_or_else(|e| e.into_inner());
    let (held, tally) = &mut *guard;
    if held.as_ref().is_none_or(|h| h.made_for != made_for || h.vmade_for != vmade_for) {
        let before = texture(device, &desc, desc.Format, D3D12_RESOURCE_FLAG_NONE)?;
        let out = texture(device, &vdesc, vformat, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
        let mask = texture(device, &vdesc, DXGI_FORMAT_R16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
        let across = texture(device, &vdesc, DXGI_FORMAT_R16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
        tracing::info!(
            picture = format_args!("{}x{} format {}", desc.Width, desc.Height, desc.Format.0),
            vectors = format_args!("{}x{} format {} (read as {})", vdesc.Width, vdesc.Height, vdesc.Format.0, vformat.0),
            "FSR frame generation still vectors: textures made"
        );
        *held = Some(Held { before, out, mask, across, made_for, vmade_for, frame: 0 });
    }
    let h = held.as_mut()?;
    let off = crate::fsrfg::diag_turns_off_still_vectors();
    let run = !reset && !off && h.frame != 0 && h.frame + 1 == title_frame;
    // SAFETY: an open list of ours; the title's picture, our copy of its
    // vectors and our textures and buffers, live until the list has run
    // (ours returned to the caller to keep, or living as long as the
    // process), each taken from the state it is in and back; slots of our
    // heap and of the ring; our root signature and pipeline, live as long as
    // the process.
    unsafe {
        if run {
            let number = PASSES.fetch_add(1, Relaxed) + 1;
            let turn = pass.next.fetch_add(1, Relaxed);
            let slot = turn % (VIEWS / SLOT) * SLOT;
            let place = turn % RING;
            // What the pass last recorded here did, long since run.
            let (total, start, end) = pass.read(place);
            let then = tally.pass[place as usize];
            if then != 0 {
                if let Some((last, last_total)) = tally.last
                    && last + 1 == then
                    && tally.vectors[place as usize] != 0
                {
                    let share = f64::from(total.wrapping_sub(last_total)) / tally.vectors[place as usize] as f64;
                    tally.shares += 1;
                    tally.share_sum += share;
                    tally.share_most = tally.share_most.max(share);
                }
                tally.last = Some((then, total));
                if let Some(f) = frequency
                    && end > start
                {
                    let ms = (end - start) as f64 * 1000.0 / f as f64;
                    tally.timed += 1;
                    tally.ms_sum += ms;
                    tally.ms_most = tally.ms_most.max(ms);
                }
            }
            tally.pass[place as usize] = number;
            tally.vectors[place as usize] = u64::from(vw) * u64::from(vh);

            let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
            let read = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            let write = |format: DXGI_FORMAT| D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            // Each pass's table: three reads (repeated where it reads fewer), one write.
            let mask_format = DXGI_FORMAT_R16_FLOAT;
            let tables: [[(&ID3D12Resource, DXGI_FORMAT); 4]; 3] = [
                [(&h.before, desc.Format), (kept, desc.Format), (vectors, vformat), (&h.mask, mask_format)],
                [(&h.mask, mask_format), (&h.mask, mask_format), (&h.mask, mask_format), (&h.across, mask_format)],
                [(&h.across, mask_format), (vectors, vformat), (vectors, vformat), (&h.out, vformat)],
            ];
            for (t, table) in tables.iter().enumerate() {
                let base = t as u32 * 4;
                for (at, &(texture, format)) in table.iter().enumerate() {
                    let at = base + at as u32;
                    if at % 4 == 3 {
                        device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, Some(&write(format)), cpu(at));
                        crate::shows::wrote(cpu(at), Some(texture), "as a write of the FSR still vectors' passes");
                    } else {
                        device.CreateShaderResourceView(texture, Some(&read(format)), cpu(at));
                        crate::shows::wrote(cpu(at), Some(texture), "as a read of the FSR still vectors' passes");
                    }
                }
            }
            let table = |t: u32| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from((slot + t * 4) * pass.step) };
            let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            let scale = vectors_scale.map(|s| if s == 0.0 { 1.0 } else { s });
            let constants = Constants {
                vsize: [vw as f32, vh as f32],
                vinv: [1.0 / vw as f32, 1.0 / vh as f32],
                pinv: [1.0 / desc.Width as f32, 1.0 / desc.Height as f32],
                scale,
                margin: MARGIN,
                small: SMALL,
                roots: u32::from(floating(desc.Format)),
                radius: RADIUS,
            };
            let groups = (vw.div_ceil(GROUP), vh.div_ceil(GROUP));
            list.ResourceBarrier(&[
                transition(&h.mask, REST, uav),
                transition(&pass.counter, D3D12_RESOURCE_STATE_COMMON, uav),
            ]);
            list.EndQuery(&pass.times, D3D12_QUERY_TYPE_TIMESTAMP, place * 2);
            list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
            list.SetComputeRootUnorderedAccessView(2, pass.counter.GetGPUVirtualAddress());
            list.SetPipelineState(test);
            list.SetComputeRootDescriptorTable(1, table(0));
            list.Dispatch(groups.0, groups.1, 1);
            list.ResourceBarrier(&[transition(&h.mask, uav, REST), transition(&h.across, REST, uav)]);
            list.SetPipelineState(spread_across);
            list.SetComputeRootDescriptorTable(1, table(1));
            list.Dispatch(groups.0, groups.1, 1);
            list.ResourceBarrier(&[transition(&h.across, uav, REST), transition(&h.out, REST, uav)]);
            list.SetPipelineState(spread_down);
            list.SetComputeRootDescriptorTable(1, table(2));
            list.Dispatch(groups.0, groups.1, 1);
            list.EndQuery(&pass.times, D3D12_QUERY_TYPE_TIMESTAMP, place * 2 + 1);
            list.ResourceBarrier(&[
                transition(&h.out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, REST),
                transition(&pass.counter, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.CopyBufferRegion(&pass.readback, u64::from(place) * STRIDE, &pass.counter, 0, 4);
            list.ResolveQueryData(&pass.times, D3D12_QUERY_TYPE_TIMESTAMP, place * 2, 2, &pass.readback, u64::from(place) * STRIDE + 8);
            list.ResourceBarrier(&[transition(&pass.counter, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
            if number == 1 {
                tracing::info!(
                    picture = format_args!("{}x{} format {}", desc.Width, desc.Height, desc.Format.0),
                    vectors = format_args!("{vw}x{vh} format {} scale {} {}", vformat.0, scale[0], scale[1]),
                    margin = MARGIN,
                    radius = RADIUS,
                    "FSR frame generation still vectors: the first pass is recorded"
                );
            }
            if number % SAID_EVERY == 0 {
                let mean = |sum: f64, n: u64| if n == 0 { 0.0 } else { sum / n as f64 };
                tracing::info!(
                    passes = number,
                    waited = WAITED.load(Relaxed),
                    held_share_mean = format_args!("{:.4}", mean(tally.share_sum, tally.shares)),
                    held_share_most = format_args!("{:.4}", tally.share_most),
                    frames_counted = tally.shares,
                    card_ms_mean = format_args!("{:.3}", mean(tally.ms_sum, tally.timed)),
                    card_ms_most = format_args!("{:.3}", tally.ms_most),
                    "FSR frame generation still vectors: since the last said, the share of vectors held at zero in \
                     full per frame, and the pass's card time"
                );
                (tally.shares, tally.share_sum, tally.share_most) = (0, 0.0, 0.0);
                (tally.timed, tally.ms_sum, tally.ms_most) = (0, 0.0, 0.0);
            }
        } else {
            WAITED.fetch_add(1, Relaxed);
        }
        // This frame of the title's, as the next frame's A.
        list.ResourceBarrier(&[
            transition(kept, REST, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&h.before, REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.CopyTextureRegion(&location(&h.before), 0, 0, 0, &location(kept), None);
        list.ResourceBarrier(&[
            transition(kept, D3D12_RESOURCE_STATE_COPY_SOURCE, REST),
            transition(&h.before, D3D12_RESOURCE_STATE_COPY_DEST, REST),
        ]);
    }
    h.frame = title_frame;
    Some(Recorded {
        vectors: run.then(|| h.out.clone()),
        keep: Box::new((h.before.clone(), h.out.clone(), h.mask.clone(), h.across.clone())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shaders_compile() {
        use windows::core::s;
        for source in [SOURCE, ACROSS, DOWN] {
            let code = crate::host::compile(source, s!("main"), s!("cs_5_1")).expect("compiles");
            assert!(code.len() > 100);
        }
    }

    #[test]
    fn vectors_are_read_and_written_as_floats_only() {
        assert_eq!(vectors_format(DXGI_FORMAT_R16G16_TYPELESS), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(vectors_format(DXGI_FORMAT_R16G16_FLOAT), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(vectors_format(DXGI_FORMAT_R32G32_FLOAT), Some(DXGI_FORMAT_R32G32_FLOAT));
        assert_eq!(vectors_format(DXGI_FORMAT_R16G16_UNORM), None);
        assert!(floating(DXGI_FORMAT_R16G16B16A16_FLOAT) && !floating(DXGI_FORMAT_R8G8B8A8_UNORM));
    }

    #[test]
    fn the_constants_are_laid_out_as_the_shader_reads_them() {
        assert_eq!(size_of::<Constants>(), 48);
        assert_eq!(std::mem::offset_of!(Constants, margin), 32);
        assert_eq!(std::mem::offset_of!(Constants, roots), 40);
        assert_eq!(std::mem::offset_of!(Constants, radius), 44);
    }
}
