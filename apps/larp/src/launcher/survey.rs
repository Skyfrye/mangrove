//! The small questionnaire shown when the game has ended and the launcher has control again: how it
//! played (1 to 5), the picture problems seen, whether it crashed or froze (filled in from how the
//! session ended), an optional note. The window (`Dialog.cs`) is a later page agent's port; this is the state and answers. The answers go to that session's line in the history (`history::set_survey`).

use std::collections::HashSet;

use crate::history::{PROBLEMS, Survey};

/// The window's size in logical pixels.
pub const WIDTH: f32 = 600.0;
pub const HEIGHT: f32 = 640.0;

/// What the questionnaire holds while it is open.
#[derive(Clone, Debug)]
pub struct State {
    pub rating: u8,
    pub problems: HashSet<String>,
    pub crashed: bool,
    pub note: String,
    /// "Don't ask again" ticked.
    pub never: bool,
}

impl State {
    /// `crashed`: the session ended in a crash, a lost device or was cut off, so "yes" is pre-filled.
    pub fn new(crashed: bool) -> State {
        State { rating: 0, problems: HashSet::new(), crashed, note: String::new(), never: false }
    }

    pub fn answers(&self) -> Survey {
        let mut problems: Vec<String> = PROBLEMS.iter().filter(|(k, _)| self.problems.contains(*k)).map(|(k, _)| (*k).to_owned()).collect();
        problems.dedup();
        Survey { rating: (self.rating > 0).then_some(self.rating), problems, froze: Some(self.crashed), note: self.note.trim().to_owned() }
    }

    /// True when nothing was answered (a Send then counts as a skip).
    pub fn empty(&self, prefilled: bool) -> bool {
        self.rating == 0 && self.problems.is_empty() && self.note.trim().is_empty() && self.crashed == prefilled
    }
}
