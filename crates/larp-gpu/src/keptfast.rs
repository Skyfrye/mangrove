//! `LARP_KEPT_FAST`: a view made at a bind in a host heap slot that already
//! keeps the object it is given is seen without the slot's lock
//! (`crate::descriptor::host` `keep_shown`). Off by default, read once.
//!
//! - unset, or any value but the two below: nothing changes, no word per
//!   slot is held, nothing is counted;
//! - `count`: everything is done under the lock as before; the calls and
//!   those the word alone would answer are counted, per frame;
//! - `1`: a call whose object's pointer equals the slot's word returns
//!   before the lock (not counted: a count all recording threads write
//!   would cost what the lock did).
//!
//! The word of a slot is the raw pointer of the object the slot keeps (0:
//! none), written only under the slot's lock, with every write of what the
//! slot keeps. A word equal to a caller's object therefore names an object
//! the slot kept at the read: the caller holds the object, so its address
//! is no other object's. A caller that returns on it while another thread
//! replaces the object is a caller that ran just before that thread.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::diet::Mode;

const NAME: &str = "LARP_KEPT_FAST";

/// The mode a value asks: unlike `crate::diet`'s switches, unset is off.
fn mode_of(value: Option<&str>) -> Mode {
    match value {
        Some("1") => Mode::Once,
        Some("count") => Mode::Counted,
        _ => Mode::Passed,
    }
}

/// The mode, read once (said once when set).
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var(NAME).ok().as_deref());
        match mode {
            Mode::Passed => {}
            Mode::Counted => tracing::info!("kept objects of slots: counted, kept under the lock as before ({NAME}=count)"),
            Mode::Once => tracing::info!("kept objects of slots: an object a slot keeps already seen without its lock ({NAME}=1)"),
        }
        mode
    })
}

/// Since the last line (`count` only): calls, and those the word answers.
static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The words of a heap of `slots` slots: none with the switch unset.
pub(crate) fn words(mode: Mode, slots: usize) -> Box<[AtomicUsize]> {
    let slots = if mode == Mode::Passed { 0 } else { slots };
    (0..slots).map(|_| AtomicUsize::new(0)).collect()
}

/// A slot's word follows what the slot keeps (`raw`, 0 for nothing): called
/// with the slot's lock held.
pub(crate) fn note(word: Option<&AtomicUsize>, raw: usize) {
    if let Some(word) = word {
        word.store(raw, Ordering::Release);
    }
}

/// Whether a call that gives a slot the object at `raw` returns before the
/// lock: the slot's word names that object, under `1`.
pub(crate) fn answers(mode: Mode, word: Option<&AtomicUsize>, raw: usize) -> bool {
    let Some(word) = word else {
        return false;
    };
    if mode == Mode::Passed {
        return false;
    }
    let equal = raw != 0 && word.load(Ordering::Acquire) == raw;
    if mode == Mode::Counted {
        COUNTS[0].fetch_add(1, Ordering::Relaxed);
        COUNTS[1].fetch_add(u64::from(equal), Ordering::Relaxed);
        return false;
    }
    equal
}

/// The switch's line, per frame (`count` only).
pub(crate) fn line(frames: f64) {
    if mode() != Mode::Counted {
        return;
    }
    let [calls, equal] = [0, 1].map(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::info!(
        "kept objects of slots per frame ({NAME}=count): {calls:.1} views made at a bind kept, {equal:.1} of an object \
         the slot kept already (no lock under {NAME}=1), kept under the lock all the same"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unset is off; only `count` and `1` are modes.
    #[test]
    fn unset_is_off() {
        assert_eq!(mode_of(None), Mode::Passed);
        assert_eq!(mode_of(Some("0")), Mode::Passed);
        assert_eq!(mode_of(Some("")), Mode::Passed);
        assert_eq!(mode_of(Some("count")), Mode::Counted);
        assert_eq!(mode_of(Some("1")), Mode::Once);
    }

    /// With the switch unset no word is held, and nothing is answered.
    #[test]
    fn no_words_and_no_answer_when_off() {
        assert!(words(Mode::Passed, 8).is_empty());
        assert_eq!(words(Mode::Once, 8).len(), 8);
        let word = AtomicUsize::new(5);
        assert!(!answers(Mode::Passed, Some(&word), 5));
        assert!(!answers(Mode::Once, None, 5));
        assert!(!answers(Mode::Counted, Some(&word), 5), "count answers nothing");
        assert!(answers(Mode::Once, Some(&word), 5));
        assert!(!answers(Mode::Once, Some(&word), 6));
        word.store(0, Ordering::Relaxed);
        assert!(!answers(Mode::Once, Some(&word), 0), "nothing kept is no object");
    }
}
