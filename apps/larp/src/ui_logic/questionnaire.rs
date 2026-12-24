//! Mangrove addition: the post-run questionnaire as data, for a page to show in Ignition's Dialog
//! style. The questions, the answers and where they are kept are the program's own
//! (`launcher::survey::State`, `history::Survey`, `history::set_survey`); this module is the model a
//! page reads and the switch to turn it off (options.ini `survey`: `ask` or `off`).
//!
//! Flow: after a run longer than 30 s the program ends with a history line; the page builds a
//! [`Questionnaire::new`] (`crashed` pre-fills the "did it freeze" answer), the player answers, and
//! [`Questionnaire::submit`] writes the answers onto that session's line. Skipping writes nothing.

use std::collections::HashSet;
use std::path::Path;

use crate::history::{self, PROBLEMS, Survey};
use crate::play::launcher::ini::Ini;
use crate::play::launcher::survey::State;

use super::Package;

/// The title of the dialog and its questions, as the page shows them.
pub const TITLE: &str = "How did it play?";
pub const RATING_QUESTION: &str = "How did this run feel? (1 is bad, 5 is great)";
pub const PROBLEMS_QUESTION: &str = "Did you see any of these?";
pub const FROZE_QUESTION: &str = "Did the game freeze or crash?";
pub const NOTE_QUESTION: &str = "Anything else? (optional)";
pub const NEVER_TEXT: &str = "Don't ask again";
/// The rating is 1 to 5 stars.
pub const STARS: u8 = 5;

/// The picture problems on offer: the stored word and what the player reads.
pub fn problems() -> Vec<(&'static str, &'static str)> {
    PROBLEMS.to_vec()
}

/// Whether the questionnaire is on: options.ini `survey` is not `off`, and `LARP_SURVEY` is not 0.
pub fn enabled(pkg: &Package) -> bool {
    enabled_in(&pkg.options_ini())
        && std::env::var("LARP_SURVEY").map_or(true, |v| v.trim() != "0")
}

pub fn enabled_in(options_ini: &Path) -> bool {
    Ini::load(options_ini).get("survey").is_none_or(|v| !v.trim().eq_ignore_ascii_case("off"))
}

pub fn set_enabled(pkg: &Package, on: bool) -> Result<(), String> {
    let mut ini = Ini::load(&pkg.options_ini());
    ini.set(None, "survey", if on { "ask" } else { "off" });
    ini.save()
}

/// What a page holds while the dialog is open.
#[derive(Clone, Debug)]
pub struct Questionnaire {
    pub state: State,
    prefilled: bool,
}

impl Questionnaire {
    /// `crashed`: the session ended in a crash, a lost device or was cut off, so "yes" is pre-filled.
    pub fn new(crashed: bool) -> Questionnaire {
        Questionnaire { state: State::new(crashed), prefilled: crashed }
    }

    pub fn set_rating(&mut self, stars: u8) {
        self.state.rating = stars.min(STARS);
    }

    /// Ticks or unticks a problem; unknown words are ignored.
    pub fn toggle_problem(&mut self, key: &str) {
        if PROBLEMS.iter().any(|(k, _)| *k == key) && !self.state.problems.remove(key) {
            self.state.problems.insert(key.to_owned());
        }
    }

    pub fn set_froze(&mut self, yes: bool) {
        self.state.crashed = yes;
    }

    pub fn set_note(&mut self, note: &str) {
        self.state.note = note.chars().take(500).collect();
    }

    pub fn set_never(&mut self, never: bool) {
        self.state.never = never;
    }

    pub fn never(&self) -> bool {
        self.state.never
    }

    pub fn problems_ticked(&self) -> &HashSet<String> {
        &self.state.problems
    }

    /// Nothing was answered: sending then counts as a skip.
    pub fn empty(&self) -> bool {
        self.state.empty(self.prefilled)
    }

    pub(crate) fn answers(&self) -> Survey {
        self.state.answers()
    }

    /// Sends the answers: kept on the history line of the session `session_id` (a `Record::session_id`),
    /// and "don't ask again" turns the questionnaire off. An empty questionnaire writes no answers.
    /// Returns whether the answers were stored.
    pub fn submit(&self, pkg: &Package, session_id: &str) -> Result<bool, String> {
        if self.state.never {
            set_enabled(pkg, false)?;
        }
        if self.empty() {
            return Ok(false);
        }
        let path = history::history_path().ok_or("no history file")?;
        Ok(history::set_survey(&path, session_id, &self.answers()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_follow_the_clicks() {
        let mut q = Questionnaire::new(false);
        assert!(q.empty());
        q.set_rating(9);
        q.toggle_problem("popin");
        q.toggle_problem("nonsense");
        q.toggle_problem("banding");
        q.toggle_problem("banding");
        let a = q.answers();
        assert_eq!((a.rating, a.problems.clone(), a.froze), (Some(5), vec!["popin".to_owned()], Some(false)));
        assert!(!q.empty());
        assert!(Questionnaire::new(true).empty(), "a pre-filled crash answer alone is not an answer");
        assert_eq!(problems().len(), 6);
    }

    #[test]
    fn the_switch_is_in_options_ini() {
        let dir = super::super::temp("survey-switch");
        let f = dir.join("options.ini");
        assert!(enabled_in(&f));
        std::fs::write(&f, "survey = off\r\n").unwrap();
        assert!(!enabled_in(&f));
        std::fs::write(&f, "survey = ask\r\n").unwrap();
        assert!(enabled_in(&f));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
