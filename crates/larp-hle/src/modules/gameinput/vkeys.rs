//! VIctory's scripted keys, for the VIrage benchmark (user 12-13): `VICTORY_KEYS`
//! (`<seconds>:<key>[,<seconds>:<key>]`, seconds since the process started) and
//! `VICTORY_KEYS_FILE`, a file the benchmark appends lines to while the game runs:
//! `<key> <hold seconds> <delay seconds>`, the delay from the line before's press
//! (the first from when the line was read). Played on pad slot 0 as the keyboard's
//! default bindings would: Enter A, Escape B, Space X, W A S D the left stick,
//! I J K L (and the arrows) the right stick. Unknown keys are logged and skipped.
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{A, B, PadState, Source, X};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Key {
    Button(u32),
    /// Stick (0 left, 1 right), x, y.
    Stick(usize, f32, f32),
}

fn key(name: &str) -> Option<Key> {
    Some(match name.trim().to_ascii_uppercase().as_str() {
        "ENTER" | "RETURN" => Key::Button(A),
        "ESCAPE" | "ESC" | "BACKSPACE" => Key::Button(B),
        "SPACE" => Key::Button(X),
        "W" => Key::Stick(0, 0.0, 1.0),
        "S" => Key::Stick(0, 0.0, -1.0),
        "A" => Key::Stick(0, -1.0, 0.0),
        "D" => Key::Stick(0, 1.0, 0.0),
        "I" | "UP" => Key::Stick(1, 0.0, 1.0),
        "K" | "DOWN" => Key::Stick(1, 0.0, -1.0),
        "J" | "LEFT" => Key::Stick(1, -1.0, 0.0),
        "L" | "RIGHT" => Key::Stick(1, 1.0, 0.0),
        _ => return None,
    })
}

struct Press {
    key: Key,
    from: Instant,
    until: Instant,
}

struct Keyed {
    host: Box<dyn Source>,
    started: Instant,
    presses: Vec<Press>,
    file: Option<(PathBuf, u64, String)>,
    /// When the last line's press began (the next line's delay counts from it).
    last: Option<Instant>,
}

impl Keyed {
    fn add(&mut self, name: &str, at: Instant, hold: Duration) {
        match key(name) {
            Some(key) => self.presses.push(Press { key, from: at, until: at + hold }),
            None => tracing::warn!("VICTORY_KEYS: key {name:?} has no binding here; skipped"),
        }
    }

    /// New whole lines of the keys file.
    fn read_file(&mut self) {
        let Some((path, done, partial)) = self.file.as_mut() else { return };
        let Ok(bytes) = std::fs::read(&*path) else { return };
        if (bytes.len() as u64) <= *done {
            return;
        }
        partial.push_str(&String::from_utf8_lossy(&bytes[*done as usize..]));
        *done = bytes.len() as u64;
        let mut lines = Vec::new();
        while let Some(end) = partial.find('\n') {
            lines.push(partial[..end].trim().to_owned());
            partial.drain(..=end);
        }
        let now = Instant::now();
        for line in lines.into_iter().filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let mut parts = line.split_whitespace();
            let (Some(name), hold, delay) = (parts.next(), parts.next(), parts.next()) else { continue };
            let secs = |v: Option<&str>, or: f64| v.and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(or);
            let at = self.last.filter(|l| *l > now - Duration::from_secs(1)).unwrap_or(now) + Duration::from_secs_f64(secs(delay, 0.0));
            self.last = Some(at);
            self.add(name, at, Duration::from_secs_f64(secs(hold, 0.15)));
        }
    }

    fn over(&mut self, mut pad: PadState) -> PadState {
        let now = Instant::now();
        self.presses.retain(|p| p.until > now);
        for p in self.presses.iter().filter(|p| p.from <= now) {
            match p.key {
                Key::Button(b) => pad.buttons |= b,
                Key::Stick(0, x, y) => (pad.left_x, pad.left_y) = (x, y),
                Key::Stick(_, x, y) => (pad.right_x, pad.right_y) = (x, y),
            }
        }
        pad
    }
}

impl Source for Keyed {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        let host = self.host.pad(slot);
        if slot != 0 {
            return host;
        }
        self.read_file();
        Some(self.over(host.unwrap_or_default()))
    }
    fn keys(&mut self) -> Vec<super::KeyState> {
        self.host.keys()
    }
    fn rumbler(&self) -> super::Rumbler {
        self.host.rumbler()
    }
}

/// The host's input with `VICTORY_KEYS` / `VICTORY_KEYS_FILE` on slot 0; the host's alone
/// when neither is set.
pub(super) fn wrap(host: Box<dyn Source>) -> Box<dyn Source> {
    let keys = std::env::var("VICTORY_KEYS").ok().filter(|v| !v.trim().is_empty());
    let file = std::env::var_os("VICTORY_KEYS_FILE").filter(|p| !p.is_empty()).map(PathBuf::from);
    if keys.is_none() && file.is_none() {
        return host;
    }
    let started = super::script::started();
    let mut keyed = Keyed { host, started, presses: Vec::new(), file: file.clone().map(|p| (p, 0, String::new())), last: None };
    for item in keys.iter().flat_map(|k| k.split(',')) {
        match item.split_once(':') {
            Some((at, name)) if at.trim().parse::<f64>().is_ok_and(|s| s.is_finite() && s >= 0.0) => {
                let at = keyed.started + Duration::from_secs_f64(at.trim().parse().unwrap_or(0.0));
                keyed.add(name, at, Duration::from_millis(150));
            }
            _ => tracing::warn!("VICTORY_KEYS: {item:?} is not <seconds>:<key>; skipped"),
        }
    }
    tracing::info!(
        keys = keys.as_deref().unwrap_or(""),
        file = %file.as_ref().map(|f| f.display().to_string()).unwrap_or_default(),
        "VICTORY_KEYS: played on pad slot 0, which is connected from now on"
    );
    Box::new(keyed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_bound() {
        assert_eq!(key("Enter"), Some(Key::Button(A)));
        assert_eq!(key("j"), Some(Key::Stick(1, -1.0, 0.0)));
        assert_eq!(key("F13"), None);
    }
}
