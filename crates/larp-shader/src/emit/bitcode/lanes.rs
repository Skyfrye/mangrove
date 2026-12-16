//! What the lanes of a mesh program share (`LARP_MESHVS`, count mode).
//!
//! A mesh program runs one lane per vertex and primitive of its group. A vertex shader runs
//! one lane alone. Whether a mesh program can be drawn as a vertex shader depends on what its
//! lanes read of each other, and the only such read the title's mesh programs make is the
//! read of the first lane (`waveReadLaneFirst`). This analysis says, for a finished module,
//! what each first-lane read takes:
//!
//! - every value gets a [`LaneLevel`]: the same for the whole group, the same within a
//!   console wave, or the lane's own;
//! - every block gets the level of the branches that decide whether a lane runs it;
//! - a read whose operand is the same within the wave is the lane's own value
//!   ([`LaneClass::Plain`]); a read of a lane's own value that every lane of the wave reaches
//!   or none does needs the first lane's value computed again ([`LaneClass::Companion`]); the
//!   same under a branch the lanes take differently has no first lane known before the
//!   program runs ([`LaneClass::LaneGuarded`]).
//!
//! It changes nothing: no translation asks for it but under [`capture`], which only
//! [`super::super::mesh_lane_class`] enters.
//!
//! The levels follow data and, for phis, control: a phi takes the level of the branches that
//! choose between its inputs. A value that is no phi takes its operands' level alone, also
//! under a branch the lanes take differently: every lane that computes it computes the same.
//! Whether such a lane is the wave's first is what [`FirstRead::guarded`] says.

use std::cell::{Cell, RefCell};

use super::{Bin, Module, Op, Term, V, for_each_operand, successors};

/// How far a value is shared between the lanes of a mesh group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LaneLevel {
    /// The same in every lane of the group.
    Group,
    /// The same in every lane of a console wave.
    Wave,
    /// The lane's own.
    Lane,
}

/// What a mesh program's first-lane reads take: the worst of its reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LaneClass {
    /// Only values that are the same within the wave: each read is its operand.
    Plain,
    /// A lane's own value, read where every lane of the wave runs or none.
    Companion,
    /// A lane's own value, read under a branch the lanes take differently.
    LaneGuarded,
    /// No vertex form, and why.
    No(&'static str),
}

impl LaneClass {
    /// Worse classes are greater.
    fn rank(self) -> u8 {
        match self {
            LaneClass::Plain => 0,
            LaneClass::Companion => 1,
            LaneClass::LaneGuarded => 2,
            LaneClass::No(_) => 3,
        }
    }

    /// The worse of two classes (the first, if they are as bad).
    pub fn worst(self, other: LaneClass) -> LaneClass {
        if other.rank() > self.rank() { other } else { self }
    }

    /// One letter: `A` plain, `B` companion, `C` lane-guarded, `-` none.
    pub fn letter(self) -> char {
        match self {
            LaneClass::Plain => 'A',
            LaneClass::Companion => 'B',
            LaneClass::LaneGuarded => 'C',
            LaneClass::No(_) => '-',
        }
    }

    /// `plain`, `companion`, `lane-guarded` or `no`.
    pub fn word(self) -> &'static str {
        match self {
            LaneClass::Plain => "plain",
            LaneClass::Companion => "companion",
            LaneClass::LaneGuarded => "lane-guarded",
            LaneClass::No(_) => "no",
        }
    }

    /// Why there is no vertex form (empty for the classes that have one).
    pub fn reason(self) -> &'static str {
        match self {
            LaneClass::No(why) => why,
            _ => "",
        }
    }
}

/// A first-lane read of the module.
// (the call and the operand are for the vertex form, a later part)
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FirstRead {
    /// The call of `waveReadLaneFirst`.
    pub call: V,
    /// What it reads.
    pub operand: V,
    /// The operand's level.
    pub level: LaneLevel,
    /// Whether the read sits under a branch the lanes of a wave take differently.
    pub guarded: bool,
    /// Whether the read sits in a loop: a companion pass keeps one value for each read, so
    /// it cannot stand for a read of a lane's own value that runs once a round
    /// ([`Module::two_pass`]).
    pub looped: bool,
}

impl FirstRead {
    pub fn class(&self) -> LaneClass {
        match (self.level, self.guarded) {
            (LaneLevel::Lane, true) => LaneClass::LaneGuarded,
            (LaneLevel::Lane, false) => LaneClass::Companion,
            _ => LaneClass::Plain,
        }
    }
}

/// [`Module::lane_levels`]'s answer.
// (the levels and the blocks' control levels are for the vertex form, a later part)
#[allow(dead_code)]
pub(crate) struct Lanes {
    /// By instruction number ([`Lanes::level`]).
    levels: Vec<LaneLevel>,
    /// By block: the highest level of the branches that decide whether a lane runs it.
    pub control: Vec<LaneLevel>,
    /// The first-lane reads, in the blocks' order.
    pub reads: Vec<FirstRead>,
    /// The worst of the reads, or what the code has that no vertex form can have.
    pub class: LaneClass,
}

impl Lanes {
    #[allow(dead_code)]
    pub fn level(&self, v: V) -> LaneLevel {
        match v {
            V::Inst(i) => self.levels[i as usize],
            _ => LaneLevel::Group,
        }
    }
}

/// What the lowering knows of a mesh program beside its code, for [`found`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MeshCounts {
    /// Declared maxima and the threads of a group.
    pub max_vertices: u32,
    pub max_primitives: u32,
    pub threads: u32,
    /// The console wave: 32 or 64 lanes.
    pub wave: u32,
    /// First-lane reads: all, those of a lane's own value, and of those the ones under a
    /// branch the lanes take differently.
    pub reads: u32,
    pub lane_reads: u32,
    pub guarded_reads: u32,
    /// Of the reads of a lane's own value outside such a branch, those in a loop.
    pub loop_reads: u32,
}

/// `LARP_LANE_GUARDS`: a file the analysis appends each guarded read's branches to. A tool's
/// note; nothing translated changes with it.
fn guards_file() -> Option<&'static str> {
    static FILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| std::env::var("LARP_LANE_GUARDS").ok().filter(|v| !v.is_empty())).as_deref()
}

thread_local! {
    /// Set by [`capture`]: the console wave's bits.
    static WANTED: Cell<Option<u32>> = const { Cell::new(None) };
    static FOUND: RefCell<Option<(LaneClass, MeshCounts)>> = const { RefCell::new(None) };
}

/// The console wave's bits if this thread translates under [`capture`].
pub(crate) fn wanted() -> Option<u32> {
    WANTED.get()
}

/// The lowering's word on the module it is about to write (the last one written stands).
pub(crate) fn found(class: LaneClass, counts: MeshCounts) {
    FOUND.with(|f| *f.borrow_mut() = Some((class, counts)));
}

/// Runs `f` with mesh modules analysed as they are written, for a console wave of
/// `1 << wave_bits` lanes: `f`'s result and what the last module written was found to be.
pub(crate) fn capture<R>(wave_bits: u32, f: impl FnOnce() -> R) -> (R, Option<(LaneClass, MeshCounts)>) {
    struct Restore(Option<u32>);
    impl Drop for Restore {
        fn drop(&mut self) {
            WANTED.set(self.0);
        }
    }
    let _was = Restore(WANTED.replace(Some(wave_bits)));
    FOUND.with(|f| f.borrow_mut().take());
    let r = f();
    (r, FOUND.with(|f| f.borrow_mut().take()))
}

/// `LARP_LANE_LOOPS=<file>`: a tool's note of the first-lane reads of every module written
/// (any stage) that are used for nothing but a test of equality with other values: the
/// reads of a loop over lanes of equal value. One line a module that has a first-lane read:
/// hash, DXIL program kind, first-lane reads, those used for equality alone, and the calls
/// of the `sample`, `textureLoad` and `bufferLoad` families in the blocks of those.
/// Nothing translated changes with it.
fn loops_file() -> Option<&'static str> {
    static FILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FILE.get_or_init(|| std::env::var("LARP_LANE_LOOPS").ok().filter(|v| !v.is_empty())).as_deref()
}

/// Whether the tool's note is asked for.
pub(crate) fn loops_noted() -> bool {
    loops_file().is_some()
}

/// The note's line of what `LARP_SHADER_LANE_LOOP`'s pass found in the module being
/// lowered: `L`, hash, stage, `on` or `dry`, loops taken, loops left, the reasons.
pub(crate) fn note_lane_loops(mesh: bool, threads: bool, on: bool, found: &super::lane_loop::LaneLoops) {
    let Some(path) = loops_file() else { return };
    if found.taken == 0 && found.left.is_empty() {
        return;
    }
    let stage = if mesh { "mesh" } else if threads { "compute" } else { "other" };
    let line = format!(
        "L\t{:016x}\t{stage}\t{}\t{}\t{}\t{}\n",
        super::super::by_hash::current_hash(),
        if on { "on" } else { "dry" },
        found.taken,
        found.left.len(),
        found.left.join("; ")
    );
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

pub(crate) fn note_loops(m: &Module, kind: u32) {
    let Some(path) = loops_file() else {
        return;
    };
    let name = |f: u32| m.funcs.get(f as usize).and_then(|f| f.name.strip_prefix("dx.op.")).unwrap_or("");
    let reads: Vec<u32> = (0..m.insts.len() as u32).filter(|&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if name(*f).starts_with(FIRST))).collect();
    if reads.is_empty() {
        return;
    }
    let mut users: Vec<Vec<u32>> = vec![Vec::new(); m.insts.len()];
    for i in 0..m.insts.len() as u32 {
        for_each_operand(&m.insts[i as usize].op, |v| {
            if let V::Inst(x) = v {
                users[x as usize].push(i);
            }
        });
    }
    // a branch on the read itself is a use that is no equality test
    let mut branched = vec![false; m.insts.len()];
    for b in &m.blocks {
        if let Some(Term::CondBr(V::Inst(c), ..)) = b.term {
            branched[c as usize] = true;
        }
    }
    let equality_alone = |r: u32| {
        let mut stack = vec![r];
        let mut seen = std::collections::HashSet::new();
        let mut tests = 0;
        while let Some(x) = stack.pop() {
            if !seen.insert(x) {
                continue;
            }
            if branched[x as usize] || users[x as usize].is_empty() {
                return false;
            }
            for &u in &users[x as usize] {
                match &m.insts[u as usize].op {
                    Op::Cmp(p, ..) if *p == super::pred::EQ => tests += 1,
                    Op::Cast(..) | Op::Bin(Bin::Or | Bin::Shl, ..) => stack.push(u),
                    _ => return false,
                }
            }
        }
        tests > 0
    };
    let equal: Vec<u32> = reads.iter().copied().filter(|&r| equality_alone(r)).collect();
    let mut calls = std::collections::BTreeMap::<String, u32>::new();
    for b in &m.blocks {
        if !b.body.iter().any(|i| equal.contains(i)) {
            continue;
        }
        for &i in &b.body {
            if let Op::Call(f, _) = &m.insts[i as usize].op {
                let name = name(*f).split('.').next().unwrap_or("");
                if name.starts_with("sample") || name.starts_with("textureLoad") || name.starts_with("textureGather") || name.starts_with("calculateLOD") {
                    *calls.entry(name.to_owned()).or_default() += 1;
                }
            }
        }
    }
    let calls = calls.iter().map(|(n, k)| format!("{n}:{k}")).collect::<Vec<_>>().join(",");
    let line = format!("{:016x}\t{kind}\t{}\t{}\t{calls}\n", super::super::by_hash::current_hash(), reads.len(), equal.len());
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// A set of blocks.
#[derive(Clone)]
struct Bits(Vec<u64>);

impl Bits {
    fn full(n: usize) -> Bits {
        Bits(vec![u64::MAX; n.div_ceil(64)])
    }
    fn has(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 != 0
    }
    fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }
}

/// The names (after `dx.op.`) of calls a vertex form cannot have, with the reason.
const REFUSED: &[(&str, &str)] = &[
    ("quadReadLaneAt", "a quad read"),
    ("waveActiveBallot", "a lane ballot"),
    ("waveActiveOp", "a reduction over the wave"),
    ("waveActiveBit", "a reduction over the wave"),
    ("waveAllTrue", "a test of every lane"),
    ("waveAnyTrue", "a test of any lane"),
    ("wavePrefixOp", "a prefix sum over the wave"),
    ("waveReadLaneAt", "a read of another lane"),
    ("wave", "a wave operation"),
    ("quad", "a quad operation"),
    ("barrier", "a barrier"),
    ("atomic", "an atomic"),
    ("bufferStore", "a store"),
    ("rawBufferStore", "a store"),
    ("textureStore", "a store"),
    ("storePrimitiveOutput", "per-primitive outputs"),
];

const FIRST: &str = "waveReadLaneFirst";

impl Module {
    /// The `dx.op` name of the function `f`, without the prefix; empty for any other.
    fn dx_name(&self, f: u32) -> &str {
        self.funcs[f as usize].name.strip_prefix("dx.op.").unwrap_or("")
    }

    /// The levels of the module's values, the control level of its blocks and its first-lane
    /// reads, for a console wave of `1 << wave_bits` lanes.
    ///
    /// - Constants, globals and `groupId` are the group's. The thread's ids are the lane's.
    /// - The flat thread id shifted right by `wave_bits` or more, masked without its low
    ///   `wave_bits` bits, or divided by a multiple of the wave, is the wave's.
    /// - A first-lane read is the group's if its operand is, else the wave's.
    /// - Any other operation, a load among them, has the highest level of its operands.
    /// - A phi has the highest level of its inputs and of the branches that choose between
    ///   them: those from which its block is reached before the first block every way from
    ///   the branch passes, that block included (an early return's is the program's end, a
    ///   loop exit's is the code after the loop, so both count).
    /// - A block's control level is the highest level of the branches it is reached from
    ///   before that first common block.
    pub(crate) fn lane_levels(&self, wave_bits: u32) -> Lanes {
        let n = self.blocks.len();
        let exit = n;
        let succs = |b: usize| successors(self.blocks[b].term);
        // The blocks the entry reaches, in the order found.
        let mut reached = vec![false; n];
        let mut order = Vec::new();
        if n > 0 {
            reached[0] = true;
            order.push(0usize);
            let mut k = 0;
            while k < order.len() {
                for &s in succs(order[k]).iter() {
                    if !reached[s] {
                        reached[s] = true;
                        order.push(s);
                    }
                }
                k += 1;
            }
        }
        // Post-dominators: `pdom[b]` holds every block (and the exit) that each way from `b`
        // to the program's end passes, `b` itself among them.
        let mut pdom: Vec<Bits> = (0..=n).map(|_| Bits::full(n + 1)).collect();
        pdom[exit] = Bits(vec![0; (n + 1).div_ceil(64)]);
        pdom[exit].set(exit);
        let mut changed = true;
        while changed {
            changed = false;
            for &b in order.iter().rev() {
                let s = succs(b);
                let mut new = match s.first() {
                    Some(&first) => {
                        let mut new = pdom[first].clone();
                        for &other in &s[1..] {
                            for (w, o) in new.0.iter_mut().zip(&pdom[other].0) {
                                *w &= o;
                            }
                        }
                        new
                    }
                    None => pdom[exit].clone(),
                };
                new.set(b);
                if new.0 != pdom[b].0 {
                    pdom[b] = new;
                    changed = true;
                }
            }
        }
        // A branch's region: the blocks reached from it before a block every way from it
        // passes (`inside`), and the first such blocks (`edge`).
        let region = |a: usize| -> (Vec<usize>, Vec<usize>) {
            let (mut inside, mut edge) = (Vec::new(), Vec::new());
            let mut seen = vec![false; n + 1];
            let mut stack: Vec<usize> = succs(a).to_vec();
            if stack.is_empty() {
                stack.push(exit);
            }
            while let Some(x) = stack.pop() {
                if std::mem::replace(&mut seen[x], true) || x == exit {
                    continue;
                }
                if x != a && pdom[a].has(x) {
                    edge.push(x);
                    continue;
                }
                inside.push(x);
                let s = succs(x);
                if s.is_empty() {
                    stack.push(exit);
                }
                stack.extend(s.iter());
            }
            (inside, edge)
        };
        let branches: Vec<(usize, V)> = order
            .iter()
            .filter_map(|&b| match self.blocks[b].term {
                Some(Term::CondBr(c, t, f)) if t != f => Some((b, c)),
                _ => None,
            })
            .collect();
        let mut regions: Vec<Option<(Vec<usize>, Vec<usize>)>> = vec![None; branches.len()];

        let mut levels = vec![LaneLevel::Group; self.insts.len()];
        let mut control = vec![LaneLevel::Group; n];
        let mut choice = vec![LaneLevel::Group; n];
        let wave = 1u64.checked_shl(wave_bits).unwrap_or(0);
        loop {
            let mut changed = false;
            for &b in &order {
                let block = &self.blocks[b];
                for &i in block.phis.iter().chain(&block.body) {
                    let of = |v: V| match v {
                        V::Inst(i) => levels[i as usize],
                        _ => LaneLevel::Group,
                    };
                    let thread = |v: V| match v {
                        V::Inst(i) => {
                            matches!(&self.insts[i as usize].op, Op::Call(f, _) if self.dx_name(*f).starts_with("flattenedThreadIdInGroup"))
                        }
                        _ => false,
                    };
                    let op = &self.insts[i as usize].op;
                    let mut level = LaneLevel::Group;
                    for_each_operand(op, |v| level = level.max(of(v)));
                    match op {
                        Op::Phi(_) => level = level.max(choice[b]),
                        Op::Call(f, args) => {
                            let name = self.dx_name(*f);
                            if name.starts_with("flattenedThreadIdInGroup")
                                || name.starts_with("threadIdInGroup")
                                || name.starts_with("threadId")
                            {
                                level = LaneLevel::Lane;
                            } else if name.starts_with("groupId") {
                                level = LaneLevel::Group;
                            } else if name.starts_with(FIRST) {
                                level = args.get(1).map_or(LaneLevel::Group, |&x| of(x)).min(LaneLevel::Wave);
                            }
                        }
                        Op::Bin(Bin::LShr, x, k) if thread(*x) => {
                            if self.int_value(*k).is_some_and(|k| (k as u64 & 0xffff_ffff) >= u64::from(wave_bits)) {
                                level = LaneLevel::Wave;
                            }
                        }
                        Op::Bin(Bin::UDiv, x, k) if thread(*x) => {
                            if self.int_value(*k).is_some_and(|k| {
                                let k = k as u64 & 0xffff_ffff;
                                wave != 0 && k != 0 && k % wave == 0
                            }) {
                                level = LaneLevel::Wave;
                            }
                        }
                        Op::Bin(Bin::And, x, k) | Op::Bin(Bin::And, k, x) if thread(*x) => {
                            if self.int_value(*k).is_some_and(|k| wave != 0 && k as u64 & (wave - 1) == 0) {
                                level = LaneLevel::Wave;
                            }
                        }
                        _ => {}
                    }
                    if level > levels[i as usize] {
                        levels[i as usize] = level;
                        changed = true;
                    }
                }
            }
            for (k, &(a, cond)) in branches.iter().enumerate() {
                let level = match cond {
                    V::Inst(i) => levels[i as usize],
                    _ => LaneLevel::Group,
                };
                if level == LaneLevel::Group {
                    continue;
                }
                let (inside, edge) = regions[k].get_or_insert_with(|| region(a));
                for &b in inside.iter() {
                    if level > control[b] {
                        control[b] = level;
                        changed = true;
                    }
                }
                for &b in inside.iter().chain(edge.iter()) {
                    if level > choice[b] {
                        choice[b] = level;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let mut reads = Vec::new();
        let mut refused: Option<&'static str> = None;
        let mut refuse = |why: &'static str| {
            refused.get_or_insert(why);
        };
        for &b in &order {
            let block = &self.blocks[b];
            for &i in block.phis.iter().chain(&block.body) {
                let op = &self.insts[i as usize].op;
                // A global that is no constant table is memory the group shares.
                for_each_operand(op, |v| {
                    if let V::Global(g) = v
                        && self.globals[g as usize].init.is_none()
                    {
                        refuse("group-shared memory");
                    }
                });
                match op {
                    Op::Store(..) => refuse("a store"),
                    Op::AtomicRmw(..) | Op::CmpXchg(..) => refuse("an atomic"),
                    Op::Call(f, args) => {
                        let name = self.dx_name(*f);
                        if name.starts_with(FIRST) {
                            let operand = args.get(1).copied().unwrap_or(V::Inst(i));
                            let level = match operand {
                                V::Inst(x) => levels[x as usize],
                                _ => LaneLevel::Group,
                            };
                            reads.push(FirstRead {
                                call: V::Inst(i),
                                operand,
                                level,
                                guarded: control[b] == LaneLevel::Lane,
                                looped: self.in_loop(b),
                            });
                        } else if let Some(&(_, why)) = REFUSED.iter().find(|(prefix, _)| name.starts_with(prefix)) {
                            refuse(why);
                        }
                    }
                    _ => {}
                }
            }
        }
        let class = match refused {
            Some(why) => LaneClass::No(why),
            None => reads.iter().fold(LaneClass::Plain, |c, r| c.worst(r.class())),
        };
        if let Some(path) = guards_file() {
            // (a tool's note, `LARP_LANE_GUARDS=<file>`: the branches around each guarded read)
            let mut text = String::new();
            for r in reads.iter().filter(|r| r.guarded && r.level == LaneLevel::Lane) {
                let V::Inst(call) = r.call else { continue };
                let Some(at) = order.iter().copied().find(|&b| self.blocks[b].body.contains(&call)) else { continue };
                text.push_str(&format!("{:016x}\tread {}", super::super::by_hash::current_hash(), self.shape(r.operand, &levels, 3)));
                for (k, &(a, cond)) in branches.iter().enumerate() {
                    let lane = matches!(cond, V::Inst(i) if levels[i as usize] == LaneLevel::Lane);
                    let Some((inside, _)) = &regions[k] else { continue };
                    if !lane || !inside.contains(&at) {
                        continue;
                    }
                    let Some(Term::CondBr(_, t, f)) = self.blocks[a].term else { continue };
                    // the side the read is on: reached from it inside the region
                    let from = |start: usize| {
                        let mut seen = vec![false; n];
                        let mut stack = vec![start];
                        while let Some(x) = stack.pop() {
                            if !inside.contains(&x) || std::mem::replace(&mut seen[x], true) {
                                continue;
                            }
                            if x == at {
                                return true;
                            }
                            stack.extend(succs(x).iter());
                        }
                        false
                    };
                    let side = match (from(t), from(f)) {
                        (true, false) => "T",
                        (false, true) => "F",
                        _ => "TF",
                    };
                    text.push_str(&format!("\t{side}: {}", self.shape(cond, &levels, 5)));
                }
                text.push('\n');
            }
            if !text.is_empty() {
                use std::io::Write;
                if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = file.write_all(text.as_bytes());
                }
            }
        }
        Lanes { levels, control, reads, class }
    }

    /// A value's making in a few words, for the guards' note: `g`, `w` or `l` (its level)
    /// before an operation, to `depth` operations deep.
    fn shape(&self, v: V, levels: &[LaneLevel], depth: u32) -> String {
        let V::Inst(i) = v else {
            return self.int_value(v).map_or_else(|| "k".to_owned(), |k| k.to_string());
        };
        let level = match levels[i as usize] {
            LaneLevel::Group => 'g',
            LaneLevel::Wave => 'w',
            LaneLevel::Lane => 'l',
        };
        let op = &self.insts[i as usize].op;
        let name = match op {
            Op::Bin(b, ..) => format!("{b:?}"),
            Op::Cast(c, _) => format!("{c:?}"),
            Op::Cmp(p, ..) => format!("cmp{p}"),
            Op::Select(..) => "select".to_owned(),
            Op::Extract(_, k) => format!("x{k}"),
            Op::Call(f, _) => self.dx_name(*f).split('.').next().unwrap_or("").to_owned(),
            Op::Phi(_) => "phi".to_owned(),
            Op::Gep(..) => "gep".to_owned(),
            Op::Load(_) => "load".to_owned(),
            _ => "other".to_owned(),
        };
        if depth == 0 || matches!(op, Op::Phi(_) | Op::Call(..)) {
            return format!("{level}:{name}");
        }
        let mut inner = Vec::new();
        for_each_operand(op, |x| inner.push(self.shape(x, levels, depth - 1)));
        format!("{level}:{name}({})", inner.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Ty, pred};
    use super::*;

    /// A module under construction with the calls the tests need.
    struct B {
        m: Module,
        i32t: Ty,
    }

    impl B {
        fn new() -> B {
            let mut m = Module::default();
            let i32t = m.int(32);
            let entry = m.new_block();
            assert_eq!(entry, 0);
            B { m, i32t }
        }
        fn op(&mut self, block: usize, name: &str, code: u32, args: &[V]) -> V {
            let i32t = self.i32t;
            let f = self.m.dx_op(name, Attr::ReadNone, i32t, i32t, args);
            let mut all = vec![self.m.i32(code)];
            all.extend(args);
            self.m.call(block, f, all)
        }
        fn thread(&mut self, block: usize) -> V {
            self.op(block, "flattenedThreadIdInGroup.i32", 96, &[])
        }
        fn group(&mut self, block: usize) -> V {
            let z = self.m.i32(0);
            self.op(block, "groupId.i32", 94, &[z])
        }
        fn first(&mut self, block: usize, x: V) -> V {
            self.op(block, "waveReadLaneFirst.i32", 118, &[x])
        }
        /// `thread & 63`: the lane's own.
        fn lane(&mut self, block: usize) -> V {
            let t = self.thread(block);
            let k = self.m.i32(63);
            self.m.bin(block, Bin::And, t, k)
        }
        fn lanes(&self) -> Lanes {
            self.m.lane_levels(6)
        }
    }

    #[test]
    fn the_thread_above_the_wave_is_the_waves() {
        let mut b = B::new();
        let t = b.thread(0);
        let (k6, k5, k7) = (b.m.i32(6), b.m.i32(5), b.m.i32(7));
        let high = b.m.bin(0, Bin::LShr, t, k6);
        let higher = b.m.bin(0, Bin::LShr, t, k7);
        let low = b.m.bin(0, Bin::LShr, t, k5);
        let mask = b.m.i32(!63);
        let base = b.m.bin(0, Bin::And, t, mask);
        let base2 = b.m.bin(0, Bin::And, mask, t);
        let k63 = b.m.i32(63);
        let lane = b.m.bin(0, Bin::And, t, k63);
        let (k128, k96) = (b.m.i32(128), b.m.i32(96));
        let slot = b.m.bin(0, Bin::UDiv, t, k128);
        let part = b.m.bin(0, Bin::UDiv, t, k96);
        let g = b.group(0);
        let sum = b.m.bin(0, Bin::Add, g, high);
        let both = b.m.bin(0, Bin::Add, sum, lane);
        // (derived from a wave value, not from the thread: no rule, the operand's level)
        let again = b.m.bin(0, Bin::LShr, high, k6);
        b.m.terminate(0, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.level(t), LaneLevel::Lane);
        assert_eq!(l.level(high), LaneLevel::Wave);
        assert_eq!(l.level(higher), LaneLevel::Wave);
        assert_eq!(l.level(low), LaneLevel::Lane);
        assert_eq!(l.level(base), LaneLevel::Wave);
        assert_eq!(l.level(base2), LaneLevel::Wave);
        assert_eq!(l.level(lane), LaneLevel::Lane);
        assert_eq!(l.level(slot), LaneLevel::Wave);
        assert_eq!(l.level(part), LaneLevel::Lane);
        assert_eq!(l.level(g), LaneLevel::Group);
        assert_eq!(l.level(sum), LaneLevel::Wave);
        assert_eq!(l.level(both), LaneLevel::Lane);
        assert_eq!(l.level(again), LaneLevel::Wave);
        assert_eq!(l.level(k6), LaneLevel::Group);
        assert_eq!(l.class, LaneClass::Plain);
        assert!(l.reads.is_empty());
        // A console wave of 32 lanes: a shift by 5 is the wave's too.
        assert_eq!(b.m.lane_levels(5).level(low), LaneLevel::Wave);
    }

    #[test]
    fn a_read_of_a_wave_value_is_plain() {
        let mut b = B::new();
        let t = b.thread(0);
        let k6 = b.m.i32(6);
        let w = b.m.bin(0, Bin::LShr, t, k6);
        let r = b.first(0, w);
        let g = b.group(0);
        let rg = b.first(0, g);
        b.m.terminate(0, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.class, LaneClass::Plain);
        assert_eq!(l.reads.len(), 2);
        assert_eq!(l.reads[0], FirstRead { call: r, operand: w, level: LaneLevel::Wave, guarded: false, looped: false });
        assert_eq!(l.level(r), LaneLevel::Wave);
        assert_eq!(l.level(rg), LaneLevel::Group);
    }

    #[test]
    fn a_read_of_a_lane_value_in_straight_code_is_a_companion() {
        let mut b = B::new();
        let x = b.lane(0);
        let r = b.first(0, x);
        let k = b.m.i32(1);
        let after = b.m.bin(0, Bin::Add, r, k);
        b.m.terminate(0, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.class, LaneClass::Companion);
        assert_eq!(l.reads, [FirstRead { call: r, operand: x, level: LaneLevel::Lane, guarded: false, looped: false }]);
        // (what is read is the same in the wave)
        assert_eq!(l.level(after), LaneLevel::Wave);
    }

    /// `if (cond) { read(x) }` with the join after it; the read's call, the value before
    /// the branch and the blocks (then, join).
    fn guarded(b: &mut B, cond: V, x: V) -> (V, usize, usize) {
        let (then, join) = (b.m.new_block(), b.m.new_block());
        b.m.terminate(0, Term::CondBr(cond, then, join));
        let r = b.first(then, x);
        b.m.terminate(then, Term::Br(join));
        b.m.terminate(join, Term::Ret);
        (r, then, join)
    }

    #[test]
    fn the_same_read_under_a_lane_branch_is_lane_guarded() {
        let mut b = B::new();
        let x = b.lane(0);
        let k = b.m.i32(7);
        let cond = b.m.cmp(0, pred::IULT, x, k);
        let (r, then, join) = guarded(&mut b, cond, x);
        let l = b.lanes();
        assert_eq!(l.class, LaneClass::LaneGuarded);
        assert_eq!(l.reads, [FirstRead { call: r, operand: x, level: LaneLevel::Lane, guarded: true, looped: false }]);
        assert_eq!(l.control[then], LaneLevel::Lane);
        assert_eq!(l.control[join], LaneLevel::Group);
        assert_eq!(l.control[0], LaneLevel::Group);
    }

    #[test]
    fn a_read_under_a_wave_or_group_branch_is_a_companion() {
        for wave in [true, false] {
            let mut b = B::new();
            let x = b.lane(0);
            let k = b.m.i32(7);
            let c = if wave {
                let t = b.thread(0);
                let k6 = b.m.i32(6);
                b.m.bin(0, Bin::LShr, t, k6)
            } else {
                b.group(0)
            };
            let cond = b.m.cmp(0, pred::IULT, c, k);
            let (_, then, _) = guarded(&mut b, cond, x);
            let l = b.lanes();
            assert_eq!(l.class, LaneClass::Companion, "wave {wave}");
            assert!(!l.reads[0].guarded);
            assert_eq!(l.control[then], if wave { LaneLevel::Wave } else { LaneLevel::Group });
        }
    }

    #[test]
    fn a_plain_read_under_a_lane_branch_stays_plain() {
        // Every lane that gets there reads the same: the first of them has it too.
        let mut b = B::new();
        let x = b.lane(0);
        let k = b.m.i32(7);
        let cond = b.m.cmp(0, pred::IULT, x, k);
        let g = b.group(0);
        let (then, join) = (b.m.new_block(), b.m.new_block());
        b.m.terminate(0, Term::CondBr(cond, then, join));
        // (computed under the branch from what the group shares: still the group's)
        let k3 = b.m.i32(3);
        let inside = b.m.bin(then, Bin::Mul, g, k3);
        let r = b.first(then, inside);
        b.m.terminate(then, Term::Br(join));
        b.m.terminate(join, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.class, LaneClass::Plain);
        assert_eq!(l.reads, [FirstRead { call: r, operand: inside, level: LaneLevel::Group, guarded: true, looped: false }]);
    }

    #[test]
    fn a_read_after_a_lane_dependent_early_return_is_lane_guarded() {
        let mut b = B::new();
        let x = b.lane(0);
        let k = b.m.i32(7);
        let cond = b.m.cmp(0, pred::IULT, x, k);
        let (out, on) = (b.m.new_block(), b.m.new_block());
        b.m.terminate(0, Term::CondBr(cond, out, on));
        b.m.terminate(out, Term::Ret);
        let r = b.first(on, x);
        // further on, behind a branch of the group's: still behind the return
        let (more, end) = (b.m.new_block(), b.m.new_block());
        let g = b.group(on);
        let cg = b.m.cmp(on, pred::EQ, g, k);
        b.m.terminate(on, Term::CondBr(cg, more, end));
        let r2 = b.first(more, x);
        b.m.terminate(more, Term::Br(end));
        b.m.terminate(end, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.class, LaneClass::LaneGuarded);
        assert_eq!(l.reads.iter().map(|r| (r.call, r.guarded)).collect::<Vec<_>>(), [(r, true), (r2, true)]);
        assert_eq!(l.control[on], LaneLevel::Lane);
        assert_eq!(l.control[end], LaneLevel::Lane);
        assert_eq!(l.control[0], LaneLevel::Group);
    }

    #[test]
    fn a_loop_the_lanes_leave_apart() {
        // i = 0; do { i += 1; read(i) } while (i < lane); read(i)
        let mut b = B::new();
        let x = b.lane(0);
        let (head, after) = (b.m.new_block(), b.m.new_block());
        b.m.terminate(0, Term::Br(head));
        let i = b.m.phi(head, b.i32t);
        let one = b.m.i32(1);
        let next = b.m.bin(head, Bin::Add, i, one);
        let inside = b.first(head, next);
        let cond = b.m.cmp(head, pred::IULT, next, x);
        b.m.terminate(head, Term::CondBr(cond, head, after));
        let zero = b.m.i32(0);
        b.m.set_phi(i, vec![(zero, 0), (next, head)]);
        let outside = b.first(after, next);
        b.m.terminate(after, Term::Ret);
        let l = b.lanes();
        // The counter is the group's by its inputs and the lane's by the branch that
        // chooses between them.
        assert_eq!(l.level(i), LaneLevel::Lane);
        assert_eq!(l.level(next), LaneLevel::Lane);
        assert_eq!(l.control[head], LaneLevel::Lane);
        assert_eq!(l.control[after], LaneLevel::Group);
        assert_eq!(
            l.reads,
            [
                FirstRead { call: inside, operand: next, level: LaneLevel::Lane, guarded: true, looped: true },
                FirstRead { call: outside, operand: next, level: LaneLevel::Lane, guarded: false, looped: false },
            ]
        );
        assert_eq!(l.class, LaneClass::LaneGuarded);
    }

    #[test]
    fn a_loop_the_group_leaves_together_stays_the_groups() {
        let mut b = B::new();
        let g = b.group(0);
        let (head, after) = (b.m.new_block(), b.m.new_block());
        b.m.terminate(0, Term::Br(head));
        let i = b.m.phi(head, b.i32t);
        let one = b.m.i32(1);
        let next = b.m.bin(head, Bin::Add, i, one);
        let cond = b.m.cmp(head, pred::IULT, next, g);
        b.m.terminate(head, Term::CondBr(cond, head, after));
        let zero = b.m.i32(0);
        b.m.set_phi(i, vec![(zero, 0), (next, head)]);
        let r = b.first(after, next);
        b.m.terminate(after, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.level(i), LaneLevel::Group);
        assert_eq!(l.level(r), LaneLevel::Group);
        assert_eq!(l.class, LaneClass::Plain);
    }

    #[test]
    fn a_phi_after_a_lane_branch_is_the_lanes() {
        let mut b = B::new();
        let x = b.lane(0);
        let k = b.m.i32(7);
        let cond = b.m.cmp(0, pred::IULT, x, k);
        let (then, join, last) = (b.m.new_block(), b.m.new_block(), b.m.new_block());
        b.m.terminate(0, Term::CondBr(cond, then, join));
        b.m.terminate(then, Term::Br(join));
        let phi = b.m.phi(join, b.i32t);
        let (one, two) = (b.m.i32(1), b.m.i32(2));
        b.m.set_phi(phi, vec![(one, 0), (two, then)]);
        let r = b.first(join, phi);
        b.m.terminate(join, Term::Br(last));
        // A phi past the join is chosen by nothing of the branch.
        let late = b.m.phi(last, b.i32t);
        b.m.set_phi(late, vec![(one, join)]);
        b.m.terminate(last, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.level(phi), LaneLevel::Lane);
        assert_eq!(l.level(late), LaneLevel::Group);
        // Every lane reaches the join: the read is not guarded.
        assert_eq!(l.reads, [FirstRead { call: r, operand: phi, level: LaneLevel::Lane, guarded: false, looped: false }]);
        assert_eq!(l.class, LaneClass::Companion);
    }

    #[test]
    fn a_phi_after_a_group_branch_is_the_groups() {
        let mut b = B::new();
        let g = b.group(0);
        let k = b.m.i32(7);
        let cond = b.m.cmp(0, pred::IULT, g, k);
        let (then, join) = (b.m.new_block(), b.m.new_block());
        b.m.terminate(0, Term::CondBr(cond, then, join));
        b.m.terminate(then, Term::Br(join));
        let phi = b.m.phi(join, b.i32t);
        let (one, two) = (b.m.i32(1), b.m.i32(2));
        b.m.set_phi(phi, vec![(one, 0), (two, then)]);
        b.m.terminate(join, Term::Ret);
        assert_eq!(b.lanes().level(phi), LaneLevel::Group);
    }

    #[test]
    fn quad_reads_ballots_and_writes_have_no_vertex_form() {
        let no = |build: &dyn Fn(&mut B)| {
            let mut b = B::new();
            // (a guarded read of a lane value as well: the refusal is the worse)
            let x = b.lane(0);
            b.first(0, x);
            build(&mut b);
            b.m.terminate(0, Term::Ret);
            b.lanes().class
        };
        assert_eq!(no(&|_| {}), LaneClass::Companion);
        let quad = no(&|b| {
            let x = b.lane(0);
            let k = b.m.i32(1);
            b.op(0, "quadReadLaneAt.i32", 122, &[x, k]);
        });
        assert_eq!(quad, LaneClass::No("a quad read"));
        let ballot = no(&|b| {
            let x = b.lane(0);
            b.op(0, "waveActiveBallot", 116, &[x]);
        });
        assert_eq!(ballot, LaneClass::No("a lane ballot"));
        let sum = no(&|b| {
            let x = b.lane(0);
            b.op(0, "waveActiveOp.i32", 119, &[x]);
        });
        assert_eq!(sum, LaneClass::No("a reduction over the wave"));
        let other = no(&|b| {
            b.op(0, "waveGetLaneIndex", 111, &[]);
        });
        assert_eq!(other, LaneClass::No("a wave operation"));
        let barrier = no(&|b| {
            let k = b.m.i32(1);
            b.op(0, "barrier", 80, &[k]);
        });
        assert_eq!(barrier, LaneClass::No("a barrier"));
        let store = no(&|b| {
            let k = b.m.i32(1);
            b.op(0, "rawBufferStore.i32", 140, &[k, k]);
        });
        assert_eq!(store, LaneClass::No("a store"));
        let atomic = no(&|b| {
            let k = b.m.i32(1);
            b.op(0, "atomicBinOp.i32", 78, &[k, k]);
        });
        assert_eq!(atomic, LaneClass::No("an atomic"));
        let prim = no(&|b| {
            let k = b.m.i32(1);
            b.op(0, "storePrimitiveOutput.i32", 172, &[k, k]);
        });
        assert_eq!(prim, LaneClass::No("per-primitive outputs"));
        let shared = no(&|b| {
            let i32t = b.i32t;
            let arr = b.m.array(4, i32t);
            let g = b.m.global("lds", arr, 0);
            let z = b.m.i32(0);
            let at = b.m.element(0, g, z);
            b.m.load(0, at);
        });
        assert_eq!(shared, LaneClass::No("group-shared memory"));
        // A constant table is no shared memory.
        let table = no(&|b| {
            let i32t = b.i32t;
            let arr = b.m.array(2, i32t);
            let (one, two) = (b.m.i32(1), b.m.i32(2));
            let init = b.m.aggregate(arr, &[one, two]);
            let g = b.m.constant_global("table", init);
            let z = b.m.i32(0);
            let at = b.m.element(0, g, z);
            b.m.load(0, at);
        });
        assert_eq!(table, LaneClass::Companion);
    }

    #[test]
    fn a_load_has_its_address_level() {
        let mut b = B::new();
        let x = b.lane(0);
        let g = b.group(0);
        let by_lane = b.op(0, "rawBufferLoad.i32", 139, &[g, x]);
        let by_group = b.op(0, "rawBufferLoad.i32", 139, &[g, g]);
        b.m.terminate(0, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.level(by_lane), LaneLevel::Lane);
        assert_eq!(l.level(by_group), LaneLevel::Group);
    }

    #[test]
    fn code_nothing_reaches_is_not_read() {
        let mut b = B::new();
        b.m.terminate(0, Term::Ret);
        let dead = b.m.new_block();
        let x = b.lane(dead);
        b.first(dead, x);
        let k = b.m.i32(1);
        b.op(dead, "barrier", 80, &[k]);
        b.m.terminate(dead, Term::Ret);
        let l = b.lanes();
        assert_eq!(l.class, LaneClass::Plain);
        assert!(l.reads.is_empty());
    }

    #[test]
    fn capture_keeps_the_last_word_and_ends_with_the_call() {
        assert_eq!(wanted(), None);
        let (r, found_in) = capture(6, || {
            assert_eq!(wanted(), Some(6));
            found(LaneClass::Plain, MeshCounts::default());
            found(LaneClass::Companion, MeshCounts { reads: 2, ..MeshCounts::default() });
            7
        });
        assert_eq!(r, 7);
        assert_eq!(found_in, Some((LaneClass::Companion, MeshCounts { reads: 2, ..MeshCounts::default() })));
        assert_eq!(wanted(), None);
        assert_eq!(capture(5, || ()).1, None);
    }

    #[test]
    fn the_worst_class_stands() {
        use LaneClass::*;
        assert_eq!(Plain.worst(Companion), Companion);
        assert_eq!(LaneGuarded.worst(Companion), LaneGuarded);
        assert_eq!(No("a").worst(No("b")), No("a"));
        assert_eq!(Companion.worst(No("b")), No("b"));
        assert_eq!([Plain.letter(), Companion.letter(), LaneGuarded.letter(), No("x").letter()], ['A', 'B', 'C', '-']);
    }
}
