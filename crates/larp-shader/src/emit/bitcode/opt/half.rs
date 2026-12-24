//! `LARP_HALF_INDEX` (off unless its variable is set, to anything but `0`, `off`, `false` or
//! `no`; vodka runs it unless told not to) and `Module::same_half`, which
//! `LARP_LOCAL_LANE_READS` asks (`lower.rs` `v_readlane_b32`; that switch has its own, there):
//! whether the lane of a lane read is, for the lanes of one console half, in the same half of
//! 32 as the console lane: a lane with bit 5 set or clear as the console lane has it (an
//! `and`/`or`/`xor` with a constant) and, with `LARP_HALF_INDEX`, also through selects and
//! sums of a base with five clear low bits and a number below 32. Port of
//! skuza-oss/vodka v0.8.1 (da4549a) `emit/bitcode/opt.rs` `same_half`, GPL-3.0.

use super::super::{Bin, Module, Op, V};

/// `LARP_HALF_INDEX` (off by default): see the module's doc.
pub(crate) fn half_index_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::port_switch_on("LARP_HALF_INDEX"))
}

impl Module {
    /// Whether `lane` is, for the lanes of one console half, in the same half of 32 as
    /// `console`, the console lane: a lane with bit 5 set or clear as `console` has it
    /// (an `and`/`or`/`xor` with a constant), and with `LARP_HALF_INDEX` also through
    /// selects and sums of a base with five clear low bits and a number below 32.
    pub(crate) fn same_half(&self, lane: V, console: V, depth: u32) -> bool {
        if lane == console {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let dynamic = half_index_enabled();
        if dynamic && let Some(&Op::Select(_, a, b)) = self.op_of(lane) {
            return self.same_half(a, console, depth - 1) && self.same_half(b, console, depth - 1);
        }
        let Some(&Op::Bin(op, a, b)) = self.op_of(lane) else {
            return false;
        };
        for (base, mask) in [(a, b), (b, a)] {
            let low_five = |x| matches!(self.int_k(x), Some((32, 0..=31)));
            if dynamic
                && matches!(op, Bin::Add | Bin::Or | Bin::Xor)
                && (low_five(mask)
                    || matches!(
                        self.op_of(mask),
                        Some(&Op::Bin(Bin::And, x, y)) if low_five(x) || low_five(y)
                    ))
                && (!matches!(op, Bin::Add) || self.low_bits_zero(base, 5, 5))
                && self.same_half(base, console, depth - 1)
            {
                return true;
            }
            if let Some((32, k)) = self.int_k(mask)
                && match op {
                    Bin::And => k & 32 != 0,
                    Bin::Or | Bin::Xor => k < 32,
                    _ => false,
                }
                && self.same_half(base, console, depth - 1)
            {
                return true;
            }
        }
        false
    }
}
