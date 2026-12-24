//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Every pass here is
//! exact: the module computes the same values and has the same effects for
//! every input.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, and identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value) give their operand. Float arithmetic is
//!   left alone: `x + 0.0` and `x * 1.0` are not `x` for every `x`. A
//!   bitcast of a select between the bits of two floats is a select of the
//!   floats, and `i32` joins only of floats' bits, read only as floats, are
//!   `f32` joins (`Module::retype_float_phis`). With it, the blocks: a
//!   branch whose sides are one block goes there, empty blocks that only
//!   pass a branch on are gone through, and a block whose one way in is an
//!   unconditional branch becomes part of the block before it
//!   (`Module::simplify_cfg`), so that [`LOADS`] and [`REUSE`] see one block.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a register read as a float again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the opposite
//!   comparison). The lowering branches on a lane's condition and then
//!   guards each instruction behind the branch with the same condition.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which).
//! - [`FIXED`]: a read of a buffer the program cannot change gives the
//!   result of the same read in a block above it (one every path to it has
//!   run), as a value without an effect does: in a program that stores to
//!   no buffer, every buffer read; in any program, the reads of the host's
//!   own tables (the lists of view slots, the views' shifts and strides).
//!   The handles and bounds made from a slot so read are then one value
//!   for [`REUSE`]. A read whose first place is inside a branch or a loop
//!   stays there. Not by the view's kind alone: a program can hold a
//!   writable view of memory its read-only views lie in (one of the whole
//!   graphics heap, where its constants are).
//!
//! Which passes run is `emit::shader_opt()` (`LARP_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.

use super::{
    Attr, Bin, Block, Cast, Const, Dominance, Func, Fx, FxMap, Inst, MdDef, Module, Op, Term, Ty, TypeDef,
    V, for_each_operand, pred, successors,
};
use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};
mod hoist;

use std::collections::hash_map::Entry;
use std::hash::{BuildHasher, BuildHasherDefault};

// The vodka ports ([`PORTS`]), each in a file of its own; `vodka` holds what they share.
mod bindless;
mod dom_loads;
mod early_depth;
mod empty_loops;
pub(crate) use early_depth::early_depth_recover_enabled;
mod exec;
use exec::{exec_cleanup_enabled, exec_edges_enabled};
mod half;
mod inputs;
use inputs::{gfx_reg_enabled, input_casts_enabled, local_inputs_enabled};
mod nextgen;
use nextgen::nextgen_codegen_enabled;
mod reads;
use reads::{forward_raw_lanes_enabled, material_reads_enabled};
mod guarded;
pub(crate) use guarded::pixel_wave_skip_enabled;
pub(crate) use wave_uniform::enabled as wave_uniform_opt_enabled;
pub(crate) use quad_fold::lower_idioms_enabled;
mod guards;
mod idioms;
mod int_range;
mod known_count;
pub(super) mod ping_pong;
mod pressure;
mod quad_fold;
mod view_id;
mod wave32;
mod wave_uniform;
mod wide;
mod vodka;

/// Dead-code elimination.
pub const DEAD: u32 = 1;
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// One read for one place within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// One read for one place of a buffer the program cannot change, over the
/// blocks above it.
pub const FIXED: u32 = 64;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// The passes over the module.
pub const MODULE: u32 = DEAD | FOLD | REUSE | FACTS | LOADS | FIXED;
/// Every pass.
pub const ALL: u32 = MODULE | FIRST;

// Phase 4: passes that change the output, each off unless its own switch
// turns it on (`emit::phase4`, which gives them in [`Extra`]). Outside
// [`ALL`], so `LARP_SHADER_OPT` cannot name them; they run only with
// [`DEAD`] and [`FOLD`], which drop and fold what they leave.

/// Integer facts in the folding (`LARP_SHADER_BITS`).
pub const BITS: u32 = 1 << 7;
/// Runs of guarded instructions under one branch
/// (`LARP_SHADER_GUARD_RUNS`).
pub const GUARD_RUNS: u32 = 1 << 8;
/// Small branches as selects (`LARP_SHADER_FLATTEN`).
pub const FLATTEN: u32 = 1 << 9;
/// Blocks that only forward a branch to its join left out
/// (`LARP_SHADER_EDGE_BLOCKS`).
pub const EDGE_BLOCKS: u32 = 1 << 10;
/// Fault records of a block's accesses under one branch
/// (`LARP_SHADER_FAULT_BATCH`).
pub const FAULT_BATCH: u32 = 1 << 11;
/// A test made again in the block that branches on it
/// (`LARP_SHADER_LOCAL_TESTS`).
pub const LOCAL_TESTS: u32 = 1 << 12;
/// A pixel program's inputs loaded where they are read
/// (`LARP_SHADER_LATE_INPUTS`).
pub const LATE_INPUTS: u32 = 1 << 13;
/// What both sides of a branch compute, computed above it
/// (`LARP_SHADER_HOIST`).
pub const HOIST: u32 = 1 << 14;
/// Joins the thread decides, as one branch (`LARP_SHADER_DIAMONDS` level 2).
pub const THREAD_JOINS: u32 = 1 << 15;
/// The folding part of `LARP_SHADER_DEAD_JOINS`.
pub const DEAD_JOINS: u32 = 1 << 16;
/// Elide provably-in-bounds `UMin(const + shift, 0x7fffffc0)` clamps (level 1)
/// and skip `SLOT_SHIFTS` (`t253`) loads when `in_heap` bit 31 is set (level 2)
/// (`LARP_SHADER_SHIFT_OPT`).
pub const SHIFT_OPT: u32 = 1 << 17;
/// The wrap guard and the clamp of a view-shifted raw offset fused
/// (`LARP_SHADER_ADDR_FUSE`).
pub const ADDR_FUSE: u32 = 1 << 18;
/// A multiply that gives zero for a zero factor, by a constant of magnitude
/// at least 1 or by itself, without the zero test (`LARP_SHADER_LEGACY_MUL`).
pub const LEGACY_MUL: u32 = 1 << 19;
/// What a loop computes from values it does not change, computed before it
/// (`LARP_SHADER_LICM`).
pub const LICM: u32 = 1 << 20;
/// Every phase-4 pass.
pub const PHASE4: u32 = BITS
    | GUARD_RUNS
    | FLATTEN
    | EDGE_BLOCKS
    | FAULT_BATCH
    | LOCAL_TESTS
    | LATE_INPUTS
    | HOIST
    | THREAD_JOINS
    | DEAD_JOINS
    | SHIFT_OPT
    | ADDR_FUSE
    | LEGACY_MUL
    | LICM;
const _: () = assert!(ALL & PHASE4 == 0);

// Ports of skuza-oss/vodka's clean-up passes (v0.8.1, da4549a; GPL-3.0), each off unless
// `LARP_SHADER_OPT` names it by vodka's own bit (`emit::shader_opt_ports`), which gives them
// in [`Extra`]. Outside [`ALL`] and [`PHASE4`]; like phase 4's they run only with [`DEAD`]
// and [`FOLD`]. Bits 1 to 64 of `LARP_SHADER_OPT` mean the same in both trees.

/// vodka's `INT_RANGE` (its bit 128): unsigned address clamps and masks that integer bounds
/// show to change nothing are left out, and chains of integer casts become one cast
/// (`opt/int_range.rs`).
pub const INT_RANGE: u32 = 1 << 21;
/// vodka's `IDIOMS` (its bit 1024): bitfield extracts, bit counts, lane counts, uniform and
/// quad lane reads and Wave32 ballot tests as the native operations, and `i32` joins of
/// float bits as `f32` joins (`opt/idioms.rs`).
pub const IDIOMS: u32 = 1 << 22;
/// vodka's `GUARDS` (its bit 2048): a select, `and` or `or` whose condition is known where
/// every use of its result needs it gives the side taken there (`opt/guards.rs`).
pub const GUARDS: u32 = 1 << 23;
/// vodka's `WIDE` (its bit 4096): adjacent raw view reads of one block between stores read
/// as one wider read (`opt/wide.rs`).
pub const WIDE: u32 = 1 << 24;
/// vodka's `DOM_LOADS` (its bit 8192): a raw view read gives the result of the same read in
/// a block above it while every path between them stores nothing (in [`Module::merge`]).
pub const DOM_LOADS: u32 = 1 << 25;
/// vodka's lighting gates (`opt/guarded.rs`, under its `GUARDS`; here `LARP_SHADER_OPT` bit
/// 32768): the private work a select alone reads moved behind a branch on the select's
/// condition (wave-uniform, or any lane of a compute wave).
pub const LIGHT_GATES: u32 = 1 << 26;
/// vodka's `FAST_FP` (its bit 512): float folds that may change a result's last bit
/// (`opt/fast_fp.rs`).
pub const FAST_FP: u32 = 1 << 27;
/// vodka's `FAST_MUL_LEGACY` (its bit 256): the console's legacy multiplies (`0 * x = 0`) as
/// the host's multiply, in the lowering (as `LARP_SHADER_PLAIN_MUL` for every program).
pub const HOST_MUL: u32 = 1 << 28;
/// Every vodka port.
pub const PORTS: u32 = INT_RANGE | IDIOMS | GUARDS | WIDE | DOM_LOADS | LIGHT_GATES | FAST_FP | HOST_MUL;
const _: () = assert!(PORTS & (ALL | PHASE4) == 0);

/// An opt-in switch of a port of skuza-oss/vodka's passes (v0.8.1, GPL-3.0), which vodka runs
/// unless told not to: on only when the variable is set to something other than nothing, `0`,
/// `off`, `false` or `no`.
pub(crate) fn port_switch_on(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|v| {
        let v = v.trim();
        !(v.is_empty() || v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no"))
    })
}

/// The vodka ports among `wanted` ([`PORTS`] bits) that run with the module passes `passes`:
/// none unless those hold [`DEAD`] and [`FOLD`].
pub(crate) fn ports_with(passes: u32, wanted: u32) -> u32 {
    if passes & (DEAD | FOLD) == DEAD | FOLD { wanted & PORTS } else { 0 }
}

/// The phase-4 passes [`Module::optimise`] runs besides its `passes`, and
/// their levels (`emit::phase4`). The default runs none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Extra {
    /// Their bits (of [`PHASE4`]), and the vodka ports' (of [`PORTS`]).
    pub passes: u32,
    /// [`EDGE_BLOCKS`]'s level: 1 drops the blocks that only forward a
    /// branch's side to a join, 2 also makes a block whose one way in is
    /// from a block that leads only to it part of that block.
    pub edge_level: u8,
    /// [`GUARD_RUNS`]'s level: 1 forwards same-condition selects and wraps
    /// guarded runs with explicit memory reads or >=8 selects in a branch;
    /// 2 lowers the pure-ALU threshold to >=4 selects.
    pub guard_level: u8,
    /// [`SHIFT_OPT`]'s level: 1 elides provably-in-bounds `UMin(off, 0x7fffffc0)`
    /// clamps using the `<= CONSTANTS_REACH` shift bound; 2 also skips
    /// `SLOT_SHIFTS` (`t253`) loads behind `if (!in_heap)`.
    pub shift_level: u8,
}

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
    /// A native 16-bit type (`half` or `i16`), as a result or an operand.
    pub native_16bit: bool,
}

/// What makes two instructions without an effect the same value, read
/// from the instruction (a call's arguments and an address's indices are
/// its own).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key<'a> {
    Bin(u8, V, V),
    Cast(u8, Ty, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, &'a [V]),
    Gep(Ty, V, &'a [V]),
    Load(V),
}

/// [`Module::heap_index_kinds`]: a value indexes a heap handle with a uniform index.
const UNIFORM_INDEX: u8 = 1;
/// [`Module::heap_index_kinds`]: a value indexes a heap handle with a non-uniform index.
const NON_UNIFORM_INDEX: u8 = 2;

/// Whether instruction `i` and the value `first` it would merge into index heap handles of
/// different kinds, neither indexing both already ([`Module::heap_index_kinds`]; never with no
/// kinds, as on hosts other than AMD's).
fn kinds_apart(kinds: &[u8], i: u32, first: V) -> bool {
    let V::Inst(f) = first else { return false };
    let (Some(&a), Some(&b)) = (kinds.get(i as usize), kinds.get(f as usize)) else { return false };
    a != 0 && b != 0 && a | b != a && a | b != b
}

/// `i` merged into `first`: `first` now indexes `i`'s kinds too (it may be the only source of a
/// kind, which a later merge must see).
fn carry_kind(kinds: &mut [u8], i: u32, first: V) {
    let V::Inst(f) = first else { return };
    if let (Some(&k), true) = (kinds.get(i as usize), (f as usize) < kinds.len()) {
        kinds[f as usize] |= k;
    }
}

#[cfg(test)]
mod index_kind_tests {
    use super::{NON_UNIFORM_INDEX as N, UNIFORM_INDEX as U, V, carry_kind, kinds_apart};

    /// Values of different kinds stay apart unless one indexes both already; no kinds (another
    /// host than AMD's) keep nothing apart; a merge carries its kind on.
    #[test]
    fn heap_index_kinds_keep_merges_apart() {
        let kinds = [U, N, U | N, 0];
        assert!(kinds_apart(&kinds, 0, V::Inst(1)));
        assert!(kinds_apart(&kinds, 1, V::Inst(0)));
        assert!(!kinds_apart(&kinds, 0, V::Inst(2)));
        assert!(!kinds_apart(&kinds, 2, V::Inst(1)));
        assert!(!kinds_apart(&kinds, 0, V::Inst(3)));
        assert!(!kinds_apart(&kinds, 0, V::Const(1)));
        assert!(!kinds_apart(&[], 0, V::Inst(1)));
        let mut kinds = [U, 0, N];
        carry_kind(&mut kinds, 0, V::Inst(1));
        assert_eq!(kinds[1], U);
        assert!(kinds_apart(&kinds, 2, V::Inst(1)));
        carry_kind(&mut [], 0, V::Inst(1));
    }
}

impl Key<'_> {
    fn hash(&self) -> u64 {
        BuildHasherDefault::<Fx>::default().hash_one(self)
    }
}

/// [`Module::merge`]'s tables of instructions by [`Key`]: open addressing,
/// linear probing, at most half full. An entry is a key's hash, the
/// instruction whose key it is, and a block. The key stays in the
/// instruction (no step of a walk changes an instruction it has passed),
/// so an entry allocates nothing. Never iterated: where an entry lies
/// reaches no output.
#[derive(Default)]
struct Keyed {
    /// A power of two many (or none); `inst == u32::MAX` is empty.
    slots: Vec<Slot>,
    /// The filled slots, to empty them.
    filled: Vec<u32>,
}

#[derive(Clone, Copy)]
struct Slot {
    hash: u64,
    inst: u32,
    block: u32,
}

const EMPTY: Slot = Slot {
    hash: 0,
    inst: u32::MAX,
    block: 0,
};

impl Keyed {
    fn clear(&mut self) {
        for &s in &self.filled {
            self.slots[s as usize] = EMPTY;
        }
        self.filled.clear();
    }

    /// Room for `n` more entries.
    fn reserve(&mut self, n: usize) {
        let want = (self.filled.len() + n) * 2;
        if want > self.slots.len() {
            self.grow(want);
        }
    }

    /// The slots grown to a power of two of at least `n`, the entries
    /// placed again.
    fn grow(&mut self, n: usize) {
        let n = n.next_power_of_two().max(16);
        let old = std::mem::replace(&mut self.slots, vec![EMPTY; n]);
        self.filled.clear();
        for s in old.into_iter().filter(|s| s.inst != u32::MAX) {
            let mut at = self.start(s.hash);
            while self.slots[at].inst != u32::MAX {
                at = (at + 1) & (n - 1);
            }
            self.slots[at] = s;
            self.filled.push(at as u32);
        }
    }

    /// Where probing for `hash` starts: its high bits after a multiply.
    fn start(&self, hash: u64) -> usize {
        let bits = self.slots.len().trailing_zeros();
        (hash.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - bits)) as usize
    }

    /// The entry of a key whose hash is `hash` (`same(j)`: whether
    /// instruction `j`'s key is that key), or, if it has none, `None` and a
    /// new entry of instruction `inst` in block `block`.
    fn entry(
        &mut self,
        hash: u64,
        inst: u32,
        block: usize,
        same: impl Fn(u32) -> bool,
    ) -> Option<&mut Slot> {
        if (self.filled.len() + 1) * 2 > self.slots.len() {
            self.grow((self.filled.len() + 1) * 2);
        }
        let mask = self.slots.len() - 1;
        let mut at = self.start(hash);
        loop {
            let s = self.slots[at];
            if s.inst == u32::MAX {
                self.slots[at] = Slot {
                    hash,
                    inst,
                    block: block as u32,
                };
                self.filled.push(at as u32);
                return None;
            }
            if s.hash == hash && same(s.inst) {
                return Some(&mut self.slots[at]);
            }
            at = (at + 1) & mask;
        }
    }
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.
#[derive(PartialEq)]
struct Tree {
    order: Vec<usize>,
    children: Vec<Vec<usize>>,
    /// Per block: the reached blocks that branch to it, once per edge.
    preds: Vec<Vec<usize>>,
    /// Per block: its immediate dominator (the entry's is itself; `usize::MAX`: not reached).
    idom: Vec<usize>,
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

/// What holds in the block being walked: values that are a known bit there,
/// and comparisons (by their operands) with a known outcome.
#[derive(Default)]
struct Facts {
    bits: FxMap<V, bool>,
    compares: FxMap<(u8, V, V), bool>,
}

/// What the rounds of [`Module::merge`] in one [`Module::optimise`] share.
/// The tables are emptied each round and keep their room; none is ever
/// iterated, so neither their room nor their order reaches the output. The
/// calls' effects stay: no round changes the functions. The dominator tree
/// is made from the blocks' successors alone, which `merge` leaves as they
/// are (it changes branch conditions, not targets): it stays until
/// [`Module::prune`] changes a branch.
#[derive(Default)]
struct Rounds {
    effects: Vec<Effect>,
    tree: Option<Tree>,
    known: Keyed,
    read: Keyed,
    joins: FxMap<Vec<(usize, V)>, V>,
}

/// The facts a block added, to forget when its part of the tree is done.
#[derive(Default)]
struct Learned {
    bits: Vec<V>,
    compares: Vec<(u8, V, V)>,
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

/// Whether `bits` are an `f32` signalling NaN (exponent all ones, quiet bit
/// clear, some other mantissa bit set).
fn signalling_nan(bits: u32) -> bool {
    bits & 0x7fc0_0000 == 0x7f80_0000 && bits & 0x003f_ffff != 0
}

/// `x` of `bits` bits as a signed number.
fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

/// What `v` stands for after the replacements so far.
fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// What a call does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer and texture reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Stores, atomics, barriers, outputs, discards: always kept.
    Writes,
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer or resize a resource.
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy") || name.starts_with("getDimensions") =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

/// Whether `part` is `whole` with some of its entries left out (the rest in their order).
#[cfg(any(test, debug_assertions))]
fn in_order(part: &[u32], whole: &[u32]) -> bool {
    let mut rest = whole.iter();
    part.iter().all(|p| rest.any(|w| w == p))
}

impl Module {
    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one), and
    /// the phase-4 passes `extra` names (only with [`DEAD`] and [`FOLD`]).
    pub(crate) fn optimise(&mut self, passes: u32, extra: &Extra) {
        debug_assert!(
            extra.passes & !(PHASE4 | PORTS) == 0
                && (extra.passes == 0 || passes & (DEAD | FOLD) == DEAD | FOLD),
            "phase-4 passes {:#x} with {passes:#x}",
            extra.passes
        );
        // The vodka ports go with the module's passes from here on (no bit of theirs is one of
        // [`ALL`]): [`Self::merge`] runs those of them that fold as it walks.
        let ports = extra.passes & PORTS;
        let passes = passes | ports;
        // `LARP_CLASS_CONE_MUL`: the exact products noted for a class check that no check reads.
        if passes & DEAD != 0 {
            self.relax_class_products();
        }
        let mut rounds = Rounds {
            effects: self.effects(),
            ..Rounds::default()
        };
        // Whether [`Self::drop_dead_insts`] ran since the module last changed.
        let mut dead_clean = false;
        if passes & (FOLD | REUSE | FACTS | LOADS | FIXED) != 0 {
            // Values merged in one round can make two joins the same in
            // the next (a loop's registers that only go round), and a
            // branch that goes one way leaves blocks with one way in.
            for _ in 0..4 {
                let mut changed = self.merge(passes, &mut rounds);
                if passes & FOLD != 0 {
                    // Loop registers that only go round as floats: joins of
                    // floats (no branch changes, so the tree stays).
                    changed |= self.retype_float_phis();
                    if self.prune() {
                        // A branch went one way: another tree.
                        rounds.tree = None;
                        changed = true;
                    }
                    if changed {
                        dead_clean = false;
                    }
                    // What nothing reads leaves first, so that a branch
                    // whose sides compute only that leaves empty blocks for
                    // `simplify_cfg` to go through.
                    let mut reached = None;
                    if passes & DEAD != 0 && !dead_clean {
                        reached = Some(self.drop_dead_insts(&rounds.effects));
                        dead_clean = true;
                    }
                    if self.simplify_cfg(reached) {
                        rounds.tree = None;
                        dead_clean = false;
                        changed = true;
                    }
                } else if changed {
                    dead_clean = false;
                }
                if !changed {
                    break;
                }
            }
        }
        // vodka's `LARP_EXEC_CLEANUP` and `LARP_EXEC_EDGES` (off by default): the votes a branch
        // edge settles, in a program that is not a pixel program, then a clean-up round.
        if passes & (FOLD | DEAD) == FOLD | DEAD
            && !self.blocks.is_empty()
            && !self.pixel_stage
            && exec_cleanup_enabled()
            && self.fold_exec_masks(exec_edges_enabled())
        {
            dead_clean = self.settle_port(passes, &mut rounds);
        }
        // vodka's INT_RANGE: the reads of one shifted view take one bound, which a round of
        // the merging then shares.
        if passes & (INT_RANGE | REUSE) == INT_RANGE | REUSE && self.share_view_shift_bounds() {
            self.merge(passes, &mut rounds);
            dead_clean = false;
        }
        // vodka's GUARDS: the selects whose condition every use of their result decides, over
        // what the rounds left (each run can show more), then a merge round.
        if passes & GUARDS != 0 && !self.blocks.is_empty() {
            if !dead_clean {
                self.drop_dead_insts(&rounds.effects);
                dead_clean = true;
            }
            let mut guarded = false;
            for _ in 0..3 {
                if !self.remove_guarded_selects() {
                    break;
                }
                guarded = true;
            }
            if guarded {
                self.merge(passes, &mut rounds);
                dead_clean = false;
            }
        }
        // vodka's WIDE: rows of constant buffers read once, sums of aligned bases shared (a merge
        // round shares them), then the raw view reads of one base widened. `LARP_BINDLESS_WIDE`:
        // the heap handles of a block made one first, the reads through them widened too, and a
        // lookup loop over 176-byte records scanned by the lanes together (`opt/bindless.rs`).
        if passes & WIDE != 0 && !self.blocks.is_empty() {
            let bindless = bindless::bindless_wide();
            let mut wide = self.fuse_cbuffer_rows(true);
            if bindless && passes & DEAD != 0 {
                self.local_heap_values();
                wide = true;
            }
            if self.reassociate_aligned_add_or() {
                self.merge(passes, &mut rounds);
                wide = true;
            }
            // (aggressive in a program whose profile asks, `LARP_SHADER_PROFILES`)
            if self.widen_regions(super::super::by_hash::profile_wide(), bindless) || wide {
                dead_clean = false;
            }
            if bindless && passes & FOLD != 0 && self.rewrite_interval_scan_loops() {
                rounds.tree = None;
                self.merge(passes, &mut rounds);
                if self.prune() {
                    rounds.tree = None;
                }
                dead_clean = false;
            }
        }
        // vodka's `LARP_MATERIAL_READS` and `LARP_FORWARD_RAW_LANES` (off by default): texture
        // reads a block repeats, raw lanes forwarded out of a wider read, then a clean-up round.
        if passes & (LOADS | DEAD) == LOADS | DEAD && !self.blocks.is_empty() {
            let mut ported = material_reads_enabled() && self.reuse_material_reads();
            ported |= forward_raw_lanes_enabled() && self.forward_raw_lanes();
            if ported {
                dead_clean = self.settle_port(passes, &mut rounds);
            }
        }
        // vodka's IDIOMS, after the rounds: joins of float bits read only as floats, as floats.
        if passes & (IDIOMS | DEAD) == IDIOMS | DEAD && !self.blocks.is_empty() && self.retype_float_joins() {
            dead_clean = false;
        }
        // `LARP_LOWER_IDIOMS`: differences of quad reads in the blocks the lowering found whole
        // as the fine derivative.
        if passes & DEAD != 0 && lower_idioms_enabled() && !self.whole_quad.is_empty() && self.fold_quad_derivatives() {
            dead_clean = false;
        }
        // vodka's `LARP_NEXTGEN_CODEGEN` (off by default; with `FAST_FP`, as there): exact idioms.
        if passes & (FOLD | DEAD) == FOLD | DEAD
            && passes & FAST_FP != 0
            && !self.blocks.is_empty()
            && nextgen_codegen_enabled()
            && self.simplify_nextgen_idioms()
        {
            dead_clean = self.settle_port(passes, &mut rounds);
        }
        // Phase 4: guard runs (`LARP_SHADER_GUARD_RUNS`), then a clean-up round.
        if extra.passes & GUARD_RUNS != 0 {
            let mut p4_changed = self.select_forward(&rounds.effects);
            if p4_changed && passes & DEAD != 0 {
                self.drop_dead_insts(&rounds.effects);
                dead_clean = true;
            }
            if self.guard_runs(&rounds.effects, extra.guard_level) {
                p4_changed = true;
                rounds.tree = None;
            }
            if p4_changed {
                dead_clean = false;
                for _ in 0..2 {
                    let mut changed = self.merge(passes, &mut rounds);
                    changed |= self.retype_float_phis();
                    if self.prune() {
                        rounds.tree = None;
                        changed = true;
                    }
                    let mut reached = None;
                    if passes & DEAD != 0 {
                        reached = Some(self.drop_dead_insts(&rounds.effects));
                        dead_clean = true;
                    }
                    if self.simplify_cfg(reached) {
                        rounds.tree = None;
                        dead_clean = false;
                        changed = true;
                    }
                    if !changed {
                        break;
                    }
                }
            }
        }
        // Phase 4: shift clamp elision & conditional SLOT_SHIFTS skip (`LARP_SHADER_SHIFT_OPT`).
        if extra.passes & SHIFT_OPT != 0 {
            let mut s_changed = false;
            if extra.shift_level >= 2 && self.guard_slot_shifts() {
                rounds.tree = None;
                s_changed = true;
            }
            if self.elide_shift_clamps() {
                s_changed = true;
            }
            if s_changed {
                dead_clean = false;
            }
        }
        // Phase 4: fused address clamps, plain legacy multiplies, hoisted loop invariants.
        if extra.passes & ADDR_FUSE != 0 && self.fuse_address_wrap() {
            dead_clean = false;
        }
        if extra.passes & LEGACY_MUL != 0 && self.plain_legacy_mul() {
            dead_clean = false;
        }
        if extra.passes & LICM != 0 && self.hoist_loop_invariants(&rounds.effects) {
            rounds.tree = None;
            dead_clean = false;
        }
        if passes & DEAD != 0 {
            if !dead_clean {
                self.drop_dead_insts(&rounds.effects);
            }
            self.drop_unused_functions();
            self.drop_unused_tables();
            // vodka's register-pressure relief (`LARP_REMATERIALIZE`, `LARP_SCHED_LOADS`, off
            // by default), over the final code: values computed again where they are last
            // used, reads moved up over the arithmetic in front of them.
            if passes & REUSE != 0 && !self.blocks.is_empty() {
                let (remat, schedule) = (pressure::remat_enabled(), pressure::sched_enabled());
                if remat || schedule {
                    self.relieve_pressure(remat, schedule);
                }
            }
            // vodka's pixel-program register relief (`LARP_GFX_REG_OPT`, off by default, and
            // `LARP_LOCAL_INPUTS`, `LARP_INPUT_CASTS` with it), last, so that no pass after it
            // finds a value moved from where it merged or folded it.
            if passes & REUSE != 0 && self.pixel_stage && gfx_reg_enabled() && !self.blocks.is_empty() {
                self.sink_stage_inputs();
                if local_inputs_enabled() {
                    self.local_inputs(input_casts_enabled());
                }
            }
        }
        // Phase 4, last: the blocks left empty.
        if extra.passes & EDGE_BLOCKS != 0 {
            self.drop_forwarders(extra.edge_level >= 2);
        }
    }

    /// A clean-up round after a vodka port that changed the module (`opt/exec.rs`,
    /// `opt/reads.rs`, `opt/nextgen.rs`): merging, a branch gone one way, what nothing reads
    /// and the blocks left empty, up to twice. Returns whether the dead code is dropped as the
    /// module stands (the caller's `dead_clean`).
    fn settle_port(&mut self, passes: u32, rounds: &mut Rounds) -> bool {
        rounds.tree = None;
        let mut dead_clean = false;
        for _ in 0..2 {
            let mut changed = self.merge(passes, rounds);
            changed |= self.retype_float_phis();
            if self.prune() {
                rounds.tree = None;
                changed = true;
            }
            let reached = Some(self.drop_dead_insts(&rounds.effects));
            dead_clean = true;
            if self.simplify_cfg(reached) {
                rounds.tree = None;
                dead_clean = false;
                changed = true;
            }
            if !changed {
                break;
            }
        }
        dead_clean
    }

    /// Loops whose iteration limit (the test the lowering adds at an unconditional back edge,
    /// [`Module::limited_latch`]) leaves the program from the latch (`lower.rs` `abort_block`, a
    /// return) get one block both ways out lead to: the loop's own exit edge and every edge of
    /// the loop into that return (its latch's, and those of the loops in it) go to a new block,
    /// from which a lane the limit stopped still leaves the program and the others go on to the
    /// exit. Where the loop has one exit edge whose block dominates the latch and every such
    /// edge, and leads to no loop header. Returns how many loops changed.
    ///
    /// The return was the loop's second way out, so the block after the loop did not
    /// post-dominate it and the host compiler did not bring the lanes together there: lanes that
    /// left the loop early ran the wave operations after it (a ballot, a first-lane read) without
    /// the lanes still in it. The console leaves such a loop as one wave. In the water's tile
    /// lists (`TV_GenerateTiles` in `by_hash`, a wave64 program run as two host waves)
    /// each half then counted part of its lanes and both wrote over the same places of the
    /// list: 8x4-tile blocks of the water had no light through it (VIctory, run wt1 and its
    /// replay; here that program has a fix of its own, `by_hash/code.rs`).
    ///
    /// A lane the limit stops leaves the program as before. (Letting it go on to the exit
    /// instead, with undefined values, lit the hair of the opening's cell orange: VIctory's run
    /// ff1.) Run when `LARP_LOOP_ONE_EXIT=1` (`emit::loop_one_exit`); ported from VIctory
    /// (AnyXbox nb3/ports 6b383feb, ce677898).
    pub(crate) fn one_loop_exit(&mut self) -> usize {
        // Inner loops first, so that an outer one finds their ways into the return.
        let depth_first = {
            let tree = self.dominator_tree();
            let mut depth = vec![0usize; self.blocks.len()];
            for &b in &tree.order {
                for &c in &tree.children[b] {
                    depth[c] = depth[b] + 1;
                }
            }
            let mut latches: Vec<(usize, usize)> = self
                .limited
                .iter()
                .filter_map(|&l| match self.blocks[l].term {
                    Some(Term::CondBr(_, header, _)) => Some((depth[header], l)),
                    _ => None,
                })
                .collect();
            latches.sort_by(|a, b| b.cmp(a));
            latches.into_iter().map(|(_, l)| l).collect::<Vec<_>>()
        };
        let mut changed = 0;
        for latch in depth_first {
            let tree = self.dominator_tree();
            let n = self.blocks.len();
            // Entry and exit numbers in the dominator tree: `a` dominates `b` when `b`'s lie
            // within `a`'s.
            let (mut pre, mut post) = (vec![usize::MAX; n], vec![0usize; n]);
            let mut clock = 0;
            let mut stack = vec![(0usize, 0usize)];
            if n > 0 {
                pre[0] = 0;
            }
            while let Some(top) = stack.last_mut() {
                let (b, k) = *top;
                top.1 += 1;
                match tree.children[b].get(k) {
                    Some(&c) => {
                        clock += 1;
                        pre[c] = clock;
                        stack.push((c, 0));
                    }
                    None => {
                        clock += 1;
                        post[b] = clock;
                        stack.pop();
                    }
                }
            }
            let dominates = |a: usize, b: usize| {
                pre[a] != usize::MAX && pre[b] != usize::MAX && pre[a] <= pre[b] && post[b] <= post[a]
            };
            let Some(Term::CondBr(_, header, abort)) = self.blocks[latch].term else {
                continue;
            };
            if !dominates(header, latch) || header == abort || !matches!(self.blocks[abort].term, Some(Term::Ret)) {
                continue;
            }
            // The natural loop of the back edge: the header and what reaches the latch without it.
            let mut body = vec![false; n];
            body[header] = true;
            let mut work = vec![latch];
            while let Some(b) = work.pop() {
                if !body[b] {
                    body[b] = true;
                    work.extend(tree.preds[b].iter().copied());
                }
            }
            // The loop's ways out: into the return (a lane the limit stopped, here or in a loop
            // inside), and the others.
            let (mut exits, mut stops, mut twice) = (Vec::new(), Vec::new(), false);
            for b in (0..n).filter(|&b| body[b]) {
                let to = successors(self.blocks[b].term);
                twice |= to.iter().filter(|&&s| s == abort).count() > 1;
                for &s in to.iter() {
                    if s == abort {
                        stops.push(b);
                    } else if !body[s] {
                        exits.push((b, s));
                    }
                }
            }
            let [(exiting, exit)] = exits[..] else { continue };
            let header_of_loop = tree.preds[exit].iter().any(|&p| dominates(exit, p));
            // (A join takes one value from a block: the exiting block must not stop lanes too.)
            if twice
                || header_of_loop
                || stops.contains(&exiting)
                || !stops.iter().all(|&b| dominates(exiting, b))
            {
                continue;
            }
            // The block both ways out lead to, and whether the limit stopped the lane.
            let i1 = self.int(1);
            let meet = self.new_block();
            let stopped = self.phi(meet, i1);
            let (no, yes) = (self.bool(false), self.bool(true));
            let mut incoming = vec![(no, exiting)];
            incoming.extend(stops.iter().map(|&b| (yes, b)));
            self.set_phi(stopped, incoming);
            self.terminate(meet, Term::CondBr(stopped, abort, exit));
            let redirect = |term: Option<Term>, from: usize| match term {
                Some(Term::Br(t)) if t == from => Some(Term::Br(meet)),
                Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(
                    c,
                    if t == from { meet } else { t },
                    if f == from { meet } else { f },
                )),
                t => t,
            };
            self.blocks[exiting].term = redirect(self.blocks[exiting].term, exit);
            for &b in &stops {
                self.blocks[b].term = redirect(self.blocks[b].term, abort);
            }
            // What the exit joined from the exiting block it now joins from the meeting.
            for k in 0..self.blocks[exit].phis.len() {
                let i = self.blocks[exit].phis[k] as usize;
                if let Op::Phi(incoming) = &mut self.insts[i].op {
                    for (_, from) in incoming.iter_mut().filter(|(_, from)| *from == exiting) {
                        *from = meet;
                    }
                }
            }
            debug_assert!(matches!(self.blocks[latch].term, Some(Term::CondBr(_, h, m)) if h == header && m == meet));
            changed += 1;
        }
        changed
    }


    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
        }
        Tree {
            order,
            children,
            preds,
            idom,
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, v: V, holds: bool, facts: &mut Facts, learned: &mut Learned, depth: u32) {
        let V::Inst(i) = v else { return };
        if facts.bits.contains_key(&v) {
            return;
        }
        facts.bits.insert(v, holds);
        learned.bits.push(v);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, a, b) if holds => {
                self.learn(a, true, facts, learned, depth - 1);
                self.learn(b, true, facts, learned, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !holds => {
                self.learn(a, false, facts, learned, depth - 1);
                self.learn(b, false, facts, learned, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(x, holds != (k != 0), facts, learned, depth - 1);
            }
            // The opposite comparison of the same operands.
            Op::Cmp(p, a, b) => {
                let key = (opposite(p), a, b);
                if let std::collections::hash_map::Entry::Vacant(e) = facts.compares.entry(key) {
                    e.insert(!holds);
                    learned.compares.push(key);
                }
            }
            _ => {}
        }
    }

    fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    /// An integer constant's width and value (the bits of that width).
    fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    /// Whether constant `v` (of type `from`) has a constant of type `to`
    /// with its bits ([`Self::const_bitcast`] would give one).
    fn can_const_bitcast(&self, v: V, from: Ty, to: Ty) -> bool {
        let V::Const(c) = v else { return false };
        let to_float = matches!(self.types[to.0 as usize], TypeDef::Float);
        match self.consts[c as usize].1 {
            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => !signalling_nan(bits as u32),
            Const::Float(_) => self.int_bits(to) == Some(32),
            Const::Undef => true,
            _ => false,
        }
    }

    /// Whether `v` (of type `from`) is the bits of a value of type `to`
    /// without an instruction ([`Self::free_bitcast`] would give it).
    fn can_free_bitcast(&self, v: V, from: Ty, to: Ty) -> bool {
        if let V::Inst(j) = v
            && let Op::Cast(Cast::Bitcast, z) = self.insts[j as usize].op
            && self.type_of(z) == to
        {
            return true;
        }
        self.can_const_bitcast(v, from, to)
    }

    /// Constant `v` (of type `from`) as a constant of type `to` with its
    /// bits: an `i32`'s as an `f32` (not a signalling NaN's: a float
    /// constant may come out of the driver's compiler quieted), an `f32`'s
    /// as an `i32`, an undefined value as one.
    fn const_bitcast(&mut self, v: V, from: Ty, to: Ty) -> Option<V> {
        let V::Const(c) = v else { return None };
        let to_float = matches!(self.types[to.0 as usize], TypeDef::Float);
        match self.consts[c as usize].1 {
            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                (!signalling_nan(bits as u32)).then(|| self.f32(bits as u32))
            }
            Const::Float(bits) if self.int_bits(to) == Some(32) => Some(self.int_const(to, i64::from(bits as i32))),
            Const::Undef => Some(self.undef(to)),
            _ => None,
        }
    }

    /// `v` (of type `from`) as a value of type `to` with its bits, without
    /// an instruction: what a bitcast from `to` cast, or a constant.
    fn free_bitcast(&mut self, v: V, from: Ty, to: Ty) -> Option<V> {
        if let V::Inst(j) = v
            && let Op::Cast(Cast::Bitcast, z) = self.insts[j as usize].op
            && self.type_of(z) == to
        {
            return Some(z);
        }
        self.const_bitcast(v, from, to)
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    fn simplify(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => Some(a),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(b),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(a),
                    (Bin::Mul, Some(1), _) => Some(b),
                    (Bin::Mul | Bin::And, _, Some(0)) => Some(b),
                    (Bin::Mul | Bin::And, Some(0), _) => Some(a),
                    (Bin::And, _, Some(m)) if m == all => Some(a),
                    (Bin::And, Some(m), _) if m == all => Some(b),
                    (Bin::Or, _, Some(m)) if m == all => Some(b),
                    (Bin::Or, Some(m), _) if m == all => Some(a),
                    (Bin::And | Bin::Or, _, _) if a == b => Some(a),
                    _ => None,
                }
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                let (V::Const(x), V::Const(y)) = (a, b) else {
                    return None;
                };
                let (Const::Float(x), Const::Float(y)) =
                    (&self.consts[x as usize].1, &self.consts[y as usize].1)
                else {
                    return None;
                };
                let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                let unordered = x.is_nan() || y.is_nan();
                // Bits 0-2 of a predicate: equal, greater, less; bit 3:
                // or unordered.
                let holds = if unordered {
                    p & 8 != 0
                } else {
                    (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                };
                Some(self.bool(holds))
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bits: u32| {
                    let (sx, sy) = (signed(bits, x), signed(bits, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                    return Some(self.bool(holds(x, y, bits)));
                }
                if a == b {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                // A bit widened and tested again is the bit.
                if p == pred::NE
                    && self.int_k(b).is_some_and(|k| k.1 == 0)
                    && let V::Inst(z) = a
                    && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                None
            }
            Op::Select(c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                // Under the same condition an inner select is one of its
                // operands (two guarded writes of one register in a row).
                let mut inner = false;
                while let V::Inst(x) = t
                    && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(x) = f
                    && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(1)
                    && self.int_k(t).is_some_and(|k| k.1 == 1)
                    && self.int_k(f).is_some_and(|k| k.1 == 0)
                {
                    return Some(c);
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            Op::Cast(op, x) => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        // There and back: the bits are the same.
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        // A select between two values that are the bits of
                        // `ty`'s: the select of those (`f32` and `i32` alike).
                        let pair = (self.int_bits(from) == Some(32) && self.types[ty.0 as usize] == TypeDef::Float)
                            || (self.types[from.0 as usize] == TypeDef::Float && self.int_bits(ty) == Some(32));
                        if pair
                            && let V::Inst(s) = x
                            && let Op::Select(c, a, b) = self.insts[s as usize].op
                            && self.can_free_bitcast(a, from, ty)
                            && self.can_free_bitcast(b, from, ty)
                        {
                            let a = self.free_bitcast(a, from, ty).expect("checked");
                            let b = self.free_bitcast(b, from, ty).expect("checked");
                            self.insts[i as usize].op = Op::Select(c, a, b);
                            *changed = true;
                            return None;
                        }
                        self.const_bitcast(x, from, ty)
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        // Widened and narrowed again.
                        if op == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        None
                    }
                    _ => None,
                }
            }
            Op::Call(f, ref args) => {
                let (a, b) = self.is_dx_umin(f, args)?;
                if a == b {
                    return Some(a);
                }
                let ka = self.int_k(a).map(|k| k.1 as u32);
                let kb = self.int_k(b).map(|k| k.1 as u32);
                if let (Some(x), Some(y)) = (ka, kb) {
                    return Some(self.i32(x.min(y)));
                }
                if let Some(bound) = kb
                    && self.u32_upper_bound(a, 4) <= bound
                {
                    return Some(a);
                }
                if let Some(bound) = ka
                    && self.u32_upper_bound(b, 4) <= bound
                {
                    return Some(b);
                }
                None
            }
            _ => None,
        }
    }

    /// Returns `(a, b)` when `Call(f, args)` is `dx.op.binary.i32(40 /* UMin */, a, b)`.
    fn is_dx_umin(&self, f: u32, args: &[V]) -> Option<(V, V)> {
        if args.len() == 3
            && self.funcs[f as usize].name == "dx.op.binary.i32"
            && self.int_k(args[0]) == Some((32, 40))
        {
            Some((args[1], args[2]))
        } else {
            None
        }
    }

    /// Sound upper bound for an unsigned 32-bit value (never underestimates).
    fn u32_upper_bound(&self, v: V, depth: u8) -> u32 {
        if let Some((_, k)) = self.int_k(v) {
            return k as u32;
        }
        if depth == 0 {
            return u32::MAX;
        }
        let V::Inst(idx) = v else {
            return u32::MAX;
        };
        let d = depth - 1;
        match &self.insts[idx as usize].op {
            Op::Bin(Bin::And, x, y) => {
                self.u32_upper_bound(*x, d).min(self.u32_upper_bound(*y, d))
            }
            Op::Bin(Bin::LShr, x, y) => {
                if let Some((_, s)) = self.int_k(*y)
                    && s < 32
                {
                    self.u32_upper_bound(*x, d) >> (s as u32)
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::Shl, x, y) => {
                if let Some((_, s)) = self.int_k(*y)
                    && s < 32
                {
                    let s = s as u32;
                    let ux = self.u32_upper_bound(*x, d);
                    if ux <= (u32::MAX >> s) {
                        ux << s
                    } else {
                        u32::MAX
                    }
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::Add | Bin::Or, x, y) => self
                .u32_upper_bound(*x, d)
                .checked_add(self.u32_upper_bound(*y, d))
                .unwrap_or(u32::MAX),
            Op::Cast(Cast::ZExt, x) => match self.int_bits(self.type_of(*x)) {
                Some(b) if b > 0 && b < 32 => (1u32 << b) - 1,
                _ => u32::MAX,
            },
            Op::Select(_, t, f) => self
                .u32_upper_bound(*t, d)
                .max(self.u32_upper_bound(*f, d)),
            Op::Call(f, args) => {
                if let Some((a, b)) = self.is_dx_umin(*f, args) {
                    self.u32_upper_bound(a, d).min(self.u32_upper_bound(b, d))
                } else {
                    u32::MAX
                }
            }
            _ => u32::MAX,
        }
    }

    /// What kind of instruction `i` is for merging.
    fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                // A constant table reads the same whatever is stored.
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() => Effect::Pure,
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            // (a function a vodka port declared after `effects` was made: its own)
            Op::Call(f, _) => effects.get(*f as usize).copied().unwrap_or_else(|| effect(&self.funcs[*f as usize])),
        }
    }

    /// Whether the program holds a store to a buffer or an atomic (texture
    /// stores change no buffer).
    fn stores_to_buffers(&self) -> bool {
        // (each function's name read once)
        let stores: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                name.starts_with("bufferStore")
                    || name.starts_with("rawBufferStore")
                    || name.starts_with("atomic")
            })
            .collect();
        stores.contains(&true)
            && self
                .blocks
                .iter()
                .flat_map(|blk| &blk.body)
                .any(|&i| matches!(self.insts[i as usize].op, Op::Call(f, _) if stores[f as usize]))
    }

    /// [`FIXED`]: whether `i` reads a buffer the program cannot change:
    /// any buffer read where the program stores to none (`every`), else a
    /// read of one of the host's own tables, which no view of the title's
    /// lies in.
    fn fixed_read(&self, i: u32, every: bool) -> bool {
        let call = |v: V, name: &str| -> Option<&[V]> {
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (self.funcs[*f as usize].name == name).then_some(&args[..])
        };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        let name = self.funcs[*f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        if !(name.starts_with("rawBufferLoad") || name.starts_with("bufferLoad")) {
            return false;
        }
        if every {
            return true;
        }
        // The handle's binding: (first, last, space, class), class 0 an SRV.
        let binding = || -> Option<bool> {
            let annotated = call(*args.get(1)?, "dx.op.annotateHandle")?;
            let made = call(*annotated.get(1)?, "dx.op.createHandleFromBinding")?;
            let V::Const(bind) = *made.get(1)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return None;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
            Some(tables.contains(&field(0)?) && field(2)? == u64::from(ROOT_CBV_SPACE) && field(3)? == 0)
        };
        binding().unwrap_or(false)
    }

    fn key(&self, i: u32) -> Option<Key<'_>> {
        let inst = &self.insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                // Integer sums, products and bit operations whichever way
                // round; float ones as written (which NaN an operation of
                // two NaNs gives is the hardware's choice by operand).
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.int_bits(inst.ty).is_some();
                let (a, b) = if commutes && b < a {
                    (*b, *a)
                } else {
                    (*a, *b)
                };
                Key::Bin(*op as u8, a, b)
            }
            Op::Cast(op, v) => Key::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => Key::Cmp(*p, *a, *b),
            Op::Select(c, t, f) => Key::Select(*c, *t, *f),
            Op::Extract(a, n) => Key::Extract(*a, *n),
            Op::Call(f, args) => Key::Call(*f, args),
            Op::Gep(ty, p, idx) => Key::Gep(*ty, *p, idx),
            Op::Load(p) => Key::Load(*p),
            _ => return None,
        })
    }

    /// On an AMD host, per instruction: how the handles `createHandleFromHeap` makes with it as
    /// their index take it, [`UNIFORM_INDEX`] and [`NON_UNIFORM_INDEX`] (0: none does); empty on
    /// other hosts, where [`kinds_apart`] keeps nothing apart and the merges are as before.
    ///
    /// A buffer's size query gets a handle of its own with a non-uniform index (the lowering's
    /// `size_view_handle`). One value indexing both kinds after a merge crashed AMD's `amdxc64`
    /// (22 compute programs of the title on an RX 9070 XT). Port of larpcity larp 5a58cdce
    /// (#6121) and the REUSE rule it extends, GPL-3.0, gated on the host being AMD's.
    fn heap_index_kinds(&self) -> Vec<u8> {
        if !crate::emit::host_is_amd() {
            return Vec::new();
        }
        let mut kinds = vec![0u8; self.insts.len()];
        for inst in &self.insts {
            let Op::Call(f, args) = &inst.op else { continue };
            if !self.funcs[*f as usize].name.starts_with("dx.op.createHandleFromHeap") {
                continue;
            }
            // (opcode, index, samplerHeap, nonUniformIndex)
            let (Some(&V::Inst(index)), Some(&flag)) = (args.get(1), args.get(3)) else {
                continue;
            };
            kinds[index as usize] |= match self.int_k(flag) {
                Some((_, 0)) => UNIFORM_INDEX,
                _ => NON_UNIFORM_INDEX,
            };
        }
        kinds
    }

    /// [`FOLD`], [`REUSE`], [`FACTS`], [`LOADS`] and [`FIXED`]: one walk over the
    /// dominator tree, a round of `rounds`. Returns whether anything changed.
    fn merge(&mut self, passes: u32, rounds: &mut Rounds) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        // (AMD: values that index handles of different kinds stay two, `heap_index_kinds`)
        let mut index_kinds = self.heap_index_kinds();
        let effects: &[Effect] = &rounds.effects;
        let tree: &Tree = rounds.tree.get_or_insert_with(|| self.dominator_tree());
        debug_assert!(
            *tree == self.dominator_tree(),
            "the tree of an earlier round is not this one's"
        );
        let (known, read, joins) = (&mut rounds.known, &mut rounds.read, &mut rounds.joins);
        let fixed = (passes & FIXED != 0).then(|| !self.stores_to_buffers());
        // vodka's IDIOMS: which values every lane computes alike, and whether every buffer
        // read reads what the program cannot change.
        let mut uniform = (passes & IDIOMS != 0).then(|| (vec![false; self.insts.len()], !self.stores_to_buffers()));
        // vodka's DOM_LOADS: each block's memory region where it begins, the raw view reads of
        // the blocks open on the tree's path by region and arguments, and what each block added.
        let wave32 = wave32::enabled();
        let regions = (passes & DOM_LOADS != 0).then(|| self.memory_regions(tree, effects));
        let mut dom_loads: FxMap<(usize, u32, Vec<V>), V> = FxMap::default();
        let mut dom_added: Vec<(usize, u32, Vec<V>)> = Vec::new();
        let mut dom_marks = vec![0usize; if regions.is_some() { self.blocks.len() } else { 0 }];
        let mut region = 0usize;
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one) {
                            // (AMD) FOLD keeps the uniform/non-uniform index kinds apart as REUSE
                            // does, and carries the join's kind to what replaces it.
                            if kinds_apart(&index_kinds, p, v) {
                                continue;
                            }
                            carry_kind(&mut index_kinds, p, v);
                            repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far):
        // by key, the instruction and the block that computed it. An entry counts
        // while its block is `open` (on the tree's path from the entry to
        // the block being walked); one whose block was left is as gone, and
        // the next insert of its key replaces it. Room for an entry per
        // instruction (each adds one at most): it never grows while filled.
        // (Only REUSE and FIXED make a value unchanging.)
        known.clear();
        if passes & (REUSE | FIXED) != 0 {
            known.reserve(self.blocks.iter().map(|blk| blk.body.len()).sum());
        }
        let mut open = vec![false; self.blocks.len()];
        let mut facts = Facts::default();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(usize, Learned),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(b, learned) => {
                    open[b] = false;
                    if let Some(&mark) = dom_marks.get(b) {
                        for k in dom_added.drain(mark..) {
                            dom_loads.remove(&k);
                        }
                    }
                    for v in learned.bits {
                        facts.bits.remove(&v);
                    }
                    for k in learned.compares {
                        facts.compares.remove(&k);
                    }
                    continue;
                }
            };
            open[b] = true;
            if let Some(regions) = &regions {
                dom_marks[b] = dom_added.len();
                region = regions[b];
            }
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            let mut learned = Learned::default();
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(resolve(&repl, c), b == t, &mut facts, &mut learned, 8);
            }
            let known_bit = |facts: &Facts, v: V| {
                if facts.bits.is_empty() {
                    return v;
                }
                match facts.bits.get(&v) {
                    Some(true) => yes,
                    Some(false) => no,
                    None => v,
                }
            };
            // `read`: the reads of the block being walked since its last
            // store.
            read.clear();
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                joins.clear();
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut key: Vec<(usize, V)> = Vec::with_capacity(incoming.len() + 1);
                    key.extend(incoming.iter().map(|&(v, from)| (from, resolve(&repl, v))));
                    key.sort();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match joins.entry(key) {
                        Entry::Occupied(first) if !kinds_apart(&index_kinds, p, *first.get()) => {
                            carry_kind(&mut index_kinds, p, *first.get());
                            repl[p as usize] = Some(*first.get());
                            changed = true;
                        }
                        Entry::Occupied(_) => {}
                        Entry::Vacant(slot) => {
                            slot.insert(V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&repl, v);
                    let bit = known_bit(&facts, v);
                    changed |= bit != v;
                    bit
                });
                if let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&(p, x, y))
                {
                    repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                if passes & FOLD != 0
                    && let Some(v) = self.simplify(i, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if passes & INT_RANGE != 0
                    && let Some(v) = self.simplify_integer(i, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                if let Some((uniform, every_read)) = &mut uniform {
                    if let Some(v) = self.fold_idiom(i, uniform, &mut changed) {
                        repl[i as usize] = Some(v);
                        changed = true;
                        continue;
                    }
                    uniform[i as usize] = self.uniform_inst(i, uniform, *every_read);
                }
                // `LARP_WAVE32_INTRINSICS`: votes as the native operations, without IDIOMS.
                if wave32 && let Some(v) = self.fold_wave32(i, &mut changed) {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                let class = self.class(effects, i);
                let unchanging = match class {
                    Effect::Pure => passes & REUSE != 0,
                    Effect::Reads => fixed.is_some_and(|every| self.fixed_read(i, every)),
                    _ => false,
                };
                // Reads of memory, and wave operations (the same lanes run
                // the whole block): the block's own earlier one.
                let loads = passes & LOADS != 0 && matches!(class, Effect::Reads | Effect::Lanes);
                // An unchanging value goes in `known` alone: an instruction
                // with its key is unchanging too (the key gives the class and
                // the buffer read), so an earlier one in this block is in
                // `known` with this open block and `read` could hold nothing
                // more. (Each table looked up once.)
                if regions.is_some()
                    && !unchanging
                    && class == Effect::Reads
                    && let Some((f, args, _)) = self.raw_srv_load(i)
                {
                    let key = (region, f, args.to_vec());
                    if let Some(&first) = dom_loads.get(&key) {
                        repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                    dom_loads.insert(key.clone(), V::Inst(i));
                    dom_added.push(key);
                }
                if (unchanging || loads)
                    && let Some(key) = self.key(i)
                {
                    let same = |j: u32| self.key(j) == Some(key);
                    let first = if unchanging {
                        match known.entry(key.hash(), i, b, same) {
                            Some(entry) if open[entry.block as usize] => Some(entry.inst),
                            Some(entry) => {
                                // The one stored was of a block left (its
                                // key is this one: this instruction stands
                                // for it now).
                                (entry.inst, entry.block) = (i, b as u32);
                                None
                            }
                            None => None,
                        }
                    } else {
                        read.entry(key.hash(), i, b, same).map(|entry| entry.inst)
                    };
                    if let Some(first) = first
                        && !kinds_apart(&index_kinds, i, V::Inst(first))
                    {
                        carry_kind(&mut index_kinds, i, V::Inst(first));
                        repl[i as usize] = Some(V::Inst(first));
                        changed = true;
                        continue;
                    }
                }
                if class == Effect::Writes {
                    read.clear();
                    region = self.blocks.len() + i as usize;
                }
                kept.push(i);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = known_bit(&facts, resolve(&repl, c));
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(b, learned));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        // (the functions a vodka port declared: their effects for the passes after)
        for f in &self.funcs[rounds.effects.len().min(self.funcs.len())..] {
            rounds.effects.push(effect(f));
        }
        if !changed {
            return false;
        }
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    fn prune(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[b].term = Some(Term::Br(taken));
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    /// [`FOLD`]'s blocks: simplifies the CFG in place by folding
    /// identical-target conditional branches (`CondBr(_, t, t)` -> `Br(t)`),
    /// threading empty phi-free trampolines into phi-free targets, and
    /// coalescing single-predecessor unconditional chains (`a: Br(b)` into
    /// `a`), so that [`LOADS`] and [`REUSE`] see one block where there were
    /// several. `reached`: [`Self::reached`], if known. Returns whether a
    /// branch changed. (larpcity/larp #3758.)
    fn simplify_cfg(&mut self, reached: Option<Vec<bool>>) -> bool {
        let n = self.blocks.len();
        if n <= 1 {
            return false;
        }
        let mut reached = reached.unwrap_or_else(|| self.reached());
        let mut pred_count = vec![0usize; n];
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            for &s in successors(self.blocks[b].term).iter() {
                pred_count[s] += 1;
            }
        }
        let resolve_opt = |repl: &[Option<V>], v: V| -> V {
            if repl.is_empty() { v } else { resolve(repl, v) }
        };
        let mut repl: Vec<Option<V>> = Vec::new();
        let mut phi_marks = vec![0u32; self.insts.len()];
        let mut phi_gen = 0u32;
        let mut any_changed = false;
        let mut any_phi_replaced = false;

        loop {
            let mut round = false;

            // 1. Fold `CondBr(_, t, t)` -> `Br(t)` when every phi in `t`
            // agrees on a single incoming value for `b`.
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else {
                    continue;
                };
                if t != f {
                    continue;
                }
                let mut can_fold = true;
                for &p in &self.blocks[t].phis {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        can_fold = false;
                        break;
                    };
                    let mut vals = incoming
                        .iter()
                        .filter(|&&(_, from)| from == b)
                        .map(|&(v, _)| resolve_opt(&repl, v));
                    if let Some(first) = vals.next()
                        && !vals.all(|v| v == first)
                    {
                        can_fold = false;
                        break;
                    }
                }
                if !can_fold {
                    continue;
                }
                for &p in &self.blocks[t].phis {
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        let mut kept_one = false;
                        incoming.retain(|&(_, from)| {
                            if from == b {
                                if kept_one {
                                    return false;
                                }
                                kept_one = true;
                            }
                            true
                        });
                    }
                }
                self.blocks[b].term = Some(Term::Br(t));
                pred_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            // 2. Coalesce single-predecessor unconditional fallthrough `a -> b`.
            for a in 0..n {
                if !reached[a] {
                    continue;
                }
                while let Some(Term::Br(b)) = self.blocks[a].term {
                    if b == 0 || b == a || pred_count[b] != 1 {
                        break;
                    }
                    let mut phi_vals: Vec<(u32, V)> = Vec::new();
                    let mut ok = true;
                    if !self.blocks[b].phis.is_empty() {
                        phi_gen += 1;
                        for &pid in &self.blocks[b].phis {
                            phi_marks[pid as usize] = phi_gen;
                        }
                    }
                    for &p in &self.blocks[b].phis {
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            ok = false;
                            break;
                        };
                        let mut from_a = incoming
                            .iter()
                            .filter(|&&(_, from)| from == a)
                            .map(|&(v, _)| resolve_opt(&repl, v));
                        let Some(first) = from_a.next() else {
                            ok = false;
                            break;
                        };
                        if !from_a.all(|v| v == first) {
                            ok = false;
                            break;
                        }
                        if let V::Inst(id) = first {
                            if phi_marks[id as usize] == phi_gen {
                                ok = false;
                                break;
                            }
                            #[cfg(debug_assertions)]
                            debug_assert!(
                                !self.blocks[b].body.contains(&id),
                                "coalesced block {b} phi references instruction {id} in its own body"
                            );
                        }
                        phi_vals.push((p, first));
                    }
                    if !ok {
                        break;
                    }
                    if !phi_vals.is_empty() && repl.is_empty() {
                        repl.resize(self.insts.len(), None);
                    }
                    for (p, v) in phi_vals {
                        repl[p as usize] = Some(v);
                        any_phi_replaced = true;
                    }
                    let b_body = std::mem::take(&mut self.blocks[b].body);
                    let b_term = self.blocks[b].term.take();
                    self.blocks[b].phis.clear();
                    self.blocks[a].body.extend(b_body);
                    self.blocks[a].term = b_term;
                    // A limited latch merged into the block before it: that
                    // block ends the iteration now.
                    for l in self.limited.iter_mut().filter(|l| **l == b) {
                        *l = a;
                    }
                    reached[b] = false;
                    pred_count[b] = 0;

                    let succs = successors(b_term);
                    for (idx, &s) in succs.iter().enumerate() {
                        if succs[..idx].contains(&s) {
                            continue;
                        }
                        for &q in &self.blocks[s].phis {
                            if let Op::Phi(incoming) = &mut self.insts[q as usize].op {
                                for (_, from) in incoming.iter_mut() {
                                    if *from == b {
                                        *from = a;
                                    }
                                }
                            }
                        }
                    }
                    round = true;
                    any_changed = true;
                }
            }

            // 3. Thread jumps through empty phi-free trampolines (`e: Br(t)` with
            //    phi-free `t != 0`): `CondBr` threading preserves critical-edge
            //    splitters (dedicated exits and preheaders), while `Br` threading
            //    may point multiple predecessors at a phi-free target (repaired by
            //    `single_latches()` before `write()`):
            //    - Fold dead diamonds (`CondBr(_, a, b)` where both arms reach the
            //      same phi-free target `t`) -> `Br(t)`.
            //    - Thread `Br(dst)` -> `Br(t)`.
            //    - Thread a `CondBr` arm only when it holds the unique entry chain
            //      to a single-predecessor `t`.
            let mut thread_next = vec![None; n];
            for e in 1..n {
                if reached[e]
                    && self.blocks[e].phis.is_empty()
                    && self.blocks[e].body.is_empty()
                    && let Some(Term::Br(t)) = self.blocks[e].term
                    && t != 0
                    && t != e
                    && self.blocks[t].phis.is_empty()
                {
                    thread_next[e] = Some(t);
                }
            }
            let mut state = vec![0u8; n];
            state[0] = 2;
            let mut dest: Vec<usize> = (0..n).collect();
            let mut stack: Vec<usize> = Vec::new();
            for start in 1..n {
                if state[start] != 0 || thread_next[start].is_none() {
                    state[start] = 2;
                    continue;
                }
                stack.clear();
                let mut cur = start;
                let final_dest = loop {
                    if state[cur] == 2 {
                        break dest[cur];
                    }
                    if state[cur] == 1 {
                        let cyc_start =
                            stack.iter().position(|&b| b == cur).expect("cycle node on stack");
                        let rep = stack[cyc_start..]
                            .iter()
                            .copied()
                            .min_by_key(|&b| (pred_count[b] <= 1, b))
                            .expect("non-empty cycle");
                        if let Some(old_next) = thread_next[rep].take() {
                            self.blocks[rep].term = Some(Term::Br(rep));
                            pred_count[old_next] -= 1;
                            pred_count[rep] += 1;
                            round = true;
                            any_changed = true;
                        }
                        break rep;
                    }
                    if let Some(nxt) = thread_next[cur] {
                        state[cur] = 1;
                        stack.push(cur);
                        cur = nxt;
                    } else {
                        state[cur] = 2;
                        dest[cur] = cur;
                        break cur;
                    }
                };
                for b in stack.drain(..) {
                    state[b] = 2;
                    dest[b] = final_dest;
                }
            }

            let can_single_thread = |arm: usize, target: usize, pred_count: &[usize]| -> bool {
                if arm == target || !reached[target] || pred_count[target] != 1 {
                    return false;
                }
                let mut cur = arm;
                let mut steps = 0usize;
                while cur != target {
                    if pred_count[cur] != 1 || steps >= n {
                        return false;
                    }
                    let Some(nxt) = thread_next[cur] else {
                        return false;
                    };
                    cur = nxt;
                    steps += 1;
                }
                true
            };

            // Phase 3A: rewrite non-trampoline predecessors first so trampolines keep
            // stable terminators until Phase 3B reaps dead ones.
            for p in 0..n {
                if !reached[p] || thread_next[p].is_some() {
                    continue;
                }
                match self.blocks[p].term {
                    Some(Term::Br(dst)) => {
                        let ta = dest[dst];
                        if ta != dst {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[dst] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        }
                    }
                    Some(Term::CondBr(c, a, b)) => {
                        let (ta, tb) = (dest[a], dest[b]);
                        if ta == tb && self.blocks[ta].phis.is_empty() {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[a] -= 1;
                            pred_count[b] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        } else if ta != tb {
                            let mut na = a;
                            let mut nb = b;
                            let mut term_changed = false;
                            if a != ta && can_single_thread(a, ta, &pred_count) {
                                na = ta;
                                pred_count[a] -= 1;
                                pred_count[ta] += 1;
                                term_changed = true;
                            }
                            if b != tb && can_single_thread(b, tb, &pred_count) {
                                nb = tb;
                                pred_count[b] -= 1;
                                pred_count[tb] += 1;
                                term_changed = true;
                            }
                            if term_changed {
                                self.blocks[p].term = Some(Term::CondBr(c, na, nb));
                                round = true;
                                any_changed = true;
                            }
                        }
                    }
                    _ => {}
                }
            }

            let reap_dead_trampolines = |blocks: &mut [super::Block],
                                         reached: &mut [bool],
                                         pred_count: &mut [usize],
                                         thread_next: &[Option<usize>],
                                         round: &mut bool,
                                         any_changed: &mut bool| {
                let mut dead_q = Vec::new();
                for e in 1..n {
                    if reached[e] && pred_count[e] == 0 && thread_next[e].is_some() {
                        dead_q.push(e);
                    }
                }
                let mut qi = 0;
                while qi < dead_q.len() {
                    let e = dead_q[qi];
                    qi += 1;
                    if !reached[e] {
                        continue;
                    }
                    if let Some(Term::Br(nxt)) = blocks[e].term {
                        reached[e] = false;
                        blocks[e].term = None;
                        pred_count[nxt] -= 1;
                        if reached[nxt] && pred_count[nxt] == 0 && thread_next[nxt].is_some() {
                            dead_q.push(nxt);
                        }
                        *round = true;
                        *any_changed = true;
                    }
                }
            };

            // Phase 3B: reap dead trampolines using live terminators.
            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            // Phase 3C: shorten any surviving trampoline chains (critical-edge splitters).
            for e in 1..n {
                if !reached[e] || thread_next[e].is_none() {
                    continue;
                }
                if let Some(Term::Br(dst)) = self.blocks[e].term {
                    let ta = dest[dst];
                    if ta != dst {
                        self.blocks[e].term = Some(Term::Br(ta));
                        pred_count[dst] -= 1;
                        pred_count[ta] += 1;
                        round = true;
                        any_changed = true;
                    }
                }
            }

            // Phase 3D: reap interior trampolines orphaned by Phase 3C.
            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            if !round {
                break;
            }
        }

        if any_phi_replaced {
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                    self.blocks[b].term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for (b, blk) in blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
                }
            }
        }

        any_changed
    }


    /// Whether instruction `i` must stay whatever reads it.
    fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => {
                effects.get(*f as usize).copied().unwrap_or_else(|| effect(&self.funcs[*f as usize])) == Effect::Writes
            }
            _ => false,
        }
    }

    /// [`DEAD`]: keeps the instructions with an effect, the branch
    /// conditions, and what they read, transitively; the rest leave their
    /// blocks. Blocks no branch reaches are emptied (they are not written).
    /// Returns the blocks reached (the functions and tables nothing uses
    /// any more are left to [`Self::optimise`]).
    fn drop_dead_insts(&mut self, effects: &[Effect]) -> Vec<bool> {
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
        reached
    }

    /// [`FOLD`]: `i32` joins whose every value is the bits of a float (a
    /// bitcast from `f32`, a constant that is not a signalling NaN, an
    /// undefined value, or another such join) and that nothing but bitcasts
    /// to `f32` and other such joins read, become `f32` joins: the bitcasts
    /// on a loop's edges go (the lowering keeps a register as `i32` between
    /// blocks, and a loop that adds to a float register casts it there and
    /// back each time round). A join only read by joins that are not floats
    /// stays, and so do those it reads. The bits are the same. Returns
    /// whether a join changed.
    fn retype_float_phis(&mut self) -> bool {
        let Some(i32t) = self.types.iter().position(|t| *t == TypeDef::Int(32)).map(|i| Ty(i as u32)) else {
            return false;
        };
        let Some(f32t) = self.types.iter().position(|t| *t == TypeDef::Float).map(|i| Ty(i as u32)) else {
            return false;
        };
        let n = self.insts.len();
        let mut cand = vec![false; n];
        let mut first: Vec<u32> = Vec::new();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if self.insts[p as usize].ty == i32t
                    && matches!(&self.insts[p as usize].op, Op::Phi(inc) if !inc.is_empty())
                {
                    cand[p as usize] = true;
                    first.push(p);
                }
            }
        }
        if first.is_empty() {
            return false;
        }
        // Who reads each candidate: instructions, and joins (and, for a
        // candidate join, the candidates it reads).
        let mut users: FxMap<u32, Vec<u32>> = FxMap::default();
        let mut consumers: FxMap<u32, Vec<u32>> = FxMap::default();
        let mut inputs: FxMap<u32, Vec<u32>> = FxMap::default();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if let Op::Phi(inc) = &self.insts[p as usize].op {
                    for &(v, _) in inc {
                        if let V::Inst(src) = v
                            && cand[src as usize]
                        {
                            consumers.entry(src).or_default().push(p);
                            if cand[p as usize] {
                                inputs.entry(p).or_default().push(src);
                            }
                        }
                    }
                }
            }
            for &id in &blk.body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v
                        && cand[src as usize]
                    {
                        users.entry(src).or_default().push(id);
                    }
                });
            }
        }
        let float_bits = |m: &Self, v: V| -> bool {
            let V::Inst(src) = v else { return false };
            matches!(m.insts[src as usize].op, Op::Cast(Cast::Bitcast, f) if m.type_of(f) == f32t)
        };
        let to_float = |m: &Self, u: u32, p: u32| -> bool {
            matches!(
                m.insts[u as usize].op,
                Op::Cast(Cast::Bitcast, V::Inst(src)) if src == p && m.insts[u as usize].ty == f32t
            )
        };
        for &p in &first {
            if !users.get(&p).is_none_or(|us| us.iter().all(|&u| to_float(self, u, p))) {
                cand[p as usize] = false;
            }
        }
        // A candidate stays one while every join reading it and every value
        // it joins is one (or the bits of a float).
        let prune = |m: &Self, cand: &mut [bool]| {
            let mut work = std::collections::VecDeque::new();
            let mut queued = vec![false; n];
            for &p in &first {
                if cand[p as usize] {
                    work.push_back(p);
                    queued[p as usize] = true;
                }
            }
            while let Some(p) = work.pop_front() {
                queued[p as usize] = false;
                if !cand[p as usize] {
                    continue;
                }
                let read_ok = consumers.get(&p).is_none_or(|qs| qs.iter().all(|&q| cand[q as usize]));
                let ok = read_ok
                    && match &m.insts[p as usize].op {
                        Op::Phi(inc) => inc.iter().all(|&(v, _)| match v {
                            V::Inst(src) => cand[src as usize] || float_bits(m, v),
                            V::Const(c) => match m.consts[c as usize].1 {
                                Const::Int(bits) => !signalling_nan(bits as u32),
                                Const::Undef => true,
                                _ => false,
                            },
                            _ => false,
                        }),
                        _ => false,
                    };
                if !ok {
                    cand[p as usize] = false;
                    for &q in consumers.get(&p).into_iter().flatten().chain(inputs.get(&p).into_iter().flatten()) {
                        if cand[q as usize] && !queued[q as usize] {
                            queued[q as usize] = true;
                            work.push_back(q);
                        }
                    }
                }
            }
        };
        prune(self, &mut cand);
        // Only joins whose value reaches a bitcast to `f32` (else nothing is
        // saved).
        let mut reaches = vec![false; n];
        let mut work = std::collections::VecDeque::new();
        for &p in &first {
            if cand[p as usize] && !users.get(&p).is_none_or(Vec::is_empty) {
                reaches[p as usize] = true;
                work.push_back(p);
            }
        }
        while let Some(q) = work.pop_front() {
            for &src in inputs.get(&q).into_iter().flatten() {
                if cand[src as usize] && !reaches[src as usize] {
                    reaches[src as usize] = true;
                    work.push_back(src);
                }
            }
        }
        for &p in &first {
            cand[p as usize] &= reaches[p as usize];
        }
        prune(self, &mut cand);
        let mut chosen: Vec<u32> = first.iter().copied().filter(|&p| cand[p as usize]).collect();
        if chosen.is_empty() {
            return false;
        }
        chosen.sort_unstable();
        // The bitcasts reading a chosen join give the join.
        let mut repl: Vec<Option<V>> = vec![None; n];
        for &p in &chosen {
            for &u in users.get(&p).into_iter().flatten() {
                repl[u as usize] = Some(V::Inst(p));
            }
        }
        let mut joins: Vec<(u32, Vec<(V, usize)>)> = Vec::with_capacity(chosen.len());
        for &p in &chosen {
            let Op::Phi(inc) = self.insts[p as usize].op.clone() else {
                continue;
            };
            let mut values = Vec::with_capacity(inc.len());
            for (v, from) in inc {
                let v = match v {
                    V::Inst(src) if cand[src as usize] => V::Inst(src),
                    V::Inst(src) => match self.insts[src as usize].op {
                        Op::Cast(Cast::Bitcast, f) => resolve(&repl, f),
                        _ => unreachable!("checked: the bits of a float"),
                    },
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bits) => self.f32(bits as u32),
                        Const::Undef => self.undef(f32t),
                        _ => unreachable!("checked: a float's bits"),
                    },
                    _ => unreachable!("checked: an instruction or a constant"),
                };
                values.push((v, from));
            }
            joins.push((p, values));
        }
        for (p, values) in joins {
            self.insts[p as usize].ty = f32t;
            self.insts[p as usize].op = Op::Phi(values);
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&id| repl[id as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// [`EDGE_BLOCKS`]: a block left empty between one side of a branch and
    /// a join (the lowering's block for an edge into a join, `lower.rs`
    /// `edge`, where nothing it computed for the edge is read) goes: the
    /// branch goes to the join, whose joins take that side's value from the
    /// branching block. Not a loop's preheader or a block that leaves a loop
    /// (DXC's dedicated exits), nor one whose branch's other side goes to the
    /// same join (a branch with both sides one block), nor a latch of
    /// [`Module::limited_latch`]. With `merge_pairs`, a block whose one way
    /// in is from a block that leads only to it (and that is no loop header)
    /// also becomes that block's end: its joins of one value give the value,
    /// and the blocks after it join from that block. No instruction moves to
    /// another path, and a block that goes is no longer reached (and not
    /// written). Runs after [`DEAD`], so a block is empty when nothing reads
    /// what it computed. Returns whether a block went.
    fn drop_forwarders(&mut self, merge_pairs: bool) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        #[cfg(debug_assertions)]
        let whole = self.check_blocks().is_ok();
        let n = self.blocks.len();
        let (rpo, mut preds, idom) = self.analyze();
        let dom = Dominance::new(&idom);
        // Loop headers, and per block the headers of the natural loops it
        // lies in (the header, and what reaches a back edge without it).
        let mut is_header = vec![false; n];
        let mut loops: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut seen = vec![usize::MAX; n];
        for &h in &rpo {
            let mut work: Vec<usize> = preds[h]
                .iter()
                .copied()
                .filter(|&u| dom.dominates(h, u))
                .collect();
            if work.is_empty() {
                continue;
            }
            is_header[h] = true;
            seen[h] = h;
            loops[h].push(h);
            while let Some(b) = work.pop() {
                if seen[b] != h {
                    seen[b] = h;
                    loops[b].push(h);
                    work.extend(preds[b].iter().copied());
                }
            }
        }
        // (the joins of one value of merged blocks: their value)
        let mut repl: Vec<Option<V>> = Vec::new();
        let mut changed = false;
        loop {
            let mut round = false;
            for &b in &rpo {
                let [p] = preds[b][..] else { continue };
                if b == 0 || p == b {
                    continue;
                }
                match (self.blocks[p].term, self.blocks[b].term) {
                    (Some(Term::CondBr(c, x, y)), Some(Term::Br(t))) => {
                        let other = if x == b { y } else { x };
                        let blk = &self.blocks[b];
                        if t == b
                            || other == t
                            || !blk.phis.is_empty()
                            || !blk.body.is_empty()
                            || is_header[t]
                            || self.limited.contains(&b)
                            || !loops[p].iter().all(|h| loops[t].contains(h))
                        {
                            continue;
                        }
                        let to = |s: usize| if s == b { t } else { s };
                        self.blocks[p].term = Some(Term::CondBr(c, to(x), to(y)));
                        self.join_from(t, b, p);
                        for q in preds[t].iter_mut().filter(|q| **q == b) {
                            *q = p;
                        }
                    }
                    (Some(Term::Br(_)), Some(term)) if merge_pairs && !is_header[b] => {
                        // (one edge in: a join here has one value, or is no
                        // join of this block's edges)
                        let mut ones = Vec::new();
                        for &phi in &self.blocks[b].phis {
                            let one = match &self.insts[phi as usize].op {
                                Op::Phi(incoming) => match incoming[..] {
                                    [(v, q)] if q == p => Some(v),
                                    _ => None,
                                },
                                _ => None,
                            };
                            let Some(v) = one else { break };
                            ones.push((phi, v));
                        }
                        if ones.len() != self.blocks[b].phis.len() {
                            continue;
                        }
                        if !ones.is_empty() {
                            repl.resize(self.insts.len(), None);
                            // A join whose value is itself, at once or
                            // through this block's other joins (only a
                            // module that is not whole has one): the block
                            // stays. (None of them is replaced yet, so a
                            // value that leads back to one ends at it.)
                            let mut assigned = 0;
                            for &(phi, v) in &ones {
                                if resolve(&repl, v) == V::Inst(phi) {
                                    break;
                                }
                                repl[phi as usize] = Some(v);
                                assigned += 1;
                            }
                            if assigned != ones.len() {
                                for &(phi, _) in &ones[..assigned] {
                                    repl[phi as usize] = None;
                                }
                                continue;
                            }
                        }
                        self.blocks[b].phis.clear();
                        let body = std::mem::take(&mut self.blocks[b].body);
                        self.blocks[p].body.extend(body);
                        self.blocks[p].term = Some(term);
                        for &s in successors(Some(term)).iter() {
                            if s != b {
                                self.join_from(s, b, p);
                            }
                            for q in preds[s].iter_mut().filter(|q| **q == b) {
                                *q = p;
                            }
                        }
                        for l in self.limited.iter_mut().filter(|l| **l == b) {
                            *l = p;
                        }
                    }
                    _ => continue,
                }
                preds[b].clear();
                round = true;
            }
            if !round {
                break;
            }
            changed = true;
        }
        if repl.iter().any(Option::is_some) {
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for blk in blocks {
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
                }
            }
        }
        #[cfg(debug_assertions)]
        if changed
            && whole
            && let Err(e) = self.check_blocks()
        {
            panic!("EDGE_BLOCKS: {e}");
        }
        changed
    }

    /// Whether instruction `i` is a pure, trap-free op whose operands may be
    /// simplified under a condition that gates all of its uses.
    fn is_forwardable_pure(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Bin(op, _, _) => !matches!(op, Bin::UDiv | Bin::SDiv | Bin::URem),
            Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Pure,
            _ => false,
        }
    }

    /// Whether `Call(f, args)` is an explicit-LOD / non-derivative read that
    /// is safe to execute inside a per-lane conditional branch (no implicit
    /// quad derivatives, no wave/lane dependence, no side effects).
    fn is_explicit_read_call(&self, f: u32, args: &[V]) -> bool {
        let Some(first) = args.first().copied() else {
            return false;
        };
        let Some((_, opcode)) = self.int_k(first) else {
            return false;
        };
        let name = self.funcs[f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        match opcode {
            // RawBufferLoad, BufferLoad, TextureLoad, SampleLevel,
            // SampleGrad, SampleCmpLevelZero, TextureGather, TextureGatherCmp.
            139 => name.starts_with("rawBufferLoad"),
            68 => name.starts_with("bufferLoad"),
            66 => name.starts_with("textureLoad"),
            62 => name.starts_with("sampleLevel"),
            63 => name.starts_with("sampleGrad"),
            65 => name.starts_with("sampleCmpLevelZero"),
            73 => name.starts_with("textureGather"),
            74 => name.starts_with("textureGatherCmp"),
            _ => false,
        }
    }

    /// Whether instruction `i` may be moved into a per-lane conditional branch
    /// by [`Self::guard_runs`], and whether it is a memory read (`Effect::Reads`).
    fn guard_movable(&self, effects: &[Effect], i: u32) -> Option<bool> {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Some(false),
            Op::Load(_) => (self.class(effects, i) == Effect::Pure).then_some(false),
            Op::Call(f, args) => match effects[*f as usize] {
                Effect::Pure => Some(false),
                Effect::Reads if self.is_explicit_read_call(*f, args) => Some(true),
                _ => None,
            },
            _ => None,
        }
    }

    /// [`GUARD_RUNS`] step 1 (exact): when every use of a pure instruction `i`
    /// is gated by the same condition `(c, holds)` (either directly as an arm
    /// of `Select(c, ..)` or transitively through other gated pure ops), any
    /// operand of `i` that is `Select(c, t, f)` is replaced by `t` (when
    /// `holds`) or `f` (when `!holds`), and `c` itself by `holds`.
    fn select_forward(&mut self, effects: &[Effect]) -> bool {
        let n = self.insts.len();
        if n == 0 || self.blocks.is_empty() {
            return false;
        }
        let reached = self.reached();
        let mut uses: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut pinned = vec![false; n];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(src) = v {
                        pinned[src as usize] = true;
                    }
                });
            }
            for &i in &blk.body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(src) = v {
                        uses[src as usize].push(i);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                pinned[c as usize] = true;
            }
        }
        let mut guard: Vec<Option<(V, bool)>> = vec![None; n];
        for _ in 0..8 {
            let mut progress = false;
            for (b, blk) in self.blocks.iter().enumerate().rev() {
                if !reached[b] {
                    continue;
                }
                for &i in blk.body.iter().rev() {
                    if pinned[i as usize]
                        || guard[i as usize].is_some()
                        || uses[i as usize].is_empty()
                        || !self.is_forwardable_pure(effects, i)
                    {
                        continue;
                    }
                    let vi = V::Inst(i);
                    let mut req: Option<(V, bool)> = None;
                    let mut ok = true;
                    for &u in &uses[i as usize] {
                        let use_req = match self.insts[u as usize].op {
                            Op::Select(cu, tu, fu) if cu != vi && (tu == vi) != (fu == vi) => {
                                Some((cu, tu == vi))
                            }
                            _ => guard[u as usize],
                        };
                        let Some(r) = use_req else {
                            ok = false;
                            break;
                        };
                        match req {
                            None => req = Some(r),
                            Some(prev) if prev == r => {}
                            Some(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && req.is_some() {
                        guard[i as usize] = req;
                        progress = true;
                    }
                }
            }
            if !progress {
                break;
            }
        }
        let (yes, no) = (self.bool(true), self.bool(false));
        let mut changed = false;
        for i in 0..n {
            let Some((c, holds)) = guard[i] else {
                continue;
            };
            let mut op = self.insts[i].op.clone();
            let mut inst_changed = false;
            map_operands(&mut op, |v| {
                if v == c {
                    inst_changed = true;
                    return if holds { yes } else { no };
                }
                if let V::Inst(s) = v
                    && let Op::Select(sc, st, sf) = self.insts[s as usize].op
                    && sc == c
                {
                    inst_changed = true;
                    return if holds { st } else { sf };
                }
                v
            });
            if inst_changed {
                self.insts[i].op = op;
                changed = true;
            }
        }
        changed
    }

    /// [`GUARD_RUNS`] step 2: within each write-free, lane-op-free slice of a
    /// basic block, extracts runs of movable instructions guarded by a common
    /// condition `c` into `if (c) { ... } join:` blocks, turning boundary
    /// `Select(c, t, f)` instructions into `Phi`s in `join`. Skips texture and
    /// buffer reads on inactive lanes and shortens live ranges in `lane_pairs`
    /// shaders.
    fn guard_runs(&mut self, effects: &[Effect], level: u8) -> bool {
        if self.blocks.is_empty() || level == 0 {
            return false;
        }
        #[cfg(debug_assertions)]
        let whole = self.check_blocks().is_ok();
        let (min_selects, min_ops) = if level >= 2 { (4usize, 6usize) } else { (8usize, 12usize) };

        // Count total uses of every instruction across the reached module once (O(N)).
        let reached = self.reached();
        let mut total_uses = vec![0u32; self.insts.len()];
        for (bi, blk) in self.blocks.iter().enumerate() {
            if !reached[bi] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(src) = v {
                        total_uses[src as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                total_uses[c as usize] += 1;
            }
        }

        let mut phi_repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut then_blocks: Vec<bool> = vec![false; self.blocks.len()];
        let mut any_changed = false;
        let mut b = 0usize;
        while b < self.blocks.len() {
            if then_blocks[b] || self.blocks[b].body.len() < 4 || self.blocks[b].term.is_none() {
                b += 1;
                continue;
            }
            let body_len = self.blocks[b].body.len();
            let mut slice_start = 0usize;
            let mut did_split = false;
            while slice_start < body_len {
                let mut slice_end = slice_start;
                while slice_end < body_len {
                    let inst = self.blocks[b].body[slice_end];
                    if matches!(self.class(effects, inst), Effect::Writes | Effect::Lanes) {
                        break;
                    }
                    slice_end += 1;
                }
                if slice_end - slice_start >= 3
                    && self.try_split_guarded_slice(
                        b,
                        slice_start,
                        slice_end,
                        effects,
                        min_selects,
                        min_ops,
                        &mut total_uses,
                        &mut phi_repl,
                        &mut then_blocks,
                    )
                {
                    any_changed = true;
                    did_split = true;
                    break;
                }
                slice_start = slice_end + 1;
            }
            if !did_split {
                b += 1;
            }
        }

        if any_changed {
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&phi_repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for blk in blocks {
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&phi_repl, v));
                }
            }
        }

        #[cfg(debug_assertions)]
        if any_changed
            && whole
            && let Err(e) = self.check_blocks()
        {
            panic!("GUARD_RUNS: {e}");
        }
        any_changed
    }

    /// Attempts to split one guarded sub-DAG out of `self.blocks[b].body[start..end]`.
    #[allow(clippy::too_many_arguments)]
    fn try_split_guarded_slice(
        &mut self,
        b: usize,
        start: usize,
        end: usize,
        effects: &[Effect],
        min_selects: usize,
        min_ops: usize,
        total_uses: &mut Vec<u32>,
        phi_repl: &mut Vec<Option<V>>,
        then_blocks: &mut Vec<bool>,
    ) -> bool {
        let slice: Vec<u32> = self.blocks[b].body[start..end].to_vec();
        let k = slice.len();
        let mut cond_counts: FxMap<V, usize> = FxMap::default();
        let mut cond_order: Vec<V> = Vec::new();
        for &inst in &slice {
            if let Op::Select(c, _, _) = self.insts[inst as usize].op
                && self.int_k(c).is_none()
            {
                let entry = cond_counts.entry(c).or_insert_with(|| {
                    cond_order.push(c);
                    0
                });
                *entry += 1;
            }
        }
        if cond_order.is_empty() {
            return false;
        }
        cond_order.sort_by(|a, b| cond_counts[b].cmp(&cond_counts[a]));

        let mut pos_in_slice: FxMap<u32, usize> = FxMap::default();
        for (idx, &inst) in slice.iter().enumerate() {
            pos_in_slice.insert(inst, idx);
        }

        // Precompute movable flags, intra-slice operand lists, and outside-use flags in O(k).
        let movable: Vec<Option<bool>> = slice
            .iter()
            .map(|&inst| self.guard_movable(effects, inst))
            .collect();
        let mut ops_in_slice: Vec<Vec<usize>> = vec![Vec::new(); k];
        let mut users_in_slice: Vec<Vec<usize>> = vec![Vec::new(); k];
        let mut intra_uses = vec![0u32; k];
        for (idx, &inst) in slice.iter().enumerate() {
            for_each_operand(&self.insts[inst as usize].op, |v| {
                if let V::Inst(src) = v
                    && let Some(&sidx) = pos_in_slice.get(&src)
                {
                    ops_in_slice[idx].push(sidx);
                    users_in_slice[sidx].push(idx);
                    intra_uses[sidx] += 1;
                }
            });
        }
        let used_outside: Vec<bool> = (0..k)
            .map(|idx| total_uses[slice[idx] as usize] > intra_uses[idx])
            .collect();

        for &cond in &cond_order {
            let mut in_phi = vec![false; k];
            let mut in_then = vec![false; k];
            for (idx, &inst) in slice.iter().enumerate() {
                if matches!(self.insts[inst as usize].op, Op::Select(c, _, _) if c == cond) {
                    in_phi[idx] = true;
                } else if movable[idx].is_some() {
                    in_then[idx] = true;
                }
            }
            let cond_idx = match cond {
                V::Inst(ci) => pos_in_slice.get(&ci).copied(),
                _ => None,
            };
            if let Some(ci) = cond_idx {
                in_then[ci] = false;
                in_phi[ci] = false;
            }

            let mut after_phi = vec![false; k];
            let mut cond_ok = true;
            loop {
                let mut changed = false;

                // 1. Keep only `in_then` instructions reachable backward from an `in_phi` true-arm.
                let mut reach = vec![false; k];
                let mut work: Vec<usize> = Vec::new();
                for idx in 0..k {
                    if in_phi[idx]
                        && let Op::Select(_, V::Inst(t), _) = self.insts[slice[idx] as usize].op
                        && let Some(&tidx) = pos_in_slice.get(&t)
                        && in_then[tidx]
                        && !reach[tidx]
                    {
                        reach[tidx] = true;
                        work.push(tidx);
                    }
                }
                while let Some(u) = work.pop() {
                    for &dep in &ops_in_slice[u] {
                        if in_then[dep] && !reach[dep] {
                            reach[dep] = true;
                            work.push(dep);
                        }
                    }
                }
                for idx in 0..k {
                    if in_then[idx] && !reach[idx] {
                        in_then[idx] = false;
                        changed = true;
                    }
                }

                // 2. Compute `after_phi` (instructions in `in_phi` or depending on `after_phi` outside `in_then`).
                after_phi.fill(false);
                for idx in 0..k {
                    if in_phi[idx] {
                        after_phi[idx] = true;
                    } else if !in_then[idx] && ops_in_slice[idx].iter().any(|&d| after_phi[d]) {
                        after_phi[idx] = true;
                    }
                }

                // 3. `cond` must stay in `pre` (not `after_phi`).
                if let Some(ci) = cond_idx
                    && after_phi[ci]
                {
                    cond_ok = false;
                    break;
                }

                // 4. Prune `in_then` instructions with external/post uses or post dependencies.
                for idx in 0..k {
                    if !in_then[idx] {
                        continue;
                    }
                    let vi = V::Inst(slice[idx]);
                    let bad_use = used_outside[idx]
                        || users_in_slice[idx].iter().any(|&u| {
                            if in_then[u] {
                                false
                            } else if in_phi[u] {
                                match self.insts[slice[u] as usize].op {
                                    Op::Select(sc, _, sf) => sc == vi || sf == vi,
                                    _ => true,
                                }
                            } else {
                                true
                            }
                        });
                    let bad_dep = ops_in_slice[idx]
                        .iter()
                        .any(|&d| after_phi[d] && !in_phi[d] && !in_then[d]);
                    if bad_use || bad_dep {
                        in_then[idx] = false;
                        changed = true;
                    }
                }

                // 5. An `in_phi` select `Select(c, t, f)` must have:
                //    - `f` available in `pre` (not `in_then` and not `after_phi`),
                //    - `t` available in `then` or `pre` (not in `post`: `after_phi && !in_then && !in_phi`).
                for idx in 0..k {
                    if !in_phi[idx] {
                        continue;
                    }
                    let Op::Select(_, t, f) = self.insts[slice[idx] as usize].op else {
                        in_phi[idx] = false;
                        changed = true;
                        continue;
                    };
                    let bad_f = matches!(f, V::Inst(fi) if pos_in_slice.get(&fi).is_some_and(|&fidx| in_then[fidx] || after_phi[fidx]));
                    let bad_t = matches!(t, V::Inst(ti) if pos_in_slice.get(&ti).is_some_and(|&tidx| after_phi[tidx] && !in_then[tidx] && !in_phi[tidx]));
                    if bad_f || bad_t {
                        in_phi[idx] = false;
                        changed = true;
                    }
                }

                if !changed {
                    break;
                }
            }
            if !cond_ok {
                continue;
            }

            let then_count = in_then.iter().filter(|&&x| x).count();
            if then_count == 0 {
                continue;
            }
            let read_count = (0..k)
                .filter(|&idx| in_then[idx] && movable[idx] == Some(true))
                .count();
            let phi_count = in_phi.iter().filter(|&&x| x).count();
            if read_count == 0 && (phi_count < min_selects || then_count < min_ops) {
                continue;
            }

            // Build `t_of` map for `in_phi` selects (transitively resolving chained selects).
            let mut t_of: FxMap<u32, V> = FxMap::default();
            for idx in 0..k {
                if in_phi[idx]
                    && let Op::Select(_, t, _) = self.insts[slice[idx] as usize].op
                {
                    let mut cur = t;
                    while let V::Inst(ti) = cur
                        && let Some(&resolved) = t_of.get(&ti)
                    {
                        cur = resolved;
                    }
                    t_of.insert(slice[idx], cur);
                }
            }

            let mut pre_insts: Vec<u32> = Vec::with_capacity(k);
            let mut then_insts: Vec<u32> = Vec::with_capacity(then_count);
            let mut post_insts: Vec<u32> = Vec::new();
            for idx in 0..k {
                if in_then[idx] {
                    then_insts.push(slice[idx]);
                } else if !in_phi[idx] {
                    if after_phi[idx] {
                        post_insts.push(slice[idx]);
                    } else {
                        pre_insts.push(slice[idx]);
                    }
                }
            }

            // Remove `in_phi` selects' own operand uses from `total_uses` (they are dropped).
            for idx in 0..k {
                if in_phi[idx] {
                    for_each_operand(&self.insts[slice[idx] as usize].op, |v| {
                        if let V::Inst(src) = v {
                            total_uses[src as usize] = total_uses[src as usize].saturating_sub(1);
                        }
                    });
                }
            }

            // Rewrite operands inside `then_insts`.
            let yes = self.bool(true);
            for &inst in &then_insts {
                map_operands(&mut self.insts[inst as usize].op, |v| {
                    let nv = if v == cond {
                        yes
                    } else if let V::Inst(s) = v
                        && let Some(&tv) = t_of.get(&s)
                    {
                        tv
                    } else {
                        v
                    };
                    if nv != v {
                        if let V::Inst(old) = v {
                            total_uses[old as usize] = total_uses[old as usize].saturating_sub(1);
                        }
                        if let V::Inst(new) = nv {
                            total_uses[new as usize] += 1;
                        }
                    }
                    nv
                });
            }

            let then_blk = self.new_block();
            let join_blk = self.new_block();
            then_blocks.resize(self.blocks.len(), false);
            then_blocks[then_blk] = true;

            let orig_term = self.blocks[b].term.take();
            let suffix: Vec<u32> = self.blocks[b].body.drain(start..).skip(k).collect();
            self.blocks[b].body.extend(pre_insts);
            self.blocks[b].term = Some(Term::CondBr(cond, then_blk, join_blk));
            if let V::Inst(ci) = cond {
                total_uses[ci as usize] += 1;
            }

            self.blocks[then_blk].body = then_insts;
            self.blocks[then_blk].term = Some(Term::Br(join_blk));

            for idx in 0..k {
                if !in_phi[idx] {
                    continue;
                }
                let s = slice[idx];
                let live_out = used_outside[idx]
                    || users_in_slice[idx].iter().any(|&u| !in_then[u] && !in_phi[u]);
                if !live_out {
                    continue;
                }
                let ty = self.insts[s as usize].ty;
                let Op::Select(_, _, f) = self.insts[s as usize].op else {
                    continue;
                };
                let t = t_of[&s];
                let phi = self.phi(join_blk, ty);
                self.set_phi(phi, vec![(t, then_blk), (f, b)]);
                total_uses.resize(self.insts.len(), 0);
                phi_repl.resize(self.insts.len(), None);
                if let V::Inst(ti) = t {
                    total_uses[ti as usize] += 1;
                }
                if let V::Inst(fi) = f {
                    total_uses[fi as usize] += 1;
                }
                phi_repl[s as usize] = Some(phi);
            }

            self.blocks[join_blk].body = post_insts;
            self.blocks[join_blk].body.extend(suffix);
            self.blocks[join_blk].term = orig_term;

            if let Some(term) = orig_term {
                let succs = successors(Some(term));
                for (si, &succ) in succs.iter().enumerate() {
                    if succs[..si].contains(&succ) {
                        continue;
                    }
                    self.join_from(succ, b, join_blk);
                }
            }
            for l in &mut self.limited {
                if *l == b {
                    *l = join_blk;
                }
            }

            return true;
        }
        false
    }

    /// Whether instruction `i` is a `rawBufferLoad` from `SLOT_SHIFTS` (`t253, space1`).
    fn is_slot_shifts_raw_load(&self, i: u32) -> bool {
        let call = |v: V, name: &str| -> Option<&[V]> {
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (self.funcs[*f as usize].name == name).then_some(&args[..])
        };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        let name = self.funcs[*f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        if !name.starts_with("rawBufferLoad") {
            return false;
        }
        let check = || -> Option<bool> {
            let annotated = call(*args.get(1)?, "dx.op.annotateHandle")?;
            let made = call(*annotated.get(1)?, "dx.op.createHandleFromBinding")?;
            let V::Const(bind) = *made.get(1)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return None;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            Some(
                field(0)? == u64::from(SLOT_SHIFTS)
                    && field(2)? == u64::from(ROOT_CBV_SPACE)
                    && field(3)? == 0,
            )
        };
        check().unwrap_or(false)
    }

    /// If `v` is `bitcast(extractvalue(rawBufferLoad(SLOT_SHIFTS, byte), 0))`,
    /// returns `(ld, ex, bc, byte)`.
    fn slot_shift_chain(&self, v: V) -> Option<(u32, u32, u32, V)> {
        let V::Inst(bc) = v else { return None };
        let Op::Cast(Cast::Bitcast, V::Inst(ex)) = self.insts[bc as usize].op else {
            return None;
        };
        let Op::Extract(V::Inst(ld), 0) = self.insts[ex as usize].op else {
            return None;
        };
        if !self.is_slot_shifts_raw_load(ld) {
            return None;
        }
        let Op::Call(_, ref args) = self.insts[ld as usize].op else {
            return None;
        };
        let byte = *args.get(2)?;
        Some((ld, ex, bc, byte))
    }

    /// Whether `v` is the `in_heap` bit-31 predicate `icmp ne (lshr _, 31), 0`.
    fn is_in_heap_cond(&self, v: V) -> bool {
        let V::Inst(ci) = v else { return false };
        let Op::Cmp(pred::NE, V::Inst(sh), k) = self.insts[ci as usize].op else {
            return false;
        };
        self.int_k(k).is_some_and(|(_, kv)| kv == 0)
            && matches!(self.insts[sh as usize].op, Op::Bin(Bin::LShr, _, s) if self.int_k(s).is_some_and(|(_, sv)| sv == 31))
    }

    /// Whether `v` is a host view shift (`<= CONSTANTS_REACH = 0x7fff_0000`).
    fn is_view_shift_value(&self, v: V) -> bool {
        if self.slot_shift_chain(v).is_some() {
            return true;
        }
        let V::Inst(i) = v else { return false };
        match &self.insts[i as usize].op {
            Op::Select(c, t, f) => {
                self.is_in_heap_cond(*c)
                    && self.slot_shift_chain(*f).is_some()
                    && matches!(t, V::Inst(ti) if matches!(self.insts[*ti as usize].op, Op::Bin(Bin::Shl, _, s) if self.int_k(s).is_some_and(|(_, sv)| sv == 4)))
            }
            Op::Phi(inc) if inc.len() == 2 => {
                let is_shl4 = |x: V| matches!(x, V::Inst(xi) if matches!(self.insts[xi as usize].op, Op::Bin(Bin::Shl, _, s) if self.int_k(s).is_some_and(|(_, sv)| sv == 4)));
                let (a, b) = (inc[0].0, inc[1].0);
                (is_shl4(a) && self.slot_shift_chain(b).is_some())
                    || (is_shl4(b) && self.slot_shift_chain(a).is_some())
            }
            _ => false,
        }
    }

    /// Sound upper bound for an unsigned 32-bit value, additionally using the
    /// host invariant that every view shift (`SLOT_SHIFTS` or `in_heap` offset)
    /// is `<= CONSTANTS_REACH (0x7fff_0000)`.
    fn u32_upper_bound_with_shifts(&self, v: V, depth: u8) -> u32 {
        if let Some((_, k)) = self.int_k(v) {
            return k as u32;
        }
        if self.is_view_shift_value(v) {
            return crate::emit::CONSTANTS_REACH as u32;
        }
        if depth == 0 {
            return u32::MAX;
        }
        let V::Inst(idx) = v else {
            return u32::MAX;
        };
        let d = depth - 1;
        match &self.insts[idx as usize].op {
            Op::Bin(Bin::And, x, y) => self
                .u32_upper_bound_with_shifts(*x, d)
                .min(self.u32_upper_bound_with_shifts(*y, d)),
            Op::Bin(Bin::LShr, x, y) => {
                if let Some((_, s)) = self.int_k(*y)
                    && s < 32
                {
                    self.u32_upper_bound_with_shifts(*x, d) >> (s as u32)
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::Shl, x, y) => {
                if let Some((_, s)) = self.int_k(*y)
                    && s < 32
                {
                    let s = s as u32;
                    let ux = self.u32_upper_bound_with_shifts(*x, d);
                    if ux <= (u32::MAX >> s) {
                        ux << s
                    } else {
                        u32::MAX
                    }
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::Add | Bin::Or, x, y) => self
                .u32_upper_bound_with_shifts(*x, d)
                .checked_add(self.u32_upper_bound_with_shifts(*y, d))
                .unwrap_or(u32::MAX),
            Op::Cast(Cast::ZExt, x) => match self.int_bits(self.type_of(*x)) {
                Some(b) if b > 0 && b < 32 => (1u32 << b) - 1,
                _ => u32::MAX,
            },
            Op::Select(_, t, f) => self
                .u32_upper_bound_with_shifts(*t, d)
                .max(self.u32_upper_bound_with_shifts(*f, d)),
            Op::Call(f, args) => {
                if let Some((a, b)) = self.is_dx_umin(*f, args) {
                    self.u32_upper_bound_with_shifts(a, d)
                        .min(self.u32_upper_bound_with_shifts(b, d))
                } else {
                    u32::MAX
                }
            }
            _ => u32::MAX,
        }
    }

    /// [`SHIFT_OPT`] level 1+: elides `UMin(off, bound)` when `off` is provably
    /// `<= bound` using the `<= CONSTANTS_REACH (0x7fff_0000)` view-shift bound,
    /// letting the host compiler fold constant field offsets into `LDG [base + imm]`.
    fn elide_shift_clamps(&mut self) -> bool {
        let reached = self.reached();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        for (bi, blk) in self.blocks.iter().enumerate() {
            if !reached[bi] {
                continue;
            }
            for &i in &blk.body {
                let Op::Call(f, ref args) = self.insts[i as usize].op else {
                    continue;
                };
                let Some((a, b)) = self.is_dx_umin(f, args) else {
                    continue;
                };
                let replacement = if let Some((_, kb)) = self.int_k(b)
                    && self.u32_upper_bound_with_shifts(a, 5) <= kb as u32
                {
                    Some(a)
                } else if let Some((_, ka)) = self.int_k(a)
                    && self.u32_upper_bound_with_shifts(b, 5) <= ka as u32
                {
                    Some(b)
                } else {
                    None
                };
                if let Some(r) = replacement {
                    repl[i as usize] = Some(r);
                    changed = true;
                }
            }
        }
        if !changed {
            return false;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// [`SHIFT_OPT`] level 2: moves `SLOT_SHIFTS` (`t253`) loads feeding
    /// `Select(in_heap, offset, shift_bits)` into `if (!in_heap) { load }`,
    /// skipping the `t253` VRAM read completely for fed-heap views (bit 31 set).
    fn guard_slot_shifts(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        #[cfg(debug_assertions)]
        let whole = self.check_blocks().is_ok();
        let reached = self.reached();
        let mut total_uses = vec![0u32; self.insts.len()];
        for (bi, blk) in self.blocks.iter().enumerate() {
            if !reached[bi] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(src) = v {
                        total_uses[src as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                total_uses[c as usize] += 1;
            }
        }

        let mut phi_repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any_changed = false;
        let mut b = 0usize;
        while b < self.blocks.len() {
            if self.blocks[b].term.is_none() || self.blocks[b].body.len() < 4 {
                b += 1;
                continue;
            }
            let body = &self.blocks[b].body;
            let mut found = None;
            for (sel_pos, &sel) in body.iter().enumerate() {
                let Op::Select(in_heap, offset, shift_val) = self.insts[sel as usize].op else {
                    continue;
                };
                if !self.is_in_heap_cond(in_heap) {
                    continue;
                }
                let Some((ld, ex, bc, byte)) = self.slot_shift_chain(shift_val) else {
                    continue;
                };
                // Only move when the chain `{ld, ex, bc}` lives in `b` before `sel` and
                // has no uses outside `{ld, ex, bc, sel}`.
                if total_uses[ld as usize] != 1
                    || total_uses[ex as usize] != 1
                    || total_uses[bc as usize] != 1
                {
                    continue;
                }
                let Some(ld_pos) = body[..sel_pos].iter().position(|&x| x == ld) else {
                    continue;
                };
                let Some(ex_pos) = body[..sel_pos].iter().position(|&x| x == ex) else {
                    continue;
                };
                let Some(bc_pos) = body[..sel_pos].iter().position(|&x| x == bc) else {
                    continue;
                };
                // Also pull private `byte = shl(slot, 2)` and `slot = UMin(idx, max)` into `read_blk`.
                let mut move_set = vec![ld_pos, ex_pos, bc_pos];
                if let V::Inst(byte_i) = byte
                    && total_uses[byte_i as usize] == 1
                    && let Some(bp) = body[..ld_pos].iter().position(|&x| x == byte_i)
                {
                    move_set.push(bp);
                    if let Op::Bin(Bin::Shl, V::Inst(slot_i), _) = self.insts[byte_i as usize].op
                        && total_uses[slot_i as usize] == 1
                        && let Some(sp) = body[..bp].iter().position(|&x| x == slot_i)
                    {
                        move_set.push(sp);
                    }
                }
                move_set.sort_unstable();
                found = Some((sel_pos, sel, in_heap, offset, shift_val, move_set));
                break;
            }
            let Some((sel_pos, sel, in_heap, offset, shift_val, move_set)) = found else {
                b += 1;
                continue;
            };

            let read_blk = self.new_block();
            let join_blk = self.new_block();
            let orig_term = self.blocks[b].term.take();
            let orig_body = std::mem::take(&mut self.blocks[b].body);
            let mut pre_body = Vec::with_capacity(sel_pos);
            let mut read_body = Vec::with_capacity(move_set.len());
            let mut post_body = Vec::with_capacity(orig_body.len() - sel_pos - 1);
            let mut mi = 0usize;
            for (pos, inst) in orig_body.into_iter().enumerate() {
                if pos == sel_pos {
                    continue;
                }
                if mi < move_set.len() && move_set[mi] == pos {
                    read_body.push(inst);
                    mi += 1;
                } else if pos < sel_pos {
                    pre_body.push(inst);
                } else {
                    post_body.push(inst);
                }
            }

            self.blocks[b].body = pre_body;
            self.blocks[b].term = Some(Term::CondBr(in_heap, join_blk, read_blk));
            self.blocks[read_blk].body = read_body;
            self.blocks[read_blk].term = Some(Term::Br(join_blk));

            let ty = self.insts[sel as usize].ty;
            let phi = self.phi(join_blk, ty);
            self.set_phi(phi, vec![(offset, b), (shift_val, read_blk)]);
            total_uses.resize(self.insts.len(), 0);
            phi_repl.resize(self.insts.len(), None);
            phi_repl[sel as usize] = Some(phi);

            self.blocks[join_blk].body = post_body;
            self.blocks[join_blk].term = orig_term;
            if let Some(term) = orig_term {
                let succs = successors(Some(term));
                for (si, &succ) in succs.iter().enumerate() {
                    if succs[..si].contains(&succ) {
                        continue;
                    }
                    self.join_from(succ, b, join_blk);
                }
            }
            for l in &mut self.limited {
                if *l == b {
                    *l = join_blk;
                }
            }
            any_changed = true;
            // Continue scanning `join_blk` (appended at end) in subsequent iterations.
            b += 1;
        }

        if any_changed {
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&phi_repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for blk in blocks {
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&phi_repl, v));
                }
            }
        }
        #[cfg(debug_assertions)]
        if any_changed
            && whole
            && let Err(e) = self.check_blocks()
        {
            panic!("SHIFT_OPT: {e}");
        }
        any_changed
    }

    /// The joins of block `to` that took a value from block `from` take it
    /// from block `instead`.
    fn join_from(&mut self, to: usize, from: usize, instead: usize) {
        for k in 0..self.blocks[to].phis.len() {
            let phi = self.blocks[to].phis[k] as usize;
            if let Op::Phi(incoming) = &mut self.insts[phi].op {
                for x in incoming.iter_mut().filter(|x| x.1 == from) {
                    x.1 = instead;
                }
            }
        }
    }

    /// The self-check after a pass that changes the blocks (debug builds):
    /// every reached block ends, each of its joins takes one value per edge
    /// into it, and every value is computed where it is read (above the
    /// reader in its block, or in a block that dominates the reader's; a
    /// join's value at the end of the block its edge leaves).
    #[cfg(any(test, debug_assertions))]
    pub(super) fn check_blocks(&self) -> Result<(), String> {
        let (rpo, preds, idom) = self.analyze();
        let dom = Dominance::new(&idom);
        // Per instruction: its block and place (joins 0, the body from 1).
        let mut at = vec![(usize::MAX, 0usize); self.insts.len()];
        for &b in &rpo {
            for &p in &self.blocks[b].phis {
                at[p as usize] = (b, 0);
            }
            for (k, &i) in self.blocks[b].body.iter().enumerate() {
                at[i as usize] = (b, k + 1);
            }
        }
        let computed = |v: V, b: usize, place: usize| match v {
            V::Inst(d) => {
                let (db, dk) = at[d as usize];
                db != usize::MAX
                    && (if db == b {
                        dk < place
                    } else {
                        dom.dominates(db, b)
                    })
            }
            _ => true,
        };
        for &b in &rpo {
            let blk = &self.blocks[b];
            let mut edges = preds[b].clone();
            edges.sort_unstable();
            for &p in &blk.phis {
                let Op::Phi(incoming) = &self.insts[p as usize].op else {
                    return Err(format!("%{p} among block {b}'s joins is no join"));
                };
                let mut from: Vec<usize> = incoming.iter().map(|x| x.1).collect();
                from.sort_unstable();
                if from != edges {
                    return Err(format!(
                        "join %{p} of block {b} from {from:?}, its edges from {edges:?}"
                    ));
                }
                if let Some(&(v, q)) = incoming.iter().find(|&&(v, q)| !computed(v, q, usize::MAX))
                {
                    return Err(format!(
                        "join %{p} of block {b} takes {v:?} from block {q}, which does not have it"
                    ));
                }
            }
            for (k, &i) in blk.body.iter().enumerate() {
                let mut whole = true;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    whole &= computed(v, b, k + 1)
                });
                if !whole {
                    return Err(format!(
                        "%{i} in block {b} reads a value not computed above it"
                    ));
                }
            }
            match blk.term {
                None => return Err(format!("block {b} without an end")),
                Some(Term::CondBr(c, ..)) if !computed(c, b, usize::MAX) => {
                    return Err(format!(
                        "block {b} branches on a value not computed above it"
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// `select(x == 0.0, 0.0, x * k)` for a float constant `k`: the lowering of
    /// a multiply by a constant where a zero factor gives zero
    /// (`v_mul_legacy_f32`). Returns the select's instruction, the multiply
    /// instruction, the variable factor and the constant's bits; `None` for
    /// anything else. A pair of variable factors answers `(i, mul, x, None)`
    /// with `x` the first.
    fn legacy_mul(&self, i: u32) -> Option<(u32, Option<u32>)> {
        let Op::Select(c, t, f) = &self.insts[i as usize].op else {
            return None;
        };
        if self.float_bits(*t) != Some(0) {
            return None;
        }
        let V::Inst(m) = *f else { return None };
        let Op::Bin(Bin::Mul, x, y) = &self.insts[m as usize].op else {
            return None;
        };
        let floaty = self.type_ids.get(&TypeDef::Float).map(|&t| Ty(t)) == Some(self.insts[m as usize].ty);
        if !floaty {
            return None;
        }
        let zero_test = |c: V| -> Option<V> {
            let V::Inst(ci) = c else { return None };
            match &self.insts[ci as usize].op {
                Op::Cmp(pred::OEQ, a, z) if self.float_bits(*z) == Some(0) => Some(*a),
                _ => None,
            }
        };
        let (kx, ky) = (self.float_bits(*x), self.float_bits(*y));
        match (zero_test(*c), kx, ky) {
            (Some(a), None, Some(k)) if a == *x => Some((m, Some(k))),
            (Some(a), Some(k), None) if a == *y => Some((m, Some(k))),
            (None, None, None) => {
                let V::Inst(ci) = *c else { return None };
                let Op::Bin(Bin::Or, p, q) = &self.insts[ci as usize].op else {
                    return None;
                };
                let (a, b) = (zero_test(*p)?, zero_test(*q)?);
                ((a == *x && b == *y) || (a == *y && b == *x)).then_some((m, None))
            }
            _ => None,
        }
    }

    /// The natural loops of the reached blocks, one per back edge's header
    /// (the back edges to it joined): (header, blocks in the loop). A back
    /// edge is an edge to a block still on the depth-first stack.
    fn natural_loops(&self) -> Vec<(usize, Vec<bool>)> {
        let n = self.blocks.len();
        if n == 0 {
            return Vec::new();
        }
        let mut state = vec![0u8; n]; // 0 new, 1 on the stack, 2 done
        let mut back: Vec<(usize, usize)> = Vec::new(); // (latch, header)
        let mut stack = vec![(0usize, 0usize)];
        state[0] = 1;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match successors(self.blocks[b].term).get(k) {
                Some(&s) => match state[s] {
                    0 => {
                        state[s] = 1;
                        stack.push((s, 0));
                    }
                    1 => back.push((b, s)),
                    _ => {}
                },
                None => {
                    state[b] = 2;
                    stack.pop();
                }
            }
        }
        let mut preds = vec![Vec::new(); n];
        for b in 0..n {
            if state[b] == 2 {
                for &s in successors(self.blocks[b].term).iter() {
                    preds[s].push(b);
                }
            }
        }
        let mut loops: Vec<(usize, Vec<bool>)> = Vec::new();
        for (latch, header) in back {
            let at = match loops.iter().position(|l| l.0 == header) {
                Some(at) => at,
                None => {
                    let mut body = vec![false; n];
                    body[header] = true;
                    loops.push((header, body));
                    loops.len() - 1
                }
            };
            let body = &mut loops[at].1;
            let mut work = vec![latch];
            while let Some(b) = work.pop() {
                if !body[b] {
                    body[b] = true;
                    work.extend(preds[b].iter().copied());
                }
            }
        }
        loops
    }

    /// [`ADDR_FUSE`]: `UMin(select(ult(a + s, s), a, a + s), K)` where `s` is a
    /// host view shift (`<= CONSTANTS_REACH`) and every use of the select is
    /// such a clamp to one `K <= 0x7fff_ffc0` becomes `UMin(UMin(a, K) + s, K)`:
    /// the same value for every `a` (`a >= K` gives `K` both ways: the sum
    /// is at least `K`, wrapped or not; `a < K` cannot wrap, as `K + s < 2^32`),
    /// without the compare and the select (the sum the select kept stays
    /// only where something else reads it). Returns whether anything changed.
    fn fuse_address_wrap(&mut self) -> bool {
        let reached = self.reached();
        // Candidate selects: instruction -> (offset, shift).
        let mut cands: FxMap<u32, (V, V)> = FxMap::default();
        for (bi, blk) in self.blocks.iter().enumerate() {
            if !reached[bi] {
                continue;
            }
            for &i in &blk.body {
                let Op::Select(c, t, f) = &self.insts[i as usize].op else { continue };
                let (V::Inst(ci), V::Inst(si)) = (*c, *f) else { continue };
                let Op::Cmp(pred::IULT, s, b) = &self.insts[ci as usize].op else { continue };
                if s != f || self.int_bits(self.insts[i as usize].ty) != Some(32) {
                    continue;
                }
                let Op::Bin(Bin::Add, x, y) = &self.insts[si as usize].op else { continue };
                if !((x == t && y == b) || (y == t && x == b)) || !self.is_view_shift_value(*b) {
                    continue;
                }
                cands.insert(i, (*t, *b));
            }
        }
        if cands.is_empty() {
            return false;
        }
        // Every use must be a UMin with one constant K.
        let mut bound: FxMap<u32, Option<(u32, V, V, u32)>> = FxMap::default(); // select -> (K, func const, K const, func)
        let mut bad: std::collections::HashSet<u32> = std::collections::HashSet::new();
        for (bi, blk) in self.blocks.iter().enumerate() {
            if !reached[bi] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                let op = &self.insts[i as usize].op;
                let umin = if let Op::Call(f, args) = op { self.is_dx_umin(*f, args).map(|(a, b)| (*f, args[0], a, b)) } else { None };
                for_each_operand(op, |v| {
                    let V::Inst(u) = v else { return };
                    if !cands.contains_key(&u) {
                        return;
                    }
                    let Some((f, k40, a, b)) = umin else {
                        bad.insert(u);
                        return;
                    };
                    let (sel, k) = if a == V::Inst(u) { (a, b) } else { (b, a) };
                    let _ = sel;
                    let Some((_, kv)) = self.int_k(k) else {
                        bad.insert(u);
                        return;
                    };
                    let kv = kv as u32;
                    if kv > 0x7fff_ffc0 || (a == V::Inst(u) && b == V::Inst(u)) {
                        bad.insert(u);
                        return;
                    }
                    match bound.get(&u) {
                        None => {
                            bound.insert(u, Some((kv, k40, k, f)));
                        }
                        Some(Some((k0, ..))) if *k0 == kv => {}
                        _ => {
                            bad.insert(u);
                        }
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term
                && cands.contains_key(&c)
            {
                bad.insert(c);
            }
        }
        let mut order: Vec<u32> = cands.keys().copied().filter(|i| !bad.contains(i)).collect();
        order.sort_unstable();
        let mut changed = false;
        for sel in order {
            let Some(Some((_, k40, kc, f))) = bound.get(&sel).copied() else { continue };
            let (a, s) = cands[&sel];
            // The block and place of the select.
            let Some((bi, pos)) = self.blocks.iter().enumerate().find_map(|(bi, blk)| blk.body.iter().position(|&x| x == sel).map(|p| (bi, p))) else {
                continue;
            };
            let ty = self.insts[sel as usize].ty;
            let clamp = self.insts.len() as u32;
            self.insts.push(Inst { ty, op: Op::Call(f, vec![k40, a, kc]) });
            self.blocks[bi].body.insert(pos, clamp);
            self.insts[sel as usize].op = Op::Bin(Bin::Add, V::Inst(clamp), s);
            changed = true;
        }
        changed
    }

    /// [`LEGACY_MUL`]: a multiply where a zero factor gives zero,
    /// `select(x == 0.0, 0.0, x * k)`, for a constant `k` of magnitude at
    /// least 1 (finite) is `x * k + 0.0`: a nonzero `x` keeps its product
    /// (which cannot underflow to zero: `|x * k| >= |x|`, and adding `+0.0` to a
    /// nonzero value is exact), and a zero of either sign gives `+0.0`
    /// either way. A square, `select(x == 0.0, 0.0, x * x)`, is `x * x`
    /// (a zero's square is `+0.0`). One instruction less each. Returns whether
    /// anything changed.
    fn plain_legacy_mul(&mut self) -> bool {
        let reached = self.reached();
        let mut work: Vec<(u32, u32, Option<u32>)> = Vec::new();
        for (bi, blk) in self.blocks.iter().enumerate() {
            if !reached[bi] {
                continue;
            }
            for &i in &blk.body {
                if let Some((m, k)) = self.legacy_mul(i) {
                    let ok = match k {
                        Some(k) => (127..=254).contains(&(k >> 23 & 0xff)),
                        None => false,
                    };
                    if ok {
                        work.push((i, m, k));
                    }
                }
                if let Some(m) = self.legacy_square(i) {
                    work.push((i, m, None));
                }
            }
        }
        let mut changed = false;
        for (i, m, k) in work {
            if k.is_some() {
                let zero = self.f32(0);
                self.insts[i as usize].op = Op::Bin(Bin::Add, V::Inst(m), zero);
            } else {
                let op = self.insts[m as usize].op.clone();
                self.insts[i as usize].op = op;
            }
            changed = true;
        }
        changed
    }

    /// `select(x == 0.0, 0.0, x * x)`: the multiply.
    fn legacy_square(&self, i: u32) -> Option<u32> {
        let Op::Select(c, t, f) = &self.insts[i as usize].op else { return None };
        if self.float_bits(*t) != Some(0) {
            return None;
        }
        let (V::Inst(ci), V::Inst(m)) = (*c, *f) else { return None };
        let Op::Bin(Bin::Mul, x, y) = &self.insts[m as usize].op else { return None };
        let Op::Cmp(pred::OEQ, a, z) = &self.insts[ci as usize].op else { return None };
        let floaty = self.type_ids.get(&TypeDef::Float).map(|&t| Ty(t)) == Some(self.insts[m as usize].ty);
        (floaty && x == y && a == x && self.float_bits(*z) == Some(0)).then_some(m)
    }

    /// [`LICM`]: what a loop computes from values it does not change (no
    /// effect, no lanes: arithmetic, handles, inputs, constant buffers, and
    /// reads of what the program cannot change, [`Self::fixed_read`]) is computed once
    /// before the loop, in the block the one edge
    /// into the loop's header comes from (a new block on that edge if the
    /// block branches elsewhere too). Loops whose header has several edges
    /// from outside are left. Innermost loops first. Returns whether
    /// anything changed.
    fn hoist_loop_invariants(&mut self, effects: &[Effect]) -> bool {
        let mut done: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut changed = false;
        // Reads of what the program cannot change ([`FIXED`]'s) move too: the descriptor
        // chain of a view starts from a read of the host's tables.
        let every = !self.stores_to_buffers();
        loop {
            let mut loops = self.natural_loops();
            loops.sort_by_key(|l| l.1.iter().filter(|&&b| b).count());
            let Some((header, body)) = loops.into_iter().find(|l| !done.contains(&l.0)) else {
                return changed;
            };
            done.insert(header);
            let n = self.blocks.len();
            let reached = self.reached();
            // Edges into the header from outside the loop.
            let mut outside: Vec<usize> = Vec::new();
            for b in 0..n {
                if reached[b] && !body[b] && successors(self.blocks[b].term).iter().any(|&s| s == header) {
                    outside.push(b);
                }
            }
            if outside.is_empty()
                || header == 0
                || outside.iter().any(|&b| matches!(self.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == header && f == header))
            {
                continue;
            }
            let pre = outside[0];
            let mut home = vec![usize::MAX; self.insts.len()];
            for (b, blk) in self.blocks.iter().enumerate() {
                for &i in blk.phis.iter().chain(&blk.body) {
                    home[i as usize] = b;
                }
            }
            let mut inv = vec![false; self.insts.len()];
            let mut moved: Vec<u32> = Vec::new();
            let mut again = true;
            while again {
                again = false;
                for b in 0..n {
                    if !body[b] || !reached[b] {
                        continue;
                    }
                    for &i in &self.blocks[b].body {
                        if inv[i as usize] {
                            continue;
                        }
                        let inst = &self.insts[i as usize];
                        let movable = match &inst.op {
                            Op::Bin(op, _, d) => {
                                !(matches!(op, Bin::UDiv | Bin::SDiv | Bin::URem)
                                    && self.int_bits(inst.ty).is_some()
                                    && !self.int_k(*d).is_some_and(|(_, k)| k != 0))
                            }
                            Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
                            Op::Call(f, _) => {
                                effects[*f as usize] == Effect::Pure
                                    || (effects[*f as usize] == Effect::Reads && self.fixed_read(i, every))
                            }
                            _ => false,
                        };
                        if !movable {
                            continue;
                        }
                        let mut free = true;
                        for_each_operand(&inst.op, |v| {
                            if let V::Inst(k) = v {
                                let h = home[k as usize];
                                if h != usize::MAX && body[h] && !inv[k as usize] {
                                    free = false;
                                }
                            }
                        });
                        if free {
                            inv[i as usize] = true;
                            moved.push(i);
                            again = true;
                        }
                    }
                }
            }
            if moved.is_empty() {
                continue;
            }
            // The block to put them in.
            let target = if outside.len() == 1 && matches!(self.blocks[pre].term, Some(Term::Br(h)) if h == header) {
                pre
            } else {
                // A block of their own on the edges into the loop; the header's joins take
                // what the edges brought from it (a join of those, where they differ).
                let q = self.blocks.len();
                self.blocks.push(Block { phis: Vec::new(), body: Vec::new(), term: Some(Term::Br(header)) });
                for &o in &outside {
                    self.blocks[o].term = match self.blocks[o].term {
                        Some(Term::Br(_)) => Some(Term::Br(q)),
                        Some(Term::CondBr(c, t, f)) => {
                            Some(Term::CondBr(c, if t == header { q } else { t }, if f == header { q } else { f }))
                        }
                        t => t,
                    };
                }
                for k in 0..self.blocks[header].phis.len() {
                    let p = self.blocks[header].phis[k] as usize;
                    let Op::Phi(inc) = &self.insts[p].op else { continue };
                    let (outs, mut ins): (Vec<(V, usize)>, Vec<(V, usize)>) =
                        inc.iter().copied().partition(|e| outside.contains(&e.1));
                    let Some(&(first, _)) = outs.first() else { continue };
                    let ty = self.insts[p].ty;
                    let one = if outs.iter().all(|e| e.0 == first) {
                        first
                    } else {
                        let idx = self.insts.len() as u32;
                        self.insts.push(Inst { ty, op: Op::Phi(outs) });
                        self.blocks[q].phis.push(idx);
                        V::Inst(idx)
                    };
                    ins.push((one, q));
                    self.insts[p].op = Op::Phi(ins);
                }
                q
            };
            let gone: std::collections::HashSet<u32> = moved.iter().copied().collect();
            for b in 0..n {
                if body[b] {
                    self.blocks[b].body.retain(|i| !gone.contains(i));
                }
            }
            self.blocks[target].body.extend(moved);
            changed = true;
        }
    }

    /// What the finished module holds, as `name=count` words (reached
    /// blocks only): instructions by kind, calls by `dx.op` name. For
    /// `larp corpus run --stats`; nothing in the output depends on it.
    pub(crate) fn stats(&self) -> String {
        let reached = self.reached();
        let mut counts: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
        let mut add = |k: &str| *counts.entry(k.to_owned()).or_default() += 1;
        for blk in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]).map(|(_, b)| b) {
            add("blocks");
            if let Some(Term::CondBr(..)) = blk.term {
                add("condbr");
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                add("insts");
                match &self.insts[i as usize].op {
                    Op::Bin(..) => add("bin"),
                    Op::Cast(Cast::Bitcast, _) => add("bitcast"),
                    Op::Cast(..) => add("cast"),
                    Op::Cmp(p, ..) => add(if *p < 32 { "fcmp" } else { "icmp" }),
                    Op::Select(..) => add("select"),
                    Op::Extract(..) => add("extract"),
                    Op::Phi(_) => add("phi"),
                    Op::Gep(..) => add("gep"),
                    Op::Load(_) => add("load"),
                    Op::Store(..) => add("store"),
                    Op::AtomicRmw(..) | Op::CmpXchg(..) => add("atomic"),
                    Op::Call(f, _) => {
                        add("call");
                        let name = &self.funcs[*f as usize].name;
                        add(&format!("c.{}", name.strip_prefix("dx.op.").unwrap_or(name)));
                    }
                }
            }
        }
        // Instructions that repeat an earlier one's operands in another block
        // (those every path to which had run are gone: `REUSE`), and the
        // clamps `UMin(x, constant)` by constant.
        let effects = self.effects();
        let mut seen = std::collections::HashSet::new();
        for blk in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]).map(|(_, b)| b) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                if let Op::Call(f, args) = &inst.op {
                    let name = self.funcs[*f as usize].name.as_str();
                    if name == "dx.op.binary.i32"
                        && args.first().and_then(|&a| self.int_k(a)).map(|x| x.1) == Some(40)
                        && let Some((_, k)) = args.get(2).and_then(|&a| self.int_k(a))
                    {
                        add(&format!("umin.{k:#x}"));
                    }
                }
                // `select(ult(a + b, b), a, a + b)`: the address sum that
                // falls back to its first term on carry.
                if let Op::Select(c, t, f) = &inst.op
                    && let V::Inst(ci) = *c
                    && let Op::Cmp(pred::IULT, s, b) = &self.insts[ci as usize].op
                    && s == f
                    && let V::Inst(si) = *s
                    && let Op::Bin(Bin::Add, x, y) = &self.insts[si as usize].op
                    && ((x == t && y == b) || (y == t && x == b))
                {
                    add("ovf_select");
                }
                if let Some((_, k)) = self.legacy_mul(i) {
                    add(match k {
                        Some(k) if (127..=254).contains(&(k >> 23 & 0xff)) => "lm.const_ge1",
                        Some(_) => "lm.const_small",
                        None => "lm.pair",
                    });
                }
                let Some(key) = self.key(i) else { continue };
                let class = match &inst.op {
                    Op::Call(f, _) => match effects[*f as usize] {
                        Effect::Pure => {
                            let n = self.funcs[*f as usize].name.as_str();
                            if n.contains("Handle") { "handle" } else { "pure" }
                        }
                        Effect::Reads => "read",
                        _ => continue,
                    },
                    Op::Load(_) => continue,
                    _ => "alu",
                };
                if !seen.insert(key) {
                    add(&format!("dup.{class}"));
                }
            }
        }
        // Loops: instructions inside (the innermost loop each belongs to),
        // and of those the ones whose operands the loop does not change.
        let mut loops = self.natural_loops();
        loops.sort_by_key(|l| l.1.iter().filter(|&&b| b).count());
        let mut home = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &i in blk.phis.iter().chain(&blk.body) {
                home[i as usize] = b;
            }
        }
        for _ in &loops {
            add("loops");
        }
        let mut owner = vec![usize::MAX; self.blocks.len()];
        for (li, (_, body)) in loops.iter().enumerate() {
            for (b, &inb) in body.iter().enumerate() {
                if inb && owner[b] == usize::MAX {
                    owner[b] = li;
                }
            }
        }
        for (li, (_, body)) in loops.iter().enumerate() {
            let mut inv = vec![false; self.insts.len()];
            let mut again = true;
            while again {
                again = false;
                for (b, blk) in self.blocks.iter().enumerate() {
                    if !body[b] || owner[b] != li {
                        continue;
                    }
                    for &i in &blk.body {
                        if inv[i as usize] {
                            continue;
                        }
                        let inst = &self.insts[i as usize];
                        let movable = match &inst.op {
                            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
                            Op::Call(f, _) => matches!(effects[*f as usize], Effect::Pure | Effect::Reads),
                            _ => false,
                        };
                        if !movable {
                            continue;
                        }
                        let mut free = true;
                        for_each_operand(&inst.op, |v| {
                            if let V::Inst(k) = v {
                                let h = home[k as usize];
                                if h != usize::MAX && body[h] && !inv[k as usize] {
                                    free = false;
                                }
                            }
                        });
                        if free {
                            inv[i as usize] = true;
                            again = true;
                        }
                    }
                }
            }
            for (b, blk) in self.blocks.iter().enumerate() {
                if !body[b] || owner[b] != li {
                    continue;
                }
                for &i in &blk.body {
                    add("loop.insts");
                    if inv[i as usize] {
                        match &self.insts[i as usize].op {
                            Op::Call(f, _) if effects[*f as usize] == Effect::Reads => add("loop.inv_read"),
                            Op::Call(f, _) if self.funcs[*f as usize].name.contains("Handle") => add("loop.inv_handle"),
                            _ => add("loop.inv_alu"),
                        }
                    }
                }
            }
        }
        counts.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        // The 64-bit integer type, if the module has one ([`Module::ty`] makes
        // each type once, so a type is it exactly when its number is).
        let i64t = self.type_ids.get(&TypeDef::Int(64)).map(|&t| Ty(t));
        let wide = |ty: Ty| Some(ty) == i64t;
        let halft = self.type_ids.get(&TypeDef::Half).map(|&t| Ty(t));
        let i16t = self.type_ids.get(&TypeDef::Int(16)).map(|&t| Ty(t));
        let is_16 = |ty: Ty| Some(ty) == halft || Some(ty) == i16t;
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        // What a call of each function tells (each name read once).
        #[derive(Clone, Copy, PartialEq)]
        enum Called {
            Other,
            Wave,
            HeapHandle,
            Atomic64,
            TypedLoad,
        }
        let called: Vec<Called> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                if name.starts_with("wave") || name.starts_with("quad") {
                    Called::Wave
                } else if name == "createHandleFromHeap" {
                    Called::HeapHandle
                } else if name.starts_with("atomic") && name.ends_with(".i64") {
                    Called::Atomic64
                } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                    Called::TypedLoad
                } else {
                    Called::Other
                }
            })
            .collect();
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                if i64t.is_some() && !u.int64 {
                    u.int64 |= wide(inst.ty);
                    for_each_operand(&inst.op, |v| u.int64 |= wide(self.type_of(v)));
                }
                if (halft.is_some() || i16t.is_some()) && !u.native_16bit {
                    u.native_16bit |= is_16(inst.ty);
                    for_each_operand(&inst.op, |v| u.native_16bit |= is_16(self.type_of(v)));
                }
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                match called[*f as usize] {
                    Called::Wave => u.wave_ops = true,
                    Called::HeapHandle => match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    },
                    Called::Atomic64 => u.atomic64 = true,
                    Called::TypedLoad => {
                        u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                            |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                        );
                    }
                    Called::Other => {}
                }
            }
        }
        u
    }

    /// A mesh program's writes to the outputs that are not kept leave it, and with them what
    /// only they read (`LARP_MESH_DEPTH_TRIM`, `Shader::trim_outputs`). `vertex` and
    /// `primitive` give, per element of the vertex and primitive signatures, its number among
    /// the kept ones (None: not kept). Returns how many writes left.
    ///
    /// Run after [`Self::optimise`], and nothing but removal: every instruction that stays is
    /// the instruction it was, in its block, in its order (the kept writes name their
    /// element's new number, nothing else changes). So what a kept output is computed from is
    /// the full program's code to the letter: the depth a pipeline writes must not differ by
    /// a bit from the full program's, other passes test for equal depth.
    pub(crate) fn trim_output_stores(
        &mut self,
        vertex: &[Option<u32>],
        primitive: &[Option<u32>],
    ) -> Result<usize, &'static str> {
        let kinds: Vec<u8> = self
            .funcs
            .iter()
            .map(|f| match f.name.strip_prefix("dx.op.") {
                Some(n) if n.starts_with("storeVertexOutput") => 1,
                Some(n) if n.starts_with("storePrimitiveOutput") => 2,
                _ => 0,
            })
            .collect();
        // (instruction, the element's new number) of the kept writes, and the writes that leave
        let mut renumbered: Vec<(u32, u32)> = Vec::new();
        let mut leaving: Vec<u32> = Vec::new();
        for blk in &self.blocks {
            for &i in &blk.body {
                let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
                let map = match kinds[*f as usize] {
                    1 => vertex,
                    2 => primitive,
                    _ => continue,
                };
                // (the opcode, then the element)
                let id = args.get(1).and_then(|&v| self.int_k(v)).ok_or("an output write that names no element")?;
                match map.get(id.1 as usize).ok_or("an output write past the signature")? {
                    Some(new) if u64::from(*new) == id.1 => {}
                    Some(new) => renumbered.push((i, *new)),
                    None => leaving.push(i),
                }
            }
        }
        if leaving.is_empty() && renumbered.is_empty() {
            return Ok(0);
        }
        #[cfg(debug_assertions)]
        let before: Vec<(Vec<u32>, Vec<u32>)> = self.blocks.iter().map(|b| (b.phis.clone(), b.body.clone())).collect();
        let mut leaves = vec![false; self.insts.len()];
        for &i in &leaving {
            leaves[i as usize] = true;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| !leaves[i as usize]);
        }
        for (i, new) in renumbered {
            let k = self.i32(new);
            if let Op::Call(_, args) = &mut self.insts[i as usize].op {
                args[1] = k;
            }
        }
        // Dead code only (no folding, no merging, no change of the blocks): see above.
        let effects = self.effects();
        self.drop_dead_insts(&effects);
        self.drop_unused_functions();
        self.drop_unused_tables();
        #[cfg(debug_assertions)]
        for (blk, (phis, body)) in self.blocks.iter().zip(&before) {
            debug_assert!(in_order(&blk.phis, phis) && in_order(&blk.body, body), "a trim that is more than removal");
        }
        Ok(leaving.len())
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        // Every instruction, those that left their block too, whose stale
        // number an earlier pass may have left past the end of `used`:
        // looked up, not indexed (as in `drop_unused_functions`).
        let renumber = |v: V| match v {
            V::Global(g) if used.get(g as usize) == Some(&true) => V::Global(new[g as usize]),
            v => v,
        };
        for inst in &mut self.insts {
            map_operands(&mut inst.op, renumber);
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    pub(super) fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        // (their functions' numbers changed)
        self.dx_ops.clear();
        // Instructions that left their block keep a stale number: nothing
        // reads them again. One left by an earlier pass may name a function
        // past the end of `used` (the list was shorter then): looked up, not
        // indexed, or a second pass over the module panicked here.
        for inst in &mut self.insts {
            if let Op::Call(f, _) = &mut inst.op
                && used.get(*f as usize) == Some(&true)
            {
                *f = new[*f as usize];
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `main` with one block, and a function that reads and one that
    /// writes.
    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit { m, b, reads, writes }
    }

    /// `LARP_MESH_DEPTH_TRIM`: with the texture coordinates' writes gone, the instructions
    /// that only fed them are gone, and the position's are the full program's own, each
    /// where it was and reading what it read. The kept writes name the position's new
    /// number and nothing else of them changes.
    #[test]
    fn trimmed_outputs_take_their_code_and_leave_the_position_as_it_was() {
        let (s, position, others) = crate::emit::shader::sample_mesh();
        let mut m = s.m;
        // (a call by its function's name: the declarations nothing calls any more leave, and
        // those after them are numbered anew)
        let said = |m: &Module, i: u32| match &m.insts[i as usize] {
            Inst { ty, op: Op::Call(f, args) } => format!("{ty:?} {} {args:?}", m.funcs[*f as usize].name),
            inst => format!("{inst:?}"),
        };
        let inst = |v: &V| match v {
            V::Inst(i) => *i,
            v => panic!("{v:?}"),
        };
        let before = m.blocks[0].body.clone();
        let texts: Vec<String> = before.iter().map(|&i| said(&m, i)).collect();
        let stores = |m: &Module| -> Vec<(String, u64, u64, V)> {
            m.blocks[0]
                .body
                .iter()
                .filter_map(|&i| match &m.insts[i as usize].op {
                    Op::Call(f, args) if m.funcs[*f as usize].name.contains("Output.") => Some((
                        m.funcs[*f as usize].name.clone(),
                        m.int_k(args[1]).expect("an element").1,
                        m.int_k(args[3]).expect("a channel").1,
                        args[4],
                    )),
                    _ => None,
                })
                .collect()
        };
        let full_stores = stores(&m);
        assert_eq!(full_stores.len(), 7);
        // Element 0 of each signature leaves; the position becomes element 0.
        assert_eq!(m.trim_output_stores(&[None, Some(0)], &[None]), Ok(3));
        let after = m.blocks[0].body.clone();
        assert!(in_order(&after, &before), "an instruction moved or is new");
        for v in &position {
            assert!(after.contains(&inst(v)), "the position lost {v:?}");
        }
        for v in &others {
            assert!(!after.contains(&inst(v)), "{v:?} fed only what left, and stays");
        }
        // Every instruction that stays is the one it was, but for the element a write names.
        for (&i, text) in before.iter().zip(&texts) {
            if !after.contains(&i) {
                continue;
            }
            let is_store = matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.contains("Output."));
            if !is_store {
                assert_eq!(&said(&m, i), text);
            }
        }
        // The position's writes: the same channels from the same values, in the same order.
        let position_of = |stores: &[(String, u64, u64, V)], id: u64| -> Vec<(u64, V)> {
            stores.iter().filter(|s| s.0.contains("storeVertexOutput") && s.1 == id).map(|s| (s.2, s.3)).collect()
        };
        let kept = stores(&m);
        assert_eq!(kept.len(), 4);
        assert_eq!(position_of(&kept, 0), position_of(&full_stores, 1));
        assert!(!m.funcs.iter().any(|f| f.name.contains("storePrimitiveOutput")), "a declaration nothing calls");
        // Nothing to do: nothing done.
        let body = m.blocks[0].body.clone();
        assert_eq!(m.trim_output_stores(&[Some(0)], &[]), Ok(0));
        assert_eq!(m.blocks[0].body, body);
        // A write past the signature it is told of is refused.
        assert!(m.trim_output_stores(&[], &[]).is_err());
    }

    /// offset and every shift up to `CONSTANTS_REACH`.
    #[test]
    fn fused_address_wrap_is_the_guarded_clamp() {
        const K: u32 = 0x7fff_ffc0;
        let reach = crate::emit::CONSTANTS_REACH as u32;
        let guarded = |a: u32, s: u32| {
            let sum = a.wrapping_add(s);
            (if sum < s { a } else { sum }).min(K)
        };
        let fused = |a: u32, s: u32| a.min(K).wrapping_add(s).min(K);
        let edges = [0u32, 1, 4, 63, 64, K - 1, K, K + 1, 0x7fff_ffff, 0x8000_0000, 0x8000_ffff, 0x8001_0000, 0x8001_0001, u32::MAX - 1, u32::MAX];
        let shifts = [0u32, 1, 16, 4096, reach / 2, reach - 1, reach, 0x7ffe_ffff];
        for &a in &edges {
            for &s in &shifts {
                assert_eq!(guarded(a, s), fused(a, s), "a {a:#x} shift {s:#x}");
            }
        }
        let mut x = 0x1234_5678_9abc_def0u64;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let (a, s) = (x as u32, (x >> 32) as u32 % (reach + 1));
            assert_eq!(guarded(a, s), fused(a, s), "a {a:#x} shift {s:#x}");
        }
    }

    /// A loop's invariant arithmetic and handles move to the block before the
    /// loop (a new block on the edge when that block branches elsewhere too);
    /// what depends on the loop's registers, or reads memory, stays.
    #[test]
    fn licm_hoists_what_the_loop_does_not_change() {
        for guarded in [false, true] {
            let mut k = kit();
            let i32t = k.m.int(32);
            let fty = k.m.func_ty(i32t, vec![i32t, i32t]);
            let pure = k.m.function("dx.op.binary.i32", fty, Some(Attr::ReadNone), false);
            let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
            let p = k.m.call(k.b, pure, vec![k0, k1]);
            let header = k.m.new_block();
            let exit = k.m.new_block();
            if guarded {
                let c = k.m.cmp(k.b, pred::EQ, p, k0);
                k.m.terminate(k.b, Term::CondBr(c, header, exit));
            } else {
                k.m.terminate(k.b, Term::Br(header));
            }
            let iv = k.m.phi(header, i32t);
            let inv = k.m.bin(header, Bin::Add, p, k4);
            let inv2 = k.m.call(header, pure, vec![inv, k1]);
            let read = k.m.call(header, k.reads, vec![inv2, k0]);
            let dep = k.m.bin(header, Bin::Add, iv, inv2);
            let next = k.m.bin(header, Bin::Add, iv, k1);
            let again = k.m.cmp(header, pred::IULT, next, k4);
            k.m.call(header, k.writes, vec![dep, read]);
            k.m.terminate(header, Term::CondBr(again, header, exit));
            let pre = if guarded { k.m.blocks.len() } else { k.b };
            k.m.set_phi(iv, vec![(k0, if guarded { pre } else { k.b }), (next, header)]);
            k.m.terminate(exit, Term::Ret);
            let (V::Inst(inv), V::Inst(inv2), V::Inst(read), V::Inst(dep)) = (inv, inv2, read, dep) else { unreachable!() };
            if guarded {
                // The phi names the block before the loop: the entry; the hoisting must rename it.
                if let Op::Phi(inc) = &mut k.m.insts[match iv { V::Inst(i) => i as usize, _ => unreachable!() }].op {
                    inc[0].1 = k.b;
                }
            }
            let effects = k.m.effects();
            assert!(k.m.hoist_loop_invariants(&effects));
            let home = |i: u32| k.m.blocks.iter().position(|b| b.body.contains(&i)).unwrap();
            assert_ne!(home(inv), header);
            assert_ne!(home(inv2), header);
            assert_eq!(home(read), header);
            assert_eq!(home(dep), header);
            if guarded {
                assert_eq!(k.m.blocks.len(), 4, "a block on the edge");
                assert_eq!(home(inv), 3);
                let Op::Phi(inc) = &k.m.insts[match iv { V::Inst(i) => i as usize, _ => unreachable!() }].op else { unreachable!() };
                assert!(inc.iter().any(|e| e.1 == 3 && e.0 == k0) && inc.iter().all(|e| e.1 != k.b));
            } else {
                assert_eq!(home(inv), k.b);
            }
            k.m.write().expect("a whole module");
        }
    }

    /// `select(x == 0.0, 0.0, x * k)` for `|k| >= 1`, and for a square, lose the test.
    #[test]
    fn plain_legacy_multiplies() {
        let mut k = kit();
        let f32t = k.m.float();
        let i32t = k.m.int(32);
        let src = k.m.func_ty(f32t, vec![]);
        let get = k.m.function("dx.op.loadInput.f32", src, Some(Attr::ReadNone), false);
        let sink_ty = k.m.func_ty(i32t, vec![f32t]);
        let sink = k.m.function("dx.op.storeOutput.f32", sink_ty, Some(Attr::NoUnwind), false);
        let (zero, two, half) = (k.m.f32(0), k.m.f32(2.0f32.to_bits()), k.m.f32(0.5f32.to_bits()));
        let x = k.m.call(k.b, get, vec![]);
        let mut legacy = |k: &mut Kit, a: V, b: V| {
            let mul = k.m.bin(k.b, Bin::Mul, a, b);
            let c = k.m.cmp(k.b, pred::OEQ, a, zero);
            let sel = k.m.select(k.b, c, zero, mul);
            k.m.call(k.b, sink, vec![sel]);
            (mul, sel)
        };
        let (m_two, s_two) = legacy(&mut k, x, two);
        let (_, s_half) = legacy(&mut k, x, half);
        let (m_sq, s_sq) = legacy(&mut k, x, x);
        k.m.terminate(k.b, Term::Ret);
        let at = |v: V| match v { V::Inst(i) => i as usize, _ => unreachable!() };
        assert!(k.m.plain_legacy_mul());
        assert!(matches!(k.m.insts[at(s_two)].op, Op::Bin(Bin::Add, a, z) if a == m_two && z == zero));
        assert!(matches!(k.m.insts[at(s_half)].op, Op::Select(..)), "a factor below 1 can underflow");
        assert!(matches!(k.m.insts[at(s_sq)].op, Op::Bin(Bin::Mul, a, b) if a == x && b == x));
        let _ = m_sq;
        k.m.optimise(ALL, &Extra::default());
        k.m.write().expect("a whole module");
    }

    /// A call that left its block keeps the function number it had; one an earlier pass left
    /// names a function past the end of the list now. Dropping the unused functions again
    /// leaves it as it is (it panicked on the out-of-range number) and renumbers the live ones.
    #[test]
    fn dropping_functions_again_passes_a_stale_number_out_of_range() {
        let Kit { mut m, b, reads, writes } = kit();
        let one = m.i32(1);
        m.call(b, reads, vec![one, one]);
        let V::Inst(dead) = m.call(b, writes, vec![one, one]) else { unreachable!() };
        m.blocks[b].body.retain(|&i| i != dead);
        if let Op::Call(f, _) = &mut m.insts[dead as usize].op {
            *f = 99;
        }
        m.terminate(b, Term::Ret);
        m.drop_unused_functions();
        assert!(m.funcs.iter().all(|f| f.name != "dx.op.bufferStore.i32"));
        assert!(matches!(m.insts[dead as usize].op, Op::Call(99, _)));
        let live = m.blocks[b].body[0];
        let Op::Call(f, _) = m.insts[live as usize].op else { panic!("the read") };
        assert_eq!(m.funcs[f as usize].name, "dx.op.bufferLoad.i32");
    }

    /// A loop that leaves the program at its iteration limit (`one_loop_exit`) gets one block
    /// both its exit edge and its latch's way into the return lead to, which sends a lane the
    /// limit stopped on to the return and the others to the exit; a loop with two exits keeps
    /// the return.
    #[test]
    fn a_limited_loop_leaves_through_its_own_exit() {
        for exits in [1, 2] {
            let Kit { mut m, b, reads, writes } = kit();
            let i32t = m.int(32);
            let (zero, one) = (m.i32(0), m.i32(1));
            let (head, latch, exit, abort) = (m.new_block(), m.new_block(), m.new_block(), m.new_block());
            m.terminate(b, Term::Br(head));
            let count = m.phi(head, i32t);
            let value = m.call(head, reads, vec![count, one]);
            let done = m.cmp(head, pred::IULT, value, one);
            m.terminate(head, Term::CondBr(done, exit, latch));
            let next = m.bin(latch, Bin::Add, count, one);
            let limit = m.i32(4096);
            let ok = m.cmp(latch, pred::IULT, next, limit);
            let other = if exits == 2 {
                // A second way out, from the latch's own block.
                let (side, more) = (m.new_block(), m.new_block());
                let far = m.cmp(latch, pred::IULT, value, zero);
                m.terminate(latch, Term::CondBr(far, side, more));
                m.terminate(side, Term::Ret);
                more
            } else {
                latch
            };
            m.terminate(other, Term::CondBr(ok, head, abort));
            m.limited_latch(other);
            m.set_phi(count, vec![(zero, b), (next, other)]);
            let joined = m.phi(exit, i32t);
            m.set_phi(joined, vec![(value, head)]);
            m.call(exit, writes, vec![joined, one]);
            m.terminate(exit, Term::Ret);
            m.terminate(abort, Term::Ret);
            let V::Inst(j) = joined else { unreachable!() };
            if exits == 1 {
                assert_eq!(m.one_loop_exit(), 1);
                let Some(Term::CondBr(_, h, meet)) = m.blocks[latch].term else { panic!("the latch") };
                assert_eq!(h, head);
                assert!(matches!(m.blocks[head].term, Some(Term::CondBr(_, t, f)) if t == meet && f == latch));
                assert!(matches!(m.blocks[meet].term, Some(Term::CondBr(_, t, f)) if t == abort && f == exit));
                let &[stopped] = &m.blocks[meet].phis[..] else { panic!("one join") };
                assert!(matches!(&m.insts[stopped as usize].op, Op::Phi(incoming)
                    if incoming.iter().map(|&(_, b)| b).collect::<Vec<_>>() == [head, latch]));
                assert!(matches!(&m.insts[j as usize].op, Op::Phi(incoming) if incoming[..] == [(value, meet)]));
            } else {
                assert_eq!(m.one_loop_exit(), 0);
                assert!(matches!(m.blocks[other].term, Some(Term::CondBr(_, _, x)) if x == abort));
                assert!(matches!(&m.insts[j as usize].op, Op::Phi(incoming) if incoming.len() == 1));
            }
            m.write().expect("a module the test made whole");
        }
    }

    /// `k.b` branches on a read to `fwd` (empty, on to `join`) and to
    /// `other` (a read, on to `join`); `join` joins the two reads and
    /// writes the join. Returns `fwd`, `other`, `join`, the join and the
    /// first read.
    fn forwarded(k: &mut Kit) -> (usize, usize, usize, V, V) {
        let m = &mut k.m;
        let i32t = m.int(32);
        let one = m.i32(1);
        let (fwd, other, join) = (m.new_block(), m.new_block(), m.new_block());
        let x = m.call(k.b, k.reads, vec![one, one]);
        let c = m.cmp(k.b, pred::EQ, x, one);
        m.terminate(k.b, Term::CondBr(c, fwd, other));
        m.terminate(fwd, Term::Br(join));
        let y = m.call(other, k.reads, vec![x, one]);
        m.terminate(other, Term::Br(join));
        let phi = m.phi(join, i32t);
        m.set_phi(phi, vec![(x, fwd), (y, other)]);
        m.call(join, k.writes, vec![phi, one]);
        m.terminate(join, Term::Ret);
        (fwd, other, join, phi, x)
    }

    /// The blocks the incoming values of join `phi` come from.
    fn joined_from(m: &Module, phi: V) -> Vec<usize> {
        let V::Inst(p) = phi else { panic!("a join") };
        let Op::Phi(incoming) = &m.insts[p as usize].op else {
            panic!("a join")
        };
        incoming.iter().map(|x| x.1).collect()
    }

    /// [`EDGE_BLOCKS`] (through `optimise`): the empty block between the
    /// branch and the join goes, and the join takes its value from the
    /// branching block; without the bit, the module keeps it.
    #[test]
    fn an_empty_forwarder_goes() {
        for extra in [
            Extra::default(),
            Extra {
                passes: EDGE_BLOCKS,
                edge_level: 1,
                guard_level: 0,
                shift_level: 0,
            },
        ] {
            let mut k = kit();
            let (fwd, other, join, phi, _) = forwarded(&mut k);
            let b = k.b;
            let m = &mut k.m;
            m.optimise(MODULE, &extra);
            if extra.passes == 0 {
                assert!(
                    matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == fwd && f == other)
                );
                assert!(m.reached()[fwd]);
                assert_eq!(joined_from(m, phi), [fwd, other]);
            } else {
                assert!(
                    matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == join && f == other)
                );
                assert!(!m.reached()[fwd]);
                assert_eq!(joined_from(m, phi), [b, other]);
            }
            m.check_blocks().expect("a whole module");
            m.write().expect("a whole module");
        }
    }

    /// A forwarder to a forwarder: both go, the second once the first has.
    #[test]
    fn forwarders_in_a_row_go() {
        let mut k = kit();
        let (fwd, other, join, phi, _) = forwarded(&mut k);
        let b = k.b;
        let m = &mut k.m;
        let first = m.new_block();
        m.terminate(first, Term::Br(fwd));
        let Some(Term::CondBr(c, _, f)) = m.blocks[b].term else {
            unreachable!()
        };
        m.terminate(b, Term::CondBr(c, first, f));
        assert!(m.drop_forwarders(false));
        assert!(matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == join && f == other));
        let reached = m.reached();
        assert!(!reached[first] && !reached[fwd]);
        assert_eq!(joined_from(m, phi), [b, other]);
        m.check_blocks().expect("a whole module");
    }

    /// The blocks that stay: one whose branch's other side is the join
    /// too, one with an instruction, one with a join, a loop's preheader,
    /// a block that leaves a loop, a limited latch, one with two ways in,
    /// one after a block that leads only to it (at level 1).
    #[test]
    fn a_forwarder_that_is_more_stays() {
        let cases = [
            "other side",
            "instruction",
            "join",
            "preheader",
            "loop exit",
            "limited",
            "two ways in",
            "straight",
        ];
        for case in cases {
            let mut k = kit();
            let (fwd, other, join, phi, x) = forwarded(&mut k);
            let b = k.b;
            let m = &mut k.m;
            let i32t = m.int(32);
            let one = m.i32(1);
            let Some(Term::CondBr(c, _, _)) = m.blocks[b].term else {
                unreachable!()
            };
            match case {
                "other side" => {
                    m.terminate(b, Term::CondBr(c, fwd, join));
                    m.set_phi(phi, vec![(x, fwd), (one, b)]);
                }
                "instruction" => {
                    m.call(fwd, k.writes, vec![x, one]);
                }
                "join" => {
                    let j = m.phi(fwd, i32t);
                    m.set_phi(j, vec![(x, b)]);
                    let y = joined_from_value(m, phi, 1);
                    m.set_phi(phi, vec![(j, fwd), (y, other)]);
                }
                "preheader" => {
                    // `join` heads a loop of one block.
                    let V::Inst(p) = phi else { unreachable!() };
                    let next = m.bin(join, Bin::Add, phi, one);
                    let again = m.cmp(join, pred::IULT, next, one);
                    let out = m.new_block();
                    m.terminate(join, Term::CondBr(again, join, out));
                    m.terminate(out, Term::Ret);
                    let Op::Phi(incoming) = &mut m.insts[p as usize].op else {
                        unreachable!()
                    };
                    incoming.push((next, join));
                }
                "loop exit" => {
                    // A loop of `head` and its latch `other`, left by `fwd`.
                    let head = m.new_block();
                    m.terminate(b, Term::Br(head));
                    m.terminate(head, Term::CondBr(c, fwd, other));
                    m.terminate(other, Term::Br(head));
                    m.set_phi(phi, vec![(x, fwd)]);
                }
                "limited" => m.limited_latch(fwd),
                "two ways in" => {
                    let y = joined_from_value(m, phi, 1);
                    let d = m.cmp(other, pred::EQ, y, one);
                    m.terminate(other, Term::CondBr(d, fwd, join));
                    m.set_phi(phi, vec![(x, fwd), (y, other)]);
                }
                _ => {
                    m.terminate(b, Term::Br(fwd));
                    m.set_phi(phi, vec![(x, fwd)]);
                }
            }
            m.check_blocks()
                .unwrap_or_else(|e| panic!("{case}: the test's module: {e}"));
            let ends = |m: &Module| {
                format!("{:?}", m.blocks.iter().map(|b| b.term).collect::<Vec<_>>())
            };
            let before = ends(m);
            assert!(!m.drop_forwarders(false), "{case}");
            assert_eq!(ends(m), before, "{case}");
            assert!(m.reached()[fwd], "{case}");
        }
    }

    /// Incoming value `n` of join `phi`.
    fn joined_from_value(m: &Module, phi: V, n: usize) -> V {
        let V::Inst(p) = phi else { panic!("a join") };
        let Op::Phi(incoming) = &m.insts[p as usize].op else {
            panic!("a join")
        };
        incoming[n].0
    }

    /// Level 2: a block whose one way in is from a block that leads only to
    /// it becomes that block's end, its join of one value gives the value,
    /// and the joins after it take their values from that block.
    #[test]
    fn a_block_after_one_that_leads_only_to_it_joins_it() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let i32t = m.int(32);
        let one = m.i32(1);
        let (mid, end) = (m.new_block(), m.new_block());
        let x = m.call(b, reads, vec![one, one]);
        m.terminate(b, Term::Br(mid));
        let j = m.phi(mid, i32t);
        m.set_phi(j, vec![(x, b)]);
        let y = m.call(mid, reads, vec![j, one]);
        m.terminate(mid, Term::Br(end));
        let e = m.phi(end, i32t);
        m.set_phi(e, vec![(y, mid)]);
        let w = m.call(end, writes, vec![e, one]);
        m.terminate(end, Term::Ret);
        assert!(!m.drop_forwarders(false));
        assert!(m.drop_forwarders(true));
        assert!(matches!(m.blocks[b].term, Some(Term::Ret)));
        let reached = m.reached();
        assert!(!reached[mid] && !reached[end]);
        let (V::Inst(x), V::Inst(y), V::Inst(w)) = (x, y, w) else {
            unreachable!()
        };
        assert_eq!(m.blocks[b].body, [x, y, w]);
        assert!(
            matches!(&m.insts[y as usize].op, Op::Call(_, args) if args[..] == [V::Inst(x), one])
        );
        assert!(
            matches!(&m.insts[w as usize].op, Op::Call(_, args) if args[..] == [V::Inst(y), one])
        );
        m.check_blocks().expect("a whole module");
        m.write().expect("a whole module");
    }

    /// Level 2 through `optimise`, after level 1: the branch's empty side
    /// goes, and the join, whose one way in is then the other side's,
    /// is not merged (it has two).
    #[test]
    fn level_two_keeps_the_joins() {
        let mut k = kit();
        let (_, other, join, phi, _) = forwarded(&mut k);
        let b = k.b;
        let m = &mut k.m;
        m.optimise(
            MODULE,
            &Extra {
                passes: EDGE_BLOCKS,
                edge_level: 2,
                guard_level: 0,
                shift_level: 0,
            },
        );
        assert!(matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == join && f == other));
        assert_eq!(joined_from(m, phi), [b, other]);
        m.check_blocks().expect("a whole module");
        m.write().expect("a whole module");
    }

    /// Both sides of a branch empty and on to one join: the first walked
    /// (the false side, in reverse postorder) goes; the other stays, as the
    /// branch's other side is then the join.
    #[test]
    fn of_two_forwarders_to_one_join_the_first_goes() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (i32t, one) = (m.int(32), m.i32(1));
        let (yes, no, join) = (m.new_block(), m.new_block(), m.new_block());
        let x = m.call(b, reads, vec![one, one]);
        let c = m.cmp(b, pred::EQ, x, one);
        m.terminate(b, Term::CondBr(c, yes, no));
        m.terminate(yes, Term::Br(join));
        m.terminate(no, Term::Br(join));
        let phi = m.phi(join, i32t);
        m.set_phi(phi, vec![(x, yes), (one, no)]);
        m.call(join, writes, vec![phi, one]);
        m.terminate(join, Term::Ret);
        assert!(m.drop_forwarders(false));
        assert!(matches!(m.blocks[b].term, Some(Term::CondBr(_, t, f)) if t == yes && f == join));
        let reached = m.reached();
        assert!(reached[yes] && !reached[no]);
        assert_eq!(joined_from(&m, phi), [yes, b]);
        m.check_blocks().expect("a whole module");
        m.write().expect("a whole module");
    }

    /// Level 2: a latch whose one way in is from its header, which leads
    /// only to it, becomes the header's end: the loop is one block, its
    /// join takes the value from it, and a limited latch is that block.
    #[test]
    fn a_latch_after_its_header_joins_it() {
        for limited in [false, true] {
            let Kit {
                mut m,
                b,
                reads,
                writes,
            } = kit();
            let (i32t, zero, one) = (m.int(32), m.i32(0), m.i32(1));
            let (head, latch, exit) = (m.new_block(), m.new_block(), m.new_block());
            m.terminate(b, Term::Br(head));
            let count = m.phi(head, i32t);
            let value = m.call(head, reads, vec![count, one]);
            m.terminate(head, Term::Br(latch));
            let next = m.bin(latch, Bin::Add, count, value);
            let limit = m.i32(4096);
            let again = m.cmp(latch, pred::IULT, next, limit);
            m.terminate(latch, Term::CondBr(again, head, exit));
            m.set_phi(count, vec![(zero, b), (next, latch)]);
            m.call(exit, writes, vec![next, one]);
            m.terminate(exit, Term::Ret);
            if limited {
                m.limited_latch(latch);
            }
            m.check_blocks().expect("the test's module");
            assert!(!m.drop_forwarders(false), "limited {limited}");
            assert!(m.drop_forwarders(true), "limited {limited}");
            assert!(
                matches!(m.blocks[head].term, Some(Term::CondBr(c, t, f)) if c == again && t == head && f == exit)
            );
            assert!(!m.reached()[latch]);
            assert_eq!(joined_from(&m, count), [b, head]);
            let (V::Inst(v), V::Inst(n), V::Inst(a)) = (value, next, again) else {
                unreachable!()
            };
            assert_eq!(m.blocks[head].body, [v, n, a]);
            assert_eq!(m.limited, if limited { vec![head] } else { vec![] });
            m.check_blocks().expect("a whole module");
            m.write().expect("a whole module");
        }
    }

    /// Level 2: the value of a merged block's join of one value replaces
    /// the join in the branch that block ended with, and in every reader.
    #[test]
    fn a_branch_on_a_merged_join_branches_on_its_value() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (i1, i32t, one) = (m.int(1), m.int(32), m.i32(1));
        let (mid, yes, no) = (m.new_block(), m.new_block(), m.new_block());
        let x = m.call(b, reads, vec![one, one]);
        let c = m.cmp(b, pred::EQ, x, one);
        m.terminate(b, Term::Br(mid));
        let j = m.phi(mid, i1);
        m.set_phi(j, vec![(c, b)]);
        m.terminate(mid, Term::CondBr(j, yes, no));
        let wide = m.cast(yes, Cast::ZExt, j, i32t);
        m.call(yes, writes, vec![wide, one]);
        m.terminate(yes, Term::Ret);
        m.terminate(no, Term::Ret);
        assert!(m.drop_forwarders(true));
        assert!(
            matches!(m.blocks[b].term, Some(Term::CondBr(d, t, f)) if d == c && t == yes && f == no)
        );
        let V::Inst(w) = wide else { unreachable!() };
        assert!(matches!(m.insts[w as usize].op, Op::Cast(Cast::ZExt, v) if v == c));
        m.check_blocks().expect("a whole module");
        m.write().expect("a whole module");
    }

    /// Level 2 leaves a block whose join's one value is the join itself,
    /// or whose two joins are each other's value (a module that is not
    /// whole: replacing them looped for ever), and goes on with the blocks
    /// after it.
    #[test]
    fn a_join_that_is_its_own_value_stays() {
        for case in ["itself", "each other"] {
            let Kit {
                mut m,
                b,
                reads,
                writes,
            } = kit();
            let (i32t, one) = (m.int(32), m.i32(1));
            let (mid, end) = (m.new_block(), m.new_block());
            m.terminate(b, Term::Br(mid));
            let j = m.phi(mid, i32t);
            let other = if case == "itself" {
                j
            } else {
                let k = m.phi(mid, i32t);
                m.set_phi(k, vec![(j, b)]);
                k
            };
            m.set_phi(j, vec![(other, b)]);
            let y = m.call(mid, reads, vec![j, one]);
            m.terminate(mid, Term::Br(end));
            let e = m.phi(end, i32t);
            m.set_phi(e, vec![(y, mid)]);
            let w = m.call(end, writes, vec![e, one]);
            m.terminate(end, Term::Ret);
            assert!(m.drop_forwarders(true), "{case}");
            assert!(
                matches!(m.blocks[b].term, Some(Term::Br(t)) if t == mid),
                "{case}"
            );
            assert!(matches!(m.blocks[mid].term, Some(Term::Ret)), "{case}");
            assert!(!m.reached()[end], "{case}");
            assert_eq!(joined_from(&m, j), [b], "{case}");
            assert_eq!(joined_from_value(&m, j, 0), other, "{case}");
            if other != j {
                assert_eq!(joined_from_value(&m, other, 0), j, "{case}");
            }
            let V::Inst(w) = w else { unreachable!() };
            assert!(
                matches!(&m.insts[w as usize].op, Op::Call(_, args) if args[..] == [y, one]),
                "{case}"
            );
        }
    }

    /// [`Keyed`] finds an entry exactly when one of an equal key went in
    /// since it was last emptied, and gives what went in last, as a map by
    /// key does: with every hash alike, with hashes some keys share, and
    /// with spread ones; through growing, reserving (within the slots, and
    /// past them with entries in, which places every entry again) and
    /// emptying.
    #[test]
    fn a_keyed_table_finds_what_a_map_finds() {
        use std::collections::HashMap;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for spread in [0u64, 7, u64::MAX] {
            let hash_of = |key: u64| match spread {
                0 => 0,
                u64::MAX => key.wrapping_mul(0xff51_afd7_ed55_8ccd).rotate_left(29),
                n => key % n,
            };
            let mut table = Keyed::default();
            // per instruction, its key
            let mut keys: Vec<u64> = Vec::new();
            for round in 0..3 {
                table.clear();
                if round == 1 {
                    table.reserve(700);
                }
                let mut map: HashMap<u64, (u32, u32)> = HashMap::new();
                for step in 0..2000 {
                    if round == 2 && step == 1000 {
                        // More room than the slots, with entries in: each is
                        // placed again, and found there.
                        let slots = table.slots.len();
                        table.reserve(slots);
                        assert!(table.slots.len() > slots && !map.is_empty());
                        assert_eq!(table.filled.len(), map.len());
                        for (&key, &value) in &map {
                            let keys = &keys;
                            let e =
                                table.entry(hash_of(key), u32::MAX, 0, |j| keys[j as usize] == key);
                            assert_eq!(e.map(|e| (e.inst, e.block)), Some(value));
                        }
                    }
                    let key = next(600);
                    let inst = keys.len() as u32;
                    keys.push(key);
                    let block = next(10) as usize;
                    let keys = &keys;
                    match table.entry(hash_of(key), inst, block, |j| keys[j as usize] == key) {
                        Some(e) => {
                            assert_eq!(Some((e.inst, e.block)), map.get(&key).copied());
                            if block.is_multiple_of(2) {
                                (e.inst, e.block) = (inst, block as u32);
                                map.insert(key, (inst, block as u32));
                            }
                        }
                        None => assert!(map.insert(key, (inst, block as u32)).is_none()),
                    }
                }
                assert_eq!(table.filled.len(), map.len());
            }
        }
    }

    /// What `usage` and `stores_to_buffers` find, from the functions a
    /// reached block calls and the values of 64 bits it holds: a 64-bit
    /// type alone, or a value of one in a block never reached, is no use.
    #[test]
    fn a_module_uses_what_its_reached_blocks_hold() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        // A wave operation and a 64-bit atomic.
        let more = |m: &mut Module| {
            let i32t = m.int(32);
            let fty = m.func_ty(i32t, vec![i32t, i32t]);
            let attr = Some(Attr::NoUnwind);
            (
                m.function("dx.op.waveActiveOp.i32", fty, attr, false),
                m.function("dx.op.atomicBinOp.i64", fty, attr, false),
            )
        };
        let (wave, _) = more(&mut m);
        let one = m.i32(1);
        m.call(b, reads, vec![one, one]);
        m.terminate(b, Term::Ret);
        let used = m.usage();
        assert!(used.typed_uav_loads && !used.int64 && !used.wave_ops && !used.atomic64);
        assert!(!m.stores_to_buffers());
        // A 64-bit type, and a value of it in a block never reached.
        let (gone, i64t) = (m.new_block(), m.int(64));
        m.cast(gone, Cast::ZExt, one, i64t);
        m.call(gone, wave, vec![one, one]);
        m.terminate(gone, Term::Ret);
        assert_eq!(m.usage(), used);
        m.call(b, writes, vec![one, one]);
        assert!(m.stores_to_buffers());
        // A 64-bit constant read by a call.
        let k = m.int_const(i64t, 1);
        m.call(b, writes, vec![k, one]);
        assert!(m.usage().int64);
        // A 64-bit value, a wave operation and a 64-bit atomic.
        let Kit { mut m, b, .. } = kit();
        let (wave, atomic) = more(&mut m);
        let (i64t, one) = (m.int(64), m.i32(1));
        m.cast(b, Cast::ZExt, one, i64t);
        m.call(b, wave, vec![one, one]);
        m.call(b, atomic, vec![one, one]);
        m.terminate(b, Term::Ret);
        let used = m.usage();
        assert!(used.int64 && used.wave_ops && used.atomic64 && !used.typed_uav_loads);
    }

    #[test]
    fn retype_float_phis_eliminates_loop_bitcasts_preserves_bits_and_validates() {
        // 1. Unit IR: i32 PHI carrying Bitcast(f32 -> i32), -0.0, denormal, and qNaN retypes to f32.
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_nzero, k_denorm, k_nan) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x8000_0000),
            k.m.i32(0x0000_0001),
            k.m.i32(0x7fc0_0001),
        );
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let pick_nan = k.m.cmp(k.b, pred::EQ, init_bits, k0);
        let pick_denorm = k.m.cmp(k.b, pred::EQ, init_bits, k1);
        let br_nan = k.m.new_block();
        let br_other = k.m.new_block();
        let br_denorm = k.m.new_block();
        let br_nzero = k.m.new_block();
        let head = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(pick_nan, br_nan, br_other));
        k.m.terminate(br_other, Term::CondBr(pick_denorm, br_denorm, br_nzero));
        k.m.terminate(br_nan, Term::Br(head));
        k.m.terminate(br_denorm, Term::Br(head));
        k.m.terminate(br_nzero, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let f_phi = k.m.phi(head, i32t);
        let f_val = k.m.cast(head, Cast::Bitcast, f_phi, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let f_next = k.m.bin(head, Bin::Add, f_val, one_f);
        let f_next_i = k.m.cast(head, Cast::Bitcast, f_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(
            idx,
            vec![(k0, br_nan), (k0, br_denorm), (k0, br_nzero), (next_idx, head)],
        );
        k.m.set_phi(
            f_phi,
            vec![
                (k_nan, br_nan),
                (k_denorm, br_denorm),
                (k_nzero, br_nzero),
                (f_next_i, head),
            ],
        );

        let f_exit = k.m.cast(exit, Cast::Bitcast, f_phi, f32t);
        let f_exit_scaled = k.m.bin(exit, Bin::Add, f_exit, one_f);
        let f_exit_int = k.m.cast(exit, Cast::FpToSi, f_exit_scaled, i32t);
        let out_mix = k.m.bin(exit, Bin::Add, f_exit_int, idx);
        k.m.call(exit, k.writes, vec![k0, out_mix]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(FOLD | DEAD, &Extra::default());
        let V::Inst(idx_id) = idx else { unreachable!() };
        let V::Inst(f_phi_id) = f_phi else { unreachable!() };
        assert_eq!(k.m.insts[idx_id as usize].ty, i32t, "integer induction phi stays i32");
        assert_eq!(k.m.insts[f_phi_id as usize].ty, f32t, "float loop phi must retype to f32");
        let Op::Phi(inc) = &k.m.insts[f_phi_id as usize].op else {
            panic!()
        };
        let has_bits = |bits: u32| {
            inc.iter().any(|&(v, _)| match v {
                V::Const(c) => matches!(k.m.consts[c as usize].1, Const::Float(b) if b == bits),
                _ => false,
            })
        };
        assert!(has_bits(0x7fc0_0001), "qNaN payload bit pattern must be preserved");
        assert!(has_bits(0x0000_0001), "denormal bit pattern must be preserved");
        assert!(has_bits(0x8000_0000), "-0.0 bit pattern must be preserved");
        assert!(inc.iter().any(|&(v, _)| v == f_next), "backedge must take f_next directly");

        // 2. Real Shader container validated by dxil.dll.
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([1, 1, 1]);
        s.user_data = 1;
        let ud = s.user_data_handle();
        let (e, si32, sf32) = (s.entry, s.t.i32, s.t.f32);
        let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![sf32; 4]);
        let (sk0, sk1, sk4) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
        let seed_cb = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, sk0]);
        let seed_f = s.m.extract(e, seed_cb, 0);
        let seed_f_i = s.m.cast(e, Cast::Bitcast, seed_f, si32);
        let head_b = s.m.new_block();
        let exit_b = s.m.new_block();
        s.m.terminate(e, Term::Br(head_b));
        let i_phi = s.m.phi(head_b, si32);
        let acc_i_phi = s.m.phi(head_b, si32);
        let acc_f = s.m.cast(head_b, Cast::Bitcast, acc_i_phi, sf32);
        let half_f = s.m.f32(0.5f32.to_bits());
        let acc_next_f = s.m.bin(head_b, Bin::Add, acc_f, half_f);
        let acc_next_i = s.m.cast(head_b, Cast::Bitcast, acc_next_f, si32);
        let i_next = s.m.bin(head_b, Bin::Add, i_phi, sk1);
        let cont = s.m.cmp(head_b, pred::IULT, i_next, sk4);
        s.m.terminate(head_b, Term::CondBr(cont, head_b, exit_b));
        s.m.set_phi(i_phi, vec![(sk0, e), (i_next, head_b)]);
        s.m.set_phi(acc_i_phi, vec![(seed_f_i, e), (acc_next_i, head_b)]);
        let final_f = s.m.cast(exit_b, Cast::Bitcast, acc_i_phi, sf32);
        let uav = s.heap_handle(exit_b, sk0, false, false, (11 | 0x1000, 0));
        let undef_f = s.m.undef(sf32);
        let undef = s.m.undef(si32);
        let mask1 = k_mask(&mut s.m);
        s.op(
            exit_b,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, sk0, undef, final_f, undef_f, undef_f, undef_f, mask1, sk4],
        );
        s.m.terminate(exit_b, Term::Ret);

        let V::Inst(acc_phi_id) = acc_i_phi else { unreachable!() };
        s.m.optimise(ALL, &Extra::default());
        assert_eq!(s.m.insts[acc_phi_id as usize].ty, sf32);
        let mut dxil = s.try_finish().expect("finish");
        #[cfg(windows)]
        if let Some(path) = crate::emit::validator::Validator::default_path() {
            let mut v = crate::emit::validator::Validator::load(Some(&path))
                .expect("Windows SDK dxil.dll validator should load");
            v.validate(&mut dxil).unwrap();
        }
    }

    fn k_mask(m: &mut Module) -> V {
        m.i8(1)
    }

    #[test]
    fn retype_float_phis_rejects_signaling_nan_bits() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_snan, k_inf) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x7f80_0001),
            k.m.i32(0x7f80_0000),
        );
        let sel_in = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::EQ, sel_in, k0);
        let (br_a, br_b, head, exit) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(k.b, Term::CondBr(cond, br_a, br_b));
        k.m.terminate(br_a, Term::Br(head));
        k.m.terminate(br_b, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let snan_phi = k.m.phi(head, i32t);
        let inf_phi = k.m.phi(head, i32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let snan_f = k.m.cast(head, Cast::Bitcast, snan_phi, f32t);
        let snan_next = k.m.bin(head, Bin::Add, snan_f, one_f);
        let snan_next_i = k.m.cast(head, Cast::Bitcast, snan_next, i32t);
        let inf_f = k.m.cast(head, Cast::Bitcast, inf_phi, f32t);
        let inf_next = k.m.bin(head, Bin::Add, inf_f, one_f);
        let inf_next_i = k.m.cast(head, Cast::Bitcast, inf_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(idx, vec![(k0, br_a), (k0, br_b), (next_idx, head)]);
        k.m.set_phi(
            snan_phi,
            vec![(k_snan, br_a), (k_inf, br_b), (snan_next_i, head)],
        );
        k.m.set_phi(
            inf_phi,
            vec![(k_inf, br_a), (k_inf, br_b), (inf_next_i, head)],
        );

        let snan_out = k.m.cast(exit, Cast::Bitcast, snan_phi, f32t);
        let inf_out = k.m.cast(exit, Cast::Bitcast, inf_phi, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, snan_out, inf_out);
        let sum_i = k.m.cast(exit, Cast::FpToUi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(FOLD | DEAD, &Extra::default());
        let V::Inst(snan_id) = snan_phi else { unreachable!() };
        let V::Inst(inf_id) = inf_phi else { unreachable!() };
        assert_eq!(k.m.insts[snan_id as usize].ty, i32t, "sNaN incoming phi must remain i32");
        assert_eq!(k.m.insts[inf_id as usize].ty, f32t, "Inf incoming phi may retype to f32");
        k.m.write().expect("a whole module");
    }

    #[test]
    fn retype_float_phis_prunes_candidates_feeding_unretyped_cyclic_i32_phi() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_f = k.m.cast(k.b, Cast::Bitcast, init_bits, f32t);
        let init_i = k.m.cast(k.b, Cast::Bitcast, init_f, i32t);

        let loop1 = k.m.new_block();
        let loop2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(loop1));

        let idx = k.m.phi(loop1, i32t);
        let p = k.m.phi(loop1, i32t);
        let s = k.m.phi(loop1, i32t);
        let p_f = k.m.cast(loop1, Cast::Bitcast, p, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let p_next_f = k.m.bin(loop1, Bin::Add, p_f, one_f);
        let p_next_i = k.m.cast(loop1, Cast::Bitcast, p_next_f, i32t);
        let next_idx = k.m.bin(loop1, Bin::Add, idx, k1);
        let more1 = k.m.cmp(loop1, pred::IULT, next_idx, k1);
        k.m.terminate(loop1, Term::CondBr(more1, loop1, loop2));
        k.m.set_phi(idx, vec![(k0, k.b), (next_idx, loop1)]);
        k.m.set_phi(p, vec![(init_i, k.b), (p_next_i, loop1)]);
        k.m.set_phi(s, vec![(init_i, k.b), (p, loop1)]);

        // Cyclic `i32` consumer PHI `q` never reaches a bitcast user, so it stays `i32`.
        // `p` feeds `q`, and `s` consumes `p`; both must be pruned so no dangling `f32`
        // edge enters `q` and no unresolved `s` input remains.
        let q = k.m.phi(loop2, i32t);
        let more2 = k.m.cmp(loop2, pred::IULT, init_bits, k1);
        k.m.set_phi(q, vec![(p, loop1), (q, loop2)]);
        k.m.terminate(loop2, Term::CondBr(more2, loop2, exit));

        let p_out = k.m.cast(exit, Cast::Bitcast, p, f32t);
        let s_out = k.m.cast(exit, Cast::Bitcast, s, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, p_out, s_out);
        let sum_i = k.m.cast(exit, Cast::FpToSi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(!k.m.retype_float_phis());
        for phi_v in [p, s, q] {
            let V::Inst(id) = phi_v else { unreachable!() };
            let phi_ty = k.m.insts[id as usize].ty;
            assert_eq!(phi_ty, i32t, "PHI {id} must stay i32");
            let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                panic!()
            };
            for &(v, _) in inc {
                assert_eq!(
                    k.m.type_of(v),
                    phi_ty,
                    "PHI {id} incoming {v:?} must match PHI type"
                );
            }
        }
        k.m.write().expect("a whole module");
    }

    #[test]
    fn retype_float_phis_rejects_negative_and_max_payload_snan() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, one_f) = (k.m.i32(0), k.m.i32(1), k.m.f32(1.0f32.to_bits()));
        let (k_nsnan, k_msnan, k_qnan, k_ninf, k_ndenorm) = (
            k.m.i32(0xff80_0001),
            k.m.i32(0x7fbf_ffff),
            k.m.i32(0xffc0_0001),
            k.m.i32(0xff80_0000),
            k.m.i32(0x8000_0001),
        );
        let sel = k.m.call(k.b, k.reads, vec![k0, k0]);
        let c1 = k.m.cmp(k.b, pred::EQ, sel, k0);
        let b1 = k.m.new_block();
        let b2 = k.m.new_block();
        let head = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(c1, b1, b2));
        k.m.terminate(b1, Term::Br(head));
        k.m.terminate(b2, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.set_phi(idx, vec![(k0, b1), (k0, b2), (next_idx, head)]);

        let make_loop_phi = |m: &mut Module, init_a: V, init_b: V| {
            let p = m.phi(head, i32t);
            let pf = m.cast(head, Cast::Bitcast, p, f32t);
            let next_f = m.bin(head, Bin::Add, pf, one_f);
            let next_i = m.cast(head, Cast::Bitcast, next_f, i32t);
            m.set_phi(p, vec![(init_a, b1), (init_b, b2), (next_i, head)]);
            (p, m.cast(exit, Cast::Bitcast, p, f32t))
        };

        let (p_nsnan, u_nsnan) = make_loop_phi(&mut k.m, k_nsnan, k_ninf);
        let (p_msnan, u_msnan) = make_loop_phi(&mut k.m, k_msnan, k_ninf);
        let (p_ok, u_ok) = make_loop_phi(&mut k.m, k_qnan, k_ninf);
        let (p_nd, u_nd) = make_loop_phi(&mut k.m, k_ndenorm, k_qnan);
        k.m.terminate(head, Term::CondBr(more, head, exit));

        let s1 = k.m.bin(exit, Bin::Add, u_nsnan, u_msnan);
        let s2 = k.m.bin(exit, Bin::Add, u_ok, u_nd);
        let sum = k.m.bin(exit, Bin::Add, s1, s2);
        let out_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
        k.m.call(exit, k.writes, vec![k0, out_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(k.m.retype_float_phis());
        let ty_of = |v: V| -> Ty { k.m.type_of(v) };
        assert_eq!(ty_of(p_nsnan), i32t, "negative sNaN 0xff80_0001 must stay i32");
        assert_eq!(ty_of(p_msnan), i32t, "max-payload sNaN 0x7fbf_ffff must stay i32");
        assert_eq!(ty_of(p_ok), f32t, "0xffc0_0001 / 0xff80_0000 must retype to f32");
        assert_eq!(ty_of(p_nd), f32t, "0x8000_0001 / 0xffc0_0001 must retype to f32");

        let float_bits_in_phi = |phi: V| -> Vec<u32> {
            let V::Inst(id) = phi else { unreachable!() };
            let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                panic!()
            };
            inc.iter()
                .filter_map(|&(v, _)| match v {
                    V::Const(c) => match k.m.consts[c as usize].1 {
                        Const::Float(b) => Some(b),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        };
        assert_eq!(float_bits_in_phi(p_ok), vec![0xffc0_0001, 0xff80_0000]);
        assert_eq!(float_bits_in_phi(p_nd), vec![0x8000_0001, 0xffc0_0001]);
        k.m.write().expect("a whole module");
    }

    #[test]
    fn retype_float_phis_swapped_header_phis() {
        let mut results: Vec<[bool; 2]> = Vec::new();
        for p_first in [true, false] {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let ra = k.m.call(k.b, k.reads, vec![k0, k0]);
            let rb = k.m.call(k.b, k.reads, vec![k0, k1]);
            let fa = k.m.cast(k.b, Cast::SiToFp, ra, f32t);
            let fb = k.m.cast(k.b, Cast::SiToFp, rb, f32t);
            let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
            let bb = k.m.cast(k.b, Cast::Bitcast, fb, i32t);
            let l = k.m.new_block();
            let exit = k.m.new_block();
            k.m.terminate(k.b, Term::Br(l));

            let (p, q) = if p_first {
                (k.m.phi(l, i32t), k.m.phi(l, i32t))
            } else {
                let q = k.m.phi(l, i32t);
                let p = k.m.phi(l, i32t);
                (p, q)
            };
            k.m.set_phi(p, vec![(ba, k.b), (q, l)]);
            k.m.set_phi(q, vec![(bb, k.b), (p, l)]);
            let pf = k.m.cast(l, Cast::Bitcast, p, f32t);
            let qf = k.m.cast(l, Cast::Bitcast, q, f32t);
            let cnt = k.m.call(l, k.reads, vec![k1, k0]);
            let cont = k.m.cmp(l, pred::NE, cnt, k0);
            k.m.terminate(l, Term::CondBr(cont, l, exit));
            let sum = k.m.bin(exit, Bin::Add, pf, qf);
            let sum_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
            k.m.call(exit, k.writes, vec![k0, sum_i]);
            k.m.terminate(exit, Term::Ret);

            assert!(k.m.retype_float_phis());
            for phi in [p, q] {
                let V::Inst(id) = phi else { unreachable!() };
                assert_eq!(k.m.insts[id as usize].ty, f32t);
                let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                    panic!()
                };
                for &(v, _) in inc {
                    assert_eq!(k.m.type_of(v), f32t);
                }
            }
            k.m.write().expect("a whole module");
            results.push([k.m.type_of(p) == f32t, k.m.type_of(q) == f32t]);
        }
        assert_eq!(results[0], [true, true]);
        assert_eq!(results[0], results[1]);
    }

    #[test]
    fn retype_float_phis_duplicate_pred_entries_stay_identical() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k_const, k_undef) = (k.m.i32(0), k.m.i32(0x3f80_0000), k.m.undef(i32t));
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::NE, r, k0);
        let h = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, h, h));

        let p_const = k.m.phi(h, i32t);
        let p_undef = k.m.phi(h, i32t);
        k.m.set_phi(p_const, vec![(k_const, k.b), (k_const, k.b)]);
        k.m.set_phi(p_undef, vec![(k_undef, k.b), (k_undef, k.b)]);
        let f1 = k.m.cast(h, Cast::Bitcast, p_const, f32t);
        let f2 = k.m.cast(h, Cast::Bitcast, p_undef, f32t);
        let sum = k.m.bin(h, Bin::Add, f1, f2);
        let sum_i = k.m.cast(h, Cast::Bitcast, sum, i32t);
        k.m.call(h, k.writes, vec![k0, sum_i]);
        k.m.terminate(h, Term::Ret);

        assert!(k.m.retype_float_phis());
        for phi in [p_const, p_undef] {
            let V::Inst(id) = phi else { unreachable!() };
            assert_eq!(k.m.insts[id as usize].ty, f32t);
            let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                panic!()
            };
            assert_eq!(inc.len(), 2);
            assert_eq!(inc[0], inc[1], "duplicate pred entries must stay identical V");
        }
        k.m.write().expect("a whole module");
    }

    #[test]
    fn retype_float_phis_idempotent_and_no_f32_type() {
        // 1. i32-only module (no float type registered) returns false cleanly.
        let mut k = kit();
        let i32t = k.m.int(32);
        let k0 = k.m.i32(0);
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let h = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h));
        let p = k.m.phi(h, i32t);
        k.m.set_phi(p, vec![(r, k.b)]);
        k.m.call(h, k.writes, vec![k0, p]);
        k.m.terminate(h, Term::Ret);
        assert!(!k.m.retype_float_phis());
        k.m.write().expect("a whole module");

        // 2. Second call after retype returns false.
        let mut k2 = kit();
        let (i32t, f32t) = (k2.m.int(32), k2.m.float());
        let (k0, kf) = (k2.m.i32(0), k2.m.f32(1.0f32.to_bits()));
        let r = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
        let rf = k2.m.cast(k2.b, Cast::SiToFp, r, f32t);
        let rbi = k2.m.cast(k2.b, Cast::Bitcast, rf, i32t);
        let br_f = k2.m.cmp(k2.b, pred::NE, r, k0);
        let (b1, b2, j) = (k2.m.new_block(), k2.m.new_block(), k2.m.new_block());
        k2.m.terminate(k2.b, Term::CondBr(br_f, b1, b2));
        k2.m.terminate(b1, Term::Br(j));
        k2.m.terminate(b2, Term::Br(j));
        let phi = k2.m.phi(j, i32t);
        let one_bits = k2.m.i32(0x3f80_0000);
        k2.m.set_phi(phi, vec![(rbi, b1), (one_bits, b2)]);
        let used = k2.m.cast(j, Cast::Bitcast, phi, f32t);
        let sum = k2.m.bin(j, Bin::Add, used, kf);
        let sum_i = k2.m.cast(j, Cast::Bitcast, sum, i32t);
        k2.m.call(j, k2.writes, vec![k0, sum_i]);
        k2.m.terminate(j, Term::Ret);
        assert!(k2.m.retype_float_phis());
        assert!(!k2.m.retype_float_phis(), "second retype call must return false");
        k2.m.write().expect("a whole module");
    }

    #[test]
    fn bitcast_select_fold() {
        // 1. Fold `bitcast(select(c, bc(fa), undef_i)) -> select(c, fa, undef_f)`.
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let k0 = k.m.i32(0);
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::NE, r, k0);
        let fa = k.m.cast(k.b, Cast::SiToFp, r, f32t);
        let bc_fa = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
        let undef_i = k.m.undef(i32t);
        let sel = k.m.select(k.b, cond, bc_fa, undef_i);
        let bc_sel = k.m.cast(k.b, Cast::Bitcast, sel, f32t);
        let out_i = k.m.cast(k.b, Cast::FpToSi, bc_sel, i32t);
        k.m.call(k.b, k.writes, vec![k0, out_i]);
        k.m.terminate(k.b, Term::Ret);

        let V::Inst(sel_id) = bc_sel else { unreachable!() };
        k.m.optimise(FOLD | DEAD, &Extra::default());
        assert!(matches!(
            k.m.insts[sel_id as usize].op,
            Op::Select(c, a, b) if c == cond && a == fa && matches!(b, V::Const(ci) if k.m.consts[ci as usize] == (f32t, Const::Undef))
        ));
        k.m.write().expect("a whole module");

        // 2. sNaN on second arm must refuse the fold WITHOUT leaking constants into `m.consts` from the first arm.
        let mut k2 = kit();
        let (i32t, f32t) = (k2.m.int(32), k2.m.float());
        let (k0, k_one_bits, k_snan) = (k2.m.i32(0), k2.m.i32(0x3f80_0000), k2.m.i32(0x7f80_0001));
        let r = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
        let cond = k2.m.cmp(k2.b, pred::NE, r, k0);
        let sel = k2.m.select(k2.b, cond, k_one_bits, k_snan);
        let bc_sel = k2.m.cast(k2.b, Cast::Bitcast, sel, f32t);
        let out_i = k2.m.cast(k2.b, Cast::FpToSi, bc_sel, i32t);
        k2.m.call(k2.b, k2.writes, vec![k0, out_i]);
        k2.m.terminate(k2.b, Term::Ret);

        let consts_before = k2.m.consts.len();
        let mut changed = false;
        let V::Inst(bc_id) = bc_sel else { unreachable!() };
        assert_eq!(k2.m.simplify(bc_id, &mut changed), None);
        assert!(!changed, "sNaN second arm must not fold");
        assert_eq!(
            k2.m.consts.len(),
            consts_before,
            "failed select-bitcast fold must not leak first-arm f32 constant"
        );
    }


    fn stores(m: &Module, b: usize) -> Vec<Vec<V>> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(g, args) if m.funcs[*g as usize].name.contains("Store") => {
                    Some(args.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn simplify_cfg_coalesces_chains_dead_diamonds_and_unlocks_cross_block_loads() {
        // 1. Chain `entry -> b1 -> b2` with chained single-pred phis and duplicate
        //    shared loads after an LDS store: coalescing into `entry` unlocks
        //    within-block `LOADS` reuse across the former block boundary.
        let mut k = kit();
        let i32t = k.m.int(32);
        let arr = k.m.array(4, i32t);
        let lds = k.m.global("lds", arr, 3);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let (b1, b2) = (k.m.new_block(), k.m.new_block());

        let ptr0 = k.m.element(k.b, lds, k0);
        let ld0 = k.m.load(k.b, ptr0);
        k.m.store(k.b, ptr0, ld0);
        k.m.terminate(k.b, Term::Br(b1));

        let p1 = k.m.phi(b1, i32t);
        k.m.set_phi(p1, vec![(ld0, k.b)]);
        let ld1 = k.m.load(b1, ptr0);
        k.m.terminate(b1, Term::Br(b2));

        let p2 = k.m.phi(b2, i32t);
        k.m.set_phi(p2, vec![(p1, b1)]);
        let ld2 = k.m.load(b2, ptr0);
        let sum = k.m.bin(b2, Bin::Add, p2, ld1);
        let sum2 = k.m.bin(b2, Bin::Add, sum, ld2);
        k.m.call(b2, k.writes, vec![sum2, k1]);
        k.m.terminate(b2, Term::Ret);

        k.m.optimise(FOLD | REUSE | LOADS | DEAD, &Extra::default());
        let reached = k.m.reached();
        assert_eq!(reached.iter().filter(|&&r| r).count(), 1);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        let load_count = k.m.blocks[k.b]
            .body
            .iter()
            .filter(|&&id| matches!(k.m.insts[id as usize].op, Op::Load(_)))
            .count();
        assert_eq!(load_count, 2, "cross-block duplicate LDS load after store must reuse");
        k.m.write().expect("a whole module");

        // 2. Empty dead diamond collapses completely into a single straight-line block.
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let c = m.cmp(b, pred::IULT, x, y);
        let (then, other, join) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(c, then, other));
        let _dead_then = m.bin(then, Bin::Add, x, y);
        let _dead_other = m.bin(other, Bin::Xor, x, y);
        m.terminate(then, Term::Br(join));
        m.terminate(other, Term::Br(join));
        let p = m.phi(join, i32t);
        m.set_phi(p, vec![(x, then), (x, other)]);
        m.call(join, writes, vec![p, y]);
        m.terminate(join, Term::Ret);
        m.optimise(ALL, &Extra::default());
        assert_eq!(m.reached().iter().filter(|&&r| r).count(), 1);
        assert!(matches!(m.blocks[b].term, Some(Term::Ret)));
        assert_eq!(stores(&m, b), [[x, y]]);
        m.write().expect("a whole module");

        // 3. Negative controls: live loop header and degenerate dead phi cycle.
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let (head, pre, dead_cyc, exit) =
            (k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::Br(head));
        let iv = k.m.phi(head, i32t);
        let next = k.m.bin(head, Bin::Add, iv, k1);
        let more = k.m.cmp(head, pred::IULT, next, k4);
        k.m.terminate(head, Term::CondBr(more, head, pre));
        k.m.set_phi(iv, vec![(k0, k.b), (next, head)]);
        k.m.call(pre, k.writes, vec![next, k0]);
        k.m.terminate(pre, Term::Br(dead_cyc));
        let ca = k.m.phi(dead_cyc, i32t);
        let cb = k.m.phi(dead_cyc, i32t);
        k.m.set_phi(ca, vec![(cb, pre)]);
        k.m.set_phi(cb, vec![(ca, pre)]);
        k.m.call(dead_cyc, k.writes, vec![next, k1]);
        k.m.terminate(dead_cyc, Term::Br(exit));
        k.m.terminate(exit, Term::Ret);
        // Without DEAD first, dead phi cycle prevents merging `dead_cyc` into `pre`.
        k.m.optimise(FOLD, &Extra::default());
        assert!(matches!(k.m.blocks[pre].term, Some(Term::Br(t)) if t == dead_cyc));
        assert!(!k.m.blocks[dead_cyc].phis.is_empty());
        k.m.write().expect("a whole module");
        // With FULL passes, `drop_dead_insts` clears the dead cycle and coalesces cleanly.
        k.m.optimise(ALL, &Extra::default());
        assert!(matches!(k.m.blocks[pre].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, pre), [[next, k0], [next, k1]]);
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_resolves_descending_block_phi_chain() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x_val = k.m.call(k.b, k.reads, vec![one, one]);
        let y_val = k.m.call(k.b, k.reads, vec![two, two]);
        let cond = k.m.cmp(k.b, pred::IULT, x_val, y_val);
        // Blocks in non-topological index order: chain `x(3) -> a(1) -> b(2)`.
        let a = k.m.new_block(); // 1
        let b = k.m.new_block(); // 2
        let x = k.m.new_block(); // 3
        let alt = k.m.new_block(); // 4
        k.m.terminate(k.b, Term::CondBr(cond, x, alt));
        k.m.call(alt, k.writes, vec![y_val, one]);
        k.m.terminate(alt, Term::Ret);

        // Allocate `p_b` before `p_a` so `p_b < p_a` in `insts`.
        let p_b = k.m.phi(b, i32t);
        let p_a = k.m.phi(a, i32t);
        k.m.set_phi(p_a, vec![(x_val, x)]);
        k.m.set_phi(p_b, vec![(p_a, a)]);

        k.m.terminate(x, Term::Br(a));
        k.m.terminate(a, Term::Br(b));
        k.m.call(b, k.writes, vec![p_b, two]);
        k.m.terminate(b, Term::Ret);

        k.m.optimise(FOLD | DEAD, &Extra::default());
        let reached = k.m.reached();
        assert!(!reached[a] && !reached[b], "a and b must coalesce into x");
        assert!(reached[x]);
        assert!(matches!(k.m.blocks[x].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, x), [[x_val, two]]);
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_prune_then_coalesce_resolves_phi_via_repl() {
        // Exercises `prune()` -> `simplify_cfg` coalesce `repl` rewriting in one round.
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let v1 = k.m.call(k.b, k.reads, vec![k0, k0]);
        let v2 = k.m.call(k.b, k.reads, vec![k1, k1]);
        let true_k = k.m.bool(true);
        // Descending block indices: exit(3) -> alt(2) -> join `j`(1), dead `o`(4).
        let j = k.m.new_block(); // 1
        let alt = k.m.new_block(); // 2
        let exit = k.m.new_block(); // 3
        let o = k.m.new_block(); // 4
        k.m.terminate(k.b, Term::CondBr(true_k, j, o));
        k.m.terminate(o, Term::Br(j));

        let phi = k.m.phi(j, i32t);
        k.m.set_phi(phi, vec![(v1, k.b), (v2, o)]);
        let cond_in = k.m.call(k.b, k.reads, vec![k2, k2]);
        let c = k.m.cmp(j, pred::IULT, phi, cond_in);
        k.m.terminate(j, Term::CondBr(c, exit, alt));

        k.m.call(alt, k.writes, vec![phi, k2]);
        k.m.terminate(alt, Term::Br(exit));
        let succ_phi = k.m.phi(exit, i32t);
        k.m.set_phi(succ_phi, vec![(phi, j), (k0, alt)]);
        k.m.call(exit, k.writes, vec![succ_phi, k1]);
        k.m.terminate(exit, Term::Ret);

        // Run `prune` + `simplify_cfg` directly (no `merge` beforehand) so `repl` fires.
        assert!(k.m.prune());
        assert!(k.m.simplify_cfg(None));
        let reached = k.m.reached();
        assert!(!reached[j] && !reached[o], "j must coalesce into entry after prune");
        let Some(Term::CondBr(term_c, _, _)) = k.m.blocks[k.b].term else {
            panic!("expected CondBr in entry");
        };
        let &Op::Cmp(_, ca, _) = &k.m.insts[match term_c {
            V::Inst(id) => id as usize,
            _ => panic!("expected cmp inst as condition"),
        }]
        .op
        else {
            panic!("expected cmp op");
        };
        assert_eq!(ca, v1, "cmp operand must resolve through repl to v1");
        assert_eq!(stores(&k.m, alt), [[v1, k2]], "store operand must resolve to v1");
        let Op::Phi(inc) = &k.m.insts[match succ_phi {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi inst"),
        }]
        .op
        else {
            panic!("expected phi");
        };
        assert_eq!(inc, &[(v1, k.b), (k0, alt)], "successor phi must rewrite operand and block");
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_condbr_same_target_agreeing_phis_folds() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let b = k.m.new_block();
        let z = k.m.new_block();
        let t = k.m.new_block();
        let br_c = k.m.cmp(b, pred::IULT, y, k2);
        k.m.terminate(k.b, Term::CondBr(cond, b, z));
        k.m.terminate(b, Term::CondBr(br_c, t, t));
        k.m.terminate(z, Term::Br(t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(x, b), (x, b), (y, z)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        assert!(k.m.simplify_cfg(None));
        assert!(matches!(k.m.blocks[b].term, Some(Term::Br(dst)) if dst == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(x, b), (y, z)]);
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_condbr_same_target_disagreeing_phis_kept() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let b = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b));
        k.m.terminate(b, Term::CondBr(cond, t, t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(x, b), (y, b)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL, &Extra::default());
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, c)) if a == t && c == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc.len(), 2);
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_condbr_self_loop_same_target() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::IULT, x, k1);
        let b = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b));
        k.m.call(b, k.writes, vec![x, k0]);
        k.m.terminate(b, Term::CondBr(cond, b, b));

        k.m.optimise(ALL, &Extra::default());
        let reached = k.m.reached();
        assert!(reached[k.b] && reached[b], "loop entry k.b and self-loop b remain distinct");
        assert!(matches!(k.m.blocks[b].term, Some(Term::Br(dst)) if dst == b));
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_thread_into_existing_pred_target_phi_free() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let e = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e, t));
        k.m.terminate(e, Term::Br(t));
        k.m.call(t, k.writes, vec![x, k1]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL, &Extra::default());
        let reached = k.m.reached();
        assert!(!reached[e] && !reached[t]);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, k.b), [[x, k1]]);
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_no_thread_into_phi_target() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let v1 = k.m.call(k.b, k.reads, vec![k0, k0]);
        let v2 = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, v1, v2);
        let e = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e, t));
        k.m.terminate(e, Term::Br(t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(v1, e), (v2, k.b)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL, &Extra::default());
        let reached = k.m.reached();
        assert!(reached[e] && reached[t], "empty edge block e must stay for t's phi");
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, b)) if a == e && b == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(v1, e), (v2, k.b)]);
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_trampoline_cycle_terminates() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::IULT, x, k1);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e1, exit));
        k.m.terminate(e1, Term::Br(e2));
        k.m.terminate(e2, Term::Br(e1));
        k.m.call(exit, k.writes, vec![x, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL, &Extra::default());
        let reached = k.m.reached();
        let live_empty: Vec<usize> = [e1, e2].into_iter().filter(|&b| reached[b]).collect();
        assert_eq!(live_empty.len(), 1, "cycle collapses to a single self-loop block");
        let rep = live_empty[0];
        assert!(matches!(k.m.blocks[rep].term, Some(Term::Br(dst)) if dst == rep));
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_trampoline_chain_descending_indices() {
        let mut k = kit();
        let (k0, k1, k2, k3, k4, k5) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(2),
            k.m.i32(3),
            k.m.i32(4),
            k.m.i32(5),
        );
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let c0 = k.m.cmp(k.b, pred::IULT, x, k1);
        let c1 = k.m.cmp(k.b, pred::IULT, x, k2);
        let c2 = k.m.cmp(k.b, pred::IULT, x, k3);
        let c3 = k.m.cmp(k.b, pred::IULT, x, k4);
        let c4 = k.m.cmp(k.b, pred::IULT, x, k5);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let e3 = k.m.new_block();
        let t = k.m.new_block();
        let p0 = k.m.new_block();
        let p1 = k.m.new_block();
        let p2 = k.m.new_block();
        let p3 = k.m.new_block();
        let p4 = k.m.new_block();
        // Every node in `e3 -> e2 -> e1 -> t` has `pred_count >= 2` (e3: 3, e2: 2, e1: 2, t: 2),
        // blocking Step 2 coalescing so Step 3 threads `p4`, folds `p0`/`p2`, and reaps `e3 -> e2 -> e1`.
        k.m.terminate(k.b, Term::CondBr(c0, p0, p1));
        k.m.call(p0, k.writes, vec![x, k0]);
        k.m.terminate(p0, Term::CondBr(c1, e3, e2));
        k.m.call(p1, k.writes, vec![x, k1]);
        k.m.terminate(p1, Term::CondBr(c2, p2, p3));
        k.m.call(p2, k.writes, vec![x, k2]);
        k.m.terminate(p2, Term::CondBr(c3, e3, e1));
        k.m.call(p3, k.writes, vec![x, k3]);
        k.m.terminate(p3, Term::CondBr(c4, p4, t));
        k.m.call(p4, k.writes, vec![x, k4]);
        k.m.terminate(p4, Term::Br(e3));
        k.m.terminate(e3, Term::Br(e2));
        k.m.terminate(e2, Term::Br(e1));
        k.m.terminate(e1, Term::Br(t));
        k.m.call(t, k.writes, vec![x, k0]);
        k.m.terminate(t, Term::Ret);

        assert!(k.m.simplify_cfg(None));
        let reached = k.m.reached();
        assert!(!reached[e3] && !reached[e2] && !reached[e1] && reached[t]);
        assert!(matches!(k.m.blocks[p0].term, Some(Term::Br(dst)) if dst == t));
        assert!(matches!(k.m.blocks[p2].term, Some(Term::Br(dst)) if dst == t));
        assert!(matches!(k.m.blocks[p4].term, Some(Term::Br(dst)) if dst == t));
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_coalesces_latch_into_header_self_loop() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let h = k.m.new_block();
        let l = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h));
        let iv = k.m.phi(h, i32t);
        k.m.terminate(h, Term::Br(l));
        let next = k.m.bin(l, Bin::Add, iv, k1);
        let c = k.m.cmp(l, pred::IULT, next, k4);
        k.m.terminate(l, Term::CondBr(c, h, exit));
        k.m.set_phi(iv, vec![(k0, k.b), (next, l)]);
        k.m.call(exit, k.writes, vec![next, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL, &Extra::default());
        let reached = k.m.reached();
        assert!(reached[h] && !reached[l], "latch l must coalesce into h");
        let Op::Phi(inc) = &k.m.insts[match iv {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(k0, k.b), (next, h)]);
        k.m.single_latches();
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_ignores_unreachable_preds_fold_only_and_dead() {
        for passes in [FOLD, ALL] {
            let mut k = kit();
            let i32t = k.m.int(32);
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let x = k.m.call(k.b, k.reads, vec![k0, k0]);
            let c = k.m.cmp(k.b, pred::IULT, x, k1);
            let b = k.m.new_block();
            let u1 = k.m.new_block();
            let u2 = k.m.new_block();
            k.m.terminate(k.b, Term::Br(b));
            let p = k.m.phi(b, i32t);
            k.m.set_phi(p, vec![(x, k.b)]);
            k.m.call(b, k.writes, vec![p, k0]);
            k.m.terminate(b, Term::Ret);
            // Unreachable cycle referencing `p` and branching into `b`.
            let bt = k.m.bool(true);
            let uc = k.m.bin(u1, Bin::Xor, c, bt);
            let _ = k.m.bin(u1, Bin::Add, p, k1);
            k.m.terminate(u1, Term::CondBr(uc, u2, b));
            k.m.terminate(u2, Term::Br(u1));

            k.m.optimise(passes, &Extra::default());
            k.m.write().expect("a whole module");
        }
    }

    #[test]
    fn simplify_cfg_preserves_dedicated_loop_exit() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let init_v = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_c = k.m.cmp(k.b, pred::IULT, init_v, k4);
        let h = k.m.new_block();
        let exit_edge = k.m.new_block();
        let other_arm = k.m.new_block();
        let multi_exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(init_c, h, other_arm));
        let iv = k.m.phi(h, i32t);
        let next = k.m.bin(h, Bin::Add, iv, k1);
        let cont = k.m.cmp(h, pred::IULT, next, k4);
        k.m.terminate(h, Term::CondBr(cont, h, exit_edge));
        k.m.set_phi(iv, vec![(k0, k.b), (next, h)]);
        k.m.terminate(exit_edge, Term::Br(multi_exit));
        k.m.call(other_arm, k.writes, vec![init_v, k1]);
        k.m.terminate(other_arm, Term::Br(multi_exit));
        k.m.call(multi_exit, k.writes, vec![init_v, k0]);
        k.m.terminate(multi_exit, Term::Ret);

        k.m.optimise(ALL, &Extra::default());
        let reached = k.m.reached();
        assert!(reached[exit_edge], "dedicated loop exit edge must be preserved");
        assert!(matches!(k.m.blocks[h].term, Some(Term::CondBr(_, back, ex)) if back == h && ex == exit_edge));
        k.m.write().expect("a whole module");
    }

    #[test]
    fn simplify_cfg_no_shared_latch_created() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let h_out = k.m.new_block();
        let h_in = k.m.new_block();
        let l_out = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h_out));

        let iv_out = k.m.phi(h_out, i32t);
        let next_out = k.m.bin(h_out, Bin::Add, iv_out, k1);
        let cond_out = k.m.cmp(h_out, pred::IULT, next_out, k4);
        k.m.terminate(h_out, Term::CondBr(cond_out, h_in, exit));
        k.m.set_phi(iv_out, vec![(k0, k.b), (next_out, l_out)]);

        let iv_in = k.m.phi(h_in, i32t);
        let next_in = k.m.bin(h_in, Bin::Add, iv_in, k1);
        let cond_in = k.m.cmp(h_in, pred::IULT, next_in, k4);
        k.m.call(h_in, k.writes, vec![iv_in, iv_out]);
        k.m.terminate(h_in, Term::CondBr(cond_in, h_in, l_out));
        k.m.set_phi(iv_in, vec![(k0, h_out), (next_in, h_in)]);

        k.m.terminate(l_out, Term::Br(h_out));
        k.m.call(exit, k.writes, vec![next_out, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL, &Extra::default());
        k.m.single_latches();
        let reached = k.m.reached();
        // Ensure no single block branches back to both h_out and h_in.
        for (b, blk) in k.m.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            if let Some(Term::CondBr(_, t, f)) = blk.term {
                assert!(
                    !((t == h_in && f == h_out) || (t == h_out && f == h_in)),
                    "block {b} must not share a latch for both loops"
                );
            }
        }
        k.m.write().expect("a whole module");
    }

    #[test]
    fn optimise_final_dce_runs_after_last_cfg_change() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let dead_arg = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cmp = k.m.cmp(k.b, pred::IULT, dead_arg, k1);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cmp, e1, e2));
        k.m.terminate(e1, Term::Br(exit));
        k.m.terminate(e2, Term::Br(exit));
        k.m.call(exit, k.writes, vec![k0, k1]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL, &Extra::default());
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, k.b), [[k0, k1]]);
        assert!(
            !k.m.funcs.iter().any(|f| f.name == "dx.op.bufferLoad.i32"),
            "now-unused ReadOnly declaration must be dropped after final DCE"
        );
        k.m.write().expect("a whole module");
    }


    #[test]
    fn bindless_wide_scans_a_176_byte_lookup_loop_by_the_lanes_together() {
        let Kit {
            mut m,
            b: entry,
            writes,
            ..
        } = kit();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let k4 = m.i32(4);
        let k5 = m.i32(5);
        let k64 = m.i32(64);
        let k176 = m.i32(176);
        let k4096 = m.i32(4096);
        let kneg1 = m.i32((-1i32) as u32);
        let bfalse = m.bool(false);
        let undef32 = m.undef(i32t);
        let k3_i8 = m.k(i8t, 8, 3);
        let res_ty = m.named_struct(
            "dx.types.ResRet.f32",
            vec![f32t, f32t, f32t, f32t, i32t],
        );
        let handle = m.emit_dx_op(
            entry,
            "createHandleFromHeap",
            Attr::ReadOnly,
            i32t,
            218,
            &[k0, k0, bfalse, bfalse],
        );
        let gid = m.emit_dx_op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let lid = m.emit_dx_op(entry, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[k0]);
        let gbase = m.bin(entry, Bin::Shl, gid, k5);
        let tid = m.bin(entry, Bin::Add, gbase, lid);
        let base = k4;
        let cbuf_ty = m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
        let cbuf = m.emit_dx_op(
            entry,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            cbuf_ty,
            59,
            &[handle, k0],
        );
        let count = m.extract(entry, cbuf, 0);
        let pre = m.new_block();
        let hdr = m.new_block();
        let latch = m.new_block();
        let found = m.new_block();
        let miss = m.new_block();
        let join = m.new_block();

        m.terminate(entry, Term::Br(pre));
        m.terminate(pre, Term::Br(hdr));

        let k_phi = m.phi(hdr, i32t);
        let i_phi = m.phi(hdr, i32t);
        let idx = m.bin(hdr, Bin::Add, i_phi, base);
        let off_mul = m.bin(hdr, Bin::Mul, idx, k176);
        let byte_off = m.bin(hdr, Bin::Add, off_mul, k64);
        let raw = m.emit_dx_op(
            hdr,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res_ty,
            139,
            &[handle, byte_off, undef32, k3_i8, k4],
        );
        let fs = m.extract(hdr, raw, 0);
        let start = m.cast(hdr, Cast::Bitcast, fs, i32t);
        let fl = m.extract(hdr, raw, 1);
        let len = m.cast(hdr, Cast::Bitcast, fl, i32t);
        let end = m.bin(hdr, Bin::Add, start, len);
        let c1 = m.cmp(hdr, pred::IULE, start, tid);
        let c2 = m.cmp(hdr, pred::IUGT, end, tid);
        let hit = m.bin(hdr, Bin::And, c1, c2);
        m.terminate(hdr, Term::CondBr(hit, found, latch));

        let next_i = m.bin(latch, Bin::Add, i_phi, k1);
        let dc = m.cmp(latch, pred::IUGE, next_i, count);
        let next_k = m.bin(latch, Bin::Add, k_phi, k1);
        let dl = m.cmp(latch, pred::IUGE, next_k, k4096);
        let exit = m.bin(latch, Bin::Or, dc, dl);
        m.terminate(latch, Term::CondBr(exit, miss, hdr));

        m.terminate(found, Term::Br(join));
        m.terminate(miss, Term::Br(join));
        let res = m.phi(join, i32t);
        m.set_phi(k_phi, vec![(k0, pre), (next_k, latch)]);
        m.set_phi(i_phi, vec![(k0, pre), (next_i, latch)]);
        m.set_phi(res, vec![(idx, found), (kneg1, miss)]);
        m.call(join, writes, vec![res, k0]);
        m.terminate(join, Term::Ret);

        assert!(m.rewrite_interval_scan_loops());
        assert!(
            m.funcs.iter().any(|f| f.name == "dx.op.waveActiveBallot"),
            "expected cooperative interval scan rewrite to introduce waveActiveBallot"
        );
    }
    /// `LARP_CLASS_CONE_MUL`: a noted exact legacy product takes the plain product unless a
    /// float class check's input depends on it.
    #[test]
    fn class_cone_products_are_relaxed_outside_the_checks_cone() {
        let build = |checked: bool| {
            let mut k = kit();
            let (b, i32t, flt) = (k.b, k.m.int(32), k.m.float());
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let x = k.m.call(b, k.reads, vec![k0, k0]);
            let y = k.m.call(b, k.reads, vec![k0, k1]);
            let (x, y) = (k.m.cast(b, Cast::Bitcast, x, flt), k.m.cast(b, Cast::Bitcast, y, flt));
            let zero = k.m.f32(0);
            let product = k.m.bin(b, Bin::Mul, x, y);
            let z = k.m.cmp(b, pred::OEQ, x, zero);
            let exact = k.m.select(b, z, zero, product);
            k.m.note_class_product(exact);
            let bits = k.m.cast(b, Cast::Bitcast, exact, i32t);
            if checked {
                k.m.note_class_input(bits);
            }
            k.m.call(b, k.writes, vec![k0, bits]);
            k.m.terminate(b, Term::Ret);
            (k, exact)
        };
        let (mut k, exact) = build(false);
        assert!(k.m.relax_class_products());
        assert!(!k.m.blocks[k.b].body.iter().any(|&i| V::Inst(i) == exact), "the select goes");
        let (mut k, exact) = build(true);
        assert!(!k.m.relax_class_products());
        assert!(k.m.blocks[k.b].body.iter().any(|&i| V::Inst(i) == exact), "a check reads it");
    }
    #[test]
    fn optimise_single_pass_flags_do_not_panic() {
        for flag in [DEAD, FOLD, FIRST, 0] {
            let mut m = build_random_module(7);
            m.optimise(flag, &Extra::default());
            m.write().expect("a whole module");
        }
    }

    #[test]
    fn optimise_is_idempotent_with_cfg_simplification() {
        for seed in 0..30u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL, &Extra::default());
            let b1 = m.write().expect("a whole module");
            m.optimise(ALL, &Extra::default());
            let b2 = m.write().expect("a whole module");
            assert_eq!(b1, b2, "optimise(ALL) not idempotent on seed {seed}");
        }
    }

    #[test]
    fn loads_lanes_reuse_after_coalesce_but_not_across_join() {
        let build_wave_kit = || {
            let mut k = kit();
            let i1 = k.m.int(1);
            let i32t = k.m.int(32);
            let wty = k.m.func_ty(i1, vec![i32t, i1]);
            k.m.ptr(wty);
            let wave = k.m.function("waveAnyTrue.i1", wty, Some(Attr::ReadOnly), false);
            (k, wave)
        };
        let wave_calls = |m: &Module| -> usize {
            let reached = m.reached();
            m.blocks
                .iter()
                .enumerate()
                .filter(|&(b, _)| reached[b])
                .flat_map(|(_, blk)| blk.body.iter())
                .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "waveAnyTrue.i1"))
                .count()
        };

        // 1. Coalesced `b -> b1` allows identical wave ops to merge within the combined block.
        let (mut k, wave) = build_wave_kit();
        let (k0, k1, op101) = (k.m.i32(0), k.m.i32(1), k.m.i32(101));
        let cond_src = k.m.call(k.b, k.reads, vec![k0, k0]);
        let bcond = k.m.cmp(k.b, pred::IULT, cond_src, k1);
        let w1 = k.m.call(k.b, wave, vec![op101, bcond]);
        let b1 = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b1));
        let w2 = k.m.call(b1, wave, vec![op101, bcond]);
        let s1 = k.m.select(b1, w1, k1, k0);
        let s2 = k.m.select(b1, w2, k1, k0);
        let sum = k.m.bin(b1, Bin::Add, s1, s2);
        k.m.call(b1, k.writes, vec![sum, k0]);
        k.m.terminate(b1, Term::Ret);
        k.m.optimise(ALL, &Extra::default());
        assert_eq!(wave_calls(&k.m), 1, "wave ops must reuse once b -> b1 coalesces");
        k.m.write().expect("a whole module");

        // 2. Across a non-empty diamond join, `join` cannot reuse `b`'s wave op.
        let (mut k, wave) = build_wave_kit();
        let (k0, k1, k2, op101) = (k.m.i32(0), k.m.i32(1), k.m.i32(2), k.m.i32(101));
        let cond_src = k.m.call(k.b, k.reads, vec![k0, k0]);
        let bcond = k.m.cmp(k.b, pred::IULT, cond_src, k1);
        let w_pre = k.m.call(k.b, wave, vec![op101, bcond]);
        let (bt, bf, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(bcond, bt, bf));
        k.m.call(bt, k.writes, vec![k1, k0]);
        k.m.terminate(bt, Term::Br(join));
        k.m.call(bf, k.writes, vec![k2, k0]);
        k.m.terminate(bf, Term::Br(join));
        let w_join = k.m.call(join, wave, vec![op101, bcond]);
        let s_pre = k.m.select(join, w_pre, k1, k0);
        let s_join = k.m.select(join, w_join, k1, k0);
        let sum = k.m.bin(join, Bin::Add, s_pre, s_join);
        k.m.call(join, k.writes, vec![sum, k1]);
        k.m.terminate(join, Term::Ret);
        k.m.optimise(ALL, &Extra::default());
        assert_eq!(wave_calls(&k.m), 2, "wave op in join must not reuse pre-branch wave op");
        k.m.write().expect("a whole module");
    }

    fn build_random_module(seed: u64) -> Module {
        let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ptr_i8 = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);

        let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(f_bind_ty);
        let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);

        let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(f_ann_ty);
        let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);

        let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);

        let f_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

        let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(f_bin_ty);
        let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::ReadOnly), false);

        // Unused function + unused constant table to exercise DEAD cleanup.
        let f_dead_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(f_dead_ty);
        let _f_dead = m.function("dx.op.unusedHelper", f_dead_ty, Some(Attr::ReadNone), false);
        let arr_ty = m.array(4, i32t);
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let c3 = m.i32(3);
        let tbl_init = m.aggregate(arr_ty, &[c0, c1, c2, c3]);
        let live_tbl = m.constant_global("live_tbl", tbl_init);
        let _dead_tbl = m.constant_global("dead_tbl", tbl_init);
        let lds = m.global("lds", arr_ty, 3);

        let b_entry = m.new_block();
        let b_then = m.new_block();
        let b_else = m.new_block();
        let b_join = m.new_block();
        let b_loop = m.new_block();
        let b_exit = m.new_block();

        let slot = m.i32(u32::from(SLOT_TABLES));
        let space = m.i32(ROOT_CBV_SPACE);
        let srv_cls = m.i8(0);
        let uav_cls = m.i8(1);
        let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
        let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
        let c11 = m.i32(11);
        let c16 = m.i32(16);
        let op_bind = m.i32(217);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let op_bin = m.i32(40);
        let op_wave = m.i32(118);
        let b_false = m.bool(false);
        let props = m.aggregate(props_ty, &[c11, c0]);
        let h_raw = m.call(b_entry, f_bind, vec![op_bind, bind_srv, slot, b_false]);
        let h_srv = m.call(b_entry, f_ann, vec![op_ann, h_raw, props]);
        let h_uav_raw = m.call(b_entry, f_bind, vec![op_bind, bind_uav, c1, b_false]);
        let h_uav = m.call(b_entry, f_ann, vec![op_ann, h_uav_raw, props]);

        let undef = m.undef(i32t);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let mut pool: Vec<V> = vec![c0, c1, c2, c3];

        // Entry: fixed loads, ALU, branch facts (And / Cmp).
        for k in 0..8 {
            let off = m.i32(((next() % 4) as u32) * 4);
            let r = m.call(b_entry, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
            let v = m.extract(b_entry, r, (k % 4) as u32);
            pool.push(v);
        }
        let cmp_a = m.cmp(b_entry, pred::IULT, pool[4], pool[5]);
        let cmp_b = m.cmp(b_entry, pred::NE, pool[6], c0);
        let cond = m.bin(b_entry, Bin::And, cmp_a, cmp_b);
        m.terminate(b_entry, Term::CondBr(cond, b_then, b_else));

        // Both branches emit redundant ALU, opposite compares, selects, casts, GEPs, loads, waves.
        let mut branch_out = [c0; 2];
        for (bi, &blk) in [b_then, b_else].iter().enumerate() {
            let mut local = pool.clone();
            for _ in 0..24 {
                let a = local[next() as usize % local.len()];
                let b = local[next() as usize % local.len()];
                let v = match next() % 8 {
                    0 => m.bin(blk, Bin::Add, a, b),
                    1 => m.bin(blk, Bin::Xor, a, b),
                    2 => m.bin(blk, Bin::And, a, b),
                    3 => {
                        let f = m.cast(blk, Cast::Bitcast, a, f32t);
                        m.cast(blk, Cast::Bitcast, f, i32t)
                    }
                    4 => {
                        let c = m.cmp(blk, pred::IUGE, pool[4], pool[5]);
                        m.select(blk, c, a, b)
                    }
                    5 => {
                        let off = m.i32(((next() % 4) as u32) * 4);
                        let r = m.call(blk, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
                        m.extract(blk, r, 0)
                    }
                    6 => m.call(blk, f_bin, vec![op_bin, a, b]),
                    _ => {
                        let p = m.element(blk, live_tbl, c1);
                        m.load(blk, p)
                    }
                };
                local.push(v);
            }
            let last_v = *local.last().unwrap();
            let w1 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let w2 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let sum = m.bin(blk, Bin::Add, w1, w2);
            if bi == 0 && seed.is_multiple_of(2) {
                let p = m.element(blk, lds, c0);
                m.store(blk, p, sum);
            }
            branch_out[bi] = sum;
            m.terminate(blk, Term::Br(b_join));
        }

        // Duplicate phis in join block -> REUSE deduplicates them.
        let p1 = m.phi(b_join, i32t);
        let p2 = m.phi(b_join, i32t);
        m.set_phi(p1, vec![(branch_out[0], b_then), (branch_out[1], b_else)]);
        m.set_phi(p2, vec![(branch_out[1], b_else), (branch_out[0], b_then)]);
        let joined = m.bin(b_join, Bin::Add, p1, p2);
        // Constant branch on some seeds to exercise prune().
        if seed.is_multiple_of(3) {
            let always = m.bool(true);
            m.terminate(b_join, Term::CondBr(always, b_loop, b_exit));
        } else {
            m.terminate(b_join, Term::Br(b_loop));
        }

        // Loop with induction phi + invariant table read.
        let l_phi = m.phi(b_loop, i32t);
        let inv_r = m.call(b_loop, f_load, vec![op_load, h_srv, c0, undef, mask15, four]);
        let inv_v = m.extract(b_loop, inv_r, 0);
        let l_next = m.bin(b_loop, Bin::Add, l_phi, inv_v);
        let l_cmp = m.cmp(b_loop, pred::IULT, l_next, c16);
        m.set_phi(l_phi, vec![(joined, b_join), (l_next, b_loop)]);
        m.terminate(b_loop, Term::CondBr(l_cmp, b_loop, b_exit));

        let exit_phi = m.phi(b_exit, i32t);
        if seed.is_multiple_of(3) {
            m.set_phi(exit_phi, vec![(joined, b_join), (l_next, b_loop)]);
        } else {
            m.set_phi(exit_phi, vec![(l_next, b_loop)]);
        }
        m.call(
            b_exit,
            f_store,
            vec![op_store, h_uav, c0, undef, exit_phi, exit_phi, exit_phi, exit_phi, mask15, four],
        );
        m.terminate(b_exit, Term::Ret);
        m
    }

    #[test]
    fn umin_folds_constants_and_bounded_values_and_keeps_unbounded() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let i16t = m.int(16);
        let void = m.void();
        let c0 = m.i32(0);
        let f_umin = m.dx_op("binary.i32", Attr::ReadNone, i32t, i32t, &[c0, c0]);
        let f_tid = m.dx_op("threadId.i32", Attr::ReadNone, i32t, i32t, &[c0]);
        let sink_ty = m.func_ty(void, vec![i32t]);
        let f_sink = m.function("sink", sink_ty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();

        let op40 = m.i32(40);
        let op93 = m.i32(93);
        let bound_2g = m.i32(0x7fff_ffc0);
        let x = m.call(b, f_tid, vec![op93, c0]);

        // 1. Both constants: UMin(128, 0x7fff_ffc0) -> 128
        let c128 = m.i32(128);
        let u_const = m.call(b, f_umin, vec![op40, c128, bound_2g]);
        m.call(b, f_sink, vec![u_const]);

        // 2. Masked value: UMin(x & 0xFFFF, 0x7fff_ffc0) -> x & 0xFFFF
        let mask16 = m.i32(0xFFFF);
        let masked = m.bin(b, Bin::And, x, mask16);
        let u_masked = m.call(b, f_umin, vec![op40, masked, bound_2g]);
        m.call(b, f_sink, vec![u_masked]);

        // 3. Shifted small value: UMin((zext(trunc(x, i16)) << 4), 0x7fff_ffc0) -> elided
        let tr = m.cast(b, Cast::Trunc, x, i16t);
        let ze = m.cast(b, Cast::ZExt, tr, i32t);
        let c4 = m.i32(4);
        let sh = m.bin(b, Bin::Shl, ze, c4);
        let u_sh = m.call(b, f_umin, vec![op40, sh, bound_2g]);
        m.call(b, f_sink, vec![u_sh]);

        // 4. LShr by 2: max value is 0x3fff_ffff <= 0x7fff_ffc0 -> elided
        let c2 = m.i32(2);
        let shr = m.bin(b, Bin::LShr, x, c2);
        let u_shr = m.call(b, f_umin, vec![op40, shr, bound_2g]);
        m.call(b, f_sink, vec![u_shr]);

        // 5. Unbounded x: UMin(x, 0x7fff_ffc0) -> MUST remain!
        let u_unb = m.call(b, f_umin, vec![op40, x, bound_2g]);
        m.call(b, f_sink, vec![u_unb]);

        // 6. Nested UMin: UMin(UMin(x, 999999), 0x7fff_ffc0) -> inner UMin only (1 UMin total for #6)
        let c_heap = m.i32(999_999);
        let inner = m.call(b, f_umin, vec![op40, x, c_heap]);
        let outer = m.call(b, f_umin, vec![op40, inner, bound_2g]);
        m.call(b, f_sink, vec![outer]);

        m.terminate(b, Term::Ret);
        m.optimise(2, &Extra::default());

        // Only u_unb and inner should survive (2 UMin calls total out of 7 emitted).
        let surviving_umins = m.blocks[0]
            .body
            .iter()
            .filter(|&&i| {
                matches!(&m.insts[i as usize].op, Op::Call(f, args) if m.is_dx_umin(*f, args).is_some())
            })
            .count();
        assert_eq!(surviving_umins, 2, "expected only unbounded UMin and inner heap UMin to survive");
    }

    #[test]
    fn med3_two_const_clamp_matches_full_formula_for_all_edge_cases() {
        // DXIL FMin/FMax skip NaNs (f32::min / f32::max in Rust IEEE 754-2008 minNum/maxNum).
        let dx_min = |a: f32, b: f32| a.min(b);
        let dx_max = |a: f32, b: f32| a.max(b);
        let full_med3 = |a: f32, b: f32, c: f32| {
            let lo = dx_min(a, b);
            let hi = dx_max(a, b);
            let t = dx_min(hi, c);
            let median = dx_max(lo, t);
            let least = dx_min(lo, c);
            if a.is_nan() || b.is_nan() || c.is_nan() { least } else { median }
        };
        let fast_med3 = |x: f32, c1: f32, c2: f32| {
            let (lo_k, hi_k) = if c1 <= c2 { (c1, c2) } else { (c2, c1) };
            dx_min(dx_max(x, lo_k), hi_k)
        };

        let xs = [
            f32::NEG_INFINITY, -1e20, -2.0, -1.0, -0.5, -f32::MIN_POSITIVE, -0.0,
            0.0, f32::MIN_POSITIVE, 0.25, 0.5, 1.0, 2.0, 1e20, f32::INFINITY,
            f32::NAN, f32::from_bits(0x7fc0_0001), f32::from_bits(0xffc0_0042),
        ];
        let pairs = [(0.0f32, 1.0f32), (1.0, 0.0), (-5.0, 5.0), (2.0, 2.0), (f32::NEG_INFINITY, 1.0)];
        for &(c1, c2) in &pairs {
            for &x in &xs {
                let fast = fast_med3(x, c1, c2);
                for (a, b, c) in [(x, c1, c2), (c1, x, c2), (c1, c2, x)] {
                    let full = full_med3(a, b, c);
                    if fast == 0.0 && full == 0.0 {
                        // DXIL FMin/FMax leave the sign of ±0.0 ties unspecified.
                        continue;
                    }
                    assert_eq!(
                        fast.to_bits(),
                        full.to_bits(),
                        "mismatch for x={x:?} ({:#x}), c1={c1}, c2={c2}",
                        x.to_bits()
                    );
                }
            }
        }
    }

    #[test]
    fn select_forward_bypasses_same_cond_select_in_guarded_chain() {
        let mut k = kit();
        let (k0, k1, k2, k3) = (k.m.i32(0), k.m.i32(1), k.m.i32(2), k.m.i32(3));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let old1 = k.m.call(k.b, k.reads, vec![k1, k1]);
        let old2 = k.m.call(k.b, k.reads, vec![k2, k2]);
        let cond = k.m.cmp(k.b, pred::NE, x, k0);
        // Inner select guarded by `cond`, consumed only by `add` which is itself guarded by `cond`.
        let inner = k.m.select(k.b, cond, x, old1);
        let sum = k.m.bin(k.b, Bin::Add, inner, k3);
        let outer = k.m.select(k.b, cond, sum, old2);
        k.m.call(k.b, k.writes, vec![outer, k0]);
        k.m.terminate(k.b, Term::Ret);

        let extra = Extra {
            passes: GUARD_RUNS,
            edge_level: 0,
            guard_level: 1,
            shift_level: 0,
        };
        k.m.optimise(ALL, &extra);
        // `inner` should be eliminated: only 1 select (`outer`) remains, reading `add(x, 3)`.
        let selects = k.m.blocks[k.b]
            .body
            .iter()
            .filter(|&&i| matches!(k.m.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects, 1, "inner same-condition select must be bypassed and dropped");
        // Verify `sum` now reads `x` directly, not `inner`.
        let has_add_x = k.m.blocks[k.b].body.iter().any(|&i| {
            matches!(k.m.insts[i as usize].op, Op::Bin(Bin::Add, a, b) if (a == x && b == k3) || (a == k3 && b == x))
        });
        assert!(has_add_x, "guarded add should read x directly");
        k.m.write().expect("a whole module");
    }

    #[test]
    fn select_forward_preserves_different_cond_or_unguarded_use() {
        let mut k = kit();
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let c1 = k.m.cmp(k.b, pred::NE, x, k0);
        let c2 = k.m.cmp(k.b, pred::NE, y, k0);
        let inner = k.m.select(k.b, c1, x, y);
        let sum = k.m.bin(k.b, Bin::Add, inner, k2);
        // Guarded by a DIFFERENT condition `c2`: must NOT bypass `inner`.
        let outer = k.m.select(k.b, c2, sum, y);
        k.m.call(k.b, k.writes, vec![outer, k0]);
        k.m.terminate(k.b, Term::Ret);

        let extra = Extra {
            passes: GUARD_RUNS,
            edge_level: 0,
            guard_level: 1,
            shift_level: 0,
        };
        k.m.optimise(ALL, &extra);
        let selects = k.m.blocks[k.b]
            .body
            .iter()
            .filter(|&&i| matches!(k.m.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects, 2, "different-condition selects must both stay");
        k.m.write().expect("a whole module");
    }

    #[test]
    fn guard_runs_splits_guarded_explicit_read_into_branch() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k139) = (k.m.i32(0), k.m.i32(1), k.m.i32(139));
        let raw_load = k.m.dx_op(
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            i32t,
            i32t,
            &[k139, k0],
        );
        let base = k.m.call(k.b, k.reads, vec![k0, k0]);
        let old = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::NE, base, k0);
        let addr = k.m.bin(k.b, Bin::Add, base, k1);
        let loaded = k.m.call(k.b, raw_load, vec![k139, addr]);
        let res = k.m.select(k.b, cond, loaded, old);
        k.m.call(k.b, k.writes, vec![res, k0]);
        k.m.terminate(k.b, Term::Ret);

        let extra = Extra {
            passes: GUARD_RUNS,
            edge_level: 0,
            guard_level: 1,
            shift_level: 0,
        };
        k.m.optimise(ALL, &extra);
        assert!(
            matches!(k.m.blocks[k.b].term, Some(Term::CondBr(c, then_b, join_b)) if c == cond && then_b != join_b),
            "guarded rawBufferLoad must be split into a conditional branch"
        );
        let Some(Term::CondBr(_, then_b, join_b)) = k.m.blocks[k.b].term else {
            unreachable!();
        };
        let V::Func(raw_load_id) = raw_load else {
            unreachable!();
        };
        assert!(
            k.m.blocks[then_b]
                .body
                .iter()
                .any(|&i| matches!(k.m.insts[i as usize].op, Op::Call(f, _) if f == raw_load_id)),
            "rawBufferLoad must be inside then block"
        );
        assert_eq!(k.m.blocks[join_b].phis.len(), 1, "join block must merge result via phi");
        k.m.check_blocks().expect("valid CFG and SSA after guard_runs");
        k.m.write().expect("a whole module");
    }

    #[test]
    fn guard_runs_never_moves_implicit_derivative_or_wave_op() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k60, k118) = (k.m.i32(0), k.m.i32(1), k.m.i32(60), k.m.i32(118));
        let sample_implicit = k.m.dx_op(
            "sample.i32",
            Attr::ReadOnly,
            i32t,
            i32t,
            &[k60, k0],
        );
        let wave_first = k.m.dx_op(
            "waveReadLaneFirst.i32",
            Attr::ReadOnly,
            i32t,
            i32t,
            &[k118, k0],
        );
        let base = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::NE, base, k0);
        let s = k.m.call(k.b, sample_implicit, vec![k60, base]);
        let r1 = k.m.select(k.b, cond, s, k1);
        let w = k.m.call(k.b, wave_first, vec![k118, r1]);
        let r2 = k.m.select(k.b, cond, w, k1);
        k.m.call(k.b, k.writes, vec![r2, k0]);
        k.m.terminate(k.b, Term::Ret);

        let extra = Extra {
            passes: GUARD_RUNS,
            edge_level: 0,
            guard_level: 2,
            shift_level: 0,
        };
        k.m.optimise(ALL, &extra);
        assert!(
            matches!(k.m.blocks[k.b].term, Some(Term::Ret)),
            "implicit-derivative sample and wave op must not be split into a per-lane branch"
        );
        k.m.write().expect("a whole module");
    }

    #[test]
    #[ignore = "requires LARP_TEST_CONTAINERS pointing at .cdxil shader containers"]
    fn validate_guard_runs_on_containers() {
        let dir = std::env::var("LARP_TEST_CONTAINERS").expect("set LARP_TEST_CONTAINERS");
        crate::emit::set_host_max_wave(32);
        crate::emit::set_host_nvidia(true);
        let hashes = [
            // All 13 LanePairs shadow compute shaders (by_hash/whole.rs):
            "be6ce5d849d51127",
            "f133e35efed2a48a",
            "20b78ee12ecdb57d",
            "ce79e9eba7ae0348",
            "fa0bd10a35bfef3c",
            "922e1d0ee1e19a85",
            "804b342cb4b9d1e9",
            "65de113e23fa4fdd",
            "466ec41d3f9d24c0",
            "56f3bf2d9388e5a7",
            "31d703207b51549a",
            "240cb516c1af0bc3",
            "1d44a723bdebbf27",
            // Other hot open-world shaders:
            "89a622617919c92a",
            "6539386abadf88c7",
            "940c2635dc1312f4",
            "2dc364df5d3278b8",
            "34fb51b8a0312e82",
            "f8425d3c03df62a0",
        ];
        let mut val = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        )
        .expect("load dxil.dll");
        for hash in hashes {
            let path = std::path::Path::new(&dir).join(format!("{hash}.cdxil"));
            if !path.exists() {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            crate::emit::phase4::PHASE4_FOR_TEST.with(|p| p.set(Some(crate::emit::phase4::Phase4::default())));
            let base = crate::emit::translate(&bytes).expect("translate base");
            crate::emit::phase4::PHASE4_FOR_TEST.with(|p| {
                p.set(Some(crate::emit::phase4::Phase4 {
                    edge_blocks: 0,
                    guard_runs: 1,
                    shift_opt: 0,
                    ..Default::default()
                }))
            });
            let mut g1 = crate::emit::translate(&bytes).expect("translate guard_runs=1");
            crate::emit::phase4::PHASE4_FOR_TEST.with(|p| {
                p.set(Some(crate::emit::phase4::Phase4 {
                    edge_blocks: 0,
                    guard_runs: 2,
                    shift_opt: 0,
                    ..Default::default()
                }))
            });
            let mut g2 = crate::emit::translate(&bytes).expect("translate guard_runs=2");
            crate::emit::phase4::PHASE4_FOR_TEST.with(|p| p.set(None));
            val.validate(&mut g1.dxil)
                .unwrap_or_else(|e| panic!("{hash} GUARD_RUNS=1 failed dxil.dll validation: {e}"));
            val.validate(&mut g2.dxil)
                .unwrap_or_else(|e| panic!("{hash} GUARD_RUNS=2 failed dxil.dll validation: {e}"));
            println!(
                "{hash}: dxil bytes {} -> G1 {} ({:+.1}%) -> G2 {} ({:+.1}%)",
                base.dxil.len(),
                g1.dxil.len(),
                100.0 * (g1.dxil.len() as f64 - base.dxil.len() as f64) / base.dxil.len() as f64,
                g2.dxil.len(),
                100.0 * (g2.dxil.len() as f64 - base.dxil.len() as f64) / base.dxil.len() as f64,
            );
        }
    }

    /// Helper: builds a realistic `SLOT_SHIFTS` (`t253, space1`) load + `in_heap` select,
    /// returning `(module, entry, slot_shift_select, umin_fn, writes_fn, slot_word)`.
    fn build_slot_shift_fixture() -> (Module, usize, V, V, V, V) {
        let mut k = kit();
        let i32t = k.m.int(32);
        let i8t = k.m.int(8);
        let i1t = k.m.int(1);
        let f32t = k.m.float();
        let i8_ptr = k.m.ptr(i8t);
        let handle = k.m.named_struct("dx.types.Handle", vec![i8_ptr]);
        let bind_ty = k.m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = k.m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let res_ret = k.m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);

        let (k0, k2, k4, k31, k40, k139, k216, k217, k_max_slot) = (
            k.m.i32(0),
            k.m.i32(2),
            k.m.i32(4),
            k.m.i32(31),
            k.m.i32(40),
            k.m.i32(139),
            k.m.i32(216),
            k.m.i32(217),
            k.m.i32(2_097_151),
        );
        let k_slot_shifts = k.m.i32(u32::from(SLOT_SHIFTS));
        let k_space = k.m.i32(ROOT_CBV_SPACE);
        let k_srv_cls = k.m.i8(0);
        let k_false = k.m.bool(false);
        let k_mask1 = k.m.i8(1);
        let k_undef = k.m.undef(i32t);
        let bind = k.m.aggregate(bind_ty, &[k_slot_shifts, k_slot_shifts, k_space, k_srv_cls]);
        let k11 = k.m.i32(11);
        let props = k.m.aggregate(props_ty, &[k11, k0]);

        let create_bind = k.m.dx_op(
            "createHandleFromBinding",
            Attr::ReadNone,
            handle,
            i32t,
            &[bind, k_slot_shifts, k_false],
        );
        let h_undef = k.m.undef(handle);
        let annotate = k.m.dx_op("annotateHandle", Attr::ReadNone, handle, i32t, &[h_undef, props]);
        let raw_load = k.m.dx_op(
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            res_ret,
            i32t,
            &[h_undef, k0, k_undef, k_mask1, k4],
        );
        let umin_fn = k.m.dx_op("binary.i32", Attr::ReadNone, i32t, i32t, &[k0, k0]);

        let slot_word = k.m.call(k.b, k.reads, vec![k0, k0]);
        let flag = k.m.bin(k.b, Bin::LShr, slot_word, k31);
        let in_heap = k.m.cmp(k.b, pred::NE, flag, k0);
        let offset = k.m.bin(k.b, Bin::Shl, slot_word, k4);
        let h_raw = k.m.call(k.b, create_bind, vec![k217, bind, k_slot_shifts, k_false]);
        let h = k.m.call(k.b, annotate, vec![k216, h_raw, props]);
        let clamped_slot = k.m.call(k.b, umin_fn, vec![k40, slot_word, k_max_slot]);
        let byte = k.m.bin(k.b, Bin::Shl, clamped_slot, k2);
        let ld = k.m.call(k.b, raw_load, vec![k139, h, byte, k_undef, k_mask1, k4]);
        let ex = k.m.extract(k.b, ld, 0);
        let bc = k.m.cast(k.b, Cast::Bitcast, ex, i32t);
        let shift = k.m.select(k.b, in_heap, offset, bc);
        let _ = i1t;
        (k.m, k.b, shift, umin_fn, k.writes, slot_word)
    }

    #[test]
    fn shift_opt_level1_elides_in_bounds_umin_and_keeps_overflowing_umin() {
        let (mut m, b, shift, umin_fn, writes, slot_word) = build_slot_shift_fixture();
        let (k40, k92, k_big, k_2g, k0, k1, k2) = (
            m.i32(40),
            m.i32(92),
            m.i32(0x20000),
            m.i32(0x7fff_ffc0),
            m.i32(0),
            m.i32(1),
            m.i32(2),
        );
        // 92 + shift <= 0x7fff_005c <= 0x7fff_ffc0 -> MUST be elided.
        let small_off = m.bin(b, Bin::Add, k92, shift);
        let clamp_small = m.call(b, umin_fn, vec![k40, small_off, k_2g]);
        // 0x20000 + shift may exceed 0x7fff_ffc0 -> MUST stay.
        let big_off = m.bin(b, Bin::Add, k_big, shift);
        let clamp_big = m.call(b, umin_fn, vec![k40, big_off, k_2g]);
        // Arbitrary dynamic offset -> MUST stay.
        let dyn_off = m.bin(b, Bin::Mul, slot_word, k92);
        let clamp_dyn = m.call(b, umin_fn, vec![k40, dyn_off, k_2g]);

        m.call(b, writes, vec![clamp_small, k0]);
        m.call(b, writes, vec![clamp_big, k1]);
        m.call(b, writes, vec![clamp_dyn, k2]);
        m.terminate(b, Term::Ret);

        let extra = Extra {
            passes: SHIFT_OPT,
            edge_level: 0,
            guard_level: 0,
            shift_level: 1,
        };
        m.optimise(ALL, &extra);
        let umin_2g_left = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| {
                matches!(&m.insts[i as usize].op, Op::Call(f, args)
                    if m.is_dx_umin(*f, args).is_some_and(|(_, b)| b == k_2g))
            })
            .count();
        assert_eq!(umin_2g_left, 2, "only the 2 potentially-overflowing 2GiB clamps may remain");
        assert!(matches!(m.blocks[b].term, Some(Term::Ret)), "level 1 must not alter CFG");
        m.check_blocks().expect("valid after SHIFT_OPT=1");
        m.write().expect("a whole module");
    }

    #[test]
    fn shift_opt_level2_guards_slot_shifts_load_and_elides_umin() {
        let (mut m, b, shift, umin_fn, writes, _) = build_slot_shift_fixture();
        let (k40, k92, k_2g, k0) = (m.i32(40), m.i32(92), m.i32(0x7fff_ffc0), m.i32(0));
        let small_off = m.bin(b, Bin::Add, k92, shift);
        let clamp_small = m.call(b, umin_fn, vec![k40, small_off, k_2g]);
        m.call(b, writes, vec![clamp_small, k0]);
        m.terminate(b, Term::Ret);

        let extra = Extra {
            passes: SHIFT_OPT,
            edge_level: 0,
            guard_level: 0,
            shift_level: 2,
        };
        m.optimise(ALL, &extra);
        // Entry block must branch on `in_heap` to skip `SLOT_SHIFTS` load.
        let Some(Term::CondBr(_, join_b, read_b)) = m.blocks[b].term else {
            panic!("SHIFT_OPT=2 must branch around SLOT_SHIFTS load");
        };
        assert!(
            m.blocks[read_b].body.iter().any(|&i| m.is_slot_shifts_raw_load(i)),
            "SLOT_SHIFTS rawBufferLoad must live inside the !in_heap branch"
        );
        assert_eq!(m.blocks[join_b].phis.len(), 1, "join block must merge shift via phi");
        let umin_2g_left: usize = m
            .blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter(|&&i| {
                matches!(&m.insts[i as usize].op, Op::Call(f, args)
                    if m.is_dx_umin(*f, args).is_some_and(|(_, b)| b == k_2g))
            })
            .count();
        assert_eq!(umin_2g_left, 0, "in-bounds 2GiB clamp must still be elided through the shift phi");
        m.check_blocks().expect("valid after SHIFT_OPT=2");
        m.write().expect("a whole module");
    }

    #[test]
    #[ignore = "requires LARP_TEST_CONTAINERS and D3D12 GPU"]
    fn validate_shift_opt_on_containers() {
        let dir = std::env::var("LARP_TEST_CONTAINERS").expect("set LARP_TEST_CONTAINERS");
        crate::emit::set_host_max_wave(32);
        crate::emit::set_host_nvidia(true);
        let hashes = [
            "89a622617919c92a",
            "6539386abadf88c7",
            "be6ce5d849d51127",
            "940c2635dc1312f4",
            "2dc364df5d3278b8",
            "34fb51b8a0312e82",
            "f8425d3c03df62a0",
            "f133e35efed2a48a",
            "20b78ee12ecdb57d",
        ];
        let mut val = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        )
        .expect("load dxil.dll");
        let host = crate::emit::host::Host::new().ok();
        for hash in hashes {
            let path = std::path::Path::new(&dir).join(format!("{hash}.cdxil"));
            if !path.exists() {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            crate::emit::phase4::PHASE4_FOR_TEST.with(|p| p.set(Some(crate::emit::phase4::Phase4::default())));
            let base = crate::emit::translate(&bytes).expect("translate base");
            crate::emit::phase4::PHASE4_FOR_TEST.with(|p| {
                p.set(Some(crate::emit::phase4::Phase4 {
                    edge_blocks: 0,
                    guard_runs: 0,
                    shift_opt: 1,
                    ..Default::default()
                }))
            });
            let mut s1 = crate::emit::translate(&bytes).expect("translate shift_opt=1");
            crate::emit::phase4::PHASE4_FOR_TEST.with(|p| {
                p.set(Some(crate::emit::phase4::Phase4 {
                    edge_blocks: 0,
                    guard_runs: 0,
                    shift_opt: 2,
                    ..Default::default()
                }))
            });
            let mut s2 = crate::emit::translate(&bytes).expect("translate shift_opt=2");
            crate::emit::phase4::PHASE4_FOR_TEST.with(|p| p.set(None));
            val.validate(&mut s1.dxil)
                .unwrap_or_else(|e| panic!("{hash} SHIFT_OPT=1 failed dxil.dll validation: {e}"));
            val.validate(&mut s2.dxil)
                .unwrap_or_else(|e| panic!("{hash} SHIFT_OPT=2 failed dxil.dll validation: {e}"));
            let mut gpu_note = String::new();
            if let Some(h) = &host
                && s1.stage == crate::native::HwStage::Cs
            {
                h.compute_pipeline(&s1)
                    .unwrap_or_else(|e| panic!("{hash} SHIFT_OPT=1 CreateComputePipelineState failed: {e}"));
                h.compute_pipeline(&s2)
                    .unwrap_or_else(|e| panic!("{hash} SHIFT_OPT=2 CreateComputePipelineState failed: {e}"));
                gpu_note = " [D3D12 PSO OK]".to_owned();
            }
            println!(
                "{hash}: dxil bytes {} -> S1 {} ({:+.1}%) -> S2 {} ({:+.1}%){gpu_note}",
                base.dxil.len(),
                s1.dxil.len(),
                100.0 * (s1.dxil.len() as f64 - base.dxil.len() as f64) / base.dxil.len() as f64,
                s2.dxil.len(),
                100.0 * (s2.dxil.len() as f64 - base.dxil.len() as f64) / base.dxil.len() as f64,
            );
        }
    }
}
