//! NVIDIA DLSS Ray Reconstruction in place of the title's upscaler and of
//! the denoisers of its traced light (`LARP_DLSS_RR=1`, or "dlss rr" as the
//! settings' upscaler).
//!
//! Ray Reconstruction (NGX's DLSS-D feature) is evaluated where DLSS's super
//! resolution is (`crate::dlss` `dispatch`): at the title's FidelityFX
//! upscale dispatch, in its list, with the same colour, depth, motion
//! vectors, jitter, render and output sizes. What it takes besides, its
//! guides, a pass of ours ([`guides`]) writes just before the evaluation,
//! at the render size, from the title's own buffers (NVIDIA's DLSS-RR
//! integration guide, 310.x, sections 3.4 and the appendix):
//!
//! - diffuse albedo: the G-buffer's first target, which the title's
//!   deferred programs write as the base colour less the metal's part, read
//!   through an sRGB view where the target has one (the guide wants linear
//!   values; the sRGB formats it does not take are ours to decode).
//! - normals and roughness: the G-buffer's second target, which the
//!   deferred programs write as one minus the roughness in red and the
//!   world-space shading normal in green, blue and alpha (a 24-bit word of
//!   two 12-bit octahedral halves, the first axis in the low twelve bits and
//!   the second in the high: Materials, below); written as the
//!   world normal with the linear roughness packed in alpha
//!   (`DLSS.Roughness.Mode` packed). World space is what the guide asks for
//!   when Ray Reconstruction finds the reflections' motion itself.
//! - specular albedo: the G-buffer's third target holds the reflectance at
//!   normal incidence as `sqrt(1 - sqrt(1 - F0))` per channel; turned into
//!   the share of light reflected towards the eye by NVIDIA's fit of the
//!   split sum (the guide's `EnvBRDFApprox2`, with the roughness squared and
//!   the angle between the normal and the eye from the camera).
//! - by the pixel's material ([Materials](#materials) below): the third
//!   target's green and blue are no reflectance for four of the title's
//!   materials, and are not read as one for them; for one of the four, hair,
//!   red is a share of a constant.
//! - the reflections' hit distance: the opaque reflections' ray lengths the
//!   title's tracer (`RaytraceVBuffer`) writes at half the render size and
//!   its temporal resolve (`CS_TemporalResolve2_Opaque`) reads: their
//!   magnitude where the ray mask says the texel was traced (not -1, not
//!   culled by the ray budget), the guide's 65504 for a miss, the sky and
//!   every texel not traced. Taken by a pass of ours right after that
//!   resolve ([`reflections_resolved`]), since the half-size textures are
//!   the tracer's scratch later in the frame.
//! - the camera: world to view and view to clip space from the title's
//!   camera as frame generation reads it (`crate::dlssfg` `camera_now`);
//!   without it neither matrices nor hit distances are given.
//! - sky pixels (depth at the far plane) get the guide's defaults: diffuse
//!   0.5, specular 0, normal and roughness 0, hit distance 65504.
//!
//! - glass: where the title's glass reflections' resolve
//!   (`CS_TemporalResolve1_Alpha`) has an alpha surface (its `R32G32_UINT`
//!   alpha surfaces at the render size, `y` not 0), taken by a pass right
//!   after that resolve ([`glass_resolved`]). There the albedos and
//!   roughness are blended towards the glass's (no diffuse, smooth, the
//!   reflectance of glass, F0 0.04), as the guide advises for strongly
//!   reflecting windows (3.4.1), so the window's reflection is not taken
//!   for light on what is behind it (which dimmed and smeared it); the
//!   normal, depth and hit distance stay the surface behind's, as the
//!   guide asks when they must agree (no specular motion vectors).
//!   `LARP_DLSS_RR_GLASS=<0..1>` (default 0.75), 0 for the surface
//!   behind's guides only.
//!
//! Which G-buffer targets: the ones the deferred programs (pixel programs
//! whose container names `Deferred` and not `TL_PS_`, [`role`]) drew to,
//! the largest set by size and count of this frame or the one before
//! ([`gbuffer_drawn`]: the main set of six is drawn before the frame wait,
//! a set of three whose third target is no reflectance after it), and only
//! when they are of the render size. A frame without them gets
//! stand-ins (grey albedo, a normal facing the eye, roughness 0.5, F0 0.04).
//! Read at the evaluation: on a card with room the alias pool's members keep
//! memory of their own (`crate::cardmem::share_pool`); where they share, a
//! later pass of the frame may have written over the G-buffer.
//!
//! # Materials
//!
//! What a pixel's targets hold depends on its material: the first target's
//! alpha as a byte, low five bits (0..29; bits 32, 64 and 128 are flags).
//! Read from the title's own readers of the G-buffer, which all inline one
//! decode (`CS_GenerateMaterialMasks` `f0c91b4d2578f5bf`, offsets below;
//! the same in `CS_GenerateNormalConesFirstPass` `78002af174ef11fc` and
//! `CS_DeferredFallback_Fallback` `40bc5fd052acfdf4`), and from the
//! deferred programs' exports (`PS_DeferredTextured_c5fd36bb`
//! `00e969f3da7ccadb`, 0x1350..0x1488):
//!
//! - the material: `u32(255 a) & 31` (0x22c..0x28c), then a switch to a
//!   mask of features (0x298..0x4a4, [`MATERIAL_FEATURES`]).
//! - the normal, all materials: the word's halves times 1/2047.5 less one,
//!   with no half step (0x6b8..0x828, literal `0x3a000801`), folded and
//!   normalized. Which half is which axis is read from the title's lighting,
//!   one pixel program per material (`TL_PS_PBR_MATERIAL_<KIND>`; the
//!   standard one, `1cd9bc634417a981`): the low half (`word & 0xfff`, 0x17c)
//!   is multiplied with the view ray's first component and the high half
//!   (bits 12..24, 0x184) with its second (0x81c..0x850; the ray's
//!   components are the ones the camera's position x, y, z is taken from at
//!   0x51c, 0x520 and 0x7fc), and again with a constant vector's x and y
//!   (0x2220..0x2264). The deferred programs' export agrees: the world
//!   normal's y goes to the high half (`PS_DeferredTextured_c5fd36bb`
//!   0x998..0x9ec, 0x1350..0x13ac). So x is the low half and y the high.
//!   Before 12-15 the guides read them the other way round: the normal
//!   mirrored in the world's x = y plane, right only for the ground and for
//!   what faces a diagonal (`LARP_DLSS_RR_NORMAL_AXES=0` for that).
//! - the roughness, all materials: one minus the second target's red (0xa84).
//! - the reflectance, `x * x * (2 - x * x)` per channel of the third target
//!   (0x770), for all materials but ([`reflectance_by`]):
//!   - 6, hair (feature 0x80): the reflectance is hair's, 0.0465
//!     (`0x3d3e4dd8`; 0.00584 where a mask of the pass says so, 0x2428), and
//!     red is the share of it: the hair's lighting
//!     (`TL_PS_PBR_MATERIAL_HAIR` `e5a6ec7657990b89`) loads red and alpha
//!     alone, takes `x * x * (2 - x * x)` of red times 21.52 (`0x41ac3006`,
//!     one over 0.0465), clamped to 0..1 (0x214, 0x24c, 0x628, 0x64c), no
//!     less than a half (0xb98), times the constant (0x630, 0xbe0). The
//!     guides take that of 0.0465: 0.0232 to 0.0465. (The second direction
//!     the readers decode at 0x22f0..0x2470 is another target's blue and
//!     alpha, loaded at 0x708, not this one's red and green.)
//!   - 19 (features 12 and 32, 0x14a8): the red channel's, for all three;
//!     green is another parameter.
//!   - 21 and 22 (feature 0x400 without 0x2000, 0x1fa4): the red channel's
//!     for all three. Where the sixth target says so the title blends it
//!     towards the base colour (0x2208..0x2270), which the guides do not
//!     follow.
//!
//! The lighting agrees on which: of its thirty programs' base variants, one
//! per material in the materials' order, all decode the third target's red,
//! green and blue as reflectances but hair (above),
//! `SHEEN_ANISOTROPY_SSS` (19, `677ea27c05f1a634`: red alone, 0x690),
//! `EYE` (21, `c18de7d104e56b65`, 0x508) and `EYE_RETROREFLECTION` (22,
//! `f51f10b884794568`, 0x51c). Skin (29), the clearcoats, emissive and
//! foliage read three.
//!
//! Read as three reflectances (before 12-15), those materials' specular
//! albedo was coloured by parameters that are no colour. Not followed: the
//! normal the title's readers blend over the G-buffer's from one more
//! texture (`CS_GenerateNormalConesFirstPass` 0x130..0x198), material
//! 29's second roughness (0x1fc8..0x2154), and the clearcoat of materials
//! 1 and 13 to 17 (car paint): its own normal and roughness are in one more
//! target and its strength and reflectance (0.04 or 0.08) in the third
//! target's alpha (`TL_PS_PBR_MATERIAL_CLEARCOAT` `d45b2b89640bf050`,
//! 0x504..0x654), so the guides describe the paint under the coat, rougher
//! than what the coat mirrors.
//!
//! Foliage and a few world programs (`PS_PropFoliageDeferred*`,
//! `PS_DeferredTexturedStd*`) draw the set of three: base colour with one
//! minus the roughness in alpha, an 8-bit octahedral normal with a
//! translucency in blue and alpha, and the motion vectors. The title's
//! `CS_2GBufFixupAndClearTemp` (`565cc0b38920b229`) rewrites those pixels
//! (stencil `& 23` is 3) in place into the layout above (material 5 or 0,
//! a constant reflectance) before its lighting, so at the evaluation they
//! decode as the rest. Those programs discard by interleaved gradient noise
//! with a per-frame offset (`PS_PropFoliageDeferred_AlphaClip_FireNC`
//! `124e65522054ae7a`, 0x678..0x710): over foliage the G-buffer, and so the
//! guides, alternate between the leaf and what is behind it pixel by pixel,
//! as the colour does.
//!
//! # The title's denoisers
//!
//! Ray Reconstruction wants the traced light before any denoiser. The
//! title's are temporal resolves and spatial filters between its tracing
//! and the lit colour. Each temporal resolve has a constant that, at 0,
//! takes the path a pixel with no history takes (read in each program's
//! code); held at 0 for that program alone (`larp_shader::emit`
//! `hold_program_constants`), its output is this frame's signal and
//! nothing of earlier frames. Held from the start, when Ray Reconstruction
//! answers then ([`start`]); each by its own switch (`LARP_DLSS_RR_RAW_*`,
//! [`RAW`]):
//!
//! - `reflections` (kept by default since 12-10: held, fewer samples
//!   reached Ray Reconstruction and motion showed more artifacts):
//!   `CS_TemporalResolve2_Opaque`
//!   (`71883e40620a567a`): the opaque reflections become a 5x5
//!   distance-weighted mean of this frame's traced and screen-space samples.
//! - `glass` (kept by default): `CS_TemporalResolve1_Alpha`
//!   (`34992f2b65a789a5`): the glass reflections become the neighbourhood
//!   mean of this frame's. Kept: a glass pixel's colour is its reflection
//!   over what is behind, which Ray Reconstruction cannot take apart, and
//!   held, the doors came out dimmer and softer.
//! - `gi` (kept by default): `CS_ScreenProbes_TemporalResolve_ReflectiveCaustics`
//!   (`34fb51b8a0312e82`): the screen probes' history weight is 0. Kept
//!   until judged in motion: held (with `gi_filter`), stills showed no
//!   breakage, but the probes are interpolated over the screen, so their
//!   noise is not the per-pixel noise Ray Reconstruction is made for.
//!   The program has a replacement of ours, which reads the title's buffer
//!   and would not take the hold: held, the program runs as translated
//!   (`shader_replace::apply`). Before 12-15 the replacement ran and the
//!   hold did nothing, so the stills above were taken with the history on.
//! - `gi_filter` (kept by default): the probe-space history inside
//!   `CS_ScreenProbes_RadianceSpatialFilter` (`8cb27ccf2d50c606`); its
//!   spatial filter stays.
//!
//! The spatial filters after the reflections' resolve
//! (`CS_SpatialFilter_*`) run as before: whether one writes in place or
//! into a texture of its own that the composition then reads was not
//! found, so leaving one idle could leave the composition a stale texture.
//! The shadows' denoiser (`DenoiseShadowMaskLDSPacked`) is left too: the
//! sun's mask is traced on a checkerboard and at fractions of the size,
//! which the denoiser fills in, and the lit colour has the mask applied
//! before Ray Reconstruction sees it.
//!
//! # The colour's range
//!
//! Ray Reconstruction is a denoiser: it takes the colour's pixels for
//! samples of the light and answers with their mean, in linear light, and
//! it takes no exposure (NVIDIA's guide, 3.7). Super resolution is made
//! with auto-exposure (the title's context asks for it). Where the title
//! dithers foliage (Materials, above: the leaf or what is behind it, pixel
//! by pixel, another pattern each frame), a lit wall or a car seen through
//! the gaps is a share of the samples many times brighter than the leaves,
//! and their mean in linear light is bright: the bush turns white where
//! super resolution keeps it dark with a few sparks.
//!
//! `LARP_DLSS_RR_TONE` ([`tone`]) hands Ray Reconstruction the colour in a
//! range that ends at 1 and gives the output its range back ([`tone_in`],
//! [`tone_out`]): a pass of ours at the render size writes
//! `c / (w + max(r, g, b))` of each pixel (alpha as it is) into a texture of
//! ours, which is the evaluation's colour, and a pass after it writes
//! `w t / (1 - max(r, g, b))` of the output over it. `w`, the white, is a
//! factor times the scene's mean luminance: the mean of each pixel's
//! luminance in stops (held within [`TONE_REACH`] stops of the last mean, so
//! that a black sky or a lamp moves it no further), measured by the first
//! pass, followed at [`TONE_RATE`] a frame and taken whole at a reset. A
//! pixel at the white is halved, one far above it comes near 1 and no
//! further: the mean Ray Reconstruction takes over a dithered bush is the
//! mean of what one sees there, not of the light. Where the output's format
//! keeps fewer bits than half floats the evaluation writes into a texture of
//! ours at the output size and the second pass into the output. Not with
//! the colour before transparency (`LARP_DLSS_RR_TRANSPARENCY=1`), whose
//! colours would have to be given in the same range.
//!
//! That range takes the light out of the gaps, and out of every small bright
//! thing with them: a lamp's edge averaged with the dark around it comes
//! back much dimmer than the mean of the two, and an error of a hundredth
//! near 1 comes back as a dark ring in the lamp's haze (the lights over the
//! water at the bench's second stop).
//!
//! # Gaps in foliage
//!
//! `LARP_DLSS_RR_GAPS` ([`gaps`]) takes the light out of the gaps alone: a
//! pixel seen through a gap in nearer things is one with nearer things on
//! both sides of it, two opposite neighbours of its eight both nearer than
//! it (their depth's nearness, the near plane over the distance, more than
//! [`GAP_STEP`] times its own; [`GAP_PAIRS`] such pairs or more), and it is
//! given to Ray Reconstruction no brighter than a factor ([`GAP_ALLOW`])
//! times the brightest of its nearer neighbours, its hue kept ([`tone_in`]'s
//! pass, into the texture of ours the evaluation takes as its colour). A
//! dithered bush's gaps then bring the leaves' light, not the wall's behind
//! them, as super resolution shows it. Nothing that lies on one side of a
//! line has a pixel's two opposite neighbours without the pixel: a surface,
//! flat or at a slant, the edge of a thing in front, straight or round, a
//! lamp, a window or a thin lit thing in front of what is behind it never
//! has such a pair. A slot a pixel wide has, the inside corner of a thing in
//! front has one (the pair across the corner), and so has each pixel of a
//! hole two pixels wide. Wider openings are left: through them one sees
//! what is there. The output is not touched. Not with the colour before
//! transparency (`LARP_DLSS_RR_TRANSPARENCY=1`): that copy keeps the gaps'
//! light, and Ray Reconstruction would take every held pixel for a
//! transparency over it.
//!
//! On by default under Ray Reconstruction: at the bench's street stop, the
//! bush in front of the parked car and the lit wall came within a few per
//! cent of super resolution's (its mean; it was 70 % brighter), the white
//! specks along the roof's edge went, and the lamps and the lights over the
//! water at the second stop stayed as Ray Reconstruction shows them, no
//! dimmer than super resolution's. Through dense foliage with a light behind
//! it the picture is a little darker than super resolution's dim glimmer.
//!
//! # Without Ray Reconstruction
//!
//! Plain super resolution shows two things Ray Reconstruction hides (12-17,
//! rr-specks: transient bright dots on a tree in the wind 2346-5223 a
//! capture against 345-552; a mirror's reflection full of white grain).
//! `LARP_DLSS_GAPS=1` ([`super_gaps`]) gives super resolution the gaps held
//! as above. `LARP_DLSS_SPARKS` ([`super_sparks`]) holds a lone bright pixel,
//! the traced light's grain, to a factor ([`SPARK_ALLOW`]) times the second
//! brightest of its eight neighbours, its hue kept: a line a pixel wide (but
//! for its two ends), a lamp of two pixels by two and an edge have two such
//! neighbours and are left, and so is the sky (its stars). A light of one or
//! two pixels has none or one and is dimmed like the grain: a lamp far off at
//! night covers one, two or four as the jitter moves, so it can dim and
//! flicker. The pictures of 12-17 were at Quality's size, not at native. Both
//! off by default, both in the pass [`tone_in_super`] records.
//!
//! # G-buffer size
//!
//! In front of a mirror the title draws a second set of six, the mirror's
//! view, at 1728x960 while its upscale renders 1712x960 (12-17, the second
//! bench with the gameplay camera in rooms the owner walked through: 542
//! and 739 of some 750 guide passes in 10 s; the `albedo` show of that set
//! is the player seen from the front in a part of the screen; the script
//! camera at the same places: none). The largest set was kept, the
//! mirror's, and a set not of the render size is not read: those frames
//! got the stand-ins (grey albedo, a normal facing the eye, roughness 0.5)
//! where the main set was there to read. `LARP_DLSS_RR_GBUFFER_RENDER=1`
//! ([`gbuffer_render_first`]) keeps a set of the render size before a
//! larger one. The progress line counts the passes without a set by
//! reason (`gbuffer_missed_none_stale_size`) and gives the last missed set.
//!
//! # Switches
//!
//! - `LARP_DLSS_RR`: `1` takes Ray Reconstruction wherever DLSS would
//!   answer (the default upscaler, or `dlss` asked); `0` never takes it by
//!   default. Unset: the default ([`by_default`]).
//! - `LARP_DLSS_RR_RAW`: `all`, `none`, or a list of the names above, for
//!   the title's denoisers held off; `LARP_DLSS_RR_RAW_<NAME>=0|1` (upper
//!   case) decides one. Default: [`RAW`].
//! - `LARP_DLSS_RR_PRESET`: NGX's preset for Ray Reconstruction, `D`, `E`,
//!   `F` or its number, `0` NVIDIA's own pick; default `F`, the newest model
//!   (DLSS 4.5's second-gen transformer, DLLs from 310.7), NVIDIA's pick when
//!   the DLL can't make it.
//! - `LARP_DLSS_RR_HIT=0`: no hit distances (nor matrices).
//! - `LARP_DLSS_RR_GLASS=<0..1>`: the glass guides' blend (above).
//! - `LARP_DLSS_RR_MATERIALS=0`: the guides as before 12-15, for the A/B:
//!   every material's third target read as three reflectances, the
//!   normal's halves decoded half a step up, and its x from the high half
//!   (Materials, above).
//! - `LARP_DLSS_RR_NORMAL_AXES=0`: the normal's x from the word's high half
//!   and y from the low, as before 12-15, and nothing else of then: the A/B
//!   of the axes alone.
//! - `LARP_DLSS_RR_TONE`: the colour handed over in a range that ends at 1
//!   (The colour's range, above): `0` off, `1` on with the white at
//!   [`TONE_WHITE`] times the scene's mean, a number other than 1 that
//!   factor. Default: [`TONE_DEFAULT_ON`].
//! - `LARP_DLSS_RR_GAPS`: pixels seen through gaps in nearer things held to
//!   the light of those things (Gaps in foliage, above): `0` off, `1` on,
//!   no brighter than [`GAP_ALLOW`] times the brightest nearer neighbour,
//!   a number other than 1 that factor. Default: [`GAPS_DEFAULT_ON`].
//! - `LARP_DLSS_RR_GBUFFER_RENDER`: `1` takes the deferred programs' set
//!   of the render size before a larger one (G-buffer size, above); `0`
//!   the largest. Default: [`GBUFFER_RENDER_DEFAULT_ON`].
//! - `LARP_DLSS_RR_SMOOTH=<1|2>`: a diagnostic, off by default, and no
//!   decode: the albedos, normal and roughness of each pixel as the mean of
//!   the 3x3 (5x5) pixels around it, to see whether what Ray Reconstruction
//!   leaves in the picture over foliage follows the G-buffer's pixel by
//!   pixel alternation there (Materials, above; NVIDIA's guide, 3.5, on
//!   noisy guides). It softens every edge of the guides by as much, and
//!   reads nine (25) times the G-buffer.
//! - `LARP_DLSS_RR_SHOW=<guide>[,<guide>...][@<from s>/<each s>]`: a guide
//!   over the output after the evaluation, to look at in captures
//!   (`albedo`, `normals`, `roughness`, `specular`, `hit`; `glass` tints
//!   the picture red where the glass guides apply; `material` colours each
//!   pixel by the title's material, red its low two bits, green the next
//!   two, blue bright for 16 and over, black the sky; `facing` is green
//!   where the guides' normal faces the eye and red where it faces away,
//!   brighter the more, black the sky: what the camera sees faces it, so
//!   red over whole walls is a normal decoded wrong, as with
//!   `LARP_DLSS_RR_NORMAL_AXES=0`); with `@`, from
//!   that many seconds after the first evaluation, each for that many
//!   seconds in turn, then the picture again.
//!
//! Integration after NVIDIA's DLSS-RR integration guide (310.x) and its
//! NGX headers; the guides and switches after our AnyXbox commits 34396353
//! and f6ff3be4 (VIctory's guides), the history holds after 2a8f7503.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::descriptor::{RtvRecord, View};
use crate::dlssfg::CameraNow;
use crate::host::HostList;
use crate::object::This;

/// What [`role`] notes of a pipeline's draws or dispatches.
pub(crate) const GBUFFER: u8 = 1;
pub(crate) const REFLECTIONS: u8 = 2;
pub(crate) const GLASS: u8 = 3;

/// `CS_TemporalResolve2_Opaque`: the opaque reflections' temporal resolve,
/// whose dispatch the hit distances are taken at.
const REFLECTIONS_RESOLVE: &str = "71883e40620a567a";
/// Where it reads the tracer's hit distances (x) and ray mask: dwords into
/// the table of its root parameter 1, both at half the render size.
pub(crate) const HIT_TABLE: (usize, u32) = (1, 16);
pub(crate) const MASK_TABLE: (usize, u32) = (1, 48);
/// `CS_TemporalResolve1_Alpha`: the glass reflections' temporal resolve,
/// whose dispatch the glass is taken at.
const GLASS_RESOLVE: &str = "34992f2b65a789a5";
/// Where it reads the alpha surfaces (`R32G32_UINT` at the render size,
/// `y` not 0 where a glass surface is): dwords into the table of its root
/// parameter 0.
pub(crate) const ALPHA_TABLE: (usize, u32) = (0, 936);

/// A title denoiser whose history is held off for Ray Reconstruction: the
/// switch's name, the program and its name, and the hold, as
/// `LARP_SHADER_CONSTANT_OF` takes it.
struct Raw {
    name: &'static str,
    program: &'static str,
    title: &'static str,
    hold: &'static str,
    /// Held when nothing says.
    default: bool,
}

/// The title's denoisers Ray Reconstruction can take the place of.
const RAW: [Raw; 4] = [
    Raw {
        name: "reflections",
        program: REFLECTIONS_RESOLVE,
        title: "CS_TemporalResolve2_Opaque",
        hold: "0_1032@628=0",
        // Kept since 12-10: held, Ray Reconstruction got this frame's
        // samples alone (a quarter of the pixels traced, on a
        // checkerboard) and showed more ghosting and artifacts in motion
        // (walks rrd50/rrhit0 against rrnone50, the user's eyes).
        default: false,
    },
    Raw {
        name: "glass",
        program: "34992f2b65a789a5",
        title: "CS_TemporalResolve1_Alpha",
        hold: "0_1032@628=0",
        // Kept: a glass pixel's colour is its reflection over what is
        // behind, one value Ray Reconstruction cannot take apart; held, the
        // glass doors came out dimmer and softer than with the title's own
        // resolve and the glass guides.
        default: false,
    },
    Raw {
        name: "gi",
        program: "34fb51b8a0312e82",
        title: "CS_ScreenProbes_TemporalResolve_ReflectiveCaustics",
        hold: "1_224@32=0",
        default: false,
    },
    Raw {
        name: "gi_filter",
        program: "8cb27ccf2d50c606",
        title: "CS_ScreenProbes_RadianceSpatialFilter (its probe history)",
        hold: "1_128@32=0",
        default: false,
    },
];

/// Whether Ray Reconstruction answers by default (`LARP_DLSS_RR` unset)
/// on a card of NVIDIA's RTX 40 series or later.
const DEFAULT_ON_RTX40: bool = false;

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn parse_switch(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => Some(true),
        "0" | "off" | "no" | "false" => Some(false),
        _ => None,
    }
}

/// `LARP_DLSS_RR`: on, off, or unset (the default).
pub(crate) fn switch() -> Option<bool> {
    static SWITCH: OnceLock<Option<bool>> = OnceLock::new();
    *SWITCH.get_or_init(|| var("LARP_DLSS_RR").and_then(|v| parse_switch(&v)))
}

/// Whether Ray Reconstruction is taken where DLSS answers by default: the
/// switch, else on an RTX 40 card or later where [`DEFAULT_ON_RTX40`]. Until
/// 12-17 also in the Series S mode on a card of 11.5 GB or more (crisp1 12-11:
/// no frame cost, +620 MB); off since, the console's own denoisers ("nothing
/// should be above the console", the user; skin and tree speckles seen with
/// it, 12-17). Not in
/// the Series X mode: it steadied the traced light's speckle on sunlit floors
/// but cost about 2.5 ms a frame there (mem2 25.1 against mem5 27.4 ms), too
/// much for the user (12-14).
pub(crate) fn by_default() -> bool {
    static CARD: OnceLock<bool> = OnceLock::new();
    switch().unwrap_or_else(|| {
        DEFAULT_ON_RTX40
            && *CARD.get_or_init(|| crate::host::host().and_then(|h| h.adapter_name()).is_some_and(|n| rtx40_or_later(&n)))
    })
}

/// Whether a card's name is one of NVIDIA's RTX 40 series or later (the
/// GeForce numbers 4050 and up, and the workstation cards of those
/// generations).
fn rtx40_or_later(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    if !name.contains("RTX") {
        return false;
    }
    if name.contains(" ADA") || name.contains("BLACKWELL") {
        return true;
    }
    name.split(|c: char| !c.is_ascii_digit())
        .filter(|n| n.len() == 4)
        .filter_map(|n| n.parse::<u32>().ok())
        .any(|n| (4000..10000).contains(&n) && n % 1000 >= 50)
}

/// The denoisers held off, by [`RAW`]'s order: `LARP_DLSS_RR_RAW` (`all`,
/// `none` or names), then each one's own switch.
fn raw_wanted() -> [bool; 4] {
    raw_from(var("LARP_DLSS_RR_RAW").as_deref(), |name| var(&format!("LARP_DLSS_RR_RAW_{}", name.to_ascii_uppercase())))
}

fn raw_from(all: Option<&str>, one: impl Fn(&str) -> Option<String>) -> [bool; 4] {
    let mut wanted = RAW.map(|r| r.default);
    if let Some(all) = all {
        let all = all.to_ascii_lowercase();
        let names: Vec<&str> = all.split([',', ' ', '+']).map(str::trim).filter(|n| !n.is_empty()).collect();
        for (i, r) in RAW.iter().enumerate() {
            wanted[i] = match names.as_slice() {
                ["all"] | ["1"] => true,
                ["none"] | ["0"] => false,
                list => list.contains(&r.name),
            };
        }
    }
    for (i, r) in RAW.iter().enumerate() {
        if let Some(on) = one(r.name).and_then(|v| parse_switch(&v)) {
            wanted[i] = on;
        }
    }
    wanted
}

/// The newest Ray Reconstruction model: DLSS 4.5's second-gen transformer, NGX preset F.
pub(crate) const NEWEST_PRESET: u32 = 6;

/// The DLL could not make [`NEWEST_PRESET`]: NVIDIA's pick from then on.
static NEWEST_REFUSED: AtomicBool = AtomicBool::new(false);

/// `LARP_DLSS_RR_PRESET` as set: a letter (`D` is 4) or the number (0: NVIDIA's pick).
fn preset_set() -> Option<u32> {
    static PRESET: OnceLock<Option<u32>> = OnceLock::new();
    *PRESET.get_or_init(|| var("LARP_DLSS_RR_PRESET").map(|v| parse_preset(&v)))
}

/// The preset asked for: `LARP_DLSS_RR_PRESET`, else the newest model (F), else (refused by
/// the DLL) NVIDIA's pick.
pub(crate) fn preset() -> u32 {
    preset_or(preset_set(), NEWEST_REFUSED.load(Relaxed))
}

fn preset_or(set: Option<u32>, newest_refused: bool) -> u32 {
    match set {
        Some(p) => p,
        None if newest_refused => 0,
        None => NEWEST_PRESET,
    }
}

/// Making the feature with the newest model failed: whether to try NVIDIA's pick (only when the
/// preset was not set by hand), which [`preset`] then answers.
pub(crate) fn refuse_newest() -> bool {
    if preset_set().is_some() || NEWEST_REFUSED.swap(true, Relaxed) {
        return false;
    }
    tracing::warn!("DLSS Ray Reconstruction: the DLL did not make preset F (the newest model); NVIDIA's pick instead");
    true
}

fn parse_preset(v: &str) -> u32 {
    match v.parse::<u32>() {
        Ok(n) => n,
        Err(_) => match v.to_ascii_uppercase().as_bytes() {
            [c @ b'A'..=b'O'] => u32::from(c - b'A') + 1,
            _ => 0,
        },
    }
}

pub(crate) fn preset_name(preset: u32) -> String {
    match preset {
        0 => "NVIDIA's default".to_owned(),
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// `LARP_DLSS_RR_HIT`: hit distances given (default) or not.
fn hits_wanted() -> bool {
    static HITS: OnceLock<bool> = OnceLock::new();
    *HITS.get_or_init(|| var("LARP_DLSS_RR_HIT").and_then(|v| parse_switch(&v)).unwrap_or(true))
}

/// `LARP_DLSS_RR_GLASS=<0..1>`: how far the guides of glass pixels are
/// blended towards the glass (module comment); 0: the surface behind's.
fn glass_weight() -> f32 {
    static GLASS: OnceLock<f32> = OnceLock::new();
    *GLASS.get_or_init(|| parse_glass(var("LARP_DLSS_RR_GLASS").as_deref()))
}

fn parse_glass(v: Option<&str>) -> f32 {
    match v.map(str::trim) {
        None | Some("") => GLASS_DEFAULT,
        Some(v) => match parse_switch(v) {
            Some(false) => 0.0,
            Some(true) if v != "1" => GLASS_DEFAULT,
            _ => v.parse::<f32>().map_or(GLASS_DEFAULT, |w| w.clamp(0.0, 1.0)),
        },
    }
}

/// [`glass_weight`]'s default.
const GLASS_DEFAULT: f32 = 0.75;

/// `LARP_DLSS_RR_MATERIALS`: the guides decoded by each pixel's material
/// (default), or as before 12-15 (`0`).
fn by_material() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| var("LARP_DLSS_RR_MATERIALS").and_then(|v| parse_switch(&v)).unwrap_or(true))
}

/// Whether the normal's x is read from its word's low half, as the title's
/// lighting does (module comment, Materials): the default;
/// `LARP_DLSS_RR_NORMAL_AXES=0`, or all of before 12-15
/// (`LARP_DLSS_RR_MATERIALS=0`), reads it from the high half.
fn low_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| low_first_by(by_material(), var("LARP_DLSS_RR_NORMAL_AXES").as_deref()))
}

fn low_first_by(by_material: bool, axes: Option<&str>) -> bool {
    by_material && axes.and_then(parse_switch).unwrap_or(true)
}

/// `LARP_DLSS_RR_SMOOTH=<1|2>`: a diagnostic, off by default: the guides'
/// albedos, normal and roughness as the mean of the pixels that far around.
fn smooth() -> u32 {
    static REACH: OnceLock<u32> = OnceLock::new();
    *REACH.get_or_init(|| parse_smooth(var("LARP_DLSS_RR_SMOOTH").as_deref()))
}

fn parse_smooth(v: Option<&str>) -> u32 {
    v.and_then(|v| v.trim().parse::<u32>().ok()).map_or(0, |reach| reach.min(2))
}

/// Whether the colour is handed over in a range that ends at 1 when
/// `LARP_DLSS_RR_TONE` is not set (module comment, The colour's range).
const TONE_DEFAULT_ON: bool = false;
/// The white over the scene's mean luminance, `LARP_DLSS_RR_TONE=1`'s.
const TONE_WHITE: f32 = 4.0;
/// How far (stops) a pixel moves the scene's mean measure from the last one.
const TONE_REACH: f32 = 8.0;
/// The share of a frame's measure the mean takes, each frame.
const TONE_RATE: f32 = 0.1;
/// Fixed point of the measure's sums (64ths of a stop): at 8K, 518,400 groups
/// of 64 pixels at 24 stops sum to less than 2^31.
const TONE_FIXED: f32 = 64.0;
/// The highest compressed value read back: 2047 times the white.
const TONE_TOP: f32 = 2047.0 / 2048.0;

/// `LARP_DLSS_RR_TONE`: the white over the scene's mean, none for off.
fn tone() -> Option<f32> {
    static TONE: OnceLock<Option<f32>> = OnceLock::new();
    *TONE.get_or_init(|| parse_factor(var("LARP_DLSS_RR_TONE").as_deref(), TONE_DEFAULT_ON, TONE_WHITE))
}

/// Whether pixels seen through gaps in nearer things are held to their
/// light when `LARP_DLSS_RR_GAPS` is not set (module comment, Gaps in
/// foliage): yes, under Ray Reconstruction alone.
const GAPS_DEFAULT_ON: bool = true;
/// `LARP_DLSS_RR_GAPS=1`'s bound: this many times the brightest nearer
/// neighbour's brightest channel.
const GAP_ALLOW: f32 = 1.0;
/// How many pairs of a pixel's opposite neighbours, both nearer, make it a
/// gap: one (no surface or edge has one; module comment, Gaps in foliage).
const GAP_PAIRS: u32 = 1;
/// How much nearer: a neighbour's nearness this many times the pixel's,
/// a twentieth closer to the eye. A plane's pixels differ by less unless
/// seen nearly edge on, and then only towards one side.
const GAP_STEP: f32 = 1.05;

/// `LARP_DLSS_RR_GAPS`: the bound over the brightest nearer neighbour,
/// none for off.
fn gaps() -> Option<f32> {
    static GAPS: OnceLock<Option<f32>> = OnceLock::new();
    *GAPS.get_or_init(|| parse_factor(var("LARP_DLSS_RR_GAPS").as_deref(), GAPS_DEFAULT_ON, GAP_ALLOW))
}

/// `LARP_DLSS_GAPS=1` (off by default): [`gaps`] for super resolution without
/// Ray Reconstruction (module comment, Without Ray Reconstruction), at the
/// bound the shader is made with ([`tone_cases`]).
pub(crate) fn super_gaps() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| var("LARP_DLSS_GAPS").and_then(|v| parse_switch(&v)).unwrap_or(false))
}

/// `LARP_DLSS_SPARKS=1`'s bound: a lone bright pixel is given no brighter than
/// this many times the second brightest of its neighbours.
const SPARK_ALLOW: f32 = 2.0;

/// `LARP_DLSS_SPARKS` (off by default; `1` on at [`SPARK_ALLOW`], another
/// number that factor): lone bright pixels held for super resolution without
/// Ray Reconstruction (module comment, Without Ray Reconstruction).
pub(crate) fn super_sparks() -> Option<f32> {
    static SPARKS: OnceLock<Option<f32>> = OnceLock::new();
    *SPARKS.get_or_init(|| parse_factor(var("LARP_DLSS_SPARKS").as_deref(), false, SPARK_ALLOW))
}

/// A switch that is off, on at `on`, or a factor; unset or not read, on at
/// `on` by `default_on`.
pub(crate) fn parse_factor(v: Option<&str>, default_on: bool, on: f32) -> Option<f32> {
    let default = default_on.then_some(on);
    let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) else { return default };
    match parse_switch(v) {
        Some(yes) => yes.then_some(on),
        // A factor ("1.0" is one; "1" is on).
        None => match v.parse::<f32>() {
            Ok(k) if k.is_finite() && k > 0.0 => Some(k.clamp(1.0 / 64.0, 4096.0)),
            Ok(_) => None,
            Err(_) => default,
        },
    }
}

/// What the colour becomes for the evaluation (the tone passes' shader's
/// `tone_compress`): `c / (w + max(c))`, below 1; as it is without a white.
#[cfg(test)]
fn tone_compress(c: [f32; 3], white: f32) -> [f32; 3] {
    if white <= 0.0 {
        return c;
    }
    let c = c.map(|v| v.max(0.0).min(65504.0));
    let m = c[0].max(c[1]).max(c[2]);
    c.map(|v| v / (white + m))
}

/// The most the gentler range's return takes (`exp` of it past any half float).
const LOG_TOP: f32 = 24.0;

/// `LARP_DLSS_TONE_CURVE=log` (read once; off by default): the colour super resolution is given under
/// `LARP_DLSS_TONE` goes through `ln(1 + m / w)` of its brightest channel instead of `m / (w + m)`.
///
/// Why (12-23): the owner's picture under preset M at night had rims of one to two pixels, two to three
/// times as bright as the side they lie on, along everything bright (a van in headlights, the phone's
/// icons) with the sharpening off. The return of the range that ends at 1 is as steep as `(w + m)^2 / w^2`:
/// an overshoot of 5 % of an edge of five times the white comes back as 40 %, at twenty times it as five
/// times the light. The logarithm's is as steep as `(w + m) / w`: 9 % and 16 %.
///
/// Seen (12-23, night, 1712x960 to 2560x1440, two runs each): the range that ends at 1 took the glow off
/// every lamp and left sparks under them, 8 % darker facing a wall lamp; with the logarithm both runs
/// look as model K does. The tester profile sets it.
pub(crate) fn super_log() -> bool {
    static LOG: OnceLock<bool> = OnceLock::new();
    *LOG.get_or_init(|| var("LARP_DLSS_TONE_CURVE").is_some_and(|v| v.trim().eq_ignore_ascii_case("log")))
}

/// `log_compress` and `log_expand` of the tone passes' shader.
#[cfg(test)]
fn log_compress(c: [f32; 3], white: f32) -> [f32; 3] {
    if white <= 0.0 {
        return c;
    }
    let c = c.map(|v| v.max(0.0).min(65504.0));
    let m = c[0].max(c[1]).max(c[2]) / white;
    let k = if m > 1e-3 { (1.0 + m).ln() / m } else { 1.0 - 0.5 * m };
    c.map(|v| v * (k / white))
}
#[cfg(test)]
fn log_expand(t: [f32; 3], white: f32) -> [f32; 3] {
    if white <= 0.0 {
        return t;
    }
    let t = t.map(|v| v.max(0.0));
    let y = t[0].max(t[1]).max(t[2]).min(LOG_TOP);
    let k = if y > 1e-3 { (y.exp() - 1.0) / y } else { 1.0 + 0.5 * y };
    t.map(|v| (v * (white * k)).min(65504.0))
}

/// What the output becomes after it (`tone_expand`): the colour again.
#[cfg(test)]
fn tone_expand(t: [f32; 3], white: f32) -> [f32; 3] {
    if white <= 0.0 {
        return t;
    }
    let t = t.map(|v| v.max(0.0));
    let m = t[0].max(t[1]).max(t[2]).min(TONE_TOP);
    t.map(|v| v * white / (1.0 - m))
}

/// `lift_give` and `lift_back` of the tone passes' shader.
#[cfg(test)]
fn lift_give(c: [f32; 3], knee: f32, gain: f32) -> [f32; 3] {
    let m = c[0].max(c[1]).max(c[2]);
    c.map(|v| v * ((gain * knee + m) / (knee + m)))
}
#[cfg(test)]
fn lift_back(t: [f32; 3], knee: f32, gain: f32) -> [f32; 3] {
    let y = t[0].max(t[1]).max(t[2]);
    let b = gain * knee - y;
    let r = (b * b + 4.0 * y * knee).sqrt();
    let m = if b > 0.0 { 2.0 * y * knee / (b + r) } else { 0.5 * (r - b) };
    t.map(|v| v * ((knee + m) / (gain * knee + m)))
}

/// What a pixel is given with `LARP_DLSS_RR_GAPS` (the colour pass's
/// `gap_hold`): `colours` and `depths` the 3x3 pixels around it, row by
/// row, it in the middle; `inverted`: the depth is 1 near and 0 far.
#[cfg(test)]
fn gap_hold(colours: [[f32; 3]; 9], depths: [f32; 9], inverted: bool, allow: f32) -> [f32; 3] {
    let near = |d: f32| if inverted { d } else { 1.0 - d };
    let brightest = |c: [f32; 3]| c.map(|v| v.max(0.0).min(65504.0)).into_iter().fold(0.0f32, f32::max);
    let here = near(depths[4]);
    let nearer: [bool; 9] = std::array::from_fn(|i| i != 4 && near(depths[i]) > here * GAP_STEP);
    // Opposite neighbours: i and 8 - i.
    let pairs = (0..4).filter(|&i| nearer[i] && nearer[8 - i]).count() as u32;
    let limit = (0..9).filter(|&i| nearer[i]).map(|i| brightest(colours[i])).fold(0.0f32, f32::max) * allow;
    let top = brightest(colours[4]);
    if pairs >= GAP_PAIRS && top > limit { colours[4].map(|v| v * (limit / top)) } else { colours[4] }
}

/// What a pixel is given with `LARP_DLSS_SPARKS` (the colour pass's
/// `spark_hold`): `middle` it, `around` the brightest channels of its eight
/// neighbours, `sky` whether it is the sky.
#[cfg(test)]
fn spark_hold(middle: [f32; 3], around: [f32; 8], sky: bool, allow: f32) -> [f32; 3] {
    let (mut first, mut second) = (0.0f32, 0.0f32);
    for l in around {
        second = second.max(first.min(l));
        first = first.max(l);
    }
    let top = middle.map(|v| v.max(0.0).min(65504.0)).into_iter().fold(0.0f32, f32::max);
    let limit = second * allow;
    if !sky && limit > 0.0 && top > limit { middle.map(|v| v * (limit / top)) } else { middle }
}

/// The colour pass's constants for the shader.
fn tone_cases() -> String {
    format!(
        "#define TONE_REACH {TONE_REACH:?}\n#define TONE_RATE {TONE_RATE:?}\n#define TONE_FIXED {TONE_FIXED:?}\n#define \
         TONE_TOP {TONE_TOP:?}\n#define INPUT_REACH {INPUT_REACH:?}\n#define INPUT_RAMP {INPUT_RAMP}u\n#define GAP_STEP \
         {GAP_STEP:?}\n#define GAP_PAIRS {GAP_PAIRS}u\n#define GAP_ALLOW {:?}\n#define SPARK_ALLOW {:?}\n#define LOG_TOP {LOG_TOP:?}\n",
        gaps().unwrap_or(GAP_ALLOW),
        super_sparks().unwrap_or(SPARK_ALLOW)
    )
}

/// The title's materials' features, by the first target's alpha's low five
/// bits: the switch every reader of its G-buffer inlines
/// (`CS_GenerateMaterialMasks` `f0c91b4d2578f5bf`, 0x298..0x4a4).
const MATERIAL_FEATURES: [u32; 30] = [
    0, 1, 4, 2, 0x40, 0x10, 0x80, 8, 0x1000, 0x200, 0x4000, 0x8000, 0x18000, 5, 0x8001, 0x18001, 3, 0x1001, 12, 44, 10, 0x422,
    0x622, 0x240, 0x8040, 0x8200, 0x21000, 0x21010, 0x40000, 0x2020,
];

/// What a material's third target holds for its reflectance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reflectance {
    /// Red, green and blue, each stored as `sqrt(1 - sqrt(1 - F0))`.
    Three,
    /// Red alone, for all three channels.
    Red,
    /// Red as a share of a constant ([`MATERIAL_6_F0`]), a half to all of it.
    Share,
}

/// The reflectance of material 6, hair (`0x3d3e4dd8` in the title's reader,
/// 0x2428, and in its lighting, `TL_PS_PBR_MATERIAL_HAIR` 0x630).
const MATERIAL_6_F0: f32 = 0.0465;
/// What that lighting multiplies the third target's red's reflectance by
/// for the share (0x628): one over [`MATERIAL_6_F0`].
const MATERIAL_6_SHARE: f32 = f32::from_bits(0x41ac_3006);

/// By a material's features, as the title's reader branches
/// (`CS_GenerateMaterialMasks`: 0x80 to 0x22e8; 0x2400 to 0x1aac and there
/// 0x2000 clear with 0x400 set to 0x1fa4; 12 with 32 to 0x14a8; the rest
/// leave the three channels, 0x1a6c).
fn reflectance_by(features: u32) -> Reflectance {
    if features & 0x80 != 0 {
        Reflectance::Share
    } else if features & 0x2400 != 0 {
        if features & 0x2000 == 0 && features & 0x400 != 0 { Reflectance::Red } else { Reflectance::Three }
    } else if features & 12 == 12 && features & 32 != 0 {
        Reflectance::Red
    } else {
        Reflectance::Three
    }
}

/// A material's ([`MATERIAL_FEATURES`]' index; the two past it have no
/// case in the title's switch and no feature).
fn reflectance_of(material: u32) -> Reflectance {
    reflectance_by(MATERIAL_FEATURES.get(material as usize).copied().unwrap_or(0))
}

/// The guides' shader's cases for the materials whose reflectance is not
/// three channels, from [`reflectance_of`].
fn material_cases() -> String {
    let of = |kind: Reflectance| {
        let ids: Vec<String> = (0..32).filter(|m| reflectance_of(*m) == kind).map(|m| format!("id == {m}u")).collect();
        if ids.is_empty() { "false".to_owned() } else { ids.join(" || ") }
    };
    format!(
        "#define REFLECTANCE_SHARE(id) ({})\n#define REFLECTANCE_RED(id) ({})\n#define MATERIAL_6_F0 {MATERIAL_6_F0:?}\n#define \
         MATERIAL_6_SHARE {MATERIAL_6_SHARE:?}\n",
        of(Reflectance::Share),
        of(Reflectance::Red)
    )
}

/// The guides [`SHOW`] can show, by the shader's numbers (1 on).
const GUIDE_NAMES: [&str; 9] = ["albedo", "normals", "roughness", "specular", "hit", "glass", "material", "facing", "input"];
/// [`GUIDE_NAMES`]' `material`, which the guides' pass keeps for the show.
const SHOW_MATERIAL: u32 = 7;
/// [`GUIDE_NAMES`]' `facing`, kept by the guides' pass too (it has the camera).
const SHOW_FACING: u32 = 8;
/// [`GUIDE_NAMES`]' `input`: the colour the title gave, with ramps to read a
/// capture back by ([`input_stops`]); the tone passes measure the scene's
/// mean for it.
const SHOW_INPUT: u32 = 9;

/// The `input` show's ramps: grey from [`INPUT_REACH`] stops below the
/// scene's mean luminance to as many above, over [`INPUT_RAMP`] pixels, in
/// the top 16 rows from the left edge and in 8 rows at a quarter of the
/// height from a quarter of the width (the title's post-processing, its
/// tonemap first, bends the capture the same way at a ramp as in the
/// picture, so a pixel's grey read off the ramp is its stops from the
/// mean); and in rows 20 to 27 a bar as long as 16 pixels a stop from 32
/// stops below 1: the mean itself ([`input_bar`]).
const INPUT_REACH: f32 = 8.0;
const INPUT_RAMP: u32 = 1024;

/// The stops from the scene's mean of the `input` show's ramps at pixel `x`
/// of a ramp.
#[cfg(test)]
fn input_stops(x: u32) -> f32 {
    x as f32 / (INPUT_RAMP - 1) as f32 * 2.0 * INPUT_REACH - INPUT_REACH
}

/// The length of the `input` show's bar for a mean of `stops` (log2).
#[cfg(test)]
fn input_bar(stops: f32) -> u32 {
    ((stops + 32.0) * 16.0).clamp(0.0, INPUT_RAMP as f32) as u32
}

/// `LARP_DLSS_RR_SHOW`: the guides to show, and when.
#[derive(Debug, Clone, PartialEq)]
struct Show {
    guides: Vec<u32>,
    /// Seconds from the first evaluation, and each guide's seconds; none:
    /// the first guide all the time.
    timed: Option<(f32, f32)>,
}

fn parse_show(v: &str) -> Option<Show> {
    let (list, when) = match v.split_once('@') {
        Some((list, when)) => (list, Some(when)),
        None => (v, None),
    };
    let guides: Vec<u32> = list
        .split(',')
        .filter_map(|g| GUIDE_NAMES.iter().position(|n| n.eq_ignore_ascii_case(g.trim())))
        .map(|i| i as u32 + 1)
        .collect();
    if guides.is_empty() {
        return None;
    }
    let timed = match when {
        Some(w) => {
            let (from, each) = w.split_once('/')?;
            Some((from.trim().parse().ok()?, each.trim().parse().ok().filter(|e: &f32| *e > 0.0)?))
        }
        None => None,
    };
    Some(Show { guides, timed })
}

fn show() -> Option<&'static Show> {
    static SHOW: OnceLock<Option<Show>> = OnceLock::new();
    SHOW.get_or_init(|| {
        let v = var("LARP_DLSS_RR_SHOW")?;
        let show = parse_show(&v);
        if show.is_none() {
            tracing::warn!("LARP_DLSS_RR_SHOW={v}: expected guides ({}) and @<from s>/<each s>", GUIDE_NAMES.join(", "));
        }
        show
    })
    .as_ref()
}

/// The guide to show at `seconds` after the first evaluation (0: none).
fn showing(show: &Show, seconds: f32) -> u32 {
    match show.timed {
        None => show.guides[0],
        Some((from, each)) if seconds >= from => {
            let slot = ((seconds - from) / each) as usize;
            show.guides.get(slot).copied().unwrap_or(0)
        }
        Some(_) => 0,
    }
}

/// Whether NGX has Ray Reconstruction in this run (`crate::dlss` `prepare`),
/// or why not.
static AVAILABLE: OnceLock<Result<(), String>> = OnceLock::new();
/// Mirrors [`AVAILABLE`]'s yes, for the draw paths.
static WATCHING: AtomicBool = AtomicBool::new(false);

/// What NGX said of Ray Reconstruction at its start.
pub(crate) fn set_available(answer: Result<(), String>) {
    WATCHING.store(answer.is_ok(), Relaxed);
    let _ = AVAILABLE.set(answer);
}

pub(crate) fn available() -> bool {
    WATCHING.load(Relaxed) && GIVEN_UP.get().is_none()
}

pub(crate) fn why_not() -> Option<&'static str> {
    match AVAILABLE.get() {
        Some(Err(why)) => Some(why),
        Some(Ok(())) => GIVEN_UP.get().map(String::as_str),
        None => Some("NGX not started"),
    }
}

/// Why Ray Reconstruction was given up for the run (its feature or our
/// pass failed): DLSS's super resolution answers in its place.
static GIVEN_UP: OnceLock<String> = OnceLock::new();

pub(crate) fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::error!("DLSS Ray Reconstruction given up for the run; DLSS super resolution answers: {why}");
    }
}

/// Whether the title's denoisers' history was held off at the start
/// ([`start`]), and which.
static HELD: OnceLock<Vec<&'static str>> = OnceLock::new();

/// The start, before the title runs: where Ray Reconstruction answers at
/// the start (`answers`), the title's denoisers asked for ([`RAW`]) are held
/// off for the run. The lines to print.
pub(crate) fn start(answers: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(Err(why)) = AVAILABLE.get() {
        lines.push(format!("not there: {why}"));
        return lines;
    }
    if !answers {
        lines.push("off (LARP_DLSS_RR=1, or \"dlss rr\" as the settings' upscaler, turns it on)".to_owned());
        return lines;
    }
    let wanted = raw_wanted();
    let held: Vec<&Raw> = RAW.iter().zip(wanted).filter(|(_, w)| *w).map(|(r, _)| r).collect();
    let kept: Vec<&str> = RAW.iter().zip(wanted).filter(|(_, w)| !*w).map(|(r, _)| r.name).collect();
    let entries: Vec<String> = held.iter().map(|r| format!("{}:{}", r.program, r.hold)).collect();
    let names: Vec<&'static str> = held.iter().map(|r| r.name).collect();
    if !entries.is_empty() {
        match larp_shader::emit::hold_program_constants(&entries.join(",")) {
            Ok(_) => {
                let _ = HELD.set(names.clone());
                for r in &held {
                    tracing::info!(program = r.program, name = r.title, hold = r.hold, "DLSS Ray Reconstruction: a denoiser of the title's holds no history");
                }
            }
            Err(why) => lines.push(format!("the title's denoisers could not be held off ({why}): they run as before")),
        }
    }
    lines.push(format!(
        "answers at the start, preset {}; raw traced light in the colour (the title's history held off): {}; the \
         title's own kept: {}",
        preset_name(preset()),
        if HELD.get().is_some() { names.join(", ") } else { "none".to_owned() },
        if kept.is_empty() { "none".to_owned() } else { kept.join(", ") },
    ));
    if smooth() != 0 {
        lines.push(format!("LARP_DLSS_RR_SMOOTH={}: the guides are means of the pixels around (a diagnostic)", smooth()));
    }
    lines.push(if by_material() {
        "guides decoded by the title's materials (LARP_DLSS_RR_MATERIALS=0: as before 12-15)".to_owned()
    } else {
        "guides as before 12-15: every material's reflectance read as three channels, the normal's x from its word's high \
         half (LARP_DLSS_RR_MATERIALS=0)"
            .to_owned()
    });
    if by_material() && !low_first() {
        lines.push("the normal's x read from its word's high half, as before 12-15 (LARP_DLSS_RR_NORMAL_AXES=0)".to_owned());
    }
    lines
}

/// What DLSS Ray Reconstruction notes of a pipeline's draws or dispatches,
/// from its shaders (stage, hash as logged, container): [`GBUFFER`] for the
/// title's deferred pixel programs, [`REFLECTIONS`] for the opaque
/// reflections' temporal resolve; 0 for the rest, and for all where NGX has
/// no Ray Reconstruction.
pub(crate) fn role<'a>(shaders: impl Iterator<Item = (&'static str, &'a str, &'a [u8])>) -> u8 {
    if !WATCHING.load(Relaxed) {
        return 0;
    }
    for (stage, hash, container) in shaders {
        if stage == "compute" && hash == REFLECTIONS_RESOLVE {
            return REFLECTIONS;
        }
        if stage == "compute" && hash == GLASS_RESOLVE {
            return GLASS;
        }
        if stage == "pixel" && deferred(container) {
            return GBUFFER;
        }
    }
    0
}

/// Whether a pixel program's container names it one of the title's
/// deferred (G-buffer) programs.
fn deferred(container: &[u8]) -> bool {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    has(b"Deferred") && !has(b"TL_PS_")
}

/// The G-buffer targets the deferred programs drew to in a frame: the
/// first three (title texture, view format), the count, the size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GBuffer {
    frame: u64,
    targets: [(usize, u32); 3],
    count: usize,
    size: [u32; 2],
}

static GBUFFER_SET: Mutex<Option<GBuffer>> = Mutex::new(None);
/// The frame, first target and count last noted: most draws change
/// nothing, and take no lock.
static LAST_NOTED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A draw of a deferred program ([`role`]) with `views` as its targets: kept
/// while it is the largest set (by size, then count) of this frame or the
/// one before, so that a smaller set drawn later (a set of three whose third
/// target is not the reflectance) leaves it. The one before too: the title
/// draws its main set of six before its frame wait, where the frame count
/// moves, and a set of three after it, before the upscale the guides are
/// made at; held to this frame alone, the guides could take the three's
/// (its first two targets are the six's, its third an `R16G16_FLOAT`).
pub(crate) fn gbuffer_drawn(views: &[RtvRecord], depth: usize) {
    if views.len() < 3 || views[0].resource.is_null() {
        return;
    }
    if views.len() >= 6 && depth != 0 {
        GBUFFER_DEPTH.store(depth, Relaxed);
    }
    let frame = crate::frame::current();
    let key = [frame, views[0].resource as u64, views.len() as u64];
    if LAST_NOTED.iter().zip(key).all(|(l, k)| l.load(Relaxed) == k) {
        return;
    }
    for (l, k) in LAST_NOTED.iter().zip(key) {
        l.store(k, Relaxed);
    }
    let Some(first) = crate::resource::host_resource(views[0].resource) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { first.GetDesc() };
    let format = |v: &RtvRecord| v.desc().map_or(0, |d| d.Format.0 as u32);
    let new = GBuffer {
        frame,
        targets: [0, 1, 2].map(|i| (views[i].resource as usize, format(&views[i]))),
        count: views.len(),
        size: [desc.Width as u32, desc.Height],
    };
    say_gbuffer(&new);
    let mut set = GBUFFER_SET.lock().unwrap_or_else(|e| e.into_inner());
    let area = |g: &GBuffer| u64::from(g.size[0]) * u64::from(g.size[1]);
    // With `LARP_DLSS_RR_GBUFFER_RENDER`, a set of the render size first:
    // a mirror's set is larger (G-buffer size, module comment).
    let render = RENDER_SIZE.load(Relaxed);
    let first = |g: &GBuffer| gbuffer_render_first() && render != 0 && packed(g.size) == render;
    if let Some(kept) = set.as_ref()
        && kept.frame + 1 >= frame
        && (first(kept), area(kept), kept.count) > (first(&new), area(&new), new.count)
    {
        return;
    }
    *set = Some(new);
}

/// The first few sets drawn, with their formats (which target is which is
/// read from here) and title textures (which sets share targets).
fn say_gbuffer(g: &GBuffer) {
    static SAID: AtomicUsize = AtomicUsize::new(0);
    static LAST: Mutex<Option<[usize; 3]>> = Mutex::new(None);
    let targets = g.targets.map(|(t, _)| t);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if *last == Some(targets) {
            return;
        }
        *last = Some(targets);
    }
    if SAID.fetch_add(1, Relaxed) >= 6 {
        return;
    }
    tracing::info!(
        count = g.count,
        size = format_args!("{}x{}", g.size[0], g.size[1]),
        formats = ?g.targets.map(|(_, f)| f),
        targets = ?targets.map(|t| format_args!("{t:x}").to_string()),
        "DLSS Ray Reconstruction: deferred programs drew to targets (albedo, normals and roughness, reflectance as the guides take them)"
    );
}

/// The G-buffer of this frame or the one before ([`gbuffer_drawn`]), if
/// its size is `render`.
fn gbuffer_now(render: [u32; 2]) -> Option<GBuffer> {
    let set = *GBUFFER_SET.lock().unwrap_or_else(|e| e.into_inner());
    let now = crate::frame::current();
    match set {
        Some(g) if g.frame + 1 >= now && g.size == render => Some(g),
        Some(g) => {
            GBUFFER_MISSED[if g.frame + 1 >= now { 2 } else { 1 }].fetch_add(1, Relaxed);
            *GBUFFER_MISSED_LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((now.saturating_sub(g.frame), g.size, g.count));
            None
        }
        None => {
            GBUFFER_MISSED[0].fetch_add(1, Relaxed);
            None
        }
    }
}

/// The render size of the last guides pass, `w << 32 | h` (0: none yet).
static RENDER_SIZE: AtomicU64 = AtomicU64::new(0);

fn packed(size: [u32; 2]) -> u64 {
    u64::from(size[0]) << 32 | u64::from(size[1])
}

/// Guide passes since the last report that found no G-buffer: none drawn
/// yet, the set noted drawn two or more frames before, the set noted of
/// another size than the render's.
static GBUFFER_MISSED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The last missed set: frames since it was drawn, its size, its count.
static GBUFFER_MISSED_LAST: Mutex<Option<(u64, [u32; 2], usize)>> = Mutex::new(None);

/// `LARP_DLSS_RR_GBUFFER_RENDER` unset.
const GBUFFER_RENDER_DEFAULT_ON: bool = false;

/// `LARP_DLSS_RR_GBUFFER_RENDER=1`: of the deferred programs' sets, one of
/// the render size is taken before a larger one; `0` the largest.
fn gbuffer_render_first() -> bool {
    static FIRST: OnceLock<bool> = OnceLock::new();
    *FIRST.get_or_init(|| match var("LARP_DLSS_RR_GBUFFER_RENDER").as_deref().map(str::trim) {
        Some("1") | Some("on") => true,
        Some("0") | Some("off") => false,
        _ => GBUFFER_RENDER_DEFAULT_ON,
    })
}

/// The frame of the last Ray Reconstruction evaluation's guides (0: none):
/// the hit distances are taken only while it evaluates.
static LAST_GUIDES: AtomicU64 = AtomicU64::new(0);
/// The frame whose hit distances [`reflections_resolved`] last took.
static HITS_TAKEN: AtomicU64 = AtomicU64::new(0);
/// When the first guides were made, for the timed show.
static FIRST_GUIDES: OnceLock<Instant> = OnceLock::new();

/// Since the last report: guide passes, of them with the title's G-buffer,
/// with hit distances, with the camera; hit distance passes; resolves
/// whose views were not found; shows.
static GUIDE_PASSES: AtomicU64 = AtomicU64::new(0);
static WITH_GBUFFER: AtomicU64 = AtomicU64::new(0);
static WITH_HITS: AtomicU64 = AtomicU64::new(0);
static WITH_CAMERA: AtomicU64 = AtomicU64::new(0);
static HIT_PASSES: AtomicU64 = AtomicU64::new(0);
static HIT_MISSED: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
/// Since the last report: evaluations given the colour in the range that
/// ends at 1 ([`tone_in`]), and tone passes that measured the scene alone.
static TONED: AtomicU64 = AtomicU64::new(0);
static TONE_MEASURED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: evaluations given the colour with the pixels seen
/// through gaps held to what is nearer ([`gaps`]).
static GAPS_HELD: AtomicU64 = AtomicU64::new(0);
/// Which of the tone state's two means the next tone passes take (0 or 1):
/// the second pass writes the other, which the next frame takes.
static TONE_PARITY: AtomicU32 = AtomicU32::new(0);
/// The mean the last tone passes took (0 or 1), for the input show; more:
/// none yet.
static TONE_SHOWN: AtomicU32 = AtomicU32::new(u32::MAX);
/// The title's pre-exposure at the evaluations since the last report: least
/// and most (none: no evaluation).
static PRE_EXPOSURE: Mutex<Option<[f32; 2]>> = Mutex::new(None);

/// An evaluation was given `pre_exposure`, the title's: Ray Reconstruction
/// takes no exposure texture and finds none itself (NVIDIA's guide, 3.7), so
/// this is all it is told of how bright the colour is.
pub(crate) fn evaluated(pre_exposure: f32) {
    let mut seen = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner());
    *seen = Some(match *seen {
        Some([least, most]) => [least.min(pre_exposure), most.max(pre_exposure)],
        None => [pre_exposure; 2],
    });
}

/// Guide passes by how many frames before the resolve's snapshot was
/// counted: 0, 1, more.
static HIT_LAG: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

const COMMON: &str = r#"
cbuffer Set : register(b0) {
    uint width; uint height; uint half_width; uint half_height;
    float tan_x; float tan_y; uint flags; uint show;
    float3 right; float default_roughness;
    float3 up; float far_hit;
    float3 forward; uint out_width;
    uint out_height; float glass; uint smooth; float tone;
};
#define HAS_ALBEDO 1u
#define HAS_NORMALS 2u
#define HAS_SPECULAR 4u
#define HAS_HIT 8u
#define HAS_CAMERA 16u
#define DEPTH_INVERTED 32u
#define HAS_GLASS 64u
#define BY_MATERIAL 128u
#define KEEP_MATERIAL 256u
#define LOW_FIRST 512u
#define KEEP_FACING 1024u
#define TONE_ODD 2048u
#define TONE_RESET 4096u
#define TONE_APPLY 8192u
#define TONE_LIFT 262144u
#define TONE_LOG 524288u
#define TONE_FRESH 16384u
#define GAP_APPLY 32768u
#define TONE_MEASURE 65536u
#define SPARK_APPLY 131072u
"#;

/// The guides, at the render size (module comment).
const GUIDE: &str = r#"
Texture2D<float> depth : register(t0);
Texture2D<float4> albedo : register(t1);
Texture2D<float4> gnormals : register(t2);
Texture2D<float4> gspecular : register(t3);
Texture2D<float> hit_half : register(t4);
Texture2D<float> glass_mask : register(t5);
RWTexture2D<float4> normals : register(u0);
RWTexture2D<float4> diffuse : register(u1);
RWTexture2D<float4> specular : register(u2);
RWTexture2D<float> hit : register(u3);

// The deferred programs' normal: green, blue, alpha hold a 24-bit word of
// two 12-bit octahedral halves (round down(e * 2047.5 + 2047.5)), x in the
// low twelve bits and y in the high (module comment, Materials). In the
// world. `step`: 0 as the title's readers decode it, 0.5 (before 12-15) for
// the middle of what was rounded down. `low_first`: false reads x from the
// high half, as before 12-15.
float3 title_normal(float4 t, float step, bool low_first) {
    uint3 b = uint3(round(saturate(t.gba) * 255.0));
    uint w = b.x | (b.y << 8) | (b.z << 16);
    uint2 h = uint2(w & 0xfffu, w >> 12);
    float2 e = (float2(low_first ? h.xy : h.yx) + step) / 2047.5 - 1.0;
    float3 v = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (v.z < 0.0) {
        float2 s = float2(e.x >= 0.0 ? 1.0 : -1.0, e.y >= 0.0 ? 1.0 : -1.0);
        v.xy = (1.0 - abs(e.yx)) * s;
    }
    return normalize(v);
}

// The reflectance at normal incidence, stored as sqrt(1 - sqrt(1 - F0)).
float3 title_f0(float4 t) {
    float3 x = 1.0 - saturate(t.rgb) * saturate(t.rgb);
    return 1.0 - x * x;
}

// The title's material: the first target's alpha as a byte, low five bits.
uint title_material(float a) {
    return uint(round(saturate(a) * 255.0)) & 31u;
}

// The reflectance by the material (module comment, Materials): the third
// target's green and blue are no reflectance for some, and hair's red is a
// share, a half to all, of hair's own.
float3 material_f0(uint id, float4 t) {
    float3 f = title_f0(t);
    if (REFLECTANCE_SHARE(id)) {
        float share = MATERIAL_6_F0 * max(0.5, saturate(f.r * MATERIAL_6_SHARE));
        return float3(share, share, share);
    }
    if (REFLECTANCE_RED(id)) return f.rrr;
    return f;
}

// NVIDIA's DLSS-RR integration guide, appendix: the split sum's lookup,
// fitted; alpha is the roughness squared.
float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = abs(NoV);
    float4 X;
    X.x = 1.f;
    X.y = NoV;
    X.z = NoV * NoV;
    X.w = NoV * X.z;
    float4 Y;
    Y.x = 1.f;
    Y.y = alpha;
    Y.z = alpha * alpha;
    Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707, 9.0632f, -9.04756);
    float3x3 M4 = float3x3(1.f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50);
    return mad(SpecularColor, max(0, scale), max(0, bias));
}

bool sky_at(int3 p) {
    float d = depth.Load(p);
    return (flags & DEPTH_INVERTED) != 0u ? d <= 0.0 : d >= 1.0;
}

// A pixel's surface as the title's targets hold it: base colour, normal,
// roughness, reflectance, material.
struct Surface {
    float3 a;
    float3 n;
    float r;
    float3 f0;
    uint id;
};

Surface surface_at(int3 p, float3 eye) {
    Surface s;
    float4 g = gnormals.Load(p);
    bool has_normals = (flags & HAS_NORMALS) != 0u;
    bool by_material = (flags & BY_MATERIAL) != 0u;
    s.n = has_normals ? title_normal(g, by_material ? 0.0 : 0.5, (flags & LOW_FIRST) != 0u) : eye;
    s.r = has_normals ? saturate(1.0 - g.r) : default_roughness;
    // The alpha is the material's byte, linear through an sRGB view too.
    float4 base = (flags & HAS_ALBEDO) != 0u ? saturate(albedo.Load(p)) : float4(0.5, 0.5, 0.5, 0.0);
    s.a = base.rgb;
    s.id = title_material(base.a);
    s.f0 = float3(0.04, 0.04, 0.04);
    if ((flags & HAS_SPECULAR) != 0u) {
        float4 t = gspecular.Load(p);
        s.f0 = by_material ? material_f0(s.id, t) : title_f0(t);
    }
    return s;
}

[numthreads(8, 8, 1)]
void guide(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int3 p = int3(at.xy, 0);
    if (sky_at(p)) {
        normals[at.xy] = float4(0.0, 0.0, 0.0, 0.0);
        diffuse[at.xy] = float4(0.5, 0.5, 0.5, (flags & KEEP_MATERIAL) != 0u ? 0.0 : 1.0);
        specular[at.xy] = float4(0.0, 0.0, 0.0, 1.0);
        hit[at.xy] = 65504.0;
        return;
    }
    float2 ndc = float2((float(at.x) + 0.5) / float(width) * 2.0 - 1.0, 1.0 - (float(at.y) + 0.5) / float(height) * 2.0);
    // Towards the eye.
    float3 eye = (flags & HAS_CAMERA) != 0u
        ? -normalize(forward + right * (ndc.x * tan_x) + up * (ndc.y * tan_y))
        : float3(0.0, 0.0, 1.0);
    Surface c = surface_at(p, eye);
    if (smooth != 0u) {
        // A diagnostic (`LARP_DLSS_RR_SMOOTH`), no decode: the mean of the
        // surfaces around, the sky's left out.
        float3 a_sum = float3(0.0, 0.0, 0.0);
        float3 n_sum = float3(0.0, 0.0, 0.0);
        float3 f_sum = float3(0.0, 0.0, 0.0);
        float r_sum = 0.0;
        float count = 0.0;
        int reach = int(min(smooth, 2u));
        for (int dy = -reach; dy <= reach; dy++) {
            for (int dx = -reach; dx <= reach; dx++) {
                int3 q = int3(clamp(int2(at.xy) + int2(dx, dy), int2(0, 0), int2(width, height) - 1), 0);
                if (sky_at(q)) continue;
                Surface o = surface_at(q, eye);
                a_sum += o.a;
                n_sum += o.n;
                f_sum += o.f0;
                r_sum += o.r;
                count += 1.0;
            }
        }
        c.a = a_sum / count;
        c.f0 = f_sum / count;
        c.r = r_sum / count;
        if (dot(n_sum, n_sum) > 1e-4) c.n = normalize(n_sum);
    }
    float3 a = c.a;
    float3 n = c.n;
    float r = c.r;
    float3 f0 = c.f0;
    uint id = c.id;
    float nov = (flags & HAS_CAMERA) != 0u ? dot(n, eye) : 1.0;
    float3 s = saturate(EnvBRDFApprox2(f0, r * r, nov));
    // Glass over the surface (NVIDIA's guide, 3.4.1): albedos and
    // roughness blended towards the glass's (no diffuse, smooth, the
    // reflectance of glass), so its reflections are not taken for light on
    // what is behind; the normal, depth and hit distance stay the surface
    // behind's, as the depth is.
    float w = (flags & HAS_GLASS) != 0u ? saturate(glass_mask.Load(p)) * glass : 0.0;
    if (w > 0.0) {
        float glass_nov = (flags & HAS_CAMERA) != 0u ? abs(dot(n, eye)) : 1.0;
        a = lerp(a, float3(0.0, 0.0, 0.0), w);
        r = lerp(r, 0.0, w);
        s = lerp(s, saturate(EnvBRDFApprox2(float3(0.04, 0.04, 0.04), 0.0, glass_nov)), w);
    }
    normals[at.xy] = float4(n, r);
    // For the show alone: the material, one up (0 is the sky), in 64ths.
    diffuse[at.xy] = float4(a, (flags & KEEP_MATERIAL) != 0u ? float(id + 1u) / 64.0 : 1.0);
    // For the show alone: the normal against the eye.
    specular[at.xy] = float4(s, (flags & KEEP_FACING) != 0u ? nov : 1.0);
    float h = far_hit;
    if ((flags & HAS_HIT) != 0u) h = hit_half.Load(int3(min(at.xy >> 1, uint2(half_width, half_height) - 1u), 0));
    hit[at.xy] = h;
}
"#;

/// The reflections' hit distances at half the render size, from the
/// tracer's lengths and ray mask (module comment).
const DECODE: &str = r#"
Texture2D<float4> title_hit : register(t5);
Texture2D<uint> title_mask : register(t6);
RWTexture2D<float> hit_out : register(u0);

[numthreads(8, 8, 1)]
void decode(uint3 at : SV_DispatchThreadID) {
    if (at.x >= half_width || at.y >= half_height) return;
    int3 h = int3(at.xy, 0);
    uint m = title_mask.Load(h);
    float d = far_hit;
    // Traced: not -1 (no ray), not culled by the ray budget (bit 29).
    if (m != 0xffffffffu && (m & (1u << 29)) == 0u) {
        float x = abs(title_hit.Load(h).x);
        // 0 and 10000 are misses.
        if (x > 0.0 && x < 9999.0) d = min(x, 65504.0);
    }
    hit_out[at.xy] = d;
}
"#;

/// The glass at the render size, from the alpha surfaces the glass
/// reflections' resolve reads.
const GLASS_TAKE: &str = r#"
Texture2D<uint2> alpha_surface : register(t7);
RWTexture2D<float> glass_out : register(u0);

[numthreads(8, 8, 1)]
void take_glass(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    glass_out[at.xy] = alpha_surface.Load(int3(at.xy, 0)).y != 0u ? 1.0 : 0.0;
}
"#;

/// A guide over the output (`LARP_DLSS_RR_SHOW`).
const SHOW: &str = r#"
Texture2D<float4> g_normals : register(t0);
Texture2D<float4> g_diffuse : register(t1);
Texture2D<float4> g_specular : register(t2);
Texture2D<float> g_hit : register(t3);
Texture2D<float> g_glass : register(t4);
Texture2D<float4> g_colour : register(t5);
Texture2D<uint> g_tone : register(t6);
RWTexture2D<float4> output : register(u0);

[numthreads(8, 8, 1)]
void show_guide(uint3 at : SV_DispatchThreadID) {
    if (at.x >= out_width || at.y >= out_height) return;
    float2 f = (float2(at.xy) + 0.5) * float2(width, height) / float2(out_width, out_height);
    int3 q = int3(min(uint2(f), uint2(width, height) - 1u), 0);
    float3 v = float3(0.0, 0.0, 0.0);
    if (show == 1u) {
        v = g_diffuse.Load(q).rgb;
    } else if (show == 2u) {
        float3 n = g_normals.Load(q).xyz;
        v = dot(n, n) > 0.0 ? n * 0.5 + 0.5 : float3(0.0, 0.0, 0.0);
    } else if (show == 3u) {
        v = g_normals.Load(q).www;
    } else if (show == 4u) {
        v = g_specular.Load(q).rgb;
    } else if (show == 5u) {
        float h = g_hit.Load(q);
        v = h >= 65000.0 ? float3(1.0, 0.0, 1.0) : saturate(log2(1.0 + h) / 8.0).xxx;
    } else if (show == 6u) {
        // The glass over the picture: tinted red where it is.
        float m = saturate(g_glass.Load(q));
        float4 c = output[at.xy];
        output[at.xy] = float4(c.rgb * lerp(float3(1.0, 1.0, 1.0), float3(2.0, 0.25, 0.25), m), c.a);
        return;
    } else if (show == 7u) {
        // The title's material, as the guides' pass kept it: red its low
        // two bits, green the next two, blue bright from 16; the sky black.
        uint m = uint(round(g_diffuse.Load(q).a * 64.0));
        if (m != 0u) {
            uint id = m - 1u;
            v = float3(float(id & 3u) / 3.0, float((id >> 2) & 3u) / 3.0, (id & 16u) != 0u ? 1.0 : 0.2);
        }
    } else if (show == 8u) {
        // The normal against the eye, as the guides' pass kept it: green
        // where it faces the eye, red where it faces away; the sky black.
        float3 n = g_normals.Load(q).xyz;
        float d = clamp(g_specular.Load(q).a, -1.0, 1.0);
        if (dot(n, n) > 0.0) v = d >= 0.0 ? float3(0.0, 0.25 + 0.75 * d, 0.0) : float3(0.25 - 0.75 * d, 0.0, 0.0);
    } else if (show == 9u) {
        // The colour as the title gave it, before any upscaler; over it the
        // ramps and the bar a capture is read back by (`INPUT_REACH`): stops
        // from the scene's mean as the tone passes measured it this frame.
        v = max(g_colour.Load(q).rgb, 0.0);
        float m = asfloat(g_tone.Load(int3((flags & TONE_ODD) != 0u ? 1 : 0, 0, 0)));
        if (!(abs(m) <= 64.0)) m = 0.0;
        uint2 second = uint2(out_width / 4u, out_height / 4u);
        float ramp = -1.0;
        if (at.y < 16u && at.x < INPUT_RAMP) ramp = float(at.x);
        if (at.y >= second.y && at.y < second.y + 8u && at.x >= second.x && at.x < second.x + INPUT_RAMP) ramp = float(at.x - second.x);
        if (ramp >= 0.0) v = exp2(m + ramp / float(INPUT_RAMP - 1u) * 2.0 * INPUT_REACH - INPUT_REACH).xxx;
        if (at.y >= 20u && at.y < 28u && at.x < INPUT_RAMP)
            v = float(at.x) < clamp((m + 32.0) * 16.0, 0.0, float(INPUT_RAMP)) ? exp2(m + INPUT_REACH).xxx : float3(0.0, 0.0, 0.0);
    }
    output[at.xy] = float4(v, 1.0);
}
"#;

/// The tone passes' arithmetic (module comment, The colour's range), as
/// [`tone_compress`] and [`tone_expand`] are; and the scene's mean the last
/// frames left for this one in the state (`tone_state`: the two means by
/// parity as float bits, the measure's sum and its groups, the two means'
/// marks).
const TONE_MATH: &str = r#"
RWTexture2D<uint> tone_state : register(u1);

float tone_max3(float3 c) { return max(c.r, max(c.g, c.b)); }
// No less than 0 (a NaN too) and no more than a half float holds.
float3 tone_clean(float3 c) { return min(max(c, 0.0), 65504.0); }
float3 tone_compress(float3 c, float white) {
    if (white <= 0.0) return c;
    c = tone_clean(c);
    return c / (white + tone_max3(c));
}
float3 tone_expand(float3 t, float white) {
    if (white <= 0.0) return t;
    t = max(t, 0.0);
    return t * (white / (1.0 - min(tone_max3(t), TONE_TOP)));
}
// The gentler range (`TONE_LOG`): ln(1 + m / white) of the brightest channel, so an error of the evaluation comes back as
// about the same share of the light at any brightness, where the range that ends at 1 multiplies it.
float3 log_compress(float3 c, float white) {
    if (white <= 0.0) return c;
    c = tone_clean(c);
    float m = tone_max3(c) / white;
    return c * ((m > 1e-3 ? log(1.0 + m) / m : 1.0 - 0.5 * m) / white);
}
float3 log_expand(float3 t, float white) {
    if (white <= 0.0) return t;
    t = max(t, 0.0);
    float y = min(tone_max3(t), LOG_TOP);
    return min(t * (white * (y > 1e-3 ? (exp(y) - 1.0) / y : 1.0 + 0.5 * y)), 65504.0);
}
// The dark parts lifted (`TONE_LIFT`): m * (gain * knee + m) / (knee + m) of the brightest channel, so `gain` times
// far below the knee and as it is far above; never less steep than the colour, so its inverse makes no error larger.
float3 lift_give(float3 c, float knee, float gain) {
    if (knee <= 0.0) return c;
    c = tone_clean(c);
    float m = tone_max3(c);
    return c * ((gain * knee + m) / (knee + m));
}
float3 lift_back(float3 t, float knee, float gain) {
    if (knee <= 0.0) return t;
    t = max(t, 0.0);
    float y = tone_max3(t);
    float b = gain * knee - y;
    float r = sqrt(b * b + 4.0 * y * knee);
    float m = b > 0.0 ? 2.0 * y * knee / (b + r) : 0.5 * (r - b);
    return t * ((knee + m) / (gain * knee + m));
}
// The mean (stops) this frame takes, and whether there is one.
bool tone_mean(out float m) {
    uint p = (flags & TONE_ODD) != 0u ? 1u : 0u;
    m = asfloat(tone_state[uint2(p, 0u)]);
    return (flags & TONE_FRESH) == 0u && tone_state[uint2(4u + p, 0u)] != 0u && abs(m) <= 64.0;
}
"#;

/// The colour for the evaluation, at the render size: pixels seen through
/// gaps held to the light of what is nearer (`GAP_APPLY`), then in the range
/// that ends at 1 (`TONE_APPLY`); and the scene's mean measured: each group
/// of 64 pixels adds the mean of its pixels' luminance in stops (held within
/// `TONE_REACH` of the last mean).
const TONE_IN: &str = r#"
Texture2D<float4> tone_colour : register(t0);
Texture2D<float> gap_depth : register(t1);
RWTexture2D<float4> tone_compressed : register(u0);
groupshared int tone_group_sum;
groupshared uint tone_group_count;

// How near a depth is: about the near plane over the distance, whichever
// way the depth runs; 0 for the sky.
float gap_near(float d) { return (flags & DEPTH_INVERTED) != 0u ? d : 1.0 - d; }

// A pixel with GAP_PAIRS or more pairs of opposite neighbours both nearer
// by GAP_STEP is seen through a gap in them: no brighter than GAP_ALLOW
// times the brightest of its nearer neighbours, its hue kept (module
// comment, Gaps in foliage).
float3 gap_hold(int2 p, float3 c) {
    float here = gap_near(gap_depth.Load(int3(p, 0)));
    int2 last = int2(int(width) - 1, int(height) - 1);
    uint nearer = 0u;
    float bound = 0.0;
    [unroll] for (int i = 0; i < 9; i++) {
        if (i == 4) continue;
        int2 q = clamp(p + int2(i % 3 - 1, i / 3 - 1), int2(0, 0), last);
        if (gap_near(gap_depth.Load(int3(q, 0))) > here * GAP_STEP) {
            nearer |= 1u << i;
            bound = max(bound, tone_max3(tone_clean(tone_colour.Load(int3(q, 0)).rgb)));
        }
    }
    // Opposite neighbours: i and 8 - i.
    uint pairs = 0u;
    [unroll] for (int j = 0; j < 4; j++) pairs += (nearer >> j) & (nearer >> (8 - j)) & 1u;
    float top = tone_max3(tone_clean(c));
    float limit = bound * GAP_ALLOW;
    return pairs >= GAP_PAIRS && top > limit ? c * (limit / top) : c;
}

// A pixel brighter than SPARK_ALLOW times the second brightest of its eight
// neighbours is held to that, its hue kept; the sky as it is (module
// comment, Without Ray Reconstruction).
float3 spark_hold(int2 p, float3 c) {
    int2 last = int2(int(width) - 1, int(height) - 1);
    float first = 0.0;
    float second = 0.0;
    [unroll] for (int i = 0; i < 9; i++) {
        if (i == 4) continue;
        int2 q = clamp(p + int2(i % 3 - 1, i / 3 - 1), int2(0, 0), last);
        float l = tone_max3(tone_clean(tone_colour.Load(int3(q, 0)).rgb));
        second = max(second, min(first, l));
        first = max(first, l);
    }
    float top = tone_max3(tone_clean(c));
    float limit = second * SPARK_ALLOW;
    bool sky = gap_near(gap_depth.Load(int3(p, 0))) <= 0.0;
    return !sky && limit > 0.0 && top > limit ? c * (limit / top) : c;
}

[numthreads(8, 8, 1)]
void tone_in(uint3 at : SV_DispatchThreadID, uint index : SV_GroupIndex) {
    if (index == 0u) {
        tone_group_sum = 0;
        tone_group_count = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    bool inside = at.x < width && at.y < height;
    float4 c = inside ? tone_colour.Load(int3(at.xy, 0)) : float4(0.0, 0.0, 0.0, 0.0);
    float m;
    bool known = tone_mean(m);
    if (inside && (flags & (TONE_FRESH | TONE_MEASURE)) == TONE_MEASURE) {
        float l = dot(tone_clean(c.rgb), float3(0.2126, 0.7152, 0.0722));
        float low = known ? max(m - TONE_REACH, -24.0) : -24.0;
        float high = known ? min(m + TONE_REACH, 24.0) : 24.0;
        float s = clamp(log2(max(l, 1e-30)), low, high);
        InterlockedAdd(tone_group_sum, int(round(s * TONE_FIXED)));
        InterlockedAdd(tone_group_count, 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    if (index == 0u && tone_group_count > 0u) {
        InterlockedAdd(tone_state[uint2(2u, 0u)], asuint(tone_group_sum / int(tone_group_count)));
        InterlockedAdd(tone_state[uint2(3u, 0u)], 1u);
    }
    if (!inside || (flags & (GAP_APPLY | TONE_APPLY | SPARK_APPLY)) == 0u) return;
    float3 given = (flags & GAP_APPLY) != 0u ? gap_hold(int2(at.xy), c.rgb) : c.rgb;
    if ((flags & SPARK_APPLY) != 0u) given = spark_hold(int2(at.xy), given);
    float level = known ? tone * exp2(m) : 0.0;
    if ((flags & TONE_APPLY) != 0u) given = (flags & TONE_LIFT) != 0u ? lift_give(given, level, glass) : (flags & TONE_LOG) != 0u ? log_compress(given, level) : tone_compress(given, level);
    tone_compressed[at.xy] = float4(given, c.a);
}
"#;

/// The output given its range back, at the output size, in place or from
/// our texture the evaluation wrote (`OWN_OUTPUT`); and the next frame's
/// mean, by one thread: this frame's measure taken in at `TONE_RATE` (whole
/// at a reset or with no mean yet).
const TONE_OUT: &str = r#"
#ifdef OWN_OUTPUT
Texture2D<float4> tone_ours : register(t0);
#endif
RWTexture2D<float4> output : register(u0);

[numthreads(8, 8, 1)]
void tone_out(uint3 at : SV_DispatchThreadID) {
    float m;
    bool known = tone_mean(m);
    if (at.x == 0u && at.y == 0u) {
        uint p = (flags & TONE_ODD) != 0u ? 1u : 0u;
        uint groups = (flags & TONE_FRESH) != 0u ? 0u : tone_state[uint2(3u, 0u)];
        float next = known ? m : 0.0;
        bool valid = known;
        if (groups > 0u) {
            float measured = float(asint(tone_state[uint2(2u, 0u)])) / (TONE_FIXED * float(groups));
            next = known && (flags & TONE_RESET) == 0u ? lerp(m, measured, TONE_RATE) : measured;
            valid = true;
        }
        tone_state[uint2(1u - p, 0u)] = asuint(next);
        tone_state[uint2(5u - p, 0u)] = valid ? 1u : 0u;
        tone_state[uint2(2u, 0u)] = 0u;
        tone_state[uint2(3u, 0u)] = 0u;
    }
    if ((flags & TONE_APPLY) == 0u || at.x >= out_width || at.y >= out_height) return;
#ifdef OWN_OUTPUT
    float4 t = tone_ours.Load(int3(at.xy, 0));
#else
    float4 t = output[at.xy];
#endif
    float level = known ? tone * exp2(m) : 0.0;
    output[at.xy] = float4((flags & TONE_LIFT) != 0u ? lift_back(t.rgb, level, glass) : (flags & TONE_LOG) != 0u ? log_expand(t.rgb, level) : tone_expand(t.rgb, level), t.a);
}
"#;

/// The kernels, by [`Pass::pipelines`]' order.
#[derive(Clone, Copy)]
enum Kernel {
    Guide = 0,
    Decode = 1,
    Show = 2,
    Glass = 3,
    ToneIn = 4,
    ToneOut = 5,
    ToneOutOwn = 6,
}
const KERNELS: usize = 7;

impl Kernel {
    /// The kernel's source and entry point.
    fn source(self) -> (String, windows::core::PCSTR) {
        let (source, entry) = match self {
            Kernel::Guide => (GUIDE, windows::core::s!("guide")),
            Kernel::Decode => (DECODE, windows::core::s!("decode")),
            Kernel::Show => (SHOW, windows::core::s!("show_guide")),
            Kernel::Glass => (GLASS_TAKE, windows::core::s!("take_glass")),
            Kernel::ToneIn => (TONE_IN, windows::core::s!("tone_in")),
            Kernel::ToneOut | Kernel::ToneOutOwn => (TONE_OUT, windows::core::s!("tone_out")),
        };
        let cases = match self {
            Kernel::Guide => material_cases(),
            Kernel::Show => tone_cases(),
            Kernel::ToneIn | Kernel::ToneOut => format!("{}{TONE_MATH}", tone_cases()),
            Kernel::ToneOutOwn => format!("#define OWN_OUTPUT 1\n{}{TONE_MATH}", tone_cases()),
            _ => String::new(),
        };
        (format!("{COMMON}{cases}{source}"), entry)
    }
}

/// The constants, as `Set` lays them out (24 dwords).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Set {
    size: [u32; 2],
    half: [u32; 2],
    tan: [f32; 2],
    flags: u32,
    show: u32,
    right: [f32; 3],
    roughness: f32,
    up: [f32; 3],
    far_hit: f32,
    forward: [f32; 3],
    out_width: u32,
    out_height: u32,
    glass: f32,
    /// [`smooth`]'s reach, for the guides' pass.
    smooth: u32,
    /// The tone passes' white over the scene's mean ([`tone`]).
    tone: f32,
}
const CONSTANTS: u32 = (size_of::<Set>() / 4) as u32;
const _: () = assert!(CONSTANTS == 24);

const HAS_ALBEDO: u32 = 1;
const HAS_NORMALS: u32 = 2;
const HAS_SPECULAR: u32 = 4;
const HAS_HIT: u32 = 8;
const HAS_CAMERA: u32 = 16;
const DEPTH_INVERTED: u32 = 32;
const HAS_GLASS: u32 = 64;
/// The guides by each pixel's material ([`by_material`]).
const BY_MATERIAL: u32 = 128;
/// The material kept in the diffuse albedo's alpha, for the show.
const KEEP_MATERIAL: u32 = 256;
/// The normal's x from its word's low half ([`low_first`]).
const LOW_FIRST: u32 = 512;
/// The normal against the eye kept in the specular albedo's alpha, for the show.
const KEEP_FACING: u32 = 1024;
/// The tone passes ([`tone_in`]): the second of the state's two means is this
/// frame's (the first: the other); a reset (the mean taken whole); the colour
/// and output changed (else measured alone); the state just made (nothing in
/// it read).
const TONE_ODD: u32 = 2048;
const TONE_RESET: u32 = 4096;
const TONE_APPLY: u32 = 8192;
const TONE_FRESH: u32 = 16384;
/// Pixels seen through gaps held to the light of what is nearer ([`gaps`]).
const GAP_APPLY: u32 = 32768;
/// The scene's mean measured and followed: for the range that ends at 1 and
/// for the input show only. Each group's sum is an atomic add to one texel,
/// some 58,000 a frame at 1440p, which the gaps alone have no use for.
const TONE_MEASURE: u32 = 65536;
/// Lone bright pixels held to their neighbours ([`super_sparks`]).
const SPARK_APPLY: u32 = 131072;
/// With [`TONE_APPLY`]: the dark parts lifted ([`super_lift`]) in place of the range that ends at 1.
const TONE_LIFT: u32 = 262144;
const TONE_LOG: u32 = 524288;

/// The guide's value for a miss and for the sky.
const FAR_HIT: f32 = 65504.0;

/// A pass's table: eight shader views (t0..t7), then four unordered access
/// views (u0..u3); a ring of slots of [`GROUP`] views.
const SRVS: u32 = 8;
const UAVS: u32 = 4;
const GROUP: u32 = 16;
/// 128 groups: a frame takes up to six (guides, hit distances, glass, the
/// two tone passes, a show), so a group is written again some twenty frames
/// after its last use.
const VIEWS: u32 = 2048;

/// Our textures: the guides at the render size, and the hit distances at
/// half of it.
#[derive(Clone)]
struct Guides4 {
    size: [u32; 2],
    normals: ID3D12Resource,
    diffuse: ID3D12Resource,
    specular: ID3D12Resource,
    hit: ID3D12Resource,
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipelines: [OnceLock<Option<ID3D12PipelineState>>; KERNELS],
    guides: Mutex<Option<Guides4>>,
    half: Mutex<Option<([u32; 2], ID3D12Resource)>>,
    glass: Mutex<Option<([u32; 2], ID3D12Resource)>>,
    /// The tone passes' textures: the state (its first use not yet recorded:
    /// true), the colour in the compressed range at the colour's size, and
    /// the evaluation's output where it is not written in place.
    tone_state: Mutex<Option<(ID3D12Resource, bool)>>,
    tone_colour: Mutex<Option<([u32; 2], ID3D12Resource)>>,
    tone_output: Mutex<Option<([u32; 2], ID3D12Resource)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its pass's heap or root signature ({e})"))).ok())
        .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: SRVS,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: UAVS,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: SRVS,
            },
        ];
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
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters and
        // ranges; the blob's bytes are used before it is dropped; plain heap
        // creation and queries.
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
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipelines: [const { OnceLock::new() }; KERNELS],
                guides: Mutex::new(None),
                half: Mutex::new(None),
                glass: Mutex::new(None),
                tone_state: Mutex::new(None),
                tone_colour: Mutex::new(None),
                tone_output: Mutex::new(None),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device, kernel: Kernel) -> Option<&ID3D12PipelineState> {
        self.pipeline_or(device, kernel, |e| give_up(format!("its pass's program ({e})")))
    }

    /// As [`Pass::pipeline`], with `failed` told why where it cannot be
    /// made (once: the answer is kept).
    fn pipeline_or(&self, device: &ID3D12Device, kernel: Kernel, failed: impl FnOnce(String)) -> Option<&ID3D12PipelineState> {
        self.pipelines[kernel as usize]
            .get_or_init(|| {
                let (source, entry) = kernel.source();
                let made = crate::host::compile(&source, entry, windows::core::s!("cs_5_1")).and_then(|code| {
                    // SAFETY: the description points at the live code and
                    // root signature through the call.
                    unsafe {
                        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::transmute_copy(&self.root),
                            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                            ..Default::default()
                        })
                    }
                });
                made.map_err(|e| failed(e.to_string())).ok()
            })
            .as_ref()
    }

    /// The first slot of a free group of the ring, and its GPU handle.
    fn group(&self) -> (usize, D3D12_GPU_DESCRIPTOR_HANDLE) {
        let slot = self.next.fetch_add(1, Relaxed) % (VIEWS / GROUP) * GROUP;
        (
            self.cpu + (slot * self.step) as usize,
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + u64::from(slot * self.step) },
        )
    }

    /// Our guide textures for `size`: the ones there are, else new ones.
    fn guides(&self, device: &ID3D12Device, size: [u32; 2]) -> Option<Guides4> {
        let mut slot = self.guides.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = slot.as_ref().filter(|g| g.size == size) {
            return Some(g.clone());
        }
        let made = Guides4 {
            size,
            normals: texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT, "normals and roughness")?,
            diffuse: texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT, "diffuse albedo")?,
            specular: texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT, "specular albedo")?,
            hit: texture(device, size, DXGI_FORMAT_R16_FLOAT, "hit distance")?,
        };
        tracing::info!(size = format_args!("{}x{}", size[0], size[1]), "DLSS Ray Reconstruction: guide textures made for the render size");
        *slot = Some(made.clone());
        Some(made)
    }

    /// Our half-size hit distance texture for `size`.
    fn half(&self, device: &ID3D12Device, size: [u32; 2]) -> Option<ID3D12Resource> {
        let mut slot = self.half.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((s, t)) = slot.as_ref()
            && *s == size
        {
            return Some(t.clone());
        }
        let made = texture(device, size, DXGI_FORMAT_R16_FLOAT, "half-size hit distance")?;
        *slot = Some((size, made.clone()));
        Some(made)
    }

    /// The tone passes' state (eight texels of `R32_UINT`: [`TONE_MATH`]),
    /// and whether this is its first use (the passes then read nothing of
    /// it, which no one wrote).
    fn tone_state(&self, device: &ID3D12Device) -> Result<(ID3D12Resource, bool), String> {
        let mut slot = self.tone_state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((t, fresh)) = slot.as_mut() {
            return Ok((t.clone(), std::mem::replace(fresh, false)));
        }
        let made = made_texture(device, [8, 1], DXGI_FORMAT_R32_UINT)?;
        *slot = Some((made.clone(), false));
        Ok((made, true))
    }

    /// A half-float texture of the tone passes' for `size` (the one there
    /// is, else a new one: the lists that used the old keep it).
    fn tone_texture(slot: &Mutex<Option<([u32; 2], ID3D12Resource)>>, device: &ID3D12Device, size: [u32; 2]) -> Result<ID3D12Resource, String> {
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((s, t)) = slot.as_ref()
            && *s == size
        {
            return Ok(t.clone());
        }
        let made = made_texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
        *slot = Some((size, made.clone()));
        Ok(made)
    }

    /// Our glass texture for `size`.
    fn glass(&self, device: &ID3D12Device, size: [u32; 2]) -> Option<ID3D12Resource> {
        let mut slot = self.glass.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((s, t)) = slot.as_ref()
            && *s == size
        {
            return Some(t.clone());
        }
        let made = texture(device, size, DXGI_FORMAT_R8_UNORM, "glass")?;
        *slot = Some((size, made.clone()));
        Some(made)
    }
}

/// A texture of ours that shaders write and read, resting in the common
/// layout (Ray Reconstruction is given up for the run where it cannot be
/// made).
fn texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, what: &str) -> Option<ID3D12Resource> {
    made_texture(device, size, format).map_err(|e| give_up(format!("a texture for the {what} ({}x{}: {e})", size[0], size[1]))).ok()
}

/// As [`texture`], the error said to the caller.
fn made_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture; the common state is the common
    // layout.
    let result = unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    match (result, made) {
        (Ok(()), Some(t)) => {
            crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &t);
            Ok(t)
        }
        (result, _) => Err(format!("{result:?}")),
    }
}

/// A format shaders can read of a texture of format `own` that a view of
/// the title's names in `viewed` (0: none): a typed texture's own; a
/// typeless one's in the view's format, else in the float (`uint`: the
/// unsigned integer) format of its size; a depth format's first plane.
pub(crate) fn read_format(own: u32, viewed: u32, uint: bool) -> u32 {
    let typed = |f: u32| match f {
        // R32G32B32A32, R16G16B16A16, R32G32, R10G10B10A2, R8G8B8A8,
        // R16G16, R32, R8G8, R16, R8 typeless.
        1 => if uint { 3 } else { 2 },
        9 => if uint { 12 } else { 10 },
        15 => if uint { 17 } else { 16 },
        23 => if uint { 25 } else { 24 },
        27 => if uint { 30 } else { 28 },
        33 => if uint { 36 } else { 34 },
        39 => if uint { 42 } else { 41 },
        47 => if uint { 50 } else { 49 },
        53 => if uint { 57 } else { 54 },
        60 => if uint { 62 } else { 61 },
        // Depth: its plane as shaders read it.
        40 => 41,
        19 | 20 => 21,
        44 | 45 => 46,
        55 => 56,
        other => other,
    };
    let typeless = matches!(own, 1 | 9 | 15 | 23 | 27 | 33 | 39 | 47 | 53 | 60 | 19 | 44);
    match (typeless, viewed) {
        (true, v) if v != 0 => typed(v),
        _ => typed(own),
    }
}

/// A shader view of `resource` (none: a null view) in `format`, first mip,
/// first plane, at `at`.
fn srv(device: &ID3D12Device, resource: Option<&ID3D12Resource>, format: u32, at: usize) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT(format as i32),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
        },
    };
    let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at };
    // SAFETY: a slot of our heap; a live resource or none.
    unsafe { device.CreateShaderResourceView(resource, Some(&desc), handle) };
    crate::shows::wrote(handle, resource, "as a view of DLSS Ray Reconstruction's pass");
}

/// An unordered access view of `resource` (none: a null view) at `at`.
fn uav(device: &ID3D12Device, resource: Option<&ID3D12Resource>, format: u32, at: usize) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT(format as i32),
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at };
    // SAFETY: a slot of our heap; a live resource or none.
    unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), handle) };
    crate::shows::wrote(handle, resource, "as a view DLSS Ray Reconstruction's pass writes");
}

/// The shader views of a pass: `given` by register, null views elsewhere
/// (unsigned for t6 and t7, the ray mask's and alpha surfaces' registers).
fn srvs(device: &ID3D12Device, base: usize, step: u32, given: &[(u32, &ID3D12Resource, u32)]) {
    for t in 0..SRVS {
        let at = base + (t * step) as usize;
        match given.iter().find(|(r, _, _)| *r == t) {
            Some((_, resource, format)) => srv(device, Some(resource), *format, at),
            None => srv(
                device,
                None,
                match t {
                    6 => DXGI_FORMAT_R32_UINT.0 as u32,
                    7 => DXGI_FORMAT_R32G32_UINT.0 as u32,
                    _ => DXGI_FORMAT_R32_FLOAT.0 as u32,
                },
                at,
            ),
        }
    }
}

/// The unordered access views of a pass: `given` by register, null views
/// elsewhere.
fn uavs(device: &ID3D12Device, base: usize, step: u32, given: &[(u32, &ID3D12Resource, u32)]) {
    for u in 0..UAVS {
        let at = base + ((SRVS + u) * step) as usize;
        match given.iter().find(|(r, _, _)| *r == u) {
            Some((_, resource, format)) => uav(device, Some(resource), *format, at),
            None => uav(device, None, DXGI_FORMAT_R32_FLOAT.0 as u32, at),
        }
    }
}

/// Whether a resource is a 2D texture.
fn flat(texture: &ID3D12Resource) -> bool {
    // SAFETY: a live resource.
    unsafe { texture.GetDesc() }.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
}

fn format_of(texture: &ID3D12Resource) -> (u32, [u32; 2]) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc.Format.0 as u32, [desc.Width as u32, desc.Height])
}

/// Records one dispatch of `kernel` on `list` with `set`, the views in the
/// group at `table`, `groups` groups.
fn record(
    list: &HostList,
    pass: &Pass,
    pipeline: &ID3D12PipelineState,
    table: D3D12_GPU_DESCRIPTOR_HANDLE,
    set: &Set,
    groups: [u32; 2],
    barriers: [&[crate::barriers::Texture]; 2],
) {
    let l = &list.list;
    // SAFETY: an open list; our heap, root signature and pipeline, live as
    // long as the process; constants of the root signature's count; the
    // textures the barriers name, which the caller keeps.
    unsafe {
        crate::barriers::record_textures(l, barriers[0]);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, std::ptr::from_ref(set).cast(), 0);
        l.SetComputeRootDescriptorTable(1, table);
        l.Dispatch(groups[0].div_ceil(8), groups[1].div_ceil(8), 1);
        crate::barriers::record_textures(l, barriers[1]);
    }
}

/// The opaque reflections' temporal resolve was dispatched on `list`
/// ([`REFLECTIONS`]), with `views` the title's views at [`HIT_TABLE`] and
/// [`MASK_TABLE`] of its tables: while Ray Reconstruction evaluates, the
/// tracer's hit distances are taken into our half-size texture by a pass
/// right behind it, and the title's state is set again by its next draw or
/// dispatch.
pub(crate) fn reflections_resolved(list: &HostList, state: &mut crate::draw::State, views: [Option<View>; 2]) {
    let frame = crate::frame::current();
    if !hits_wanted() || GIVEN_UP.get().is_some() || frame.saturating_sub(LAST_GUIDES.load(Relaxed)) > 2 {
        return;
    }
    let resolved = views.map(|v| match v {
        Some(View::Shader(resource, words)) => {
            let host = crate::dlss::input_resource(list, resource as This)?;
            let viewed = words.map_or(0, |w| crate::resource::pc_format(w[0]));
            Some((host.clone(), viewed))
        }
        _ => None,
    });
    let [Some((hit, hit_viewed)), Some((mask, mask_viewed))] = resolved else {
        HIT_MISSED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS Ray Reconstruction: the reflections' resolve names no textures where its hit distances and ray mask were read; no hit distances (said once; counted)");
        }
        return;
    };
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let Some(pass) = pass(device) else { return };
    let Some(pipeline) = pass.pipeline(device, Kernel::Decode) else { return };
    let (hit_format, hit_size) = format_of(&hit);
    let (mask_format, mask_size) = format_of(&mask);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        // SAFETY: live resources.
        let [h, m] = [&hit, &mask].map(|t| unsafe { t.GetDesc() });
        tracing::info!(
            hit = format!("{:?} {}x{} format {} viewed {} mips {} layers {}", h.Dimension, h.Width, h.Height, h.Format.0, hit_viewed, h.MipLevels, h.DepthOrArraySize),
            mask = format!("{:?} {}x{} format {} viewed {} mips {} layers {}", m.Dimension, m.Width, m.Height, m.Format.0, mask_viewed, m.MipLevels, m.DepthOrArraySize),
            "DLSS Ray Reconstruction: the reflections' hit distances and ray mask as the resolve reads them"
        );
    }
    if !flat(&hit) || !flat(&mask) {
        HIT_MISSED.fetch_add(1, Relaxed);
        return;
    }
    // Both at half the render size; where a texture is larger (made for a
    // larger render), its top left corner.
    let size = [hit_size[0].min(mask_size[0]), hit_size[1].min(mask_size[1])];
    let Some(half) = pass.half(device, size) else { return };
    let (base, table) = pass.group();
    srvs(device, base, pass.step, &[(5, &hit, read_format(hit_format, hit_viewed, false)), (6, &mask, read_format(mask_format, mask_viewed, true))]);
    uavs(device, base, pass.step, &[(0, &half, DXGI_FORMAT_R16_FLOAT.0 as u32)]);
    let set = Set { half: size, far_hit: FAR_HIT, ..Default::default() };
    let [there, back] = crate::barriers::written_by_compute(&half);
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's hit distances");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS Ray Reconstruction (ours): the reflections' hit distances taken".to_owned());
    record(list, pass, pipeline, table, &set, size, [&[there], &[back]]);
    list.keep(&half);
    list.keep(&hit);
    list.keep(&mask);
    state.after_foreign(list);
    HITS_TAKEN.store(frame, Relaxed);
    HIT_PASSES.fetch_add(1, Relaxed);
}

/// Frame of the last glass taken ([`glass_resolved`]).
static GLASS_TAKEN: AtomicU64 = AtomicU64::new(0);
static GLASS_PASSES: AtomicU64 = AtomicU64::new(0);
static WITH_GLASS: AtomicU64 = AtomicU64::new(0);
/// Since the last report: guide passes with a G-buffer set of fewer than
/// six targets, and of six or more.
static GBUFFER_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The glass reflections' temporal resolve was dispatched on `list`
/// ([`GLASS`]), with `view` the title's view at [`ALPHA_TABLE`]: while Ray
/// Reconstruction evaluates with glass guides, where glass is is taken into
/// our texture by a pass right behind it.
pub(crate) fn glass_resolved(list: &HostList, state: &mut crate::draw::State, view: Option<View>) {
    let frame = crate::frame::current();
    if glass_weight() <= 0.0 || GIVEN_UP.get().is_some() || frame.saturating_sub(LAST_GUIDES.load(Relaxed)) > 2 {
        return;
    }
    let Some(View::Shader(resource, words)) = view else { return };
    let Some(alpha) = crate::dlss::input_resource(list, resource as This).cloned() else { return };
    let viewed = words.map_or(0, |w| crate::resource::pc_format(w[0]));
    let (own, size) = format_of(&alpha);
    let format = read_format(own, viewed, true);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(
            size = format_args!("{}x{}", size[0], size[1]),
            format = own,
            viewed,
            "DLSS Ray Reconstruction: the alpha surfaces as the glass reflections' resolve reads them"
        );
    }
    if !flat(&alpha) || format != DXGI_FORMAT_R32G32_UINT.0 as u32 {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let Some(pass) = pass(device) else { return };
    let Some(pipeline) = pass.pipeline(device, Kernel::Glass) else { return };
    let Some(glass) = pass.glass(device, size) else { return };
    let (base, table) = pass.group();
    srvs(device, base, pass.step, &[(7, &alpha, format)]);
    uavs(device, base, pass.step, &[(0, &glass, DXGI_FORMAT_R8_UNORM.0 as u32)]);
    let set = Set { size, ..Default::default() };
    let [there, back] = crate::barriers::written_by_compute(&glass);
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's glass");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS Ray Reconstruction (ours): the glass taken".to_owned());
    record(list, pass, pipeline, table, &set, size, [&[there], &[back]]);
    list.keep(&glass);
    list.keep(&alpha);
    state.after_foreign(list);
    GLASS_TAKEN.store(frame, Relaxed);
    GLASS_PASSES.fetch_add(1, Relaxed);
}

/// What the evaluation takes besides the upscaler's inputs.
pub(crate) struct Guides {
    pub(crate) normals: ID3D12Resource,
    pub(crate) diffuse: ID3D12Resource,
    pub(crate) specular: ID3D12Resource,
    /// None: no hit distances this frame.
    pub(crate) hit: Option<ID3D12Resource>,
    /// World to view, then view to clip, row-major; none without the
    /// camera.
    pub(crate) matrices: Option<[f32; 32]>,
}

/// Records the guides' pass into `list` right before an evaluation at the
/// render size `render`, with `depth` the host texture of the dispatch's
/// depth and `camera` the title's (module comment); the title's state is
/// set again by its next draw or dispatch. None if the pass cannot run (it
/// is then given up for the run).
pub(crate) fn guides(
    list: &HostList,
    state: &mut crate::draw::State,
    depth: &ID3D12Resource,
    render: [u32; 2],
    depth_inverted: bool,
    camera: Option<&CameraNow>,
) -> Option<Guides> {
    let frame = crate::frame::current();
    LAST_GUIDES.store(frame, Relaxed);
    FIRST_GUIDES.get_or_init(Instant::now);
    let host = crate::host::host()?;
    let device = &host.device;
    let pass = pass(device)?;
    let pipeline = pass.pipeline(device, Kernel::Guide)?;
    let ours = pass.guides(device, render)?;
    let mut flags = if depth_inverted { DEPTH_INVERTED } else { 0 };
    if by_material() {
        flags |= BY_MATERIAL;
    }
    if low_first() {
        flags |= LOW_FIRST;
    }
    if show().is_some_and(|s| s.guides.contains(&SHOW_MATERIAL)) {
        flags |= KEEP_MATERIAL;
    }
    if show().is_some_and(|s| s.guides.contains(&SHOW_FACING)) {
        flags |= KEEP_FACING;
    }
    let mut reads: Vec<(u32, ID3D12Resource, u32)> = Vec::with_capacity(5);
    let (depth_format, _) = format_of(depth);
    reads.push((0, depth.clone(), read_format(depth_format, 0, false)));
    RENDER_SIZE.store(packed(render), Relaxed);
    if let Some(g) = gbuffer_now(render) {
        for (i, (resource, viewed)) in g.targets.into_iter().enumerate() {
            let Some(texture) = crate::dlss::input_resource(list, resource as This) else { continue };
            let (own, size) = format_of(texture);
            if size != render || !flat(texture) {
                continue;
            }
            reads.push((i as u32 + 1, texture.clone(), read_format(own, viewed, false)));
            flags |= [HAS_ALBEDO, HAS_NORMALS, HAS_SPECULAR][i];
        }
        WITH_GBUFFER.fetch_add(1, Relaxed);
        WITH_GBUFFER_EVER.fetch_add(1, Relaxed);
        GBUFFER_COUNTS[usize::from(g.count >= 6)].fetch_add(1, Relaxed);
    }
    let mut set = Set { size: render, roughness: 0.5, far_hit: FAR_HIT, smooth: smooth(), ..Default::default() };
    if let Some(c) = camera {
        flags |= HAS_CAMERA;
        (set.tan, set.right, set.up, set.forward) = (c.tan_half, c.right, c.up, c.forward);
        WITH_CAMERA.fetch_add(1, Relaxed);
    }
    let half = pass.half.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // The frame count moves at the title's frame waits, which fall between
    // its reflection resolve and its upscale: the resolve of this picture
    // was counted in this frame or the one before (the snapshot read here
    // is the last one recorded before this, in the lists' order).
    let lag = frame.saturating_sub(HITS_TAKEN.load(Relaxed));
    HIT_LAG[lag.min(2) as usize].fetch_add(1, Relaxed);
    let hits = camera.is_some() && hits_wanted() && lag <= 1;
    if hits && let Some((size, half)) = half {
        flags |= HAS_HIT;
        set.half = size;
        reads.push((4, half, DXGI_FORMAT_R16_FLOAT.0 as u32));
        WITH_HITS.fetch_add(1, Relaxed);
    }
    let glass = pass.glass.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if glass_weight() > 0.0
        && frame.saturating_sub(GLASS_TAKEN.load(Relaxed)) <= 1
        && let Some((_, glass)) = glass
    {
        flags |= HAS_GLASS;
        set.glass = glass_weight();
        reads.push((5, glass, DXGI_FORMAT_R8_UNORM.0 as u32));
        WITH_GLASS.fetch_add(1, Relaxed);
    }
    set.flags = flags;
    let (base, table) = pass.group();
    let given: Vec<(u32, &ID3D12Resource, u32)> = reads.iter().map(|(r, t, f)| (*r, t, *f)).collect();
    srvs(device, base, pass.step, &given);
    let rgba16 = DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32;
    let writes = [
        (0, &ours.normals, rgba16),
        (1, &ours.diffuse, rgba16),
        (2, &ours.specular, rgba16),
        (3, &ours.hit, DXGI_FORMAT_R16_FLOAT.0 as u32),
    ];
    uavs(device, base, pass.step, &writes);
    let barriers = writes.map(|(_, t, _)| crate::barriers::written_by_compute(t));
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's guides");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS Ray Reconstruction (ours): the guides written".to_owned());
    record(list, pass, pipeline, table, &set, render, [&barriers.map(|b| b[0]), &barriers.map(|b| b[1])]);
    for (_, t, _) in &reads {
        list.keep(t);
    }
    for (_, t, _) in &writes {
        list.keep(*t);
    }
    state.after_foreign(list);
    GUIDE_PASSES.fetch_add(1, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    note_progress();
    let matrices = camera.map(|c| {
        let mut m = [0.0f32; 32];
        for (i, v) in c.world_to_view.iter().flatten().chain(c.view_to_clip.iter().flatten()).enumerate() {
            m[i] = *v;
        }
        m
    });
    let hit = hits.then(|| ours.hit.clone());
    Some(Guides { normals: ours.normals, diffuse: ours.diffuse, specular: ours.specular, hit, matrices })
}

/// After an evaluation into `output` (the host texture of the title's
/// output, in the unordered access layout): with `LARP_DLSS_RR_SHOW`, the
/// guide it asks for now written over it. `color`: the colour the title gave
/// the evaluation (the host texture, in a layout shaders read), for the
/// `input` show.
pub(crate) fn show_over(
    list: &HostList,
    state: &mut crate::draw::State,
    output: &ID3D12Resource,
    color: Option<&ID3D12Resource>,
    render: [u32; 2],
    upscale: [u32; 2],
) {
    let Some(show) = show() else { return };
    let seconds = FIRST_GUIDES.get().map_or(0.0, |t| t.elapsed().as_secs_f32());
    let guide = showing(show, seconds);
    if guide == 0 {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let Some(pass) = pass(device) else { return };
    let Some(pipeline) = pass.pipeline(device, Kernel::Show) else { return };
    let Some(ours) = pass.guides.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|g| g.size == render) else { return };
    let (own, _) = format_of(output);
    let format = read_format(own, 0, false);
    // The glass tint reads the picture too.
    if !writable(device, format, guide == 6) {
        return;
    }
    let glass = pass.glass.lock().unwrap_or_else(|e| e.into_inner()).clone().map(|(_, g)| g);
    // The colour and the tone passes' state (the mean this frame took), for
    // the input show alone.
    let input = guide == SHOW_INPUT;
    let color = color.filter(|c| input && flat(c)).map(|c| (c, read_format(format_of(c).0, 0, false)));
    let tone = TONE_SHOWN.load(Relaxed);
    let tone_state = pass.tone_state.lock().unwrap_or_else(|e| e.into_inner()).clone().map(|(t, _)| t).filter(|_| input && tone <= 1);
    let (base, table) = pass.group();
    let rgba16 = DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32;
    srvs(
        device,
        base,
        pass.step,
        &[(0, &ours.normals, rgba16), (1, &ours.diffuse, rgba16), (2, &ours.specular, rgba16), (3, &ours.hit, DXGI_FORMAT_R16_FLOAT.0 as u32)]
            .into_iter()
            .chain(glass.as_ref().map(|g| (4, g, DXGI_FORMAT_R8_UNORM.0 as u32)))
            .chain(color.map(|(c, format)| (5, c, format)))
            .chain(tone_state.as_ref().map(|t| (6, t, DXGI_FORMAT_R32_UINT.0 as u32)))
            .collect::<Vec<_>>(),
    );
    uavs(device, base, pass.step, &[(0, output, format)]);
    let flags = if tone == 1 { TONE_ODD } else { 0 };
    let set = Set { size: render, show: guide, flags, out_width: upscale[0], out_height: upscale[1], ..Default::default() };
    let [before, after] = crate::barriers::unordered_around(output);
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's guide shown");
    record(list, pass, pipeline, table, &set, upscale, [&[before], &[after]]);
    list.keep(&ours.normals);
    list.keep(&ours.diffuse);
    list.keep(&ours.specular);
    list.keep(&ours.hit);
    if let Some(g) = &glass {
        list.keep(g);
    }
    if let Some((c, _)) = color {
        list.keep(c);
    }
    if let Some(t) = &tone_state {
        list.keep(t);
    }
    state.after_foreign(list);
    SHOWN.fetch_add(1, Relaxed);
}

/// What [`tone_in`] recorded before an evaluation: the colour to give it
/// (none: the title's, the scene measured alone), the output to give it
/// (none: the title's), and what [`tone_out`] takes after it (the output
/// given its range back where [`Set`]'s flags have `TONE_APPLY`).
pub(crate) struct Toned {
    pub(crate) colour: Option<ID3D12Resource>,
    pub(crate) output: Option<ID3D12Resource>,
    state: ID3D12Resource,
    /// The output's format as the second pass writes it.
    format: u32,
    /// [`Set`] as the first pass had it (the parity, a reset, the first use).
    set: Set,
}

/// What the colour pass would have done was left out (`what`, the switch
/// it was for), why, once for each.
fn colour_off(what: &str, why: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let key = format!("{what}: {why}");
    if !said.contains(&key) {
        tracing::warn!("DLSS Ray Reconstruction: the colour is given without {key} (said once)");
        said.push(key);
    }
}

/// [`colour_off`] for `LARP_DLSS_RR_TONE`, and for the pass as a whole.
const TONE_WHAT: &str = "the range that ends at 1 (LARP_DLSS_RR_TONE)";
/// [`colour_off`] for `LARP_DLSS_RR_GAPS`.
const GAPS_WHAT: &str = "the gaps held to what is nearer (LARP_DLSS_RR_GAPS)";
/// Both, where the colour pass itself was left out.
const COLOUR_WHAT: &str = "the colour pass (LARP_DLSS_RR_TONE, LARP_DLSS_RR_GAPS)";

/// Before an evaluation of Ray Reconstruction with `color` and `output` (the
/// host textures of the title's colour, in a layout shaders read, and of its
/// output, in the unordered access layout): with `LARP_DLSS_RR_GAPS`, the
/// pixels seen through gaps held to the light of what is nearer (module
/// comment, Gaps in foliage; `depth`: the host texture of the title's depth,
/// in a layout shaders read, `depth_inverted` as the title gives it), and
/// with `LARP_DLSS_RR_TONE` the colour in the range that ends at 1 (The
/// colour's range), into a texture of ours; and the scene's mean measured
/// (with the `input` show too, which reads it). With the colour before
/// transparency asked for (`LARP_DLSS_RR_TRANSPARENCY=1`), which would want
/// the same range and the same gaps held, both are left out. None: nothing
/// recorded, the evaluation as without the switches; a pass that cannot be
/// made, a texture that cannot, an output no shader can write are said once
/// and leave it so.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tone_in(
    list: &HostList,
    state: &mut crate::draw::State,
    color: &ID3D12Resource,
    output: &ID3D12Resource,
    depth: Option<&ID3D12Resource>,
    depth_inverted: bool,
    render: [u32; 2],
    upscale: [u32; 2],
    reset: bool,
) -> Option<Toned> {
    // By the switch, not by whether this evaluation found a copy (40-80 % of
    // them do): the colour handed over must not change its kind from one
    // frame to the next, or Ray Reconstruction's history mixes the two.
    let before = before_wanted();
    let measure = show().is_some_and(|s| s.guides.contains(&SHOW_INPUT));
    tone_in_with(list, state, color, output, depth, depth_inverted, render, upscale, reset, tone(), gaps(), false, before, measure, false)
}

/// Before an evaluation of super resolution (no Ray Reconstruction) with
/// `color`, `output` and `depth` as [`tone_in`] takes them: with `factor` the
/// colour in the range that ends at 1 with the white that many times the
/// scene's mean, the output given its range back by [`tone_out`]
/// (`crate::dlss`'s `LARP_DLSS_TONE`); the gaps held where [`super_gaps`]
/// asks and the lone bright pixels where [`super_sparks`] does. Nothing of
/// Ray Reconstruction's. None of the three: nothing recorded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tone_in_super(
    list: &HostList,
    state: &mut crate::draw::State,
    color: &ID3D12Resource,
    output: &ID3D12Resource,
    depth: Option<&ID3D12Resource>,
    depth_inverted: bool,
    render: [u32; 2],
    upscale: [u32; 2],
    reset: bool,
    factor: Option<f32>,
) -> Option<Toned> {
    let allow = super_gaps().then_some(GAP_ALLOW);
    let sparks = super_sparks().is_some();
    let factor = super_lift().map(|l| l[1]).or(factor);
    if factor.is_none() && allow.is_none() && !sparks {
        return None;
    }
    tone_in_with(list, state, color, output, depth, depth_inverted, render, upscale, reset, factor, allow, sparks, false, false, true)
}

/// `LARP_DLSS_LIFT=<gain>[:<knee>]` (read once; off by default): super resolution given the dark
/// parts of the picture `gain` times brighter (1..64), its output given them back exactly; the
/// knee is this many times the scene's mean (4 by default): well above it nothing changes.
///
/// Why (12-23): the title asks for the upscaler's own exposure, one for the whole frame. On a dark
/// road the lamps set it, and model K smears the asphalt in motion, which Ray Reconstruction keeps.
/// The range that ends at 1 (`LARP_DLSS_TONE=0.12`) brought the asphalt back but broke the lamps:
/// its inverse makes the errors of bright pixels larger. This curve's inverse never does.
fn super_lift() -> Option<[f32; 2]> {
    static LIFT: OnceLock<Option<[f32; 2]>> = OnceLock::new();
    *LIFT.get_or_init(|| parse_lift(std::env::var("LARP_DLSS_LIFT").ok().as_deref()))
}

fn parse_lift(v: Option<&str>) -> Option<[f32; 2]> {
    let v = v?.trim();
    let (gain, knee) = v.split_once(':').unwrap_or((v, "4"));
    let number = |s: &str| s.trim().parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0);
    let (gain, knee) = (number(gain)?, number(knee)?);
    (gain > 1.0).then_some([gain.min(64.0), knee.clamp(1.0 / 64.0, 4096.0)])
}

/// [`tone_in`] with its switches given: `factor` the white over the mean
/// (none: no range), `allow` the gaps' bound (none: no gaps held), `sparks`
/// whether lone bright pixels are held, `before`
/// whether the colour before transparency is asked for, `measure` whether
/// the scene's mean is measured without either.
#[allow(clippy::too_many_arguments)]
fn tone_in_with(
    list: &HostList,
    state: &mut crate::draw::State,
    color: &ID3D12Resource,
    output: &ID3D12Resource,
    depth: Option<&ID3D12Resource>,
    depth_inverted: bool,
    render: [u32; 2],
    upscale: [u32; 2],
    reset: bool,
    factor: Option<f32>,
    allow: Option<f32>,
    sparks: bool,
    before: bool,
    measure: bool,
    lifted: bool,
) -> Option<Toned> {
    let mut apply = factor.is_some();
    if apply && before {
        colour_off(TONE_WHAT, "the colour before transparency is asked for (LARP_DLSS_RR_TRANSPARENCY=1)");
        apply = false;
    }
    // The depth as shaders read it, where it covers the render size.
    let depth = match (allow.or(sparks.then_some(GAP_ALLOW)), depth) {
        (None, _) => None,
        // The copy before transparency keeps the gaps' light: a held pixel
        // would differ from it as a transparency does (Gaps in foliage).
        (Some(_), _) if before => {
            colour_off(GAPS_WHAT, "the colour before transparency is asked for (LARP_DLSS_RR_TRANSPARENCY=1)");
            None
        }
        (Some(_), Some(d)) if flat(d) && format_of(d).1[0] >= render[0] && format_of(d).1[1] >= render[1] => Some(d),
        (Some(_), _) => {
            colour_off(GAPS_WHAT, "the depth is missing, no 2D texture or smaller than the render size");
            None
        }
    };
    // Either hold reads the depth, and without it neither is taken.
    let mut hold = depth.is_some();
    if !apply && !hold && !measure {
        return None;
    }
    let host = crate::host::host()?;
    let device = &host.device;
    let pass = pass(device)?;
    let pipelines = [Kernel::ToneIn, Kernel::ToneOut, Kernel::ToneOutOwn]
        .map(|k| pass.pipeline_or(device, k, |e| colour_off(COLOUR_WHAT, &format!("its program could not be made ({e})"))));
    let [Some(first), Some(_), Some(_)] = pipelines else { return None };
    if !flat(color) || !flat(output) {
        colour_off(COLOUR_WHAT, "the colour or the output is no 2D texture");
        return None;
    }
    let (colour_own, colour_size) = format_of(color);
    let colour_format = read_format(colour_own, 0, false);
    let (output_own, output_size) = format_of(output);
    let format = read_format(output_own, 0, false);
    // In place where the output holds half floats or more and shaders load
    // and store it; else through a texture of ours (the compressed range in
    // fewer bits would lose the brightest lights' range).
    let in_place = matches!(format, 2 | 10) && writable(device, format, true);
    if apply && !in_place && !writable(device, format, false) {
        colour_off(TONE_WHAT, &format!("no shader can write the output's format {format}"));
        apply = false;
        if !hold && !measure {
            return None;
        }
    }
    let compressed = if apply || hold {
        Pass::tone_texture(&pass.tone_colour, device, colour_size)
            .map_err(|e| colour_off(COLOUR_WHAT, &format!("no texture for the colour ({}x{}: {e})", colour_size[0], colour_size[1])))
            .ok()
    } else {
        None
    };
    let own_output = if apply && compressed.is_some() && !in_place {
        Pass::tone_texture(&pass.tone_output, device, output_size)
            .map_err(|e| colour_off(TONE_WHAT, &format!("no texture for the output ({}x{}: {e})", output_size[0], output_size[1])))
            .ok()
    } else {
        None
    };
    let apply = apply && compressed.is_some() && (in_place || own_output.is_some());
    hold = hold && compressed.is_some();
    if !apply && !hold && !measure {
        return None;
    }
    let (tone_state, fresh) =
        pass.tone_state(device).map_err(|e| colour_off(COLOUR_WHAT, &format!("no texture for its state ({e})"))).ok()?;
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                white_over_mean = factor,
                dark_lift = lifted.then(super_lift).flatten().map(|l| l[0]),
                log_range = lifted && super_log(),
                applied = apply,
                gaps_bound_over_nearer = allow,
                gaps_held = hold && allow.is_some(),
                sparks_held = hold && sparks,
                depth_inverted,
                colour_format,
                colour_size = format_args!("{}x{}", colour_size[0], colour_size[1]),
                output_format = format,
                output_size = format_args!("{}x{}", output_size[0], output_size[1]),
                output_in_place = in_place,
                "DLSS Ray Reconstruction: the colour pass (LARP_DLSS_RR_GAPS: pixels seen through gaps held to the light \
                 of what is nearer; LARP_DLSS_RR_TONE: the colour in a range that ends at 1, the output given its range \
                 back; the scene's mean measured for it and for the input show)"
            );
        }
    }
    let parity = TONE_PARITY.load(Relaxed) & 1;
    let mut flags = if parity == 1 { TONE_ODD } else { 0 };
    if reset {
        flags |= TONE_RESET;
    }
    if fresh {
        flags |= TONE_FRESH;
    }
    if apply {
        flags |= TONE_APPLY;
    }
    if hold && allow.is_some() {
        flags |= GAP_APPLY;
    }
    if hold && sparks {
        flags |= SPARK_APPLY;
    }
    if apply || measure {
        flags |= TONE_MEASURE;
    }
    if depth_inverted {
        flags |= DEPTH_INVERTED;
    }
    // Super resolution only (`rr` has its own range): it is what `sparks` and the lift come through.
    let lift = if apply && lifted { super_lift() } else { None };
    if lift.is_some() {
        flags |= TONE_LIFT;
    } else if apply && lifted && super_log() {
        flags |= TONE_LOG;
    }
    let set = Set {
        size: render,
        flags,
        tone: factor.unwrap_or(TONE_WHITE),
        glass: lift.map_or(0.0, |l| l[0]),
        out_width: upscale[0],
        out_height: upscale[1],
        ..Default::default()
    };
    let (base, table) = pass.group();
    let rgba16 = DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32;
    let r32 = DXGI_FORMAT_R32_UINT.0 as u32;
    let mut reads = vec![(0, color, colour_format)];
    if let Some(d) = depth.filter(|_| hold) {
        reads.push((1, d, read_format(format_of(d).0, 0, false)));
    }
    srvs(device, base, pass.step, &reads);
    let compressed = compressed.filter(|_| apply || hold);
    let writes: Vec<(u32, &ID3D12Resource, u32)> =
        compressed.iter().map(|c| (0, c, rgba16)).chain(std::iter::once((1, &tone_state, r32))).collect();
    uavs(device, base, pass.step, &writes);
    let barriers: Vec<[crate::barriers::Texture; 2]> = writes.iter().map(|(_, t, _)| crate::barriers::written_by_compute(t)).collect();
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's colour pass");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS Ray Reconstruction (ours): the colour for it (gaps, range), the scene measured".to_owned());
    let there: Vec<_> = barriers.iter().map(|b| b[0]).collect();
    let back: Vec<_> = barriers.iter().map(|b| b[1]).collect();
    record(list, pass, first, table, &set, render, [&there, &back]);
    // The evaluation writes our output through unordered access.
    if let Some(o) = own_output.as_ref().filter(|_| apply) {
        crate::barriers::record_textures(&list.list, &[crate::barriers::written_by_compute(o)[0]]);
        list.keep(o);
    }
    list.keep(color);
    if let Some(d) = depth.filter(|_| hold) {
        list.keep(d);
    }
    list.keep(&tone_state);
    if let Some(c) = &compressed {
        list.keep(c);
    }
    state.after_foreign(list);
    if apply {
        TONED.fetch_add(1, Relaxed);
    }
    if hold {
        GAPS_HELD.fetch_add(1, Relaxed);
    }
    if !apply && !hold {
        TONE_MEASURED.fetch_add(1, Relaxed);
    }
    Some(Toned { colour: compressed, output: own_output.filter(|_| apply), state: tone_state, format, set })
}

/// After the evaluation [`tone_in`] recorded for (`evaluated`: it
/// succeeded): the output given its range back (`output`: the host texture
/// of the title's, in the unordered access layout), and the next frame's
/// mean of the scene. Recorded whatever the evaluation did, for the state's
/// turn and our output's layout; nothing where neither was asked for (the
/// gaps alone).
pub(crate) fn tone_out(list: &HostList, state: &mut crate::draw::State, toned: &Toned, output: &ID3D12Resource, upscale: [u32; 2], evaluated: bool) {
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let Some(pass) = pass(device) else { return };
    if toned.set.flags & (TONE_APPLY | TONE_MEASURE) == 0 {
        return;
    }
    let kernel = if toned.output.is_some() { Kernel::ToneOutOwn } else { Kernel::ToneOut };
    // Made by `tone_in`, which returns nothing without it.
    let Some(pipeline) = pass.pipeline_or(device, kernel, |e| colour_off(COLOUR_WHAT, &format!("its program could not be made ({e})")))
    else {
        return;
    };
    let apply = evaluated && toned.set.flags & TONE_APPLY != 0;
    let mut set = toned.set;
    if !apply {
        set.flags &= !TONE_APPLY;
    }
    if let Some(o) = &toned.output {
        // Back from the evaluation's writes, for the pass to read.
        crate::barriers::record_textures(&list.list, &[crate::barriers::written_by_compute(o)[1]]);
    }
    let (base, table) = pass.group();
    let reads: Vec<(u32, &ID3D12Resource, u32)> =
        toned.output.iter().filter(|_| apply).map(|o| (0, o, DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32)).collect();
    srvs(device, base, pass.step, &reads);
    let mut writes: Vec<(u32, &ID3D12Resource, u32)> = vec![(1, &toned.state, DXGI_FORMAT_R32_UINT.0 as u32)];
    if apply {
        writes.push((0, output, toned.format));
    }
    uavs(device, base, pass.step, &writes);
    let [state_there, state_back] = crate::barriers::written_by_compute(&toned.state);
    let [output_before, output_after] = crate::barriers::unordered_around(output);
    let (there, back): (Vec<_>, Vec<_>) =
        if apply { (vec![state_there, output_before], vec![state_back, output_after]) } else { (vec![state_there], vec![state_back]) };
    crate::cardzones::own(list, "layer: DLSS Ray Reconstruction's output given its range");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS Ray Reconstruction (ours): the output given its range back, the next mean".to_owned());
    // One group alone takes the mean in where nothing is written.
    record(list, pass, pipeline, table, &set, if apply { upscale } else { [1, 1] }, [&there, &back]);
    list.keep(&toned.state);
    if let Some(o) = &toned.output {
        list.keep(o);
    }
    state.after_foreign(list);
    let parity = u32::from(set.flags & TONE_ODD != 0);
    TONE_SHOWN.store(parity, Relaxed);
    TONE_PARITY.store(parity ^ 1, Relaxed);
}

/// Whether shaders on the host can store to `format` through a typed
/// unordered access view (`load`: and load from it).
fn writable(device: &ID3D12Device, format: u32, load: bool) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT(format as i32), ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
        && (!load || support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 != 0)
}

/// For the settings menu, after "DLSS Ray Reconstruction answers.": what of
/// the title's it takes.
pub(crate) fn status() -> String {
    let mut said = Vec::new();
    match HELD.get() {
        Some(held) => said.push(format!("Title denoisers off: {}.", held.join(", "))),
        None => said.push("Title denoisers kept (they are held off only when it answers at the start).".to_owned()),
    }
    if LAST_GUIDES.load(Relaxed) != 0 && WITH_GBUFFER_EVER.load(Relaxed) == 0 {
        said.push("No G-buffer seen: stand-in guides.".to_owned());
    }
    if glass_weight() > 0.0 {
        said.push(format!("Glass guides blended {:.0}% towards the glass.", glass_weight() * 100.0));
    }
    if let Some(k) = gaps() {
        if k == GAP_ALLOW {
            said.push("Light seen through gaps in foliage held to the leaves'.".to_owned());
        } else {
            said.push(format!("Light seen through gaps in foliage held to {k} times the leaves'."));
        }
    }
    if let Some(k) = tone() {
        said.push(format!("Colour given in a range that ends at 1 (white {k} times the scene's mean)."));
    }
    said.join(" ")
}

/// For the settings menu while another upscaler answers: the title's
/// denoisers held off at the start stay so until the next start.
pub(crate) fn status_elsewhere() -> String {
    match HELD.get() {
        Some(held) => format!("The title's {} denoisers stay off until the next start.", held.join(", ")),
        None => String::new(),
    }
}

/// Guide passes that had the G-buffer, since the start.
static WITH_GBUFFER_EVER: AtomicU64 = AtomicU64::new(0);

// The colour before transparency (`DLSSD.ColorBeforeTransparency`, with
// the upscaler's colour as `DLSSD.ColorAfterTransparency`), after
// rickestrickster/larp's `dlssrr.rs` (GPL; its `snapshot_before_transparency`):
// what glass, particles and other forward draws add over the lit opaque
// scene is told apart, so Ray Reconstruction does not take them into the
// history of the surfaces behind (ghosting and smears in motion). Taken by
// a copy of the title's colour target at the first draw after an
// evaluation that sets a single target with the G-buffer's depth (the
// title's forward and transparent passes; its deferred programs set six
// and its lighting is compute). Bound only where the copy's texture is the
// one the upscaler is given as its colour. Off by default
// (`LARP_DLSS_RR_TRANSPARENCY=1` on): in rrbt50 (12-10) 40-80 % of the
// evaluations found a copy, and the copy is not tied to the evaluation's
// own frame (the recording threads can take the next frame's first); it
// wants a frame match before it is on.

/// The G-buffer's depth (the title's resource) of its main set of six.
static GBUFFER_DEPTH: AtomicUsize = AtomicUsize::new(0);
/// Set at each evaluation: the next single-target draw with the G-buffer's
/// depth is copied.
static BEFORE_ARMED: AtomicBool = AtomicBool::new(false);
/// The last copy: the host texture it was taken from (raw) and ours.
static BEFORE_TAKEN: Mutex<Option<(usize, ID3D12Resource)>> = Mutex::new(None);
/// Our textures (two, taken in turn), by the size and format they were made for.
static BEFORE_POOL: Mutex<Option<(u64, u32, i32, [ID3D12Resource; 2])>> = Mutex::new(None);
static BEFORE_NEXT: AtomicUsize = AtomicUsize::new(0);
/// Copies taken, bound at an evaluation, and evaluations without one (or
/// with one of another texture).
static BEFORE_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn before_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| var("LARP_DLSS_RR_TRANSPARENCY").and_then(|v| parse_switch(&v)).unwrap_or(false))
}

/// Whether a draw setting a single target with a depth should be offered
/// to [`before_transparency`] (one load; true only while Ray
/// Reconstruction evaluates).
#[inline]
pub(crate) fn taking_before_transparency() -> bool {
    BEFORE_ARMED.load(Relaxed)
}

/// The title set `color` (its resource) as its only target with `depth`:
/// the first such set with the G-buffer's depth after an evaluation is
/// copied into a texture of ours, recorded here in `list`.
pub(crate) fn before_transparency(list: &HostList, color: usize, depth: usize) {
    use windows::core::Interface;
    if depth != GBUFFER_DEPTH.load(Relaxed) {
        return;
    }
    let Some(texture) = crate::resource::host_resource(color as This) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    let format = match desc.Format {
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
        _ => return,
    };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.MipLevels != 1
        || desc.SampleDesc.Count != 1
    {
        return;
    }
    let Some(host_texture) = crate::resource::host_copy(color as This) else { return };
    let Some(layout) = list
        .stated_layout(&host_texture)
        .or_else(|| list.layout_of_now(&host_texture, 0))
        .filter(|&l| l != crate::barriers::LAYOUT_UNDEFINED)
    else {
        return;
    };
    // One copy for each evaluation.
    if !BEFORE_ARMED.swap(false, Relaxed) {
        return;
    }
    let Some(device) = crate::host::host().map(|h| &h.device) else { return };
    let snap = {
        let mut pool = BEFORE_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.as_ref().is_none_or(|p| (p.0, p.1, p.2) != (desc.Width, desc.Height, format.0)) {
            let size = [desc.Width as u32, desc.Height];
            let made = (|| Some([0, 1].map(|_| copy_texture(device, size, format)).into_iter().collect::<Option<Vec<_>>>()?))();
            let Some(made) = made.and_then(|v| <[ID3D12Resource; 2]>::try_from(v).ok()) else { return };
            *pool = Some((desc.Width, desc.Height, format.0, made));
        }
        let at = BEFORE_NEXT.fetch_add(1, Relaxed) % 2;
        pool.as_ref().map(|p| p.3[at].clone())
    };
    let Some(snap) = snap else { return };
    let [to, back] = crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    let [into, out] = crate::barriers::copied_into(&snap);
    crate::barriers::record_textures(&list.list, &[to, into]);
    // SAFETY: an open list; the source in a copy-source layout, ours a copy's
    // destination; same size, one level, formats of one family.
    unsafe { list.list.CopyResource(&snap, texture) };
    crate::barriers::record_textures(&list.list, &[back, out]);
    list.keep(&snap);
    list.hold(Box::new(host_texture));
    *BEFORE_TAKEN.lock().unwrap_or_else(|e| e.into_inner()) = Some((texture.as_raw() as usize, snap));
    if BEFORE_COUNTS[0].fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = desc.Format.0,
            "DLSS Ray Reconstruction: the colour before transparency taken (the first draw with one target and \
             the G-buffer's depth after an evaluation)"
        );
    }
}

/// At an evaluation with `color` (the host texture, raw) as its colour:
/// the copy taken before transparency if it is of that texture. Arms the
/// next copy.
pub(crate) fn before_transparency_for(color: *mut core::ffi::c_void) -> Option<ID3D12Resource> {
    if !before_wanted() {
        return None;
    }
    BEFORE_ARMED.store(true, Relaxed);
    let taken = BEFORE_TAKEN.lock().unwrap_or_else(|e| e.into_inner()).take();
    match taken {
        Some((source, snap)) if source == color as usize => {
            if BEFORE_COUNTS[1].fetch_add(1, Relaxed) == 0 {
                tracing::info!("DLSS Ray Reconstruction: the colour before transparency given (DLSSD.ColorBeforeTransparency)");
            }
            Some(snap)
        }
        other => {
            if BEFORE_COUNTS[2].fetch_add(1, Relaxed) == 0 {
                tracing::info!(
                    copied_from_another = other.is_some(),
                    "DLSS Ray Reconstruction: an evaluation without the colour before transparency (said once; counted)"
                );
            }
            None
        }
    }
}

/// A one-channel texture of `size` holding `value` (0..1) everywhere, filled by a copy recorded in
/// `list` the first time (`LARP_DLSS_BIAS_TEST`: what a mask can do at most, before one is made).
pub(crate) fn even_mask(list: &HostList, size: [u32; 2], value: f32) -> Option<ID3D12Resource> {
    static MADE: Mutex<Option<([u32; 2], ID3D12Resource)>> = Mutex::new(None);
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, t)) = made.as_ref()
        && *s == size
    {
        return Some(t.clone());
    }
    let host = crate::host::host()?;
    let pitch = size[0].max(1).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    let bytes = pitch as usize * size[1].max(1) as usize;
    let (from, at) = host.card_mapped_buffer(crate::hostmem::Pool::Diagnostics, bytes as u64)?;
    // SAFETY: a mapping of at least `bytes`, written once before any list reads it.
    unsafe { std::ptr::write_bytes(at.cast::<u8>(), (value.clamp(0.0, 1.0) * 255.0).round() as u8, bytes) };
    let texture = copy_texture(&host.device, size, DXGI_FORMAT_R8_UNORM)?;
    let [into, out] = crate::barriers::copied_into(&texture);
    crate::barriers::record_textures(&list.list, &[into]);
    let to = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(&texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let source = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(&from) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8_UNORM,
                    Width: size[0].max(1),
                    Height: size[1].max(1),
                    Depth: 1,
                    RowPitch: pitch,
                },
            },
        },
    };
    // SAFETY: an open list; both objects are held by the list.
    unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &source, None) };
    crate::barriers::record_textures(&list.list, &[out]);
    list.keep(&from);
    list.keep(&texture);
    tracing::info!(value, size = format_args!("{}x{}", size[0], size[1]), "DLSS: an even bias mask for a test (LARP_DLSS_BIAS_TEST)");
    *made = Some((size, texture.clone()));
    Some(texture)
}

fn copy_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture, in the common layout.
    let result = unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    match (result, made) {
        (Ok(()), Some(t)) => {
            crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &t);
            Some(t)
        }
        (result, _) => {
            tracing::warn!("DLSS Ray Reconstruction: no texture for the colour before transparency ({result:?})");
            None
        }
    }
}

/// The report's line (diagnostics builds), once guides were made.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if LAST_GUIDES.load(Relaxed) == 0 {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    tracing::debug!(
        "  DLSS Ray Reconstruction per frame: {:.2} guide passes, {:.2} with the G-buffer, {:.2} with hit distances, \
         {:.2} with the camera; {:.2} hit distance passes, {:.2} resolves without their views; {:.2} guides shown{}",
        per(&GUIDE_PASSES),
        per(&WITH_GBUFFER),
        per(&WITH_HITS),
        per(&WITH_CAMERA),
        per(&HIT_PASSES),
        per(&HIT_MISSED),
        per(&SHOWN),
        GIVEN_UP.get().map_or(String::new(), |why| format!("; given up: {why}")),
    );
}

/// Without diagnostics (no report): a line every 10 s of how the guides
/// stood in that time.
#[cfg(not(feature = "diagnostics"))]
fn note_progress() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            Some(t) if now.duration_since(t).as_secs() < 10 => return,
            _ => *last = Some(now),
        }
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed);
    tracing::info!(
        guide_passes = take(&GUIDE_PASSES),
        with_gbuffer = take(&WITH_GBUFFER),
        gbuffer_sets_small_main = ?GBUFFER_COUNTS.each_ref().map(take),
        gbuffer_missed_none_stale_size = ?GBUFFER_MISSED.each_ref().map(take),
        gbuffer_missed_last_lag_size_count = ?GBUFFER_MISSED_LAST.lock().unwrap_or_else(|e| e.into_inner()).take(),
        with_hits = take(&WITH_HITS),
        with_camera = take(&WITH_CAMERA),
        hit_passes = take(&HIT_PASSES),
        resolves_without_views = take(&HIT_MISSED),
        shown = take(&SHOWN),
        hit_lag = ?HIT_LAG.each_ref().map(take),
        glass_passes = take(&GLASS_PASSES),
        with_glass = take(&WITH_GLASS),
        before_transparency_taken_given_missed = ?BEFORE_COUNTS.each_ref().map(take),
        toned = take(&TONED),
        tone_measured_alone = take(&TONE_MEASURED),
        gaps_held = take(&GAPS_HELD),
        pre_exposure_least_most = ?PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner()).take(),
        "DLSS Ray Reconstruction: since the last such line"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gbuffer_render_size_packed() {
        assert_eq!(packed([1712, 960]), 1712u64 << 32 | 960);
        assert_ne!(packed([1728, 960]), packed([1712, 960]));
    }

    #[test]
    fn rr_preset_newest_by_default() {
        assert_eq!(preset_or(None, false), 6, "F, the newest model");
        assert_eq!(preset_or(None, true), 0, "NVIDIA's pick when the DLL refuses F");
        assert_eq!(preset_or(Some(4), false), 4, "D set by hand");
        assert_eq!(preset_or(Some(0), false), 0, "NVIDIA's pick set by hand");
        assert_eq!(parse_preset("f"), 6);
    }

    use super::*;

    #[test]
    fn cards() {
        assert!(rtx40_or_later("NVIDIA GeForce RTX 5080"));
        assert!(rtx40_or_later("NVIDIA GeForce RTX 4060 Laptop GPU"));
        assert!(rtx40_or_later("NVIDIA RTX 4000 Ada Generation"));
        assert!(!rtx40_or_later("NVIDIA GeForce RTX 3090"));
        assert!(!rtx40_or_later("NVIDIA GeForce RTX 2080 Ti"));
        assert!(!rtx40_or_later("AMD Radeon RX 7900 XTX"));
        assert!(!rtx40_or_later("NVIDIA RTX A6000"));
    }

    #[test]
    fn raw_switches() {
        let none = |_: &str| None;
        assert_eq!(raw_from(None, none), [false; 4]);
        assert_eq!(raw_from(Some("all"), none), [true; 4]);
        assert_eq!(raw_from(Some("none"), none), [false; 4]);
        assert_eq!(raw_from(Some("gi, glass"), none), [false, true, true, false]);
        let one = |name: &str| (name == "reflections").then(|| "0".to_owned());
        assert_eq!(raw_from(Some("all"), one), [false, true, true, true]);
        // Every hold parses as `LARP_SHADER_CONSTANT_OF` takes it.
        for r in &RAW {
            let parsed = larp_shader::emit::parse_program_constants(&format!("{}:{}", r.program, r.hold));
            assert_eq!(parsed.len(), 1, "{}", r.name);
        }
    }

    #[test]
    fn presets_and_show() {
        assert_eq!(parse_preset("D"), 4);
        assert_eq!(parse_preset("f"), 6);
        assert_eq!(parse_preset("5"), 5);
        assert_eq!(parse_preset("?"), 0);
        let s = parse_show("albedo,normals,hit@60/4").unwrap();
        assert_eq!(s.guides, vec![1, 2, 5]);
        assert_eq!(showing(&s, 10.0), 0);
        assert_eq!(showing(&s, 61.0), 1);
        assert_eq!(showing(&s, 65.0), 2);
        assert_eq!(showing(&s, 69.0), 5);
        assert_eq!(showing(&s, 73.0), 0);
        assert_eq!(parse_show("specular").unwrap().timed, None);
        assert!(parse_show("nothing").is_none());
        assert_eq!(parse_show("glass").unwrap().guides, vec![6]);
        assert_eq!(parse_show("material").unwrap().guides, vec![SHOW_MATERIAL]);
        assert_eq!(parse_show("facing").unwrap().guides, vec![SHOW_FACING]);
        assert!(SHOW.contains("show == 8u") && GUIDE.contains("(flags & KEEP_FACING) != 0u ? nov : 1.0"));
    }

    // The title's G-buffer arithmetic, with the literals of its programs'
    // code (module comment, Materials), against what the guides' shader does.

    /// A normal's word as the deferred programs export it
    /// (`PS_DeferredTextured_c5fd36bb` 0x1350..0x13ac: each octahedral half
    /// rounded down of `2047.5 e + 2047.5`, the second, y's, shifted up 12).
    /// The projection before it is the usual octahedral one, not read there.
    fn word_of(n: [f32; 3]) -> u32 {
        let scale = f32::from_bits(0x44ff_f000);
        let l1 = n[0].abs() + n[1].abs() + n[2].abs();
        let mut e = [n[0] / l1, n[1] / l1];
        if n[2] < 0.0 {
            let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
            e = [(1.0 - e[1].abs()) * sign(e[0]), (1.0 - e[0].abs()) * sign(e[1])];
        }
        let half = |e: f32| ((scale * e + scale) as u32).min(0xfff);
        (half(e[1]) << 12) | half(e[0])
    }

    fn normalized(v: [f32; 3]) -> [f32; 3] {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        v.map(|c| c / l)
    }

    /// The title's readers' decode (`CS_GenerateMaterialMasks`
    /// 0x6b8..0x828; the axes by `TL_PS_PBR_MATERIAL_STANDARD` 0x17c, 0x184
    /// and 0x81c..0x850: x the low half); `step` 0.5 is the guides' before
    /// 12-15.
    fn normal_of(word: u32, step: f32) -> [f32; 3] {
        let scale = f32::from_bits(0x3a00_0801);
        let half = |h: u32| (h as f32 + step) * scale - 1.0;
        let (x, y) = (half(word & 0xfff), half((word >> 12) & 0xfff));
        let z = 1.0 - x.abs() - y.abs();
        let t = (-z).clamp(0.0, 1.0);
        let fold = |v: f32| v + if v >= 0.0 { -t } else { t };
        normalized([fold(x), fold(y), z])
    }

    /// The guides' shader's fold of the same halves (`title_normal`);
    /// `low_first` false is the guides' before 12-15.
    fn shader_normal_of(word: u32, step: f32, low_first: bool) -> [f32; 3] {
        let half = |h: u32| (h as f32 + step) / 2047.5 - 1.0;
        let (low, high) = (half(word & 0xfff), half(word >> 12));
        let (x, y) = if low_first { (low, high) } else { (high, low) };
        let z = 1.0 - x.abs() - y.abs();
        let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
        normalized(if z < 0.0 { [(1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y), z] } else { [x, y, z] })
    }

    /// By the cross product: an arc cosine has no precision near 0.
    fn degrees_between(a: [f32; 3], b: [f32; 3]) -> f32 {
        let (a, b) = (a.map(f64::from), b.map(f64::from));
        let cross = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2]).sqrt().atan2(dot).to_degrees() as f32
    }

    /// The word's bytes as the second target's green, blue, alpha hold them,
    /// and back as the readers take them (`u32(255 x)`, rounded down).
    fn through_bytes(word: u32) -> u32 {
        let byte = |i: u32| (((word >> (8 * i)) & 0xff) as f32 / 255.0 * 255.0) as u32;
        byte(0) | (byte(1) << 8) | (byte(2) << 16)
    }

    /// The reflectance of a stored channel (0x770: `x * x * (2 - x * x)`).
    fn f0(stored: f32) -> f32 {
        stored * stored * (2.0 - stored * stored)
    }

    /// What the deferred programs store of one (0x1418..0x1488).
    fn stored(f0: f32) -> f32 {
        (1.0 - (1.0 - f0).sqrt()).sqrt()
    }

    /// The guides' shader's `material_f0`.
    fn f0_of(material: u32, third: [f32; 3]) -> [f32; 3] {
        let f = third.map(|c| {
            let x = 1.0 - c * c;
            1.0 - x * x
        });
        match reflectance_of(material) {
            Reflectance::Three => f,
            Reflectance::Red => [f[0]; 3],
            Reflectance::Share => [MATERIAL_6_F0 * (f[0] * MATERIAL_6_SHARE).clamp(0.0, 1.0).max(0.5); 3],
        }
    }

    #[test]
    fn tone_switch() {
        let parse_tone = |v, default_on| parse_factor(v, default_on, TONE_WHITE);
        assert_eq!(parse_tone(None, false), None);
        assert_eq!(parse_tone(None, true), Some(TONE_WHITE));
        assert_eq!(parse_tone(Some(""), true), Some(TONE_WHITE));
        assert_eq!(parse_tone(Some("0"), true), None);
        assert_eq!(parse_tone(Some("off"), true), None);
        assert_eq!(parse_tone(Some("1"), false), Some(TONE_WHITE), "1 is on, at the default");
        assert_eq!(parse_tone(Some("on"), false), Some(TONE_WHITE));
        assert_eq!(parse_tone(Some("1.0"), false), Some(1.0), "a factor of one");
        assert_eq!(parse_tone(Some(" 8 "), false), Some(8.0));
        assert_eq!(parse_tone(Some("0.5"), false), Some(0.5));
        assert_eq!(parse_tone(Some("-2"), true), None);
        assert_eq!(parse_tone(Some("1e9"), false), Some(4096.0));
        assert_eq!(parse_tone(Some("nonsense"), false), None);
        assert_eq!(parse_tone(Some("nonsense"), true), Some(TONE_WHITE));
        // The gaps' switch reads the same way, at its own bound.
        assert_eq!(parse_factor(Some("1"), false, GAP_ALLOW), Some(GAP_ALLOW));
        assert_eq!(parse_factor(Some("4"), false, GAP_ALLOW), Some(4.0));
        assert_eq!(parse_factor(Some("0"), true, GAP_ALLOW), None);
        assert_eq!(parse_factor(None, GAPS_DEFAULT_ON, GAP_ALLOW), GAPS_DEFAULT_ON.then_some(GAP_ALLOW));
    }

    /// A half float's rounding (11 significant bits), for what the passes'
    /// textures keep.
    fn half(v: f32) -> f32 {
        if v == 0.0 {
            return 0.0;
        }
        let e = v.abs().log2().floor().max(-14.0);
        let step = 2.0f32.powf(e - 10.0);
        (v / step).round() * step
    }

    /// The dark lift comes back exactly, lifts the dark by its gain, leaves the bright, and its
    /// inverse never makes a difference larger.
    #[test]
    fn dark_lift_comes_back() {
        let (knee, gain) = (0.04f32, 8.0f32);
        for e in -20..=16 {
            let c = [2f32.powi(e), 2f32.powi(e) * 0.5, 0.0];
            let t = lift_give(c, knee, gain);
            let back = lift_back(t, knee, gain);
            assert!((back[0] / c[0] - 1.0).abs() < 1e-3 && (back[1] / c[1] - 1.0).abs() < 1e-3, "{c:?} {back:?}");
            let near = lift_back([t[0] * 1.01, t[1] * 1.01, 0.0], knee, gain);
            assert!((near[0] - back[0]) / back[0] < 0.045, "1 % of the lifted range is at most {} of the colour at {c:?}", (near[0] - back[0]) / back[0]);
            assert!(near[0] - back[0] <= t[0] * 0.01 * 1.01);
        }
        assert!((lift_give([1e-4; 3], knee, gain)[0] / 1e-4 - gain).abs() < 0.05);
        assert!((lift_give([100.0; 3], knee, gain)[0] / 100.0 - 1.0).abs() < 0.01);
        assert_eq!(parse_lift(Some("8")), Some([8.0, 4.0]));
        assert_eq!(parse_lift(Some("8:2")), Some([8.0, 2.0]));
        for off in [None, Some(""), Some("0"), Some("1"), Some("x"), Some("8:0")] {
            assert_eq!(parse_lift(off), None);
        }
    }

    #[test]
    fn tone_range() {
        let white = 0.37;
        // Below 1 and back again; through half floats a pixel n times the
        // white comes back within (1 + n) parts in 2048 (a part in a thousand
        // at the white, 5 % at a hundred times it).
        for c in [[0.0, 0.0, 0.0], [1e-4, 2e-4, 5e-5], [0.01, 0.02, 0.03], [0.37, 0.2, 0.1], [3.0, 3.0, 3.0], [37.0, 20.0, 1.0]] {
            let t = tone_compress(c, white);
            assert!(t.iter().all(|v| (0.0..1.0).contains(v)), "{c:?}: {t:?}");
            let n = c[0].max(c[1]).max(c[2]) / white;
            for (back, tol) in [(tone_expand(t, white), 1e-5), (tone_expand(t.map(half), white), (1.0 + n) / 2048.0)] {
                for (a, b) in c.iter().zip(back) {
                    assert!((a - b).abs() <= tol * a.max(white * 1e-3), "{c:?} came back {back:?}");
                }
            }
        }
        // The white halved; the hue kept (ratios of the channels).
        assert_eq!(tone_compress([white; 3], white), [0.5; 3]);
        let t = tone_compress([8.0, 4.0, 2.0], white);
        assert!((t[0] / t[1] - 2.0).abs() < 1e-5 && (t[1] / t[2] - 2.0).abs() < 1e-5);
        // A NaN or a negative is no light; past a half float's largest, its largest.
        assert_eq!(tone_compress([f32::NAN, -1.0, 0.0], white), [0.0; 3]);
        assert!(tone_compress([f32::INFINITY; 3], white)[0] < 1.0);
        // No white: as it is, both ways.
        assert_eq!(tone_compress([5.0, 6.0, 7.0], 0.0), [5.0, 6.0, 7.0]);
        assert_eq!(tone_expand([5.0, 6.0, 7.0], 0.0), [5.0, 6.0, 7.0]);
        // Whatever comes back (Ray Reconstruction may overshoot 1), finite:
        // no more than 2048 times the white for each unit of it.
        assert!(tone_expand([1.0, 0.5, 2.0], white).iter().all(|v| v.is_finite() && *v <= 2048.0 * 2.0 * white * 1.0001));
    }

    #[test]
    fn tone_mean_of_a_dithered_bush() {
        // One pixel in ten a lit wall 20 times the white behind leaves at a
        // twentieth of it, as the title's dithered foliage shows it: the mean
        // in linear light is twice the white (the bush turned white); taken
        // in the compressed range and given back, a fifth of it.
        let white = 1.0;
        let (leaf, wall) = (0.05, 20.0);
        let linear = 0.9 * leaf + 0.1 * wall;
        let t = 0.9 * tone_compress([leaf; 3], white)[0] + 0.1 * tone_compress([wall; 3], white)[0];
        let toned = tone_expand([t; 3], white)[0];
        assert!(linear > 2.0 && toned < 0.2, "linear {linear}, toned {toned}");
        // A lamp alone keeps its light: as bright as it was.
        assert!((tone_expand(tone_compress([500.0; 3], white).map(half), white)[0] / 500.0 - 1.0).abs() < 0.6);
    }

    #[test]
    fn log_range() {
        for white in [0.002, 0.37, 40.0] {
            for c in [[0.0, 0.0, 0.0], [1e-4, 2e-4, 5e-5], [0.37, 0.2, 0.1], [37.0, 20.0, 1.0], [3000.0, 2000.0, 10.0]] {
                let t = log_compress(c, white);
                for (back, tol) in [(log_expand(t, white), 1e-3), (log_expand(t.map(half), white), 1e-2)] {
                    for (a, b) in c.iter().zip(back) {
                        assert!((a - b).abs() <= tol * a.max(white * 1e-3), "{c:?} at {white} came back {back:?}");
                    }
                }
            }
        }
        // The hue kept; a NaN or a negative is no light; no white: as it is.
        let t = log_compress([8.0, 4.0, 2.0], 0.37);
        assert!((t[0] / t[1] - 2.0).abs() < 1e-5 && (t[1] / t[2] - 2.0).abs() < 1e-5);
        assert_eq!(log_compress([f32::NAN, -1.0, 0.0], 0.37), [0.0; 3]);
        assert_eq!(log_compress([5.0, 6.0, 7.0], 0.0), [5.0, 6.0, 7.0]);
        assert_eq!(log_expand([5.0, 6.0, 7.0], 0.0), [5.0, 6.0, 7.0]);
        assert!(log_expand([f32::INFINITY, 1.0, 900.0], 0.37).iter().all(|v| v.is_finite()));
        // An overshoot of 5 % of the edge: what comes back over the bright side, in this range and in the one that ends at 1.
        let over = |n: f32, give: fn([f32; 3], f32) -> [f32; 3], back: fn([f32; 3], f32) -> [f32; 3]| {
            back(give([n; 3], 1.0).map(|v| v * 1.05), 1.0)[0] / n - 1.0
        };
        assert!(over(5.0, log_compress, log_expand) < 0.12 && over(5.0, tone_compress, tone_expand) > 0.35);
        assert!(over(20.0, log_compress, log_expand) < 0.18 && over(20.0, tone_compress, tone_expand) > 1.0);
        for line in ["log(1.0 + m) / m : 1.0 - 0.5 * m) / white", "(exp(y) - 1.0) / y : 1.0 + 0.5 * y", "min(tone_max3(t), LOG_TOP)"] {
            assert!(TONE_MATH.contains(line), "{line}");
        }
    }
    #[test]
    fn tone_shader_matches() {
        assert!(TONE_MATH.contains("return c / (white + tone_max3(c));"));
        assert!(TONE_MATH.contains("return t * (white / (1.0 - min(tone_max3(t), TONE_TOP)));"));
        assert!(TONE_MATH.contains("min(max(c, 0.0), 65504.0)"));
        // The scene measured only where asked (not for the gaps alone).
        assert!(TONE_IN.contains("if (inside && (flags & (TONE_FRESH | TONE_MEASURE)) == TONE_MEASURE) {"));
        let cases = tone_cases();
        for c in ["TONE_REACH 8.0", "TONE_RATE 0.1", "TONE_FIXED 64.0", "INPUT_REACH 8.0", "INPUT_RAMP 1024u"] {
            assert!(cases.contains(c), "{c}");
        }
        assert!(cases.contains(&format!("TONE_TOP {TONE_TOP:?}")) && TONE_TOP < 1.0);
        // The measure's sums: an 8K frame's groups at the measure's ends fit.
        assert!(518_400.0 * 24.0 * f64::from(TONE_FIXED) < f64::from(i32::MAX));
        // The flags apart from the guides' and from each other.
        let flags = [HAS_ALBEDO, HAS_NORMALS, HAS_SPECULAR, HAS_HIT, HAS_CAMERA, DEPTH_INVERTED, HAS_GLASS, BY_MATERIAL, KEEP_MATERIAL, LOW_FIRST, KEEP_FACING, TONE_ODD, TONE_RESET, TONE_APPLY, TONE_FRESH, GAP_APPLY, TONE_MEASURE, SPARK_APPLY, TONE_LIFT, TONE_LOG];
        assert_eq!(flags.iter().fold(0, |a, f| a | f).count_ones() as usize, flags.len());
        for (name, value) in [("TONE_ODD", TONE_ODD), ("TONE_RESET", TONE_RESET), ("TONE_APPLY", TONE_APPLY), ("TONE_FRESH", TONE_FRESH), ("GAP_APPLY", GAP_APPLY), ("TONE_MEASURE", TONE_MEASURE), ("SPARK_APPLY", SPARK_APPLY), ("TONE_LIFT", TONE_LIFT), ("TONE_LOG", TONE_LOG)] {
            assert!(COMMON.contains(&format!("#define {name} {value}u")), "{name}");
        }
    }

    /// 3x3 pixels, `far` where the mask has a 1 and `near` elsewhere, and
    /// their colours (the middle `middle`, the rest `around`).
    fn patch(mask: [u8; 9], far: f32, near: f32, middle: f32, around: f32) -> ([[f32; 3]; 9], [f32; 9]) {
        let depths = mask.map(|m| if m == 1 { far } else { near });
        let mut colours = [[around; 3]; 9];
        colours[4] = [middle, middle * 0.5, middle * 0.25];
        (colours, depths)
    }

    #[test]
    fn gaps_held() {
        // Reverse depth (1 near, 0 far): leaves at 0.1, a wall behind at 0.05.
        let (leaf, wall) = (0.1, 0.05);
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 1e-6 * y.abs().max(1e-3));
        // A lit wall seen through a one-pixel gap in dark leaves: held to the
        // brightest leaf, its hue kept.
        let (mut c, d) = patch([0, 0, 0, 0, 1, 0, 0, 0, 0], wall, leaf, 300.0, 0.02);
        c[0] = [0.03, 0.01, 0.0];
        assert!(close(gap_hold(c, d, true, 1.0), [0.03, 0.015, 0.0075]));
        assert!(close(gap_hold(c, d, true, 4.0), [0.12, 0.06, 0.03]));
        // In a diagonal run of gaps, and with the sky behind (depth 0).
        let held = [0.02, 0.01, 0.005];
        let (c, d) = patch([1, 0, 0, 0, 1, 0, 0, 0, 1], wall, leaf, 300.0, 0.02);
        assert!(close(gap_hold(c, d, true, 1.0), held));
        let (c, d) = patch([0, 0, 0, 0, 1, 0, 0, 0, 0], 0.0, leaf, 300.0, 0.02);
        assert!(close(gap_hold(c, d, true, 1.0), held));
        // Depth the usual way round (0 near, 1 far).
        let (c, d) = patch([0, 0, 0, 0, 1, 0, 0, 0, 0], 0.95, 0.9, 300.0, 0.02);
        assert!(close(gap_hold(c, d, false, 1.0), held));
        // Darker than the leaves: as it is.
        let (c, d) = patch([0, 0, 0, 0, 1, 0, 0, 0, 0], wall, leaf, 0.01, 0.02);
        assert_eq!(gap_hold(c, d, true, 1.0), c[4]);
        // Held: an inside corner of a thing in front (the pair across it),
        // which is also what a pixel of a hole two wide has around it; a
        // slot a pixel wide; a gap at a bush's thin edge with three leaves
        // around it, two of them opposite. Not held: an edge, straight
        // (three nearer) or at a slant (four), the end of a thin thing, a
        // lamp in front of what is behind it (none nearer) and leaves a
        // little nearer (by less than GAP_STEP).
        for mask in [[0, 0, 0, 0, 1, 1, 0, 1, 1], [0, 1, 0, 0, 1, 0, 0, 1, 0], [0, 1, 0, 1, 1, 1, 1, 1, 0]] {
            let (c, d) = patch(mask, wall, leaf, 300.0, 0.02);
            assert!(close(gap_hold(c, d, true, 1.0), held), "{mask:?}");
        }
        for mask in [[0, 0, 0, 1, 1, 1, 1, 1, 1], [0, 0, 0, 0, 1, 1, 1, 1, 1], [0, 0, 1, 1, 1, 1, 1, 1, 1], [1, 1, 1, 1, 1, 1, 1, 0, 1]] {
            let (c, d) = patch(mask, wall, leaf, 300.0, 0.02);
            assert_eq!(gap_hold(c, d, true, 1.0), c[4], "{mask:?}");
        }
        let (c, d) = patch([1, 1, 1, 1, 0, 1, 1, 1, 1], wall, leaf, 300.0, 0.02);
        assert_eq!(gap_hold(c, d, true, 1.0), c[4], "a lamp");
        let (c, d) = patch([0, 0, 0, 0, 1, 0, 0, 0, 0], leaf / 1.04, leaf, 300.0, 0.02);
        assert_eq!(gap_hold(c, d, true, 1.0), c[4], "a twenty-fifth nearer");
        // A surface at any slant: its depth's nearness runs evenly across
        // the screen, and no two opposite neighbours are both nearer.
        for (gx, gy) in [(1.0f32, 0.0f32), (1.0, 1.0), (0.3, -1.0), (-2.0, 0.5)] {
            let d: [f32; 9] = std::array::from_fn(|i| 0.1 + 0.02 * (gx * (i % 3) as f32 + gy * (i / 3) as f32));
            let c = patch([0; 9], 0.0, 0.0, 300.0, 0.02).0;
            assert_eq!(gap_hold(c, d, true, 1.0), c[4], "slant {gx} {gy}");
        }
    }

    #[test]
    fn sparks_held_to_neighbours() {
        let dark = [0.02f32; 8];
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6);
        // Grain: a lone bright pixel comes down to the factor, its hue kept.
        assert!(close(spark_hold([2.0, 1.0, 0.5], dark, false, 2.0), [0.04, 0.02, 0.01]));
        // Beside one other bright pixel it is grain still.
        let mut pair = dark;
        pair[3] = 2.0;
        assert!(close(spark_hold([2.0, 1.0, 0.5], pair, false, 2.0), [0.04, 0.02, 0.01]));
        // Left: a line through it (two bright neighbours), the sky, a pixel
        // within the factor, one darker, and one with nothing lit around it.
        let mut line = dark;
        (line[3], line[4]) = (2.0, 2.0);
        let lit = [2.0, 1.0, 0.5];
        assert_eq!(spark_hold(lit, line, false, 2.0), lit);
        assert_eq!(spark_hold(lit, dark, true, 2.0), lit);
        assert_eq!(spark_hold([0.04; 3], dark, false, 2.0), [0.04; 3]);
        assert_eq!(spark_hold([0.001; 3], dark, false, 2.0), [0.001; 3]);
        assert_eq!(spark_hold(lit, [0.0; 8], false, 2.0), lit);
        for line in [
            "second = max(second, min(first, l));",
            "float limit = second * SPARK_ALLOW;",
            "return !sky && limit > 0.0 && top > limit ? c * (limit / top) : c;",
            "if ((flags & SPARK_APPLY) != 0u) given = spark_hold(int2(at.xy), given);",
        ] {
            assert!(TONE_IN.contains(line), "{line}");
        }
        assert!(tone_cases().contains("SPARK_ALLOW 2.0"));
    }

    #[test]
    fn gaps_shader_matches() {
        for line in [
            "float gap_near(float d) { return (flags & DEPTH_INVERTED) != 0u ? d : 1.0 - d; }",
            "if (gap_near(gap_depth.Load(int3(q, 0))) > here * GAP_STEP) {",
            "float limit = bound * GAP_ALLOW;",
            "pairs += (nearer >> j) & (nearer >> (8 - j)) & 1u;",
            "return pairs >= GAP_PAIRS && top > limit ? c * (limit / top) : c;",
            "float3 given = (flags & GAP_APPLY) != 0u ? gap_hold(int2(at.xy), c.rgb) : c.rgb;",
            "tone_compressed[at.xy] = float4(given, c.a);",
        ] {
            assert!(TONE_IN.contains(line), "{line}");
        }
        let cases = tone_cases();
        for c in ["GAP_STEP 1.05", "GAP_PAIRS 1u", "GAP_ALLOW "] {
            assert!(cases.contains(c), "{c}");
        }
        assert!(COMMON.contains(&format!("#define DEPTH_INVERTED {DEPTH_INVERTED}u")));
    }

    #[test]
    fn input_show_ramps() {
        assert_eq!(parse_show("input").unwrap().guides, vec![SHOW_INPUT]);
        assert_eq!(input_stops(0), -INPUT_REACH);
        assert_eq!(input_stops(INPUT_RAMP - 1), INPUT_REACH);
        assert!((input_stops(INPUT_RAMP / 2) - 0.0078).abs() < 0.001, "the middle of the ramp is the mean");
        assert_eq!((input_bar(-40.0), input_bar(-32.0), input_bar(0.0), input_bar(-5.5), input_bar(40.0)), (0, 0, 512, 424, 1024));
        assert!(SHOW.contains("show == 9u") && SHOW.contains("clamp((m + 32.0) * 16.0, 0.0, float(INPUT_RAMP))"));
    }

    /// The kernels compile (the compiler needs no device).
    #[test]
    fn kernels_compile() {
        for kernel in [Kernel::Guide, Kernel::Decode, Kernel::Show, Kernel::Glass, Kernel::ToneIn, Kernel::ToneOut, Kernel::ToneOutOwn] {
            let (source, entry) = kernel.source();
            let code = crate::host::compile(&source, entry, windows::core::s!("cs_5_1"));
            assert!(code.is_ok_and(|c| !c.is_empty()), "kernel {}", kernel as usize);
        }
    }

    #[test]
    fn title_literals() {
        assert_eq!(f32::from_bits(0x44ff_f000), 2047.5);
        assert!((f32::from_bits(0x3a00_0801) - 1.0 / 2047.5).abs() < 1e-10);
        assert_eq!(f32::from_bits(0x3ca0_a0a1), 5.0 / 255.0, "material 5 as the fixup writes it");
        assert!((f32::from_bits(0x3d3e_4dd8) - MATERIAL_6_F0).abs() < 1e-4);
        assert!((MATERIAL_6_SHARE * f32::from_bits(0x3d3e_4dd8) - 1.0).abs() < 1e-4, "one over hair's reflectance");
        // A byte read back as the readers do, rounded down, is the byte.
        for k in 0..=255u32 {
            assert_eq!((k as f32 / 255.0 * 255.0) as u32, k);
        }
        assert_eq!(through_bytes(0xab_cdef), 0xab_cdef);
    }

    #[test]
    fn title_normals() {
        let mut worst = [0.0f32; 4];
        let steps = 24;
        for i in 0..=steps {
            for j in 0..steps * 2 {
                let (polar, around) = (i as f32 / steps as f32 * std::f32::consts::PI, j as f32 / steps as f32 * std::f32::consts::PI);
                let n = [polar.sin() * around.cos(), polar.sin() * around.sin(), polar.cos()];
                let word = through_bytes(word_of(n));
                let title = normal_of(word, 0.0);
                worst[0] = worst[0].max(degrees_between(title, n));
                // The shader's fold is the readers'.
                worst[1] = worst[1].max(degrees_between(title, shader_normal_of(word, 0.0, true)));
                // Half a step up, as before 12-15: no further than a step.
                worst[2] = worst[2].max(degrees_between(title, shader_normal_of(word, 0.5, true)));
                // The halves the other way round, as before 12-15: the
                // normal mirrored in the x = y plane.
                let mirrored = shader_normal_of(word, 0.0, false);
                worst[3] = worst[3].max(degrees_between([title[1], title[0], title[2]], mirrored));
            }
        }
        assert!(worst[0] < 0.15, "the word holds the normal: {worst:?}");
        assert!(worst[1] < 0.001, "the shader decodes as the title: {worst:?}");
        assert!(worst[2] > 0.01 && worst[2] < 0.1, "half a step: {worst:?}");
        assert!(worst[3] < 0.001, "the halves swapped mirror the normal: {worst:?}");
        // The axes: a wall facing the world's x has it in the low half, as
        // the title's lighting reads it; read the other way it faces y.
        let east = through_bytes(word_of([1.0, 0.0, 0.0]));
        assert_eq!((east & 0xfff, east >> 12), (4095, 2047));
        assert!(normal_of(east, 0.0)[0] > 0.9999);
        assert!(shader_normal_of(east, 0.0, true)[0] > 0.9999);
        assert!(shader_normal_of(east, 0.0, false)[1] > 0.9999);
        assert!(GUIDE.contains("uint2 h = uint2(w & 0xfffu, w >> 12);") && GUIDE.contains("low_first ? h.xy : h.yx"));
        // The switches: the axes alone, or all of before 12-15.
        assert!(low_first_by(true, None));
        assert!(!low_first_by(true, Some("0")));
        assert!(low_first_by(true, Some("1")));
        assert!(!low_first_by(false, None) && !low_first_by(false, Some("1")));
        // Straight up: the first half rounds down to 2047, which the title
        // reads as just under 0.
        let up = word_of([0.0, 0.0, 1.0]);
        assert_eq!(up, (2047 << 12) | 2047);
        assert!(normal_of(up, 0.0)[0] < 0.0 && normal_of(up, 0.0)[2] > 0.9999);
        assert_eq!(shader_normal_of(up, 0.5, true), [0.0, 0.0, 1.0]);
        // Under the horizon the halves fold.
        let down = normal_of(word_of([0.0, 0.0, -1.0]), 0.0);
        assert!(down[2] < -0.999, "{down:?}");
    }

    #[test]
    fn title_reflectance() {
        for f in [0.0f32, 0.02, 0.04, 0.0465, 0.5, 0.91, 1.0] {
            assert!((f0(stored(f)) - f).abs() < 1e-5, "{f}");
            // The shader's form of the same.
            assert!((f0_of(0, [stored(f); 3])[0] - f).abs() < 1e-5, "{f}");
        }
        // Only these materials' third target is not three reflectances.
        let odd: Vec<(u32, Reflectance)> = (0..32).map(|m| (m, reflectance_of(m))).filter(|(_, r)| *r != Reflectance::Three).collect();
        assert_eq!(odd, [(6, Reflectance::Share), (19, Reflectance::Red), (21, Reflectance::Red), (22, Reflectance::Red)]);
        let cases = material_cases();
        assert!(cases.contains("REFLECTANCE_SHARE(id) (id == 6u)"), "{cases}");
        assert!(cases.contains("REFLECTANCE_RED(id) (id == 19u || id == 21u || id == 22u)"), "{cases}");
        assert!(cases.contains("MATERIAL_6_F0 0.0465"), "{cases}");
        assert!(cases.contains("MATERIAL_6_SHARE 21.52"), "{cases}");
        assert!(GUIDE.contains("REFLECTANCE_RED(id)") && GUIDE.contains("REFLECTANCE_SHARE(id)"));
        assert!(GUIDE.contains("MATERIAL_6_F0 * max(0.5, saturate(f.r * MATERIAL_6_SHARE))"));
        // Material 19, a dielectric in red with a parameter of 0.9 in green:
        // read as three reflectances the green is a mirror's.
        let third = [stored(0.04), 0.9, 0.1];
        assert!(f0_of(0, third)[1] > 0.95);
        let grey = f0_of(19, third);
        assert!(grey.iter().all(|c| (c - 0.04).abs() < 1e-5), "{grey:?}");
        // Material 6, hair: red is a share of 0.0465, a half to all of it
        // (`TL_PS_PBR_MATERIAL_HAIR` 0x628..0x64c, 0xb98, 0xbe0); green and
        // blue are not read.
        assert_eq!(f0_of(6, [0.9, 0.2, 0.5]), [MATERIAL_6_F0; 3]);
        assert_eq!(f0_of(6, [stored(MATERIAL_6_F0), 0.9, 0.9]), f0_of(6, [1.0, 0.0, 0.0]));
        assert_eq!(f0_of(6, [0.0, 0.9, 0.9]), [MATERIAL_6_F0 * 0.5; 3]);
        let between = f0_of(6, [stored(0.035), 0.0, 0.0])[0];
        assert!((between - 0.035).abs() < 1e-4, "{between}");
        // The material is the byte's low five bits (flags above them).
        assert_eq!(reflectance_of((19 | 0x80) & 31), Reflectance::Red);
        assert_eq!(reflectance_of(31), Reflectance::Three);
    }

    #[test]
    fn glass_switch() {
        assert_eq!(parse_glass(None), GLASS_DEFAULT);
        assert_eq!(parse_glass(Some("0")), 0.0);
        assert_eq!(parse_glass(Some("off")), 0.0);
        assert_eq!(parse_glass(Some("on")), GLASS_DEFAULT);
        assert_eq!(parse_glass(Some("1")), 1.0);
        assert_eq!(parse_glass(Some("0.5")), 0.5);
        assert_eq!(parse_glass(Some("7")), 1.0);
        assert_eq!(parse_smooth(None), 0, "off by default");
        assert_eq!(parse_smooth(Some("1")), 1);
        assert_eq!(parse_smooth(Some("9")), 2);
        assert_eq!(parse_smooth(Some("on")), 0);
    }

    #[test]
    fn formats() {
        // Typed: its own; typeless: the view's, else float or uint.
        assert_eq!(read_format(28, 29, false), 28);
        assert_eq!(read_format(27, 29, false), 29);
        assert_eq!(read_format(27, 0, false), 28);
        assert_eq!(read_format(39, 0, true), 42);
        assert_eq!(read_format(39, 41, false), 41);
        assert_eq!(read_format(42, 0, true), 42);
        // Depth: the plane shaders read.
        assert_eq!(read_format(40, 0, false), 41);
        assert_eq!(read_format(20, 0, false), 21);
        assert_eq!(read_format(44, 0, false), 46);
    }
}
