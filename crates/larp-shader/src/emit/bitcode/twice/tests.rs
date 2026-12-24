//! Tests of [`Module::two_pass`] on hand-made modules. (Not one of `larp_shader::sources()`:
//! a test changed here moves no kept translation.)
//!
//! Most of them run the modules: a small interpreter gives the marked body the meaning the
//! passes are to have (the mesh form's: a lane for the primitive, a lane for its corner,
//! and with a companion a first lane before each), and the module [`Module::two_pass`] made
//! must store the same outputs for every vertex id, before the clean-up and after it.

use std::collections::BTreeMap;

use super::super::opt::{self, Extra};
use super::super::{Cast, Const, pred};
use super::*;

/// The bits of the NaN the tests' NaN block stores.
const NAN: u32 = 0x7fc0_0000;

/// A module with `main` and its first block.
fn module() -> Module {
    let mut m = Module::default();
    let void = m.void();
    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);
    assert_eq!(m.new_block(), 0);
    m
}

fn dx(m: &mut Module, block: usize, name: &str, attr: Attr, ret: Ty, code: u32, args: &[V]) -> V {
    let i32t = m.int(32);
    let f = m.dx_op(name, attr, ret, i32t, args);
    let mut all = vec![m.i32(code)];
    all.extend(args);
    m.call(block, f, all)
}

/// `storeOutput` of an integer to column `col` of output `id` (0 is the position).
fn store(m: &mut Module, block: usize, id: u32, col: u8, v: V) {
    let void = m.void();
    let args = [m.i32(id), m.i32(0), m.i8(col), v];
    dx(m, block, "storeOutput.i32", Attr::NoUnwind, void, 5, &args);
}

/// The four columns of the position: `v`, `v + 1`, ...
fn place(m: &mut Module, block: usize, v: V) {
    for col in 0..4u8 {
        let x = bin(m, block, Bin::Add, v, u32::from(col));
        store(m, block, 0, col, x);
    }
}

fn bin(m: &mut Module, block: usize, op: Bin, x: V, k: u32) -> V {
    let k = m.i32(k);
    m.bin(block, op, x, k)
}

/// The word of a primitive whose corners are the threads `t`, `t + 1` and `t + 2`.
fn word(m: &mut Module, block: usize, t: V) -> V {
    let b = bin(m, block, Bin::Add, t, 1);
    let b = bin(m, block, Bin::Shl, b, 8);
    let c = bin(m, block, Bin::Add, t, 2);
    let c = bin(m, block, Bin::Shl, c, 16);
    let w = m.bin(block, Bin::Or, t, b);
    m.bin(block, Bin::Or, w, c)
}

// The plan of the tests: the vertex id is input 0; a word's bit 31 culls, its bytes name
// the corners' threads; output 0 is the position.

fn vertex(m: &mut Module, block: usize) -> V {
    let i32t = m.int(32);
    let args = [m.i32(0), m.i32(0), m.i8(0), m.undef(i32t)];
    dx(m, block, "loadInput.i32", Attr::ReadNone, i32t, 4, &args)
}

fn corner_of(m: &mut Module, block: usize, word: V, vid: V) -> (V, V) {
    let top = bin(m, block, Bin::LShr, word, 31);
    let zero = m.i32(0);
    let culled = m.cmp(block, pred::NE, top, zero);
    let corner = bin(m, block, Bin::URem, vid, 3);
    let shift = bin(m, block, Bin::Mul, corner, 8);
    let x = m.bin(block, Bin::LShr, word, shift);
    (culled, bin(m, block, Bin::And, x, 0xff))
}

fn nan_block(m: &mut Module, block: usize) {
    for col in 0..4 {
        let k = m.i32(NAN);
        store(m, block, 0, col, k);
    }
}

fn output(m: &Module, name: &str, args: &[V]) -> Kind {
    if !name.starts_with("dx.op.storeOutput") {
        Kind::Other
    } else if m.int_value(args[1]) == Some(0) {
        Kind::Position
    } else {
        Kind::Output
    }
}

fn passes(m: &mut Module, companion: Option<u32>) -> Result<Passes, &'static str> {
    passes_as(m, companion, false)
}

fn passes_as(m: &mut Module, companion: Option<u32>, one_companion: bool) -> Result<Passes, &'static str> {
    m.two_pass(Plan {
        vertex: &mut vertex,
        corner_of: &mut corner_of,
        nan_block: &mut nan_block,
        output: &output,
        companion,
        one_companion,
        indexed: false,
        word: None,
    })
}

/// The value of `v`, a value made of integer arithmetic, compares and selects alone, with
/// the values `known` given: for tests of straight-line code elsewhere in the crate.
pub(crate) fn eval(m: &Module, v: V, known: &[(V, u32)]) -> u32 {
    if let Some(&(_, x)) = known.iter().find(|k| k.0 == v) {
        return x;
    }
    let get = |v: V| eval(m, v, known);
    match v {
        V::Const(c) => match &m.consts[c as usize].1 {
            Const::Int(x) => *x as u32,
            other => panic!("{other:?} read"),
        },
        V::Inst(i) => match &m.insts[i as usize].op {
            Op::Bin(op, x, y) => {
                let (x, y) = (get(*x), get(*y));
                match op {
                    Bin::Add => x.wrapping_add(y),
                    Bin::UDiv => x / y,
                    Bin::URem => x % y,
                    Bin::Shl => x.wrapping_shl(y),
                    Bin::LShr => x.wrapping_shr(y),
                    Bin::And => x & y,
                    Bin::Or => x | y,
                    Bin::Xor => x ^ y,
                    other => panic!("{other:?}"),
                }
            }
            Op::Cmp(p, x, y) => {
                let (x, y) = (get(*x), get(*y));
                u32::from(match *p {
                    pred::EQ => x == y,
                    pred::NE => x != y,
                    pred::IULT => x < y,
                    pred::IUGE => x >= y,
                    pred::SLT => (x as i32) < (y as i32),
                    other => panic!("compare {other}"),
                })
            }
            Op::Select(c, t, f) => {
                if get(*c) & 1 != 0 { get(*t) } else { get(*f) }
            }
            _ => panic!("an instruction the tests' arithmetic does not know"),
        },
        other => panic!("{other:?} read"),
    }
}

/// What one run stored and marked.
#[derive(Default)]
struct Run {
    /// (output, column, value), in the order stored.
    stores: Vec<(u32, u32, u32)>,
    /// The word of the last primitive marker run.
    word: Option<u32>,
    /// The primitive count marked, if it was.
    count: Option<u32>,
    /// Per first-lane marker run (its instruction): its operand at the last run.
    firsts: Vec<(u32, u32)>,
}

/// The lane a marked body runs as.
struct Lane<'a> {
    thread: u32,
    /// What the first-lane markers give (zero for one not listed); `None`: their operand.
    firsts: Option<&'a [(u32, u32)]>,
}

/// Runs the module for vertex id `vid`. A marker without `lane` panics.
fn run(m: &Module, vid: u32, lane: Option<&Lane<'_>>) -> Run {
    let mut vals = vec![0u32; m.insts.len()];
    let val = |vals: &[u32], v: V| match v {
        V::Inst(i) => vals[i as usize],
        V::Const(c) => match &m.consts[c as usize].1 {
            Const::Int(x) => *x as u32,
            Const::Float(bits) => *bits,
            Const::Half(bits) => u32::from(*bits),
            Const::Undef => 0,
            Const::Aggregate(_) => panic!("an aggregate"),
        },
        other => panic!("{other:?} read"),
    };
    let mut out = Run::default();
    let (mut b, mut prev) = (0usize, usize::MAX);
    for _ in 0..100_000 {
        let block = &m.blocks[b];
        let joined: Vec<u32> = block
            .phis
            .iter()
            .map(|&p| {
                let Op::Phi(incoming) = &m.insts[p as usize].op else { panic!("no join") };
                let from = incoming.iter().find(|x| x.1 == prev).expect("a join without its edge");
                val(&vals, from.0)
            })
            .collect();
        for (&p, x) in block.phis.iter().zip(joined) {
            vals[p as usize] = x;
        }
        for &i in &block.body {
            let inst = &m.insts[i as usize];
            let x = match &inst.op {
                Op::Bin(op, x, y) => {
                    let (x, y) = (val(&vals, *x), val(&vals, *y));
                    match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::UDiv => x / y,
                        Bin::URem => x % y,
                        Bin::Shl => x.wrapping_shl(y),
                        Bin::LShr => x.wrapping_shr(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        other => panic!("{other:?}"),
                    }
                }
                Op::Cmp(p, x, y) => {
                    let (x, y) = (val(&vals, *x), val(&vals, *y));
                    u32::from(match *p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        other => panic!("compare {other}"),
                    })
                }
                Op::Select(c, t, f) => {
                    if val(&vals, *c) & 1 != 0 { val(&vals, *t) } else { val(&vals, *f) }
                }
                Op::Call(f, args) => {
                    let name = m.funcs[*f as usize].name.as_str();
                    if name.starts_with("dx.op.loadInput") {
                        vid
                    } else if name.starts_with("dx.op.storeOutput") {
                        out.stores.push((val(&vals, args[1]), val(&vals, args[3]), val(&vals, args[4])));
                        0
                    } else if name == THREAD {
                        lane.expect("a thread marker left").thread
                    } else if name == PRIM {
                        lane.expect("a primitive marker left");
                        out.word = Some(val(&vals, args[0]));
                        0
                    } else if name == COUNT {
                        lane.expect("a count marker left");
                        out.count = Some(val(&vals, args[0]));
                        0
                    } else if name.starts_with(FIRST) {
                        let lane = lane.expect("a first-lane marker left");
                        let x = val(&vals, args[0]);
                        out.firsts.retain(|f| f.0 != i);
                        out.firsts.push((i, x));
                        match lane.firsts {
                            None => x,
                            // (a read the wave's first lane did not run: the lane's own)
                            Some(kept) => kept.iter().find(|f| f.0 == i).map_or(x, |f| f.1),
                        }
                    } else {
                        panic!("a call of {name}")
                    }
                }
                other => panic!("{other:?}"),
            };
            let bit = m.types[inst.ty.0 as usize] == TypeDef::Int(1);
            vals[i as usize] = if bit { x & 1 } else { x };
        }
        prev = b;
        b = match block.term.expect("a block without an end") {
            Term::Ret => return out,
            Term::Br(t) => t,
            Term::CondBr(c, t, f) => {
                if val(&vals, c) & 1 != 0 { t } else { f }
            }
        };
    }
    panic!("the run does not end")
}

/// The outputs as they stand after the stores.
fn stands(stores: &[(u32, u32, u32)]) -> BTreeMap<(u32, u32), u32> {
    stores.iter().map(|&(id, col, x)| ((id, col), x)).collect()
}

/// What the vertex `vid` is by the marked body: the mesh form's meaning.
fn meant(marked: &Module, vid: u32, companion: Option<u32>) -> BTreeMap<(u32, u32), u32> {
    let lane = |thread: u32| match companion {
        None => run(marked, vid, Some(&Lane { thread, firsts: None })),
        Some(bits) => {
            let first = run(marked, vid, Some(&Lane { thread: thread & !((1 << bits) - 1), firsts: None }));
            run(marked, vid, Some(&Lane { thread, firsts: Some(&first.firsts) }))
        }
    };
    let nan = || (0..4).map(|col| ((0, col), NAN));
    // (the count is the first lane's)
    if run(marked, vid, Some(&Lane { thread: 0, firsts: None })).count.is_some_and(|n| vid / 3 >= n) {
        return nan().collect();
    }
    let Some(word) = lane(vid / 3).word else { return nan().collect() };
    if word >> 31 != 0 {
        return nan().collect();
    }
    let vertex = lane(word >> (8 * (vid % 3)) & 0xff);
    let mut stand = stands(&vertex.stores);
    if !vertex.stores.iter().any(|s| s.0 == 0) {
        stand.extend(nan());
    }
    stand
}

/// The instructions of the blocks the entry reaches.
fn size(m: &Module) -> usize {
    let reached = m.reached();
    m.blocks.iter().enumerate().filter(|(b, _)| reached[*b]).map(|(_, b)| b.phis.len() + b.body.len()).sum()
}

/// The calls, in reached blocks, of functions whose name starts so.
fn calls(m: &Module, prefix: &str) -> usize {
    let reached = m.reached();
    m.blocks
        .iter()
        .enumerate()
        .filter(|(b, _)| reached[*b])
        .flat_map(|(_, b)| &b.body)
        .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.starts_with(prefix)))
        .count()
}

/// Builds the body twice, turns one into passes and compares them over the vertex ids of
/// `lanes` primitives, as made and after the clean-up. Returns the marked body, the cleaned
/// module and what the passes are. With a companion, also with `one_companion`.
fn proven(build: &dyn Fn(&mut Module), companion: Option<u32>, lanes: u32) -> (Module, Module, Passes) {
    if companion.is_some() {
        proven_as(build, companion, lanes, true);
    }
    proven_as(build, companion, lanes, false)
}

fn proven_as(build: &dyn Fn(&mut Module), companion: Option<u32>, lanes: u32, one: bool) -> (Module, Module, Passes) {
    let mut marked = module();
    build(&mut marked);
    assert!(!marked.no_markers_left());
    let mut made = module();
    build(&mut made);
    let did = passes_as(&mut made, companion, one).expect("passes");
    for cleaned in [false, true] {
        if cleaned {
            made.optimise(opt::ALL, &Extra::default());
        }
        assert!(made.no_markers_left(), "cleaned: {cleaned}");
        made.check_blocks().unwrap();
        made.write().expect("bitcode");
        for vid in 0..lanes * 3 {
            let got = stands(&run(&made, vid, None).stores);
            assert_eq!(got, meant(&marked, vid, companion), "vertex {vid}, cleaned: {cleaned}, one: {one}");
        }
    }
    (marked, made, did)
}

/// thread -> word -> position and one more output, in one block. Thread 5 is culled.
fn straight(m: &mut Module) {
    let t = m.mark_thread(0);
    let w = word(m, 0, t);
    let five = m.i32(5);
    let is5 = m.cmp(0, pred::EQ, t, five);
    let (top, zero) = (m.i32(0x8000_0000), m.i32(0));
    let cull = m.select(0, is5, top, zero);
    let w = m.bin(0, Bin::Or, w, cull);
    m.mark_prim(0, w);
    let p = bin(m, 0, Bin::Mul, t, 10);
    place(m, 0, p);
    let x = bin(m, 0, Bin::Add, t, 100);
    store(m, 0, 1, 0, x);
    m.terminate(0, Term::Ret);
}

#[test]
fn a_straight_body_runs_twice() {
    let (marked, made, did) = proven(&straight, None, 8);
    assert_eq!(did, Passes { copies: 2, early: None, position_tested: false });
    // Vertex 7 is corner 1 of primitive 2: thread 3.
    let got = stands(&run(&made, 7, None).stores);
    assert_eq!(got[&(0, 0)], 30);
    assert_eq!(got[&(0, 3)], 33);
    assert_eq!(got[&(1, 0)], 103);
    // Primitive 5 is culled: nothing but the NaN position.
    let got = run(&made, 16, None).stores;
    assert_eq!(got, (0..4).map(|col| (0, col, NAN)).collect::<Vec<_>>());
    // The body's five stores once (the vertex pass) and the NaN block's four.
    assert_eq!(calls(&marked, "dx.op.storeOutput"), 5);
    assert_eq!(calls(&made, "dx.op.storeOutput"), 9);
}

/// The form of an indexed draw: vertex id `v` is lane `v`. Its outputs are what the lane
/// stores in the marked body, with and without a companion, as made and after the clean-up.
#[test]
fn an_indexed_draws_vertex_is_its_lane() {
    for companion in [None, Some(2)] {
        let build = |m: &mut Module| {
            let t = m.mark_thread(0);
            let twice = bin(m, 0, Bin::Mul, t, 2);
            let first = m.mark_first(0, twice);
            let count = m.i32(3);
            m.mark_count(0, count);
            let w = word(m, 0, t);
            m.mark_prim(0, w);
            let p = m.bin(0, Bin::Add, first, t);
            store(m, 0, 1, 0, p);
            // lanes past the fourth have no position
            let (yes, end) = (m.new_block(), m.new_block());
            let four = m.i32(4);
            let few = m.cmp(0, pred::IULT, t, four);
            m.terminate(0, Term::CondBr(few, yes, end));
            place(m, yes, p);
            m.terminate(yes, Term::Br(end));
            m.terminate(end, Term::Ret);
        };
        let mut marked = module();
        build(&mut marked);
        let mut made = module();
        build(&mut made);
        let did = made
            .two_pass(Plan {
                vertex: &mut vertex,
                corner_of: &mut |_, _, _, _| panic!("no word is read"),
                nan_block: &mut nan_block,
                output: &output,
                companion,
                one_companion: true,
                indexed: true,
                word: None,
            })
            .expect("passes");
        assert_eq!(did, Passes { copies: 1 + u32::from(companion.is_some()), early: None, position_tested: true });
        for cleaned in [false, true] {
            if cleaned {
                made.optimise(opt::ALL, &Extra::default());
            }
            assert!(made.no_markers_left());
            made.check_blocks().unwrap();
            made.write().expect("bitcode");
            for lane in 0..8u32 {
                let firsts = companion.map(|bits| run(&marked, 0, Some(&Lane { thread: lane & !((1 << bits) - 1), firsts: None })).firsts);
                let meant = run(&marked, 0, Some(&Lane { thread: lane, firsts: firsts.as_deref() })).stores;
                let mut meant = stands(&meant);
                if lane >= 4 {
                    meant.extend((0..4).map(|col| ((0, col), NAN)));
                }
                assert_eq!(stands(&run(&made, lane, None).stores), meant, "lane {lane}, companion {companion:?}, cleaned {cleaned}");
            }
        }
    }
}

#[test]
fn the_primitive_pass_stores_nothing() {
    let mut m = module();
    straight(&mut m);
    passes(&mut m, None).unwrap();
    // Block 0 leads into the primitive pass; from there to the test of the word no block
    // stores an output.
    let mut b = 0;
    let mut seen = 0;
    while let Some(Term::Br(next)) = m.blocks[b].term {
        b = next;
        seen += m.blocks[b].body.len();
        assert!(!m.blocks[b].body.iter().any(|&i| {
            matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.starts_with("dx.op.storeOutput"))
        }));
    }
    assert!(seen > 0);
    assert!(matches!(m.blocks[b].term, Some(Term::CondBr(..))));
}

/// A group of `n` primitives, the count behind a branch that comes together again, and a
/// first-lane read before it: the title's shape.
fn counted(m: &mut Module, n: u32) {
    let (arm, known, rest, join) = (m.new_block(), m.new_block(), m.new_block(), m.new_block());
    let i32t = m.int(32);
    let t = m.mark_thread(0);
    let x = bin(m, 0, Bin::Mul, t, 7);
    let f = m.mark_first(0, x);
    let zero = m.i32(0);
    let c = m.cmp(0, pred::EQ, f, zero);
    m.terminate(0, Term::CondBr(c, arm, known));
    let y = bin(m, arm, Bin::Add, f, n);
    m.terminate(arm, Term::Br(known));
    let count = m.phi(known, i32t);
    let k = m.i32(n);
    m.set_phi(count, vec![(k, 0), (y, arm)]);
    m.mark_count(known, count);
    // (a lane past the count exports no primitive, as on the console)
    let live = m.cmp(known, pred::IULT, t, count);
    m.terminate(known, Term::CondBr(live, rest, join));
    let w = word(m, rest, t);
    m.mark_prim(rest, w);
    m.terminate(rest, Term::Br(join));
    place(m, join, t);
    store(m, join, 1, 0, f);
    m.terminate(join, Term::Ret);
}

#[test]
fn a_vertex_past_the_count_leaves_before_the_passes() {
    for n in [0, 1, 5, 8, 200] {
        for companion in [None, Some(2)] {
            let (_, made, did) = proven(&|m| counted(m, n), companion, 8);
            assert!(did.early.is_some(), "{n} {companion:?}");
            assert_eq!(did.copies, if companion.is_some() { 4 } else { 2 });
            // Past the count nothing is stored but the NaN position.
            if n < 8 {
                let got = run(&made, 3 * n + 1, None).stores;
                assert_eq!(got, (0..4).map(|col| (0, col, NAN)).collect::<Vec<_>>(), "{n}");
            }
        }
    }
}

/// A loop with an iteration limit before the count, as the title's search for a group's
/// instance: a lane the limit stops leaves the program and does nothing.
#[test]
fn a_loop_limit_before_the_count_ends_without_primitives() {
    let build = |stop: u32| {
        move |m: &mut Module| {
            let (head, latch, gone, on, known) = (m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block());
            let i32t = m.int(32);
            let t = m.mark_thread(0);
            m.terminate(0, Term::Br(head));
            let i = m.phi(head, i32t);
            let next = bin(m, head, Bin::Add, i, 1);
            let four = m.i32(4);
            let found = m.cmp(head, pred::IUGE, next, four);
            m.terminate(head, Term::CondBr(found, on, latch));
            let limit = m.i32(stop);
            let over = m.cmp(latch, pred::IUGE, next, limit);
            m.terminate(latch, Term::CondBr(over, gone, head));
            m.limited_latch(latch);
            let zero = m.i32(0);
            m.set_phi(i, vec![(zero, 0), (next, latch)]);
            m.terminate(gone, Term::Ret);
            let count = bin(m, on, Bin::Add, next, 1);
            m.mark_count(on, count);
            m.terminate(on, Term::Br(known));
            let w = word(m, known, t);
            m.mark_prim(known, w);
            place(m, known, t);
            m.terminate(known, Term::Ret);
        }
    };
    // Found in the fourth round: five primitives.
    let (_, made, did) = proven(&build(9), None, 8);
    assert!(did.early.is_some());
    // Vertex 4 is corner 1 of primitive 1: thread 2. Vertex 15 is of the sixth.
    assert_eq!(stands(&run(&made, 4, None).stores)[&(0, 0)], 2);
    assert_eq!(stands(&run(&made, 15, None).stores)[&(0, 0)], NAN);
    // Stopped in the second: none.
    let (_, made, did) = proven(&build(2), None, 8);
    assert!(did.early.is_some());
    assert_eq!(run(&made, 0, None).stores, (0..4).map(|col| (0, col, NAN)).collect::<Vec<_>>());
}

#[test]
fn a_count_not_every_way_passes_is_not_used() {
    // The first lanes return before the count.
    let build = |m: &mut Module| {
        let (gone, on) = (m.new_block(), m.new_block());
        let t = m.mark_thread(0);
        let one = m.i32(1);
        let c = m.cmp(0, pred::IULT, t, one);
        m.terminate(0, Term::CondBr(c, gone, on));
        m.terminate(gone, Term::Ret);
        let four = m.i32(4);
        m.mark_count(on, four);
        let w = word(m, on, t);
        m.mark_prim(on, w);
        place(m, on, t);
        m.terminate(on, Term::Ret);
    };
    let mut m = module();
    build(&mut m);
    let did = passes(&mut m, None).unwrap();
    assert!(did.early.is_none());
    assert!(m.no_markers_left());
    m.check_blocks().unwrap();
    // In a loop: which round's?
    let looped = |m: &mut Module| {
        let (head, exit) = (m.new_block(), m.new_block());
        let i32t = m.int(32);
        let t = m.mark_thread(0);
        m.terminate(0, Term::Br(head));
        let i = m.phi(head, i32t);
        m.mark_count(head, i);
        let next = bin(m, head, Bin::Add, i, 1);
        let four = m.i32(4);
        let more = m.cmp(head, pred::IULT, next, four);
        m.terminate(head, Term::CondBr(more, head, exit));
        let zero = m.i32(0);
        m.set_phi(i, vec![(zero, 0), (next, head)]);
        let w = word(m, exit, t);
        m.mark_prim(exit, w);
        place(m, exit, t);
        m.terminate(exit, Term::Ret);
    };
    let mut m = module();
    looped(&mut m);
    assert!(passes(&mut m, None).unwrap().early.is_none());
    m.check_blocks().unwrap();
}

/// A primitive only from odd threads.
fn one_arm(m: &mut Module) {
    let (yes, join) = (m.new_block(), m.new_block());
    let t = m.mark_thread(0);
    let odd = bin(m, 0, Bin::And, t, 1);
    let zero = m.i32(0);
    let c = m.cmp(0, pred::NE, odd, zero);
    m.terminate(0, Term::CondBr(c, yes, join));
    let w = word(m, yes, t);
    m.mark_prim(yes, w);
    m.terminate(yes, Term::Br(join));
    place(m, join, t);
    m.terminate(join, Term::Ret);
}

#[test]
fn a_primitive_from_one_arm_only() {
    let (_, made, did) = proven(&one_arm, None, 8);
    assert_eq!(did.copies, 2);
    // Primitive 2 has none; primitive 3 has corners 3, 4, 5.
    assert_eq!(run(&made, 6, None).stores[0], (0, 0, NAN));
    assert_eq!(stands(&run(&made, 11, None).stores)[&(0, 0)], 5);
}

/// `thread & 3` rounds of a loop, each with a primitive marker: the last stands.
fn looped(m: &mut Module) {
    let (head, body, exit) = (m.new_block(), m.new_block(), m.new_block());
    let i32t = m.int(32);
    let t = m.mark_thread(0);
    let n = bin(m, 0, Bin::And, t, 3);
    m.terminate(0, Term::Br(head));
    let i = m.phi(head, i32t);
    let more = m.cmp(head, pred::IULT, i, n);
    m.terminate(head, Term::CondBr(more, body, exit));
    let w = word(m, body, t);
    let w = m.bin(body, Bin::Add, w, i);
    m.mark_prim(body, w);
    let next = bin(m, body, Bin::Add, i, 1);
    m.terminate(body, Term::Br(head));
    m.limited_latch(body);
    let zero = m.i32(0);
    m.set_phi(i, vec![(zero, 0), (next, body)]);
    place(m, exit, t);
    store(m, exit, 1, 0, i);
    m.terminate(exit, Term::Ret);
}

#[test]
fn a_primitive_inside_a_loop() {
    let (_, made, _) = proven(&looped, None, 8);
    // Primitive 4 runs no round: none. Primitive 3 runs three: corner 0 is thread 3 + 2.
    assert_eq!(run(&made, 12, None).stores[0], (0, 0, NAN));
    assert_eq!(stands(&run(&made, 9, None).stores)[&(0, 0)], 5);
}

#[test]
fn loop_limits_are_the_copies() {
    let mut m = module();
    looped(&mut m);
    assert_eq!(m.limited.len(), 1);
    passes(&mut m, None).unwrap();
    // One latch per copy, each a block that branches back, and none of the emptied body.
    assert_eq!(m.limited.len(), 2);
    let reached = m.reached();
    for &b in &m.limited {
        assert!(reached[b] && matches!(m.blocks[b].term, Some(Term::Br(_))));
    }
}

#[test]
fn of_two_primitives_on_one_way_the_last_stands() {
    let build = |m: &mut Module| {
        let next = m.new_block();
        let t = m.mark_thread(0);
        let w = word(m, 0, t);
        m.mark_prim(0, w);
        let other = bin(m, 0, Bin::Add, w, 1);
        m.mark_prim(0, other);
        m.terminate(0, Term::Br(next));
        // (and thread 2's third, in a later block)
        let (third, end) = (m.new_block(), m.new_block());
        let two = m.i32(2);
        let c = m.cmp(next, pred::EQ, t, two);
        m.terminate(next, Term::CondBr(c, third, end));
        let w3 = bin(m, third, Bin::Add, w, 3);
        m.mark_prim(third, w3);
        m.terminate(third, Term::Br(end));
        place(m, end, t);
        m.terminate(end, Term::Ret);
    };
    let (_, made, _) = proven(&build, None, 6);
    assert_eq!(stands(&run(&made, 3, None).stores)[&(0, 0)], 2);
    assert_eq!(stands(&run(&made, 6, None).stores)[&(0, 0)], 5);
}

/// A first-lane read of `thread * 7`, stored beside the position.
fn first_read(m: &mut Module) {
    let t = m.mark_thread(0);
    let x = bin(m, 0, Bin::Mul, t, 7);
    let f = m.mark_first(0, x);
    let w = word(m, 0, t);
    m.mark_prim(0, w);
    place(m, 0, t);
    store(m, 0, 1, 0, f);
    m.terminate(0, Term::Ret);
}

#[test]
fn a_first_lane_read_without_a_companion_is_its_operand() {
    let (_, made, did) = proven(&first_read, None, 8);
    assert_eq!(did.copies, 2);
    // Vertex 16: corner 1 of primitive 5, thread 6.
    assert_eq!(stands(&run(&made, 16, None).stores)[&(1, 0)], 42);
}

#[test]
fn a_first_lane_read_with_a_companion_is_the_first_lanes() {
    // A wave of four lanes: thread 6's first lane is thread 4.
    let (_, made, did) = proven(&first_read, Some(2), 8);
    assert_eq!(did.copies, 4);
    let got = stands(&run(&made, 16, None).stores);
    assert_eq!(got[&(1, 0)], 28);
    assert_eq!(got[&(0, 0)], 6);
}

#[test]
fn a_companion_keeps_a_read_under_a_branch_and_a_read_of_a_read() {
    let build = |m: &mut Module| {
        let (arm, join) = (m.new_block(), m.new_block());
        let i32t = m.int(32);
        let t = m.mark_thread(0);
        let x = bin(m, 0, Bin::Mul, t, 7);
        // (the second wave alone reads)
        let wave = bin(m, 0, Bin::LShr, t, 2);
        let one = m.i32(1);
        let c = m.cmp(0, pred::EQ, wave, one);
        // The word depends on a read too: the primitive pass needs its companion.
        let low = bin(m, 0, Bin::And, t, 3);
        let f0 = m.mark_first(0, low);
        let base = m.bin(0, Bin::Sub, t, f0);
        let w = word(m, 0, base);
        m.mark_prim(0, w);
        m.terminate(0, Term::CondBr(c, arm, join));
        let f = m.mark_first(arm, x);
        let y = m.bin(arm, Bin::Add, f, t);
        let ff = m.mark_first(arm, y);
        m.terminate(arm, Term::Br(join));
        let got = m.phi(join, i32t);
        let k = m.i32(1000);
        m.set_phi(got, vec![(k, 0), (ff, arm)]);
        place(m, join, t);
        store(m, join, 1, 0, got);
        m.terminate(join, Term::Ret);
    };
    let (_, made, did) = proven(&build, Some(2), 8);
    assert_eq!(did.copies, 4);
    // Primitive 6: the word's base is 6 - 0 = 6 (the first lane's `thread & 3`), corner 0
    // is thread 6, whose first lane is 4: 4 * 7 + 4.
    let got = stands(&run(&made, 18, None).stores);
    assert_eq!((got[&(0, 0)], got[&(1, 0)]), (6, 32));
    // Without a companion each read is its operand: base 6 - 2 = 4, thread 4, 4 * 7 + 4.
    let (_, made, did) = proven(&build, None, 8);
    assert_eq!(did.copies, 2);
    let got = stands(&run(&made, 18, None).stores);
    assert_eq!((got[&(0, 0)], got[&(1, 0)]), (4, 32));
}

/// A read the first lane of the wave does not run, and the thread does: the thread's own
/// operand, not nothing. (Such a read is of a value the wave's lanes share.)
#[test]
fn a_read_the_first_lane_does_not_run_is_the_lanes_own() {
    let build = |m: &mut Module| {
        let (arm, join) = (m.new_block(), m.new_block());
        let i32t = m.int(32);
        let t = m.mark_thread(0);
        // (odd lanes alone read; what they read is the same in a wave of four)
        let odd = bin(m, 0, Bin::And, t, 1);
        let one = m.i32(1);
        let c = m.cmp(0, pred::EQ, odd, one);
        let wave = bin(m, 0, Bin::LShr, t, 2);
        let shared = bin(m, 0, Bin::Add, wave, 100);
        // a read every lane runs, of the lane's own value
        let f0 = m.mark_first(0, t);
        let w = word(m, 0, t);
        m.mark_prim(0, w);
        m.terminate(0, Term::CondBr(c, arm, join));
        let f = m.mark_first(arm, shared);
        m.terminate(arm, Term::Br(join));
        let got = m.phi(join, i32t);
        let k = m.i32(7);
        m.set_phi(got, vec![(k, 0), (f, arm)]);
        place(m, join, t);
        store(m, join, 1, 0, got);
        store(m, join, 2, 0, f0);
        m.terminate(join, Term::Ret);
    };
    let (_, made, did) = proven(&build, Some(2), 8);
    assert_eq!(did.copies, 4);
    // Vertex 15: corner 0 of primitive 5, thread 5 (odd, wave 1, first lane 4, which is even).
    let got = stands(&run(&made, 15, None).stores);
    assert_eq!((got[&(0, 0)], got[&(1, 0)], got[&(2, 0)]), (5, 101, 4));
    // Vertex 12: thread 4 does not read.
    assert_eq!(stands(&run(&made, 12, None).stores)[&(1, 0)], 7);
}

#[test]
fn a_companion_without_a_read_is_not_made() {
    let (_, _, did) = proven(&straight, Some(6), 8);
    assert_eq!(did.copies, 2);
}

/// What [`Module::two_pass`] refuses, and that it leaves the module as it was.
#[test]
fn refusals_leave_the_module() {
    let refused = |build: &dyn Fn(&mut Module), companion: Option<u32>, why: &str| {
        let mut m = module();
        build(&mut m);
        let before = (m.write().unwrap(), m.blocks.len(), m.insts.len(), m.funcs.len());
        assert_eq!(passes(&mut m, companion), Err(why));
        assert_eq!((m.write().unwrap(), m.blocks.len(), m.insts.len(), m.funcs.len()), before);
    };
    refused(
        &|m| {
            let t = m.mark_thread(0);
            place(m, 0, t);
            m.terminate(0, Term::Ret);
        },
        None,
        "no primitive export",
    );
    refused(
        &|m| {
            let t = m.mark_thread(0);
            m.mark_prim(0, t);
            store(m, 0, 1, 0, t);
            m.terminate(0, Term::Ret);
        },
        None,
        "no position export",
    );
    refused(
        &|m| {
            let t = m.mark_thread(0);
            m.mark_prim(0, t);
            place(m, 0, t);
            m.terminate(0, Term::Br(0));
        },
        None,
        "no return",
    );
    // A read inside a loop: fine as its operand, refused where a companion would keep one
    // value for all rounds.
    let read_in_loop = |m: &mut Module| {
        let (head, exit) = (m.new_block(), m.new_block());
        let i32t = m.int(32);
        let t = m.mark_thread(0);
        m.mark_prim(0, t);
        m.terminate(0, Term::Br(head));
        let i = m.phi(head, i32t);
        let x = bin(m, head, Bin::And, t, 3);
        let f = m.mark_first(head, x);
        let next = bin(m, head, Bin::Add, i, 1);
        let more = m.cmp(head, pred::IULT, next, f);
        m.terminate(head, Term::CondBr(more, head, exit));
        let zero = m.i32(0);
        m.set_phi(i, vec![(zero, 0), (next, head)]);
        place(m, exit, i);
        m.terminate(exit, Term::Ret);
    };
    refused(&read_in_loop, Some(6), "a first-lane read in a loop");
    proven(&read_in_loop, None, 4);
}

#[test]
fn a_way_without_a_position_ends_in_the_nan_block() {
    // Even threads export a position; odd ones only the other output. Thread 6 returns
    // before anything.
    let build = |m: &mut Module| {
        let (on, even, odd) = (m.new_block(), m.new_block(), m.new_block());
        let t = m.mark_thread(0);
        let w = word(m, 0, t);
        m.mark_prim(0, w);
        let six = m.i32(6);
        let c = m.cmp(0, pred::EQ, t, six);
        let early = m.new_block();
        m.terminate(early, Term::Ret);
        m.terminate(0, Term::CondBr(c, early, on));
        let low = bin(m, on, Bin::And, t, 1);
        let zero = m.i32(0);
        let c = m.cmp(on, pred::EQ, low, zero);
        m.terminate(on, Term::CondBr(c, even, odd));
        place(m, even, t);
        m.terminate(even, Term::Ret);
        store(m, odd, 1, 0, t);
        m.terminate(odd, Term::Ret);
    };
    let (_, made, did) = proven(&build, None, 8);
    assert!(did.position_tested);
    // Vertex 1: thread 1, odd: its output, then the NaN position.
    assert_eq!(run(&made, 1, None).stores, vec![(1, 0, 1), (0, 0, NAN), (0, 1, NAN), (0, 2, NAN), (0, 3, NAN)]);
    assert_eq!(stands(&run(&made, 2, None).stores)[&(0, 0)], 2);
    // Vertex 18: thread 6, which returned before any export.
    assert_eq!(run(&made, 18, None).stores, (0..4).map(|col| (0, col, NAN)).collect::<Vec<_>>());
}

#[test]
fn the_clean_up_leaves_each_pass_what_it_needs() {
    // Sixty instructions feed only the outputs, a few the word.
    let build = |m: &mut Module| {
        let t = m.mark_thread(0);
        let w = word(m, 0, t);
        m.mark_prim(0, w);
        let mut x = t;
        for k in 0..60 {
            x = bin(m, 0, if k % 2 == 0 { Bin::Mul } else { Bin::Xor }, x, 3 + k);
            x = m.bin(0, Bin::Add, x, t);
        }
        place(m, 0, x);
        m.terminate(0, Term::Ret);
    };
    let mut raw = module();
    build(&mut raw);
    passes(&mut raw, None).unwrap();
    let (marked, made, did) = proven(&build, None, 6);
    let (one, two, cleaned) = (size(&marked), size(&raw), size(&made));
    assert_eq!(did.copies, 2);
    // As made: two bodies but the primitive pass's stores and the markers, and the glue.
    assert!(two > one * 2 - 16 && two < one * 2 + 16, "{one} -> {two}");
    // Cleaned: the primitive pass is a few instructions.
    assert!(cleaned < one + 24, "{one} -> {two} -> {cleaned}");
}

#[test]
fn a_copy_takes_replaced_and_dropped_instructions_out() {
    let mut m = module();
    let (a, b) = (m.new_block(), m.new_block());
    let t = m.mark_thread(0);
    let f = m.mark_first(0, t);
    let g = m.mark_first(0, f);
    let x = bin(&mut m, 0, Bin::Add, g, 1);
    let zero = m.i32(0);
    let c = m.cmp(0, pred::EQ, x, zero);
    m.terminate(0, Term::CondBr(c, a, b));
    store(&mut m, a, 1, 0, x);
    m.terminate(a, Term::Ret);
    let y = bin(&mut m, b, Bin::Mul, x, 2);
    store(&mut m, b, 2, 0, y);
    m.terminate(b, Term::Ret);
    let other = m.new_block();
    let outside = vertex(&mut m, other);
    let before = m.write().unwrap();
    let stores_two = |m: &Module, i: u32| matches!(&m.insts[i as usize].op, Op::Call(_, args) if args.len() == 5 && m.int_value(args[1]) == Some(2));
    // g -> f -> t -> a value from outside the body.
    let copy = m.copy_body(&[0, a, b], &[(g, f), (t, outside), (f, t)], &stores_two);
    assert_eq!(copy.exits, vec![copy.block(a), copy.block(b)]);
    assert_eq!(copy.entry, copy.block(0));
    assert_eq!(copy.value(g), outside);
    assert_eq!(copy.value(zero), zero);
    assert_eq!(copy.value(outside), outside);
    let V::Inst(nx) = copy.value(x) else { panic!() };
    assert!(matches!(m.insts[nx as usize].op, Op::Bin(Bin::Add, v, _) if v == outside));
    assert_eq!(m.blocks[copy.entry].body.len(), 2);
    assert!(matches!(m.blocks[copy.entry].term, Some(Term::CondBr(_, t, f)) if t == copy.block(a) && f == copy.block(b)));
    assert_eq!(m.blocks[copy.block(a)].body.len(), 1);
    assert!(m.blocks[copy.block(a)].term.is_none());
    // (the multiply stays, its store went)
    assert_eq!(m.blocks[copy.block(b)].body.len(), 1);
    // The body itself is as it was.
    assert_eq!(m.write().unwrap(), before);
}

/// A diamond: block 0 branches to `l` and `r`, which meet in `j`.
fn diamond(m: &mut Module) -> (usize, usize, usize) {
    let (l, r, j) = (m.new_block(), m.new_block(), m.new_block());
    let c = m.bool(true);
    let v = vertex(m, 0);
    let zero = m.i32(0);
    let c = m.select(0, c, v, zero);
    let c = m.cmp(0, pred::NE, c, zero);
    m.terminate(0, Term::CondBr(c, l, r));
    m.terminate(l, Term::Br(j));
    m.terminate(r, Term::Br(j));
    m.terminate(j, Term::Ret);
    (l, r, j)
}

#[test]
fn reaching_values_join_only_where_they_differ() {
    let mut m = module();
    let (l, r, j) = diamond(&mut m);
    let (d, a, b) = (m.i32(100), m.i32(1), m.i32(2));
    let n = m.insts.len();
    // No definition, one above the branch, the same on both sides: no join.
    assert_eq!(m.reaching(&[], d, 0, j), d);
    assert_eq!(m.reaching(&[(0, a)], d, 0, j), a);
    assert_eq!(m.reaching(&[(l, a), (r, a)], d, 0, j), a);
    // At a block the branch only passes, and at one the start does not lead to.
    assert_eq!(m.reaching(&[(l, a), (r, b)], d, 0, l), d);
    assert_eq!(m.reaching(&[(0, a)], d, l, r), d);
    assert_eq!(m.insts.len(), n);
    assert!(m.blocks[j].phis.is_empty());
    // One side: a join with the default. Of two in a block the last.
    let v = m.reaching(&[(l, b), (l, a)], d, 0, j);
    let V::Inst(i) = v else { panic!("no join") };
    assert_eq!(m.blocks[j].phis, vec![i]);
    let Op::Phi(incoming) = &m.insts[i as usize].op else { panic!() };
    assert!(incoming.len() == 2 && incoming.contains(&(a, l)) && incoming.contains(&(d, r)));
    m.check_blocks().unwrap();
}

#[test]
fn reaching_values_go_round_loops() {
    // 0 -> head; head -> body | exit; body -> inner; inner -> inner | latch; latch -> head.
    let mut m = module();
    let (head, body, inner, latch, exit) = (m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block());
    let v = vertex(&mut m, 0);
    let zero = m.i32(0);
    let c = m.cmp(0, pred::NE, v, zero);
    m.terminate(0, Term::Br(head));
    m.terminate(head, Term::CondBr(c, body, exit));
    m.terminate(body, Term::Br(inner));
    m.terminate(inner, Term::CondBr(c, inner, latch));
    m.terminate(latch, Term::Br(head));
    m.terminate(exit, Term::Ret);
    let (d, a) = (m.i32(100), m.i32(1));
    let n = m.insts.len();
    // Defined before the loops: that value everywhere, through both loops, without a join.
    assert_eq!(m.reaching(&[(0, a)], d, 0, exit), a);
    assert_eq!(m.reaching(&[(0, a)], d, 0, inner), a);
    assert_eq!(m.reaching(&[], d, 0, exit), d);
    assert_eq!(m.insts.len(), n);
    // Defined in the inner loop: at the exit the head's join of the default and the value.
    let at_exit = m.reaching(&[(inner, a)], d, 0, exit);
    let V::Inst(i) = at_exit else { panic!("no join") };
    assert_eq!(m.blocks[head].phis, vec![i]);
    let Op::Phi(incoming) = m.insts[i as usize].op.clone() else { panic!() };
    assert!(incoming.len() == 2 && incoming.contains(&(d, 0)) && incoming.contains(&(a, latch)));
    // (the inner loop's own head needs none for that answer)
    assert!(m.blocks[inner].phis.is_empty());
    m.check_blocks().unwrap();
    // At the inner head: what came round the outer loop, or the value from its own round.
    let at_inner = m.reaching(&[(inner, a)], d, 0, inner);
    let V::Inst(k) = at_inner else { panic!("no join") };
    assert_eq!(m.blocks[inner].phis, vec![k]);
    let Op::Phi(incoming) = m.insts[k as usize].op.clone() else { panic!() };
    assert_eq!(incoming.len(), 2);
    assert!(incoming.contains(&(a, inner)));
    assert!(incoming.iter().any(|x| x.1 == body && matches!(x.0, V::Inst(_))));
    m.check_blocks().unwrap();
}

#[test]
fn markers_are_found_and_counted_gone() {
    let mut m = module();
    assert!(m.no_markers_left());
    let dead = m.new_block();
    let t = m.mark_thread(0);
    let f = m.mark_first(0, t);
    let one = m.bool(true);
    let g = m.mark_first(0, one);
    m.mark_prim(0, f);
    m.terminate(0, Term::Ret);
    // (a block nothing reaches is not looked at for the list, but counts as a marker left)
    m.mark_thread(dead);
    m.terminate(dead, Term::Ret);
    assert_eq!(m.type_of(g), m.int(1));
    assert_eq!(m.markers(), Markers { threads: vec![t], prims: vec![(0, f)], counts: vec![], firsts: vec![(0, f, t), (0, g, one)] });
    assert!(!m.no_markers_left());
    // The declarations alone are markers left too.
    for b in [0, dead] {
        m.blocks[b].body.clear();
    }
    assert!(!m.no_markers_left());
    m.drop_unused_functions();
    assert!(m.no_markers_left());
}

/// The passes as a vertex shader in a container: accepted by the validator, with a float
/// read, a loop, a branch and a way without a position, with and without companions.
#[test]
fn the_passes_validate_as_a_vertex_shader() {
    use crate::emit::container::SigElement;
    use crate::emit::shader::Shader;
    let element = |name: &str, kind: u8, comp: u8, interp: u8, row: u32, cols: u8| SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp,
        interp,
        row: Some(row),
        col: 0,
        cols,
        usage: (1 << cols) - 1,
        half: false,
    };
    let out = |m: &mut Module, block: usize, id: u32, col: u8, v: V| {
        let void = m.void();
        let args = [m.i32(id), m.i32(0), m.i8(col), v];
        dx(m, block, "storeOutput.f32", Attr::NoUnwind, void, 5, &args);
    };
    let build = |companion: Option<u32>, one_companion: bool| {
        let mut s = Shader::new(false);
        s.inputs.push(element("SV_VertexID", 1, 5, 0, 0, 1));
        s.outputs.push(element("SV_Position", 3, 9, 4, 0, 4));
        s.outputs.push(element("TEXCOORD", 0, 9, 2, 1, 1));
        let (e, i32t, f32t) = (s.entry, s.t.i32, s.t.f32);
        let m = &mut s.m;
        let (head, body, exit, even, end) = (m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let t = m.mark_thread(e);
        let tf = m.cast(e, Cast::UiToFp, t, f32t);
        let f = m.mark_first(e, tf);
        let n = bin(m, e, Bin::And, t, 3);
        m.terminate(e, Term::Br(head));
        let i = m.phi(head, i32t);
        let more = m.cmp(head, pred::IULT, i, n);
        m.terminate(head, Term::CondBr(more, body, exit));
        let w = word(m, body, t);
        let w = m.bin(body, Bin::Add, w, i);
        m.mark_prim(body, w);
        let next = bin(m, body, Bin::Add, i, 1);
        m.terminate(body, Term::Br(head));
        let zero = m.i32(0);
        m.set_phi(i, vec![(zero, e), (next, body)]);
        out(m, exit, 1, 0, f);
        let low = bin(m, exit, Bin::And, t, 4);
        let c = m.cmp(exit, pred::EQ, low, zero);
        m.terminate(exit, Term::CondBr(c, even, end));
        for col in 0..4 {
            out(m, even, 0, col, tf);
        }
        m.terminate(even, Term::Br(end));
        m.terminate(end, Term::Ret);
        let did = m
            .two_pass(Plan {
                vertex: &mut vertex,
                corner_of: &mut corner_of,
                nan_block: &mut |m, block| {
                    for col in 0..4 {
                        let k = m.f32(NAN);
                        out(m, block, 0, col, k);
                    }
                },
                output: &output,
                companion,
                one_companion,
                indexed: false,
                word: None,
            })
            .unwrap();
        assert_eq!(did, Passes { copies: if companion.is_some() { 4 } else { 2 }, early: None, position_tested: true });
        s.try_finish().expect("a container")
    };
    let mut containers = vec![build(None, false), build(Some(6), false), build(Some(6), true), build(Some(1), true)];
    assert!(containers[1].len() > containers[0].len());
    #[cfg(windows)]
    {
        use crate::emit::validator::Validator;
        let Some(path) = Validator::default_path() else {
            eprintln!("the_passes_validate_as_a_vertex_shader: no dxil.dll found, the validator did not run");
            return;
        };
        let mut v = Validator::load(Some(&path)).expect("dxil.dll loads");
        for c in &mut containers {
            v.validate(c).unwrap();
        }
    }
    #[cfg(not(windows))]
    eprintln!("the_passes_validate_as_a_vertex_shader: no validator off Windows, it did not run");
}
