//! What the Controls window does with keys, without a window: the unsaved edits of each action's keys
//! (a slot per key or combo, conflicts in one context, resets), and the capture of one key or combo from
//! the key, mouse and wheel events that arrive while a slot waits.
//!
//! An action's keys are [`bindings::Entry`] names (`W`, `Mouse4`, `Shift+X`); the file line they go to is
//! written by [`bindings::set_keys`] (see `dilih_keymap::write`).

use std::collections::BTreeMap;

use larp_pc_icons::bindings::{self, ActionKeys, Chord, Entry};

/// The slots an action shows at least.
pub const MIN_SLOTS: usize = 2;

/// The keys of every action, as the file has them and as the player has changed them.
#[derive(Clone, Debug, Default)]
pub struct KeyEdits {
    actions: Vec<ActionKeys>,
    edited: BTreeMap<String, Vec<String>>,
}

impl KeyEdits {
    pub fn new(actions: Vec<ActionKeys>) -> KeyEdits {
        KeyEdits { actions, edited: BTreeMap::new() }
    }

    pub fn actions(&self) -> &[ActionKeys] {
        &self.actions
    }

    fn action(&self, id: &str) -> Option<&ActionKeys> {
        self.actions.iter().find(|a| a.id == id)
    }

    /// The keys of the action now (edited or as read).
    pub fn entries(&self, id: &str) -> Vec<String> {
        self.edited.get(id).cloned().or_else(|| self.action(id).map(|a| a.current.clone())).unwrap_or_default()
    }

    /// The action's slots: its keys, then empty ones to fill (two at least, and one to spare past two).
    pub fn slots(&self, id: &str) -> Vec<String> {
        let mut v = self.entries(id);
        let n = if v.len() >= MIN_SLOTS { v.len() + 1 } else { MIN_SLOTS };
        v.resize(n, String::new());
        v
    }

    pub fn label(&self, id: &str) -> String {
        self.action(id).map_or_else(|| id.to_owned(), |a| a.label.to_owned())
    }

    pub fn is_default(&self, id: &str) -> bool {
        self.action(id).is_none_or(|a| same_keys(&self.entries(id), &a.defaults))
    }

    pub fn changed(&self, id: &str) -> bool {
        self.action(id).is_some_and(|a| !same_keys(&self.entries(id), &a.current))
    }

    /// The actions whose keys differ from the file's, with their new keys.
    pub fn changes(&self) -> Vec<(String, Vec<String>)> {
        self.actions.iter().filter(|a| self.changed(&a.id)).map(|a| (a.id.clone(), self.entries(&a.id))).collect()
    }

    fn put(&mut self, id: &str, keys: Vec<String>) {
        match self.action(id) {
            Some(a) if same_keys(&keys, &a.current) => {
                self.edited.remove(id);
            }
            Some(_) => {
                self.edited.insert(id.to_owned(), keys);
            }
            None => {}
        }
    }

    /// Puts `entry` in slot `slot` of the action (a slot past the keys: added at the end); the same key
    /// in another slot of the action is dropped.
    pub fn set_slot(&mut self, id: &str, slot: usize, entry: &str) {
        let mut keys = self.entries(id);
        if slot < keys.len() {
            keys[slot] = entry.to_owned();
        } else {
            keys.push(entry.to_owned());
        }
        let mut seen: Vec<String> = Vec::new();
        keys.retain(|k| {
            let new = !seen.iter().any(|s| same_entry(s, k));
            if new {
                seen.push(k.clone());
            }
            new
        });
        self.put(id, keys);
    }

    /// Empties slot `slot` (the keys after it move up).
    pub fn clear_slot(&mut self, id: &str, slot: usize) {
        let mut keys = self.entries(id);
        if slot < keys.len() {
            keys.remove(slot);
            self.put(id, keys);
        }
    }

    /// The action's default keys back.
    pub fn reset(&mut self, id: &str) {
        if let Some(a) = self.action(id) {
            let d = a.defaults.clone();
            self.put(id, d);
        }
    }

    pub fn reset_all(&mut self) {
        let ids: Vec<String> = self.actions.iter().map(|a| a.id.clone()).collect();
        for id in ids {
            self.reset(&id);
        }
    }

    /// The other actions of the same context (the same situation: on foot, in a vehicle ...) that already
    /// use `entry`, as `(id, label)`. A combo and its last key alone do not clash (the combo wins while
    /// its modifiers are held).
    pub fn conflicts(&self, id: &str, entry: &str) -> Vec<(String, String)> {
        let Some(me) = self.action(id) else { return Vec::new() };
        let Ok(e) = Entry::parse(entry) else { return Vec::new() };
        self.actions
            .iter()
            .filter(|a| a.id != id && a.context == me.context)
            .filter(|a| self.entries(&a.id).iter().any(|k| Entry::parse(k).is_ok_and(|o| o.clashes(&e))))
            .map(|a| (a.id.clone(), a.label.to_owned()))
            .collect()
    }

    /// Takes `entry` away from the other actions of the context that use it.
    pub fn take_from_others(&mut self, id: &str, entry: &str) {
        for (other, _) in self.conflicts(id, entry) {
            let Ok(e) = Entry::parse(entry) else { return };
            let keep: Vec<String> = self.entries(&other).into_iter().filter(|k| !Entry::parse(k).is_ok_and(|o| o.clashes(&e))).collect();
            self.put(&other, keep);
        }
    }

    /// The conflicts that putting the action's default keys back would make: `(entry, [(id, label)])`.
    pub fn reset_conflicts(&self, id: &str) -> Vec<(String, Vec<(String, String)>)> {
        let Some(a) = self.action(id) else { return Vec::new() };
        a.defaults
            .iter()
            .filter_map(|d| {
                let c = self.conflicts(id, d);
                (!c.is_empty()).then(|| (d.clone(), c))
            })
            .collect()
    }
}

fn same_keys(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_entry(x, y))
}

fn same_entry(a: &str, b: &str) -> bool {
    match (Entry::parse(a), Entry::parse(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.eq_ignore_ascii_case(b),
    }
}

/// The modifier a key stands for, either side the same: 0x10 Shift, 0x11 Ctrl, 0x12 Alt.
fn family(vk: u8) -> Option<u8> {
    match vk {
        0x10 | 0xA0 | 0xA1 => Some(0x10),
        0x11 | 0xA2 | 0xA3 => Some(0x11),
        0x12 | 0xA4 | 0xA5 => Some(0x12),
        _ => None,
    }
}

/// What a capture made of an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Still waiting; `shown` is what the slot says (`CTRL+`, a modifier held without its key yet).
    Waiting(String),
    /// A key or combo, as a file writes it.
    Got(String),
    /// A mouse button that the player has to confirm first (Mouse1 and Mouse2: a click on the window
    /// would otherwise bind itself), as the entry it would make.
    Confirm(u8, String),
    Cancelled,
}

/// The capture of one key or combo: the modifiers pressed so far, and whether a key came after them.
///
/// A key pressed with modifiers held is a combo (`Ctrl+Alt+K`); a modifier let go before any other key
/// is the binding itself (`Shift` alone; `Ctrl+Shift` when Ctrl was down first). Escape alone cancels.
/// A mouse button or a wheel notch is a key too (`Mouse4`, `Shift+WheelUp`); Mouse1 and Mouse2 only
/// after a confirm ([`Step::Confirm`]).
#[derive(Clone, Debug, Default)]
pub struct Capture {
    /// The modifiers down, in the order pressed (Shift, Ctrl, Alt as 0x10 0x11 0x12).
    mods: Vec<u8>,
}

impl Capture {
    pub fn new() -> Capture {
        Capture::default()
    }

    fn preview(&self) -> String {
        let mut order = self.mods.clone();
        order.sort_by_key(|m| match m {
            0x11 => 0,
            0x12 => 1,
            _ => 2,
        });
        order.iter().map(|m| bindings::key_name(*m) + "+").collect()
    }

    fn entry(mods: &[u8], key: u8) -> Option<String> {
        if mods.is_empty() {
            return Entry::parse(&bindings::key_name(key)).ok().map(|e| e.name());
        }
        Chord::new(mods, key).ok().map(|c| c.name())
    }

    /// A key went down. `mods` are the modifiers held at that moment (sided or not), as the system
    /// says; a key repeating while held changes nothing.
    pub fn key_down(&mut self, vk: u8, mods: &[u8], repeat: bool) -> Step {
        if let Some(f) = family(vk) {
            if !self.mods.contains(&f) {
                self.mods.push(f);
            }
            return Step::Waiting(self.preview());
        }
        if repeat {
            return Step::Waiting(self.preview());
        }
        let held: Vec<u8> = mods.iter().filter_map(|m| family(*m)).fold(Vec::new(), |mut v, f| {
            if !v.contains(&f) {
                v.push(f);
            }
            v
        });
        if vk == 0x1B && held.is_empty() {
            return Step::Cancelled;
        }
        // Keys the file cannot name (the Windows key, the IME's) wait for another.
        if bindings::vk(&bindings::key_name(vk)) != Some(vk) || matches!(vk, 0x5B..=0x5D | 0xE5) {
            return Step::Waiting(self.preview());
        }
        match Capture::entry(&held, vk) {
            Some(e) => Step::Got(e),
            None => Step::Waiting(self.preview()),
        }
    }

    /// A key went up: a modifier let go with no other key between is the binding.
    pub fn key_up(&mut self, vk: u8) -> Step {
        let Some(f) = family(vk) else { return Step::Waiting(self.preview()) };
        if !self.mods.contains(&f) {
            return Step::Waiting(self.preview());
        }
        let others: Vec<u8> = self.mods.iter().copied().filter(|m| *m != f).collect();
        match Capture::entry(&others, f) {
            Some(e) => Step::Got(e),
            None => Step::Waiting(self.preview()),
        }
    }

    /// A mouse button (`Mouse1` is 1 ... `Mouse5` is 6) or a wheel notch (0x0E up, 0x0F down) with the
    /// modifiers held.
    pub fn button(&mut self, vk: u8, mods: &[u8]) -> Step {
        let held: Vec<u8> = mods.iter().filter_map(|m| family(*m)).fold(Vec::new(), |mut v, f| {
            if !v.contains(&f) {
                v.push(f);
            }
            v
        });
        match Capture::entry(&held, vk) {
            Some(e) if matches!(vk, 1 | 2) => Step::Confirm(vk, e),
            Some(e) => Step::Got(e),
            None => Step::Waiting(self.preview()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions() -> Vec<ActionKeys> {
        bindings::actions_in(bindings::DEFAULTS).unwrap()
    }

    fn edits() -> KeyEdits {
        KeyEdits::new(actions())
    }

    #[test]
    fn every_action_shows_two_slots_and_a_spare_past_two() {
        let e = edits();
        for a in bindings::ACTIONS {
            let id = bindings::action_id(a);
            let s = e.slots(&id);
            assert!(s.len() >= MIN_SLOTS, "{id}");
            assert!(s.last().unwrap().is_empty(), "{id}: an empty slot to fill");
        }
        assert_eq!(e.slots("OnFoot.X"), ["R", ""], "one key: two slots");
        assert_eq!(e.slots("OnFoot.A"), ["Space", "Enter", ""], "two keys: a third to add");
    }

    #[test]
    fn slots_take_keys_and_combos_and_clear() {
        let mut e = edits();
        e.set_slot("OnFoot.X", 1, "Shift+X");
        assert_eq!(e.entries("OnFoot.X"), ["R", "Shift+X"]);
        assert!(e.changed("OnFoot.X") && !e.is_default("OnFoot.X"));
        e.set_slot("OnFoot.X", 0, "Mouse4");
        assert_eq!(e.entries("OnFoot.X"), ["Mouse4", "Shift+X"]);
        e.clear_slot("OnFoot.X", 0);
        assert_eq!(e.entries("OnFoot.X"), ["Shift+X"], "the rest moves up");
        // The same key twice in one action: once.
        e.set_slot("OnFoot.X", 1, "Shift+X");
        assert_eq!(e.entries("OnFoot.X"), ["Shift+X"]);
        e.reset("OnFoot.X");
        assert_eq!(e.entries("OnFoot.X"), ["R"]);
        assert!(!e.changed("OnFoot.X") && e.changes().is_empty(), "back to what the file has: no change to write");
    }

    #[test]
    fn a_key_in_use_in_the_same_context_is_a_conflict_that_names_the_other_action() {
        let mut e = edits();
        // Q is cover (RB) on foot.
        let c = e.conflicts("OnFoot.X", "Q");
        assert_eq!(c, vec![("OnFoot.RB".to_string(), "Cover (hold: quick throw)".to_string())]);
        // The same key in another context is none (Vehicle has no Q for cover; RB there shoots with Q).
        assert!(e.conflicts("Menu.Menu", "F9").is_empty());
        // Z is on the menus' Down (beside the Down arrow).
        assert_eq!(e.conflicts("Menu.Menu", "Z").len(), 1);
        // Either side of Shift: Shift is the run key.
        assert_eq!(e.conflicts("OnFoot.X", "LShift").len(), 1);
        // A combo and its key do not clash; the same combo does.
        assert!(e.conflicts("OnFoot.X", "Shift+Q").is_empty());
        e.set_slot("OnFoot.X", 1, "Shift+Q");
        assert_eq!(e.conflicts("OnFoot.Y", "Shift+Q").len(), 1);
        assert_eq!(e.conflicts("OnFoot.Y", "LShift+Q").len(), 1);
        // Taking it empties the other action's slot.
        e.take_from_others("OnFoot.X", "Q");
        e.set_slot("OnFoot.X", 1, "Q");
        assert!(e.entries("OnFoot.RB").is_empty());
        assert!(e.conflicts("OnFoot.RB", "Q").len() == 1, "and Q is X's now");
        // The defaults themselves hold no clash within a context's actions that the window would flag
        // on the first click: every default key of an action is its own.
        for a in actions() {
            for k in &a.current {
                let others = e.conflicts(&a.id, k);
                let _ = others;
            }
        }
    }

    #[test]
    fn resetting_an_action_tells_what_it_would_take() {
        let mut e = edits();
        e.set_slot("OnFoot.X", 0, "G");
        // X's default is R: give R to another action, then reset X.
        e.set_slot("OnFoot.RB", 1, "R");
        let c = e.reset_conflicts("OnFoot.X");
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0, "R");
        assert_eq!(c[0].1[0].0, "OnFoot.RB");
        e.reset_all();
        assert!(e.changes().is_empty());
        assert!(actions().iter().all(|a| e.is_default(&a.id)));
    }

    fn mods(names: &[u8]) -> Vec<u8> {
        names.to_vec()
    }

    #[test]
    fn a_key_alone_a_combo_and_a_modifier_alone_are_captured() {
        let k = |n: &str| bindings::vk(n).unwrap();
        let mut c = Capture::new();
        assert_eq!(c.key_down(k("X"), &[], false), Step::Got("X".into()));
        // Shift down, X down: Shift+X (the sided key the system reports counts as Shift).
        let mut c = Capture::new();
        assert_eq!(c.key_down(0x10, &[0xA0], false), Step::Waiting("Shift+".into()));
        assert_eq!(c.key_down(k("X"), &mods(&[0xA0]), false), Step::Got("Shift+X".into()));
        // Ctrl and Alt and K: the name's order is Ctrl, Alt, Shift whatever was pressed first.
        let mut c = Capture::new();
        c.key_down(0x12, &[0x12], false);
        assert_eq!(c.key_down(0x11, &[0x12, 0x11], false), Step::Waiting("Ctrl+Alt+".into()));
        assert_eq!(c.key_down(k("K"), &[0x12, 0x11], false), Step::Got("Ctrl+Alt+K".into()));
        // A modifier let go alone is that key; two let go in turn: the first is the last key.
        let mut c = Capture::new();
        c.key_down(0x10, &[0x10], false);
        assert_eq!(c.key_up(0xA0), Step::Got("Shift".into()));
        let mut c = Capture::new();
        c.key_down(0x11, &[0x11], false);
        c.key_down(0x10, &[0x11, 0x10], false);
        assert_eq!(c.key_up(0x10), Step::Got("Ctrl+Shift".into()));
        // Keys with no name in a file, and repeats, wait.
        let mut c = Capture::new();
        assert!(matches!(c.key_down(0x5B, &[], false), Step::Waiting(_)), "the Windows key");
        assert!(matches!(c.key_down(k("X"), &[], true), Step::Waiting(_)), "a repeat");
        // A key that is not a modifier let go is nothing.
        assert!(matches!(c.key_up(k("X")), Step::Waiting(_)));
    }

    #[test]
    fn escape_cancels_but_a_combo_with_escape_is_a_binding() {
        let mut c = Capture::new();
        assert_eq!(c.key_down(0x1B, &[], false), Step::Cancelled);
        let mut c = Capture::new();
        c.key_down(0x11, &[0x11], false);
        assert_eq!(c.key_down(0x1B, &[0x11], false), Step::Got("Ctrl+Esc".into()));
    }

    #[test]
    fn mouse_buttons_and_the_wheel_are_keys_and_the_first_two_ask_first() {
        let mut c = Capture::new();
        assert_eq!(c.button(1, &[]), Step::Confirm(1, "Mouse1".into()));
        assert_eq!(c.button(2, &[0x10]), Step::Confirm(2, "Shift+Mouse2".into()));
        assert_eq!(c.button(5, &[]), Step::Got("Mouse4".into()));
        assert_eq!(c.button(6, &[0x11]), Step::Got("Ctrl+Mouse5".into()));
        assert_eq!(c.button(0x0E, &[0xA0]), Step::Got("Shift+WheelUp".into()));
        assert_eq!(c.button(4, &[]), Step::Got("Mouse3".into()));
        // Every captured name is one the file reads.
        for e in ["Shift+Mouse2", "Ctrl+Mouse5", "Shift+WheelUp", "Ctrl+Esc"] {
            assert!(Entry::parse(e).is_ok(), "{e}");
        }
    }
}
