//! The D3D facts the vertex form's draw rests on, on the software adapter: a hand-written
//! mesh shader and its hand-written vertex form, drawn through [`Fixed`], give the same
//! image, byte for byte.
//!
//! What it holds the host to:
//! - instance i of a direct draw reads word i of the group stream;
//! - record k of an indirect execution reads word k, and the card runs as many records as
//!   the count buffer's word says;
//! - corner k of a primitive is its index k: the same facing (back faces are culled) and the
//!   same leading vertex (a flat attribute shows it);
//! - a primitive whose positions are NaN draws nothing, as a degenerate one of the mesh form.
//!
//! It needs the software adapter with mesh shaders and the Windows SDK's `dxc.exe` (`DXC`
//! names another): ignored unless asked for.

use std::path::PathBuf;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

use super::{Fixed, group_input};

/// The groups drawn: more than a row of cells, and not a multiple of anything here.
const GROUPS: u32 = 203;
/// The side of the picture; a group's cell is 8 by 8, 16 cells a row.
const SIDE: u32 = 128;

/// Both forms' vertex: corner `c` of primitive `p` of group `g`.
///
/// A group draws two triangles, the halves of its cell. Primitive 1 of an odd group winds
/// the other way (a back face). Primitive 0 of every fifth group is culled. The colour's
/// green tells the corner it comes from, its blue the primitive, its red the group.
const COMMON: &str = r"
struct V {
    float4 pos : SV_Position;
    nointerpolation float4 colour : COLOR0;
};

bool culled(uint g, uint p) {
    return p == 0 && g % 5 == 4;
}

V corner(uint g, uint p, uint c) {
    uint k = c;
    if (p == 1 && (g & 1) != 0 && c != 0) {
        k = 3 - c;
    }
    float2 o;
    if (p == 0) {
        o = k == 0 ? float2(0, 0) : k == 1 ? float2(0, 1) : float2(1, 0);
    } else {
        o = k == 0 ? float2(1, 1) : k == 1 ? float2(1, 0) : float2(0, 1);
    }
    V v;
    v.pos = float4(float(g % 16) * 0.125 - 1.0 + o.x * 0.125, float(g / 16) * 0.125 - 1.0 + o.y * 0.125, 0.5, 1.0);
    v.colour = float4((float(g % 16) + 0.5) / 16.0, c == 0 ? 1.0 : c == 1 ? 0.5 : 0.25, p == 0 ? 0.25 : 0.75, 1.0);
    return v;
}
";

const MESH: &str = r#"
[numthreads(1, 1, 1)]
[outputtopology("triangle")]
void main(uint3 group : SV_GroupID, out vertices V v[6], out indices uint3 tri[2]) {
    SetMeshOutputCounts(6, 2);
    for (uint p = 0; p < 2; p++) {
        for (uint c = 0; c < 3; c++) {
            v[3 * p + c] = corner(group.x, p, c);
        }
        tri[p] = culled(group.x, p) ? uint3(0, 0, 0) : uint3(3 * p, 3 * p + 1, 3 * p + 2);
    }
}
"#;

const VERTEX: &str = r"
V main(uint id : SV_VertexID, uint g : LARPGROUP) {
    uint p = id / 3;
    V v = corner(g, p, id % 3);
    if (culled(g, p)) {
        v.pos = asfloat(uint4(0x7fc00000, 0x7fc00000, 0x7fc00000, 0x7fc00000));
    }
    return v;
}
";

const PIXEL: &str = r"
float4 main(V v) : SV_Target {
    return v.colour;
}
";

/// The compiler: `DXC`, else the newest Windows Kit's.
fn dxc() -> Option<PathBuf> {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return Some(named.into());
    }
    let kits = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
        .into_iter()
        .flatten()
        .flatten()
        .map(|v| v.path().join("x64").join("dxc.exe"))
        .filter(|e| e.is_file())
        .collect();
    found.sort();
    found.pop()
}

fn compile(dxc: &std::path::Path, dir: &std::path::Path, name: &str, profile: &str, body: &str) -> Vec<u8> {
    let (source, out) = (dir.join(format!("{name}.hlsl")), dir.join(format!("{name}.dxil")));
    std::fs::write(&source, format!("{COMMON}{body}")).unwrap();
    let done = std::process::Command::new(dxc)
        .args(["-nologo", "-T", profile, "-E", "main", "-Fo"])
        .arg(&out)
        .arg(&source)
        .output()
        .expect("dxc starts");
    assert!(done.status.success(), "{name}: {}", String::from_utf8_lossy(&done.stderr));
    std::fs::read(&out).unwrap()
}

fn code(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() }
}

/// A stream subobject: its type, then its description, pointer-aligned.
#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

fn raster() -> D3D12_RASTERIZER_DESC {
    D3D12_RASTERIZER_DESC {
        FillMode: D3D12_FILL_MODE_SOLID,
        CullMode: D3D12_CULL_MODE_BACK,
        DepthClipEnable: true.into(),
        ..Default::default()
    }
}

fn blend() -> D3D12_BLEND_DESC {
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
    blend
}

fn targets() -> D3D12_RT_FORMAT_ARRAY {
    let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
    formats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    D3D12_RT_FORMAT_ARRAY { RTFormats: formats, NumRenderTargets: 1 }
}

/// What draws one picture.
enum Draw<'a> {
    Mesh,
    Direct(&'a Fixed),
    /// With the count buffer and the offset of the title's record in it.
    Indirect(&'a Fixed, &'a ID3D12Resource, &'a ID3D12Resource, u64),
}

struct Bench {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    root: ID3D12RootSignature,
    target: ID3D12Resource,
    views: ID3D12DescriptorHeap,
    back: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

impl Bench {
    /// The picture `draw` makes with `pso`: [`SIDE`] rows of [`SIDE`] pixels of four bytes.
    fn picture(&self, pso: &ID3D12PipelineState, draw: Draw) -> Vec<u8> {
        // SAFETY: plain recording, execution and read-back on a device of the test's own.
        unsafe {
            let alloc: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            let view = self.views.GetCPUDescriptorHandleForHeapStart();
            let turn = |before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&self.target),
                        Subresource: 0,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            };
            list.ClearRenderTargetView(view, &[0.0, 0.0, 0.0, 0.0], None);
            list.OMSetRenderTargets(1, Some(&view), false, None);
            list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: SIDE as f32,
                Height: SIDE as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: SIDE as i32, bottom: SIDE as i32 }]);
            list.SetGraphicsRootSignature(&self.root);
            list.SetPipelineState(pso);
            match draw {
                Draw::Mesh => list.cast::<ID3D12GraphicsCommandList6>().expect("a list of mesh calls").DispatchMesh(GROUPS, 1, 1),
                Draw::Direct(fixed) => fixed.direct(&list, 6, GROUPS),
                Draw::Indirect(fixed, records, count, at) => fixed.indirect(&list, records, count, at),
            }
            list.ResourceBarrier(&[turn(D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.target),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.back),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: self.footprint },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.ResourceBarrier(&[turn(D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            list.Close().unwrap();
            self.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            self.queue.Signal(&fence, 1).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            WaitForSingleObject(event, INFINITE);
            let _ = CloseHandle(event);
            self.device.GetDeviceRemovedReason().expect("the device stands");
            let mut at = std::ptr::null_mut();
            self.back.Map(0, None, Some(&mut at)).unwrap();
            let pitch = self.footprint.Footprint.RowPitch as usize;
            let mut out = Vec::with_capacity((SIDE * SIDE * 4) as usize);
            for row in 0..SIDE as usize {
                out.extend_from_slice(std::slice::from_raw_parts(at.cast::<u8>().add(row * pitch), SIDE as usize * 4));
            }
            self.back.Unmap(0, None);
            out
        }
    }
}

/// The pixel at (`x`, `y`) of group `g`'s cell, y up as the cells are laid.
fn pixel(picture: &[u8], g: u32, x: u32, y: u32) -> [u8; 4] {
    let (px, py) = (g % 16 * 8 + x, SIDE - 1 - (g / 16 * 8 + y));
    let at = ((py * SIDE + px) * 4) as usize;
    picture[at..at + 4].try_into().unwrap()
}

#[test]
#[ignore = "needs the software adapter with mesh shaders and the Windows SDK's dxc.exe"]
fn a_mesh_shader_and_its_vertex_form_draw_the_same_picture() {
    let dxc = dxc().expect("dxc.exe of a Windows Kit, or DXC");
    let dir = std::env::temp_dir().join(format!("larp-meshvs-facts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ms = compile(&dxc, &dir, "mesh", "ms_6_5", MESH);
    let vs = compile(&dxc, &dir, "vertex", "vs_6_0", VERTEX);
    let ps = compile(&dxc, &dir, "pixel", "ps_6_0", PIXEL);
    let _ = std::fs::remove_dir_all(&dir);

    // SAFETY: plain creation of objects of the test's own on the software adapter.
    let bench = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
        let device = device.unwrap();
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, std::ptr::from_mut(&mut options).cast(), size_of_val(&options) as u32)
            .unwrap();
        assert_ne!(options.MeshShaderTier, D3D12_MESH_SHADER_TIER_NOT_SUPPORTED, "the software adapter has no mesh shaders");
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
            .unwrap();
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
            ..Default::default()
        };
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1_0, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = device
            .CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()))
            .unwrap();
        let texture = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(SIDE),
            Height: SIDE,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut target: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &texture,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                None,
                &mut target,
            )
            .unwrap();
        let target = target.unwrap();
        let views: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })
            .unwrap();
        device.CreateRenderTargetView(&target, None, views.GetCPUDescriptorHandleForHeapStart());
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        device.GetCopyableFootprints(&texture, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes));
        let mut back: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )
            .unwrap();
        Bench { device, queue, root, target, views, back: back.unwrap(), footprint }
    };

    // The mesh form's pipeline: a stream, as the layer's mesh pipelines are.
    #[repr(C)]
    struct Stream {
        root: Sub<*mut std::ffi::c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let mut stream = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, bench.root.as_raw()),
        ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, code(&ms)),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, code(&ps)),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend()),
        mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
        raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster()),
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets()),
        samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }),
        topology: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE),
    };
    // SAFETY: the stream holds whole subobjects pointing at live data.
    let mesh_pso: ID3D12PipelineState = unsafe {
        bench
            .device
            .cast::<ID3D12Device2>()
            .unwrap()
            .CreatePipelineState(&D3D12_PIPELINE_STATE_STREAM_DESC {
                SizeInBytes: size_of::<Stream>(),
                pPipelineStateSubobjectStream: std::ptr::from_mut(&mut stream).cast(),
            })
            .expect("the mesh form's pipeline")
    };

    // The vertex form's: the same state, the layer's input layout.
    let inputs = [group_input()];
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        // SAFETY: a borrowed pointer the description never releases.
        pRootSignature: unsafe { std::mem::transmute_copy(&bench.root) },
        VS: code(&vs),
        PS: code(&ps),
        BlendState: blend(),
        SampleMask: u32::MAX,
        RasterizerState: raster(),
        InputLayout: D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: inputs.as_ptr(), NumElements: 1 },
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        RTVFormats: targets().RTFormats,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    // SAFETY: the description points at live data.
    let vertex_pso: ID3D12PipelineState =
        unsafe { bench.device.CreateGraphicsPipelineState(&desc) }.expect("the vertex form's pipeline");
    std::mem::forget(desc);

    let fixed = Fixed::new(&bench.device, false).expect("the fixed buffers");
    let records = fixed.records(6).expect("the records of six vertices");
    assert_eq!(fixed.buffers(), 2);
    let _ = fixed.records(6).unwrap();
    assert_eq!(fixed.buffers(), 2, "a vertex count's records are made once");
    // The title's record (x, y, z) lies somewhere in a buffer of its own.
    let count = super::buffer(&bench.device, &[7, 7, 7, 7, GROUPS, 1, 1, 0]).unwrap();
    let more = super::buffer(&bench.device, &[GROUPS + 40, 1, 1, 0]).unwrap();

    let mesh = bench.picture(&mesh_pso, Draw::Mesh);
    let direct = bench.picture(&vertex_pso, Draw::Direct(&fixed));
    let indirect = bench.picture(&vertex_pso, Draw::Indirect(&fixed, &records, &count, 16));
    let longer = bench.picture(&vertex_pso, Draw::Indirect(&fixed, &records, &more, 0));

    // The mesh form's picture is the one meant: else two empty pictures would agree.
    let empty = [0u8; 4];
    let mut drawn = 0;
    for g in 0..GROUPS {
        let red = ((f64::from(g % 16) + 0.5) / 16.0 * 255.0).round() as u8;
        // Inside primitive 0 (the half at the cell's origin) and inside primitive 1.
        let (first, second) = (pixel(&mesh, g, 1, 1), pixel(&mesh, g, 6, 6));
        if g % 5 == 4 {
            assert_eq!(first, empty, "group {g}: its culled primitive is drawn");
        } else {
            // Green 255: the colour of corner 0, the leading vertex.
            assert_eq!(first, [red, 255, 64, 255], "group {g}, primitive 0");
            drawn += 1;
        }
        if g % 2 == 1 {
            assert_eq!(second, empty, "group {g}: its back face is drawn");
        } else {
            assert_eq!(second, [red, 255, 191, 255], "group {g}, primitive 1");
            drawn += 1;
        }
    }
    assert!(drawn > 200);
    assert_eq!(pixel(&mesh, GROUPS, 1, 1), empty, "a group past the count is drawn");

    let differing = |other: &[u8]| mesh.chunks(4).zip(other.chunks(4)).filter(|(a, b)| a != b).count();
    assert_eq!(differing(&direct), 0, "the direct draw differs from the mesh form");
    assert_eq!(differing(&indirect), 0, "the indirect execution differs from the mesh form");
    // More groups by the count buffer alone: 40 more cells, and the first 203 as before.
    assert_ne!(pixel(&longer, GROUPS + 39, 1, 1), empty);
    assert_eq!(pixel(&longer, GROUPS + 40, 1, 1), empty);
    let whole_rows = ((SIDE - GROUPS / 16 * 8) * SIDE * 4) as usize;
    assert_eq!(&longer[whole_rows..], &mesh[whole_rows..]);
}
