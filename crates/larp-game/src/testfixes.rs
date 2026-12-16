//! The tester profile: every fix that waits for testers, switched on together.
//!
//! Each fix has its own switch (an environment variable, read once at the start, off when
//! unset). A tester build turns them all on by default; a public build leaves them off.
//!
//! TO ADD A FIX: add one row to [`FIXES`].
//! TO MAKE A TESTER BUILD: set [`TEST_FIXES_DEFAULT`] to `true`. A public build keeps `false`.
//!
//! What a tester can do (settings.ini, or F10 / the launcher's Settings page for the first):
//!
//! ```text
//! test_fixes = off                      ; everything off: behaves like the last public build
//! test_fixes_skip = LAMP_MEAN, FEED_PARALLEL    ; only these off
//! ```
//!
//! `LARP_TEST_FIXES=0|1` in the environment wins over the file. A variable of the table that
//! is already set (to anything, `0` too) is never changed. With the profile off nothing is set.

use std::sync::OnceLock;

/// The profile where neither settings.ini nor `LARP_TEST_FIXES` says: `true` in a tester
/// build, `false` in a public build.
pub const TEST_FIXES_DEFAULT: bool = true;

/// The variable that wins over settings.ini: `0` or `1`.
pub const ENV: &str = "LARP_TEST_FIXES";
/// settings.ini: `on`, `off` or `default`.
pub const KEY: &str = "test_fixes";
/// settings.ini: the fixes left off, by name, separated by commas.
pub const SKIP_KEY: &str = "test_fixes_skip";

/// What a fix is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Picture,
    Performance,
    Stability,
}

/// One fix: its switch, the value that turns it on, and what it does in one plain line.
#[derive(Debug, Clone, Copy)]
pub struct Fix {
    pub name: &'static str,
    pub on: &'static str,
    pub group: Group,
    pub about: &'static str,
}

const fn fix(name: &'static str, on: &'static str, group: Group, about: &'static str) -> Fix {
    Fix { name, on, group, about }
}

/// The table. One row a fix; the order is the order of the log line.
pub const FIXES: &[Fix] = &[
    // The fixes of tester build 50. Left out on purpose: study and recording tools, the player's
    // own choices (LARP_HEAT_HAZE), sub-options of a row (LARP_CHUNKS_*), the
    // two fault fixes that are on without the profile (LARP_READBACK_SNAPSHOT, LARP_DISPATCH_CLAMP),
    // and of each pair never tried together the one its report ranks lower
    // (LARP_MESH_DEPTH_TRIM).
    // Taken out after the first check runs (12-16), their switches still in the code, off unless set:
    // LARP_FEED_MEET (a count, not a fix: 8.8 ms a frame at the night street stop), LARP_SUN_LEAF_ALPHA
    // (tree canopies about 15 % brighter, tree shadows thin, about 0.5 ms), LARP_SHADER_EXACT_HEAVY (about
    // 0.2 ms at the street, 0.4 ms at the water stop; LARP_SHADER_FAST_FLAGS stays out too),
    // LARP_RECORD_POOL (about 0.2 ms, flagged by review), LARP_FMA_SPLIT (about 0.2 ms, no picture
    // difference at noon).
    // The row that says FLAGGED BY REVIEW: a check run can leave it off with `test_fixes_skip = ZERO_SYNC`.
    // The picture and stability round.
    fix("LARP_ALIAS_WRITES", "1", Group::Picture, "a view over a texture is copied again after the texture was written, so it cannot show the old picture"),
    fix("LARP_ALIAS_LAYOUTS", "1", Group::Stability, "copies that read a texture in a queue's own read layout are sent in a form the card accepts"),
    fix("LARP_ZERO_SPLIT", "1", Group::Picture, "a pooled texture in the middle of a two-part change is not cleared (specks on 8 and 12 GB cards)"),
    fix("LARP_COMPUTE_WRITTEN", "1", Group::Picture, "textures the compute queue writes count as written, so they are not cleared over (specks on 8 and 12 GB cards)"),
    fix("LARP_RT_PRIORITY", "1", Group::Stability, "ray-tracing buffers made outside our heaps are also kept in card memory first (full 8 GB cards)"),
    fix("LARP_ZERO_SYNC", "1", Group::Stability, "FLAGGED BY REVIEW (legality not proven, never run): our clears are waited for where the game states no wait"),
    fix("LARP_LAMP_MEAN", "1", Group::Picture, "lamp shadow filters store the mean of nine samples, not their sum"),
    fix("LARP_LAMP_TILE", "1", Group::Picture, "one lamp shadow filter keeps its side reads inside its own tile"),
    fix("LARP_CLASSIFIER_WAVE_WIDE", "0", Group::Picture, "lamp shadows at Ray-tracing quality high and ultra: no black squares at night (one shadow program is run in its earlier two-half form)"),
    fix("LARP_KEPT_AGAIN", "1", Group::Performance, "a texture read again soon after it was dropped is not dropped first next time (cards under 10 GB)"),
    fix("LARP_SPILL_TRIM", "1", Group::Performance, "over the memory budget, empty heaps are let go before texture detail drops"),
    fix("LARP_MIP_HANDLE_COUNT", "1", Group::Performance, "a texture detail change no longer makes every recording thread forget its buffers (streaming hitches)"),
    fix("LARP_MIP_BATCH", "1", Group::Performance, "texture detail changes of one frame are published together (streaming hitches)"),
    fix("LARP_CORE_FLOOR", "1", Group::Performance, "on a PC with few fast cores the game's threads may also use the slower cores"),
    fix("LARP_CHUNKS", "1", Group::Performance, "pipelines a place needed are remembered by map cell and made ahead on the next visit (fewer hitches)"),
    // The performance round.
    fix("LARP_FEED_PARALLEL", "1", Group::Performance, "game threads copy their graphics data side by side, not one at a time (street: about 9 ms measured)"),
    fix("LARP_FEED_SNAPSHOT", "1", Group::Performance, "with the one above: those copies read the heap's state with no lock"),
    fix("LARP_HEAP_FREE_BITMAP", "1", Group::Performance, "free space in the buffer heaps is found by a bitmap of pages (shorter stalls while streaming)"),
    fix("LARP_KEPT_FAST", "1", Group::Performance, "no lock when a slot already keeps the object it is given"),
    fix("LARP_BUFFER_INDEX_ATOMIC", "1", Group::Performance, "the buffer view index is updated without its lock"),
    fix("LARP_HEAP_PASS_HELPER", "1", Group::Performance, "the frame's heap pass runs on a thread of its own"),
    fix("LARP_DEPTH_SORT", "1", Group::Performance, "depth-only draws are recorded pipeline by pipeline (fewer pipeline changes)"),
    fix("LARP_PSO_DEDUP", "1", Group::Performance, "identical host pipelines and root signatures are shared"),
    fix("LARP_TABLE_LAZY_NOFG", "1", Group::Performance, "table lists are built only when needed, in runs where no frame generation can run"),
    fix("LARP_MESH_OWN_COUNTS", "1", Group::Performance, "mesh shaders tell the card their own output counts; kept instead of LARP_MESH_DEPTH_TRIM (never tried together)"),
    fix("LARP_MESHVS", "1", Group::Performance, "most mesh draws are sent to the card in vertex-shader form (less card work and power in the mesh draws)"),
    fix("LARP_SHADER_LANE_LOOP", "mesh", Group::Performance, "with LARP_MESHVS: about 200 more mesh programs (plants, people, their shadows) can take the vertex-shader form, because a loop that only repeats the same work is translated as one pass"),
    fix("LARP_KEPT_ROOM_MB", "256", Group::Performance, "card memory: kept textures are not dropped for the memory target while the texture heaps still have 256 MB free (texture churn on 8 and 12 GB cards)"),
    fix("LARP_SHADER_PLAIN_MUL", "1", Group::Performance, "the heaviest shaders multiply plainly, without the console's rule that zero times anything is zero (not bit-exact; shaders that write a picture kept for later frames keep the rule)"),
    fix("LARP_SHADER_PLAIN_MINMAX", "1", Group::Performance, "minimum and maximum without the patch for the two zeros: their order is left to the card"),
    fix("LARP_AUDIO_DECODER_PRIORITY", "15", Group::Stability, "the sound decoder runs ahead of the game's drawing threads (short sound gaps on processors with 4 to 8 threads; measured: no decoder block came late with it, not measured: that the gaps were heard, and Intel processors with two kinds of cores)"),
    fix("LARP_X_LOOK", "water", Group::Performance, "on Series X keeps the 2048x1024 water reflections while leaving the fog ray-march clamped to the console's own value (about 1.0 to 1.3 ms faster at the street with no visible difference)"),
];

/// `on`/`off` as settings.ini and the variable give it: `1`, `on`, `true`, `yes` or `0`, `off`,
/// `false`, `no` (any case). `None` for anything else (`default`, a typing mistake).
pub fn parse_switch(text: &str) -> Option<bool> {
    let t = text.trim();
    let is = |words: &[&str]| words.iter().any(|w| t.eq_ignore_ascii_case(w));
    if is(&["1", "on", "true", "yes"]) {
        Some(true)
    } else if is(&["0", "off", "false", "no"]) {
        Some(false)
    } else {
        None
    }
}

/// Whether the profile is on: the variable, else the file, else [`TEST_FIXES_DEFAULT`]. A value
/// that is neither on nor off is passed over.
pub fn wanted(env: Option<&str>, ini: Option<&str>) -> bool {
    env.and_then(parse_switch).or_else(|| ini.and_then(parse_switch)).unwrap_or(TEST_FIXES_DEFAULT)
}

/// A name without its `LARP_` prefix, in capitals: how names are compared.
fn bare(name: &str) -> String {
    let n = name.trim().to_ascii_uppercase();
    n.strip_prefix("LARP_").map(str::to_owned).unwrap_or(n)
}

/// The names of a `test_fixes_skip` value: separated by commas (or spaces), empty ones left out.
pub fn skip_names(text: &str) -> Vec<&str> {
    text.split([',', ' ', '\t']).map(str::trim).filter(|n| !n.is_empty()).collect()
}

/// What the profile does at one start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub on: bool,
    /// The variables to set for the game, in table order.
    pub set: Vec<(String, String)>,
    /// Left off by `test_fixes_skip`.
    pub skipped: Vec<&'static str>,
    /// Already set, so left as they are.
    pub kept: Vec<&'static str>,
    /// Names in `test_fixes_skip` that are in no row.
    pub unknown: Vec<String>,
}

/// The plan over a table: off, nothing at all; on, every row that is neither already in
/// `existing` (by name, any case, whatever its value) nor skipped is set to its `on` value.
pub fn plan_of(table: &[Fix], profile: bool, skip: &[&str], existing: &[(String, String)]) -> Plan {
    if !profile {
        return Plan::default();
    }
    let mut plan = Plan { on: true, ..Plan::default() };
    for f in table {
        if existing.iter().any(|(k, _)| k.eq_ignore_ascii_case(f.name)) {
            plan.kept.push(f.name);
        } else if skip.iter().any(|s| bare(s) == bare(f.name)) {
            plan.skipped.push(f.name);
        } else {
            plan.set.push((f.name.to_owned(), f.on.to_owned()));
        }
    }
    plan.unknown = skip.iter().filter(|s| !table.iter().any(|f| bare(f.name) == bare(s))).map(|s| (*s).to_owned()).collect();
    plan
}

/// [`plan_of`] over [`FIXES`].
pub fn plan(profile: bool, skip: &[&str], existing: &[(String, String)]) -> Plan {
    plan_of(FIXES, profile, skip, existing)
}

/// The variables to add to the game's environment: none with the profile off.
pub fn apply(profile: bool, skip: &[&str], existing: &[(String, String)]) -> Vec<(String, String)> {
    plan(profile, skip, existing).set
}

impl Plan {
    /// The log's one line: `test fixes: off`, or
    /// `test fixes: on, N set, M skipped (names), K kept as set by the user (names)`.
    pub fn line(&self) -> String {
        if !self.on {
            return "test fixes: off".to_owned();
        }
        let names = |n: &[&str]| if n.is_empty() { "none".to_owned() } else { n.join(", ") };
        format!(
            "test fixes: on, {} set, {} skipped ({}), {} kept as set by the user ({})",
            self.set.len(),
            self.skipped.len(),
            names(&self.skipped),
            self.kept.len(),
            names(&self.kept)
        )
    }

    /// A second line for names in `test_fixes_skip` that are in no row; `None` with none.
    pub fn unknown_line(&self) -> Option<String> {
        (!self.unknown.is_empty()).then(|| format!("test fixes: unknown names in {SKIP_KEY}, ignored: {}", self.unknown.join(", ")))
    }
}

/// A settings file's bytes as text: UTF-16 by its byte order mark, else UTF-8.
fn decode(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, true),
        [0xfe, 0xff, rest @ ..] => utf16(rest, false),
        _ => String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_owned(),
    }
}

/// The last value of `key` (any case) in a settings file's text; a value ends at a `;` or `#`.
fn ini_value(text: &str, key: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let t = line.trim();
        if t.starts_with([';', '#', '[']) {
            return None;
        }
        let (k, v) = t.split_once('=')?;
        k.trim().eq_ignore_ascii_case(key).then(|| v.split([';', '#']).next().unwrap_or("").trim().to_owned())
    })
}

/// The plan for this start, from settings.ini's bytes (`None`: no file), the value of
/// `LARP_TEST_FIXES` and the environment the process was started with.
pub fn plan_at_start(settings_ini: Option<&[u8]>, env: Option<&str>, existing: &[(String, String)]) -> Plan {
    let text = settings_ini.map(decode).unwrap_or_default();
    let skip = ini_value(&text, SKIP_KEY).unwrap_or_default();
    plan(wanted(env, ini_value(&text, KEY).as_deref()), &skip_names(&skip), existing)
}

static AT_START: OnceLock<Plan> = OnceLock::new();

/// Keeps this start's plan for the log and the menu (F10). Once.
pub fn remember(plan: Plan) {
    let _ = AT_START.set(plan);
}

/// This start's plan; `None` in a process that made none (the launcher).
pub fn at_start() -> Option<&'static Plan> {
    AT_START.get()
}

/// How the profile stands in this run, for the menu (F10): the log's line.
pub fn status() -> String {
    match at_start() {
        Some(p) => format!("This run: {}.", p.line().trim_start_matches("test fixes: ")),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn the_table_has_no_duplicate_name_and_no_empty_cell() {
        for (i, f) in FIXES.iter().enumerate() {
            assert!(f.name.starts_with("LARP_") && f.name.len() > 5, "row {i}: `{}` is not a LARP_ name", f.name);
            assert_eq!(f.name, f.name.trim().to_ascii_uppercase(), "row {i}: the name is in capitals, without spaces");
            assert!(!f.on.trim().is_empty(), "{}: no value that turns it on", f.name);
            assert!(!f.about.trim().is_empty(), "{}: no description", f.name);
            assert!(!f.about.contains('\n'), "{}: the description is one line", f.name);
            assert!(!FIXES[..i].iter().any(|g| g.name.eq_ignore_ascii_case(f.name)), "{} is in the table twice", f.name);
            assert_ne!(f.name, ENV, "the profile's own switch is not a fix");
        }
    }

    #[test]
    fn the_rows_taken_out_after_the_first_check_runs_stay_out() {
        assert_eq!(FIXES.len(), 32);
        for gone in ["LARP_FEED_MEET", "LARP_SUN_LEAF_ALPHA", "LARP_SHADER_EXACT_HEAVY", "LARP_RECORD_POOL", "LARP_FMA_SPLIT"] {
            assert!(!FIXES.iter().any(|f| f.name == gone), "{gone} is back in the table");
            assert!(!plan(true, &[], &[]).set.iter().any(|(k, _)| k == gone), "{gone} is set by the profile");
        }
    }

    #[test]
    fn off_sets_nothing_at_all() {
        // Whatever the skip list and the environment hold: nothing is added, so the game's
        // environment is what it was.
        for existing in [env(&[]), env(&[("LARP_ALIAS_WRITES", "1"), ("PATH", "x")])] {
            for skip in [&[][..], &["LAMP_MEAN", "nonsense"][..]] {
                assert!(apply(false, skip, &existing).is_empty());
                let p = plan(false, skip, &existing);
                assert_eq!(p, Plan::default());
                assert_eq!(p.line(), "test fixes: off");
                assert_eq!(p.unknown_line(), None);
            }
        }
    }

    #[test]
    fn on_sets_every_row_that_is_not_set_and_not_skipped() {
        let all: Vec<(String, String)> = FIXES.iter().map(|f| (f.name.to_owned(), f.on.to_owned())).collect();
        assert_eq!(apply(true, &[], &env(&[("PATH", "x")])), all);
        assert_eq!(plan(true, &[], &[]).line(), format!("test fixes: on, {} set, 0 skipped (none), 0 kept as set by the user (none)", FIXES.len()));
    }

    const T: &[Fix] = &[
        fix("LARP_A", "1", Group::Picture, "a"),
        fix("LARP_B", "2", Group::Performance, "b"),
        fix("LARP_C", "on", Group::Stability, "c"),
        fix("LARP_D", "1", Group::Stability, "d"),
    ];

    #[test]
    fn what_the_user_set_always_wins() {
        // Set to 0, to the on value, to nothing, in another case: never changed, never set again.
        let existing = env(&[("LARP_A", "0"), ("larp_b", ""), ("LARP_C", "on")]);
        let p = plan_of(T, true, &[], &existing);
        assert_eq!(p.set, env(&[("LARP_D", "1")]));
        assert_eq!(p.kept, ["LARP_A", "LARP_B", "LARP_C"]);
        assert_eq!(p.line(), "test fixes: on, 1 set, 0 skipped (none), 3 kept as set by the user (LARP_A, LARP_B, LARP_C)");
        // A skipped name the user also set is the user's: kept, not skipped.
        let p = plan_of(T, true, &["A"], &existing);
        assert_eq!((p.kept.len(), p.skipped.len()), (3, 0));
    }

    #[test]
    fn skipped_names_take_a_prefix_or_none_in_any_case() {
        let p = plan_of(T, true, &["larp_a", "C", " Larp_D "], &[]);
        assert_eq!(p.set, env(&[("LARP_B", "2")]));
        assert_eq!(p.skipped, ["LARP_A", "LARP_C", "LARP_D"]);
        assert!(p.unknown.is_empty());
        assert_eq!(p.line(), "test fixes: on, 1 set, 3 skipped (LARP_A, LARP_C, LARP_D), 0 kept as set by the user (none)");
    }

    #[test]
    fn an_unknown_skipped_name_is_said_and_changes_nothing() {
        let p = plan_of(T, true, &["B", "LARP_NOPE", "typo"], &[]);
        assert_eq!(p.set.len(), 3);
        assert_eq!(p.skipped, ["LARP_B"]);
        assert_eq!(p.unknown_line().as_deref(), Some("test fixes: unknown names in test_fixes_skip, ignored: LARP_NOPE, typo"));
    }

    #[test]
    fn the_variable_wins_over_the_file_and_the_file_over_the_default() {
        assert!(wanted(Some("1"), Some("off")));
        assert!(!wanted(Some("0"), Some("on")));
        assert!(wanted(None, Some("ON")));
        assert!(!wanted(None, Some("off")));
        // `default`, nothing, or a mistake: the build's default.
        for (e, i) in [(None, None), (None, Some("default")), (Some("maybe"), Some("")), (Some(""), None)] {
            assert_eq!(wanted(e, i), TEST_FIXES_DEFAULT);
        }
        // A mistake in the variable leaves the file's word.
        assert!(wanted(Some("maybe"), Some("on")));
    }

    #[test]
    fn the_file_is_read_as_a_tester_writes_it() {
        let ini = b"[picture]\r\nframe_rate = 60\r\n; test_fixes = off\r\nTest_Fixes = on ; all of them\r\ntest_fixes_skip = LAMP_MEAN, larp_feed_parallel, WRONG\r\n";
        let p = plan_at_start(Some(ini), None, &[]);
        assert!(p.on);
        let skipped = ["LARP_LAMP_MEAN", "LARP_FEED_PARALLEL"];
        let rest: Vec<(String, String)> =
            FIXES.iter().filter(|f| !skipped.contains(&f.name)).map(|f| (f.name.to_owned(), f.on.to_owned())).collect();
        assert_eq!(p.set, rest);
        assert_eq!(p.skipped, skipped);
        assert_eq!(p.unknown, ["WRONG"]);
        // The variable at 0 wins over the file's `on`: nothing is set.
        assert_eq!(plan_at_start(Some(ini), Some("0"), &[]), Plan::default());
        // No file, no variable: the build's default; the variable alone turns it on.
        assert_eq!(plan_at_start(None, None, &[]).on, TEST_FIXES_DEFAULT);
        assert_eq!(plan_at_start(None, Some("1"), &[]).set.len(), FIXES.len());
        // UTF-16 with a byte order mark, as Notepad may save it.
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("test_fixes = on\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert!(plan_at_start(Some(&utf16), None, &[]).on);
    }
}
