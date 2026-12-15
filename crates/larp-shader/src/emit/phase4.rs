//! Phase 4's switches: clean-ups that change the output (`bitcode::opt`'s
//! passes outside its [`ALL`](super::bitcode::opt::ALL)), each off unless its
//! own `LARP_SHADER_*` variable turns it on, so that each can be measured
//! alone. Each is part of the translation: the shader cache keys on it
//! ([`crate::SWITCHES`]).
//!
//! A switch's value is its level: unset, `0` or not a number is off; a
//! number above the switch's last level is that level.

use super::bitcode::opt::{ADDR_FUSE, DEAD, EDGE_BLOCKS, Extra, FOLD, GUARD_RUNS, LEGACY_MUL, LICM, SHIFT_OPT};

/// The phase-4 switches, read once from the environment ([`Phase4::get`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Phase4 {
    /// `LARP_SHADER_EDGE_BLOCKS` ([`EDGE_BLOCKS`]): 1 drops the blocks
    /// that only forward a branch's side to its join, 2 also joins a block
    /// to the one before it when that one leads only to it. Off by default.
    pub edge_blocks: u8,
    /// `LARP_SHADER_GUARD_RUNS` ([`GUARD_RUNS`]): 1 forwards same-condition
    /// selects and wraps guarded runs (with explicit memory reads or >=8
    /// selects) in a conditional branch; 2 lowers the pure-ALU threshold to
    /// >=4 selects. Off by default.
    pub guard_runs: u8,
    /// `LARP_SHADER_SHIFT_OPT` ([`SHIFT_OPT`]): 1 elides provably-in-bounds
    /// `UMin(off, 0x7fffffc0)` clamps on shifted raw buffer offsets; 2 also
    /// skips `SLOT_SHIFTS` (`t253`) loads when the view is in the fed heap
    /// (bit 31 set). Off by default.
    pub shift_opt: u8,
    /// `LARP_SHADER_ADDR_FUSE` ([`ADDR_FUSE`]): 1 fuses the wrap guard of a
    /// view-shifted raw offset with its clamp (`UMin(UMin(a, K) + shift, K)`):
    /// the same value, one instruction and a compare less. Off by default.
    pub addr_fuse: u8,
    /// `LARP_SHADER_LEGACY_MUL` ([`LEGACY_MUL`]): 1 turns a multiply where a
    /// zero factor gives zero, by a constant of magnitude >= 1 or by itself,
    /// into the plain multiply (`+ 0.0` for the constant). Off by default.
    pub legacy_mul: u8,
    /// `LARP_SHADER_LICM` ([`LICM`]): 1 computes what a loop does not change
    /// before the loop. Off by default.
    pub licm: u8,
}

#[cfg(test)]
thread_local! {
    /// [`Phase4::get`] for the tests on this thread, in place of the
    /// environment's.
    pub(crate) static PHASE4_FOR_TEST: std::cell::Cell<Option<Phase4>> = const { std::cell::Cell::new(None) };
}

impl Phase4 {
    /// The switches as the environment sets them (read on first use).
    pub(crate) fn get() -> Phase4 {
        #[cfg(test)]
        if let Some(p) = PHASE4_FOR_TEST.with(std::cell::Cell::get) {
            return p;
        }
        static SWITCHES: std::sync::OnceLock<Phase4> = std::sync::OnceLock::new();
        *SWITCHES.get_or_init(|| Phase4::read(|name| std::env::var(name).ok()))
    }

    /// The switches as `var` gives the variables.
    fn read(var: impl Fn(&str) -> Option<String>) -> Phase4 {
        Phase4 {
            edge_blocks: level(var("LARP_SHADER_EDGE_BLOCKS").as_deref(), 2) as u8,
            // G6 and G7 off by default (user 12-09): on the 5080 they measured 0 in the opening
            // cutscene and 0.15 ms on one shadow program in the open world, while their new
            // translations cost testers a ~12 min first-start compile. `=1` / `=2` turn them on.
            guard_runs: level(var("LARP_SHADER_GUARD_RUNS").as_deref(), 2) as u8,
            shift_opt: level(var("LARP_SHADER_SHIFT_OPT").as_deref(), 2) as u8,
            addr_fuse: level(var("LARP_SHADER_ADDR_FUSE").as_deref(), 1) as u8,
            legacy_mul: level(var("LARP_SHADER_LEGACY_MUL").as_deref(), 1) as u8,
            licm: level(var("LARP_SHADER_LICM").as_deref(), 1) as u8,
        }
    }

    /// The module passes these switches add to `passes` (the module's
    /// [`emit::shader_opt`](super::shader_opt) passes): none unless those
    /// hold [`DEAD`] and [`FOLD`], which drop what the phase-4 passes leave
    /// unread and fold what they leave constant.
    pub(crate) fn extra(self, passes: u32) -> Extra {
        let mut extra = Extra::default();
        if passes & (DEAD | FOLD) != DEAD | FOLD {
            return extra;
        }
        if self.edge_blocks > 0 {
            extra.passes |= EDGE_BLOCKS;
            extra.edge_level = self.edge_blocks;
        }
        if self.guard_runs > 0 {
            extra.passes |= GUARD_RUNS;
            extra.guard_level = self.guard_runs;
        }
        if self.shift_opt > 0 {
            extra.passes |= SHIFT_OPT;
            extra.shift_level = self.shift_opt;
        }
        if self.addr_fuse > 0 {
            extra.passes |= ADDR_FUSE;
        }
        if self.legacy_mul > 0 {
            extra.passes |= LEGACY_MUL;
        }
        if self.licm > 0 {
            extra.passes |= LICM;
        }
        extra
    }
}

/// A switch's level from its variable's value: 0 (off) when there is none,
/// it is 0 or it is not a number; at most `last`.
fn level(value: Option<&str>, last: u32) -> u32 {
    value
        .map(str::trim)
        .and_then(|v| v.parse::<u32>().ok())
        .map_or(0, |n| n.min(last))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::opt::{ALL, MODULE};

    #[test]
    fn a_level_is_off_unless_a_number() {
        assert_eq!(level(None, 2), 0);
        assert_eq!(level(Some(""), 2), 0);
        assert_eq!(level(Some("0"), 2), 0);
        assert_eq!(level(Some("on"), 2), 0);
        assert_eq!(level(Some("-1"), 2), 0);
        assert_eq!(level(Some(" 1 "), 2), 1);
        assert_eq!(level(Some("2"), 2), 2);
        assert_eq!(level(Some("7"), 2), 2);
    }

    #[test]
    fn the_switches_read_their_variables() {
        assert_eq!(Phase4::read(|_| None), Phase4::default());
        let on = Phase4::read(|name| match name {
            "LARP_SHADER_EDGE_BLOCKS" => Some("2".to_owned()),
            "LARP_SHADER_GUARD_RUNS" => Some("1".to_owned()),
            "LARP_SHADER_SHIFT_OPT" => Some("2".to_owned()),
            _ => None,
        });
        assert_eq!(on.edge_blocks, 2);
        assert_eq!(on.guard_runs, 1);
        assert_eq!(on.shift_opt, 2);
    }

    /// A switch adds its pass only to module passes that drop dead code
    /// and fold constants; none are added with every switch off.
    #[test]
    fn the_passes_need_dead_and_fold() {
        let on = Phase4 { edge_blocks: 1, guard_runs: 0, shift_opt: 0, ..Phase4::default() };
        assert_eq!(
            on.extra(MODULE),
            Extra {
                passes: EDGE_BLOCKS,
                edge_level: 1,
                guard_level: 0,
                shift_level: 0,
            }
        );
        assert_eq!(Phase4 { edge_blocks: 2, guard_runs: 0, shift_opt: 0, ..Phase4::default() }.extra(MODULE).edge_level, 2);
        let guard = Phase4 { edge_blocks: 0, guard_runs: 2, shift_opt: 0, ..Phase4::default() };
        assert_eq!(
            guard.extra(MODULE),
            Extra {
                passes: GUARD_RUNS,
                edge_level: 0,
                guard_level: 2,
                shift_level: 0,
            }
        );
        let shift = Phase4 { edge_blocks: 0, guard_runs: 0, shift_opt: 2, ..Phase4::default() };
        assert_eq!(
            shift.extra(MODULE),
            Extra {
                passes: SHIFT_OPT,
                edge_level: 0,
                guard_level: 0,
                shift_level: 2,
            }
        );
        assert_eq!(shift.extra(DEAD).passes, 0);
        assert_eq!(guard.extra(DEAD).passes, 0);
        assert_eq!(on.extra(ALL & MODULE).passes, EDGE_BLOCKS);
        assert_eq!(on.extra(DEAD).passes, 0);
        assert_eq!(on.extra(FOLD).passes, 0);
        assert_eq!(on.extra(0).passes, 0);
        assert_eq!(Phase4::default().extra(MODULE), Extra::default());
    }

    #[test]
    fn a_test_sets_the_switches_for_its_thread() {
        let on = Phase4 { edge_blocks: 2, guard_runs: 1, shift_opt: 2, ..Phase4::default() };
        PHASE4_FOR_TEST.with(|p| p.set(Some(on)));
        assert_eq!(Phase4::get(), on);
        PHASE4_FOR_TEST.with(|p| p.set(None));
    }
}
