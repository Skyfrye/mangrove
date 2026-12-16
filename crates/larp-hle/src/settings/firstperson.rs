//! The title's first-person view and settings, and a probe of its cameras.
//!
//! [`toggle`] (the bindings' `FirstPerson`, V by default) switches the game's own first-person
//! view, after Kerosene (ACDevkit, MIT) and ChuangHoward902/first-person-native (MIT): see
//! `view`. On by default; `LARP_FIRST_PERSON=0` leaves the title's camera alone.
//!
//! The profile part of the settings block holds a first-person group
//! (block +0xF0 to +0x104: field of view on foot and in vehicles, auto
//! level, head bob, ragdoll, cover, vehicles, underwater). Its rows carry a
//! visibility condition: the settings manager's dependency flag 0x1d must
//! answer 1. The title's dependency getter (`settings_dependency(manager,
//! flag, block)`, the manager's vt+0xF8) is a switch on the flag whose case
//! 0x1d was compiled to "false", so the Camera tab never shows the group.
//! [`install`] points that case at the switch's constant-true case (the one
//! flag 1 uses), and the rows show. Only the Settings screen asks the
//! getter (its two callers are the row condition and the row refresh).
//!
//! `LARP_FP_PROBE=1` logs the camera system as it runs, for working out
//! what reaches the title's first-person camera: the camera metadata asked
//! for by hash and who asked, every camera made (its vtable), the gameplay
//! director's and the dominant director's current camera when it changes,
//! and the state of the director that owns the first-person camera.
//! `LARP_FP_FORCE=<from>-<to>` (seconds since start) sets that director's
//! activation bit in the window. `LARP_FP_VIEW_BUTTON=1` holds the title's
//! View Button setting at "toggle camera view" ([`applying`]).

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use larp_loader::callhook::{self, Regs};

/// The build these offsets are of.
pub const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The dependency getter's jump table (`settings_dependency`, image
/// +0x2243190; `lea rcx, [rip+..]` at +0x22431a7): 0x36 signed offsets
/// from the table, flag - 1 the index.
const DEP_TABLE: usize = 0x674_C4BC;
/// The getter's `lea rcx, [rip + table]`.
const DEP_TABLE_LEA: usize = 0x224_31A7;
/// The case of flag 1: `mov sil, 1; jmp epilogue`.
const DEP_TRUE_CASE: usize = 0x224_32F9;
/// The shared epilogue (`and sil, 1; mov eax, esi; ...; ret`), where flag
/// 0x1d jumps with `sil` 0.
const DEP_EPILOGUE: usize = 0x224_33B7;
/// The first-person rows' flag.
const FIRST_PERSON_FLAG: usize = 0x1d;

/// Whether the first-person rows were made visible.
static ROWS_SHOWN: AtomicU8 = AtomicU8::new(0);

/// The View Button setting's field in the settings block (member
/// `1a2061ac`, an int: 0 the View button opens the map, 1 it toggles the
/// camera view; read by `view_button()`, image +0x5369d0, for the input
/// map).
const VIEW_BUTTON_AT: usize = 0x214;

/// `LARP_FP_VIEW_BUTTON=<n>`: the title's View Button setting held at `n`
/// in every settings block the title applies (a diagnostic for finding the
/// first-person camera: 1 makes the View button toggle the camera view).
fn view_button_wanted() -> Option<i32> {
    static WANT: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *WANT.get_or_init(|| std::env::var("LARP_FP_VIEW_BUTTON").ok().and_then(|v| v.trim().parse().ok()))
}

/// At the title's settings apply: the View Button setting held at
/// `LARP_FP_VIEW_BUTTON`'s value, if set.
///
/// # Safety
/// `block` is the title's settings block, writable.
pub unsafe fn applying(block: *mut u8) {
    let Some(v) = view_button_wanted() else { return };
    // SAFETY: the caller's block; the field lies inside it.
    let at = unsafe { block.add(VIEW_BUTTON_AT).cast::<i32>() };
    // SAFETY: as above.
    let was = unsafe { at.read_unaligned() };
    if was != v {
        // SAFETY: as above, writable.
        unsafe { at.write_unaligned(v) };
        println!("firstperson    View Button setting {was} -> {v} (LARP_FP_VIEW_BUTTON)");
    }
}

/// Whether the Settings screen shows the title's first-person rows
/// (`LARP_FIRST_PERSON_ROWS=1`; off by default while their effect in play
/// is unconfirmed).
pub fn rows_wanted() -> bool {
    std::env::var("LARP_FIRST_PERSON_ROWS").is_ok_and(|v| v == "1")
}

/// The first-person rows were made visible in this run.
pub fn rows_shown() -> bool {
    ROWS_SHOWN.load(Ordering::Relaxed) == 1
}

/// Puts the first-person view switch in ([`toggle`]), makes the first-person
/// rows visible (`LARP_FIRST_PERSON_ROWS=1`) and, with `LARP_FP_PROBE=1`, puts
/// the camera probe in.
///
/// # Safety
/// `base` is the mapped title image of [`BUILD`], and no title thread runs.
pub unsafe fn install(base: usize) {
    // SAFETY: the caller's promise.
    unsafe { view::install(base) };
    // SAFETY: the caller's promise.
    unsafe { blink::install(base) };
    if rows_wanted() {
        // SAFETY: the caller's promise.
        match unsafe { show_rows(base) } {
            Ok(()) => {
                ROWS_SHOWN.store(1, Ordering::Relaxed);
                println!("firstperson    the Camera tab shows the title's first-person rows (dependency flag 0x1d answers 1)");
            }
            Err(e) => println!("firstperson    the first-person rows stay hidden: {e}"),
        }
    }
    if std::env::var("LARP_FP_PROBE").is_ok_and(|v| v == "1") {
        // SAFETY: the caller's promise.
        unsafe { probe::install(base) };
    }
}

/// No first-person blink when the phone or a handheld tool comes out while already in first
/// person (larpcity/larp PR #2767, its third part).
///
/// The camera behaviours' update (`camAnimPostFXBehavior::Update`, +0x4238A40) starts the
/// gameplay director's first-person transition blink (`AnimPostFX::Start(hash, layer, ...)` at
/// +0xB2CB00, layer 0x11, the hash in the director's metadata +0x190) whenever a camera sub-state
/// (phone, handheld tool) asks for it, also when the view is in first person already: a black
/// blink each time the phone comes out. The call at +0x4238A7D is pointed at [`start`], which
/// leaves out only that blink while the gameplay director is the one drawn, is in first person
/// (+0xBEC) and is not switching (+0xBF1 to third, +0xBF2 to first person). Every other effect,
/// the real 3P <-> 1P switches' blinks and third person's phone blinks start as before.
/// `LARP_FP_BLINK=1` keeps the blink.
mod blink {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use larp_loader::callhook;

    /// The call (`mov byte [rsp+20h], 0; call Start; mov rcx, [rsi+48h]`).
    const CALL: usize = 0x423_8A7D;
    const CALL_AROUND: (usize, [u8; 9]) = (0x423_8A78, [0xC6, 0x44, 0x24, 0x20, 0x00, 0xE8, 0x7E, 0x40, 0x8F]);
    /// `AnimPostFX::Start`: its first bytes (`push r15; push r14; push r13; push r12; push rsi;
    /// push rdi; push rbp; push rbx; sub rsp, 78h`).
    const START: usize = 0xB2_CB00;
    const START_BYTES: [u8; 16] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x78];
    const GAMEPLAY_DIRECTOR: usize = 0x99F_ECE8;
    const DOMINANT_DIRECTOR: usize = 0x98C_14E8;
    /// The director's metadata, and the first-person blink's hash in it.
    const META: usize = 0x270;
    const META_BLINK: usize = 0x190;
    const FIRST_PERSON: usize = 0xBEC;
    const SWITCHING_TO_THIRD: usize = 0xBF1;
    const SWITCHING_TO_FIRST: usize = 0xBF2;
    const BLINK_LAYER: u32 = 0x11;

    static BASE: AtomicUsize = AtomicUsize::new(0);
    static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

    type Start = unsafe extern "win64" fn(u32, u32, u32, f32, u8) -> u64;

    fn ptr_ok(p: u64) -> bool {
        (0x10000..0x7FFF_FFFF_0000).contains(&p)
    }

    /// Whether to leave this start out: the first-person blink while settled in first person.
    pub(super) fn leave_out(layer: u32, hash: u32, blink: u32, drawn: bool, first: bool, to_third: bool, to_first: bool) -> bool {
        layer == BLINK_LAYER && blink != 0 && hash == blink && drawn && first && !to_third && !to_first
    }

    /// In place of `AnimPostFX::Start` at the camera behaviours' call.
    unsafe extern "win64" fn start(hash: u32, layer: u32, a: u32, b: f32, c: u8) -> u64 {
        let base = BASE.load(Ordering::Relaxed);
        if layer == BLINK_LAYER {
            // SAFETY: the title's globals and the director they point at (checked for a sane
            // address); the director lives as long as the game.
            let skip = unsafe {
                let gp = ((base + GAMEPLAY_DIRECTOR) as *const u64).read_unaligned();
                let dom = ((base + DOMINANT_DIRECTOR) as *const u64).read_unaligned();
                ptr_ok(gp) && {
                    let p = gp as *const u8;
                    let meta = p.add(META).cast::<u64>().read_unaligned();
                    ptr_ok(meta)
                        && leave_out(
                            layer,
                            hash,
                            (meta as *const u8).add(META_BLINK).cast::<u32>().read_unaligned(),
                            dom == gp,
                            p.add(FIRST_PERSON).read() != 0,
                            p.add(SWITCHING_TO_THIRD).read() != 0,
                            p.add(SWITCHING_TO_FIRST).read() != 0,
                        )
                }
            };
            if skip {
                if LEFT_OUT.fetch_add(1, Ordering::Relaxed) == 0 {
                    println!("firstperson    left out a first-person blink (phone or tool out while in first person; more not logged)");
                }
                return 0;
            }
        }
        // SAFETY: the title's function, with the arguments its caller gave.
        unsafe { std::mem::transmute::<usize, Start>(base + START)(hash, layer, a, b, c) }
    }

    /// # Safety
    /// `base` is the mapped title image of [`super::BUILD`], and no title thread runs.
    pub(super) unsafe fn install(base: usize) {
        if std::env::var("LARP_FP_BLINK").is_ok_and(|v| v.trim() == "1") {
            return;
        }
        // SAFETY: the caller's mapped image; both ranges lie inside it.
        let (around, entry) = unsafe {
            (
                std::slice::from_raw_parts((base + CALL_AROUND.0) as *const u8, CALL_AROUND.1.len()),
                std::slice::from_raw_parts((base + START) as *const u8, START_BYTES.len()),
            )
        };
        if around != CALL_AROUND.1 || entry != START_BYTES {
            println!("firstperson    the first-person blink stays: the camera effect call is not as expected ({around:02x?} / {entry:02x?})");
            return;
        }
        BASE.store(base, Ordering::Relaxed);
        // SAFETY: the caller's promise; `start` takes Start's arguments, win64.
        match unsafe { callhook::replace_call(base + CALL, base + START, start as Start as usize) } {
            Ok(()) => println!("firstperson    no first-person blink when the phone or a tool comes out in first person (larpcity/larp #2767)"),
            Err(e) => println!("firstperson    the first-person blink stays: {e}"),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::leave_out;

        #[test]
        fn only_the_blink_while_settled_in_first_person() {
            const B: u32 = 0xB3BB_5C45;
            assert!(leave_out(0x11, B, B, true, true, false, false));
            // Third person's phone, a real switch either way, another director, another effect.
            assert!(!leave_out(0x11, B, B, true, false, false, false));
            assert!(!leave_out(0x11, B, B, true, true, true, false));
            assert!(!leave_out(0x11, B, B, true, true, false, true));
            assert!(!leave_out(0x11, B, B, false, true, false, false));
            assert!(!leave_out(0x11, 0x1234_5678, B, true, true, false, false));
            assert!(!leave_out(0x0C, B, B, true, true, false, false));
            assert!(!leave_out(0x11, 0, 0, true, true, false, false));
        }
    }
}

/// The game's own first-person view as the player's switch ([`toggle`]: the bindings'
/// `FirstPerson`, V by default, GTA V's next-camera key).
///
/// Ported from Kerosene (ACDevkit, MIT; `src/firstperson.cpp`, `research/camera/NOTES.md`),
/// whose fields and call ChuangHoward902/first-person-native (MIT) found. The title keeps the
/// on-foot view mode in a camera component (vtable image +0x65B7D70, made by a factory, so no
/// global points at it): `+0x98` the current mode (0 third person, 2 first person), `+0xA4` a
/// one-shot override and `+0xA8` the requested mode (-1 none). Its per-frame update (vtable slot
/// 5, +0x42240E0) calls the view-mode switch (+0xAA00F0) with the component in `rcx`, once, at
/// +0x4224457 (not while the pause menu is up); when the request differs from the current mode
/// the switch runs the title's own change (head hiding, first-person aim and controls). Kerosene
/// catches the component by redirecting that call for a frame; larp loads the title itself, so
/// the switch's entry is hooked and the request set there, before the switch reads it.
///
/// On: the request is 2 every frame. A request of -1 never switches back, so off asks for 0 until
/// the view has left first person (at most 2 s), then gives the title its own value back. In a
/// vehicle the view goes back to third person and first person returns on foot
/// (`LARP_FIRST_PERSON_VEHICLES=1` keeps it); cut-scenes and mission cameras are the title's, the
/// request applying after them. `LARP_FIRST_PERSON=0` leaves the title alone; `=start` begins in
/// first person.
mod view {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use larp_loader::callhook::{self, Regs};

    /// The view-mode switch, `switch(component)`: its first bytes (`push rsi; push rdi; push
    /// rbx; sub rsp, 20h; mov rsi, rcx; mov ecx, [rcx+0A4h]; mov ebx, [rsi+0A8h]`), the first 7
    /// of them the hooked prologue.
    const SWITCH: usize = 0xAA_00F0;
    const SWITCH_START: [u8; 22] = [
        0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE, 0x8B, 0x89, 0xA4, 0x00, 0x00, 0x00, 0x8B, 0x9E,
        0xA8, 0x00, 0x00, 0x00,
    ];
    const PROLOGUE: usize = 7;
    /// `cmp dword [rsi+98h], 2` in the switch: +0x98 the mode, 2 first person.
    const SWITCH_COMPARE: (usize, [u8; 7]) = (0x41, [0x83, 0xBE, 0x98, 0x00, 0x00, 0x00, 0x02]);
    /// The update's call (`mov rcx, rsi; call switch; mov rcx, rsi`); changed by another
    /// first-person mod, this one stays off.
    const CALL: (usize, [u8; 11]) = (0x422_4454, [0x48, 0x89, 0xF1, 0xE8, 0x94, 0xBC, 0x87, 0xFC, 0x48, 0x89, 0xF1]);
    /// The component's vtable and its slot 5, the per-frame update.
    const VTABLE: usize = 0x65B_7D70;
    const UPDATE: usize = 0x422_40E0;
    const PREFERRED: usize = 0x1_4000_0000;
    const MODE: usize = 0x98;
    const REQUEST: usize = 0xA8;
    const FIRST: i32 = 2;
    const THIRD: i32 = 0;
    /// How long off waits for the view to leave first person before the title's value goes back.
    const SWITCH_BACK: Duration = Duration::from_secs(2);

    static BASE: AtomicUsize = AtomicUsize::new(0);
    /// The switch is hooked.
    static READY: AtomicBool = AtomicBool::new(false);
    /// The player wants first person.
    static WANT: AtomicBool = AtomicBool::new(false);
    /// The key is on (Menyoo's Mods submenu turns it off and on while the game runs).
    static KEY_ON: AtomicBool = AtomicBool::new(true);

    /// The key on or off while the game runs: off goes back to third person and the key does
    /// nothing until it is on again.
    pub fn set_key_enabled(on: bool) {
        KEY_ON.store(on, Ordering::Relaxed);
        if !on && WANT.swap(false, Ordering::Relaxed) {
            larp_gpu::framewarp::set_first_person(false);
        }
        println!("firstperson    the first-person key turned {} (Menyoo's Mods)", if on { "on" } else { "off" });
    }

    /// Whether the view switch is hooked (the key can work in this run).
    pub fn key_ready() -> bool {
        READY.load(Ordering::Relaxed)
    }

    /// `LARP_FIRST_PERSON`: `None` off (`0`), else whether to begin in first person (`start`).
    fn switch() -> Option<bool> {
        static S: OnceLock<Option<bool>> = OnceLock::new();
        *S.get_or_init(|| match std::env::var("LARP_FIRST_PERSON").ok().as_deref().map(str::trim) {
            Some("0") => None,
            Some(v) if v.eq_ignore_ascii_case("start") || v == "2" => Some(true),
            _ => Some(false),
        })
    }

    fn vehicles() -> bool {
        static V: OnceLock<bool> = OnceLock::new();
        *V.get_or_init(|| std::env::var("LARP_FIRST_PERSON_VEHICLES").is_ok_and(|v| v.trim() == "1"))
    }

    /// The hook on the switch, after its bytes and the component's class are checked.
    ///
    /// # Safety
    /// `base` is the mapped title image of [`super::BUILD`], and no title thread runs.
    pub(super) unsafe fn install(base: usize) {
        let Some(start) = switch() else {
            println!("firstperson    the first-person key is off (LARP_FIRST_PERSON=0)");
            return;
        };
        // SAFETY: the caller's mapped image; every range lies inside it.
        let bytes = |at: usize, n: usize| unsafe { std::slice::from_raw_parts((base + at) as *const u8, n) };
        let why = if bytes(CALL.0, CALL.1.len()) != CALL.1 {
            Some(format!("the camera update's call is not as expected (t+{:#x}: {:02x?}): another first-person mod?", CALL.0, bytes(CALL.0, CALL.1.len())))
        } else if bytes(SWITCH, SWITCH_START.len()) != SWITCH_START {
            Some(format!("the view-mode switch is not as expected (t+{SWITCH:#x}: {:02x?})", bytes(SWITCH, SWITCH_START.len())))
        } else if bytes(SWITCH + SWITCH_COMPARE.0, SWITCH_COMPARE.1.len()) != SWITCH_COMPARE.1 {
            Some(format!("the switch's first-person compare is not at t+{:#x}", SWITCH + SWITCH_COMPARE.0))
        } else {
            // SAFETY: inside the image.
            let slot = unsafe { ((base + VTABLE + 5 * 8) as *const usize).read_unaligned() };
            (slot != base + UPDATE && slot != PREFERRED + UPDATE)
                .then(|| format!("the camera class is not as expected (vtable slot 5 {slot:#x})"))
        };
        if let Some(why) = why {
            println!("firstperson    the first-person key does nothing: {why}");
            return;
        }
        BASE.store(base, Ordering::Relaxed);
        // SAFETY: the caller's promise; `hook_entry` compares the prologue first.
        match unsafe { callhook::hook_entry(base + SWITCH, &SWITCH_START[..PROLOGUE], switching) } {
            Ok(()) => {
                READY.store(true, Ordering::Relaxed);
                WANT.store(start, Ordering::Relaxed);
                larp_gpu::framewarp::set_first_person(on());
                println!(
                    "firstperson    the first-person key switches the game's own first-person view (begins in {}; in vehicles {}); \
                     after Kerosene (ACDevkit, MIT) and ChuangHoward902/first-person-native (MIT)",
                    if start { "first person" } else { "third person" },
                    if vehicles() { "kept" } else { "third person" }
                );
            }
            Err(e) => println!("firstperson    the first-person key does nothing: the switch is not hooked: {e}"),
        }
    }

    /// Switches between first and third person (the bindings' `FirstPerson`).
    pub fn toggle() {
        if !KEY_ON.load(Ordering::Relaxed) {
            return;
        }
        if !READY.load(Ordering::Relaxed) {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                println!("firstperson    the first-person key was pressed, but the view switch is not in (see the start)");
            }
            return;
        }
        let on = !WANT.fetch_xor(true, Ordering::Relaxed);
        larp_gpu::framewarp::set_first_person(on);
        println!("firstperson    {} person (the first-person key)", if on { "first" } else { "third" });
    }

    /// Whether the player has first person on.
    pub fn on() -> bool {
        READY.load(Ordering::Relaxed) && WANT.load(Ordering::Relaxed)
    }

    /// The switch's component and what was done to it.
    #[derive(Default)]
    struct State {
        component: usize,
        /// Its mode as last seen.
        mode: Option<i32>,
        /// The request is ours (2).
        applied: bool,
        /// The request before it was ours (the title's: -1, none).
        saved: i32,
        /// Third person was asked for; the saved request goes back once the view has left first
        /// person, or at this time.
        restore_by: Option<Instant>,
        /// In a vehicle: first person waits.
        paused: bool,
    }

    fn state() -> std::sync::MutexGuard<'static, State> {
        static S: Mutex<State> = Mutex::new(State {
            component: 0,
            mode: None,
            applied: false,
            saved: -1,
            restore_by: None,
            paused: false,
        });
        S.lock().unwrap_or_else(|e| e.into_inner())
    }

    unsafe extern "C" fn switching(regs: *mut Regs) {
        // SAFETY: `callhook`'s saved registers.
        let c = unsafe { (*regs).rcx } as usize;
        let _ = std::panic::catch_unwind(|| {
            // SAFETY: the switch's argument, checked to be the component before use.
            unsafe { step(c) }
        });
    }

    /// # Safety
    /// `c` is the switch's argument.
    unsafe fn step(c: usize) {
        let base = BASE.load(Ordering::Relaxed);
        if c < 0x1_0000 || c % 8 != 0 {
            return;
        }
        // SAFETY: the object the title is about to switch; its first word is its vtable.
        if unsafe { (c as *const usize).read() } != base + VTABLE {
            return;
        }
        // SAFETY: the component, checked above, inside its update.
        if unsafe { super::super::vehcam::at_switch(c, base) } {
            // The vehicle views are in charge while the player drives: this key's request
            // stands back (given to the title again as it was) and returns on foot.
            let mut s = state();
            if s.component == c && s.applied {
                s.applied = false;
                // SAFETY: the component's request field.
                unsafe {
                    let at = (c + REQUEST) as *mut i32;
                    if at.read_volatile() == FIRST {
                        at.write_volatile(-1);
                    }
                }
            }
            s.restore_by = None;
            return;
        }
        // SAFETY: the component's fields (0x100 bytes).
        let read = |at: usize| unsafe { ((c + at) as *const i32).read_volatile() };
        let write = |at: usize, v: i32| unsafe { ((c + at) as *mut i32).write_volatile(v) };
        let now = Instant::now();
        let mut s = state();
        if s.component != c {
            let request = read(REQUEST);
            println!(
                "firstperson    camera component {c:#x} (mode {}, request {request}){}",
                read(MODE),
                if s.component != 0 { " (the title made a new one)" } else { "" }
            );
            *s = State { component: c, saved: if request == FIRST { -1 } else { request }, ..State::default() };
        }
        let mode = read(MODE);
        if s.mode != Some(mode) {
            if s.mode.is_some() {
                println!("firstperson    view mode {} -> {mode}", s.mode.unwrap_or(-1));
            }
            s.mode = Some(mode);
        }
        if let Some(by) = s.restore_by
            && (mode != FIRST || now >= by)
        {
            if read(REQUEST) == THIRD {
                write(REQUEST, s.saved);
            }
            s.restore_by = None;
        }
        let want = WANT.load(Ordering::Relaxed);
        let paused = want && !vehicles() && crate::mouselook::vehicle::seat() != crate::mouselook::vehicle::Seat::None;
        if paused != s.paused {
            println!("firstperson    {}", if paused { "in a vehicle: third person until on foot" } else { "on foot: first person again" });
            s.paused = paused;
        }
        if !want || paused {
            // Back to the view the player had: third person asked for (-1 would stay in first
            // person), the title's own value once the view has switched.
            if s.applied {
                s.applied = false;
                if read(REQUEST) == FIRST {
                    let to = if s.saved >= 0 && s.saved != FIRST { s.saved } else { THIRD };
                    write(REQUEST, to);
                    s.restore_by = (to != s.saved).then_some(now + SWITCH_BACK);
                }
            }
            return;
        }
        s.restore_by = None;
        let request = read(REQUEST);
        if request != FIRST {
            if !s.applied {
                s.saved = request;
            }
            write(REQUEST, FIRST);
        }
        s.applied = true;
    }
}

pub use view::{key_ready, on, set_key_enabled, toggle};

/// The first-person field of view asked for (`first_person_fov`): 0 the game's own, else
/// horizontal degrees at 16:9.
static FOV: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The camera hook that applies it is in (`apps/larp` `first_person_fov`).
static FOV_HOOKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets the first-person field of view: 0 the game's own, else horizontal degrees (70 to 120;
/// others are the game's own).
pub fn set_fov(degrees: u32) {
    FOV.store(if (70..=120).contains(&degrees) { degrees } else { 0 }, Ordering::Relaxed);
}

/// The first-person field of view asked for, in horizontal degrees; `None`: the game's own.
pub fn fov() -> Option<f32> {
    match FOV.load(Ordering::Relaxed) {
        0 => None,
        d => Some(d as f32),
    }
}

/// The camera hook that applies [`fov`] is in.
pub fn fov_hooked() {
    FOV_HOOKED.store(true, Ordering::Relaxed);
}

/// A line for the menu: whether the field of view applies.
pub fn fov_status() -> String {
    match (FOV_HOOKED.load(Ordering::Relaxed), fov()) {
        (false, _) => "not on this game build (the camera hook is not in)".to_owned(),
        (true, None) => String::new(),
        (true, Some(d)) => format!("{d:.0} degrees in first person"),
    }
}

/// Points the jump table's entry of flag 0x1d at the constant-true case.
///
/// # Safety
/// As [`install`].
unsafe fn show_rows(base: usize) -> Result<(), String> {
    // The getter's `lea rcx, [rip + table]` names this table.
    let lea = base + DEP_TABLE_LEA;
    let disp = (DEP_TABLE as i64 - (DEP_TABLE_LEA + 7) as i64) as i32;
    let mut want = vec![0x48, 0x8D, 0x0D];
    want.extend(disp.to_le_bytes());
    // SAFETY: the caller's mapped image.
    let found = unsafe { std::slice::from_raw_parts(lea as *const u8, 7) };
    if found != want.as_slice() {
        return Err(format!("the dependency getter is not as expected (t+{DEP_TABLE_LEA:#x}: {found:02x?})"));
    }
    let entry = base + DEP_TABLE + (FIRST_PERSON_FLAG - 1) * 4;
    let off = |target: usize| (target as i64 - DEP_TABLE as i64) as i32;
    // SAFETY: the caller's promise; `patch_bytes` compares the entry first.
    unsafe {
        callhook::patch_bytes(entry, &off(DEP_EPILOGUE).to_le_bytes(), &off(DEP_TRUE_CASE).to_le_bytes())
    }
    .map_err(|e| e.to_string())
}

/// The camera probe (`LARP_FP_PROBE=1`).
mod probe {
    use super::*;

    /// `camera_metadata_find(hash, ..)`: a camera's metadata by its name's
    /// hash (`push rsi; push rdi; sub rsp, 28h`).
    const META_FIND: usize = 0x15A_E800;
    const META_FIND_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];
    /// `camera_create(metadata, class)`: a camera made from its metadata
    /// by the factory of the metadata's class.
    const CREATE: usize = 0x11C_5F00;
    const CREATE_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];
    /// The first-person director's activation (`push rsi; push rbx; sub
    /// rsp, 28h`): its +0x434 bit 0 from the context byte's bits 4 and 5
    /// and a script's request.
    const FP_ACTIVATE: usize = 0x7D_3570;
    const FP_ACTIVATE_PROLOGUE: [u8; 6] = [0x56, 0x53, 0x48, 0x83, 0xEC, 0x28];
    /// The context byte the camera code recomputes every frame (bit 4: the
    /// pause menu's state is the one that wants the director; bit 5: the
    /// game's mode is 2).
    const CONTEXT: usize = 0xA02_CF1C;
    /// A pointer to the game's mode (an int).
    const MODE: usize = 0xA02_D000;
    const GAMEPLAY_DIRECTOR: usize = 0x99F_ECE8;
    const DOMINANT_DIRECTOR: usize = 0x98C_14E8;

    static BASE: AtomicUsize = AtomicUsize::new(0);
    static AFTER: AtomicUsize = AtomicUsize::new(0);
    static DIRECTOR: AtomicUsize = AtomicUsize::new(0);
    static ASKED: Mutex<Option<HashSet<(u32, usize)>>> = Mutex::new(None);
    static FORCE: Mutex<Option<(f64, f64)>> = Mutex::new(None);

    thread_local! {
        static CREATES: RefCell<Vec<(u64, u64, u64)>> = const { RefCell::new(Vec::new()) };
    }

    fn secs() -> f64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
    }

    fn rel(p: u64) -> String {
        let base = BASE.load(Ordering::Relaxed) as u64;
        if base != 0 && p >= base && p < base + 0x1000_0000 { format!("t+{:#x}", p - base) } else { format!("{p:#x}") }
    }

    fn read<T: Copy>(p: usize) -> Option<T> {
        crate::settings::titlemenu::readable(p, size_of::<T>())
            // SAFETY: checked readable.
            .then(|| unsafe { (p as *const T).read_unaligned() })
    }

    /// The return addresses in the image among the first words of the
    /// stack above `rsp`: who called, a few levels up.
    fn callers(rsp: u64) -> String {
        let base = BASE.load(Ordering::Relaxed) as u64;
        let mut out = Vec::new();
        for i in 0..64 {
            let Some(v) = read::<u64>(rsp as usize + i * 8) else { break };
            if v > base + 0x1000 && v < base + 0x600_0000 {
                out.push(rel(v));
                if out.len() == 6 {
                    break;
                }
            }
        }
        out.join(" ")
    }

    /// # Safety
    /// As [`super::install`].
    pub(super) unsafe fn install(base: usize) {
        BASE.store(base, Ordering::Relaxed);
        secs();
        if let Ok(v) = std::env::var("LARP_FP_FORCE")
            && let Some((a, b)) = v.split_once('-')
            && let (Ok(a), Ok(b)) = (a.trim().parse::<f64>(), b.trim().parse::<f64>())
        {
            *FORCE.lock().unwrap_or_else(|e| e.into_inner()) = Some((a, b));
            println!("fp-probe       the first-person director is asked for from {a} s to {b} s");
        }
        match callhook::after_stub(created) {
            Ok(stub) => AFTER.store(stub, Ordering::Relaxed),
            Err(e) => println!("fp-probe       no return stub: {e}"),
        }
        for (at, prologue, routine, what) in [
            (META_FIND, &META_FIND_PROLOGUE, meta_asked as callhook::Before, "camera metadata by hash"),
            (CREATE, &CREATE_PROLOGUE, create_entered as callhook::Before, "camera made"),
            (FP_ACTIVATE, &FP_ACTIVATE_PROLOGUE, activating as callhook::Before, "first-person director"),
        ] {
            // SAFETY: the caller's promise; `hook_entry` compares the prologue first.
            match unsafe { callhook::hook_entry(base + at, prologue, routine) } {
                Ok(()) => println!("fp-probe       hooked t+{at:#x} ({what})"),
                Err(e) => println!("fp-probe       t+{at:#x} ({what}) not hooked: {e}"),
            }
        }
        std::thread::spawn(poll);
    }

    unsafe extern "C" fn meta_asked(regs: *mut Regs) {
        // SAFETY: `callhook`'s saved registers.
        let regs = unsafe { &*regs };
        let hash = regs.rcx as u32;
        let ret = regs.ret as usize;
        let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
        let asked = asked.get_or_insert_with(HashSet::new);
        if asked.len() < 400 && asked.insert((hash, ret)) {
            println!("fp-probe {:7.2} metadata {hash:08x} asked from {} (edx {:#x})", secs(), rel(ret as u64), regs.rdx as u32);
        }
    }

    unsafe extern "C" fn create_entered(regs: *mut Regs) {
        // SAFETY: `callhook`'s saved registers and return slot.
        let regs = unsafe { &mut *regs };
        let after = AFTER.load(Ordering::Relaxed);
        if after == 0 {
            return;
        }
        // The registers sit below the return address: the stack at the
        // call is the slot's address.
        let rsp = std::ptr::addr_of!(regs.ret) as u64;
        CREATES.with(|c| c.borrow_mut().push((regs.ret, regs.rcx, rsp)));
        regs.ret = after as u64;
    }

    unsafe extern "C" fn created(rax: u64, slot: *mut u64) {
        let Some((ret, meta, rsp)) = CREATES.with(|c| c.borrow_mut().pop()) else {
            std::process::abort();
        };
        // SAFETY: the stub's return-address slot.
        unsafe { *slot = ret };
        let _ = std::panic::catch_unwind(|| {
            let vt = read::<u64>(rax as usize).unwrap_or(0);
            // Said once per camera and vtable (the call repeats every frame
            // for cameras kept alive).
            static SAID: Mutex<Option<HashSet<(u64, u64)>>> = Mutex::new(None);
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            let said = said.get_or_insert_with(HashSet::new);
            if said.len() >= 400 || !said.insert((rax, vt)) {
                return;
            }
            println!(
                "fp-probe {:7.2} camera {} made (vt {}) from metadata {} by {} [{}]",
                secs(),
                rel(rax),
                rel(vt),
                rel(meta),
                rel(ret),
                callers(rsp + 8)
            );
        });
    }

    fn forced() -> bool {
        FORCE.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|(a, b)| (a..b).contains(&secs()))
    }

    unsafe extern "C" fn activating(regs: *mut Regs) {
        // SAFETY: `callhook`'s saved registers.
        let regs = unsafe { &*regs };
        if DIRECTOR.swap(regs.rcx as usize, Ordering::Relaxed) != regs.rcx as usize {
            println!("fp-probe {:7.2} first-person director {} (vt {})", secs(), rel(regs.rcx), rel(read::<u64>(regs.rcx as usize).unwrap_or(0)));
        }
        if forced() {
            let at = BASE.load(Ordering::Relaxed) + CONTEXT;
            // SAFETY: a byte of the image's data the camera code recomputes every frame.
            unsafe { (*(at as *const std::sync::atomic::AtomicU8)).fetch_or(0x10, Ordering::Relaxed) };
        }
    }

    fn poll() {
        let base = BASE.load(Ordering::Relaxed);
        let mut last = String::new();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let ctx = read::<u8>(base + CONTEXT).unwrap_or(0);
            let mode = read::<u64>(base + MODE).and_then(|p| read::<i32>(p as usize)).unwrap_or(-1);
            let cam_of = |global: usize, at: usize| {
                let d = read::<u64>(base + global).unwrap_or(0) as usize;
                let c = if d != 0 { read::<u64>(d + at).unwrap_or(0) } else { 0 };
                let vt = if c != 0 { read::<u64>(c as usize).unwrap_or(0) } else { 0 };
                (d, c, vt)
            };
            let (_, gcam, gvt) = cam_of(GAMEPLAY_DIRECTOR, 0x910);
            let dom = read::<u64>(base + DOMINANT_DIRECTOR).unwrap_or(0);
            let domvt = if dom != 0 { read::<u64>(dom as usize).unwrap_or(0) } else { 0 };
            let dir = DIRECTOR.load(Ordering::Relaxed);
            let (flags, fpcam) = if dir != 0 {
                (read::<u32>(dir + 0x434).unwrap_or(0) & 0xFF_FFFF, read::<u64>(dir + 0x2D0).unwrap_or(0))
            } else {
                (0, 0)
            };
            let now = format!(
                "context {ctx:02x} mode {mode} gameplay camera {} (vt {}) dominant {} (vt {}) fp-director flags {flags:06x} camera {}",
                rel(gcam),
                rel(gvt),
                rel(dom),
                rel(domvt),
                rel(fpcam)
            );
            if now != last {
                println!("fp-probe {:7.2} {now}", secs());
                last = now;
            }
        }
    }
}
