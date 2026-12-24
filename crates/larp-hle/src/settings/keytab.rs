//! The Keys page of the F10 settings menu: the mouse and keyboard
//! settings (Left/Right change them), then every binding, by where it
//! applies (on foot, aiming, in a vehicle, flying, menus), with the keys
//! bound now. A/Enter on a row waits for the next
//! key or mouse button and binds it there; Delete clears the row; Esc (or
//! B) leaves it as it was. The last row puts every binding back to larp's
//! defaults. Each change is written to the player's bindings file and
//! applied at once.
//!
//! The bindings themselves are `modules::gameinput::mnk`'s (the seam:
//! `actions()`, `set_binding()`, `settings()`, `set_setting()`,
//! `bindings_file()`, `key_name()`, `icons_on()`, `restart_needed()`); this
//! module only lists them and asks for changes.

use std::time::{Duration, Instant};

use larp_gpu::overlay::{Band, Row, Span, Tone};

use crate::modules::gameinput::mnk::{self, ActionKeys, Context, SettingInfo};

/// Rows shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 4;
const VALUE_AT: u16 = 46;
/// A wait for a key ends by itself after this.
const CAPTURE_FOR: Duration = Duration::from_secs(10);

/// Keys a wait for a key does not bind: Esc (leaves the row as it was),
/// Delete (clears it), F10 (the menu's own), the Windows keys, and the
/// sided Shift, Ctrl and Alt (the plain ones are read instead, as the
/// bindings file reads them for either side). 0x0E and 0x0F are the
/// wheel's pseudo keys.
const NOT_BOUND: [u8; 13] = [0x0E, 0x0F, 0x1B, 0x2E, 0x5B, 0x5C, 0x79, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5];
const ESC: u8 = 0x1B;
const DELETE: u8 = 0x2E;

/// A row of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    /// The settings' heading.
    SettingsHeading,
    /// A setting of the bindings file, by its index in the settings.
    Setting(usize),
    /// Where the bindings under it apply.
    Heading(Context),
    /// A binding, by its index in the actions.
    Action(usize),
    /// Every binding back to larp's defaults.
    Reset,
}

/// A wait for the key to bind.
#[derive(Debug, Clone, Copy)]
struct Capture {
    action: usize,
    since: Instant,
    /// Everything was let go since the wait began (the press that began
    /// it is not the key).
    released: bool,
}

/// The page's state, kept by the menu.
#[derive(Default)]
pub(super) struct Page {
    /// Index into the entries (never a heading).
    cursor: usize,
    top: usize,
    capture: Option<Capture>,
    note: Option<String>,
    actions: Vec<ActionKeys>,
    settings: Vec<SettingInfo>,
}

/// The rows: the settings (`settings` of them) under their heading, then
/// each context's heading and its bindings, in the order the contexts are
/// listed; the reset row last.
pub(super) fn entries(settings: usize, actions: &[ActionKeys]) -> Vec<Entry> {
    let mut out = Vec::new();
    if settings > 0 {
        out.push(Entry::SettingsHeading);
        out.extend((0..settings).map(Entry::Setting));
    }
    for context in Context::ALL {
        let mine: Vec<usize> = (0..actions.len()).filter(|&i| actions[i].context == context).collect();
        if mine.is_empty() {
            continue;
        }
        out.push(Entry::Heading(context));
        out.extend(mine.into_iter().map(Entry::Action));
    }
    out.push(Entry::Reset);
    out
}

/// Whether a row is a heading (the cursor passes over it).
fn heading(e: Option<&Entry>) -> bool {
    matches!(e, Some(Entry::Heading(_) | Entry::SettingsHeading))
}

/// A setting's value as the page shows it: a choice's short meaning
/// ("On", "Off"), else the value itself.
pub(super) fn setting_text(s: &SettingInfo) -> String {
    match s.choices.iter().find(|(v, _)| v.eq_ignore_ascii_case(s.value.trim())) {
        Some((_, what)) if what.len() <= 12 => (*what).to_owned(),
        Some((v, _)) => (*v).to_owned(),
        None => s.value.clone(),
    }
}

/// The value a setting takes one step to the right (`up`) or the left: the
/// next or the previous choice (round), or the number moved by the
/// range's step and kept inside it. `None`: nothing to step.
pub(super) fn stepped(s: &SettingInfo, up: bool) -> Option<String> {
    if !s.choices.is_empty() {
        let n = s.choices.len();
        let at = s.choices.iter().position(|(v, _)| v.eq_ignore_ascii_case(s.value.trim())).unwrap_or(0);
        let to = if up { (at + 1) % n } else { (at + n - 1) % n };
        return Some(s.choices[to].0.to_owned());
    }
    let (least, most, step) = s.range?;
    if !(step > 0.0) {
        return None;
    }
    let now = s.value.trim().parse::<f64>().or_else(|_| s.default.trim().parse::<f64>()).unwrap_or(least);
    // Whole steps from the least value, so repeated steps do not drift.
    let steps = ((now - least) / step).round() + if up { 1.0 } else { -1.0 };
    let to = (least + steps * step).clamp(least, most);
    let decimals = decimals(step);
    Some(format!("{to:.decimals$}"))
}

/// Decimals a range's step needs to be written exactly.
fn decimals(step: f64) -> usize {
    (0..=8).find(|&d| ((step * 10f64.powi(d)).round() - step * 10f64.powi(d)).abs() < 1e-9).unwrap_or(8) as usize
}

/// How many values a setting takes: its choices, or its range's steps.
pub(super) fn count(s: &SettingInfo) -> usize {
    if !s.choices.is_empty() {
        return s.choices.len();
    }
    match s.range {
        Some((least, most, step)) if step > 0.0 && most >= least => ((most - least) / step).round() as usize + 1,
        _ => 0,
    }
}

/// Where a setting's value stands among its values ([`count`]): its choice
/// (else its default's), or its whole steps from the range's least value.
pub(super) fn index_of(s: &SettingInfo) -> usize {
    if !s.choices.is_empty() {
        let at = |v: &str| s.choices.iter().position(|(c, _)| c.eq_ignore_ascii_case(v.trim()));
        return at(&s.value).or_else(|| at(&s.default)).unwrap_or(0);
    }
    let Some((least, _, step)) = s.range.filter(|r| r.2 > 0.0) else { return 0 };
    let now = s.value.trim().parse::<f64>().or_else(|_| s.default.trim().parse::<f64>()).unwrap_or(least);
    (((now - least) / step).round().max(0.0) as usize).min(count(s).saturating_sub(1))
}

/// A setting's value at `index` among its values ([`count`]), as the file
/// takes it.
pub(super) fn value_at(s: &SettingInfo, index: usize) -> Option<String> {
    if !s.choices.is_empty() {
        return s.choices.get(index).map(|(v, _)| (*v).to_owned());
    }
    let (least, most, step) = s.range.filter(|r| r.2 > 0.0)?;
    let to = (least + index as f64 * step).clamp(least, most);
    let decimals = decimals(step);
    Some(format!("{to:.decimals$}"))
}

/// A setting's line under the list: what it does and its default.
pub(super) fn about_text(s: &SettingInfo) -> String {
    let chosen = s.choices.iter().find(|(v, _)| v.eq_ignore_ascii_case(s.value.trim())).map(|(_, what)| *what);
    match chosen {
        Some(what) if what.len() > 12 => format!("{} Now: {what}. Default: {}.", s.about, s.default),
        _ => format!("{} Default: {}.", s.about, s.default),
    }
}

/// When the settings' changes take effect.
pub(super) fn when_text() -> String {
    let later = mnk::restart_needed();
    if later.is_empty() {
        "Changes take effect at once.".to_owned()
    } else {
        format!("Waiting for the next start: {}.", later.join(", "))
    }
}

/// Setting `s` set to `to` through the bindings' own change, written and
/// applied; the page's (`from` empty) and the pause menu's native tabs'.
pub(super) fn set(s: &SettingInfo, to: &str, from: &str) -> Result<(), String> {
    let by = if from.is_empty() { String::new() } else { format!(" ({from})") };
    match mnk::set_setting(s.name, to) {
        Ok(()) => {
            println!("keys           {} -> {to} (was {}){by}", s.name, s.value);
            super::nativetabs::changed();
            Ok(())
        }
        Err(e) => {
            println!("keys           {} not changed: {e}{by}", s.name);
            Err(e)
        }
    }
}

/// Keys as the page shows them.
pub(super) fn keys_text(keys: &[String]) -> String {
    if keys.is_empty() { "none".to_owned() } else { keys.join(", ") }
}

/// The other bindings of the same context that `key` presses too.
pub(super) fn sharing(actions: &[ActionKeys], index: usize, key: &str) -> Vec<&'static str> {
    let Some(a) = actions.get(index) else { return Vec::new() };
    actions
        .iter()
        .enumerate()
        .filter(|(i, b)| *i != index && b.context == a.context && b.current.iter().any(|k| k.eq_ignore_ascii_case(key)))
        .map(|(_, b)| b.label)
        .collect()
}

/// The first key down that a wait binds, by `down` (a virtual key's state).
pub(super) fn key_down(down: impl Fn(u8) -> bool) -> Option<u8> {
    (1..=0xFEu8).find(|&vk| !NOT_BOUND.contains(&vk) && down(vk))
}

fn is_down(vk: u8) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // SAFETY: a plain Win32 call.
    (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16 & 0x8000) != 0
}

impl Page {
    /// The bindings read again (after a change, and as the page is shown).
    fn refresh(&mut self) {
        self.actions = mnk::actions();
        self.settings = mnk::settings();
        let list = self.entries();
        self.cursor = self.cursor.min(list.len().saturating_sub(1));
        if heading(list.get(self.cursor)) {
            self.cursor += 1;
        }
    }

    fn entries(&self) -> Vec<Entry> {
        entries(self.settings.len(), &self.actions)
    }

    /// Whether the cursor is on a setting (Left/Right change it there).
    pub(super) fn on_setting(&self) -> bool {
        matches!(self.entries().get(self.cursor), Some(Entry::Setting(_)))
    }

    /// The setting under the cursor one step right (`up`) or left, written
    /// and applied through the bindings' own change.
    pub(super) fn step(&mut self, up: bool) {
        let Some(&Entry::Setting(i)) = self.entries().get(self.cursor) else { return };
        let Some(s) = self.settings.get(i).cloned() else { return };
        let Some(to) = stepped(&s, up) else { return };
        self.note = None;
        match set(&s, &to, "") {
            Ok(()) => self.refresh(),
            Err(e) => self.note = Some(format!("Not changed: {e}")),
        }
    }

    /// Whether a wait for a key is on: the menu gives the page every poll.
    pub(super) fn capturing(&self) -> bool {
        self.capture.is_some()
    }

    /// A poll while waiting for a key: `back` is the menu's back action held
    /// (Esc, or B on a pad). True if the page changed.
    pub(super) fn poll_capture(&mut self, back: bool) -> bool {
        let Some(mut c) = self.capture else { return false };
        let now = Instant::now();
        if back || is_down(ESC) || now.duration_since(c.since) > CAPTURE_FOR {
            self.capture = None;
            self.note = Some("Not changed.".to_owned());
            return true;
        }
        let key = key_down(is_down);
        let delete = is_down(DELETE);
        if !c.released {
            if key.is_none() && !delete {
                c.released = true;
                self.capture = Some(c);
            }
            return false;
        }
        if delete {
            self.capture = None;
            self.bind(c.action, &[]);
            return true;
        }
        if let Some(vk) = key {
            self.capture = None;
            let name = mnk::key_name(vk);
            self.bind(c.action, &[name.as_str()]);
            return true;
        }
        false
    }

    /// Binds the action at `index` to `keys` (none: cleared), through the
    /// bindings' own change.
    fn bind(&mut self, index: usize, keys: &[&str]) {
        let Some(a) = self.actions.get(index).cloned() else { return };
        match mnk::set_binding(&a.id, keys) {
            Ok(()) => {
                self.refresh();
                let now = self.actions.iter().find(|b| b.id == a.id).map_or_else(Vec::new, |b| b.current.clone());
                let shared = keys.first().map_or_else(Vec::new, |k| sharing(&self.actions, index, k));
                let mut note = format!("{}: {}.", a.label, keys_text(&now));
                if !shared.is_empty() {
                    note.push_str(&format!(" Also bound to: {}.", shared.join(", ")));
                }
                println!("keys           {} -> {} (was {})", a.id, keys_text(&now), keys_text(&a.current));
                self.note = Some(note);
            }
            Err(e) => {
                println!("keys           {} not changed: {e}", a.id);
                self.note = Some(format!("Not changed: {e}"));
            }
        }
    }

    /// Every binding that differs from larp's defaults put back.
    fn reset(&mut self) {
        let changed: Vec<ActionKeys> = self.actions.iter().filter(|a| a.current != a.defaults).cloned().collect();
        let mut failed = 0;
        for a in &changed {
            let keys: Vec<&str> = a.defaults.iter().map(String::as_str).collect();
            if let Err(e) = mnk::set_binding(&a.id, &keys) {
                failed += 1;
                println!("keys           {} not put back: {e}", a.id);
            }
        }
        self.refresh();
        println!("keys           reset: {} bindings put back to the defaults, {failed} not", changed.len() - failed);
        self.note = Some(if changed.is_empty() {
            "Every binding is already the default.".to_owned()
        } else if failed == 0 {
            format!("{} bindings put back to the defaults.", changed.len())
        } else {
            format!("{} bindings put back to the defaults, {failed} could not be.", changed.len() - failed)
        });
    }

    /// The page as it is shown: the bindings read again.
    pub(super) fn opened(&mut self) {
        self.capture = None;
        self.note = None;
        self.refresh();
    }

    /// An action of the menu's on the page (up, down, confirm); the menu
    /// itself handles the pages and closing.
    pub(super) fn act(&mut self, up: bool, down: bool, confirm: bool) {
        let list = self.entries();
        if list.is_empty() {
            return;
        }
        self.note = None;
        if up || down {
            let n = list.len();
            let mut at = self.cursor.min(n - 1);
            for _ in 0..n {
                at = if up { (at + n - 1) % n } else { (at + 1) % n };
                if !heading(list.get(at)) {
                    break;
                }
            }
            self.cursor = at;
        } else if confirm {
            match list.get(self.cursor) {
                Some(&Entry::Action(i)) => {
                    if mnk::bindings_file().is_none() {
                        self.note = Some("Mouse and keyboard is off: no bindings file (LARP_MNK_BINDINGS).".to_owned());
                    } else {
                        self.capture = Some(Capture { action: i, since: Instant::now(), released: false });
                    }
                }
                Some(Entry::Reset) => self.reset(),
                Some(Entry::Setting(_)) => self.step(true),
                _ => {}
            }
        }
        // The cursor's row, and its heading, stay in view.
        let at = self.cursor;
        let first = if at > 0 && heading(list.get(at - 1)) { at - 1 } else { at };
        if first < self.top {
            self.top = first;
        } else if at >= self.top + VISIBLE {
            self.top = at + 1 - VISIBLE;
        }
    }

    /// The page's rows below the menu's title row: the bindings, the
    /// selected one's description, the state line and the hints.
    pub(super) fn rows(&self, columns: u16) -> Vec<Row> {
        let span = |column: u16, text: String, tone: Tone| Span { column, text, tone };
        let row = |band: Band, spans: Vec<Span>| Row { band, spans };
        let list = self.entries();
        let mut rows = Vec::new();
        let file = mnk::bindings_file().map_or_else(|| "no bindings file: mouse and keyboard is off".to_owned(), |f| {
            format!("Saved to {}", f.display())
        });
        rows.push(row(Band::Plain, vec![span(1, file, Tone::Dim)]));
        rows.push(row(Band::Rule, Vec::new()));
        for slot in 0..VISIBLE {
            let at = self.top + slot;
            let selected = at == self.cursor;
            let band = if selected { Band::Selected } else { Band::Plain };
            let label_tone = if selected { Tone::Heading } else { Tone::Text };
            match list.get(at) {
                None => rows.push(row(Band::Plain, Vec::new())),
                Some(Entry::SettingsHeading) => rows.push(row(Band::Plain, vec![span(1, "Settings".to_owned(), Tone::Heading)])),
                Some(&Entry::Setting(i)) => {
                    let s = &self.settings[i];
                    let tone = if s.value.trim().eq_ignore_ascii_case(s.default.trim()) { Tone::Value } else { Tone::Now };
                    let value = if selected { format!("< {} >", setting_text(s)) } else { setting_text(s) };
                    rows.push(row(band, vec![span(LABEL_AT, s.label.to_owned(), label_tone), span(VALUE_AT, value, tone)]));
                }
                Some(Entry::Heading(c)) => rows.push(row(Band::Plain, vec![span(1, c.label().to_owned(), Tone::Heading)])),
                Some(&Entry::Action(i)) => {
                    let a = &self.actions[i];
                    let value = match self.capture {
                        Some(c) if c.action == i => ("Press a key...".to_owned(), Tone::Now),
                        _ => (keys_text(&a.current), if a.current == a.defaults { Tone::Value } else { Tone::Now }),
                    };
                    rows.push(row(band, vec![span(LABEL_AT, a.label.to_owned(), label_tone), span(VALUE_AT, value.0, value.1)]));
                }
                Some(Entry::Reset) => rows.push(row(band, vec![span(LABEL_AT, "Reset all to defaults".to_owned(), label_tone)])),
            }
        }
        rows.push(row(Band::Rule, Vec::new()));
        let about = match list.get(self.cursor) {
            Some(&Entry::Action(i)) => {
                let a = &self.actions[i];
                let mut s = format!("{} ({}). Default: {}.", a.label, a.context.label(), keys_text(&a.defaults));
                if mnk::icons_on()
                    && let Some(icon) = a.icon
                {
                    s.push_str(&format!(" The PC key icons keep {icon} on it."));
                }
                s
            }
            Some(&Entry::Setting(i)) => about_text(&self.settings[i]),
            Some(Entry::Reset) => "Puts every binding back to larp's defaults. The settings above are kept.".to_owned(),
            _ => String::new(),
        };
        for line in super::menu::wrap(&about, (columns - 2) as usize).into_iter().chain(std::iter::repeat(String::new())).take(2) {
            rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
        }
        let state = match (&self.note, self.capture) {
            (_, Some(_)) => ("Press the key or mouse button to bind. Delete clears, Esc leaves it.".to_owned(), Tone::Now),
            (Some(n), None) => (n.clone(), Tone::Later),
            (None, None) => {
                let tone = if mnk::restart_needed().is_empty() { Tone::Now } else { Tone::Later };
                (when_text(), tone)
            }
        };
        rows.push(row(Band::Plain, vec![span(1, state.0, state.1)]));
        rows.push(row(Band::Rule, Vec::new()));
        let hints = if self.capture.is_some() {
            "Any key or mouse button binds   Delete clears   Esc/B cancel"
        } else {
            "Up/Down move   Left/Right page   A/Enter rebind   B/Esc close   F10 hide"
        };
        let hints = if self.capture.is_none() && matches!(list.get(self.cursor), Some(Entry::Setting(_))) {
            "Up/Down move   Left/Right change   LB/RB/PgUp/PgDn page   B/Esc close   F10 hide"
        } else {
            hints
        };
        rows.push(row(Band::Plain, vec![span(1, hints.to_owned(), Tone::Dim)]));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(context: Context, name: &'static str, label: &'static str, keys: &[&str]) -> ActionKeys {
        ActionKeys {
            id: format!("{}.{name}", context.section()),
            context,
            name,
            label,
            defaults: keys.iter().map(|k| (*k).to_owned()).collect(),
            current: keys.iter().map(|k| (*k).to_owned()).collect(),
            icon: None,
        }
    }

    #[test]
    fn rows_are_grouped_by_context_with_the_reset_last() {
        let actions = vec![
            action(Context::Vehicle, "RT", "Accelerate", &["W"]),
            action(Context::OnFoot, "MoveUp", "Move forward", &["W"]),
            action(Context::OnFoot, "X", "Melee", &["Space"]),
        ];
        assert_eq!(
            entries(0, &actions),
            vec![
                Entry::Heading(Context::OnFoot),
                Entry::Action(1),
                Entry::Action(2),
                Entry::Heading(Context::Vehicle),
                Entry::Action(0),
                Entry::Reset
            ]
        );
    }

    #[test]
    fn shared_keys_are_found_in_the_same_context_only() {
        let actions = vec![
            action(Context::OnFoot, "MoveUp", "Move forward", &["W"]),
            action(Context::OnFoot, "Y", "Interact", &["F"]),
            action(Context::Vehicle, "RT", "Accelerate", &["W"]),
        ];
        assert_eq!(sharing(&actions, 1, "w"), vec!["Move forward"]);
        assert!(sharing(&actions, 1, "Q").is_empty());
        assert_eq!(keys_text(&[]), "none");
        assert_eq!(keys_text(&["Shift".to_owned(), "Enter".to_owned()]), "Shift, Enter");
    }

    #[test]
    fn a_wait_skips_the_keys_it_does_not_bind() {
        assert_eq!(key_down(|vk| vk == 0x1B || vk == 0x57), Some(0x57));
        assert_eq!(key_down(|vk| vk == 0x10 || vk == 0xA0), Some(0x10));
        assert_eq!(key_down(|vk| vk == 0x79 || vk == 0x2E), None);
        assert_eq!(key_down(|vk| vk == 1), Some(1));
    }

    #[test]
    fn the_cursor_skips_headings() {
        let mut p = Page {
            actions: vec![
                action(Context::OnFoot, "MoveUp", "Move forward", &["W"]),
                action(Context::Vehicle, "RT", "Accelerate", &["W"]),
            ],
            cursor: 1,
            ..Page::default()
        };
        p.act(false, true, false);
        assert_eq!(p.cursor, 3);
        p.act(false, true, false);
        assert_eq!(p.cursor, 4);
        p.act(false, true, false);
        assert_eq!(p.cursor, 1);
        p.act(true, false, false);
        assert_eq!(p.cursor, 4);
    }

    fn setting(value: &str, choices: &'static [(&'static str, &'static str)], range: Option<(f64, f64, f64)>) -> SettingInfo {
        SettingInfo { name: "X", label: "X", value: value.to_owned(), default: "1".to_owned(), choices, range, about: "" }
    }

    #[test]
    fn settings_come_first_and_step_by_choice_or_range() {
        let actions = vec![action(Context::OnFoot, "MoveUp", "Move forward", &["W"])];
        assert_eq!(
            entries(2, &actions),
            vec![
                Entry::SettingsHeading,
                Entry::Setting(0),
                Entry::Setting(1),
                Entry::Heading(Context::OnFoot),
                Entry::Action(0),
                Entry::Reset
            ]
        );
        let onoff: &'static [(&'static str, &'static str)] = &[("0", "Off"), ("1", "On")];
        assert_eq!(stepped(&setting("1", onoff, None), true).as_deref(), Some("0"));
        assert_eq!(stepped(&setting("0", onoff, None), false).as_deref(), Some("1"));
        assert_eq!(setting_text(&setting("1", onoff, None)), "On");
        let r = Some((0.02, 0.5, 0.005));
        assert_eq!(stepped(&setting("0.135", &[], r), true).as_deref(), Some("0.140"));
        assert_eq!(stepped(&setting("0.5", &[], r), true).as_deref(), Some("0.500"));
        assert_eq!(stepped(&setting("0.02", &[], r), false).as_deref(), Some("0.020"));
        let fine = Some((0.0002, 0.008, 0.0001));
        assert_eq!(stepped(&setting("0.0015", &[], fine), false).as_deref(), Some("0.0014"));
    }
}
