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

    /// The switches for the program with this hash (`by_hash::hash`; 0 for none): the
    /// environment's ([`Phase4::get`]), and for a program of [`exact_heavy`] every pass at
    /// its last level ([`LAST`]). With `LARP_SHADER_EXACT_HEAVY` off, the environment's for
    /// every program.
    pub(crate) fn of(hash: u64) -> Phase4 {
        exact_heavy_levels(hash).unwrap_or_else(Phase4::get)
    }

    /// Each switch at the higher of its level here and in `other`.
    fn at_least(self, other: Phase4) -> Phase4 {
        Phase4 {
            edge_blocks: self.edge_blocks.max(other.edge_blocks),
            guard_runs: self.guard_runs.max(other.guard_runs),
            shift_opt: self.shift_opt.max(other.shift_opt),
            addr_fuse: self.addr_fuse.max(other.addr_fuse),
            legacy_mul: self.legacy_mul.max(other.legacy_mul),
            licm: self.licm.max(other.licm),
        }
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

/// Every switch at its last level (the `last` of each in [`Phase4::read`]).
const LAST: Phase4 = Phase4 { edge_blocks: 2, guard_runs: 2, shift_opt: 2, addr_fuse: 1, legacy_mul: 1, licm: 1 };

/// The programs `LARP_SHADER_EXACT_HEAVY=1` translates with every phase-4 pass at its last
/// level ([`LAST`]) without `LARP_SHADER_EXACT_HEAVY_LIST`: the ones that cost the card the
/// most, by hash (`by_hash::hash`). The passes are exact, so a program computes the same with
/// them; they are off for all programs because on for all they change about 31 % of the
/// translations, each of which the host then compiles anew. For these few, only their own
/// pipelines are.
const EXACT_HEAVY: &[u64] = include!("by_hash/exact_heavy.rs");

#[cfg(test)]
thread_local! {
    /// [`exact_heavy`] for the tests on this thread, in place of the environment's.
    pub(crate) static EXACT_HEAVY_FOR_TEST: std::cell::Cell<Option<&'static [u64]>> = const { std::cell::Cell::new(None) };
}

/// The programs translated with every phase-4 pass at its last level: none unless
/// `LARP_SHADER_EXACT_HEAVY` is on (a number above 0; off by default), then [`EXACT_HEAVY`],
/// or the hashes in the file `LARP_SHADER_EXACT_HEAVY_LIST` names in its place
/// ([`exact_heavy_list`]; none if the file cannot be read). Read once, on first use.
///
/// Not among [`crate::SWITCHES`]: a listed program's levels are in its own key
/// ([`crate::emit::rules_for`]), and no other program's translation reads the switch, so
/// every other translation is found in the shader cache as before.
fn exact_heavy() -> &'static [u64] {
    #[cfg(test)]
    if let Some(list) = EXACT_HEAVY_FOR_TEST.with(std::cell::Cell::get) {
        return list;
    }
    static LIST: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| exact_heavy_read(|name| std::env::var(name).ok(), |path| std::fs::read_to_string(path).ok()))
}

/// [`exact_heavy`] as `var` gives the variables and `file` a file's text.
fn exact_heavy_read(var: impl Fn(&str) -> Option<String>, file: impl Fn(&str) -> Option<String>) -> Vec<u64> {
    if level(var("LARP_SHADER_EXACT_HEAVY").as_deref(), 1) == 0 {
        return Vec::new();
    }
    match var("LARP_SHADER_EXACT_HEAVY_LIST").filter(|path| !path.trim().is_empty()) {
        Some(path) => file(path.trim()).map(|text| exact_heavy_list(&text)).unwrap_or_default(),
        None => EXACT_HEAVY.to_vec(),
    }
}

/// The hashes in the text of a `LARP_SHADER_EXACT_HEAVY_LIST` file, in order and each once:
/// one to a line, its 16 hex digits (`0x` in front and `_` between them allowed), anything
/// after a space or a `#` ignored. A line that is not a hash is left out.
fn exact_heavy_list(text: &str) -> Vec<u64> {
    let mut list = Vec::new();
    for line in text.lines() {
        let word = line.split('#').next().unwrap_or("").split_whitespace().next().unwrap_or("");
        let word = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")).unwrap_or(word);
        let digits: String = word.chars().filter(|&c| c != '_').collect();
        if digits.len() != 16 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if let Ok(hash) = u64::from_str_radix(&digits, 16) {
            if hash != 0 && !list.contains(&hash) {
                list.push(hash);
            }
        }
    }
    list
}

/// The switches' levels for the program with this hash if it is one of [`exact_heavy`]
/// (each at least the environment's): what [`Phase4::of`] translates it with, and part of
/// its rules ([`crate::emit::rules_for`]). `None` for every other program.
pub(crate) fn exact_heavy_levels(hash: u64) -> Option<Phase4> {
    (hash != 0 && exact_heavy().contains(&hash)).then(|| Phase4::get().at_least(LAST))
}

/// How many programs `LARP_SHADER_EXACT_HEAVY` names (0 with it off): for the log.
pub(crate) fn exact_heavy_programs() -> usize {
    exact_heavy().len()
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

    #[test]
    fn the_last_levels_are_the_switches_last() {
        assert_eq!(Phase4::read(|_| Some("9".to_owned())), LAST);
    }

    fn vars(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|p| p.0 == name).map(|p| p.1.to_owned())
    }

    /// Off unless its variable is a number above 0; then the built-in list, or the file's.
    #[test]
    fn exact_heavy_reads_its_variables() {
        let no_file = |_: &str| -> Option<String> { panic!("no file is read") };
        assert!(exact_heavy_read(vars(&[]), no_file).is_empty());
        assert!(exact_heavy_read(vars(&[("LARP_SHADER_EXACT_HEAVY", "0")]), no_file).is_empty());
        assert!(exact_heavy_read(vars(&[("LARP_SHADER_EXACT_HEAVY", "on")]), no_file).is_empty());
        // (the list alone switches nothing on)
        assert!(exact_heavy_read(vars(&[("LARP_SHADER_EXACT_HEAVY_LIST", "list.txt")]), no_file).is_empty());
        assert_eq!(exact_heavy_read(vars(&[("LARP_SHADER_EXACT_HEAVY", "1")]), no_file), EXACT_HEAVY);
        assert_eq!(exact_heavy_read(vars(&[("LARP_SHADER_EXACT_HEAVY", "1"), ("LARP_SHADER_EXACT_HEAVY_LIST", " ")]), no_file), EXACT_HEAVY);
        let both = vars(&[("LARP_SHADER_EXACT_HEAVY", "1"), ("LARP_SHADER_EXACT_HEAVY_LIST", " list.txt ")]);
        let file = |path: &str| {
            assert_eq!(path, "list.txt");
            Some("be6ce5d849d51127\n".to_owned())
        };
        assert_eq!(exact_heavy_read(&both, file), [0xbe6c_e5d8_49d5_1127]);
        // a file that cannot be read names no program (not the built-in ones)
        assert!(exact_heavy_read(&both, |_| None).is_empty());
    }

    #[test]
    fn the_list_file_is_one_hash_a_line() {
        let text = "# heavy programs\r\nadc5c689b0552cc2\r\n\n  0x64EA0F3428DB6A24  # foliage, pixel\n\
                    0x6539_386a_badf_88c7 PS_PropFoliageDeferredTo_GBuffer\n\
                    adc5c689b0552cc2\nadc5c689\n0000000000000000\nnot a hash at all\nadc5c689b0552cc2ff\n+dc5c689b0552cc2\n";
        assert_eq!(exact_heavy_list(text), [0xadc5_c689_b055_2cc2, 0x64ea_0f34_28db_6a24, 0x6539_386a_badf_88c7]);
        assert!(exact_heavy_list("").is_empty());
    }

    /// The built-in list: each program once, none 0, and the five foliage programs in it.
    #[test]
    fn the_built_in_list_names_each_program_once() {
        assert_eq!(EXACT_HEAVY.len(), 40);
        for (i, h) in EXACT_HEAVY.iter().enumerate() {
            assert!(*h != 0 && !EXACT_HEAVY[..i].contains(h), "{h:016x}");
        }
        for h in [0xadc5_c689_b055_2cc2, 0x89a6_2261_7919_c92a, 0x64ea_0f34_28db_6a24, 0x6539_386a_badf_88c7, 0xd3bf_7d8d_c468_a3d7] {
            assert!(EXACT_HEAVY.contains(&h), "{h:016x}");
        }
    }

    /// A listed program gets every pass at its last level, or the environment's where that
    /// is higher; every other program, and every program with the switch off, the
    /// environment's.
    #[test]
    fn only_listed_programs_get_the_last_levels() {
        const LISTED: u64 = 0xadc5_c689_b055_2cc2;
        const OTHER: u64 = 0x0072_b04d_2751_9162;
        let env = Phase4 { guard_runs: 1, ..Phase4::default() };
        for env in [Phase4::default(), env] {
            PHASE4_FOR_TEST.with(|p| p.set(Some(env)));
            // off
            EXACT_HEAVY_FOR_TEST.with(|l| l.set(Some(&[])));
            for h in [LISTED, OTHER, 0] {
                assert_eq!(Phase4::of(h), env);
                assert_eq!(exact_heavy_levels(h), None);
            }
            assert_eq!(exact_heavy_programs(), 0);
            // on
            EXACT_HEAVY_FOR_TEST.with(|l| l.set(Some(EXACT_HEAVY)));
            assert_eq!(Phase4::of(LISTED), LAST);
            assert_eq!(exact_heavy_levels(LISTED), Some(LAST));
            for h in [OTHER, 0] {
                assert_eq!(Phase4::of(h), env);
                assert_eq!(exact_heavy_levels(h), None);
            }
            assert_eq!(exact_heavy_programs(), 40);
        }
        PHASE4_FOR_TEST.with(|p| p.set(None));
        EXACT_HEAVY_FOR_TEST.with(|l| l.set(None));
    }

    /// On the title's containers (`LARP_TEST_CONTAINERS`: a folder of `<hash>.cdxil`): each
    /// program of the built-in list translates, with the switch on, to what every switch at
    /// its last level gives it, which differs from its translation of before (but for one) and passes
    /// dxil.dll's validator; a program the list does not name translates as before.
    #[test]
    #[ignore = "requires LARP_TEST_CONTAINERS pointing at .cdxil shader containers"]
    fn exact_heavy_on_containers() {
        let dir = std::env::var("LARP_TEST_CONTAINERS").expect("set LARP_TEST_CONTAINERS");
        crate::emit::set_host_max_wave(32);
        crate::emit::set_host_nvidia(true);
        let mut val = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref())
            .expect("load dxil.dll");
        let read = |h: u64| std::fs::read(std::path::Path::new(&dir).join(format!("{h:016x}.cdxil"))).ok();
        let levels = |p| PHASE4_FOR_TEST.with(|c| c.set(p));
        let list = |l| EXACT_HEAVY_FOR_TEST.with(|c| c.set(l));
        let (mut seen, mut changed) = (0, 0);
        // (the last three: programs the list does not name)
        for &h in EXACT_HEAVY.iter().chain(&[0x0072_b04d_2751_9162, 0x2dc3_64df_5d32_78b8, 0x940c_2635_dc13_12f4]) {
            let Some(bytes) = read(h) else { continue };
            let listed = EXACT_HEAVY.contains(&h);
            levels(Some(Phase4::default()));
            list(Some(&[]));
            let base = crate::emit::translate(&bytes).expect("translate base");
            let base_rules = crate::emit::rules_for(&bytes);
            levels(Some(LAST));
            let all = crate::emit::translate(&bytes).expect("translate with every switch");
            levels(Some(Phase4::default()));
            list(Some(EXACT_HEAVY));
            let mut on = crate::emit::translate(&bytes).expect("translate with the list");
            let on_rules = crate::emit::rules_for(&bytes);
            if listed {
                seen += 1;
                // (VS_PassthroughComposite, 42 instructions: the passes find nothing in it)
                changed += usize::from(on.dxil != base.dxil || h == 0x7aff_bd5b_baa8_30f3);
                assert!(on == all, "{h:016x}: as with every switch at its last level");
                assert!(on_rules != base_rules, "{h:016x}: the key holds the levels");
                val.validate(&mut on.dxil).unwrap_or_else(|e| panic!("{h:016x} failed dxil.dll validation: {e}"));
                println!("{h:016x}: dxil bytes {} -> {}", base.dxil.len(), on.dxil.len());
            } else {
                assert!(on == base, "{h:016x}: not listed, as before");
                assert!(on_rules == base_rules, "{h:016x}: not listed, its key as before");
            }
        }
        levels(None);
        list(None);
        assert_eq!(seen, EXACT_HEAVY.len(), "every listed container is in the folder");
        assert_eq!(changed, seen, "the passes change every listed program but the one named above");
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
