//! The title's watchdog fed while a submission to the card's driver lasts (`LARP_SUBMIT_STALL_FEED=1`, off by
//! default).
//!
//! On a card whose memory is full, Windows' video memory manager pages inside `ExecuteCommandLists`: the call
//! (`asyncres::execute`, where every host submission goes through) takes seconds with no call of ours slow and no
//! fence wait to feed the watchdog for ([`crate::pipeline::card_wait_feeds`] covers the waits). From two seconds
//! into such a call until two minutes the watchdog is fed; past two minutes it is not, so a call that never
//! returns still ends the run as before. It can hide a real hang for up to those two minutes: a device removed
//! ends the run at Windows' own timeout either way. Port of the idea of recompdev/tequila dd79d7b11f and
//! 67fc363281 (LMB v0.6.3's submission stall lease), GPL-3.0; not its trim of spare card memory.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The call has run this long before the feed starts.
const FEED_AFTER: Duration = Duration::from_secs(2);
/// And this long at most.
const FEED_MOST: Duration = Duration::from_secs(120);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SUBMIT_STALL_FEED").is_ok_and(|v| v.trim() == "1"))
}

/// Submissions under way, and the milliseconds since [`epoch`] at which the count last left 0.
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static SINCE_MS: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Whether the watchdog is fed for `active` submissions of which the oldest has run `elapsed`.
fn fed(active: u64, elapsed: Duration) -> bool {
    active > 0 && (FEED_AFTER..FEED_MOST).contains(&elapsed)
}

/// A submission under way; ends with the guard.
pub(crate) struct Submitting(bool);

impl Drop for Submitting {
    fn drop(&mut self) {
        if self.0 {
            ACTIVE.fetch_sub(1, Relaxed);
        }
    }
}

/// Marks a submission to the driver as begun (nothing without the switch).
pub(crate) fn enter() -> Submitting {
    if !on() {
        return Submitting(false);
    }
    static WATCHER: std::sync::Once = std::sync::Once::new();
    WATCHER.call_once(|| {
        let _ = std::thread::Builder::new().name("larp submit feed".into()).spawn(watch);
    });
    if ACTIVE.fetch_add(1, Relaxed) == 0 {
        SINCE_MS.store(epoch().elapsed().as_millis() as u64, Relaxed);
    }
    Submitting(true)
}

fn watch() {
    let mut feed: Option<crate::pipeline::CardWaitFeed> = None;
    let mut told = false;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let active = ACTIVE.load(Relaxed);
        let since = Duration::from_millis(SINCE_MS.load(Relaxed));
        let elapsed = epoch().elapsed().saturating_sub(since);
        if fed(active, elapsed) {
            if feed.is_none() {
                feed = crate::pipeline::card_wait_feeds();
                if feed.is_some() && !told {
                    told = true;
                    tracing::warn!(
                        "submit: a submission to the card's driver has run over {} s; the title's watchdog is fed while it lasts, \
                         up to {} s (LARP_SUBMIT_STALL_FEED=1)",
                        FEED_AFTER.as_secs(),
                        FEED_MOST.as_secs()
                    );
                }
            }
        } else {
            feed = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_watchdog_is_fed_from_two_seconds_to_two_minutes_of_a_submission() {
        let s = Duration::from_secs;
        assert!(!fed(0, s(10)));
        assert!(!fed(1, s(1)));
        assert!(fed(1, s(2)));
        assert!(fed(3, s(119)));
        assert!(!fed(1, s(120)));
    }

    #[test]
    fn nothing_is_counted_without_the_switch() {
        if !on() {
            let _s = enter();
            assert_eq!(ACTIVE.load(Relaxed), 0);
        }
    }
}
