// SPDX-License-Identifier: GPL-3.0-or-later
//! Caches let go before the streamed textures' levels drop, on a card of
//! 12 or 16 GB (`LARP_SPILL_TRIM=1`; off by default).
//!
//! Ported from larp-more-better `crates/larp-gpu/src/cardmem.rs` (v0.5.1,
//! source 09feacd; its "WDDM spill guard", GPL-3.0-or-later): the count of
//! looks over the budget, the one warning, the trim with its cooldown, and
//! the test of them.
//!
//! `crate::cardmem` `pressure` takes a level off every streamed texture
//! once the card stayed over its budget for 4 s, and the level stays down
//! to the end of the run. Until then nothing of the layer's own gives way
//! on a card over [`crate::cardmem::SMALL_CARD`]: the placed buffers keep
//! an empty heap of 128 MB as a spare (`crate::heaps` `put_back`), and the
//! streamed textures' allocator keeps an empty heap a pool where it does
//! not see the budget passed (a budget named at the launch, or
//! `LARP_EMULATE_CARD_MB`). A card over by less than that loses detail it
//! had the room for.
//!
//! With the switch, a card whose budget is in the window and whose use
//! stayed over it for [`SUSTAINED_LOOKS`] looks (a fraction of a second,
//! against the level step's 4 s):
//! - says so once;
//! - lets the empty heaps of placed buffers go ([`TRIM_COOLDOWN_LOOKS`]
//!   looks between two trims);
//! - has the allocator keep no empty heap while the use stays over.
//!
//! Nothing the title asked for is touched, no level and no setting: the
//! picture is the same, and the level step still comes if the use stays
//! over.
//!
//! Apart from the source: the window is read from the system's budget, not
//! the card's size (this tree asks no size, and the emulated card then
//! counts); "over" is over the budget `pressure` steps by, which is the
//! system's unless the launch named a lower one; the source's trims of RT
//! spare slabs and of a card pool have no counterpart here, and the kept
//! textures are trimmed at every submission already (`crate::mips`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use crate::cardmem::Figures;

/// The window of budgets the guard runs in: from
/// [`crate::cardmem::SMALL_CARD`] (under it the small card's own steps and
/// give-back mode run) to 17 GiB (a 24 GB card has the room).
const WINDOW_LEAST: u64 = crate::cardmem::SMALL_CARD;
const WINDOW_MOST: u64 = 17 << 30;
/// Looks over the budget before the warning and the first trim.
const SUSTAINED_LOOKS: u32 = 12;
/// Looks between two trims while the use stays over.
const TRIM_COOLDOWN_LOOKS: u32 = 30;

const fn eligible(system: u64) -> bool {
    system >= WINDOW_LEAST && system <= WINDOW_MOST
}

/// What a look asks for.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Action {
    warn: bool,
    trim: bool,
    sustained: u32,
}

struct Guard {
    over_streak: u32,
    cooldown: u32,
    warned: bool,
}

impl Guard {
    const fn new() -> Self {
        Self { over_streak: 0, cooldown: 0, warned: false }
    }

    fn observe(&mut self, figures: Figures) -> Action {
        if !eligible(figures.system) {
            self.over_streak = 0;
            return Action::default();
        }
        if figures.budget > 0 && figures.used > figures.budget {
            self.over_streak = self.over_streak.saturating_add(1);
            if self.over_streak >= SUSTAINED_LOOKS {
                let warn = !self.warned;
                self.warned = true;
                let trim = self.cooldown == 0;
                if trim {
                    self.cooldown = TRIM_COOLDOWN_LOOKS;
                } else {
                    self.cooldown -= 1;
                }
                return Action { warn, trim, sustained: self.over_streak };
            }
        } else {
            self.over_streak = 0;
            self.cooldown = self.cooldown.saturating_sub(1);
        }
        Action { warn: false, trim: false, sustained: self.over_streak }
    }
}

/// What the allocator's "keep no empty heap" is set to, if it changes:
/// held while the use stayed over (`sustained`), and left alone while
/// give-back mode owns it (`mode`). `held`: whether this module set it.
fn allocator_hold(held: &mut bool, sustained: u32, mode: bool) -> Option<bool> {
    if mode {
        *held = false;
        return None;
    }
    let hold = sustained >= SUSTAINED_LOOKS;
    (std::mem::replace(held, hold) != hold).then_some(hold)
}

/// `LARP_SPILL_TRIM` as set: on with `1` only.
fn on_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

fn on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let on = on_from(std::env::var("LARP_SPILL_TRIM").ok().as_deref());
        if on {
            tracing::info!(
                "card memory: spill trim on (LARP_SPILL_TRIM=1): on a card with a budget of {} to {} MB, over it for {} \
                 looks, the empty heaps of placed buffers and of streamed textures are let go before a texture level is",
                WINDOW_LEAST >> 20,
                WINDOW_MOST >> 20,
                SUSTAINED_LOOKS
            );
        }
        on
    });
    *ON
}

static GUARD: Mutex<Guard> = Mutex::new(Guard::new());
static HELD: AtomicBool = AtomicBool::new(false);
/// Trims made and the bytes of placed-buffer heaps they let go.
static TRIMS: AtomicU64 = AtomicU64::new(0);
static TRIMMED: AtomicU64 = AtomicU64::new(0);

/// Each look at the card (`crate::cardmem` `look`, before `pressure`).
/// `mode`: give-back mode or a frame reset's window runs, and the allocator's switch is its own.
pub(crate) fn look(f: Figures, mode: bool) {
    if !on() {
        return;
    }
    let action = GUARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).observe(f);
    if action.warn {
        tracing::warn!(
            used_mb = f.used >> 20,
            budget_mb = f.budget >> 20,
            "card memory: over the budget for {} looks (LARP_SPILL_TRIM): the layer's empty heaps go first; a texture \
             level follows if the use stays over (said once; lower ray tracing or streaming settings if it does)",
            action.sustained
        );
    }
    let mut held = HELD.load(Relaxed);
    if let Some(hold) = allocator_hold(&mut held, action.sustained, mode) {
        crate::texheap::give_back(hold);
    }
    HELD.store(held, Relaxed);
    if action.trim {
        let bytes = crate::heaps::let_go_card_spares();
        let trims = TRIMS.fetch_add(1, Relaxed) + 1;
        let all = TRIMMED.fetch_add(bytes, Relaxed) + bytes;
        if bytes > 0 || trims == 1 {
            tracing::info!(
                "card memory: spill trim {trims}: {} MB of empty placed-buffer heaps let go ({} MB in all); local {} MB \
                 of a budget of {} MB",
                bytes >> 20,
                all >> 20,
                f.used >> 20,
                f.budget >> 20
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn figures(system: u64, budget: u64, used: u64) -> Figures {
        Figures { budget, system, used, shared: 0 }
    }

    /// The source's test (`wddm_spill_guard_skips_low_end_and_24g_plus_and_trims_sustained_16g_spill`),
    /// with the window read from the budget.
    #[test]
    fn skips_small_and_large_cards_and_trims_a_sustained_spill() {
        assert!(!eligible(8 << 30));
        assert!(!eligible((9 << 30) + (512 << 20)));
        assert!(eligible(10514 << 20)); // a tester's 12 GB card's budget
        assert!(eligible(12 << 30));
        assert!(eligible(16 << 30));
        assert!(!eligible(22 << 30));
        assert!(!eligible(32 << 30));

        for system in [8u64 << 30, 32 << 30] {
            let mut guard = Guard::new();
            for _ in 0..(SUSTAINED_LOOKS + TRIM_COOLDOWN_LOOKS + 5) {
                assert_eq!(guard.observe(figures(system, system, system + (1 << 30))), Action::default());
            }
        }

        let card = 15 << 30;
        let over = figures(card, card, card + (512 << 20));
        let under = figures(card, card, card - (1 << 30));
        let mut guard = Guard::new();
        // A short time over does nothing, and a look under starts the count again.
        for i in 1..SUSTAINED_LOOKS {
            assert_eq!(guard.observe(over), Action { warn: false, trim: false, sustained: i });
        }
        assert_eq!(guard.observe(under), Action { warn: false, trim: false, sustained: 0 });
        // A sustained one warns once and trims, then waits the cooldown.
        for i in 1..=SUSTAINED_LOOKS {
            let a = guard.observe(over);
            if i < SUSTAINED_LOOKS {
                assert!(!a.warn && !a.trim);
            } else {
                assert!(a.warn && a.trim && a.sustained == SUSTAINED_LOOKS);
            }
        }
        for _ in 0..TRIM_COOLDOWN_LOOKS {
            let a = guard.observe(over);
            assert!(!a.warn && !a.trim);
        }
        let a = guard.observe(over);
        assert!(!a.warn && a.trim);
    }

    /// The first trim comes well inside the 4 s the level step waits, at
    /// any frame rate a game runs at: the caches go first.
    #[test]
    fn the_trim_comes_before_the_level_step() {
        let card = 10514 << 20;
        let over = figures(card, card, card + (100 << 20));
        let mut guard = Guard::new();
        let first = (1..).find(|_| guard.observe(over).trim).unwrap();
        assert_eq!(first, SUSTAINED_LOOKS);
        // 4 s at 10 frames a second is 40 looks.
        assert!(first < 40);
    }

    /// "Over" is over the budget the level step goes by: a budget named at
    /// the launch under the system's counts.
    #[test]
    fn a_launch_budget_under_the_systems_counts() {
        let system = 15 << 30;
        let asked = 12 << 30;
        let f = figures(system, asked, asked + (64 << 20));
        let mut guard = Guard::new();
        assert!((0..SUSTAINED_LOOKS).any(|_| guard.observe(f).trim));
    }

    /// The allocator's switch is set once when the use stayed over, cleared
    /// once when it is under, and never touched while give-back mode runs.
    #[test]
    fn the_allocator_switch_follows_the_spill_and_leaves_give_back_mode_alone() {
        let mut held = false;
        assert_eq!(allocator_hold(&mut held, SUSTAINED_LOOKS - 1, false), None);
        assert_eq!(allocator_hold(&mut held, SUSTAINED_LOOKS, false), Some(true));
        assert_eq!(allocator_hold(&mut held, SUSTAINED_LOOKS + 1, false), None);
        assert_eq!(allocator_hold(&mut held, 0, false), Some(false));
        assert_eq!(allocator_hold(&mut held, 0, false), None);
        // Give-back mode: no call, and none to undo after.
        assert_eq!(allocator_hold(&mut held, SUSTAINED_LOOKS, false), Some(true));
        assert_eq!(allocator_hold(&mut held, SUSTAINED_LOOKS, true), None);
        assert!(!held);
        assert_eq!(allocator_hold(&mut held, 0, true), None);
        assert_eq!(allocator_hold(&mut held, 0, false), None);
    }

    /// Off unless asked for: the layer as it was.
    #[test]
    fn off_by_default() {
        assert!(!on_from(None));
        assert!(!on_from(Some("0")));
        assert!(!on_from(Some("")));
        assert!(on_from(Some("1")));
        assert!(on_from(Some(" 1 ")));
    }
}
