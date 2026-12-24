// SPDX-License-Identifier: GPL-3.0-or-later
//! Two fixes for the copy that brings a view placed in another format up
//! to date with the texture the host writes (`crate::texture::alias`),
//! each behind a switch that is off unless asked for.
//!
//! Ported from larp-more-better `crates/larp-gpu/src/host.rs`,
//! `texture.rs` and `barriers.rs` (v0.5.1, engine commit 09feacd,
//! GPL-3.0-or-later), which credits the refresh to larpcity/larp #6697.
//!
//! `LARP_ALIAS_WRITES=1`: the copy is made again whenever the source was
//! written in the list since the last copy, by a count of its writes
//! ([`AliasCopyState`], `crate::host::HostList::alias_write_count`).
//! Without it the copy is made again only when the list's last use of the
//! source changed, and every read is one use: a write, then a shader's
//! read of the source, then the view's read made no copy, and the view
//! showed what the source held before the write.
//!
//! `LARP_ALIAS_LAYOUTS=1`: the queue's own shader-read layouts the title
//! states (21, the direct queue's; 27, the compute queue's) go to the host
//! as that queue's generic read (19, 25), which holds a copy's read, as
//! the plain shader-read layout (6) already goes as generic read (1)
//! (`crate::barriers` `side`). Without it the copy reads a source the host
//! holds in a layout that allows a shader's read alone.

use std::sync::OnceLock;

/// The direct and compute queues' shader-read and generic-read layouts.
const DIRECT_GENERIC_READ: u32 = 19;
const DIRECT_SHADER_RESOURCE: u32 = 21;
pub(crate) const COMPUTE_GENERIC_READ: u32 = 25;
const COMPUTE_SHADER_RESOURCE: u32 = 27;

/// A switch that is on for `1` alone.
fn asked(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// Both switches, read once and said in one line.
fn switches() -> (bool, bool) {
    static ON: OnceLock<(bool, bool)> = OnceLock::new();
    *ON.get_or_init(|| {
        let read = |name: &str| asked(std::env::var(name).ok().as_deref());
        let (writes, layouts) = (read("LARP_ALIAS_WRITES"), read("LARP_ALIAS_LAYOUTS"));
        tracing::info!(
            writes,
            layouts,
            "alias copies: a view placed in another format is copied again by the count of its source's writes \
             (LARP_ALIAS_WRITES=1; off: by the change of the list's last use), and the queues' shader-read layouts \
             21 and 27 go to the host as generic read 19 and 25 (LARP_ALIAS_LAYOUTS=1; off: as the title states them)"
        );
        (writes, layouts)
    })
}

/// `LARP_ALIAS_WRITES` (off; `=1` on).
pub(crate) fn writes_on() -> bool {
    switches().0
}

/// `LARP_ALIAS_LAYOUTS` (off; `=1` on).
pub(crate) fn layouts_on() -> bool {
    switches().1
}

/// The source and the count of its writes last copied into a view.
#[derive(Default)]
pub(crate) struct AliasCopyState {
    source: usize,
    writes: u64,
}

impl AliasCopyState {
    pub(crate) fn needs_refresh(&self, source: usize, writes: u64) -> bool {
        self.source != source || self.writes != writes
    }

    /// Whether anything was copied into the view in the list.
    pub(crate) fn copied(&self) -> bool {
        self.source != 0
    }

    pub(crate) fn refreshed(&mut self, source: usize, writes: u64) {
        self.source = source;
        self.writes = writes;
    }
}

/// Whether the copy is recorded. `first`: the list's first read of the
/// view; `changed`: the list's last use of the source changed
/// (`HostList::uses`); `stale`: the source's write count is another than
/// the one last copied, asked only with the switch on.
pub(crate) fn copies(first: bool, changed: bool, stale: Option<bool>) -> bool {
    first || changed || stale == Some(true)
}

/// Copies made by the write count alone, which the layer did not make
/// before: each is a read that showed stale texels.
static BY_COUNT: crate::tally::Tally = crate::tally::Tally::new(
    "an alias copy was made by the source's write count alone (LARP_ALIAS_WRITES=1): the view was stale before",
);

/// Counts a copy the write count alone asked for.
pub(crate) fn by_count() {
    BY_COUNT.seen(String::new);
}

/// Title texture barrier sides in layout 21 or 27, sent as 19 or 25.
static WIDENED: crate::tally::Tally = crate::tally::Tally::new(
    "a title texture barrier named a queue's shader-read layout (21 or 27), sent as its generic read (LARP_ALIAS_LAYOUTS=1)",
);

/// The layout a title layout goes to the host as, with the switch `on`:
/// 21 as 19 and 27 as 25, any other as it is.
pub(crate) fn widened(layout: u32, on: bool) -> u32 {
    match layout {
        DIRECT_SHADER_RESOURCE if on => DIRECT_GENERIC_READ,
        COMPUTE_SHADER_RESOURCE if on => COMPUTE_GENERIC_READ,
        _ => layout,
    }
}

/// Counts a barrier side [`widened`] changed.
pub(crate) fn note_widened(layout: u32) {
    WIDENED.seen(|| format!(": the title's layout {layout}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    // The two tests of the source (larp-more-better v0.5.1 `host.rs`
    // `alias_copy_state_tests`).
    #[test]
    fn refreshes_after_source_write_even_if_a_read_intervenes() {
        let mut alias = AliasCopyState::default();
        assert!(alias.needs_refresh(1, 0));
        alias.refreshed(1, 0);
        assert!(!alias.needs_refresh(1, 0));

        assert!(alias.needs_refresh(1, 1));
        assert!(alias.needs_refresh(1, 1));
        alias.refreshed(1, 1);
        assert!(!alias.needs_refresh(1, 1));
        assert!(alias.needs_refresh(1, 2));
    }

    #[test]
    fn tracks_alias_source_identity_and_write_generation() {
        let mut alias = AliasCopyState::default();
        alias.refreshed(1, 4);
        assert!(!alias.needs_refresh(1, 4));
        assert!(alias.needs_refresh(1, 5));
        assert!(alias.needs_refresh(2, 4));

        let other_alias = AliasCopyState::default();
        assert!(other_alias.needs_refresh(1, 4));
    }

    #[test]
    fn the_switches_are_on_for_one_alone() {
        assert!(asked(Some("1")));
        assert!(asked(Some(" 1 ")));
        for off in [None, Some(""), Some("0"), Some("on"), Some("true")] {
            assert!(!asked(off), "{off:?}");
        }
    }

    #[test]
    fn with_the_switch_off_the_copy_is_decided_as_before() {
        // No count is asked for: first read or a changed last use, no more.
        for (first, changed) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(copies(first, changed, None), first || changed);
        }
        assert!(copies(false, false, Some(true)));
        assert!(!copies(false, false, Some(false)));
    }

    /// A list's uses of a source and reads of its view, by the two rules:
    /// how many copies each records. `Use`s as legacy states (0x4 a
    /// target, 0x80 a pixel shader's read), `None` the view's read.
    fn copies_of(uses: &[Option<u32>], counted: bool) -> u32 {
        const COPY_SOURCE: u32 = 0x800;
        // `HostList::uses` for the source: its last use's class and its
        // write count.
        let (mut last, mut writes) = (0u32, 0u64);
        let mut uses_source = |state: u32, writes: &mut u64| {
            let class = crate::host::use_class(state);
            *writes += u64::from(class != crate::host::use_class(COPY_SOURCE));
            std::mem::replace(&mut last, class) != class
        };
        let (mut view, mut first, mut made) = (AliasCopyState::default(), true, 0);
        for &u in uses {
            match u {
                Some(state) => {
                    uses_source(state, &mut writes);
                }
                None => {
                    let changed = uses_source(COPY_SOURCE, &mut writes);
                    let stale = counted.then(|| view.needs_refresh(1, writes));
                    if copies(std::mem::take(&mut first), changed, stale) {
                        view.refreshed(1, writes);
                        made += 1;
                    }
                }
            }
        }
        made
    }

    #[test]
    fn a_shader_read_of_the_source_between_its_write_and_the_views_read_hides_the_write_only_without_the_count() {
        const TARGET: u32 = 0x4;
        const SHADER: u32 = 0x80;
        // First read of the view, the source drawn to, read by a shader,
        // then the view read again: its texels are from before the draw
        // unless a second copy is made.
        let list = [None, Some(TARGET), Some(SHADER), None];
        assert_eq!(copies_of(&list, false), 1, "build 49's rule makes no second copy: the fault");
        assert_eq!(copies_of(&list, true), 2);
        // Where the old rule already copied, the count adds none.
        for list in [
            &[None, None, None][..],
            &[None, Some(SHADER), None],
            &[None, Some(TARGET), None],
            &[None, Some(TARGET), None, None, Some(SHADER), None],
            &[Some(TARGET), Some(SHADER), None, None],
        ] {
            assert_eq!(copies_of(list, true), copies_of(list, false), "{list:?}");
        }
    }

    #[test]
    fn only_the_two_queue_shader_read_layouts_widen_and_only_when_on() {
        for layout in (0..=31).chain([u32::MAX]) {
            assert_eq!(widened(layout, false), layout);
            let want = match layout {
                21 => 19,
                27 => 25,
                other => other,
            };
            assert_eq!(widened(layout, true), want);
        }
    }
}
