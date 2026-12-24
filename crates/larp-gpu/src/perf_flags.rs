//! Environment-variable switches for CPU-overhead optimizations ported from upstream
//! 5c43fe6 (perf(gpu,app): deduplicate draw state, batch barrier tracking, expand TLS caches).
//! Each defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to turn it off for an A/B run.

use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// Whether a flag's value leaves its optimization on: unset, or anything but `0` / `off`
/// (trimmed, so a trailing space from a `.cmd` `set` still turns it off).
fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim).is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

/// A switch of a mechanism ported from VODKA 0.8.1 or tequila 0.5.1 (vport-1221), read once and
/// said: on there by default, OFF here until its value is `1`, `on`, `true` or `yes` (trimmed, any
/// case), so that with nothing set the program does as before the port.
#[inline]
pub(crate) fn vodka_opt_in(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = opt_in(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var}=1; vport-1221 port, off unless set)");
        on
    })
}

/// Whether an opt-in switch's value turns it on ([`vodka_opt_in`]).
pub(crate) fn opt_in(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_some_and(|v| ["1", "on", "true", "yes"].iter().any(|w| v.eq_ignore_ascii_case(w)))
}

#[inline]
pub(crate) fn opt_state_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_STATE_DEDUP", "redundant fixed-function/input/pipeline state dedup")
}

#[inline]
pub(crate) fn opt_shadow_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_OPT_SHADOW_CACHE", "expanded lock-free TLS shadow cache")
}

/// A draw's look at a title slot already made from the record it reads, without the
/// heap's `made` lock (vodka 43d60e8; `crate::descriptor::host`).
#[inline]
pub(crate) fn made_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_MADE_FAST", "lock-free look at made view slots for draws")
}

/// A list's fills of table constant views at its close checked once over the span their
/// sources lie in, not per fill (larpcity ce8bda10; `crate::fillclose`).
#[inline]
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
pub(crate) fn fill_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_FILL_BATCH", "batched region checks of table constant fills at a list's close")
}

/// A submission's helper lists for the graphics queue (texture events, mip handles, heap
/// compaction, readback objects' bytes) sent in one `ExecuteCommandLists` instead of one
/// call each (vodka 0208882; `crate::host`).
#[inline]
pub(crate) fn coalesce_sends() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_COALESCE_SENDS", "helper lists of a submission sent in one ExecuteCommandLists")
}

/// `LARP_RECORD_PRIORITY`: 1 (the default: unset or anything but `0`/`off`/`ab`) raises the
/// title's recording threads to `THREAD_PRIORITY_HIGHEST` (`crate::list`'s
/// `recording_priority`); 2 (`ab`) switches that at every frame-rate line, for a measurement in
/// one run; 3 (`top`) raises them to `THREAD_PRIORITY_TIME_CRITICAL`, ahead of the title's job
/// threads; 0 (`0` or `off`) leaves them as the title made them. Read at the first reset of a
/// title list. Port of larpcity larp 79a3a467 (#6004), GPL-3.0, on by default here.
pub(crate) fn record_priority() -> u8 {
    *RECORD_PRIORITY.get_or_init(|| {
        let mode = record_priority_mode(std::env::var_os("LARP_RECORD_PRIORITY").as_deref());
        tracing::info!(mode, "perf: title recording threads at HIGHEST priority (LARP_RECORD_PRIORITY, 0 off, 2 ab, 3 time critical)");
        mode
    })
}

/// [`record_priority`]'s mode, read once.
static RECORD_PRIORITY: OnceLock<u8> = OnceLock::new();

/// [`record_priority`]'s mode if it has been read (at the first reset of a title list), else 0,
/// without reading it: a report line asks this before the title has recorded anything.
pub(crate) fn record_priority_if_read() -> u8 {
    RECORD_PRIORITY.get().copied().unwrap_or(0)
}

/// The mode a value of `LARP_RECORD_PRIORITY` asks for ([`record_priority`]).
fn record_priority_mode(value: Option<&std::ffi::OsStr>) -> u8 {
    match value.and_then(|v| v.to_str()).map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("ab") => 2,
        Some(v) if v.eq_ignore_ascii_case("top") => 3,
        _ if !flag_on(value) => 0,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::flag_on;
    use std::ffi::OsStr;

    #[test]
    fn flags_default_on_and_turn_off_with_zero_or_off() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new("1"))));
        assert!(!flag_on(Some(OsStr::new("0"))));
        assert!(!flag_on(Some(OsStr::new("0 "))));
        assert!(!flag_on(Some(OsStr::new("OFF"))));
    }

    #[test]
    fn vodka_ports_stay_off_unless_asked() {
        use super::opt_in;
        assert!(!opt_in(None));
        assert!(!opt_in(Some(OsStr::new(""))));
        assert!(!opt_in(Some(OsStr::new("0"))));
        assert!(!opt_in(Some(OsStr::new("off"))));
        assert!(!opt_in(Some(OsStr::new("2"))));
        for v in ["1", "on", "ON", "true", "Yes", " 1 ", "1\r\n"] {
            assert!(opt_in(Some(OsStr::new(v))), "{v:?} should turn the port on");
        }
    }

    #[test]
    fn record_priority_defaults_on_turns_off_with_zero_and_ab_alternates() {
        use super::record_priority_mode as mode;
        assert_eq!(mode(None), 1);
        assert_eq!(mode(Some(OsStr::new("1"))), 1);
        assert_eq!(mode(Some(OsStr::new("0"))), 0);
        assert_eq!(mode(Some(OsStr::new("off "))), 0);
        assert_eq!(mode(Some(OsStr::new("ab"))), 2);
        assert_eq!(mode(Some(OsStr::new(" AB"))), 2);
        assert_eq!(mode(Some(OsStr::new("top"))), 3);
    }
}

/// Shared texture upload arenas: a cut short of room takes a spare arena or waits for the one
/// being made instead of making its own (`crate::texevents`, `LARP_UPLOAD_ARENA_SHARED`, on;
/// `=0` off). Port of vodka a3afc7a, GPL-3.0.
pub(crate) fn upload_arena_shared() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_UPLOAD_ARENA_SHARED", "shared texture upload arenas")
}

/// The next texture upload arena made ahead on a thread of its own once a quarter of the
/// current one is cut (`LARP_UPLOAD_ARENA_AHEAD`, on; `=0` off). Port of vodka a3afc7a,
/// GPL-3.0.
pub(crate) fn upload_arena_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LARP_UPLOAD_ARENA_AHEAD", "texture upload arenas made ahead")
}
