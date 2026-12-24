//! The title's graphics settings the layer offers the player (the
//! settings file and the menu over the game, `larp_hle::settings`):
//! where each lies in the title's settings block, its type, the values
//! offered, and when a change reaches the picture.
//!
//! The block (0x6F8 bytes) is the one `frame_settings_mgr_apply` takes
//! and makes current: a profile part at +0x10 and the system part at
//! +0x450, whose graphics part is at +0x460, its advanced graphics part
//! at +0x4E0 and its video part at +0x628. Offsets here are of the
//! block, as read in the title's code.

/// The size of a settings block.
pub const BLOCK_SIZE: usize = 0x6F8;

/// How a field is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// One byte, 0 or 1.
    Bool,
    U32,
    I32,
    F32,
}

/// What an option sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A field of the title's settings block, at this offset.
    Field { at: usize, kind: Kind },
    /// The render size while an upscaler of ours answers the title's, as
    /// a part of the output size (`apps/larp` `fsr_render_size`).
    UpscalerScale,
    /// The driver's low latency mode (`larp_gpu::reflex`): 0 off, 1 on,
    /// 2 on with boost.
    Reflex,
    /// NVIDIA Reflex 2 Frame Warp (`larp_gpu::framewarp`): 0 off, 1 on,
    /// where the player has NVIDIA's `nvngx_latewarp.dll`.
    FrameWarp,
    /// What answers the title's upscaler (`larp_gpu::dlss`): 0 the
    /// title's own, 1 DLSS, 2 FSR, 3 DLSS Ray Reconstruction.
    Upscaler,
    /// The upscaled picture's sharpening (`larp_gpu::sharpen`): 0 off
    /// to 1.
    Sharpening,
    /// The pictures frame generation makes to each of the title's frames
    /// (`larp_gpu::dlssfg`): 0 none, 1 to 3.
    FrameGeneration,
    /// What generates them (`larp_gpu::dlssfg`): 1 DLSS, 2 FSR.
    FrameGenerator,
    /// The rate DLSS's dynamic frame generation aims for (`larp_gpu::dlssfg`
    /// `ask_target`): 0 the screen's refresh, else frames a second.
    FrameGenerationTarget,
    /// The levels below the title's choice every streamed texture is asked
    /// for (`larp_gpu::cardmem` `ask_texture_drop`): 0 to 2.
    TextureDetail,
    /// The title's depth of field (`larp_gpu::pipeline`
    /// `set_depth_of_field`): 0 left out, 1 drawn.
    DepthOfField,
    /// The title's heat haze (`larp_gpu::shader_cache` `ask_heat_haze`): 0
    /// left out, 1 drawn. Read once, at the first translation.
    HeatHaze,
    /// The tester profile (`crate::testfixes`): 0 off, 1 on. Read once, when the
    /// process starts; nothing follows a change while the game runs.
    TestFixes,
    /// The first-person view's field of view (`larp_hle::settings::firstperson`
    /// `set_fov`): 0 the game's own, else horizontal degrees at 16:9 (70 to 120).
    FirstPersonFov,
    /// The next-view key while driving (`larp_hle::settings::vehcam`): 0 off, 1 on.
    VehicleViews,
    /// The speedometer (`larp_hle::speedo`): 0 off, 1 km/h, 2 mph.
    Speedometer,
    /// The monitoring overlay's hotkey (`larp_hle::modules::gameinput::set_perf_key`):
    /// 0 off, else Windows virtual key (default 0x78 = F9).
    PerfKey,
    /// DLSS's model (`larp_gpu::dlss` `ask_preset`): 0 by card, else a
    /// preset's number (E 5, J 10, K 11, L 12, M 13).
    DlssPreset,
    /// The display's refresh rate for this run (`larp_hle::refresh`): 0
    /// the desktop's own, else hertz.
    RefreshRate,
    /// A size, two u32 fields of the title's settings block: the width at
    /// `width_at`, the height at `height_at`. Its choices' values are
    /// [`size`]'s.
    OutputSize { width_at: usize, height_at: usize },
    /// Light mode (`crate::light`, `larp_hle::light`): 0 off, 1 on. People
    /// and cars follow a change at once; the fields and the render size it
    /// sets are fixed at the start.
    LightMode,
    /// The least part of the output each side renders at while the upscaler
    /// mode is `console` (`larp_gpu::dlss` `ask_floor`): 0 none, else the
    /// part. A larger console render size is kept.
    RenderFloor,
    /// Several fields of the title's settings block set together (a mode):
    /// the choice of value `i` puts `rows[i][j]` into `fields[j]`. A block
    /// whose fields hold one row's values reads as that row's number; one
    /// that matches no row reads as -1, which puts nothing.
    Preset { fields: &'static [(usize, Kind)], rows: &'static [&'static [i32]] },
    /// Ultrawide (`apps/larp` `ultrawide`, crate `larp-ultrawide`): 0 off, 1 on, 2 auto.
    /// Read once, before the title starts: it is patched for its picture's shape then.
    Ultrawide,
    /// The stand-in for the light no ray finds (`larp_gpu::indoor_light`): 0
    /// off, else the share of its estimate.
    IndoorLight,
}

impl Target {
    /// The text of what the layer does with one of its own options left
    /// at default; `None` for a field of the title's, whose default is the
    /// title's value.
    pub const fn layer_default(self) -> Option<&'static str> {
        match self {
            Target::Field { .. } | Target::OutputSize { .. } | Target::Preset { .. } => None,
            Target::Upscaler => Some("DLSS where the card has it, else FSR"),
            Target::UpscalerScale => Some("console"),
            Target::Sharpening => Some("off"),
            Target::Reflex => Some("off"),
            Target::FrameWarp => Some("off"),
            Target::FrameGeneration => Some("off"),
            Target::FrameGenerator => Some("DLSS where the card has it, else FSR"),
            Target::FrameGenerationTarget => Some("the screen's refresh rate"),
            Target::TextureDetail => Some("full"),
            Target::DepthOfField => Some("off"),
            Target::HeatHaze => Some("on"),
            Target::TestFixes => Some(if crate::testfixes::TEST_FIXES_DEFAULT { "on" } else { "off" }),
            Target::FirstPersonFov => Some("the game's own"),
            Target::VehicleViews => Some("off"),
            Target::Speedometer => Some("km/h"),
            Target::PerfKey => Some("f9"),
            Target::DlssPreset => Some("auto"),
            Target::RefreshRate => Some("the desktop's own"),
            Target::LightMode => Some("off"),
            Target::IndoorLight => Some("off"),
            Target::RenderFloor => Some("none, or Light mode's while it is on"),
            Target::Ultrawide => Some("off"),
        }
    }

    /// Whether it sets fields of the title's settings block (else it is one
    /// of the layer's own options).
    pub const fn in_block(self) -> bool {
        match self {
            Target::Field { .. } | Target::OutputSize { .. } | Target::Preset { .. } => true,
            Target::UpscalerScale
            | Target::Reflex
            | Target::FrameWarp
            | Target::Upscaler
            | Target::Sharpening
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::FrameGenerationTarget
            | Target::TextureDetail
            | Target::DepthOfField
            | Target::HeatHaze
            | Target::TestFixes
            | Target::FirstPersonFov
            | Target::VehicleViews
            | Target::Speedometer
            | Target::PerfKey
            | Target::DlssPreset
            | Target::RefreshRate
            | Target::LightMode
            | Target::IndoorLight
            | Target::RenderFloor
            | Target::Ultrawide => false,
        }
    }
}

/// A size as one number, a [`Choice`]'s value for [`Target::OutputSize`]:
/// width x 65536 + height. Both sides are below 65536, so the number is
/// below 2^32 and an f64 holds it exactly; [`size_of`] gives the two back.
pub const fn size(width: u32, height: u32) -> f64 {
    (width as u64 * 65536 + height as u64) as f64
}

/// The width and the height of a number made by [`size`].
pub fn size_of(v: f64) -> (u32, u32) {
    let n = v as u64;
    ((n >> 16) as u32, (n & 0xFFFF) as u32)
}

/// When a changed value reaches the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// While it runs: the title does not list the field among those
    /// whose change needs a restart (`frame_settings_needs_restart_cmp`),
    /// and the change goes the way the title's own changes go (its
    /// settings manager's set, then its commit at the manager's update).
    Now,
    /// While it runs, by the title's frame reset: the title lists the
    /// field among those whose change it keeps apart
    /// (`frame_settings_needs_restart_cmp`). Its settings manager's set
    /// puts such a change into its restart-pending block and asks for a
    /// frame reset; at the next frame boundary the render thread commits
    /// the block, gives the alias pool back, runs the 48 callbacks that
    /// make the targets, pools and passes again from the current
    /// settings, and builds the pool anew (the frame reset).
    /// The change goes to the same set as one that takes
    /// effect at once.
    Reset,
    /// At the next start, for the reason given: the field's only reader
    /// runs once. An option declared so is given at the launch alone
    /// ([`Setting::at_launch`]).
    Start(&'static str),
}

/// The title's restart list: the fields of the settings block whose change
/// its settings manager's set keeps apart as restart-pending and commits
/// at a frame reset (`frame_settings_needs_restart_cmp`, 0x1422448C0, which
/// compares them from the block's +0x450), as (offset in the block, width).
/// A change of one of them made in the title's own Settings screen waits
/// for the next start (`larp_hle::settings::screen_set`): a run whose tab
/// change took the frame reset crashed in the shadow cascades' jobs right
/// after it (a null technique table, title+0x5387667, tester log of
/// 2026-12-06 20:33).
pub const RESTART_LIST: &[(usize, usize)] = &[
    (0x470, 1), // hdr (the display tab's)
    (0x494, 4), // ambient lighting quality
    (0x498, 4), // anisotropic filtering
    (0x4A0, 4), // directional_shadow_quality
    (0x4A4, 4), // the title's FSR quality
    (0x4A8, 4), // global_illumination_quality
    (0x4B0, 4), // hair quality
    (0x4B8, 4), // local_shadow_quality
    (0x4BC, 4), // mirror_quality
    (0x4C4, 4), // reflection_quality
    (0x4C8, 4), // subsurface_scatter_quality
    (0x4CC, 4), // taa
    (0x504, 4), // decoration_resolution_shift
    (0x508, 4), // deepsurface_quality
    (0x56C, 1), // motion_blur
    (0x578, 4), // particle lighting quality
    (0x594, 4), // scaling_mode
    (0x598, 4), // a quality whose name is not known
    (0x5AC, 4), // shadow_soft_shadows
    (0x5BC, 4), // terrain quality
    (0x5C0, 4), // terrain shadow quality
    (0x5E0, 4), // volumetrics_lighting_quality
    (0x5E4, 4), // volumetric ray-march quality
    (0x5E8, 1), // volumetrics_raymarch_resolution_unclamped
    (0x5EC, 4), // water_lighting_quality
    (0x5FC, 4), // water reflection quality
    (0x600, 4), // water refraction quality
    (0x604, 4), // water_simulation_quality
    (0x648, 4), // the output's number
    (0x64C, 4), // output fields
    (0x650, 4),
    (0x654, 4), // the output size
    (0x658, 4),
    (0x65C, 1), // triple buffering
    (0x664, 4), // sync_interval
];

/// Whether the field at `at` is on the title's restart list.
pub fn on_restart_list(at: usize) -> bool {
    RESTART_LIST.iter().any(|&(a, _)| a == at)
}

/// Fields off the restart list whose change made in the title's Settings
/// screen waits for the next start as well: the ray-tracing ones (the
/// lighting quality is one of the ray-tracing quality's fields) and the
/// asynchronous compute queue's switch (and the transfer queues' switch,
/// for the same reason). A change of the ray-tracing
/// structures or of the queues while the game runs was never tried on this
/// host, and the card hung before on an acceleration structure freed
/// while in use (2026-12-05); at the start they are read before anything
/// is made from them. The tinted see-through shadows' switch too: turned
/// on while the game runs, the shadow pass reads its tinted-shadow texture
/// at once (0x1407B5790) while the title makes that texture only at a
/// start or a frame reset (0x140CC3B28): a null read in the render jobs,
/// every time (runs sb3, sb5, sb6 on 2026-12-07). Particle shadows'
/// switch the same (run sb11).
pub const TAB_AT_START: &[(usize, usize)] = &[
    (0x4B4, 4), // lighting_quality
    (0x4F0, 1), // async_compute_enabled
    (0x4F8, 4), // bvh_quality
    (0x588, 4), // rt_directional_shadows
    (0x58C, 4), // rt_local_shadows
    (0x590, 1), // rt_lod_light_shadows
    (0x591, 1), // rt_dynamic_shadows
    (0x5A0, 1), // shadow_alpha_tinted_shadows
    (0x5A9, 1), // shadow_particle_shadows
    (0x5C4, 1), // transfer_queues_enabled: a queue switch, as the asynchronous compute one
];

/// The reflection quality field, held for the next start by the menu too
/// ([`Setting::held_for_start`]).
const REFLECTION_QUALITY: usize = 0x4C4;

/// Whether a change of the field at `at` made in the title's Settings
/// screen waits for the next start: on the restart list or
/// [`TAB_AT_START`].
pub fn waits_for_start(at: usize) -> bool {
    on_restart_list(at) || TAB_AT_START.iter().any(|&(a, _)| a == at)
}

/// The fields whose rows the graphics tab of the title's Settings screen
/// leaves out: whole-number steppers the title gives no range (their row
/// shows the value plus one over 0, "1 / 0"), the console's adapter,
/// output and triple buffering (which do nothing on PC), and fields with
/// no reader in the title (`desired_fps`, `graphics_quality_preset`,
/// `texture_quality`, `sharpen_intensity`), and two kept at the console's
/// values since build 17 (`taa`, `rt_dynamic_shadows`: user 12-08, a tester's
/// flickering shadows). Their options of ours, where they have one, stay in
/// the F10 menu.
pub const TAB_LEFT_OUT: &[usize] = &[
    0x498, // anisotropic filtering
    0x49C, // desired_fps (no reader found in the title)
    0x4A4, // the title's FSR quality
    0x4AC, // graphics_quality_preset (no reader found in the title)
    0x4CC, // taa: kept at the console's (build 17: off, dithered shadows and fades flicker)
    0x4D4, // texture_quality (no reader found in the title)
    0x568, // lens_flares_screen_res_div_exponent
    0x591, // rt_dynamic_shadows: kept at the console's (build 17: off, cars lose their shadows)
    0x5B4, // sharpen_intensity (no reader found in the title)
    0x5F0, // water_reflection_res_x
    0x5F4, // water_reflection_res_y
    0x644, // the console's adapter
    0x648, // the console's output
    0x65C, // the console's triple buffering
    0x664, // sync_interval
];

/// The page of the menu and the section of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// Fields whose effect was read in the title's code, and the layer's
    /// own option.
    Picture,
    /// Fields the title reads whose effect on this host is not known.
    Untested,
}

/// One value offered: its text in the file and the menu, and the number
/// stored (as the field's kind; for one of the layer's own options, as its
/// [`Target`] says).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Choice {
    pub text: &'static str,
    pub value: f64,
}

/// One option: of the file and the menu, or given at the launch alone
/// ([`Setting::at_launch`]).
#[derive(Debug, Clone, Copy)]
pub struct Setting {
    /// The file's key (ours, not the title's); the option's name in the log.
    pub key: &'static str,
    pub page: Page,
    pub label: &'static str,
    /// What it does, in one line.
    pub about: &'static str,
    pub target: Target,
    pub choices: &'static [Choice],
    pub when: When,
    /// An environment variable that sets the same thing and wins over
    /// the file.
    pub env: Option<&'static str>,
}

impl Setting {
    /// Whether the option is given at the launch alone, by its environment
    /// variable: one the title takes only at its start ([`When::Start`]).
    /// It is in neither the file nor the menu, where a choice would do
    /// nothing until the game is started again; what starts the game names
    /// it.
    pub const fn at_launch(&self) -> bool {
        matches!(self.when, When::Start(_))
    }

    /// Why a change made while the game runs waits for the next start
    /// though the title would take it at once or by its frame reset: the
    /// option sets a field of [`TAB_AT_START`] (alone, or as one of a mode's
    /// fields). The title's Settings screen holds such a change for the
    /// next start (`larp_hle::settings::screen_set`); the menu over the game
    /// (F10) does the same, so neither turns on the tinted or the particle
    /// shadows into a null read, nor changes the ray-tracing structures or
    /// the queues while the game runs. `None` for the others.
    pub fn held_for_start(&self) -> Option<&'static str> {
        let held = |at: usize| TAB_AT_START.iter().any(|&(a, _)| a == at);
        match self.target {
            // Reflection quality is on the title's restart list (its Settings screen already holds
            // it), but the menu would take it to a live frame reset: a crash was reported after
            // one. Port of vodka ad61e45 (#931), GPL-3.0.
            Target::Field { at: REFLECTION_QUALITY, .. } => {
                Some("a crash was reported after changing reflections during play")
            }
            Target::Field { at, .. } if held(at) => Some(match at {
                // The see-through and particle shadows' switches.
                0x5A0 | 0x5A9 => "turned on while the game runs, the title reads a texture it makes only at a start and crashes",
                0x4F0 | 0x5C4 => "a queue switch: changing the title's queues while it runs was never tried on this host",
                _ => "the ray-tracing structures and lights are made only at a start",
            }),
            Target::Preset { fields, .. } if fields.iter().any(|&(at, _)| held(at)) => {
                Some("it sets ray-tracing fields, which are made only at a start")
            }
            Target::HeatHaze => Some("the programs that carry it are translated once, at the start"),
            Target::TestFixes => Some("the fixes are switched on once, when the game starts"),
            Target::Ultrawide => Some("the title is patched for its picture's shape before it starts"),
            _ => None,
        }
    }

    /// When a change made while the game runs reaches the picture:
    /// [`Setting::when`], or the next start for an option
    /// [`Setting::held_for_start`] names.
    pub fn when_running(&self) -> When {
        match self.held_for_start() {
            Some(why) => When::Start(why),
            None => self.when,
        }
    }
}

/// An option given at the launch alone has a variable to be given by.
const _: () = {
    let mut i = 0;
    while i < SETTINGS.len() {
        assert!(!SETTINGS[i].at_launch() || SETTINGS[i].env.is_some());
        i += 1;
    }
};

/// An option of one field that takes effect by the frame reset is a field
/// of the restart list.
const _: () = {
    let mut i = 0;
    while i < SETTINGS.len() {
        if let (Target::Field { at, .. }, When::Reset) = (SETTINGS[i].target, SETTINGS[i].when) {
            let mut j = 0;
            while j < RESTART_LIST.len() && RESTART_LIST[j].0 != at {
                j += 1;
            }
            assert!(j < RESTART_LIST.len());
        }
        i += 1;
    }
};

const fn c(text: &'static str, value: f64) -> Choice {
    Choice { text, value }
}

const SWITCH: &[Choice] = &[c("off", 0.0), c("on", 1.0)];
/// The title's quality levels (its enum table 0x146D70D18 also has
/// Custom 4 and Special 5, which are not offered on most rows).
const QUALITY: &[Choice] = &[c("low", 0.0), c("medium", 1.0), c("high", 2.0), c("ultra", 3.0)];
/// Water quality allows up to Custom (4) in the title's own Settings screen
/// (metadata max = 4, values 0..=4).
const WATER_QUALITY: &[Choice] = &[c("low", 0.0), c("medium", 1.0), c("high", 2.0), c("ultra", 3.0), c("custom", 4.0)];

/// The fields [`SETTINGS`]' ray-tracing quality sets, and its rows:
/// console, high, ultra.
const RT_FIELDS: &[(usize, Kind)] = &[
    (0x4c4, Kind::I32), // reflection_quality
    (0x4a8, Kind::I32), // global_illumination_quality
    (0x4b4, Kind::I32), // lighting_quality
    (0x588, Kind::I32), // rt_directional_shadows
    (0x58c, Kind::I32), // rt_local_shadows
    (0x590, Kind::Bool), // rt_lod_light_shadows
    (0x4f8, Kind::I32), // bvh_quality
    (0x4bc, Kind::I32), // mirror_quality
];
const RT_ROWS: &[&[i32]] = &[
    &[0, 1, 1, 0, 0, 0, 2, 2], // console: the Series X values
    &[2, 2, 2, 2, 2, 0, 2, 2], // high
    // ultra: high with the ray-traced sun and local-light shadows at ultra
    // and distant lights' shadows on. The title's ultra reflections, global
    // illumination, lighting, structures and mirrors are left at high: with
    // its ultra global illumination and lighting our picture draws dark
    // vertical stripes on glass, colored specks in windows and a sea without
    // its sky (runs rtu1-rtu4, 2026-12-06).
    &[2, 2, 2, 3, 3, 1, 2, 2],
];

/// The fields [`SETTINGS`]' graphics preset sets, and its rows: console,
/// high, ultra.
const PRESET_FIELDS: &[(usize, Kind)] = &[
    (0x4a0, Kind::I32), // directional_shadow_quality
    (0x4b8, Kind::I32), // local_shadow_quality
    (0x4c8, Kind::I32), // subsurface_scatter_quality
    (0x4c4, Kind::I32), // reflection_quality
    (0x4a8, Kind::I32), // global_illumination_quality
    (0x4b4, Kind::I32), // lighting_quality
    (0x4bc, Kind::I32), // mirror_quality
    (0x4f8, Kind::I32), // bvh_quality
    (0x588, Kind::I32), // rt_directional_shadows
    (0x58c, Kind::I32), // rt_local_shadows
];
const PRESET_ROWS: &[&[i32]] = &[
    // console: the Series X values, read from the title's block at its
    // first apply (run gfx2, 2026-12-06).
    &[2, 2, 1, 0, 1, 1, 2, 2, 0, 0],
    // high.
    &[2, 2, 2, 2, 2, 2, 2, 2, 2, 2],
    // ultra: the values the user plays with (larp-play's settings): global
    // illumination at high, the rest at ultra.
    &[3, 3, 3, 3, 2, 3, 3, 3, 3, 3],
];

const fn field(at: usize, kind: Kind) -> Target {
    Target::Field { at, kind }
}

const fn untested(
    key: &'static str,
    label: &'static str,
    about: &'static str,
    at: usize,
    kind: Kind,
    choices: &'static [Choice],
    when: When,
) -> Setting {
    Setting { key, page: Page::Untested, label, about, target: field(at, kind), choices, when, env: None }
}

/// Every option: those of the file and the menu in their order there, and
/// the one given at the launch alone. Left out of the
/// title's graphics, advanced graphics and video parts: what the layer's
/// presentation decides on this host (adapter and output, the other
/// resolutions, refresh rate, the window, triple buffering) and the HDR
/// fields (the layer's swap chain is not an HDR one).
pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "resolution",
        page: Page::Picture,
        label: "Resolution",
        about: "Output size the title renders at: its window, its back buffers and the targets sized from the output (the render size is a part of it). By default (or native) the screen's own size where the title lists it, else the largest listed size that fits; title keeps the title's saved size (3840x2160).",
        // video.resolutionFullscreen: frame_settings_fill_device_cfg copies
        // it into the device config and takes the mode of that size from
        // the title's own fixed list (these five sizes; one not in it
        // becomes a listed one there, while the frame resets take the
        // setting as it is). rdev_init makes the window and the back
        // buffers at the config's size, once; nothing makes the back
        // buffers again for a changed size.
        target: Target::OutputSize { width_at: 0x654, height_at: 0x658 },
        choices: &[
            c("3840x2160", size(3840, 2160)),
            c("2560x1440", size(2560, 1440)),
            c("1920x1080", size(1920, 1080)),
            c("1664x936", size(1664, 936)),
            c("1280x720", size(1280, 720)),
        ],
        when: When::Start("the title makes its window and back buffers at this size once, at start"),
        env: Some("LARP_RESOLUTION"),
    },
    // `apps/larp` `ultrawide`: the patch lists of VI-Ultrawide by outcome (crate `larp-ultrawide`).
    Setting {
        key: "ultrawide",
        page: Page::Picture,
        label: "Ultrawide",
        about: "Picture, HUD and menus in the screen's shape for 21:9 and 32:9 screens (VI-Ultrawide by outcome). Off: nothing is patched. Auto: only on a screen wider than 16:9, and only while Resolution is left at default. On: the screen's shape at the chosen lines. Needs a restart.",
        target: Target::Ultrawide,
        choices: &[c("off", 0.0), c("on", 1.0), c("auto", 2.0)],
        when: When::Start("the title is patched for its picture's shape before it starts"),
        env: Some("LARP_ULTRAWIDE"),
    },
    Setting {
        key: "frame_rate",
        page: Page::Picture,
        label: "Frame-rate cap",
        about: "Frames a second the title aims for: the frame interval it asks for and the least step of its game clock. 90 and 120 for fast cards and for frame generation on a high refresh display (120 with 2x frame generation: 240 shown).",
        // video.frameRateLimit: frame_settings_apply_display_q makes the
        // target interval and the game timer's least step from it at
        // every apply.
        target: field(0x660, Kind::U32),
        choices: &[c("30", 30.0), c("40", 40.0), c("60", 60.0), c("90", 90.0), c("120", 120.0)],
        when: When::Now,
        env: Some("LARP_FRAME_RATE"),
    },
    Setting {
        key: "upscaler",
        page: Page::Picture,
        label: "Upscaler",
        about: "What upscales the picture: NVIDIA DLSS, NVIDIA DLSS Ray Reconstruction (DLSS that also denoises the traced reflections and light, on top of the title's own denoisers, which keep running; RTX cards), or AMD FSR (FSR 4 on the AMD cards that have it, else FSR 3.1), in place of the title's own, which renders at two thirds of the output size (off).",
        target: Target::Upscaler,
        choices: &[c("off", 0.0), c("dlss", 1.0), c("fsr", 2.0), c("dlss rr", 3.0)],
        when: When::Reset,
        env: Some("LARP_UPSCALER"),
    },
    Setting {
        key: "upscaler_mode",
        page: Page::Picture,
        label: "Upscaler mode",
        about: "Render size while DLSS or FSR upscales: console (Series S: half of each side, its own; Series X, the console's own: 1440 lines, all of a 1440p or smaller output, DLAA, 0.667 of 4K); or each side as a part of the output's: native 1 (DLSS as anti-aliasing alone, DLAA), quality 0.667, balanced 0.58, performance 0.5, ultra performance 0.333, to the nearest multiple of 16 pixels.",
        target: Target::UpscalerScale,
        choices: &[
            c("console", 0.0),
            c("native", 1.0),
            c("quality", 2.0 / 3.0),
            c("balanced", 0.58),
            c("performance", 0.5),
            c("ultra performance", 1.0 / 3.0),
        ],
        when: When::Reset,
        env: Some("LARP_UPSCALER_SCALE"),
    },
    Setting {
        key: "light_mode",
        page: Page::Picture,
        label: "Light mode (low-end PCs)",
        about: "Fewer people and cars (about half), objects' detail distance at half, slightly more small objects culled and vehicles' detail distance at three quarters; the card time it frees goes to a larger render size (render_scale_floor). People and cars change at once; the distances and the render size from the next start.",
        target: Target::LightMode,
        choices: &[c("off", 0.0), c("on", 1.0)],
        when: When::Now,
        env: Some("LARP_LIGHT"),
    },
    Setting {
        key: "render_scale_floor",
        page: Page::Picture,
        label: "Render size at least",
        about: "While the upscaler mode is console, each side renders at least this part of the output (a larger console size is kept: a Series X at 1440p already renders all of it). At default none, or Light mode's (balanced, 0.58) while it is on. Takes the frame reset like the upscaler mode.",
        target: Target::RenderFloor,
        choices: &[c("none", 0.0), c("performance", 0.5), c("balanced", 0.58), c("quality", 2.0 / 3.0), c("native", 1.0)],
        when: When::Reset,
        env: Some("LARP_RENDER_FLOOR"),
    },
    Setting {
        key: "dlss_model",
        page: Page::Picture,
        label: "DLSS model",
        about: "The model DLSS upscales with. auto picks by card: on RTX 40 and 50 cards NVIDIA's recommended (K at quality, balanced and native; M at performance; L at ultra performance); on RTX 20 and 30 cards K, as the newer models M and L cost them 17-25 % or more of their frame rate. K: transformer (DLSS 4), sharp and light. M: second transformer (DLSS 4.5), sharpest at low render sizes, heavier. L: second transformer for ultra performance. J: early transformer. E: the older CNN model (DLSS 3), fastest, softest.",
        target: Target::DlssPreset,
        choices: &[c("auto", 0.0), c("K", 11.0), c("M", 13.0), c("L", 12.0), c("J", 10.0), c("E", 5.0)],
        when: When::Now,
        env: Some("LARP_DLSS_PRESET"),
    },
    Setting {
        key: "upscaler_sharpening",
        page: Page::Picture,
        label: "Upscaler sharpening",
        about: "Sharpening of the upscaled picture: FSR's own under FSR, NVIDIA Image Scaling's under DLSS, none with the title's own upscaler. The title's own sharpening never runs with an upscaler.",
        target: Target::Sharpening,
        choices: &[
            c("off", 0.0),
            c("0.1", 0.1),
            c("0.2", 0.2),
            c("0.3", 0.3),
            c("0.4", 0.4),
            c("0.5", 0.5),
            c("0.6", 0.6),
            c("0.7", 0.7),
            c("0.8", 0.8),
            c("0.9", 0.9),
            c("1", 1.0),
        ],
        when: When::Now,
        env: Some("LARP_SHARPENING"),
    },
    Setting {
        key: "frame_generation",
        page: Page::Picture,
        label: "Frame generation",
        about: "Pictures generated between the title's frames: one, two or three to each (2x to 4x; FSR makes one). Dynamic: NVIDIA's DLSS picks how many each frame, to reach the target below (RTX 50 cards, driver 595.41 or later). Needs DLSS or FSR upscaling.",
        target: Target::FrameGeneration,
        choices: &[c("off", 0.0), c("2x", 1.0), c("3x", 2.0), c("4x", 3.0), c("dynamic", 9.0)],
        when: When::Now,
        env: Some("LARP_FRAME_GENERATION"),
    },
    Setting {
        key: "frame_generator",
        page: Page::Picture,
        label: "Frame generator",
        about: "What generates the pictures between the title's frames: NVIDIA DLSS frame generation (through NVIDIA Streamline, which shows and paces them; RTX 40 and 50 cards) or AMD FSR's (any card; shown by the layer). Either works with either upscaler.",
        target: Target::FrameGenerator,
        choices: &[c("dlss", 1.0), c("fsr", 2.0)],
        when: When::Now,
        env: Some("LARP_FRAME_GENERATOR"),
    },
    Setting {
        key: "frame_generation_target",
        page: Page::Picture,
        label: "Dynamic frame generation target",
        about: "With frame generation on dynamic: the frames a second DLSS aims for, generating more when the game runs slower. Auto: the screen's refresh rate.",
        target: Target::FrameGenerationTarget,
        choices: &[c("auto", 0.0), c("60", 60.0), c("90", 90.0), c("120", 120.0), c("144", 144.0), c("165", 165.0), c("170", 170.0), c("240", 240.0)],
        when: When::Now,
        env: Some("LARP_FG_TARGET"),
    },
    Setting {
        key: "reflex",
        page: Page::Picture,
        label: "NVIDIA Reflex",
        about: "The driver starts each frame's game tick as late as the card can take the frame, so what the pad does shows sooner. Boost also holds the card at its highest clock. NVIDIA cards.",
        target: Target::Reflex,
        choices: &[c("off", 0.0), c("on", 1.0), c("boost", 2.0)],
        when: When::Now,
        env: Some("LARP_REFLEX"),
    },
    // After vodka's Frame Warp option (skuza-oss/vodka, GPL-3.0); the library is NVIDIA's,
    // never shipped: the row stays in the menu, and its line says when it is missing.
    Setting {
        key: "frame_warp",
        page: Page::Picture,
        label: "NVIDIA Reflex 2 Frame Warp",
        about: "Shifts each finished picture to your newest mouse or stick aim just before it is shown, so turning the camera answers sooner; for RTX cards with NVIDIA's nvngx_latewarp.dll, it turns NVIDIA Reflex on and stays off while frame generation is on.",
        target: Target::FrameWarp,
        choices: SWITCH,
        when: When::Now,
        env: Some("LARP_FRAME_WARP"),
    },
    Setting {
        key: "depth_of_field",
        page: Page::Picture,
        label: "Depth of field",
        about: "The title's blur of what is out of focus (backgrounds, cutscenes). Off leaves its blend out: a sharp picture and about 2 ms less of the card a frame.",
        target: Target::DepthOfField,
        choices: &[c("off", 0.0), c("on", 1.0)],
        when: When::Now,
        env: Some("LARP_DEPTH_OF_FIELD"),
    },
    // After Project Kovak's Heat Haze option (wagnur/Project-Kovak, GPL-3.0-or-later).
    // The method of Darner (TrustNo1 and contributors, GPL-3.0-or-later), by way of AURA.
    Setting {
        key: "indoor_light",
        page: Page::Picture,
        label: "Indoor light (no ray tracing)",
        about: "For cards without ray tracing (GTX) or with it off: rooms are lit by what you see in them instead of going black, at a small cost of the card. Does nothing while ray tracing runs.",
        target: Target::IndoorLight,
        choices: &[c("off", 0.0), c("soft", 0.5), c("on", 0.8), c("bright", 1.0)],
        when: When::Now,
        env: Some("LARP_INDOOR_LIGHT"),
    },
    Setting {
        key: "heat_haze",
        page: Page::Picture,
        label: "Heat haze",
        about: "The title's shimmer of hot air over roads at noon, exhausts and fires, which can look like a fault in the picture. Off leaves it out (not the underwater one); the sky and the haze of distance stay.",
        target: Target::HeatHaze,
        choices: &[c("off", 0.0), c("on", 1.0)],
        when: When::Now,
        env: Some("LARP_HEAT_HAZE"),
    },
    // The tester profile (`crate::testfixes`): the fixes waiting for testers, all together.
    Setting {
        key: crate::testfixes::KEY,
        page: Page::Picture,
        label: "Test fixes",
        about: "The fixes that wait for testers, all switched on together. Off behaves like the last public build.",
        target: Target::TestFixes,
        choices: SWITCH,
        when: When::Now,
        env: Some(crate::testfixes::ENV),
    },
    Setting {
        key: "first_person_fov",
        page: Page::Picture,
        label: "First-person FOV",
        about: "The field of view in first person (the first-person key), in horizontal degrees at 16:9; zooms and aiming keep their ratio to it. Default is the game's own. Only on foot or in a vehicle with the gameplay camera alone in charge, on the 1.0.2.1 game build. After vodka's first-person FOV slider.",
        target: Target::FirstPersonFov,
        choices: &[
            c("default", 0.0),
            c("70", 70.0),
            c("75", 75.0),
            c("80", 80.0),
            c("85", 85.0),
            c("90", 90.0),
            c("95", 95.0),
            c("100", 100.0),
            c("105", 105.0),
            c("110", 110.0),
            c("115", 115.0),
            c("120", 120.0),
        ],
        when: When::Now,
        env: Some("LARP_FIRST_PERSON_FOV"),
    },
    Setting {
        key: "vehicle_views",
        page: Page::Picture,
        label: "Vehicle camera views",
        about: "While driving, the first-person key (V) steps through the game's own views: close, medium and far behind the vehicle, then the driver's seat (first person). Each kind of vehicle keeps its own view. Off: the key does nothing in a vehicle, as before.",
        target: Target::VehicleViews,
        choices: SWITCH,
        when: When::Now,
        env: Some("LARP_VEHICLE_VIEWS"),
    },
    // Drawn after the Evail pack for vodka (evaildev/vodka-evail, GPL-3.0-or-later).
    Setting {
        key: "speedometer",
        page: Page::Picture,
        label: "Speedometer",
        about: "A speedometer in the lower right corner while you sit in a vehicle: speed, gear and revs in cars, speed and gear on motorcycles, knots and a compass in boats, height and climb in aircraft. Hidden on foot, in menus, on the map and in cutscenes.",
        target: Target::Speedometer,
        choices: &[c("off", 0.0), c("km/h", 1.0), c("mph", 2.0)],
        when: When::Now,
        env: Some("LARP_SPEEDOMETER"),
    },
    Setting {
        key: "perf_overlay_key",
        page: Page::Picture,
        label: "Monitoring overlay key",
        about: "The key that shows or hides the performance monitoring overlay (default F9). Change it or turn it off if a mod menu such as Menyoo DX12 uses F9.",
        target: Target::PerfKey,
        choices: &[
            c("f9", 120.0),
            c("f8", 119.0),
            c("f11", 122.0),
            c("f12", 123.0),
            c("insert", 45.0),
            c("end", 35.0),
            c("pause", 19.0),
            c("scroll lock", 145.0),
            c("off", 0.0),
        ],
        when: When::Now,
        env: Some("LARP_PERF_KEY"),
    },
    Setting {
        key: "texture_detail",
        page: Page::Picture,
        label: "Texture detail",
        about: "Streamed textures one or two levels coarser than the title asks for, at every distance: each level down takes about three quarters off the nearest textures' memory on the card. For a card whose memory fills (the VRAM row of the panel, F9).",
        target: Target::TextureDetail,
        choices: &[c("full", 0.0), c("1 level down", 1.0), c("2 levels down", 2.0)],
        when: When::Now,
        env: Some("LARP_TEXTURE_DETAIL"),
    },
    Setting {
        key: "scaling_mode",
        page: Page::Picture,
        label: "Render scale (title's)",
        about: "The title's own upscaler's render size (upscaler off) as a part of the output size, 1/1 the whole output. Default renders at 2/3: on Series S the title's upscaler takes it to the full output, on Series X only to 2/3 and the rest is stretched, so picking 2/3 is sharper there. While DLSS or FSR upscales its size is used instead.",
        // advancedGraphics.scalingMode: frame_render_ratio_by_mode_q.
        target: field(0x594, Kind::I32),
        choices: &[
            c("1/1", 0.0),
            c("1/2", 1.0),
            c("2/3", 2.0),
            c("3/4", 3.0),
            c("4/5", 4.0),
            c("5/6", 5.0),
            c("7/8", 6.0),
            c("9/10", 7.0),
            c("11/12", 8.0),
            c("14/15", 9.0),
            c("29/30", 10.0),
        ],
        when: When::Reset,
        env: None,
    },
    // No `taa` (graphics.taa at 0x4CC, the console's 2) since build 17: off, the title's
    // dithered fades and soft shadows are left unresolved and flicker, and a tester's file
    // kept it off over every reset in the title's own menu (user 12-08). A `taa` line left in
    // a file is an unknown key, ignored.
    Setting {
        key: "motion_blur",
        page: Page::Picture,
        label: "Motion blur",
        about: "The title's motion blur.",
        // advancedGraphics.motionBlur: frame_settings_apply_motion_blur.
        target: field(0x56C, Kind::Bool),
        choices: SWITCH,
        when: When::Reset,
        env: None,
    },
    Setting {
        key: "motion_blur_limit",
        page: Page::Picture,
        label: "Motion blur limit",
        about: "Longest blur, the limit of the motion blur's length (the title's default is 16).",
        // advancedGraphics.motionBlurLimit: read every frame by
        // frame_settings_apply_motion_blur.
        target: field(0x570, Kind::F32),
        choices: &[c("4", 4.0), c("8", 8.0), c("12", 12.0), c("16", 16.0), c("24", 24.0), c("32", 32.0)],
        when: When::Now,
        env: None,
    },
    Setting {
        key: "motion_blur_scale",
        page: Page::Picture,
        label: "Motion blur scale",
        about: "Strength of the motion blur, a factor on its length (the title's default is 1).",
        target: field(0x574, Kind::F32),
        choices: &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0)],
        when: When::Now,
        env: None,
    },
    Setting {
        key: "gamma",
        page: Page::Picture,
        label: "Gamma",
        about: "The picture's gamma, 2.4 at the title's default of 15 (gamma x 0.0533 + 1.6).",
        // graphics.gamma: frame_render_settings_init_q at the renderer's
        // start, and frame_settings_listener_gamma_q, a listener of the
        // settings manager's, at every apply that changes it.
        target: field(0x490, Kind::U32),
        choices: &[
            c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("5", 5.0), c("6", 6.0), c("7", 7.0),
            c("8", 8.0), c("9", 9.0), c("10", 10.0), c("11", 11.0), c("12", 12.0), c("13", 13.0), c("14", 14.0),
            c("15", 15.0), c("16", 16.0), c("17", 17.0), c("18", 18.0), c("19", 19.0), c("20", 20.0), c("21", 21.0),
            c("22", 22.0), c("23", 23.0), c("24", 24.0), c("25", 25.0), c("26", 26.0), c("27", 27.0), c("28", 28.0),
            c("29", 29.0), c("30", 30.0),
        ],
        when: When::Now,
        env: None,
    },
    Setting {
        key: "graphics_preset",
        page: Page::Picture,
        label: "Graphics preset",
        about: "The title's shadow, subsurface, lighting, reflection and ray-tracing qualities together: console (the Series X values) or high. Custom leaves each to its own option, as does a change of one of them in the game's Settings. At default: the title's own values (console); a value set in settings.ini keeps its own.",
        // Before the ray-tracing quality and the fields' own options, which
        // win over it where set (they are put in after it).
        target: Target::Preset { fields: PRESET_FIELDS, rows: PRESET_ROWS },
        // No ultra (owner 12-18: "the ultra preset remove it"): PRESET_ROWS keeps its row, unused; a saved
        // `ultra` is not a value any more and leaves the title its own.
        choices: &[c("console", 0.0), c("high", 1.0), c("custom", -1.0)],
        when: When::Reset,
        env: Some("LARP_GRAPHICS_PRESET"),
    },
    Setting {
        key: "rt_quality",
        page: Page::Picture,
        label: "Ray-tracing quality",
        about: "The title's ray-traced reflections, global illumination, lighting and ray-traced shadows together: console (the Series X values), high or ultra.",
        // The fields, in order: reflection_quality, global_illumination_quality,
        // lighting_quality, rt_directional_shadows, rt_local_shadows,
        // rt_lod_light_shadows, bvh_quality, mirror_quality (the untested
        // page's offsets). The Series X values, read from the title's block
        // at its first apply (run rtu1, 2026-12-06): reflections low, global
        // illumination medium, lighting medium, ray-traced sun and local
        // shadows low, distant lights off, structures high, mirrors high.
        // The title's restart list holds the reflections, the global
        // illumination and the mirrors: a change goes by the frame reset.
        target: Target::Preset { fields: RT_FIELDS, rows: RT_ROWS },
        choices: &[c("console", 0.0), c("high", 1.0), c("ultra", 2.0)],
        when: When::Reset,
        env: Some("LARP_RT_QUALITY"),
    },
    Setting {
        key: "refresh_rate",
        page: Page::Picture,
        label: "Refresh rate",
        about: "The display's refresh rate while the game runs (the desktop's own comes back when it ends). Without G-SYNC or VRR active each frame stays up a whole number of refreshes: pick a rate the frame rate divides evenly (120 Hz with a 40 or 60 cap, 144 Hz with 48 or 72) for even motion; at a rate it does not divide, frames alternate between longer and shorter and camera turns judder. A rate the display does not list takes the nearest it does.",
        target: Target::RefreshRate,
        choices: &[
            c("desktop", 0.0),
            c("60", 60.0),
            c("100", 100.0),
            c("120", 120.0),
            c("144", 144.0),
            c("165", 165.0),
            c("170", 170.0),
            c("240", 240.0),
        ],
        when: When::Now,
        env: Some("LARP_REFRESH_RATE"),
    },
    Setting {
        key: "sync_interval",
        page: Page::Picture,
        label: "Sync interval",
        about: "Display refreshes a frame; it sets the frame rate only while the frame-rate cap is 0.",
        // video.vSync: frame_settings_target_fps.
        target: field(0x664, Kind::U32),
        choices: &[c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0)],
        when: When::Reset,
        env: None,
    },
    untested("desired_fps", "Desired frame rate", "A frame rate the title keeps beside the cap; no reader of it was found.", 0x49c, Kind::U32, &[c("30", 30.0), c("40", 40.0), c("60", 60.0)], When::Now),
    untested("directional_shadow_quality", "Sun shadow quality", "Quality of the sun's shadows.", 0x4a0, Kind::I32, QUALITY, When::Reset),
    untested("global_illumination_quality", "Global illumination quality", "Quality of the global illumination.", 0x4a8, Kind::I32, QUALITY, When::Reset),
    untested("graphics_quality_preset", "Graphics quality preset", "The title's graphics preset number; no reader of it was found.", 0x4ac, Kind::F32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0)], When::Now),
    untested("lighting_quality", "Lighting quality", "Quality of the lighting.", 0x4b4, Kind::I32, QUALITY, When::Now),
    untested("local_shadow_quality", "Local shadow quality", "Quality of the shadows of local lights.", 0x4b8, Kind::I32, QUALITY, When::Reset),
    untested("mirror_quality", "Mirror quality", "Quality of mirror reflections.", 0x4bc, Kind::I32, QUALITY, When::Reset),
    untested("particle_quality", "Particle quality", "Quality of particles.", 0x4c0, Kind::I32, QUALITY, When::Now),
    untested("reflection_quality", "Reflection quality", "Quality of reflections.", 0x4c4, Kind::I32, QUALITY, When::Reset),
    untested("subsurface_scatter_quality", "Subsurface scattering", "Quality of subsurface scattering (skin and the like).", 0x4c8, Kind::I32, QUALITY, When::Reset),
    untested("tessellation", "Tessellation", "Tessellation level.", 0x4d0, Kind::I32, QUALITY, When::Now),
    untested("texture_quality", "Texture quality", "Texture quality; no reader of it was found.", 0x4d4, Kind::I32, QUALITY, When::Now),
    untested("volumetrics_quality", "Volumetrics quality", "Quality of volumetric effects (fog, light shafts).", 0x4d8, Kind::I32, QUALITY, When::Now),
    untested("water_quality", "Water quality", "Quality of water.", 0x4dc, Kind::I32, WATER_QUALITY, When::Now),
    untested("async_compute_enabled", "Asynchronous compute", "Lets the title run work on its asynchronous compute queue.", 0x4f0, Kind::Bool, SWITCH, When::Now),
    untested("alpha_transmission", "Light through thin surfaces", "Quality of light through thin surfaces (leaves, cloth).", 0x4f4, Kind::I32, QUALITY, When::Now),
    untested("bvh_quality", "Ray-tracing structure quality", "Quality of the ray-tracing structures.", 0x4f8, Kind::I32, QUALITY, When::Now),
    untested("damage_models_enabled", "Damage models", "Damage models of vehicles and objects.", 0x4fc, Kind::Bool, SWITCH, When::Now),
    untested("decal_quality", "Decal quality", "Quality of decals.", 0x500, Kind::I32, QUALITY, When::Now),
    untested("decoration_resolution_shift", "Decoration texture shift", "Resolution of decoration textures, as a power-of-two shift down.", 0x504, Kind::I32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0)], When::Reset),
    untested("deepsurface_quality", "Deep surface quality", "Quality of deep surfaces (snow, mud, sand that deforms).", 0x508, Kind::I32, QUALITY, When::Reset),
    untested("directional_screen_space_shadow_quality", "Sun screen-space shadows", "Quality of the sun's screen-space shadows.", 0x50c, Kind::F32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0)], When::Now),
    untested("fur_display_quality", "Fur display quality", "Quality of fur.", 0x514, Kind::I32, QUALITY, When::Now),
    untested("grass_lod", "Grass detail distance", "Distance scale of grass detail.", 0x518, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("hair_gpu_memory_budget", "Hair memory budget", "Memory budget of hair on the card.", 0x51c, Kind::I32, QUALITY, When::Now),
    untested("hair_simulation_quality", "Hair simulation quality", "Quality of the hair simulation.", 0x520, Kind::I32, QUALITY, When::Now),
    untested("lod_scale", "Object detail distance", "Distance scale of object detail.", 0x524, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("tex_lod_scale_global", "Texture distance, all", "Texture detail distance scale, all textures.", 0x528, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("tex_lod_scale_mat_high", "Texture distance, high mat.", "Texture detail distance scale, high-detail materials.", 0x52c, Kind::F32, &[c("0.0625", 0.0625), c("0.125", 0.125), c("0.1875", 0.1875), c("0.25", 0.25), c("0.375", 0.375), c("0.5", 0.5), c("1", 1.0)], When::Now),
    untested("tex_lod_scale_mat_med", "Texture distance, medium mat.", "Texture detail distance scale, medium-detail materials.", 0x530, Kind::F32, &[c("0.125", 0.125), c("0.25", 0.25), c("0.375", 0.375), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("2", 2.0)], When::Now),
    untested("tex_lod_scale_mat_low", "Texture distance, low mat.", "Texture detail distance scale, low-detail materials.", 0x534, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("tex_lod_scale_buildings", "Texture distance, buildings", "Texture detail distance scale, buildings.", 0x538, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("tex_lod_scale_objects", "Texture distance, objects", "Texture detail distance scale, objects.", 0x53c, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("tex_lod_scale_hd", "Texture distance, HD models", "Texture detail distance scale, high-detail models.", 0x540, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("tex_lod_scale_orphan_hd", "Texture distance, lone HD", "Texture detail distance scale, high-detail models without a parent.", 0x544, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("tex_lod_scale_lod", "Texture distance, distant", "Texture detail distance scale, distant models.", 0x548, Kind::F32, &[c("0.5", 0.5), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("8", 8.0)], When::Now),
    untested("tex_lod_scale_slod1", "Texture distance, far 1", "Texture detail distance scale, far models, level 1.", 0x54c, Kind::F32, &[c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("6", 6.0), c("8", 8.0), c("16", 16.0)], When::Now),
    untested("tex_lod_scale_slod2", "Texture distance, far 2", "Texture detail distance scale, far models, level 2.", 0x550, Kind::F32, &[c("2", 2.0), c("4", 4.0), c("6", 6.0), c("8", 8.0), c("12", 12.0), c("16", 16.0), c("32", 32.0)], When::Now),
    untested("tex_lod_scale_slod3", "Texture distance, far 3", "Texture detail distance scale, far models, level 3.", 0x554, Kind::F32, &[c("4", 4.0), c("8", 8.0), c("12", 12.0), c("16", 16.0), c("24", 24.0), c("32", 32.0), c("64", 64.0)], When::Now),
    untested("tex_lod_scale_slod4", "Texture distance, far 4", "Texture detail distance scale, far models, level 4.", 0x558, Kind::F32, &[c("8", 8.0), c("16", 16.0), c("24", 24.0), c("32", 32.0), c("48", 48.0), c("64", 64.0), c("128", 128.0)], When::Now),
    untested("small_cull_threshold", "Small object cull size", "Size under which small objects are not drawn.", 0x55c, Kind::F32, &[c("0", 0.0), c("0.5", 0.5), c("1", 1.0), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("max_tex_upgrades_per_frame", "Texture upgrades a frame", "Texture detail upgrades the streamer makes a frame at most.", 0x560, Kind::I32, &[c("1", 1.0), c("2", 2.0), c("5", 5.0), c("10", 10.0), c("20", 20.0), c("40", 40.0)], When::Now),
    untested("texture_streaming_quality", "Texture streaming quality", "Quality of texture streaming.", 0x564, Kind::I32, QUALITY, When::Now),
    untested("lens_flares_screen_res_div_exponent", "Lens flare resolution shift", "Resolution of lens flares, as a power-of-two division of the screen.", 0x568, Kind::I32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0)], When::Now),
    untested("ped_max_texture_quality", "People texture limit", "Highest texture quality of people.", 0x57c, Kind::I32, QUALITY, When::Now),
    untested("ped_prop_max_texture_quality", "People props texture limit", "Highest texture quality of people's props.", 0x580, Kind::I32, QUALITY, When::Now),
    untested("pom_quality", "Parallax occlusion quality", "Quality of parallax occlusion mapping.", 0x584, Kind::I32, QUALITY, When::Now),
    untested("rt_directional_shadows", "Ray-traced sun shadows", "Ray-traced shadows of the sun.", 0x588, Kind::I32, QUALITY, When::Now),
    untested("rt_local_shadows", "Ray-traced local shadows", "Ray-traced shadows of local lights.", 0x58c, Kind::I32, QUALITY, When::Now),
    untested("rt_lod_light_shadows", "Ray-traced distant lights", "Ray-traced shadows of distant lights.", 0x590, Kind::Bool, SWITCH, When::Now),
    // No `rt_dynamic_shadows` (0x591, the console's on) since build 17: off, cars and
    // people lose their shadows (a tester's screenshots, 12-08).
    untested("shadow_alpha_shadow_quality", "See-through shadow quality", "Quality of shadows of see-through surfaces.", 0x59c, Kind::I32, QUALITY, When::Now),
    untested("shadow_alpha_tinted_shadows", "Tinted see-through shadows", "Tinted shadows of see-through surfaces.", 0x5a0, Kind::Bool, SWITCH, When::Now),
    untested("shadow_grass_shadows", "Grass shadows", "Quality of grass shadows.", 0x5a4, Kind::I32, QUALITY, When::Now),
    untested("shadow_long_shadows", "Long shadows", "Long shadows.", 0x5a8, Kind::Bool, SWITCH, When::Now),
    untested("shadow_particle_shadows", "Particle shadows", "Shadows of particles.", 0x5a9, Kind::Bool, SWITCH, When::Now),
    untested("shadow_soft_shadows", "Soft shadows", "Soft shadows.", 0x5ac, Kind::I32, QUALITY, When::Reset),
    untested("sharpen_intensity", "Sharpening strength (adv.)", "A second sharpening strength, of the advanced part; no reader of it was found.", 0x5b4, Kind::F32, &[c("0", 0.0), c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.25", 1.25), c("1.5", 1.5), c("2", 2.0)], When::Now),
    untested("ssro_sample_count", "Screen-space samples", "Samples of the screen-space reflection and occlusion.", 0x5b8, Kind::I32, &[c("1", 1.0), c("2", 2.0), c("4", 4.0), c("8", 8.0)], When::Now),
    untested("transfer_queues_enabled", "Transfer queues", "Lets the title use its transfer queues.", 0x5c4, Kind::Bool, SWITCH, When::Now),
    untested("tree_quality", "Tree quality", "Quality of trees.", 0x5c8, Kind::I32, QUALITY, When::Now),
    untested("tree_tessellation_enabled", "Tree tessellation", "Tessellation of trees.", 0x5cc, Kind::Bool, SWITCH, When::Now),
    untested("imposter_quality", "Imposter quality", "Quality of imposters (flat stand-ins for distant objects).", 0x5d0, Kind::I32, QUALITY, When::Now),
    untested("vehicle_lod_bias", "Vehicle detail bias", "Detail bias of vehicles.", 0x5d4, Kind::F32, &[c("-1", -1.0), c("-0.5", -0.5), c("0", 0.0), c("0.5", 0.5), c("1", 1.0)], When::Now),
    untested("vehicle_max_texture_quality", "Vehicle texture limit", "Highest texture quality of vehicles.", 0x5d8, Kind::I32, QUALITY, When::Now),
    untested("vehicle_hd_count", "High-detail vehicles", "Vehicles in high detail at once.", 0x5dc, Kind::I32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("6", 6.0), c("8", 8.0)], When::Now),
    untested("volumetrics_lighting_quality", "Volumetric lighting quality", "Quality of the lighting of volumetric effects.", 0x5e0, Kind::I32, QUALITY, When::Reset),
    untested("volumetrics_raymarch_resolution_unclamped", "Volumetric full resolution", "Ray marching of volumetric effects at an unclamped resolution.", 0x5e8, Kind::Bool, SWITCH, When::Reset),
    untested("water_lighting_quality", "Water lighting quality", "Quality of the lighting of water.", 0x5ec, Kind::I32, QUALITY, When::Reset),
    untested("water_reflection_res_x", "Water reflection width", "Width of the water reflection.", 0x5f0, Kind::I32, &[c("256", 256.0), c("512", 512.0), c("1024", 1024.0), c("2048", 2048.0)], When::Now),
    untested("water_reflection_res_y", "Water reflection height", "Height of the water reflection.", 0x5f4, Kind::I32, &[c("128", 128.0), c("256", 256.0), c("512", 512.0), c("1024", 1024.0)], When::Now),
    untested("water_reflection_ssr", "Water screen-space reflection", "Screen-space reflections on water.", 0x5f8, Kind::Bool, SWITCH, When::Now),
    untested("water_simulation_quality", "Water simulation quality", "Quality of the water simulation.", 0x604, Kind::I32, QUALITY, When::Reset),
    untested("water_surface_wave_sim_quality", "Water wave simulation", "Quality of the water surface wave simulation.", 0x608, Kind::I32, QUALITY, When::Now),
    untested("water_tessellation_quality", "Water tessellation", "Tessellation of water.", 0x60c, Kind::I32, QUALITY, When::Now),
    untested("weapon_max_texture_quality", "Weapon texture limit", "Highest texture quality of weapons.", 0x610, Kind::I32, QUALITY, When::Now),
    untested("world_height_shadow_quality", "Height-map shadow quality", "Quality of the world height-map shadows.", 0x614, Kind::F32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0)], When::Now),
    untested("map_msaa", "Map multisampling", "Multisampling of the map.", 0x618, Kind::Bool, SWITCH, When::Now),
    untested("vrs_enabled", "Variable-rate shading", "Variable-rate shading.", 0x619, Kind::Bool, SWITCH, When::Now),
    untested("timecycle_quality", "Time-of-day quality", "Quality of the time-of-day effects.", 0x61c, Kind::I32, QUALITY, When::Now),
    // The graphics tab's rows of restart-list fields that had no option: an
    // option each, so a change made in the tab can wait in the file for
    // the next start (`larp_hle::settings::screen_set`). Their names are
    // the parser's or read from where the title uses them.
    untested("ambient_lighting_quality", "Ambient lighting quality", "Quality of the ambient (sky and bounce) lighting.", 0x494, Kind::I32, QUALITY, When::Reset),
    untested("hair_quality", "Hair quality", "Quality of hair.", 0x4b0, Kind::I32, QUALITY, When::Reset),
    untested("particle_lighting_quality", "Particle lighting quality", "Quality of the lighting of particles (smoke, sparks, dust).", 0x578, Kind::I32, QUALITY, When::Reset),
    untested("unnamed_quality_598", "Unnamed quality setting", "A quality setting of the title's whose name is not known.", 0x598, Kind::I32, QUALITY, When::Reset),
    untested("terrain_quality", "Terrain quality", "Quality of the terrain.", 0x5bc, Kind::I32, QUALITY, When::Reset),
    untested("terrain_shadow_quality", "Terrain shadow quality", "Quality of the terrain's shadows.", 0x5c0, Kind::I32, QUALITY, When::Reset),
    untested("volumetrics_raymarch_quality", "Volumetric ray-march quality", "Steps of the ray marching of volumetric effects (fog, light shafts).", 0x5e4, Kind::I32, QUALITY, When::Reset),
    untested("water_reflection_quality", "Water reflection quality", "Quality of reflections on water.", 0x5fc, Kind::I32, QUALITY, When::Reset),
    untested("water_refraction_quality", "Water refraction quality", "Quality of what is seen through water.", 0x600, Kind::I32, QUALITY, When::Reset),
    untested("manual_mip_bias", "Texture level bias", "Texture level bias added by hand (below 0 sharper, above 0 blurrier).", 0x620, Kind::F32, &[c("-2", -2.0), c("-1", -1.0), c("-0.5", -0.5), c("0", 0.0), c("0.5", 0.5), c("1", 1.0)], When::Now),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn named(key: &str) -> &'static Setting {
        SETTINGS.iter().find(|s| s.key == key).expect("an option")
    }

    #[test]
    fn fields_the_screen_holds_wait_for_the_next_start_in_the_menu_too() {
        for key in ["shadow_alpha_tinted_shadows", "shadow_particle_shadows", "lighting_quality", "bvh_quality", "async_compute_enabled", "transfer_queues_enabled", "rt_local_shadows", "graphics_preset", "rt_quality", "reflection_quality"] {
            assert!(matches!(named(key).when_running(), When::Start(_)), "{key}");
            assert!(!named(key).at_launch(), "{key} stays in the file and the menu");
        }
        assert_eq!(named("shadow_soft_shadows").when_running(), When::Reset);
        assert_eq!(named("tessellation").when_running(), When::Now);
        assert!(matches!(named("resolution").when_running(), When::Start(_)));
    }
}
