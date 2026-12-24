//! How often a menu's own thread looks at the pads and the keys (`LARP_MENU_REST=1`; off by
//! default). The money and protagonist menus each ask XInput about its four slots and look at
//! their keys sixty times a second, open or not. A slot with no pad is slow to ask about (it goes to
//! the driver each time), so with the switch it is asked once a second, and while the menu is
//! closed its thread looks half as often.

use std::time::{Duration, Instant};

/// The slots XInput has.
pub const PADS: usize = 4;
/// How long a slot found without a pad is left alone.
pub const EMPTY_RECHECK: Duration = Duration::from_secs(1);
/// Between two looks, in milliseconds: of a menu that is open (as before), and of a closed one.
const OPEN_MS: u32 = 16;
const CLOSED_MS: u32 = 33;

pub struct MenuPoll {
    rests: bool,
    /// Per slot: when it was last found without a pad.
    empty: [Option<Instant>; PADS],
}

impl MenuPoll {
    /// As `LARP_MENU_REST` says.
    #[must_use]
    pub fn from_env() -> Self {
        let on = std::env::var("LARP_MENU_REST").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
        Self::new(on)
    }

    #[must_use]
    pub fn new(rests: bool) -> Self {
        MenuPoll { rests, empty: [None; PADS] }
    }

    /// The buttons of the first pad that answers `ask` (none: 0), at `now`.
    pub fn buttons(&mut self, now: Instant, mut ask: impl FnMut(u32) -> Option<u16>) -> u16 {
        for (slot, empty) in (0u32..).zip(&mut self.empty) {
            if self.rests && empty.is_some_and(|at| now.duration_since(at) < EMPTY_RECHECK) {
                continue;
            }
            if let Some(buttons) = ask(slot) {
                *empty = None;
                return buttons;
            }
            *empty = Some(now);
        }
        0
    }

    /// The milliseconds to the next look, with the menu `open` or not.
    #[must_use]
    pub fn wait_ms(&self, open: bool) -> u32 {
        if self.rests && !open { CLOSED_MS } else { OPEN_MS }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The buttons given, and the slots asked for them.
    fn look(poll: &mut MenuPoll, now: Instant, pads: [Option<u16>; PADS]) -> (u16, Vec<u32>) {
        let mut asked = Vec::new();
        let buttons = poll.buttons(now, |slot| {
            asked.push(slot);
            pads[slot as usize]
        });
        (buttons, asked)
    }

    #[test]
    fn off_every_slot_is_asked_at_every_look() {
        let (mut poll, start) = (MenuPoll::new(false), Instant::now());
        for _ in 0..3 {
            assert_eq!(look(&mut poll, start, [None; 4]), (0, vec![0, 1, 2, 3]));
            assert_eq!(look(&mut poll, start, [None, Some(5), Some(6), None]), (5, vec![0, 1]));
        }
        assert_eq!((poll.wait_ms(true), poll.wait_ms(false)), (16, 16));
    }

    #[test]
    fn on_an_empty_slot_is_left_for_a_second_and_a_pad_is_asked_at_every_look() {
        let (mut poll, start) = (MenuPoll::new(true), Instant::now());
        let ms = |n| start + Duration::from_millis(n);
        assert_eq!(look(&mut poll, ms(0), [None, Some(1), None, None]), (1, vec![0, 1]));
        assert_eq!(look(&mut poll, ms(33), [None, Some(2), None, None]), (2, vec![1]));
        // Pulled out: the slots not known empty are asked, then none until a second has passed.
        assert_eq!(look(&mut poll, ms(66), [None; 4]), (0, vec![1, 2, 3]));
        assert_eq!(look(&mut poll, ms(99), [Some(9); 4]), (0, vec![]));
        // Plugged in again: seen within a second of the slot's last ask.
        assert_eq!(look(&mut poll, ms(1000), [None, Some(3), None, None]), (0, vec![0]));
        assert_eq!(look(&mut poll, ms(1066), [None, Some(3), None, None]), (3, vec![1]));
        assert_eq!((poll.wait_ms(true), poll.wait_ms(false)), (16, 33));
    }

    /// Off and on give the same buttons where the pads stay as they are.
    #[test]
    fn the_buttons_are_the_same_while_no_pad_comes_or_goes() {
        let start = Instant::now();
        for present in 0..16u32 {
            let pads = std::array::from_fn(|slot| (present >> slot & 1 != 0).then_some(slot as u16 + 1));
            let (mut off, mut on) = (MenuPoll::new(false), MenuPoll::new(true));
            for n in 0..200 {
                let now = start + Duration::from_millis(16 * n);
                assert_eq!(look(&mut off, now, pads).0, look(&mut on, now, pads).0, "pads {present:04b}, look {n}");
            }
        }
    }
}
