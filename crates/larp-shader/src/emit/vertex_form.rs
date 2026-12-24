//! A mesh program as a vertex shader (`LARP_MESHVS`): the vertex form.
//!
//! The mesh form runs one lane per vertex and primitive of a group. The vertex form is
//! drawn with three vertices a primitive and no index buffer: vertex `v` of group `g` is
//! corner `v % 3` of primitive `v / 3`. It runs the program as the primitive's lane to
//! learn the primitive's word, then as the lane of the corner that word names, and stores
//! what that lane exports. A primitive that is culled or that no lane exports, and a corner
//! no lane gives a position, get a position of four NaN: no pixel, as the mesh form's
//! primitive of three equal corners.
//!
//! The lowering is the mesh form's, in one mode ([`super::lower::with_vertex_form`]):
//!
//! - the lane number, the group number and the first-lane reads are left as markers or read
//!   from the inputs ([`Shader::vertex_form_op`]);
//! - a vertex export is a `storeOutput` and a primitive export a marker with its word;
//! - nothing is counted or culled beforehand (no `setMeshOutputCounts`).
//!
//! [`Shader::end_vertex_form`] then has [`super::bitcode::twice`] make the passes and
//! declares a vertex shader: `SV_VertexID` and the group ([`GROUP_SEMANTIC`], one word for
//! each instance) in, the mesh form's per-vertex outputs out, element for element, so that
//! the pixel stage links as it does to the mesh form.
//!
//! A primitive's word is read by one function for both forms ([`primitive_word`]).
//!
//! First-lane reads, by the program's class ([`LaneClass`], [`VertexOptions`]):
//!
//! - values shared in the console wave ([`LaneClass::Plain`]): each read is its operand;
//! - a lane's own value, read where every lane of the wave runs ([`LaneClass::Companion`]):
//!   before each pass a companion pass runs the program as the first lane of the thread's
//!   wave and keeps each read's operand, which the pass then takes
//!   ([`super::bitcode::twice`]). The wave is the console's, or the host's
//!   ([`FirstLane`]);
//! - a lane's own value under a branch the lanes take differently
//!   ([`LaneClass::LaneGuarded`]): no vertex form, unless asked for with [`Classes::Abc`],
//!   which reads the operand as for the first class. That is not the console's meaning; it
//!   is for measuring alone.
//!
//! Nothing in the layer asks for a vertex form yet.
//!
//! The idea of lowering a mesh program a second time as the vertex shader of a draw is the
//! fork bymsec/victory-rx580's (commit 84b3f22, GPL-3.0, itself after meshemu and
//! pascal-gtx10). No line of it is taken: its lane is `vertex id & mask` of an indexed draw
//! whose indices a compute pass writes, and its first-lane read is always its operand.

use super::bitcode::twice::{Kind, Plan};
use super::bitcode::{Attr, Bin, Module, Ty, V, pred};
use super::container::SigElement;
use super::shader::{Shader, flags};
use super::{HostShader, LaneClass, lower, mesh_lane_class, reuse, translate_as};
use crate::ShaderError;

/// The semantic of the vertex form's group input: an unsigned word, one for each instance.
/// The host's input layout names it; `SV_VertexID` is the form's other input.
pub const GROUP_SEMANTIC: &str = "LARPGROUP";

/// The bits of an indexed form's index that name the lane ([`VertexOptions::indexed`]): a mesh
/// group has at most 128 lanes.
pub const LANE_BITS: u32 = 7;

/// Which classes of mesh programs get a vertex form (`LARP_MESHVS_CLASS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Classes {
    /// [`LaneClass::Plain`] alone.
    A,
    /// And [`LaneClass::Companion`], with a companion pass.
    #[default]
    Ab,
    /// And [`LaneClass::LaneGuarded`], its reads taken as the lane's own value: not what
    /// the console computes where the lanes differ. For measuring alone.
    Abc,
}

/// The wave whose first lane a companion pass runs as (`LARP_MESHVS_FIRST`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FirstLane {
    /// The console's wave (64 lanes, or 32 where the program says so).
    #[default]
    Console,
    /// The host's wave where it is narrower (32 lanes on a host of such waves): what the
    /// mesh form reads there today. To tell the two apart in a picture.
    Host,
}

/// How a vertex form is made ([`translate_vertex_form`]). Its bytes follow these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct VertexOptions {
    pub classes: Classes,
    pub first: FirstLane,
    /// `LARP_MESHVS_EARLY`: a vertex past the primitive count its group states leaves before
    /// the passes, where the program says the count early enough
    /// ([`super::bitcode::twice`]). The same outputs: the console draws no such primitive.
    pub early: bool,
    /// `LARP_MESHVS_TRIM`: loops of which a pass kept only the counting go
    /// (`bitcode/opt/empty_loops.rs`), and with `early` what a pass computed for lanes past the
    /// count alone (`bitcode/opt/known_count.rs`). The same outputs.
    pub trim: bool,
    /// `LARP_MESHVS_INDEXED`: the form of an indexed draw whose index data names, for corner
    /// `c` of triangle `t` of the group, the corner's vertex number, as the mesh's own triangle
    /// list has it. The program then runs as that vertex's lane alone, once for the triangles
    /// that share the vertex, and `early` and `trim` have nothing to do.
    ///
    /// An index is the vertex's lane in its low [`LANE_BITS`] bits and a group number above
    /// them, added to the group word's: one draw may hold many groups, or each its own.
    pub indexed: bool,
}

impl VertexOptions {
    /// What a program of `class` and a console wave of `1 << wave_bits` lanes gets: no
    /// vertex form (why), or one, with the bits of the wave of its companion pass if it has
    /// one.
    pub(super) fn companion(self, class: LaneClass, wave_bits: u32) -> Result<Option<u32>, &'static str> {
        match (class, self.classes) {
            (LaneClass::Plain, _) | (LaneClass::LaneGuarded, Classes::Abc) => Ok(None),
            (LaneClass::Companion, Classes::Ab | Classes::Abc) => Ok(Some(match self.first {
                FirstLane::Console => wave_bits,
                FirstLane::Host if lower::host_uses_wave32() => wave_bits.min(5),
                FirstLane::Host => wave_bits,
            })),
            (LaneClass::Companion, Classes::A) => Err("a vertex form of a first-lane read of a lane's own value"),
            (LaneClass::LaneGuarded, _) => Err("a vertex form of a first-lane read under a branch the lanes take differently"),
            (LaneClass::No(why), _) => Err(why),
        }
    }
}

thread_local! {
    /// The wave bits of the companion pass of the vertex form being lowered on this thread
    /// ([`with_companion`]).
    static COMPANION: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` (the lowering of one vertex form) with this companion.
pub(super) fn with_companion<R>(bits: Option<u32>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<u32>);
    impl Drop for Restore {
        fn drop(&mut self) {
            COMPANION.set(self.0);
        }
    }
    let _was = Restore(COMPANION.replace(bits));
    f()
}

thread_local! {
    /// [`VertexOptions::early`], [`VertexOptions::trim`] and [`VertexOptions::indexed`] of the
    /// vertex form being lowered on this thread.
    static CUTS: std::cell::Cell<(bool, bool, bool)> = const { std::cell::Cell::new((false, false, false)) };
}

/// Runs `f` (the lowering of one vertex form) with [`VertexOptions::early`],
/// [`VertexOptions::trim`] and [`VertexOptions::indexed`] as `options` has them.
pub(super) fn with_cuts<R>(options: VertexOptions, f: impl FnOnce() -> R) -> R {
    struct Restore((bool, bool, bool));
    impl Drop for Restore {
        fn drop(&mut self) {
            CUTS.set(self.0);
        }
    }
    let _was = Restore(CUTS.replace((options.early, options.trim, options.indexed)));
    f()
}

/// Whether the vertex form being lowered loses its empty loops.
pub(super) fn trim() -> bool {
    CUTS.get().1
}

/// Whether the vertex form being lowered is the one of an indexed draw.
pub(super) fn indexed() -> bool {
    CUTS.get().2
}

/// `LARP_MESHVS_WORDS=1` (`larp meshvs build` alone, never in the game): with
/// [`VertexOptions::indexed`], a form that puts its lane's primitive word in the position's
/// first column and does nothing else, to read what a program's triangles are made of.
fn words() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MESHVS_WORDS").is_ok_and(|v| v.trim() == "1"))
}

/// Whether the vertex form being lowered marks its group's primitive count.
pub(super) fn early() -> bool {
    CUTS.get().0
}

/// `LARP_MESHVS_ONE_COMPANION=1`: the vertex form's second companion pass runs only for a
/// corner whose lane is in another console wave than the primitive's; else the first one's
/// values are taken ([`super::bitcode::twice`]). The same results, less work a corner. One of
/// [`crate::SWITCHES`]. Off unless set.
pub(super) fn one_companion() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MESHVS_ONE_COMPANION").is_ok_and(|v| v.trim() == "1"))
}

/// `LARP_MESHVS_HOIST=1`: after the clean-up, a value the vertex form's copies of the body
/// compute apart is computed once, in the nearest block above them all, where that may run
/// anywhere (`bitcode::opt` `hoist_shared`: arithmetic, handles, and reads through views that
/// bound their accesses). The same results, fewer loads a corner, but more values held at a
/// time: on the card some programs gain and others lose (12-17), so the switch also takes the
/// programs it is for (hashes of 16 digits, separated by commas). One of [`crate::SWITCHES`].
/// Off unless set.
pub(super) fn hoist() -> bool {
    static FOR: std::sync::OnceLock<Hoist> = std::sync::OnceLock::new();
    FOR.get_or_init(|| Hoist::parse(&std::env::var("LARP_MESHVS_HOIST").unwrap_or_default())).of(super::by_hash::current_hash())
}

/// The programs `LARP_MESHVS_HOIST` is for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Hoist {
    All,
    Only(Vec<u64>),
}

impl Hoist {
    fn parse(value: &str) -> Self {
        match value.trim() {
            "1" => Self::All,
            v => Self::Only(v.split(',').map(str::trim).filter(|h| h.len() == 16).filter_map(|h| u64::from_str_radix(h, 16).ok()).collect()),
        }
    }

    fn of(&self, hash: u64) -> bool {
        match self {
            Self::All => true,
            Self::Only(list) => list.contains(&hash),
        }
    }
}

/// The vertex form's inputs, by number.
pub(super) const VERTEX_INPUT: u32 = 0;
pub(super) const GROUP_INPUT: u32 = 1;

/// Refusals of the vertex form (the program side of what takes it).
pub(super) const PER_PRIMITIVE: &str = "a vertex form of a mesh program with per-primitive outputs";
const GROUP_MEMORY: &str = "a vertex form of a mesh program with group memory";
const NO_POSITION: &str = "a vertex form of a mesh program without a float position output";
const NOT_TRIANGLES: &str = "a vertex form of a mesh program not drawing triangles";
const MESH_LEFT: &str = "a vertex form with a mesh-stage operation left";
const IDS_LEFT: &str = "a vertex form with a thread or group id left";
const WAVE_LEFT: &str = "a vertex form with a wave operation other than a first-lane read";
const BARRIER_LEFT: &str = "a vertex form with a barrier";
const WRITES_LEFT: &str = "a vertex form with a store or an atomic";

/// Why a function of this name (a `dx.op` without its overload) may not be called by a
/// vertex form: what a vertex shader has not, or what would run once a pass instead of
/// once a lane.
fn refused(name: &str) -> Option<&'static str> {
    let op = name.strip_prefix("dx.op.")?;
    let op = op.split('.').next().unwrap_or(op);
    Some(match op {
        "setMeshOutputCounts" | "emitIndices" | "storeVertexOutput" | "storePrimitiveOutput" | "getMeshPayload" => MESH_LEFT,
        "flattenedThreadIdInGroup" | "threadIdInGroup" | "threadId" | "groupId" => IDS_LEFT,
        "barrierByMemoryType" | "barrierByMemoryHandle" | "barrierByNodeRecordHandle" => BARRIER_LEFT,
        "bufferStore" | "rawBufferStore" | "textureStore" | "textureStoreSample" | "bufferUpdateCounter" | "atomicBinOp"
        | "atomicCompareExchange" | "writeSamplerFeedback" | "writeSamplerFeedbackBias" | "writeSamplerFeedbackLevel"
        | "writeSamplerFeedbackGrad" => WRITES_LEFT,
        _ if op.starts_with("wave") || op.starts_with("quad") || op == "isHelperLane" => WAVE_LEFT,
        _ => return None,
    })
}

/// A primitive's word as both forms read it: whether the primitive is culled (an `i1`) and
/// the vertex number of each corner (`i32`s), built in `block`.
///
/// Bit 31 culls. Corner `k` is ten bits from bit `10 * k`, of which `mask` are the vertex
/// number (`super::corner_index_mask`: all ten, or nine without the edge flag). A corner at
/// or past `written`, the vertices some lane can write, culls the primitive too: the mesh
/// form would read a vertex nothing set, and the vertex form has no lane to run for it.
///
/// The mesh form passes the corners of a primitive that is not culled to `emitIndices`; the
/// vertex form runs its vertex pass as the lane of one of them.
pub(super) fn primitive_word(m: &mut Module, block: usize, word: V, mask: u32, written: Option<u32>) -> (V, [V; 3]) {
    let z = m.i32(0);
    let mut culled = m.cmp(block, pred::SLT, word, z);
    let mut corners = [z; 3];
    for (k, slot) in corners.iter_mut().enumerate() {
        let (shift, mask) = (m.i32(10 * k as u32), m.i32(mask));
        let i = m.bin(block, Bin::LShr, word, shift);
        let i = m.bin(block, Bin::And, i, mask);
        if let Some(n) = written {
            let n = m.i32(n);
            let past = m.cmp(block, pred::IUGE, i, n);
            culled = m.bin(block, Bin::Or, culled, past);
        }
        *slot = i;
    }
    (culled, corners)
}

/// The vertex form's part of [`primitive_word`]: whether the primitive of `word` is culled,
/// and the lane of the corner that vertex `vertex` of the draw is (corner `vertex % 3`).
fn corner_of(m: &mut Module, block: usize, word: V, vertex: V, mask: u32, written: Option<u32>) -> (V, V) {
    let (culled, corners) = primitive_word(m, block, word, mask, written);
    let three = m.i32(3);
    let k = m.bin(block, Bin::URem, vertex, three);
    let (zero, one) = (m.i32(0), m.i32(1));
    let second = m.cmp(block, pred::EQ, k, one);
    let later = m.select(block, second, corners[1], corners[2]);
    let first = m.cmp(block, pred::EQ, k, zero);
    (culled, m.select(block, first, corners[0], later))
}

/// A call of `dx.op.<name>` in `block`, as [`Shader::op`] makes one (for the code built
/// where only the module is at hand).
pub(super) fn dx(m: &mut Module, block: usize, name: &str, attr: Attr, ret: Ty, opcode: u32, args: &[V]) -> V {
    let i32t = m.int(32);
    let f = m.dx_op(name, attr, ret, i32t, args);
    let mut all = Vec::with_capacity(args.len() + 1);
    all.push(m.i32(opcode));
    all.extend_from_slice(args);
    m.call(block, f, all)
}

impl Shader {
    /// Begins the vertex form of this mesh program (its mesh state is set): from here on the
    /// lowering's lane, group and first-lane reads are the vertex form's
    /// ([`Shader::vertex_form_op`]). The inputs are `SV_VertexID` and the group word, whatever
    /// the console's container declared for the mesh stage.
    pub(super) fn begin_vertex_form(&mut self) {
        let input = |name: &str, kind: u8, row: u32| SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 5,
            interp: 0,
            row: Some(row),
            col: 0,
            cols: 1,
            usage: 0,
            half: false,
        };
        self.inputs = vec![input("SV_VertexID", 1, VERTEX_INPUT), input(GROUP_SEMANTIC, 0, GROUP_INPUT)];
        self.vertex_form = true;
    }

    /// What the vertex form has in place of a `dx.op` of the mesh form, if anything:
    ///
    /// - `flattenedThreadIdInGroup` (96): the lane marker, which each pass fills in;
    /// - `groupId` (94): the group input for x (the mesh form's groups are x alone: y and z
    ///   are 0);
    /// - `waveReadLaneFirst` (118): a first-lane marker.
    pub(super) fn vertex_form_op(&mut self, block: usize, opcode: u32, args: &[V]) -> Option<V> {
        match opcode {
            96 => Some(self.m.mark_thread(block)),
            94 if self.m.int_value(args[0]) == Some(0) => {
                self.inputs[GROUP_INPUT as usize].usage |= 1;
                let i32t = self.t.i32;
                let args = [self.m.i32(GROUP_INPUT), self.m.i32(0), self.m.i8(0), self.m.undef(i32t)];
                let group = dx(&mut self.m, block, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
                if !indexed() {
                    return Some(group);
                }
                // (an index names its group above the lane's bits: [`LANE_BITS`])
                let args = [self.m.i32(VERTEX_INPUT), self.m.i32(0), self.m.i8(0), self.m.undef(i32t)];
                let id = dx(&mut self.m, block, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
                let bits = self.m.i32(LANE_BITS);
                let on = self.m.bin(block, Bin::LShr, id, bits);
                Some(self.m.bin(block, Bin::Add, group, on))
            }
            94 => Some(self.m.i32(0)),
            118 => Some(self.m.mark_first(block, args[0])),
            _ => None,
        }
    }

    /// Ends the vertex form ([`Shader::begin_vertex_form`]): the marked body becomes the
    /// passes of the module notes, and the shader a vertex shader with the mesh form's
    /// per-vertex outputs. `mask`: [`primitive_word`]'s.
    ///
    /// Refused, and why: what a vertex shader has not, or what the passes would run twice
    /// (the program side of what takes the vertex form), and what
    /// [`Module::two_pass`] refuses. A first-lane read is its operand, or with a companion
    /// ([`with_companion`]) what the first lane of the thread's wave has there:
    /// [`translate_vertex_form`] says which by the program's class.
    pub(super) fn end_vertex_form(&mut self, mask: u32) -> Result<(), &'static str> {
        let mesh = self.mesh.ok_or("a vertex form of a program that is no mesh program")?;
        if mesh.topology != 2 {
            return Err(NOT_TRIANGLES);
        }
        if !self.prims.is_empty() {
            return Err(PER_PRIMITIVE);
        }
        if self.lds_dwords != 0 || self.has_lds() {
            return Err(GROUP_MEMORY);
        }
        let position = self.outputs.iter().position(|o| o.kind == 3 && o.comp == 9 && !o.half).ok_or(NO_POSITION)?;
        if let Some(why) = self.m.called().into_iter().find_map(refused) {
            return Err(why);
        }
        let written = self.written_vertices();
        let (void, i32t) = (self.t.void, self.t.i32);
        let columns = self.outputs[position].cols;
        let mut store_word = |m: &mut Module, block: usize, word: V| {
            let f32t = m.float();
            let x = m.cast(block, super::bitcode::Cast::Bitcast, word, f32t);
            for col in 0..columns {
                let args = [m.i32(position as u32), m.i32(0), m.i8(col), x];
                dx(m, block, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
            }
        };
        let made = self.m.two_pass(Plan {
            vertex: &mut |m, block| {
                let args = [m.i32(VERTEX_INPUT), m.i32(0), m.i8(0), m.undef(i32t)];
                let id = dx(m, block, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
                if !indexed() {
                    return id;
                }
                let lanes = m.i32((1 << LANE_BITS) - 1);
                m.bin(block, Bin::And, id, lanes)
            },
            corner_of: &mut |m, block, word, vertex| corner_of(m, block, word, vertex, mask, written),
            nan_block: &mut |m, block| {
                for col in 0..columns {
                    let args = [m.i32(position as u32), m.i32(0), m.i8(col), m.f32(f32::NAN.to_bits())];
                    dx(m, block, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
                }
            },
            output: &|m, name, args| {
                if !name.starts_with("dx.op.storeOutput.") {
                    Kind::Other
                } else if m.int_value(args[1]) == Some(position as i64) {
                    Kind::Position
                } else {
                    Kind::Output
                }
            },
            companion: COMPANION.get(),
            one_companion: one_companion(),
            indexed: indexed(),
            word: (indexed() && words()).then_some(&mut store_word),
        });
        self.count_exit = made?.early;
        self.inputs[VERTEX_INPUT as usize].usage |= 1;
        self.outputs[position].usage |= (1 << columns) - 1;
        // A vertex shader from here on: no group, no lanes. (The first-lane reads set the
        // wave flag where they were made; none is left, nor any other wave operation.)
        self.mesh = None;
        self.threads = None;
        self.wave_size = None;
        self.flags &= !flags::WAVE_OPS;
        self.vertex_form = false;
        self.hoist_copies = hoist();
        Ok(())
    }
}

/// The bits of the console wave of a mesh program.
pub(super) fn wave_bits(counts: &super::MeshCounts) -> u32 {
    if counts.wave == 32 { 5 } else { 6 }
}

/// A mesh program as a vertex shader ([`translate_vertex_form`]).
#[derive(Debug, Clone)]
pub struct VertexForm {
    /// The vertex shader. Its `stage` is the title program's (the mesh stage): its user
    /// data and views are bound as the mesh form's, to the vertex stage. Its inputs are
    /// `SV_VertexID` and [`GROUP_SEMANTIC`] (an unsigned word for each instance, the
    /// group's number); its outputs are the mesh form's per-vertex outputs.
    pub shader: HostShader,
    /// The vertices of a group: three for each primitive a lane can export (of an indexed
    /// draw's form: the indices of a group).
    pub vertices: u32,
    /// What the program's first-lane reads take.
    pub class: LaneClass,
}

/// The vertex form of the mesh program in `container` (`LARP_MESHVS`): a vertex shader
/// that computes, for vertex `v` of an instance whose [`GROUP_SEMANTIC`] word is `g`, the
/// vertex the mesh form writes for corner `v % 3` of primitive `v / 3` of group `g`, or a
/// position of four NaN where the mesh form draws no such primitive.
///
/// An error for a container whose program is no mesh program, does not translate, or has
/// no vertex form: its class is not among `options.classes` (the class is the reason), or
/// it has what [`Shader::end_vertex_form`] refuses.
///
/// The mesh form is translated first, for the class; then the program once more in the
/// vertex mode. Neither is kept here, and no other translation is changed: the mode is set
/// for this call's lowering alone. The form's bytes follow every switch the mesh form's
/// follow ([`crate::SWITCHES`]).
pub fn translate_vertex_form(container: &[u8], options: VertexOptions) -> Result<VertexForm, ShaderError> {
    let (class, counts) = mesh_lane_class(container)?;
    let companion = options.companion(class, wave_bits(&counts)).map_err(|what| ShaderError::Unsupported { offset: 0, what })?;
    let shader = with_cuts(options, || {
        with_companion(companion, || lower::with_vertex_form(|| translate_as(container, reuse::Variant::Vertex, false)))
    })?;
    Ok(VertexForm { shader, vertices: 3 * counts.max_primitives.min(counts.threads), class })
}

#[cfg(test)]
mod tests {
    use super::super::bitcode::twice::tests::eval;
    use super::*;

    #[test]
    fn the_hoist_switch_names_programs() {
        assert!(!Hoist::parse("").of(1));
        assert!(!Hoist::parse("0").of(0));
        assert!(Hoist::parse(" 1 ").of(0x1234));
        let two = Hoist::parse("903776ba469c8bac, 0a2ea81ca59d6510");
        assert!(two.of(0x9037_76ba_469c_8bac) && two.of(0x0a2e_a81c_a59d_6510));
        assert!(!two.of(0) && !two.of(1));
        // not a hash of 16 digits: names nothing
        assert_eq!(Hoist::parse("903776ba,zz3776ba469c8bac"), Hoist::Only(vec![]));
    }

    /// A module with `main`, its first block, and two values to stand for the word and the
    /// vertex id.
    fn module() -> (Module, V, V) {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        assert_eq!(m.new_block(), 0);
        let (word, vertex) = (m.mark_thread(0), m.mark_thread(0));
        (m, word, vertex)
    }

    fn word(corners: [u32; 3]) -> u32 {
        corners[0] | corners[1] << 10 | corners[2] << 20
    }

    /// The word's reading, by the table: bit 31, both corner masks, a corner at or past the
    /// vertices written, and no limit.
    #[test]
    fn a_primitive_word_is_read_by_the_table() {
        // (word, mask, vertices written, culled, corners)
        let table: &[(u32, u32, Option<u32>, bool, [u32; 3])] = &[
            (word([1, 2, 3]), 0x3FF, Some(128), false, [1, 2, 3]),
            (word([0, 0, 0]), 0x3FF, Some(128), false, [0, 0, 0]),
            (word([127, 126, 125]), 0x3FF, Some(128), false, [127, 126, 125]),
            // bit 31
            (word([1, 2, 3]) | 1 << 31, 0x3FF, Some(128), true, [1, 2, 3]),
            (word([1, 2, 3]) | 1 << 31, 0x1FF, None, true, [1, 2, 3]),
            // bit 30 is no part of any corner
            (word([1, 2, 3]) | 1 << 30, 0x3FF, Some(128), false, [1, 2, 3]),
            // a corner at or past the vertices written: each corner alone
            (word([128, 2, 3]), 0x3FF, Some(128), true, [128, 2, 3]),
            (word([1, 128, 3]), 0x3FF, Some(128), true, [1, 128, 3]),
            (word([1, 2, 128]), 0x3FF, Some(128), true, [1, 2, 128]),
            (word([1, 2, 64]), 0x3FF, Some(64), true, [1, 2, 64]),
            (word([1, 2, 63]), 0x3FF, Some(64), false, [1, 2, 63]),
            // no limit known: any corner stands
            (word([1000, 2, 3]), 0x3FF, None, false, [1000, 2, 3]),
            // an edge flag (bit 9 of a corner): part of the number with ten bits, which then
            // names a vertex past those written; no part of it with nine
            (word([1 | 0x200, 2, 3]), 0x3FF, Some(128), true, [0x201, 2, 3]),
            (word([1 | 0x200, 2, 3]), 0x1FF, Some(128), false, [1, 2, 3]),
            (word([1, 2 | 0x200, 3 | 0x200]), 0x1FF, Some(128), false, [1, 2, 3]),
            (word([1, 2, 200 | 0x200]), 0x1FF, Some(128), true, [1, 2, 200]),
        ];
        for &(w, mask, written, culled, corners) in table {
            let (mut m, word, vertex) = module();
            let (c, at) = primitive_word(&mut m, 0, word, mask, written);
            let known = [(word, w)];
            assert_eq!(eval(&m, c, &known) != 0, culled, "{w:#x} mask {mask:#x} written {written:?}");
            assert_eq!(at.map(|v| eval(&m, v, &known)), corners, "{w:#x} mask {mask:#x}");
            // the vertex form's corner: vertex v is corner v % 3, of any primitive
            let (c2, lane) = corner_of(&mut m, 0, word, vertex, mask, written);
            for v in [0u32, 1, 2, 3, 4, 5, 381, 382, 383] {
                let known = [(word, w), (vertex, v)];
                assert_eq!(eval(&m, c2, &known) != 0, culled);
                assert_eq!(eval(&m, lane, &known), corners[(v % 3) as usize], "{w:#x} vertex {v}");
            }
        }
    }

    /// What a vertex form may not call, by name: the mesh stage's operations, ids, wave
    /// operations, barriers and writes. What it may: loads, its inputs and outputs.
    #[test]
    fn mesh_stage_calls_are_refused_by_name() {
        for name in [
            "dx.op.setMeshOutputCounts",
            "dx.op.emitIndices",
            "dx.op.storeVertexOutput.f32",
            "dx.op.storePrimitiveOutput.i32",
            "dx.op.flattenedThreadIdInGroup.i32",
            "dx.op.threadId.i32",
            "dx.op.groupId.i32",
            "dx.op.waveReadLaneFirst.i32",
            "dx.op.waveActiveBallot",
            "dx.op.waveGetLaneIndex",
            "dx.op.quadReadLaneAt.i32",
            "dx.op.barrierByMemoryType",
            "dx.op.rawBufferStore.i32",
            "dx.op.bufferStore.i32",
            "dx.op.textureStore.f32",
            "dx.op.atomicBinOp.i32",
            "dx.op.atomicCompareExchange.i32",
        ] {
            assert!(refused(name).is_some(), "{name}");
        }
        for name in [
            "dx.op.loadInput.i32",
            "dx.op.storeOutput.f32",
            "dx.op.rawBufferLoad.i32",
            "dx.op.bufferLoad.i32",
            "dx.op.cbufferLoadLegacy.i32",
            "dx.op.createHandleFromBinding",
            "dx.op.annotateHandle",
            "dx.op.textureLoad.f32",
            "dx.op.sampleLevel.f32",
            "dx.op.unary.f32",
            "dx.op.legacyF16ToF32",
            "main",
        ] {
            assert_eq!(refused(name), None, "{name}");
        }
    }

    /// A hand-made mesh shader with one lane's worth of code: begun as a vertex form, its
    /// lane, group and first-lane read are markers and inputs; ended, it is a vertex shader
    /// with none of the mesh stage's calls, and the validator takes it.
    #[test]
    fn a_marked_mesh_shader_ends_as_a_vertex_shader() {
        use super::super::shader::Mesh;
        let output = |name: &str, kind: u8, interp: u8, row: u32, cols: u8| SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp: 9,
            interp,
            row: Some(row),
            col: 0,
            cols,
            usage: 0,
            half: false,
        };
        let build = |edit: &dyn Fn(&mut Shader)| {
            let mut s = Shader::new(false);
            s.outputs = vec![output("SV_Position", 3, 4, 0, 4), output("TEXCOORD", 0, 2, 1, 2)];
            s.threads = Some([128, 1, 1]);
            s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
            s.begin_vertex_form();
            let (e, i32t, f32t, void) = (s.entry, s.t.i32, s.t.f32, s.t.void);
            let thread = s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            let zero = s.m.i32(0);
            let group = s.op(e, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
            let one = s.m.i32(1);
            let other = s.op(e, "groupId.i32", Attr::ReadNone, i32t, 94, &[one]);
            assert_eq!(other, zero, "a mesh form's groups are x alone");
            s.flags |= flags::WAVE_OPS;
            let shared = s.op(e, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[group]);
            let sum = s.m.bin(e, Bin::Add, thread, shared);
            let x = s.m.cast(e, super::super::bitcode::Cast::UiToFp, sum, f32t);
            for (id, cols) in [(0u32, 4u8), (1, 2)] {
                for col in 0..cols {
                    let args = [s.m.i32(id), s.m.i32(0), s.m.i8(col), x];
                    s.op(e, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
                }
            }
            // the primitive of this lane: itself and the two lanes after it
            let mut w = thread;
            for k in 1..3u32 {
                let (n, shift) = (s.m.i32(k), s.m.i32(10 * k));
                let next = s.m.bin(e, Bin::Add, thread, n);
                let next = s.m.bin(e, Bin::Shl, next, shift);
                w = s.m.bin(e, Bin::Or, w, next);
            }
            s.m.mark_prim(e, w);
            edit(&mut s);
            s.m.terminate(e, super::super::bitcode::Term::Ret);
            let r = s.end_vertex_form(0x3FF);
            (s, r)
        };
        let (s, made) = build(&|_| {});
        made.unwrap();
        assert!(s.mesh.is_none() && s.threads.is_none() && !s.vertex_form);
        assert_eq!(s.flags & flags::WAVE_OPS, 0);
        assert_eq!(s.inputs.iter().map(|e| (e.name.as_str(), e.kind, e.comp, e.row, e.usage)).collect::<Vec<_>>(), [
            ("SV_VertexID", 1, 5, Some(0), 1),
            (GROUP_SEMANTIC, 0, 5, Some(1), 1)
        ]);
        assert!(s.m.no_markers_left());
        let called = s.m.called();
        assert!(called.iter().all(|name| refused(name).is_none()), "{called:?}");
        assert!(called.contains(&"dx.op.loadInput.i32") && called.contains(&"dx.op.storeOutput.f32"));
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut container = s.try_finish().expect("a container");
        // (program kind 1, a vertex shader, in the DXIL part's version word)
        let at = container.windows(4).rposition(|w| w == b"DXIL").expect("a DXIL part") - 8;
        assert_eq!(u32::from_le_bytes(container[at..at + 4].try_into().unwrap()) >> 16, 1);
        #[cfg(windows)]
        {
            use crate::emit::validator::Validator;
            match Validator::default_path() {
                Some(path) => Validator::load(Some(&path)).expect("dxil.dll loads").validate(&mut container).unwrap(),
                None => eprintln!("a_marked_mesh_shader_ends_as_a_vertex_shader: no dxil.dll found, the validator did not run"),
            }
        }

        // The refusals, each with its reason.
        let refusal = |edit: &dyn Fn(&mut Shader)| build(edit).1.unwrap_err();
        assert_eq!(refusal(&|s| s.mesh.as_mut().unwrap().topology = 1), NOT_TRIANGLES);
        assert_eq!(refusal(&|s| s.prims.push(output("COLOR", 0, 1, 0, 1))), PER_PRIMITIVE);
        assert_eq!(refusal(&|s| s.lds_dwords = 4), GROUP_MEMORY);
        assert_eq!(refusal(&|s| s.outputs[0].kind = 0), NO_POSITION);
        assert_eq!(
            refusal(&|s| {
                // (a wave operation the mode has nothing for)
                let (e, i32t) = (s.entry, s.t.i32);
                s.op(e, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
            }),
            WAVE_LEFT
        );
    }
}
