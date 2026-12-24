//! The logical processors the layer counts, and `LARP_CPU_EMULATE=<n>`: a
//! smaller processor on a larger PC, to measure what the layer's CPU work
//! costs where the CPU bounds the frame (off by default).
//!
//! With `LARP_CPU_EMULATE=<n>` the process is bound to the first `n` logical
//! processors it may run on, at its start ([`emulate_at_start`], before the
//! title or any pool of ours starts a thread). Windows numbers a core's
//! hardware threads next to each other, so `n = 12` is six cores with two
//! threads each, as a 6C/12T processor. Everything that places threads
//! reads the process's processors and so stays inside them: `larp-hle`'s
//! placement of the title's threads (the better cores within the process's,
//! none bound where they are all alike), the pipeline workers' count and
//! masks (`crate::pipeline`), the cores the runtime's background threads
//! are kept on (`crate::background`), and the counts the layer's pools are
//! sized by ([`logical`]). Threads the host libraries start take the
//! process's processors too.
//!
//! What it does not emulate: a smaller cache (the 96 MB of a stacked cache
//! stay), lower clocks, or another core count the title sees (the console's
//! is fixed).

use std::sync::OnceLock;

/// The first `n` processors of `allowed` (a processor mask), lowest first;
/// all of them where it has `n` or fewer, none for `n` 0.
fn first_n(allowed: u64, n: usize) -> u64 {
    let mut left = allowed;
    let mut mask = 0u64;
    for _ in 0..n {
        if left == 0 {
            break;
        }
        let low = left & left.wrapping_neg();
        mask |= low;
        left &= !low;
    }
    mask
}

/// The logical processors from which changes that only pay on a wide processor are on (`auto`).
pub const WIDE: usize = 12;

/// Whether a switch's `value` puts it on: `1` on any PC, `auto` with [`WIDE`] logical processors or
/// more; anything else, or none, leaves it off.
pub fn on_or_wide(value: Option<&str>) -> bool {
    on_with(value, logical())
}

fn on_with(value: Option<&str>, logical: usize) -> bool {
    match value.map(str::trim) {
        Some("1") => true,
        Some("auto") => logical >= WIDE,
        _ => false,
    }
}

/// `LARP_CPU_EMULATE`'s value as a processor count: a number of 1 or more.
fn parse_emulate(value: Option<&str>) -> Option<usize> {
    value.map(str::trim).filter(|v| !v.is_empty()).and_then(|v| v.parse::<usize>().ok()).filter(|&n| n > 0)
}

/// The process's processors (its affinity) and the system's, as masks of
/// group 0; `None` if the system would not say.
fn affinity() -> Option<(u64, u64)> {
    let (mut allowed, mut system) = (0usize, 0usize);
    // SAFETY: our own process; two sized outputs.
    let got = unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
        GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system)
    };
    (got != 0 && allowed != 0).then_some((allowed as u64, system as u64))
}

/// The processors the process may run on now (0 if the system would not
/// say).
pub(crate) fn process_mask() -> u64 {
    affinity().map_or(0, |(allowed, _)| allowed)
}

/// The logical processors the layer sizes its pools by: those the process
/// may run on (with `LARP_CPU_EMULATE`, its `n`; as `start /affinity` sets
/// it), never more than the system's count.
pub fn logical() -> usize {
    let system = std::thread::available_parallelism().map_or(4, |n| n.get());
    match process_mask() {
        0 => system,
        allowed => system.min(allowed.count_ones() as usize),
    }
}

/// `LARP_CPU_EMULATE=<n>`: binds the process to the first `n` of its
/// processors, once, and says so. Called first thing at the run's start.
/// The count bound, if it bound any.
pub fn emulate_at_start() -> Option<usize> {
    static DONE: OnceLock<Option<usize>> = OnceLock::new();
    *DONE.get_or_init(|| {
        let asked = std::env::var("LARP_CPU_EMULATE").ok();
        let n = match parse_emulate(asked.as_deref()) {
            Some(n) => n,
            None => {
                if asked.as_deref().is_some_and(|v| !v.trim().is_empty() && v.trim() != "0") {
                    tracing::warn!(value = ?asked, "LARP_CPU_EMULATE is no count of logical processors; not emulated");
                }
                return None;
            }
        };
        let Some((allowed, _)) = affinity() else {
            tracing::warn!("LARP_CPU_EMULATE: the system would not say the process's processors; not emulated");
            return None;
        };
        let mask = first_n(allowed, n);
        if mask == allowed {
            tracing::info!(n, have = allowed.count_ones(), "LARP_CPU_EMULATE: the process has no more processors than that; nothing bound");
            return None;
        }
        // SAFETY: our own process; a mask inside its processors.
        let set = unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessAffinityMask};
            SetProcessAffinityMask(GetCurrentProcess(), mask as usize)
        };
        if set == 0 {
            tracing::warn!(error = %std::io::Error::last_os_error(), "LARP_CPU_EMULATE: the process could not be bound; not emulated");
            return None;
        }
        let bound = mask.count_ones() as usize;
        println!("cpu emulated   {bound} logical processors ({mask:#x}) of {} (LARP_CPU_EMULATE)", allowed.count_ones());
        tracing::info!(
            bound,
            mask = format_args!("{mask:#x}"),
            of = allowed.count_ones(),
            "LARP_CPU_EMULATE: the process and every thread of it run on the first processors only, as a smaller CPU"
        );
        Some(bound)
    })
}

#[cfg(test)]
mod tests {
    use super::{first_n, on_with, parse_emulate};

    #[test]
    fn auto_asks_for_a_wide_processor_and_one_does_not() {
        assert!(on_with(Some(" auto "), 12) && !on_with(Some("auto"), 11));
        assert!(on_with(Some("1"), 4));
        for off in [None, Some(""), Some("0"), Some("off")] {
            assert!(!on_with(off, 16));
        }
    }

    /// The lowest `n` processors of the mask, gaps skipped; all of a mask
    /// with fewer; none for 0.
    #[test]
    fn the_first_processors_are_the_lowest_of_the_mask() {
        assert_eq!(first_n(0xffff, 12), 0x0fff);
        assert_eq!(first_n(0xffff, 16), 0xffff);
        assert_eq!(first_n(0xffff, 32), 0xffff);
        assert_eq!(first_n(0xffff, 0), 0);
        // A process already bound off processors 0 and 1.
        assert_eq!(first_n(0b1111_1100, 3), 0b0001_1100);
        assert_eq!(first_n(0, 4), 0);
        assert_eq!(first_n(u64::MAX, 64), u64::MAX);
    }

    #[test]
    fn only_a_positive_count_emulates() {
        assert_eq!(parse_emulate(None), None);
        assert_eq!(parse_emulate(Some("")), None);
        assert_eq!(parse_emulate(Some("0")), None);
        assert_eq!(parse_emulate(Some("six")), None);
        assert_eq!(parse_emulate(Some("12")), Some(12));
        assert_eq!(parse_emulate(Some(" 12 ")), Some(12));
    }
}
