//! `LARP_GC_DRAWBUILD_COUNT=1`: a count of the title's draw record build
//! (`larp_game::gamecode::DrawBuild`), which changes nothing the title sees.
//! It rides on the hooks the heap events already have on the build and on
//! the cache write-back (`heap_events.rs`), plus one detour of its own on
//! the frame heap's allocator, which marks where the part walk starts.
//!
//! Each call leaves one record in a list of its thread. At the frame heaps'
//! flip the lists go to a thread of the count's own, which sums them and
//! prints the sums to the standard output every ten seconds: calls a frame
//! by pass and by view bits, how many calls repeat a key (entity, context,
//! repeat) already seen in the frame and whether their part tables are
//! equal, where the cycles go, and how many threads are in the build at
//! once.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use larp_game::gamecode::DrawBuild;

static ON: AtomicBool = AtomicBool::new(false);
static ALLOC: AtomicUsize = AtomicUsize::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// A frame in this many has its tables read again at the flip.
const AGAIN_EVERY: u64 = 8;
/// Tables longer than this are not read (a wrong length, not a table).
const TABLE_MOST: usize = 1 << 16;
const LINE_EVERY: Duration = Duration::from_secs(10);

const NONE: u8 = 0;
const SHORT: u8 = 1;
const SHORT_OTHER_HEAP: u8 = 2;
const LONG: u8 = 3;
const LONG_COUNT_0: u8 = 4;

struct State {
    at: DrawBuild,
    frames: mpsc::Sender<Frame>,
    threads: Mutex<Vec<Arc<Mutex<Vec<Call>>>>>,
}

static STATE: OnceLock<State> = OnceLock::new();

/// One call of the build.
#[derive(Clone, Copy)]
struct Call {
    entity: usize,
    context: usize,
    model: usize,
    table: usize,
    hash: u64,
    start: u64,
    /// Cycles: the title's function with all it calls; from the last
    /// allocation's return to the table's write-back (`u32::MAX`: not
    /// timed); in the allocator; in the write-back hook, of them in the
    /// title's own loop and in the table's write-back; our copy of the draw
    /// record after the function.
    all: u32,
    walk: u32,
    alloc: u32,
    wb: u32,
    wb_title: u32,
    wb_table: u32,
    copy: u32,
    wb_bytes: u32,
    bytes: u32,
    pass: u32,
    thread: u16,
    views: u8,
    repeat: u8,
    form: u8,
    allocs: u8,
    wbs: u8,
    extra: bool,
    /// The table at the flip is not the table at the return.
    changed: bool,
}

#[derive(Clone, Copy)]
struct WriteBack {
    address: usize,
    len: usize,
    enter: u64,
    exit: u64,
    title: u64,
    /// When the last allocation before it returned.
    allocated: u64,
}

/// The call a thread is in.
#[derive(Clone, Copy)]
struct Open {
    start: u64,
    allocated: u64,
    alloc: u64,
    allocs: u32,
    title: u64,
    wbs: usize,
    wb: [WriteBack; 4],
}

const NO_WRITE_BACK: WriteBack = WriteBack { address: 0, len: 0, enter: 0, exit: 0, title: 0, allocated: 0 };
const NOT_OPEN: Open = Open { start: 0, allocated: 0, alloc: 0, allocs: 0, title: 0, wbs: 0, wb: [NO_WRITE_BACK; 4] };

thread_local! {
    static IN_BUILD: Cell<bool> = const { Cell::new(false) };
    static OPEN: RefCell<Open> = const { RefCell::new(NOT_OPEN) };
    static CALLS: (Arc<Mutex<Vec<Call>>>, u16) = {
        let calls = Arc::new(Mutex::new(Vec::with_capacity(1024)));
        let mut index = 0;
        if let Some(s) = STATE.get() {
            let mut threads = s.threads.lock().unwrap_or_else(PoisonError::into_inner);
            index = threads.len() as u16;
            threads.push(calls.clone());
        }
        (calls, index)
    };
}

struct Frame {
    calls: Vec<Vec<Call>>,
    again: bool,
    /// The frame's place among `AGAIN_EVERY`: the keys are counted in
    /// places 0 and 1 only (1 is compared with 0), the rest every frame.
    place: u64,
    /// Cycles the flip spent on the count.
    flip: u64,
}

#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Whether this thread is inside the build, counted.
#[inline]
pub fn in_build() -> bool {
    on() && IN_BUILD.get()
}

#[inline]
pub fn tsc() -> u64 {
    // SAFETY: every x86-64 processor has the counter.
    #[allow(unused_unsafe)]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
}

fn cycles(n: u64) -> u32 {
    n.min(u32::MAX as u64 - 1) as u32
}

/// Starts the count for the build whose places are `at`, in the image at
/// `base`, before the title runs.
pub fn install(at: DrawBuild, base: usize) {
    let (frames, received) = mpsc::channel();
    if STATE.set(State { at, frames, threads: Mutex::new(Vec::new()) }).is_err() {
        return;
    }
    let f = at.alloc;
    // SAFETY: this build's function, its first bytes (two whole register
    // instructions) compared by `detour`; the title has not started. The
    // hook calls the function with the arguments it got.
    let walk = match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, allocated as *const () as usize, &ALLOC) } {
        Ok(()) => "the part walk is timed",
        Err(error) => {
            tracing::warn!(%error, "gamecode: the frame heap's allocator is other code; the part walk is not timed");
            "the part walk is NOT timed (the allocator is other code)"
        }
    };
    if std::thread::Builder::new().name("drawbuild count".into()).spawn(move || sums(at, received)).is_err() {
        return;
    }
    ON.store(true, Ordering::Relaxed);
    println!("drawbuild      count on (LARP_GC_DRAWBUILD_COUNT): a line set every {} s; {walk}", LINE_EVERY.as_secs());
}

/// In place of `frameheap_alloc_wrap(size, heap, align)`: the function; in a
/// counted build, its time and when it returned.
extern "system" fn allocated(size: u32, heap: u32, align: u32) -> usize {
    // SAFETY: the function as it was, stored before the detour was placed.
    let original: extern "system" fn(u32, u32, u32) -> usize = unsafe { std::mem::transmute(ALLOC.load(Ordering::Acquire)) };
    if !IN_BUILD.get() {
        return original(size, heap, align);
    }
    let enter = tsc();
    let result = original(size, heap, align);
    let exit = tsc();
    OPEN.with_borrow_mut(|o| {
        o.alloc += exit - enter;
        o.allocs += 1;
        o.allocated = exit;
    });
    result
}

/// The build begins on this thread.
pub fn enter() {
    OPEN.with_borrow_mut(|o| *o = NOT_OPEN);
    IN_BUILD.set(true);
    OPEN.with_borrow_mut(|o| o.start = tsc());
}

/// The write-back hook `f` of a range, inside a counted build.
pub fn write_back(address: usize, len: usize, f: impl FnOnce() -> u64) -> u64 {
    let (allocated, before) = OPEN.with_borrow(|o| (o.allocated, o.title));
    let enter = tsc();
    let result = f();
    let exit = tsc();
    OPEN.with_borrow_mut(|o| {
        if o.wbs < o.wb.len() {
            o.wb[o.wbs] = WriteBack { address, len, enter, exit, title: o.title - before, allocated };
        }
        o.wbs += 1;
    });
    result
}

/// The title's own function `f` inside one of our hooks.
#[inline]
pub fn title<R>(f: impl FnOnce() -> R) -> R {
    if !in_build() {
        return f();
    }
    let enter = tsc();
    let result = f();
    let exit = tsc();
    OPEN.with_borrow_mut(|o| o.title += exit - enter);
    result
}

/// # Safety
/// `at` is readable for `size_of::<T>()` bytes.
unsafe fn load<T: Copy>(at: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (at as *const T).read_unaligned() }
}

/// A hash of the table at `at`, never 0; 0 for no table or a wrong length.
///
/// # Safety
/// `at` is 0 or readable for `bytes` bytes when `bytes` is at most
/// `TABLE_MOST`.
unsafe fn hash(at: usize, bytes: usize) -> u64 {
    if at == 0 || bytes == 0 || bytes > TABLE_MOST {
        return 0;
    }
    let mut h = bytes as u64;
    let mut mix = |w: u64| {
        h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 32;
    };
    // SAFETY: by the contract.
    unsafe {
        for i in 0..bytes / 8 {
            mix(load::<u64>(at + 8 * i));
        }
        for i in bytes / 8 * 8..bytes {
            mix(load::<u8>(at + i) as u64);
        }
    }
    h | 1
}

/// The build returned at `built` (counter) for `batch` and `entity`; the
/// hook's own copy came after.
pub fn leave(batch: usize, entity: usize, extra: u64, pass: u64, built: u64) {
    let end = tsc();
    IN_BUILD.set(false);
    let Some(s) = STATE.get() else {
        return;
    };
    if batch == 0 || entity == 0 {
        return;
    }
    let d = &s.at;
    let o = OPEN.with_borrow(|o| *o);
    let pass = pass as u32;
    // SAFETY: the batch and the entity the title passed, alive at the
    // return (the caller goes on with them), read at the places the
    // function wrote; the table it built, of the length it stored.
    let (model, context, views, form, table, bytes, hash) = unsafe {
        let flags: u32 = load(batch + d.batch_flags_at);
        let other_heap = flags & d.batch_flag_short != 0;
        let (table, bytes, form) = if other_heap || load::<u8>(entity + d.entity_kind_at) == d.entity_kind_short {
            (
                load::<usize>(batch + d.batch_short_table_at),
                load::<u32>(batch + d.batch_short_bytes_at),
                if other_heap { SHORT_OTHER_HEAP } else { SHORT },
            )
        } else {
            (
                load::<usize>(batch + d.batch_long_table_at),
                load::<u32>(batch + d.batch_long_bytes_at),
                if load::<u32>(batch + d.batch_long_count_at) != 0 { LONG } else { LONG_COUNT_0 },
            )
        };
        let form = if table == 0 { NONE } else { form };
        (
            load::<usize>(batch + d.batch_model_at),
            load::<usize>(batch + d.batch_context_at),
            (load::<u32>(batch + d.batch_views_at) >> d.batch_views_shift) & 0xF,
            form,
            table,
            bytes,
            hash(table, bytes as usize),
        )
    };
    let wbs = &o.wb[..o.wbs.min(o.wb.len())];
    let of_table = wbs.iter().find(|w| table != 0 && w.address == table);
    let walk = match of_table {
        Some(w) if w.allocated != 0 && w.enter >= w.allocated => cycles(w.enter - w.allocated),
        _ => u32::MAX,
    };
    let call = Call {
        entity,
        context,
        model,
        table,
        hash,
        start: o.start,
        all: cycles(built.saturating_sub(o.start)),
        walk,
        alloc: cycles(o.alloc),
        wb: cycles(wbs.iter().map(|w| w.exit - w.enter).sum()),
        wb_title: cycles(wbs.iter().map(|w| w.title).sum()),
        wb_table: of_table.map_or(0, |w| cycles(w.exit - w.enter)),
        copy: cycles(end.saturating_sub(built)),
        wb_bytes: cycles(wbs.iter().map(|w| w.len as u64).sum()),
        bytes,
        pass,
        thread: 0,
        views: views as u8,
        repeat: d.repeat_of(pass) as u8,
        form,
        allocs: o.allocs.min(255) as u8,
        wbs: o.wbs.min(255) as u8,
        extra: extra as u8 != 0,
        changed: false,
    };
    CALLS.with(|(calls, thread)| calls.lock().unwrap_or_else(PoisonError::into_inner).push(Call { thread: *thread, ..call }));
}

/// The frame heaps flip: the frame's calls go to the sums. In one frame of
/// `AGAIN_EVERY` each table is read again first (the heaps still hold the
/// ending frame).
pub fn frame_ended() {
    let Some(s) = STATE.get() else {
        return;
    };
    let enter = tsc();
    let place = FRAMES.fetch_add(1, Ordering::Relaxed) % AGAIN_EVERY;
    let again = place == 0;
    let mut calls: Vec<Vec<Call>> = {
        let threads = s.threads.lock().unwrap_or_else(PoisonError::into_inner);
        threads
            .iter()
            .filter_map(|t| {
                let mut t = t.lock().unwrap_or_else(PoisonError::into_inner);
                (!t.is_empty()).then(|| {
                    let room = t.len() + t.len() / 4;
                    std::mem::replace(&mut *t, Vec::with_capacity(room))
                })
            })
            .collect()
    };
    if again {
        for c in calls.iter_mut().flatten().filter(|c| c.hash != 0) {
            // SAFETY: a table of the ending frame in a frame heap's buffer,
            // which stays mapped; read as at the call's return.
            c.changed = unsafe { hash(c.table, c.bytes as usize) } != c.hash;
        }
    }
    let _ = s.frames.send(Frame { calls, again, place, flip: tsc() - enter });
}

/// The key a cache of the part table would have, and with the model.
type Key = (usize, usize, u8);
type KeyModel = (usize, usize, u8, usize);

#[derive(Default)]
struct Sums {
    frames: u64,
    calls: u64,
    keyed_frames: u64,
    keyed_calls: u64,
    repeat_many: u64,
    extra: u64,
    by_views: [u64; 5],
    by_pass: HashMap<u32, u64>,
    entities: u64,
    contexts: u64,
    entity_contexts: u64,
    keys: u64,
    keys_model: u64,
    forms: [u64; 5],
    hits_by_form: [u64; 5],
    table_bytes: u64,
    equal: u64,
    differs: u64,
    equal_model: u64,
    differs_model: u64,
    again_tables: u64,
    again_changed: u64,
    before_keys: u64,
    before_found: u64,
    before_equal: u64,
    all: u64,
    all_keyed: u64,
    walk: u64,
    walk_timed: u64,
    walk_hits: u64,
    alloc: u64,
    allocs: u64,
    wb: u64,
    wbs: u64,
    wb_bytes: u64,
    wb_title: u64,
    wb_table_hits: u64,
    copy: u64,
    threads: u64,
    at_once_most: u32,
    busy: u64,
    flip: u64,
    own: Duration,
}

/// The sums' thread: every frame's calls into the sums, a line set every
/// `LINE_EVERY`.
fn sums(at: DrawBuild, frames: mpsc::Receiver<Frame>) {
    let started = (Instant::now(), tsc());
    let mut line = Instant::now();
    let mut s = Sums::default();
    let mut before: HashMap<KeyModel, u64> = HashMap::new();
    let mut calls: Vec<Call> = Vec::new();
    while let Ok(frame) = frames.recv() {
        let enter = Instant::now();
        calls.clear();
        calls.extend(frame.calls.iter().flatten());
        calls.sort_unstable_by_key(|c| c.start);
        one_frame(&mut s, &calls, &frame, &mut before);
        s.own += enter.elapsed();
        if line.elapsed() >= LINE_EVERY && s.calls == 0 {
            s = Sums::default();
            line = Instant::now();
        }
        if line.elapsed() >= LINE_EVERY {
            let hz = (tsc() - started.1) as f64 / started.0.elapsed().as_secs_f64();
            print(&at, &s, line.elapsed(), hz);
            s = Sums::default();
            line = Instant::now();
        }
    }
}

fn one_frame(s: &mut Sums, calls: &[Call], frame: &Frame, before: &mut HashMap<KeyModel, u64>) {
    s.frames += 1;
    s.flip += frame.flip;
    s.calls += calls.len() as u64;
    let keyed = frame.place <= 1;
    if keyed {
        s.keyed_frames += 1;
        s.keyed_calls += calls.len() as u64;
    }
    let room = if keyed { calls.len() } else { 0 };
    let mut first: HashMap<Key, (u8, u64)> = HashMap::with_capacity(room);
    let mut first_model: HashMap<KeyModel, (u8, u64)> = HashMap::with_capacity(room);
    let mut entities = HashSet::new();
    let mut contexts = HashSet::new();
    let mut entity_contexts = HashSet::new();
    let mut threads = HashSet::new();
    let mut edges: Vec<(u64, i32)> = Vec::with_capacity(calls.len() * 2);
    for c in calls {
        s.repeat_many += (c.repeat > 1) as u64;
        s.extra += c.extra as u64;
        s.by_views[(c.views.count_ones() as usize).min(4)] += 1;
        *s.by_pass.entry(c.pass).or_default() += 1;
        s.forms[c.form as usize] += 1;
        s.table_bytes += if c.hash != 0 { c.bytes as u64 } else { 0 };
        threads.insert(c.thread);
        s.all += c.all as u64;
        if c.walk != u32::MAX {
            s.walk += c.walk as u64;
            s.walk_timed += 1;
        }
        s.alloc += c.alloc as u64;
        s.allocs += c.allocs as u64;
        s.wb += c.wb as u64;
        s.wbs += c.wbs as u64;
        s.wb_bytes += c.wb_bytes as u64;
        s.wb_title += c.wb_title as u64;
        s.copy += c.copy as u64;
        if frame.again && c.hash != 0 {
            s.again_tables += 1;
            s.again_changed += c.changed as u64;
        }
        if !keyed {
            continue;
        }
        entities.insert(c.entity);
        contexts.insert(c.context);
        entity_contexts.insert((c.entity, c.context));
        edges.push((c.start, 1));
        edges.push((c.start + c.all as u64, -1));
        s.all_keyed += c.all as u64;
        let hit = match first.entry((c.entity, c.context, c.repeat)) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((c.form, c.hash));
                false
            }
            std::collections::hash_map::Entry::Occupied(o) => {
                if *o.get() == (c.form, c.hash) {
                    s.equal += 1;
                } else {
                    s.differs += 1;
                }
                true
            }
        };
        match first_model.entry((c.entity, c.context, c.repeat, c.model)) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((c.form, c.hash));
            }
            std::collections::hash_map::Entry::Occupied(o) => {
                if *o.get() == (c.form, c.hash) {
                    s.equal_model += 1;
                } else {
                    s.differs_model += 1;
                }
            }
        }
        if hit {
            s.hits_by_form[c.form as usize] += 1;
            if c.walk != u32::MAX {
                s.walk_hits += c.walk as u64;
            }
            s.wb_table_hits += c.wb_table as u64;
        }
    }
    s.threads += threads.len() as u64;
    if !keyed {
        return;
    }
    s.entities += entities.len() as u64;
    s.contexts += contexts.len() as u64;
    s.entity_contexts += entity_contexts.len() as u64;
    s.keys += first.len() as u64;
    s.keys_model += first_model.len() as u64;
    // How many calls run at once, and for how long any runs.
    edges.sort_unstable();
    let (mut open, mut since) = (0i32, 0u64);
    for (at, step) in edges {
        if open == 0 {
            since = at;
        }
        open += step;
        s.at_once_most = s.at_once_most.max(open.max(0) as u32);
        if open == 0 {
            s.busy += at - since;
        }
    }
    // Against the frame before: the same key with an equal table.
    if frame.place == 1 {
        s.before_keys += first_model.len() as u64;
        for (key, (_, hash)) in &first_model {
            if let Some(old) = before.get(key) {
                s.before_found += 1;
                s.before_equal += (old == hash) as u64;
            }
        }
    }
    before.clear();
    before.extend(first_model.into_iter().map(|(key, (_, hash))| (key, hash)));
}

fn print(at: &DrawBuild, s: &Sums, over: Duration, hz: f64) {
    let frames = s.frames.max(1) as f64;
    let calls = s.calls.max(1) as f64;
    let a_frame = |n: u64| n as f64 / frames;
    let a_call = |n: u64| n as f64 / calls;
    let ms = |n: u64| n as f64 / hz * 1000.0 / frames;
    let share = |n: u64, of: u64| n as f64 / of.max(1) as f64;
    // What is counted in two frames of `AGAIN_EVERY` only.
    let a_keyed = |n: u64| n as f64 / s.keyed_frames.max(1) as f64;
    let keyed_ms = |n: u64| n as f64 / hz * 1000.0 / s.keyed_frames.max(1) as f64;
    let mut passes: Vec<_> = s.by_pass.iter().collect();
    passes.sort_unstable_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let passes: Vec<String> = passes.iter().take(12).map(|(pass, n)| format!("{pass}:{:.1}", a_frame(**n))).collect();
    println!(
        "drawbuild      {:.1} s, {} frames ({:.2} ms a frame): calls a frame {:.1} (records x{}: {:.1}; extra view block: {:.1}); \
         by view bits 0:{:.1} 1:{:.1} 2:{:.1} 3:{:.1} 4:{:.1}; by pass id ({} ids) {}",
        over.as_secs_f64(),
        s.frames,
        over.as_secs_f64() * 1000.0 / frames,
        a_frame(s.calls),
        at.repeat,
        a_frame(s.repeat_many),
        a_frame(s.extra),
        a_frame(s.by_views[0]),
        a_frame(s.by_views[1]),
        a_frame(s.by_views[2]),
        a_frame(s.by_views[3]),
        a_frame(s.by_views[4]),
        s.by_pass.len(),
        passes.join(" "),
    );
    println!(
        "drawbuild      keys a frame (2 frames in {AGAIN_EVERY}): entities {:.1}, contexts {:.1}, entity+context {:.1}, entity+context+repeat {:.1} (hit \
         ratio {:.3}), with the model {:.1} (hit ratio {:.3})",
        a_keyed(s.entities),
        a_keyed(s.contexts),
        a_keyed(s.entity_contexts),
        a_keyed(s.keys),
        1.0 - share(s.keys, s.keyed_calls),
        a_keyed(s.keys_model),
        1.0 - share(s.keys_model, s.keyed_calls),
    );
    println!(
        "drawbuild      tables a frame: short {:.1}, short from the other heap {:.1}, long {:.1}, long with count 0 {:.1}, \
         none {:.1} (of the hits: {:.1}, {:.1}, {:.1}, {:.1}, {:.1}); bytes {:.0}",
        a_frame(s.forms[SHORT as usize]),
        a_frame(s.forms[SHORT_OTHER_HEAP as usize]),
        a_frame(s.forms[LONG as usize]),
        a_frame(s.forms[LONG_COUNT_0 as usize]),
        a_frame(s.forms[NONE as usize]),
        a_keyed(s.hits_by_form[SHORT as usize]),
        a_keyed(s.hits_by_form[SHORT_OTHER_HEAP as usize]),
        a_keyed(s.hits_by_form[LONG as usize]),
        a_keyed(s.hits_by_form[LONG_COUNT_0 as usize]),
        a_keyed(s.hits_by_form[NONE as usize]),
        a_frame(s.table_bytes),
    );
    println!(
        "drawbuild      a key seen again in its frame: table equal {}, differs {} (with the model: equal {}, differs {}); at \
         the flip (1 frame in {AGAIN_EVERY}): tables {}, changed {}; against the frame before: keys found {:.3}, of them \
         equal {:.3}",
        s.equal,
        s.differs,
        s.equal_model,
        s.differs_model,
        s.again_tables,
        s.again_changed,
        share(s.before_found, s.before_keys),
        share(s.before_equal, s.before_found),
    );
    let rest = s.all.saturating_sub(s.walk + s.alloc + s.wb);
    println!(
        "drawbuild      cycles a call: all {:.0}, walk {:.0} (timed in {:.1} % of calls), allocations {:.0} ({:.2} a call), \
         write-backs {:.0} ({:.2} a call, {:.0} bytes; the title's own loop {:.0}), rest {:.0}; our record copy after it {:.0}",
        a_call(s.all),
        a_call(s.walk),
        100.0 * share(s.walk_timed, s.calls),
        a_call(s.alloc),
        a_call(s.allocs),
        a_call(s.wb),
        a_call(s.wbs),
        a_call(s.wb_bytes),
        a_call(s.wb_title),
        a_call(rest),
        a_call(s.copy),
    );
    println!(
        "drawbuild      CPU-ms a frame: all {:.3}, walk {:.3} (in calls that repeat a key {:.3}), allocations {:.3}, \
         write-backs {:.3} (the title's own loop {:.3}; the tables' in calls that repeat a key {:.3}), rest {:.3}; our \
         record copy {:.3}",
        ms(s.all),
        ms(s.walk),
        keyed_ms(s.walk_hits),
        ms(s.alloc),
        ms(s.wb),
        ms(s.wb_title),
        keyed_ms(s.wb_table_hits),
        ms(rest),
        ms(s.copy),
    );
    let p = larp_gpu::heapfeed::batch_parts();
    let each = |v: u64, of: u64| v as f64 / of.max(1) as f64;
    println!(
        "drawbuild      a batch copied under a claim ({:.1} a frame, {:.0} bytes): cycles to the pieces {:.0}, claim {:.0}, \
         copies {:.0}, letting the claim go {:.0}, counts {:.0}; split in two ({} batches): read of title memory {:.0}, \
         write to the card {:.0}",
        a_frame(p[0]),
        each(p[9], p[0]),
        each(p[1], p[0]),
        each(p[2], p[0]),
        each(p[3], p[0].saturating_sub(p[6])),
        each(p[4], p[0]),
        each(p[5], p[0]),
        p[6],
        each(p[7], p[6]),
        each(p[8], p[6]),
    );
    let d = larp_gpu::heapfeed::deferred_taken();
    if d[0] != 0 {
        println!(
            "drawbuild      copies put off: {:.1} drains a frame on the submitting threads, {:.1} ranges made {:.1} runs of \
             {:.0} KB; {:.0} cycles a drain, {:.3} CPU-ms a frame",
            a_frame(d[0]),
            a_frame(d[1]),
            a_frame(d[2]),
            a_frame(d[3]) / 1e3,
            each(d[4], d[0]),
            ms(d[4]),
        );
    }
    println!(
        "drawbuild      threads: {:.1} a frame call it, at most {} at once, {:.2} on average while any runs ({:.3} ms a frame); \
         the count's own cost: {:.4} ms a frame at the flip, {:.3} ms a frame on its thread",
        a_frame(s.threads),
        s.at_once_most,
        share(s.all_keyed, s.busy),
        keyed_ms(s.busy),
        ms(s.flip),
        s.own.as_secs_f64() * 1000.0 / frames,
    );
}
