//! `LARP_REMOVAL_AGES=1` (off by default): at a removal of the host device, how long ago each
//! submission the card had not finished was sent, and how long ago the last one it finished landed.
//!
//! Windows resets a card only after 2 s without progress (`TdrDelay`'s default). The removals
//! testers sent (0x887A0005, device state unknown, no page fault, no event of Windows') did not
//! say whether the card had stood that long; it had to be worked out from the frame lines around
//! them. A submission cannot have stood on the card for longer than since it was sent (its mark is
//! taken right behind the send, once its notes are made), so its age says it at once. Only the
//! report changes: nothing is sent, waited for or let go differently.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether the ages are kept and said.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_REMOVAL_AGES").is_ok_and(|v| v.trim() == "1"))
}

/// When the last finished submission landed ([`crate::host::now_us`] plus one; 0: none yet).
static LANDED: AtomicU64 = AtomicU64::new(0);

/// A submission the card finished has landed.
pub(crate) fn landed() {
    if on() {
        LANDED.store(crate::host::now_us() + 1, Relaxed);
    }
}

/// The line for `flights` (number, microseconds since it was sent, presents since), oldest first.
pub(crate) fn line(flights: &[(u64, u64, u64)]) -> String {
    let landed = LANDED.load(Relaxed);
    let since = (landed != 0).then(|| (crate::host::now_us() + 1).saturating_sub(landed));
    text(since, flights)
}

/// [`line`]'s text: `landed` is the microseconds since the last landing, `None` before the first.
fn text(landed: Option<u64>, flights: &[(u64, u64, u64)]) -> String {
    let ms = |us: u64| us as f64 / 1000.0;
    let sent: Vec<String> = flights
        .iter()
        .map(|&(number, us, presents)| format!("{number} sent {:.1} ms before, {presents} presents since", ms(us)))
        .collect();
    let landed = landed.map_or_else(|| "none landed yet".to_owned(), |us| format!("landed {:.1} ms before", ms(us)));
    let most = flights.iter().map(|f| f.1).max().unwrap_or(0);
    format!(
        "ages (LARP_REMOVAL_AGES=1): the last submission the card finished: {landed}; not finished: {}; so none of these \
         stood on the card for longer than about {:.1} ms (Windows' timeout takes 2000 ms by default)",
        sent.join("; "),
        ms(most)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_submission_bounds_how_long_the_card_stood() {
        let t = text(Some(31_200), &[(5397637, 30_500, 1), (5397638, 28_000, 0), (5397643, 11_800, 0)]);
        assert!(t.contains("the card finished: landed 31.2 ms before"), "{t}");
        assert!(t.contains("5397637 sent 30.5 ms before, 1 presents since"), "{t}");
        assert!(t.contains("5397643 sent 11.8 ms before, 0 presents since"), "{t}");
        assert!(t.contains("longer than about 30.5 ms"), "{t}");
    }

    #[test]
    fn a_card_that_hung_shows_an_age_past_the_timeout() {
        let t = text(Some(2_050_000), &[(7, 2_040_000, 0)]);
        assert!(t.contains("longer than about 2040.0 ms"), "{t}");
    }

    #[test]
    fn nothing_landed_yet_is_said() {
        let t = text(None, &[(1, 500, 0)]);
        assert!(t.contains("the card finished: none landed yet"), "{t}");
    }
}
