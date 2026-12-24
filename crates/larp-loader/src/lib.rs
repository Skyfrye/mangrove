//! Runs a title's original x86-64 code natively, inside our process.
//!
//! Xbox Series X|S executables are x86-64 PE32+ images built for a Zen 2
//! CPU, so the machine code needs no translation. What differs is the
//! platform underneath, so the loader's job is to:
//!
//! 1. [`prepare()`] a lightly patched copy of the image (pure): mark
//!    it as a DLL, remove its entry point and import directory, and detach
//!    its TLS callbacks, so the Windows loader maps it, relocates it,
//!    allocates its static TLS and registers its unwind tables, but runs
//!    none of its code and resolves none of its imports;
//! 2. load that copy as a real module (debuggers, profilers, crash dumps
//!    and stack walks all see it);
//! 3. map the DLLs the title ships beside it the same way
//!    (`load_title_dlls`);
//! 4. bind every import ourselves through an [`ImportResolver`], our
//!    runtime (`larp-hle`), the host or the title's DLLs, and route
//!    anything unresolved to a generated stub that reports exactly what
//!    was called;
//! 5. initialise the title's DLLs, then run TLS callbacks and the entry
//!    point on a thread with the stack size the image asks for; from then
//!    on, pass every thread start and end on to the attached images.

/// `println!`, `eprintln!` and `eprint!` for this crate that drop a line they cannot
/// write: the standard ones panic when the write fails (a closed pipe, a
/// full disk: "os error 112"), and most lines are said from hooks the title
/// calls, which cannot unwind, so that panic ended the game. Defined before
/// the modules, so every one of them says its lines through these. (Tests
/// keep the standard ones, whose lines the test harness captures.) Port of
/// larpcity larp e59310e2 (#2755), GPL-3.0, written over `writeln!` here.
#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! println {
    ($($line:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stdout().lock(), $($line)*);
    }};
}
#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($line:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stderr().lock(), $($line)*);
    }};
}
#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! eprint {
    ($($text:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::write!(::std::io::stderr().lock(), $($text)*);
    }};
}

pub mod callhook;
mod clocks;
pub use iced_x86;
mod console_insn;
mod cpusample;
mod cpuwall;
mod crash;
mod entity_test;
mod script_vm;
mod detour;
mod frameload;
mod frameothers;
mod freeze;
mod hitchsample;
mod hooks;
pub mod prepare;
mod after;
mod relocate;
mod replay;
pub mod resolve;
mod stacks;
mod threads;
mod thunks;
mod tls;
#[cfg(feature = "diagnostics")]
mod tls_watch;
mod windows;

pub use crash::{
    add_address_lines, add_crash_lines, locate, log_crash, log_crashes_to, note_title_output, report_crashes, report_unhandled,
};
pub use after::call_after;
pub use detour::{DetourError, call_site, call_stub, detour, near_code, near_data, patch, replace};
pub use prepare::{PrepareError, PreparedImage, prepare};
pub use relocate::{MoveError, Moved, function_ends, move_data};
pub use replay::{MAX_ADDED, detour_found, replay_bytes, replay_dirty, replay_for, replay_install, replayed};
pub use hooks::{watchdog_heartbeat, watchdog_quit_flag};
pub use resolve::{ImportResolver, Provenance, Resolution};
pub use cpusample::{cpu_sample_on, cpu_sample_start, cpu_sample_window};
pub use cpuwall::{cpuwall_begin, cpuwall_end};
pub use frameload::{frame_load_on, frame_load_start, frame_load_window_begin, frame_load_window_end};
pub use freeze::{Asks as FreezeAsks, freeze_name_start};
pub use hitchsample::{hitch_ring_slept, hitch_sample_on, hitch_sample_start};
pub use stacks::{core_masks, dump_stacks, dump_stacks_on_schedule, pin_me, pin_others, profile_thread, profile_tick};
pub use threads::disable_thread_calls;
pub use thunks::UnimplementedPolicy;
pub use tls::title_tls_index;
#[cfg(feature = "diagnostics")]
pub use tls_watch::{TlsWatchCounts, tls_watch_counts};
pub use windows::{
    BindReport, LoadedImage, MissingImport, WithTitleDlls, load, load_title_dll, load_title_dlls,
};

/// `DLL_PROCESS_ATTACH`, for TLS callbacks.
pub const DLL_PROCESS_ATTACH: u32 = 1;
/// `DLL_PROCESS_DETACH`.
pub const DLL_PROCESS_DETACH: u32 = 0;
