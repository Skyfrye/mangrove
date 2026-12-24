//! Switches that leave out host calls and recording work of the layer's
//! whose effect is already in place, each off by default, each read once,
//! and their lines with the frame line.
//!
//! Every switch takes the same values:
//! - unset, or any value but the two below: nothing changes, nothing is
//!   looked at or counted;
//! - `count`: everything is recorded as before; what would be left out is
//!   counted;
//! - `1`: it is left out (and counted).
//!
//! The switches here (the fixed-function state's is
//! `crate::samestate`, the title's equal global barriers'
//! `crate::barriers`):
//! - [`PIPELINE_NAMED_ONCE`]: the name of a pipeline a host list already
//!   holds is not looked up in the list's names again at each bind
//!   (`crate::draw::State::bind`);
//! - [`BUDGET_PROMOTED`]: the list's budget words on the card are taken
//!   from and left to the common state by D3D12's implicit promotion and
//!   decay of buffers, not by two transitions of their own
//!   (`crate::host::HostList::budget`);
//! - [`JOIN_BARRIERS`]: barrier calls of the layer's own recorded one
//!   right after the other, with no command between them, where the code
//!   shows that within one function, are one call (`crate::rt`
//!   `record_jobs`: the instance arrays' barrier and the builds' first, the
//!   builds' last and the compacted sizes' first);
//! - [`INDIRECT_LEAN`]: an indirect execution borrows its command signature
//!   where it took a counted reference and let it go, and looks up the
//!   signature of a dispatch's parts only when the dispatch may be split
//!   (`crate::draw::State::execute_indirect`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::recordcpu::Apart;

/// What a switch asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// Unset: nothing changes.
    Passed,
    /// `count`: nothing changes; what would be left out is counted.
    Counted,
    /// `1`: it is left out (and counted).
    Once,
}

impl Mode {
    pub(crate) fn of(value: Option<&str>) -> Mode {
        // On by default since fps-loop s1 (25.3 -> 23.7 ms on the walk, picture the same): unset is `1`,
        // `0` (or anything else) turns a switch off.
        match value {
            None | Some("1") => Mode::Once,
            Some("count") => Mode::Counted,
            _ => Mode::Passed,
        }
    }

    /// The value the switch was given, for the lines.
    fn value(self) -> &'static str {
        match self {
            Mode::Passed => "",
            Mode::Counted => "count",
            Mode::Once => "1",
        }
    }
}

/// One switch: its variable, what it leaves out (for the log), and its
/// mode once read.
pub(crate) struct Switch {
    name: &'static str,
    what: &'static str,
    mode: OnceLock<Mode>,
    /// Since the last line: the cases looked at, and those left out (with
    /// `count`, that would have been). ([`INDIRECT_LEAN`] and
    /// [`PIPELINE_NAMED_ONCE`] count at every draw of every thread:
    /// `LARP_COUNT_APART`.)
    counts: Apart<2>,
}

impl Switch {
    const fn new(name: &'static str, what: &'static str) -> Switch {
        Switch { name, what, mode: OnceLock::new(), counts: Apart::new() }
    }

    /// The mode, read once (said once when set).
    pub(crate) fn mode(&self) -> Mode {
        *self.mode.get_or_init(|| {
            let mode = Mode::of(std::env::var(self.name).ok().as_deref());
            match mode {
                Mode::Passed => {}
                Mode::Counted => {
                    tracing::info!("{}: counted, recorded as before ({}=count)", self.what, self.name)
                }
                Mode::Once => tracing::info!("{}: left out ({}=1)", self.what, self.name),
            }
            mode
        })
    }

    /// Whether the switch is set (`count` or `1`).
    pub(crate) fn on(&self) -> bool {
        self.mode() != Mode::Passed
    }

    /// One case looked at, `equal` whether it could be left out: whether it
    /// is. Counted under the switch; with it unset, false and nothing else.
    pub(crate) fn leave_out(&self, equal: bool) -> bool {
        self.leave_out_n(1, u64::from(equal))
    }

    /// [`Switch::leave_out`] for `cases` cases of which `equal` could be
    /// left out, all or none: whether they are.
    pub(crate) fn leave_out_n(&self, cases: u64, equal: u64) -> bool {
        let mode = self.mode();
        if mode == Mode::Passed {
            return false;
        }
        self.counts.add(0, cases);
        self.counts.add(1, equal);
        mode == Mode::Once && equal > 0
    }

    /// The switch's line, per frame (nothing with it unset).
    fn line(&self, frames: f64, cases: &str, equal: &str) {
        let mode = self.mode();
        if mode == Mode::Passed {
            return;
        }
        let [looked, out] = [0, 1].map(|i| self.counts.take(i) as f64 / frames);
        tracing::info!(
            "{} per frame ({}={}): {looked:.1} {cases}, {out:.1} {equal}, {}",
            self.what,
            self.name,
            mode.value(),
            if mode == Mode::Once { "left out" } else { "recorded all the same" },
        );
    }
}

/// `LARP_GPU_PIPELINE_NAMED_ONCE`: at a bind that sets a pipeline the host
/// list already holds (`HostList::keep` finds it), its name is not looked up
/// in the list's names (`HostList::used_pipeline`: a lock and a search of
/// a set of strings) again: the first bind of it in the list put it there,
/// and both go only at the list's reset.
pub(crate) static PIPELINE_NAMED_ONCE: Switch =
    Switch::new("LARP_GPU_PIPELINE_NAMED_ONCE", "pipeline names of a host list's binds noted once");

/// `LARP_GPU_BUDGET_PROMOTED`: the two transitions of the list's budget
/// words on the card from the common state (before they are zeroed) and
/// back to it (after they are copied out at the close).
pub(crate) static BUDGET_PROMOTED: Switch = Switch::new(
    "LARP_GPU_BUDGET_PROMOTED",
    "the budget words' transitions from and to the common state (promotion and decay instead)",
);

/// `LARP_GPU_JOIN_BARRIERS`: barrier calls of the layer's own with no
/// command between them, joined.
pub(crate) static JOIN_BARRIERS: Switch =
    Switch::new("LARP_GPU_JOIN_BARRIERS", "the layer's own barrier calls with no command between them joined");

/// `LARP_GPU_INDIRECT_LEAN`: per indirect execution, the counted reference
/// to its signature, and for one that is not a dispatch that may be split,
/// the look-up of the parts' signature (with a counted reference too).
pub(crate) static INDIRECT_LEAN: Switch = Switch::new(
    "LARP_GPU_INDIRECT_LEAN",
    "indirect executions' signature references and the parts' signature looked up for nothing",
);

/// Under [`JOIN_BARRIERS`], counted only (nothing changes): title barrier
/// calls that copy two or more depth textures' twins one way
/// (`crate::host::HostList::twin_in`, `twin_out`), and the legacy
/// transition calls of the twins that one call before and one after each
/// way's copies would save at most (each copy has one before and one after;
/// planes' passes and stencil twins' buffers are not looked at).
static TWIN_CALLS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A title barrier call copies `ins` twins in and `outs` out ([`TWIN_CALLS`]).
pub(crate) fn twins_at_call(ins: usize, outs: usize) {
    if !JOIN_BARRIERS.on() {
        return;
    }
    let saved = 2 * (ins.saturating_sub(1) + outs.saturating_sub(1)) as u64;
    if saved > 0 {
        TWIN_CALLS[0].fetch_add(1, Relaxed);
        TWIN_CALLS[1].fetch_add(saved, Relaxed);
    }
}

/// The lines of the switches above, with the frame line.
pub(crate) fn line(frames: f64) {
    PIPELINE_NAMED_ONCE.line(frames, "binds that set a pipeline", "of one the list held, its name not looked up again");
    BUDGET_PROMOTED.line(frames, "budget transitions from or to the common state", "of them");
    JOIN_BARRIERS.line(frames, "barrier calls at the sites", "with a call next to them and nothing between");
    INDIRECT_LEAN.line(
        frames,
        "indirect executions",
        "of them not a dispatch that may be split, the parts' signature not looked up (every one's signature borrowed)",
    );
    if JOIN_BARRIERS.on() {
        let [calls, saved] = [0, 1].map(|i| TWIN_CALLS[i].swap(0, Relaxed) as f64 / frames);
        tracing::info!(
            "depth twins per frame (LARP_GPU_JOIN_BARRIERS, counted only): {calls:.1} title barrier calls copy two or \
             more twins one way; one transition call before and one after each way's copies would save at most \
             {saved:.1} ResourceBarrier calls"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_are_on_unless_they_say_otherwise() {
        assert_eq!(Mode::of(None), Mode::Once);
        for off in ["", "0", "true", "on", " 1", "1 ", "COUNT", "Count", "2"] {
            assert_eq!(Mode::of(Some(off)), Mode::Passed, "{off:?}");
        }
        assert_eq!(Mode::of(Some("1")), Mode::Once);
        assert_eq!(Mode::of(Some("count")), Mode::Counted);
    }

    #[test]
    fn a_switch_leaves_out_only_with_one_and_only_what_is_equal() {
        for (mode, out) in [(Mode::Passed, false), (Mode::Counted, false), (Mode::Once, true)] {
            let s = Switch::new("LARP_GPU_TEST_ONLY_NEVER_SET", "test");
            s.mode.set(mode).unwrap();
            assert!(!s.leave_out(false));
            assert_eq!(s.leave_out(true), out);
            assert!(!s.leave_out_n(3, 0));
            assert_eq!(s.leave_out_n(3, 2), out);
            let counted = if mode == Mode::Passed { [0, 0] } else { [8, 3] };
            assert_eq!([0, 1].map(|i| s.counts.read(i)), counted);
        }
    }
}
