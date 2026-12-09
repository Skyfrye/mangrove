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
}
