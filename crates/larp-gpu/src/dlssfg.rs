//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, through NVIDIA Streamline
//! ([`crate::streamline`]), or AMD's FSR frame generation
//! ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one, two or three: 2x to 4x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where Streamline is loaded
//! and offers it, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! The two differ in who shows the frames. With DLSS, Streamline does: the
//! swap chain is its proxy, a frame's camera and inputs are given to it
//! ([`streamline_frame`]) and the title's present, made as it always is,
//! becomes the generated frames and the title's own, each shown at its time
//! by Streamline's pacing. With FSR the layer does: the context is made and
//! driven through AMD's runtime ([`crate::ffx`]), it writes into pictures of
//! ours, and a thread of ours shows them (below). Both need the same three
//! things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! With FSR, at a present the frames between the last picture and this one
//! are generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - FSR on: the presenting side ([`Presenting`]) is made there and the
//!   pacer started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the context is
//!   made at the first frame with inputs;
//! - FSR off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the context, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - DLSS on, off, or from one count to another: Streamline is given the
//!   new options ([`crate::streamline::dlssg`]); it keeps its resources
//!   while off;
//! - from one generator to the other: the one before goes off first, then
//!   the other comes on as above; the generation starts anew.
//!
//! FSR given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why. A context AMD's runtime refuses to make is not
//! asked of it again for the same picture, render size and flags; FSR
//! steps aside meanwhile, and DLSS does not take over.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::host::{Host, HostList, transition};
use crate::object::This;

/// The most frames generated to one of the title's (a 4x rate).
const MOST_GENERATED: u32 = 3;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through Streamline ([`crate::streamline`]), which also
    /// shows the frames.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
}

impl Generator {
    const BOTH: [Generator; 2] = [Generator::Dlss, Generator::Fsr];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 0 the
/// default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 2] = [OnceLock::new(), OnceLock::new()];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 2] = [OnceLock::new(), OnceLock::new()];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// Which generator could still generate in this run, by what is known of
/// each (DLSS, FSR): `offered`, whether [`prepare`] found it (`None`: not
/// asked yet, which counts as found), and `gave_up`, whether it was given
/// up for the run. `None`: no frame can be generated in this run, whatever
/// the menu asks for later (neither answer changes back).
pub(crate) fn could_generate(offered: [Option<bool>; 2], gave_up: [bool; 2]) -> Option<Generator> {
    Generator::BOTH.into_iter().find(|g| !gave_up[g.index()] && offered[g.index()] != Some(false))
}

/// `LARP_TABLE_LAZY_NOFG=1` (`crate::draw`): settles whether frames can be
/// generated in this run, and says which generator could. A generator
/// [`prepare`] has not asked by now (it asks before any title code runs, and
/// only where the layer answers the title's upscaler) is set down as not
/// there, so that it cannot come later: the answer holds for the run.
/// `off_stays_off` (`LARP_TABLE_LAZY_NOFG=2`): with no frames asked for now,
/// both generators are given up for the run first, and the menu says so.
pub(crate) fn settle_for_run(off_stays_off: bool) -> Option<Generator> {
    const LATE: &str = "not asked before the first table list was built (LARP_TABLE_LAZY_NOFG)";
    if off_stays_off && asked() == 0 {
        for generator in Generator::BOTH {
            let _ = GAVE_UP[generator.index()]
                .set("off at the start with LARP_TABLE_LAZY_NOFG=2, which keeps it off for the run".to_owned());
        }
    }
    let offered = Generator::BOTH.map(|g| Some(OFFERED[g.index()].get_or_init(|| Err(LATE.to_owned())).is_ok()));
    could_generate(offered, Generator::BOTH.map(|g| GAVE_UP[g.index()].get().is_some()))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()]
        .get()
        .cloned()
        .unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
        .map(|most| most_now(generator, most))
}

/// The most frames DLSS generates to one of the title's as Streamline last
/// said with its frame generation on (0: not said yet). [`prepare`] asks
/// before the swap chain is made, when Streamline may not know.
static DLSS_MOST: AtomicU32 = AtomicU32::new(0);

/// `offered`, what [`prepare`] found for `generator`, or for DLSS what
/// Streamline has said since.
fn most_now(generator: Generator, offered: u32) -> u32 {
    match (generator, DLSS_MOST.load(Relaxed)) {
        (Generator::Dlss, said) if said != 0 => said.min(MOST_GENERATED),
        _ => offered,
    }
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, no Streamline, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
/// 9: dynamic, DLSS generating as many as it takes to reach the target
/// ([`ask_target`]) up to its most, where Streamline has it
/// (`crate::streamline::set_dynamic`); elsewhere the most, fixed.
pub fn ask(count: u32) -> u32 {
    let dynamic = count == DYNAMIC_ASK;
    {
        let _asking = ASKING.lock().unwrap_or_else(|e| e.into_inner());
        if count > 0 {
            // Asked for again: the next off is not the memory governor's.
            crate::streamline::off_for_memory(false);
        }
        crate::streamline::set_dynamic(dynamic);
        ASKED.store(if dynamic { MOST_GENERATED } else { count.min(MOST_GENERATED) }, Relaxed);
    }
    wanted().1
}

/// The memory governor's off (`crate::cardmem` `pressure`): as [`ask`] of
/// 0, and said to be the governor's, so DLSS-G gives its resources back on
/// any card (`crate::streamline::off_for_memory`). Whose the off is and the
/// ask are set together ([`ASKING`]): an [`ask`] from the menu at the same
/// moment comes wholly before or wholly after.
pub(crate) fn ask_off_for_memory() {
    let _asking = ASKING.lock().unwrap_or_else(|e| e.into_inner());
    crate::streamline::off_for_memory(true);
    crate::streamline::set_dynamic(false);
    ASKED.store(0, Relaxed);
}

/// Held while an ask and whose it is are set ([`ask`], [`ask_off_for_memory`]).
static ASKING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The menu's value for dynamic frame generation.
const DYNAMIC_ASK: u32 = 9;

/// The frames a second dynamic frame generation aims for (0: the screen's
/// refresh), from any thread at any time.
pub fn ask_target(fps: u32) {
    crate::streamline::set_dynamic_target(fps);
}

/// Asks for a generator (1 DLSS, 2 FSR; `None`: the default, DLSS where it
/// can generate, else FSR), from any thread at any time; taken at the
/// title's next present.
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=2)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// Whether frames are asked for with DLSS as the generator (or the
/// default), as the settings stand: at the start, whether Streamline is
/// set up (`crate::streamline::init`).
pub(crate) fn dlss_asked_at_start() -> bool {
    ASKED.load(Relaxed) > 0 && ASKED_GENERATOR.load(Relaxed) != 2
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return format!("Not there: {why}."),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned();
    }
    let count = crate::fggate::limit(asked.min(most));
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        format!("{}: taken at the title's next present.", generator.name())
    } else {
        match generator {
            Generator::Dlss => format!("DLSS generates {count} to each frame ({}x); Streamline shows and paces them.", count + 1),
            Generator::Fsr => format!("FSR generates {count} to each frame ({}x), by {}.", count + 1, fsr_version()),
        }
    };
    if asked > most {
        said.push_str(&format!(" Its most is {}x.", most + 1));
    }
    if generator == Generator::Dlss {
        match crate::streamline::dynamic_status() {
            Some((true, 0)) => said.push_str(" Dynamic: as many as it takes to reach the screen's refresh rate."),
            Some((true, fps)) => said.push_str(&format!(" Dynamic: as many as it takes to reach {fps} frames a second.")),
            Some((false, _)) => said.push_str(" Dynamic is not there on this card or driver (RTX 50, driver 595.41 or later): the most, fixed."),
            None => {}
        }
    }
    if generator == Generator::Dlss
        && let Some(driver) = driver_count()
    {
        said.push_str(&format!(
            " The NVIDIA driver's DLSS override generates {driver} to each frame ({}x) whatever is chosen here (NVIDIA app: DLSS Override - Frame Generation).",
            driver + 1
        ));
    }
    said.push_str(&crate::fggate::note());
    said
}

/// The frames the NVIDIA driver's own settings make Streamline generate to
/// each of the title's, whatever it is asked for
/// (`crate::nvprofile::frame_generation_override`); none: the count asked
/// for is the one generated.
fn driver_count() -> Option<u32> {
    crate::streamline::active()
        .then(crate::nvprofile::frame_generation_override)
        .flatten()
        .filter(|driver| driver.enabled)
        .map(|driver| driver.count)
        .filter(|&count| count != 0)
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The frames asked to be generated to each of the title's (0: off), as
/// the settings gave them: steady from startup, unlike [`generated_each`],
/// which stays 0 until the first present that generates (menus, loading)
/// and so changes mid-run (port of skuza-oss/vodka PR 4580, GPL-3.0).
pub fn asked_each() -> u32 {
    asked()
}

/// Whether frames are asked to be generated (the settings' count, before
/// any present): for what the card's memory keeps free (`crate::cardmem`).
pub(crate) fn generation_asked() -> bool {
    asked() > 0
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(most_now(generator, *most))),
        _ => (generator, 0),
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// Whether frames are generated now or asked for (the settings' count, so
/// from a frame before the first is generated): `crate::draw` builds table
/// lists whole then under `LARP_TABLE_LAZY_WHILE_NOFG=1`.
pub(crate) fn generating_or_asked() -> bool {
    generated_each() > 0 || asked() > 0
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::BOTH.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: Streamline, set up when the host device was made, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::BOTH {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    if generator == Generator::Dlss
        && start != 0
        && let Some(driver) = driver_count()
        && driver != start
    {
        lines.push(format!(
            "frame generation: the NVIDIA driver's DLSS override generates {driver} to each frame ({}x), not the {start} \
             asked for ({}x): its setting counts, not the layer's (NVIDIA app: DLSS Override - Frame Generation)",
            driver + 1,
            start + 1
        ));
    }
    lines
}

/// The most frames DLSS generates to one of the title's, or why it is not
/// there: Streamline with its frame generation, which it loads only on a
/// card and driver that support it.
fn available_dlss() -> Result<u32, String> {
    if !crate::streamline::active() {
        return Err(crate::streamline::status().unwrap_or_else(|| "Streamline is not set up".to_owned()));
    }
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    // One until Streamline says more ([`DLSS_MOST`]).
    Ok(crate::streamline::dlssg_state().map_or(1, |(_, _, most)| most.clamp(1, MOST_GENERATED)))
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    /// Width, height and format of the title's two textures.
    made_for: [(u64, u32, i32); 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
    /// The mouse and pad input the frame's camera took, for Reflex 2 Frame
    /// Warp (`crate::framewarp`).
    consumed: crate::framewarp::ConsumedInput,
}

/// Our sets of input copies, one per frame between its dispatch and the end
/// of the list that tags it at its present. One set for all frames let the
/// next frame's copy, recorded by the title on its own list, land before a
/// present's tags were read: a generated picture then had the next frame's
/// motion under this frame's colour, and what the camera circled (the
/// player's character) jumped sideways for one picture (user 12-13, DLSS-G
/// 3x). A set is free when only this table holds it.
static COPIES: Mutex<Vec<Arc<InputCopies>>> = Mutex::new(Vec::new());
/// Sets at most; with none free past it, the oldest is written again (as
/// before, with one).
const COPY_SETS: usize = 12;

/// Inputs by the title list their dispatch was recorded into, until that
/// list is submitted; and whether there are any.
static PENDING: Mutex<Vec<(usize, Inputs)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: AtomicU64 = AtomicU64::new(0);
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);
/// Dispatches that found every set of copies still in use and wrote the
/// oldest again.
static COPIES_BUSY: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
pub(crate) fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| {
            crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t);
            crate::residency::set_resource(&host.device, t, crate::residency::Priority::Critical);
        }),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Our copies for a depth and a motion vector texture of the title: the
/// ones there are if they fit, else new ones.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    let mut sets = held(&COPIES);
    sets.retain(|c| c.made_for == [depth_key, vectors_key]);
    if let Some(i) = sets.iter().position(|c| Arc::strong_count(c) == 1) {
        // Used longest ago at the back: this one goes there.
        let copies = sets.remove(i);
        sets.push(copies.clone());
        return Some(copies);
    }
    if sets.len() >= COPY_SETS {
        // Made only as needed; 12 as vodka 0.5.2 (a set rewritten while
        // still to be read puts the next frame's vectors under this one's
        // picture: a jump in the generated frames).
        if COPIES_BUSY.fetch_add(1, Relaxed) == 0 {
            tracing::info!("frame generation: all {COPY_SETS} depth and motion vector copies were still to be read; the oldest is rewritten (said once; counted)");
        }
        let copies = sets.remove(0);
        sets.push(copies.clone());
        return Some(copies);
    }
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made = Arc::new(InputCopies {
        depth: texture(&like(depth_desc), INPUT_REST)?,
        vectors: texture(&like(vectors_desc), INPUT_REST)?,
        made_for: [depth_key, vectors_key],
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    if sets.len() == 1 {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                "frame generation: a frame's depth and motion vectors were copied while the last frame's copies \
                 were still to be read: each frame has its own (up to {COPY_SETS})"
            );
        }
    }
    sets.push(made.clone());
    Some(made)
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    if generated_each() == 0 && !crate::framewarp::wants_inputs() {
        return;
    }
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        return;
    };
    let Some(copies) = input_copies(depth, vectors) else { return };
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, depth);
        list.list.CopyResource(&copies.vectors, vectors);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
        consumed: crate::framewarp::snapshot_consumed(),
    };
    if crate::framewarp::active() {
        let view = inputs
            .camera
            .as_ref()
            .filter(|_| !inputs.reset)
            .and_then(|camera| View::of(camera, inputs.planes, inputs.fov, inputs.depth_inverted));
        crate::framewarp::publish_view(view, inputs.consumed);
    }
    let key = title_list as usize;
    let mut pending = held(&PENDING);
    // A list recorded again without having been submitted, and lists the
    // title threw away.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            let (_, mut inputs) = pending.remove(i);
            let mut submitted = held(&SUBMITTED);
            // A dispatch no present took: its reset still counts.
            inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
            *submitted = Some(inputs);
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// The inputs of the frame last submitted, taken for Reflex 2 Frame Warp
/// (`crate::framewarp`) by a present frame generation did not show: our
/// depth copy (in [`INPUT_REST`]), its render size and the frame's camera.
pub(crate) fn take_for_framewarp() -> Option<crate::framewarp::WarpFrameInputs> {
    let i = held(&SUBMITTED).take()?;
    let view = i.camera.as_ref().and_then(|camera| View::of(camera, i.planes, i.fov, i.depth_inverted))?;
    Some(crate::framewarp::WarpFrameInputs {
        depth: i.copies.depth.clone(),
        depth_size: i.render,
        depth_inverted: i.depth_inverted,
        reset: i.reset,
        view,
        consumed: i.consumed,
    })
}

/// Whether frame generation runs or is to run at the title's next present
/// (asked and offered by its generator): Reflex 2 Frame Warp then stays off.
pub(crate) fn generation_wanted() -> bool {
    generated_each() > 0 || wanted().1 > 0
}

pub(crate) type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy, Debug)]
pub(crate) struct View {
    /// Camera space to the world, and back.
    pub(crate) to_world: M4,
    pub(crate) from_world: M4,
    /// Camera space to clip space without jitter, and back.
    pub(crate) to_clip: M4,
    pub(crate) from_clip: M4,
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// Radians.
    pub(crate) fov: f32,
    pub(crate) aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, planes: [f32; 2], fov_given: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(fov_given))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    pub(crate) fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }

    /// The camera as Streamline's constants describe one. Its SDK builds the
    /// camera-to-world matrix from the rows right, up, forward and position
    /// and takes the up axis as forward x right (`sl_matrix_helpers.h`,
    /// `recalculateCameraMatrices`, "to validate what the app is providing"):
    /// a view space whose third axis points ahead, in a left-handed world.
    /// The title's view space looks down its negative third axis in a
    /// right-handed world, so its projection is given with the third axis
    /// turned round (clip space w = the distance ahead), and where its
    /// (right, up, forward) is not a left-handed set the world is mirrored
    /// in its first axis. Neither changes the transform between two frames'
    /// clip spaces ([`View::clip_to_clip_of`]). `as_title`: the title's own
    /// projection and axes, as given before 12-15.
    fn for_streamline(&self, as_title: bool) -> StreamlineCamera {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| self.to_world[i][j] * sign);
        let (right, up, forward, position) = (row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0));
        if as_title {
            return StreamlineCamera { to_clip: self.to_clip, from_clip: self.from_clip, axes: [right, up, forward, position], mirrored: false };
        }
        let mut to_clip = self.to_clip;
        to_clip[2] = to_clip[2].map(|v| -v);
        let mut from_clip = self.from_clip;
        for row in &mut from_clip {
            row[2] = -row[2];
        }
        // forward x right is up in a left-handed set.
        let cross = [
            forward[1] * right[2] - forward[2] * right[1],
            forward[2] * right[0] - forward[0] * right[2],
            forward[0] * right[1] - forward[1] * right[0],
        ];
        let mirrored = (0..3).map(|i| cross[i] * up[i]).sum::<f64>() < 0.0;
        let seen = |v: [f64; 3]| if mirrored { [-v[0], v[1], v[2]] } else { v };
        StreamlineCamera { to_clip, from_clip, axes: [seen(right), seen(up), seen(forward), seen(position)], mirrored }
    }

    /// A cut from `before` to this view, where the title did not say one
    /// (its idle camera and some cutscenes cut without the upscaler's reset):
    /// in one frame of the title the camera turned more than CUT_DEGREES,
    /// moved more than CUT_METRES, or its field of view changed by more than
    /// a quarter; more than a player turns or a car drives in a frame. A
    /// frame generated across a cut shows half of one shot and half of the
    /// other, so it is taken as a reset (`LARP_FG_CUTS=0`: only the title's).
    fn cut_from(&self, before: &View) -> bool {
        self.cut_kind(before).is_some()
    }

    /// [`Self::cut_from`], with what made the cut: 0 the turn, 1 the move, 2 the field of view.
    /// The first few cuts are logged with their numbers (what the reset counts' kinds hold).
    fn cut_kind(&self, before: &View) -> Option<usize> {
        const CUT_DEGREES: f32 = 40.0;
        const CUT_METRES: f32 = 6.0;
        static ON: OnceLock<bool> = OnceLock::new();
        let on = *ON.get_or_init(|| {
            let on = !std::env::var("LARP_FG_CUTS").is_ok_and(|v| v.trim() == "0");
            tracing::info!(
                on,
                "frame generation: a camera that turns more than {CUT_DEGREES} degrees or moves more than \
                 {CUT_METRES} m in a frame is a cut, generated as after a reset (LARP_FG_CUTS=0: only the title's)"
            );
            on
        });
        if !on {
            return None;
        }
        let [_, _, forward, position] = self.axes();
        let [_, _, forward_before, position_before] = before.axes();
        let facing: f32 = (0..3).map(|i| forward[i] * forward_before[i]).sum();
        let moved = (0..3).map(|i| (position[i] - position_before[i]).powi(2)).sum::<f32>().sqrt();
        let zoomed = (self.fov - before.fov).abs() > 0.25 * before.fov.abs().max(1e-3);
        let kind = if facing < CUT_DEGREES.to_radians().cos() {
            0
        } else if moved > CUT_METRES {
            1
        } else if zoomed {
            2
        } else {
            return None;
        };
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 12 {
            tracing::info!(
                kind = ["turn", "move", "field of view"][kind],
                degrees = facing.clamp(-1.0, 1.0).acos().to_degrees(),
                metres = moved,
                fov_before = before.fov.to_degrees(),
                fov_now = self.fov.to_degrees(),
                position = ?position,
                position_before = ?position_before,
                "frame generation: a camera cut of ours (the first twelve said)"
            );
        }
        Some(kind)
    }
}

/// A camera for Streamline's constants ([`View::for_streamline`]): view to
/// clip space and back, its right, up and forward axes and its position in
/// the world given to Streamline, and whether that world is the title's
/// mirrored.
struct StreamlineCamera {
    to_clip: M4,
    from_clip: M4,
    axes: [[f64; 3]; 4],
    mirrored: bool,
}

/// `LARP_SLFG_TITLE_HANDED=1`: Streamline is given the title's own
/// right-handed projection and unmirrored axes, as before 12-15
/// ([`View::for_streamline`]).
fn streamline_title_handed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SLFG_TITLE_HANDED").is_ok_and(|v| v.trim() == "1"))
}

/// The title's camera as DLSS Ray Reconstruction takes it (`crate::rr`):
/// world to view and view to clip space (without jitter) as row-major
/// matrices a row vector multiplies from the left, NGX's convention and the
/// title's; the camera's right, up and forward axes in the world; the
/// tangents of half its horizontal and vertical fields of view.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CameraNow {
    pub(crate) world_to_view: [[f32; 4]; 4],
    pub(crate) view_to_clip: [[f32; 4]; 4],
    pub(crate) right: [f32; 3],
    pub(crate) up: [f32; 3],
    pub(crate) forward: [f32; 3],
    pub(crate) tan_half: [f32; 2],
}

/// The title's camera for the frame whose upscaler dispatch is being
/// recorded, read on that thread as [`dispatched`] reads it, checked against
/// the dispatch's planes and vertical field of view (radians) as frame
/// generation checks it ([`View::of`]). None without a camera source or
/// with a camera that is not one.
pub(crate) fn camera_now(planes: [f32; 2], fov: f32, depth_inverted: bool) -> Option<CameraNow> {
    let camera = CAMERA_SOURCE.get().and_then(|read| read())?;
    let view = View::of(&camera, planes, fov, depth_inverted)?;
    let [right, up, forward, _] = view.axes();
    let tan_y = (view.fov / 2.0).tan();
    Some(CameraNow {
        world_to_view: single(&view.from_world),
        view_to_clip: single(&view.to_clip),
        right,
        up,
        forward,
        tan_half: [tan_y * view.aspect, tan_y],
    })
}

/// The title's camera now as frame generation sees it ([`camera_now`]): its forward axis, its
/// position in the world and its vertical field of view (radians); None as for [`camera_now`].
pub(crate) fn camera_pose(planes: [f32; 2], fov: f32, depth_inverted: bool) -> Option<([f32; 3], [f32; 3], f32)> {
    let camera = CAMERA_SOURCE.get().and_then(|read| read())?;
    let view = View::of(&camera, planes, fov, depth_inverted)?;
    let [_, _, forward, position] = view.axes();
    Some((forward, position, view.fov))
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What FSR's context is made for: one is made again when any of it
/// changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]).
    flags: u32,
}

/// FSR's context, AMD's runtime's, and what it was made for.
struct Feature {
    context: crate::fsrfg::Context,
    made_for: Made,
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    pictures: Option<Arc<Pictures>>,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures still to show of the title's last frame, with their times.
    waiting: VecDeque<(Instant, Shown)>,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            pictures: None,
            feature: None,
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
        })
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.retiring.retain(|(value, _)| *value > finished);
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()?;
                host.run_own(&own.list, &self.fence, self.sent + 1)
            })()
        };
        match ran {
            Ok(()) => {
                self.sent += 1;
                own.sent = self.sent;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "frame generation: a list of ours did not run");
                false
            }
        }
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Shows one of our pictures: put into the swap chain's buffer on a
    /// list of ours, with the planes over it, then presented.
    fn show(&mut self, host: &Host, shown: Shown) {
        let Some(pictures) = self.pictures.clone() else { return };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size;
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let ran = self.run(host, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    for (plane, viewed) in &pictures.over {
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        });
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.retire(Box::new(panel));
        }
        if ran {
            self.present();
        }
    }

    fn present(&self) {
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        // SAFETY: our swap chain, whose current buffer a list on the queue writes.
        crate::host::presented(unsafe { self.swap_chain.Present(0, crate::host::present_flags()) });
        PRESENTED.fetch_add(1, Relaxed);
    }

    /// The title's next frame is here: of what still waits, the generated
    /// pictures are let go and the title's own picture is shown now.
    fn catch_up(&mut self, host: &Host) {
        let waiting = std::mem::take(&mut self.waiting);
        for (_, shown) in waiting {
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show(host, Shown::Kept);
                }
            }
        }
    }

    /// Waits until every list of ours has run (bounded: a removed device
    /// never signals).
    fn wait(&self) {
        let until = Instant::now() + Duration::from_secs(2);
        // SAFETY: our fence.
        while unsafe { self.fence.GetCompletedValue() } < self.sent && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) =
            self.pictures.as_ref().filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some(p.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures.replace(made.clone()) {
            self.retire(Box::new(old));
        }
        Some(made)
    }
}

/// Makes FSR's context for `made`.
fn make_feature(made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let context = crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags);
    memory("right after the frame generation feature is made");
    let context = match context {
        Ok(context) => context,
        Err(why) => {
            tracing::error!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                "FSR frame generation: {why}; the title's frames are presented as they are"
            );
            return None;
        }
    };
    FEATURES.fetch_add(1, Relaxed);
    *held(&FSR_RUNS) = Some(context.provider.clone());
    tracing::info!(
        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
        render = format_args!("{}x{}", render[0], render[1]),
        flags = format_args!("{:#x}", made.flags),
        version = %context.provider,
        card_memory_mb = context.memory / (1 << 20),
        "FSR frame generation: context made"
    );
    Some(Feature { context, made_for: made })
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    held(&PENDING).clear();
    PENDING_ANY.store(false, Relaxed);
    *held(&SUBMITTED) = None;
    held(&COPIES).clear();
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(mut p) = presenting.take() {
            // The last frame's own picture before the caller presents this
            // one; then nothing of ours runs when all of it is released.
            p.catch_up(host);
            p.wait();
        }
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("larp-frame-pacer".into()).spawn(|| {
                    crate::host::set_thread_priority(2);
                    pacer();
                });
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    // With LARP_FG_HUDLESS=1: the copy of this frame's colour taken in front
    // of the title's interface composite, if one was (`crate::hudless`).
    // Taken at every present, generated or not: a copy is never left for a
    // later frame. Only where the interface is no plane of the present, and
    // of the picture's size and the swap chain's format.
    let captured = crate::hudless::presented(&shown.texture).filter(|c| {
        // SAFETY: a live texture of ours.
        let desc = unsafe { c.GetDesc() };
        over.is_empty() && [desc.Width as u32, desc.Height] == size && desc.Format == format
    });
    let mut target = wanted();
    // `LARP_FG_GATE`: a base rate too low for generation steps the count down ([`crate::fggate`]).
    target.1 = crate::fggate::present(target.1);
    // DLSS: Streamline generates, presents and paces.
    if target.0 == Generator::Dlss {
        {
            // The layer's own generation (FSR's) goes off first.
            let mut presenting = held(&PRESENTING);
            if presenting.is_some() {
                switch(&mut presenting, host, swap_chain, (window, format), (Generator::Fsr, 0));
            }
        }
        return streamline_frame(host, swap_chain, shown, captured, size, window, format, plain, target.1, over.len());
    }
    // FSR, shown by the layer; Streamline's goes off first.
    if SL_EACH.load(Relaxed) != 0 {
        streamline_off();
    }
    if target.1 == 0 && generated_each() == 0 {
        // Off, and nothing of ours is left.
        return false;
    }
    let mut presenting = held(&PRESENTING);
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    // What still waits is shown in the window as it was when it was made.
    p.catch_up(host);
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        // Half the last step and half the one before: one long frame does
        // not double the next frame's steps.
        let step = p.step.clamp(Duration::from_millis(4), Duration::from_millis(100));
        p.interval = (p.interval + step) / 2;
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        crate::fggate::spoil();
        p.anew = true;
        p.earlier = None;
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, inputs.planes, inputs.fov, inputs.depth_inverted)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        picture,
        render: inputs.render,
        flags: crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format),
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let Some(pictures) = p.pictures_for(size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let reset = p.anew || inputs.reset || p.earlier.as_ref().is_none_or(|before| view.cut_from(before));
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    // What `crate::fsrvec` names on the list, if it ran.
    let mut still_vectors: Option<Box<dyn std::any::Any + Send>> = None;
    let ran = p.run(host, |list| {
        if feature.is_none() {
            made = Some(make_feature(wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(feature) = &feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                // The colour without the interface (ours, a copy's
                // destination at rest), read by the configuration.
                if let Some(captured) = &captured {
                    list.ResourceBarrier(&[transition(
                        captured,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )]);
                }
                let [right, up, forward, position] = view.axes();
                // `LARP_FSR_FG_STILL_VECTORS=1`: no motion given to FSR where a colour stands still on
                // the screen while the surface under it moves (a vehicle's shadow on the road).
                let still = crate::fsrvec::record(
                    &host.device,
                    list,
                    &pictures.kept,
                    &inputs.copies.vectors,
                    inputs.vectors_size,
                    inputs.vectors_scale,
                    reset,
                    TITLE_FRAMES.load(Relaxed),
                    host.graphics_timestamp_frequency(),
                );
                let vectors = still.as_ref().and_then(|s| s.vectors.as_ref()).unwrap_or(&inputs.copies.vectors);
                let frame = crate::fsrfg::Frame {
                    swap_chain,
                    depth: &inputs.copies.depth,
                    vectors,
                    picture: &pictures.kept,
                    output: &pictures.generated[0],
                    size,
                    format,
                    render: inputs.render,
                    jitter: inputs.jitter,
                    vectors_scale: inputs.vectors_scale,
                    planes: inputs.planes,
                    fov: inputs.fov,
                    frame_ms,
                    reset,
                    position,
                    up,
                    right,
                    forward,
                    hudless: captured.as_ref(),
                };
                failure = feature.context.generate(list, &frame).err();
                still_vectors = still.map(|s| s.keep);
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
                if let Some(captured) = &captured {
                    list.ResourceBarrier(&[transition(
                        captured,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
        // `LARP_FG_VECTORS_CHECK=1`: the frame's vectors against its camera.
        crate::fgcheck::frame(
            &host.device,
            list,
            &crate::fgcheck::Frame {
                depth: &inputs.copies.depth,
                vectors: &inputs.copies.vectors,
                rest: INPUT_REST,
                render: inputs.render,
                vectors_size: inputs.vectors_size,
                vectors_scale: inputs.vectors_scale,
                view: Some(view),
                reset,
            },
        );
    });
    if ran {
        crate::fgcheck::ran(&p.fence, p.sent);
    }
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), captured.clone())));
    if let Some(still_vectors) = still_vectors {
        p.retire(still_vectors);
    }
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(generator, format_args!("a list of ours did not run"));
        return aside(p, failed);
    }
    if feature.is_none() || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        // The title's picture is in ours: shown from there, once.
        p.anew = true;
        p.earlier = None;
        p.show(host, Shown::Kept);
        return true;
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    // The first generated frame now; the others and the title's own at
    // even steps of its frame time.
    p.show(host, Shown::Generated(0));
    let step = p.interval / (each + 1);
    for k in 1..each {
        p.waiting.push_back((now + step * k, Shown::Generated(k as usize)));
    }
    p.waiting.push_back((now + step * each, Shown::Kept));
    drop(presenting);
    WAITING.notify_one();
    true
}

/// DLSS, through Streamline: the frames generated to each of the title's
/// as last given to it (0: off); the camera of the last frame given to
/// DLSS-G; our lists (and the HUD-less picture) for the tags, which are not
/// shown by us and start no pacer.
static SL_EACH: AtomicU32 = AtomicU32::new(0);
static SL_EARLIER: Mutex<Option<View>> = Mutex::new(None);

/// `LARP_SLFG_NO_CAMERA=1`: Streamline's frame generation is given identity
/// clip-to-clip transforms and a camera at the origin whatever the title's
/// camera is (as before 12-13).
fn streamline_without_camera() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_SLFG_NO_CAMERA").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("Streamline: the title's camera is not given to frame generation (LARP_SLFG_NO_CAMERA)");
        }
        on
    })
}
/// The sizes (render, motion vectors, back buffer) of the last frame given
/// tags; none after a frame without them (so the next one resets history).
static SL_SIZES: Mutex<Option<[[u32; 2]; 3]>> = Mutex::new(None);
/// The last frame given to Streamline was tagged and DLSS-G on (the HUD-less
/// capture is then wanted: `crate::hudless`).
static SL_TAGGED: AtomicBool = AtomicBool::new(false);
/// For the line said every stretch while DLSS-G runs, since the last: the
/// title's frames it was given, how many of them showed 0, 1, 2, 3, 4 and 5
/// or more pictures at their present (`numFramesActuallyPresented`; all in
/// one place: the count does not change from frame to frame), those with a
/// reset, and the frames it was not given (shown as they were).
static SL_STRETCH: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
/// What made the resets of [`SL_STRETCH_RESET`], since the last running line: the title's
/// reset, sizes changed, our cut by the turn, by the move, by the field of view, the camera back
/// after a frame without one. A reset may count under more than one.
static SL_RESET_WHY: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const SL_STRETCH_GIVEN: usize = 6;
const SL_STRETCH_RESET: usize = 7;
const SL_STRETCH_NOT_GIVEN: usize = 8;
static SL_SIDE: Mutex<Option<Presenting>> = Mutex::new(None);

/// Whether the last frame given to Streamline was tagged with DLSS-G on.
pub(crate) fn streamline_presenting() -> bool {
    SL_TAGGED.load(Relaxed)
}

/// Streamline's projection of a frame's planes, field of view and render
/// size (as larpcity/larp #590): left-handed, in its row-vector layout,
/// depth 0 at the near plane and 1 at the far one (reversed when the depth
/// is inverted); a far plane past 1e30 is at infinity. Its inverse is by the
/// matrix's shape.
struct StreamlineProjection {
    to_clip: M4,
    from_clip: M4,
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

fn streamline_projection(planes: [f32; 2], fov: f32, render: [u32; 2], depth_inverted: bool) -> Option<StreamlineProjection> {
    const FAR_LIMIT: f32 = 1e30;
    // The title can list the two planes in reverse order.
    let near = planes[0].min(planes[1]);
    let far = planes[0].max(planes[1]);
    if planes.iter().any(|plane| plane.is_nan())
        || !(0.0 < near && near < far.min(FAR_LIMIT) && 0.01 < fov && fov < 3.1)
        || render.contains(&0)
    {
        return None;
    }
    let aspect = f64::from(render[0]) / f64::from(render[1]);
    let y = 1.0 / (f64::from(fov) * 0.5).tan();
    let x = y / aspect;
    let (n, f) = (f64::from(near), f64::from(far));
    let (a, b) = match (far >= FAR_LIMIT, depth_inverted) {
        (false, false) => (f / (f - n), -n * f / (f - n)),
        (false, true) => (-n / (f - n), n * f / (f - n)),
        (true, false) => (1.0, -n),
        (true, true) => (0.0, n),
    };
    let to_clip = [[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]];
    let from_clip = [[1.0 / x, 0.0, 0.0, 0.0], [0.0, 1.0 / y, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, 1.0, -a / b]];
    if !to_clip.iter().chain(&from_clip).flatten().all(|v| v.is_finite()) {
        return None;
    }
    Some(StreamlineProjection { to_clip, from_clip, near, far: far.min(FAR_LIMIT), fov, aspect: aspect as f32 })
}

#[cfg(test)]
#[test]
fn streamline_projection_maps_depth_and_inverts_clip_space() {
    let near = 0.2;
    for far in [900.0, f32::INFINITY, f32::MAX] {
        for inverted in [false, true] {
            let planes = if inverted { [far, near] } else { [near, far] };
            let p = streamline_projection(planes, 1.0, [2560, 1080], inverted).unwrap();
            let m = p.to_clip;
            let depth = |z: f64| m[2][2] + m[3][2] / z;
            let near_depth = if inverted { 1.0 } else { 0.0 };
            assert!((depth(f64::from(near)) - near_depth).abs() < 1e-6);
            assert!((depth(f64::from(far.min(1e30))) - (1.0 - near_depth)).abs() < 1e-6);
            assert!((m[1][1] / m[0][0] - 2560.0 / 1080.0).abs() < 1e-6);
            assert!(p.far.is_finite());
            let round_trip = mul(&m, &p.from_clip);
            for (i, row) in round_trip.iter().enumerate() {
                for (j, value) in row.iter().enumerate() {
                    assert!((value - f64::from(i == j)).abs() < 1e-6, "{i},{j}: {value}");
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn streamline_projection_rejects_invalid_inputs() {
    for planes in [[f32::NAN, 20.0], [1.0, f32::NAN], [1.0, 1.0], [0.0, 20.0], [f32::INFINITY; 2]] {
        assert!(streamline_projection(planes, 1.0, [1280, 720], true).is_none());
    }
    assert!(streamline_projection([1.0, 20.0], f32::INFINITY, [1280, 720], true).is_none());
    assert!(streamline_projection([1.0, 20.0], 1.0, [0, 720], true).is_none());
}

#[cfg(test)]
#[test]
fn a_still_points_motion_is_what_the_two_cameras_make_of_it() {
    // A camera of the title's: rows right, up, back and position.
    let view = |yaw: f32, pitch: f32, at: [f32; 3]| {
        let forward = [yaw.sin() * pitch.cos(), yaw.cos() * pitch.cos(), pitch.sin()];
        let right = [yaw.cos(), -yaw.sin(), 0.0];
        let up = [
            right[1] * forward[2] - right[2] * forward[1],
            right[2] * forward[0] - right[0] * forward[2],
            right[0] * forward[1] - right[1] * forward[0],
        ];
        let camera = Camera {
            matrix: [
                [right[0], right[1], right[2], 0.0],
                [up[0], up[1], up[2], 0.0],
                [-forward[0], -forward[1], -forward[2], 0.0],
                [at[0], at[1], at[2], 1.0],
            ],
            near: 1.0,
            far: 1500.0,
            fov_degrees: 50.0,
            aspect: 16.0 / 9.0,
        };
        View::of(&camera, [1500.0, 1.0], 50f32.to_radians(), true).unwrap()
    };
    let (now, before) = (view(0.7, 0.2, [12.5, -3.25, 1.5]), view(0.66, 0.21, [12.1, -3.9, 1.55]));
    // A point of the world in a camera's picture: x to the right and y up
    // from -1 to 1, and its depth.
    let seen = |v: &View, point: [f64; 3]| {
        let world = [point[0], point[1], point[2], 1.0];
        let m = mul(&v.from_world, &v.to_clip);
        let c: Vec<f64> = (0..4).map(|j| (0..4).map(|i| world[i] * m[i][j]).sum()).collect();
        [c[0] / c[3], c[1] / c[3], c[2] / c[3]]
    };
    let to_before = now.clip_to_clip_of(&before);
    for point in [[20.0, 9.0, 3.0], [14.0, 2.0, 1.0], [60.0, 40.0, 12.0], [13.4, -1.9, 1.9]] {
        let (here, there) = (seen(&now, point), seen(&before, point));
        assert!(here[2] > 0.0 && here[2] < 1.0, "in front of the camera: {here:?}");
        // From here to where it was, in parts of the screen, y down.
        let moved = [(there[0] - here[0]) / 2.0, (here[1] - there[1]) / 2.0];
        let given = crate::fgcheck::camera_motion(&to_before, [here[0], here[1]], here[2]).expect("in front of both");
        for i in 0..2 {
            assert!((moved[i] - given[i]).abs() < 1e-6, "{point:?}: {moved:?} against {given:?}");
        }
        // Not small: the two cameras differ.
        assert!(moved[0].hypot(moved[1]) > 1e-3);
    }
    // The same camera twice: nothing moves (to what single-float axes hold).
    let still = crate::fgcheck::camera_motion(&now.clip_to_clip_of(&now), [0.3, -0.2], 0.01).unwrap();
    assert!(still[0].abs() < 1e-6 && still[1].abs() < 1e-6, "{still:?}");
}

#[cfg(test)]
#[test]
fn streamline_camera_is_the_one_its_sdk_rebuilds_from_the_axes() {
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    // A camera of the title's: rows right, up, back and position, a
    // right-handed set in a world whose third axis is up.
    let view = |yaw: f32, pitch: f32, at: [f32; 3]| {
        let forward = [yaw.sin() * pitch.cos(), yaw.cos() * pitch.cos(), pitch.sin()];
        let right = [yaw.cos(), -yaw.sin(), 0.0];
        let up = [
            right[1] * forward[2] - right[2] * forward[1],
            right[2] * forward[0] - right[0] * forward[2],
            right[0] * forward[1] - right[1] * forward[0],
        ];
        let camera = Camera {
            matrix: [
                [right[0], right[1], right[2], 0.0],
                [up[0], up[1], up[2], 0.0],
                [-forward[0], -forward[1], -forward[2], 0.0],
                [at[0], at[1], at[2], 1.0],
            ],
            near: 1.0,
            far: 1500.0,
            fov_degrees: 50.0,
            aspect: 16.0 / 9.0,
        };
        View::of(&camera, [1500.0, 1.0], 50f32.to_radians(), true).unwrap()
    };
    // Near the world's origin: the camera's axes are single floats, at right
    // angles to seven digits, and a position times them is that exact.
    let (now, before) = (view(0.7, 0.2, [12.5, -3.25, 1.5]), view(0.66, 0.21, [12.1, -3.9, 1.55]));
    // The SDK's relation (`sl_consts.h`: clipToPrevClip = clipToView *
    // viewToViewPrev * viewToClipPrev), with each view-to-world matrix made
    // of the rows right, forward x right, forward and position.
    let to_world = |c: &StreamlineCamera| {
        let [right, _, forward, at] = c.axes;
        let up = cross(forward, right);
        [[right[0], right[1], right[2], 0.0], [up[0], up[1], up[2], 0.0], [forward[0], forward[1], forward[2], 0.0], [at[0], at[1], at[2], 1.0]]
    };
    let rebuilt = |now: &StreamlineCamera, before: &StreamlineCamera| {
        let (a, b) = (to_world(now), to_world(before));
        let axis = |i: usize| [b[i][0], b[i][1], b[i][2]];
        let from_world = [
            [b[0][0], b[1][0], b[2][0], 0.0],
            [b[0][1], b[1][1], b[2][1], 0.0],
            [b[0][2], b[1][2], b[2][2], 0.0],
            [-dot(axis(3), axis(0)), -dot(axis(3), axis(1)), -dot(axis(3), axis(2)), 1.0],
        ];
        mul(&mul(&mul(&now.from_clip, &a), &from_world), &before.to_clip)
    };
    let given = now.clip_to_clip_of(&before);
    let apart = |m: &M4| m.iter().flatten().zip(given.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    let (seen, seen_before) = (now.for_streamline(false), before.for_streamline(false));
    assert!(seen.mirrored && seen_before.mirrored);
    assert!(apart(&rebuilt(&seen, &seen_before)) < 1e-4, "{}", apart(&rebuilt(&seen, &seen_before)));
    // Its up axis is forward x right, a point ahead has a positive clip w
    // and the near plane's depth is 1 (inverted).
    let [right, up, forward, at] = seen.axes;
    assert!(dot(cross(forward, right), up) > 0.999);
    assert_eq!(at[0], -12.5);
    let ahead = mul(&[[0.0, 0.0, 1.0, 1.0], [0.0; 4], [0.0; 4], [0.0; 4]], &seen.to_clip)[0];
    assert!(ahead[3] > 0.0 && (ahead[2] / ahead[3] - 1.0).abs() < 1e-6, "{ahead:?}");
    let round_trip = mul(&seen.to_clip, &seen.from_clip);
    for (i, row) in round_trip.iter().enumerate() {
        for (j, value) in row.iter().enumerate() {
            assert!((value - f64::from(i == j)).abs() < 1e-9, "{i},{j}: {value}");
        }
    }
    // As given before 12-15: the title's projection with its forward axis.
    // The SDK's rebuilt matrix is another one, and a point ahead of the
    // camera along the forward axis given has a negative clip w.
    let (old, old_before) = (now.for_streamline(true), before.for_streamline(true));
    assert!(!old.mirrored && dot(cross(old.axes[2], old.axes[0]), old.axes[1]) < -0.999);
    assert!(apart(&rebuilt(&old, &old_before)) > 0.01);
    assert!(mul(&[[0.0, 0.0, 1.0, 1.0], [0.0; 4], [0.0; 4], [0.0; 4]], &old.to_clip)[0][3] < 0.0);
}

/// Streamline's frame generation off for good (the player's or the
/// governor's choice): its resources given back on a small card.
fn streamline_off() {
    crate::streamline::dlssg(false, 1, true);
    SL_EACH.store(0, Relaxed);
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    forget_inputs();
    *held(&SL_EARLIER) = None;
    *held(&SL_SIZES) = None;
    SL_TAGGED.store(false, Relaxed);
    tracing::info!("DLSS frame generation: off; the title's frames are presented as they are");
}

/// The HUD-less picture for Streamline where the title's picture is
/// stretched to the window: a render target of the window's size and
/// format, in [`PICTURE_REST`] between uses, made again when either changes.
fn sl_stretched(side: &mut Presenting, window: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    static MADE: Mutex<Option<(ID3D12Resource, [u32; 2], i32)>> = Mutex::new(None);
    let mut made = held(&MADE);
    if let Some((t, w, f)) = made.as_ref()
        && *w == window
        && *f == format.0
    {
        return Some(t.clone());
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(window[0]),
        Height: window[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let t = texture(&desc, PICTURE_REST)?;
    // The one made before may still be read by lists in flight.
    if let Some((old, _, _)) = made.replace((t.clone(), window, format.0)) {
        side.retire(Box::new(old));
    }
    Some(t)
}

/// The title presents a frame with DLSS chosen, `count` frames to be
/// generated to each (0: off): its camera and inputs are given to Streamline
/// for the present the caller then makes as it always does (false: the
/// caller presents), which Streamline turns into the generated frames and
/// this one, each shown at its time. A frame without inputs (a menu, the
/// loading screen, one read back at once) has DLSS-G off for its present.
/// `captured`: the frame's colour taken in front of the title's interface
/// composite (`crate::hudless`), which the HUD-less colour is made from in
/// place of the presented picture. `planes_over`: the planes the title
/// presents over its picture (its interface, where that is a plane), for the
/// log.
#[allow(clippy::too_many_arguments)]
fn streamline_frame(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    captured: Option<ID3D12Resource>,
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    count: u32,
    planes_over: usize,
) -> bool {
    let _zone = larp_tracy::zone!("frame generation: Streamline's inputs");
    crate::flipstat::watch(swap_chain);
    if count != SL_EACH.load(Relaxed) {
        if count == 0 {
            streamline_off();
            return false;
        }
        if SL_EACH.swap(count, Relaxed) == 0 {
            // On from off: the stretch the "running" line counts begins
            // here. The markers sent before (since the start, through the
            // menus and while it was off) are not this stretch's.
            let _ = crate::reflex::markers_sent();
            for counted in &SL_STRETCH {
                counted.store(0, Relaxed);
            }
        }
        GENERATED_EACH.store(count, Relaxed);
        RUNNING.store(Generator::Dlss.index() as u32 + 1, Relaxed);
        tracing::info!(
            generated_each = count,
            "DLSS frame generation: on, {count} generated to each frame of the title ({}x); Streamline presents \
             and paces",
            count + 1
        );
    }
    if count == 0 {
        return false;
    }
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = held(&SUBMITTED).take();
    let frame = crate::reflex::presenting_frame();
    let mut earlier = held(&SL_EARLIER);
    let off = |earlier: &mut Option<View>, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        SL_STRETCH[SL_STRETCH_NOT_GIVEN].fetch_add(1, Relaxed);
        crate::fggate::spoil();
        *earlier = None;
        *held(&SL_SIZES) = None;
        if SL_TAGGED.swap(false, Relaxed) {
            // What was tagged for the last frame given must not stand for
            // this one (larpcity/larp #590): the tags are cleared.
            crate::streamline::untag(frame);
        }
        crate::streamline::dlssg(false, count, false);
        false
    };
    if plain {
        return off(&mut earlier, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return off(&mut earlier, &NO_INPUTS) };
    // The inputs must describe the frame: the sizes within the copies
    // (Streamline rejects an extent past a resource), finite jitter and
    // motion-vector scale, and a projection of the dispatch's planes. The
    // title's camera is not needed for the projection, only for the cut.
    let fits = |s: [u32; 2], (w, h, _): (u64, u32, i32)| s.iter().all(|&v| v > 0) && u64::from(s[0]) <= w && u64::from(s[1]) <= u64::from(h);
    let made = inputs.copies.made_for;
    let projection = (fits(inputs.render, made[0])
        && fits(inputs.vectors_size, made[1])
        && inputs.jitter.iter().chain(&inputs.vectors_scale).all(|v| v.is_finite()))
    .then(|| streamline_projection(inputs.planes, inputs.fov, inputs.render, inputs.depth_inverted))
    .flatten();
    let Some(projection) = projection else {
        return off(&mut earlier, &NO_CAMERA);
    };
    let camera = inputs.camera.as_ref().and_then(|camera| View::of(camera, inputs.planes, inputs.fov, inputs.depth_inverted));
    if frame == 0 {
        // No Reflex marker carries this present: its constants would
        // match none.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS frame generation: a present without a Reflex frame; such frames are not generated to (said once)");
        }
        return off(&mut earlier, &FAILED[Generator::Dlss.index()]);
    }
    // A reset of the history: the title's, the sizes changed since the last
    // frame given tags (or none was given), a cut of the title's camera, or
    // the camera has come back after none.
    let sizes = [inputs.render, inputs.vectors_size, size];
    let changed = held(&SL_SIZES).as_ref().is_none_or(|last| *last != sizes);
    let cut_kind = match (&camera, earlier.as_ref()) {
        (Some(view), Some(before)) => view.cut_kind(before).map(|kind| 2 + kind),
        (Some(_), None) => Some(5),
        (None, _) => None,
    };
    let cut = cut_kind.is_some();
    let reset = inputs.reset || changed || cut;
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let mut constants = crate::streamline::Constants::default();
    // The title's camera, with the transforms between its clip space and the
    // last frame's, as our own generation gives NGX. The vectors carry the
    // camera's motion (`camera_motion_included`), but DLSS-G still reprojects
    // depth with these: with identities, what stands still on screen while
    // the camera moves (the player while the camera circles him) jumped in
    // the generated frames (user 12-13; larpcity/larp #3838, vodka 0.5.2).
    // Without a camera (or `LARP_SLFG_NO_CAMERA=1`, the identities and a
    // camera at the origin of #554/#590): the dispatch's projection.
    constants.view_to_clip = single(&projection.to_clip);
    constants.clip_to_view = single(&projection.from_clip);
    constants.aspect = projection.aspect;
    // How the camera was given, for the line below: 0 none (identities), 1
    // the title's as Streamline's SDK describes one, 2 that with the world
    // mirrored, 3 the title's own projection and axes.
    let mut camera_given = 0u8;
    if let Some(view) = camera.as_ref().filter(|_| !streamline_without_camera()) {
        let before = earlier.as_ref().filter(|_| !reset).unwrap_or(view);
        let given = [single(&view.clip_to_clip_of(before)), single(&before.clip_to_clip_of(view))];
        if given.iter().flatten().flatten().all(|v| v.is_finite()) {
            // The projection with the handedness of the axes given with it
            // ([`View::for_streamline`]): until 12-15 the title's own went
            // with its forward axis, a view space Streamline's SDK does not
            // describe (a point ahead had a negative clip w there).
            let seen = view.for_streamline(streamline_title_handed());
            let [right, up, forward, position] = seen.axes.map(|axis| axis.map(|v| v as f32));
            constants.view_to_clip = single(&seen.to_clip);
            constants.clip_to_view = single(&seen.from_clip);
            [constants.clip_to_prev_clip, constants.prev_clip_to_clip] = given;
            (constants.right, constants.up, constants.forward, constants.position) = (right, up, forward, position);
            // The aspect of the projection given, which is the camera's.
            constants.aspect = view.aspect;
            camera_given = if streamline_title_handed() { 3 } else { 1 + u8::from(seen.mirrored) };
        }
    }
    constants.jitter = inputs.jitter;
    // Streamline wants the vectors normalised (a screen's width is 1): the
    // upscaler's scale (to pixels of the vectors' texture) over that size,
    // as Darner gives it.
    constants.mvec_scale = [
        scale(inputs.vectors_scale[0]) / inputs.vectors_size[0].max(1) as f32,
        scale(inputs.vectors_scale[1]) / inputs.vectors_size[1].max(1) as f32,
    ];
    constants.near = projection.near;
    constants.far = projection.far;
    constants.fov = projection.fov;
    constants.depth_inverted = u8::from(inputs.depth_inverted);
    constants.camera_motion_included = 1;
    constants.motion_vectors_3d = 0;
    constants.reset = u8::from(reset);
    constants.motion_vectors_jittered = u8::from(inputs.vectors_jittered);
    if !crate::streamline::set_constants(frame, &constants) {
        return off(&mut earlier, &FAILED[Generator::Dlss.index()]);
    }
    let mut side = held(&SL_SIDE);
    if side.is_none() {
        *side = Presenting::new(host, swap_chain, (window, format));
    }
    let Some(p) = side.as_mut() else { return off(&mut earlier, &FAILED[Generator::Dlss.index()]) };
    // The HUD-less colour, at the back buffer's size: the title's picture
    // before its interface planes and our panel go over it (a copy where it
    // has the window's size, drawn stretched where not). With it DLSS-G
    // leaves the interface and the panel out of what it moves. Where the
    // title lays its interface over the picture itself, the picture as it
    // was before that (`captured`) is the one taken.
    let hudless: Option<ID3D12Resource> = if size == window {
        p.pictures_for(size, format, 0, &[]).map(|pictures| pictures.kept.clone())
    } else {
        sl_stretched(p, window, format)
    };
    let stretch = size != window;
    let mut tagged = false;
    let ran = p.run(host, |list| {
        // SAFETY: an open list of ours; the title's picture read where its
        // layout holds a copy's read or bracketed to where one does; our
        // picture and input copies in their states of rest, left in them.
        unsafe {
            if let (Some(kept), Some(source)) = (&hudless, &captured) {
                // Ours, a copy's destination at rest.
                if stretch {
                    list.ResourceBarrier(&[transition(
                        source,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    )]);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    crate::planes::record(host, list, kept, window, format, source, format, false);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
                    list.ResourceBarrier(&[transition(
                        source,
                        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                } else {
                    list.ResourceBarrier(&[transition(
                        source,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(kept, source);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
                    list.ResourceBarrier(&[transition(
                        source,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
            } else if let Some(kept) = &hudless {
                if stretch {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    crate::planes::record(host, list, kept, window, format, &shown.texture, format, false);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                } else {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(kept, &shown.texture);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                }
            }
        }
        // `LARP_FG_VECTORS_CHECK=1`: the frame's vectors against its camera.
        crate::fgcheck::frame(
            &host.device,
            list,
            &crate::fgcheck::Frame {
                depth: &inputs.copies.depth,
                vectors: &inputs.copies.vectors,
                rest: INPUT_REST,
                render: inputs.render,
                vectors_size: inputs.vectors_size,
                vectors_scale: inputs.vectors_scale,
                view: camera,
                reset,
            },
        );
        let extent = |w: u32, h: u32| crate::streamline::Extent { top: 0, left: 0, width: w, height: h };
        tagged = crate::streamline::tag(
            frame,
            list,
            crate::streamline::Tag {
                texture: &inputs.copies.depth,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.render[0], inputs.render[1]),
            },
            crate::streamline::Tag {
                texture: &inputs.copies.vectors,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.vectors_size[0], inputs.vectors_size[1]),
            },
            hudless.as_ref().map(|kept| crate::streamline::Tag {
                texture: kept,
                state: PICTURE_REST.0 as u32,
                extent: extent(window[0], window[1]),
            }),
        );
    });
    p.retire(Box::new((hudless.clone(), inputs.copies.clone(), captured.clone())));
    if ran {
        crate::fgcheck::ran(&p.fence, p.sent);
    }
    if !ran || !tagged {
        return off(&mut earlier, &FAILED[Generator::Dlss.index()]);
    }
    crate::streamline::dlssg(true, count, true);
    *earlier = camera;
    *held(&SL_SIZES) = Some(sizes);
    SL_TAGGED.store(true, Relaxed);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[Generator::Dlss.index()].fetch_add(u64::from(count), Relaxed);
    SL_STRETCH[SL_STRETCH_GIVEN].fetch_add(1, Relaxed);
    SL_STRETCH[SL_STRETCH_RESET].fetch_add(u64::from(reset), Relaxed);
    for (why, held) in [(0, inputs.reset), (1, changed)] {
        SL_RESET_WHY[why].fetch_add(u64::from(held), Relaxed);
    }
    if let Some(kind) = cut_kind {
        SL_RESET_WHY[kind].fetch_add(1, Relaxed);
    }
    // What Streamline was told of a frame, for one play's log: said at the
    // first frame given and whenever a part that stays from frame to frame
    // changes (sizes, flags, the vectors' scale, how the camera is given,
    // the HUD-less colour), a few times at most. The jitter and the planes
    // are this frame's.
    {
        use std::hash::{Hash, Hasher};
        const TOLD_MOST: u32 = 12;
        static TOLD: AtomicU64 = AtomicU64::new(0);
        static TOLD_TIMES: AtomicU32 = AtomicU32::new(0);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            sizes,
            window,
            constants.depth_inverted,
            constants.motion_vectors_jittered,
            camera_given,
            hudless.is_some(),
            captured.is_some(),
            constants.mvec_scale.map(f32::to_bits),
            count,
        )
            .hash(&mut hasher);
        let key = hasher.finish() | 1;
        if TOLD.swap(key, Relaxed) != key {
            let times = TOLD_TIMES.fetch_add(1, Relaxed);
            if times < TOLD_MOST {
                tracing::info!(
                    frame_token = frame,
                    asked_each = count,
                    render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                    vectors = format_args!("{}x{}", inputs.vectors_size[0], inputs.vectors_size[1]),
                    picture = format_args!("{}x{}", size[0], size[1]),
                    window = format_args!("{}x{}", window[0], window[1]),
                    vectors_scale = format_args!("{:.7},{:.7}", constants.mvec_scale[0], constants.mvec_scale[1]),
                    upscaler_scale = format_args!("{},{}", inputs.vectors_scale[0], inputs.vectors_scale[1]),
                    depth_inverted = constants.depth_inverted,
                    camera_motion_included = constants.camera_motion_included,
                    vectors_jittered = constants.motion_vectors_jittered,
                    vectors_dilated = constants.motion_vectors_dilated,
                    vectors_3d = constants.motion_vectors_3d,
                    orthographic = constants.orthographic,
                    reset = constants.reset,
                    jitter = format_args!("{:.4},{:.4}", constants.jitter[0], constants.jitter[1]),
                    near = constants.near,
                    far = constants.far,
                    fov_degrees = format_args!("{:.2}", constants.fov.to_degrees()),
                    aspect = format_args!("{:.4}", constants.aspect),
                    render_aspect = format_args!("{:.4}", inputs.render[0] as f32 / inputs.render[1].max(1) as f32),
                    camera = ["none: identities between the frames' clip spaces", "the title's, as Streamline's SDK describes one", "the title's, as Streamline's SDK describes one, the world mirrored", "the title's own projection and axes (LARP_SLFG_TITLE_HANDED=1)"]
                        [usize::from(camera_given.min(3))],
                    hudless = hudless.is_some(),
                    without_interface = captured.is_some(),
                    "DLSS frame generation: what Streamline is told of a frame (said when a lasting part changes{})",
                    if times + 1 == TOLD_MOST { "; not said again in this run" } else { "" }
                );
            }
        }
    }
    // How DLSS-G stands (as of the last present), each frame: a change of
    // status is said at once, the rest every ten seconds or so. As Darner
    // does: on, asked for 2 or more, yet showing one frame a present for
    // SL_STUCK_AFTER presents in a row, it is switched off (on again at the
    // next frame), at most SL_STUCK_TRIES times until it shows more again.
    if let Some((status, presented, most)) = crate::streamline::dlssg_state() {
        // The panel's shown rate (F9) counts the frames Streamline added to the last present.
        crate::overlay::perf::presented_more(u64::from(presented.saturating_sub(1)));
        // What the menu offers and a count asked for is held to.
        DLSS_MOST.store(most, Relaxed);
        SL_STRETCH[presented.min(5) as usize].fetch_add(1, Relaxed);
        // More shown than asked for: not the layer's doing (it gave a fixed
        // count), the driver's own setting (`crate::nvprofile::frame_generation_override`).
        static MORE: AtomicBool = AtomicBool::new(false);
        if presented > count + 1 && !MORE.swap(true, Relaxed) {
            tracing::warn!(
                asked_each = count,
                presented_each = presented,
                most_generated = most,
                driver = %crate::nvprofile::frame_generation_override().map_or_else(|| "its settings were not read".to_owned(), |driver| driver.said()),
                "DLSS frame generation: Streamline shows more pictures to each frame than the layer asked for ({count} generated, {} shown asked; {presented} shown): the count is not the layer's (said once)",
                count + 1
            );
        }
        static STATUS: AtomicU32 = AtomicU32::new(0);
        if STATUS.swap(status, Relaxed) != status {
            tracing::warn!(
                status = format_args!("{status:#x}"),
                "DLSS frame generation: DLSS-G status changed (0 fine; bits: 1 resolution too low, \
                 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 GetCurrentBackBufferIndex not called)"
            );
        }
        // A change between one frame a present and more, with who has the
        // front then: the log said only "running" every ten seconds, and a
        // drop to one frame a present was found at the moment the game lost
        // the front, by lining up two logs.
        static SHOWING: AtomicU32 = AtomicU32::new(0);
        let showing = u32::from(presented >= 2) + 1;
        let before = SHOWING.swap(showing, Relaxed);
        if before != showing {
            tracing::info!(
                presented_each = presented,
                status = format_args!("{status:#x}"),
                title_frame = crate::reflex::presenting_frame(),
                "DLSS frame generation: {} (the front: {})",
                if showing == 2 { "showing the generated frames" } else { "showing one frame a present" },
                crate::cardmem::foreground_owner()
            );
        }
        static STUCK: AtomicU32 = AtomicU32::new(0);
        static TRIES: AtomicU32 = AtomicU32::new(0);
        const SL_STUCK_AFTER: u32 = 90;
        const SL_STUCK_TRIES: u32 = 3;
        if presented >= 2 {
            STUCK.store(0, Relaxed);
            TRIES.store(0, Relaxed);
        } else if TRIES.load(Relaxed) < SL_STUCK_TRIES {
            let stuck = STUCK.fetch_add(1, Relaxed) + 1;
            // Build 35-fgh: the off-and-on retry is off by default (`LARP_FG_RETRY=1` brings it
            // back). In the testq run fgh1b it fired 3 times 2.6 s apart, the title's frames
            // around each ran 55-133 ms, and DLSS-G still showed one frame a present for the
            // rest of the walk, so the retry cost hitches and gained nothing. The mode the
            // player set stays given; the state is said once per episode.
            static RETRY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let retry = *RETRY.get_or_init(|| std::env::var("LARP_FG_RETRY").is_ok_and(|v| v.trim() == "1"));
            if stuck >= SL_STUCK_AFTER && !retry {
                STUCK.store(0, Relaxed);
                TRIES.store(SL_STUCK_TRIES, Relaxed);
                tracing::warn!(
                    presents = SL_STUCK_AFTER,
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: showed one frame a present for a while; left as asked, no off-and-on \
                     retry (LARP_FG_RETRY=1 retries)"
                );
            } else if stuck >= SL_STUCK_AFTER {
                STUCK.store(0, Relaxed);
                let tries = TRIES.fetch_add(1, Relaxed) + 1;
                crate::streamline::dlssg(false, count, false);
                tracing::warn!(
                    presents = SL_STUCK_AFTER,
                    tries,
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: showed one frame a present that long; switched off to be \
                     switched on again"
                );
            }
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = held(&LAST);
        if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
            *last = Some(Instant::now());
            let stretch: [u64; 9] = std::array::from_fn(|at| SL_STRETCH[at].swap(0, Relaxed));
            let markers = crate::reflex::markers_sent();
            let why: [u64; 6] = std::array::from_fn(|at| SL_RESET_WHY[at].swap(0, Relaxed));
            tracing::info!(
                status = format_args!("{status:#x}"),
                resets_title_sizes_turn_move_fov_back = ?why,
                presented_each = presented,
                most_generated = most,
                hudless = hudless.is_some(),
                without_interface = captured.is_some(),
                interface_planes = planes_over,
                asked_each = count,
                frames_given = stretch[SL_STRETCH_GIVEN],
                frames_not_given = stretch[SL_STRETCH_NOT_GIVEN],
                resets = stretch[SL_STRETCH_RESET],
                shown_each_0_to_5 = ?&stretch[..6],
                markers_sim_start_end_submit_start_end_present_start_end = ?&markers[..6],
                markers_refused = markers[6],
                "DLSS frame generation: running (since the last such line: the title's frames given to it and not, the frames with a reset, how many frames showed 0, 1, 2, 3, 4, 5 or more pictures at their present, and the Reflex markers sent by kind. interface_planes: the planes the \
                 title presents over its picture at this frame; with 0 and without_interface false, an interface the \
                 title draws is in the colour given as HUD-less, and DLSS-G moves it with the scene)"
            );
        }
    }
    false
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    if crate::streamline::active() && SL_EACH.load(Relaxed) != 0 {
        // Off for the resize (DLSS-G presents on a thread of its own while
        // on); the next frame with inputs turns it on again.
        crate::streamline::dlssg(false, SL_EACH.load(Relaxed), false);
        *held(&SL_EARLIER) = None;
        if let Some(p) = held(&SL_SIDE).as_ref() {
            p.wait();
        }
    }
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return };
    DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
    p.waiting.clear();
    p.anew = true;
    p.earlier = None;
    p.wait();
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer() {
    crate::host::frame_thread();
    let Some(host) = crate::host::host() else { return };
    let mut presenting = held(&PRESENTING);
    loop {
        let due = presenting.as_ref().and_then(|p| p.waiting.front().map(|(at, _)| *at));
        presenting = match due {
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                if at > now {
                    WAITING.wait_timeout(presenting, at - now).unwrap_or_else(|e| e.into_inner()).0
                } else {
                    if let Some(p) = presenting.as_mut()
                        && let Some((_, shown)) = p.waiting.pop_front()
                    {
                        let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
                        p.show(host, shown);
                    }
                    presenting
                }
            }
        };
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr] = [Generator::Dlss, Generator::Fsr].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} FSR contexts made, {} input copy pairs ({} dispatches found all {COPY_SETS} in use)",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES.load(Relaxed),
        COPIES_MADE.load(Relaxed),
        COPIES_BUSY.load(Relaxed),
    );
}

/// For the memory report (`crate::memreport`): the lengths of the tables.
pub(crate) fn mem_lens(out: &mut Vec<(&'static str, u64)>) {
    crate::memreport::push(out, "dlssfg_pending", PENDING.lock().unwrap_or_else(|e| e.into_inner()).len());
}

#[cfg(test)]
mod could_generate_tests {
    use super::{Generator, could_generate};

    #[test]
    fn no_generator_found_or_all_given_up_means_none_can() {
        assert_eq!(could_generate([Some(false), Some(false)], [false, false]), None);
        assert_eq!(could_generate([Some(true), Some(false)], [true, false]), None);
        assert_eq!(could_generate([Some(true), Some(true)], [true, true]), None);
    }

    /// Off in the menu is not "cannot": a generator that is there counts,
    /// whatever is asked for now.
    #[test]
    fn a_generator_that_is_there_or_not_asked_yet_could() {
        assert_eq!(could_generate([Some(true), Some(false)], [false, false]), Some(Generator::Dlss));
        assert_eq!(could_generate([Some(false), Some(true)], [false, false]), Some(Generator::Fsr));
        assert_eq!(could_generate([Some(true), Some(true)], [true, false]), Some(Generator::Fsr));
        assert_eq!(could_generate([None, Some(false)], [false, false]), Some(Generator::Dlss));
        assert_eq!(could_generate([Some(false), None], [false, false]), Some(Generator::Fsr));
    }
}
