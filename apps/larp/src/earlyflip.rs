//! `LARP_EARLY_FLIP=count` (off by default): how often the title's update thread could begin the next frame before
//! the render thread has handed in the last lists of this one, and how much earlier. It changes no order: two calls
//! of the title get a look at the clock around them, and every 512 frames one line goes to the log.
//!
//! The title's order: the recording threads end their phases, the render thread hands their lists in one after the
//! other, runs phase 64 (the present, with its wait for the card's frame before the last), and only then releases
//! the update thread, which moves the frame's heaps on and starts the next frame's draw list jobs (about 1 ms on the
//! chain that sets the frame where the processor is the limit). That release could come once
//!
//! - every recording thread is done (no unfinished record) and phase 64 is what comes next, and
//! - the card is through with the frame before: the heaps the update thread moves on to are that one's, and today
//!   the wait for it stands before the release.
//!
//! `LARP_EARLY_FLIP=1` (off by default) does release it there. What the rest of the render thread's frame (the tail)
//! shares with the start of the next one is kept apart:
//!
//! - the frame number is raised and the render side's view changed at the early release, not later in the tail: the
//!   next frame's jobs read both ([`NUMBER`], [`VIEW_FLIPS`]);
//! - the job that takes the next frame's token and starts its phase list waits for the tail's end, and so does the
//!   end of the update thread's step ([`TAKES`], [`ENDS`]);
//! - the title's own release at the tail's end only says that the tail is over;
//! - the frames of a device reset, of a change to another render callback (the loading screen) and the like are left
//!   as they are ([`rare`]). One asked for while an early-released tail runs is kept back until the next frame
//!   ([`keep_back`]): the tail would do it beside the update thread, which has to stand meanwhile.
//!
//! Read in the title's code, byte-checked in the build `titleguards::BUILD` names; nothing is placed where a byte
//! differs.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

/// `run_phases`' call that hands a finished record in: `call HAND_IN`.
const HANDS_IN: usize = 0x43C_3D69;
const HANDS_IN_OLD: [u8; 5] = [0xE8, 0x32, 0xC9, 0xDA, 0x00];
const HAND_IN: usize = 0x517_06A0;
/// The render frame's call that releases the update thread: `call RELEASE`.
const RELEASES: usize = 0x23C_F547;
const RELEASES_OLD: [u8; 5] = [0xE8, 0x94, 0xF3, 0xB9, 0xFF];
const RELEASE: usize = 0x1F6_E8E0;
/// The pointer to the phases' list: entries (u64 each) from +0x50, the place of the one in hand at +0x454.
const LIST: usize = 0x9C3_B740;
const LIST_ENTRIES: usize = 0x50;
const LIST_AT: usize = 0x454;
const LIST_LONG: usize = 128;
/// An entry's phase number (u32), and the last phase of a frame.
const ENTRY_PHASE: usize = 0x1C;
const LAST_PHASE: u32 = 64;
/// Records handed to the recording threads and not finished (u32).
const UNFINISHED: usize = 0x9C3_D7D8;
/// The last two presents' tokens (u64 each) and how many presents there were (u32).
const TOKENS: usize = 0x75D_DB60;
const PRESENTS: usize = 0x75D_DB78;
/// The title's question whether the card has reached a token: `bool(token)`, does not wait.
const REACHED: usize = 0x4DA_D000;
const REACHED_OLD: [u8; 6] = [0x48, 0x89, 0xC8, 0x48, 0x89, 0xCA];

/// The render frame's call that changes the render side's view index: `call VIEW_FLIP`, with [`RENDER`].
const VIEW_FLIPS: usize = 0x23C_F4FF;
const VIEW_FLIPS_OLD: [u8; 5] = [0xE8, 0xDC, 0xFE, 0xFF, 0xFF];
const VIEW_FLIP: usize = 0x23C_F3E0;
/// The render thread's object, and in it the semaphore the update thread waits for.
const RENDER: usize = 0xA21_0CB8;
const SEMAPHORE: usize = RENDER + 0x40;
/// The release itself (`mov edx, 1; jmp`): the tail's end calls it at two places.
const RELEASE_OLD: [u8; 5] = [0xBA, 0x01, 0x00, 0x00, 0x00];
/// The present's `inc dword [NUMBER]`; the instruction behind it writes eax and nothing reads the flags.
const RAISES: usize = 0x247_47C0;
const RAISES_OLD: [u8; 6] = [0xFF, 0x05, 0xE6, 0xEF, 0x4C, 0x08];
const NUMBER: usize = 0xA94_37AC;
/// The start of a frame's phase list, called by the job that adds the frame's phases: `mov dword [rcx + 8], 2`.
const TAKES: usize = 0x080_49F0;
const TAKES_OLD: [u8; 7] = [0xC7, 0x41, 0x08, 0x02, 0x00, 0x00, 0x00];
/// The end of the update thread's step: adds phase 64 and posts the frame's token.
const ENDS: usize = 0x051_1A40;
const ENDS_OLD: [u8; 11] = [0x48, 0x83, 0xEC, 0x38, 0x48, 0x8B, 0x0D, 0xF5, 0x9C, 0x72, 0x09];
const ENDS_RIP: usize = 7;
/// What says that the tail does more than usual this frame: bit 0 of a byte of [`RENDER`] (the render thread is asked
/// to run another callback instead of the normal frame, the loading screen, or the normal frame again), two of its
/// pointers (the callback it runs), and the first word behind the device object's functions (a reset asked for).
const RARE_BYTE: usize = RENDER + 0xCC;
const RARE_POINTERS: [usize; 2] = [RENDER + 0xA8, RENDER + 0xB8];
const RARE_WORD: usize = 0x75D_E420;
/// The phase list's write index and count, beside [`LIST_AT`].
const LIST_END: usize = 0x450;
const LIST_COUNT: usize = 0x458;

static BASE: AtomicUsize = AtomicUsize::new(0);
/// Everything of `LARP_EARLY_FLIP=1` is placed: early releases may happen.
static ARMED: AtomicBool = AtomicBool::new(false);
/// 1 from an early release to the end of that frame's tail.
static TAIL: AtomicU32 = AtomicU32::new(0);
/// The thread whose tail it is.
static TAIL_THREAD: AtomicU32 = AtomicU32::new(0);
/// 1 while the present's own raise of the frame number is to be left out once.
static RAISED: AtomicU8 = AtomicU8::new(0);
static RELEASE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TAKES_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ENDS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// Since the last line: early releases, tails without a present, and for the two waits how many stood, how long
/// together and the longest (ns).
static EARLY: AtomicU64 = AtomicU64::new(0);
static UNPRESENTED: AtomicU64 = AtomicU64::new(0);
static STOOD: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];
/// Waits longer than [`LONG`]. The wait goes on: what stands here must not run beside the tail.
static LONG_WAITS: AtomicU64 = AtomicU64::new(0);
const LONG: std::time::Duration = std::time::Duration::from_millis(500);
/// Frames that could have been released early but for [`rare`]; requests kept back for a frame; and steps that ended
/// with a phase list whose count had lost a step ([`drift`]).
static RARE: AtomicU64 = AtomicU64::new(0);
static KEPT: AtomicU64 = AtomicU64::new(0);
static MISCOUNTED: AtomicU64 = AtomicU64::new(0);
/// What [`keep_back`] took away: bit 0 the reset's request, bit 1 the other callback's.
static KEPT_BACK: AtomicU8 = AtomicU8::new(0);

/// One frame as the render thread sees it.
#[derive(Clone, Copy, Default)]
struct Frame {
    /// The first hand-in with every record finished and the last phase next.
    ready: Option<u64>,
    /// The first of these with the card through with the frame before.
    allowed: Option<u64>,
    /// How long the render thread has waited for pieces in this frame (ns).
    stood: u64,
}

impl Frame {
    fn hands_in(&mut self, now: u64, done: bool, card: impl FnOnce() -> bool) {
        if !done || self.allowed.is_some() {
            return;
        }
        self.ready.get_or_insert(now);
        if card() {
            self.allowed = Some(now);
        }
    }

    /// How long (ns) a wait for the last pieces may still take in this frame: nothing once it is allowed.
    fn may_stand(&self) -> u64 {
        if self.allowed.is_some() { 0 } else { PIECES_WAIT.saturating_sub(self.stood) }
    }
}

/// What a piece of the title's lists that is not recorded yet at a hand-in ([`larp_gpu::pieces_out`], with
/// `LARP_DEFER_LATE` only) does to that frame's early release (`LARP_EARLY_FLIP_PIECES`, and for the bench the words
/// in brackets).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Pieces {
    /// `ask` [`efpn`], what stands without the switch: none at that hand-in; nothing asks after the last one. (12-23, owner PC:
    /// `again` against it, four pairs each: own settings street +0.02 +- 0.04 ms, water -0.01 +- 0.02; processor-bound
    /// -0.12 +- 0.06 and +0.05 +- 0.07.)
    Ask,
    /// `again` [`efpa`]: once the hand-in is done the render thread waits up to
    /// [`PIECES_WAIT`] a frame for them, if the card is through already. (With `ask` the last hand-in found one still
    /// out in 39 % of the frames on the street and 96 % at the water, 12-23, lists kept from their 8th indirect call.)
    Again,
    /// `free` [`efpf`]: nothing. The frame's heaps have two or three buffers and the next step writes into another one
    /// than the pieces read; the title's own release does not ask either. For the race against `again`.
    Free,
}

/// The longest wait for pieces in a frame (ns).
const PIECES_WAIT: u64 = 200_000;

fn pieces() -> Pieces {
    static SET: std::sync::OnceLock<Pieces> = std::sync::OnceLock::new();
    let set = *SET.get_or_init(|| pieces_of(std::env::var("LARP_EARLY_FLIP_PIECES").ok().as_deref()));
    let word = larp_gpu::perfprobe::word;
    if word("efpa") {
        Pieces::Again
    } else if word("efpf") {
        Pieces::Free
    } else if word("efpn") {
        Pieces::Ask
    } else {
        set
    }
}

fn pieces_of(value: Option<&str>) -> Pieces {
    match value.map(str::trim) {
        Some("again") => Pieces::Again,
        Some("free") => Pieces::Free,
        _ => Pieces::Ask,
    }
}

/// Waits for the pieces since the last line: how many, how many of them ended in time, how long together (ns).
static PIECES_STOOD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Waits until `out` says that no piece is left, `most` ns at the longest: whether none is, and how long it took.
fn pieces_wait(most: u64, out: impl Fn() -> u64) -> (bool, u64) {
    let from = Instant::now();
    loop {
        for _ in 0..16 {
            if out() == 0 {
                return (true, from.elapsed().as_nanos() as u64);
            }
            std::hint::spin_loop();
        }
        let spent = from.elapsed().as_nanos() as u64;
        if spent >= most {
            return (false, spent);
        }
    }
}

/// The frames since the last line.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Count {
    frames: u64,
    ready: u64,
    ready_ns: u64,
    allowed: u64,
    allowed_ns: u64,
}

impl Count {
    fn frame(&mut self, f: Frame, released: u64) {
        self.frames += 1;
        if let Some(at) = f.ready {
            self.ready += 1;
            self.ready_ns += released.saturating_sub(at);
        }
        if let Some(at) = f.allowed {
            self.allowed += 1;
            self.allowed_ns += released.saturating_sub(at);
        }
    }
}

fn mean_us(ns: u64, n: u64) -> f64 {
    if n == 0 { 0.0 } else { ns as f64 / n as f64 / 1000.0 }
}

/// Both hooks run on the render thread; the lock is never waited for.
static STATE: Mutex<(Frame, Count)> = Mutex::new((Frame { ready: None, allowed: None, stood: 0 }, Count { frames: 0, ready: 0, ready_ns: 0, allowed: 0, allowed_ns: 0 }));
const LINE_EVERY: u64 = 512;

fn now_ns() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Whether every record is finished and the frame's last phase is what the render thread runs next.
///
/// # Safety
/// `base` is the running title's image; the render thread calls it, inside `run_phases`.
unsafe fn all_recorded(base: usize) -> bool {
    // SAFETY: the title's own data at the places its code reads them at this point.
    unsafe {
        // (Acquire: what is asked after it is asked after it.)
        if AtomicU32::from_ptr((base + UNFINISHED) as *mut u32).load(Ordering::Acquire) != 0 {
            return false;
        }
        let list = ((base + LIST) as *const usize).read();
        if list == 0 {
            return false;
        }
        let at = ((list + LIST_AT) as *const u32).read() as usize;
        if at >= LIST_LONG {
            return false;
        }
        let entry = ((list + LIST_ENTRIES + at * 8) as *const usize).read();
        entry != 0 && ((entry + ENTRY_PHASE) as *const u32).read() == LAST_PHASE
    }
}

/// Whether every record is finished ([`all_recorded`]) and nothing is in the way among our own pieces (`free`), asked
/// in this order: a recording thread leaves its last piece to our threads first and is done after it, so the other way
/// round a piece left between the two questions is seen by neither.
///
/// # Safety
/// As [`all_recorded`].
unsafe fn all_done(base: usize, free: impl FnOnce() -> bool) -> bool {
    // SAFETY: by contract.
    unsafe { all_recorded(base) && free() }
}

/// Whether the card is through with the frame presented last.
///
/// # Safety
/// As [`all_recorded`].
unsafe fn card_through(base: usize) -> bool {
    // SAFETY: as above; the title's own question, which it asks from any thread.
    unsafe {
        let presents = ((base + PRESENTS) as *const u32).read_volatile();
        let token = ((base + TOKENS + (presents.wrapping_sub(1) & 1) as usize * 8) as *const u64).read_volatile();
        let reached: extern "system" fn(u64) -> bool = std::mem::transmute(base + REACHED);
        token == u64::MAX || reached(token)
    }
}

/// Whether this frame's tail does more than usual.
///
/// # Safety
/// As [`all_recorded`].
unsafe fn rare(base: usize) -> bool {
    // SAFETY: as above.
    unsafe {
        ((base + RARE_BYTE) as *const u8).read_volatile() & 1 != 0
            || ((base + RARE_WORD) as *const u32).read_volatile() != 0
            || RARE_POINTERS.iter().any(|at| ((base + at) as *const u64).read_volatile() != 0)
    }
}

/// Lets the update thread begin the next frame, with what its jobs read of the tail done first.
///
/// # Safety
/// As [`all_recorded`], with nothing left but the last phase, the card through with the frame before, and all of
/// [`install`]'s hooks placed.
unsafe fn release_early(base: usize) {
    RAISED.store(1, Ordering::Relaxed);
    // SAFETY: the number's only writer is the render thread (the present's code, which now leaves it out once); the
    // two functions are the title's own, called with what the render thread calls them with.
    unsafe {
        AtomicU32::from_ptr((base + NUMBER) as *mut u32).fetch_add(1, Ordering::AcqRel);
        let view: extern "system" fn(usize) -> usize = std::mem::transmute(base + VIEW_FLIP);
        view(base + RENDER);
        TAIL_THREAD.store(windows_sys::Win32::System::Threading::GetCurrentThreadId(), Ordering::Relaxed);
        TAIL.store(1, Ordering::Release);
        EARLY.fetch_add(1, Ordering::Relaxed);
        let release: extern "system" fn(usize) -> usize = std::mem::transmute(RELEASE_ORIGINAL.load(Ordering::Acquire));
        release(((base + SEMAPHORE) as *const usize).read());
    }
}

/// Waits until no early-released frame's tail runs, unless this is the thread it runs on.
///
/// The tail never waits for what stands here, whichever comes first of [`keep_back`] and a request for another render
/// callback. Raised before it: taken away, the tail goes on to its end. Raised between it and the title's question: the
/// tail waits for the update thread's arrival, which the update thread says before it takes the render frame as done;
/// ahead of that it starts a phase list (title+0x23CA960, title+0x23CF6A0) only with none posted, and the list whose
/// tail runs is posted (state 3). So it arrives, the tail changes the callback and ends, and the wait here with it.
/// (Not to be ended by the raised bit: in the first order the tail may still be in the last phase, whose token and list
/// count this wait is for.)
fn tail_wait(place: usize) {
    if TAIL.load(Ordering::Acquire) == 0 {
        return;
    }
    // SAFETY: plain calls; `TAIL` is a static the wait compares with 1.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThreadId, WaitOnAddress};
        if TAIL_THREAD.load(Ordering::Relaxed) == GetCurrentThreadId() {
            return;
        }
        let from = Instant::now();
        let (mut spins, mut long) = (0u32, false);
        while TAIL.load(Ordering::Acquire) != 0 {
            spins += 1;
            if spins < 200 {
                std::hint::spin_loop();
                continue;
            }
            if !long && from.elapsed() > LONG {
                long = true;
                LONG_WAITS.fetch_add(1, Ordering::Relaxed);
                tracing::warn!("early flip: the next frame has stood for the last one's tail for {} ms and goes on standing", LONG.as_millis());
            }
            let one = 1u32;
            WaitOnAddress((&raw const TAIL).cast(), (&raw const one).cast(), 4, 20);
        }
        let ns = from.elapsed().as_nanos() as u64;
        STOOD[place][0].fetch_add(1, Ordering::Relaxed);
        STOOD[place][1].fetch_add(ns, Ordering::Relaxed);
        STOOD[place][2].fetch_max(ns, Ordering::Relaxed);
    }
}

/// The title's two requests: the byte that asks for a reset and the one whose bit 0 asks for another render callback
/// than the one that runs (the loading screen instead of the normal frame, and back).
fn requests(base: usize) -> [*mut u8; 2] {
    [(base + RARE_WORD) as *mut u8, (base + RARE_BYTE) as *mut u8]
}

/// Takes the two requests away, which the tail asks about next, until [`give_back`].
///
/// # Safety
/// `requests` are the title's flags, which its threads set at any time; the render thread calls it.
unsafe fn keep_back(requests: [*mut u8; 2]) {
    // SAFETY: by contract.
    let [reset, callback] = requests.map(|at| unsafe { AtomicU8::from_ptr(at) });
    let kept = (reset.swap(0, Ordering::AcqRel) != 0) as u8 | (callback.fetch_and(!1, Ordering::AcqRel) & 1) << 1;
    if kept != 0 {
        KEPT.fetch_add(1, Ordering::Relaxed);
        KEPT_BACK.fetch_or(kept, Ordering::Relaxed);
    }
}

/// Puts back what [`keep_back`] took, in a frame that has not been released yet.
///
/// # Safety
/// As [`keep_back`].
unsafe fn give_back(requests: [*mut u8; 2]) {
    if KEPT_BACK.load(Ordering::Relaxed) == 0 {
        return;
    }
    let kept = KEPT_BACK.swap(0, Ordering::Relaxed);
    // SAFETY: by contract.
    let [reset, callback] = requests.map(|at| unsafe { AtomicU8::from_ptr(at) });
    if kept & 1 != 0 {
        reset.store(1, Ordering::Release);
    }
    if kept & 2 != 0 {
        callback.fetch_or(1, Ordering::AcqRel);
    }
}

/// Right before the tail asks about the two requests: an early-released frame's tail (`early`) sees none of them, any
/// other frame's sees what was kept back too. (A frame without a hand-in, as the title posts them around a loading
/// screen, gives back nowhere else.)
///
/// # Safety
/// As [`keep_back`].
unsafe fn before_the_questions(early: bool, requests: [*mut u8; 2]) {
    // SAFETY: by contract.
    unsafe { if early { keep_back(requests) } else { give_back(requests) } }
}

/// In place of the view's change at its one call in the tail, right before the tail asks about a reset and another
/// render callback: done already where the release came early.
extern "system" fn changes_view(render: usize) -> usize {
    let early = TAIL.load(Ordering::Relaxed) == 1;
    // SAFETY: the render thread, in its frame's tail.
    unsafe { before_the_questions(early, requests(BASE.load(Ordering::Relaxed))) };
    if early {
        return 0;
    }
    // SAFETY: the function the call named.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(BASE.load(Ordering::Relaxed) + VIEW_FLIP) };
    original(render)
}

/// In place of the release: the one at the end of an early-released frame's tail only ends the tail.
extern "system" fn release_or_end(semaphore: usize) -> usize {
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the title's own pointer; the thread's number; the function as it was.
    unsafe {
        let its = semaphore == ((base + SEMAPHORE) as *const usize).read();
        if its && TAIL.load(Ordering::Relaxed) == 1 && TAIL_THREAD.load(Ordering::Relaxed) == windows_sys::Win32::System::Threading::GetCurrentThreadId() {
            if RAISED.swap(0, Ordering::Relaxed) != 0 {
                UNPRESENTED.fetch_add(1, Ordering::Relaxed);
            }
            TAIL.store(0, Ordering::Release);
            windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const TAIL).cast());
            frame_ends();
            return 0;
        }
        let original: extern "system" fn(usize) -> usize = std::mem::transmute(RELEASE_ORIGINAL.load(Ordering::Acquire));
        let result = original(semaphore);
        if its {
            frame_ends();
        }
        result
    }
}

/// In place of the start of a frame's phase list.
extern "system" fn takes_frame(list: usize) -> usize {
    tail_wait(0);
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(TAKES_ORIGINAL.load(Ordering::Acquire)) };
    original(list)
}

/// How far the count of the phase list at `list` is from what its two indices say (of [`LIST_LONG`]): the same at the
/// end of every step, whatever it was at first, unless a step of the count was lost.
///
/// # Safety
/// `list` is the title's phase list.
unsafe fn drift(list: usize) -> u32 {
    // SAFETY: by contract.
    let at = |offset: usize| unsafe { ((list + offset) as *const u32).read_volatile() };
    at(LIST_COUNT).wrapping_sub(at(LIST_END)).wrapping_add(at(LIST_AT)) & (LIST_LONG as u32 - 1)
}

/// Whether `now` is another drift than the one before it, which is kept in `last` (`u32::MAX`: none yet).
fn drifted(last: &AtomicU32, now: u32) -> bool {
    let before = last.swap(now, Ordering::Relaxed);
    before != u32::MAX && before != now
}

/// In place of the end of the update thread's step.
extern "system" fn ends_step() -> usize {
    tail_wait(1);
    static LAST: AtomicU32 = AtomicU32::new(u32::MAX);
    // SAFETY: the title's own list, whose count and indices only this step and the tail change.
    unsafe {
        let list = ((BASE.load(Ordering::Relaxed) + LIST) as *const usize).read();
        if list != 0 && drifted(&LAST, drift(list)) {
            MISCOUNTED.fetch_add(1, Ordering::Relaxed);
        }
    }
    // SAFETY: the function as it was.
    let original: extern "system" fn() -> usize = unsafe { std::mem::transmute(ENDS_ORIGINAL.load(Ordering::Acquire)) };
    original()
}

/// The present's raise of the frame number, left out once where [`RAISED`] says so. In place of [`RAISES`]; rax is
/// free there.
fn raise_stub(raised: usize, number: usize) -> Vec<u8> {
    let mut code = vec![0x48, 0xB8]; // mov rax, raised
    code.extend_from_slice(&(raised as u64).to_le_bytes());
    code.extend_from_slice(&[0x80, 0x38, 0x00]); // cmp byte [rax], 0
    code.extend_from_slice(&[0x75, 0x0D]); // jne to the last two
    code.extend_from_slice(&[0x48, 0xB8]); // mov rax, number
    code.extend_from_slice(&(number as u64).to_le_bytes());
    code.extend_from_slice(&[0xFF, 0x00, 0xC3]); // inc dword [rax]; ret
    code.extend_from_slice(&[0xC6, 0x00, 0x00, 0xC3]); // mov byte [rax], 0; ret
    code
}

/// In place of the hand-in at its one call.
extern "system" fn hands_in(record: usize, b: usize, c: usize, d: usize) -> usize {
    let base = BASE.load(Ordering::Relaxed);
    if TAIL.load(Ordering::Relaxed) == 0 {
        // SAFETY: the render thread, in a frame whose update thread stands.
        unsafe { give_back(requests(base)) };
    }
    // (`LARP_DEFER_LATE`: pieces the last lists left to our threads may be out still.)
    let rule = pieces();
    // SAFETY: the title's render thread inside `run_phases`, after the wait for this record.
    unsafe { ask(base, || rule == Pieces::Free || larp_gpu::pieces_out() == 0) };
    // SAFETY: the function the call named.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(base + HAND_IN) };
    let result = original(record, b, c, d);
    if rule == Pieces::Again && larp_gpu::pieces_out() != 0 && ARMED.load(Ordering::Acquire) && TAIL.load(Ordering::Relaxed) == 0 {
        let most = STATE.try_lock().map_or(0, |state| state.0.may_stand());
        // SAFETY: as above, with this record handed in too.
        if most != 0 && unsafe { all_recorded(base) && card_through(base) } {
            let (none, spent) = pieces_wait(most, larp_gpu::pieces_out);
            if let Ok(mut state) = STATE.try_lock() {
                state.0.stood += spent;
            }
            for (sum, add) in PIECES_STOOD.iter().zip([1, u64::from(none), spent]) {
                sum.fetch_add(add, Ordering::Relaxed);
            }
            if none {
                // SAFETY: as above.
                unsafe { ask(base, || true) };
            }
        }
    }
    result
}

/// Releases the update thread here if this is the frame's first hand-in where it may: every record finished, the
/// last phase next, nothing in the way among our own pieces (`free`, asked after the records) and the card through.
///
/// # Safety
/// The title's render thread inside `run_phases`, around a hand-in.
unsafe fn ask(base: usize, free: impl FnOnce() -> bool) {
    let Ok(mut state) = STATE.try_lock() else {
        return;
    };
    // SAFETY: by contract.
    let done = unsafe { all_done(base, free) };
    let before = state.0.allowed.is_some();
    // SAFETY: by contract.
    state.0.hands_in(now_ns(), done, || unsafe { card_through(base) });
    let now = !before && state.0.allowed.is_some();
    drop(state);
    if now && ARMED.load(Ordering::Acquire) && TAIL.load(Ordering::Relaxed) == 0 {
        // SAFETY: by contract; every record is finished, the last phase comes next and the card is through.
        if unsafe { rare(base) } {
            RARE.fetch_add(1, Ordering::Relaxed);
        } else {
            unsafe { release_early(base) };
        }
    }
}

/// In place of the release at its one call (`LARP_EARLY_FLIP=count`).
extern "system" fn releases(semaphore: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the function the call named.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(BASE.load(Ordering::Relaxed) + RELEASE) };
    let result = original(semaphore, b, c, d);
    frame_ends();
    result
}

/// Counts a frame at the end of its tail; every [`LINE_EVERY`] frames says what the counts are.
fn frame_ends() {
    let line = STATE.try_lock().ok().and_then(|mut state| {
        let frame = std::mem::take(&mut state.0);
        state.1.frame(frame, now_ns());
        (state.1.frames >= LINE_EVERY).then(|| std::mem::take(&mut state.1))
    });
    if let Some(n) = line {
        tracing::info!(
            "early flip: over {} frames all lists were recorded before the release in {} ({:.0} us before it), and the card was through too in {} ({:.0} us)",
            n.frames,
            n.ready,
            mean_us(n.ready_ns, n.ready),
            n.allowed,
            mean_us(n.allowed_ns, n.allowed),
        );
        if ARMED.load(Ordering::Relaxed) {
            let take = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
            let [[jobs, jobs_ns, jobs_max], [steps, steps_ns, steps_max]] = [0, 1].map(|i| [0, 1, 2].map(|j| take(&STOOD[i][j])));
            tracing::info!(
                "early flip: {} releases came early; the job that takes the next frame stood for the tail {jobs} times ({:.0} us each, longest {:.0}), the update thread's step {steps} times ({:.0} us each, longest {:.0}); tails without a present {}, waits over half a second {}, frames left alone {}, requests kept back {}, phase lists miscounted {}",
                take(&EARLY),
                mean_us(jobs_ns, jobs),
                jobs_max as f64 / 1000.0,
                mean_us(steps_ns, steps),
                steps_max as f64 / 1000.0,
                take(&UNPRESENTED),
                take(&LONG_WAITS),
                take(&RARE),
                take(&KEPT),
                take(&MISCOUNTED),
            );
            let [stood, ended, ns] = [0, 1, 2].map(|i| take(&PIECES_STOOD[i]));
            if stood != 0 {
                tracing::info!("early flip: the render thread waited {stood} times for the last pieces of the lists ({:.0} us each), {ended} times long enough", mean_us(ns, stood));
            }
        }
    }
}

/// Whether the bytes at `at` of the title are `old`.
///
/// # Safety
/// `[at, at + old.len())` is mapped.
unsafe fn holds(base: usize, at: usize, old: &[u8]) -> bool {
    // SAFETY: by contract.
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, old.len()) == old }
}

/// Places `LARP_EARLY_FLIP=1`: all of it or, where a byte differs, nothing. A place that cannot be written leaves
/// the early release off; what stands by then does what the title did.
fn install_early(base: usize) {
    let places: [(usize, &[u8]); 6] = [
        (HANDS_IN, &HANDS_IN_OLD),
        (VIEW_FLIPS, &VIEW_FLIPS_OLD),
        (RELEASE, &RELEASE_OLD),
        (RAISES, &RAISES_OLD),
        (TAKES, &TAKES_OLD),
        (ENDS, &ENDS_OLD),
    ];
    // SAFETY: inside the mapped image of the build, read only.
    if let Some((at, _)) = places.iter().find(|(at, old)| !unsafe { holds(base, *at, old) }) {
        tracing::warn!("early flip (LARP_EARLY_FLIP=1): the title's code at title+{at:#x} differs; nothing placed");
        return;
    }
    let stub = raise_stub(RAISED.as_ptr() as usize, base + NUMBER);
    // SAFETY: the title does not run yet; each place holds the bytes given, whole instructions that no branch enters
    // but at the first; each hook has the function's signature (the ones here take at most one argument, the hand-in
    // four) and goes on to it; the stub changes rax and the flags only, which are free there.
    let placed = unsafe {
        larp_loader::detour(base + RELEASE, &RELEASE_OLD, &[], release_or_end as *const () as usize, &RELEASE_ORIGINAL)
            .and_then(|()| larp_loader::detour(base + TAKES, &TAKES_OLD, &[], takes_frame as *const () as usize, &TAKES_ORIGINAL))
            .and_then(|()| larp_loader::detour(base + ENDS, &ENDS_OLD, &[ENDS_RIP], ends_step as *const () as usize, &ENDS_ORIGINAL))
            .and_then(|()| larp_loader::call_site(base + VIEW_FLIPS, &VIEW_FLIPS_OLD, changes_view as *const () as usize))
            .and_then(|()| larp_loader::call_stub(base + RAISES, &RAISES_OLD, &stub))
            .and_then(|()| larp_loader::call_site(base + HANDS_IN, &HANDS_IN_OLD, hands_in as *const () as usize))
    };
    match placed {
        Ok(()) => {
            ARMED.store(true, Ordering::Release);
            tracing::info!("early flip: the next frame begins once this one's lists are recorded and the card is through with the one before (LARP_EARLY_FLIP=1; off by default)");
        }
        Err(e) => tracing::warn!("early flip (LARP_EARLY_FLIP=1): not placed ({e:?}); the title's order stays"),
    }
}

/// Puts the counter in when `LARP_EARLY_FLIP=count`, the early release when it is 1 (or `auto`
/// on a wide processor), in the build `blake3_hex` names.
pub fn install(blake3_hex: &str, base: usize, image_size: usize) {
    let mode = std::env::var("LARP_EARLY_FLIP").unwrap_or_default();
    // (`auto`: 1 with 12 logical processors or more. On 8, where the card was the limit, half the frames could begin
    // early and neither of two pairs got shorter, 12-23.)
    let mode = if larp_gpu::cpus::on_or_wide(Some(&mode)) { "1" } else { mode.trim() };
    if mode != "count" && mode != "1" {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(crate::titleguards::BUILD) || UNFINISHED + 4 > image_size {
        return;
    }
    // SAFETY: inside the mapped image of the build, read only.
    if !unsafe { holds(base, REACHED, &REACHED_OLD) } {
        tracing::warn!("early flip (LARP_EARLY_FLIP): the title's question to the card differs; not placed");
        return;
    }
    BASE.store(base, Ordering::Release);
    if mode == "1" {
        install_early(base);
        return;
    }
    for (what, at, old, hook) in [
        ("the hand-in", HANDS_IN, &HANDS_IN_OLD, hands_in as *const () as usize),
        ("the release", RELEASES, &RELEASES_OLD, releases as *const () as usize),
    ] {
        // SAFETY: a direct call of the mapped image with these bytes; the title does not run yet; the hook has the
        // called function's signature and calls it.
        match unsafe { larp_loader::call_site(base + at, old, hook) } {
            Ok(()) => tracing::info!("early flip: {what} at title+{at:#x} is timed (LARP_EARLY_FLIP=count; nothing else changes)"),
            Err(e) => tracing::warn!("early flip (LARP_EARLY_FLIP): {what} at title+{at:#x} not placed ({e:?})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_ready_at_the_first_hand_in_with_all_recorded_and_allowed_once_the_card_is_through() {
        let mut f = Frame::default();
        f.hands_in(10, false, || panic!("the card is asked only once all is recorded"));
        f.hands_in(20, true, || false);
        f.hands_in(30, true, || true);
        f.hands_in(40, true, || panic!("asked no more"));
        assert_eq!((f.ready, f.allowed), (Some(20), Some(30)));
        let mut n = Count::default();
        n.frame(f, 100);
        n.frame(Frame { ready: Some(150), allowed: None, stood: 0 }, 160);
        n.frame(Frame::default(), 200);
        assert_eq!(n, Count { frames: 3, ready: 2, ready_ns: 90, allowed: 1, allowed_ns: 70 });
        assert_eq!(mean_us(n.ready_ns, 0), 0.0);
    }

    #[test]
    fn a_frame_with_a_piece_out_is_allowed_at_the_second_asking() {
        let mut f = Frame::default();
        f.hands_in(10, false, || panic!("the card is asked only once no piece is out"));
        assert_eq!(f.may_stand(), PIECES_WAIT);
        let left = std::cell::Cell::new(40u64);
        let (none, spent) = pieces_wait(1_000_000_000, || {
            left.set(left.get() - 1);
            left.get()
        });
        assert!(none && left.get() == 0);
        f.stood += spent;
        f.hands_in(20, none, || true);
        assert_eq!((f.ready, f.allowed, f.may_stand()), (Some(20), Some(20), 0), "allowed: no more waits");
        // Out of time: not allowed, and what was waited counts for the whole frame.
        let mut f = Frame::default();
        let (none, spent) = pieces_wait(f.may_stand(), || 1);
        assert!(!none && spent >= PIECES_WAIT);
        f.stood += spent;
        assert_eq!((f.allowed, f.may_stand()), (None, 0));
        assert_eq!([None, Some(" again "), Some("free"), Some("x")].map(pieces_of), [Pieces::Ask, Pieces::Again, Pieces::Free, Pieces::Ask]);
    }

    #[test]
    fn the_calls_name_the_functions_the_hooks_go_on_to() {
        let to = |at: usize, old: [u8; 5]| (at + 5).wrapping_add_signed(i32::from_le_bytes(old[1..].try_into().unwrap()) as isize);
        assert_eq!(to(HANDS_IN, HANDS_IN_OLD), HAND_IN);
        assert_eq!(to(RELEASES, RELEASES_OLD), RELEASE);
        assert_eq!(to(VIEW_FLIPS, VIEW_FLIPS_OLD), VIEW_FLIP);
        let number = (RAISES + 6).wrapping_add_signed(i32::from_le_bytes(RAISES_OLD[2..].try_into().unwrap()) as isize);
        assert_eq!(number, NUMBER);
        let list = (ENDS + 11).wrapping_add_signed(i32::from_le_bytes(ENDS_OLD[ENDS_RIP..].try_into().unwrap()) as isize);
        assert_eq!(list, LIST);
    }

    #[test]
    fn the_stub_raises_the_number_but_for_the_one_time_it_was_raised_before() {
        let (mut raised, mut number) = (0u8, 7u32);
        let stub = raise_stub(&raw mut raised as usize, &raw mut number as usize);
        // The two branches, by hand: the jump goes over `mov rax, number; inc; ret`.
        assert_eq!(stub[13..15], [0x75, 0x0D]);
        assert_eq!(stub[15 + 0x0D..], [0xC6, 0x00, 0x00, 0xC3]);
        // SAFETY: a page of ours; the stub is a function of no arguments that ends in `ret`.
        unsafe {
            use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(stub.as_ptr(), page.cast(), stub.len());
            let run: extern "system" fn() = std::mem::transmute(page);
            run();
            assert_eq!(((&raw const number).read_volatile(), (&raw const raised).read_volatile()), (8, 0));
            (&raw mut raised).write_volatile(1);
            run();
            assert_eq!(((&raw const number).read_volatile(), (&raw const raised).read_volatile()), (8, 0), "raised before");
            run();
            assert_eq!((&raw const number).read_volatile(), 9);
            VirtualFree(page, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn a_request_made_in_a_released_tail_is_there_again_in_the_next_frame() {
        let mut flags = [0u8, 0x40];
        let at = [&raw mut flags[0], &raw mut flags[1]];
        // SAFETY: the bytes of `flags`, for as long as the test runs.
        let now = || unsafe { [at[0].read_volatile(), at[1].read_volatile()] };
        let ask = |reset: u8, callback: u8| unsafe {
            at[0].write_volatile(reset);
            at[1].write_volatile(0x40 | callback);
        };
        unsafe {
            keep_back(at);
            give_back(at);
            assert_eq!(now(), [0, 0x40], "nothing asked for, nothing put back");
            for (reset, callback) in [(1, 0), (0, 1), (1, 1)] {
                ask(reset, callback);
                keep_back(at);
                assert_eq!(now(), [0, 0x40], "the tail sees no request, the other bits stay");
                give_back(at);
                assert_eq!(now(), [reset, 0x40 | callback], "the next frame sees it");
                ask(0, 0);
                give_back(at);
                assert_eq!(now(), [0, 0x40], "once");
                // The same with a next frame that hands nothing in.
                ask(reset, callback);
                before_the_questions(true, at);
                assert_eq!(now(), [0, 0x40], "not in the released tail");
                before_the_questions(false, at);
                assert_eq!(now(), [reset, 0x40 | callback], "the empty frame's tail is asked about it");
                before_the_questions(false, at);
                assert_eq!(now(), [reset, 0x40 | callback], "what the title asks for itself stays");
                ask(0, 0);
            }
        }
        assert_eq!(KEPT.load(Ordering::Relaxed), 6);
    }

    #[test]
    fn a_list_that_loses_a_step_of_its_count_shows() {
        let last = AtomicU32::new(u32::MAX);
        let mut list = vec![0u32; 0x460 / 4];
        let mut step = |end: u32, at: u32, count: u32| {
            list[LIST_END / 4] = end;
            list[LIST_AT / 4] = at;
            list[LIST_COUNT / 4] = count;
            // SAFETY: a list of ours, long enough for the three words.
            drifted(&last, unsafe { drift(list.as_ptr() as usize) })
        };
        assert!(!step(9, 4, 5), "the first says what the title's own difference is");
        assert!(!step(20, 9, 11) && !step(2, 125, 5) && !step(7, 7, 0));
        assert!(step(9, 4, 4), "one step lost");
        assert!(!step(20, 9, 10), "said once");
    }

    #[test]
    fn a_wait_stands_until_the_tail_ends_and_not_on_the_tails_own_thread() {
        tail_wait(0);
        assert_eq!(STOOD[0][0].load(Ordering::Relaxed), 0, "no tail, no wait");
        // SAFETY: a plain call.
        TAIL_THREAD.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Ordering::Relaxed);
        TAIL.store(1, Ordering::Release);
        tail_wait(0);
        assert_eq!(STOOD[0][0].load(Ordering::Relaxed), 0, "the tail's own thread goes on");
        let other = std::thread::spawn(|| {
            tail_wait(0);
            TAIL.load(Ordering::Acquire)
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        TAIL.store(0, Ordering::Release);
        // SAFETY: the address waited on.
        unsafe { windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const TAIL).cast()) };
        assert_eq!(other.join().unwrap(), 0);
        assert!(STOOD[0][2].load(Ordering::Relaxed) >= 20_000_000 && LONG_WAITS.load(Ordering::Relaxed) == 0);
    }

    #[test]
    fn the_list_is_read_as_the_title_keeps_it() {
        let mut entry = [0u8; 64];
        entry[ENTRY_PHASE..][..4].copy_from_slice(&64u32.to_le_bytes());
        let mut list = vec![0u8; 0x460];
        list[LIST_AT..][..4].copy_from_slice(&3u32.to_le_bytes());
        list[LIST_ENTRIES + 24..][..8].copy_from_slice(&(entry.as_ptr() as u64).to_le_bytes());
        // Only the two places read, in a block that stands for the image's end.
        let mut image = vec![0u8; UNFINISHED - LIST + 4];
        image[..8].copy_from_slice(&(list.as_ptr() as u64).to_le_bytes());
        let base = (image.as_ptr() as usize).wrapping_sub(LIST);
        assert!(unsafe { all_recorded(base) });
        image[UNFINISHED - LIST] = 1;
        assert!(!unsafe { all_recorded(base) }, "a record is not finished");
        // Our pieces are asked about after the records: the record's thread may leave one until it is done.
        assert!(!unsafe { all_done(base, || panic!("asked before the records are finished")) });
        image[UNFINISHED - LIST] = 0;
        assert!(!unsafe { all_done(base, || false) } && unsafe { all_done(base, || true) });
        entry[ENTRY_PHASE] = 1;
        assert!(!unsafe { all_recorded(base) }, "another phase comes first");
    }
}
