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
    samples: DXGI_SAMPLE_DESC,
}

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
        match dynamic.then(|| dynamic_bias(&self.rasterizer)).flatten() {
            Some(bias) => HostForm {
                rasterizer: without_bias(&self.rasterizer),
                flags: D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS,
                bias: Some(bias),
            },
            None => HostForm {
                rasterizer: self.rasterizer,
                flags: D3D12_PIPELINE_STATE_FLAG_NONE,
                bias: None,
            },
        }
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
    /// What a bind reads of the stage's program ([`Plan`]).
    pub(crate) plan: Plan,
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
            lists: host.root_srvs.contains(&SLOT_TABLES),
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
        stage_translation(&self.shader, self.quad, self.fallback).expect("host pipelines are made from translated shaders")
    }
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
    /// Has the geometry stage that completes the console's rectangles
    /// (`larp_shader::emit::rect_list_gs`): its rectangle draws go out
    /// as the title gives them, three vertices a rectangle.
    pub(crate) rects: bool,
    /// Its shaders, for reports of slow submissions.
    pub(crate) name: String,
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
    /// What the card's time spent in it goes under (`crate::cardzones::pipeline`): made at its
    /// first mark and kept for the run.
    pub(crate) card_name: std::sync::OnceLock<&'static str>,
    /// The title's depth bias for it where `pso` was made without it
    /// ([`dynamic_bias_on`]): every bind sets it on the list after the
    /// pipeline (`crate::draw`'s `bind`). `None`: `pso` has its own.
    pub(crate) bias: Option<DepthBias>,
    /// Counts it among the host pipelines alive ([`alive`]); held for its
    /// drop.
    #[allow(dead_code)]
    pub(crate) alive: Alive,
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
}

impl Alive {
    /// Made on the thread that just created the pipeline's state.
    pub(crate) fn new(compute: bool) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        let bytes = super::blobs::made_note().0;
        ALIVE[usize::from(compute)].fetch_add(1, Relaxed);
        ALIVE[2].fetch_add(bytes, Relaxed);
        Self { compute, bytes }
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        ALIVE[usize::from(self.compute)].fetch_sub(1, Relaxed);
        ALIVE[2].fetch_sub(self.bytes, Relaxed);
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

impl HostPipeline {
    /// A host pipeline for vertex and pixel shaders with the graphics
    /// state `g`, or for one compute shader. With `quad`, the quad mask
    /// variant of the graphics one (`super::quad_pipeline`).
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, quad: bool) -> Option<HostPipeline> {
        REFUSED.with(|r| r.set(false));
        if let Some(made) = Self::new_once(shaders, g, quad, false) {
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
        tracing::warn!(?shaders, "host pipeline: refused with a shader replacement, made again from the translations");
        Self::new_once(shaders, g, quad, true)
    }

    fn new_once(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, quad: bool, fallback: bool) -> Option<HostPipeline> {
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
                (Some(ms), _) => (ms, D3D12_SHADER_VISIBILITY_MESH, false),
                (None, Some(vs)) => (vs, D3D12_SHADER_VISIBILITY_VERTEX, false),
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
        for &(s, _, quad) in &stages {
            stage_translation(s, quad, fallback)?;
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
            let translated = stage_translation(shader, quad, fallback)?;
            let t = &translated.host;
            let mut stage = Stage {
                shader: shader.clone(),
                user_data: None,
                root_cbvs: Vec::new(),
                table_cbvs: Vec::new(),
                table_cbvs_tabled: false,
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                walks_listed: !t.root_srvs.iter().any(|&s| larp_shader::emit::sites::is_rtas_slot(s))
                    && u64::from_str_radix(&shader.hash, 16).is_ok_and(larp_shader::emit::sites::listed),
                heap_structures: !(fallback && shader.translate_unreplaced().is_some())
                    && crate::shader_replace::heap_structures(&shader.hash),
                quad,
                fallback: fallback && !quad && shader.translate_unreplaced().is_some(),
                plan: Plan::of(translated),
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
            places.extend(super::samplers::places(&host.device, &t.static_samplers));
            for (n, s) in t.static_samplers.iter().enumerate() {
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
        let table_cbvs: usize = bound.iter().map(|s| s.table_cbvs.len()).sum();
        if bound.iter().any(|s| s.table_cbvs_tabled) {
            static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
                tracing::info!(?shaders, dwords, table_cbvs, "host root signature: tables' constant views as one-view tables (64 dwords at most)");
            }
        }
        let (root, mut root_blob) = match root_signature(&host.device, &params, &samplers, compute.is_some()) {
            Ok(root) => root,
            Err(e) => {
                tracing::warn!(error = %e, ?shaders, dwords, table_cbvs, "host root signature: refused");
                REFUSED.with(|r| r.set(true));
                return None;
            }
        };
        // Only names the cached blobs from here on.
        root_blob.extend(places);
        let code = |i: usize| {
            stages.get(i).and_then(|&(s, _, quad)| stage_translation(s, quad, fallback)).map_or(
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
                compute: true,
                mesh: false,
                pso,
                root,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new(),
                rects: false,
                state: String::new(),
                samples: 1,
                sample_mask: u32::MAX,
                quad_stage: false,
                card_name: std::sync::OnceLock::new(),
                bias: None,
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
        if mesh.is_some() {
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
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host mesh pipeline: refused");
                    REFUSED.with(|r| r.set(true));
                    form.refused();
                    host.log_messages();
                    return None;
                }
            };
            tracing::trace!(?shaders, "host mesh pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                compute: false,
                mesh: true,
                pso,
                root,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new(),
                rects: false,
                state: String::new(),
                samples: g.samples.Count.max(1),
                sample_mask: g.sample_mask,
                quad_stage: quad_stage.is_some(),
                card_name: std::sync::OnceLock::new(),
                bias: form.made(),
                alive: Alive::new(false),
            });
        }

        // A pipeline the title makes for rectangles gets a geometry stage
        // that completes each one from the three vertices the vertex
        // shader made. Without it (refused here or by the host) the draws
        // fall back on what `draw` does for rectangles.
        let mut rect_gs = None;
        if g.topology.0 == RECTANGLES {
            let ps = stages.get(1).and_then(|&(s, _, quad)| stage_translation(s, quad, fallback));
            let vs = &stage_translation(stages[0].0, false, fallback)?.host.dxil;
            match larp_shader::emit::rect_list_gs(vs, ps.map(|t| &t.host.dxil[..])) {
                Ok(gs) => rect_gs = Some(gs),
                Err(e) => tracing::warn!(error = %e, ?shaders, "rectangle geometry stage: not made, the draws fall back"),
            }
        }
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(0),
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
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: g.inputs.as_ptr(),
                NumElements: g.inputs.len() as u32,
            },
            IBStripCutValue: g.strip_cut,
            // The console's rectangle and quad types draw as triangles on
            // the host (see `draw`).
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
        // A pipeline with the geometry stage has a name of its own on
        // disk; the others keep theirs.
        let name = |gs: Option<&Vec<u8>>, state: &str| match gs {
            Some(gs) => super::blobs::name(
                "graphics rectangles",
                &root_blob,
                &[&code_bytes(&code(0)), &code_bytes(&code(1)), &gs[..]],
                state,
            ),
            None => super::blobs::name("graphics", &root_blob, &[&code_bytes(&code(0)), &code_bytes(&code(1))], state),
        };
        let make = |desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, name: &str| {
            if depth_bounds {
                return graphics_depth_bounds_pipeline(&host.device, &root, desc, g.depth1(), name);
            }
            super::blobs::pipeline(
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
        let mut made = make(&desc, &name(rect_gs.as_ref(), &state));
        if made.is_err() && super::blobs::passed_over() {
            // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
            return None;
        }
        if made.is_err() && rect_gs.is_some() {
            // The host refused the geometry stage: once more without it.
            tracing::warn!(?shaders, "host pipeline: refused with the rectangle geometry stage, made again without it");
            host.log_messages();
            desc.GS = D3D12_SHADER_BYTECODE::default();
            rect_gs = None;
            made = make(&desc, &name(None, &state));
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
            made = make(&desc, &name(rect_gs.as_ref(), &state));
            if made.is_err() && super::blobs::passed_over() {
                return None;
            }
        }
        let pso = match made {
            Ok(pso) => pso,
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
            compute: false,
            mesh: false,
            pso,
            root,
            stages: bound,
            name: format!("{shaders:?}"),
            slots: g.slots(),
            inputs: g.elements(),
            rects: rect_gs.is_some(),
            samples: g.samples.Count.max(1),
            sample_mask: g.sample_mask,
            quad_stage: quad_stage.is_some(),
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
    let device = device.cast::<ID3D12Device2>()?;
    super::blobs::pipeline(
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
        Ok((device.CreateRootSignature(0, bytes)?, bytes.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
