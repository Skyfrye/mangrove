//! `LARP_HEAP_NONUNIFORM` (off by default): descriptor heap handles of chosen programs are made
//! with `NonUniformResourceIndex` whatever the lowering knows of their index, for a driver
//! compiler that reads a uniform handle wrong in one program (vodka's case: `amdxc64` on
//! RDNA 2, program 3e28ebd6128bd351). The workaround is program-specific: forcing every dynamic
//! index can crash the driver on other generations.
//!
//! Values: unset, empty, `0`, `off`, `none`, `false`, `no`: none; `1`, `on`, `true`, `yes`: that
//! program, on any host; `default`: that program on an RDNA 2 host; or a comma-separated list
//! of program hashes (16 hex digits, `0x` allowed), which may include `default`. A value that
//! is neither is read as none. vodka's default (the program, on an RDNA 2 host, with the
//! variable unset) is not on here. Part of the translation ([`crate::SWITCHES`]).
//!
//! Adapted from ka1qux/clancy-larp d2050385 (CLANCY_HEAP_NONUNIFORM) as ported to skuza-oss/vodka
//! v0.8.1 (da4549a) `emit/shader/nonuniform.rs`, GPL-3.0.

use super::bitcode::V;
use super::{by_hash, lower};
use std::sync::OnceLock;

const RDNA2_PROGRAM: u64 = 0x3e28_ebd6_128b_d351;

struct Policy {
    include_default: bool,
    hashes: Vec<u64>,
}

impl Policy {
    fn parse(value: &str) -> Self {
        let value = value.trim().to_ascii_lowercase();
        let mut hashes = Vec::new();
        let mut include_default = false;
        match value.as_str() {
            "" | "off" | "0" | "none" | "false" | "no" => {}
            "on" | "1" | "true" | "yes" => hashes.push(RDNA2_PROGRAM),
            list => {
                for item in list.split(',').map(str::trim) {
                    if item == "default" {
                        include_default = true;
                    } else {
                        let digits = item.strip_prefix("0x").unwrap_or(item);
                        if digits.len() == 16
                            && digits.bytes().all(|b| b.is_ascii_hexdigit())
                            && let Ok(hash) = u64::from_str_radix(digits, 16)
                        {
                            hashes.push(hash);
                        }
                    }
                }
            }
        }
        Self { include_default, hashes }
    }

    fn applies(&self, hash: u64, amd: bool, rdna2: bool) -> bool {
        hash != 0 && ((self.include_default && hash == RDNA2_PROGRAM && amd && rdna2) || self.hashes.contains(&hash))
    }
}

/// Whether the handle of `index`, said `per_lane` by the lowering, takes a non-uniform index in
/// the program being emitted.
pub(super) fn for_index(index: V, per_lane: bool) -> bool {
    if per_lane || matches!(index, V::Const(_)) {
        return per_lane;
    }
    static POLICY: OnceLock<Policy> = OnceLock::new();
    let policy = POLICY.get_or_init(|| Policy::parse(&std::env::var("LARP_HEAP_NONUNIFORM").unwrap_or_default()));
    policy.applies(by_hash::current_hash(), lower::host_is_amd(), lower::host_is_rdna2())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTHER: u64 = 0x3e7c_51f5_a390_d0f0;

    #[test]
    fn constant_indices_and_explicit_lane_flags_are_preserved() {
        let _guard = by_hash::enter_hash(RDNA2_PROGRAM);
        assert!(!for_index(V::Const(0), false));
        assert!(for_index(V::Const(0), true));
        assert!(for_index(V::Inst(0), true));
    }

    #[test]
    fn nothing_applies_unless_the_variable_says() {
        for value in ["", " OFF ", "0", "none", "invalid", "all", "3e28ebd6"] {
            let policy = Policy::parse(value);
            for (amd, rdna2) in [(false, false), (true, false), (true, true)] {
                assert!(!policy.applies(RDNA2_PROGRAM, amd, rdna2), "{value:?}");
                assert!(!policy.applies(OTHER, amd, rdna2), "{value:?}");
            }
        }
    }

    #[test]
    fn default_is_one_program_on_one_generation() {
        let policy = Policy::parse(" Default ");
        assert!(policy.applies(RDNA2_PROGRAM, true, true));
        assert!(!policy.applies(OTHER, true, true));
        assert!(!policy.applies(RDNA2_PROGRAM, true, false));
        assert!(!policy.applies(RDNA2_PROGRAM, false, true));
    }

    #[test]
    fn explicit_programs_are_named_by_hash() {
        let forced = Policy::parse("1");
        assert!(forced.applies(RDNA2_PROGRAM, false, false));
        assert!(!forced.applies(OTHER, true, true));
        let one = Policy::parse("0X3E7C51F5A390D0F0, garbage");
        assert!(one.applies(OTHER, false, false));
        assert!(!one.applies(RDNA2_PROGRAM, true, true));
        let both = Policy::parse("default, 3e7c51f5a390d0f0, 0000000000000000");
        assert!(both.applies(RDNA2_PROGRAM, true, true));
        assert!(!both.applies(RDNA2_PROGRAM, false, false));
        assert!(both.applies(OTHER, true, false));
        assert!(!both.applies(0, true, true));
    }
}
