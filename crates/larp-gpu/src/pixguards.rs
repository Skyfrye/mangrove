// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from larp-more-better crates/larp-gpu/src/barriers.rs, draw.rs and rt.rs (v0.5.2 hotfix, 42e1644).
//! Five small guards taken from larp-more-better v0.5.2, each behind its
//! own switch, read once and said in one start-up line.
//!
//! | Switch | Default | What it does |
//! |---|---|---|
//! | `LARP_ZERO_SYNC` | off | The barrier that puts a pooled texture back after the layer's zeros waits for everything where the title's entry waits for nothing after ([`post_zero_after`]). |
//! | `LARP_ZERO_SPLIT` | off | No zeros for a texture whose entries in the call are part of a split barrier ([`split_entry`]). |
//! | `LARP_COMPUTE_WRITTEN` | off | The compute queue's unordered-access and copy-destination layouts (26, 29) count as layouts the title writes in ([`compute_written`]). |
//! | `LARP_DISPATCH_CLAMP` | on | A `Dispatch` of more than 65,535 groups in a dimension the layer does not split is sent with 65,535 ([`clamp_direct_dispatch`]). |
//! | `LARP_RT_PRIORITY` | off | A ray-tracing buffer made outside the layer's heaps gets the residency priority those heaps have (`crate::rt`). |
//!
//! With every switch at its default the layer records what build 49
//! records, but for a `Dispatch` Direct3D 12 does not take at all: that
//! one removed the device.

/// `D3D12_BARRIER_SYNC_SPLIT`.
pub(crate) const SYNC_SPLIT: u32 = 0x8000_0000;
/// `D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS` and `_COPY_DEST`.
pub(crate) const LAYOUT_COMPUTE_UNORDERED_ACCESS: u32 = 26;
pub(crate) const LAYOUT_COMPUTE_COPY_DEST: u32 = 29;
const _: () = assert!(
    SYNC_SPLIT == windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32
        && LAYOUT_COMPUTE_UNORDERED_ACCESS
            == windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS.0 as u32
        && LAYOUT_COMPUTE_COPY_DEST == windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_DEST.0 as u32
);

/// The switches, as read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Guards {
    pub(crate) zero_sync: bool,
    pub(crate) zero_split: bool,
    pub(crate) compute_written: bool,
    pub(crate) dispatch_clamp: bool,
    pub(crate) rt_priority: bool,
}

impl Guards {
    /// Build 49's behaviour, and the one fault guard.
    pub(crate) const DEFAULT: Guards =
        Guards { zero_sync: false, zero_split: false, compute_written: false, dispatch_clamp: true, rt_priority: false };
}

/// A switch's value: unset or unknown text leaves `default`; `1`, `on`,
/// `true`, `yes` turn it on and `0`, `off`, `false`, `no` off (trimmed, any
/// case).
fn switch(value: Option<&std::ffi::OsStr>, default: bool) -> bool {
    let Some(v) = value.and_then(|v| v.to_str()).map(str::trim) else { return default };
    if ["1", "on", "true", "yes"].iter().any(|s| v.eq_ignore_ascii_case(s)) {
        true
    } else if ["0", "off", "false", "no"].iter().any(|s| v.eq_ignore_ascii_case(s)) {
        false
    } else {
        default
    }
}

fn read(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Guards {
    let d = Guards::DEFAULT;
    let on = |name: &str, default: bool| switch(var(name).as_deref(), default);
    Guards {
        zero_sync: on("LARP_ZERO_SYNC", d.zero_sync),
        zero_split: on("LARP_ZERO_SPLIT", d.zero_split),
        compute_written: on("LARP_COMPUTE_WRITTEN", d.compute_written),
        dispatch_clamp: on("LARP_DISPATCH_CLAMP", d.dispatch_clamp),
        rt_priority: on("LARP_RT_PRIORITY", d.rt_priority),
    }
}

#[cfg(test)]
thread_local! {
    /// A test's own switches, for its thread.
    static TEST: std::cell::Cell<Guards> = const { std::cell::Cell::new(Guards::DEFAULT) };
}

/// Runs `f` with the switches `guards` on this thread.
#[cfg(test)]
pub(crate) fn with<R>(guards: Guards, f: impl FnOnce() -> R) -> R {
    let before = TEST.replace(guards);
    let r = f();
    TEST.set(before);
    r
}

/// The switches: read from the environment at the first call (the device's
/// making), said once.
#[inline]
pub(crate) fn get() -> Guards {
    #[cfg(test)]
    {
        TEST.get()
    }
    #[cfg(not(test))]
    {
        static READ: std::sync::OnceLock<Guards> = std::sync::OnceLock::new();
        *READ.get_or_init(|| {
            let g = read(|name| std::env::var_os(name));
            tracing::info!(
                "pix guards: LARP_ZERO_SYNC={} LARP_ZERO_SPLIT={} LARP_COMPUTE_WRITTEN={} LARP_DISPATCH_CLAMP={} \
                 LARP_RT_PRIORITY={} (1 on, 0 off)",
                u8::from(g.zero_sync),
                u8::from(g.zero_split),
                u8::from(g.compute_written),
                u8::from(g.dispatch_clamp),
                u8::from(g.rt_priority)
            );
            g
        })
    }
}

/// Restores given a sync of ALL because the title's entry waited for nothing
/// after ([`post_zero_after`]).
static ZERO_SYNC: crate::tally::Tally = crate::tally::Tally::new(
    "LARP_ZERO_SYNC: the barrier behind the layer's zeros of a pooled texture was given a sync of ALL, the title's entry \
     waited for nothing after",
);
/// Pooled textures given no zeros for a split barrier ([`split_entry`]).
static ZERO_SPLIT: crate::tally::Tally =
    crate::tally::Tally::new("LARP_ZERO_SPLIT: a pooled texture was given no zeros, its entries are part of a split barrier");
/// Entries into layout 26 or 29 counted as written ([`compute_written`]).
static COMPUTE_WRITTEN: crate::tally::Tally = crate::tally::Tally::new(
    "LARP_COMPUTE_WRITTEN: a title texture entry into a compute-queue write layout (26 or 29) was counted as a write",
);

/// The sync after of the barrier that follows the layer's own clear or copy
/// of zeros, for the sync and access after of the title's entry.
///
/// The title's entry may wait for nothing after (NONE, with NO_ACCESS: it
/// does not use the texture again in the call that runs the list). The
/// layer's zeros are a write in that same call which the title does not
/// know of, so its next entry of the texture, which also waits for nothing
/// before, would not wait for them. With the switch on the restore waits
/// for everything.
///
/// The source also changes the access after to COMMON. Here it stays the
/// title's NO_ACCESS, so that the title's next entry, which names NO_ACCESS
/// before, still follows on, and because NO_ACCESS goes with every layout
/// (this module's `crate::barriers::side` sends ALL with NO_ACCESS already).
#[inline]
pub(crate) fn post_zero_after(sync_after: u32, access_after: u32) -> (u32, u32) {
    if sync_after == crate::barriers::SYNC_NONE && get().zero_sync {
        ZERO_SYNC.seen(String::new);
        (crate::barriers::SYNC_ALL, access_after)
    } else {
        (sync_after, access_after)
    }
}

/// Whether an entry of sync before and after `sync` is part of a split
/// barrier, with the switch on: the layer gives no zeros across one, since
/// changing the layout between the halves or ending in the split sync would
/// break the title's pair.
///
/// The title's sync mapping (0x144E3A780) gives no split sync, so nothing
/// read says this ever holds: the tally says if it does.
#[inline]
pub(crate) fn split_entry(sync: [u32; 2]) -> bool {
    let split = (sync[0] == SYNC_SPLIT || sync[1] == SYNC_SPLIT) && get().zero_split;
    if split {
        ZERO_SPLIT.seen(String::new);
    }
    split
}

/// Whether title layout `layout` is one of the compute queue's the title
/// writes a texture in (unordered access 26, copy destination 29), with
/// the switch on.
#[inline]
pub(crate) fn compute_written(layout: u32) -> bool {
    let written = matches!(layout, LAYOUT_COMPUTE_UNORDERED_ACCESS | LAYOUT_COMPUTE_COPY_DEST) && get().compute_written;
    if written {
        COMPUTE_WRITTEN.seen(|| format!(": layout {layout}"));
    }
    written
}

/// Direct3D 12's limit of 65,535 thread groups in each dimension of a
/// `Dispatch(x, y, z)`, held with the switch on; a call over it removes the
/// device. With a group base (`has_group_base`) `x` is left as asked for
/// the caller's loop, which sends it in parts; `y` and `z` are held. The
/// second value says whether a count changed.
pub(crate) fn clamp_direct_dispatch(groups: [u32; 3], has_group_base: bool) -> ([u32; 3], bool) {
    if !get().dispatch_clamp {
        return (groups, false);
    }
    let max = crate::indirect::PART;
    let x = if has_group_base { groups[0] } else { groups[0].min(max) };
    let out = [x, groups[1].min(max), groups[2].min(max)];
    (out, out != groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::barriers::{SYNC_ALL, SYNC_NONE};

    const NO_ACCESS: u32 = 0x8000_0000;

    fn os(s: &str) -> Option<std::ffi::OsString> {
        Some(s.into())
    }

    #[test]
    fn unset_switches_are_build_49s() {
        assert_eq!(read(|_| None), Guards::DEFAULT);
        assert_eq!(Guards::DEFAULT, Guards {
            zero_sync: false,
            zero_split: false,
            compute_written: false,
            dispatch_clamp: true,
            rt_priority: false
        });
        // Text that is no answer leaves the default.
        assert_eq!(read(|_| os("maybe")), Guards::DEFAULT);
    }

    #[test]
    fn each_switch_is_its_own() {
        let all_on = read(|_| os(" On "));
        assert!(all_on.zero_sync && all_on.zero_split && all_on.compute_written && all_on.dispatch_clamp && all_on.rt_priority);
        let all_off = read(|_| os("0"));
        assert!(!(all_off.zero_sync || all_off.zero_split || all_off.compute_written || all_off.dispatch_clamp || all_off.rt_priority));
        let one = read(|name| (name == "LARP_ZERO_SPLIT").then(|| "1".into()));
        assert_eq!(one, Guards { zero_split: true, ..Guards::DEFAULT });
    }

    #[test]
    fn the_restore_waits_for_everything_only_with_the_switch() {
        assert_eq!(post_zero_after(SYNC_NONE, NO_ACCESS), (SYNC_NONE, NO_ACCESS));
        with(Guards { zero_sync: true, ..Guards::DEFAULT }, || {
            assert_eq!(post_zero_after(SYNC_NONE, NO_ACCESS), (SYNC_ALL, NO_ACCESS));
            // A wait the title states stays as it is.
            assert_eq!(post_zero_after(0x80, 0x10), (0x80, 0x10));
        });
    }

    #[test]
    fn a_split_entry_is_seen_only_with_the_switch() {
        assert!(!split_entry([SYNC_SPLIT, SYNC_ALL]));
        with(Guards { zero_split: true, ..Guards::DEFAULT }, || {
            assert!(split_entry([SYNC_SPLIT, SYNC_ALL]) && split_entry([SYNC_ALL, SYNC_SPLIT]));
            assert!(!split_entry([SYNC_ALL, SYNC_NONE]));
        });
    }

    #[test]
    fn compute_write_layouts_count_only_with_the_switch() {
        assert!(!compute_written(26) && !compute_written(29));
        with(Guards { compute_written: true, ..Guards::DEFAULT }, || {
            assert!(compute_written(26) && compute_written(29));
            // The compute queue's read layouts and copy source are no writes.
            assert!(!(25..=28).filter(|l| *l != 26).any(compute_written));
        });
    }

    /// The source's test (`direct_dispatch_clamps_dimensions_over_65535_without_group_base`).
    #[test]
    fn direct_dispatch_clamps_dimensions_over_65535_without_group_base() {
        assert_eq!(clamp_direct_dispatch([65_536, 1, 1], false), ([65_535, 1, 1], true));
        assert_eq!(clamp_direct_dispatch([65_535, 65_535, 65_535], false), ([65_535, 65_535, 65_535], false));
        assert_eq!(clamp_direct_dispatch([1, 70_000, 80_000], false), ([1, 65_535, 65_535], true));
        // With a group base the caller splits x; y and z are still held.
        assert_eq!(clamp_direct_dispatch([131_072, 1, 1], true), ([131_072, 1, 1], false));
        assert_eq!(clamp_direct_dispatch([131_072, 65_536, 2], true), ([131_072, 65_535, 2], true));
    }

    #[test]
    fn a_dispatch_goes_as_asked_with_the_clamp_off() {
        with(Guards { dispatch_clamp: false, ..Guards::DEFAULT }, || {
            assert_eq!(clamp_direct_dispatch([65_536, 70_000, 1], false), ([65_536, 70_000, 1], false));
        });
    }
}
