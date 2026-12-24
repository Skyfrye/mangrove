//! Host pipelines for title pipelines (decision 0007, step 3): the
//! title's graphics state with the translated shaders, under a root
//! signature of our own that the translated shaders' bindings define
//! (`larp_shader::emit`): per stage one block of root constants for the
//! user data, root views for the title's root views, static samplers for
//! the immediate samplers, and directly indexed heaps.

use std::ffi::{CStr, CString};
use std::sync::Arc;

use larp_shader::emit::{ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::{Shader, Translated};
use crate::host::host;

pub mod variant_bench;

/// A stream's graphics state, owned (the title's stream lives only for the
/// creation call). Subobjects the stream leaves out keep D3D12's defaults.
pub(crate) struct GraphicsState {
    blend: D3D12_BLEND_DESC,
    sample_mask: u32,
    rasterizer: D3D12_RASTERIZER_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC,
    depth_bounds: bool,
    /// Input elements, their names pointing into `names`.
    inputs: Vec<D3D12_INPUT_ELEMENT_DESC>,
    names: Vec<CString>,
    strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    pub(crate) topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    pub(crate) targets: D3D12_RT_FORMAT_ARRAY,
    depth_format: DXGI_FORMAT,
    /// The title's depth format was one of the console's 16-bit ones
    /// (118-120), which the host holds in 24 bits ([`Self::host_rasterizer`]).
    depth_d16: bool,
    samples: DXGI_SAMPLE_DESC,
}

/// `LARP_D16_BIAS=1`: the constant depth bias of the console's 16-bit depth
/// is scaled to the host's 24 bits ([`GraphicsState::host_rasterizer`]). Off
/// by default: it moves the shadows' bias, and what the picture gains or
/// loses by it is to be judged on stills first.
///
/// Ported from ka1qux/clancy-larp 87084edf (on by default there).
fn d16_bias() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_D16_BIAS").is_ok_and(|v| v.trim() == "1"))
}

/// The mark a blob's name ends with when its pipeline was made with the
/// 16-bit depth's bias scaled ([`GraphicsState::host_text`]): a blob made
/// without the scaling is not taken for one made with it.
const D16_BIAS_MARK: &str = " d16 bias x256";

impl Default for GraphicsState {
    fn default() -> Self {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        GraphicsState {
            blend: D3D12_BLEND_DESC {
                RenderTarget: [target; 8],
                ..Default::default()
            },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_BACK,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilReadMask: 0xff,
                StencilWriteMask: 0xff,
                FrontFace: keep,
                BackFace: keep,
                ..Default::default()
            },
            depth_bounds: false,
            inputs: Vec::new(),
            names: Vec::new(),
            strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE_UNDEFINED,
            targets: D3D12_RT_FORMAT_ARRAY::default(),
            depth_format: DXGI_FORMAT_UNKNOWN,
            depth_d16: false,
            samples: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        }
    }
}

/// Integer render target formats: D3D12 cannot blend into them.
fn integer_format(f: DXGI_FORMAT) -> bool {
    matches!(
        f,
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

/// The title's blend state as the host takes it: blending off on integer
/// render targets. The console ignores blending there, and titles leave it
/// on (the world sets it on an `R8_UINT` target), but D3D12 does not allow
/// it: vkd3d-proton refuses such a pipeline with `E_INVALIDARG` ("using
/// integer format is not supported"), and its draws are lost. With one
/// description for every target, each target gets its own copy so the
/// others keep theirs.
fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let count = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    let blends = |i: usize| {
        blend.RenderTarget[if per_target { i } else { 0 }]
            .BlendEnable
            .as_bool()
    };
    if !(0..count).any(|i| integer_format(targets.RTFormats[i]) && blends(i)) {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    for i in 0..count {
        if integer_format(targets.RTFormats[i]) {
            host.RenderTarget[i].BlendEnable = false.into();
        }
    }
    host
}

impl GraphicsState {
    /// Takes in one subobject of a stream: its type, then its data at +4
    /// (+8 for those holding pointers). Whether it took anything from it.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`.
    pub(crate) unsafe fn read(&mut self, kind: u32, at: *const u8) -> bool {
        // SAFETY: the caller passes a whole subobject.
        unsafe {
            let data = at.add(4);
            match kind {
                8 => self.blend = data.cast::<D3D12_BLEND_DESC>().read_unaligned(),
                9 => self.sample_mask = data.cast::<u32>().read_unaligned(),
                10 => self.rasterizer = data.cast::<D3D12_RASTERIZER_DESC>().read_unaligned(),
                11 => {
                    self.depth = data.cast::<D3D12_DEPTH_STENCIL_DESC>().read_unaligned();
                    self.depth_bounds = false;
                }
                21 => {
                    let d = data.cast::<D3D12_DEPTH_STENCIL_DESC1>().read_unaligned();
                    self.depth_bounds = d.DepthBoundsTestEnable.as_bool();
                    self.depth = D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: d.DepthEnable,
                        DepthWriteMask: d.DepthWriteMask,
                        DepthFunc: d.DepthFunc,
                        StencilEnable: d.StencilEnable,
                        StencilReadMask: d.StencilReadMask,
                        StencilWriteMask: d.StencilWriteMask,
                        FrontFace: d.FrontFace,
                        BackFace: d.BackFace,
                    };
                }
                12 => {
                    let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                    if layout.pInputElementDescs.is_null() {
                        return false;
                    }
                    let elements = std::slice::from_raw_parts(
                        layout.pInputElementDescs,
                        layout.NumElements as usize,
                    );
                    self.names = elements
                        .iter()
                        .map(|e| CStr::from_ptr(e.SemanticName.0.cast()).to_owned())
                        .collect();
                    self.inputs = elements
                        .iter()
                        .zip(&self.names)
                        .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
                            SemanticName: PCSTR(name.as_ptr().cast()),
                            Format: DXGI_FORMAT(
                                crate::resource::pc_format(e.Format.0 as u32) as i32
                            ),
                            ..*e
                        })
                        .collect();
                }
                13 => {
                    self.strip_cut =
                        D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(data.cast::<i32>().read_unaligned())
                }
                14 => {
                    self.topology =
                        D3D12_PRIMITIVE_TOPOLOGY_TYPE(data.cast::<i32>().read_unaligned())
                }
                15 => {
                    self.targets = data.cast::<D3D12_RT_FORMAT_ARRAY>().read_unaligned();
                    for f in &mut self.targets.RTFormats {
                        f.0 = crate::resource::target_format(crate::resource::pc_format(
                            f.0 as u32,
                        )) as i32;
                    }
                }
                16 => {
                    let f = data.cast::<u32>().read_unaligned();
                    self.depth_d16 = matches!(f, 118..=120);
                    self.depth_format = DXGI_FORMAT(crate::resource::pc_format(f) as i32);
                }
                17 => self.samples = data.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => return false,
            }
        }
        true
    }

    /// Everything the state holds, as text: part of a pipeline's name in
    /// its blob on disk and of the key a title pipeline has across runs.
    pub(crate) fn describe(&self) -> String {
        self.described(&self.rasterizer)
    }

    /// Whether it writes depth alone: no colour target, a depth target with
    /// depth writes on. The title's shadow maps and depth pre-passes.
    pub(crate) fn depth_only(&self) -> bool {
        self.targets.NumRenderTargets == 0
            && self.depth_format != DXGI_FORMAT_UNKNOWN
            && self.depth.DepthEnable.as_bool()
            && self.depth.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL
    }

    /// Its depth compare, if draws with it may be recorded in another order
    /// than the title's among themselves with the same final depth
    /// (`crate::list` `defer`, `LARP_DEPTH_SORT`): depth written with a
    /// compare that keeps the nearest or the farthest, no colour written,
    /// no stencil written, no depth bounds test (it reads the depth there).
    /// 0 otherwise.
    pub(crate) fn depth_sort_func(&self) -> u8 {
        let d = &self.depth;
        let keeps = |f: &D3D12_DEPTH_STENCILOP_DESC| {
            f.StencilFailOp == D3D12_STENCIL_OP_KEEP
                && f.StencilDepthFailOp == D3D12_STENCIL_OP_KEEP
                && f.StencilPassOp == D3D12_STENCIL_OP_KEEP
        };
        let stencil_written =
            d.StencilEnable.as_bool() && d.StencilWriteMask != 0 && !(keeps(&d.FrontFace) && keeps(&d.BackFace));
        let colour_written = (0..(self.targets.NumRenderTargets as usize).min(8)).any(|i| {
            let blend = if self.blend.IndependentBlendEnable.as_bool() { i } else { 0 };
            self.targets.RTFormats[i] != DXGI_FORMAT_UNKNOWN && self.blend.RenderTarget[blend].RenderTargetWriteMask != 0
        });
        let nearest_or_farthest = [
            D3D12_COMPARISON_FUNC_LESS,
            D3D12_COMPARISON_FUNC_LESS_EQUAL,
            D3D12_COMPARISON_FUNC_GREATER,
            D3D12_COMPARISON_FUNC_GREATER_EQUAL,
        ]
        .contains(&d.DepthFunc);
        let sortable = self.depth_format != DXGI_FORMAT_UNKNOWN
            && d.DepthEnable.as_bool()
            && d.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL
            && nearest_or_farthest
            && !self.depth_bounds
            && !stencil_written
            && !colour_written;
        if sortable { d.DepthFunc.0 as u8 } else { 0 }
    }

    /// [`Self::describe`] with `rasterizer` in the rasterizer state's place.
    fn described(&self, rasterizer: &D3D12_RASTERIZER_DESC) -> String {
        let inputs: Vec<String> = self
            .inputs
            .iter()
            .zip(&self.names)
            .map(|(e, name)| {
                format!(
                    "{name:?} {} {} {} {} {} {}",
                    e.SemanticIndex, e.Format.0, e.InputSlot, e.AlignedByteOffset, e.InputSlotClass.0, e.InstanceDataStepRate
                )
            })
            .collect();
        let bounds = if self.depth_bounds {
            " depth-bounds"
        } else {
            ""
        };
        format!(
            "{:?} {} {:?} {:?}{bounds} {inputs:?} {} {} {:?} {} {:?}",
            self.blend,
            self.sample_mask,
            rasterizer,
            self.depth,
            self.strip_cut.0,
            self.topology.0,
            self.targets,
            self.depth_format.0,
            self.samples
        )
    }

    /// What the host pipeline is made from of the rasterizer state:
    /// with `dynamic` ([`dynamic_bias_on`]) and a depth bias the draws can
    /// set ([`dynamic_bias`]), the state without that bias, the flag that
    /// lets a list set it, and the bias; else the state as the title gave
    /// it and no flag.
    fn host_form(&self, dynamic: bool) -> HostForm {
        self.host_form_scaled(dynamic, d16_bias())
    }

    /// [`Self::host_form`] with the 16-bit depth's bias scaled or not
    /// ([`Self::host_rasterizer`]).
    fn host_form_scaled(&self, dynamic: bool, d16: bool) -> HostForm {
        let rasterizer = self.host_rasterizer(d16);
        match dynamic.then(|| dynamic_bias(&rasterizer)).flatten() {
            Some(bias) => HostForm {
                rasterizer: without_bias(&rasterizer),
                flags: D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS,
                bias: Some(bias),
            },
            None => HostForm {
                rasterizer,
                flags: D3D12_PIPELINE_STATE_FLAG_NONE,
                bias: None,
            },
        }
    }

    /// The title's rasterizer state as the host takes it. On a depth buffer
    /// of N-bit unsigned normalized values D3D12 adds `DepthBias * 2^-N`: the
    /// console's 16-bit depth is held in 24 bits on the host, where the
    /// title's constant bias is 256 times smaller than on the console, so
    /// with `d16` ([`d16_bias`]) it is scaled by 256. The slope-scaled bias
    /// and the clamp are in depth units and stay as they are.
    fn host_rasterizer(&self, d16: bool) -> D3D12_RASTERIZER_DESC {
        if !(d16 && self.depth_d16) || self.rasterizer.DepthBias == 0 {
            return self.rasterizer;
        }
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                bias = self.rasterizer.DepthBias,
                "LARP_D16_BIAS=1: a pipeline of the console's 16-bit depth has its constant depth bias scaled by 256 (said once)"
            );
        });
        D3D12_RASTERIZER_DESC { DepthBias: self.rasterizer.DepthBias.saturating_mul(256), ..self.rasterizer }
    }

    /// The state as `form` has the host given it, as text, for the name of
    /// the pipeline's blob (`quad`: of its quad mask variant's):
    /// [`Self::describe`] itself for a pipeline that keeps its bias; for
    /// one whose draws set it, the text without the bias and a mark no
    /// text of [`Self::describe`] ends with, so that pipelines apart only
    /// by their bias have one name, and none of them the name of a
    /// pipeline made with a bias of its own.
    fn host_text(&self, form: &HostForm, quad: bool) -> String {
        let text = match form.bias {
            Some(_) => format!("{}{DYNAMIC_BIAS_MARK}", self.described(&form.rasterizer)),
            None if form.rasterizer.DepthBias != self.rasterizer.DepthBias => {
                format!("{}{D16_BIAS_MARK}", self.described(&form.rasterizer))
            }
            None => self.describe(),
        };
        if quad { format!("{text} quad mask") } else { text }
    }

    /// The targets it draws to, as text: their formats and the depth
    /// format (`make::listed`'s choice of quad mask variants).
    pub(crate) fn target_set(&self) -> String {
        format!("{:?} {}", self.targets, self.depth_format.0)
    }

    fn depth1(&self) -> D3D12_DEPTH_STENCIL_DESC1 {
        let d = &self.depth;
        D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: d.DepthEnable,
            DepthWriteMask: d.DepthWriteMask,
            DepthFunc: d.DepthFunc,
            StencilEnable: d.StencilEnable,
            StencilReadMask: d.StencilReadMask,
            StencilWriteMask: d.StencilWriteMask,
            FrontFace: d.FrontFace,
            BackFace: d.BackFace,
            DepthBoundsTestEnable: self.depth_bounds.into(),
        }
    }

    /// The vertex buffer slots the input layout reads.
    fn slots(&self) -> u32 {
        self.inputs
            .iter()
            .fold(0, |m, e| m | 1 << e.InputSlot.min(31))
    }

    /// The input elements with their byte offsets worked out.
    fn elements(&self) -> Vec<Input> {
        let mut next = [0u32; 32];
        self.inputs
            .iter()
            .map(|e| {
                let slot = e.InputSlot.min(31) as usize;
                let format = e.Format.0 as u32;
                let offset = if e.AlignedByteOffset == D3D12_APPEND_ALIGNED_ELEMENT {
                    next[slot]
                } else {
                    e.AlignedByteOffset
                };
                let bytes = crate::resource::element(format).map_or(0, |(b, _)| b as u32);
                next[slot] = offset + bytes;
                Input {
                    slot: slot as u32,
                    offset,
                    format,
                    per_instance: e.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                }
            })
            .collect()
    }
}

/// A depth bias as a list takes it (`ID3D12GraphicsCommandList9::RSSetDepthBias`):
/// DepthBias, DepthBiasClamp and SlopeScaledDepthBias as floats, each by
/// its bits: the list is given the title's values as they are (two clamps
/// one bit apart are two biases, and -0.0 is not 0.0 here).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DepthBias(pub(crate) [u32; 3]);

/// What a host pipeline is made from of the title's rasterizer state
/// ([`GraphicsState::host_form`]).
#[derive(Clone, Copy)]
struct HostForm {
    rasterizer: D3D12_RASTERIZER_DESC,
    flags: D3D12_PIPELINE_STATE_FLAGS,
    /// The bias the pipeline's draws set ([`HostPipeline::bias`]).
    bias: Option<DepthBias>,
}

/// Ends the state's text in the name of a pipeline whose draws set its
/// depth bias ([`GraphicsState::host_text`]).
const DYNAMIC_BIAS_MARK: &str = " dynamic depth bias";

/// The depth bias of `r` if a pipeline with it can be made without it, its
/// draws setting it; `None` if the pipeline keeps it:
/// - all three values are zero, D3D12's default: the pipeline is the one
///   made without the switch, by the same name and from the same blob;
/// - the whole-number bias is not a value a float holds (the list's call
///   takes a float; the pipeline's field is cast to one by the host);
/// - the clamp or the slope is not finite: the host has a check of the
///   two where it makes a pipeline (what it refuses there was not looked
///   up), and a list's call returns nothing.
fn dynamic_bias(r: &D3D12_RASTERIZER_DESC) -> Option<DepthBias> {
    let bias = r.DepthBias as f32;
    let whole = bias as i64 == i64::from(r.DepthBias);
    let zero = r.DepthBias == 0 && r.DepthBiasClamp.to_bits() == 0 && r.SlopeScaledDepthBias.to_bits() == 0;
    (!zero && whole && r.DepthBiasClamp.is_finite() && r.SlopeScaledDepthBias.is_finite())
        .then(|| DepthBias([bias.to_bits(), r.DepthBiasClamp.to_bits(), r.SlopeScaledDepthBias.to_bits()]))
}

/// `r` with D3D12's default depth bias: what a pipeline whose draws set
/// the bias is made with ([`dynamic_bias`]). A set of the pipeline puts
/// this bias on the list, and the draw's call replaces it.
fn without_bias(r: &D3D12_RASTERIZER_DESC) -> D3D12_RASTERIZER_DESC {
    D3D12_RASTERIZER_DESC {
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        ..*r
    }
}

/// What [`dynamic_bias_on`] comes to ([`bias_gate`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BiasGate {
    /// The switch is not set.
    Unset,
    On,
    /// The switch is set and does nothing: there is no host device; it
    /// does not answer for `D3D12_OPTIONS16`; it answers that it has no
    /// dynamic depth bias; its lists are no `ID3D12GraphicsCommandList9`.
    NoDevice,
    NotAnswered,
    NotSupported,
    NoList9,
}

/// Whether pipelines are made without their depth bias: with the `switch`
/// set, and a host `device` (`None`: none) that answers the query of
/// `D3D12_OPTIONS16` (`None`: the query failed) with
/// `DynamicDepthBiasSupported` and whose lists are
/// `ID3D12GraphicsCommandList9` (which has `RSSetDepthBias`).
fn bias_gate(switch: bool, device: Option<(Option<bool>, bool)>) -> BiasGate {
    match (switch, device) {
        (false, _) => BiasGate::Unset,
        (true, None) => BiasGate::NoDevice,
        (true, Some((None, _))) => BiasGate::NotAnswered,
        (true, Some((Some(false), _))) => BiasGate::NotSupported,
        (true, Some((Some(true), false))) => BiasGate::NoList9,
        (true, Some((Some(true), true))) => BiasGate::On,
    }
}

/// Whether `LARP_PIPELINE_DYNAMIC_DEPTH_BIAS=1` is set (the environment
/// alone, [`dynamic_bias_on`]).
fn bias_switch() -> bool {
    std::env::var("LARP_PIPELINE_DYNAMIC_DEPTH_BIAS").is_ok_and(|v| v.trim() == "1")
}

/// `LARP_PIPELINE_DYNAMIC_DEPTH_BIAS=1`, on a host that has it
/// ([`bias_gate`]; else the switch does nothing, said once): a graphics or
/// mesh pipeline with a depth bias is made without it and with
/// `D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS`, and each bind of it sets
/// its bias on the list (`crate::draw`'s `bind`, [`set_depth_bias`]). The
/// title's pipelines apart only by their bias then have one host
/// description, so one name and one blob (`super::blobs`): the first of
/// them is compiled, the others are created from its blob or passed over
/// as having it. Each still has its own key, its own place in the queue
/// and the lists, and its own host object.
///
/// In one cache's list of 101,705 queued pipelines, 1,250 sets of 12
/// differ in nothing else: 13,750 fewer descriptions, and 6,006 fewer
/// names to compile of 85,187 (other pipelines of the sets have a name in
/// common already, their shaders translating to one code). A pipeline
/// with no bias, 71,332 of that cache's 90,832 with graphics state, is
/// made as without the switch, by its name of before; the 19,500 with one
/// have another name than without it. The pipelines of a set stand four
/// in a row in the list, so workers hold several of one name at once:
/// `LARP_PIPELINE_SAME_NAME_ONCE=1` (`super::blobs`) has them compiled
/// once.
///
/// Off by default: not run in a title yet. The names file of a start with
/// it is another (`super::names`).
pub(crate) fn dynamic_bias_on() -> bool {
    *BIAS_ON.get_or_init(|| {
        let switch = bias_switch();
        // (Not set: nothing is asked of the host.)
        let device = switch.then(host).flatten().map(|host| {
            use windows::core::Interface;
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            // SAFETY: writes `options` of the given size.
            let answered = unsafe {
                host.device
                    .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut options).cast(), size_of_val(&options) as u32)
                    .is_ok()
            };
            let list9 = crate::allocators::closed_list(crate::allocators::DIRECT, &host.device)
                .is_ok_and(|list| list.cast::<ID3D12GraphicsCommandList9>().is_ok());
            (answered.then(|| options.DynamicDepthBiasSupported.as_bool()), list9)
        });
        let gate = bias_gate(switch, device);
        match gate {
            BiasGate::Unset => {}
            BiasGate::On => tracing::info!(
                "LARP_PIPELINE_DYNAMIC_DEPTH_BIAS=1: pipelines with a depth bias are made without it \
                 (D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS) and their draws set it (RSSetDepthBias); those apart \
                 only by their bias have one blob"
            ),
            _ => tracing::warn!(
                why = ?gate,
                host_device = device.is_some(),
                dynamic_depth_bias_supported = ?device.and_then(|d| d.0),
                lists_are_list9 = ?device.map(|d| d.1),
                "LARP_PIPELINE_DYNAMIC_DEPTH_BIAS=1: the switch does nothing, the host has no dynamic depth bias \
                 (D3D12_OPTIONS16.DynamicDepthBiasSupported and ID3D12GraphicsCommandList9); pipelines are made \
                 with their bias as without it"
            ),
        }
        gate == BiasGate::On
    })
}

/// [`dynamic_bias_on`], once asked.
static BIAS_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Since the start, with [`dynamic_bias_on`]: pipelines with a bias their
/// draws set that a worker or the title's creation took up
/// ([`HostPipeline::new`]), those of them a host object was made for
/// (compiled or from its blob), those the host refused (the others have
/// their blob on disk and were passed over), and biases given to lists
/// ([`set_depth_bias`]).
static BIAS_COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
const BIAS_TAKEN_UP: usize = 0;
const BIAS_MADE: usize = 1;
const BIAS_REFUSED: usize = 2;
const BIAS_SET: usize = 3;

/// One more of [`BIAS_COUNTS`].
fn bias_count(which: usize) {
    BIAS_COUNTS[which].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The info line of [`BIAS_COUNTS`], said `at` a moment with the blobs'
/// times (`super::blobs::say_times`); nothing unless [`dynamic_bias_on`]
/// was asked and is on.
pub(crate) fn say_dynamic_bias(at: &str) {
    if BIAS_ON.get() != Some(&true) {
        return;
    }
    let [taken_up, host_objects, refused, biases_set] =
        [BIAS_TAKEN_UP, BIAS_MADE, BIAS_REFUSED, BIAS_SET].map(|i| BIAS_COUNTS[i].load(std::sync::atomic::Ordering::Relaxed));
    tracing::info!(
        at,
        taken_up,
        host_objects,
        refused,
        biases_set,
        "LARP_PIPELINE_DYNAMIC_DEPTH_BIAS=1: pipelines made without their depth bias since the start: taken up by \
         a worker or the title, of them with a host object (compiled or from a blob) and refused by the host (the \
         others passed over, their blob on disk), and the times a list was given a bias after its pipeline"
    );
}

impl HostForm {
    /// The form for a state taken up now, counted ([`BIAS_COUNTS`]).
    fn taken_up(self) -> Self {
        if self.bias.is_some() {
            bias_count(BIAS_TAKEN_UP);
        }
        self
    }

    /// [`HostPipeline::bias`] of the host object just made from this form,
    /// counted.
    fn made(&self) -> Option<DepthBias> {
        if self.bias.is_some() {
            bias_count(BIAS_MADE);
        }
        self.bias
    }

    /// The host refused the pipeline of this form (its warning is said):
    /// counted if it was made without its bias, and said the first time.
    /// [`HostPipeline::new`] then makes it again with its own bias, as
    /// without the switch.
    fn refused(&self) {
        if self.bias.is_none() {
            return;
        }
        bias_count(BIAS_REFUSED);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "LARP_PIPELINE_DYNAMIC_DEPTH_BIAS=1: the host refused a pipeline made without its depth bias (the \
                 warning before this one); it is made again with its own bias, as without the switch. Counted from \
                 here on in the switch's line beside the creation times"
            );
        });
    }
}

/// What a bind does to its list for the pipeline and its depth bias
/// ([`bias_bind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BiasBind {
    /// The pipeline is set on the list.
    pub(crate) set_pipeline: bool,
    /// Then this bias ([`set_depth_bias`]).
    pub(crate) set_bias: Option<DepthBias>,
    /// What the list was given since its pipeline was last set, after
    /// both.
    pub(crate) has: Option<DepthBias>,
}

/// A bind of a pipeline whose draws set the bias `wanted`
/// ([`HostPipeline::bias`]; `None`: the pipeline keeps its own) on a list
/// that has this host object set or not (`same_object`) and was given the
/// bias `has` since its pipeline was last set (`None`: none, so it has the
/// pipeline's own).
///
/// D3D12: a set of a pipeline puts the pipeline's own bias on the list,
/// whatever the list was given before; a bias given to the list holds
/// until then. So the pipeline is set if the list has another object, and
/// the bias is given after it unless the list has that very bias since.
/// Neither goes by the host object alone: two pipelines apart only by
/// their bias are made from one description and may be one object to the
/// host, and the list is then given the other's bias with no set between;
/// and a pipeline that keeps its bias is set again should the list hold
/// its object with a bias given since.
pub(crate) fn bias_bind(same_object: bool, has: Option<DepthBias>, wanted: Option<DepthBias>) -> BiasBind {
    let set_pipeline = !same_object || (wanted.is_none() && has.is_some());
    let has = if set_pipeline { None } else { has };
    let set_bias = wanted.filter(|w| has != Some(*w));
    BiasBind {
        set_pipeline,
        set_bias,
        has: set_bias.or(has),
    }
}

/// Sets `bias` on `list`, whose pipeline was made with the flag for it
/// ([`dynamic_bias_on`]). False if the list is no
/// `ID3D12GraphicsCommandList9` (the host's lists were asked at the start,
/// [`bias_gate`]): the draw then runs with no bias.
pub(crate) fn set_depth_bias(list: &ID3D12GraphicsCommandList, bias: DepthBias) -> bool {
    use windows::core::Interface;
    let Ok(list) = list.cast::<ID3D12GraphicsCommandList9>() else {
        return false;
    };
    let [bias, clamp, slope] = bias.0.map(f32::from_bits);
    // SAFETY: an open list whose pipeline has the flag that allows the call.
    unsafe { list.RSSetDepthBias(bias, clamp, slope) };
    bias_count(BIAS_SET);
    true
}

/// One input element: vertex buffer slot, byte offset, format.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Input {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    pub(crate) format: u32,
    pub(crate) per_instance: bool,
}

/// The console's own primitive topology types.
const RECTANGLES: i32 = 19;
const QUADS: i32 = 32;

/// How a host graphics pipeline completes console `RECTANGLES` (`TOPO(19)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RectMode {
    /// Not a rectangle pipeline, or falls back to CPU vertex-buffer expansion.
    None,
    /// Completed in a host geometry stage (`larp_shader::emit::rect_list_gs`):
    /// draws go out as 3 vertices per rectangle.
    GeometryShader,
    /// Completed directly in a zero-GS rewritten vertex shader (`LARP_ZERO_GS_RECT=1`):
    /// no GS stage is attached and draws expand counts `3 -> 6` vertices per rectangle.
    ExpandTriangles,
}

/// `LARP_ZERO_GS_RECT=1` (off by default): replace `rect_list_gs` with zero-GS vertex-shader
/// rectangle expansion on compatible `SV_VertexID`-only `RECTANGLES` pipelines.
pub(crate) fn zero_gs_rect_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_ZERO_GS_RECT")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"));
        if on {
            tracing::info!("LARP_ZERO_GS_RECT=1: zero-GS rectangle-list vertex expansion enabled");
        }
        on
    })
}

/// Vertex shader hashes whose replacement (`shaders/replace/<hash>.vertex.hlsl`)
/// expands each console 3-vertex rectangle into 6 triangle-list vertices without
/// a geometry shader, reading only system values (`SV_VertexID`/`SV_InstanceID`).
/// Port of skuza-oss/vodka v0.8.1 (`da4549a`), GPL-3.0. Sorted for binary search.
const ZERO_GS_RECT_VS: &[&str] = &[
    "1d7b30217b395cd8", // tiled-lighting TOPO(19) VS
    "23f70fe3863757dc", // tiled-lighting TOPO(19) VS
    "25ebc92075b62822", // tiled-lighting TOPO(19) VS
    "72c739b61097456d", // tiled-lighting TOPO(19) VS
    "e732a8b4bea4c0dd", // VS_TileGridDefaultPass (DoF composite)
];

/// Parsed DXBC `ISG1`/`OSG1` signature element for zero-GS compatibility checks.
/// Port of skuza-oss/vodka v0.8.1 (`da4549a`), GPL-3.0.
struct DxbcSigElem<'a> {
    name: &'a [u8],
    index: u32,
    sys_val: u32,
    mask: u8,
    rw_mask: u8,
}

/// Parses a DXBC `ISG1`/`OSG1` part into its signature elements.
fn parse_dxbc_sig(part: &[u8]) -> Option<Vec<DxbcSigElem<'_>>> {
    let u32_at = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = part.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    };
    let count = u32_at(0)? as usize;
    let base = u32_at(4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base.checked_add(32usize.checked_mul(i)?)?;
        let name_at = u32_at(at + 4)? as usize;
        let name = part.get(name_at..)?.split(|&b| b == 0).next()?;
        out.push(DxbcSigElem {
            name,
            index: u32_at(at + 8)?,
            sys_val: u32_at(at + 12)?,
            mask: *part.get(at + 24)?,
            rw_mask: *part.get(at + 25)?,
        });
    }
    Some(out)
}

/// Whether a `RECTANGLES` (`TOPO(19)`) pipeline with a replaced vertex shader from
/// [`ZERO_GS_RECT_VS`] can bypass `rect_list_gs` and run in `RectMode::ExpandTriangles`:
/// - the vertex shader is in [`ZERO_GS_RECT_VS`] and its replacement is active;
/// - the replacement VS reads zero vertex-buffer inputs (`ISG1` has only system values)
///   and exports `SV_Position`;
/// - the pixel shader (if present) does not require `SV_PrimitiveID`, `SV_Barycentrics`,
///   or `AttributeAtVertex` (`SFI0` bit 17 = `0x2_0000`), and every non-system-value input
///   it reads is exported by the VS.
/// Port of skuza-oss/vodka v0.8.1 (`da4549a`), GPL-3.0.
fn zero_gs_rect_eligible(vs_hash: &str, vs_replaced: bool, vs_dxil: &[u8], ps_dxil: Option<&[u8]>) -> bool {
    if !vs_replaced || ZERO_GS_RECT_VS.binary_search(&vs_hash).is_err() {
        return false;
    }
    let Ok(vs) = larp_shader::Container::parse(vs_dxil) else {
        return false;
    };
    if let Some(isg) = vs.part(larp_shader::FourCC::ISG1) {
        let Some(inputs) = parse_dxbc_sig(isg.data) else {
            return false;
        };
        if inputs.iter().any(|e| e.sys_val == 0) {
            return false;
        }
    }
    let Some(osg) = vs.part(larp_shader::FourCC::OSG1).and_then(|p| parse_dxbc_sig(p.data)) else {
        return false;
    };
    if !osg.iter().any(|e| e.sys_val == 1) {
        return false;
    }
    let Some(ps_bytes) = ps_dxil else {
        return true;
    };
    let Ok(ps) = larp_shader::Container::parse(ps_bytes) else {
        return false;
    };
    const D3D_SHADER_REQUIRES_BARYCENTRICS: u32 = 0x2_0000;
    if let Some(sfi) = ps.part(larp_shader::FourCC::SFI0) {
        let Some(flags) = sfi.data.get(0..4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else {
            return false;
        };
        if flags & D3D_SHADER_REQUIRES_BARYCENTRICS != 0 {
            return false;
        }
    }
    if let Some(isg) = ps.part(larp_shader::FourCC::ISG1) {
        let Some(inputs) = parse_dxbc_sig(isg.data) else {
            return false;
        };
        for inp in inputs {
            if inp.sys_val == 7 || inp.sys_val == 23 {
                return false;
            }
            if inp.sys_val == 0 && inp.rw_mask != 0 {
                let matched = osg.iter().any(|o| {
                    o.sys_val == 0
                        && o.index == inp.index
                        && o.name.eq_ignore_ascii_case(inp.name)
                        && (o.mask & inp.mask) == inp.mask
                });
                if !matched {
                    return false;
                }
            }
        }
    }
    true
}

/// Whether the pixel stage (if present) is compatible with splitting each 3-vertex rectangle
/// into two triangles in the vertex shader: rejects `SV_PrimitiveID` (sys_val 7),
/// `SV_Barycentrics` (sys_val 23), and `AttributeAtVertex` (`SFI0` bit `0x2_0000`).
fn ps_zero_gs_rect_compatible(ps_dxil: Option<&[u8]>) -> bool {
    let Some(ps_bytes) = ps_dxil else {
        return true;
    };
    let Ok(ps) = larp_shader::Container::parse(ps_bytes) else {
        return false;
    };
    const D3D_SHADER_REQUIRES_BARYCENTRICS: u32 = 0x2_0000;
    if let Some(sfi) = ps.part(larp_shader::FourCC::SFI0) {
        let Some(flags) = sfi.data.get(0..4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else {
            return false;
        };
        if flags & D3D_SHADER_REQUIRES_BARYCENTRICS != 0 {
            return false;
        }
    }
    if let Some(isg) = ps.part(larp_shader::FourCC::ISG1) {
        let u32_at = |at: usize| -> Option<u32> {
            Some(u32::from_le_bytes(isg.data.get(at..at + 4)?.try_into().ok()?))
        };
        let Some(count) = u32_at(0).map(|v| v as usize) else { return false };
        let Some(base) = u32_at(4).map(|v| v as usize) else { return false };
        for i in 0..count {
            let Some(at) = base.checked_add(32usize.checked_mul(i).unwrap_or(usize::MAX)) else {
                return false;
            };
            let Some(sys_val) = u32_at(at + 12) else { return false };
            if sys_val == 7 || sys_val == 23 {
                return false;
            }
        }
    }
    true
}

/// A binding of a stage promoted out of the title's table at root parameter
/// `slot` (`larp_shader::emit::Promoted`), and its descriptor table, root
/// parameter `param`: a view or UAV, the slot the stage's lists hold for entry
/// `first`; samplers, `count` of them where the host's sampler heap holds the
/// table from its sampler `first` on. Port of skuza-oss/vodka v0.8.1 (da4549a)
/// promoted table bindings (`pipeline/host.rs`), GPL-3.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PromotedTable {
    pub(crate) samplers: bool,
    pub(crate) slot: u8,
    pub(crate) first: u32,
    pub(crate) count: u8,
    pub(crate) param: u32,
    /// A raw buffer (`larp_shader::emit::Promoted::raw_views`): its field of
    /// the user-data dword `USER_PROMOTED_SRV_SHIFTS`, where the bind puts the
    /// shift of the slot it binds.
    pub(crate) shift: Option<u8>,
}

/// One stage of a host pipeline and where its bindings go.
pub(crate) struct Stage {
    pub(crate) shader: Arc<Shader>,
    /// The root parameter of its user data, and its size in dwords.
    pub(crate) user_data: Option<(u32, u32)>,
    /// Root parameters of its root views: (title root parameter, ours).
    pub(crate) root_cbvs: Vec<(u8, u32)>,
    /// Its tables' constant views read as root constant buffers
    /// (`HostShader::table_cbvs`): title root parameter of the table, dword
    /// of the view in it, end of the bytes read, and ours.
    pub(crate) table_cbvs: Vec<(u8, u32, u32, u32)>,
    /// Whether those are one-view tables (a dword each) rather than root
    /// views (two): where root views would take the signature past its 64
    /// dwords.
    pub(crate) table_cbvs_tabled: bool,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    /// Root UAVs: one-view tables.
    pub(crate) root_uavs: Vec<(u8, u32)>,
    /// Its bindings promoted out of its tables (`HostShader::promoted`,
    /// `LARP_PROMOTE_BINDINGS`), a table each: what `crate::draw` binds there.
    pub(crate) promoted: Vec<PromotedTable>,
    /// A bound form's root constant views of table entries (`LARP_REPLACE_BOUND`,
    /// `crate::shader_replace::Bound::cbvs`): register (`b<reg> space1`), title root parameter of the
    /// table, entry, ours.
    pub(crate) bound_cbvs: Vec<(u8, u8, u32, u32)>,
    /// True when the root signature exceeded 64 dwords (e.g. a multi-stage graphics pipeline) and
    /// `bound_cbvs` were downgraded from 2-dword root CBVs to 1-dword one-view CBV tables.
    pub(crate) bound_cbvs_tabled: bool,
    /// Its root raw views of table entries (`Bound::srvs`): field of the shifts' dword, title root
    /// parameter of the table, entry, the bytes its program reads at most, ours.
    pub(crate) bound_srvs: Vec<(u8, u8, u32, u32, u32)>,
    /// Its place among the bound forms (`crate::shader_replace::bound_index`), for the binds' line.
    pub(crate) bound_index: Option<u8>,
    /// The program walks structures by the sites table
    /// (`larp_shader::emit::sites::listed`) and binds no host structure
    /// view: what `crate::rt::walks_bound` is told of at each bind.
    pub(crate) walks_listed: bool,
    /// Its replacement picks structures from the view heap
    /// (`crate::shader_replace::heap_structures`): each bind keeps what the
    /// heap's structure slots show (`crate::rt::heap_structures`).
    pub(crate) heap_structures: bool,
    /// The stage runs its program's quad mask variant (`Shader::quad_translated`).
    pub(crate) quad: bool,
    /// The stage runs its program's translation without its replacement,
    /// the host having refused the pipeline with it
    /// (`Shader::translate_unreplaced`, larpcity larp d490b4bc).
    pub(crate) fallback: bool,
    /// The stage runs its mesh program's variant for a pipeline without a pixel stage
    /// (`Shader::depth_trimmed`, `LARP_MESH_DEPTH_TRIM`).
    pub(crate) depth: bool,
    /// The stage runs its mesh program's vertex form (`Shader::vertex_translated`,
    /// `LARP_MESHVS=1`): the first stage of a vertex-form variant ([`HostPipeline::new_vertex`]).
    pub(crate) vertex: bool,
    /// The title's rows of thread groups one group of its program holds: 2 for a form with higher groups
    /// (`crate::shader_replace::group_rows`), else 1.
    pub(crate) group_rows: u32,
    /// What a bind reads of the stage's program ([`Plan`]).
    pub(crate) plan: Plan,
    /// Where its translation lies once a bind asked for it (`LARP_PIPELINE_ONCE=1`,
    /// [`Stage::translated`]); null before.
    translated_at: std::sync::atomic::AtomicPtr<Translated>,
}

/// What a bind of a stage reads of its program alone, laid out once when
/// the host pipeline is made (`crate::draw`'s `bind` and `table_lists`).
pub(crate) struct Plan {
    /// It reads its view tables through lists (`t<SLOT_TABLES>`).
    pub(crate) lists: bool,
    /// It reads title memory by address (`t<SLOT_MEMORY>`); it traces a
    /// host structure (a structure view's root SRV).
    pub(crate) memory: bool,
    pub(crate) structures: bool,
    /// The root SRV slots whose raw view's early bytes the shader adds
    /// (`USER_VIEW_BIAS`), one bit per slot.
    pub(crate) biased: [u64; 4],
    /// The user-data entry that holds structure view k's title address:
    /// (root parameter, dword).
    pub(crate) structure_user: [Option<(u8, u32)>; larp_shader::emit::sites::RTAS_VIEWS as usize],
    /// The used-resource entries read through tables.
    pub(crate) table_used: Vec<larp_shader::UsedResource>,
    /// The tables whose user-data dword the stage reads or whose entries it
    /// names, by root parameter in order.
    pub(crate) tables: Vec<TablePlan>,
}

/// One table of a [`Plan`].
pub(crate) struct TablePlan {
    pub(crate) slot: u8,
    /// Its used-resource entries.
    pub(crate) used: Vec<larp_shader::UsedResource>,
    /// The kind the stage names entry k as (its first used-resource entry
    /// there), for k up to the highest entry it names.
    pub(crate) named: Vec<Option<larp_shader::ResourceType>>,
    /// The entries it names, a bit each (entry k: bit k % 64 of word
    /// k / 64): what a bind tests a list's owed entries against.
    pub(crate) named_bits: Vec<u64>,
    /// The views it picks by a root constant (`root_indexed_views`).
    pub(crate) indexed: Vec<larp_shader::resource::RootIndexedView>,
    /// The entries the shader moves halves through (`half_views`), in order,
    /// each once; and their dwords as the shader gives them.
    pub(crate) halves: Vec<u32>,
    pub(crate) half_dwords: Vec<u32>,
    /// The entries whose dword the shader takes as a view's slot alone
    /// (`slot_views`), as bits (entry k is bit k % 64 of word k / 64);
    /// `every_slot`: every entry of the table. At the others a buffer
    /// view's bytes may be named by their place.
    pub(crate) slot_bits: Vec<u64>,
    pub(crate) every_slot: bool,
    /// The constant views in the table the shader reads (`constant_reads`):
    /// dword of the view, end of its reads at fixed offsets, reads at
    /// computed ones. Diagnostics builds.
    #[cfg(feature = "diagnostics")]
    pub(crate) constant_reads: Vec<(u32, u32, u32)>,
}

impl Plan {
    fn of(t: &Translated) -> Plan {
        use larp_shader::RootType;
        use larp_shader::emit::{SLOT_MEMORY, SLOT_TABLES, USER_VIEW_BIAS, sites};
        let host = &t.host;
        let mut biased = [0u64; 4];
        for u in host.user_data.iter().filter(|u| u.root == RootType::Other(USER_VIEW_BIAS)) {
            biased[usize::from(u.slot / 64)] |= 1 << (u.slot % 64);
        }
        let mut structure_user = [None; sites::RTAS_VIEWS as usize];
        for (k, user) in structure_user.iter_mut().enumerate() {
            *user = host
                .user_data
                .iter()
                .find(|u| u.root == RootType::Other(sites::USER_RTAS + k as u32))
                .map(|u| (u.slot, u.dword));
        }
        let table_used: Vec<_> = t.used.iter().filter(|u| u.root == RootType::Table).copied().collect();
        let mut slots: Vec<u8> = host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .chain(table_used.iter().map(|u| u.slot))
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let tables = slots
            .into_iter()
            .map(|slot| {
                let used: Vec<_> = table_used.iter().filter(|u| u.slot == slot).copied().collect();
                let mut named = Vec::new();
                for u in &used {
                    let k = (u.table_offset_dwords / 8) as usize;
                    if named.len() <= k {
                        named.resize(k + 1, None);
                    }
                    named[k].get_or_insert(u.kind);
                }
                let mut named_bits = vec![0u64; named.len().div_ceil(64)];
                for (k, _) in named.iter().enumerate().filter(|(_, kind)| kind.is_some()) {
                    named_bits[k / 64] |= 1 << (k % 64);
                }
                let half_dwords: Vec<u32> = host.half_views.iter().filter(|h| h.0 == slot).map(|h| h.1).collect();
                let mut halves: Vec<u32> = half_dwords.iter().map(|d| d / 8).collect();
                halves.sort_unstable();
                halves.dedup();
                TablePlan {
                    slot,
                    used,
                    named,
                    named_bits,
                    indexed: host.root_indexed_views.iter().filter(|v| v.table_slot == slot).copied().collect(),
                    halves,
                    half_dwords,
                    slot_bits: {
                        let mut bits = Vec::new();
                        for v in host.slot_views.iter().filter(|v| v.0 == slot && v.1 != larp_shader::emit::EVERY_ENTRY) {
                            let at = v.1 as usize / 64;
                            if bits.len() <= at {
                                bits.resize(at + 1, 0u64);
                            }
                            bits[at] |= 1 << (v.1 % 64);
                        }
                        bits
                    },
                    every_slot: host.slot_views.contains(&(slot, larp_shader::emit::EVERY_ENTRY)),
                    #[cfg(feature = "diagnostics")]
                    constant_reads: host
                        .constant_reads
                        .iter()
                        .filter(|r| r.0 == slot)
                        .map(|&(_, dword, end, computed)| (dword, end, computed))
                        .collect(),
                }
            })
            .collect();
        Plan {
            // (and a stage with views or UAVs promoted out of its tables, whose descriptor
            // tables are bound at the slots its lists hold)
            lists: host.root_srvs.contains(&SLOT_TABLES) || !host.promoted.views.is_empty() || !host.promoted.uavs.is_empty(),
            memory: host.root_srvs.contains(&SLOT_MEMORY),
            structures: host.root_srvs.iter().any(|&s| sites::is_rtas_slot(s)),
            biased,
            structure_user,
            table_used,
            tables,
        }
    }

    /// Whether the shader adds the early bytes of root SRV `slot`'s raw view.
    pub(crate) fn biased(&self, slot: u8) -> bool {
        self.biased[usize::from(slot / 64)] & 1 << (slot % 64) != 0
    }
}

impl Stage {
    pub(crate) fn translated(&self) -> &Translated {
        use std::sync::atomic::Ordering::{Acquire, Release};
        if !crate::smallcpu::pipeline_once() {
            return self.translation();
        }
        // SAFETY: null, or where [`Stage::translation`] found it: in a cell of the program the
        // stage holds, which is set once and never emptied.
        match unsafe { self.translated_at.load(Acquire).as_ref() } {
            Some(t) => t,
            None => {
                let t = self.translation();
                self.translated_at.store(std::ptr::from_ref(t).cast_mut(), Release);
                t
            }
        }
    }

    fn translation(&self) -> &Translated {
        if self.vertex {
            return &self.shader.vertex_translated().expect("vertex-form variants are made from vertex forms").translated;
        }
        stage_translation_of(&self.shader, self.quad, self.fallback, self.depth)
            .expect("host pipelines are made from translated shaders")
    }
}

/// The root parameters' visibility of a pipeline's first stage: the mesh stage's, the
/// vertex stage's for a vertex program and for a mesh program's vertex form (`vertex`).
/// Nothing else of the root signature differs between a mesh pipeline and its vertex-form
/// variant: the same loop makes both from lists that are the same.
fn first_visibility(mesh: bool, vertex: bool) -> D3D12_SHADER_VISIBILITY {
    if mesh && !vertex { D3D12_SHADER_VISIBILITY_MESH } else { D3D12_SHADER_VISIBILITY_VERTEX }
}

/// Whether the pixel program `dxil` reads `SV_PrimitiveID`: by its input signature
/// (`ISG1`: rows of 32 bytes, the system value at 12; 7 is the primitive's number). A
/// vertex form's primitives are numbered otherwise than a mesh program's.
fn reads_primitive_id(dxil: &[u8]) -> bool {
    let word = |at: usize| dxil.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let Some(parts) = word(28) else { return false };
    (0..parts.min(64)).filter_map(|i| word(32 + 4 * i)).any(|part| {
        if dxil.get(part..part + 4) != Some(b"ISG1") {
            return false;
        }
        let (Some(count), Some(rows)) = (word(part + 8), word(part + 12)) else { return false };
        (0..count.min(256)).any(|row| word(part + 8 + rows + 32 * row + 12) == Some(7))
    })
}

/// What a draw needs of a vertex-form variant ([`HostPipeline::vertex_form`]).
pub(crate) struct VertexDraw {
    /// The vertices of a group.
    pub(crate) vertices: u32,
    /// The class of the mesh program's first-lane reads: `a`, `b` or `c`.
    pub(crate) class: char,
    /// The draw records of that vertex count (`crate::meshvs::Fixed::records`).
    pub(crate) records: ID3D12Resource,
    /// `LARP_MESHVS_INDEXED=2`: where a call's index data comes from; `None` without, and for
    /// a program whose look-up was not read.
    pub(crate) reads: Option<crate::meshvs::feed::Reads>,
}

/// A stage's translation: its quad mask variant's with `quad`, else, with
/// `fallback`, its translation without its replacement where it is replaced
/// and that one translates, else its own.
fn stage_translation(s: &Shader, quad: bool, fallback: bool) -> Option<&Translated> {
    if quad {
        return s.quad_translated();
    }
    if fallback && let Some(t) = s.translate_unreplaced() {
        return Some(t);
    }
    s.translated()
}

/// [`stage_translation`], or with `vertex` for a mesh program its vertex form
/// (`Shader::vertex_translated`): the stages of a vertex-form variant; or with `depth` a mesh
/// stage's variant for a pipeline without a pixel stage (`Shader::depth_trimmed`).
fn variant_translation(s: &Shader, quad: bool, fallback: bool, vertex: bool, depth: bool) -> Option<&Translated> {
    if vertex && s.stage == "mesh" {
        return s.vertex_translated().ok().map(|form| &form.translated);
    }
    stage_translation_of(s, quad, fallback, depth)
}

/// [`stage_translation`], or with `depth` a mesh stage's variant for a pipeline without a
/// pixel stage (`Shader::depth_trimmed`).
fn stage_translation_of(s: &Shader, quad: bool, fallback: bool, depth: bool) -> Option<&Translated> {
    if depth && s.stage == "mesh" {
        return s.depth_trimmed();
    }
    stage_translation(s, quad, fallback)
}

/// `LARP_MESH_DEPTH_TRIM=1` (off unless set, read once): a mesh pipeline without a pixel
/// stage is made from its mesh program's variant that writes only what the rasterizer reads
/// (`Shader::depth_trimmed`).
fn mesh_depth_trim() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_MESH_DEPTH_TRIM").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("LARP_MESH_DEPTH_TRIM: mesh pipelines without a pixel stage write only what the rasterizer reads");
        }
        on
    })
}

/// Whether a pipeline of these stages takes its mesh program's variant
/// ([`mesh_depth_trim`]): one with a mesh stage and no pixel stage, neither its own nor the
/// one its quad mask variant adds (`quad`), not made again without replacements
/// (`fallback`), and only where the switch is on.
fn takes_mesh_depth(on: bool, mesh: bool, pixel: bool, quad: bool, fallback: bool) -> bool {
    on && mesh && !pixel && !quad && !fallback
}

/// Counts the pipelines made with the variant and says so at the first, and then each time
/// their number has doubled.
fn mesh_depth_taken() {
    static TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = TAKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(pipelines = n, "mesh depth trim: pipelines made with a mesh program that writes position only");
    }
}

/// Whether a pipeline the host refused is made again from its stages'
/// translations without their replacements: only on a device that is not
/// removed (a removed one refuses everything), and only where a stage is
/// replaced. Port of larpcity larp d490b4bc (#6005), GPL-3.0.
fn should_retry_without_replacement(device_healthy: bool, any_replaced: bool) -> bool {
    device_healthy && any_replaced
}

thread_local! {
    /// Set where the host refuses a root signature or pipeline on this
    /// thread ([`HostPipeline::new`]), not where one is passed over.
    static REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) struct HostPipeline {
    /// A compute pipeline (else graphics).
    pub(crate) compute: bool,
    /// A mesh pipeline (graphics without vertex input).
    pub(crate) mesh: bool,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) root: ID3D12RootSignature,
    /// Vertex, then pixel stage, or the compute stage.
    pub(crate) stages: Vec<Stage>,
    /// The vertex buffer slots it reads (bit per slot).
    pub(crate) slots: u32,
    pub(crate) inputs: Vec<Input>,
    /// How this pipeline completes console rectangles (`RectMode::None`,
    /// `RectMode::GeometryShader` via `rect_list_gs`, or `RectMode::ExpandTriangles`
    /// via `LARP_ZERO_GS_RECT=1`).
    pub(crate) rects: RectMode,
    /// Its shaders, for reports of slow submissions.
    pub(crate) name: std::sync::Arc<str>,
    /// Its depth, stencil, cull and blend state in short, for the frame
    /// listing (empty for compute).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) state: String,
    /// The title's sample count and sample mask for it (1 and all enabled for
    /// compute): what the quad sample mask is compared with
    /// (`crate::draw::State::quad_class`).
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// A quad mask variant (`super::quad_pipeline`) of a title pipeline with
    /// no pixel stage, which it was given (`super::quad_mask_stage`).
    pub(crate) quad_stage: bool,
    /// Its first bind, on one thread at a time (`super::firstbind`).
    pub(crate) first_bind: super::firstbind::FirstBind,
    /// A vertex-form variant of a mesh pipeline ([`HostPipeline::new_vertex`]): what its
    /// draws need. `None` for every other pipeline.
    pub(crate) vertex_form: Option<VertexDraw>,
    /// What the card's time spent in it goes under (`crate::cardzones::pipeline`): made at its
    /// first mark and kept for the run.
    pub(crate) card_name: std::sync::OnceLock<&'static str>,
    /// The title's depth bias for it where `pso` was made without it
    /// ([`dynamic_bias_on`]): every bind sets it on the list after the
    /// pipeline (`crate::draw`'s `bind`). `None`: `pso` has its own.
    pub(crate) bias: Option<DepthBias>,
    /// Its depth compare where its draws may be recorded in another order
    /// among themselves (`GraphicsState::depth_sort_func`, no stage that
    /// stores, not a quad mask variant); 0 otherwise.
    pub(crate) depth_sort: u8,
    /// Counts it among the host pipelines alive ([`alive`]); held for its
    /// drop.
    #[allow(dead_code)]
    pub(crate) alive: Alive,
    /// What its programs can reach, for the drain diet
    /// (`crate::draindiet::glue`): none with `LARP_DRAINDIET` unset.
    pub(crate) dd: Option<Box<crate::draindiet::glue::ProgramClass>>,
}

/// Host pipelines alive (graphics and mesh, compute) and the bytes of the
/// blobs they were created with or gave (`super::blobs::made_note` on the
/// making thread; 0 where none was got): what the driver's shader heap
/// holds grows with them (BACKLOG 1r).
static ALIVE: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// One host pipeline's part in [`ALIVE`], taken back when it is let go.
pub(crate) struct Alive {
    compute: bool,
    bytes: u64,
    /// What its pipeline is counted or shared under (`super::dedup`; none
    /// with `LARP_PSO_DEDUP` unset).
    share: Option<Box<(String, usize)>>,
}

impl Alive {
    /// Made on the thread that just created the pipeline's state.
    pub(crate) fn new(compute: bool) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        let bytes = super::blobs::made_note().0;
        ALIVE[usize::from(compute)].fetch_add(1, Relaxed);
        ALIVE[2].fetch_add(bytes, Relaxed);
        Self { compute, bytes, share: super::dedup::taken() }
    }
}

impl Alive {
    /// The bytes of the blob its pipeline was created with or gave, as
    /// counted in [`ALIVE`] (the cap on live host pipelines,
    /// `super::make::heapcap`).
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// The bytes of the blobs of the host pipelines alive ([`ALIVE`]).
pub(crate) fn alive_bytes() -> u64 {
    ALIVE[2].load(std::sync::atomic::Ordering::Relaxed)
}

impl Drop for Alive {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        ALIVE[usize::from(self.compute)].fetch_sub(1, Relaxed);
        ALIVE[2].fetch_sub(self.bytes, Relaxed);
        if let Some(share) = &self.share {
            super::dedup::released(share);
        }
    }
}

/// "pipelines alive: N graphics, M compute, X MB of blobs", for the
/// minute's line and the removal's.
pub(crate) fn alive() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    format!(
        "host pipelines alive: {} graphics, {} compute, {:.0} MB of their blobs",
        ALIVE[0].load(Relaxed),
        ALIVE[1].load(Relaxed),
        ALIVE[2].load(Relaxed) as f64 / 1e6
    )
}

/// Logs a pipeline that gets no host pipeline, once per reason.
fn refuse(reason: &'static str, shaders: &[Arc<Shader>]) -> Option<HostPipeline> {
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::warn!(?shaders, "host pipeline: none for this pipeline, {reason}");
    }
    None
}

/// [`HostPipeline::depth_sort`] of a graphics or mesh pipeline.
fn depth_sort_of(g: &GraphicsState, quad: bool, stages: &[Stage]) -> u8 {
    let stores = |s: &Stage| {
        let t = s.translated();
        t.stores || t.stores_by_address || t.stores_images
    };
    if quad || stages.iter().any(stores) { 0 } else { g.depth_sort_func() }
}

impl HostPipeline {
    /// The last three steps of `super::ask` (`step` 0 to 2): what a bind reads of its stages. A
    /// hint only.
    pub(super) fn ask(&self, step: usize) {
        use crate::recordcpu::ask;
        use windows::core::Interface;
        fn first<T>(v: &[T]) {
            if !v.is_empty() {
                ask(v.as_ptr(), 1);
            }
        }
        if step == 0 {
            ask(self.stages.as_ptr(), self.stages.len());
            // (The host's object: what lies there is the runtime's, asked for and not read.)
            ask(self.pso.as_raw().cast::<[u64; 16]>(), 1);
            return;
        }
        for stage in &self.stages {
            // SAFETY: null, or the stage's own translation ([`Stage::translated`]).
            let t = unsafe { stage.translated_at.load(std::sync::atomic::Ordering::Acquire).as_ref() };
            let tables = &stage.plan.tables;
            if step == 1 {
                ask(tables.as_ptr(), tables.len().min(8));
                ask(&stage.shader.stage, 1);
                if let Some(t) = t {
                    ask(&t.stores, 1);
                    ask(&t.host.user_data, 1);
                    ask(&t.host.half_views, 1);
                }
                first(&stage.root_cbvs);
                first(&stage.root_srvs);
                first(&stage.table_cbvs);
                first(&stage.bound_cbvs);
                first(&stage.bound_srvs);
                first(&stage.promoted);
            } else {
                if let Some(t) = t {
                    ask(t.host.user_data.as_ptr(), t.host.user_data.len().min(8));
                }
                for table in tables.iter().take(8) {
                    first(&table.named_bits);
                    first(&table.slot_bits);
                }
            }
        }
    }

    /// A host pipeline for vertex and pixel shaders with the graphics
    /// state `g`, or for one compute shader. With `quad`, the quad mask
    /// variant of the graphics one (`super::quad_pipeline`).
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, quad: bool) -> Option<HostPipeline> {
        REFUSED.with(|r| r.set(false));
        if let Some(made) = Self::new_once(shaders, g, quad, false, false) {
            return Some(made);
        }
        if !REFUSED.with(|r| r.get()) {
            return None;
        }
        // Refused with a replacement (`crate::shader_replace`): once more
        // from the translations, so that the draws are not lost.
        let any_replaced = shaders.iter().any(|s| s.translate_unreplaced().is_some());
        // SAFETY: a plain query of the live device.
        let healthy = host().is_some_and(|h| unsafe { h.device.GetDeviceRemovedReason() }.is_ok());
        if !should_retry_without_replacement(healthy, any_replaced) {
            return None;
        }
        // (or past 64 root-signature DWORDs with bindings promoted out of tables, said where
        // it is found: made again from the translations without them)
        if shaders.iter().any(|s| s.translated().is_some_and(|t| t.replaced)) {
            tracing::warn!(?shaders, "host pipeline: refused with a shader replacement, made again from the translations");
        }
        Self::new_once(shaders, g, quad, true, false)
    }

    /// The vertex-form variant of a mesh pipeline (`LARP_MESHVS=1`, `super::vertex`): its
    /// mesh program's vertex form in the vertex stage, the group word as its one input, and
    /// every other state the mesh pipeline's (with `quad`, its quad mask variant's). Or why
    /// there is none: the program has no vertex form, the pipeline has what a vertex form
    /// cannot stand for, or the host refused it. It is not made again without a replacement:
    /// its draws take the mesh form then.
    pub(crate) fn new_vertex(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, quad: bool) -> Result<HostPipeline, String> {
        let ms = shaders.iter().find(|s| s.stage == "mesh").ok_or("no mesh stage")?;
        let form = ms.vertex_translated().map_err(|why| format!("no vertex form: {why}"))?;
        let g = g.ok_or("graphics state not kept")?;
        if g.rasterizer.ConservativeRaster != D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF {
            return Err("conservative rasterisation".to_owned());
        }
        if let Some(ps) = shaders.iter().find(|s| s.stage == "pixel") {
            let pixel = stage_translation(ps, quad, false).ok_or("its pixel program does not translate")?;
            if reads_primitive_id(&pixel.host.dxil) {
                return Err("its pixel program reads the primitive's number".to_owned());
            }
        }
        crate::meshvs::records(form.vertices)?;
        Self::new_once(shaders, Some(g), quad, false, true).ok_or_else(|| "the host refused it".to_owned())
    }

    /// `vertex`: the vertex-form variant ([`HostPipeline::new_vertex`]); false for every
    /// pipeline made without `LARP_MESHVS=1`.
    fn new_once(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        fallback: bool,
        vertex: bool,
    ) -> Option<HostPipeline> {
        // The queue left on a removed device is not made.
        if crate::host::lost() {
            return None;
        }
        let _zone = larp_tracy::zone!("host pipeline", "{shaders:?}");
        // For the report when the host device is removed: what this thread
        // has on disk from here on.
        super::blobs::label(format!("{shaders:?}"));
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none()
            && shaders
                .iter()
                .any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh"))
        {
            return refuse(
                "only vertex, mesh, pixel and compute stages are translated",
                shaders,
            );
        }
        let mesh = find("mesh");
        if vertex && mesh.is_none() {
            return None;
        }
        if quad && compute.is_some() {
            return refuse("a quad mask variant of a compute pipeline", shaders);
        }
        // The variant's pixel stage where the pipeline has none.
        let quad_stage = match (quad, find("pixel"), mesh.or(find("vertex"))) {
            (true, None, Some(first)) => Some(super::quad_mask_stage(first, fallback)?),
            _ => None,
        };
        // Each stage, and whether it runs its program's quad mask variant.
        let stages = if let Some(cs) = compute {
            vec![(cs, D3D12_SHADER_VISIBILITY_ALL, false)]
        } else {
            let first = match (mesh, find("vertex")) {
                (Some(ms), _) => (ms, first_visibility(true, vertex), false),
                (None, Some(vs)) => (vs, first_visibility(false, vertex), false),
                (None, None) => return refuse("no vertex or mesh shader", shaders),
            };
            let mut stages = vec![first];
            stages.extend(find("pixel").map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL, quad)));
            stages.extend(quad_stage.as_ref().map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL, false)));
            stages
        };
        if mesh.is_some() && !host()?.mesh_shaders() {
            return refuse("the host GPU has no mesh shaders (or no shader model 6.6)", shaders);
        }
        // (`LARP_MESH_DEPTH_TRIM`; false without it, and nothing below changes)
        let depth = !vertex
            && takes_mesh_depth(mesh_depth_trim(), mesh.is_some(), find("pixel").is_some(), quad, fallback)
            && mesh.is_some_and(|ms| ms.depth_trimmed().is_some());
        for &(s, _, quad) in &stages {
            variant_translation(s, quad, fallback, vertex, depth)?;
        }
        let host = host()?;

        // The root signature the translated shaders' bindings define.
        let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
        // The ranges table parameters point at, alive until the root
        // signature is made.
        let mut ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
        let mut samplers = Vec::new();
        let mut bound = Vec::new();
        // Where the driver keeps the static samplers (`super::samplers`).
        let mut places = Vec::new();
        for &(shader, visibility, quad) in &stages {
            let translated = variant_translation(shader, quad, fallback, vertex, depth)?;
            let t = &translated.host;
            let mut stage = Stage {
                shader: shader.clone(),
                user_data: None,
                root_cbvs: Vec::new(),
                table_cbvs: Vec::new(),
                table_cbvs_tabled: false,
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                promoted: Vec::new(),
                bound_cbvs: Vec::new(),
                bound_cbvs_tabled: false,
                bound_srvs: Vec::new(),
                bound_index: None,
                walks_listed: !t.root_srvs.iter().any(|&s| larp_shader::emit::sites::is_rtas_slot(s))
                    && u64::from_str_radix(&shader.hash, 16).is_ok_and(larp_shader::emit::sites::listed),
                heap_structures: !(fallback && shader.translate_unreplaced().is_some())
                    && crate::shader_replace::heap_structures(&shader.hash),
                quad,
                fallback: fallback && !quad && shader.translate_unreplaced().is_some(),
                depth: depth && shader.stage == "mesh",
                vertex: vertex && shader.stage == "mesh",
                group_rows: crate::shader_replace::group_rows(&t.dxil, translated.threads),
                plan: Plan::of(translated),
                translated_at: Default::default(),
            };
            let dwords = t.user_data_dwords();
            if dwords > 0 {
                stage.user_data = Some((params.len() as u32, dwords));
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: USER_DATA_SPACE,
                            Num32BitValues: dwords,
                        },
                    },
                    ShaderVisibility: visibility,
                });
            }
            for (slots, kind, out) in [
                (
                    &t.root_cbvs,
                    D3D12_ROOT_PARAMETER_TYPE_CBV,
                    &mut stage.root_cbvs,
                ),
                (
                    &t.root_srvs,
                    D3D12_ROOT_PARAMETER_TYPE_SRV,
                    &mut stage.root_srvs,
                ),
                (
                    &t.root_uavs,
                    D3D12_ROOT_PARAMETER_TYPE_UAV,
                    &mut stage.root_uavs,
                ),
            ] {
                for &slot in slots {
                    let uav = kind == D3D12_ROOT_PARAMETER_TYPE_UAV;
                    // A one-view table: the title's root UAVs, a view of
                    // the buffer's host copy whose size bounds the shader's
                    // writes, and our table lists (`SLOT_TABLES`), which the
                    // view of the scratch chunk bounds. Everything else is a
                    // root descriptor: the title's root SRVs and constant
                    // views, at their bytes in the host copy
                    // (`crate::draw`), and ours (the tables of strides and
                    // of raw view shifts, the directory of title memory by
                    // address and its fault notes, ray tracing's).
                    let tabled = if uav {
                        !(slot == larp_shader::emit::SLOT_FAULTS
                            || slot == larp_shader::emit::sites::SLOT_RT_COUNTS
                            || crate::rt::is_positions_slot(slot))
                    } else {
                        kind == D3D12_ROOT_PARAMETER_TYPE_SRV && slot == larp_shader::emit::SLOT_TABLES
                    };
                    if tabled {
                        ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                            RangeType: if uav {
                                D3D12_DESCRIPTOR_RANGE_TYPE_UAV
                            } else {
                                D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                            },
                            NumDescriptors: 1,
                            BaseShaderRegister: u32::from(slot),
                            RegisterSpace: ROOT_CBV_SPACE,
                            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                                | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                            OffsetInDescriptorsFromTableStart: 0,
                        }));
                        let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last()?;
                        out.push((slot, params.len() as u32));
                        params.push(D3D12_ROOT_PARAMETER1 {
                            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                                    NumDescriptorRanges: 1,
                                    pDescriptorRanges: range,
                                },
                            },
                            ShaderVisibility: visibility,
                        });
                        continue;
                    }
                    out.push((slot, params.len() as u32));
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
            // The tables' constant views read as root constant buffers:
            // `b<n>` in their space, bound at their bytes (`crate::draw`).
            for (n, &(slot, dword, end)) in t.table_cbvs.iter().enumerate() {
                stage.table_cbvs.push((slot, dword, end, params.len() as u32));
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
            // The bindings promoted out of its tables: a descriptor table each, in their
            // space, as volatile as the heap they stand for (`crate::draw` binds them).
            let promoted = &t.promoted;
            let tables = promoted
                .views
                .iter()
                .map(|&(reg, slot, entry)| (D3D12_DESCRIPTOR_RANGE_TYPE_SRV, reg, slot, entry, 1))
                .chain(promoted.uavs.iter().map(|&(reg, slot, entry)| (D3D12_DESCRIPTOR_RANGE_TYPE_UAV, reg, slot, entry, 1)))
                .chain(promoted.samplers.iter().map(|&(reg, slot, first, count)| (D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER, reg, slot, first, count)));
            for (kind, reg, slot, first, count) in tables {
                let samplers = kind == D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER;
                ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                    RangeType: kind,
                    NumDescriptors: u32::from(count),
                    BaseShaderRegister: u32::from(reg),
                    RegisterSpace: larp_shader::emit::PROMOTED_TABLE_SRV_SPACE,
                    Flags: if samplers {
                        D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                    } else {
                        D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
                    },
                    OffsetInDescriptorsFromTableStart: 0,
                }));
                let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last()?;
                // (a bound form's raw buffer reads its shift in field `15 - register`, vodka's
                // layout; the translator's promoted ones in field `register`)
                let shift = (kind == D3D12_DESCRIPTOR_RANGE_TYPE_SRV && reg < promoted.raw_views)
                    .then(|| if translated.bound.is_some() { 15 - reg } else { reg });
                stage.promoted.push(PromotedTable { samplers, slot, first, count, param: params.len() as u32, shift });
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: range },
                    },
                    ShaderVisibility: visibility,
                });
            }
            // A bound form's root views of table entries (`LARP_REPLACE_BOUND`): root constant
            // views `b<register>` and raw views `t<register>` in the root views' space, bound at
            // their entries' views (`crate::draw`), as volatile as the other root views.
            if let Some(b) = translated.bound {
                let views = b.cbvs.iter().map(|&(reg, slot, entry)| (D3D12_ROOT_PARAMETER_TYPE_CBV, reg, slot, entry, 0));
                let raw = b.srvs.iter().map(|&(reg, slot, entry, need)| (D3D12_ROOT_PARAMETER_TYPE_SRV, reg, slot, entry, need));
                for (kind, reg, slot, entry, need) in views.chain(raw) {
                    let param = params.len() as u32;
                    if kind == D3D12_ROOT_PARAMETER_TYPE_CBV {
                        stage.bound_cbvs.push((reg, slot, entry, param));
                    } else {
                        stage.bound_srvs.push((reg - larp_shader::emit::PROMOTED_SRV_BASE, slot, entry, need, param));
                    }
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: kind,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: u32::from(reg),
                                RegisterSpace: ROOT_CBV_SPACE,
                                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                            },
                        },
                        ShaderVisibility: visibility,
                    });
                }
                stage.bound_index = crate::shader_replace::bound_index(&shader.hash);
                // Entries of its one-view tables its program's layout does not name: their lists
                // hold no slot made for them, so those read the null slot (`crate::draw`).
                let named = |slot: u8, entry: u32| {
                    stage.plan.tables.iter().any(|t| t.slot == slot && t.named.get(entry as usize).is_some_and(Option::is_some))
                };
                let unnamed: Vec<String> = b
                    .tsrvs
                    .iter()
                    .map(|t| ('t', t.0, t.1, t.2))
                    .chain(b.tuavs.iter().map(|u| ('u', u.0, u.1, u.2)))
                    .filter(|&(_, _, slot, entry)| !named(slot, entry))
                    .map(|(class, reg, slot, entry)| format!("{class}{reg}={slot}/{entry}"))
                    .collect();
                static WARNED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
                let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
                if !unnamed.is_empty() && !warned.contains(&shader.hash) {
                    warned.push(shader.hash.clone());
                    tracing::warn!(
                        hash = %shader.hash,
                        entries = %unnamed.join(" "),
                        "bound form (LARP_REPLACE_BOUND): one-view tables of entries its program's layout does not name; \
                         they may read the null slot"
                    );
                }
            }
            // Anisotropy with a point mip filter as the device takes it (`sampler::host_filter`).
            let statics: Vec<_> = t
                .static_samplers
                .iter()
                .map(|s| larp_shader::emit::StaticSampler { filter: crate::sampler::host_filter(s.filter), ..*s })
                .collect();
            places.extend(super::samplers::places(&host.device, &statics));
            for (n, s) in statics.iter().enumerate() {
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
            bound.push(stage);
        }
        // The root signature's size: 64 dwords at most (a root view takes
        // two, a table one, root constants one each).
        let size = |params: &[D3D12_ROOT_PARAMETER1]| -> u32 {
            params
                .iter()
                .map(|p| match p.ParameterType {
                    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => unsafe { p.Anonymous.Constants.Num32BitValues },
                    D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => 1,
                    _ => 2,
                })
                .sum()
        };
        let mut dwords = size(&params);
        // Past it, the tables' constant views go through one-view tables
        // (`crate::draw` writes their views): a dword each. Some of the
        // title's vertex and pixel pairs take 58 dwords without them.
        if dwords > 64 {
            for stage in &mut bound {
                if stage.table_cbvs.is_empty() {
                    continue;
                }
                stage.table_cbvs_tabled = true;
                for (n, &(_, _, _, param)) in stage.table_cbvs.iter().enumerate() {
                    ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                        NumDescriptors: 1,
                        BaseShaderRegister: n as u32,
                        RegisterSpace: larp_shader::emit::TABLE_CBV_SPACE,
                        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                        OffsetInDescriptorsFromTableStart: 0,
                    }));
                    let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last()?;
                    let p = &mut params[param as usize];
                    p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
                    p.Anonymous = D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: range },
                    };
                }
            }
            dwords = size(&params);
        }
        // Still past 64 dwords with bound forms' root CBVs (e.g. a two-stage graphics pipeline
        // where VS/MS + PS share the 64-dword budget): downgrade each bound root CBV to a one-view
        // CBV table (`draw::State::table_cbv_table`), saving 1 dword per CBV.
        if dwords > 64 {
            for stage in &mut bound {
                if stage.bound_cbvs.is_empty() {
                    continue;
                }
                stage.bound_cbvs_tabled = true;
                for &(reg, _, _, param) in &stage.bound_cbvs {
                    ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                        NumDescriptors: 1,
                        BaseShaderRegister: u32::from(reg),
                        RegisterSpace: ROOT_CBV_SPACE,
                        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                        OffsetInDescriptorsFromTableStart: 0,
                    }));
                    let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last()?;
                    let p = &mut params[param as usize];
                    p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
                    p.Anonymous = D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: range },
                    };
                }
            }
            dwords = size(&params);
        }
        // Still past it with bindings promoted out of tables (`LARP_PROMOTE_BINDINGS`; each
        // stage keeps to its share, but a pair need not): made again from the translations
        // without them (`Shader::translate_unreplaced`, as for a refused replacement).
        // (a bound form's root views of table entries with them, `LARP_REPLACE_BOUND`)
        let promoted: usize = bound.iter().map(|s| s.promoted.len() + s.bound_cbvs.len() + s.bound_srvs.len()).sum();
        if dwords > 64 && promoted > 0 && !fallback {
            static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
                tracing::info!(
                    ?shaders,
                    dwords,
                    promoted,
                    "host root signature: past 64 dwords with bindings promoted out of tables, made again without them"
                );
            }
            REFUSED.with(|r| r.set(true));
            return None;
        }
        for s in bound.iter().filter(|s| s.bound_index.is_some()) {
            static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if !said.contains(&s.shader.hash) {
                said.push(s.shader.hash.clone());
                tracing::info!(
                    hash = %s.shader.hash,
                    stage = s.shader.stage,
                    dwords,
                    root_cbvs = s.bound_cbvs.len(),
                    cbvs_tabled = s.bound_cbvs_tabled,
                    root_srvs = s.bound_srvs.len(),
                    tables = s.promoted.len(),
                    "bound form (LARP_REPLACE_BOUND): its first pipeline's root signature (64 dwords at most)"
                );
            }
        }
        let table_cbvs: usize = bound.iter().map(|s| s.table_cbvs.len()).sum();
        if bound.iter().any(|s| s.table_cbvs_tabled) {
            static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
                tracing::info!(?shaders, dwords, table_cbvs, "host root signature: tables' constant views as one-view tables (64 dwords at most)");
            }
        }
        let (root, mut root_blob) = match root_signature(&host.device, &params, &samplers, compute.is_some()) {
            Ok(root) => root,
            Err(e) if crate::host::creation_lost(&e, "a root signature's creation") => return None,
            Err(e) => {
                tracing::warn!(error = %e, ?shaders, dwords, table_cbvs, "host root signature: refused");
                REFUSED.with(|r| r.set(true));
                return None;
            }
        };
        // Only names the cached blobs from here on.
        root_blob.extend(places);
        let code = |i: usize| {
            stages.get(i).and_then(|&(s, _, quad)| variant_translation(s, quad, fallback, vertex, depth)).map_or(
                D3D12_SHADER_BYTECODE::default(),
                |t| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: t.host.dxil.as_ptr().cast(),
                    BytecodeLength: t.host.dxil.len(),
                },
            )
        };
        if compute.is_some() {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // SAFETY: a borrowed pointer the description never releases.
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: code(0),
                ..Default::default()
            };
            let name = super::blobs::name("compute", &root_blob, &[&code_bytes(&code(0))], "");
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let made = super::blobs::pipeline(
                &host.device,
                &name,
                "compute",
                // SAFETY: the description points at live data; the cached
                // blob outlives the call.
                // (inside the AMD compiler guard on AMD hosts, `super::compiler_guard`)
                |cached| unsafe {
                    let desc = with_cached(&desc, cached, |d, c| d.CachedPSO = c);
                    super::compiler_guard::create(super::compiler_guard::Desc::Compute(&host.device, &desc))
                },
            );
            let pso = match made {
                Ok(pso) => pso,
                Err(e) if crate::host::creation_lost(&e, "a compute pipeline's creation") => return None,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                    REFUSED.with(|r| r.set(true));
                    host.log_messages();
                    return None;
                }
            };
            tracing::trace!(?shaders, "host pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                dd: crate::draindiet::glue::class_made(&bound, true, || super::census_names(shaders)),
                compute: true,
                mesh: false,
                pso,
                root,
                stages: bound,
                name: format!("{shaders:?}").into(),
                slots: 0,
                inputs: Vec::new(),
                rects: RectMode::None,
                state: String::new(),
                samples: 1,
                sample_mask: u32::MAX,
                quad_stage: false,
                first_bind: Default::default(),
                vertex_form: None,
                card_name: std::sync::OnceLock::new(),
                bias: None,
                depth_sort: 0,
                alive: Alive::new(true),
            });
        }
        let Some(g) = g else {
            return refuse("graphics state not kept (plain description)", shaders);
        };
        let depth_bounds = if g.depth_bounds {
            if host.depth_bounds() {
                true
            } else {
                static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                    tracing::warn!(
                        "depth bounds test: a pipeline enables it and the host GPU does not support it, its draws pass \
                         at every depth"
                    );
                }
                false
            }
        } else {
            false
        };
        // The variant's sample mask: all enabled, the quad mask in its place.
        let sample_mask = if quad { u32::MAX } else { g.sample_mask };
        // The rasterizer state as the host is given it: without a depth
        // bias its draws set (`dynamic_bias_on`), as the title gave it
        // otherwise. The blob's name follows what the host is given.
        let mut form = g.host_form(dynamic_bias_on()).taken_up();
        let mut state = g.host_text(&form, quad);
        if mesh.is_some() && !vertex {
            // "triangles": the stream names its topology (`mesh_pipeline`).
            let name = |state: &str| {
                super::blobs::name("mesh triangles", &root_blob, &[&code_bytes(&code(0)), &code_bytes(&code(1))], state)
            };
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let mut made = mesh_pipeline(&host.device, &root, code(0), code(1), g, &form, sample_mask, depth_bounds, &name(&state));
            if let Err(e) = &made
                && form.bias.is_some()
                && !super::blobs::passed_over()
            {
                // Refused without its bias: once more with it, as without the switch.
                tracing::warn!(error = %e, ?shaders, "host mesh pipeline: refused without its depth bias, made again with it");
                form.refused();
                host.log_messages();
                form = g.host_form(false);
                state = g.host_text(&form, quad);
                made = mesh_pipeline(&host.device, &root, code(0), code(1), g, &form, sample_mask, depth_bounds, &name(&state));
            }
            let pso = match made {
                Ok(pso) => pso,
                // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
                Err(_) if super::blobs::passed_over() => return None,
                Err(e) if crate::host::creation_lost(&e, "a mesh pipeline's creation") => return None,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host mesh pipeline: refused");
                    REFUSED.with(|r| r.set(true));
                    form.refused();
                    host.log_messages();
                    return None;
                }
            };
            tracing::trace!(?shaders, "host mesh pipeline: made");
            if depth {
                mesh_depth_taken();
            }
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                dd: crate::draindiet::glue::class_made(&bound, false, || super::census_names(shaders)),
                compute: false,
                mesh: true,
                pso,
                root,
                depth_sort: depth_sort_of(g, quad, &bound),
                stages: bound,
                name: format!("{shaders:?}").into(),
                slots: 0,
                inputs: Vec::new(),
                rects: RectMode::None,
                state: String::new(),
                samples: g.samples.Count.max(1),
                sample_mask: g.sample_mask,
                quad_stage: quad_stage.is_some(),
                first_bind: Default::default(),
                vertex_form: None,
                card_name: std::sync::OnceLock::new(),
                bias: form.made(),
                alive: Alive::new(false),
            });
        }
        // A vertex-form variant: the group word for each instance is its one input, and it
        // draws triangle lists (`crate::meshvs::Fixed`).
        let group_input = [crate::meshvs::group_input()];
        let vertex_form = if vertex {
            let mesh = mesh?;
            let form = mesh.vertex_translated().ok()?;
            let records = crate::meshvs::records(form.vertices).ok()?;
            // (by the mesh form's user data: the vertex form leaves out what it does not read)
            let reads = if crate::meshvs::feed::asked() {
                mesh.translated().and_then(|t| crate::meshvs::feed::Reads::of(&mesh.hash, &t.host))
            } else {
                None
            };
            Some(VertexDraw { vertices: form.vertices, class: form.class, records, reads })
        } else {
            None
        };

        // A pipeline the title makes for rectangles gets either zero-GS vertex expansion
        // (`LARP_ZERO_GS_RECT=1`, off by default) when eligible, or the geometry stage that
        // completes each one from the three vertices the vertex shader made. Without either
        // (refused here or by the host) the draws fall back on what `draw` does for rectangles.
        let mut rect_gs = None;
        let mut zero_gs_vs: Option<&[u8]> = None;
        let mut zero_gs_replaced = false;
        if g.topology.0 == RECTANGLES && !vertex {
            let ps = stages.get(1).and_then(|&(s, _, quad)| stage_translation(s, quad, fallback));
            let ps_dxil = ps.map(|t| &t.host.dxil[..]);
            if let Some(vs_t) = stage_translation(stages[0].0, false, fallback)
                && vs_t.replaced
                && ZERO_GS_RECT_VS.binary_search(&stages[0].0.hash.as_str()).is_ok()
            {
                if zero_gs_rect_eligible(&stages[0].0.hash, vs_t.replaced, &vs_t.host.dxil, ps_dxil) {
                    zero_gs_vs = Some(&vs_t.host.dxil[..]);
                    zero_gs_replaced = true;
                } else {
                    tracing::warn!(
                        ?shaders,
                        "host pipeline: zero-GS rect replacement VS incompatible with PS, retrying without replacement"
                    );
                    REFUSED.with(|r| r.set(true));
                    return None;
                }
            } else if zero_gs_rect_enabled()
                && g.inputs.is_empty()
                && ps_zero_gs_rect_compatible(ps_dxil)
                && let Ok(rvs) = stages[0].0.rect_vs_translated()
            {
                zero_gs_vs = Some(&rvs.host.dxil[..]);
            }
            if zero_gs_vs.is_none() {
                let vs = &stage_translation(stages[0].0, false, fallback)?.host.dxil;
                match larp_shader::emit::rect_list_gs(vs, ps_dxil) {
                    Ok(gs) => rect_gs = Some(gs),
                    Err(e) => tracing::warn!(error = %e, ?shaders, "rectangle geometry stage: not made, the draws fall back"),
                }
            }
        }
        let vs_code = match zero_gs_vs {
            Some(bytes) => D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            None => code(0),
        };
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: vs_code,
            PS: code(1),
            GS: rect_gs.as_ref().map_or(D3D12_SHADER_BYTECODE::default(), |gs| {
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: gs.as_ptr().cast(),
                    BytecodeLength: gs.len(),
                }
            }),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: sample_mask,
            RasterizerState: form.rasterizer,
            DepthStencilState: g.depth,
            InputLayout: if vertex {
                D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: group_input.as_ptr(), NumElements: 1 }
            } else if zero_gs_replaced {
                D3D12_INPUT_LAYOUT_DESC::default()
            } else {
                D3D12_INPUT_LAYOUT_DESC {
                    pInputElementDescs: g.inputs.as_ptr(),
                    NumElements: g.inputs.len() as u32,
                }
            },
            IBStripCutValue: if vertex { D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED } else { g.strip_cut },
            // The console's rectangle and quad types draw as triangles on
            // the host (see `draw`).
            PrimitiveTopologyType: match g.topology.0 {
                _ if vertex => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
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
        // A pipeline with the geometry stage (or zero-GS rect expansion) has a name of its
        // own on disk; the others keep theirs.
        let name = |gs: Option<&Vec<u8>>, zgs: Option<&[u8]>, state: &str| match (gs, zgs) {
            (Some(gs), _) => super::blobs::name(
                "graphics rectangles",
                &root_blob,
                &[&code_bytes(&code(0)), &code_bytes(&code(1)), &gs[..]],
                state,
            ),
            (None, Some(zvs)) => super::blobs::name(
                "graphics rectangles zero-gs",
                &root_blob,
                &[zvs, &code_bytes(&code(1))],
                state,
            ),
            (None, None) if vertex => {
                super::blobs::name("graphics of a mesh program", &root_blob, &[&code_bytes(&code(0)), &code_bytes(&code(1))], state)
            }
            (None, None) => super::blobs::name("graphics", &root_blob, &[&code_bytes(&code(0)), &code_bytes(&code(1))], state),
        };
        let make = |desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, name: &str| {
            if depth_bounds {
                return graphics_depth_bounds_pipeline(&host.device, &root, desc, g.depth1(), name);
            }
            super::blobs::pipeline(
                &host.device,
                name,
                "graphics",
                // SAFETY: the description points at live data; the cached
                // blob outlives the call.
                // (inside the AMD compiler guard on AMD hosts, `super::compiler_guard`)
                |cached| unsafe {
                    let desc = with_cached(desc, cached, |d, c| d.CachedPSO = c);
                    super::compiler_guard::create(super::compiler_guard::Desc::Graphics(&host.device, &desc))
                },
            )
        };
        // Before the host compiles it: a crash in the driver's compiler
        // leaves this line without the "made" line after it.
        tracing::trace!(?shaders, "host pipeline: creating");
        let mut made = make(&desc, &name(rect_gs.as_ref(), zero_gs_vs, &state));
        if made.is_err() && super::blobs::passed_over() {
            // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
            return None;
        }
        if made.is_err() && zero_gs_vs.is_some() && !zero_gs_replaced {
            // The host refused the zero-GS variant: fall back to normal VS + rect_list_gs (or none).
            tracing::warn!(?shaders, "host pipeline: refused with zero-GS rect VS, falling back to rect_list_gs");
            host.log_messages();
            zero_gs_vs = None;
            desc.VS = code(0);
            let ps = stages.get(1).and_then(|&(s, _, quad)| stage_translation(s, quad, fallback));
            if let Some(vs) = stage_translation(stages[0].0, false, fallback)
                && let Ok(gs) = larp_shader::emit::rect_list_gs(&vs.host.dxil, ps.map(|t| &t.host.dxil[..]))
            {
                desc.GS = D3D12_SHADER_BYTECODE {
                    pShaderBytecode: gs.as_ptr().cast(),
                    BytecodeLength: gs.len(),
                };
                rect_gs = Some(gs);
            }
            made = make(&desc, &name(rect_gs.as_ref(), None, &state));
        }
        if made.is_err() && rect_gs.is_some() {
            // The host refused the geometry stage: once more without it.
            tracing::warn!(?shaders, "host pipeline: refused with the rectangle geometry stage, made again without it");
            host.log_messages();
            desc.GS = D3D12_SHADER_BYTECODE::default();
            rect_gs = None;
            made = make(&desc, &name(None, None, &state));
        }
        if let Err(e) = &made
            && form.bias.is_some()
            && !super::blobs::passed_over()
        {
            // Refused without its bias: once more with it, as without the switch.
            tracing::warn!(error = %e, ?shaders, "host pipeline: refused without its depth bias, made again with it");
            form.refused();
            host.log_messages();
            form = g.host_form(false);
            state = g.host_text(&form, quad);
            desc.RasterizerState = form.rasterizer;
            desc.Flags = form.flags;
            made = make(&desc, &name(rect_gs.as_ref(), zero_gs_vs, &state));
            if made.is_err() && super::blobs::passed_over() {
                return None;
            }
        }
        let pso = match made {
            Ok(pso) => pso,
            Err(e) if crate::host::creation_lost(&e, "a graphics pipeline's creation") => return None,
            Err(e) => {
                tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                REFUSED.with(|r| r.set(true));
                form.refused();
                host.log_messages();
                return None;
            }
        };
        tracing::trace!(?shaders, "host pipeline: made");
        crate::host::name(&pso, || format!("{shaders:?}"));
        tracing::trace!(
            ?shaders,
            depth = ?g.depth,
            depth_bounds,
            dsv = g.depth_format.0,
            targets = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
            blend = ?g.blend.RenderTarget[0],
            cull = g.rasterizer.CullMode.0,
            "host pipeline: graphics state"
        );
        Some(HostPipeline {
            dd: crate::draindiet::glue::class_made(&bound, false, || super::census_names(shaders)),
            compute: false,
            mesh: false,
            pso,
            root,
            depth_sort: depth_sort_of(g, quad, &bound),
            stages: bound,
            name: format!("{shaders:?}").into(),
            slots: if vertex || zero_gs_replaced { 0 } else { g.slots() },
            inputs: if vertex || zero_gs_replaced { Vec::new() } else { g.elements() },
            rects: if zero_gs_vs.is_some() {
                RectMode::ExpandTriangles
            } else if rect_gs.is_some() {
                RectMode::GeometryShader
            } else {
                RectMode::None
            },
            samples: g.samples.Count.max(1),
            sample_mask: g.sample_mask,
            quad_stage: quad_stage.is_some(),
            first_bind: Default::default(),
            vertex_form,
            card_name: std::sync::OnceLock::new(),
            bias: form.made(),
            alive: Alive::new(false),
            state: {
                let (d, r, b) = (&g.depth, &g.rasterizer, &g.blend.RenderTarget[0]);
                let face = |f: &D3D12_DEPTH_STENCILOP_DESC| {
                    format!(
                        "fail {} depth-fail {} pass {} func {}",
                        f.StencilFailOp.0, f.StencilDepthFailOp.0, f.StencilPassOp.0, f.StencilFunc.0
                    )
                };
                let bounds = if depth_bounds { " bounds true" } else { "" };
                format!(
                    "depth {} write {} func {}{bounds}; stencil {} read {:#x} write {:#x} front [{}] back [{}]; cull {} front-ccw {}; blend {} src {} dst {} op {} mask {:#x}",
                    d.DepthEnable.as_bool(),
                    d.DepthWriteMask.0,
                    d.DepthFunc.0,
                    d.StencilEnable.as_bool(),
                    d.StencilReadMask,
                    d.StencilWriteMask,
                    face(&d.FrontFace),
                    face(&d.BackFace),
                    r.CullMode.0,
                    r.FrontCounterClockwise.as_bool(),
                    b.BlendEnable.as_bool(),
                    b.SrcBlend.0,
                    b.DestBlend.0,
                    b.BlendOp.0,
                    b.RenderTargetWriteMask
                )
            },
        })
    }
}

/// The host's cached pipeline in `cached` (none: an empty one), as a
/// description or a stream gives it at creation (`pipeline::blobs`).
fn cached_pso(cached: Option<&[u8]>) -> D3D12_CACHED_PIPELINE_STATE {
    cached.map_or(D3D12_CACHED_PIPELINE_STATE::default(), |bytes| D3D12_CACHED_PIPELINE_STATE {
        pCachedBlob: bytes.as_ptr().cast(),
        CachedBlobSizeInBytes: bytes.len(),
    })
}

/// A copy of `desc` with `cached` set in it by `set` (`pipeline::blobs`).
/// Bit for bit, and never dropped: the description's root signature is a
/// borrowed pointer that neither copy releases.
fn with_cached<D>(
    desc: &D,
    cached: Option<&[u8]>,
    set: impl FnOnce(&mut D, D3D12_CACHED_PIPELINE_STATE),
) -> std::mem::ManuallyDrop<D> {
    // SAFETY: a plain description; the copy is never dropped (above).
    let mut copy = std::mem::ManuallyDrop::new(unsafe { std::ptr::read(desc) });
    set(&mut copy, cached_pso(cached));
    copy
}

/// A stream subobject: its type, then its description, pointer-aligned.
#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

fn stream_pipeline<S>(
    device: &ID3D12Device,
    stream: &mut S,
    name: &str,
    kind: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    /// The stream with a cached pipeline after its subobjects
    /// (`pipeline::blobs`).
    #[repr(C)]
    struct Cached<S> {
        stream: std::mem::ManuallyDrop<S>,
        cached: Sub<D3D12_CACHED_PIPELINE_STATE>,
    }
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<S>(),
        pPipelineStateSubobjectStream: std::ptr::from_mut(stream).cast(),
    };
    let host_device = device;
    let device = device.cast::<ID3D12Device2>()?;
    super::blobs::pipeline(
        host_device,
        name,
        kind,
        |cached| match cached {
            // SAFETY: the stream holds whole subobjects pointing at live data.
            None => unsafe { super::compiler_guard::create(super::compiler_guard::Desc::Stream(&device, &desc)) },
            Some(_) => {
                let mut with = Cached {
                    // SAFETY: subobjects of plain data and borrowed
                    // pointers, copied bit for bit and never dropped.
                    stream: std::mem::ManuallyDrop::new(unsafe { std::ptr::read(&*stream) }),
                    cached: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO, cached_pso(cached)),
                };
                let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: size_of::<Cached<S>>(),
                    pPipelineStateSubobjectStream: std::ptr::from_mut(&mut with).cast(),
                };
                // SAFETY: as above; the cached blob outlives the call.
                unsafe { super::compiler_guard::create(super::compiler_guard::Desc::Stream(&device, &desc)) }
            }
        },
    )
}

/// [`stream_pipeline`] of `stream`, with `flags` after its subobjects if
/// any is set (`D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS`,
/// [`dynamic_bias_on`]): with none the stream is given as it is.
fn flagged_pipeline<S>(
    device: &ID3D12Device,
    stream: S,
    flags: D3D12_PIPELINE_STATE_FLAGS,
    name: &str,
    kind: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    if flags == D3D12_PIPELINE_STATE_FLAG_NONE {
        let mut stream = stream;
        return stream_pipeline(device, &mut stream, name, kind);
    }
    #[repr(C)]
    struct Flagged<S> {
        stream: S,
        flags: Sub<D3D12_PIPELINE_STATE_FLAGS>,
    }
    let mut stream = Flagged {
        stream,
        flags: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS, flags),
    };
    stream_pipeline(device, &mut stream, name, kind)
}

/// A graphics pipeline enabling the depth bounds test: `D3D12_GRAPHICS_PIPELINE_STATE_DESC`
/// has no field for `DepthBoundsTestEnable`, so it is created and loaded as a
/// pipeline-state stream with `DEPTH_STENCIL1`.
fn graphics_depth_bounds_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC1,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream {
        root: Sub<*mut std::ffi::c_void>,
        vs: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC1>,
        input: Sub<D3D12_INPUT_LAYOUT_DESC>,
        strip_cut: Sub<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
    }
    #[repr(C)]
    struct StreamGs {
        base: Stream,
        gs: Sub<D3D12_SHADER_BYTECODE>,
    }
    let targets = D3D12_RT_FORMAT_ARRAY {
        RTFormats: d.RTVFormats,
        NumRenderTargets: d.NumRenderTargets,
    };
    let base = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        vs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, d.VS),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, d.PS),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, d.BlendState),
        mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, d.SampleMask),
        raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, d.RasterizerState),
        depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
        input: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, d.InputLayout),
        strip_cut: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE, d.IBStripCutValue),
        topology: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, d.PrimitiveTopologyType),
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets),
        dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, d.DSVFormat),
        samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, d.SampleDesc),
    };
    if d.GS.pShaderBytecode.is_null() {
        flagged_pipeline(device, base, d.Flags, name, "graphics")
    } else {
        let stream = StreamGs {
            base,
            gs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, d.GS),
        };
        flagged_pipeline(device, stream, d.Flags, name, "graphics")
    }
}

/// A mesh pipeline from the title's graphics state: the pipeline-state
/// stream form (no input layout).
///
/// The stream names a triangle topology, which D3D12 does not need for a
/// mesh shader but the debug layer wants to agree with the shader (1323).
/// The translation makes triangle mesh shaders only (`mesh_prologue`
/// refuses others). The rasterizer state and the pipeline's flags are
/// `form`'s ([`GraphicsState::host_form`]).
fn mesh_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    ms: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    g: &GraphicsState,
    form: &HostForm,
    sample_mask: u32,
    depth_bounds: bool,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream<D> {
        root: Sub<*mut std::ffi::c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let build = |depth: Sub<_>| {
        let stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, form.rasterizer),
            depth,
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        flagged_pipeline(device, stream, form.flags, name, "mesh")
    };
    if depth_bounds {
        let stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, form.rasterizer),
            depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, g.depth1()),
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        flagged_pipeline(device, stream, form.flags, name, "mesh")
    } else {
        build(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth))
    }
}

/// The bytes of shader code (none for an absent stage).
fn code_bytes(code: &D3D12_SHADER_BYTECODE) -> Vec<u8> {
    if code.pShaderBytecode.is_null() {
        return Vec::new();
    }
    // SAFETY: a translation's own bytes, alive while its shader is.
    unsafe { std::slice::from_raw_parts(code.pShaderBytecode.cast::<u8>(), code.BytecodeLength) }.to_vec()
}

fn root_signature(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    compute: bool,
) -> windows::core::Result<(ID3D12RootSignature, Vec<u8>)> {
    let input = if compute {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: input
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read in
    // full before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!("host root signature: not serialized: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        Ok((super::dedup::root(bytes, || device.CreateRootSignature(0, bytes))?, bytes.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `LARP_MESH_DEPTH_TRIM`: only a mesh pipeline without a pixel stage takes the variant,
    /// not the quad mask variant of one (a pixel stage is added to it) nor one made again
    /// without replacements; and with the switch off, none does.
    #[test]
    fn only_mesh_pipelines_without_a_pixel_stage_take_the_depth_variant() {
        assert!(takes_mesh_depth(true, true, false, false, false));
        for (mesh, pixel, quad, fallback) in
            [(false, false, false, false), (true, true, false, false), (true, false, true, false), (true, false, false, true)]
        {
            assert!(!takes_mesh_depth(true, mesh, pixel, quad, fallback), "{mesh} {pixel} {quad} {fallback}");
        }
        for bits in 0..16u8 {
            assert!(!takes_mesh_depth(false, bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0), "off, {bits:04b}");
        }
    }

    /// The variant is used only if it binds what the program's translation binds: the code
    /// may differ, nothing else.
    #[test]
    fn a_depth_variant_must_bind_what_its_program_binds() {
        let shader = |dxil: &[u8], half_accesses| larp_shader::emit::HostShader {
            stage: larp_shader::HwStage::Ms,
            dxil: dxil.to_vec(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            table_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses,
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted: Default::default(),
            lds_meetings: [0; 2],
        };
        let full = shader(&[1, 2, 3, 4], 0);
        assert!(super::super::mesh_depth_binds_alike(&shader(&[1, 2], 0), &full));
        assert!(!super::super::mesh_depth_binds_alike(&shader(&[1, 2], 1), &full));
    }

    /// A mesh pipeline's parameters are the mesh stage's; its vertex-form variant's and a
    /// vertex pipeline's are the vertex stage's.
    #[test]
    fn the_first_stage_s_visibility_follows_the_form() {
        assert_eq!(first_visibility(true, false), D3D12_SHADER_VISIBILITY_MESH);
        assert_eq!(first_visibility(true, true), D3D12_SHADER_VISIBILITY_VERTEX);
        assert_eq!(first_visibility(false, false), D3D12_SHADER_VISIBILITY_VERTEX);
    }

    /// A container of one part.
    fn container(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = b"DXBC".to_vec();
        c.extend([0; 16]);
        c.extend(1u32.to_le_bytes());
        c.extend((36 + 8 + data.len() as u32).to_le_bytes());
        c.extend(1u32.to_le_bytes());
        c.extend(36u32.to_le_bytes());
        c.extend(fourcc);
        c.extend((data.len() as u32).to_le_bytes());
        c.extend(data);
        c
    }

    /// An input signature of rows with these system values.
    fn signature(values: &[u32]) -> Vec<u8> {
        let mut part = (values.len() as u32).to_le_bytes().to_vec();
        part.extend(8u32.to_le_bytes());
        for &value in values {
            let mut row = [0u8; 32];
            row[12..16].copy_from_slice(&value.to_le_bytes());
            part.extend(row);
        }
        part
    }

    #[test]
    fn a_pixel_program_s_primitive_number_is_found_in_its_inputs() {
        assert!(!reads_primitive_id(&container(b"ISG1", &signature(&[1, 0, 0]))));
        assert!(reads_primitive_id(&container(b"ISG1", &signature(&[1, 0, 7]))));
        assert!(reads_primitive_id(&container(b"ISG1", &signature(&[7]))));
        // An output of that kind is no input, and no part or a cut one reads nothing.
        assert!(!reads_primitive_id(&container(b"OSG1", &signature(&[7]))));
        assert!(!reads_primitive_id(&container(b"ISG1", &signature(&[]))));
        assert!(!reads_primitive_id(b"DXBC"));
        let whole = container(b"ISG1", &signature(&[1, 7]));
        assert!(!reads_primitive_id(&whole[..whole.len() - 24]));
    }

    /// A graphics state with this depth bias (D3D12's defaults otherwise).
    fn biased(bias: i32, clamp: f32, slope: f32) -> GraphicsState {
        let mut g = GraphicsState::default();
        g.rasterizer.DepthBias = bias;
        g.rasterizer.DepthBiasClamp = clamp;
        g.rasterizer.SlopeScaledDepthBias = slope;
        g
    }

    /// A state like a shadow pass's: a 16-bit depth target, no render
    /// target, one input element, front faces counter-clockwise.
    fn shadow(bias: i32, clamp: f32, slope: f32) -> GraphicsState {
        let mut g = biased(bias, clamp, slope);
        g.depth_format = DXGI_FORMAT_D16_UNORM;
        g.rasterizer.FrontCounterClockwise = true.into();
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        g.names = vec![CString::new("POSITION").unwrap()];
        g.inputs = vec![D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(g.names[0].as_ptr().cast()),
            Format: DXGI_FORMAT_R32G32B32_FLOAT,
            ..Default::default()
        }];
        g
    }

    /// The state's text as it was made before any pipeline could be made
    /// without its bias (the body `describe` had then): what the title's
    /// keys and the names of the blobs on disk were made from.
    fn text_before(g: &GraphicsState) -> String {
        let inputs: Vec<String> = g
            .inputs
            .iter()
            .zip(&g.names)
            .map(|(e, name)| {
                format!(
                    "{name:?} {} {} {} {} {} {}",
                    e.SemanticIndex, e.Format.0, e.InputSlot, e.AlignedByteOffset, e.InputSlotClass.0, e.InstanceDataStepRate
                )
            })
            .collect();
        let bounds = if g.depth_bounds { " depth-bounds" } else { "" };
        format!(
            "{:?} {} {:?} {:?}{bounds} {inputs:?} {} {} {:?} {} {:?}",
            g.blend, g.sample_mask, g.rasterizer, g.depth, g.strip_cut.0, g.topology.0, g.targets, g.depth_format.0, g.samples
        )
    }

    /// The name of a mesh pipeline's blob with this state's text.
    fn name(text: &str) -> String {
        super::super::blobs::name("mesh triangles", b"root", &[b"mesh code", b"pixel code"], text)
    }

    fn bits(bias: f32, clamp: f32, slope: f32) -> DepthBias {
        DepthBias([bias.to_bits(), clamp.to_bits(), slope.to_bits()])
    }

    #[test]
    fn the_16_bit_depth_s_bias_is_scaled_only_with_its_switch() {
        let mut g = shadow(3, 0.01, 1.5);
        g.depth_d16 = true;
        // Without the switch: as the title gave it, under the name it had.
        let plain = g.host_form_scaled(false, false);
        assert_eq!(plain.rasterizer, g.rasterizer);
        assert_eq!(g.host_text(&plain, false), g.describe());
        // With it: the constant bias times 256, the clamp and the slope as
        // they were, and another name for the blob.
        let scaled = g.host_form_scaled(false, true);
        assert_eq!(scaled.rasterizer.DepthBias, 768);
        assert_eq!(scaled.rasterizer.DepthBiasClamp.to_bits(), g.rasterizer.DepthBiasClamp.to_bits());
        assert_eq!(scaled.rasterizer.SlopeScaledDepthBias.to_bits(), g.rasterizer.SlopeScaledDepthBias.to_bits());
        assert_eq!(scaled.flags, D3D12_PIPELINE_STATE_FLAG_NONE);
        assert!(g.host_text(&scaled, false).ends_with(D16_BIAS_MARK));
        assert_ne!(g.host_text(&scaled, false), g.describe());
        // Set by the draws: the scaled bias, the pipeline without it.
        let dynamic = g.host_form_scaled(true, true);
        assert_eq!(dynamic.bias, Some(bits(768.0, 0.01, 1.5)));
        assert_eq!(dynamic.rasterizer.DepthBias, 0);
        // A depth format of the host's own width, or no constant bias: untouched.
        let other = shadow(3, 0.01, 1.5);
        assert_eq!(other.host_form_scaled(false, true).rasterizer, other.rasterizer);
        let mut none = shadow(0, 0.01, 1.5);
        none.depth_d16 = true;
        assert_eq!(none.host_form_scaled(false, true).rasterizer, none.rasterizer);
        let mut large = shadow(i32::MAX / 2, 0.0, 0.0);
        large.depth_d16 = true;
        assert_eq!(large.host_form_scaled(false, true).rasterizer.DepthBias, i32::MAX);
    }

    #[test]
    fn without_the_switch_the_state_s_text_and_the_host_s_form_are_as_before() {
        assert!(!bias_switch(), "the tests run with the switch not set");
        let mut bounded = shadow(1, 0.0, 1.0);
        bounded.depth_bounds = true;
        for g in [GraphicsState::default(), biased(1, 0.0, 1.0), shadow(0, 0.01, 1.5), shadow(-7, -0.5, 3.0), bounded] {
            assert_eq!(g.describe(), text_before(&g));
            let form = g.host_form(false);
            assert_eq!(form.rasterizer, g.rasterizer);
            assert_eq!(form.flags, D3D12_PIPELINE_STATE_FLAG_NONE);
            assert_eq!(form.bias, None);
            assert_eq!(g.host_text(&form, false), text_before(&g));
            assert_eq!(g.host_text(&form, true), format!("{} quad mask", text_before(&g)));
        }
    }

    #[test]
    fn pipelines_apart_only_by_their_bias_have_one_host_form_and_each_its_bias() {
        // Two clamps one bit apart are two biases.
        let (clamp, next) = (0.01f32, f32::from_bits(0.01f32.to_bits() + 1));
        let states = [shadow(0, clamp, 1.5), shadow(0, next, 1.5), shadow(1, 0.0, 1.0), shadow(4, 0.0, 3.5), shadow(-3, 0.25, -0.5)];
        let wanted = [bits(0.0, clamp, 1.5), bits(0.0, next, 1.5), bits(1.0, 0.0, 1.0), bits(4.0, 0.0, 3.5), bits(-3.0, 0.25, -0.5)];
        let first = states[0].host_form(true);
        for (g, wanted) in states.iter().zip(wanted) {
            let form = g.host_form(true);
            // The host is given one description for them all: D3D12's
            // default bias and the flag.
            assert_eq!(form.rasterizer, first.rasterizer);
            assert_eq!((form.rasterizer.DepthBias, form.rasterizer.DepthBiasClamp.to_bits()), (0, 0));
            assert_eq!(form.rasterizer.SlopeScaledDepthBias.to_bits(), 0);
            assert_eq!(form.rasterizer.FrontCounterClockwise, g.rasterizer.FrontCounterClockwise);
            assert_eq!(form.flags, D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS);
            // One name for their blob, and one for their quad mask variants'.
            assert_eq!(name(&g.host_text(&form, false)), name(&states[0].host_text(&first, false)));
            assert_eq!(name(&g.host_text(&form, true)), name(&states[0].host_text(&first, true)));
            // The draw is given the title's bias to the bit.
            assert_eq!(form.bias, Some(wanted));
        }
        assert_ne!(wanted[0], wanted[1]);
        // The title's keys stay apart (the drawn list, the lists of
        // creations and the names file go by them).
        let key = |g: &GraphicsState| super::super::make::key_of([("mesh", "0123456789abcdef")].into_iter(), Some(g));
        assert_ne!(key(&states[0]), key(&states[1]));
        assert_ne!(key(&states[2]), key(&states[3]));
    }

    #[test]
    fn pipelines_apart_by_more_than_their_bias_stay_apart() {
        let base = shadow(0, 0.01, 1.5);
        let text = |g: &GraphicsState, quad: bool| g.host_text(&g.host_form(true), quad);
        let mut others = Vec::new();
        let mut g = shadow(1, 0.0, 1.0);
        g.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
        others.push(g);
        let mut g = shadow(1, 0.0, 1.0);
        g.rasterizer.DepthClipEnable = false.into();
        others.push(g);
        let mut g = shadow(1, 0.0, 1.0);
        g.rasterizer.FrontCounterClockwise = false.into();
        others.push(g);
        let mut g = shadow(1, 0.0, 1.0);
        g.depth_format = DXGI_FORMAT_D32_FLOAT;
        others.push(g);
        let mut g = shadow(1, 0.0, 1.0);
        g.depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER;
        others.push(g);
        let mut g = shadow(1, 0.0, 1.0);
        g.blend.RenderTarget[0].RenderTargetWriteMask = 0;
        others.push(g);
        let mut g = shadow(1, 0.0, 1.0);
        g.targets.NumRenderTargets = 1;
        g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        others.push(g);
        let mut g = shadow(1, 0.0, 1.0);
        g.sample_mask = 1;
        others.push(g);
        for other in &others {
            assert_ne!(name(&text(other, false)), name(&text(&base, false)));
            assert_ne!(name(&text(other, true)), name(&text(&base, true)));
        }
        // A pipeline and its quad mask variant have two names.
        assert_ne!(name(&text(&base, false)), name(&text(&base, true)));
    }

    #[test]
    fn a_pipeline_with_no_bias_is_made_as_without_the_switch() {
        for g in [GraphicsState::default(), shadow(0, 0.0, 0.0)] {
            let form = g.host_form(true);
            assert_eq!(form.rasterizer, g.rasterizer);
            assert_eq!(form.flags, D3D12_PIPELINE_STATE_FLAG_NONE);
            assert_eq!(form.bias, None);
            assert_eq!(g.host_text(&form, false), text_before(&g));
            assert_eq!(g.host_text(&form, true), format!("{} quad mask", text_before(&g)));
        }
        // One made without its bias is given that very rasterizer state, and
        // has another name: its blob is of a pipeline with the flag.
        let (plain, set) = (shadow(0, 0.0, 0.0), shadow(1, 0.0, 1.0));
        let form = set.host_form(true);
        assert_eq!(form.rasterizer, plain.rasterizer);
        for quad in [false, true] {
            assert_ne!(set.host_text(&form, quad), plain.host_text(&plain.host_form(true), quad));
            assert_ne!(set.host_text(&form, quad), set.host_text(&set.host_form(false), quad));
        }
        // Nor the name of any pipeline's quad mask variant.
        assert_ne!(set.host_text(&form, false), plain.host_text(&plain.host_form(true), true));
    }

    #[test]
    fn a_bias_a_list_cannot_be_given_as_the_pipeline_has_it_stays_the_pipeline_s() {
        let dynamic = |bias, clamp, slope| dynamic_bias(&biased(bias, clamp, slope).rasterizer);
        // Whole numbers a float holds, to the last one before the gaps.
        assert_eq!(dynamic(16_777_216, 0.0, 0.0), Some(bits(16_777_216.0, 0.0, 0.0)));
        assert_eq!(dynamic(-16_777_216, 0.0, 0.0), Some(bits(-16_777_216.0, 0.0, 0.0)));
        assert_eq!(dynamic(i32::MIN, 0.0, 0.0), Some(bits(-2_147_483_648.0, 0.0, 0.0)));
        // And those it does not.
        assert_eq!(dynamic(16_777_217, 0.0, 1.0), None);
        assert_eq!(dynamic(-16_777_217, 0.0, 1.0), None);
        assert_eq!(dynamic(i32::MAX, 0.0, 1.0), None);
        // A clamp or slope the host refuses in a pipeline.
        assert_eq!(dynamic(1, f32::NAN, 1.0), None);
        assert_eq!(dynamic(1, 0.0, f32::INFINITY), None);
        assert_eq!(dynamic(1, f32::NEG_INFINITY, 1.0), None);
        // No bias at all; and one that is zero but for its sign bit, given
        // to the list as it is.
        assert_eq!(dynamic(0, 0.0, 0.0), None);
        assert_eq!(dynamic(0, -0.0, 0.0), Some(bits(0.0, -0.0, 0.0)));
        // Such a pipeline is made as without the switch.
        for g in [biased(16_777_217, 0.0, 1.0), biased(1, f32::NAN, 1.0)] {
            let form = g.host_form(true);
            assert_eq!(form.flags, D3D12_PIPELINE_STATE_FLAG_NONE);
            assert_eq!(form.rasterizer.DepthBias, g.rasterizer.DepthBias);
            assert_eq!(form.rasterizer.DepthBiasClamp.to_bits(), g.rasterizer.DepthBiasClamp.to_bits());
            assert_eq!(form.bias, None);
            assert_eq!(g.host_text(&form, false), text_before(&g));
        }
    }

    #[test]
    fn pipelines_are_made_without_their_bias_only_with_the_switch_on_a_host_that_has_it() {
        assert!(!bias_switch(), "the tests run with the switch not set");
        // Not set: whatever the host has.
        for device in [None, Some((None, false)), Some((Some(false), true)), Some((Some(true), false)), Some((Some(true), true))] {
            assert_eq!(bias_gate(false, device), BiasGate::Unset);
        }
        assert_eq!(bias_gate(true, None), BiasGate::NoDevice);
        assert_eq!(bias_gate(true, Some((None, false))), BiasGate::NotAnswered);
        assert_eq!(bias_gate(true, Some((None, true))), BiasGate::NotAnswered);
        assert_eq!(bias_gate(true, Some((Some(false), false))), BiasGate::NotSupported);
        assert_eq!(bias_gate(true, Some((Some(false), true))), BiasGate::NotSupported);
        assert_eq!(bias_gate(true, Some((Some(true), false))), BiasGate::NoList9);
        assert_eq!(bias_gate(true, Some((Some(true), true))), BiasGate::On);
    }

    /// A title pipeline as a bind sees it: its host object, the bias that
    /// object was made with, the bias its draws set, and the title's bias.
    #[derive(Clone, Copy)]
    struct Title {
        object: usize,
        own: DepthBias,
        sets: Option<DepthBias>,
        bias: DepthBias,
    }

    #[derive(Clone, Copy)]
    enum Event {
        Bind(usize),
        /// Work of the layer's set its own pipeline on the host list.
        Foreign,
        /// The title's list goes on in a new host list.
        NewList,
    }

    /// A list as D3D12 has it: the pipeline object set, and the depth bias.
    struct List {
        object: usize,
        bias: DepthBias,
    }

    #[test]
    fn after_every_bind_the_list_has_the_title_s_bias() {
        let zero = bits(0.0, 0.0, 0.0);
        let (a, b) = (bits(0.0, 0.01, 1.5), bits(1.0, 0.0, 1.0));
        let titles = [
            // Three made without their bias: two the host has as one
            // object, one as another.
            Title { object: 1, own: zero, sets: Some(a), bias: a },
            Title { object: 1, own: zero, sets: Some(b), bias: b },
            Title { object: 2, own: zero, sets: Some(a), bias: a },
            // Two that keep theirs: one with a bias, one with none.
            Title { object: 3, own: b, sets: None, bias: b },
            Title { object: 4, own: zero, sets: None, bias: zero },
            // One with none that a host would hold as the object of those
            // made without theirs (none is known to).
            Title { object: 1, own: zero, sets: None, bias: zero },
        ];
        let events: Vec<Event> = (0..titles.len()).map(Event::Bind).chain([Event::Foreign, Event::NewList]).collect();
        const FOREIGN: usize = 99;
        let foreign_bias = bits(7.0, 7.0, 7.0);
        let mut binds = 0u64;
        // Every sequence of five events.
        for sequence in 0..events.len().pow(5) {
            let mut list = List { object: 0, bias: zero };
            // What `crate::draw`'s state keeps of the host list.
            let (mut host_pipeline, mut host_bias) = (0usize, None);
            let mut n = sequence;
            for _ in 0..5 {
                let event = events[n % events.len()];
                n /= events.len();
                match event {
                    Event::Foreign => {
                        list = List { object: FOREIGN, bias: foreign_bias };
                        host_pipeline = 0;
                    }
                    Event::NewList => {
                        list = List { object: 0, bias: zero };
                        host_pipeline = 0;
                    }
                    Event::Bind(i) => {
                        let p = titles[i];
                        let step = bias_bind(host_pipeline == p.object, host_bias, p.sets);
                        if step.set_pipeline {
                            // D3D12: the pipeline's own bias is on the list.
                            list = List { object: p.object, bias: p.own };
                            host_pipeline = p.object;
                        }
                        if let Some(bias) = step.set_bias {
                            // (D3D12 allows the call with a pipeline made for it set.)
                            assert_eq!(list.object, p.object);
                            assert!(p.sets.is_some());
                            list.bias = bias;
                        }
                        host_bias = step.has;
                        assert_eq!(list.object, p.object, "sequence {sequence}");
                        assert_eq!(list.bias, p.bias, "sequence {sequence}");
                        binds += 1;
                    }
                }
            }
        }
        assert!(binds > 100_000);
    }

    #[test]
    fn only_a_state_that_writes_depth_alone_lets_its_draws_be_reordered() {
        let g = shadow(1, 0.0, 1.0);
        assert_eq!(g.depth_sort_func(), D3D12_COMPARISON_FUNC_LESS.0 as u8);
        let refused = |change: &dyn Fn(&mut GraphicsState)| {
            let mut g = shadow(1, 0.0, 1.0);
            change(&mut g);
            g.depth_sort_func() == 0
        };
        // A colour target written.
        assert!(refused(&|g| {
            g.targets.NumRenderTargets = 1;
            g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        }));
        // Stencil written.
        assert!(refused(&|g| {
            g.depth.StencilEnable = true.into();
            g.depth.StencilWriteMask = 0xff;
            g.depth.FrontFace.StencilPassOp = D3D12_STENCIL_OP_REPLACE;
        }));
        // Depth not written, not tested, or no depth target.
        assert!(refused(&|g| g.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO));
        assert!(refused(&|g| g.depth.DepthEnable = false.into()));
        assert!(refused(&|g| g.depth_format = DXGI_FORMAT_UNKNOWN));
        // A compare whose result depends on the order.
        for func in [
            D3D12_COMPARISON_FUNC_ALWAYS,
            D3D12_COMPARISON_FUNC_EQUAL,
            D3D12_COMPARISON_FUNC_NOT_EQUAL,
            D3D12_COMPARISON_FUNC_NEVER,
        ] {
            assert!(refused(&|g| g.depth.DepthFunc = func));
        }
        // The depth bounds test reads the depth there.
        assert!(refused(&|g| g.depth_bounds = true));
        // Allowed: a colour target with its writes off, stencil tested and kept, the farthest kept.
        let allowed = |change: &dyn Fn(&mut GraphicsState)| !refused(change);
        assert!(allowed(&|g| {
            g.targets.NumRenderTargets = 1;
            g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
            g.blend.RenderTarget[0].RenderTargetWriteMask = 0;
        }));
        assert!(allowed(&|g| {
            g.depth.StencilEnable = true.into();
            g.depth.StencilWriteMask = 0;
        }));
        assert!(allowed(&|g| g.depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL));
    }

    #[test]
    fn a_bind_with_no_pipeline_made_without_its_bias_goes_by_the_host_object_alone() {
        // What `bind` did before: the pipeline set if the list has another
        // object, and nothing else.
        for same in [false, true] {
            let step = bias_bind(same, None, None);
            assert_eq!(step, BiasBind { set_pipeline: !same, set_bias: None, has: None });
        }
        // The bias is given once while the pipeline stays set.
        let a = bits(0.0, 0.01, 1.5);
        assert_eq!(bias_bind(false, None, Some(a)), BiasBind { set_pipeline: true, set_bias: Some(a), has: Some(a) });
        assert_eq!(bias_bind(true, Some(a), Some(a)), BiasBind { set_pipeline: false, set_bias: None, has: Some(a) });
    }
}

#[cfg(test)]
mod replacement_retry_tests {
    use super::should_retry_without_replacement;

    #[test]
    fn retries_only_a_replaced_pipeline_on_a_live_device() {
        assert!(should_retry_without_replacement(true, true));
        assert!(!should_retry_without_replacement(true, false));
        assert!(!should_retry_without_replacement(false, true));
        assert!(!should_retry_without_replacement(false, false));
    }

    #[test]
    fn ps_zero_gs_rect_compatibility_checks() {
        use super::ps_zero_gs_rect_compatible;
        // No PS is always compatible.
        assert!(ps_zero_gs_rect_compatible(None));
        // Invalid DXBC bytes are rejected safely.
        assert!(!ps_zero_gs_rect_compatible(Some(b"not a dxbc")));
    }

    #[test]
    fn zero_gs_rect_vs_table_is_sorted_and_gated_on_replacement() {
        use super::{ZERO_GS_RECT_VS, zero_gs_rect_eligible};
        assert!(ZERO_GS_RECT_VS.windows(2).all(|w| w[0] < w[1]));
        assert!(!zero_gs_rect_eligible("e732a8b4bea4c0dd", false, b"", None));
        assert!(!zero_gs_rect_eligible("0000000000000000", true, b"", None));
    }
}
