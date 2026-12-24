//! larp's mouse and keyboard bindings (`bindings.ini`, the file `LARP_MNK_BINDINGS` names, read by
//! `larp-hle`'s `gameinput/mnk.rs`), and the keys the PC key icons show.
//!
//! The keys are GTA V's PC keys on the title's **Default** control scheme (its Settings > Control
//! Scheme screen: A jump / climb, X melee, B crouch, Y interact, the left stick's click run, View
//! the map, RB cover, LB holster). The file is line-based: `Name = key, key` per pad button or
//! stick direction, settings lines (`Sensitivity = 0.135`), `#` comments. Lines above the first
//! `[section]` hold everywhere; a section ([`Context`]) changes the lines it names while the player
//! is there: `[OnFoot]`, `[Aiming]` (on foot with the aim held; else as on foot), `[Vehicle]` (any
//! seat of a car, bike or boat), `[Aircraft]` (at the controls of a plane or helicopter; else as in
//! a vehicle) and `[Menu]` (the title's menus, map and loading screens). `Name =` with no key: none
//! there.
//!
//! A key of a line may be a combo, `Shift+X` or `Ctrl+Alt+K` or `Ctrl+Mouse4` (modifiers Shift, Ctrl
//! and Alt, `LShift`.. for one side, then the key), mixed with single keys: `DpadLeft = Left,
//! Shift+X`. A combo fires when its last key goes down while its modifiers are held, and stays down
//! until that key is let go (a modifier let go first changes nothing: no stuck button). While a combo
//! is down its last key's single bindings in that context do nothing, so `X` and `Shift+X` can press
//! different buttons; X pressed without Shift presses X's, whatever Shift does after. A modifier bound
//! alone (`LS = Shift`) goes on working when it starts a combo. See [`Chord`], [`ChordState`].
//! A combo's PC key icon is its last key, unless the line has a single key to show.
//!
//! The icons ([`crate::keys`]) draw each pad button as one key ([`LAYOUT`]): A Space, B Ctrl, X R,
//! Y F, LB Tab, RB Q, LT the right mouse button and RT the left one, the stick clicks Shift and C,
//! Menu Esc, View M, the d-pad the arrows, the left stick W/A/S/D and the right one the mouse. One
//! drawing per button serves every context, so each icon's key presses its button everywhere but
//! in the few places GTA V's keys want otherwise ([`EXCEPTIONS`]: in a vehicle W / S are gas and
//! brake and the left button shoots; on menus Esc goes back). Those are larp's keys; a player's
//! own file has the icons show its keys instead ([`Layout::of`]: each button's first key on
//! foot), made again at the next start after a change. [`with_icon_keys`] makes the player's
//! file (or, without one, [`DEFAULTS`]) into one whose keys are the icons'; [`mismatches`] says
//! where a file and the icons differ (`larp run` says it at the start).

use std::collections::BTreeMap;

/// Where the player is, as the bindings tell keys apart (`[section]` names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Context {
    OnFoot,
    /// On foot, the aim held (a key of LT down).
    Aiming,
    /// Any seat of a car, bike or boat.
    Vehicle,
    /// At the controls of a plane or helicopter.
    Aircraft,
    /// The title's menus, map, pause and loading screens.
    Menu,
}

impl Context {
    pub const ALL: [Context; 5] = [
        Context::OnFoot,
        Context::Aiming,
        Context::Vehicle,
        Context::Aircraft,
        Context::Menu,
    ];

    /// The section's name in the file.
    pub fn section(self) -> &'static str {
        match self {
            Context::OnFoot => "OnFoot",
            Context::Aiming => "Aiming",
            Context::Vehicle => "Vehicle",
            Context::Aircraft => "Aircraft",
            Context::Menu => "Menu",
        }
    }

    /// As the player reads it.
    pub fn label(self) -> &'static str {
        match self {
            Context::OnFoot => "On foot",
            Context::Aiming => "Aiming",
            Context::Vehicle => "In a vehicle",
            Context::Aircraft => "Flying",
            Context::Menu => "Menus and map",
        }
    }

    pub fn parse(name: &str) -> Option<Context> {
        Context::ALL
            .into_iter()
            .find(|c| c.section().eq_ignore_ascii_case(name.trim()))
    }

    /// The section a line not in this one's is looked up in next (`None`: the shared lines).
    pub fn parent(self) -> Option<Context> {
        match self {
            Context::Aiming => Some(Context::OnFoot),
            Context::Aircraft => Some(Context::Vehicle),
            _ => None,
        }
    }

    /// Itself, then its parents, then the shared lines (`None`).
    pub fn chain(self) -> Vec<Option<Context>> {
        let mut out = vec![Some(self)];
        let mut at = self;
        while let Some(p) = at.parent() {
            out.push(Some(p));
            at = p;
        }
        out.push(None);
        out
    }

    /// Whether the run key (`Sprint`) acts here: on foot only.
    pub fn on_foot(self) -> bool {
        matches!(self, Context::OnFoot | Context::Aiming)
    }
}

/// The names on the left of a binding: the pad's buttons, the triggers, the left stick's four ways
/// (Move), the right stick's (Look, beside the mouse), `Sprint` (the run key, [`SprintMode`]),
/// `FirstPerson` (larp's: switches the game's own first-person view, no pad button) and
/// `RightStickDrag` / `LeftStickDrag` (larp's: held, the mouse moves that stick and the camera
/// holds, for the game's stick puzzles).
pub const NAMES: [&str; 28] = [
    "A",
    "B",
    "X",
    "Y",
    "LB",
    "RB",
    "LS",
    "RS",
    "Menu",
    "View",
    "DpadUp",
    "DpadDown",
    "DpadLeft",
    "DpadRight",
    "LT",
    "RT",
    "MoveLeft",
    "MoveRight",
    "MoveDown",
    "MoveUp",
    "LookLeft",
    "LookRight",
    "LookDown",
    "LookUp",
    "Sprint",
    "FirstPerson",
    "RightStickDrag",
    "LeftStickDrag",
];

/// Names that came after a stock file was first written beside the game: a file with no line of
/// one anywhere has the defaults' keys for it ([`Bindings::keys`]), those no line of the file
/// already holds.
const ADDED_LATER: [&str; 6] = ["RightStickDrag", "LeftStickDrag", "LookLeft", "LookRight", "LookDown", "LookUp"];

/// The settings lines (above the first section only).
pub const SETTINGS: [&str; 10] = [
    "ButtonPrompts",
    "Sensitivity",
    "AimSensitivity",
    "NativeAim",
    "InvertY",
    "MenuMouse",
    "SprintMode",
    "VehicleCamera",
    "EntryMouse",
    "StickDragRange",
];

/// The canonical spelling of a binding name.
pub fn name(n: &str) -> Option<&'static str> {
    NAMES
        .into_iter()
        .find(|b| b.eq_ignore_ascii_case(n.trim()))
}

fn setting_name(n: &str) -> Option<&'static str> {
    SETTINGS
        .into_iter()
        .find(|b| b.eq_ignore_ascii_case(n.trim()))
}

/// How the run key presses the pad (`SprintMode`): `click` the left stick clicked once as the
/// player starts moving (the title's Default scheme), `hold` (`holdls`) it held in while moving,
/// `tap` (`tapa`) A tapped over and over and `holda` A held (the Classic scheme's run).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SprintMode {
    #[default]
    Click,
    HoldLs,
    TapA,
    HoldA,
}

impl SprintMode {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "click" => Self::Click,
            "hold" | "holdls" => Self::HoldLs,
            "tap" | "tapa" => Self::TapA,
            "holda" => Self::HoldA,
            _ => return None,
        })
    }

    /// The pad button the run key presses.
    pub fn button(self) -> &'static str {
        match self {
            Self::Click | Self::HoldLs => "LS",
            Self::TapA | Self::HoldA => "A",
        }
    }
}

/// The named keys, by their virtual key codes (Windows'; `WheelUp` and `WheelDown` are the mouse
/// wheel as two pseudo keys, 0x0E and 0x0F, unassigned there). The first name of a code is the
/// one [`key_name`] gives.
const KEYS: &[(&str, u8)] = &[
    ("Mouse1", 1),
    ("Mouse2", 2),
    ("Mouse3", 4),
    ("Mouse4", 5),
    ("Mouse5", 6),
    ("WheelUp", 0x0E),
    ("WheelDown", 0x0F),
    ("Backspace", 0x08),
    ("Tab", 0x09),
    ("Enter", 0x0D),
    ("Shift", 0x10),
    ("Ctrl", 0x11),
    ("Alt", 0x12),
    ("Pause", 0x13),
    ("CapsLock", 0x14),
    ("Caps", 0x14),
    ("Esc", 0x1B),
    ("Space", 0x20),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Insert", 0x2D),
    ("Delete", 0x2E),
    ("Num0", 0x60),
    ("Num1", 0x61),
    ("Num2", 0x62),
    ("Num3", 0x63),
    ("Num4", 0x64),
    ("Num5", 0x65),
    ("Num6", 0x66),
    ("Num7", 0x67),
    ("Num8", 0x68),
    ("Num9", 0x69),
    ("NumMultiply", 0x6A),
    ("NumAdd", 0x6B),
    ("NumSubtract", 0x6D),
    ("NumDecimal", 0x6E),
    ("NumDivide", 0x6F),
    ("F1", 0x70),
    ("F2", 0x71),
    ("F3", 0x72),
    ("F4", 0x73),
    ("F5", 0x74),
    ("F6", 0x75),
    ("F7", 0x76),
    ("F8", 0x77),
    ("F9", 0x78),
    ("F10", 0x79),
    ("F11", 0x7A),
    ("F12", 0x7B),
    ("LShift", 0xA0),
    ("RShift", 0xA1),
    ("LCtrl", 0xA2),
    ("RCtrl", 0xA3),
    ("LAlt", 0xA4),
    ("RAlt", 0xA5),
    ("Semicolon", 0xBA),
    ("Equals", 0xBB),
    ("Comma", 0xBC),
    ("Minus", 0xBD),
    ("Period", 0xBE),
    ("Slash", 0xBF),
    ("Backquote", 0xC0),
    ("LBracket", 0xDB),
    ("Backslash", 0xDC),
    ("RBracket", 0xDD),
    ("Quote", 0xDE),
];

/// A key's virtual key code: a letter or digit, `0x..`, or one of [`KEYS`]' names (any case).
pub fn vk(name: &str) -> Option<u8> {
    let name = name.trim();
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(name.as_bytes()[0].to_ascii_uppercase());
    }
    if let Some(hex) = name
        .strip_prefix("0x")
        .or_else(|| name.strip_prefix("0X"))
    {
        return u8::from_str_radix(hex, 16)
            .ok()
            .filter(|v| *v > 0 && *v < 255);
    }
    KEYS.iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| *v)
}

/// The name a virtual key code is written as: a letter or digit, a name of [`KEYS`], else `0x..`.
pub fn key_name(vk: u8) -> String {
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return (vk as char).to_string();
    }
    KEYS.iter()
        .find(|(_, v)| *v == vk)
        .map_or_else(|| format!("0x{vk:02X}"), |(n, _)| (*n).to_string())
}

/// Every key name [`vk`] reads besides letters, digits and `0x..` codes.
pub fn key_names() -> impl Iterator<Item = &'static str> {
    KEYS.iter().map(|(n, _)| *n)
}

const LETTERS_DIGITS: [&str; 36] = [
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "A", "B", "C", "D", "E", "F", "G", "H", "I",
    "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
];

/// [`key_name`] for a key that has a name (`None`: a `0x..` code).
pub fn static_key_name(vk: u8) -> Option<&'static str> {
    match vk {
        b'0'..=b'9' => Some(LETTERS_DIGITS[usize::from(vk - b'0')]),
        b'A'..=b'Z' => Some(LETTERS_DIGITS[10 + usize::from(vk - b'A')]),
        _ => KEYS.iter().find(|(_, v)| *v == vk).map(|(n, _)| *n),
    }
}

/// Whether `vk` is a mouse button (`Mouse1`..`Mouse5`).
pub fn is_mouse_button(vk: u8) -> bool {
    matches!(vk, 1..=6)
}

/// Whether pressing one of the keys `a` and `b` can press the other's binding: the same key, or
/// Shift, Ctrl or Alt and one of its sides (`mnk.rs` reads the plain one as either side).
pub fn overlaps(a: u8, b: u8) -> bool {
    let family = |v: u8| match v {
        0x10 | 0xA0 | 0xA1 => Some(0x10),
        0x11 | 0xA2 | 0xA3 => Some(0x11),
        0x12 | 0xA4 | 0xA5 => Some(0x12),
        _ => None,
    };
    a == b || (family(a).is_some() && family(a) == family(b) && (a < 0x20 || b < 0x20))
}

/// Whether `v` is a modifier key (Shift, Ctrl or Alt, either side or not).
pub fn is_modifier(v: u8) -> bool {
    modifier_order(v).is_some()
}

/// A modifier's place in a combo's name: Ctrl, Alt, then Shift (`None`: not a modifier).
fn modifier_order(v: u8) -> Option<u8> {
    match v {
        0x11 | 0xA2 | 0xA3 => Some(0),
        0x12 | 0xA4 | 0xA5 => Some(1),
        0x10 | 0xA0 | 0xA1 => Some(2),
        _ => None,
    }
}

/// A key combination: modifiers held, then a key pressed (`Shift+X`, `Ctrl+Alt+K`, `Ctrl+Mouse4`;
/// `LShift` and `RShift` name one side, `Shift` either).
///
/// It fires when its last key (`key`) goes down while every modifier is held, and stays down until
/// that key is let go, whatever happens to the modifiers meanwhile ([`ChordState`]). `key` may be
/// a modifier itself (`Ctrl+Shift`: Shift pressed while Ctrl is held).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Chord {
    /// In the order the name writes them (Ctrl, Alt, Shift).
    pub mods: Vec<u8>,
    pub key: u8,
}

impl Chord {
    /// A combo of `mods` and `key`: at least one modifier, none twice (nor one that is `key`).
    pub fn new(mods: &[u8], key: u8) -> Result<Chord, String> {
        if mods.is_empty() {
            return Err("a combo needs a modifier (Shift, Ctrl or Alt) before its key".into());
        }
        let mut sorted: Vec<u8> = Vec::new();
        for &m in mods {
            if !is_modifier(m) {
                return Err(format!("{} is no modifier (Shift, Ctrl, Alt)", key_name(m)));
            }
            if sorted.iter().any(|o| overlaps(*o, m)) || overlaps(m, key) {
                return Err(format!("{} is in the combo twice", key_name(m)));
            }
            sorted.push(m);
        }
        sorted.sort_by_key(|m| (modifier_order(*m), *m));
        Ok(Chord { mods: sorted, key })
    }

    /// `Shift+X`: names of keys (any case) joined by `+`; the last one is the key, the others
    /// modifiers.
    pub fn parse(text: &str) -> Result<Chord, String> {
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let name = |p: &str| vk(p).ok_or_else(|| format!("{p} is no key"));
        let (last, mods) = parts.split_last().ok_or_else(|| "no key".to_string())?;
        if last.is_empty() || mods.iter().any(|m| m.is_empty()) {
            return Err(format!("{}: a key is missing beside a +", text.trim()));
        }
        let key = name(last)?;
        let mods = mods.iter().map(|m| name(m)).collect::<Result<Vec<_>, _>>()?;
        Chord::new(&mods, key)
    }

    /// How a file writes it: `Ctrl+Alt+K`.
    pub fn name(&self) -> String {
        let mut out = String::new();
        for m in &self.mods {
            out += &key_name(*m);
            out.push('+');
        }
        out + &key_name(self.key)
    }

    /// Whether every modifier is among `held` (the plain Shift, Ctrl and Alt read as either side).
    pub fn mods_held(&self, held: &[u8]) -> bool {
        self.mods.iter().all(|m| held.iter().any(|h| overlaps(*m, *h)))
    }
}

/// One key of a binding line: a single key or a [`Chord`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Entry {
    Key(u8),
    Chord(Chord),
}

impl Entry {
    /// `X` or `Shift+X` (a key name, or names joined by `+`).
    pub fn parse(text: &str) -> Result<Entry, String> {
        let t = text.trim();
        if t.contains('+') {
            return Chord::parse(t).map(Entry::Chord);
        }
        vk(t).map(Entry::Key).ok_or_else(|| format!("{t} is no key"))
    }

    /// The name a file writes.
    pub fn name(&self) -> String {
        match self {
            Entry::Key(k) => key_name(*k),
            Entry::Chord(c) => c.name(),
        }
    }

    /// The key that fires it: a single key, or a combo's last key.
    pub fn last_key(&self) -> u8 {
        match self {
            Entry::Key(k) => *k,
            Entry::Chord(c) => c.key,
        }
    }

    /// Whether pressing one of the two can press the other's binding as a pair of entries in one
    /// context: the same key (sides of Shift, Ctrl and Alt alike), or the same combo. A combo and
    /// its last key alone are no clash: the combo wins while its modifiers are held.
    pub fn clashes(&self, other: &Entry) -> bool {
        match (self, other) {
            (Entry::Key(a), Entry::Key(b)) => overlaps(*a, *b),
            (Entry::Chord(a), Entry::Chord(b)) => {
                overlaps(a.key, b.key)
                    && a.mods.len() == b.mods.len()
                    && a.mods.iter().all(|m| b.mods.iter().any(|n| overlaps(*m, *n)))
            }
            _ => false,
        }
    }
}

/// An entry as a file writes it, from any spelling of it (`shift + x`: `Shift+X`); `None`: not a
/// key or a combo.
pub fn entry_name(text: &str) -> Option<String> {
    Entry::parse(text).ok().map(|e| e.name())
}

/// Which combos are down: a combo is *latched* when its key goes down with its modifiers held (the
/// most specific one, when several fit: `Ctrl+Shift+X` over `Shift+X`), and stays until its key
/// is let go, whatever the modifiers do meanwhile. So a modifier let go first leaves the pad
/// button down until the key follows (it never sticks), and a combo wins over its key's own
/// binding for as long as it is latched ([`ChordState::blocks`]): that key's single bindings do
/// nothing from the press to the release, though the modifiers go away. A key pressed with the
/// modifiers not held presses its single bindings for as long as it is held; modifiers pressed
/// after it make no combo of it. A modifier that is itself bound alone (Shift: run) goes on
/// working as it is pressed and released, with or without a combo.
#[derive(Clone, Debug, Default)]
pub struct ChordState {
    latched: Vec<Chord>,
    /// The keys held at the last [`ChordState::step`].
    prev: Vec<u8>,
}

impl ChordState {
    /// A poll: `chords` are the combos of the context now, `held` the keys held now.
    pub fn step(&mut self, chords: &[Chord], held: &[u8]) {
        let down = |k: u8, set: &[u8]| set.iter().any(|h| overlaps(k, *h));
        self.latched.retain(|c| chords.contains(c) && down(c.key, held));
        let mut fresh: Vec<&Chord> = chords
            .iter()
            .filter(|c| {
                !self.latched.contains(c)
                    && down(c.key, held)
                    && !down(c.key, &self.prev)
                    && c.mods_held(held)
                    && !self.latched.iter().any(|l| overlaps(l.key, c.key))
            })
            .collect();
        // One key, several combos: the one with the most modifiers.
        let best = |key: u8, f: &[&Chord]| f.iter().filter(|c| overlaps(c.key, key)).map(|c| c.mods.len()).max();
        let keep: Vec<Chord> = fresh
            .iter()
            .filter(|c| best(c.key, &fresh) == Some(c.mods.len()))
            .map(|c| (*c).clone())
            .collect();
        fresh.clear();
        self.latched.extend(keep);
        self.prev = held.to_vec();
    }

    /// The combos [`ChordState::step`] would have latched, without taking the step.
    pub fn peek(&self, chords: &[Chord], held: &[u8]) -> Vec<Chord> {
        let mut next = self.clone();
        next.step(chords, held);
        next.latched
    }

    /// Whether `chord` is down.
    pub fn active(&self, chord: &Chord) -> bool {
        self.latched.contains(chord)
    }

    /// The combos down.
    pub fn latched(&self) -> &[Chord] {
        &self.latched
    }

    /// Whether a combo that is down has `key` as its last key: its single bindings are off.
    pub fn blocks(&self, key: u8) -> bool {
        self.latched.iter().any(|c| overlaps(c.key, key))
    }

    /// The state as it carries into a context with the combos `chords`: those of the combos down
    /// that it has go on, the others are gone.
    pub fn carried(&self, chords: &[Chord]) -> ChordState {
        ChordState {
            latched: self.latched.iter().filter(|c| chords.contains(c)).cloned().collect(),
            prev: self.prev.clone(),
        }
    }

    /// Forgets the combos down and the keys held (a reload of the bindings).
    pub fn clear(&mut self) {
        *self = ChordState::default();
    }
}

/// One binding line read: its section (`None`: the shared lines), name and keys (singles and
/// combos, in the order written).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub section: Option<Context>,
    pub name: &'static str,
    pub entries: Vec<Entry>,
}

impl Line {
    /// The single keys of the line.
    pub fn keys(&self) -> impl Iterator<Item = u8> + '_ {
        self.entries.iter().filter_map(|e| match e {
            Entry::Key(k) => Some(*k),
            Entry::Chord(_) => None,
        })
    }
}

/// A bindings file read: its settings and binding lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bindings {
    /// Settings lines: the canonical name and the value as written.
    pub settings: Vec<(&'static str, String)>,
    pub lines: Vec<Line>,
}

impl Bindings {
    /// A setting's value, the last line's.
    pub fn setting(&self, name: &str) -> Option<&str> {
        self.settings
            .iter()
            .rev()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The run key's mode (`SprintMode`; unset or unread: click).
    pub fn sprint_mode(&self) -> SprintMode {
        self.setting("SprintMode")
            .and_then(SprintMode::parse)
            .unwrap_or_default()
    }

    /// The entries (single keys and combos) of `name` in `ctx`: those of the first section on its
    /// [`Context::chain`] that has a line of that name (all its lines of that name), else none.
    /// `Sprint` has none off foot.
    pub fn entries(&self, ctx: Context, name: &str) -> Vec<Entry> {
        if name.eq_ignore_ascii_case("Sprint") && !ctx.on_foot() {
            return Vec::new();
        }
        for level in ctx.chain() {
            let mut found = false;
            let mut entries = Vec::new();
            for l in self
                .lines
                .iter()
                .filter(|l| l.section == level && l.name.eq_ignore_ascii_case(name))
            {
                found = true;
                for e in &l.entries {
                    if !entries.contains(e) {
                        entries.push(e.clone());
                    }
                }
            }
            if found {
                return entries;
            }
        }
        if ADDED_LATER.iter().any(|n| n.eq_ignore_ascii_case(name))
            && !self.lines.iter().any(|l| l.name.eq_ignore_ascii_case(name))
        {
            let held = |k: u8| self.lines.iter().any(|l| l.keys().any(|o| overlaps(o, k)));
            return defaults()
                .entries(ctx, name)
                .into_iter()
                .filter(|e| !matches!(e, Entry::Key(k) if held(*k)))
                .collect();
        }
        Vec::new()
    }

    /// The single keys of `name` in `ctx` ([`Bindings::entries`] without the combos).
    pub fn keys(&self, ctx: Context, name: &str) -> Vec<u8> {
        self.entries(ctx, name)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Key(k) => Some(k),
                Entry::Chord(_) => None,
            })
            .collect()
    }

    /// The combos of `name` in `ctx`.
    pub fn chords(&self, ctx: Context, name: &str) -> Vec<Chord> {
        self.entries(ctx, name)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Chord(c) => Some(c),
                Entry::Key(_) => None,
            })
            .collect()
    }

    /// Every binding name with its keys in `ctx`.
    pub fn table(&self, ctx: Context) -> BTreeMap<&'static str, Vec<u8>> {
        NAMES
            .into_iter()
            .map(|n| (n, self.keys(ctx, n)))
            .collect()
    }

    /// The pad buttons and stick ways a key presses in `ctx`, by binding name (the run key as the
    /// button its mode presses).
    pub fn presses(&self, ctx: Context, vk: u8) -> Vec<&'static str> {
        let mode = self.sprint_mode();
        let mut out = Vec::new();
        for n in NAMES {
            if self.keys(ctx, n).iter().any(|k| overlaps(*k, vk)) {
                let n = if n == "Sprint" { mode.button() } else { n };
                if !out.contains(&n) {
                    out.push(n);
                }
            }
        }
        out
    }
}

/// Reads a bindings file as larp does: an unknown name, key, setting or section, or a line that is
/// none of them, refuses the whole file (`Err`: which line and what).
pub fn read(text: &str) -> Result<Bindings, String> {
    let mut b = Bindings::default();
    let mut section = None;
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let err = |why: &str| format!("line {}: {why}: {}", i + 1, raw.trim());
        if let Some(s) = line.strip_prefix('[') {
            let s = s.strip_suffix(']').ok_or_else(|| err("no ] after the section"))?;
            section = Some(Context::parse(s).ok_or_else(|| {
                err("no such section (OnFoot, Aiming, Vehicle, Aircraft, Menu)")
            })?);
            continue;
        }
        let (left, right) = line.split_once('=').ok_or_else(|| err("no ="))?;
        if let Some(s) = setting_name(left) {
            if section.is_some() {
                return Err(err("settings go above the first section"));
            }
            b.settings.push((s, right.trim().to_string()));
            continue;
        }
        let n = name(left).ok_or_else(|| err("no such button, stick way or setting"))?;
        let entries = right
            .split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(|k| Entry::parse(k).map_err(|e| err(&e)))
            .collect::<Result<Vec<_>, _>>()?;
        b.lines.push(Line {
            section,
            name: n,
            entries,
        });
    }
    Ok(b)
}

/// A bindings file's text with what does not read left out, and a line on each such place: for a
/// start, where there is no earlier map to keep and one bad line must not turn the keys off
/// (VODKA 0.9.0 #5182's idea). The readable keys of a list stay; a section that does not read
/// goes with its lines, as those would land in the section before it.
pub fn without_bad_lines(text: &str) -> (String, Vec<String>) {
    let (mut kept, mut said) = (String::new(), Vec::new());
    let (mut in_section, mut skip) = (false, false);
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        // (The line at its own place, so the message has its number.)
        let alone = |l: &str| read(&format!("{}{l}", "\n".repeat(i)));
        if line.starts_with('[') {
            match alone(raw) {
                Ok(_) => (in_section, skip) = (true, false),
                Err(e) => {
                    said.push(format!("{e} (its lines are left out too)"));
                    skip = true;
                }
            }
        }
        if skip {
            kept.push('\n');
            continue;
        }
        match alone(raw) {
            Ok(b) if b.settings.is_empty() || !in_section => kept.push_str(raw),
            Ok(_) => said.push(format!("line {}: settings go above the first section: {}", i + 1, raw.trim())),
            Err(e) => {
                said.push(e);
                if let Some((left, right)) = line.split_once('=')
                    && name(left).is_some()
                {
                    let keys: Vec<&str> = right.split(',').map(str::trim).filter(|k| !k.is_empty() && Entry::parse(k).is_ok()).collect();
                    if !keys.is_empty() {
                        kept.push_str(&format!("{left}= {}", keys.join(", ")));
                    }
                }
            }
        }
        kept.push('\n');
    }
    (kept, said)
}

/// [`DEFAULTS`] read.
fn defaults() -> &'static Bindings {
    static D: std::sync::OnceLock<Bindings> = std::sync::OnceLock::new();
    D.get_or_init(|| read(DEFAULTS).unwrap_or_default())
}

/// The defaults: GTA V's PC keys on the title's Default control scheme. Written beside the game
/// for the player at the first start (the launcher), and made the icons' way by [`with_icon_keys`].
pub const DEFAULTS: &str = "\
# larp's mouse and keyboard: GTA V's PC keys on the game's Default control scheme
# (Settings > Control Scheme > Default). One line per pad button or stick direction:
# `Name = key, key`. Keys: A-Z, 0-9, Space, Enter, Esc, Tab, Shift, Ctrl, Alt, Backspace,
# Up, Down, Left, Right, PageUp, PageDown, Home, End, Insert, Delete, CapsLock, Num0-Num9,
# F1-F12, Period, Comma, Minus, Equals, LShift/RShift/LCtrl/RCtrl/LAlt/RAlt, Mouse1 (left
# button) to Mouse5, WheelUp and WheelDown (one short press per notch), or a Windows virtual
# key code such as 0xA2. `Name =` with no key: nothing.
#
# The lines above the first [section] hold everywhere. A section changes the lines it names:
# [OnFoot] on foot, [Aiming] on foot with the aim held (else as on foot), [Vehicle] in any
# seat of a car, bike or boat, [Aircraft] at the controls of a plane or helicopter (else as in
# a vehicle), [Menu] on the game's menus, map, pause and loading screens.
#
# The mouse: NativeAim = 1 aims 1:1 through the game's own camera (AimSensitivity: radians per
# mouse count, 0.00005 to 0.05; InvertY = 1 swaps up and down); NativeAim = 0 moves the right
# stick, Sensitivity being its deflection per cursor pixel over 8 ms. MenuMouse = 1 shows the
# cursor on the game's menus and map: hover selects, left click selects, right click goes
# back, the wheel scrolls; on the map drag pans, the wheel zooms, a click sets a waypoint.
# VehicleCamera: auto (GTA V's PC way: the driving camera stays where the mouse put it for
# 1.5 s, then centres behind), on (the game's own centring) or off (it never centres).
# Getting into a vehicle (a carjack, a break-in at a locked door, its hotwire): without a
# controller the hotwire turns the right stick by itself, and the mouse looks around as
# anywhere. EntryMouse is no longer used. StickDragRange: how far the mouse
# moves (counts, 100 to 2000) from the stick's centre to its edge, there and for the
# RightStickDrag / LeftStickDrag keys below.
# ButtonPrompts: the button pictures the game shows: auto (keyboard keys without a controller,
# the Xbox buttons with one), keyboard or controller. Mouse, keyboard and controller all work
# whichever it is; a change shows at the next start.
ButtonPrompts = auto
Sensitivity = 0.135
NativeAim = 1
AimSensitivity = 0.0015
InvertY = 0
MenuMouse = 1
VehicleCamera = auto
EntryMouse = off
StickDragRange = 400
# Run: hold Shift while moving. The game runs on the left stick's click, which SprintMode
# presses: click (once as you start moving), hold (held in while moving).
SprintMode = click

MoveUp = W
MoveDown = S
MoveLeft = A
MoveRight = D
RT = Mouse1            # shoot
LT = Mouse2            # aim / interact
A = Space, Enter       # jump / climb (Enter: the phone's select and prompts)
B = Ctrl, Backspace    # crouch, hold: rest (Backspace: the phone's back)
X = R                  # melee
Y = F, E               # interact: enter a vehicle, pick up, talk
LB = Tab               # holster, hold: loadout
RB = Q                 # cover, hold: quick throw
LS = Shift             # (on foot: run, as Sprint below)
RS = C                 # look behind (hold)
Menu = Esc, P          # pause
View = M               # map
DpadUp = Up            # cellphone, hold: its app
DpadDown = Down, Z     # objective / minimap, hold: quick navigation
DpadLeft = Left        # radio, hold: radio menu
DpadRight = Right      # detonate explosives, hold: partner menu
# The right stick from keys, for puzzles without a mouse (a diagonal is the stick's rim).
LookLeft = J
LookRight = L
LookUp = I
LookDown = K
# Stick puzzles (a lock to pick, a slim jim, wires to hotwire, a reel): hold one and move the
# mouse; the stick stays where the mouse leaves it (circle it to turn the stick round), the
# camera holds, and letting go centres the stick.
RightStickDrag = Mouse5
LeftStickDrag = Mouse4

[OnFoot]
LS =
Sprint = Shift
FirstPerson = V        # first / third person (GTA V's next camera key; larp's, no pad button)

[Aiming]
DpadUp = Up, WheelUp       # zoom the scope in
DpadDown = Down, WheelDown # zoom the scope out
DpadLeft = Left, X, Mouse3 # switch shoulder (the game's D-pad Left while aiming)

[Vehicle]
# GTA V's driving: W and S are gas and brake / reverse, A and D steer, Space is the handbrake,
# the mouse looks around.
# MoveUp / MoveDown: the left stick's up and down, which a forklift's forks and a tow truck's
# arm read (GTA V's Num8 / Num5; PageUp / PageDown without a number pad). Not W and S:
# driving forward would raise the forks.
MoveUp = Num8, PageUp
MoveDown = Num5, PageDown
RT = W                 # accelerate
LT = S                 # brake / reverse
RB = Q, Mouse1         # shoot (the left button: GTA V's drive-by)
Y = F                  # exit the vehicle
LS = Shift, E          # horn / nitrous (E: GTA V's horn)
B = Ctrl, Backspace, H, X  # headlights (H), hold: duck (X)

[Aircraft]
# GTA V's flying: W and S throttle, A and D yaw, the number pad pitches and rolls.
MoveUp = Num8          # nose down
MoveDown = Num5        # nose up
MoveLeft = Num4        # roll left
MoveRight = Num6       # roll right
X = R, A               # yaw left
B = Ctrl, Backspace, D # yaw right
LS = Shift, G          # undercarriage (G: GTA V's landing gear)

[Menu]
# Enter selects, Esc and Backspace go back, P pauses and resumes, the mouse points.
B = Ctrl, Backspace, Esc
Menu = P
";

/// [`DEFAULTS`] before the shoulder switch keys in [Aiming] (X and Mouse3 beside Left, 12-11):
/// a file that is still this one is the player's stock file and takes the new defaults
/// ([`upgrade_stock`]).
const DEFAULTS_BEFORE_SHOULDER: &str = "\
# larp's mouse and keyboard: GTA V's PC keys on the game's Default control scheme
# (Settings > Control Scheme > Default). One line per pad button or stick direction:
# `Name = key, key`. Keys: A-Z, 0-9, Space, Enter, Esc, Tab, Shift, Ctrl, Alt, Backspace,
# Up, Down, Left, Right, PageUp, PageDown, Home, End, Insert, Delete, CapsLock, Num0-Num9,
# F1-F12, Period, Comma, Minus, Equals, LShift/RShift/LCtrl/RCtrl/LAlt/RAlt, Mouse1 (left
# button) to Mouse5, WheelUp and WheelDown (one short press per notch), or a Windows virtual
# key code such as 0xA2. `Name =` with no key: nothing.
#
# The lines above the first [section] hold everywhere. A section changes the lines it names:
# [OnFoot] on foot, [Aiming] on foot with the aim held (else as on foot), [Vehicle] in any
# seat of a car, bike or boat, [Aircraft] at the controls of a plane or helicopter (else as in
# a vehicle), [Menu] on the game's menus, map, pause and loading screens.
#
# The mouse: NativeAim = 1 aims 1:1 through the game's own camera (AimSensitivity: radians per
# mouse count, 0.00005 to 0.05; InvertY = 1 swaps up and down); NativeAim = 0 moves the right
# stick, Sensitivity being its deflection per cursor pixel over 8 ms. MenuMouse = 1 shows the
# cursor on the game's menus and map: hover selects, left click selects, right click goes
# back, the wheel scrolls; on the map drag pans, the wheel zooms, a click sets a waypoint.
# VehicleCamera: auto (GTA V's PC way: the driving camera stays where the mouse put it for
# 1.5 s, then centres behind), on (the game's own centring) or off (it never centres).
# Getting into a vehicle (a carjack, a break-in at a locked door, its hotwire): without a
# controller the hotwire turns the right stick by itself, and the mouse looks around as
# anywhere. EntryMouse is no longer used. StickDragRange: how far the mouse
# moves (counts, 100 to 2000) from the stick's centre to its edge, there and for the
# RightStickDrag / LeftStickDrag keys below.
# ButtonPrompts: the button pictures the game shows: auto (keyboard keys without a controller,
# the Xbox buttons with one), keyboard or controller. Mouse, keyboard and controller all work
# whichever it is; a change shows at the next start.
ButtonPrompts = auto
Sensitivity = 0.135
NativeAim = 1
AimSensitivity = 0.0015
InvertY = 0
MenuMouse = 1
VehicleCamera = auto
EntryMouse = off
StickDragRange = 400
# Run: hold Shift while moving. The game runs on the left stick's click, which SprintMode
# presses: click (once as you start moving), hold (held in while moving).
SprintMode = click

MoveUp = W
MoveDown = S
MoveLeft = A
MoveRight = D
RT = Mouse1            # shoot
LT = Mouse2            # aim / interact
A = Space, Enter       # jump / climb (Enter: the phone's select and prompts)
B = Ctrl, Backspace    # crouch, hold: rest (Backspace: the phone's back)
X = R                  # melee
Y = F, E               # interact: enter a vehicle, pick up, talk
LB = Tab               # holster, hold: loadout
RB = Q                 # cover, hold: quick throw
LS = Shift             # (on foot: run, as Sprint below)
RS = C                 # look behind (hold)
Menu = Esc, P          # pause
View = M               # map
DpadUp = Up            # cellphone, hold: its app
DpadDown = Down, Z     # objective / minimap, hold: quick navigation
DpadLeft = Left        # radio, hold: radio menu
DpadRight = Right      # detonate explosives, hold: partner menu
# The right stick from keys, for puzzles without a mouse (a diagonal is the stick's rim).
LookLeft = J
LookRight = L
LookUp = I
LookDown = K
# Stick puzzles (a lock to pick, a slim jim, wires to hotwire, a reel): hold one and move the
# mouse; the stick stays where the mouse leaves it (circle it to turn the stick round), the
# camera holds, and letting go centres the stick.
RightStickDrag = Mouse5
LeftStickDrag = Mouse4

[OnFoot]
LS =
Sprint = Shift
FirstPerson = V        # first / third person (GTA V's next camera key; larp's, no pad button)

[Aiming]
DpadUp = Up, WheelUp       # zoom the scope in
DpadDown = Down, WheelDown # zoom the scope out

[Vehicle]
# GTA V's driving: W and S are gas and brake / reverse, A and D steer, Space is the handbrake,
# the mouse looks around.
# MoveUp / MoveDown: the left stick's up and down, which a forklift's forks and a tow truck's
# arm read (GTA V's Num8 / Num5; PageUp / PageDown without a number pad). Not W and S:
# driving forward would raise the forks.
MoveUp = Num8, PageUp
MoveDown = Num5, PageDown
RT = W                 # accelerate
LT = S                 # brake / reverse
RB = Q, Mouse1         # shoot (the left button: GTA V's drive-by)
Y = F                  # exit the vehicle
LS = Shift, E          # horn / nitrous (E: GTA V's horn)
B = Ctrl, Backspace, H, X  # headlights (H), hold: duck (X)

[Aircraft]
# GTA V's flying: W and S throttle, A and D yaw, the number pad pitches and rolls.
MoveUp = Num8          # nose down
MoveDown = Num5        # nose up
MoveLeft = Num4        # roll left
MoveRight = Num6       # roll right
X = R, A               # yaw left
B = Ctrl, Backspace, D # yaw right
LS = Shift, G          # undercarriage (G: GTA V's landing gear)

[Menu]
# Enter selects, Esc and Backspace go back, P pauses and resumes, the mouse points.
B = Ctrl, Backspace, Esc
Menu = P
";

/// The defaults before the forks keys (build 17): the left stick's up and down unbound in a
/// vehicle.
const DEFAULTS_BEFORE_FORKS: &str = "\
# larp's mouse and keyboard: GTA V's PC keys on the game's Default control scheme
# (Settings > Control Scheme > Default). One line per pad button or stick direction:
# `Name = key, key`. Keys: A-Z, 0-9, Space, Enter, Esc, Tab, Shift, Ctrl, Alt, Backspace,
# Up, Down, Left, Right, PageUp, PageDown, Home, End, Insert, Delete, CapsLock, Num0-Num9,
# F1-F12, Period, Comma, Minus, Equals, LShift/RShift/LCtrl/RCtrl/LAlt/RAlt, Mouse1 (left
# button) to Mouse5, WheelUp and WheelDown (one short press per notch), or a Windows virtual
# key code such as 0xA2. `Name =` with no key: nothing.
#
# The lines above the first [section] hold everywhere. A section changes the lines it names:
# [OnFoot] on foot, [Aiming] on foot with the aim held (else as on foot), [Vehicle] in any
# seat of a car, bike or boat, [Aircraft] at the controls of a plane or helicopter (else as in
# a vehicle), [Menu] on the game's menus, map, pause and loading screens.
#
# The mouse: NativeAim = 1 aims 1:1 through the game's own camera (AimSensitivity: radians per
# mouse count, 0.00005 to 0.05; InvertY = 1 swaps up and down); NativeAim = 0 moves the right
# stick, Sensitivity being its deflection per cursor pixel over 8 ms. MenuMouse = 1 shows the
# cursor on the game's menus and map: hover selects, left click selects, right click goes
# back, the wheel scrolls; on the map drag pans, the wheel zooms, a click sets a waypoint.
# VehicleCamera: auto (GTA V's PC way: the driving camera stays where the mouse put it for
# 1.5 s, then centres behind), on (the game's own centring) or off (it never centres).
# Getting into a vehicle (a carjack, a break-in at a locked door, its hotwire): without a
# controller the hotwire turns the right stick by itself, and the mouse looks around as
# anywhere. EntryMouse is no longer used. StickDragRange: how far the mouse
# moves (counts, 100 to 2000) from the stick's centre to its edge, there and for the
# RightStickDrag / LeftStickDrag keys below.
# ButtonPrompts: the button pictures the game shows: auto (keyboard keys without a controller,
# the Xbox buttons with one), keyboard or controller. Mouse, keyboard and controller all work
# whichever it is; a change shows at the next start.
ButtonPrompts = auto
Sensitivity = 0.135
NativeAim = 1
AimSensitivity = 0.0015
InvertY = 0
MenuMouse = 1
VehicleCamera = auto
EntryMouse = off
StickDragRange = 400
# Run: hold Shift while moving. The game runs on the left stick's click, which SprintMode
# presses: click (once as you start moving), hold (held in while moving).
SprintMode = click

MoveUp = W
MoveDown = S
MoveLeft = A
MoveRight = D
RT = Mouse1            # shoot
LT = Mouse2            # aim / interact
A = Space, Enter       # jump / climb (Enter: the phone's select and prompts)
B = Ctrl, Backspace    # crouch, hold: rest (Backspace: the phone's back)
X = R                  # melee
Y = F, E               # interact: enter a vehicle, pick up, talk
LB = Tab               # holster, hold: loadout
RB = Q                 # cover, hold: quick throw
LS = Shift             # (on foot: run, as Sprint below)
RS = C                 # look behind (hold)
Menu = Esc, P          # pause
View = M               # map
DpadUp = Up            # cellphone, hold: its app
DpadDown = Down, Z     # objective / minimap, hold: quick navigation
DpadLeft = Left        # radio, hold: radio menu
DpadRight = Right      # detonate explosives, hold: partner menu
# The right stick from keys, for puzzles without a mouse (a diagonal is the stick's rim).
LookLeft = J
LookRight = L
LookUp = I
LookDown = K
# Stick puzzles (a lock to pick, a slim jim, wires to hotwire, a reel): hold one and move the
# mouse; the stick stays where the mouse leaves it (circle it to turn the stick round), the
# camera holds, and letting go centres the stick.
RightStickDrag = Mouse5
LeftStickDrag = Mouse4

[OnFoot]
LS =
Sprint = Shift
FirstPerson = V        # first / third person (GTA V's next camera key; larp's, no pad button)

[Aiming]
DpadUp = Up, WheelUp       # zoom the scope in
DpadDown = Down, WheelDown # zoom the scope out

[Vehicle]
# GTA V's driving: W and S are gas and brake / reverse, A and D steer, Space is the handbrake,
# the mouse looks around.
MoveUp =
MoveDown =
RT = W                 # accelerate
LT = S                 # brake / reverse
RB = Q, Mouse1         # shoot (the left button: GTA V's drive-by)
Y = F                  # exit the vehicle
LS = Shift, E          # horn / nitrous (E: GTA V's horn)
B = Ctrl, Backspace, H, X  # headlights (H), hold: duck (X)

[Aircraft]
# GTA V's flying: W and S throttle, A and D yaw, the number pad pitches and rolls.
MoveUp = Num8          # nose down
MoveDown = Num5        # nose up
MoveLeft = Num4        # roll left
MoveRight = Num6       # roll right
X = R, A               # yaw left
B = Ctrl, Backspace, D # yaw right
LS = Shift, G          # undercarriage (G: GTA V's landing gear)

[Menu]
# Enter selects, Esc and Backspace go back, P pauses and resumes, the mouse points.
B = Ctrl, Backspace, Esc
Menu = P
";

/// Each binding an icon stands for, and the key it shows (the drawings' numbers,
/// `Main_Button_N`, are [`crate::keys::SLOTS`]). The left stick's click is the run key on foot.
pub const LAYOUT: [(&str, &str); 20] = [
    ("A", "Space"),
    ("B", "Ctrl"),
    ("X", "R"),
    ("Y", "F"),
    ("LB", "Tab"),
    ("LT", "Mouse2"),
    ("RB", "Q"),
    ("RT", "Mouse1"),
    ("Menu", "Esc"),
    ("View", "M"),
    ("LS", "Shift"),
    ("RS", "C"),
    ("DpadUp", "Up"),
    ("DpadDown", "Down"),
    ("DpadLeft", "Left"),
    ("DpadRight", "Right"),
    ("MoveUp", "W"),
    ("MoveDown", "S"),
    ("MoveLeft", "A"),
    ("MoveRight", "D"),
];

/// Where an icon's key knowingly does not press its button (GTA V's keys there), with the reason:
/// in a vehicle W and S are gas and brake and the mouse buttons shoot (left) or rest (right), in
/// the air A and D yaw, on menus Esc goes back. A context's parent's exceptions hold in it too.
pub const EXCEPTIONS: [(Context, &str, &str); 7] = [
    (Context::Vehicle, "RT", "the left button shoots (RB); W accelerates"),
    (Context::Vehicle, "LT", "the right button rests; S brakes"),
    (Context::Vehicle, "MoveUp", "W accelerates (RT)"),
    (Context::Vehicle, "MoveDown", "S brakes / reverses (LT)"),
    (Context::Aircraft, "MoveLeft", "A yaws left (X); Num4 rolls"),
    (Context::Aircraft, "MoveRight", "D yaws right (B); Num6 rolls"),
    (Context::Menu, "Menu", "Esc goes back (B); P pauses and resumes"),
];

/// Whether the icon of `button` knowingly does not hold in `ctx`.
pub fn excepted(ctx: Context, button: &str) -> bool {
    ctx.chain().into_iter().flatten().any(|c| {
        EXCEPTIONS
            .iter()
            .any(|(e, b, _)| *e == c && b.eq_ignore_ascii_case(button))
    })
}

/// The key an icon shows for `name` in `ctx` ([`LAYOUT`]'s), when it holds there: the run key
/// shows the left stick's click's (on foot, as its mode presses it).
pub fn icon_key(ctx: Context, name: &str, mode: SprintMode) -> Option<&'static str> {
    icon_key_in(&Layout::stock(), ctx, name, mode)
}

/// [`icon_key`] with the icons of `layout`.
pub fn icon_key_in(layout: &Layout, ctx: Context, name: &str, mode: SprintMode) -> Option<&'static str> {
    let button = if name.eq_ignore_ascii_case("Sprint") {
        if !ctx.on_foot() {
            return None;
        }
        mode.button()
    } else {
        name
    };
    if excepted(ctx, button) {
        return None;
    }
    layout.key(button)
}

/// The icon that holds `key` in `ctx` when it is not that of `name` (the button its line
/// presses): `(button, the icon's key)`. A made file keeps an icon's key on its own button only
/// ([`with_layout_keys`]), so binding it to `name` there would not hold.
pub fn icon_holding(
    layout: &Layout,
    ctx: Context,
    name: &str,
    key: &str,
    mode: SprintMode,
) -> Option<(&'static str, &'static str)> {
    let v = vk(key)?;
    let mine = pressed_by(name, mode);
    layout.0.iter().copied().find(|(b, k)| {
        !b.eq_ignore_ascii_case(mine) && vk(k).is_some_and(|w| overlaps(v, w)) && !excepted(ctx, b)
    })
}

/// The key each icon shows, by the binding it stands for, in [`LAYOUT`]'s order: larp's
/// ([`Layout::stock`]) or a player's own ([`Layout::of`]: what they bound, so the prompts show
/// their keys).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout(pub Vec<(&'static str, &'static str)>);

/// A made file's line ([`with_layout_keys`]) with the keys its icons show ([`Layout::signature`]).
pub const ICONS_LINE: &str = "# icons: ";

impl Layout {
    /// larp's own: [`LAYOUT`], the approved drawings.
    pub fn stock() -> Layout {
        Layout(LAYOUT.to_vec())
    }

    /// The icons a player's file `text` asks for (a former stock file: the defaults' keys;
    /// `None` or a file that does not read: [`Layout::stock`]): each button's first key on foot
    /// (the left stick's click: the run key's first, as its mode presses it), one key per icon (a
    /// key an earlier icon shows: that button's next one), the stock key where the button has
    /// none left, and keys without a name (`0x..`) passed over.
    pub fn of(text: Option<&str>) -> Layout {
        let upgraded = text.and_then(upgrade_stock);
        let base = upgraded.as_deref().or(text).unwrap_or(DEFAULTS);
        let Ok(b) = read(base) else {
            return Layout::stock();
        };
        let mode = b.sprint_mode();
        let mut out: Vec<(&'static str, &'static str)> = Vec::with_capacity(LAYOUT.len());
        for (button, stock) in LAYOUT {
            let mut keys = Vec::new();
            let run = mode.button() == button;
            if run && button == "LS" {
                keys.extend(b.keys(Context::OnFoot, "Sprint"));
            }
            keys.extend(b.keys(Context::OnFoot, button));
            if run && button != "LS" {
                keys.extend(b.keys(Context::OnFoot, "Sprint"));
            }
            let mut named: Vec<&'static str> = keys.into_iter().filter_map(static_key_name).collect();
            // A combo's icon is its last key, when the line has no single key to show.
            let mut chords = b.chords(Context::OnFoot, button);
            if run {
                chords.extend(b.chords(Context::OnFoot, "Sprint"));
            }
            named.extend(chords.iter().filter_map(|c| static_key_name(c.key)));
            let free = |k: &&str| {
                let v = vk(k).unwrap_or(0);
                !out.iter().any(|(_, o)| vk(o).is_some_and(|w| overlaps(v, w)))
            };
            let key = named
                .iter()
                .copied()
                .find(|k| free(k))
                .or_else(|| free(&stock).then_some(stock))
                .or_else(|| named.first().copied())
                .unwrap_or(stock);
            out.push((button, key));
        }
        Layout(out)
    }

    /// The key the icon of `button` shows.
    pub fn key(&self, button: &str) -> Option<&'static str> {
        self.0
            .iter()
            .find(|(b, _)| b.eq_ignore_ascii_case(button))
            .map(|(_, k)| *k)
    }

    pub fn is_stock(&self) -> bool {
        *self == Layout::stock()
    }

    /// `A=Space,B=Ctrl,...`: what a made file and an icons folder's manifest say.
    pub fn signature(&self) -> String {
        self.0
            .iter()
            .map(|(b, k)| format!("{b}={k}"))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// The layout a [`Layout::signature`] says (every button of [`LAYOUT`], named keys).
    pub fn parse(sig: &str) -> Option<Layout> {
        let mut out = Vec::with_capacity(LAYOUT.len());
        for part in sig.trim().split(',') {
            let (b, k) = part.split_once('=')?;
            let button = LAYOUT.iter().find(|(l, _)| l.eq_ignore_ascii_case(b.trim()))?.0;
            out.push((button, static_key_name(vk(k)?)?));
        }
        let all = LAYOUT.iter().all(|(b, _)| out.iter().any(|(o, _)| o == b));
        (all && out.len() == LAYOUT.len()).then_some(Layout(out))
    }

    /// The layout a made file says its icons show (`# icons:`); a made file without the line was
    /// made for [`Layout::stock`]. `None`: not a made file.
    pub fn from_made(text: &str) -> Option<Layout> {
        if !text.starts_with(MADE_HEADER) {
            return None;
        }
        Some(
            text.lines()
                .take(10)
                .find_map(|l| l.strip_prefix(ICONS_LINE))
                .and_then(Layout::parse)
                .unwrap_or_else(Layout::stock),
        )
    }
}

/// A player-facing action: a binding name in a context, as the title's Default scheme names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Action {
    pub context: Context,
    pub name: &'static str,
    pub label: &'static str,
}

const fn act(context: Context, name: &'static str, label: &'static str) -> Action {
    Action {
        context,
        name,
        label,
    }
}

/// The actions a keybinding page lists, by context (labels from the title's Control Scheme
/// screen, Default scheme).
pub const ACTIONS: &[Action] = &[
    act(Context::OnFoot, "MoveUp", "Move forward"),
    act(Context::OnFoot, "MoveDown", "Move back"),
    act(Context::OnFoot, "MoveLeft", "Move left"),
    act(Context::OnFoot, "MoveRight", "Move right"),
    act(Context::OnFoot, "Sprint", "Run"),
    act(Context::OnFoot, "A", "Jump / climb"),
    act(Context::OnFoot, "B", "Crouch (hold: rest)"),
    act(Context::OnFoot, "X", "Melee"),
    act(Context::OnFoot, "Y", "Interact / enter vehicle"),
    act(Context::OnFoot, "RT", "Shoot"),
    act(Context::OnFoot, "LT", "Aim / interact"),
    act(Context::OnFoot, "RB", "Cover (hold: quick throw)"),
    act(Context::OnFoot, "LB", "Holster (hold: loadout)"),
    act(Context::OnFoot, "RS", "Look behind"),
    act(Context::OnFoot, "View", "Map"),
    act(Context::OnFoot, "FirstPerson", "First / third person"),
    act(Context::OnFoot, "RightStickDrag", "Stick puzzle: mouse is the right stick (hold)"),
    act(Context::OnFoot, "LeftStickDrag", "Stick puzzle: mouse is the left stick (hold)"),
    act(Context::OnFoot, "LookLeft", "Right stick left (keys)"),
    act(Context::OnFoot, "LookRight", "Right stick right (keys)"),
    act(Context::OnFoot, "LookUp", "Right stick up (keys)"),
    act(Context::OnFoot, "LookDown", "Right stick down (keys)"),
    act(Context::OnFoot, "Menu", "Pause"),
    act(Context::OnFoot, "DpadUp", "Cellphone (hold: phone app)"),
    act(Context::OnFoot, "DpadDown", "Objective / minimap (hold: quick navigation)"),
    act(Context::OnFoot, "DpadLeft", "Radio (hold: radio menu)"),
    act(Context::OnFoot, "DpadRight", "Detonate explosives (hold: partner menu)"),
    act(Context::Aiming, "DpadUp", "Zoom scope in"),
    act(Context::Aiming, "DpadDown", "Zoom scope out"),
    act(Context::Aiming, "DpadLeft", "Switch shoulder"),
    act(Context::Vehicle, "RT", "Accelerate"),
    act(Context::Vehicle, "LT", "Brake / reverse"),
    act(Context::Vehicle, "MoveLeft", "Steer left"),
    act(Context::Vehicle, "MoveRight", "Steer right"),
    act(Context::Vehicle, "A", "Handbrake"),
    act(Context::Vehicle, "Y", "Exit vehicle"),
    act(Context::Vehicle, "RB", "Shoot"),
    act(Context::Vehicle, "X", "Melee"),
    act(Context::Vehicle, "B", "Headlights (hold: duck)"),
    act(Context::Vehicle, "LS", "Horn / nitrous"),
    act(Context::Vehicle, "RS", "Look behind"),
    act(Context::Vehicle, "DpadLeft", "Indicate left (hold: vehicle menu)"),
    act(Context::Vehicle, "DpadRight", "Indicate right"),
    act(Context::Vehicle, "DpadUp", "Cellphone (hold: interact)"),
    act(Context::Aircraft, "RT", "Throttle up"),
    act(Context::Aircraft, "LT", "Throttle down"),
    act(Context::Aircraft, "MoveUp", "Nose down"),
    act(Context::Aircraft, "MoveDown", "Nose up"),
    act(Context::Aircraft, "MoveLeft", "Roll left"),
    act(Context::Aircraft, "MoveRight", "Roll right"),
    act(Context::Aircraft, "X", "Yaw left"),
    act(Context::Aircraft, "B", "Yaw right"),
    act(Context::Aircraft, "LS", "Undercarriage"),
    act(Context::Menu, "A", "Select"),
    act(Context::Menu, "B", "Back"),
    act(Context::Menu, "Menu", "Pause / resume"),
    act(Context::Menu, "LB", "Previous tab"),
    act(Context::Menu, "RB", "Next tab"),
    act(Context::Menu, "DpadUp", "Up"),
    act(Context::Menu, "DpadDown", "Down"),
    act(Context::Menu, "DpadLeft", "Left"),
    act(Context::Menu, "DpadRight", "Right"),
];

/// An action's id (`set_binding`'s): `<section>.<name>`, as `Vehicle.RT`.
pub fn action_id(a: &Action) -> String {
    format!("{}.{}", a.context.section(), a.name)
}

/// The action of an id ([`action_id`]; any case).
pub fn action(id: &str) -> Option<&'static Action> {
    ACTIONS
        .iter()
        .find(|a| action_id(a).eq_ignore_ascii_case(id.trim()))
}

/// An action with its keys: the defaults', the file's, and the one its icon pins (`None`: none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionKeys {
    pub id: String,
    pub context: Context,
    pub name: &'static str,
    pub label: &'static str,
    pub defaults: Vec<String>,
    pub current: Vec<String>,
    /// The key the PC key icons show for it (kept on it while they are on).
    pub icon: Option<&'static str>,
}

/// Every action of [`ACTIONS`] with its keys in `file` (the file's text; unreadable: `Err`), and
/// the key its icon shows: a made file's icons ([`Layout::from_made`]), else larp's.
pub fn actions_in(file: &str) -> Result<Vec<ActionKeys>, String> {
    let layout = Layout::from_made(file).unwrap_or_else(Layout::stock);
    let defaults = read(DEFAULTS).map_err(|e| format!("larp's defaults: {e}"))?;
    let file = read(file)?;
    let names = |b: &Bindings, a: &Action| -> Vec<String> {
        b.entries(a.context, a.name)
            .iter()
            .map(Entry::name)
            .collect()
    };
    Ok(ACTIONS
        .iter()
        .map(|a| ActionKeys {
            id: action_id(a),
            context: a.context,
            name: a.name,
            label: a.label,
            defaults: names(&defaults, a),
            current: names(&file, a),
            icon: icon_key_in(&layout, a.context, a.name, file.sprint_mode()),
        })
        .collect())
}

/// A setting of the file as a page shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingInfo {
    /// Its name in the file ([`SETTINGS`]).
    pub name: &'static str,
    pub label: &'static str,
    /// As the file has it (unset: the default).
    pub value: String,
    pub default: String,
    /// The values it takes and what each does (empty: a number in `range`).
    pub choices: &'static [(&'static str, &'static str)],
    /// A number's least and most value and a page's step.
    pub range: Option<(f64, f64, f64)>,
    pub about: &'static str,
}

/// How a page shows each setting, in its order: (name, label, choices, range, about).
type SettingShown = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
    Option<(f64, f64, f64)>,
    &'static str,
);

const SETTINGS_SHOWN: [SettingShown; 9] = [
    (
        "ButtonPrompts",
        "On-screen buttons",
        &[
            ("auto", "Keyboard keys without a controller, Xbox buttons with one"),
            ("keyboard", "Keyboard and mouse keys"),
            ("controller", "Xbox controller buttons"),
        ],
        None,
        "The button pictures the game shows. Mouse, keyboard and controller all work whichever it is. Changes at the next start.",
    ),
    (
        "VehicleCamera",
        "Driving camera",
        &[
            ("auto", "Centres behind 1.5 s after the mouse stops (GTA V)"),
            ("on", "Centres at once (the game's own)"),
            ("off", "Stays where the mouse puts it"),
        ],
        None,
        "Where the camera goes after you look around with the mouse while driving or flying.",
    ),
    (
        "SprintMode",
        "Run key",
        &[
            ("click", "Hold to run (clicks the left stick as you start moving)"),
            ("hold", "Hold to run (holds the left stick's click in)"),
        ],
        None,
        "How the run key presses the left stick's click, the title's run.",
    ),
    (
        "AimSensitivity",
        "Mouse look speed",
        &[],
        Some((0.0002, 0.008, 0.0001)),
        "How far the camera turns per mouse count (radians).",
    ),
    (
        "InvertY",
        "Invert mouse up/down",
        &[("0", "Off"), ("1", "On")],
        None,
        "Moving the mouse forward looks down.",
    ),
    (
        "NativeAim",
        "Mouse aim",
        &[("1", "1:1 through the game's camera"), ("0", "As the right stick")],
        None,
        "Changes at the next start.",
    ),
    (
        "Sensitivity",
        "Stick-mode look speed",
        &[],
        Some((0.02, 0.5, 0.005)),
        "With Mouse aim as the right stick: its push per pixel the mouse moves.",
    ),
    (
        "MenuMouse",
        "Mouse cursor on menus and map",
        &[("1", "On"), ("0", "Off")],
        None,
        "Point and click on the game's menus; drag and zoom the map. Changes at the next start.",
    ),
    (
        "StickDragRange",
        "Stick puzzle mouse range",
        &[],
        Some((100.0, 2000.0, 50.0)),
        "Mouse counts from the stick's centre to its edge while the mouse moves a stick.",
    ),
];

/// Every setting with its value in `file` (the file's text; unreadable: `Err`).
pub fn settings_in(file: &str) -> Result<Vec<SettingInfo>, String> {
    let defaults = read(DEFAULTS).map_err(|e| format!("larp's defaults: {e}"))?;
    let file = read(file)?;
    Ok(SETTINGS_SHOWN
        .iter()
        .map(|&(name, label, choices, range, about)| {
            let default = defaults.setting(name).unwrap_or_default().to_string();
            let value = file.setting(name).map_or_else(|| default.clone(), str::to_string);
            // `EntryMouse = entry`, the default before build 16, reads as off.
            let value = match (name, value.trim().to_ascii_lowercase().as_str()) {
                ("EntryMouse", "entry" | "auto" | "on" | "1") => "off".to_string(),
                _ => value,
            };
            SettingInfo {
                name,
                label,
                value,
                default,
                choices,
                range,
                about,
            }
        })
        .collect())
}

/// One line of a file, for editing it line by line.
enum Edit {
    /// A comment, a blank line or a setting: kept as written.
    Other(String),
    Section(Option<Context>, String),
    Binding {
        section: Option<Context>,
        name: String,
        keys: Vec<String>,
        /// From its `#` on, if any.
        comment: String,
        original: String,
        changed: bool,
    },
}

fn edits(text: &str) -> Vec<Edit> {
    let mut section = None;
    text.lines()
        .map(|line| {
            let (content, comment) = line.find('#').map_or((line, ""), |i| line.split_at(i));
            let t = content.trim();
            if let Some(s) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = Context::parse(s);
                return Edit::Section(section, line.to_string());
            }
            match content.split_once('=') {
                Some((n, keys)) if name(n).is_some() => Edit::Binding {
                    section,
                    name: n.trim().to_string(),
                    keys: keys
                        .split(',')
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .map(str::to_string)
                        .collect(),
                    comment: comment.to_string(),
                    original: line.to_string(),
                    changed: false,
                },
                _ => Edit::Other(line.to_string()),
            }
        })
        .collect()
}

fn binding_text(name: &str, keys: &[String], comment: &str) -> String {
    let sep = if comment.is_empty() { "" } else { "   " };
    if keys.is_empty() {
        format!("{name} ={sep}{comment}")
    } else {
        format!("{name} = {}{sep}{comment}", keys.join(", "))
    }
}

fn write_edits(lines: &[Edit]) -> String {
    let mut text = String::new();
    for line in lines {
        match line {
            Edit::Other(s) | Edit::Section(_, s) => text += s,
            Edit::Binding {
                name,
                keys,
                comment,
                original,
                changed,
                ..
            } => {
                if *changed {
                    text += &binding_text(name, keys, comment.trim_start());
                } else {
                    text += original;
                }
            }
        }
        text.push('\n');
    }
    text
}

/// Where a new line of `section` goes: after the last line of that section that is not blank
/// (the shared lines: before the first section), or `None` when the file has no such section.
fn insert_at(lines: &[Edit], section: Option<Context>) -> Option<usize> {
    let mut current = None;
    let mut seen = section.is_none();
    let mut at = None;
    for (i, l) in lines.iter().enumerate() {
        match l {
            Edit::Section(s, _) => {
                current = *s;
                if current == section {
                    seen = true;
                    at = Some(i + 1);
                }
                if section.is_none() && at.is_none() {
                    at = Some(i);
                }
            }
            Edit::Other(s) if s.trim().is_empty() => {}
            _ if current == section => at = Some(i + 1),
            _ => {}
        }
    }
    if section.is_none() {
        return Some(at.unwrap_or(lines.len()));
    }
    seen.then(|| at.unwrap_or(lines.len()))
}

fn add_line(lines: &mut Vec<Edit>, section: Option<Context>, name: &str, keys: Vec<String>) {
    let line = Edit::Binding {
        section,
        name: name.to_string(),
        keys,
        comment: String::new(),
        original: String::new(),
        changed: true,
    };
    match insert_at(lines, section) {
        Some(i) => lines.insert(i, line),
        None => {
            let s = section.map_or("", Context::section);
            if lines
                .last()
                .is_some_and(|l| !matches!(l, Edit::Other(t) if t.trim().is_empty()))
            {
                lines.push(Edit::Other(String::new()));
            }
            lines.push(Edit::Section(section, format!("[{s}]")));
            lines.push(line);
        }
    }
}

/// `text` with the keys of `name` in `section` (`None`: the shared lines) set to `keys`: its
/// first line there rewritten (its comment kept), its other lines there dropped, or a line added
/// at the section's end (the section added at the file's end when it has none). Every other line
/// stays as written.
pub fn set_keys(text: &str, section: Option<Context>, name: &str, keys: &[String]) -> String {
    let mut lines = edits(text);
    let mut first = true;
    lines.retain_mut(|l| match l {
        Edit::Binding {
            section: s,
            name: n,
            keys: k,
            changed,
            ..
        } if *s == section && n.eq_ignore_ascii_case(name) => {
            if first {
                first = false;
                *k = keys.to_vec();
                *changed = true;
                true
            } else {
                false
            }
        }
        _ => true,
    });
    if first {
        add_line(&mut lines, section, name, keys.to_vec());
    }
    write_edits(&lines)
}

/// `text` with the setting `name` set to `value` (its line rewritten, or one added above the
/// first section).
pub fn set_setting(text: &str, name: &str, value: &str) -> String {
    let mut out = String::new();
    let mut done = false;
    let mut in_section = false;
    for line in text.lines() {
        let content = line.split('#').next().unwrap_or("").trim();
        if content.starts_with('[') {
            if !done {
                out += &format!("{name} = {value}\n");
                done = true;
            }
            in_section = true;
        }
        if !in_section
            && !done
            && content
                .split_once('=')
                .is_some_and(|(n, _)| n.trim().eq_ignore_ascii_case(name))
        {
            let comment = line.find('#').map_or("", |i| &line[i..]);
            let sep = if comment.is_empty() { "" } else { "   " };
            out += &format!("{name} = {value}{sep}{comment}\n");
            done = true;
            continue;
        }
        out += line;
        out.push('\n');
    }
    if !done {
        out += &format!("{name} = {value}\n");
    }
    out
}

/// The binding lines of larp's former stock files: CNF 67a25de's `bindings.ini`, the icons' former
/// defaults (A Shift, X Space, B R, LS Ctrl: GTA V's pad, not the title's Default scheme), and the
/// defaults before the first-person key (V and M both the map). A file whose bindings are exactly
/// one of them was never made the player's. The last: the defaults before the stick puzzles'
/// keys (the look keys, the stick drags).
const FORMER_STOCK: [&str; 6] = [
    "MoveUp = W\nMoveDown = S\nMoveLeft = A\nMoveRight = D\nSprint = Shift\nRT = Mouse1\n\
     LT = Mouse2\nA = Enter\nB = R, Backspace\nX = Space\nY = F\nLB = Tab\nRB = Q\nLS = Ctrl\n\
     RS = Mouse3\nMenu = Esc\nView = V\nDpadUp = Up\nDpadDown = Down\nDpadLeft = Left\n\
     DpadRight = Right\n",
    "MoveUp = W\nMoveDown = S\nMoveLeft = A\nMoveRight = D\nRT = Mouse1\nLT = Mouse2\n\
     A = Shift, Enter\nB = R, Backspace\nX = Space\nY = F\nLB = Tab\nRB = Q\nLS = Ctrl\nRS = C\n\
     Menu = Esc\nView = V\nDpadUp = Up\nDpadDown = Down\nDpadLeft = Left\nDpadRight = Right\n",
    "MoveUp = W\nMoveDown = S\nMoveLeft = A\nMoveRight = D\nRT = Mouse1\nLT = Mouse2\n\
     A = Space, Enter\nB = Ctrl, Backspace\nX = R\nY = F, E\nLB = Tab\nRB = Q\nLS = Shift\nRS = C\n\
     Menu = Esc, P\nView = V, M\nDpadUp = Up\nDpadDown = Down, Z\nDpadLeft = Left\nDpadRight = Right\n\
     [OnFoot]\nLS =\nSprint = Shift\n\
     [Aiming]\nDpadUp = Up, WheelUp\nDpadDown = Down, WheelDown\n\
     [Vehicle]\nMoveUp =\nMoveDown =\nRT = W\nLT = S\nRB = Q, Mouse1\nY = F\nLS = Shift, E\n\
     B = Ctrl, Backspace, H, X\n\
     [Aircraft]\nMoveUp = Num8\nMoveDown = Num5\nMoveLeft = Num4\nMoveRight = Num6\nX = R, A\n\
     B = Ctrl, Backspace, D\nLS = Shift, G\n\
     [Menu]\nB = Ctrl, Backspace, Esc\nMenu = P\n",
    "MoveUp = W\nMoveDown = S\nMoveLeft = A\nMoveRight = D\nRT = Mouse1\nLT = Mouse2\n\
     A = Space, Enter\nB = Ctrl, Backspace\nX = R\nY = F, E\nLB = Tab\nRB = Q\nLS = Shift\nRS = C\n\
     Menu = Esc, P\nView = M\nDpadUp = Up\nDpadDown = Down, Z\nDpadLeft = Left\nDpadRight = Right\n\
     [OnFoot]\nLS =\nSprint = Shift\nFirstPerson = V\n\
     [Aiming]\nDpadUp = Up, WheelUp\nDpadDown = Down, WheelDown\n\
     [Vehicle]\nMoveUp =\nMoveDown =\nRT = W\nLT = S\nRB = Q, Mouse1\nY = F\nLS = Shift, E\n\
     B = Ctrl, Backspace, H, X\n\
     [Aircraft]\nMoveUp = Num8\nMoveDown = Num5\nMoveLeft = Num4\nMoveRight = Num6\nX = R, A\n\
     B = Ctrl, Backspace, D\nLS = Shift, G\n\
     [Menu]\nB = Ctrl, Backspace, Esc\nMenu = P\n",
    DEFAULTS_BEFORE_FORKS,
    DEFAULTS_BEFORE_SHOULDER,
];

/// The bindings of a file as a set: (section, name, keys in order), each line once.
fn binding_set(b: &Bindings) -> Vec<(Option<Context>, &'static str, Vec<Entry>)> {
    let mut v: Vec<_> = b
        .lines
        .iter()
        .map(|l| (l.section, l.name, l.entries.clone()))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// When `text`'s bindings are a former stock file's ([`FORMER_STOCK`]), [`DEFAULTS`] with
/// `text`'s settings (the player's sensitivity and the like); else `None`.
pub fn upgrade_stock(text: &str) -> Option<String> {
    let b = read(text).ok()?;
    let mine = binding_set(&b);
    let stock = FORMER_STOCK
        .iter()
        .any(|s| read(s).is_ok_and(|s| binding_set(&s) == mine));
    if !stock {
        return None;
    }
    let mut out = DEFAULTS.to_string();
    for (n, v) in &b.settings {
        if read(&out).ok()?.setting(n) != Some(v.as_str()) {
            out = set_setting(&out, n, v);
        }
    }
    Some(out)
}

/// The button a line of `name` presses (the run key: its mode's).
fn pressed_by(name: &str, mode: SprintMode) -> &str {
    if name.eq_ignore_ascii_case("Sprint") {
        mode.button()
    } else {
        name
    }
}

/// A bindings file made for the icons, and what changed from the one it was made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewritten {
    pub text: String,
    /// One line per change, as `A: Space on`.
    pub changes: Vec<String>,
}

/// The first line of a file [`with_icon_keys`] made, before the source's name.
pub const MADE_HEADER: &str = "# Made by `larp pc-icons` from ";
/// The line of a made file that names the player's own file, when there is one.
pub const SOURCE_LINE: &str = "# source: ";

/// The player's own file a made file ([`with_icon_keys`]) names (`# source:`), if any.
pub fn made_from(text: &str) -> Option<&str> {
    if !text.starts_with(MADE_HEADER) {
        return None;
    }
    text.lines()
        .take(8)
        .find_map(|l| l.strip_prefix(SOURCE_LINE))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The bindings `user` (the player's file; `None`: [`DEFAULTS`]; a former stock file: the
/// defaults with its settings) with the keys of the icons it asks for ([`Layout::of`]): each one
/// on the button its icon stands for, in every context but its [`EXCEPTIONS`], and on no other
/// button there. `source` names the file in the header; `path`, when given, is written as its
/// `# source:` line (the file a keybinding page edits).
pub fn with_icon_keys(user: Option<&str>, source: &str, path: Option<&str>) -> Rewritten {
    with_layout_keys(user, source, path, &Layout::of(user))
}

/// [`with_icon_keys`] for the icons `layout` (those made at the start, while a change waits for
/// the next one), said in the made file (`# icons:`).
pub fn with_layout_keys(user: Option<&str>, source: &str, path: Option<&str>, layout: &Layout) -> Rewritten {
    let upgraded = user.and_then(upgrade_stock);
    let mut changes = Vec::new();
    if upgraded.is_some() {
        changes.push("larp's former stock keys: the new defaults, its settings kept".to_string());
    }
    let base = upgraded.as_deref().or(user).unwrap_or(DEFAULTS);
    let mode = read(base).map(|b| b.sprint_mode()).unwrap_or_default();
    let mut lines = edits(base);
    // An icon's key off every line of another button, where its icon holds.
    for line in &mut lines {
        let Edit::Binding {
            section,
            name,
            keys,
            changed,
            ..
        } = line
        else {
            continue;
        };
        let contexts: Vec<Context> = match section {
            Some(c) => vec![*c],
            None => Context::ALL.to_vec(),
        };
        let line_button = pressed_by(name, mode).to_string();
        keys.retain(|k| {
            let Some(v) = vk(k) else { return true };
            let theirs = layout.0.iter().find(|(b, key)| {
                !b.eq_ignore_ascii_case(&line_button)
                    && vk(key).is_some_and(|w| overlaps(v, w))
                    && contexts.iter().any(|c| !excepted(*c, b))
            });
            if let Some((b, key)) = theirs {
                changes.push(format!("{name}: {k} off ({b}'s icon shows {key})"));
                *changed = true;
            }
            theirs.is_none()
        });
    }
    // Each icon's key on its button: on the shared line, and on a section's line that overrides
    // it where the icon holds.
    for &(button, key) in &layout.0 {
        let want = vk(key);
        let has = |lines: &[Edit], section: Option<Context>, names: &[&str]| {
            lines.iter().any(|l| {
                matches!(l, Edit::Binding { section: s, name, keys, .. }
                    if *s == section
                        && names.iter().any(|n| n.eq_ignore_ascii_case(name))
                        && keys.iter().any(|k| {
                            vk(k) == want
                                || matches!(Entry::parse(k), Ok(Entry::Chord(c)) if Some(c.key) == want)
                        }))
            })
        };
        let overrides = |lines: &[Edit], section: Option<Context>, n: &str| {
            lines.iter().any(|l| {
                matches!(l, Edit::Binding { section: s, name, .. }
                    if *s == section && name.eq_ignore_ascii_case(n))
            })
        };
        // The names whose keys press this button (the run key's, on foot).
        let pressers: Vec<&str> = if button == mode.button() {
            vec![button, "Sprint"]
        } else {
            vec![button]
        };
        let mut targets: Vec<Option<Context>> = vec![None];
        for c in Context::ALL {
            if !excepted(c, button) && overrides(&lines, Some(c), button) {
                targets.push(Some(c));
            }
        }
        for section in targets {
            let satisfied = has(&lines, section, &pressers)
                || (section == Some(Context::OnFoot) || section == Some(Context::Aiming))
                    && pressers.len() > 1
                    && read(&write_edits(&lines))
                        .is_ok_and(|b| b.keys(Context::OnFoot, "Sprint").contains(&want.unwrap_or(0)));
            if satisfied {
                continue;
            }
            let where_ = section.map_or("".to_string(), |s| format!("[{}] ", s.section()));
            let first = lines.iter_mut().find(|l| {
                matches!(l, Edit::Binding { section: s, name, .. }
                    if *s == section && name.eq_ignore_ascii_case(button))
            });
            match first {
                Some(Edit::Binding { keys, changed, .. }) => {
                    keys.insert(0, key.to_string());
                    *changed = true;
                    changes.push(format!("{where_}{button}: {key} on"));
                }
                _ => {
                    add_line(&mut lines, section, button, vec![key.to_string()]);
                    changes.push(format!("{where_}{button} = {key}, a line of its own"));
                }
            }
        }
    }
    let source_line = path.map_or(String::new(), |p| format!("{SOURCE_LINE}{p}\n"));
    let mut text = format!(
        "{MADE_HEADER}{source}.\n\
         # The keys the PC key icons show, each on the button its icon stands for; every other\n\
         # line as it was there. Edit that file, not this one: `larp pc-icons` makes this one\n\
         # again from it.\n{source_line}{ICONS_LINE}{}\n",
        layout.signature()
    );
    text += &write_edits(&lines);
    Rewritten { text, changes }
}

/// Where the bindings `text` and the icons differ, one line each: a key an icon shows that is not
/// on its button or is on another one too, in a context where its icon holds (the contexts said
/// when not all of them), and a line larp would refuse (which turns the whole file off). Empty:
/// the keys do what the icons show. The icons: those a made file says ([`Layout::from_made`]),
/// else larp's.
pub fn mismatches(text: &str) -> Vec<String> {
    mismatches_with(text, &Layout::from_made(text).unwrap_or_else(Layout::stock))
}

/// [`mismatches`] against the icons `layout`.
pub fn mismatches_with(text: &str, layout: &Layout) -> Vec<String> {
    let b = match read(text) {
        Ok(b) => b,
        Err(e) => return vec![format!("{e}: larp refuses the file")],
    };
    let mode = b.sprint_mode();
    // Each finding with the contexts it holds in, in order.
    let mut found: Vec<(String, Vec<Context>)> = Vec::new();
    let mut note = |msg: String, c: Context| match found.iter_mut().find(|(m, _)| *m == msg) {
        Some((_, cs)) => cs.push(c),
        None => found.push((msg, vec![c])),
    };
    for c in Context::ALL {
        for &(button, key) in &layout.0 {
            if excepted(c, button) {
                continue;
            }
            let Some(want) = vk(key) else { continue };
            let mut on = b.keys(c, button).iter().any(|k| *k == want)
                || b.chords(c, button).iter().any(|ch| ch.key == want);
            if c.on_foot() && mode.button() == button {
                on |= b.keys(c, "Sprint").contains(&want)
                    || b.chords(c, "Sprint").iter().any(|ch| ch.key == want);
            }
            if !on {
                note(format!("{key} is not {button} (its icon shows {key})"), c);
            }
            for n in NAMES {
                let pressed = if n == "Sprint" { mode.button() } else { n };
                if pressed.eq_ignore_ascii_case(button) {
                    continue;
                }
                if b.keys(c, n).iter().any(|k| overlaps(*k, want)) {
                    note(format!("{key} is also {n} (the icons show it as {button})"), c);
                }
            }
        }
    }
    found
        .into_iter()
        .map(|(msg, cs)| {
            if cs.len() == Context::ALL.len() {
                msg
            } else {
                let at: Vec<&str> = cs.iter().map(|c| c.label()).collect();
                format!("{msg} [{}]", at.join(", "))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines of the header [`with_icon_keys`] writes without a source path.
    const HEADER_LINES: usize = 5;

    /// larp's own bindings.ini (CNF 67a25de), its keys and settings without its comments.
    const LARP: &str = "\
Sensitivity = 0.135
NativeAim = 1
AimSensitivity = 0.0015
InvertY = 0
MenuMouse = 1
MoveUp = W
MoveDown = S
MoveLeft = A
MoveRight = D
# Sprint: held while moving.
Sprint = Shift
SprintMode = click
RT = Mouse1
LT = Mouse2
A = Enter
B = R, Backspace
X = Space
Y = F
LB = Tab
RB = Q
LS = Ctrl
RS = Mouse3
Menu = Esc
View = V
DpadUp = Up
DpadDown = Down
DpadLeft = Left
DpadRight = Right
";

    fn names(v: &[u8]) -> Vec<String> {
        v.iter().map(|k| key_name(*k)).collect()
    }

    #[test]
    fn the_defaults_read_and_are_the_icons_keys() {
        let b = read(DEFAULTS).unwrap();
        assert!(mismatches(DEFAULTS).is_empty(), "{:?}", mismatches(DEFAULTS));
        assert_eq!(b.setting("VehicleCamera"), Some("auto"));
        assert_eq!(b.sprint_mode(), SprintMode::Click);
        let made = with_icon_keys(None, "larp's defaults", None);
        assert!(made.changes.is_empty(), "{:?}", made.changes);
        assert_eq!(made.text.lines().skip(HEADER_LINES).collect::<Vec<_>>(), DEFAULTS.lines().collect::<Vec<_>>());
    }

    #[test]
    fn contexts_fall_back_to_their_parents_then_the_shared_lines() {
        let b = read(DEFAULTS).unwrap();
        let k = |c, n| names(&b.keys(c, n));
        // On foot: GTA V's keys on the Default scheme.
        assert_eq!(k(Context::OnFoot, "A"), ["Space", "Enter"]);
        assert_eq!(k(Context::OnFoot, "B"), ["Ctrl", "Backspace"]);
        assert_eq!(k(Context::OnFoot, "X"), ["R"]);
        assert_eq!(k(Context::OnFoot, "Sprint"), ["Shift"]);
        assert!(k(Context::OnFoot, "LS").is_empty());
        assert_eq!(k(Context::OnFoot, "MoveUp"), ["W"]);
        // Aiming is on foot, the wheel zooming the scope.
        assert_eq!(k(Context::Aiming, "DpadUp"), ["Up", "WheelUp"]);
        assert_eq!(k(Context::Aiming, "Sprint"), ["Shift"]);
        assert_eq!(k(Context::Aiming, "A"), ["Space", "Enter"]);
        assert!(k(Context::OnFoot, "DpadUp") == ["Up"]);
        // Driving: W and S on the triggers, the stick's up and down (forks) on Num8 / Num5 and
        // PageUp / PageDown, no run key.
        assert_eq!(k(Context::Vehicle, "RT"), ["W"]);
        assert_eq!(k(Context::Vehicle, "LT"), ["S"]);
        assert_eq!(k(Context::Vehicle, "MoveUp"), ["Num8", "PageUp"]);
        assert_eq!(k(Context::Vehicle, "MoveDown"), ["Num5", "PageDown"]);
        assert_eq!(k(Context::Vehicle, "MoveLeft"), ["A"]);
        assert_eq!(k(Context::Vehicle, "A"), ["Space", "Enter"]);
        assert_eq!(k(Context::Vehicle, "RB"), ["Q", "Mouse1"]);
        assert!(k(Context::Vehicle, "Sprint").is_empty());
        // Flying: the vehicle's throttle, its own yaw and stick.
        assert_eq!(k(Context::Aircraft, "RT"), ["W"]);
        assert_eq!(k(Context::Aircraft, "X"), ["R", "A"]);
        assert_eq!(k(Context::Aircraft, "MoveLeft"), ["Num4"]);
        assert_eq!(k(Context::Aircraft, "Y"), ["F"]);
        // V switches first person on foot (aiming too), nowhere else; M is the map.
        assert_eq!(k(Context::OnFoot, "FirstPerson"), ["V"]);
        assert_eq!(k(Context::Aiming, "FirstPerson"), ["V"]);
        assert!(k(Context::Vehicle, "FirstPerson").is_empty() && k(Context::Menu, "FirstPerson").is_empty());
        assert_eq!(k(Context::OnFoot, "View"), ["M"]);
        // Menus: Esc goes back, P pauses.
        assert_eq!(k(Context::Menu, "B"), ["Ctrl", "Backspace", "Esc"]);
        assert_eq!(k(Context::Menu, "Menu"), ["P"]);
        assert_eq!(k(Context::Menu, "A"), ["Space", "Enter"]);
    }

    #[test]
    fn no_key_does_two_things_in_one_context() {
        let b = read(DEFAULTS).unwrap();
        for c in Context::ALL {
            let mut seen: Vec<(u8, &str)> = Vec::new();
            for n in NAMES {
                for k in b.keys(c, n) {
                    let button = if n == "Sprint" { b.sprint_mode().button() } else { n };
                    for (other, ob) in &seen {
                        assert!(
                            !overlaps(*other, k) || *ob == button,
                            "{c:?}: {} is {ob} and {button}",
                            key_name(k)
                        );
                    }
                    seen.push((k, button));
                }
            }
        }
    }

    #[test]
    fn a_bad_line_is_left_out_and_the_rest_kept() {
        assert_eq!(without_bad_lines("A = Space\n[Vehicle]\nA = X\n"), ("A = Space\n[Vehicle]\nA = X\n".to_owned(), vec![]));
        let (kept, said) = without_bad_lines("InvertY = 1\nA = Space, Nokey\nNosuch = B\nB = C\n[Boat]\nA = Y\n[Vehicle]\nA = X\nnonsense\nInvertY = 0\n");
        assert_eq!(kept, "InvertY = 1\nA = Space\n\nB = C\n\n\n[Vehicle]\nA = X\n\n\n");
        assert_eq!(said.len(), 5, "{said:?}");
        assert!(said[0].starts_with("line 2: ") && said[1].starts_with("line 3: ") && said[4].starts_with("line 10: "), "{said:?}");
        let b = read(&kept).unwrap();
        assert_eq!(b.keys(Context::OnFoot, "A"), vec![0x20]);
        assert_eq!(b.keys(Context::Vehicle, "A"), vec![b'X']);
        assert_eq!(b.setting("InvertY"), Some("1"));
    }

    #[test]
    fn a_bad_file_is_refused_with_its_line() {
        assert!(read("A = Shift, Enterr\n").unwrap_err().contains("line 1"));
        assert!(read("[Vehicle]\nSensitivity = 1\n").unwrap_err().contains("above the first section"));
        assert!(read("[Boat]\n").unwrap_err().contains("no such section"));
        assert!(read("Jump = Space\n").is_err());
        assert!(read("[Vehicle\n").is_err());
        // An empty binding is none, not an error.
        assert_eq!(read("B =\n").unwrap().keys(Context::OnFoot, "B"), Vec::<u8>::new());
        assert!(mismatches("A = Shift, Enterr\n").iter().any(|m| m.contains("Enterr is no key")));
    }

    #[test]
    fn larps_former_stock_files_read_as_the_new_defaults_with_their_settings() {
        let mine = LARP.replace("Sensitivity = 0.135", "Sensitivity = 0.2");
        let up = upgrade_stock(&mine).unwrap();
        let b = read(&up).unwrap();
        assert_eq!(b.setting("Sensitivity"), Some("0.2"));
        assert_eq!(names(&b.keys(Context::OnFoot, "A")), ["Space", "Enter"]);
        assert!(mismatches(&up).is_empty(), "{:?}", mismatches(&up));
        // The icons' former defaults too.
        let former = "Sensitivity = 0.135\nA = Shift, Enter\nB = R, Backspace\nX = Space\nY = F\n\
            LB = Tab\nRB = Q\nLS = Ctrl\nRS = C\nMenu = Esc\nView = V\nDpadUp = Up\nDpadDown = Down\n\
            DpadLeft = Left\nDpadRight = Right\nMoveUp = W\nMoveDown = S\nMoveLeft = A\nMoveRight = D\n\
            RT = Mouse1\nLT = Mouse2\n";
        assert!(upgrade_stock(former).is_some());
        // The defaults before the first-person key: V moves from the map to first person.
        let before = format!("Sensitivity = 0.3\n{}", FORMER_STOCK[2]);
        let up = read(&upgrade_stock(&before).unwrap()).unwrap();
        assert_eq!(up.setting("Sensitivity"), Some("0.3"));
        assert_eq!(names(&up.keys(Context::OnFoot, "View")), ["M"]);
        assert_eq!(names(&up.keys(Context::OnFoot, "FirstPerson")), ["V"]);
        let mut was = read(FORMER_STOCK[2]).unwrap();
        let mut now = read(DEFAULTS).unwrap();
        // The shoulder keys came later (DEFAULTS_BEFORE_SHOULDER).
        now.lines.retain(|l| !(l.section == Some(Context::Aiming) && l.name == "DpadLeft"));
        was.lines.retain(|l| l.name != "View");
        now.lines.retain(|l| {
            l.name != "View"
                && l.name != "FirstPerson"
                && !ADDED_LATER.contains(&l.name)
                && !(l.section == Some(Context::Vehicle) && l.name.starts_with("Move"))
        });
        was.lines.retain(|l| !(l.section == Some(Context::Vehicle) && l.name.starts_with("Move")));
        assert_eq!(binding_set(&was), binding_set(&now), "only the map and first-person keys moved");
        // The defaults before the look keys and the stick drags: those lines added, nothing moved.
        let before = format!("EntryMouse = off\n{}", FORMER_STOCK[3]);
        let up = read(&upgrade_stock(&before).unwrap()).unwrap();
        assert_eq!(up.setting("EntryMouse"), Some("off"));
        assert_eq!(names(&up.keys(Context::OnFoot, "LookLeft")), ["J"]);
        assert_eq!(names(&up.keys(Context::Vehicle, "RightStickDrag")), ["Mouse5"]);
        let was = read(FORMER_STOCK[3]).unwrap();
        let mut now = read(DEFAULTS).unwrap();
        // The shoulder keys came later (DEFAULTS_BEFORE_SHOULDER).
        now.lines.retain(|l| !(l.section == Some(Context::Aiming) && l.name == "DpadLeft"));
        now.lines.retain(|l| !ADDED_LATER.contains(&l.name));
        let forks = |b: &mut Bindings| {
            b.lines.retain(|l| !(l.section == Some(Context::Vehicle) && l.name.starts_with("Move")))
        };
        let mut was = was;
        forks(&mut was);
        forks(&mut now);
        assert_eq!(binding_set(&was), binding_set(&now), "only lines added");
        // The defaults before the forks keys: the stick's up and down on Num8 / Num5 and PageUp /
        // PageDown in a vehicle, W and S still the gas and brake.
        let up = read(&upgrade_stock(&DEFAULTS_BEFORE_FORKS.replace("Sensitivity = 0.135", "Sensitivity = 0.2")).unwrap()).unwrap();
        assert_eq!(up.setting("Sensitivity"), Some("0.2"));
        assert_eq!(names(&up.keys(Context::Vehicle, "MoveUp")), ["Num8", "PageUp"]);
        assert_eq!(names(&up.keys(Context::Vehicle, "MoveDown")), ["Num5", "PageDown"]);
        assert_eq!(names(&up.keys(Context::Vehicle, "RT")), ["W"]);
        // A file the player changed is theirs.
        assert!(upgrade_stock(&LARP.replace("X = Space", "X = Space, J")).is_none());
        assert!(upgrade_stock(DEFAULTS).is_none());
        // Made the icons' way, the stock file becomes the defaults.
        let made = with_icon_keys(Some(LARP), "bindings.ini", None);
        assert_eq!(made.changes.len(), 1, "{:?}", made.changes);
        assert!(mismatches(&made.text).is_empty(), "{:?}", mismatches(&made.text));
    }

    #[test]
    fn shoulder_switch_keys() {
        // Aiming, the game's D-pad Left switches the camera's shoulder: X and the middle button
        // beside the arrow, which stays first (its icon).
        let d = read(DEFAULTS).unwrap();
        assert_eq!(names(&d.keys(Context::Aiming, "DpadLeft")), ["Left", "X", "Mouse3"]);
        assert_eq!(names(&d.keys(Context::OnFoot, "DpadLeft")), ["Left"]);
        assert!(mismatches(DEFAULTS).is_empty(), "{:?}", mismatches(DEFAULTS));
        // A stock file from before takes them, keeping the player's settings.
        let up = read(&upgrade_stock(&DEFAULTS_BEFORE_SHOULDER.replace("Sensitivity = 0.135", "Sensitivity = 0.2")).unwrap()).unwrap();
        assert_eq!(names(&up.keys(Context::Aiming, "DpadLeft")), ["Left", "X", "Mouse3"]);
        assert_eq!(up.setting("Sensitivity"), Some("0.2"));
    }

    #[test]
    fn the_old_stock_file_differs_from_the_icons_where_it_was_incoherent() {
        let m = mismatches(LARP);
        for want in [
            "Space is not A (its icon shows Space)",
            "Space is also X (the icons show it as A)",
            "Ctrl is also LS (the icons show it as B)",
            "R is also B (the icons show it as X)",
            "C is not RS (its icon shows C)",
        ] {
            assert!(m.iter().any(|x| x.starts_with(want)), "{want} not in {m:?}");
        }
    }

    #[test]
    fn a_players_file_is_made_the_icons_way_keeping_its_own_lines() {
        let user = "LookLeft = C, J # look\nA = Enter\nX = Space, R\nNativeAim = 0\n\
                    [Vehicle]\nRT = W, Mouse1\nB = H\nA = Space\n";
        // Icons made for this file show its keys: Enter on A, Space on X.
        let made = with_icon_keys(Some(user), "mine.ini", Some("C:\\x\\mine.ini"));
        assert_eq!(made_from(&made.text), Some("C:\\x\\mine.ini"));
        let b = read(&made.text).unwrap();
        assert_eq!(names(&b.keys(Context::OnFoot, "LookLeft")), ["J"]);
        assert_eq!(names(&b.keys(Context::OnFoot, "A")), ["Enter"]);
        assert_eq!(names(&b.keys(Context::OnFoot, "X")), ["Space", "R"]);
        assert_eq!(b.setting("NativeAim"), Some("0"));
        // In a vehicle the left button may stay on the gas (the icons' exception), B gets Ctrl,
        // and Space (X's icon) leaves the handbrake for Enter (A's).
        assert_eq!(names(&b.keys(Context::Vehicle, "RT")), ["W", "Mouse1"]);
        assert_eq!(names(&b.keys(Context::Vehicle, "B")), ["Ctrl", "H"]);
        assert_eq!(names(&b.keys(Context::Vehicle, "A")), ["Enter"]);
        assert!(mismatches(&made.text).is_empty(), "{:?}", mismatches(&made.text));
        // Made again from what it made: nothing more changes.
        let again = with_icon_keys(Some(&made.text), "x", None);
        assert!(again.changes.is_empty(), "{:?}", again.changes);
        // With larp's icons (made before the player changed the file): their keys kept on.
        let stock = with_layout_keys(Some(user), "mine.ini", None, &Layout::stock());
        let b = read(&stock.text).unwrap();
        assert_eq!(names(&b.keys(Context::OnFoot, "A")), ["Space", "Enter"]);
        assert_eq!(names(&b.keys(Context::OnFoot, "X")), ["R"]);
        assert!(mismatches(&stock.text).is_empty(), "{:?}", mismatches(&stock.text));
    }

    #[test]
    fn a_line_is_set_where_it_belongs_and_the_rest_kept() {
        let t = "# head\nA = Space # jump\nB = Ctrl\n\n[Vehicle]\nRT = W\n";
        let s = set_keys(t, None, "A", &["J".into(), "Space".into()]);
        assert_eq!(s, "# head\nA = J, Space   # jump\nB = Ctrl\n\n[Vehicle]\nRT = W\n");
        let s = set_keys(t, Some(Context::Vehicle), "LT", &["S".into()]);
        assert_eq!(s, "# head\nA = Space # jump\nB = Ctrl\n\n[Vehicle]\nRT = W\nLT = S\n");
        let s = set_keys(t, Some(Context::Menu), "B", &["Esc".into()]);
        assert!(s.ends_with("RT = W\n\n[Menu]\nB = Esc\n"), "{s}");
        let s = set_keys(t, None, "X", &["R".into()]);
        assert_eq!(s, "# head\nA = Space # jump\nB = Ctrl\nX = R\n\n[Vehicle]\nRT = W\n");
        let s = set_keys(t, Some(Context::Vehicle), "RT", &[]);
        assert!(s.contains("[Vehicle]\nRT =\n"), "{s}");
        assert_eq!(read(&s).unwrap().keys(Context::Vehicle, "RT"), Vec::<u8>::new());
        let s = set_setting(t, "Sensitivity", "0.2");
        assert!(s.contains("B = Ctrl\n\nSensitivity = 0.2\n[Vehicle]"), "{s}");
        let s = set_setting("Sensitivity = 0.1 # x\n", "sensitivity", "0.3");
        assert_eq!(s, "sensitivity = 0.3   # x\n");
    }

    #[test]
    fn every_action_has_a_default_key_and_its_icon_is_on_it() {
        let a = actions_in(DEFAULTS).unwrap();
        assert_eq!(a.len(), ACTIONS.len());
        for x in &a {
            assert!(!x.defaults.is_empty(), "{} has no default key", x.id);
            assert_eq!(x.defaults, x.current);
            if let Some(icon) = x.icon {
                assert!(x.current.iter().any(|k| k == icon), "{}: {icon} not on {:?}", x.id, x.current);
            }
            assert_eq!(action(&x.id).map(|a| a.label), Some(x.label));
        }
        let jump = a.iter().find(|x| x.id == "OnFoot.A").unwrap();
        assert_eq!((jump.label, jump.icon), ("Jump / climb", Some("Space")));
        let gas = a.iter().find(|x| x.id == "Vehicle.RT").unwrap();
        assert_eq!((gas.current.as_slice(), gas.icon), (&["W".to_string()][..], None));
        let run = a.iter().find(|x| x.id == "OnFoot.Sprint").unwrap();
        assert_eq!(run.icon, Some("Shift"));
    }

    #[test]
    fn every_key_name_reads_as_larp_reads_it() {
        for (_, key) in LAYOUT {
            assert!(vk(key).is_some(), "{key}");
        }
        for n in key_names() {
            assert_eq!(vk(n).map(key_name).as_deref().and_then(vk), vk(n), "{n}");
        }
        assert_eq!(vk("shift"), Some(0x10));
        assert_eq!(vk("0xA2"), Some(0xA2));
        assert_eq!(vk("q"), Some(b'Q'));
        assert_eq!(vk("0x00"), None);
        assert_eq!(vk("num8"), Some(0x68));
        assert_eq!(key_name(0x20), "Space");
        assert_eq!(key_name(b'7'), "7");
        assert_eq!(key_name(0xFE), "0xFE");
        assert!(overlaps(0x10, 0xA1) && overlaps(0xA2, 0x11));
        assert!(!overlaps(0xA0, 0xA1), "the two Shifts are two keys");
    }

    #[test]
    fn a_key_presses_what_its_context_says() {
        let b = read(DEFAULTS).unwrap();
        assert_eq!(b.presses(Context::OnFoot, b'W'), ["MoveUp"]);
        assert_eq!(b.presses(Context::Vehicle, b'W'), ["RT"]);
        assert_eq!(b.presses(Context::OnFoot, 0xA0), ["LS"], "left Shift runs");
        assert_eq!(b.presses(Context::OnFoot, 0x1B), ["Menu"]);
        assert_eq!(b.presses(Context::Menu, 0x1B), ["B"]);
        assert_eq!(b.presses(Context::Vehicle, 1), ["RB"]);
    }

    #[test]
    fn the_controls_screen_draws_the_keys_the_bindings_use() {
        // The keys drawn black on the controls screen's keyboard: every key of the defaults the
        // picture has (not the mouse, the number pad, PageUp / PageDown or the wheel).
        let arrows = [("↑", "Up"), ("↓", "Down"), ("←", "Left"), ("→", "Right"), ("Bksp", "Backspace")];
        let mut drawn: Vec<String> = crate::controls::USED
            .iter()
            .map(|k| arrows.iter().find(|(a, _)| a == k).map_or(*k, |(_, n)| *n).to_string())
            .collect();
        let b = read(DEFAULTS).unwrap();
        let mut keys: Vec<String> = b
            .lines
            .iter()
            .flat_map(|l| l.keys())
            .filter(|k| !is_mouse_button(*k) && !matches!(k, 0x0E | 0x0F | 0x21 | 0x22 | 0x60..=0x6F))
            .map(key_name)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        drawn.sort_unstable();
        assert_eq!(keys, drawn);
    }

    #[test]
    fn the_controls_screen_marks_a_players_keys() {
        let mut used = crate::controls::used_labels(DEFAULTS);
        let mut stock = crate::controls::USED.to_vec();
        used.sort_unstable();
        stock.sort_unstable();
        assert_eq!(used, stock);
        let mine = crate::controls::used_labels("A = J, Num8, Mouse1\n[Menu]\nB = Minus, RShift");
        assert_eq!(mine, ["J", "-", "Shift"]);
    }

    #[test]
    fn the_icons_show_the_players_first_keys_on_foot() {
        assert_eq!(Layout::of(None), Layout::stock());
        assert_eq!(Layout::of(Some(DEFAULTS)), Layout::stock());
        assert!(Layout::of(Some("A = Enter")).key("A") == Some("Enter"));
        // A former stock file: the defaults' icons.
        assert!(Layout::of(Some(&FORMER_STOCK[0].to_string())).is_stock());
        // The on-foot section first; the run key's first on the left stick's click.
        let mine = "A = Space, Enter\nSprint = Shift\n[OnFoot]\nA = E\nSprint = CapsLock, Shift\nX = Mouse3\nLT = WheelUp\n[Vehicle]\nLS = Shift, E";
        let l = Layout::of(Some(mine));
        assert_eq!(l.key("A"), Some("E"));
        assert_eq!(l.key("LS"), Some("CapsLock"));
        assert_eq!(l.key("X"), Some("Mouse3"));
        assert_eq!(l.key("LT"), Some("WheelUp"));
        // Nothing bound: the stock key. One key per icon: a key an earlier icon shows is passed over.
        assert_eq!(l.key("Y"), Some("F"));
        let twice = Layout::of(Some("A = Q\nRB = Q, T"));
        assert_eq!((twice.key("A"), twice.key("RB")), (Some("Q"), Some("T")));
        // A key without a name is passed over.
        assert_eq!(Layout::of(Some("A = 0xE9, G")).key("A"), Some("G"));
        // Said and read back, in a made file too.
        assert_eq!(Layout::parse(&l.signature()), Some(l.clone()));
        assert_eq!(Layout::parse("A=Space"), None, "every button");
        let made = with_icon_keys(Some(mine), "mine.ini", None);
        assert_eq!(Layout::from_made(&made.text), Some(l.clone()));
        assert_eq!(Layout::from_made(DEFAULTS), None, "not a made file");
        let old_made = format!("{MADE_HEADER}x.\nA = Space\n");
        assert_eq!(Layout::from_made(&old_made), Some(Layout::stock()));
        assert!(mismatches(&made.text).is_empty(), "{:?}", mismatches(&made.text));
        // The made file keeps E on A wherever A's icon holds, and off the horn in a vehicle.
        let b = read(&made.text).unwrap();
        assert!(b.keys(Context::Menu, "A").contains(&b'E'));
        assert!(!b.keys(Context::Vehicle, "LS").contains(&b'E'));
    }

    #[test]
    fn the_icons_made_at_the_start_keep_their_keys_until_the_next() {
        // The player moved jump to E; the icons still show Space until they are made again.
        let mine = "[OnFoot]\nA = E\nX = Space";
        let made = with_layout_keys(Some(mine), "mine.ini", None, &Layout::stock());
        let b = read(&made.text).unwrap();
        assert_eq!(names(&b.keys(Context::OnFoot, "A")), ["Space", "E"]);
        assert!(!b.keys(Context::OnFoot, "X").contains(&b' '), "Space stays A's: {:?}", names(&b.keys(Context::OnFoot, "X")));
        assert_eq!(Layout::from_made(&made.text), Some(Layout::stock()));
        // Which icon holds a key in a context, for a page's refusal.
        let stock = Layout::stock();
        let m = SprintMode::Click;
        assert_eq!(icon_holding(&stock, Context::OnFoot, "X", "Space", m), Some(("A", "Space")));
        assert_eq!(icon_holding(&stock, Context::OnFoot, "A", "Space", m), None, "its own");
        assert_eq!(icon_holding(&stock, Context::OnFoot, "X", "J", m), None);
        assert_eq!(icon_holding(&stock, Context::Vehicle, "RT", "W", m), None, "W is gas in a vehicle");
        assert_eq!(icon_holding(&stock, Context::OnFoot, "Sprint", "Shift", m), None, "the run key is LS's");
        assert_eq!(icon_holding(&stock, Context::OnFoot, "A", "LShift", m), Some(("LS", "Shift")));
    }

    #[test]
    fn every_setting_is_listed_with_its_value_and_default() {
        let s = settings_in("VehicleCamera = off\nInvertY = 1").unwrap();
        // (`EntryMouse` is read from a file and no longer shown: build 17 has no carjack mode.)
        let shown: Vec<_> = SETTINGS.iter().filter(|n| **n != "EntryMouse").collect();
        assert_eq!(s.len(), shown.len());
        assert!(shown.iter().all(|n| s.iter().any(|i| i.name == **n)));
        let cam = s.iter().find(|i| i.name == "VehicleCamera").unwrap();
        assert_eq!((cam.value.as_str(), cam.default.as_str()), ("off", "auto"));
        assert!(cam.choices.iter().any(|(v, _)| *v == "auto"));
        let speed = s.iter().find(|i| i.name == "AimSensitivity").unwrap();
        assert_eq!(speed.value, "0.0015", "unset: the default");
        let (lo, hi, _) = speed.range.unwrap();
        assert!(lo < 0.0015 && 0.0015 < hi);
        // Every choice is a value larp takes.
        for i in &s {
            for (v, _) in i.choices {
                let text = format!("{} = {v}", i.name);
                assert!(read(&text).is_ok(), "{text}");
            }
        }
    }

    fn ch(t: &str) -> Chord {
        Chord::parse(t).unwrap()
    }

    fn keyvk(n: &str) -> u8 {
        vk(n).unwrap()
    }

    #[test]
    fn combos_parse_and_name_themselves() {
        assert_eq!(ch("shift+x").name(), "Shift+X");
        assert_eq!(ch("Shift + Ctrl + k").name(), "Ctrl+Shift+K", "Ctrl, Alt, Shift in that order");
        assert_eq!(ch("Alt+Ctrl+K").name(), "Ctrl+Alt+K");
        assert_eq!(ch("Ctrl+Mouse4").key, 5);
        assert_eq!(ch("LShift+Space").mods, vec![0xA0]);
        assert_eq!(ch("Ctrl+Shift").key, 0x10, "a modifier may be the last key");
        for bad in ["X+Shift", "Shift+", "+X", "Shift+Shift+X", "Shift+LShift", "Shift+Nope", "Ctrl+Ctrl", "A+B"] {
            assert!(Chord::parse(bad).is_err(), "{bad}");
            assert!(read(&format!("A = {bad}")).is_err(), "{bad}");
        }
        assert!(Chord::parse("Shift+Wheelup").is_ok());
        assert_eq!(entry_name("shift+x").as_deref(), Some("Shift+X"));
        assert_eq!(entry_name("caps").as_deref(), Some("CapsLock"));
        assert_eq!(entry_name("Shift+"), None);
    }

    #[test]
    fn a_line_mixes_single_keys_and_combos() {
        let b = read("DpadLeft = Left, Shift+X, Mouse3\n[Vehicle]\nA = Ctrl+Space\n").unwrap();
        let l = &b.lines[0];
        assert_eq!(l.entries.len(), 3);
        assert_eq!(b.keys(Context::OnFoot, "DpadLeft"), vec![0x25, 5 - 1 + 0]);
        assert_eq!(b.chords(Context::OnFoot, "DpadLeft"), vec![ch("Shift+X")]);
        let names: Vec<String> = b.entries(Context::OnFoot, "DpadLeft").iter().map(Entry::name).collect();
        assert_eq!(names, ["Left", "Shift+X", "Mouse3"], "the order written");
        // A section's line overrides the shared one wholly, combos too; a chords-only line
        // still overrides (it says there is no single key there).
        assert!(b.entries(Context::Vehicle, "DpadLeft").len() == 3, "no Vehicle line: the shared one");
        assert_eq!(b.entries(Context::Vehicle, "A"), vec![Entry::Chord(ch("Ctrl+Space"))]);
        assert!(b.keys(Context::Vehicle, "A").is_empty());
        assert_eq!(b.entries(Context::Aircraft, "A"), b.entries(Context::Vehicle, "A"), "Aircraft inherits Vehicle");
    }

    #[test]
    fn the_old_format_reads_the_same() {
        let b = read(DEFAULTS).unwrap();
        assert!(b.lines.iter().all(|l| l.entries.iter().all(|e| matches!(e, Entry::Key(_)))));
        assert_eq!(b.keys(Context::OnFoot, "A"), vec![keyvk("Space"), keyvk("Enter")]);
        assert!(mismatches(DEFAULTS).is_empty(), "{:?}", mismatches(DEFAULTS));
        let acts = actions_in(DEFAULTS).unwrap();
        let a = acts.iter().find(|a| a.id == "OnFoot.A").unwrap();
        assert_eq!(a.current, ["Space", "Enter"]);
        assert_eq!(a.defaults, a.current);
    }

    #[test]
    fn combos_round_trip_through_the_writer_and_keep_everything_else() {
        let text = "# my keys\nSensitivity = 0.2   # fast\n\nA = Space   # jump\nUnknownThing = 1\n[Aiming]\n# aim\nDpadLeft = Left\n";
        let new = set_keys(text, Some(Context::Aiming), "DpadLeft", &["Left".into(), entry_name("shift+x").unwrap()]);
        assert!(new.contains("DpadLeft = Left, Shift+X"));
        for keep in ["# my keys", "Sensitivity = 0.2   # fast", "A = Space   # jump", "UnknownThing = 1", "# aim"] {
            assert!(new.contains(keep), "{keep}");
        }
        // UnknownThing is no name larp knows: the reader refuses that file, as before.
        assert!(read(&new).is_err());
        let ok = new.replace("UnknownThing = 1\n", "");
        let b = read(&ok).unwrap();
        assert_eq!(b.chords(Context::Aiming, "DpadLeft"), vec![ch("Shift+X")]);
        // Written again from what was read: the same text.
        let acts = actions_in(&ok).unwrap();
        let a = acts.iter().find(|a| a.id == "Aiming.DpadLeft").unwrap();
        assert_eq!(a.current, ["Left", "Shift+X"]);
        let again = set_keys(&ok, Some(Context::Aiming), "DpadLeft", &a.current);
        assert_eq!(again, ok.replace("DpadLeft = Left, Shift+X", "DpadLeft = Left, Shift+X"));
        // A line with a comment keeps it as its keys change to a combo.
        let c = set_keys("A = Space   # jump\n", None, "A", &["Ctrl+Space".into()]);
        assert_eq!(c, "A = Ctrl+Space   # jump\n");
    }

    fn held(names: &[&str]) -> Vec<u8> {
        names.iter().map(|n| keyvk(n)).collect()
    }

    /// Steps `state` through polls, each a list of key names held, with `chords` as the table.
    fn run(state: &mut ChordState, chords: &[Chord], polls: &[&[&str]]) {
        for p in polls {
            state.step(chords, &held(p));
        }
    }

    #[test]
    fn a_combo_fires_when_its_key_goes_down_with_the_modifiers_held() {
        let c = [ch("Shift+X")];
        let mut s = ChordState::default();
        run(&mut s, &c, &[&[], &["Shift"]]);
        assert!(!s.active(&c[0]), "the modifier alone");
        run(&mut s, &c, &[&["Shift", "X"]]);
        assert!(s.active(&c[0]));
        run(&mut s, &c, &[&["Shift", "X"], &["X"]]);
        assert!(s.active(&c[0]), "the modifier let go first: still down");
        run(&mut s, &c, &[&[]]);
        assert!(!s.active(&c[0]) && !s.blocks(keyvk("X")), "the key let go: nothing stuck");
        // The key first, the modifier after it: no combo.
        run(&mut s, &c, &[&["X"], &["X", "Shift"]]);
        assert!(!s.active(&c[0]) && !s.blocks(keyvk("X")));
        // Sides: LShift's combo wants the left one; Shift's takes either.
        let l = [ch("LShift+X")];
        let mut s = ChordState::default();
        run(&mut s, &l, &[&["RShift"], &["RShift", "X"]]);
        assert!(!s.active(&l[0]));
        run(&mut s, &l, &[&[], &["LShift"], &["LShift", "X"]]);
        assert!(s.active(&l[0]));
        let mut s = ChordState::default();
        run(&mut s, &c, &[&[], &["RShift", "X"]]);
        assert!(s.active(&c[0]));
        // The plain modifier held (as the game polls it) serves for either side.
        let mut s = ChordState::default();
        run(&mut s, &l, &[&[], &[ "Shift", "X"]]);
        assert!(s.active(&l[0]));
    }

    #[test]
    fn a_combo_wins_over_its_keys_single_binding_while_down_and_until_the_key_is_let_go() {
        let c = [ch("Shift+X")];
        let x = keyvk("X");
        let mut s = ChordState::default();
        run(&mut s, &c, &[&[], &["Shift", "X"]]);
        assert!(s.blocks(x), "X alone does nothing while Shift+X is down");
        run(&mut s, &c, &[&["X"]]);
        assert!(s.blocks(x), "Shift let go: still the combo's, not X's");
        run(&mut s, &c, &[&["X", "Shift"]]);
        assert!(s.blocks(x), "Shift pressed again: nothing new");
        run(&mut s, &c, &[&[]]);
        assert!(!s.blocks(x));
        // Without the modifiers the single works, and Shift pressed later does not take it away.
        run(&mut s, &c, &[&["X"], &["X", "Shift"], &["X"]]);
        assert!(!s.blocks(x));
        // A combo of another key does not block X.
        let other = [ch("Shift+Y")];
        let mut s = ChordState::default();
        run(&mut s, &other, &[&[], &["Shift", "X"], &["Shift", "X", "Y"]]);
        assert!(!s.blocks(x));
        assert!(s.blocks(keyvk("Y")), "Y went down with Shift held");
    }

    #[test]
    fn the_most_specific_combo_wins_and_a_pressed_key_does_not_fire_a_second_time() {
        let c = [ch("Shift+X"), ch("Ctrl+Shift+X")];
        let mut s = ChordState::default();
        run(&mut s, &c, &[&[], &["Ctrl", "Shift", "X"]]);
        assert!(s.active(&c[1]) && !s.active(&c[0]));
        run(&mut s, &c, &[&["Ctrl", "Shift"]]);
        assert!(!s.active(&c[1]), "the key let go");
        run(&mut s, &c, &[&["Shift", "X"]]);
        assert!(s.active(&c[0]) && !s.active(&c[1]));
        // A combo is not latched again while held: a context change drops it and it is not
        // brought back by the held key.
        let mut s = ChordState::default();
        run(&mut s, &c[..1], &[&[], &["Shift", "X"]]);
        run(&mut s, &[], &[&["Shift", "X"]]);
        assert!(!s.active(&c[0]));
        run(&mut s, &c[..1], &[&["Shift", "X"]]);
        assert!(!s.active(&c[0]), "no new key-down");
    }

    #[test]
    fn a_modifier_bound_alone_still_works_beside_a_combo() {
        // Shift = run (a single key) and Shift+X = a button: the run key's own press is the
        // single's business (`Table` reads it as held while Shift is), the combo only adds.
        let b = read("LS = Shift\nA = Shift+X\n").unwrap();
        let shift = keyvk("Shift");
        assert_eq!(b.keys(Context::OnFoot, "LS"), vec![shift]);
        let chords = b.chords(Context::OnFoot, "A");
        let mut s = ChordState::default();
        run(&mut s, &chords, &[&[], &["Shift"], &["Shift", "X"]]);
        assert!(s.active(&chords[0]));
        assert!(!s.blocks(shift), "Shift is not the combo's last key: its own binding is not blocked");
        // A combo whose last key is a modifier (Ctrl+Shift) does block that key's own.
        let cs = [ch("Ctrl+Shift")];
        let mut s = ChordState::default();
        run(&mut s, &cs, &[&["Ctrl"], &["Ctrl", "Shift"]]);
        assert!(s.active(&cs[0]) && s.blocks(shift));
    }

    #[test]
    fn peek_looks_without_stepping() {
        let c = [ch("Shift+X")];
        let mut s = ChordState::default();
        run(&mut s, &c, &[&[]]);
        let p = s.peek(&c, &held(&["Shift", "X"]));
        assert_eq!(p, vec![c[0].clone()]);
        assert!(!s.active(&c[0]));
    }

    #[test]
    fn clashes_are_the_same_key_or_the_same_combo() {
        let e = |t: &str| Entry::parse(t).unwrap();
        assert!(e("X").clashes(&e("x")));
        assert!(e("Shift").clashes(&e("LShift")));
        assert!(!e("LShift").clashes(&e("RShift")));
        assert!(!e("X").clashes(&e("Shift+X")), "a combo and its key do not clash: the combo wins");
        assert!(e("Shift+X").clashes(&e("LShift+X")));
        assert!(!e("Shift+X").clashes(&e("Ctrl+X")));
        assert!(!e("Shift+X").clashes(&e("Ctrl+Shift+X")));
    }

    #[test]
    fn a_combos_icon_is_its_last_key_unless_the_line_has_a_single_key() {
        let l = Layout::of(Some("A = Ctrl+U\nB = Mouse3, Shift+K\nX = Shift+L, G\n"));
        assert_eq!(l.key("A"), Some("U"));
        assert_eq!(l.key("B"), Some("Mouse3"), "the single key first");
        assert_eq!(l.key("X"), Some("G"));
        // The made file keeps the combo, and does not add its last key as a single beside it.
        let made = with_icon_keys(Some("A = Ctrl+U\n"), "test", None);
        assert!(made.text.contains("A = Ctrl+U\n"), "{}", made.text);
        assert!(read(&made.text).unwrap().keys(Context::OnFoot, "A").is_empty());
        assert!(mismatches(&made.text).is_empty(), "{:?}", mismatches(&made.text));
        assert!(mismatches(DEFAULTS).is_empty());
    }
}
