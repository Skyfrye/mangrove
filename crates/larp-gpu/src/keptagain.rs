// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from larp-more-better crates/larp-gpu/src/keptagain.rs (v0.5.1,
// engine commit 09feacd), which credits the rule to the AMER project.
//! A kept texture asked for again soon after its drop is protected
//! (`LARP_KEPT_AGAIN=1`; off by default: as before).
//!
//! The kept textures (`crate::mips`, "Kept textures") leave least recently
//! kept first. On a card under `crate::cardmem::SMALL_CARD` the store is
//! small and a drive through the city asks for more names than it holds: a
//! texture is dropped, asked for a few seconds later, read and made again,
//! and shown coarse meanwhile. With this on, a name whose change found no
//! texture and read, within [`AGAIN_MS`] of the name's drop, is protected
//! once it is kept again: when it comes up to be dropped it is kept as if
//! new and the next one goes. It stays protected while it is found at least
//! every [`PROTECT_MS`]. At most [`PROTECTED_SHARE`] of the kept textures
//! are protected, so the store still turns over, and the store's limits are
//! held as before: only which texture goes changes.
//!
//! Changes from the source: off unless asked for (there: on for every card
//! under 10 GB); the small card is `crate::cardmem::small_now`, so
//! `LARP_EMULATE_CARD_MB` counts; only a miss that reads earns protection
//! (a change that only lets levels go is made by copies on the card and
//! shows nothing late, `crate::mips::Store::find`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A texture's name in the store: path, index, first level.
pub(crate) type Key = (u32, u32, u32);

/// Asked for again within this of its drop: protected.
const AGAIN_MS: u64 = 60_000;
/// Not found for this long: no longer protected.
const PROTECT_MS: u64 = 300_000;
/// The most of the kept textures that are protected (3 of 4).
pub(crate) const PROTECTED_SHARE: (usize, usize) = (3, 4);
/// The most names remembered as dropped.
const MOST_NAMES: usize = 65_536;

/// `LARP_KEPT_AGAIN=1`, read once.
fn asked_for() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = wanted(std::env::var("LARP_KEPT_AGAIN").ok().as_deref());
        if on {
            tracing::info!(
                "LARP_KEPT_AGAIN=1: on a card under {} MB a kept texture asked for again within {} s of its drop is \
                 protected while it is used at least every {} s (at most {} of {} of the kept textures): when it comes \
                 up to be dropped it is kept as if new and the next one goes",
                crate::cardmem::SMALL_CARD >> 20,
                AGAIN_MS / 1000,
                PROTECT_MS / 1000,
                PROTECTED_SHARE.0,
                PROTECTED_SHARE.1
            );
        }
        on
    })
}

/// Whether the rule holds now: asked for, and the card a small one at the
/// last look at the system.
pub(crate) fn on() -> bool {
    asked_for() && crate::cardmem::small_now()
}

fn wanted(var: Option<&str>) -> bool {
    var.is_some_and(|v| v.trim() == "1")
}

/// The names dropped lately and the protected ones, each with a time in ms.
#[derive(Default)]
pub(crate) struct Guard {
    dropped: HashMap<Key, u64>,
    /// By name, when last asked for or found.
    protected: HashMap<Key, u64>,
    forced: Option<bool>,
}

impl Guard {
    #[cfg(test)]
    pub(crate) fn forced(on: bool) -> Self {
        Self { forced: Some(on), ..Self::default() }
    }

    pub(crate) fn active(&self) -> bool {
        self.forced.unwrap_or_else(on)
    }

    /// No more than `limit` protected: the least recently used go first.
    pub(crate) fn hold_to(&mut self, limit: usize) {
        if self.protected.len() <= limit {
            return;
        }
        let mut by_use: Vec<(u64, Key)> = self.protected.iter().map(|(&name, &last)| (last, name)).collect();
        by_use.sort_unstable();
        let over = by_use.len() - limit;
        for (_, name) in by_use.into_iter().take(over) {
            self.protected.remove(&name);
        }
    }

    /// `name` left the kept textures at `now`: remembered, not protected.
    pub(crate) fn dropped(&mut self, name: Key, now: u64) {
        add(DROPS, 1);
        self.protected.remove(&name);
        if self.dropped.len() >= MOST_NAMES {
            prune(&mut self.dropped, |&at| at);
        }
        self.dropped.insert(name, now);
    }

    /// A change of `name` found no texture at `now` and reads: protected if
    /// its drop was within [`AGAIN_MS`] and fewer than `limit` are.
    pub(crate) fn asked(&mut self, name: Key, now: u64, limit: usize) {
        let Some(at) = self.dropped.remove(&name) else { return };
        add(AGAIN, 1);
        if now.saturating_sub(at) > AGAIN_MS {
            return;
        }
        add(AGAIN_SOON, 1);
        if self.protected.len() >= limit {
            self.protected.retain(|_, &mut last| now.saturating_sub(last) <= PROTECT_MS);
        }
        if self.protected.len() < limit.min(MOST_NAMES) {
            self.protected.insert(name, now);
        }
    }

    /// A change of `name` found no texture and does not read: its drop is
    /// forgotten (the texture is made again by copies on the card).
    pub(crate) fn forget(&mut self, name: Key) {
        self.dropped.remove(&name);
    }

    /// `name`'s texture was found at `now`.
    pub(crate) fn found(&mut self, name: Key, now: u64) {
        if let Some(last) = self.protected.get_mut(&name) {
            *last = now;
        }
    }

    /// Whether `name`'s kept texture of `bytes`, up to be dropped at `now`,
    /// stays (counted).
    pub(crate) fn pass_over(&mut self, name: Key, bytes: u64, now: u64) -> bool {
        let Some(&last) = self.protected.get(&name) else { return false };
        if now.saturating_sub(last) > PROTECT_MS {
            self.protected.remove(&name);
            return false;
        }
        add(CHANCES, 1);
        add(CHANCE_BYTES, bytes);
        true
    }

    pub(crate) fn holding(&self) -> usize {
        self.protected.len()
    }
}

/// The most protected of `kept` kept textures.
pub(crate) fn limit(kept: usize) -> usize {
    kept * PROTECTED_SHARE.0 / PROTECTED_SHARE.1
}

/// The newer half of `map` stays.
fn prune<V>(map: &mut HashMap<Key, V>, at: impl Fn(&V) -> u64) {
    let mut times: Vec<u64> = map.values().map(&at).collect();
    let mid = times.len() / 2;
    let (_, &mut cut, _) = times.select_nth_unstable(mid);
    let before = map.len();
    map.retain(|_, v| at(v) >= cut);
    if map.len() == before {
        map.clear();
    }
}

const DROPS: usize = 0;
const AGAIN: usize = 1;
const AGAIN_SOON: usize = 2;
const CHANCES: usize = 3;
const CHANCE_BYTES: usize = 4;
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// The textures protected at the store's last look.
pub(crate) static HOLDING: AtomicU64 = AtomicU64::new(0);

fn add(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Relaxed);
}

/// The counts' line, every 30 s while on and once a texture was dropped.
pub(crate) fn second() {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    static WAS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    if !on() {
        return;
    }
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let t = last.get_or_insert_with(std::time::Instant::now);
        if t.elapsed() < std::time::Duration::from_secs(30) {
            return;
        }
        *t = std::time::Instant::now();
    }
    let c: [u64; 5] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let d: [u64; 5] = std::array::from_fn(|i| c[i] - WAS[i].swap(c[i], Relaxed));
    if c[DROPS] == 0 {
        return;
    }
    tracing::info!("{}", line(&c, &d, HOLDING.load(Relaxed)));
}

fn per_1000(n: u64, of: u64) -> f64 {
    n as f64 * 1000.0 / of.max(1) as f64
}

fn line(c: &[u64; 5], d: &[u64; 5], holding: u64) -> String {
    format!(
        "kept textures asked again (LARP_KEPT_AGAIN=1): the last 30 s: drops {}, asked again {} ({:.1} per 1000 drops; \
         within {} s {}), drops passed over (protected) {} ({} MB kept); the run: drops {}, asked again {} ({:.1} per \
         1000), passed over {} ({} MB); textures protected now {holding}",
        d[DROPS],
        d[AGAIN],
        per_1000(d[AGAIN], d[DROPS]),
        AGAIN_MS / 1000,
        d[AGAIN_SOON],
        d[CHANCES],
        d[CHANCE_BYTES] >> 20,
        c[DROPS],
        c[AGAIN],
        per_1000(c[AGAIN], c[DROPS]),
        c[CHANCES],
        c[CHANCE_BYTES] >> 20,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Key = (1, 2, 0);
    const B: Key = (3, 4, 1);

    #[test]
    fn a_texture_asked_again_soon_is_protected_while_used() {
        let mut g = Guard::default();
        g.dropped(A, 1_000);
        g.asked(A, 5_000, 10);
        assert_eq!(g.holding(), 1);
        assert!(g.pass_over(A, 1 << 20, 6_000));
        assert!(g.pass_over(A, 1 << 20, 7_000), "protected, not a one-time chance");
        g.found(A, 100_000);
        assert!(g.pass_over(A, 0, 100_000 + PROTECT_MS));
        assert!(!g.pass_over(A, 0, 100_001 + PROTECT_MS));
        assert_eq!(g.holding(), 0);
    }

    #[test]
    fn a_late_re_ask_or_one_never_dropped_earns_nothing() {
        let mut g = Guard::default();
        g.dropped(A, 0);
        g.asked(A, AGAIN_MS + 1, 10);
        assert!(!g.pass_over(A, 0, AGAIN_MS + 2));
        g.asked(B, 10, 10);
        assert!(!g.pass_over(B, 0, 11));
    }

    #[test]
    fn a_forgotten_drop_earns_nothing() {
        let mut g = Guard::default();
        g.dropped(A, 0);
        g.forget(A);
        g.asked(A, 10, 10);
        assert_eq!(g.holding(), 0);
    }

    #[test]
    fn the_protected_names_are_bounded_and_a_drop_ends_protection() {
        let mut g = Guard::default();
        for i in 0..5u32 {
            g.dropped((i, 0, 0), 0);
            g.asked((i, 0, 0), 10, 3);
        }
        assert_eq!(g.holding(), 3);
        assert!(!g.pass_over((4, 0, 0), 0, 20), "past the limit: not protected");
        g.dropped((0, 0, 0), 30);
        assert_eq!(g.holding(), 2);
        assert_eq!(limit(4), 3);
        assert_eq!(limit(1), 0);
    }

    #[test]
    fn a_cycle_larger_than_the_cache_keeps_its_protected_part() {
        fn run(protect: bool) -> (u64, u64) {
            let mut g = Guard::default();
            let mut kept: std::collections::VecDeque<Key> = std::collections::VecDeque::new();
            let (mut misses, mut asks) = (0u64, 0u64);
            let mut now = 0;
            for _round in 0..50 {
                for i in 0..6u32 {
                    now += 100;
                    let k = (i, 0, 0);
                    asks += 1;
                    if let Some(p) = kept.iter().position(|&x| x == k) {
                        kept.remove(p);
                        g.found(k, now);
                    } else {
                        misses += 1;
                        g.asked(k, now, limit(4));
                    }
                    kept.push_back(k);
                    let mut passes = 0;
                    while kept.len() > 4 {
                        let oldest = kept.pop_front().unwrap();
                        if protect && passes < kept.len() + 1 && g.pass_over(oldest, 0, now) {
                            kept.push_back(oldest);
                            passes += 1;
                            continue;
                        }
                        g.dropped(oldest, now);
                    }
                }
            }
            (misses, asks)
        }
        let (lru, asks) = run(false);
        let (guarded, _) = run(true);
        assert_eq!(lru, asks, "oldest first misses every ask of a cycle past the cache");
        assert!(guarded * 10 < lru * 6, "protection keeps part of the cycle: {guarded} of {asks} missed");
    }

    #[test]
    fn only_one_turns_it_on() {
        assert!(!wanted(None));
        assert!(!wanted(Some("")));
        assert!(!wanted(Some("0")));
        assert!(!wanted(Some("on")));
        assert!(wanted(Some("1")));
        assert!(wanted(Some(" 1 ")));
    }

    #[test]
    fn protections_past_the_share_of_a_shrunk_store_go_least_recently_used_first() {
        let mut g = Guard::forced(true);
        for i in 0..6u32 {
            g.dropped((i, 0, 0), 0);
            g.asked((i, 0, 0), 10 + u64::from(i), limit(8));
        }
        assert_eq!(g.holding(), 6);
        g.found((0, 0, 0), 100);
        g.hold_to(limit(4));
        assert_eq!(g.holding(), 3);
        assert!(g.pass_over((0, 0, 0), 0, 101), "the one found last stays");
        assert!(g.pass_over((5, 0, 0), 0, 101));
        assert!(g.pass_over((4, 0, 0), 0, 101));
        assert!(!g.pass_over((1, 0, 0), 0, 101));
        g.hold_to(limit(1));
        assert_eq!(g.holding(), 0);
        assert!(Guard::forced(true).active());
        assert!(!Guard::forced(false).active());
    }

    #[test]
    fn the_table_is_pruned_to_its_newer_half() {
        let mut m: HashMap<Key, u64> = (0..10u32).map(|i| ((i, 0, 0), u64::from(i))).collect();
        prune(&mut m, |&at| at);
        assert_eq!(m.len(), 5);
        assert!(m.values().all(|&at| at > 4));
    }

    #[test]
    fn the_line_gives_the_rate_per_1000_drops() {
        let c = [1000, 300, 250, 40, 80 << 20];
        let l = line(&c, &c, 12);
        assert!(l.contains("drops 1000, asked again 300 (300.0 per 1000 drops; within 60 s 250)"), "{l}");
        assert!(l.contains("drops passed over (protected) 40 (80 MB kept)"), "{l}");
        assert!(l.ends_with("textures protected now 12"), "{l}");
    }
}
