//! The layer's settings for the title (`larp_game::settings`): the
//! settings file beside the saves, the values it gives put into the
//! title's settings blocks at the title's own points, and the menu over
//! the game that changes them (F10, [`input`]).
//!
//! How a value reaches the title: at the entry of every
//! `frame_settings_mgr_apply` ([`applying`]), the block the title is about
//! to make current gets every value of ours, so the boot apply has them
//! before anything reads them. What this run puts in is fixed at the start
//! for an option that takes effect at the next start. An option that takes
//! effect while the title runs is changed the way the title's menu pages
//! change a setting: at the entry of the condition of the settings
//! manager's update ([`asking`]), which the title asks every frame, a copy
//! of the current block with the new value goes to the manager's set. The set keeps it as
//! pending, which the update then commits through the apply, or, for a
//! field of the title's restart list, as restart-pending with a frame
//! reset asked for, which the render thread commits at its next frame
//! boundary before it makes the renderer's resources again
//! (`larp_game::settings::When::Reset`).
//!
//! An option the title takes only at its start (the output size) is given
//! at the launch by its environment variable and is in neither the file nor
//! the menu (`larp_game::settings::Setting::at_launch`).

mod file;
mod keytab;
mod menu;
pub mod gfxtab;
pub mod nativetabs;
pub mod gfxtext;
pub mod steppers;
pub mod titlemenu;
pub mod firstperson;
pub mod vehcam;
pub mod hidden;
pub(crate) mod sweep;
mod reads;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use larp_game::hooks::SettingsManager;
use larp_game::settings::{BLOCK_SIZE, Kind, Page, RESTART_LIST, SETTINGS, Setting, TAB_AT_START, Target, When, size, size_of};

pub use menu::{BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RIGHT, TOGGLE, UP, input};

/// An option's value: one of its choices, or `None`, the title's own (the
/// layer's, for one of the layer's options).
type Pick = Option<usize>;

struct Opt {
    def: &'static Setting,
    /// The file's value.
    wanted: Pick,
    /// What this run puts into the title: the file's value at the start for
    /// an option that takes effect at the next start, the last one given to
    /// the title for one that takes effect at once.
    running: Pick,
    /// A change of an option that takes effect at once, waiting for the
    /// manager's next update.
    queued: Option<Pick>,
    /// The title's own value as its blocks carry it where ours is not in
    /// them (read at its first apply for every option).
    title: Option<f64>,
    /// The environment's value, when a variable fixes the option: its text
    /// and the number.
    env: Option<(String, f64)>,
    /// The launcher's choice for this PC (`LARP_AUTO_SETTINGS`, [`auto_picks`]):
    /// what the option runs with while the file says `default`. The file's
    /// value and F10 win over it; it fixes nothing.
    auto: Pick,
}

impl Opt {
    /// The number this run writes, if any.
    fn written(&self) -> Option<f64> {
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.or(self.auto).map(|i| self.def.choices[i].value))
    }

    /// When a change takes effect in this run. One of the layer's own
    /// options does not go through the title's settings manager.
    fn when(&self, live: bool) -> When {
        match self.def.when_running() {
            When::Now | When::Reset if !live && self.def.target.in_block() => {
                When::Start("no hook of the condition of the settings manager's update")
            }
            When::Reset if matches!(self.def.target, Target::Upscaler | Target::UpscalerScale | Target::RenderFloor) && !larp_gpu::dlss::live() => {
                When::Start("neither DLSS nor FSR is there, or no hook of the title's frame reset")
            }
            w => w,
        }
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => self.def.choices[i].text.to_owned(),
            None if let Some(a) = self.auto => format!("default (auto for this PC: {})", self.def.choices[a].text),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None => match self.title {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    /// A number as its choice's text if one has it.
    fn number(&self, v: f64) -> String {
        if let Some(c) = self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
            return c.text.to_owned();
        }
        if let Target::OutputSize { .. } = self.def.target {
            let (w, h) = size_of(v);
            return format!("{w}x{h}");
        }
        // A mode whose fields hold no row's values (set one by one).
        if let Target::Preset { .. } = self.def.target
            && v < 0.0
        {
            return "custom".to_owned();
        }
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    menu: menu::Menu,
    /// The title's settings manager as the hooks found it, and whether its
    /// update is hooked (changes at once).
    manager: Option<&'static SettingsManager>,
    live: bool,
    /// The title's first apply was seen.
    applied: bool,
    /// The block the last apply brought, as it came ([`watch`]).
    last_block: Option<Vec<u8>>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// A change waits for the manager's update: the one thing the update's
/// hook reads while none does.
static QUEUED: AtomicBool = AtomicBool::new(false);

/// Motion blur under frame generation (`LARP_FG_MOTION_BLUR=1`; port of
/// skuza-oss/vodka PR 4580, GPL-3.0): the title's blur is as long as one of
/// its frames, and frame generation shows each of them as `n + 1` pictures,
/// the generated ones interpolated from the blurred colour with the
/// unblurred motion vectors. The smear crosses the edges the vectors keep
/// sharp, which the generation draws out into double and triple copies
/// behind whatever the camera follows at speed (a driven vehicle). So while
/// `n` frames are asked to be generated to each, the blur's scale (the
/// file's or the title's) is divided by `n + 1`: the blur of one shown
/// picture.
const BLUR_SCALE_KEY: &str = "motion_blur_scale";
/// The divisor the title's current block was given (0: none yet, before
/// the title's first apply; 1: unscaled).
static BLUR_DIVISOR_PUT: AtomicU32 = AtomicU32::new(0);
/// The bits of the scaled value last written, so an apply does not take
/// it for the title's own (0: none written).
static BLUR_PUT_BITS: AtomicU32 = AtomicU32::new(0);

fn blur_scaling_on_by(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

fn blur_scaling_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = blur_scaling_on_by(std::env::var("LARP_FG_MOTION_BLUR").ok().as_deref());
        if on {
            println!(
                "settings       motion blur divided by the pictures shown of each frame under frame generation (LARP_FG_MOTION_BLUR=1)"
            );
        }
        on
    })
}

/// What the blur's scale is divided by now: from the frame generation
/// asked for, not the one running (0 in the menus, on with the first
/// gameplay frame: following it would apply the title's whole block again
/// at that frame, which rebuilds its post effects).
fn blur_divisor() -> u32 {
    if blur_scaling_on() { larp_gpu::dlssfg::asked_each() + 1 } else { 1 }
}

/// The blur's scale for a divisor.
fn scaled_blur(base: f64, divisor: u32) -> f64 {
    base / f64::from(divisor.max(1))
}

/// Frame generation was turned on, off or to another count since the
/// title's block was last given the blur.
fn blur_due() -> bool {
    let put = BLUR_DIVISOR_PUT.load(Ordering::Relaxed);
    put != 0 && put != blur_divisor()
}

/// Puts the blur's scale for the current divisor into `block`, if there is
/// one to put (a divisor other than 1, or one put before to take back);
/// the divisor it put, if it did.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn put_blur(block: *mut u8, opts: &[Opt]) -> Option<u32> {
    let divisor = blur_divisor();
    // Settled for this divisor even when nothing can be put, so the
    // manager's condition does not try again every frame.
    BLUR_DIVISOR_PUT.store(divisor, Ordering::Relaxed);
    if divisor == 1 && BLUR_PUT_BITS.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let o = opts.iter().find(|o| o.def.key == BLUR_SCALE_KEY)?;
    let base = o.written().or(o.title)?;
    let v = scaled_blur(base, divisor);
    // SAFETY: the caller's block; the option is a field inside it.
    unsafe { put(block, o.def.target, v) };
    BLUR_PUT_BITS.store(if divisor == 1 { 0 } else { (v as f32).to_bits() }, Ordering::Relaxed);
    Some(divisor)
}

/// Output size accepted by the title's own upscaler on each console profile:
/// `3840x2160` on Series X (TAA2) and `1920x1080` on Series S (shipping FSR 4,
/// which asserts `maxUpscaleSize must be 1920x1080`).
pub const fn console_output_size(console: crate::console::Console) -> (u32, u32) {
    match console {
        crate::console::Console::SeriesX => (3840, 2160),
        crate::console::Console::SeriesS => (1920, 1080),
    }
}

/// Decision for the title's output size at its first settings apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputSizeDecision {
    /// Leave the title's block value untouched.
    KeepTitle,
    /// Write `size` into the title's settings block (DLSS or FSR answers).
    Write((u32, u32)),
    /// Neither DLSS nor FSR answers: keep the title's block value, which already
    /// matches the console's own output size, instead of writing `requested`.
    KeptConsoleOwn { console: (u32, u32), requested: (u32, u32) },
    /// Neither DLSS nor FSR answers and the title's block held a different size
    /// (e.g. saved by an earlier DLSS/FSR run or the other console profile):
    /// force the console's own output size so the title's own upscaler accepts it.
    ForcedConsoleOwn { console: (u32, u32), was: (u32, u32) },
}

/// Decides what output size goes into the title's settings block at its first apply.
fn decide_first_output_size(
    console: crate::console::Console,
    upscaler_answers: bool,
    title_was: (u32, u32),
    requested: Option<(u32, u32)>,
) -> OutputSizeDecision {
    if upscaler_answers {
        return match requested {
            Some(req) => OutputSizeDecision::Write(req),
            None => OutputSizeDecision::KeepTitle,
        };
    }
    let native = console_output_size(console);
    if title_was == native {
        match requested {
            Some(req) if req != native => OutputSizeDecision::KeptConsoleOwn { console: native, requested: req },
            _ => OutputSizeDecision::KeepTitle,
        }
    } else {
        OutputSizeDecision::ForcedConsoleOwn { console: native, was: title_was }
    }
}

/// The output size was kept at the console's own at the title's first apply:
/// neither DLSS nor FSR answers, and the title's own upscaler takes only its
/// console's output size ([`applying`]).
static OWN_SIZE_KEPT: AtomicBool = AtomicBool::new(false);

/// The output size this run is not the title's console size (ours was put in): the title's
/// own upscaler cannot be chosen then (the menu refuses it, `menu::change`).
fn output_is_ours(s: &State) -> bool {
    let native = console_output_size(crate::console::current());
    let run = *RUN_OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    if run != (0, 0) {
        return run != native;
    }
    !OWN_SIZE_KEPT.load(Ordering::Relaxed)
        && s.opts.iter().any(|o| {
            matches!(o.def.target, Target::OutputSize { .. })
                && o.written().is_some_and(|v| size_of(v) != native)
        })
}

thread_local! {
    /// This thread is in [`asking`]'s call of the manager's set: the set is
    /// the layer's, not the title's Settings screen's ([`screen_set`]).
    static GIVING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(value))
    {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4)
        .map(Some)
}

/// The primary screen's mode in its own pixels (the display's mode, which
/// Windows' scaling of text and windows does not change).
fn screen_size() -> Option<(u32, u32)> {
    use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    // SAFETY: DEVMODEW is plain data; its size is set as the call asks.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: a query of the current mode of the primary display into `mode`.
    let ok = unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) };
    (ok != 0 && mode.dmPelsWidth > 0 && mode.dmPelsHeight > 0).then_some((mode.dmPelsWidth, mode.dmPelsHeight))
}

/// The largest of the title's output sizes (`choices`) that fits a
/// `width` x `height` screen: the screen's own size where the title lists
/// it. Its text and value.
fn native_output(choices: &[larp_game::settings::Choice], width: u32, height: u32) -> Option<(&'static str, f64)> {
    choices
        .iter()
        .filter(|c| {
            let (w, h) = size_of(c.value);
            w <= width && h <= height
        })
        .max_by_key(|c| {
            let (w, h) = size_of(c.value);
            u64::from(w) * u64::from(h)
        })
        .map(|c| (c.text, c.value))
}

/// The environment's value for `s`, if a variable fixes it.
fn env(s: &Setting) -> Option<(String, f64)> {
    let var = s.env?;
    // The output size: unset, `default` or `native` is the screen's own
    // size (`native_output`), so the picture reaches it pixel for pixel;
    // `title` keeps the title's saved one (3840x2160 on a Series X).
    if let Target::OutputSize { .. } = s.target {
        let text = std::env::var(var).unwrap_or_default();
        let t = text.trim();
        if t.eq_ignore_ascii_case("title") {
            return None;
        }
        if t.is_empty() || t.eq_ignore_ascii_case("native") || t.eq_ignore_ascii_case("default") {
            let (w, h) = screen_size()?;
            let (text, value) = native_output(s.choices, w, h)?;
            return Some((format!("native {text} (screen {w}x{h})"), value));
        }
    }
    let text = std::env::var(var).ok()?;
    let value = match s.target {
        // The console's render size (0, `console`), or a part of the
        // output's.
        Target::UpscalerScale => match text.trim() {
            t if t.eq_ignore_ascii_case("console") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.33..=1.0).contains(v)),
        },
        Target::Field { .. } => text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|r| (1..=1000).contains(r))
            .map(f64::from),
        // One of the option's own values, by its text, or its number; off
        // also leaves the title's upscaler unhooked
        // (`larp_gpu::dlss::wanted`).
        // auto (0), or frames a second.
        Target::FrameGenerationTarget => match text.trim() {
            t if t.eq_ignore_ascii_case("auto") || t == "0" => Some(0.0),
            t => t.parse::<u32>().ok().filter(|v| (30..=1000).contains(v)).map(f64::from),
        },
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            "3" if s.target == Target::Upscaler => Some(3.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // A strength from 0 to 1, or off.
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        // One of the option's own values, by its text.
        Target::Reflex => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // On or off, or 1 / 0 (and vodka's other words for them).
        Target::FrameWarp => larp_gpu::framewarp::Mode::parse(&text).map(|m| f64::from(m as u8)),
        // The same, or the variable's numbers: 0 none, 1 or 2 one picture
        // to each frame, 3 two, 4 three.
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            t if t.eq_ignore_ascii_case("dynamic") || t == "9" => Some(9.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // One of the mode's choices, by its text.
        Target::Preset { .. } => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // One of the title's sizes, by its text (`2560x1440`).
        Target::OutputSize { .. } => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // auto, a preset's letter, or its number.
        Target::DlssPreset => match text.trim() {
            t if t.eq_ignore_ascii_case("auto") || t == "0" => Some(0.0),
            t => match t.parse::<u32>() {
                Ok(n) if (1..=15).contains(&n) => Some(f64::from(n)),
                _ => match t.to_ascii_uppercase().as_bytes() {
                    [c @ b'A'..=b'O'] => Some(f64::from(c - b'A' + 1)),
                    _ => None,
                },
            },
        },
        // desktop (or 0), or hertz.
        Target::RefreshRate => match text.trim() {
            t if t.eq_ignore_ascii_case("desktop") || t == "0" => Some(0.0),
            t => match t.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == ' ').parse::<u32>() {
                Ok(n) if (24..=1000).contains(&n) => Some(f64::from(n)),
                _ => None,
            },
        },
        // On or off, or 1 / 0.
        Target::DepthOfField | Target::TestFixes => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // off, on or auto, or 0 / 1.
        Target::Ultrawide => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // 0 leaves it out; anything else keeps it.
        Target::HeatHaze => Some(if text.trim() == "0" { 0.0 } else { 1.0 }),
        // 1 or on: on; anything else off.
        Target::VehicleViews => Some(if matches!(text.trim().to_ascii_lowercase().as_str(), "1" | "on") { 1.0 } else { 0.0 }),
        // off (or 0), mph (or 2), else km/h.
        Target::Speedometer => Some(f64::from(crate::speedo::Unit::parse(&text) as u8)),
        // F9 (default), F8, F11, F12, Insert, End, Pause, Scroll Lock, or off.
        Target::PerfKey => crate::modules::gameinput::parse_perf_key(&text).map(f64::from),
        // default (or 0), or horizontal degrees 70 to 120.
        Target::FirstPersonFov => match text.trim() {
            t if t.eq_ignore_ascii_case("default") || t == "0" => Some(0.0),
            t => match t.trim_end_matches(|c: char| c == '°' || c.is_ascii_alphabetic() || c == ' ').parse::<f64>() {
                Ok(v) if (70.0..=120.0).contains(&v) => Some(v),
                _ => None,
            },
        },
        // On or off, or 1 / 0.
        // Off, on (the usual share), or a share up to 2.
        Target::IndoorLight => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(0.8),
            t => s
                .choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(t))
                .map(|c| c.value)
                .or_else(|| t.parse::<f64>().ok().filter(|v| (0.0..=2.0).contains(v))),
        },
        Target::LightMode => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // none (0), one of the option's own values, or a part.
        Target::RenderFloor => match text.trim() {
            t if t.eq_ignore_ascii_case("none") || t == "0" => Some(0.0),
            t => s
                .choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(t))
                .map(|c| c.value)
                .or_else(|| t.parse::<f64>().ok().filter(|v| (0.33..=1.0).contains(v))),
        },
        // The levels down, 0 to 2, or one of the option's own values.
        Target::TextureDetail => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
    };
    match value {
        Some(v) => Some((text.trim().to_owned(), v)),
        None => {
            tracing::warn!("settings: {var}={text} is not a value this option takes, not used");
            None
        }
    }
}

/// Gives the layer the value of one of its own options that takes effect
/// while the title runs (`None`: its default); nothing for the others.
fn ours(target: Target, value: Option<f64>) {
    use larp_gpu::reflex::{self, Mode};
    match target {
        Target::Reflex => reflex::set(match value {
            Some(1.0) => Mode::On,
            Some(2.0) => Mode::Boost,
            _ => Mode::Off,
        }),
        Target::FrameWarp => larp_gpu::framewarp::set_mode(larp_gpu::framewarp::Mode::from_u8(value.unwrap_or(0.0) as u8)),
        Target::FrameGeneration => {
            larp_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::Upscaler => larp_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => larp_gpu::dlss::ask_scale(value.unwrap_or(0.0)),
        Target::Sharpening => larp_gpu::sharpen::ask(value.unwrap_or(0.0)),
        Target::FrameGenerator => larp_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::FrameGenerationTarget => larp_gpu::dlssfg::ask_target(value.unwrap_or(0.0) as u32),
        Target::TextureDetail => larp_gpu::cardmem::ask_texture_drop(value.unwrap_or(0.0) as u32),
        Target::DepthOfField => larp_gpu::pipeline::set_depth_of_field(value == Some(1.0)),
        // Kept at default; read at the first translation, so this run's later asks wait for the next start.
        Target::HeatHaze => larp_gpu::shader_cache::ask_heat_haze(value != Some(0.0)),
        // Read when the process started (`larp_game::testfixes`): nothing to give while it runs.
        Target::TestFixes => {}
        // Read before the title started (`apps/larp` `ultrawide`): nothing to give while it runs.
        Target::Ultrawide => {}
        Target::FirstPersonFov => firstperson::set_fov(value.unwrap_or(0.0) as u32),
        Target::VehicleViews => vehcam::set_on(value == Some(1.0)),
        Target::Speedometer => crate::speedo::set(value),
        Target::PerfKey => crate::modules::gameinput::set_perf_key(value.map(|v| v as u8)),
        Target::DlssPreset => larp_gpu::dlss::ask_preset(value.unwrap_or(0.0) as u32),
        Target::RefreshRate => crate::refresh::ask(value.unwrap_or(0.0) as u32),
        Target::LightMode => crate::light::set(value == Some(1.0)),
        Target::IndoorLight => larp_gpu::indoor_light::ask(value),
        // At default: Light mode's while it was on at the start, else none.
        Target::RenderFloor => larp_gpu::dlss::ask_floor(value.unwrap_or_else(crate::light::render_floor)),
        Target::Field { .. } | Target::OutputSize { .. } | Target::Preset { .. } => {}
    }
}

/// How one of the layer's own options stands, where it can say: a line
/// for the menu, empty with nothing to say.
fn ours_status(target: Target) -> String {
    match target {
        Target::Reflex => larp_gpu::reflex::status(),
        Target::FrameWarp => larp_gpu::framewarp::status(),
        Target::FrameGeneration => larp_gpu::dlssfg::status(),
        Target::Upscaler | Target::UpscalerScale => larp_gpu::dlss::status(),
        Target::Sharpening => larp_gpu::sharpen::status(),
        Target::FrameGenerator | Target::FrameGenerationTarget => larp_gpu::dlssfg::status(),
        Target::TextureDetail => larp_gpu::cardmem::texture_drop_status(),
        Target::DepthOfField => larp_gpu::pipeline::depth_of_field_status(),
        Target::HeatHaze => larp_gpu::shader_cache::heat_haze_status(),
        Target::TestFixes => larp_game::testfixes::status(),
        Target::Ultrawide => match FORCED_OUTPUT.get() {
            Some((w, h)) => format!("on this run: picture {w}x{h}"),
            None => "not patched in this run".to_owned(),
        },
        Target::FirstPersonFov => firstperson::fov_status(),
        Target::VehicleViews => vehcam::status(),
        Target::Speedometer => crate::speedo::status(),
        Target::PerfKey => crate::modules::gameinput::perf_key_status(),
        Target::DlssPreset => larp_gpu::dlss::preset_status(),
        Target::RefreshRate => crate::refresh::status(),
        Target::LightMode => crate::light::status(),
        Target::IndoorLight => larp_gpu::indoor_light::status(),
        Target::RenderFloor => larp_gpu::dlss::status(),
        Target::Field { .. } | Target::OutputSize { .. } | Target::Preset { .. } => String::new(),
    }
}

/// Option `o` runs with `to` from now on, as far as this run can take it:
/// one of the layer's own options at once ([`ours`]), a field of the
/// title's at the settings manager's next update ([`asking`]), nothing for
/// one that waits for the next start. The menu's change (after the file is
/// written) and the settings sweep's ([`sweep`]). When it takes effect.
fn give(s: &mut State, o: usize, to: Pick) -> When {
    let live = s.live;
    let opt = &mut s.opts[o];
    let when = opt.when(live);
    match when {
        When::Now | When::Reset if !opt.def.target.in_block() => {
            opt.running = to;
            ours(opt.def.target, to.or(opt.auto).map(|i| opt.def.choices[i].value));
        }
        When::Now | When::Reset => {
            opt.queued = Some(to);
            QUEUED.store(true, Ordering::Release);
        }
        When::Start(_) => {}
    }
    when
}

/// The pages of options F10 shows, in its order (its last page, Keys, is
/// the mouse and keyboard's: `keytab`).
pub const MENU_PAGES: [Page; 2] = [Page::Picture, Page::Untested];

/// Whether F10 shows option `def` on page `page`: every option of the page
/// but one given at the launch alone ([`Setting::at_launch`]).
pub fn on_menu_page(def: &Setting, page: Page) -> bool {
    def.page == page && !def.at_launch()
}

/// The options F10 shows on page `page`, as indices into [`SETTINGS`] (the
/// state's options are in the same order), in F10's order.
pub fn menu_options(page: Page) -> Vec<usize> {
    (0..SETTINGS.len()).filter(|&i| on_menu_page(&SETTINGS[i], page)).collect()
}

/// Whether an option's choices are exactly off and on (an on/off switch).
pub fn is_switch(def: &Setting) -> bool {
    matches!(def.choices, [off, on] if off.value == 0.0 && on.value == 1.0 && off.text == "off" && on.text == "on")
}

/// An option of F10's as F10 shows it, read from the state, for another view
/// of the same options (the pause menu's native tabs, [`nativetabs`]).
pub struct Shown {
    /// F10's picks of the option: its default first ("default (...)",
    /// "title (...)"), then its choices.
    pub picks: Vec<String>,
    /// The file's value, as an index into `picks`.
    pub at: usize,
    /// The environment's value when a variable fixes the option for this
    /// run (until a change): its text and the variable.
    pub env: Option<(String, &'static str)>,
    /// The number the option runs with as the file (or the environment)
    /// has it, its default's resolved where it can be known: the launcher's
    /// choice for this PC, the layer's own default, or the title's value.
    pub value: Option<f64>,
    /// The number of the option's default, where it can be known.
    pub default: Option<f64>,
    /// When a change takes effect in this run.
    pub when: When,
    /// F10's line on the selected option's state: the value this run keeps
    /// while a change waits for the next start, or how the layer's option
    /// stands; empty with nothing to say.
    pub status: String,
    /// No hooks for this build: a change of one of the title's fields reaches
    /// the file only.
    pub unhooked: bool,
}

/// The default's number of option `o`, where it can be known.
fn default_value(o: &Opt) -> Option<f64> {
    if let Some(a) = o.auto {
        return Some(o.def.choices[a].value);
    }
    match o.def.target.layer_default() {
        Some(text) => o.def.choices.iter().find(|c| c.text == text).map(|c| c.value),
        None => o.title,
    }
}

/// Option `index` (into [`SETTINGS`]) as F10 shows it; `None` before the
/// settings are loaded.
pub fn shown(index: usize) -> Option<Shown> {
    let guard = state();
    let s = guard.as_ref()?;
    let o = s.opts.get(index)?;
    let picks = std::iter::once(o.text(None)).chain(o.def.choices.iter().map(|c| c.text.to_owned())).collect();
    let when = o.when(s.live);
    let status = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
        format!("This run: {}.", o.text(o.running))
    } else {
        ours_status(o.def.target)
    };
    let default = default_value(o);
    let value = match &o.env {
        Some((_, v)) => Some(*v),
        None => o.wanted.map(|i| o.def.choices[i].value).or(default),
    };
    Some(Shown {
        picks,
        at: o.wanted.map_or(0, |i| i + 1),
        env: o.env.as_ref().map(|(text, _)| (text.clone(), o.def.env.unwrap_or("the environment"))),
        value,
        default,
        when,
        status,
        unhooked: s.manager.is_none() && o.def.target.in_block(),
    })
}

/// Option `index` (into [`SETTINGS`]) set to `to` (`None`: default) the way
/// F10 sets it ([`change`]), by a view other than F10 named `from` for the
/// log. `Err`: the change was refused or the settings are not loaded, why.
pub fn set_option(index: usize, to: Option<usize>, from: &str) -> Result<(), String> {
    let mut guard = state();
    let s = guard.as_mut().ok_or("the settings are not loaded")?;
    if index >= s.opts.len() || to.is_some_and(|i| i >= s.opts[index].def.choices.len()) {
        return Err(format!("no such option or choice ({index}, {to:?})"));
    }
    change(s, index, to, from)
}

/// Options changed ([`change`]) since the title's Settings screen was last
/// built, each with what the title's current block held for it before:
/// the screen hands over its own copy of the block when it closes, which
/// would put the old values back ([`screen_set`]).
static SCREEN_CHANGES: Mutex<Vec<(usize, Option<f64>)>> = Mutex::new(Vec::new());

/// The title's Settings screen is built (again): its copy of the block
/// holds every change made before.
pub(crate) fn screen_opened() {
    SCREEN_CHANGES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The title's current settings block, while the manager is known.
fn current_block(s: &State) -> Option<*const u8> {
    let manager = MANAGER_AT.load(Ordering::Acquire);
    let m = s.manager?;
    (manager != 0).then(|| (manager + m.current_at) as *const u8)
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start. F10's change
/// (`from` "menu"), also the pause menu's native tabs' ([`set_option`]).
/// `Err`: refused, why (for the view to say).
fn change(s: &mut State, o: usize, to: Pick, from: &str) -> Result<(), String> {
    // The title's own upscaler takes only its console's output size: refused while this run's
    // size is ours (a tester's crash at 2560x1440 on a Series S, 2026-12-08).
    if matches!(s.opts[o].def.target, Target::Upscaler)
        && to.is_some_and(|i| s.opts[o].def.choices[i].value == 0.0)
        && output_is_ours(s)
    {
        println!("settings       {from}: {} off refused: the output size is not the console's", s.opts[o].def.key);
        return Err("The game's own upscaler takes only the console's output size: kept as it is.".to_owned());
    }
    let opt = &mut s.opts[o];
    if opt.wanted == to && opt.env.is_none() {
        return Ok(());
    }
    // the start's variable gives way to the player's choice for the rest of the run
    if let Some((text, _)) = opt.env.take() {
        println!("settings       {from}: {} was {text} from {}; F10's choice overrides it", opt.def.key, opt.def.env.unwrap_or("the environment"));
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    if def.target.in_block() {
        // SAFETY: the manager's current block, BLOCK_SIZE bytes.
        let before = current_block(s).and_then(|b| unsafe { get(b, def.target) });
        let mut changes = SCREEN_CHANGES.lock().unwrap_or_else(|e| e.into_inner());
        if !changes.iter().any(|&(c, _)| c == o) {
            changes.push((o, before));
        }
    }
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    let when = match give(s, o, to) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        When::Now => "at once".to_owned(),
        When::Reset => "at once, by the title's frame reset".to_owned(),
        When::Start(why) => format!("at the next start ({why})"),
    };
    let opt = &s.opts[o];
    println!("settings       {from}: {} {} -> {}, {when}; {saved}", def.key, was, opt.text(to));
    nativetabs::changed();
    Ok(())
}

/// The title's settings manager, as its update's condition was last asked
/// for ([`asking`]); 0 before.
static MANAGER_AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The title's frame reset request (`g_frame_reset_request`, a byte its
/// settings set to 1 to have the render thread run the frame reset's
/// callbacks, which make the targets, pools and passes again from the
/// current settings; the render thread sets it back to 0 after them), as
/// an address; 0 where the frame reset is not hooked.
static RESET_REQUEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The title's frame reset is hooked and its request is the byte at
/// `request` (the hooks, with the upscaler's own: `larp_gpu::dlss`).
pub fn reset_request_at(request: usize) {
    RESET_REQUEST.store(request, Ordering::Release);
}

/// A frame reset was asked for ([`ask_frame_reset`]) and its request is
/// not raised yet ([`render_frame_begins`]).
static RESET_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Has the title run its frame reset from the settings it holds now: its
/// request is raised on the render thread as that begins its next frame
/// ([`render_frame_begins`]). False where the reset is not hooked.
///
/// Raised from any other thread at any other moment, the render thread can
/// find the request only at the second of its two tests at a frame's end,
/// and the reset then runs while the update thread builds the next frame
/// with pointers the reset frees (`larp_gpu::dlss`' module comment): run
/// sw2 of the settings sweep (2026-12-08), which raised it from the sweep's
/// thread, crashed so at its second option, title+0x5387667 (a null table
/// in the cascade shadows' jobs), the crash of the tester log of
/// 2026-12-06 20:33.
fn ask_frame_reset() -> bool {
    if RESET_REQUEST.load(Ordering::Acquire) == 0 {
        return false;
    }
    RESET_WANTED.store(true, Ordering::Release);
    true
}

/// The render thread's frame begins were seen ([`render_frame_begins`]).
static RENDER_BEGINS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `LARP_FRAME_RESET_DEFER=1`: the title's own raises of its frame reset's
/// request are held for the render thread's next frame begin
/// ([`defer_frame_reset`]). Off by default: no run has tried it yet.
pub fn frame_reset_defer_wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FRAME_RESET_DEFER").is_ok_and(|v| v.trim() == "1"))
}

/// The title raises its frame reset's request (`frame_reset_raise`, which
/// the settings manager's set calls for a change of the title's restart
/// list, on the thread that hands the change over): true when the layer
/// raises it instead, on the render thread as it begins its next frame
/// ([`render_frame_begins`]); false, and the title raises it as it does,
/// before that thread's frame begins were seen, where the reset is not
/// hooked, or without `LARP_FRAME_RESET_DEFER=1` ([`frame_reset_defer_wanted`]).
///
/// Raised elsewhere, the reset can run while the update thread builds the
/// next frame (`larp_gpu::dlss`' module comment). Run sw2 of the settings
/// sweep (2026-12-08), which raised the request from the sweep's own
/// thread, crashed at its 6th reset at title+0x5387667, a null table in
/// the cascade shadows' jobs: the crash of the tester log of 2026-12-06
/// 20:33, after a change in the title's own Settings screen. Run sw3, the
/// sweep's raises on the render thread (9d4d7da), took 244 resets so, then
/// froze at the 48th of the title's own raise (a restart list change,
/// `ambient_lighting_quality` low -> medium): no frame began after that
/// reset, the DLSS feature it makes again was never made, and 20 s later
/// the title's watchdog wrote to address 0 (title+0x2215c35).
pub fn defer_frame_reset() -> bool {
    frame_reset_defer_wanted() && RENDER_BEGINS.load(Ordering::Acquire) && ask_frame_reset()
}

/// A frame reset's request waits for the render thread's next frame begin.
pub fn frame_reset_deferred() -> bool {
    RESET_WANTED.load(Ordering::Acquire)
}

/// The title's render thread begins a frame: a frame reset asked for
/// ([`ask_frame_reset`], [`defer_frame_reset`]) has its request raised,
/// here and on this thread, so that the frame's end finds it at its first
/// test (as the upscaler's change: `larp_gpu::dlss::render_frame_begins`).
pub fn render_frame_begins() {
    RENDER_BEGINS.store(true, Ordering::Release);
    let request = RESET_REQUEST.load(Ordering::Acquire);
    if request != 0 && RESET_WANTED.load(Ordering::Acquire) {
        // SAFETY: the title's global in its mapped image, a byte its own
        // code sets to 1 and its render thread reads and sets back to 0.
        unsafe { (request as *mut u8).write_volatile(1) };
        // After the byte, so that the request is never seen as neither
        // (`frame_reset_deferred`); one asked between the two is taken by
        // this reset, which reads the settings as they are when it runs.
        RESET_WANTED.store(false, Ordering::Release);
    }
}

/// Whether the title's frame reset was asked for and has not run yet.
fn frame_reset_asked() -> bool {
    let request = RESET_REQUEST.load(Ordering::Acquire);
    // SAFETY: as in `render_frame_begins`.
    request != 0
        && (RESET_WANTED.load(Ordering::Acquire) || unsafe { (request as *const u8).read_volatile() } != 0)
}

/// Whether the title's settings manager holds a change it has not made
/// current yet: a pending block (until its next update) or a
/// restart-pending one (until its frame reset). `None` before its update's
/// condition was first asked, or with no hooks.
fn manager_busy() -> Option<bool> {
    let manager = MANAGER_AT.load(Ordering::Acquire);
    if manager == 0 {
        return None;
    }
    let m = state().as_ref()?.manager?;
    // SAFETY: the manager's flag bytes (offsets of the table); the manager
    // lives as long as the title.
    Some(unsafe {
        ((manager + m.pending_flag_at) as *const u8).read_volatile() != 0
            || ((manager + m.restart_flag_at) as *const u8).read_volatile() != 0
    })
}

/// Writes the file's text, through a new file put in its place.
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("ini.new");
    std::fs::write(&new, text)?;
    std::fs::rename(&new, path)
}

/// The launcher's choices for this PC (`LARP_AUTO_SETTINGS`: `key=value`
/// separated by commas, a value as the file takes it) into the options'
/// [`Opt::auto`]: the layer's own options only (the title's fields go through
/// its settings blocks, where a value nobody chose would be taken for the
/// player's). The lines for what is left out.
fn auto_picks(text: Option<&str>, opts: &mut [Opt]) -> Vec<String> {
    let mut said = Vec::new();
    for item in text.unwrap_or("").split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let Some((key, value)) = item.split_once('=') else {
            said.push(format!("`{item}` is not key=value, ignored"));
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let Some(o) = opts.iter_mut().find(|o| o.def.key == key) else {
            said.push(format!("unknown key `{key}`, ignored"));
            continue;
        };
        if o.def.target.in_block() || o.def.at_launch() {
            said.push(format!("{key} is the title's, not given this way; ignored"));
            continue;
        }
        match parse(o.def, value) {
            Some(Some(i)) => o.auto = Some(i),
            _ => said.push(format!("`{value}` is not a value of {key}, ignored")),
        }
    }
    said
}

/// Decodes a settings file's bytes: UTF-16 LE/BE by its byte order mark,
/// else UTF-8 with invalid bytes replaced, and without a leading BOM
/// (larpcity/larp #1730). Avoids silently falling back to defaults and wiping
/// `settings.ini` when saved in UTF-16 or an ANSI code page.
fn decode_text(bytes: &[u8]) -> String {
    let text = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    match text.strip_prefix('\u{FEFF}') {
        Some(rest) => rest.to_owned(),
        None => text,
    }
}

fn read_text(path: &Path) -> std::io::Result<String> {
    Ok(decode_text(&std::fs::read(path)?))
}

/// Reads the settings file at `path`, writing it with its defaults first
/// if there is none, and says in the log what it changes. Call before the
/// title runs.
pub fn load(path: PathBuf) {
    let text = match read_text(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = file::default_text();
            match save(&path, &text) {
                Ok(()) => println!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            text
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            String::new()
        }
    };
    let file = file::File::parse(&text);
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env: env(def),
            auto: None,
        })
        .collect();
    let autos = auto_picks(std::env::var("LARP_AUTO_SETTINGS").ok().as_deref(), &mut opts);
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    for e in file.entries() {
        // The tester profile's list of fixes left off: read when the process started
        // (`larp_game::testfixes`), not an option of the menu.
        if e.key.eq_ignore_ascii_case(larp_game::testfixes::SKIP_KEY) {
            continue;
        }
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            tracing::warn!(
                "settings: {} line {}: unknown key `{}`, ignored",
                path.display(),
                e.line,
                e.key
            );
            continue;
        };
        if o.def.at_launch() {
            // Not read from the file; `default` there asks for nothing.
            if !e.value.eq_ignore_ascii_case("default") {
                tracing::warn!(
                    "settings: {} line {}: {} is given at the launch ({}), not in this file; ignored",
                    path.display(),
                    e.line,
                    e.key,
                    o.def.env.unwrap_or_default()
                );
            }
            continue;
        }
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    for o in &mut opts {
        o.running = o.wanted;
        ours(o.def.target, o.written());
        if o.def.target == Target::LightMode {
            // What Light mode sets beyond people and cars is fixed from here (the render
            // floor's default below, the fields at the title's applies).
            crate::light::fix_at_start();
        }
    }
    crate::light::said_at_start(
        &opts
            .iter()
            .filter(|o| crate::light::field(o.def.key).is_some())
            .map(|o| (o.def.key, o.written()))
            .collect::<Vec<_>>(),
        opts.iter().find(|o| o.def.target == Target::RenderFloor).and_then(Opt::written),
    );
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.def.env.unwrap_or_default()))
        })
        .collect();
    let auto_kept: Vec<String> = opts
        .iter()
        .filter(|o| o.auto.is_some() && o.wanted.is_none() && o.env.is_none())
        .map(|o| format!("{}={}", o.def.key, o.text(o.auto)))
        .collect();
    let auto_lost: Vec<String> = opts
        .iter()
        .filter(|o| o.auto.is_some() && (o.wanted.is_some() || o.env.is_some()))
        .map(|o| format!("{} (the {} wins)", o.def.key, if o.env.is_some() { "environment" } else { "file" }))
        .collect();
    for line in autos {
        tracing::warn!("settings: LARP_AUTO_SETTINGS: {line}");
    }
    if !auto_kept.is_empty() || !auto_lost.is_empty() {
        println!(
            "settings       the launcher's choices for this PC (LARP_AUTO_SETTINGS, F10 changes them): {}{}",
            if auto_kept.is_empty() { "none taken".to_owned() } else { auto_kept.join(", ") },
            if auto_lost.is_empty() { String::new() } else { format!("; not taken: {}", auto_lost.join(", ")) }
        );
    }
    println!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.iter().filter(|o| !o.def.at_launch()).count(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        let given = match &o.env {
            Some((_, v)) => format!("{} from {}", o.number(*v), o.def.env.unwrap_or_default()),
            None => "the title's own, its saved setting".to_owned(),
        };
        println!("resolution     the title's output size this run: {given}");
    }
    *state() = Some(State {
        path,
        file,
        opts,
        menu: menu::Menu::default(),
        manager: None,
        live: false,
        applied: false,
        last_block: None,
    });
    sweep::start();
}

/// The output size this run asks for (the environment's); `None` where the
/// title keeps its own saved one. Known from [`load`] on.
pub fn output_size() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    let o = s.opts.iter().find(|o| matches!(o.def.target, Target::OutputSize { .. }))?;
    o.env.as_ref().map(|(_, v)| size_of(*v))
}

/// The Ultrawide option as the settings file has it at this start (`off`, `on`, `auto`); `None`
/// at default. The environment's `LARP_ULTRAWIDE` is the caller's to read. Known from [`load`] on.
pub fn ultrawide_saved() -> Option<&'static str> {
    let guard = state();
    let o = guard.as_ref()?.opts.iter().find(|o| o.def.target == Target::Ultrawide)?;
    o.running.map(|i| o.def.choices[i].text)
}

/// The output size the player picked: `LARP_RESOLUTION` naming one of the option's sizes, else
/// the settings file's; `None` while it is left to the screen or the title. Known from [`load`] on.
pub fn output_pick() -> Option<(u32, u32)> {
    let guard = state();
    let o = guard.as_ref()?.opts.iter().find(|o| matches!(o.def.target, Target::OutputSize { .. }))?;
    let named = |text: &str| o.def.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| size_of(c.value));
    let fixed = o.def.env.and_then(|var| std::env::var(var).ok()).and_then(|t| named(&t));
    fixed.or_else(|| o.running.map(|i| size_of(o.def.choices[i].value)))
}

/// The primary screen's mode in its own pixels.
pub fn screen_mode() -> Option<(u32, u32)> {
    screen_size()
}

/// The output size the title is patched for this run (`apps/larp` `ultrawide`), which its own
/// list does not have: [`ui_layout`] keeps it in the settings block at every apply, with the UI
/// plane on.
static FORCED_OUTPUT: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

/// The title is patched for a `width` x `height` picture: that is the run's output size from its
/// first settings apply on, whatever the Resolution option says. Call before the title runs.
pub fn force_output(width: u32, height: u32) {
    let _ = FORCED_OUTPUT.set((width, height));
}

/// The title's settings manager is hooked: its apply always, its update's
/// condition if `live` (else every change waits for the next start).
pub fn hooked(manager: &'static SettingsManager, live: bool) {
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        larp_gpu::on_report(count::report);
    }
}

/// Diagnostics: what the hooks of the manager's update and of its condition
/// saw since the last report, so a run's log says whether a change made in
/// the menu was given, held by a flag of the manager ([`asking`] gives
/// nothing while either is set), and committed by an update.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use larp_game::hooks::SettingsManager;

    /// The manager's offsets, read at every entry without the state's lock.
    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    /// Updates entered, and times the update's condition was asked.
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    /// Of them, with the pending flag set and with the restart flag set at
    /// entry, whether or not a change of ours waited.
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    /// Of them, with a change of ours waiting, and of those held by a flag.
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    /// Sets of ours given, and of those the title took as no change.
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    /// At the update's entry.
    ///
    /// # Safety
    /// As [`super::updating`].
    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        // SAFETY: the manager's flag bytes (the caller; offsets of the table).
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    /// The report's line: when the update ran or a change of ours waits.
    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

/// Reads a field of a settings block.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

/// Writes a field of a settings block.
///
/// # Safety
/// As [`read`], and the block writable.
unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v as i32),
            Kind::F32 => p.cast::<f32>().write_unaligned(v as f32),
        }
    }
}

/// The value an option has in a settings block; `None` for one of the
/// layer's own options.
///
/// # Safety
/// As [`read`].
unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::Preset { fields, rows } => Some(
                rows.iter()
                    .position(|row| fields.iter().zip(row.iter()).all(|(&(at, kind), &v)| read(block, at, kind) == f64::from(v)))
                    .map_or(-1.0, |i| i as f64),
            ),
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
            | Target::Ultrawide => None,
        }
    }
}

/// Puts an option's value into a settings block; nothing for one of the
/// layer's own options.
///
/// # Safety
/// As [`write`].
unsafe fn put(block: *mut u8, target: Target, v: f64) {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
            }
            Target::Preset { fields, rows } => {
                if let Some(row) = (v >= 0.0).then(|| rows.get(v as usize)).flatten() {
                    for (&(at, kind), &value) in fields.iter().zip(row.iter()) {
                        write(block, at, kind, f64::from(value));
                    }
                }
            }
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
            | Target::Ultrawide => {}
        }
    }
}

/// The render scale's choice of value `value` as a fraction (its text,
/// `2/3`), if one is set. Port of larpcity larp acbe232e (#5288), GPL-3.0.
fn render_scale(def: &Setting, value: Option<f64>) -> Option<(u32, u32)> {
    let v = value?;
    let text = def.choices.iter().find(|c| (c.value - v).abs() < 1e-4)?.text;
    let (n, d) = text.split_once('/')?;
    Some((n.trim().parse().ok()?, d.trim().parse().ok()?))
}

#[test]
fn every_render_scale_choice_is_its_fraction() {
    let scale = SETTINGS.iter().find(|s| s.key == "scaling_mode").expect("render scale setting exists");
    assert_eq!(render_scale(scale, None), None);
    assert_eq!(render_scale(scale, Some(0.0)), Some((1, 1)));
    assert_eq!(render_scale(scale, Some(1.0)), Some((1, 2)));
    assert_eq!(render_scale(scale, Some(2.0)), Some((2, 3)));
    for c in scale.choices {
        let (n, d) = render_scale(scale, Some(c.value)).unwrap_or_else(|| panic!("{} is a fraction", c.text));
        assert!(n > 0 && n <= d, "{}", c.text);
    }
}

/// At the entry of `frame_settings_mgr_apply(manager, block, flag)`: our
/// values into `block`, which the title is about to make current; the
/// title's own values read from it first where ours are not in it.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// writable, and not read by another thread meanwhile.
pub unsafe fn applying(block: *mut u8) {
    // SAFETY: the caller's block, writable.
    unsafe { firstperson::applying(block) };
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let first = !s.applied;
    s.applied = true;
    if first {
        // SAFETY: the caller's block.
        unsafe { titlemenu::parts(block) };
    }
    // SAFETY: the caller's block, BLOCK_SIZE bytes, read on this thread.
    unsafe { watch(s, block, first) };
    // An apply while the game is paused after the title's Settings screen
    // was shown brings what the player chose there (`adopt`).
    // SAFETY: the caller's block.
    unsafe { adopt(s, block, first) };
    let mut ours = Vec::new();
    for o in &mut s.opts {
        if o.def.key == "scaling_mode" {
            // The title's own upscaler renders at two thirds whatever its
            // render scale says; one set here is made to count there.
            larp_gpu::dlss::ask_own_scale(render_scale(o.def, o.written()));
        }
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        // Our scaled blur in the block is not the title's own value ([`put_blur`]).
        let ours_scaled = o.def.key == BLUR_SCALE_KEY
            && o.title.is_some()
            && BLUR_PUT_BITS.load(Ordering::Relaxed) != 0
            && (was as f32).to_bits() == BLUR_PUT_BITS.load(Ordering::Relaxed);
        // Neither DLSS nor FSR answers: the title's own upscaler takes only its console's output
        // size (Series X: 3840x2160, Series S: 1920x1080; a tester's crash at 2560x1440 on a
        // Series S, 2026-12-08).
        let written = if matches!(o.def.target, Target::OutputSize { .. }) {
            let console = crate::console::current();
            let title_size = size_of(was);
            if first {
                let upscaler_answers = larp_gpu::dlss::would_answer();
                let requested = o.written().map(size_of);
                match decide_first_output_size(console, upscaler_answers, title_size, requested) {
                    OutputSizeDecision::KeepTitle => {
                        if !upscaler_answers {
                            OWN_SIZE_KEPT.store(true, Ordering::Relaxed);
                        }
                        None
                    }
                    OutputSizeDecision::Write((w, h)) => Some(size(w, h)),
                    OutputSizeDecision::KeptConsoleOwn { console: (cw, ch), requested: (rw, rh) } => {
                        OWN_SIZE_KEPT.store(true, Ordering::Relaxed);
                        println!(
                            "resolution     kept at the title's own {cw}x{ch}: neither DLSS nor FSR answers, and the title's own upscaler takes only its console's output size (requested {rw}x{rh})"
                        );
                        None
                    }
                    OutputSizeDecision::ForcedConsoleOwn { console: (cw, ch), was: (ww, wh) } => {
                        OWN_SIZE_KEPT.store(true, Ordering::Relaxed);
                        println!(
                            "resolution     forced to the console's {cw}x{ch} (the title's saved {ww}x{wh}): neither DLSS nor FSR answers, and the title's own upscaler takes only its console's output size"
                        );
                        Some(size(cw, ch))
                    }
                }
            } else if OWN_SIZE_KEPT.load(Ordering::Relaxed) {
                let native = console_output_size(console);
                if title_size == native { None } else { Some(size(native.0, native.1)) }
            } else {
                o.written()
            }
        } else {
            // Light mode's value where neither the file nor the environment sets the option; else
            // the Series X look's floor ([`x_look_floor`]) where it is above the title's value.
            // `LARP_LOD_SCALE` first for the object detail distance (`crate::light`).
            (if o.def.key == "lod_scale" { crate::light::lod_switch() } else { None })
                .or_else(|| o.written())
                .or_else(|| crate::light::field(o.def.key))
                .or_else(|| x_look(o.def.key).filter(|&v| v > was))
                .or_else(|| low_look(o.def.key).filter(|&v| v < was))
        };
        if o.def.key == "lod_scale" {
            // Held every frame at what goes into the block (`crate::light`).
            crate::light::lod_want(written);
        }
        if o.def.key == "frame_rate" {
            larp_gpu::frame::set_rate_cap(floor(o.def.key, written, was).unwrap_or(was) as u32);
        }
        match floor(o.def.key, written, was) {
            None if ours_scaled => {}
            None => o.title = Some(was),
            Some(v) => {
                if first {
                    o.title = Some(was);
                }
                // SAFETY: as above, and writable (the caller).
                unsafe { put(block, o.def.target, v) };
                if first {
                    ours.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(v),
                        o.number(was)
                    ));
                }
                if o.def.env == Some("LARP_FRAME_RATE") && o.env.is_some() && was != v {
                    println!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v} (LARP_FRAME_RATE)"
                    );
                }
            }
        }
    }
    // SAFETY: the caller's block, writable.
    if let Some(divisor) = unsafe { put_blur(block, &s.opts) }
        && divisor != 1
        && first
    {
        ours.push(format!("motion_blur_scale / {divisor} (frame generation)"));
    }
    // SAFETY: the caller's block, writable.
    unsafe { ui_layout(block, first) };
    if first {
        println!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
    }
}

/// Whether the fields an option sets differ between two settings blocks.
///
/// # Safety
/// As [`read`], for both.
unsafe fn differs(a: *const u8, b: *const u8, target: Target) -> bool {
    // SAFETY: the caller's blocks; the offsets lie inside them (the table).
    unsafe {
        match target {
            Target::Preset { fields, .. } => fields.iter().any(|&(at, kind)| read(a, at, kind) != read(b, at, kind)),
            t => get(a, t) != get(b, t),
        }
    }
}

/// The player's changes in the title's own Settings screen (its graphics
/// tab, `titlemenu`), which the title applies while the game is paused
/// after the screen was shown: an option of ours whose fields the apply
/// brings changed (from what ours put in would make them, or for one of
/// ours at default, from the title's value the apply before brought) takes
/// the value brought as its own, written to the file, so ours do not put
/// the old one back and the next start keeps it. Where the screen's copy of
/// the block can be read, it must hold the same value (a value the title
/// puts back on its own, as its console preset, does not come from it). A
/// mode (preset) whose fields the player changed one by one becomes custom,
/// and its fields' own options take the values it held, so none is lost.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes.
unsafe fn adopt(s: &mut State, block: *const u8, first: bool) {
    let paused = crate::mouselook::title_paused();
    if first || !titlemenu::screen_seen() || paused.is_none_or(|w| w == "no_local_player") {
        return;
    }
    let chosen = titlemenu::menu_block();
    // What the block would hold with ours put in.
    // SAFETY: the caller's block.
    let mut expected = unsafe { std::slice::from_raw_parts(block, BLOCK_SIZE) }.to_vec();
    for o in &s.opts {
        if let Some(v) = o.written() {
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(expected.as_mut_ptr(), o.def.target, v) };
        }
    }
    let pick_of = |o: &Opt, v: f64| o.def.choices.iter().position(|c| (c.value - v).abs() < 1e-4);
    let mut adopted: Vec<(usize, Option<usize>, f64)> = Vec::new();
    for (i, o) in s.opts.iter().enumerate() {
        if o.env.is_some() || !o.def.target.in_block() {
            continue;
        }
        // SAFETY: the caller's block and our copy.
        let Some(was) = (unsafe { get(block, o.def.target) }) else { continue };
        let changed = match o.written() {
            // SAFETY: as above.
            Some(_) => unsafe { differs(block, expected.as_ptr(), o.def.target) },
            None => o.title.is_some_and(|t| (t - was).abs() > 1e-4),
        };
        // SAFETY: the screen's copy, a settings block, checked readable.
        let from_screen = chosen.is_none_or(|c| unsafe { get(c, o.def.target) } == Some(was));
        let pick = pick_of(o, was);
        if changed && from_screen && !(pick.is_none() && o.wanted.is_none() && o.running.is_none()) {
            adopted.push((i, pick, was));
        }
    }
    // A mode changed field by field: its fields' options at default take the
    // values the block holds.
    let modes: Vec<&'static [(usize, Kind)]> = adopted
        .iter()
        .filter_map(|&(i, pick, _)| match s.opts[i].def.target {
            Target::Preset { fields, rows } if pick.is_none_or(|p| s.opts[i].def.choices[p].value < 0.0 || p >= rows.len()) => {
                Some(fields)
            }
            _ => None,
        })
        .collect();
    for fields in modes {
        for &(at, kind) in fields {
            let Some(j) = s.opts.iter().position(|o| o.def.target == Target::Field { at, kind }) else { continue };
            let o = &s.opts[j];
            if adopted.iter().any(|a| a.0 == j) || o.wanted.is_some() || o.env.is_some() {
                continue;
            }
            // SAFETY: the caller's block; the table's offset.
            let v = unsafe { read(block, at, kind) };
            if let Some(p) = pick_of(o, v) {
                adopted.push((j, Some(p), v));
            }
        }
    }
    if adopted.is_empty() {
        static SAID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            println!(
                "settings       an apply while paused ({}) after the Settings screen: no option of ours changed{}",
                paused.unwrap_or_default(),
                if chosen.is_some() { "" } else { " (the screen's copy not readable)" }
            );
        }
        return;
    }
    let mut said = Vec::new();
    for (i, pick, was) in adopted {
        let o = &mut s.opts[i];
        let before = o.text(o.running);
        o.wanted = pick;
        o.running = pick;
        o.title = Some(was);
        let text = pick.map_or("default", |p| o.def.choices[p].text);
        s.file.set(o.def.key, text, o.def.page);
        said.push(format!(
            "{} {before} -> {}",
            o.def.key,
            match pick {
                Some(_) => text.to_owned(),
                None => format!("default (the title's {})", o.number(was)),
            }
        ));
    }
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    println!(
        "settings       the title's Settings screen ({}{}): {}; {saved}",
        paused.unwrap_or_default(),
        if chosen.is_some() { ", its copy agrees" } else { ", its copy not readable" },
        said.join(", ")
    );
}

/// What the title's applies bring, as they come (before ours are put in): at
/// the first, the title's value of every field of the table, the values its
/// console preset and its saved settings give; at each later one, the fields
/// that differ from the block the apply before brought, so a run's log says
/// whether the title puts its own values back (a console preset applied
/// again at a reset, a menu change) and which.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn watch(s: &mut State, block: *const u8, first: bool) {
    // SAFETY: the caller's block.
    let now = unsafe { std::slice::from_raw_parts(block, BLOCK_SIZE) }.to_vec();
    let fields = SETTINGS.iter().filter_map(|d| match d.target {
        Target::Field { at, kind } => Some((d.key, at, kind)),
        _ => None,
    });
    if first {
        let all: Vec<String> = fields
            // SAFETY: the caller's block; offsets of the table.
            .map(|(key, at, kind)| format!("{key}={}", number(unsafe { read(block, at, kind) })))
            .collect();
        println!("settings       the title's values at its first apply: {}", all.join(" "));
    } else if let Some(was) = s.last_block.as_deref() {
        let named: Vec<(&str, usize, Kind)> = fields.collect();
        let mut changed = Vec::new();
        let mut at = 0;
        while at < BLOCK_SIZE {
            match named.iter().find(|f| f.1 == at) {
                Some(&(key, _, kind)) => {
                    let width = if kind == Kind::Bool { 1 } else { 4 };
                    if was[at..at + width] != now[at..at + width] {
                        // SAFETY: inside both blocks (the table).
                        let (a, b) = unsafe { (read(was.as_ptr(), at, kind), read(block, at, kind)) };
                        changed.push(format!("{key} {} -> {}", number(a), number(b)));
                    }
                    at += width;
                }
                None => {
                    // Unnamed bytes by 4, skipping the vtables of the parts.
                    let next = named.iter().map(|f| f.1).filter(|&o| o > at).min().unwrap_or(BLOCK_SIZE);
                    let end = (at + 4).min(next).min(BLOCK_SIZE);
                    if was[at..end] != now[at..end] && !matches!(at, 0..=7 | 0x450..=0x457 | 0x460..=0x467 | 0x4E0..=0x4E7 | 0x628..=0x62F) {
                        let hex = |b: &[u8]| b.iter().rev().map(|x| format!("{x:02x}")).collect::<String>();
                        changed.push(format!("+{at:#x} {} -> {}", hex(&was[at..end]), hex(&now[at..end])));
                    }
                    at = end;
                }
            }
        }
        if !changed.is_empty() {
            println!("settings       a title's apply changes (before ours go in): {}", changed.join(", "));
        }
    }
    s.last_block = Some(now);
}

/// A number for the log: an integer as one, else three decimals at most.
fn number(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v}")
    } else {
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// The output size this run's first settings apply made current: the size
/// the title makes its targets at, once (`(0, 0)` before it).
static RUN_OUTPUT: std::sync::Mutex<(u32, u32)> = std::sync::Mutex::new((0, 0));

/// Called once with the run's output size at the first settings apply,
/// before the title makes its back buffers ([`on_output`]).
static ON_OUTPUT: std::sync::OnceLock<Box<dyn Fn(u32, u32) + Send + Sync>> = std::sync::OnceLock::new();

/// `f` is called once with the run's output size, at the title's first
/// settings apply: the size whichever way it was chosen (the environment,
/// or the title's own saved one), for what must be sized from it
/// before the title makes its back buffers (`apps/larp` hooks'
/// `backbuffer_budget`).
pub fn on_output(f: impl Fn(u32, u32) + Send + Sync + 'static) {
    let _ = ON_OUTPUT.set(Box::new(f));
}

/// Retail b99f876b: the UI plane (the video settings' `uiOverlay` +0x638 and
/// `uiResolution` +0x63C, +0x640). With it on, the title makes a second set
/// of back buffers at that size, draws its interface into it and hands both
/// planes over (`larp_gpu` planes stretches each over the window). With an
/// output other than 4K it is on at 4K, as the back-buffer budget sized for
/// that output expects (`apps/larp` hooks' `backbuffer_budget`); at 4K it is
/// off, as the stock budget expects (a flag the title saved from a run at
/// another size would otherwise stay on). The size is the run's, from its
/// first apply: the title makes its back buffers once.
///
/// # Safety
/// `block` must be the title's settings block, writable.
unsafe fn ui_layout(block: *mut u8, first: bool) {
    let Some((width_at, height_at)) = SETTINGS.iter().find_map(|d| match d.target {
        Target::OutputSize { width_at, height_at } => Some((width_at, height_at)),
        _ => None,
    }) else {
        return;
    };
    let mut run = RUN_OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: inside the block (the table), by the caller.
    unsafe {
        if first {
            *run = (read(block, width_at, Kind::U32) as u32, read(block, height_at, Kind::U32) as u32);
            if let Some(&forced) = FORCED_OUTPUT.get() {
                println!("ui layout      ultrawide: output {}x{} in place of the settings' {}x{}", forced.0, forced.1, run.0, run.1);
                *run = forced;
            }
            println!(
                "ui layout      output {}x{}; the title's UI plane as it came: on {}, {}x{}",
                run.0,
                run.1,
                read(block, 0x638, Kind::Bool),
                read(block, 0x63C, Kind::U32),
                read(block, 0x640, Kind::U32)
            );
            if let Some(f) = ON_OUTPUT.get() {
                f(run.0, run.1);
            }
            // The swap chain keeps this size: the 4K UI plane turned on
            // below is drawn into it, not made the window's size.
            larp_gpu::set_present_size(run.0, run.1);
        }
        if let Some(&(w, h)) = FORCED_OUTPUT.get() {
            write(block, width_at, Kind::U32, f64::from(w));
            write(block, height_at, Kind::U32, f64::from(h));
        }
        match *run {
            (0, _) | (_, 0) => {}
            (3840, 2160) => write(block, 0x638, Kind::Bool, 0.0),
            _ => {
                write(block, 0x638, Kind::Bool, 1.0);
                write(block, 0x63C, Kind::U32, 3840.0);
                write(block, 0x640, Kind::U32, 2160.0);
            }
        }
    }
}

/// At the entry of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted.
///
/// # Safety
/// `manager` must be the title's settings manager.
#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    // SAFETY: the caller's.
    unsafe { count::entered(manager) };
}

/// At the entry of `frame_settings_mgr_needs_update(manager)`: a change
/// waiting to take effect in this run goes to the manager's set in a copy
/// of its current block, unless the manager holds a pending or a
/// restart-pending block of its own (then at a later frame).
///
/// The place is the title's: the manager's update is a node of a job
/// graph the title begins every frame, and this function is the node's
/// condition. With the settings file idle and nothing pending it answers
/// no and the update is not entered, which is every frame of the world;
/// the update itself is no place to hand a change over. The condition is
/// asked every frame, after the frame before's run of the graph was waited
/// for and before this one's update can be queued, so the set races with
/// no update, and its answer then has the pending flag the set raised:
/// the update commits the change in the same frame. A change of the
/// restart list needs no update (`larp_game::settings::When::Reset`).
///
/// # Safety
/// `manager` must be the title's settings manager, at the entry of its
/// update's condition.
pub unsafe fn asking(manager: usize) {
    // The world LOD scale the title's LOD start-up writes over (before any return).
    crate::light::hold_lod_scale();
    // The ray-traced reflections' guards (`crate::rtguard`), once a frame.
    crate::rtguard::frame();
    #[cfg(feature = "diagnostics")]
    count::asked();
    MANAGER_AT.store(manager, Ordering::Release);
    if reads::wanted() && !reads::armed() {
        let current_at = state().as_ref().and_then(|s| s.manager).map(|m| m.current_at);
        if let Some(current_at) = current_at {
            reads::arm(manager, current_at);
        }
    }
    // Frame generation turned on, off or to another count: the blur follows.
    let blur_due = blur_due();
    if !QUEUED.load(Ordering::Acquire) && !blur_due {
        return;
    }
    #[cfg(feature = "diagnostics")]
    count::waiting();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(m) = s.manager else { return };
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        count::held();
        return;
    }
    // Aligned as the title's own blocks; a copy the title only reads.
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes; written only
    // on this thread (by the apply).
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    let mut given = Vec::new();
    for o in &mut s.opts {
        let Some(pick) = o.queued.take() else {
            continue;
        };
        o.running = pick;
        if o.def.key == "scaling_mode" {
            // Also where the title takes no change (1/1 and the console
            // default leave its block alike) and so runs no apply
            // ([`applying`]): the scale is asked for here, and the frame
            // reset follows (`larp_gpu::dlss` `render_frame_begins`).
            larp_gpu::dlss::ask_own_scale(render_scale(o.def, o.written()));
        }
        if o.def.target.in_block()
            && let Some(v) = pick.map(|i| o.def.choices[i].value).or(o.title)
        {
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(block, o.def.target, v) };
            given.push(format!("{}={}", o.def.key, o.number(v)));
        }
    }
    // A queued blur scale is the unscaled one: scaled again. Not before the
    // title's first apply, which reads its own value.
    if s.applied {
        // SAFETY: our copy, BLOCK_SIZE bytes.
        if let Some(divisor) = unsafe { put_blur(block, &s.opts) }
            && blur_due
        {
            given.push(format!("motion_blur_scale / {divisor} (frame generation)"));
        }
    }
    QUEUED.store(false, Ordering::Release);
    drop(guard);
    if given.is_empty() {
        return;
    }
    // SAFETY: the manager's vtable and its set slot (the table); the set
    // reads the copy (frame_settings_copy into its pending block) and does
    // not keep it.
    GIVING.set(true);
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    GIVING.set(false);
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    println!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

/// At the entry of the title's `frame_settings_mgr_set(manager, block)`
/// while the game is paused after its Settings screen was shown, for a
/// block not of the layer's ([`asking`]): the screen hands its copy of the
/// block over. A field of the title's restart list
/// ([`larp_game::settings::RESTART_LIST`], from the graphics tab's parts
/// on) that the block changes does not go to the set, which would take it
/// to a frame reset: a run whose tab change did crashed right after it, in
/// the shadow cascades' jobs. Nor does a ray-tracing one
/// ([`larp_game::settings::TAB_AT_START`]). It keeps its current value in a copy handed
/// to the set instead, and the change goes to the file for the next start
/// (its option's value; a field without an option of ours, or a value no
/// choice of its option has, is said and dropped). The rest of the block's
/// changes go to the set as they came, taking effect at once. `None`: the
/// block goes as it is.
///
/// # Safety
/// `manager` must be the title's settings manager and `block` a settings
/// block of [`BLOCK_SIZE`] bytes.
pub unsafe fn screen_set(manager: usize, block: *const u8) -> Option<Vec<u128>> {
    if GIVING.get() || !titlemenu::screen_seen() {
        return None;
    }
    let paused = crate::mouselook::title_paused();
    if paused.is_none_or(|w| w == "no_local_player") {
        return None;
    }
    let mut guard = state();
    let s = guard.as_mut()?;
    let m = s.manager?;
    let current = (manager + m.current_at) as *const u8;
    // SAFETY: the caller's block and the manager's current one, BLOCK_SIZE
    // bytes each.
    let (new, now) = unsafe {
        (std::slice::from_raw_parts(block, BLOCK_SIZE), std::slice::from_raw_parts(current, BLOCK_SIZE))
    };
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    // SAFETY: our copy, BLOCK_SIZE bytes at least.
    let out = unsafe { std::slice::from_raw_parts_mut(copy.as_mut_ptr().cast::<u8>(), BLOCK_SIZE) };
    out.copy_from_slice(new);
    // Changes made by F10 or the pause menu's native tabs while the screen was
    // up ([`change`]): the screen's copy holds the values from before them.
    // Where it still holds that value (the screen did not change the field
    // itself), the current block's goes in its place, so the copy does not
    // put the old one back.
    let mut patched = Vec::new();
    for &(o, before) in SCREEN_CHANGES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let Some(opt) = s.opts.get(o) else { continue };
        let target = opt.def.target;
        // SAFETY: the caller's block and the current one, BLOCK_SIZE bytes each.
        let (incoming, running) = unsafe { (get(block, target), get(current, target)) };
        if incoming == running || (before.is_some() && incoming != before) {
            continue;
        }
        if let Some(v) = running {
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(out.as_mut_ptr(), target, v) };
            patched.push(format!("{} {}", opt.def.key, opt.number(v)));
        }
    }
    if !patched.is_empty() {
        println!(
            "settings       the title's Settings screen hands back its copy: kept what was changed while it was up: {}",
            patched.join(", ")
        );
    }
    let patched_block = out.to_vec();
    let new: &[u8] = &patched_block;
    // Defense-in-depth: if any changed graphics-tab numeric field arrives with
    // an off-choice value (e.g. when `LARP_GRAPHICS_STEPPERS=0` or changed via
    // another path), snap it directionally to the next real choice and write
    // the snapped value back into the screen's block so UI and applied values
    // stay in sync.
    let menu_block = titlemenu::menu_block_mut();
    let mut snapped_live = Vec::new();
    for o in &s.opts {
        let Target::Field { at, kind } = o.def.target else { continue };
        if at < 0x460 || !matches!(kind, Kind::U32 | Kind::I32 | Kind::F32) || o.def.choices.len() < 2 {
            continue;
        }
        let width = 4;
        if new[at..at + width] == now[at..at + width] {
            continue;
        }
        // SAFETY: inside `now` and `block` (`BLOCK_SIZE` bytes).
        let (old_v, new_v) = unsafe { (read(now.as_ptr(), at, kind), read(block, at, kind)) };
        if o.def.choices.iter().any(|c| (c.value - new_v).abs() < 1e-4) {
            continue;
        }
        let snapped = steppers::step_choice(o.def.choices, old_v, new_v);
        // SAFETY: `out` is `BLOCK_SIZE` bytes.
        unsafe { write(out.as_mut_ptr(), at, kind, snapped) };
        if let Some(mb) = menu_block {
            // SAFETY: checked readable `BLOCK_SIZE` bytes in the screen's writable copy.
            unsafe { write(mb, at, kind, snapped) };
        }
        if !larp_game::settings::waits_for_start(at) {
            snapped_live.push(format!("{} {} -> {}", o.def.key, o.number(new_v), o.number(snapped)));
        }
    }
    let (mut held, mut kept, mut dropped) = (Vec::new(), false, Vec::new());
    for &(at, width) in RESTART_LIST.iter().chain(TAB_AT_START) {
        // The display tab's fields before the graphics tab's are the title's own.
        if at < 0x494 || new[at..at + width] == now[at..at + width] {
            continue;
        }
        // Read the (possibly snapped) requested value before restoring `out` to `now`.
        let req_bytes = out[at..at + width].to_vec();
        out[at..at + width].copy_from_slice(&now[at..at + width]);
        let Some(o) = s.opts.iter_mut().find(|o| matches!(o.def.target, Target::Field { at: a, .. } if a == at)) else {
            dropped.push(format!("+{at:#x}"));
            continue;
        };
        let Target::Field { kind, .. } = o.def.target else { continue };
        let mut tmp = [0u8; 4];
        tmp[..width].copy_from_slice(&req_bytes);
        let v = match kind {
            Kind::Bool => f64::from(tmp[0]),
            Kind::U32 => f64::from(u32::from_le_bytes(tmp)),
            Kind::I32 => f64::from(i32::from_le_bytes(tmp)),
            Kind::F32 => f64::from(f32::from_le_bytes(tmp)),
        };
        let Some(pick) = o.def.choices.iter().position(|c| (c.value - v).abs() < 1e-4) else {
            dropped.push(format!("{} {}", o.def.key, o.number(v)));
            continue;
        };
        if o.env.is_some() {
            dropped.push(format!("{} {} (fixed by {})", o.def.key, o.number(v), o.def.env.unwrap_or("the environment")));
            continue;
        }
        if o.wanted != Some(pick) {
            o.wanted = Some(pick);
            s.file.set(o.def.key, o.def.choices[pick].text, o.def.page);
            kept = true;
        }
        held.push(format!("{} {}", o.def.key, o.def.choices[pick].text));
    }
    if held.is_empty() && dropped.is_empty() {
        if !snapped_live.is_empty() {
            println!("settings       the title's Settings screen snapped numeric choices: {}", snapped_live.join(", "));
            return Some(copy);
        }
        return (!patched.is_empty()).then_some(copy);
    }
    let saved = if !kept {
        "the file has them already".to_owned()
    } else {
        match save(&s.path, &s.file.text()) {
            Ok(()) => format!("written to {}", s.path.display()),
            Err(e) => format!("not written to {} ({e})", s.path.display()),
        }
    };
    // The screen hands the same copy over again at each exit: said when it
    // brings something new.
    static DROPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if !kept && (dropped.is_empty() || DROPS.fetch_add(1, Ordering::Relaxed) >= 8) {
        return Some(copy);
    }
    println!(
        "settings       the title's Settings screen ({}) changes fields that wait for the next start: kept for it: {}; {saved}{}",
        paused.unwrap_or_default(),
        if held.is_empty() { "none".to_owned() } else { held.join(", ") },
        if dropped.is_empty() { String::new() } else { format!("; not kept (no option or choice of ours): {}", dropped.join(", ")) }
    );
    Some(copy)
}

/// The calling thread, for the log.
fn thread() -> String {
    // SAFETY: a plain query.
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}

/// Minimum value enforced on `rt_directional_shadows` (`LARP_RT_SUN_SHADOW_FLOOR`).
/// Default `0` since 12-08: no floor, the title's own value as on the console (shf0, and a
/// 1000 s soak shlo, showed no tile staircases); `=1` raises it to Medium again.
/// The Series X look: fog and water above the console's own values where neither settings.ini nor
/// the environment sets them and Light mode is off; never lowers the title's value. The user's
/// 48-minute Series X play on build 34 with these values (12-11): "this build play was good",
/// 42 fps before frame generation on an RTX 5080 at 1440p, frame-to-frame change p95 4 ms. The
/// console's Series X values left water reflections at 512x256 and fog ray-marched at a
/// reduced size ("water still look like smudged", "fog still looks weird"). Since 12-17 off by
/// default, the title's values ("nothing should be above the console", the user); `LARP_X_LOOK=1`
/// asks for it on a Series X. `LARP_X_LOOK=all` gives the same values to a Series S too (its
/// water reflection 512x256 and fog at the console's lowest), for cards with room for them.
fn x_look(key: &str) -> Option<f64> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        let asked = std::env::var("LARP_X_LOOK").ok();
        let mode = asked.as_deref().map(str::trim);
        // Off unless asked for since 12-17 (the user: "nothing should be above the console").
        let consoles = match mode {
            Some(m) if m.eq_ignore_ascii_case("all") => true,
            Some("1" | "water" | "fog") => crate::console::current() == crate::console::Console::SeriesX,
            _ => false,
        };
        let on = consoles && !crate::light::at_start();
        if on && crate::console::current() == crate::console::Console::SeriesS {
            tracing::info!("settings: the Series X look's fog and water on a Series S (LARP_X_LOOK=all)");
        }
        on
    });
    // `LARP_X_LOOK=water` or `=fog`: one of its two parts alone (for measuring each).
    static PART: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let part = *PART.get_or_init(|| match std::env::var("LARP_X_LOOK").ok().as_deref().map(str::trim) {
        Some("water") => Some(true),
        Some("fog") => Some(false),
        _ => None,
    });
    let water = key.starts_with("water_");
    if on && part.is_none_or(|p| p == water) { x_look_floor(key) } else { s_water(key) }
}

/// The Series S's water reflection above the console's 512x256 (`LARP_S_WATER=WxH`, the
/// launcher gives 1024x512 to cards under 11.5 GB: about 6 MB of card memory more, estimated
/// from 8 bytes colour + 4 bytes depth a pixel with its mips; the picture's softest water on
/// those cards was this target, crisp1 12-11). Never lowers the title's value; not with Light mode.
fn s_water(key: &str) -> Option<f64> {
    static SIZE: std::sync::OnceLock<Option<(f64, f64)>> = std::sync::OnceLock::new();
    let size = *SIZE.get_or_init(|| {
        let on = crate::console::current() == crate::console::Console::SeriesS && !crate::light::at_start();
        if on { parse_water(std::env::var("LARP_S_WATER").ok().as_deref()) } else { None }
    });
    let (w, h) = size?;
    match key {
        "water_reflection_res_x" => Some(w),
        "water_reflection_res_y" => Some(h),
        _ => None,
    }
}

/// `WxH` of a water reflection target: both a power of two the title takes (256-2048 by 128-1024).
fn parse_water(text: Option<&str>) -> Option<(f64, f64)> {
    let (w, h) = text?.trim().split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    ((256..=2048).contains(&w) && (128..=1024).contains(&h) && w.is_power_of_two() && h.is_power_of_two())
        .then_some((f64::from(w), f64::from(h)))
}

/// The low look (`LARP_LOW_LOOK=1`, the launcher's "Low settings, more fps", the player's choice;
/// suggested to laptop cards of 8.5 GB or less, the RTX 5050 laptop at 28-32 fps with the card 98%
/// busy, 12-12; Normal, the default, leaves the title's values): eight of the title's own settings
/// lowered where neither settings.ini nor the environment sets them; never raises the title's
/// value, and F10 changes each. None of the settings that hung or crashed when changed live
/// (ambient lighting, hair, particle lighting, the tinted and particle shadows).
fn low_look(key: &str) -> Option<f64> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = std::env::var("LARP_LOW_LOOK").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("settings: the low look (LARP_LOW_LOOK=1): cheaper screen-space, water, fog, soft shadows, motion blur, particles and parallax");
        }
        on
    });
    if on { low_look_value(key) } else { None }
}

/// The low look's values, by settings.ini key.
fn low_look_value(key: &str) -> Option<f64> {
    match key {
        "ssro_sample_count" => Some(1.0),
        "water_reflection_ssr" => Some(0.0),
        "water_lighting_quality" => Some(1.0),       // medium
        "volumetrics_raymarch_quality" => Some(0.0), // low
        "shadow_soft_shadows" => Some(1.0),          // medium
        "motion_blur" => Some(0.0),
        "particle_quality" => Some(0.0), // low
        "pom_quality" => Some(0.0),      // low
        _ => None,
    }
}

/// The Series X look's values, by settings.ini key.
fn x_look_floor(key: &str) -> Option<f64> {
    match key {
        "volumetrics_lighting_quality" => Some(1.0), // medium
        "volumetrics_raymarch_resolution_unclamped" => Some(1.0),
        "water_reflection_res_x" => Some(2048.0),
        "water_reflection_res_y" => Some(1024.0),
        _ => None,
    }
}

fn rt_sun_shadow_floor() -> f64 {
    static MIN: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| {
        let min = parse_rt_sun_shadow_floor(std::env::var("LARP_RT_SUN_SHADOW_FLOOR").ok().as_deref());
        if min > 0.0 {
            tracing::info!(
                floor = min,
                "settings: ray-traced sun-shadow floor raised (LARP_RT_SUN_SHADOW_FLOOR)"
            );
        }
        min
    })
}

fn parse_rt_sun_shadow_floor(env: Option<&str>) -> f64 {
    match env.map(str::trim) {
        Some("0") | Some("off") | Some("OFF") | Some("low") | Some("LOW") => 0.0,
        Some(v) => v.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).unwrap_or(0.0),
        None => 0.0,
    }
}

/// What `key` is written as: `written` (ours, or `None` to leave the title's `title`), raised
/// to a floor for the settings that have one. Ray-traced sun shadows could be held at Medium (1)
/// at least (`LARP_RT_SUN_SHADOW_FLOOR=1`): at Low they once left 16 x 16 tile staircases that
/// grew over a run (players' report there, 2026-12-05). Off by default since 12-08 (the
/// console's value; no staircases in shf0 or the 1000 s soak shlo). Ported from GIMZZY larp
/// 2.0.0 (GPL-3.0-or-later).
fn floor(key: &str, written: Option<f64>, title: f64) -> Option<f64> {
    floor_with(key, written, title, rt_sun_shadow_floor())
}

fn floor_with(key: &str, written: Option<f64>, title: f64, rt_sun_min: f64) -> Option<f64> {
    if key == "rt_directional_shadows" && rt_sun_min > 0.0 && written.unwrap_or(title) < rt_sun_min {
        return Some(rt_sun_min);
    }
    written
}

#[cfg(test)]
mod floor_tests {
    use crate::console::Console;

    use super::{
        OutputSizeDecision, console_output_size, decide_first_output_size, floor_with,
        parse_rt_sun_shadow_floor,
    };

    #[test]
    fn rt_sun_shadows_follow_the_title_by_default_and_allow_a_medium_floor() {
        assert_eq!(parse_rt_sun_shadow_floor(None), 0.0);
        assert_eq!(parse_rt_sun_shadow_floor(Some("1")), 1.0);
        assert_eq!(parse_rt_sun_shadow_floor(Some("0")), 0.0);
        assert_eq!(parse_rt_sun_shadow_floor(Some("low")), 0.0);
        assert_eq!(parse_rt_sun_shadow_floor(Some("2")), 2.0);
        assert_eq!(floor_with("rt_directional_shadows", None, 0.0, 1.0), Some(1.0));
        assert_eq!(floor_with("rt_directional_shadows", None, 1.0, 1.0), None);
        assert_eq!(floor_with("rt_directional_shadows", None, 2.0, 1.0), None);
        assert_eq!(floor_with("rt_directional_shadows", Some(0.0), 3.0, 1.0), Some(1.0));
        assert_eq!(floor_with("rt_directional_shadows", Some(3.0), 0.0, 1.0), Some(3.0));
        assert_eq!(floor_with("rt_directional_shadows", None, 0.0, 0.0), None);
        assert_eq!(floor_with("rt_directional_shadows", Some(0.0), 1.0, 0.0), Some(0.0));
        assert_eq!(floor_with("rt_local_shadows", None, 0.0, 1.0), None);
    }

    #[test]
    fn the_series_s_water_size_is_read_whole_or_not_at_all() {
        use super::parse_water;
        assert_eq!(parse_water(Some("1024x512")), Some((1024.0, 512.0)));
        assert_eq!(parse_water(Some(" 2048 X 1024 ")), Some((2048.0, 1024.0)));
        assert_eq!(parse_water(Some("1000x512")), None);
        assert_eq!(parse_water(Some("4096x2048")), None);
        assert_eq!(parse_water(Some("1024")), None);
        assert_eq!(parse_water(None), None);
    }

    #[test]
    fn the_series_x_look_raises_fog_and_water_only() {
        use super::{low_look_value, x_look_floor};
        assert_eq!(x_look_floor("water_reflection_res_x"), Some(2048.0));
        assert_eq!(x_look_floor("water_reflection_res_y"), Some(1024.0));
        assert_eq!(x_look_floor("volumetrics_lighting_quality"), Some(1.0));
        assert_eq!(x_look_floor("volumetrics_raymarch_resolution_unclamped"), Some(1.0));
        assert_eq!(x_look_floor("lod_scale"), None);
        assert_eq!(x_look_floor("rt_directional_shadows"), None);
        // The low look names real options, each value one of the option's choices, and none of the
        // settings that hung or crashed live.
        for key in ["ssro_sample_count", "water_reflection_ssr", "water_lighting_quality", "volumetrics_raymarch_quality",
            "shadow_soft_shadows", "motion_blur", "particle_quality", "pom_quality"]
        {
            let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == key).expect(key);
            let v = low_look_value(key).expect(key);
            assert!(def.choices.iter().any(|c| (c.value - v).abs() < 1e-9), "{key}");
        }
        for key in ["ambient_lighting_quality", "hair_quality", "particle_lighting_quality", "shadow_alpha_tinted_shadows", "shadow_particle_shadows", "global_illumination_quality"] {
            assert_eq!(low_look_value(key), None, "{key}");
        }
    }

    #[test]
    fn no_upscaler_keeps_or_forces_console_native_output_for_all_requests() {
        let requests = [
            None,
            Some((1280, 720)),
            Some((1664, 936)),
            Some((1920, 1080)),
            Some((2560, 1440)),
            Some((3440, 1440)),
            Some((3840, 2160)),
        ];
        for console in [Console::SeriesX, Console::SeriesS] {
            let native = console_output_size(console);
            // Title comes in at its console's own output size.
            for req in requests {
                let d = decide_first_output_size(console, false, native, req);
                match req {
                    Some(r) if r != native => {
                        assert_eq!(d, OutputSizeDecision::KeptConsoleOwn { console: native, requested: r });
                    }
                    _ => assert_eq!(d, OutputSizeDecision::KeepTitle),
                }
            }
            // Title comes in with a stale saved resolution from another run or console profile.
            for stale in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
                if stale == native {
                    continue;
                }
                for req in requests {
                    assert_eq!(
                        decide_first_output_size(console, false, stale, req),
                        OutputSizeDecision::ForcedConsoleOwn { console: native, was: stale }
                    );
                }
            }
        }
    }

    #[test]
    fn motion_blur_is_one_shown_picture_long_under_frame_generation() {
        assert_eq!(super::scaled_blur(1.0, 1), 1.0);
        assert_eq!(super::scaled_blur(1.0, 2), 0.5);
        assert_eq!(super::scaled_blur(1.5, 4), 0.375);
        assert_eq!(super::scaled_blur(1.0, 0), 1.0);
        let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == super::BLUR_SCALE_KEY).unwrap();
        assert!(matches!(def.target, super::Target::Field { kind: larp_game::settings::Kind::F32, .. }));
        assert_eq!(def.when, larp_game::settings::When::Now);
    }

    #[test]
    fn motion_blur_scaling_is_turned_on_only_by_1() {
        assert!(super::blur_scaling_on_by(Some("1")) && super::blur_scaling_on_by(Some(" 1 ")));
        for value in [None, Some("0"), Some("on"), Some("")] {
            assert!(!super::blur_scaling_on_by(value), "{value:?}");
        }
    }

    #[test]
    fn with_upscaler_any_requested_output_size_is_applied() {
        for console in [Console::SeriesX, Console::SeriesS] {
            let native = console_output_size(console);
            assert_eq!(decide_first_output_size(console, true, native, None), OutputSizeDecision::KeepTitle);
            for req in [(1280, 720), (1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
                assert_eq!(
                    decide_first_output_size(console, true, native, Some(req)),
                    OutputSizeDecision::Write(req)
                );
            }
        }
    }
}

#[cfg(test)]
mod auto_tests {
    use super::{Opt, SETTINGS, auto_picks};

    fn opts() -> Vec<Opt> {
        SETTINGS
            .iter()
            .map(|def| Opt { def, wanted: None, running: None, queued: None, title: None, env: None, auto: None })
            .collect()
    }

    fn of<'a>(opts: &'a [Opt], key: &str) -> &'a Opt {
        opts.iter().find(|o| o.def.key == key).unwrap()
    }

    #[test]
    fn the_launchers_choices_are_defaults_the_file_wins_over() {
        let mut o = opts();
        let said = auto_picks(Some("texture_detail=1, frame_rate=30, nope=1, depth_of_field=sideways, bare"), &mut o);
        // texture_detail is the layer's own: taken, and what runs while the file says default.
        let t = of(&o, "texture_detail");
        assert_eq!(t.auto, Some(1));
        assert_eq!(t.written(), Some(1.0));
        assert_eq!(t.text(t.wanted), "default (auto for this PC: 1 level down)");
        // The title's field, an unknown key, a value the option has not, no `=`: left out, each said.
        assert_eq!(of(&o, "frame_rate").auto, None);
        assert_eq!(said.len(), 4, "{said:?}");
        // The player's value wins.
        let i = o.iter().position(|o| o.def.key == "texture_detail").unwrap();
        o[i].running = Some(0);
        assert_eq!(o[i].written(), Some(0.0));
        assert!(auto_picks(None, &mut opts()).is_empty());
    }
}
