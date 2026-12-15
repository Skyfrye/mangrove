// Ported from Ignition's Shell.cs, (c) 2026 zro, MIT License
//! Shell.cs: the launcher's small shared pieces. In C# these are drawn controls (Chip,
//! SegmentSwitch, BrandMark, SectionNav); drawing belongs to the UI agent's pages, so what is kept
//! here is their state and logic with the same names, plus what Ignition's shell read from files:
//! the logs. Logs are `<game>\mangrove-logs\play.log`, `play-prev.log` and `launcher.log`.

use super::Package;

/// The name the brand mark shows.
pub const BRAND: &str = "Mangrove";

/// A small pill: text, an optional badge and dot colour (as 0xRRGGBB), clickable or not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chip {
    pub text: String,
    pub badge: Option<String>,
    pub dot: Option<u32>,
    pub caps: bool,
    pub clickable: bool,
}

impl Chip {
    pub fn new(text: &str) -> Chip {
        Chip { text: text.to_owned(), ..Chip::default() }
    }
    /// The text as drawn (capitals when `caps`).
    pub fn shown(&self) -> String {
        if self.caps { self.text.to_uppercase() } else { self.text.clone() }
    }
}

/// A row of choices of which one is picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentSwitch {
    pub choices: Vec<String>,
    index: usize,
}

impl SegmentSwitch {
    pub fn new(choices: &[&str]) -> SegmentSwitch {
        SegmentSwitch { choices: choices.iter().map(|c| (*c).to_owned()).collect(), index: 0 }
    }
    pub fn index(&self) -> usize {
        self.index
    }
    /// Picks one; returns whether it changed (what `Changed` fired on).
    pub fn set_index(&mut self, i: usize) -> bool {
        if i >= self.choices.len() || i == self.index {
            return false;
        }
        self.index = i;
        true
    }
    pub fn current(&self) -> Option<&str> {
        self.choices.get(self.index).map(String::as_str)
    }
}

/// The page list: a look ("dashboard" is vertical) and the items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionNav {
    pub look: String,
    pub items: Vec<String>,
    current: usize,
}

impl SectionNav {
    pub fn new(look: &str, items: &[&str]) -> SectionNav {
        SectionNav { look: look.to_owned(), items: items.iter().map(|c| (*c).to_owned()).collect(), current: 0 }
    }
    pub fn vertical(&self) -> bool {
        self.look == "dashboard"
    }
    pub fn current(&self) -> usize {
        self.current
    }
    /// Shows a page; returns whether it changed (what `Picked` fired on).
    pub fn pick(&mut self, i: usize) -> bool {
        if i >= self.items.len() || i == self.current {
            return false;
        }
        self.current = i;
        true
    }
}

/// The logs the Logs page and the crash help read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Log {
    Play,
    PlayPrevious,
    Launcher,
}

impl Log {
    pub const ALL: [Log; 3] = [Log::Play, Log::PlayPrevious, Log::Launcher];
    pub fn file_name(self) -> &'static str {
        match self {
            Log::Play => "play.log",
            Log::PlayPrevious => "play-prev.log",
            Log::Launcher => "launcher.log",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Log::Play => "Last run",
            Log::PlayPrevious => "The run before",
            Log::Launcher => "Launcher",
        }
    }
}

pub fn log_path(pkg: &Package, log: Log) -> Option<std::path::PathBuf> {
    pkg.logs_dir().map(|d| d.join(log.file_name()))
}

/// The last `max_lines` lines of a log (lossy UTF-8; a log that cannot be read is empty).
pub fn tail(pkg: &Package, log: Log, max_lines: usize) -> Vec<String> {
    let Some(p) = log_path(pkg, log) else { return Vec::new() };
    let Ok(bytes) = std::fs::read(p) else { return Vec::new() };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(max_lines)..].iter().map(|l| (*l).to_owned()).collect()
}

/// Opens a log in the player's text editor.
pub fn open(pkg: &Package, log: Log) -> bool {
    match log_path(pkg, log).filter(|p| p.is_file()) {
        Some(p) => {
            crate::play::launcher::sys::open_text(&p.to_string_lossy());
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_report_changes_only() {
        let mut s = SegmentSwitch::new(&["Series X", "Series S"]);
        assert!(!s.set_index(0) && s.set_index(1) && !s.set_index(5));
        assert_eq!(s.current(), Some("Series S"));
        let mut n = SectionNav::new("dashboard", &["Home", "Mods"]);
        assert!(n.vertical() && n.pick(1) && !n.pick(1) && !n.pick(9));
        assert_eq!(Chip { text: "new".into(), caps: true, ..Chip::default() }.shown(), "NEW");
    }

    #[test]
    fn the_tail_of_a_log_is_read() {
        let root = super::super::temp("shell-log");
        let game = root.join("game");
        let logs = game.join(crate::play::LOG_FOLDER);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("play.log"), "a\nb\nc\n").unwrap();
        let pkg = Package::with(&root, Some(&game), &root.join("data"));
        assert_eq!(tail(&pkg, Log::Play, 2), ["b", "c"]);
        assert!(tail(&pkg, Log::Launcher, 2).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
