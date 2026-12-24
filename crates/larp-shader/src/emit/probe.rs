//! Compute probes of a mesh program's two forms, for the offline equality harness of
//! `LARP_MESHVS` (`larp shader-diff mesh`). A tool and test entry: the layer never asks for
//! a probe, and no switch reads this file.
//!
//! A probe is the program lowered by the same code as the form it stands for, finished as a
//! compute shader whose exports are stores into a log (a raw buffer, root UAV
//! [`LOG_SLOT`]) in place of the stage's outputs. Only the sinks differ:
//!
//! - **mesh probe** ([`Probe::Mesh`]): the mesh form. `numthreads` is the mesh form's, one
//!   group is dispatched, and the compute thread is the lane. `storeVertexOutput` of output
//!   `id`, column `col`, vertex `v` stores the value's bits and [`WRITTEN`] at slot
//!   `8 * id + col` of vertex record `v`. `emitIndices` of primitive `p` stores the three
//!   indices and a state ([`PRIM_NONE`] from the form's own "culled until exported" start,
//!   [`PRIM_LIVE`], [`PRIM_CULLED`]) in primitive record `p`. `setMeshOutputCounts` is left
//!   out. The first-lane reads stay what they are: wave operations of the host.
//! - **vertex probe** ([`Probe::Vertex`]): the vertex form, after its passes are made.
//!   `numthreads(128, 1, 1)`, and the compute thread id is `SV_VertexID`. `storeOutput`
//!   stores at the slot of vertex record `SV_VertexID`; a store of the NaN block (the
//!   form's "no primitive, or no position") stores [`NAN_BLOCK`] for [`WRITTEN`].
//!
//! Both read the group number from the log's first word, where the mesh form reads
//! `groupId` and the vertex form its group input. So one program's two probes run with the
//! same bindings and the same bytes, and what they logged is compared on the CPU.
//!
//! A log, from its first byte: [`HEADER_BYTES`] (word 0: the group), the primitive records
//! (16 bytes: three indices, the state), the vertex records ([`ProbeLayout::slots`] pairs of
//! value and state each). The harness gives a log of zeros but for the group.
//!
//! One more difference, the same in both probes: a load from a buffer of the title (a heap
//! view, or a root view at a root parameter below [`LOG_SLOT`]) reads at its place `&` a
//! mask: [`RAW_MASK`] for the bytes of a raw buffer, [`ELEMENT_MASK`] for the element of a
//! structured one, [`TYPED_MASK`] for the element of a typed one, and for the row of a
//! constant buffer of [`CBV_BYTES`] or more the rows of that size. The worlds are random,
//! so the places a program makes of what it read are anywhere. Past a heap view the
//! program would read zeros, and its primitives would all name vertex 0 three times. Past
//! a root view or a constant buffer, which have no bounds, the software adapter ends the
//! device or gives what lies behind the buffer, which is not the same in two runs. Two
//! forms that compute the same place read the same bytes with the mask as without it. Two
//! forms whose places differ by a multiple of the mask's size are not told apart by that
//! load.
//!
//! And one for textures, the same in both probes: a texture read through a heap slot that
//! is no constant is read at a held slot instead ([`HELD_SLOT`], one for each kind of
//! texture, listed in [`ProbeLayout::held_textures`]), where the harness puts a texture of
//! that kind. The world's data would send such a read to a view of any kind, or to none,
//! and what a texture read of a buffer's view gives is not defined: the software adapter
//! gave one form texels and the other zeros. So the probes do not tell two forms apart
//! that would take different slots for such a texture.
//!
//! [`Probe::MeshOwn`] is the mesh probe with each first-lane read replaced by its operand
//! (what its own lane holds): the harness's second reference, equal to the mesh probe
//! wherever a first-lane read takes what every lane of the wave has.
//!
//! A probe is refused, with the reason, where the form holds what a log cannot stand for: a
//! store or an atomic of its own, per-primitive outputs, group memory, more outputs than
//! the slots count.

use std::cell::{Cell, RefCell};

use super::bitcode::probe::Call;
use super::bitcode::{Attr, Bin, Cast, Module, Ty, V};
use super::shader::Shader;
use super::vertex_form::{GROUP_INPUT, VERTEX_INPUT, VertexOptions, dx};
use super::{HostShader, LaneClass, lower, reuse, translate_as};
use crate::ShaderError;

/// The root UAV (`u247` of the root views' space) both probes log to. No translation binds
/// it: the title's root parameters are few, and the layer's own are from 248 up.
pub const LOG_SLOT: u8 = 247;
/// What the place of a probe's load from a buffer of the title is held to (see the file's
/// head): the byte of a raw buffer, the element of a structured and of a typed one. A world
/// gives every such buffer [`HELD_BYTES`] at the least (elements of 256 bytes at most in a
/// structured buffer, of 16 in a typed one).
pub const RAW_MASK: u32 = 0x3FFC;
pub const ELEMENT_MASK: u32 = 0x3F;
pub const TYPED_MASK: u32 = 0x3FF;
pub const HELD_BYTES: u32 = 16 * 1024;
/// A constant buffer declared with so many bytes or more (every one but the user data,
/// whose rows are the program's own constants) is read at its row `&` [`CBV_ROW_MASK`]. A
/// world gives every such buffer these bytes at the least.
pub const CBV_BYTES: u32 = 64 * 1024;
pub const CBV_ROW_MASK: u32 = CBV_BYTES / 16 - 1;
/// Bytes before a log's records. Word 0 is the group number the probe runs as.
/// The first of the [`HELD_SLOTS`] heap slots a probe reads its textures from, where the
/// program takes the slot from a number that is no constant: the world's data would send
/// such a read to a view of any kind (a buffer, none), which no host defines. Each kind of
/// texture so read has one slot ([`ProbeLayout::held_textures`]), and the harness puts a
/// texture of the kind there.
pub const HELD_SLOT: u32 = 952;
pub const HELD_SLOTS: u32 = 8;
pub const HEADER_BYTES: u32 = 64;
/// Bytes of a primitive record: three vertex numbers and the state.
pub const PRIM_BYTES: u32 = 16;
/// A vertex slot's state: written by the program.
pub const WRITTEN: u32 = 1;
/// A vertex slot's state: written by the vertex form's NaN block.
pub const NAN_BLOCK: u32 = 3;
/// A primitive's state: no lane exported it (the mesh form's start: all indices 0).
pub const PRIM_NONE: u32 = 0;
/// A primitive's state: exported, drawn with its three indices.
pub const PRIM_LIVE: u32 = 1;
/// A primitive's state: exported and culled by its word (all indices 0).
pub const PRIM_CULLED: u32 = 2;
/// Slots of one output element in a vertex record (a signature element has at most 8 columns).
const ELEMENT_SLOTS: u32 = 8;
/// The vertex probe's threads a group.
const VERTEX_THREADS: u32 = 128;

const NOT_MESH: &str = "a mesh probe of a program that is no mesh form";
const NOT_VERTEX: &str = "a vertex probe of a program that is no vertex form";
const WRITES: &str = "a probe of a program with a store or an atomic of its own";
const PER_PRIMITIVE: &str = "a probe of a mesh program with per-primitive outputs";
const GROUP_MEMORY: &str = "a probe of a mesh program with group memory";
const NO_POSITION: &str = "a probe of a mesh program without a float position output";
const TOO_MANY: &str = "a probe of a program with more outputs than a log record has room for";
const SLOT_TAKEN: &str = "a probe of a program that binds the log's root slot";
const NOT_TRIANGLES: &str = "a probe of a mesh program not drawing triangles";
const ODD_INDICES: &str = "a probe of a primitive export that is not the lowering's";
const ODD_EXPORT: &str = "a probe of an export whose place is no constant";
const TOO_MANY_TEXTURES: &str = "a probe of a program reading more kinds of texture from data-taken heap slots than are held";
const ODD_READ: &str = "a probe of a first-lane read of a value that is no 32-bit number";
const ODD_STAGE: &str = "a probe of a call its stage has not";

/// Which probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// The mesh form.
    Mesh,
    /// The mesh form with every first-lane read taking its own lane's value: what a wave
    /// whose lanes all hold the first lane's value gives. Equal to [`Probe::Mesh`] wherever
    /// the read's operand is the same in every lane of the wave; the harness tells with it
    /// whether a difference of the two forms is in a first-lane read.
    MeshOwn,
    /// The start of the reference for the console's wave, which no host wave need be:
    /// [`Probe::MeshOwn`], and each first-lane read also stores its operand in the log, for
    /// its lane ([`ProbeLayout::operand_at`]).
    MeshFirsts,
    /// The reference itself: the mesh form with each first-lane read taking what the log
    /// holds for the read and the thread's wave of `1 << bits` lanes
    /// ([`ProbeLayout::first_at`] of the wave's first lane). The read stores its own
    /// operand as [`Probe::MeshFirsts`] does. The harness fills the first with the operand
    /// of the lowest lane of the wave that stored one in the run before, and runs this
    /// probe until nothing changes: then every read took what the first lane that ran it
    /// had there, which is the console's meaning for any program without such a read in a
    /// loop.
    MeshBroadcast { bits: u32 },
    /// The vertex form. `flip`, for the harness's own check that it can fail: the form is
    /// run as the vertex of the opposite corner (corner 0 for 2 and 2 for 0) and logged at
    /// its own vertex.
    Vertex { flip: bool },
}

/// One output element of the program, as the log's slots name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutput {
    pub name: String,
    pub index: u32,
    pub cols: u8,
}

/// Where a probe logs what.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeLayout {
    /// Thread groups to dispatch (along x).
    pub groups: u32,
    /// Threads a group.
    pub threads: u32,
    /// Primitive records (the mesh probe; none in the vertex probe's log).
    pub prims: u32,
    /// Vertex records.
    pub vertices: u32,
    /// Slots of a vertex record: eight for each output element; slot `8 * id + col`, each
    /// two words (the value's bits, the state).
    pub slots: u32,
    /// Byte offset of the primitive records and of the vertex records.
    pub prims_at: u32,
    pub vertices_at: u32,
    /// Bytes of the whole log.
    pub bytes: u32,
    /// The output element that is the position.
    pub position: u32,
    /// The program's per-vertex outputs, by element number.
    pub outputs: Vec<ProbeOutput>,
    /// The first-lane reads of a [`Probe::MeshFirsts`] or [`Probe::MeshBroadcast`], and
    /// the byte offset of their tables ([`ProbeLayout::first_at`],
    /// [`ProbeLayout::operand_at`]): for each read the firsts of all threads, then their
    /// operands.
    pub reads: u32,
    pub firsts_at: u32,
    /// The textures read at the held heap slots, by their `annotateHandle` properties: the
    /// `k`th at slot [`HELD_SLOT`]` + k`.
    pub held_textures: Vec<(u32, u32)>,
}

impl ProbeLayout {
    /// The bytes of one first-lane read's tables.
    fn read_bytes(&self) -> u32 {
        self.threads * 16
    }

    /// The byte offset of what first-lane read `k` gives the wave whose first lane is
    /// thread `t` (two words: the value's bits and a state the probe does not read), which
    /// the harness sets before a run of [`Probe::MeshBroadcast`].
    pub fn first_at(&self, k: u32, t: u32) -> u32 {
        self.firsts_at + k * self.read_bytes() + t * 8
    }

    /// The byte offset of what thread `t` stored for first-lane read `k`: two words, its
    /// operand's bits and [`WRITTEN`].
    pub fn operand_at(&self, k: u32, t: u32) -> u32 {
        self.first_at(k, t) + self.threads * 8
    }
}

/// A probe, made.
#[derive(Debug, Clone)]
pub struct ProbeShader {
    /// A compute shader with the program's bindings and the log. Its `stage` is the title
    /// program's (the mesh stage), as a vertex form's.
    pub shader: HostShader,
    pub layout: ProbeLayout,
    /// What the program's first-lane reads take.
    pub class: LaneClass,
    /// The bits of the program's console wave, and of the wave of the companion pass a
    /// vertex form made with the same options has (none: its reads are their operands).
    pub wave_bits: u32,
    pub companion: Option<u32>,
}

#[derive(Clone, Copy)]
struct Ask {
    probe: Probe,
    /// The vertices of a group in the vertex form.
    vertices: u32,
}

thread_local! {
    static ASKED: Cell<Option<Ask>> = const { Cell::new(None) };
    static MADE: RefCell<Option<ProbeLayout>> = const { RefCell::new(None) };
}

/// Ends this thread's lowering as the probe asked for, if one is ([`translate_probe`] alone
/// asks). Nothing in every translation of the layer.
pub(super) fn end(s: &mut Shader) -> Result<(), &'static str> {
    match ASKED.get() {
        Some(ask) => s.end_probe(ask),
        None => Ok(()),
    }
}

/// The probe `probe` of the mesh program in `container`: see the file's head. The vertex
/// probe exists where the vertex form made with `options` does
/// ([`super::translate_vertex_form`]); the mesh probes for a mesh program of any class.
///
/// No other translation is changed: the asking is set for this call's lowering alone, and
/// nothing is taken from or left in the memo of the translations.
pub fn translate_probe(container: &[u8], probe: Probe, options: VertexOptions) -> Result<ProbeShader, ShaderError> {
    let (class, counts) = super::mesh_lane_class(container)?;
    let wave_bits = super::vertex_form::wave_bits(&counts);
    let companion = options.companion(class, wave_bits);
    let ask = Ask { probe, vertices: 3 * counts.max_primitives.min(counts.threads) };
    struct Restore(Option<Ask>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ASKED.set(self.0);
            MADE.with(|m| m.borrow_mut().take());
        }
    }
    let run = |ask: Ask, f: &dyn Fn() -> Result<HostShader, ShaderError>| {
        MADE.with(|m| m.borrow_mut().take());
        let _was = Restore(ASKED.replace(Some(ask)));
        let shader = f()?;
        let layout = MADE.with(|m| m.borrow_mut().take());
        let layout = layout.ok_or(ShaderError::Unsupported { offset: 0, what: "a probe of a program the lowering did not end" })?;
        Ok(ProbeShader { shader, layout, class, wave_bits, companion: companion.unwrap_or(None) })
    };
    match probe {
        Probe::Mesh | Probe::MeshOwn | Probe::MeshFirsts | Probe::MeshBroadcast { .. } => run(ask, &|| translate_as(container, reuse::Variant::Vertex, false)),
        Probe::Vertex { .. } => {
            let companion = companion.map_err(|what| ShaderError::Unsupported { offset: 0, what })?;
            run(ask, &|| super::vertex_form::with_cuts(options, || {
                super::vertex_form::with_companion(companion, || lower::with_vertex_form(|| translate_as(container, reuse::Variant::Vertex, false)))
            }))
        }
    }
}

/// What a `dx.op` function's name says it is, without the prefix and the overload.
fn dx_name(name: &str) -> Option<&str> {
    let op = name.strip_prefix("dx.op.")?;
    Some(op.split('.').next().unwrap_or(op))
}

fn writes(name: &str) -> bool {
    matches!(
        dx_name(name),
        Some(
            "bufferStore"
                | "rawBufferStore"
                | "textureStore"
                | "textureStoreSample"
                | "bufferUpdateCounter"
                | "atomicBinOp"
                | "atomicCompareExchange"
                | "writeSamplerFeedback"
                | "writeSamplerFeedbackBias"
                | "writeSamplerFeedbackLevel"
                | "writeSamplerFeedbackGrad"
        )
    )
}

/// The mask that holds the place of a load through `handle` (the first place argument of
/// `rawBufferLoad`, `bufferLoad` and `cbufferLoadLegacy`), if it is a buffer of the title: a heap view, or a
/// binding at a root parameter below [`LOG_SLOT`] (not the log, not the layer's own tables).
/// Read from the module: the vertex form's passes are copies, whose handles are not the
/// ones the lowering kept.
fn held_mask(m: &Module, handle: V) -> Option<u32> {
    // (annotateHandle: the opcode, the handle, the properties)
    let (name, args) = m.call_parts(handle)?;
    if name != "dx.op.annotateHandle" {
        return None;
    }
    let props = m.aggregate_ints(*args.get(2)?)?;
    let kind = *props.first()? & 0xFF;
    // (a constant buffer: any binding, by its declared size)
    if kind == 13 {
        return (*props.get(1)? >= i64::from(CBV_BYTES)).then_some(CBV_ROW_MASK);
    }
    let (made, from) = m.call_parts(*args.get(1)?)?;
    match made {
        "dx.op.createHandleFromHeap" => {}
        // (the opcode, the binding, its index, "non-uniform")
        "dx.op.createHandleFromBinding" => {
            let slot = m.int_value(*from.get(2)?)?;
            if !(0..i64::from(LOG_SLOT)).contains(&slot) {
                return None;
            }
        }
        _ => return None,
    }
    match kind {
        10 => Some(TYPED_MASK),
        11 => Some(RAW_MASK),
        12 => Some(ELEMENT_MASK),
        _ => None,
    }
}

/// A texture (`props`) read through `handle` from a heap slot that is no constant: its
/// properties and two arguments of the call that made the handle ("sampler heap",
/// "non-uniform").
fn held_texture(m: &Module, handle: V, props: V) -> Option<((u32, u32), V, V)> {
    let props = m.aggregate_ints(props)?;
    let props = (*props.first()? as u32, *props.get(1)? as u32);
    if !(1..=9).contains(&(props.0 & 0xFF)) {
        return None;
    }
    let (made, from) = m.call_parts(handle)?;
    if made != "dx.op.createHandleFromHeap" || m.int_value(*from.get(1)?).is_some() || m.int_value(*from.get(2)?) != Some(0) {
        return None;
    }
    Some((props, from[2], *from.get(3)?))
}

/// The types and the log's handle a store needs.
#[derive(Clone, Copy)]
struct Log {
    handle: V,
    void: Ty,
    i32t: Ty,
}

impl Log {
    /// Stores up to four `i32` words at byte `at` of the log.
    fn store(self, m: &mut Module, block: usize, at: V, words: &[V]) {
        let undef = m.undef(self.i32t);
        let mut args = vec![self.handle, at, undef];
        args.extend((0..4).map(|k| words.get(k).copied().unwrap_or(undef)));
        args.push(m.i8((1u8 << words.len()) - 1));
        args.push(m.i32(4));
        dx(m, block, "rawBufferStore.i32", Attr::NoUnwind, self.void, 140, &args);
    }

    /// A value's 32 bits as an `i32`.
    fn bits(self, m: &mut Module, block: usize, v: V) -> V {
        if m.type_of(v) == self.i32t { v } else { m.cast(block, Cast::Bitcast, v, self.i32t) }
    }
}

impl Shader {
    /// Ends the lowered program (a mesh form, or a vertex form after its passes) as the
    /// compute probe asked for: the file's head says what becomes of which call. The layout
    /// is left for [`translate_probe`].
    fn end_probe(&mut self, ask: Ask) -> Result<(), &'static str> {
        let mesh_threads = match ask.probe {
            Probe::Mesh | Probe::MeshOwn | Probe::MeshFirsts | Probe::MeshBroadcast { .. } => {
                let mesh = self.mesh.ok_or(NOT_MESH)?;
                if self.vertex_form {
                    return Err(NOT_MESH);
                }
                if mesh.topology != 2 {
                    return Err(NOT_TRIANGLES);
                }
                if !self.prims.is_empty() {
                    return Err(PER_PRIMITIVE);
                }
                if self.lds_dwords != 0 || self.has_lds() {
                    return Err(GROUP_MEMORY);
                }
                let threads = self.threads.ok_or(NOT_MESH)?[0];
                Some((mesh, threads))
            }
            Probe::Vertex { .. } => {
                if self.mesh.is_some() || self.threads.is_some() || self.pixel || self.geometry.is_some() || self.vertex_form {
                    return Err(NOT_VERTEX);
                }
                None
            }
        };
        if self.entry != 0 {
            return Err(NOT_VERTEX);
        }
        if self.m.called().into_iter().any(writes) {
            return Err(WRITES);
        }
        if self.root_uavs.iter().any(|r| r.0 == LOG_SLOT) {
            return Err(SLOT_TAKEN);
        }
        let position = self.outputs.iter().position(|o| o.kind == 3 && o.comp == 9 && !o.half).ok_or(NO_POSITION)? as u32;
        if self.outputs.len() > 32 {
            return Err(TOO_MANY);
        }
        let slots = ELEMENT_SLOTS * self.outputs.len() as u32;
        let (groups, threads, prims, vertices) = match mesh_threads {
            Some((mesh, threads)) => (1, threads, mesh.max_primitives, mesh.max_vertices.max(threads)),
            None => {
                let groups = ask.vertices.div_ceil(VERTEX_THREADS).max(1);
                (groups, VERTEX_THREADS, 0, groups * VERTEX_THREADS)
            }
        };
        let prims_at = HEADER_BYTES;
        let vertices_at = prims_at + prims * PRIM_BYTES;
        let firsts_at = vertices_at + vertices * slots * 8;
        let mut layout = ProbeLayout {
            held_textures: Vec::new(),
            reads: 0,
            firsts_at,
            groups,
            threads,
            prims,
            vertices,
            slots,
            prims_at,
            vertices_at,
            bytes: (vertices_at + vertices * slots * 8).next_multiple_of(4096),
            position,
            outputs: self.outputs.iter().map(|o| ProbeOutput { name: o.name.clone(), index: o.index, cols: o.cols }).collect(),
        };

        // What every block may read, at the entry's front: the log, the group, and for the
        // vertex probe the vertex and where its record begins.
        let (void, i32t, res) = (self.t.void, self.t.i32, self.t.res_ret);
        let e = self.entry;
        let from = self.m.body_len(e);
        let log = Log { handle: self.root_uav_handle(LOG_SLOT), void, i32t };
        let m = &mut self.m;
        let (zero, undef) = (m.i32(0), m.undef(i32t));
        let args = [log.handle, zero, undef, m.i8(1), m.i32(4)];
        let word = dx(m, e, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &args);
        let word = m.extract(e, word, 0);
        let group = m.cast(e, Cast::Bitcast, word, i32t);
        // (the lane, for the tables of the first-lane reads)
        let lane = match ask.probe {
            Probe::MeshFirsts | Probe::MeshBroadcast { .. } => Some(dx(m, e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[])),
            _ => None,
        };
        let mut vertex = None;
        if let Probe::Vertex { flip } = ask.probe {
            let own = dx(m, e, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
            let run_as = if flip {
                // corner 2 - c of the same primitive: v + 2 - 2 * (v % 3)
                let (three, two, one) = (m.i32(3), m.i32(2), m.i32(1));
                let c = m.bin(e, Bin::URem, own, three);
                let c2 = m.bin(e, Bin::Shl, c, one);
                let up = m.bin(e, Bin::Add, own, two);
                m.bin(e, Bin::Sub, up, c2)
            } else {
                own
            };
            let (record, base) = (m.i32(slots * 8), m.i32(vertices_at));
            let at = m.bin(e, Bin::Mul, own, record);
            vertex = Some((run_as, m.bin(e, Bin::Add, at, base)));
        }
        m.to_front(e, from);

        let mut failed = None;
        let nan = f32::NAN.to_bits();
        let own_lane = ask.probe == Probe::MeshOwn;
        let mut held_textures = Vec::new();
        // (the first-lane reads so far, and the bytes of one read's entries in the firsts)
        let (mut reads, read_bytes) = (0u32, layout.read_bytes());
        let f32t = self.t.f32;
        m.replace_calls(&mut |m, block, name, args| {
            let Some(op) = dx_name(name) else { return Call::Keep };
            let mut fail = |why| {
                failed.get_or_insert(why);
                Call::Keep
            };
            // (args[0] is the opcode)
            let constant = |m: &Module, v: V| m.int_value(v).and_then(|x| u32::try_from(x).ok());
            match (op, vertex) {
                ("rawBufferLoad" | "bufferLoad" | "cbufferLoadLegacy", _) => match held_mask(m, args[1]) {
                    Some(mask) => {
                        let mask = m.i32(mask);
                        let mut held = args.to_vec();
                        held[2] = m.bin(block, Bin::And, args[2], mask);
                        Call::Args(held)
                    }
                    None => Call::Keep,
                },
                // (the opcode, the handle, the properties)
                ("annotateHandle", _) => match held_texture(m, args[1], args[2]) {
                    Some((props, sampler, nonuniform)) => {
                        let k = held_textures.iter().position(|&p| p == props).unwrap_or_else(|| {
                            held_textures.push(props);
                            held_textures.len() - 1
                        });
                        if k as u32 >= HELD_SLOTS {
                            return fail(TOO_MANY_TEXTURES);
                        }
                        let (index, handle) = (m.i32(HELD_SLOT + k as u32), m.type_of(args[1]));
                        let made = dx(m, block, "createHandleFromHeap", Attr::ReadNone, handle, 218, &[index, sampler, nonuniform]);
                        Call::Args(vec![args[0], made, args[2]])
                    }
                    None => Call::Keep,
                },
                ("setMeshOutputCounts", None) => Call::Drop,
                ("waveReadLaneFirst", None) if own_lane => Call::Value(args[1]),
                ("waveReadLaneFirst", None) if lane.is_some() => {
                    let (lane, k, ty) = (lane.unwrap(), reads, m.type_of(args[1]));
                    if ty != i32t && ty != f32t {
                        return fail(ODD_READ);
                    }
                    reads += 1;
                    let (eight, base) = (m.i32(8), firsts_at + k * read_bytes);
                    // (the operand, for this lane)
                    let at = m.bin(block, Bin::Mul, lane, eight);
                    let operands = m.i32(base + threads * 8);
                    let at = m.bin(block, Bin::Add, at, operands);
                    let (own, state) = (log.bits(m, block, args[1]), m.i32(WRITTEN));
                    log.store(m, block, at, &[own, state]);
                    match ask.probe {
                        Probe::MeshBroadcast { bits } => {
                            let mask = m.i32(!(1u32.checked_shl(bits).unwrap_or(0).wrapping_sub(1)));
                            let first = m.bin(block, Bin::And, lane, mask);
                            let at = m.bin(block, Bin::Mul, first, eight);
                            let base = m.i32(base);
                            let at = m.bin(block, Bin::Add, at, base);
                            let args = [log.handle, at, undef, m.i8(1), m.i32(4)];
                            let got = dx(m, block, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &args);
                            let value = m.extract(block, got, 0);
                            Call::Value(if ty == f32t { value } else { m.cast(block, Cast::Bitcast, value, ty) })
                        }
                        _ => Call::Value(args[1]),
                    }
                }
                ("groupId", None) if m.int_value(args[1]) == Some(0) => Call::Value(group),
                ("emitIndices", None) => {
                    let indices = [args[2], args[3], args[4]];
                    let state = if indices.iter().all(|&i| m.int_value(i) == Some(0)) {
                        m.i32(PRIM_NONE)
                    } else {
                        // the lowering's: each index a select of the same "culled" between 0 and the corner
                        let parts = indices.map(|i| m.select_parts(i));
                        let Some((culled, ..)) = parts[0] else { return fail(ODD_INDICES) };
                        if !parts.iter().all(|p| p.is_some_and(|(c, zero, _)| c == culled && m.int_value(zero) == Some(0))) {
                            return fail(ODD_INDICES);
                        }
                        let (yes, no) = (m.i32(PRIM_CULLED), m.i32(PRIM_LIVE));
                        m.select(block, culled, yes, no)
                    };
                    let (four, base) = (m.i32(4), m.i32(prims_at));
                    let at = m.bin(block, Bin::Shl, args[1], four);
                    let at = m.bin(block, Bin::Add, at, base);
                    log.store(m, block, at, &[indices[0], indices[1], indices[2], state]);
                    Call::Drop
                }
                ("storeVertexOutput", None) => {
                    let (Some(id), Some(0), Some(col)) = (constant(m, args[1]), constant(m, args[2]), constant(m, args[3])) else {
                        return fail(ODD_EXPORT);
                    };
                    if id * ELEMENT_SLOTS + col >= slots || col >= ELEMENT_SLOTS {
                        return fail(ODD_EXPORT);
                    }
                    let (record, base) = (m.i32(slots * 8), m.i32(vertices_at + (id * ELEMENT_SLOTS + col) * 8));
                    let at = m.bin(block, Bin::Mul, args[5], record);
                    let at = m.bin(block, Bin::Add, at, base);
                    let (bits, state) = (log.bits(m, block, args[4]), m.i32(WRITTEN));
                    log.store(m, block, at, &[bits, state]);
                    Call::Drop
                }
                ("loadInput", Some((run_as, _))) => match constant(m, args[1]) {
                    // (an indexed draw's index names both, `VertexOptions::indexed`)
                    Some(VERTEX_INPUT) if super::vertex_form::indexed() => {
                        let bits = m.i32(super::LANE_BITS);
                        let above = m.bin(block, Bin::Shl, group, bits);
                        Call::Value(m.bin(block, Bin::Or, above, run_as))
                    }
                    Some(GROUP_INPUT) if super::vertex_form::indexed() => Call::Value(m.i32(0)),
                    Some(VERTEX_INPUT) => Call::Value(run_as),
                    Some(GROUP_INPUT) => Call::Value(group),
                    _ => fail(ODD_STAGE),
                },
                ("storeOutput", Some((_, record))) => {
                    let (Some(id), Some(0), Some(col)) = (constant(m, args[1]), constant(m, args[2]), constant(m, args[3])) else {
                        return fail(ODD_EXPORT);
                    };
                    if id * ELEMENT_SLOTS + col >= slots || col >= ELEMENT_SLOTS {
                        return fail(ODD_EXPORT);
                    }
                    let place = m.i32((id * ELEMENT_SLOTS + col) * 8);
                    let at = m.bin(block, Bin::Add, record, place);
                    let of_nan_block = id == position && m.float_bits(args[4]) == Some(nan);
                    let (bits, state) = (log.bits(m, block, args[4]), m.i32(if of_nan_block { NAN_BLOCK } else { WRITTEN }));
                    log.store(m, block, at, &[bits, state]);
                    Call::Drop
                }
                ("storePrimitiveOutput" | "getMeshPayload" | "storeVertexOutput" | "emitIndices" | "setMeshOutputCounts", _)
                | ("storeOutput" | "loadInput", None) => fail(ODD_STAGE),
                _ => Call::Keep,
            }
        });
        if let Some(why) = failed {
            return Err(why);
        }
        layout.held_textures = held_textures;
        layout.reads = reads;
        layout.bytes = (firsts_at + reads * read_bytes).next_multiple_of(4096);
        // A compute shader from here on.
        self.mesh = None;
        self.wave_size = None;
        self.prims.clear();
        self.outputs.clear();
        self.inputs.clear();
        self.threads = Some([threads, 1, 1]);
        MADE.with(|made| *made.borrow_mut() = Some(layout));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::bitcode::Term;
    use super::super::container::SigElement;
    use super::super::shader::Mesh;
    use super::*;

    fn output(name: &str, kind: u8, interp: u8, row: u32, cols: u8) -> SigElement {
        SigElement { name: name.into(), index: 0, kind, comp: 9, interp, row: Some(row), col: 0, cols, usage: 0, half: false }
    }

    /// A hand-made mesh program of one block: lane n's vertex is (n + group) as floats, its
    /// primitive the lanes n, n + 1, n + 2 through the lowering's own reading of the word.
    fn program(vertex_form: bool) -> Shader {
        program_with(vertex_form, &|_| {})
    }

    /// [`program`], with what `more` adds to its one block before the end.
    fn program_with(vertex_form: bool, more: &dyn Fn(&mut Shader)) -> Shader {
        let mut s = Shader::new(false);
        s.outputs = vec![output("SV_Position", 3, 4, 0, 4), output("TEXCOORD", 0, 2, 1, 2)];
        s.threads = Some([128, 1, 1]);
        s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
        if vertex_form {
            s.begin_vertex_form();
        }
        let (e, i32t, f32t, void) = (s.entry, s.t.i32, s.t.f32, s.t.void);
        if !vertex_form {
            let n = s.m.i32(128);
            s.op(e, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, n]);
        }
        let thread = s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let zero = s.m.i32(0);
        if !vertex_form {
            s.op(e, "emitIndices", Attr::NoUnwind, void, 169, &[thread, zero, zero, zero]);
        }
        let group = s.op(e, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        let sum = s.m.bin(e, Bin::Add, thread, group);
        let x = s.m.cast(e, Cast::UiToFp, sum, f32t);
        for (id, cols) in [(0u32, 4u8), (1, 2)] {
            for col in 0..cols {
                let mut args = vec![s.m.i32(id), s.m.i32(0), s.m.i8(col), x];
                if vertex_form {
                    s.op(e, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
                } else {
                    args.push(thread);
                    s.op(e, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &args);
                }
            }
        }
        let mut w = thread;
        for k in 1..3u32 {
            let (n, shift) = (s.m.i32(k), s.m.i32(10 * k));
            let next = s.m.bin(e, Bin::Add, thread, n);
            let next = s.m.bin(e, Bin::Shl, next, shift);
            w = s.m.bin(e, Bin::Or, w, next);
        }
        if vertex_form {
            s.m.mark_prim(e, w);
        } else {
            let (culled, corners) = super::super::vertex_form::primitive_word(&mut s.m, e, w, 0x3FF, Some(128));
            let mut args = vec![thread];
            args.extend(corners.map(|i| s.m.select(e, culled, zero, i)));
            s.op(e, "emitIndices", Attr::NoUnwind, void, 169, &args);
        }
        more(&mut s);
        s.m.terminate(e, Term::Ret);
        if vertex_form {
            s.end_vertex_form(0x3FF).unwrap();
        }
        s
    }

    fn finish(s: Shader) -> Vec<u8> {
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut container = s.try_finish().expect("a container");
        // (program kind 5, a compute shader, in the DXIL part's version word)
        let at = container.windows(4).rposition(|w| w == b"DXIL").expect("a DXIL part") - 8;
        assert_eq!(u32::from_le_bytes(container[at..at + 4].try_into().unwrap()) >> 16, 5);
        #[cfg(windows)]
        {
            use crate::emit::validator::Validator;
            match Validator::default_path() {
                Some(path) => Validator::load(Some(&path)).expect("dxil.dll loads").validate(&mut container).unwrap(),
                None => eprintln!("probe tests: no dxil.dll found, the validator did not run"),
            }
        }
        container
    }

    /// Both forms of a hand-made mesh program end as compute shaders that call nothing of
    /// their stage, bind the log, and say where they log; the validator takes them.
    #[test]
    fn both_forms_end_as_compute_probes() {
        let mut s = program(false);
        s.end_probe(Ask { probe: Probe::Mesh, vertices: 384 }).unwrap();
        let mesh = MADE.with(|m| m.borrow_mut().take()).expect("a layout");
        assert_eq!((mesh.groups, mesh.threads, mesh.prims, mesh.vertices, mesh.slots), (1, 128, 128, 128, 16));
        assert_eq!((mesh.prims_at, mesh.vertices_at, mesh.position), (64, 64 + 128 * 16, 0));
        assert_eq!(mesh.bytes, (64 + 128 * 16 + 128 * 16 * 8u32).next_multiple_of(4096));
        assert_eq!(mesh.outputs.iter().map(|o| (o.name.as_str(), o.cols)).collect::<Vec<_>>(), [("SV_Position", 4), ("TEXCOORD", 2)]);
        assert!(s.mesh.is_none() && s.outputs.is_empty() && s.threads == Some([128, 1, 1]));
        assert!(s.root_uavs.iter().any(|r| r.0 == LOG_SLOT));
        let called = s.m.called();
        for gone in ["setMeshOutputCounts", "emitIndices", "storeVertexOutput", "groupId"] {
            assert!(!called.iter().any(|n| dx_name(n) == Some(gone)), "{gone} in {called:?}");
        }
        assert!(called.contains(&"dx.op.rawBufferStore.i32") && called.contains(&"dx.op.flattenedThreadIdInGroup.i32"));
        finish(s);

        for flip in [false, true] {
            let mut s = program(true);
            s.end_probe(Ask { probe: Probe::Vertex { flip }, vertices: 384 }).unwrap();
            let vertex = MADE.with(|m| m.borrow_mut().take()).expect("a layout");
            assert_eq!((vertex.groups, vertex.threads, vertex.prims, vertex.vertices, vertex.slots), (3, 128, 0, 384, 16));
            assert_eq!((vertex.vertices_at, vertex.position), (64, 0));
            assert_eq!(vertex.outputs, mesh.outputs);
            assert!(s.outputs.is_empty() && s.inputs.is_empty() && s.threads == Some([128, 1, 1]));
            let called = s.m.called();
            for gone in ["loadInput", "storeOutput"] {
                assert!(!called.iter().any(|n| dx_name(n) == Some(gone)), "{gone} in {called:?}");
            }
            assert!(called.contains(&"dx.op.rawBufferStore.i32") && called.contains(&"dx.op.threadId.i32"));
            finish(s);
        }
    }

    /// A load from a buffer of the title is held inside the world's buffer in both probes:
    /// a root view, a heap view, raw, structured or typed. The log's own load and a load
    /// from the layer's own root views are not.
    #[test]
    fn a_title_buffer_is_read_inside_the_worlds_buffer() {
        for form in [false, true] {
            // (places far past the buffers, made of the lane so that no pass folds them)
            let s = program_with(form, &|s| {
                let (e, i32t, res) = (0, s.t.i32, s.t.res_ret);
                let lane = s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
                let (far, u) = (s.m.i32(1 << 24), s.m.undef(i32t));
                let at = s.m.bin(e, Bin::Or, lane, far);
                let (title, own) = (s.root_srv_handle(3), s.root_srv_handle(252));
                let heap = |s: &mut Shader, index: u32, kind: u32, p1: u32| {
                    let index = s.m.i32(index);
                    s.heap_handle(e, index, false, false, (kind, p1))
                };
                let (raw, structured, typed) = (heap(s, 5, 11, 0), heap(s, 6, 12, 32), heap(s, 7, 10, 0x409));
                for h in [title, own, raw, structured] {
                    let args = [h, at, u, s.m.i8(1), s.m.i32(4)];
                    dx(&mut s.m, e, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &args);
                }
                dx(&mut s.m, e, "bufferLoad.f32", Attr::ReadOnly, res, 68, &[typed, at, u]);
                // a table's constant buffer, and the user data
                let cb = s.t.cbuf_ret;
                let (table, user) = (s.root_cbv_handle(2), s.user_data_handle());
                s.user_data = 5;
                for h in [table, user] {
                    dx(&mut s.m, e, "cbufferLoadLegacy.i32", Attr::ReadOnly, cb, 59, &[h, at]);
                }
            });
            let mut s = s;
            let ask = if form { Ask { probe: Probe::Vertex { flip: false }, vertices: 384 } } else { Ask { probe: Probe::Mesh, vertices: 384 } };
            s.end_probe(ask).unwrap();
            MADE.with(|m| m.borrow_mut().take());
            // one load of each in the mesh form, one in each pass of the vertex form
            let passes = if form { 2 } else { 1 };
            let mut loads = s.m.calls_of("dx.op.rawBufferLoad.f32");
            loads.extend(s.m.calls_of("dx.op.bufferLoad.f32"));
            // (the kind of the view of each load, and its root parameter; -1 for a heap view)
            let view_of = |a: &Vec<V>| {
                let (_, annotated) = s.m.call_parts(a[1]).expect("a handle");
                let (made, from) = s.m.call_parts(annotated[1]).expect("a binding or a heap entry");
                let slot = if made.ends_with("FromHeap") { -1 } else { s.m.int_value(from[2]).expect("a slot") };
                (s.m.aggregate_ints(annotated[2]).expect("properties")[0] & 0xFF, slot)
            };
            let masks = |view: (i64, i64)| -> Vec<Option<i64>> {
                loads.iter().filter(|a| view_of(a) == view).map(|a| s.m.and_parts(a[2]).and_then(|(_, mask)| s.m.int_value(mask))).collect()
            };
            for (view, mask) in [((11, 3), RAW_MASK), ((11, -1), RAW_MASK), ((12, -1), ELEMENT_MASK), ((10, -1), TYPED_MASK)] {
                assert_eq!(masks(view), vec![Some(i64::from(mask)); passes], "{view:?}");
            }
            assert_eq!(masks((11, 252)), vec![None; passes]);
            let rows: Vec<Option<i64>> = s.m.calls_of("dx.op.cbufferLoadLegacy.i32").iter().map(|a| s.m.and_parts(a[2]).and_then(|(_, mask)| s.m.int_value(mask))).collect();
            assert_eq!(rows.iter().filter(|r| **r == Some(i64::from(CBV_ROW_MASK))).count(), passes);
            assert_eq!(rows.iter().filter(|r| r.is_none()).count(), passes);
            assert_eq!(masks((11, i64::from(LOG_SLOT))), [None]);
            finish(s);
        }
    }

    /// A texture read from a heap slot that is no constant is read at a held slot, one for
    /// each kind, in both probes; a texture of a constant slot and a buffer stay where they
    /// are.
    #[test]
    fn a_texture_of_a_data_taken_heap_slot_is_read_at_a_held_slot() {
        for form in [false, true] {
            let mut s = program_with(form, &|s| {
                let (e, i32t, res) = (0, s.t.i32, s.t.res_ret);
                let lane = s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
                let (zero, u, fixed) = (s.m.i32(0), s.m.undef(i32t), s.m.i32(9));
                // (two of one kind, one of another, one at a constant slot, and a buffer)
                for (index, kind) in [(lane, 1), (lane, 2), (lane, 1), (fixed, 2), (lane, 11)] {
                    let h = s.heap_handle(e, index, false, false, (kind, if kind == 11 { 0 } else { 0x409 }));
                    if kind == 11 {
                        let args = [h, zero, u, s.m.i8(1), s.m.i32(4)];
                        dx(&mut s.m, e, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &args);
                    } else {
                        dx(&mut s.m, e, "textureLoad.f32", Attr::ReadOnly, res, 66, &[h, zero, lane, u, u, u, u, u]);
                    }
                }
            });
            let ask = if form { Ask { probe: Probe::Vertex { flip: false }, vertices: 384 } } else { Ask { probe: Probe::Mesh, vertices: 384 } };
            s.end_probe(ask).unwrap();
            let layout = MADE.with(|m| m.borrow_mut().take()).unwrap();
            assert_eq!(layout.held_textures, [(1, 0x409), (2, 0x409)]);
            // (the slot of each texture read, None where it is no constant)
            let mut slots: Vec<Option<i64>> = s
                .m
                .calls_of("dx.op.textureLoad.f32")
                .iter()
                .map(|a| {
                    let (_, annotated) = s.m.call_parts(a[1]).expect("a handle");
                    let (made, from) = s.m.call_parts(annotated[1]).expect("a heap entry");
                    assert_eq!(made, "dx.op.createHandleFromHeap");
                    s.m.int_value(from[1])
                })
                .collect();
            slots.sort();
            let (first, passes) = (i64::from(HELD_SLOT), if form { 2 } else { 1 });
            let mut want = [vec![Some(9); passes], vec![Some(first); 2 * passes], vec![Some(first + 1); passes]].concat();
            want.sort();
            assert_eq!(slots, want);
            for a in s.m.calls_of("dx.op.rawBufferLoad.f32") {
                let (_, annotated) = s.m.call_parts(a[1]).expect("a handle");
                let (made, from) = s.m.call_parts(annotated[1]).expect("a binding or a heap entry");
                assert!(!made.ends_with("FromHeap") || s.m.int_value(from[1]).is_none(), "a buffer's slot is the program's");
            }
            finish(s);
        }
    }

    /// The own-lane mesh probe has no first-lane read left: each is its operand.
    #[test]
    fn the_own_lane_mesh_probe_reads_no_first_lane() {
        for (probe, left) in [(Probe::Mesh, 1), (Probe::MeshOwn, 0)] {
            let mut s = program_with(false, &|s| {
                let (e, i32t) = (0, s.t.i32);
                let lane = s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
                s.op(e, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[lane]);
            });
            s.end_probe(Ask { probe, vertices: 384 }).unwrap();
            MADE.with(|m| m.borrow_mut().take());
            assert_eq!(s.m.calls_of("dx.op.waveReadLaneFirst.i32").len(), left, "{probe:?}");
            finish(s);
        }
    }

    /// The two probes of the broadcast reference: neither has a first-lane read left; both
    /// store each read's operand for its lane, the second takes what the log holds for the
    /// thread's wave; both count the reads, and the log has room for their tables.
    #[test]
    fn the_broadcast_reference_stores_and_takes_the_first_lanes_operands() {
        let with_reads = |probe: Probe| {
            let mut s = program_with(false, &|s| {
                let (e, i32t) = (0, s.t.i32);
                let lane = s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
                let first = s.op(e, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[lane]);
                let more = s.m.bin(e, Bin::Add, first, lane);
                s.op(e, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[more]);
            });
            s.end_probe(Ask { probe, vertices: 384 }).unwrap();
            let layout = MADE.with(|m| m.borrow_mut().take()).unwrap();
            assert!(s.m.calls_of("dx.op.waveReadLaneFirst.i32").is_empty(), "{probe:?}");
            (s, layout)
        };
        let (plain, base) = with_reads(Probe::MeshOwn);
        let (firsts, lf) = with_reads(Probe::MeshFirsts);
        let (taken, lt) = with_reads(Probe::MeshBroadcast { bits: 6 });
        assert_eq!((base.reads, lf.reads, lt.reads), (0, 2, 2));
        assert_eq!((lf.firsts_at, lf.bytes), (lt.firsts_at, lt.bytes));
        // 128 threads: a read's tables are 128 * 16 bytes, the firsts before the operands
        assert_eq!(lf.firsts_at, base.firsts_at);
        assert_eq!((lf.first_at(0, 0), lf.first_at(1, 5)), (lf.firsts_at, lf.firsts_at + 2048 + 40));
        assert_eq!(lf.operand_at(1, 5), lf.firsts_at + 2048 + 1024 + 40);
        assert!(lf.bytes >= lf.operand_at(1, 127) + 8 && lf.bytes % 4096 == 0);
        // stores: two more in both (the operands); loads of the log: two more in the second
        let stores = |s: &Shader| s.m.calls_of("dx.op.rawBufferStore.i32").len();
        let loads = |s: &Shader| s.m.calls_of("dx.op.rawBufferLoad.f32").len();
        assert_eq!((stores(&firsts), stores(&taken)), (stores(&plain) + 2, stores(&plain) + 2));
        assert_eq!((loads(&firsts), loads(&taken)), (loads(&plain), loads(&plain) + 2));
        for s in [plain, firsts, taken] {
            finish(s);
        }
    }

    /// What a probe is refused for, each with its reason; and no probe is asked for unless
    /// [`translate_probe`] asks.
    #[test]
    fn a_probe_is_refused_with_its_reason() {
        assert!(ASKED.get().is_none());
        let mesh = Ask { probe: Probe::Mesh, vertices: 384 };
        let vertex = Ask { probe: Probe::Vertex { flip: false }, vertices: 384 };
        let refusal = |vertex_form: bool, ask: Ask, edit: &dyn Fn(&mut Shader)| {
            let mut s = program(vertex_form);
            edit(&mut s);
            let r = s.end_probe(ask).unwrap_err();
            assert!(MADE.with(|m| m.borrow().is_none()));
            r
        };
        assert_eq!(refusal(true, mesh, &|_| {}), NOT_MESH);
        assert_eq!(refusal(false, vertex, &|_| {}), NOT_VERTEX);
        assert_eq!(refusal(false, mesh, &|s| s.mesh.as_mut().unwrap().topology = 1), NOT_TRIANGLES);
        assert_eq!(refusal(false, mesh, &|s| s.prims.push(output("COLOR", 0, 1, 0, 1))), PER_PRIMITIVE);
        assert_eq!(refusal(false, mesh, &|s| s.lds_dwords = 4), GROUP_MEMORY);
        assert_eq!(refusal(false, mesh, &|s| s.outputs[0].kind = 0), NO_POSITION);
        assert_eq!(
            refusal(false, mesh, &|s| {
                s.root_uav_handle(LOG_SLOT);
            }),
            SLOT_TAKEN
        );
        for form in [false, true] {
            let ask = if form { vertex } else { mesh };
            let why = refusal(form, ask, &|s| {
                let h = s.root_uav_handle(3);
                let (e, i32t, void) = (0, s.t.i32, s.t.void);
                let (z, u) = (s.m.i32(0), s.m.undef(i32t));
                let args = [h, z, u, z, u, u, u, s.m.i8(1), s.m.i32(4)];
                dx(&mut s.m, e, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
            });
            assert_eq!(why, WRITES);
        }
        // an index that is no select of the lowering's
        assert_eq!(
            refusal(false, mesh, &|s| {
                let (e, void) = (0, s.t.void);
                let (one, z) = (s.m.i32(1), s.m.i32(0));
                dx(&mut s.m, e, "emitIndices", Attr::NoUnwind, void, 169, &[z, one, one, one]);
            }),
            ODD_INDICES
        );
    }
}
