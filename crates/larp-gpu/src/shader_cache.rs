//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it and its settings ([`build`]: the digests of its
//! output when a full run of the corpus checked it, else its sources), and
//! by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, a rebuild that changes no translation keeps every
//! one, and a rule by hash edited, added or removed translates again only
//! the programs it applies to. A screen effect the settings leave out
//! (heat haze, `LARP_HEAT_HAZE=0`) is in the keys of the programs it changes
//! and of no other ([`postfx_key`]). Entries go through `larp-pipeline`'s
//! content-addressed cache, which writes them atomically; an entry that
//! does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too, and [`Translate`]'s version
//! bumped (the key does not hold this file's text: `the_encoding_is_pinned`
//! fails until then).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use larp_pipeline::{Cache, Converter};
use larp_shader::emit::{HostShader, StaticSampler, Strips, UserData};
use larp_shader::resource::RootIndexedView;
use larp_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// What stands for the translator of this build with no switch set, as text: its output version's digests where a
/// corpus run named them, else its sources' digest ([`translator`] without the switches). The launcher compares it
/// with what the last start left ([`stale_since_last_start`]).
pub fn translator_stamp() -> String {
    match larp_shader::output_version() {
        Some(v) => format!("larp-shader output nv={} amd={}", v.nv, v.amd),
        None => format!("larp-shader sources {}", larp_shader::sources_digest()),
    }
}

/// The file in the cache folder that holds [`translator_stamp`] of the last start.
pub const STAMP_FILE: &str = "translator-stamp.txt";

/// `LARP_CACHE_STALE_NOTICE=1` (off by default): a start leaves [`translator_stamp`] in the cache folder
/// ([`STAMP_FILE`]) and the launcher's cache row says when an update has changed it, so the next start translates
/// again. Without it nothing is written and the row is as it was.
pub fn stale_notice_on() -> bool {
    std::env::var("LARP_CACHE_STALE_NOTICE").is_ok_and(|v| v.trim() == "1")
}

/// Whether the cache folder `dir` (the one `use_shader_cache` was given) was last used by another translator
/// than this build's with no switch: `None` where it holds no stamp (a cache from before the notice, or none).
/// Port of NitricAcidDev/Omega-VI ea60f29f32's idea (its shaderCacheRevision), GPL-3.0.
pub fn stale_since_last_start(dir: &std::path::Path) -> Option<bool> {
    let left = std::fs::read_to_string(dir.join(STAMP_FILE)).ok()?;
    Some(left.trim() != translator_stamp())
}

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    if stale_notice_on() {
        let stamp = translator_stamp();
        if std::fs::read_to_string(dir.join(STAMP_FILE)).map_or(true, |left| left.trim() != stamp) {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join(STAMP_FILE), stamp);
        }
    }
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What stands for the translator in the key ([`build`]). Its output's
/// digests when a full run of the corpus checked this translator
/// (`larp_shader::output_version`: `crates/larp-shader/output-digests.txt`
/// names its sources) and no translation switch is set: any build of the
/// same output then finds the entries, so a rebuild that changes no
/// translation translates nothing again. Else its sources' digest
/// (`larp_shader::sources_digest`), as before: a translator being changed,
/// or run with a switch (the corpus checks the output with every switch
/// unset), never finds another's entries.
fn translator() -> String {
    let switched = larp_shader::SWITCHES.iter().any(|name| std::env::var_os(name).is_some());
    // (`LARP_FMA_SPLIT=1` is a translation switch too, kept out of `SWITCHES`: `hash_fma_split`.)
    let switched = switched || larp_shader::emit::fma_split() || larp_shader::emit::lane_loop().any();
    match larp_shader::output_version() {
        Some(v) if !switched => {
            tracing::info!(version = v.version, "shader cache: translations kept by the translator's output version");
            format!("larp-shader output nv={} amd={}", v.nv, v.amd)
        }
        v => {
            tracing::info!(
                checked = v.is_some(),
                switched,
                "shader cache: translations kept by the translator's sources (no full corpus run named them, or a switch is set)"
            );
            format!("larp-shader sources {}", larp_shader::sources_digest())
        }
    }
}

/// What identifies this translator: the BLAKE3 of what stands for it
/// ([`translator`]: its output version, else its sources; the rules by
/// hash are not among them, each program's key takes its own, [`cached`])
/// and of the translation settings it runs with (the loop limit, the view
/// heap's null slot and the end of the title's slots there, the clean-up
/// passes, and every `LARP_` switch a translation reads,
/// `larp_shader::SWITCHES`). The entries' encoding is [`Translate`]'s
/// version.
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = larp_shader::emit::loop_limit();
        if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        // (constants held per program are each program's rules, not the
        // build's: `larp_shader::emit::rules_for`)
        let held = larp_shader::emit::program_constants_all();
        if !held.is_empty() {
            tracing::warn!(
                constants = ?held,
                "LARP_SHADER_CONSTANT_OF: these programs see constants of the user's"
            );
        }
        // (nor are the programs `LARP_SHADER_EXACT_HEAVY` names: their levels are each
        // program's rules too, so every other program's key stays as it is)
        let heavy = larp_shader::emit::exact_heavy_programs();
        if heavy != 0 {
            tracing::info!(
                programs = heavy,
                "LARP_SHADER_EXACT_HEAVY: these programs are translated with every exact clean-up pass"
            );
        }
        let mut hash = blake3::Hasher::new();
        hash.update(translator().as_bytes());
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then): known once the host is made, as it is now.
        hash.update(&[u8::from(larp_shader::emit::host_uses_wave32())]);
        // And whether the host is NVIDIA's, whose graphics stages add
        // `USER_ZERO` to user-data rows (#2811).
        hash.update(&[u8::from(larp_shader::emit::host_nvidia())]);
        // And the AMD forms, on AMD only: other hosts' keys stay as they were.
        hash_amd_settings(&mut hash);
        // And software ray tracing given by a card without DXR tier 1.1 (`LARP_SOFT_RT` unset,
        // `larp_shader::emit::sites::soft_rt`): on such a card only, so other hosts' keys stay.
        if std::env::var_os("LARP_SOFT_RT").is_none_or(|v| v.is_empty()) && larp_shader::emit::sites::soft_rt_by_host() {
            hash.update(b"soft ray tracing: no DXR tier 1.1");
        }
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        for name in larp_shader::SWITCHES {
            hash.update(name.as_bytes());
            hash.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                hash.update(value.as_encoded_bytes());
            }
            hash.update(&[0]);
        }
        // And `LARP_FMA_SPLIT=1`, only when on: unset, the key is the one of before.
        let fma_split = larp_shader::emit::fma_split();
        tracing::info!(on = fma_split, "LARP_FMA_SPLIT: fused f32 multiply-adds translated as a multiply and an add when on (default off)");
        hash_fma_split(&mut hash, fma_split);
        // And `LARP_SOFT_RT_MISS=1` under software ray tracing, only when on: unset, the key is
        // the one of before.
        if larp_shader::emit::soft_rt_miss() {
            tracing::info!("LARP_SOFT_RT_MISS: under software ray tracing every node test answers an empty node (the walks end at once)");
            hash.update(b"LARP_SOFT_RT_MISS=1");
        }
        // And `LARP_SHADER_LANE_LOOP`, only when it names a stage.
        let lane_loop = larp_shader::emit::lane_loop_key();
        tracing::info!(stages = lane_loop, "LARP_SHADER_LANE_LOOP: loops over lanes of equal value run once in the named stages (default none)");
        if !lane_loop.is_empty() {
            hash.update(b"LARP_SHADER_LANE_LOOP=");
            hash.update(lane_loop.as_bytes());
            hash.update(&larp_shader::emit::lane_loop_rounds().to_le_bytes());
        }
        // And which clean-up passes ran over the translated code.
        hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
        *hash.finalize().as_bytes()
    })
}

/// The AMD part of the translations' key ([`build`]): on an AMD host only, so
/// other hosts' keys stay as they were. The AMD forms' switches
/// (`LARP_HEAP_FIRST_LANE`, `LARP_NO_LIVE_QUADS`) default on there, and a
/// switch set is keyed by `larp_shader::SWITCHES` already. Port of vodka
/// ad61e45 `hash_amd_settings`, GPL-3.0.
fn hash_amd_settings(hash: &mut blake3::Hasher) {
    if larp_shader::emit::host_is_amd() {
        hash.update(b"amd");
    }
}

/// `LARP_FMA_SPLIT` in the translations' key ([`build`]): only when on, so with the switch
/// unset every key stays as it was. It is not one of `larp_shader::SWITCHES`, whose names are
/// hashed set or not. On, the translator is also keyed by its sources ([`translator`]).
fn hash_fma_split(hash: &mut blake3::Hasher, on: bool) {
    if on {
        hash.update(b"LARP_FMA_SPLIT=1");
    }
}

#[test]
fn the_fma_split_is_in_the_key_only_when_on() {
    let key = |on: bool| {
        let mut hash = blake3::Hasher::new();
        hash.update(b"what came before");
        hash_fma_split(&mut hash, on);
        *hash.finalize().as_bytes()
    };
    assert_eq!(key(false), *blake3::hash(b"what came before").as_bytes(), "off: the key of before");
    assert_ne!(key(true), key(false), "on: translations of its own");
}

/// This translator's identity ([`build`]): part of what the names of the
/// pipelines' blobs follow from (`pipeline::names`).
pub(crate) fn identity() -> [u8; 32] {
    *build()
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, "shader.dxil", translate)
}

/// The quad mask variant of a pixel program's translation
/// (`larp_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, "shader-quad-mask.dxil", translate)
}

/// The variant of a mesh program's translation for a pipeline without a pixel stage
/// (`larp_shader::emit::translate_mesh_trimmed` keeping what the rasterizer reads,
/// `LARP_MESH_DEPTH_TRIM`), from the cache when there is one: an entry of its own, beside
/// the program's translation, whose key is as it was.
pub(crate) fn host_shader_mesh_depth(container: &[u8]) -> Result<HostShader, String> {
    let keep = larp_shader::emit::OutputKeep::RASTERIZER;
    let translate = |c: &[u8]| larp_shader::emit::translate_mesh_trimmed(c, keep).map_err(|e| e.to_string());
    translation(container, "shader-mesh-depth.dxil", translate)
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    // The screen effects left out of this program ([`postfx_strips`]; none unless the settings
    // ask, and then of the few programs that carry them): set around the translation itself, so
    // every way to it (a cache miss, the retry of an entry that does not read back, no cache) on
    // whatever thread asks for it translates with them; and part of the key of this program's
    // entry alone ([`postfx_key`]).
    let strips = postfx_strips(container);
    let translate = |c: &[u8]| larp_shader::emit::with_postfx_strips(strips, || translate(c));
    // A translation held back from the promotion the switches ask for
    // (`larp_shader::emit::promotion_held_back`: the host's fallback, a replaced
    // program's interface) is an entry of its own: the switches, in the build's
    // key, do not tell it from the promoted one. (Every id as it was otherwise.)
    let id = if larp_shader::emit::promotion_held_back() { held_back(id) } else { id };
    let out = match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build(),
            larp_shader::emit::host_uses_wave32(),
            larp_shader::emit::differs_by_diagnostics(container),
            &postfx_key(larp_shader::emit::rules_for(container), strips),
            container,
            translate,
        ),
        None => translate(container),
    };
    if strips.any() {
        stripped(container, id, strips, &out);
    }
    if larp_shader::emit::mesh_own_counts() {
        say_mesh_own_counts();
    }
    out
}

/// The entry of a translation held back from promotion, beside the entry `id`.
fn held_back(id: &'static str) -> &'static str {
    match id {
        "shader.dxil" => "shader-unpromoted.dxil",
        "shader-quad-mask.dxil" => "shader-quad-mask-unpromoted.dxil",
        "shader-mesh-depth.dxil" => "shader-mesh-depth-unpromoted.dxil",
        // (no other entry is made through `translation`)
        other => other,
    }
}

/// `LARP_MESH_OWN_COUNTS=1` (`larp_shader::emit::mesh_own_counts`; in the mesh programs' own
/// keys, `larp_shader::emit::rules_for`): says once how many of the first mesh programs this
/// run translated tell the host their own counts. Translations served from the cache are not
/// counted (`larp corpus run` counts every program).
fn say_mesh_own_counts() {
    /// Mesh programs translated before the line is written.
    const FIRST: u64 = 64;
    static SAID: AtomicBool = AtomicBool::new(false);
    let (stated, kept) = larp_shader::emit::mesh_own_counts_report();
    if stated + kept >= FIRST && !SAID.swap(true, Ordering::Relaxed) {
        tracing::info!(
            stated,
            kept,
            "LARP_MESH_OWN_COUNTS: mesh programs translated so far that state their own output counts, and that keep the declared maxima"
        );
    }
}

// The screen effect options: ported from Project Kovak (`engine/renderer/src/shader_cache.rs`,
// GPL-3.0-or-later, github.com/wagnur/Project-Kovak, commit 6d3e3fd; it names Darner's
// `darner-gpu` `shader_cache`, GPL-3.0-or-later, release v2026.12.04.01, as its source;
// licenses/PROJECT-KOVAK-GPL-3.0.txt). Heat haze only.

/// Whether heat haze is kept, as the settings asked ([`ask_heat_haze`]); kept unless asked
/// otherwise.
static KEEP_HEAT_HAZE: AtomicBool = AtomicBool::new(true);

/// The screen effects left out, as they were asked at the first translation ([`postfx_asked`]).
static ASKED: OnceLock<Strips> = OnceLock::new();

/// Keeps the heat-haze shimmer (`kept`) or takes the built-in zero-heat-haze skip path in
/// `PS_EarlyComposite_HeatHaze_*` and `CS_*ApplyDiffusionInScattering_HeatHaze` (the settings'
/// `heat_haze` row). Given by `larp_hle::settings` when it loads, before the title runs: read
/// once, at the first translation, so a later ask changes nothing until the next start.
pub fn ask_heat_haze(kept: bool) {
    KEEP_HEAT_HAZE.store(kept, Ordering::Relaxed);
    if let Some(&asked) = ASKED.get()
        && asked.heat_haze == kept
        && heat_haze_env_kept()
    {
        tracing::warn!(kept, "heat haze: asked after the first translation, it takes effect at the next start");
    }
}

/// `LARP_HEAT_HAZE=0` leaves heat haze out; unset or anything else keeps it. Read here too (the
/// settings give the same variable, [`ask_heat_haze`]), so that a run without the settings file
/// (the pipelines prepared before the game, the tools) translates as the game will.
fn heat_haze_env_kept() -> bool {
    !std::env::var("LARP_HEAT_HAZE").is_ok_and(|v| v.trim() == "0")
}

/// The option's line for the menu.
pub fn heat_haze_status() -> String {
    let asked_kept = KEEP_HEAT_HAZE.load(Ordering::Relaxed) && heat_haze_env_kept();
    match ASKED.get() {
        Some(running) if running.heat_haze == asked_kept => {
            format!("This run {} heat haze; the change takes effect at the next start.", if asked_kept { "leaves out" } else { "draws" })
        }
        _ if asked_kept => "On: the title's heat haze is drawn.".to_owned(),
        _ => "Off: the shimmer over hot roads, exhausts and fires is left out (not the underwater one).".to_owned(),
    }
}

/// The strips for the screen effects kept or not.
fn strips_of(heat_haze: bool) -> Strips {
    Strips { heat_haze: !heat_haze }
}

/// The screen effects left out, read once at the first translation (the settings ask before
/// the title runs, [`ask_heat_haze`]) and said then when any is. The translator reads none of
/// them, so they are not in `larp_shader::SWITCHES`: only the programs they change get keys of
/// their own ([`postfx_key`]).
pub(crate) fn postfx_asked() -> Strips {
    *ASKED.get_or_init(|| {
        let asked = strips_of(KEEP_HEAT_HAZE.load(Ordering::Relaxed) && heat_haze_env_kept());
        if asked.any() {
            tracing::info!(
                heat_haze = !asked.heat_haze,
                "screen effects left out (settings heat_haze = off, LARP_HEAT_HAZE=0): the programs they change are \
                 translated without them"
            );
        }
        asked
    })
}

/// Which of the screen effects asked to be left out ([`postfx_asked`]) change the program of
/// `container` (`larp_shader::emit::postfx_strips_for`: only a program of exactly the shape
/// looked for); none when none is asked, without a look at the container.
pub(crate) fn postfx_strips(container: &[u8]) -> Strips {
    strips_asked_of(container, postfx_asked())
}

/// [`postfx_strips`] for what is `asked`.
fn strips_asked_of(container: &[u8], asked: Strips) -> Strips {
    if !asked.any() {
        return Strips::default();
    }
    larp_shader::emit::postfx_strips_for(container, asked)
}

/// The key part of a program's rules by hash (`larp_shader::emit::rules_for`), with the screen
/// effects left out of it: `rules` unchanged when none is, so every other program keeps its
/// entry, whatever the options; else a digest of its own for each set of them, so a
/// translation is never served to a run that leaves out other effects.
fn postfx_key(rules: [u8; 32], strips: Strips) -> [u8; 32] {
    if !strips.any() {
        return rules;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(&rules);
    hasher.update(b"postfx strips");
    // (one byte an effect, in the order they were added: a strip added later keeps these keys)
    hasher.update(&[u8::from(strips.heat_haze)]);
    *hasher.finalize().as_bytes()
}

/// Says that a program was given out with screen effects left out: a warning when it does not
/// translate without them.
fn stripped(container: &[u8], id: &'static str, strips: Strips, out: &Result<HostShader, String>) {
    let hash = blake3::hash(container).to_hex();
    let hash = &hash[..16];
    match out {
        Err(e) => tracing::warn!(
            hash,
            entry = id,
            ?strips,
            error = %e,
            "screen effects left out: the program does not translate without them"
        ),
        Ok(_) => tracing::debug!(hash, entry = id, ?strips, "screen effects left out of this program"),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules and container in ([`KEYED`] bytes before the container), the encoded
/// translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        2
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[KEYED..]).map_err(anyhow::Error::msg)?;
        let _zone = larp_tracy::zone!("shader cache: encode");
        Ok(encode(&shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

/// What an entry is kept by ([`cached`]): the build, the host wave mode, the diagnostics mark
/// and the rules ([`KEYED`] bytes), then the container.
fn key_input(build: &[u8; 32], wave32: bool, diagnostics: bool, rules: &[u8; 32], container: &[u8]) -> Vec<u8> {
    let input = [&build[..], &[u8::from(wave32)], &[u8::from(diagnostics)], &rules[..], container].concat();
    debug_assert_eq!(input.len(), KEYED + container.len());
    input
}

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`larp_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`larp_shader::emit::rules_for`).
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = key_input(build, wave32, diagnostics, rules, container);
    let converter = Translate {
        id,
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = larp_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

/// A mesh program's vertex form (`LARP_MESHVS`, `larp_shader::emit::translate_vertex_form`)
/// as the layer keeps it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VertexForm {
    pub(crate) host: HostShader,
    /// The vertices of a group.
    pub(crate) vertices: u32,
    /// The class of the program's first-lane reads: `a`, `b` or `c`.
    pub(crate) class: char,
}

/// The cache entry's name of a vertex form made with `options`: one for each, so the forms
/// of a run with other options are kept apart.
fn vertex_form_id(options: larp_shader::emit::VertexOptions) -> &'static str {
    use larp_shader::emit::{Classes, FirstLane};
    /// The names of one way of [`Classes`] and [`FirstLane`]: as it is, with `early`, with
    /// `trim`, with both; then the same of the forms of indexed draws.
    macro_rules! ids {
        ($way:literal) => {
            [
                concat!("shader-vertex-form.", $way, ".dxil"),
                concat!("shader-vertex-form.", $way, ".early.dxil"),
                concat!("shader-vertex-form.", $way, ".trim.dxil"),
                concat!("shader-vertex-form.", $way, ".early.trim.dxil"),
                concat!("shader-vertex-form.", $way, ".indexed.dxil"),
                concat!("shader-vertex-form.", $way, ".early.indexed.dxil"),
                concat!("shader-vertex-form.", $way, ".trim.indexed.dxil"),
                concat!("shader-vertex-form.", $way, ".early.trim.indexed.dxil"),
            ]
        };
    }
    let ids = match (options.classes, options.first) {
        (Classes::A, FirstLane::Console) => ids!("a"),
        (Classes::A, FirstLane::Host) => ids!("a.host"),
        (Classes::Ab, FirstLane::Console) => ids!("ab"),
        (Classes::Ab, FirstLane::Host) => ids!("ab.host"),
        (Classes::Abc, FirstLane::Console) => ids!("abc"),
        (Classes::Abc, FirstLane::Host) => ids!("abc.host"),
    };
    ids[usize::from(options.early) + 2 * usize::from(options.trim) + 4 * usize::from(options.indexed)]
}

/// The vertex form of the mesh program in `container`, from the cache when there is one:
/// an entry of its own beside the program's translation, asked for only with `LARP_MESHVS`
/// on. A program without a vertex form has an entry too (the reason): finding that out
/// takes a translation. The key holds what the translations' holds and the translator's
/// sources always: no corpus run names the vertex forms' bytes.
pub(crate) fn vertex_form(container: &[u8], options: larp_shader::emit::VertexOptions) -> Result<VertexForm, String> {
    let translate = |c: &[u8]| {
        larp_shader::emit::translate_vertex_form(c, options).map_err(|e| e.to_string()).and_then(|form| {
            let class = match form.class {
                larp_shader::emit::LaneClass::Plain => 'a',
                larp_shader::emit::LaneClass::Companion => 'b',
                larp_shader::emit::LaneClass::LaneGuarded => 'c',
                larp_shader::emit::LaneClass::No(why) => return Err(why.to_owned()),
            };
            Ok(VertexForm { host: form.shader, vertices: form.vertices, class })
        })
    };
    let Some(cache) = CACHE.get() else {
        return translate(container);
    };
    let sources = blake3::hash(larp_shader::sources_digest().as_bytes());
    let input = [
        &build()[..],
        &sources.as_bytes()[..],
        &[u8::from(larp_shader::emit::host_uses_wave32())],
        &larp_shader::emit::rules_for(container)[..],
        container,
    ]
    .concat();
    let converter = TranslateVertex { id: vertex_form_id(options), translate };
    let path = cache.get_or_convert(&converter, &input).map_err(|e| format!("{e:#}"))?;
    match std::fs::read(&path).ok().and_then(|b| decode_vertex_form(&b)) {
        Some(entry) => entry,
        None => {
            tracing::debug!(path = %path.display(), "shader cache: vertex form entry unreadable, translated again");
            let _ = std::fs::remove_file(&path);
            (converter.translate)(container)
        }
    }
}

/// The bytes of a vertex form's key before the container ([`vertex_form`]).
const VERTEX_KEYED: usize = 32 + 32 + 1 + 32;

/// The vertex form's converter: the entry is [`encode_vertex_form`]'s.
struct TranslateVertex<F> {
    id: &'static str,
    translate: F,
}

impl<F: Fn(&[u8]) -> Result<VertexForm, String> + Send + Sync> Converter for TranslateVertex<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        Ok(encode_vertex_form(&(self.translate)(&input[VERTEX_KEYED..])))
    }
}

const VERTEX_MAGIC: &[u8; 4] = b"LVF1";
const RECT_VS_MAGIC: &[u8; 4] = b"LRV1";

/// Zero-GS rectangle-list vertex shader (`LARP_ZERO_GS_RECT=1`,
/// `larp_shader::emit::translate_rect_vs`), cached under its own converter ID so it never
/// collides with the normal vertex shader cache entry.
pub(crate) fn rect_vs(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_rect_vs(c).map_err(|e| e.to_string());
    let Some(cache) = CACHE.get() else {
        return translate(container);
    };
    let sources = blake3::hash(larp_shader::sources_digest().as_bytes());
    let input = [
        &build()[..],
        &sources.as_bytes()[..],
        &[u8::from(larp_shader::emit::host_uses_wave32())],
        &larp_shader::emit::rules_for(container)[..],
        container,
    ]
    .concat();
    let converter = TranslateRectVs { translate };
    let path = cache.get_or_convert(&converter, &input).map_err(|e| format!("{e:#}"))?;
    match std::fs::read(&path).ok().and_then(|b| decode_rect_vs(&b)) {
        Some(entry) => entry,
        None => {
            tracing::debug!(path = %path.display(), "shader cache: rect_vs entry unreadable, translated again");
            let _ = std::fs::remove_file(&path);
            (converter.translate)(container)
        }
    }
}

struct TranslateRectVs<F> {
    translate: F,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for TranslateRectVs<F> {
    fn id(&self) -> &'static str {
        "shader-rect-vs.dxil"
    }
    fn version(&self) -> u32 {
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        Ok(encode_rect_vs(&(self.translate)(&input[VERTEX_KEYED..])))
    }
}

fn encode_rect_vs(form: &Result<HostShader, String>) -> Vec<u8> {
    let mut out = RECT_VS_MAGIC.to_vec();
    match form {
        Err(why) => {
            out.push(0);
            out.extend(why.as_bytes());
        }
        Ok(host) => {
            out.push(1);
            out.extend(encode(host));
        }
    }
    out
}

fn decode_rect_vs(bytes: &[u8]) -> Option<Result<HostShader, String>> {
    let rest = bytes.strip_prefix(RECT_VS_MAGIC)?;
    match *rest.first()? {
        0 => Some(Err(String::from_utf8(rest[1..].to_vec()).ok()?)),
        1 => Some(Ok(decode(rest.get(1..)?)?)),
        _ => None,
    }
}

/// A vertex form's entry: the tag; then 0 and the reason there is none, or 1, the vertices
/// of a group, the class and the shader as every translation's entry holds it ([`encode`]).
fn encode_vertex_form(form: &Result<VertexForm, String>) -> Vec<u8> {
    let mut out = VERTEX_MAGIC.to_vec();
    match form {
        Err(why) => {
            out.push(0);
            out.extend(why.as_bytes());
        }
        Ok(form) => {
            out.push(1);
            out.extend(form.vertices.to_le_bytes());
            out.push(form.class as u8);
            out.extend(encode(&form.host));
        }
    }
    out
}

fn decode_vertex_form(bytes: &[u8]) -> Option<Result<VertexForm, String>> {
    let rest = bytes.strip_prefix(VERTEX_MAGIC)?;
    match *rest.first()? {
        0 => Some(Err(String::from_utf8(rest[1..].to_vec()).ok()?)),
        1 => {
            let vertices = u32::from_le_bytes(rest.get(1..5)?.try_into().ok()?);
            let class = char::from(*rest.get(5)?);
            if !matches!(class, 'a' | 'b' | 'c') {
                return None;
            }
            Some(Ok(VertexForm { host: decode(rest.get(6..)?)?, vertices, class }))
        }
        _ => None,
    }
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    // (left out when there are none, and there are no promoted bindings: the
    // layout of every program without them is the one before them)
    if !s.table_cbvs.is_empty() || s.has_promotions() {
        word(&mut out, s.table_cbvs.len() as u32);
    }
    for &(slot, dword, end) in &s.table_cbvs {
        for value in [u32::from(slot), dword, end] {
            word(&mut out, value);
        }
    }
    // The bindings promoted out of tables (`LARP_PROMOTE_BINDINGS`), left out
    // likewise when there are none.
    if s.has_promotions() {
        let p = &s.promoted;
        for list in [&p.views, &p.uavs] {
            word(&mut out, list.len() as u32);
            for &(reg, slot, entry) in list {
                for value in [u32::from(reg), u32::from(slot), entry] {
                    word(&mut out, value);
                }
            }
        }
        word(&mut out, p.samplers.len() as u32);
        for &(reg, slot, first, count) in &p.samplers {
            for value in [u32::from(reg), u32::from(slot), first, u32::from(count)] {
                word(&mut out, value);
            }
        }
        // (the raw buffers among the views, `LARP_PROMOTE_TABLE_SRVS`: left out when there
        // are none, as in every entry before them)
        if p.raw_views != 0 {
            word(&mut out, u32::from(p.raw_views));
        }
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = if r.0.is_empty() { 0 } else { r.word()? as usize };
    let mut table_cbvs = Vec::with_capacity(n.min(16));
    for _ in 0..n {
        table_cbvs.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?));
    }
    let mut promoted = larp_shader::emit::Promoted::default();
    if !r.0.is_empty() {
        let byte = |v: u32| u8::try_from(v).ok();
        for list in [&mut promoted.views, &mut promoted.uavs] {
            let n = r.word()? as usize;
            if n > 64 {
                return None;
            }
            for _ in 0..n {
                list.push((byte(r.word()?)?, byte(r.word()?)?, r.word()?));
            }
        }
        let n = r.word()? as usize;
        if n > 64 {
            return None;
        }
        for _ in 0..n {
            promoted.samplers.push((byte(r.word()?)?, byte(r.word()?)?, r.word()?, byte(r.word()?)?));
        }
        if promoted.is_empty() {
            return None;
        }
        if !r.0.is_empty() {
            promoted.raw_views = byte(r.word()?).filter(|&n| n != 0 && n <= 64)?;
        }
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        table_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
        promoted,
    })
}

#[cfg(test)]
#[path = "../../larp-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use larp_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-boundary-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        cached(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            translate,
        )
        .expect("load shader translation")
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

/// The key does not hold this file's text ([`build`]): a change of the
/// entries' encoding must bump [`Translate`]'s version, which keeps the
/// entries of the old encoding apart, and then this pin (the digest of a
/// shader that sets every field).
#[cfg(test)]
#[test]
fn the_encoding_is_pinned() {
    let shader = HostShader {
        stage: HwStage::Cs,
        dxil: vec![0x44, 0x58, 0x42, 0x43, 1, 2, 3],
        user_data: vec![
            UserData { index: 3, slot: 1, root: RootType::Constants, dword: 2 },
            UserData { index: 9, slot: 4, root: RootType::Table, dword: 0 },
        ],
        samplers: vec![[1, 2, 3, 4], [5, 6, 7, 8]],
        static_samplers: vec![StaticSampler {
            filter: 0x15,
            address: [1, 3, 4],
            mip_lod_bias: -0.5,
            max_anisotropy: 8,
            comparison: 2,
            border: 1,
            min_lod: 0.25,
            max_lod: 12.0,
        }],
        root_cbvs: vec![0, 2],
        table_cbvs: vec![(3, 16, 272)],
        root_srvs: vec![5],
        root_uavs: vec![6, 7],
        root_indexed_views: vec![RootIndexedView {
            table_slot: 3,
            constant_slot: 1,
            constant_dword: 2,
            byte_offset: 16,
            shift: 5,
        }],
        half_views: vec![(3, 7)],
        half_accesses: 11,
        lds_meetings: [4, 1],
        constant_reads: vec![(1, 2, 3, 4)],
        slot_views: vec![(2, 9)],
        promoted: Default::default(),
    };
    let bytes = encode(&shader);
    assert_eq!(decode(&bytes), Some(shader.clone()), "an entry does not read back");
    let converter = Translate {
        id: "shader.dxil",
        translate: |_: &[u8]| Err(String::new()),
        ran: AtomicBool::new(false),
    };
    let version = converter.version();
    assert_eq!(
        (version, &blake3::hash(&bytes).to_hex()[..16]),
        (2, "bd9f50e12d1730f6"),
        "the entries' encoding changed: bump `Translate::version` and this pin"
    );
    // Promoted bindings read back too, with table constant views and without
    // (their section follows the views' count, written then even when 0); an
    // entry without them keeps the bytes above.
    let promoted = larp_shader::emit::Promoted {
        views: vec![(0, 3, 2), (1, 3, 5)],
        uavs: vec![(0, 4, 1)],
        samplers: vec![(0, 2, 1, 3)],
        raw_views: 0,
    };
    for table_cbvs in [vec![(3, 16, 272)], Vec::new()] {
        let with = HostShader { table_cbvs, promoted: promoted.clone(), ..shader.clone() };
        assert_eq!(decode(&encode(&with)), Some(with), "an entry with promoted bindings does not read back");
    }
    // With raw buffers among the promoted views (`LARP_PROMOTE_TABLE_SRVS`): a word
    // after the samplers; an entry without any is as before.
    let raw = larp_shader::emit::Promoted { raw_views: 1, ..promoted.clone() };
    let with_raw = HostShader { promoted: raw, ..shader.clone() };
    let bytes = encode(&with_raw);
    assert_eq!(decode(&bytes), Some(with_raw), "an entry with promoted raw buffers does not read back");
    let plain = encode(&HostShader { promoted: promoted.clone(), ..shader.clone() });
    assert_eq!(bytes.len(), plain.len() + 4);
    let without = HostShader { table_cbvs: Vec::new(), ..shader.clone() };
    assert_eq!(decode(&encode(&without)), Some(without));
}

/// A vertex form's entry reads back, with a form and with the reason there is none; a
/// damaged one is no entry; and each set of options has a name of its own.
#[cfg(test)]
#[test]
fn a_vertex_form_entry_reads_back() {
    use larp_shader::emit::{Classes, FirstLane, VertexOptions};
    let host = HostShader {
        stage: HwStage::Ms,
        dxil: vec![0x44, 0x58, 0x42, 0x43, 9, 8],
        user_data: vec![UserData { index: 3, slot: 1, root: RootType::Constants, dword: 2 }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: vec![1],
        table_cbvs: Vec::new(),
        root_srvs: vec![5],
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0, 0],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        promoted: Default::default(),
    };
    let form = Ok(VertexForm { host, vertices: 384, class: 'b' });
    let bytes = encode_vertex_form(&form);
    assert_eq!(decode_vertex_form(&bytes), Some(form));
    let none = Err("a vertex form of a class C program".to_owned());
    assert_eq!(decode_vertex_form(&encode_vertex_form(&none)), Some(none));
    assert_eq!(decode_vertex_form(&bytes[..bytes.len() - 1]), None);
    assert_eq!(decode_vertex_form(b"VSH1"), None);
    let mut other = bytes.clone();
    other[9] = b'z';
    assert_eq!(decode_vertex_form(&other), None, "a class that is none");
    let mut ids = Vec::new();
    for classes in [Classes::A, Classes::Ab, Classes::Abc] {
        for first in [FirstLane::Console, FirstLane::Host] {
            for (early, trim) in [(false, false), (true, false), (false, true), (true, true)] {
                for indexed in [false, true] {
                    ids.push(vertex_form_id(VertexOptions { classes, first, early, trim, indexed }));
                }
            }
        }
    }
    ids.extend(["shader.dxil", "shader-quad-mask.dxil", "shader-mesh-depth.dxil", "shader-rect-vs.dxil"]);
    // (and the entries of translations held back from promotion)
    ids.extend(["shader.dxil", "shader-quad-mask.dxil", "shader-mesh-depth.dxil"].map(held_back));
    let distinct: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(distinct.len(), ids.len(), "{ids:?}");
}

#[cfg(test)]
mod postfx_tests {
    use super::*;

    const HEAT_HAZE: Strips = Strips { heat_haze: true };

    /// An entry's key bytes for `container` as build 49 made them (the rules alone), and as
    /// they are made now with `asked` left out.
    fn keys(container: &[u8], asked: Strips) -> (Vec<u8>, Vec<u8>) {
        let build = [0x49; 32];
        let rules = larp_shader::emit::rules_for(container);
        let now = postfx_key(rules, strips_asked_of(container, asked));
        (key_input(&build, true, false, &rules, container), key_input(&build, true, false, &now, container))
    }

    #[test]
    fn the_key_of_a_program_without_a_strip_is_its_rules() {
        let none = Strips::default();
        assert_eq!(postfx_key([7; 32], none), [7; 32]);
        assert_eq!(postfx_key([0; 32], none), [0; 32]);
        let with = postfx_key([7; 32], HEAT_HAZE);
        assert_ne!(with, [7; 32]);
        assert_ne!(with, postfx_key([8; 32], HEAT_HAZE));
        assert_ne!(postfx_key([0; 32], HEAT_HAZE), [0; 32]);
        assert_eq!(with, postfx_key([7; 32], HEAT_HAZE));
    }

    #[test]
    fn the_settings_keep_heat_haze_unless_asked() {
        assert_eq!(strips_of(true), Strips::default());
        assert!(!strips_of(true).any());
        assert_eq!(strips_of(false), HEAT_HAZE);
    }

    /// What is no program the strip changes keeps its key, asked or not; nothing is looked at
    /// when nothing is asked.
    #[test]
    fn other_programs_keep_their_keys() {
        for bytes in [&b""[..], b"HeatHaze", b"DXBC PS_EarlyComposite_HeatHaze_Simple, yet no container"] {
            for asked in [Strips::default(), HEAT_HAZE] {
                assert_eq!(strips_asked_of(bytes, asked), Strips::default());
                let (was, now) = keys(bytes, asked);
                assert_eq!(was, now);
            }
        }
    }

    /// The whole corpus (`LARP_TEST_CONTAINERS`): with heat haze kept every entry's key bytes
    /// are build 49's; with it left out the six programs the strip changes get keys of their
    /// own, and every other program keeps its key.
    #[test]
    #[ignore = "requires LARP_TEST_CONTAINERS pointing at .cdxil shader containers"]
    fn the_corpus_keys_change_for_the_six_programs_alone() {
        const PATCHED: [&str; 6] = [
            "1965252b040ab7a1",
            "2c2075d881142585",
            "2ec90dde3a54bd61",
            "6866a329e6c04b06",
            "731a39171b568298",
            "82d44f765c54eb89",
        ];
        let dir = std::env::var("LARP_TEST_CONTAINERS").expect("set LARP_TEST_CONTAINERS");
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "cdxil"))
            .collect();
        entries.sort_by_key(|e| e.file_name());
        let mut changed = Vec::new();
        for entry in &entries {
            let name = entry.file_name().to_string_lossy().trim_end_matches(".cdxil").to_owned();
            let bytes = std::fs::read(entry.path()).expect("read container");
            let (was, kept) = keys(&bytes, Strips::default());
            assert_eq!(was, kept, "{name}: heat haze kept, another key");
            let (was, left_out) = keys(&bytes, HEAT_HAZE);
            if was != left_out {
                changed.push(name);
            }
        }
        eprintln!("{} containers: {} keys change with heat haze left out, none with it kept", entries.len(), changed.len());
        assert_eq!(changed, PATCHED);
    }
}
