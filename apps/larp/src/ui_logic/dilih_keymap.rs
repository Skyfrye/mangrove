// Ported from Ignition's DilihKeymap.cs, (c) 2026 zro, MIT License
//! DilihKeymap.cs: the engine's keymap, by situation, that the Controls window lists and changes in
//! place. For Mangrove the keymap is `bindings.ini` (the same file the in-game bindings read), with
//! the situations OnFoot, Aiming, Vehicle, Aircraft and Menu and the actions of
//! `larp_pc_icons::bindings::ACTIONS`. A change rewrites only its own line (its comment kept) and
//! every other line stays as written ([`bindings::set_keys`] / [`bindings::set_setting`]); the file is
//! written atomically. There is no download: the package's stock file comes from
//! [`bindings::DEFAULTS`] (`put_back_defaults`, "Put back the stock keys").

use std::path::Path;

use larp_pc_icons::bindings::{self, ActionKeys, Context, SettingInfo};

use crate::play::launcher::ini::write_atomic;

/// One action of the keymap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub section: &'static str,
    pub action: &'static str,
    /// Comma separated key names, nothing for none.
    pub keys: String,
}

impl Binding {
    pub fn id(&self) -> String {
        format!("{}/{}", self.section, self.action)
    }
}

/// The situations in the keymap's order and what each is called.
pub fn situations() -> Vec<(&'static str, &'static str)> {
    Context::ALL.iter().map(|c| (c.section(), c.label())).collect()
}

fn text_of(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

/// The actions of the keymap with their keys, the defaults and the icon each shows.
pub fn actions(path: &Path) -> Result<Vec<ActionKeys>, String> {
    bindings::actions_in(&text_of(path)?)
}

/// The key lines of the keymap, by situation.
pub fn read(path: &Path) -> Result<Vec<Binding>, String> {
    Ok(actions(path)?.into_iter().map(|a| Binding { section: a.context.section(), action: a.name, keys: a.current.join(", ") }).collect())
}

/// The settings (mouse sensitivity, sprint mode and the like) as a page shows them.
pub fn settings(path: &Path) -> Result<Vec<SettingInfo>, String> {
    bindings::settings_in(&text_of(path)?)
}

/// A setting's value (`mouse` in the C#: sensitivity, invert), or None.
pub fn mouse_setting(path: &Path, name: &str) -> Option<String> {
    bindings::read(&text_of(path).ok()?).ok()?.setting(name).map(str::to_owned)
}

/// Writes new keys (by [`Binding::id`] or [`bindings::action_id`]) and settings into the file, each line in
/// place. The whole new text is checked as the engine reads it first; a refusal leaves the file as it was.
/// Nothing is written when nothing changes; the first time something is, the old file is kept as
/// `bindings.ini.bak` (once: a later save does not replace it).
pub fn write(path: &Path, keys: &[(String, String)], settings: &[(String, String)]) -> Result<(), String> {
    let old = text_of(path)?;
    let mut text = old.clone();
    for (id, value) in keys {
        let a = bindings::action(&id.replace('/', ".")).ok_or_else(|| format!("no action {id}"))?;
        let list = parse_keys(value)?;
        text = bindings::set_keys(&text, Some(a.context), a.name, &list);
    }
    for (name, value) in settings {
        if !bindings::SETTINGS.contains(&name.as_str()) {
            return Err(format!("no setting {name}"));
        }
        text = bindings::set_setting(&text, name, value);
    }
    bindings::read(&text).map_err(|e| format!("not written, the result is not a valid keymap: {e}"))?;
    if text == old {
        return Ok(());
    }
    backup_once(path)?;
    write_atomic(path, text.as_bytes()).map_err(|e| e.to_string())
}

/// The file as it was, kept beside it as `bindings.ini.bak` the first time it is changed.
pub fn backup_once(path: &Path) -> Result<(), String> {
    let bak = path.with_extension("ini.bak");
    if path.is_file() && !bak.exists() {
        std::fs::copy(path, &bak).map_err(|e| format!("could not keep {} as {}: {e}", path.display(), bak.display()))?;
    }
    Ok(())
}

/// "W, Up, Shift+X" as keys and combos the engine reads; an unknown name is refused.
pub fn parse_keys(text: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let e = bindings::Entry::parse(part).map_err(|e| format!("no key called {part}: {e}"))?;
        out.push(e.name());
    }
    Ok(out)
}

/// A key as the Controls window captures it (a virtual-key code), in the engine's name. The
/// engine reads one name for either Shift, Ctrl or Alt.
pub fn key_name(vk: u8) -> String {
    bindings::key_name(vk)
}

/// The action's name as the list shows it: "MoveUp" as "Move forward" (the title's own label).
pub fn action_label(id: &str) -> String {
    bindings::action(id).map_or_else(|| id.to_owned(), |a| a.label.to_owned())
}

/// The stock keymap written over the file (the old one kept as `bindings.ini.bak`, once).
pub fn put_back_defaults(path: &Path) -> Result<(), String> {
    backup_once(path)?;
    write_atomic(path, bindings::DEFAULTS.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn a_change_rewrites_its_own_line_and_the_file_stays_valid() {
        let dir = temp("keymap");
        let f = dir.join("bindings.ini");
        put_back_defaults(&f).unwrap();
        let before = read(&f).unwrap();
        assert!(!before.is_empty());
        let first = &bindings::ACTIONS[0];
        let id = bindings::action_id(first);
        write(&f, &[(id.clone(), "F7, Up".to_owned())], &[]).unwrap();
        let after = read(&f).unwrap();
        let b = after.iter().find(|b| b.id().eq_ignore_ascii_case(&id) || (b.section == first.context.section() && b.action == first.name)).unwrap();
        assert!(b.keys.contains("F7"));
        assert_eq!(before.len(), after.len());
        assert!(write(&f, &[(id, "Nonsense".to_owned())], &[]).is_err());
        assert!(write(&f, &[("Nope/none".to_owned(), "A".to_owned())], &[]).is_err());
        assert_eq!(parse_keys("w, Up").unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_combo_is_written_in_place_with_everything_else_kept_and_the_old_file_backed_up_once() {
        let dir = temp("keymap-combo");
        let f = dir.join("bindings.ini");
        let original = "# mine\nSensitivity = 0.2   # slow\n[OnFoot]\nA = Space   # jump\nX = R\n[Vehicle]\n# cars\nA = Space\n";
        std::fs::write(&f, original).unwrap();
        write(&f, &[("OnFoot.A".into(), "Space, shift+x".into()), ("OnFoot/X".into(), "Ctrl+Mouse4".into())], &[]).unwrap();
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("A = Space, Shift+X   # jump"), "{text}");
        assert!(text.contains("X = Ctrl+Mouse4"));
        for keep in ["# mine", "Sensitivity = 0.2   # slow", "# cars", "[Vehicle]\n# cars\nA = Space"] {
            assert!(text.contains(keep), "{keep}");
        }
        assert_eq!(std::fs::read_to_string(dir.join("bindings.ini.bak")).unwrap(), original);
        // A second save does not replace the backup; saving the same again writes nothing.
        write(&f, &[("OnFoot.X".into(), "Ctrl+Mouse5".into())], &[]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("bindings.ini.bak")).unwrap(), original);
        let before = std::fs::read_to_string(&f).unwrap();
        write(&f, &[("OnFoot.X".into(), "Ctrl+Mouse5".into())], &[]).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), before);
        // The result reads, as combos; no temp file is left behind.
        let b = bindings::read(&before).unwrap();
        assert_eq!(b.chords(Context::OnFoot, "X").len(), 1);
        assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        assert!(write(&f, &[("OnFoot.X".into(), "Shift+".into())], &[]).is_err());
        assert!(parse_keys("w, Ctrl + Alt + k").unwrap() == ["W", "Ctrl+Alt+K"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_situations_are_the_engines() {
        assert_eq!(situations().len(), Context::ALL.len());
    }
}
