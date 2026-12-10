//! Presses from the mouse and keyboard held until the title has read them.
//!
//! The title takes the pad's current reading once per input update (once a
//! frame) and walks no pad history, while the poll thread makes a reading
//! each millisecond. A click or a key tap shorter than a frame (a mouse click
//! is 30 to 90 ms; a frame at 10 to 30 fps is 33 to 100 ms) could start and
//! end between two of the title's reads, and the title never saw it: a shot
//! of a pistol or a rifle's burst did nothing, more often the lower the frame
//! rate. A wheel notch's short press and its gap could be missed the same way.
//!
//! Each button and trigger the mouse and keyboard press goes through a queue
//! of its edges here: a change is handed on only once the title has read a
//! reading with the one before (or after [`MAX_WAIT`], when the title reads
//! no pad). So every press reaches the title for at least one of its reads,
//! every release too (two quick clicks are two shots, not one long one), in
//! order. A held button is not delayed at all; a release waits at most for
//! the title's next read.
//!
//! A pad in the player's hands is not latched (its own presses last
//! frames); only the mouse-and-keyboard part of the joined pad is.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The triggers as bits above the buttons' (the pad's buttons use the low 14).
pub(super) const LT_BIT: u32 = 1 << 30;
pub(super) const RT_BIT: u32 = 1 << 31;
/// A trigger past this is pressed.
const TRIGGER_DOWN: f32 = 0.5;
/// An edge waits at most this long for the title to read the one before.
pub(super) const MAX_WAIT: Duration = Duration::from_millis(250);
/// Edges waiting per bit, at most (four clicks); more fold into the last.
const QUEUE: usize = 8;

#[derive(Default)]
struct Bit {
    /// As the keys and mouse hold it now.
    raw: bool,
    /// As the title is given it.
    shown: bool,
    /// Edges not yet given, oldest first.
    queue: VecDeque<bool>,
    /// The reading `shown` first went out in (0: not yet stamped).
    sequence: u64,
    /// When `shown` last changed (`None`: never).
    at: Option<Instant>,
}

impl Bit {
    fn settled(&self, seen: u64, now: Instant) -> bool {
        match self.at {
            None => true,
            Some(at) => (self.sequence != 0 && seen >= self.sequence) || now.saturating_duration_since(at) >= MAX_WAIT,
        }
    }
}

/// The edges of each bit of a digital word (buttons, then [`LT_BIT`] and
/// [`RT_BIT`]), each given until the title has read it.
pub(super) struct Latch {
    bits: [Bit; 32],
    /// Presses that would have been missed (a press and its release both
    /// before the title's next read): counted for the log.
    pub(super) saved: u64,
}

impl Default for Latch {
    fn default() -> Self {
        Self { bits: std::array::from_fn(|_| Bit::default()), saved: 0 }
    }
}

/// The digital word of `buttons` and the two triggers.
pub(super) fn word(buttons: u32, left_trigger: f32, right_trigger: f32) -> u32 {
    (buttons & !(LT_BIT | RT_BIT))
        | if left_trigger > TRIGGER_DOWN { LT_BIT } else { 0 }
        | if right_trigger > TRIGGER_DOWN { RT_BIT } else { 0 }
}

/// A trigger's value with its latched bit: pressed, at least full; let go, at
/// rest (a value under the press line is kept as it is).
pub(super) fn trigger(value: f32, latched: bool) -> f32 {
    match (latched, value > TRIGGER_DOWN) {
        (true, true) | (false, false) => value,
        (true, false) => 1.0,
        (false, true) => 0.0,
    }
}

impl Latch {
    /// One poll: `raw` the word the keys and mouse make now, `seen` the
    /// newest pad reading the title has taken as current. Returns the word to
    /// give the title.
    pub(super) fn step(&mut self, raw: u32, seen: u64, now: Instant) -> u32 {
        let mut out = 0;
        for (i, b) in self.bits.iter_mut().enumerate() {
            let r = raw & (1 << i) != 0;
            if r != b.raw {
                // A release while its press waits or is not yet read: a press the
                // title would have missed.
                if !r && (!b.queue.is_empty() || !b.settled(seen, now)) {
                    self.saved += 1;
                }
                b.raw = r;
                if b.queue.len() < QUEUE {
                    b.queue.push_back(r);
                } else {
                    // Full: the newest edge pair folds away (its last edge
                    // was the other way), the queue still ends where the key is.
                    b.queue.pop_back();
                }
            }
            if !b.queue.is_empty() && b.settled(seen, now) {
                let next = b.queue.pop_front().unwrap_or(b.raw);
                if next != b.shown {
                    b.shown = next;
                    b.sequence = 0;
                    b.at = Some(now);
                }
            }
            if b.shown {
                out |= 1 << i;
            }
        }
        out
    }

    /// The reading this poll's word went out in (its sequence): edges given
    /// this poll count as read once the title reads this or a newer one.
    pub(super) fn stamp(&mut self, sequence: u64) {
        for b in &mut self.bits {
            if b.at.is_some() && b.sequence == 0 {
                b.sequence = sequence;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = 0x4;

    /// A poll at `ms` with `raw`, the title having read up to `seen`; the
    /// reading made is stamped with `seq`.
    fn poll(l: &mut Latch, t0: Instant, ms: u64, raw: u32, seen: u64, seq: u64) -> u32 {
        let out = l.step(raw, seen, t0 + Duration::from_millis(ms));
        l.stamp(seq);
        out
    }

    #[test]
    fn a_click_between_two_reads_of_the_title_still_reaches_it() {
        let t0 = Instant::now();
        let mut l = Latch::default();
        // The title read reading 1 at 0 ms; the click is down 10 to 40 ms; its next read is at 66 ms.
        assert_eq!(poll(&mut l, t0, 0, 0, 1, 1), 0);
        assert_eq!(poll(&mut l, t0, 10, RT_BIT, 1, 2), RT_BIT, "pressed at once");
        assert_eq!(poll(&mut l, t0, 40, 0, 1, 2), RT_BIT, "let go before the title read it: still held");
        assert_eq!(poll(&mut l, t0, 50, 0, 1, 2), RT_BIT);
        // The title reads reading 2 (with the press): the release goes out.
        assert_eq!(poll(&mut l, t0, 67, 0, 2, 3), 0);
        assert_eq!(l.saved, 1);
    }

    #[test]
    fn a_held_button_is_given_at_once_and_let_go_after_its_read() {
        let t0 = Instant::now();
        let mut l = Latch::default();
        assert_eq!(poll(&mut l, t0, 0, RT_BIT | A, 0, 1), RT_BIT | A);
        assert_eq!(poll(&mut l, t0, 30, RT_BIT | A, 1, 1), RT_BIT | A);
        assert_eq!(poll(&mut l, t0, 200, A, 1, 2), A, "the title read the press long ago: let go now");
        assert_eq!(l.saved, 0);
    }

    #[test]
    fn two_quick_clicks_are_two_presses_to_the_title() {
        let t0 = Instant::now();
        let mut l = Latch::default();
        // Down, up, down, up all inside 30 ms; the title reads every 50 ms.
        let mut seen = 0;
        let mut shown = Vec::new();
        let raw_at = |ms: u64| match ms {
            0..=7 => RT_BIT,
            8..=15 => 0,
            16..=23 => RT_BIT,
            _ => 0,
        };
        let mut seq = 0;
        let mut last = u32::MAX;
        for ms in 0..400 {
            let out = l.step(raw_at(ms), seen, t0 + Duration::from_millis(ms));
            if out != last {
                seq += 1;
                last = out;
            }
            l.stamp(seq);
            if ms % 50 == 49 {
                seen = seq;
                shown.push(out);
            }
        }
        // What the title read at each of its reads: pressed, let go, pressed, let go.
        assert_eq!(&shown[..4], &[RT_BIT, 0, RT_BIT, 0]);
        assert!(shown[4..].iter().all(|w| *w == 0));
    }

    #[test]
    fn with_no_reads_an_edge_waits_at_most_max_wait() {
        let t0 = Instant::now();
        let mut l = Latch::default();
        assert_eq!(poll(&mut l, t0, 0, A, 0, 1), A);
        assert_eq!(poll(&mut l, t0, 5, 0, 0, 1), A);
        assert_eq!(poll(&mut l, t0, 249, 0, 0, 1), A);
        assert_eq!(poll(&mut l, t0, 250, 0, 0, 2), 0, "no read in 250 ms: let go anyway");
    }

    #[test]
    fn many_edges_fold_and_end_where_the_key_is() {
        let t0 = Instant::now();
        let mut l = Latch::default();
        for ms in 0..40u64 {
            l.step(if ms % 2 == 0 { A } else { 0 }, 0, t0 + Duration::from_millis(ms));
            l.stamp(1);
        }
        // The key is up (39 is odd); with the title reading again, the word ends up.
        let mut out = A;
        for ms in 40..3000u64 {
            out = l.step(0, ms, t0 + Duration::from_millis(ms));
            l.stamp(ms);
        }
        assert_eq!(out, 0);
    }

    #[test]
    fn triggers_ride_as_bits() {
        assert_eq!(word(A, 0.0, 1.0), A | RT_BIT);
        assert_eq!(word(0, 0.6, 0.4), LT_BIT);
        assert_eq!(trigger(0.0, true), 1.0);
        assert_eq!(trigger(1.0, false), 0.0);
        assert_eq!(trigger(0.3, false), 0.3);
        assert_eq!(trigger(0.8, true), 0.8);
    }
}
