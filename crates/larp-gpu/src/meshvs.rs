//! Mesh programs drawn as vertex shaders (`LARP_MESHVS`): the switch, the choice of a call's
//! form, the counts.
//!
//! Most of the title's geometry goes through the mesh stage. With the switch on, the mesh
//! calls of programs that have a vertex form (`larp_shader::emit::translate_vertex_form`) are
//! drawn by a vertex-form variant of their pipeline (`crate::pipeline::vertex_pipeline`),
//! through the fixed buffers of [`fixed`]:
//!
//! - `LARP_MESHVS` unset or `0`: off. Nothing here runs, nothing is allocated.
//! - `LARP_MESHVS=count`: every mesh call is counted per title pipeline: direct calls and
//!   their groups, indirect calls of one record without a count buffer (the ones a vertex form
//!   can take), indirect calls of more records or with a count buffer, calls drawn through
//!   the quad mask variant, calls a limit-study probe dropped, calls not drawn otherwise.
//! - `LARP_MESHVS=1`: on. A direct mesh call, and an indirect one of one record without a
//!   count buffer, is drawn in vertex form when its pipeline's variant is made and the filter
//!   passes its program ([`take`]); every other call is drawn in mesh form and counted by the
//!   reason ([`Why`]). Not counted, unless one of these asks for it ([`counts_asked`]):
//! - `LARP_MESHVS_COUNT=1`, `LARP_CARD_TIMES` (the bench's CT=1) or `LARP_MESHVS_SAMPLE`: with
//!   `LARP_MESHVS=1`, calls are counted as `count` counts them, and by form. (Counting costs
//!   0.3 to 0.5 CPU-ms a frame over all recording threads: cpu-1221.)
//! - `LARP_MESHVS_CLASS=a|ab|abc` (default `ab`): the classes of programs that get a vertex
//!   form. `abc` is for measuring only: class C is not what the console computes.
//! - `LARP_MESHVS_FIRST=console|host`: the wave a class B program's companion pass runs for.
//! - `LARP_MESHVS_CARD=1` (off by default): the vertex form's two fixed tables in the card's
//!   memory ([`fixed`]'s module).
//! - `LARP_MESHVS_ONLY`, `LARP_MESHVS_SKIP`: name parts or hashes joined by `+`: the programs
//!   taken, and those left in mesh form.
//! - The bench scenario line `meshvs <words joined by ;>` ([`set`]) narrows the form from a
//!   stop on: `off`, `on`, `class=a`, `only=...`, `skip=...`. Both forms exist, so the change
//!   costs nothing. It does nothing in a run started without `LARP_MESHVS=1`. Its word
//!   `cut=<slots>` launches only the first so many triangle slots of each group: groups with
//!   more triangles lose the rest, so it is for measuring only ([`launched`]).
//! - `LARP_MESHVS_SAMPLE=<frames>` (default 0: never): one frame in so many, every mesh call
//!   runs inside a pipeline-statistics query of its own (the mesh stage's runs and primitives,
//!   the clipper's and pixel stage's runs), resolved into a read-back buffer behind the call
//!   and summed per pipeline when the next sampled frame begins or a dump is written. That
//!   frame is slower: three more host calls per mesh call.
//!
//! [`dump`] writes `meshvs-<stop>.txt` where the census writes its file at a bench stop: a
//! row per pipeline with its programs' names, the class of its mesh program
//! (`larp_shader::emit::mesh_lane_class`, computed then, on a thread of its own: the title is
//! not held up), its counts a frame and its sampled sums; then totals by class.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use larp_shader::emit::LaneClass;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_QUERY_DATA_PIPELINE_STATISTICS1,
    D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    ID3D12GraphicsCommandList, ID3D12QueryHeap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

pub(crate) mod feed;
mod fixed;
mod indexed;
pub(crate) use fixed::{Fixed, MOST_GROUPS, fixed, group_input};
pub(crate) use indexed::indexed;

/// The draw records of a form of `vertices` a group: [`Fixed::records`], or with
/// `LARP_MESHVS_INDEXED=1` those of indexed draws. Or why there are none.
pub(crate) fn records(vertices: u32) -> Result<ID3D12Resource, String> {
    let fixed = fixed().ok_or("the fixed buffers were refused")?;
    let made = if feed::asked() {
        // (the step writes this form's records: these are only held)
        feed::step().ok_or("the index data step was refused")?;
        fixed.records(vertices)
    } else if options().indexed {
        indexed().ok_or("indexed draws were refused")?.records(vertices)
    } else {
        fixed.records(vertices)
    };
    made.map_err(|e| format!("its draw records were refused: {e}"))
}

/// What `LARP_MESHVS` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    /// Counters and classes; drawing as off.
    Count,
    /// The vertex form drawn (a later part; until then as [`Mode::Count`]).
    On,
}

/// `LARP_MESHVS`'s value: unset, empty or `0` off, `count`, `1` on. Anything else is off.
pub(crate) fn parse(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("count") => Mode::Count,
        Some("1") => Mode::On,
        _ => Mode::Off,
    }
}

/// `LARP_MESHVS_SAMPLE`'s value: frames between sampled frames; 0 (never) unless a number.
/// Under [`SAMPLE_LEAST`] it is raised to that: a sample is read when the next one begins.
pub(crate) fn parse_sample(value: Option<&str>) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        None | Some(0) => 0,
        Some(n) => n.max(SAMPLE_LEAST),
    }
}

/// The fewest frames between two sampled frames, and how old a sample must be to be read:
/// the card has long run a frame recorded this many frames ago.
const SAMPLE_LEAST: u64 = 8;

/// `LARP_MESHVS` and `LARP_MESHVS_SAMPLE`, read once, at the first ask.
fn settings() -> (Mode, u64) {
    static SET: OnceLock<(Mode, u64)> = OnceLock::new();
    *SET.get_or_init(|| {
        let mode = parse(std::env::var("LARP_MESHVS").ok().as_deref());
        if mode == Mode::Off {
            return (mode, 0);
        }
        let sample = parse_sample(std::env::var("LARP_MESHVS_SAMPLE").ok().as_deref());
        match mode {
            Mode::On => {
                let first = match options().first {
                    larp_shader::emit::FirstLane::Console => "console",
                    larp_shader::emit::FirstLane::Host => "host",
                };
                tracing::warn!("meshvs: {}, first {first}, sample {sample}", start_filter().text());
            }
            _ => tracing::warn!("meshvs: count, sample {sample} (mesh calls counted per pipeline; meshvs-<stop>.txt per bench stop)"),
        }
        (mode, sample)
    })
}

/// What `LARP_MESHVS` asked for.
#[inline]
pub(crate) fn mode() -> Mode {
    settings().0
}

/// Whether a run in `mode` counts its mesh calls: `count` always, `1` only if
/// `LARP_MESHVS_COUNT` is `1` (`count`), card times are taken (`card_times`: the bench's CT=1)
/// or frames are sampled (every `sample` frames, 0: never).
pub(crate) fn counts_asked(mode: Mode, count: Option<&str>, card_times: bool, sample: u64) -> bool {
    match mode {
        Mode::Off => false,
        Mode::Count => true,
        Mode::On => count.map(str::trim) == Some("1") || card_times || sample != 0,
    }
}

/// Whether mesh calls are counted ([`counts_asked`]).
#[inline]
pub(crate) fn counting() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let (mode, sample) = settings();
        let card_times = std::env::var("LARP_CARD_TIMES").is_ok_and(|v| !v.is_empty() && v != "0");
        counts_asked(mode, std::env::var("LARP_MESHVS_COUNT").ok().as_deref(), card_times, sample)
    })
}

/// Whether vertex forms are made and drawn (`LARP_MESHVS=1`).
#[inline]
pub(crate) fn on() -> bool {
    mode() == Mode::On
}

/// `LARP_MESHVS_CLASS` (`a`, `ab`, `abc`; anything else is `ab`) and `LARP_MESHVS_FIRST`
/// (`console`, `host`; anything else is `console`): how the vertex forms are made. And
/// `LARP_MESHVS_EARLY=1`: a vertex past its group's primitive count leaves first;
/// `LARP_MESHVS_TRIM=1`: loops left with nothing but their counting go;
/// `LARP_MESHVS_INDEXED=1`: the forms of indexed draws; `2`: those with the title's own
/// triangles ([`feed`]).
pub(crate) fn parse_options(class: Option<&str>, first: Option<&str>, early: Option<&str>, trim: Option<&str>, indexed: Option<&str>) -> larp_shader::emit::VertexOptions {
    use larp_shader::emit::{Classes, FirstLane, VertexOptions};
    let on = |v: Option<&str>| v.is_some_and(|v| v.trim() == "1");
    VertexOptions {
        classes: match class.map(str::trim) {
            Some("a") => Classes::A,
            Some("abc") => Classes::Abc,
            _ => Classes::Ab,
        },
        first: match first.map(str::trim) {
            Some("host") => FirstLane::Host,
            _ => FirstLane::Console,
        },
        early: on(early),
        trim: on(trim),
        indexed: on(indexed) || feed::asks(indexed),
    }
}

/// How this run's vertex forms are made, read once at the first ask: where the first
/// vertex form is made, so never with the switch off.
pub(crate) fn options() -> larp_shader::emit::VertexOptions {
    static SET: OnceLock<larp_shader::emit::VertexOptions> = OnceLock::new();
    *SET.get_or_init(|| {
        let read = |name: &str| std::env::var(name).ok();
        parse_options(
            read("LARP_MESHVS_CLASS").as_deref(),
            read("LARP_MESHVS_FIRST").as_deref(),
            read("LARP_MESHVS_EARLY").as_deref(),
            read("LARP_MESHVS_TRIM").as_deref(),
            read("LARP_MESHVS_INDEXED").as_deref(),
        )
    })
}

/// The vertex forms' pipelines: made, the ms their making took (the form's translation
/// with it where the cache had none), and those there are none of, by reason.
static MADE: Mutex<(u64, f64, Vec<(String, u64)>)> = Mutex::new((0, 0.0, Vec::new()));

/// A vertex form's pipeline was made in `ms`, or there is none (why): for [`made_line`].
pub(crate) fn made(ms: f64, made: Result<(), &str>) {
    let mut all = MADE.lock().unwrap_or_else(|e| e.into_inner());
    match made {
        Ok(()) => {
            all.0 += 1;
            all.1 += ms;
        }
        Err(why) => match all.2.iter_mut().find(|(w, _)| w == why) {
            Some((_, n)) => *n += 1,
            None => all.2.push((why.to_owned(), 1)),
        },
    }
}

/// "meshvs: vertex forms made N in M ms, refused K (reason: n; ...)", since the start.
pub(crate) fn made_line() -> String {
    let all = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let refused: u64 = all.2.iter().map(|(_, n)| n).sum();
    let mut reasons = all.2.clone();
    reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let reasons = reasons.iter().map(|(why, n)| format!("{why}: {n}")).collect::<Vec<_>>().join("; ");
    let reasons = if reasons.is_empty() { String::new() } else { format!(" ({reasons})") };
    format!("meshvs: vertex forms made {} in {:.0} ms, refused {refused}{reasons}", all.0, all.1)
}

/// Why a mesh call is drawn in mesh form with the switch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Why {
    /// The bench line said `off`.
    Off = 0,
    /// The filter leaves the program's class out.
    Class,
    /// `only` is set and names none of the pipeline's programs.
    Only,
    /// `skip` names one of the pipeline's programs.
    Skip,
    /// The vertex-form variant is queued or being made.
    Making,
    /// There is no variant: the program has no vertex form, or the pipeline cannot take one.
    Refused,
    /// An indirect call of more records than one, or with a count buffer of the title's.
    Many,
    /// `LARP_MESHVS_INDEXED=2`: no index data is made for it ([`feed`]).
    Unfed,
}

const WHYS: usize = 8;
const WHY_ALL: [Why; WHYS] = [Why::Off, Why::Class, Why::Only, Why::Skip, Why::Making, Why::Refused, Why::Many, Why::Unfed];
const WHY_TEXT: [&str; WHYS] = [
    "off at this stop",
    "class left out",
    "not in only",
    "in skip",
    "variant not made yet",
    "no variant",
    "more records or counted",
    "no index data",
];

/// The form a mesh call is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    Vertex,
    Mesh(Why),
}

/// What a call is told of its pipeline's vertex-form variant ([`take`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Variant {
    /// Made, of a program of this class (`a`, `b`, `c`).
    Ready(char),
    Making,
    Refused,
}

/// The form of a mesh call with the switch on. `convertible`: a direct call, or an indirect
/// one of one record without a count buffer. `variant` asks for the pipeline's variant
/// (which queues it at the first ask, whatever the filter says: a stop that turns the form
/// on finds it made). `passes` is the filter's word on a program of the class.
pub(crate) fn take(convertible: bool, variant: impl FnOnce() -> Variant, passes: impl FnOnce(char) -> Result<(), Why>) -> Form {
    if !convertible {
        return Form::Mesh(Why::Many);
    }
    match variant() {
        Variant::Making => Form::Mesh(Why::Making),
        Variant::Refused => Form::Mesh(Why::Refused),
        Variant::Ready(class) => match passes(class) {
            Ok(()) => Form::Vertex,
            Err(why) => Form::Mesh(why),
        },
    }
}

/// Which of the made vertex forms are drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Filter {
    on: bool,
    /// Classes a, b, c.
    classes: [bool; 3],
    only: Vec<String>,
    skip: Vec<String>,
}

impl Filter {
    /// On, every class of `classes`, every program.
    fn of(classes: larp_shader::emit::Classes) -> Filter {
        use larp_shader::emit::Classes;
        Filter {
            on: true,
            classes: [true, classes != Classes::A, classes == Classes::Abc],
            only: Vec::new(),
            skip: Vec::new(),
        }
    }

    /// `self` with `words` applied (joined by `;`): `off`, `on`, `class=a|ab|abc`,
    /// `only=<terms joined by +>`, `skip=<terms>`. A class can only be left out, never
    /// added: a class the run made no forms of has none. Unknown words are returned.
    fn with<'a>(mut self, words: &'a str) -> (Filter, Vec<&'a str>) {
        let terms = |t: &str| t.split('+').map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).collect::<Vec<_>>();
        let mut unknown = Vec::new();
        for word in words.split(';').map(str::trim).filter(|w| !w.is_empty()) {
            match word.split_once('=') {
                None if word == "off" => self.on = false,
                None if word == "on" => self.on = true,
                Some(("class", c)) if matches!(c, "a" | "ab" | "abc") => {
                    self.classes[1] &= c != "a";
                    self.classes[2] &= c == "abc";
                }
                Some(("only", t)) => self.only = terms(t),
                Some(("skip", t)) => self.skip = terms(t),
                _ => unknown.push(word),
            }
        }
        (self, unknown)
    }

    /// Whether a pipeline whose mesh program is of `class` and whose programs are named
    /// `names` (each with its hash, as the probes name them) is drawn in vertex form.
    fn passes(&self, class: char, names: &str) -> Result<(), Why> {
        if !self.on {
            return Err(Why::Off);
        }
        if !matches!(class, 'a' | 'b' | 'c') || !self.classes[class as usize - 'a' as usize] {
            return Err(Why::Class);
        }
        if !self.only.is_empty() && !self.only.iter().any(|t| names.contains(t.as_str())) {
            return Err(Why::Only);
        }
        if self.skip.iter().any(|t| names.contains(t.as_str())) {
            return Err(Why::Skip);
        }
        Ok(())
    }

    /// "on, class ab, only -, skip -".
    fn text(&self) -> String {
        let list = |terms: &[String]| if terms.is_empty() { "-".to_owned() } else { terms.join("+") };
        let class: String = "abc".chars().zip(self.classes).filter(|c| c.1).map(|c| c.0).collect();
        format!(
            "{}, class {}, only {}, skip {}",
            if self.on { "on" } else { "off" },
            if class.is_empty() { "-" } else { &class },
            list(&self.only),
            list(&self.skip)
        )
    }
}

/// The filter the run starts with: the classes its forms are made of, `LARP_MESHVS_ONLY`
/// and `LARP_MESHVS_SKIP`.
fn start_filter() -> Filter {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let words = format!("only={};skip={}", var("LARP_MESHVS_ONLY"), var("LARP_MESHVS_SKIP"));
    Filter::of(options().classes).with(&words).0
}

/// The filter now, and its number: 0 until the first ask, then counted up by each [`set`].
static FILTER: std::sync::RwLock<Option<Filter>> = std::sync::RwLock::new(None);
static FILTER_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The bench scenario's line `meshvs <words>`: the filter from this stop on is the run's
/// start filter with `words` applied (none: the start filter). One line in the log. Nothing
/// in a run without `LARP_MESHVS=1`.
pub fn set(words: &str) {
    if !on() {
        return;
    }
    let (cut, words) = cut_word(words);
    set_cut(cut);
    let (filter, unknown) = start_filter().with(&words);
    if !unknown.is_empty() {
        tracing::warn!(?unknown, "meshvs: words of the bench line that are not off, on, class=, only= or skip= are ignored");
    }
    let text = filter.text();
    *FILTER.write().unwrap_or_else(|e| e.into_inner()) = Some(filter);
    let epoch = FILTER_EPOCH.fetch_add(1, Relaxed) + 1;
    tracing::warn!("meshvs filter {epoch}: {text}");
}

/// The slots of the scenario line's `cut=<slots>` (1 to 127; none: every slot), and the line
/// without it.
fn cut_word(words: &str) -> (Option<u32>, String) {
    let mut cut = None;
    let rest: Vec<&str> = words
        .split(';')
        .filter(|w| match w.trim().strip_prefix("cut=").and_then(|n| n.trim().parse::<u32>().ok()) {
            Some(n) if (1..128).contains(&n) => {
                cut = Some(n);
                false
            }
            _ => true,
        })
        .collect();
    (cut, rest.join(";"))
}

/// The vertices a group is cut to and their draw records; null: no cut. What it points to is
/// never let go: a recording thread may be reading it.
static CUT: std::sync::atomic::AtomicPtr<(u32, ID3D12Resource)> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// The cut from now on: `slots` triangle slots a group, or none.
fn set_cut(slots: Option<u32>) {
    let made = slots.and_then(|slots| Some((slots * 3, fixed()?.records(slots * 3).ok()?)));
    if let Some((vertices, _)) = &made {
        tracing::warn!("meshvs cut: {} triangle slots a group are launched, for measuring: triangles are missing", vertices / 3);
    }
    CUT.store(made.map_or(std::ptr::null_mut(), |cut| Box::into_raw(Box::new(cut))), std::sync::atomic::Ordering::Release);
}

/// What a call in vertex form launches a group with: its form's vertices and their draw
/// records, or the cut's ([`set_cut`]) where that is less.
pub(crate) fn launched(draw: &crate::pipeline::host::VertexDraw) -> (u32, &ID3D12Resource) {
    // SAFETY: null, or a box that is never let go.
    match unsafe { CUT.load(std::sync::atomic::Ordering::Acquire).as_ref() } {
        Some((vertices, records)) if *vertices < draw.vertices => (*vertices, records),
        _ => (draw.vertices, &draw.records),
    }
}

/// The filter's word on a pipeline whose mesh program is of `class`, kept in the pipeline's
/// `cell` for the current filter; `names` gives its programs' names when the filter changed.
pub(crate) fn verdict(cell: &std::sync::atomic::AtomicU32, class: char, names: impl FnOnce() -> String) -> Result<(), Why> {
    let mut epoch = FILTER_EPOCH.load(Relaxed);
    if epoch == 0 {
        // The first ask of the run: the start filter.
        let mut filter = FILTER.write().unwrap_or_else(|e| e.into_inner());
        if filter.is_none() {
            *filter = Some(start_filter());
            FILTER_EPOCH.store(1, Relaxed);
        }
        epoch = FILTER_EPOCH.load(Relaxed).max(1);
    }
    let decode = |code: u8| if code == 0 { Ok(()) } else { Err(WHY_ALL[usize::from(code - 1) % WHYS]) };
    let kept = cell.load(Relaxed);
    if kept >> 8 == epoch & 0xff_ffff {
        return decode(kept as u8);
    }
    let names = names();
    let word = match FILTER.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(filter) => filter.passes(class, &names),
        None => Err(Why::Off),
    };
    let code = match word {
        Ok(()) => 0,
        Err(why) => why as u8 + 1,
    };
    cell.store((epoch & 0xff_ffff) << 8 | u32::from(code), Relaxed);
    word
}

/// Whether the host list's input state is ours: the triangle list and the group stream on
/// slot 0, set for a call in vertex form. The title's must be back before its next draw
/// with vertex input.
#[derive(Debug, Default)]
pub(crate) struct Input {
    ours: bool,
}

impl Input {
    /// Before a call in vertex form: whether the list must be given our topology and the
    /// group stream (it has them from the call before otherwise).
    pub(crate) fn take(&mut self) -> bool {
        !std::mem::replace(&mut self.ours, true)
    }

    /// Before a draw of the title's with vertex input: whether the list has our topology,
    /// so the title's must be set again (its vertex buffers are set by every draw whose
    /// record of them was dropped, which [`Input::take`]'s caller does).
    pub(crate) fn give_back(&mut self) -> bool {
        std::mem::take(&mut self.ours)
    }

    /// The host list has nothing of ours: a new list, or one something else recorded into.
    pub(crate) fn forget(&mut self) {
        self.ours = false;
    }
}

/// How a mesh call went, for [`Counts::call`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Call {
    /// A direct call of this many groups.
    Direct(u32),
    /// An indirect call of one record without a count buffer.
    IndirectOne,
    /// An indirect call of more records, or with a count buffer of the title's.
    IndirectMany,
}

/// Why a mesh call was not drawn, for [`Counts::missed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Missed {
    /// A limit-study probe dropped it.
    Probe,
    /// Anything else: no host pipeline yet, a refusal, a skipped pipeline.
    Other,
}

const DIRECT_CALLS: usize = 0;
const DIRECT_GROUPS: usize = 1;
const INDIRECT_ONE: usize = 2;
const INDIRECT_MANY: usize = 3;
const QUAD: usize = 4;
const PROBE_DROPPED: usize = 5;
const UNDRAWN: usize = 6;
/// Sampled: calls, mesh stage runs, by direct (0) and indirect (1).
const S_CALLS: usize = 7;
const S_RUNS: usize = 9;
/// Sampled: the direct calls' groups as the CPU named them (what [`S_RUNS`] of direct calls
/// should equal if the card counts a run per group).
const S_DIRECT_GROUPS: usize = 11;
const S_PRIMS: usize = 12;
const S_CLIPPED: usize = 13;
const S_PIXELS: usize = 14;
/// Calls drawn in vertex form: direct calls, their groups, indirect calls.
const V_DIRECT_CALLS: usize = 15;
const V_DIRECT_GROUPS: usize = 16;
const V_INDIRECT: usize = 17;
/// Convertible or not, calls drawn in mesh form with the switch on, by [`Why`].
const WHY: usize = 18;
/// Sampled: the primitives the mesh-form calls gave the rasterizer (`CPrimitives`).
const S_RENDERED: usize = WHY + WHYS;
/// Sampled, of calls in vertex form: calls and vertex stage runs by direct (0) and indirect
/// (1), the direct calls' groups, the primitives put in (three vertices each, the culled
/// ones with them), those given to the rasterizer, the pixel runs.
const SV_CALLS: usize = S_RENDERED + 1;
const SV_RUNS: usize = SV_CALLS + 2;
const SV_DIRECT_GROUPS: usize = SV_RUNS + 2;
const SV_PRIMS: usize = SV_DIRECT_GROUPS + 1;
const SV_RENDERED: usize = SV_PRIMS + 1;
const SV_PIXELS: usize = SV_RENDERED + 1;
const FIELDS: usize = SV_PIXELS + 1;

/// One title pipeline's counts.
pub(crate) struct Counts {
    /// Its programs' names with their hashes, as the probes and the census name them.
    names: String,
    /// Its first stage's container: the mesh program, classified when a dump is written.
    container: Vec<u8>,
    n: [AtomicU64; FIELDS],
}

static ENTRIES: Mutex<Vec<Arc<Counts>>> = Mutex::new(Vec::new());

fn entries() -> std::sync::MutexGuard<'static, Vec<Arc<Counts>>> {
    ENTRIES.lock().unwrap_or_else(|e| e.into_inner())
}

/// How many pipelines have counts (none with the switch off).
#[cfg(test)]
fn allocated() -> usize {
    entries().len()
}

/// A new pipeline's counts. Only asked for while [`counting`].
pub(crate) fn entry(names: String, container: Vec<u8>) -> Arc<Counts> {
    let e = Arc::new(Counts { names, container, n: [const { AtomicU64::new(0) }; FIELDS] });
    entries().push(e.clone());
    e
}

impl Counts {
    fn add(&self, field: usize, n: u64) {
        self.n[field].fetch_add(n, Relaxed);
    }

    /// A mesh call that was drawn; `quad`: through the quad mask variant.
    pub(crate) fn call(&self, call: Call, quad: bool) {
        match call {
            Call::Direct(groups) => {
                self.add(DIRECT_CALLS, 1);
                self.add(DIRECT_GROUPS, u64::from(groups));
            }
            Call::IndirectOne => self.add(INDIRECT_ONE, 1),
            Call::IndirectMany => self.add(INDIRECT_MANY, 1),
        }
        if quad {
            self.add(QUAD, 1);
        }
    }

    /// With the switch on: the form a drawn mesh call took.
    pub(crate) fn form(&self, form: Form, call: Call) {
        match (form, call) {
            (Form::Vertex, Call::Direct(groups)) => {
                self.add(V_DIRECT_CALLS, 1);
                self.add(V_DIRECT_GROUPS, u64::from(groups));
            }
            (Form::Vertex, _) => self.add(V_INDIRECT, 1),
            (Form::Mesh(why), _) => self.add(WHY + why as usize, 1),
        }
    }

    /// A mesh call that was not drawn.
    pub(crate) fn missed(&self, why: Missed) {
        self.add(if why == Missed::Probe { PROBE_DROPPED } else { UNDRAWN }, 1);
    }

    fn take(&self) -> [u64; FIELDS] {
        std::array::from_fn(|i| self.n[i].swap(0, Relaxed))
    }
}

/// The slots of the query heap: the mesh calls one sampled frame can hold (the street has
/// about 7,600).
const SLOTS: u32 = 32_768;
const SLOT_BYTES: u64 = size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>() as u64;

/// The statistics queries of the sampled frames.
struct Sample {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// `back`, mapped for good.
    at: *const D3D12_QUERY_DATA_PIPELINE_STATISTICS1,
    /// The sampled frame the slots are of (`u64::MAX`: none yet, or dropped by [`reset`]).
    frame: u64,
    /// Whose call each used slot holds, whether it was indirect and its groups if direct,
    /// and whether it was drawn in vertex form.
    slots: Vec<(Arc<Counts>, Call, bool)>,
    /// Sampled frames read so far since the last dump, and calls that found no slot.
    frames_read: u64,
    overflow: u64,
}

// SAFETY: the heap and buffer are free-threaded D3D12 objects; the mapping is read only under
// the mutex that holds the sample.
unsafe impl Send for Sample {}

static SAMPLE: Mutex<Option<Sample>> = Mutex::new(None);
/// Set when the heap or its buffer could not be made: no sampling, said once.
static NO_SAMPLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn make_sample() -> Option<Sample> {
    let device = &crate::host::host()?.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(SLOTS) * SLOT_BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut at = std::ptr::null_mut();
    // SAFETY: plain object creation; a read-back buffer may stay mapped.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1, Count: SLOTS, NodeMask: 0 },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .ok()?;
        back.as_ref()?.Map(0, None, Some(&mut at)).ok()?;
    }
    crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &readback, back.as_ref()?);
    Some(Sample { heap: heap?, back: back?, at: at.cast(), frame: u64::MAX, slots: Vec::new(), frames_read: 0, overflow: 0 })
}

impl Sample {
    /// Adds the slots' results to their pipelines' sums and frees the slots. The caller
    /// knows the card has run the frame.
    fn read(&mut self) {
        if self.frame == u64::MAX {
            self.slots.clear();
            return;
        }
        for (slot, (counts, call, vertex)) in self.slots.drain(..).enumerate() {
            // SAFETY: within the mapped buffer of `SLOTS` records; the card wrote it frames ago.
            let s = unsafe { self.at.add(slot).read_volatile() };
            let indirect = usize::from(!matches!(call, Call::Direct(_)));
            if vertex {
                counts.add(SV_CALLS + indirect, 1);
                counts.add(SV_RUNS + indirect, s.VSInvocations);
                if let Call::Direct(groups) = call {
                    counts.add(SV_DIRECT_GROUPS, u64::from(groups));
                }
                counts.add(SV_PRIMS, s.IAPrimitives);
                counts.add(SV_RENDERED, s.CPrimitives);
                counts.add(SV_PIXELS, s.PSInvocations);
                continue;
            }
            counts.add(S_RENDERED, s.CPrimitives);
            counts.add(S_CALLS + indirect, 1);
            counts.add(S_RUNS + indirect, s.MSInvocations);
            if let Call::Direct(groups) = call {
                counts.add(S_DIRECT_GROUPS, u64::from(groups));
            }
            counts.add(S_PRIMS, s.MSPrimitives);
            counts.add(S_CLIPPED, s.CInvocations);
            counts.add(S_PIXELS, s.PSInvocations);
        }
        self.frames_read += 1;
        self.frame = u64::MAX;
    }
}

/// An open statistics query of a mesh call ([`begin`]).
pub(crate) struct Open(u32);

/// Before a mesh call of the pipeline `counts` is recorded into `list` (`vertex`: in vertex
/// form): on a sampled frame, a statistics query begun around it. `None` on every other
/// frame, with sampling off, and when the frame's slots are used up.
pub(crate) fn begin(list: &ID3D12GraphicsCommandList, counts: &Arc<Counts>, call: Call, vertex: bool) -> Option<Open> {
    let every = settings().1;
    if every == 0 {
        return None;
    }
    let frame = crate::frame::current();
    if frame % every != 0 || NO_SAMPLE.load(Relaxed) {
        return None;
    }
    let mut guard = SAMPLE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = make_sample();
        if guard.is_none() {
            NO_SAMPLE.store(true, Relaxed);
            tracing::warn!("meshvs: no pipeline-statistics query heap on this host; LARP_MESHVS_SAMPLE does nothing");
            return None;
        }
    }
    let sample = guard.as_mut()?;
    if sample.frame != frame {
        // The sample before this one is `every` frames old: read it, then the slots are free.
        sample.read();
        sample.frame = frame;
    }
    let slot = sample.slots.len() as u32;
    if slot >= SLOTS {
        sample.overflow += 1;
        return None;
    }
    sample.slots.push((counts.clone(), call, vertex));
    // SAFETY: an open list; a slot no open query uses (the frame that used it last was read).
    unsafe { list.BeginQuery(&sample.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, slot) };
    Some(Open(slot))
}

/// Behind the mesh call [`begin`] opened a query for, on the same list: the query's end and
/// its result into the read-back buffer.
pub(crate) fn end(list: &ID3D12GraphicsCommandList, open: Open) {
    let guard = SAMPLE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(sample) = guard.as_ref() else { return };
    // SAFETY: an open list, the query begun on it, the layer's own read-back buffer.
    unsafe {
        list.EndQuery(&sample.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, open.0);
        list.ResolveQueryData(
            &sample.heap,
            D3D12_QUERY_TYPE_PIPELINE_STATISTICS1,
            open.0,
            1,
            &sample.back,
            u64::from(open.0) * SLOT_BYTES,
        );
    }
}

/// Clears the counts (the bench, where a stop's hold begins). A sample not read yet is
/// dropped: it was taken before the hold.
pub fn reset() {
    feed::peek::begin();
    if !counting() {
        return;
    }
    for e in entries().iter() {
        e.take();
    }
    if let Some(sample) = SAMPLE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        sample.frame = u64::MAX;
        sample.slots.clear();
        (sample.frames_read, sample.overflow) = (0, 0);
    }
}

/// A pipeline's row of a dump: its names, its container and its counts.
struct Row {
    names: String,
    container: Vec<u8>,
    n: [u64; FIELDS],
}

/// Writes the counts since the last call (or [`reset`]) as `meshvs-<label>.txt` in `dir`, per
/// frame over `frames`, and clears them. Without counting ([`counting`]): no file. The file is
/// written by a thread of its own, which classifies the mesh programs first.
pub fn dump(dir: &std::path::Path, label: &str, frames: u64) {
    if !counting() {
        if on() {
            tracing::info!("{} (at {label}; calls not counted, no table: LARP_MESHVS_COUNT=1 or the bench's CT=1)", made_line());
        }
        return;
    }
    let (sampled, overflow) = match SAMPLE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        Some(sample) => {
            // The last sample, if the card has surely run it.
            if sample.frame != u64::MAX && crate::frame::current() >= sample.frame + SAMPLE_LEAST {
                sample.read();
            }
            (std::mem::take(&mut sample.frames_read), std::mem::take(&mut sample.overflow))
        }
        None => (0, 0),
    };
    let rows: Vec<Row> = entries()
        .iter()
        .map(|e| (e, e.take()))
        .filter(|(_, n)| n.iter().any(|&x| x != 0))
        .map(|(e, n)| Row { names: e.names.clone(), container: e.container.clone(), n })
        .collect();
    let mut head = format!(
        "# meshvs {label}: mesh calls a frame over {} frames; {} pipelines; sample every {} frames, {sampled} sampled \
         frames read, {overflow} calls past the sample's slots\n",
        frames.max(1),
        rows.len(),
        settings().1
    );
    if on() {
        let filter = FILTER.read().unwrap_or_else(|e| e.into_inner()).as_ref().map_or_else(|| start_filter().text(), Filter::text);
        let mut made = made_line();
        if let Some(fed) = feed::line() {
            made = format!("{made}\n# {fed}");
        }
        tracing::warn!("{made} (at {label}; filter: {filter})");
        head.push_str(&format!("# filter: {filter}\n# {made}\n"));
    }
    let path = dir.join(format!("meshvs-{label}.txt"));
    let work = move || {
        let text = report(&head, rows, frames, classify);
        if let Err(e) = std::fs::write(&path, text) {
            tracing::warn!("meshvs: {} not written: {e}", path.display());
        }
    };
    if let Err(e) = std::thread::Builder::new().name("meshvs dump".into()).stack_size(16 << 20).spawn(work) {
        tracing::warn!("meshvs: no thread for the dump: {e}");
    }
}

/// The class of a mesh program and why it has none, kept by the container's hash: each
/// program is translated once more for it, the first time a dump names it.
fn classify(container: &[u8]) -> (char, String) {
    static KNOWN: Mutex<Option<HashMap<[u8; 32], (char, String)>>> = Mutex::new(None);
    let key = *blake3::hash(container).as_bytes();
    if let Some(known) = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|k| k.get(&key)) {
        return known.clone();
    }
    let made = std::panic::catch_unwind(|| larp_shader::emit::mesh_lane_class(container));
    let class = match made {
        Ok(Ok((class, _))) => (class.letter(), class_text(class)),
        Ok(Err(e)) => ('?', format!("not translated: {e}")),
        Err(_) => ('?', "not translated: a panic".to_owned()),
    };
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key, class.clone());
    class
}

fn class_text(class: LaneClass) -> String {
    match class {
        LaneClass::No(why) => format!("no: {why}"),
        other => other.word().to_owned(),
    }
}

/// The dump's text: `head`, a row per pipeline (most calls first), then totals by class.
fn report(head: &str, mut rows: Vec<Row>, frames: u64, classify: impl Fn(&[u8]) -> (char, String)) -> String {
    use std::fmt::Write as _;
    let frames = frames.max(1) as f64;
    let calls = |n: &[u64; FIELDS]| n[DIRECT_CALLS] + n[INDIRECT_ONE] + n[INDIRECT_MANY];
    rows.sort_by(|a, b| calls(&b.n).cmp(&calls(&a.n)).then_with(|| a.names.cmp(&b.names)));
    let mut text = head.to_owned();
    text.push_str(
        "# class\tdirect calls\tdirect groups\tindirect, one record\tindirect, more or counted\tthrough the quad variant\t\
         dropped by a probe\tnot drawn\tsampled direct calls\ttheir groups\ttheir mesh runs\tsampled indirect calls\t\
         their mesh runs\tsampled primitives\tsampled clipper runs\tsampled pixel runs\tmesh runs an indirect call\t\
         primitives a mesh run\tform\tvertex form: direct calls\ttheir groups\tindirect calls\tmesh form: off at this stop\t\
         class left out\tnot in only\tin skip\tvariant not made yet\tno variant\tmore records or counted\tno index data\t\
         sampled rendered primitives, mesh form\tsampled vertex-form direct calls\ttheir groups\ttheir vertex runs\t\
         sampled vertex-form indirect calls\ttheir vertex runs\tsampled primitives put in\t\
         sampled rendered primitives, vertex form\tsampled pixel runs, vertex form\tvertex runs a direct group\t\
         class in words\tprograms\n",
    );
    // The columns of the switch on: the form, the calls in vertex form, those in mesh form
    // by reason, and the sampled sums of both forms.
    let vertex_calls = |n: &[u64; FIELDS]| n[V_DIRECT_CALLS] + n[V_INDIRECT];
    let mesh_whys = |n: &[u64; FIELDS]| n[WHY..WHY + WHYS].iter().sum::<u64>();
    let per = |n: u64| format!("{:.2}", n as f64 / frames);
    let ratio = |a: u64, b: u64| if b == 0 { "-".to_owned() } else { format!("{:.2}", a as f64 / b as f64) };
    // By class letter: pipelines and the summed counts.
    let mut totals: Vec<(char, u64, [u64; FIELDS])> = Vec::new();
    for row in &rows {
        let (letter, words) = classify(&row.container);
        let n = &row.n;
        let form = match (vertex_calls(n), mesh_whys(n)) {
            (0, 0) => "-",
            (_, 0) => "vertex",
            (0, _) => "mesh",
            _ => "both",
        };
        let mut more = format!("{form}\t{}\t{}\t{}", per(n[V_DIRECT_CALLS]), per(n[V_DIRECT_GROUPS]), per(n[V_INDIRECT]));
        for why in 0..WHYS {
            let _ = write!(more, "\t{}", per(n[WHY + why]));
        }
        let _ = write!(
            more,
            "\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            n[S_RENDERED],
            n[SV_CALLS],
            n[SV_DIRECT_GROUPS],
            n[SV_RUNS],
            n[SV_CALLS + 1],
            n[SV_RUNS + 1],
            n[SV_PRIMS],
            n[SV_RENDERED],
            n[SV_PIXELS],
            ratio(n[SV_RUNS], n[SV_DIRECT_GROUPS]),
        );
        let _ = writeln!(
            text,
            "{letter}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{more}\t{words}\t{}",
            per(n[DIRECT_CALLS]),
            per(n[DIRECT_GROUPS]),
            per(n[INDIRECT_ONE]),
            per(n[INDIRECT_MANY]),
            per(n[QUAD]),
            per(n[PROBE_DROPPED]),
            per(n[UNDRAWN]),
            n[S_CALLS],
            n[S_DIRECT_GROUPS],
            n[S_RUNS],
            n[S_CALLS + 1],
            n[S_RUNS + 1],
            n[S_PRIMS],
            n[S_CLIPPED],
            n[S_PIXELS],
            ratio(n[S_RUNS + 1], n[S_CALLS + 1]),
            ratio(n[S_PRIMS], n[S_RUNS] + n[S_RUNS + 1]),
            row.names
        );
        let at = match totals.iter().position(|t| t.0 == letter) {
            Some(at) => at,
            None => {
                totals.push((letter, 0, [0; FIELDS]));
                totals.len() - 1
            }
        };
        totals[at].1 += 1;
        for (sum, x) in totals[at].2.iter_mut().zip(n) {
            *sum += x;
        }
    }
    totals.sort_by_key(|t| t.0);
    let all: u64 = totals.iter().map(|t| calls(&t.2)).sum();
    let _ = writeln!(text, "# totals by class (A plain, B companion, C lane-guarded, - no vertex form, ? not translated):");
    for (letter, pipelines, n) in &totals {
        let _ = writeln!(
            text,
            "# {letter}: {pipelines} pipelines, {} calls a frame ({:.1} %): direct {} ({} groups), indirect of one record {}, \
             indirect of more or counted {}, quad variant {}, probe-dropped {}, not drawn {}; sampled: mesh runs a direct \
             group {}, mesh runs an indirect call {}, primitives a mesh run {}, pixel runs a primitive {}",
            per(calls(n)),
            if all == 0 { 0.0 } else { 100.0 * calls(n) as f64 / all as f64 },
            per(n[DIRECT_CALLS]),
            per(n[DIRECT_GROUPS]),
            per(n[INDIRECT_ONE]),
            per(n[INDIRECT_MANY]),
            per(n[QUAD]),
            per(n[PROBE_DROPPED]),
            per(n[UNDRAWN]),
            ratio(n[S_RUNS], n[S_DIRECT_GROUPS]),
            ratio(n[S_RUNS + 1], n[S_CALLS + 1]),
            ratio(n[S_PRIMS], n[S_RUNS] + n[S_RUNS + 1]),
            ratio(n[S_PIXELS], n[S_PRIMS]),
        );
    }
    let sum = |f: usize| totals.iter().map(|t| t.2[f]).sum::<u64>();
    // With the switch on: the forms by class, then the mesh form by reason.
    let formed: u64 = totals.iter().map(|t| vertex_calls(&t.2) + mesh_whys(&t.2)).sum();
    if formed != 0 {
        let share = |x: u64| 100.0 * x as f64 / formed as f64;
        let _ = writeln!(text, "# forms by class (calls a frame; sampled sums are of the sampled frames):");
        for (letter, _, n) in &totals {
            let _ = writeln!(
                text,
                "# {letter}: vertex form {} ({:.1} %): direct {} ({} groups), indirect {}; mesh form {}; sampled: vertex runs a \
                 direct group {}, vertex runs an indirect call {}, rendered primitives in mesh form {}, in vertex form {}, \
                 pixel runs in mesh form {}, in vertex form {}",
                per(vertex_calls(n)),
                share(vertex_calls(n)),
                per(n[V_DIRECT_CALLS]),
                per(n[V_DIRECT_GROUPS]),
                per(n[V_INDIRECT]),
                per(mesh_whys(n)),
                ratio(n[SV_RUNS], n[SV_DIRECT_GROUPS]),
                ratio(n[SV_RUNS + 1], n[SV_CALLS + 1]),
                n[S_RENDERED],
                n[SV_RENDERED],
                n[S_PIXELS],
                n[SV_PIXELS],
            );
        }
        let vertex: u64 = totals.iter().map(|t| vertex_calls(&t.2)).sum();
        let reasons = (0..WHYS).map(|why| format!("{} {}", WHY_TEXT[why], per(sum(WHY + why)))).collect::<Vec<_>>().join(", ");
        let _ = writeln!(
            text,
            "# forms: vertex {} calls a frame ({:.1} %), mesh {} ({:.1} %): {reasons}",
            per(vertex),
            share(vertex),
            per(formed - vertex),
            share(formed - vertex),
        );
    }
    let _ = writeln!(
        text,
        "# all: {} calls a frame: direct {} ({} groups), indirect of one record {}, indirect of more or counted {}",
        per(all),
        per(sum(DIRECT_CALLS)),
        per(sum(DIRECT_GROUPS)),
        per(sum(INDIRECT_ONE)),
        per(sum(INDIRECT_MANY)),
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_read_as_written() {
        assert_eq!(parse(None), Mode::Off);
        assert_eq!(parse(Some("")), Mode::Off);
        assert_eq!(parse(Some("0")), Mode::Off);
        assert_eq!(parse(Some("count")), Mode::Count);
        assert_eq!(parse(Some(" count ")), Mode::Count);
        assert_eq!(parse(Some("1")), Mode::On);
        assert_eq!(parse(Some("on")), Mode::Off);
        assert_eq!(parse(Some("2")), Mode::Off);
        assert_eq!(parse_sample(None), 0);
        assert_eq!(parse_sample(Some("0")), 0);
        assert_eq!(parse_sample(Some("x")), 0);
        assert_eq!(parse_sample(Some("30")), 30);
        assert_eq!(parse_sample(Some("2")), SAMPLE_LEAST);
    }

    #[test]
    fn the_forms_options_are_read_as_written() {
        use larp_shader::emit::{Classes, FirstLane, VertexOptions};
        assert_eq!(parse_options(None, None, None, None, None), VertexOptions::default());
        assert_eq!(parse_options(None, None, None, None, None), VertexOptions { classes: Classes::Ab, first: FirstLane::Console, early: false, trim: false, indexed: false });
        assert_eq!(parse_options(Some("a"), Some("host"), Some("1"), Some(" 1 "), Some("1")), VertexOptions { classes: Classes::A, first: FirstLane::Host, early: true, trim: true, indexed: true });
        assert_eq!(parse_options(Some(" abc "), Some("console"), None, None, None).classes, Classes::Abc);
        assert_eq!(parse_options(Some("c"), Some("wave"), Some("0"), Some("on"), Some("")), VertexOptions::default());
    }

    #[test]
    fn mesh_calls_are_counted_only_when_asked() {
        for asked in [(None, false, 0), (Some("1"), true, 8)] {
            assert!(!counts_asked(Mode::Off, asked.0, asked.1, asked.2));
            assert!(counts_asked(Mode::Count, asked.0, asked.1, asked.2));
        }
        assert!(!counts_asked(Mode::On, None, false, 0));
        assert!(!counts_asked(Mode::On, Some("0"), false, 0));
        assert!(counts_asked(Mode::On, Some(" 1 "), false, 0));
        assert!(counts_asked(Mode::On, None, true, 0));
        assert!(counts_asked(Mode::On, None, false, 8));
    }

    /// The tests run without `LARP_MESHVS`: off, and nothing of the lever is allocated.
    #[test]
    fn off_allocates_nothing() {
        if std::env::var_os("LARP_MESHVS").is_some() {
            return;
        }
        assert_eq!(mode(), Mode::Off);
        assert!(!counting());
        reset();
        let dir = std::env::temp_dir().join(format!("larp-meshvs-off-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dump(&dir, "stop", 10);
        assert!(!dir.join("meshvs-stop.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(allocated(), 0);
        assert!(SAMPLE.lock().unwrap().is_none());
    }

    fn counts() -> Counts {
        Counts { names: String::new(), container: Vec::new(), n: [const { AtomicU64::new(0) }; FIELDS] }
    }

    #[test]
    fn calls_are_counted_by_kind() {
        let c = counts();
        c.call(Call::Direct(4), false);
        c.call(Call::Direct(2), true);
        c.call(Call::IndirectOne, false);
        c.call(Call::IndirectOne, true);
        c.call(Call::IndirectOne, false);
        c.call(Call::IndirectMany, false);
        c.missed(Missed::Probe);
        c.missed(Missed::Other);
        c.missed(Missed::Other);
        let n = c.take();
        assert_eq!(n[..7], [2, 6, 3, 1, 2, 1, 2]);
        assert_eq!(c.take(), [0; FIELDS]);
    }

    #[test]
    fn the_report_sums_by_class() {
        let row = |names: &str, class: u8, set: &[(usize, u64)]| {
            let mut n = [0; FIELDS];
            for &(f, x) in set {
                n[f] = x;
            }
            Row { names: names.to_owned(), container: vec![class], n }
        };
        let rows = vec![
            row("MS_A[01] PS_A[02]", b'A', &[(DIRECT_CALLS, 20), (DIRECT_GROUPS, 80), (S_CALLS, 2), (S_DIRECT_GROUPS, 8), (S_RUNS, 8), (S_PRIMS, 400)]),
            row("MS_B[03] PS_B[04]", b'B', &[(INDIRECT_ONE, 60), (QUAD, 10), (S_CALLS + 1, 6), (S_RUNS + 1, 15), (S_PRIMS, 300), (S_PIXELS, 900)]),
            row("MS_B2[05] PS_B[04]", b'B', &[(INDIRECT_ONE, 10), (INDIRECT_MANY, 10)]),
            row("MS_X[06] PS_X[07]", b'?', &[(PROBE_DROPPED, 10)]),
        ];
        let classify = |c: &[u8]| (c[0] as char, format!("class {}", c[0] as char));
        let text = report("# head\n", rows, 10, classify);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "# head");
        assert!(lines[1].starts_with("# class\tdirect calls\t"));
        // Most calls first; a frame's share of each count; the sampled ratios.
        assert_eq!(
            lines[2],
            "B\t0.00\t0.00\t6.00\t0.00\t1.00\t0.00\t0.00\t0\t0\t0\t6\t15\t300\t0\t900\t2.50\t20.00\t-\t0.00\t0.00\t0.00\t0.00\t\
             0.00\t0.00\t0.00\t0.00\t0.00\t0.00\t0.00\t0\t0\t0\t0\t0\t0\t0\t0\t0\t-\tclass B\tMS_B[03] PS_B[04]"
        );
        let columns = |line: &str| line.split('\t').count();
        assert!(lines[1..6].iter().all(|line| columns(line) == columns(lines[1])), "a row has the header's columns");
        assert!(lines[3].starts_with("A\t2.00\t8.00\t0.00\t"));
        assert!(lines[3].contains("\t-\t50.00\t-\t0.00\t"));
        assert!(lines[3].ends_with("\tclass A\tMS_A[01] PS_A[02]"));
        assert!(lines[4].starts_with("B\t0.00\t0.00\t1.00\t1.00\t"));
        assert!(lines[5].starts_with("?\t0.00\t0.00\t0.00\t0.00\t0.00\t1.00\t"));
        assert!(lines[6].starts_with("# totals by class"));
        assert!(lines[7].starts_with("# ?: 1 pipelines, 0.00 calls a frame (0.0 %)"), "{}", lines[7]);
        assert!(lines[8].starts_with("# A: 1 pipelines, 2.00 calls a frame (20.0 %): direct 2.00 (8.00 groups)"), "{}", lines[8]);
        assert!(lines[8].contains("mesh runs a direct group 1.00"));
        assert!(
            lines[9].starts_with(
                "# B: 2 pipelines, 8.00 calls a frame (80.0 %): direct 0.00 (0.00 groups), indirect of one record 7.00, \
                 indirect of more or counted 1.00, quad variant 1.00"
            ),
            "{}",
            lines[9]
        );
        assert!(lines[9].contains("mesh runs an indirect call 2.50, primitives a mesh run 20.00, pixel runs a primitive 3.00"));
        assert_eq!(
            lines[10],
            "# all: 10.00 calls a frame: direct 2.00 (8.00 groups), indirect of one record 7.00, indirect of more or counted 1.00"
        );
        // With the switch off, or in count mode, no call has a form: no lines of forms.
        assert_eq!(lines.len(), 11);
    }

    /// With the switch on: a row's form and its calls by form and reason, the forms by
    /// class and the reasons summed.
    #[test]
    fn the_report_tells_the_forms() {
        let row = |names: &str, class: u8, set: &[(usize, u64)]| {
            let mut n = [0; FIELDS];
            for &(f, x) in set {
                n[f] = x;
            }
            Row { names: names.to_owned(), container: vec![class], n }
        };
        let rows = vec![
            row(
                "MS_A[01] PS_A[02]",
                b'A',
                &[
                    (DIRECT_CALLS, 30),
                    (DIRECT_GROUPS, 90),
                    (INDIRECT_ONE, 30),
                    (V_DIRECT_CALLS, 30),
                    (V_DIRECT_GROUPS, 90),
                    (V_INDIRECT, 20),
                    (WHY + Why::Making as usize, 10),
                    (SV_CALLS, 3),
                    (SV_DIRECT_GROUPS, 9),
                    (SV_RUNS, 3456),
                    (SV_PRIMS, 1152),
                    (SV_RENDERED, 700),
                    (SV_PIXELS, 5000),
                ],
            ),
            row("MS_C[03] PS_C[04]", b'C', &[(INDIRECT_ONE, 30), (WHY + Why::Refused as usize, 30), (S_RENDERED, 800), (S_PIXELS, 6000)]),
            row("MS_M[05] PS_M[06]", b'A', &[(INDIRECT_MANY, 10), (WHY + Why::Many as usize, 10)]),
        ];
        let classify = |c: &[u8]| (c[0] as char, String::new());
        let text = report("# head\n", rows, 10, classify);
        let lines: Vec<&str> = text.lines().collect();
        // (the row: class, 17 columns of the count mode, then the form's)
        let cells: Vec<&str> = lines[2].split('\t').collect();
        assert_eq!(cells[0], "A");
        assert_eq!(
            cells[18..40],
            [
                "both", "3.00", "9.00", "2.00", "0.00", "0.00", "0.00", "0.00", "1.00", "0.00", "0.00", "0.00", "0", "3", "9", "3456", "0", "0",
                "1152", "700", "5000", "384.00"
            ]
        );
        assert_eq!(lines[3].split('\t').nth(18), Some("mesh"));
        assert_eq!(lines[4].split('\t').nth(18), Some("mesh"));
        let forms = lines.iter().position(|l| l.starts_with("# forms by class")).expect("the forms' lines");
        assert!(
            lines[forms + 1].starts_with("# A: vertex form 5.00 (50.0 %): direct 3.00 (9.00 groups), indirect 2.00; mesh form 2.00;"),
            "{}",
            lines[forms + 1]
        );
        assert!(lines[forms + 1].contains("vertex runs a direct group 384.00"));
        assert!(lines[forms + 2].starts_with("# C: vertex form 0.00 (0.0 %)"));
        assert!(lines[forms + 2].contains("rendered primitives in mesh form 800, in vertex form 0, pixel runs in mesh form 6000"));
        assert_eq!(
            lines[forms + 3],
            "# forms: vertex 5.00 calls a frame (50.0 %), mesh 5.00 (50.0 %): off at this stop 0.00, class left out 0.00, not \
             in only 0.00, in skip 0.00, variant not made yet 1.00, no variant 3.00, more records or counted 1.00, no index data 0.00"
        );
        assert!(lines[forms + 4].starts_with("# all: 10.00 calls a frame"));
        assert_eq!(lines.len(), forms + 5);
    }

    /// The choice of a call's form: what is asked, in which order, and each reason.
    #[test]
    fn a_call_takes_the_vertex_form_when_all_agree() {
        let pass = |_: char| Ok(());
        assert_eq!(take(true, || Variant::Ready('a'), pass), Form::Vertex);
        assert_eq!(take(true, || Variant::Making, pass), Form::Mesh(Why::Making));
        assert_eq!(take(true, || Variant::Refused, pass), Form::Mesh(Why::Refused));
        assert_eq!(take(true, || Variant::Ready('b'), |_| Err(Why::Skip)), Form::Mesh(Why::Skip));
        // A call that cannot be converted asks for no variant (none is queued for it).
        assert_eq!(take(false, || panic!("asked"), pass), Form::Mesh(Why::Many));
        // The variant is asked for whatever the filter says: it is queued at an `off` stop.
        let asked = std::cell::Cell::new(false);
        let variant = || {
            asked.set(true);
            Variant::Making
        };
        assert_eq!(take(true, variant, |_| Err(Why::Off)), Form::Mesh(Why::Making));
        assert!(asked.get());
        // The filter is asked with the variant's class.
        assert_eq!(take(true, || Variant::Ready('c'), |class| if class == 'c' { Err(Why::Class) } else { Ok(()) }), Form::Mesh(Why::Class));
    }

    #[test]
    fn the_cut_is_taken_out_of_the_line() {
        assert_eq!(cut_word(""), (None, String::new()));
        assert_eq!(cut_word("cut=64"), (Some(64), String::new()));
        assert_eq!(cut_word("skip=A+B; cut= 48;class=a"), (Some(48), "skip=A+B;class=a".to_owned()));
        // not a number of slots under a group's: left in the line, which says it is unknown
        for word in ["cut=0", "cut=128", "cut=x", "cut="] {
            assert_eq!(cut_word(word), (None, word.to_owned()));
        }
    }

    #[test]
    fn the_filter_is_read_as_written() {
        use larp_shader::emit::Classes;
        let names = "MS_DeferredFoliage[00112233aabbccdd] PS_Deferred[1122334455667788]";
        let start = Filter::of(Classes::Ab);
        assert_eq!(start.text(), "on, class ab, only -, skip -");
        assert_eq!(start.passes('a', names), Ok(()));
        assert_eq!(start.passes('b', names), Ok(()));
        assert_eq!(start.passes('c', names), Err(Why::Class));
        assert_eq!(start.passes('-', names), Err(Why::Class));
        let with = |words: &str| start.clone().with(words).0;
        assert_eq!(with("off").passes('a', names), Err(Why::Off));
        assert_eq!(with("off;on").passes('a', names), Ok(()));
        assert_eq!(with("class=a").passes('b', names), Err(Why::Class));
        assert_eq!(with("class=a").passes('a', names), Ok(()));
        // A class the run made no forms of cannot be added.
        assert_eq!(with("class=abc").text(), "on, class ab, only -, skip -");
        assert_eq!(Filter::of(Classes::Abc).with("class=abc").0.passes('c', names), Ok(()));
        assert_eq!(Filter::of(Classes::Abc).with("class=ab").0.passes('c', names), Err(Why::Class));
        assert_eq!(Filter::of(Classes::A).text(), "on, class a, only -, skip -");
        assert_eq!(with("only=Deferred").passes('a', names), Ok(()));
        assert_eq!(with("only=Shadow+Cascade").passes('a', names), Err(Why::Only));
        assert_eq!(with("only=Shadow+00112233aabbccdd").passes('a', names), Ok(()));
        assert_eq!(with("skip=Foliage+Skin").passes('a', names), Err(Why::Skip));
        assert_eq!(with("only=Deferred;skip=Skin").passes('a', names), Ok(()));
        assert_eq!(with("only=Deferred;skip=Skin").text(), "on, class ab, only Deferred, skip Skin");
        assert_eq!(start.clone().with("class=b;fast;only").1, ["class=b", "fast", "only"]);
        assert_eq!(start.clone().with("only=;skip=").0, start);
    }

    /// A pipeline's word is kept for the filter it was given under, and asked again under
    /// the next (the names are not made twice under one filter).
    #[test]
    fn a_verdict_is_kept_until_the_filter_changes() {
        let decode = |cell: &std::sync::atomic::AtomicU32| cell.load(Relaxed);
        let cell = std::sync::atomic::AtomicU32::new(0);
        // (the switch is off in the tests: the cell's encoding is what is checked)
        cell.store(7 << 8 | u32::from(Why::Skip as u8 + 1), Relaxed);
        assert_eq!(decode(&cell) >> 8, 7);
        assert_eq!(WHY_ALL[(decode(&cell) as u8 - 1) as usize], Why::Skip);
        for (i, why) in WHY_ALL.iter().enumerate() {
            assert_eq!(*why as usize, i, "the reasons' numbers are their places");
        }
        assert_eq!(WHY_TEXT.len(), WHYS);
    }

    #[test]
    fn calls_are_counted_by_form() {
        let c = counts();
        c.form(Form::Vertex, Call::Direct(5));
        c.form(Form::Vertex, Call::Direct(2));
        c.form(Form::Vertex, Call::IndirectOne);
        c.form(Form::Mesh(Why::Making), Call::Direct(9));
        c.form(Form::Mesh(Why::Many), Call::IndirectMany);
        c.form(Form::Mesh(Why::Many), Call::IndirectMany);
        let n = c.take();
        assert_eq!(n[V_DIRECT_CALLS..=V_INDIRECT], [2, 7, 1]);
        assert_eq!(n[WHY..WHY + WHYS], [0, 0, 0, 0, 1, 0, 2, 0]);
    }

    /// The list's input state: ours from the first call in vertex form until the title's
    /// next draw with vertex input, or until the list has nothing set.
    #[test]
    fn the_input_state_is_given_back_once() {
        let mut input = Input::default();
        assert!(!input.give_back(), "nothing of ours on a list no vertex form was drawn on");
        assert!(input.take(), "the first call sets ours");
        assert!(!input.take(), "the next finds it set");
        assert!(!input.take());
        assert!(input.give_back(), "the title's draw sets its own again");
        assert!(!input.give_back(), "once");
        assert!(input.take(), "and a call after it sets ours again");
        input.forget();
        assert!(input.take(), "a new host list has nothing of ours");
        input.forget();
        assert!(!input.give_back(), "and nothing to give back");
    }
}
