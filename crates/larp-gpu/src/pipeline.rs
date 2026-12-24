//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    translated: OnceLock<Option<Translated>>,
    /// A pixel program's quad mask variant ([`Shader::quad_translated`]).
    quad: OnceLock<Option<Translated>>,
    /// The translation without its replacement, made once if a pipeline with
    /// the replacement is refused ([`Shader::translate_unreplaced`]).
    unreplaced: OnceLock<Option<Translated>>,
    /// A mesh program's variant for a pipeline without a pixel stage
    /// ([`Shader::depth_trimmed`], `LARP_MESH_DEPTH_TRIM`).
    depth: OnceLock<Option<Translated>>,
    /// A mesh program's vertex form, or why it has none ([`Shader::vertex_translated`]):
    /// never asked for without `LARP_MESHVS=1`.
    vertex: OnceLock<Result<VertexTranslated, String>>,
    /// A vertex program's zero-GS rectangle-list expansion (`LARP_ZERO_GS_RECT=1`),
    /// never asked for when unset.
    rect_vs: OnceLock<Result<Translated, String>>,
    /// Claimed by the pipeline maker that makes the translation, and the
    /// quad mask variant's ([`Shader::busy_elsewhere`]).
    claimed: [std::sync::atomic::AtomicBool; 2],
    /// How long its translation and its variant's took to make, in ms (0:
    /// not made, or under a millisecond), for the slow pipelines' lines
    /// (`make`).
    translation_ms: [std::sync::atomic::AtomicU32; 2],
    /// A program of the title's culling chain, by its name (`crate::cullfirst`).
    pub(crate) cull: bool,
    /// A pixel program of one of the title's one-time passes, by its name
    /// (`crate::onetime`).
    pub(crate) once: bool,
    /// Its name says it draws or reads the title's shadows ([`names_shadows`]).
    pub(crate) shadow: bool,
}

/// Whether the title's name of the program in `container` has `Shadow` in it
/// (`MS_VS_CascadeShadows_draw`, the cached, local and tiled ones).
fn names_shadows(container: &[u8]) -> bool {
    crate::cullfirst::program_name(container).is_some_and(|n| n.contains("Shadow"))
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table keeps in memory: containers and their bytes,
/// translations and their bytes.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            let hash = full.to_hex()[..16].to_owned();
            // `LARP_PROGRAM_NAMES=1` (diagnostics, off): each program's hash
            // with the title's name for it, for the card's times by hash.
            static NAMES: OnceLock<bool> = OnceLock::new();
            if *NAMES.get_or_init(|| std::env::var("LARP_PROGRAM_NAMES").is_ok_and(|v| v.trim() == "1")) {
                tracing::info!(stage, hash = hash.as_str(), name = crate::cullfirst::program_name(bytes).unwrap_or("?"), "program");
            }
            Arc::new(Shader {
                stage,
                cull: crate::cullfirst::of_container(stage, bytes, &hash),
                once: crate::onetime::of_container(stage, bytes, &hash),
                shadow: names_shadows(bytes),
                hash,
                container: bytes.to_vec(),
                translated: OnceLock::new(),
                quad: OnceLock::new(),
                unreplaced: OnceLock::new(),
                depth: OnceLock::new(),
                vertex: OnceLock::new(),
                rect_vs: OnceLock::new(),
                claimed: [const { std::sync::atomic::AtomicBool::new(false) }; 2],
                translation_ms: [const { std::sync::atomic::AtomicU32::new(0) }; 2],
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
pub(crate) struct Translated {
    pub(crate) host: larp_shader::emit::HostShader,
    pub(crate) used: Vec<larp_shader::UsedResource>,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]);
    /// true when its code is not known.
    pub(crate) stores_by_address: bool,
    /// Whether it can store to textures through unordered access
    /// ([`stores_images`]); true when its code is not known.
    pub(crate) stores_images: bool,
    /// A compute program's thread-group size on the console (`numthreads`;
    /// a host group runs one console group, whatever its own size).
    pub(crate) threads: Option<[u32; 3]>,
    /// Its code is a replacement's (`crate::shader_replace`), not the translation's.
    pub(crate) replaced: bool,
    /// The replacement is a bound form (`LARP_REPLACE_BOUND`, `crate::shader_replace::Bound`): the
    /// root views of table entries its layout adds, which `pipeline::host` declares and `crate::draw`
    /// binds.
    pub(crate) bound: Option<&'static crate::shader_replace::Bound>,
}

impl Shader {
    /// Its container as the title gave it (empty for a stage the layer
    /// made): what the drain diet reads the program's view places from
    /// (`crate::draindiet::glue::places`).
    pub(crate) fn container(&self) -> &[u8] {
        &self.container
    }

    /// Whether another pipeline maker is making this shader's translation
    /// (with `quad`, its quad mask variant's) and it is not there yet: a
    /// maker that would only wait for it makes other pipelines first
    /// (`make::Pending::translations_elsewhere`). Otherwise the caller holds
    /// the claim and is to make the translation next.
    pub(crate) fn busy_elsewhere(&self, quad: bool) -> bool {
        let cell = if quad { &self.quad } else { &self.translated };
        cell.get().is_none()
            && self.claimed[usize::from(quad)].swap(true, std::sync::atomic::Ordering::AcqRel)
            && cell.get().is_none()
    }

    /// Gives back the claims ([`Shader::busy_elsewhere`]) on its
    /// translations not made: a maker of a pipeline with it panicked
    /// (`make::Pending::failed`), and a claim kept would have every other
    /// maker stand aside for a translation no one makes.
    pub(crate) fn release_claims(&self) {
        for (quad, cell) in [(false, &self.translated), (true, &self.quad)] {
            if cell.get().is_none() {
                self.claimed[usize::from(quad)].store(false, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        timed(
            &self.translated,
            || {
                let _timed = TranslationTime::new(&self.translation_ms[0]);
                let zone = larp_tracy::zone!("shader translation", "{} {}", self.stage, self.hash);
                // A program with a replacement is translated with nothing promoted out of its
                // tables (`LARP_PROMOTE_BINDINGS`): the replacement's interface is the
                // translation's, and the file binds what the plain translation does.
                let mut done = if crate::shader_replace::has(&self.hash, self.stage) {
                    larp_shader::emit::with_promotion_disabled(|| translate(&self.container, false))
                } else {
                    translate(&self.container, false)
                };
                drop(zone);
                // A program that does not translate, with a replacement whose interface is made
                // from the console layout (`shader_replace::without_translation`).
                let mut without = false;
                if let Err(e) = &done
                    && let Some(t) = untranslated(&self.container, &self.hash, self.stage)
                {
                    tracing::debug!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its replacement is used without a translation"
                    );
                    done = Ok(t);
                    without = true;
                }
                // `LARP_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("LARP_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                // A program translated with screen effects left out (`shader_cache::postfx_strips`,
                // the heat haze option) keeps that translation: a replacement was written from the
                // translation with them, and would put the effect back. One that does not
                // translate and comes with its own interface (`without`) is still the
                // replacement's, as it was: there is no translation to leave them out of. Nothing
                // is asked of the replacements unless an effect is left out of this program.
                // Ported from Project Kovak (`engine/renderer/src/pipeline.rs`, GPL-3.0-or-later,
                // commit 6d3e3fd; licenses/PROJECT-KOVAK-GPL-3.0.txt).
                let stripped = !without
                    && done.is_ok()
                    && crate::shader_cache::postfx_strips(&self.container).any()
                    && crate::shader_replace::has(&self.hash, self.stage);
                if stripped {
                    tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        "shader replacement not used: screen effects are left out of this program, \
                         its replacement has them; the translation without them is used"
                    );
                }
                // Our own code for the program in place of the translation's, its bindings the
                // translation's (`shader_replace`); after the save, which keeps the translator's
                // output.
                match &mut done {
                    Ok(_) if stripped => {}
                    Ok(t) => {
                        let applied = if without {
                            crate::shader_replace::apply_without_translation(&self.hash, self.stage, &mut t.host)
                        } else {
                            crate::shader_replace::apply(&self.hash, self.stage, &mut t.host)
                        };
                        t.replaced = applied.is_some();
                        t.bound = applied.and_then(|_| crate::shader_replace::bound(&self.hash, self.stage));
                        if without && applied.is_none() {
                            done = Err("it does not translate, and its replacement was refused".to_owned());
                        }
                    }
                    Err(_) => crate::shader_replace::untranslated(&self.hash, self.stage),
                }
                if let Ok(t) = &done {
                    crate::halves::translated(&self.hash, self.stage, &t.host);
                    #[cfg(feature = "diagnostics")]
                    if let [made, left] = t.host.lds_meetings
                        && made + left > 0
                    {
                        use std::sync::atomic::Ordering::Relaxed;
                        LDS_MEETINGS[0].fetch_add(1, Relaxed);
                        LDS_MEETINGS[1].fetch_add(u64::from(made), Relaxed);
                        LDS_MEETINGS[2].fetch_add(u64::from(left), Relaxed);
                        tracing::debug!(
                            hash = %self.hash,
                            made,
                            left,
                            "console waves in two host waves: LDS meetings made, and left out where no LDS write lies \
                             since they met"
                        );
                    }
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::trace!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader: translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its pipelines' draws are dropped"
                    ),
                }
                if let Some(e) = larp_shader::emit::live_quads_fell_back() {
                    tracing::debug!(
                        hash = %self.hash,
                        error = %e,
                        "killed lanes: leave at the kill in this program, which does not translate with them going on \
                         with their quad"
                    );
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() && self.stage == "pixel" {
                    let kills = larp_shader::emit::live_quad_kills(&self.container);
                    if kills > 0 {
                        use std::sync::atomic::Ordering::Relaxed;
                        LIVE_QUADS[0].fetch_add(1, Relaxed);
                        LIVE_QUADS[1].fetch_add(kills as u64, Relaxed);
                        tracing::trace!(hash = %self.hash, kills, "killed lanes go on with their quad");
                    }
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() {
                    use std::sync::atomic::Ordering::Relaxed;
                    for (k, n) in larp_shader::emit::lane_reads(&self.container).into_iter().enumerate() {
                        if n > 0 {
                            LANE_READS[2 * k].fetch_add(1, Relaxed);
                            LANE_READS[2 * k + 1].fetch_add(n as u64, Relaxed);
                        }
                    }
                }
                done.ok()
            },
        )
    }

    /// The program's translation without its replacement
    /// (`crate::shader_replace`) and with nothing promoted out of its tables
    /// (`larp_shader::emit::with_promotion_disabled`), for a pipeline the host
    /// refused with the replacement or past 64 root-signature DWORDs with the
    /// promoted bindings ([`super::host`]): made once per program, shared by
    /// every pipeline that falls back. None for a program that is neither
    /// replaced nor promoted, or whose translation fails. Port of larpcity larp
    /// d490b4bc (#6005), GPL-3.0.
    pub(crate) fn translate_unreplaced(&self) -> Option<&Translated> {
        let t = self.translated()?;
        if !t.replaced && !t.host.has_promotions() {
            return None;
        }
        timed(&self.unreplaced, || {
            let zone = larp_tracy::zone!("shader translation (PSO fallback)", "{} {}", self.stage, self.hash);
            let done = larp_shader::emit::with_promotion_disabled(|| translate(&self.container, false));
            drop(zone);
            match done {
                Ok(t) => Some(t),
                Err(error) => {
                    tracing::warn!(stage = self.stage, hash = %self.hash, %error, "shader fallback translation: does not translate");
                    None
                }
            }
        })
    }

    /// A mesh program's variant for a pipeline without a pixel stage, made on first use
    /// (`LARP_MESH_DEPTH_TRIM`; `larp_shader::emit::translate_mesh_trimmed`): its translation
    /// without the outputs only a pixel program would read, and without the code that only
    /// they read. What it binds is the translation's. None for other stages, for a program
    /// whose code is a replacement's or does not translate, for one that has no such output
    /// (the variant would be the translation itself), and for a variant that does not
    /// translate or binds anything else: the pipeline is then made from the translation, as
    /// without the switch.
    pub(crate) fn depth_trimmed(&self) -> Option<&Translated> {
        timed(&self.depth, || {
            if self.stage != "mesh" {
                return None;
            }
            let full = self.translated()?;
            // (nor for one with bindings promoted out of its tables, `LARP_PROMOTE_BINDINGS`:
            // the variant, made without them so that it binds as the plain translation,
            // would not bind alike)
            if full.replaced || full.host.has_promotions() {
                return None;
            }
            let zone = larp_tracy::zone!("shader translation (mesh depth variant)", "{}", self.hash);
            let done = larp_shader::emit::with_promotion_disabled(|| translate_mesh_depth(&self.container));
            drop(zone);
            match done {
                Ok(t) if t.host.dxil == full.host.dxil => None,
                Ok(t) if mesh_depth_binds_alike(&t.host, &full.host) => {
                    tracing::trace!(
                        hash = %self.hash,
                        full = full.host.dxil.len(),
                        variant = t.host.dxil.len(),
                        "mesh depth variant: translated"
                    );
                    Some(t)
                }
                Ok(_) => {
                    tracing::warn!(hash = %self.hash, "mesh depth variant: binds other than its program, not used");
                    None
                }
                Err(error) => {
                    tracing::warn!(hash = %self.hash, %error, "mesh depth variant: does not translate, not used");
                    None
                }
            }
        })
    }

    /// A pixel program's quad mask variant, made on first use: its translation
    /// that begins by killing the pixels the draw's quad sample mask leaves out
    /// and is depth-tested after it runs
    /// (`larp_shader::emit::translate_quad_masked`). None for other stages, for
    /// a program that does not translate, and for one whose code is a
    /// replacement's (a replacement has no variant): its draws with a quad
    /// sample mask are drawn whole. Each is said once.
    pub(crate) fn quad_translated(&self) -> Option<&Translated> {
        timed(
            &self.quad,
            || {
                if self.stage != "pixel" || self.translated()?.replaced {
                    if self.stage == "pixel" {
                        tracing::warn!(
                            hash = %self.hash,
                            "quad mask variant: none for a replaced pixel program, its draws with a quad sample \
                             mask are drawn whole"
                        );
                    }
                    return None;
                }
                let _timed = TranslationTime::new(&self.translation_ms[1]);
                let zone = larp_tracy::zone!("shader translation (quad mask variant)", "{}", self.hash);
                // Nothing promoted out of its tables (`LARP_PROMOTE_BINDINGS`): a quad
                // pipeline is not made again without them when its root signature passes
                // 64 DWORDs (`super::host`).
                let done = larp_shader::emit::with_promotion_disabled(|| translate(&self.container, true));
                drop(zone);
                match done {
                    Ok(t) => {
                        let first = depth_first(&self.container);
                        let stores = t.stores || t.stores_images;
                        tracing::trace!(
                            hash = %self.hash,
                            depth_tested_first_on_the_console = first,
                            stores,
                            "quad mask variant: translated"
                        );
                        #[cfg(feature = "diagnostics")]
                        crate::draw::quad_variant_translated(first, stores);
                        Some(t)
                    }
                    Err(e) => {
                        tracing::warn!(
                            hash = %self.hash,
                            error = %e,
                            "quad mask variant: does not translate, draws with a quad sample mask are drawn whole"
                        );
                        None
                    }
                }
            },
        )
    }
}

/// A mesh program's vertex form (`LARP_MESHVS=1`, `larp_shader::emit::translate_vertex_form`).
pub(crate) struct VertexTranslated {
    /// The vertex shader, with the console resources the program reads: the mesh form's.
    pub(crate) translated: Translated,
    /// The vertices of a group.
    pub(crate) vertices: u32,
    /// The class of its first-lane reads: `a`, `b` or `c`.
    pub(crate) class: char,
}

impl Shader {
    /// A mesh program's vertex form, made on first use by the options of the run
    /// (`crate::meshvs::options`), or why it has none: another stage, a program that does
    /// not translate or whose code is a replacement's, or the translator's reason. Asked
    /// for only where a vertex-form variant is made (`host::HostPipeline::new_vertex`).
    pub(crate) fn vertex_translated(&self) -> Result<&VertexTranslated, &str> {
        self.vertex
            .get_or_init(|| {
                if self.stage != "mesh" {
                    return Err("not a mesh program".to_owned());
                }
                match self.translated() {
                    None => return Err("the program does not translate".to_owned()),
                    Some(t) if t.replaced => return Err("the program's code is a replacement's".to_owned()),
                    Some(_) => {}
                }
                let _zone = larp_tracy::zone!("shader translation (vertex form)", "{}", self.hash);
                // (nothing promoted out of its tables, `LARP_PROMOTE_BINDINGS`: a vertex-form
                // pipeline is not made again without them past 64 root DWORDs; its cache entry
                // is the same with the switches on and off)
                larp_shader::emit::with_promotion_disabled(|| translate_vertex(&self.container, crate::meshvs::options()))
            })
            .as_ref()
            .map_err(String::as_str)
    }
    /// Zero-GS rectangle-list expansion of a vertex shader (`LARP_ZERO_GS_RECT=1`),
    /// made on first use for `RECTANGLES` pipelines without vertex-buffer inputs.
    pub(crate) fn rect_vs_translated(&self) -> Result<&Translated, &str> {
        self.rect_vs
            .get_or_init(|| {
                if self.stage != "vertex" {
                    return Err("not a vertex program".to_owned());
                }
                match self.translated() {
                    None => return Err("the program does not translate".to_owned()),
                    Some(t) if t.replaced => return Err("the program's code is a replacement's".to_owned()),
                    Some(_) => {}
                }
                let _zone = larp_tracy::zone!("shader translation (zero-gs rect)", "{}", self.hash);
                // (nothing promoted out of its tables, as for the vertex form)
                larp_shader::emit::with_promotion_disabled(|| translate_rect_vs_cached(&self.container))
            })
            .as_ref()
            .map_err(String::as_str)
    }
}

/// Zero-GS rectangle-list expansion of `container` ([`Shader::rect_vs_translated`]).
fn translate_rect_vs_cached(container: &[u8]) -> Result<Translated, String> {
    use larp_shader::{Container, FourCC};
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL) {
        Some(part) => larp_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = crate::shader_cache::rect_vs(container)?;
    Ok(native_half(host, programs))
}

/// The vertex form of the mesh program in `container` ([`Shader::vertex_translated`]).
fn translate_vertex(container: &[u8], options: larp_shader::emit::VertexOptions) -> Result<VertexTranslated, String> {
    use larp_shader::{Container, FourCC};
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL) {
        Some(part) => larp_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let form = crate::shader_cache::vertex_form(container, options)?;
    Ok(VertexTranslated { translated: native_half(form.host, programs), vertices: form.vertices, class: form.class })
}

impl Shader {
    /// What the slow pipelines' lines say of it (`make`): its stage and
    /// hash, the container's size, the translation's host code size and
    /// how long the translation took (with its variant's, if made).
    pub(crate) fn described(&self) -> String {
        use std::sync::atomic::Ordering::Relaxed;
        let dxil = self.translated.get().and_then(|t| t.as_ref()).map_or(0, |t| t.host.dxil.len());
        let [ms, quad_ms] = [self.translation_ms[0].load(Relaxed), self.translation_ms[1].load(Relaxed)];
        let quad = if quad_ms > 0 { format!(" (+{quad_ms} ms its quad mask variant)") } else { String::new() };
        format!(
            "{} {} container {} KB, host code {} KB, translated in {ms} ms{quad}",
            self.stage,
            self.hash,
            self.container.len() / 1024,
            dxil / 1024
        )
    }
}

/// Stores, when dropped, the ms since it was made into its cell: a
/// translation's time, however its closure returns.
struct TranslationTime<'a> {
    cell: &'a std::sync::atomic::AtomicU32,
    began: std::time::Instant,
}

impl<'a> TranslationTime<'a> {
    fn new(cell: &'a std::sync::atomic::AtomicU32) -> Self {
        TranslationTime { cell, began: std::time::Instant::now() }
    }
}

impl Drop for TranslationTime<'_> {
    fn drop(&mut self) {
        let ms = u32::try_from(self.began.elapsed().as_millis()).unwrap_or(u32::MAX);
        self.cell.store(ms, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The time taken to have a shader's translation (or its quad mask
/// variant's), in ns since the start: by the thread that made it (with the
/// cache's read and the console program's parse; a variant's includes its
/// program's translation where that was made for it), and by threads that
/// waited for another's to be made. Read by the "host pipelines: all made" line.
pub(crate) static TRANSLATION_NS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// `cell`'s translation, made by `init` on first use, its time counted in
/// [`TRANSLATION_NS`] unless it was there already.
fn timed(cell: &OnceLock<Option<Translated>>, init: impl FnOnce() -> Option<Translated>) -> Option<&Translated> {
    if let Some(t) = cell.get() {
        return t.as_ref();
    }
    let began = std::time::Instant::now();
    let mut made_here = false;
    let t = cell.get_or_init(|| {
        made_here = true;
        init()
    });
    let ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    TRANSLATION_NS[usize::from(!made_here)].fetch_add(ns, std::sync::atomic::Ordering::Relaxed);
    t.as_ref()
}

/// Whether the console depth-tests the pixel program of `container` before it
/// runs (its depth control's test-before-the-program bit, 12, with no depth,
/// stencil or coverage export, bits 0 to 2 and 8). For the diagnostics'
/// counts: the translation declares such a program early depth and stencil
/// to the host unless its outputs' kinds forbid it (`larp_shader`
/// `lower::early_depth`), and its quad mask variant does not.
fn depth_first(container: &[u8]) -> bool {
    use larp_shader::{Container, FourCC, HwStage, native::StageIo};
    let Some(programs) = Container::parse(container)
        .ok()
        .and_then(|c| larp_shader::native_programs(c.part(FourCC::DXIL)?.data).ok())
    else {
        return false;
    };
    programs.iter().any(|p| {
        matches!((p.stage, &p.io), (HwStage::Ps, StageIo::Ps { db_shader_control, .. })
            if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0)
    })
}

/// The pixel stage of the quad mask variant of a pipeline that has none, for
/// its first stage `first` (`larp_shader::emit::quad_mask_ps`): it reads
/// nothing of the title's and stores nothing. With `fallback` its input
/// signature is made from the first stage's translation without its
/// replacement, the one a refused pipeline is made again with
/// (larpcity larp d490b4bc).
pub(crate) fn quad_mask_stage(first: &Shader, fallback: bool) -> Option<Arc<Shader>> {
    let source = match fallback.then(|| first.translate_unreplaced()).flatten() {
        Some(t) => t,
        None => first.translated()?,
    };
    let host = match larp_shader::emit::quad_mask_ps(&source.host.dxil) {
        Ok(host) => host,
        Err(e) => {
            tracing::warn!(first = %first.hash, error = %e, "quad mask variant: no pixel stage made");
            return None;
        }
    };
    let translated = OnceLock::new();
    let _ = translated.set(Some(Translated {
        host,
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        threads: None,
        replaced: false,
        bound: None,
    }));
    Some(Arc::new(Shader {
        stage: "pixel",
        // (not a program's hash: nothing is found by it)
        hash: format!("{}-quad-mask{}", first.hash, if fallback { "-fallback" } else { "" }),
        container: Vec::new(),
        translated,
        quad: OnceLock::new(),
        unreplaced: OnceLock::new(),
        depth: OnceLock::new(),
        vertex: OnceLock::new(),
        rect_vs: OnceLock::new(),
        claimed: [const { std::sync::atomic::AtomicBool::new(false) }; 2],
        translation_ms: [const { std::sync::atomic::AtomicU32::new(0) }; 2],
        cull: false,
        once: false,
        shadow: first.shadow,
    }))
}

/// For a program that does not translate, what its replacement binds when
/// the folder has one with an interface (`shader_replace::without_translation`),
/// and the console resources its code reads, as [`translate`] gives them.
fn untranslated(container: &[u8], hash: &str, stage: &str) -> Option<Translated> {
    use larp_shader::{Container, FourCC};
    let c = Container::parse(container).ok()?;
    let programs = larp_shader::native_programs(c.part(FourCC::DXIL)?.data).ok()?;
    use larp_shader::HwStage;
    let native = programs.iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))?;
    let host = crate::shader_replace::without_translation(hash, stage, native)?;
    Some(native_half(host, programs))
}

/// The translation of `container`, or with `quad_masked` its quad mask variant
/// (`larp_shader::emit::translate_quad_masked`).
fn translate(container: &[u8], quad_masked: bool) -> Result<Translated, String> {
    use larp_shader::{Container, FourCC};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL) {
        Some(part) => larp_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = if quad_masked {
        crate::shader_cache::host_shader_quad_masked(container)?
    } else {
        crate::shader_cache::host_shader(container)?
    };
    Ok(native_half(host, programs))
}

/// [`translate`] of a mesh program as its variant for a pipeline without a pixel stage
/// ([`Shader::depth_trimmed`]).
fn translate_mesh_depth(container: &[u8]) -> Result<Translated, String> {
    use larp_shader::{Container, FourCC};
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL) {
        Some(part) => larp_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    Ok(native_half(crate::shader_cache::host_shader_mesh_depth(container)?, programs))
}

/// Whether a mesh program's variant binds what its translation binds: everything of the
/// two but the code is the same, so a stage laid out for one is laid out for the other.
fn mesh_depth_binds_alike(variant: &larp_shader::emit::HostShader, full: &larp_shader::emit::HostShader) -> bool {
    let mut variant = variant.clone();
    variant.dxil.clone_from(&full.dxil);
    variant == *full
}

/// The translation of `container` as [`translate`] makes it, straight from
/// the translator (no shader cache, no replacement): for the drain diet's
/// offline census of the programs' classes, a test run by hand.
#[cfg(test)]
pub(crate) fn translated_uncached(container: &[u8]) -> Result<Translated, String> {
    use larp_shader::{Container, FourCC};
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL) {
        Some(part) => larp_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = larp_shader::emit::translate(container).map_err(|e| e.to_string())?;
    Ok(native_half(host, programs))
}

/// [`Translated`] of `host` and the console programs of its container.
fn native_half(host: larp_shader::emit::HostShader, programs: Vec<larp_shader::NativeProgram>) -> Translated {
    use larp_shader::HwStage;
    let stores = programs.is_empty() || programs.iter().any(stores);
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let stores_images = programs.is_empty() || programs.iter().any(stores_images);
    let threads = programs.iter().find_map(|p| match p.io {
        larp_shader::native::StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    Translated { host, used, stores, stores_by_address, stores_images, threads, replaced: false, bound: None }
}

/// The console's ray-tracing structure builder (`XboxBvhBuilder.dll`; its programs are the
/// ones with a spilled user-data table) never runs: its calls are answered by host structures
/// (`crate::bvh`), so its stages are dispatched only when those calls are not hooked. Its
/// pipelines are created by the DLL as any other; none gets a host pipeline, and a dispatch of
/// one is dropped (`draw.rs`).
/// Whether `shaders` are a pipeline of the structure builder.
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use larp_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| larp_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(larp_shader::spill::is_spilled))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// What DLSS Ray Reconstruction notes of the draws or dispatches of the
/// title's pipeline `this` (`crate::rr::role`): 0 nothing.
pub(crate) fn rr_role(this: This) -> u8 {
    if this.is_null() { 0 } else { pipeline(this).rr }
}

/// The part the compute program of the title's pipeline `this` plays in the
/// stand-in for traced indoor light (`crate::indoor_light`): 0 none.
pub(crate) fn light_role(this: This) -> u8 {
    if this.is_null() {
        return crate::indoor_light::NONE;
    }
    let p = pipeline(this);
    *p.light.get_or_init(|| {
        p.shaders
            .iter()
            .find(|s| s.stage == "compute")
            .map_or(crate::indoor_light::NONE, |s| crate::indoor_light::role_of(&s.container))
    })
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
fn stores(program: &larp_shader::NativeProgram) -> bool {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to a texture through unordered
/// access: an image store or atomic, or code that does not decode. With
/// [`stores`] these are all of a program's unordered-access writes.
fn stores_images(program: &larp_shader::NativeProgram) -> bool {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Mimg) && i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"))
    })
}

/// Whether a console program can store through a raw address (title
/// memory by address, `memory.rs`): a flat, global or scalar-memory store
/// or atomic, or code that is not all known. A program that reads by
/// address and stores only through its views writes no copy of title
/// memory by address.
fn stores_by_address(program: &larp_shader::NativeProgram) -> bool {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                name.is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
            }
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    host: Arc<make::Pending>,
    /// Its quad mask variant's ([`quad_pipeline`]): the one queued at the
    /// start if the list had it (`make::listed`), else queued when a draw
    /// first asks for it.
    quad: OnceLock<Arc<make::Pending>>,
    /// Its vertex-form variants (`LARP_MESHVS=1`, [`vertex_pipeline`]): of its host pipeline
    /// and of its quad mask variant. Never set with the switch off.
    vertex: [OnceLock<Arc<vertex::Variant>>; 2],
    /// One of the ray-tracing structure builder's ([`of_builder`]): never made nor run.
    builder: bool,
    /// What DLSS Ray Reconstruction notes of its draws or dispatches
    /// (`crate::rr::role`): 0 nothing.
    rr: u8,
    /// Its part in the stand-in for traced indoor light (`crate::indoor_light::role_of`),
    /// worked out at its first dispatch with the option on.
    light: OnceLock<u8>,
    /// Whether its draws are left out, worked out once from its shaders:
    /// [`SKIP_LISTED`] (`LARP_SKIP_PIPELINES`), [`SKIP_DOF`] (the depth of
    /// field blend, left out while the option is off), [`SKIP_DOF_PREPARE`]
    /// and [`DOF_OTHER`]. [`is_skipped`] ran
    /// on every draw and compared the shaders' hash strings each time
    /// (12-10 profile: 0.9-1.6% of the recording threads' time).
    skip: u8,
    /// Limit-study probes (`crate::perfprobe`): its verdict for the current probe, and its
    /// counts under the census.
    probe: std::sync::atomic::AtomicU32,
    census: OnceLock<Arc<crate::perfprobe::Entry>>,
    /// Its mesh calls' counts (`crate::meshvs`): made at its first mesh call while
    /// `LARP_MESHVS` counts, never with the switch off.
    meshvs: OnceLock<Arc<crate::meshvs::Counts>>,
    /// The filter's word on its vertex form, for the current filter (`crate::meshvs::verdict`).
    meshvs_filter: std::sync::atomic::AtomicU32,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// The names of a pipeline's programs as their containers carry them (without the group), each
/// with its hash: what the limit-study probes match (`crate::perfprobe`).
fn probe_names(p: &Pipeline) -> String {
    census_names(&p.shaders)
}

/// The names of `shaders`' programs as the census gives them ([`probe_names`]).
pub(crate) fn census_names(shaders: &[Arc<Shader>]) -> String {
    let name = |s: &Arc<Shader>| {
        let n = crate::cullfirst::program_name(&s.container).map_or(s.stage, |n| n.rsplit(':').next().unwrap_or(n));
        format!("{n}[{}]", s.hash)
    };
    shaders.iter().map(name).collect::<Vec<_>>().join(" ")
}

/// What the current limit-study probe does with a draw (`kind`: `crate::perfprobe::DRAW`...) of
/// the title's pipeline `this`: `crate::perfprobe`'s bits.
pub(crate) fn probe(this: This, kind: u8) -> u8 {
    if this.is_null() {
        return 0;
    }
    let p = pipeline(this);
    crate::perfprobe::verdict(&p.probe, kind, || probe_names(p))
}

/// Counts a host draw or dispatch call of the title's pipeline `this` (`LARP_PERF_CENSUS`).
pub(crate) fn census(this: This, kind: u8, work: u64) {
    if !this.is_null() {
        let p = pipeline(this);
        p.census.get_or_init(|| crate::perfprobe::entry(kind, probe_names(p))).count(work);
    }
}

/// The counts of the mesh calls of the title's pipeline `this` (`LARP_MESHVS`, asked only
/// while it counts): named as the probes name it, with its first stage's container, the
/// mesh program a dump classifies.
pub(crate) fn meshvs_counts<'a>(this: This) -> Option<&'a Arc<crate::meshvs::Counts>> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    Some(p.meshvs.get_or_init(|| {
        crate::meshvs::entry(probe_names(p), p.shaders.first().map_or_else(Vec::new, |s| s.container.clone()))
    }))
}
/// [`Pipeline::skip`]: a shader of it is listed in `LARP_SKIP_PIPELINES`.
const SKIP_LISTED: u8 = 1;
/// [`Pipeline::skip`]: it holds the depth-of-field blend ([`DEPTH_OF_FIELD`]).
const SKIP_DOF: u8 = 2;
/// [`Pipeline::skip`]: it only prepares what the depth-of-field blend reads ([`DOF_PREPARE`]).
const SKIP_DOF_PREPARE: u8 = 4;
/// [`Pipeline::skip`]: another blend that would read it ([`DOF_OTHER_BLENDS`]); never left out.
const DOF_OTHER: u8 = 8;

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.load(std::sync::atomic::Ordering::Relaxed)
        || p.bound.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::trace!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "pipeline: first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// The host pipeline of a title pipeline if it is made, without asking for
/// it ([`host_pipeline`] queues it and may wait): for the drain diet, which
/// looks before the command's own ask (`crate::draindiet::glue`).
pub(crate) fn host_pipeline_made<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::made(&pipeline(this).host)
}

/// The steps of [`ask`].
pub(crate) const ASK_STEPS: usize = 6;

/// `LARP_PIPELINES_AHEAD=1`, `pa` (`crate::list::defer`): step `step` of asking into the cache what
/// the bind of title pipeline `this` reads, a few calls before that bind; the steps in order, each
/// some time after the one before, as it reads what that one asked for. A bind reads the title's
/// pipeline, what its host pipeline is made from, the host pipeline (of a mesh pipeline its
/// vertex-form variant's too), its stages, and of each stage the translation and the plan of its
/// tables: each found by a pointer in the one before.
///
/// `this` is of a call kept in the piece being recorded, which the same thread binds a few calls
/// later: the title keeps a pipeline while a list that names it is not run. Nothing is queued,
/// made or waited for. (With `LARP_PIPELINE_HEAP_CAP` a made pipeline is stamped with the frame
/// before it is read, as at a draw, so none is let go of under this look.)
pub(crate) fn ask(this: This, step: usize) {
    if this.is_null() {
        return;
    }
    if step == 0 {
        crate::recordcpu::ask(this.cast::<Pipeline>(), 1);
        return;
    }
    let p = pipeline(this);
    let vertex = p.vertex[0].get();
    if step == 1 {
        crate::recordcpu::ask(Arc::as_ptr(&p.host), 1);
        if let Some(v) = vertex {
            crate::recordcpu::ask(Arc::as_ptr(v), 1);
        }
        return;
    }
    let own = make::made(&p.host);
    let variant = vertex.and_then(|v| v.made());
    match step {
        2 => own.into_iter().chain(variant).for_each(|h| crate::recordcpu::ask(h, 1)),
        _ => {
            if let Some(h) = variant.or(own) {
                h.ask(step - 3);
            }
        }
    }
}

/// The hashes of title pipeline `this`'s shaders ([`Shader`]'s), in
/// description order; its host pipeline is not asked for (`crate::hudless`).
pub(crate) fn shader_hashes<'a>(this: This) -> impl Iterator<Item = &'a str> + Clone {
    let shaders: &'a [Arc<Shader>] = if this.is_null() { &[] } else { &pipeline(this).shaders };
    shaders.iter().map(|s| s.hash.as_str())
}

/// The quad mask variant of a title pipeline's host pipeline: its pixel
/// program's variant in place of the program (`Shader::quad_translated`), or a
/// pixel stage that kills by the mask where it has none, and the sample mask
/// all enabled (the quad mask takes the pipeline's place). Queued on first use;
/// `None` while it is being made, or if it cannot be made.
pub(crate) fn quad_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    make::ready(p.quad.get_or_init(|| make::shared(make::Pending::quad_of(&p.host))))
}

/// The vertex-form variant of a title mesh pipeline's host pipeline, or with `quad` of its
/// quad mask variant (`LARP_MESHVS=1`, asked only then): queued on first use, behind the
/// mesh form the draw already has. While it is being made, or if there is none, the draw
/// takes the mesh form ([`vertex::State`] says which).
pub(crate) fn vertex_pipeline<'a>(this: This, quad: bool) -> vertex::State<'a> {
    if this.is_null() {
        return vertex::State::Refused;
    }
    let p = pipeline(this);
    vertex::ready(p.vertex[usize::from(quad)].get_or_init(|| vertex::of(&p.host, quad)))
}

/// Whether the filter of `LARP_MESHVS=1` lets the title pipeline `this`, whose mesh program is
/// of `class`, be drawn in vertex form, or why not (`crate::meshvs::verdict`).
pub(crate) fn meshvs_passes(this: This, class: char) -> Result<(), crate::meshvs::Why> {
    let p = pipeline(this);
    crate::meshvs::verdict(&p.meshvs_filter, class, || probe_names(p))
}

/// Host pipelines queued and not made yet.
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// The title's watchdog in one line, for a crash record or a stall report
/// (`make::watchdog_note`; empty when its heartbeat is not known).
pub(crate) fn watchdog_note() -> String {
    make::watchdog_note()
}

/// The line after the frame line: pipelines made on the draw path since
/// the last one, those kept with nothing asking, and the memory
/// (`make::report_draw_path`).
pub(crate) fn report_draw_path() {
    make::report_draw_path();
}

/// Host pipelines, for the performance panel: made (compiled by the
/// driver) and loaded from the library since the start; being made now (our
/// translation and the driver's compile), and queued and not made yet.
pub(crate) fn host_counts() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [blobs::MADE.load(Relaxed), blobs::LOADED.load(Relaxed), make::making_now(), make::waiting()]
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(feature = "diagnostics")]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "LARP_SKIP_PIPELINES: expects 16-digit shader hashes, this one is ignored"
                );
                None
            }
        })
        .collect()
}

fn skipped_shader(shaders: &[Arc<Shader>]) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("LARP_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

pub(crate) fn is_skipped(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let skip = pipeline(this).skip;
    if skip == 0 {
        return false;
    }
    if skip & SKIP_LISTED != 0 {
        return true;
    }
    use std::sync::atomic::Ordering::Relaxed;
    if skip & DOF_OTHER != 0 {
        if !DOF_PREPARE_KEPT.swap(true, Relaxed) {
            tracing::info!("depth of field: another blend of the title runs, so what it reads is made again");
        }
        return false;
    }
    if DEPTH_OF_FIELD_ON.load(Relaxed) {
        return false;
    }
    if skip & SKIP_DOF_PREPARE != 0 {
        return !DOF_PREPARE_KEPT.load(Relaxed) && !dof_prepare_asked();
    }
    DEPTH_OF_FIELD_LEFT.fetch_add(1, Relaxed);
    true
}

/// The pixel shader of the title's depth-of-field blend: one tile-based
/// indirect draw a frame that blends a blurred picture into the scene's
/// colour by a weight from depth. It and the barrier after it took 1.9 to
/// 2.2 ms of the card a frame (the shader-cost session's timings, 12-06),
/// and the user asked for depth of field gone (11-30). Its draws are left
/// out unless the layer's "Depth of field" option is on
/// ([`set_depth_of_field`]); the pipeline is still made, so turning it on
/// takes effect at once.
const DEPTH_OF_FIELD: &str = "456f02b52910aabc";

/// The programs that only prepare what the blend reads: in the recorded frames (12-23) nothing
/// else reads their results, so they are left out with it. The passes that sort the screen's
/// tiles for it are not here: the heat haze reads their list.
const DOF_PREPARE: [&str; 3] = ["f987c56098b9faff", "44fdeb707f882b7d", "03c01507703d7449"];

/// The title's other blends of the same results. No log had one; once one runs, [`DOF_PREPARE`]
/// runs too.
const DOF_OTHER_BLENDS: [&str; 2] = ["8bdf68156179f2a0", "0e0a8a266fe79a4a"];

/// Whether [`DOF_PREPARE`] runs though the blend is left out ([`DOF_OTHER_BLENDS`]).
static DOF_PREPARE_KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `LARP_DOF_PREPARE=1`: [`DOF_PREPARE`] runs though the blend is left out (to compare).
fn dof_prepare_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_DOF_PREPARE").is_ok_and(|v| v.trim() == "1"))
}

/// The depth-of-field bits of [`Pipeline::skip`] for a pipeline of programs `hashes`.
fn dof_bits<'a>(hashes: impl Iterator<Item = &'a str>) -> u8 {
    hashes.fold(0, |bits, h| {
        bits | if h == DEPTH_OF_FIELD {
            SKIP_DOF
        } else if DOF_PREPARE.contains(&h) {
            SKIP_DOF_PREPARE
        } else if DOF_OTHER_BLENDS.contains(&h) {
            DOF_OTHER
        } else {
            0
        }
    })
}

/// Whether the title's depth of field is drawn ([`set_depth_of_field`]).
static DEPTH_OF_FIELD_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Draws of the depth-of-field blend left out since the start.
static DEPTH_OF_FIELD_LEFT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The layer's "Depth of field" option (`LARP_DEPTH_OF_FIELD`): the title's
/// depth-of-field blend drawn (`true`) or left out (the default).
pub fn set_depth_of_field(on: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if DEPTH_OF_FIELD_ON.swap(on, Relaxed) != on {
        tracing::info!(on, "depth of field: the title's blend {}", if on { "drawn" } else { "left out" });
    }
}

/// The option's line for the menu.
pub fn depth_of_field_status() -> String {
    use std::sync::atomic::Ordering::Relaxed;
    if DEPTH_OF_FIELD_ON.load(Relaxed) {
        "On: the title's depth of field is drawn.".to_owned()
    } else {
        format!("Off: the title's depth-of-field blend is left out ({} draws so far).", DEPTH_OF_FIELD_LEFT.load(Relaxed))
    }
}

/// Programs whose dispatches run no groups (`LARP_IDLE_PIPELINES=<hash>,...`,
/// the hashes as `LARP_SKIP_PIPELINES` takes them): the dispatch is bound as
/// any other, so everything the layer does around it (its tables, its
/// structure views, the writes it declares and their copies back) still
/// happens, and only the host's `Dispatch` / `ExecuteIndirect` is left out.
/// A skipped dispatch (`LARP_SKIP_PIPELINES`) is dropped before all that.
/// For a title pass whose output is to stay as it was: in VIctory, the
/// sun's checkerboard shadow trace (CS_TraceShadowRays_Checkerboard,
/// `559d9f0184e15fe3`) idle took the 16 x 16 boxes off shadow edges, and
/// dropping its dispatch instead skipped that bookkeeping (our fork,
/// nb3/ports 2903af0f, `VICTORY_SHADOW_CHECKERBOARD`).
fn idle_shader(shaders: &[Arc<Shader>]) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("LARP_IDLE_PIPELINES").unwrap_or_default();
        let hashes = parse_skip_hashes(&value);
        if !hashes.is_empty() {
            tracing::info!(
                ?hashes,
                "LARP_IDLE_PIPELINES: dispatches of these programs are bound and run no groups"
            );
        }
        hashes
    });
    if hashes.is_empty() {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

/// Dispatches left idle since the start ([`is_idle`]).
pub(crate) static IDLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the title's pipeline `this` is one whose dispatches run no
/// groups ([`idle_shader`]); counts it when it is.
pub(crate) fn is_idle(this: This) -> bool {
    let idle = !this.is_null() && idle_shader(&pipeline(this).shaders).is_some();
    if idle && IDLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
        tracing::info!("LARP_IDLE_PIPELINES: the first dispatch of one is bound and runs no groups");
    }
    idle
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(&p.shaders)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| {
                let why = make::missing(&p.host);
                if why.as_deref() == Some("being made") {
                    make::note_dropped(&p.host);
                }
                why
            })
    };
    if let Some(why) = why {
        note_why_of(this, why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why(why: String) {
    note_why_of(std::ptr::null_mut(), why);
}

/// [`note_why`] for a draw or dispatch of `this`: its listing line names
/// the pipeline's programs (and whether they are the structure builder's).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why_of(this: This, why: String) {
    crate::capture::op(0, || {
        let mut line = format!("DROPPED {why}");
        if !this.is_null() {
            let p = pipeline(this);
            for shader in &p.shaders {
                line.push_str(" | ");
                line.push_str(&shader.hash);
                if p.builder {
                    line.push_str(" (the structure builder's)");
                }
            }
        }
        line
    });
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Box<host::GraphicsState>>,
    mut record: created::Record,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline: created");
    let host = make::Pending::new(shaders.clone(), graphics);
    let builder = of_builder(&shaders);
    // The structure builder's are never made; every other is queued for
    // the workers now, and listed for the next start.
    let host = if builder || shaders.is_empty() {
        Arc::new(host)
    } else {
        for s in &shaders {
            record.shader(s);
        }
        created::note(host.key(), &record, &shaders);
        make::created(host)
    };
    let quad = OnceLock::new();
    let rr = crate::rr::role(shaders.iter().map(|s| (s.stage, s.hash.as_str(), s.container.as_slice())));
    let skip = if skipped_shader(&shaders).is_some() { SKIP_LISTED } else { 0 }
        | dof_bits(shaders.iter().map(|s| s.hash.as_str()));
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host,
        quad,
        builder,
        rr,
        light: OnceLock::new(),
        skip,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        probe: std::sync::atomic::AtomicU32::new(0),
        census: OnceLock::new(),
        vertex: [const { OnceLock::new() }; 2],
        meshvs: OnceLock::new(),
        meshvs_filter: std::sync::atomic::AtomicU32::new(0),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(shaders, None, created::Record::new(false), iid, out)
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        None,
        created::Record::new(false),
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes before the next subobject.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Bytes of a subobject the reader uses, excluding its trailing alignment.
/// Blend and sample-description subobjects are padded to 8 bytes for the next
/// subobject, but the final subobject need not include that padding.
fn subobject_data_size(kind: u32, padded_size: usize) -> usize {
    let data_size = match kind {
        8 => std::mem::size_of::<windows::Win32::Graphics::Direct3D12::D3D12_BLEND_DESC>(),
        17 => std::mem::size_of::<windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC>(),
        _ => return padded_size,
    };
    4 + data_size
}

/// The exclusive end of a subobject. A missing alignment tail is allowed
/// only when the subobject's data ends exactly at the end of the stream.
fn subobject_end(at: usize, padded_size: usize, data_size: usize, total: usize) -> Option<usize> {
    let data_end = at.checked_add(data_size)?;
    let padded_end = at.checked_add(padded_size)?;
    if padded_end <= total {
        Some(padded_end)
    } else {
        (data_end == total).then_some(data_end)
    }
}

/// `LARP_STREAM_BOUNDS` (on; `=0`: as before, a subobject past the
/// stream's end is read): a stream whose subobject runs past its end is
/// refused (`E_INVALIDARG`), but for the final subobject's alignment tail.
/// From gamingwithhomie/larp 37f7cb9 and bd86052 (#911, vanya890).
fn stream_bounds() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_STREAM_BOUNDS").is_ok_and(|v| v.trim() == "0"))
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    let mut graphics = host::GraphicsState::default();
    let mut record = created::Record::new(true);
    let mut at = 0;
    let bounds = stream_bounds();
    while desc.size.checked_sub(at).is_some_and(|remaining| remaining >= 8) {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject: of unknown size, the rest of the description is ignored"
            );
            break;
        };
        let (data_size, end) = if bounds {
            let data_size = subobject_data_size(kind, size);
            let Some(end) = subobject_end(at, size, data_size, desc.size) else {
                tracing::warn!(
                    kind,
                    at,
                    size,
                    data_size,
                    total = desc.size,
                    "pipeline subobject: truncated, the description is rejected (LARP_STREAM_BOUNDS=0: read as before)"
                );
                return E_INVALIDARG;
            };
            (data_size, end)
        } else {
            (size, at + size)
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8; a stream need not be 8-byte
            // aligned, so it is read unaligned (larpcity e221ce2a, via slopsoup 92b9daba, GPL-3.0).
            let code = unsafe { desc.stream.add(at + 8).cast::<Bytecode>().read_unaligned() };
            shaders.extend(copy(stage, &code));
        }
        // SAFETY: the subobject's data bytes, `data_size`, were checked above
        // (with `LARP_STREAM_BOUNDS=0`, taken to lie at `at` as before).
        unsafe {
            if graphics.read(kind, desc.stream.add(at)) {
                record.subobject(kind, desc.stream.add(at), data_size);
            }
        }
        at = end;
    }
    hand_out(shaders, Some(Box::new(graphics)), record, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed_held::<Pipeline, _>(this, || crate::list::freed(1))
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

/// A builder for threads that translate shaders or make pipelines, with an 8 MiB stack
/// (`LARP_WORKER_STACK_MB`, `0` leaves the size to Rust, at most 1024): the translator and the
/// driver's compiler overflowed the 2 MiB default (vodka #905, #481). Address space only; the
/// stack is committed as it is used. Port of vodka ad61e45 `worker_builder`, GPL-3.0.
pub(crate) fn worker_builder() -> std::thread::Builder {
    static MB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let mb = *MB.get_or_init(|| worker_stack_mb(std::env::var("LARP_WORKER_STACK_MB").ok().as_deref()));
    let builder = std::thread::Builder::new();
    if mb == 0 { builder } else { builder.stack_size(mb << 20) }
}

fn worker_stack_mb(asked: Option<&str>) -> usize {
    asked.and_then(|s| s.trim().parse().ok()).unwrap_or(8).min(1024)
}

#[cfg(test)]
mod worker_stack_tests {
    #[test]
    fn worker_stack_default_override_zero_and_cap() {
        for asked in [None, Some(""), Some("invalid"), Some("-1")] {
            assert_eq!(super::worker_stack_mb(asked), 8);
        }
        assert_eq!(super::worker_stack_mb(Some("0")), 0);
        assert_eq!(super::worker_stack_mb(Some(" 32 ")), 32);
        assert_eq!(super::worker_stack_mb(Some("4096")), 1024);
    }
}

pub(crate) mod blobs;
/// `LARP_CHUNKS=1` (off by default): pipelines made ahead by where the player stands.
mod chunks;
pub(crate) mod compiler_guard;
pub(crate) mod warm;
pub(crate) mod dedup;
mod created;
mod drawn;
pub(crate) mod firstbind;
pub(crate) mod host;
mod make;
mod names;

pub(crate) use make::{CardWaitFeed, card_wait_feeds};
pub(crate) use make::{glass_prepass_left_out, set_glass_safe_device};
pub(crate) mod samplers;
mod seed;
pub(crate) mod vertex;

/// `larp variant-bench`: the host's creation times of listed pipelines.
pub use host::variant_bench;

/// `larp_hle`'s thread placement binds the title's threads to `mask` (the
/// host's better cores): in the world the background's pipeline work runs
/// on the process's other processors (`make::set_title_processors`).
pub fn set_title_processors(mask: u64) {
    make::set_title_processors(mask);
}

/// Has the blobs' writer append to the lists of the title's creations
/// (`blobs::save_soon`); called by the host's sweep.
pub(crate) fn save_lists_soon() {
    blobs::save_soon();
}

/// The pipelines' part of the report when the host device is removed
/// (`blobs::removal_note`).
pub(crate) fn removal_note() -> String {
    blobs::removal_note()
}

/// `dump` prints every thread's stack (`larp_loader::dump_stacks`); the
/// stall observer calls it once a run, at its second report of a stall
/// (`crate::stall`).
pub fn stacks_at_stall(dump: fn()) {
    crate::stall::stacks_with(dump);
}

/// Keeps compiled host pipelines, and the list of the pipelines the title
/// creates, in `dir` (a folder of the cache) across runs.
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    blobs::use_pipeline_cache(dir);
}

/// `LARP_CHUNKS=1` (off by default): pipelines made ahead by where the player stands
/// (`chunks`); `title` the BLAKE3 of the exe (hex) mapped at `base`.
pub fn chunks_install(base: usize, title: &str) {
    chunks::install(base, title);
}

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`):
/// while the title's threads wait for pipelines it is fed ([`make`]).
pub fn feed_watchdog_at(at: usize) {
    make::feed_watchdog_at(at);
}

/// Holds the calling title thread, on its loading screen, until every
/// queued pipeline is made (`make::wait_until_all_made`).
pub fn wait_until_all_made() {
    make::wait_until_all_made();
}

/// What the window's caption adds while the title waits on its loading
/// screen for its pipelines (`make::loading_note`).
pub(crate) fn loading_note() -> String {
    make::loading_note()
}

/// The share of the queued pipelines that is made, 0 to 1
/// (`make::made_share`).
pub(crate) fn made_share() -> f32 {
    make::made_share()
}

/// Before the host device is made (`blobs::prepare_host`).
pub(crate) fn prepare_host() {
    blobs::prepare_host();
}

/// At the end of a run: the pipelines' blobs still queued are written
/// (`blobs::end`), and the title's creations the lists on disk lack
/// (`created::save`).
pub fn save_pipeline_cache() {
    crate::heapfeed::end();
    blobs::end();
    blobs::save_created();
    chunks::save();
}

pub use make::Prepared;

/// The launcher's shader compile, with no title (`prepare-shaders`): every
/// pipeline of the records of earlier runs made for its blob as the game's
/// start makes it, unless its blob is known on disk (`make::prepare`). The
/// pipeline cache is in use ([`use_pipeline_cache`]).
pub fn prepare_pipelines(stop: &dyn Fn() -> bool, progress: &mut dyn FnMut(u64, u64)) -> Prepared {
    make::prepare(stop, progress)
}

/// What [`prepare_pipelines`] would make, and those left out with their blob
/// known on disk (`make::count`).
pub fn pipelines_to_prepare() -> (u64, u64) {
    make::count()
}

/// The diagnostics report's line of the pipeline blobs (`blobs::report`).
#[cfg(feature = "diagnostics")]
pub(crate) fn blobs_report() {
    blobs::report();
}

/// Pixel programs translated (or taken from the cache) whose killed lanes go on with their
/// quad, and their kills (`larp_shader::emit::live_quad_kills`).
#[cfg(feature = "diagnostics")]
static LIVE_QUADS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Compute programs translated (or taken from the cache), not replaced, whose console waves run
/// as two host waves that meet around their LDS accesses, with their meetings made and left out
/// (`larp_shader::emit::HostShader::lds_meetings`).
#[cfg(feature = "diagnostics")]
static LDS_MEETINGS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The diagnostics report's line of [`LDS_MEETINGS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lds_meetings_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "compute programs whose console waves are two host waves meeting around their LDS accesses: {} \
         translated since the start, {} meetings made in them and {} left out where no LDS write lies since \
         they met (each named in a line \"console waves in two host waves\")",
        LDS_MEETINGS[0].load(Relaxed),
        LDS_MEETINGS[1].load(Relaxed),
        LDS_MEETINGS[2].load(Relaxed)
    );
}

/// Programs translated (or taken from the cache) that read other lanes as the console's lanes, and
/// those instructions, by kind (`larp_shader::emit::lane_reads`): pixel reads within a quad,
/// compute samples with implicit derivatives, `ds_bpermute_b32` in a compute wave of 64.
#[cfg(feature = "diagnostics")]
static LANE_READS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The diagnostics report's line of [`LANE_READS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lane_reads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    let n = |k: usize| LANE_READS[k].load(Relaxed);
    tracing::debug!(
        "cross-lane reads as the console's, translated since the start: pixel programs reading within their \
         quads through quad operations (helper lanes included) {} ({} reads); compute programs sampling by \
         gradients from their quads {} ({} samples); compute programs permuting within each half of a wave of \
         64 {} ({} permutes)",
        n(0),
        n(1),
        n(2),
        n(3),
        n(4),
        n(5)
    );
}

/// The diagnostics report's line of [`LIVE_QUADS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn live_quads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "pixel programs whose killed lanes go on with their quad (structure::live_quad_sources): {} \
         translated since the start, {} kills in them (each named in a line \"killed lanes go on \
         with their quad\")",
        LIVE_QUADS[0].load(Relaxed),
        LIVE_QUADS[1].load(Relaxed)
    );
}

/// For the memory report (`crate::memreport`): the lengths of the tables.
pub(crate) fn mem_lens(out: &mut Vec<(&'static str, u64)>) {
    use crate::memreport::push;
    push(out, "pipeline_shaders", SHADERS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |m| m.len()));
    make::mem_lens(out);
    blobs::mem_lens(out);
}

#[cfg(test)]
mod stream_tests {
    use super::{subobject_data_size, subobject_end};

    #[test]
    fn stream_subobject_bounds_allow_only_missing_final_padding() {
        // Blend (336 padded, 332 read) and sample description (16 padded,
        // 12 read) may omit their final 4-byte alignment tail.
        assert_eq!(subobject_data_size(8, 336), 332);
        assert_eq!(subobject_data_size(17, 16), 12);
        assert_eq!(subobject_end(0, 336, 332, 336), Some(336));
        assert_eq!(subobject_end(0, 336, 332, 332), Some(332));
        assert_eq!(subobject_end(0, 16, 12, 12), Some(12));

        // Rasterizer's 48 bytes are its 4-byte type plus 44-byte data, not
        // trailing padding; other subobjects have no optional tail either.
        assert_eq!(subobject_data_size(10, 48), 48);
        assert_eq!(subobject_data_size(9, 8), 8);
        assert_eq!(subobject_end(0, 48, 48, 48), Some(48));
        assert_eq!(subobject_end(0, 8, 8, 8), Some(8));
        assert_eq!(subobject_end(8, 8, 8, 16), Some(16));
        assert_eq!(subobject_end(8, 9, 9, 16), None);

        // Partial padding is not enough to start another subobject.
        assert_eq!(subobject_end(0, 336, 332, 333), None);
        assert_eq!(subobject_end(0, 336, 332, 335), None);
        assert_eq!(subobject_end(0, 336, 332, 331), None);
        assert_eq!(subobject_end(0, 16, 12, 13), None);
        assert_eq!(subobject_end(0, 16, 12, 15), None);

        // Checked arithmetic still rejects wrapped offsets and ends.
        assert_eq!(subobject_end(usize::MAX, 8, 4, usize::MAX), None);
        assert_eq!(subobject_end(usize::MAX - 3, 8, 4, usize::MAX), None);
    }
}

#[cfg(test)]
mod shadow_name_tests {
    #[test]
    fn what_prepares_the_depth_of_field_goes_with_the_blend_and_the_tile_passes_stay() {
        let bits = |h: &[&str]| super::dof_bits(h.iter().copied());
        assert_eq!(bits(&["0123456789abcdef", super::DEPTH_OF_FIELD]), super::SKIP_DOF);
        for h in super::DOF_PREPARE {
            assert_eq!(bits(&[h]), super::SKIP_DOF_PREPARE, "{h}");
        }
        for h in super::DOF_OTHER_BLENDS {
            assert_eq!(bits(&[h]), super::DOF_OTHER, "{h}");
        }
        // The tile passes, whose list the heat haze reads, and any other program.
        for h in ["291822a2", "6aa0d2e1", "2b17036b", "f8a6133b", "0123456789abcdef"] {
            assert_eq!(bits(&[h]), 0, "{h}");
        }
    }

    #[test]
    fn shadow_programs_are_known_by_the_title_s_name() {
        assert!(super::names_shadows(b"\0\x07MS_VS_CascadeShadows_draw_0123456789abcdef_Wrapped\0rest"));
        assert!(super::names_shadows(b"a:PS_LocalShadowTiles_0123_Wrapped"));
        assert!(!super::names_shadows(b"\0PS_DeferredLighting_0123_Wrapped\0Shadow"));
        assert!(!super::names_shadows(b"no name here: Shadow"));
    }
}
