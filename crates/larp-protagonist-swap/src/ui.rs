//! The mod's menu: F5 (or RB + D-pad Right on an Xbox pad) opens and closes it. It is a small
//! window of its own laid over the game window (topmost, never focused, mouse passes through),
//! drawn with plain Windows drawing, so it is the same on every runtime and never touches the
//! game's picture. Every change applies at once and is written to protagonist-swap.ini.
//!
//! Since alpha 1.5 it has two screens. The main one has a card for each lead: who they play as,
//! and under it that character's outfit and the wardrobe switch; a third card holds what is for
//! both. "Plays as" is changed in the picker (Enter or A): a list of every character, in groups,
//! with a search that is typed into. Left and Right on "plays as" step through the lead and the
//! main cast only. Keyboard, Xbox pad and the mouse wheel (in the picker) drive it.
//!
//! How it looks was settled on a web mock-up of these two screens (mockup\before-after.html),
//! reworked with unslop by Damir Sokolovsky (@heydamir, CC BY 4.0,
//! https://github.com/heydamir/unslop): everything on a 4 px grid, neutral greys, the mod's pink
//! only as a tick at the place chosen, values at the right behind dotted leaders (a casting
//! sheet), keys shown as keycaps, one plain line that says what the chosen row does.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen, CreateRoundRectRgn,
    CreateSolidBrush, DeleteDC, DeleteObject, EndPaint,
    FillRect, GetTextExtentPoint32W, HDC, InvalidateRect, PAINTSTRUCT, PS_SOLID, RoundRect, SelectObject, SetBkMode,
    SRCCOPY, SetPixelV, SetTextColor, SetWindowRgn, TextOutW, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
    XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetClientRect,
    GetForegroundWindow, GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible, LWA_ALPHA, MSG, MSLLHOOKSTRUCT,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassW, SW_HIDE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, SetWindowsHookExW, ShowWindow, TranslateMessage,
    UnhookWindowsHookEx, WH_MOUSE_LL, WM_MOUSEWHEEL, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::settings::{self, Group, Wardrobe};

static OPEN: AtomicBool = AtomicBool::new(false);
/// The place in the main screen's items.
static ROW: AtomicUsize = AtomicUsize::new(0);
static OVERLAY: AtomicUsize = AtomicUsize::new(0);
/// The picker: 0 closed, 1 open for Lucia, 2 for Jason; the place among its entries; what has
/// been typed into its search; what the mouse wheel has turned since it was last read.
static PICK: AtomicUsize = AtomicUsize::new(0);
static PICK_AT: AtomicUsize = AtomicUsize::new(0);
static QUERY: Mutex<String> = Mutex::new(String::new());
static WHEEL: AtomicI32 = AtomicI32::new(0);
/// Whether the menu was last driven with the pad: the key hints then name the pad's buttons.
static PAD: AtomicBool = AtomicBool::new(false);

pub fn is_open() -> bool {
    OPEN.load(Relaxed)
}

/// Whether the picker is open: every key, and the mouse wheel, is the menu's then.
pub fn picking() -> bool {
    OPEN.load(Relaxed) && PICK.load(Relaxed) != 0
}

/// Alpha 2.2: the "Menu key" row waits for the new key; every key is the menu's then.
static CAPTURE: AtomicBool = AtomicBool::new(false);

pub fn capturing() -> bool {
    OPEN.load(Relaxed) && CAPTURE.load(Relaxed)
}

// The colours: one neutral ramp for the surfaces and the three kinds of text, the mod's pink
// as the only accent (a tick at the place chosen, the search's caret), amber for a caution.
const PAGE: u32 = rgb(0x14, 0x14, 0x15);
const CARD: u32 = rgb(0x19, 0x19, 0x1B);
const RAISED: u32 = rgb(0x23, 0x23, 0x25);
/// The primary text at 8% over the page, and a raised surface's top edge.
const HAIR: u32 = rgb(0x25, 0x25, 0x26);
const SHINE: u32 = rgb(0x30, 0x30, 0x32);
const DOTS: u32 = rgb(0x37, 0x37, 0x39);
const TEXT: u32 = rgb(0xED, 0xED, 0xED);
const SECOND: u32 = rgb(0xA1, 0xA1, 0xA6);
const MUTED: u32 = rgb(0x85, 0x85, 0x8B);
const ACCENT: u32 = rgb(0xE0, 0x38, 0x7F);
const CAUTION: u32 = rgb(0xD9, 0xA0, 0x5B);

// The measures, all on a 4 px grid.
const WIDTH: i32 = 560;
const HEAD_H: i32 = 48;
const EDGE: i32 = 20;
/// A card: 8 px from the window's edge, 4 px of padding, its rows 12 px further in.
const CARD_X: i32 = 8;
const CARD_W: i32 = WIDTH - 2 * CARD_X;
const ITEM_X: i32 = CARD_X + 4;
const ITEM_W: i32 = CARD_W - 8;
const ROLE_H: i32 = 76;
const ROW_H: i32 = 32;
const FOOT_H: i32 = 76;
const PICK_ROWS: usize = 10;
const PICK_TOP: i32 = HEAD_H + 12 + 36 + 4;
const PICK_HEIGHT: i32 = PICK_TOP + PICK_ROWS as i32 * ROW_H + 4 + 44;
/// The tallest the window gets (both cards open).
const MOST_HEIGHT: i32 = 720;

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// What can be chosen on the main screen. A lead who is themselves has only "plays as".
#[derive(Clone, Copy, PartialEq)]
enum Item {
    Plays(usize),
    Outfit(usize),
    Wardrobe(usize),
    Body(usize),
    Moves(usize),
    Places,
    Mod,
    MenuKey,
}

/// The items under a lead's "plays as": none while the lead is themselves; the body switch only
/// where it is offered at all, and never for the other lead (a ped of that model is that lead's).
fn under(lead: usize) -> Vec<Item> {
    let key = settings::character(lead).key;
    if key == 0 {
        // Alpha 2.1: a lead as themselves can still fight like the other lead.
        return vec![Item::Moves(lead)];
    }
    let mut list = vec![Item::Outfit(lead), Item::Wardrobe(lead)];
    if settings::BODY_SWITCH && !settings::LEAD_KEYS.contains(&key) {
        list.push(Item::Body(lead));
    }
    list.push(Item::Moves(lead));
    list
}

fn items() -> Vec<Item> {
    let mut list = Vec::new();
    for lead in 0..settings::LEADS {
        list.push(Item::Plays(lead));
        list.extend(under(lead));
    }
    list.extend([Item::Places, Item::Mod, Item::MenuKey]);
    list
}

/// Where everything of the main screen is: each item's place, each card's, and the height.
fn layout() -> (Vec<(Item, RECT)>, Vec<RECT>, i32) {
    let (mut places, mut cards) = (Vec::new(), Vec::new());
    let item = |y: i32, h: i32| RECT { left: ITEM_X, top: y, right: ITEM_X + ITEM_W, bottom: y + h };
    let mut y = HEAD_H + 8;
    let mut card = |rows: Vec<(Item, i32)>, y: &mut i32| {
        let top = *y;
        *y += 4;
        for (it, h) in rows {
            places.push((it, item(*y, h)));
            *y += h;
        }
        *y += 4;
        cards.push(RECT { left: CARD_X, top, right: CARD_X + CARD_W, bottom: *y });
        *y += 8;
    };
    for lead in 0..settings::LEADS {
        let mut rows = vec![(Item::Plays(lead), ROLE_H)];
        rows.extend(under(lead).into_iter().map(|it| (it, ROW_H)));
        card(rows, &mut y);
    }
    card(vec![(Item::Places, ROW_H), (Item::Mod, ROW_H), (Item::MenuKey, ROW_H)], &mut y);
    (places, cards, y + FOOT_H)
}

/// The window's height now: the main screen's, or the picker's.
fn height() -> i32 {
    if picking() { PICK_HEIGHT } else { layout().2.min(MOST_HEIGHT) }
}

fn lead_name(lead: usize) -> &'static str {
    ["Lucia", "Jason"][lead]
}

/// The first word of the name of the character a lead plays as ("Brian", "Donatello").
fn short_name(lead: usize) -> String {
    let c = settings::character(lead);
    c.name.split(' ').next().unwrap_or(c.name).chars().take(14).collect()
}

/// The name a card shows: the character's, or "Herself" / "Himself".
fn plays_text(lead: usize) -> &'static str {
    let c = settings::character(lead);
    if c.key == 0 { ["Herself", "Himself"][lead] } else { c.name }
}

/// What is to be said of the character a lead plays as, if anything: that it cannot be worn, or
/// that it is of the other kind (a man's look on Lucia's skeleton, a woman's on Jason's).
fn plays_note(lead: usize) -> &'static str {
    if settings::character(lead).key == 0 {
        return "";
    }
    match crate::wears::status(lead) {
        crate::wears::NO_LOOKS => "Can't be worn: has no outfits",
        crate::wears::NOT_FOUND => "Not in this game",
        _ if settings::other_kind(lead, settings::character_index(lead)) => "Experimental",
        _ => "",
    }
}

/// How many outfits the menu offers for a lead's character (0: not known yet), the mod's own
/// one (Vicki's base skin) among them.
fn outfits(lead: usize) -> usize {
    match crate::wears::looks(lead) {
        0 => 0,
        n => n + crate::wears::extra_looks(lead),
    }
}

/// An item's name and what it is set to.
fn item_text(item: Item) -> (&'static str, String) {
    let on_off = |on: bool| if on { "On".to_string() } else { "Off".to_string() };
    match item {
        Item::Plays(lead) => (["Lucia plays as", "Jason plays as"][lead], plays_text(lead).to_string()),
        Item::Outfit(lead) => {
            let (n, own) = (outfits(lead), crate::wears::looks(lead));
            let look = if n == 0 { settings::look(lead) } else { settings::look(lead).min(n - 1) };
            ("Outfit", if n == 0 { look.to_string() } else if look >= own { "Base skin".into() } else { format!("{look} of {}", n - 1) })
        }
        Item::Wardrobe(lead) => ("Wardrobe", on_off(settings::wardrobe(lead) != Wardrobe::Off)),
        Item::Body(lead) => ("Body", if settings::body_theirs(lead) { "Theirs".into() } else { format!("{}'s own", lead_name(lead)) }),
        Item::Moves(lead) => (
            "Moves",
            match settings::moves(lead) {
                1 => format!("{}'s", lead_name(1 - lead)),
                2 => "Theirs".into(),
                _ => format!("{}'s", lead_name(lead)),
            },
        ),
        Item::Places => ("Swap places", on_off(settings::swap_places())),
        Item::Mod => ("Mod", on_off(!settings::restore())),
        Item::MenuKey => ("Menu key", if CAPTURE.load(Relaxed) { "Press a key...".into() } else { settings::menu_key_name() }),
    }
}

/// The one line under the cards: what the item chosen is, or does as it is set now.
fn item_help(item: Item) -> String {
    match item {
        Item::Plays(lead) => format!("Who {} looks like, everywhere in the game", lead_name(lead)),
        Item::Outfit(lead) => match outfits(lead) {
            0 => format!("One of {}'s own outfits", short_name(lead)),
            n => format!("One of {}'s own {n} outfits", short_name(lead)),
        },
        Item::Wardrobe(lead) => {
            if settings::wardrobe(lead) == Wardrobe::Off {
                format!("{} stays in the outfit above", short_name(lead))
            } else {
                format!("Clothes from the game's wardrobe and shops go on {}", short_name(lead))
            }
        }
        Item::Body(lead) => {
            if settings::body_theirs(lead) {
                format!("{}'s own body, as {}; load a save to switch body", short_name(lead), lead_name(lead))
            } else {
                format!("{}'s look on {}'s own skeleton", short_name(lead), lead_name(lead))
            }
        }
        Item::Moves(lead) => match settings::moves(lead) {
            1 => format!("Fights like {}; after a load", lead_name(1 - lead)),
            2 => format!("Fights as {} does in the game; after a load", short_name(lead)),
            _ => format!("Fights like {}; after a load", lead_name(lead)),
        },
        Item::Places => {
            if settings::swap_places() {
                "The game's own one appears as Lucia or Jason, so nobody is doubled".into()
            } else {
                "The game's own one stays as they are".into()
            }
        }
        Item::Mod => if settings::restore() { "Lucia and Jason are as the game has them" } else { "On" }.into(),
        Item::MenuKey => {
            if CAPTURE.load(Relaxed) {
                if PAD.load(Relaxed) {
                    "Press the new key on the keyboard (B: keep the old one)".into()
                } else {
                    "Press the new key for this menu (Escape: keep the old one)".into()
                }
            } else {
                "The key that opens this menu; Enter to change it".into()
            }
        }
    }
}

/// Left (-1) or right (+1) on an item.
fn change(item: Item, step: i32) {
    match item {
        Item::Plays(lead) => {
            // The lead and the main cast only; from anyone else, to the lead.
            let n = settings::quick(lead) as i32;
            let at = settings::character_index(lead) as i32;
            let to = if at >= n { 0 } else { (at + step).rem_euclid(n) };
            settings::set_character(lead, to as usize);
            crate::log(&format!("menu: {} plays as {}", lead_name(lead), settings::character(lead).name));
        }
        Item::Outfit(lead) => {
            // The character's own number of looks once it is known, else as far as is looked.
            let n = match outfits(lead) {
                0 => 32,
                n => n as i32,
            };
            let look = (settings::look(lead) as i32 + step).rem_euclid(n) as usize;
            settings::set_look(lead, look);
            crate::log(&format!("menu: {}'s look {look}", lead_name(lead)));
        }
        Item::Wardrobe(lead) => {
            // Lucia's ON is what was AUTO: the wardrobe's things go on, an outfit the game makes
            // for Lucia herself does not.
            let on = if lead == 0 { Wardrobe::Auto } else { Wardrobe::On };
            let w = if settings::wardrobe(lead) == Wardrobe::Off { on } else { Wardrobe::Off };
            settings::set_wardrobe(lead, w);
            crate::log(&format!("menu: {}'s wardrobe {}", lead_name(lead), if w == Wardrobe::Off { "OFF" } else { "ON" }));
        }
        Item::Body(lead) => {
            settings::set_body(lead, !settings::body_theirs(lead));
            crate::log(&format!("menu: {}'s body: {}", lead_name(lead), if settings::body_theirs(lead) { "the character's (experimental)" } else { "their own" }));
        }
        Item::Moves(lead) => {
            settings::set_moves(lead, (i32::from(settings::moves(lead)) + step).rem_euclid(3) as u8);
            crate::log(&format!("menu: {}'s moves: {}", lead_name(lead), ["their own", "the other lead's", "the character's"][settings::moves(lead) as usize]));
        }
        Item::Places => {
            settings::set_swap_places(!settings::swap_places());
            crate::log(&format!("menu: swap places {}", if settings::swap_places() { "ON" } else { "OFF" }));
        }
        Item::Mod => {
            settings::set_restore(!settings::restore());
            crate::log(&format!("menu: mod {}", if settings::restore() { "OFF" } else { "ON" }));
        }
        Item::MenuKey => {
            CAPTURE.store(true, Relaxed);
            crate::log("menu: waiting for a new menu key");
        }
    }
}

/// A line of the picker: the name of a group, or a character (its place in the lead's list).
#[derive(Clone, Copy, PartialEq)]
enum Line {
    Head(&'static str),
    Entry(usize),
}

pub(crate) fn group_name(lead: usize, group: Group) -> &'static str {
    match group {
        Group::Own => "",
        Group::Main => "Main cast",
        Group::Same => ["Women", "Men"][lead],
        Group::Unknown => "Others",
        Group::Other => ["Men, experimental on Lucia", "Women, experimental on Jason"][lead],
    }
}

/// The picker's lines for what is typed. Nothing typed: the lead, the characters last picked,
/// then everyone by group. Something typed: the characters whose name has a word that begins
/// with it, then those whose name or id holds it, still by group.
fn lines(lead: usize, typed: &str) -> Vec<Line> {
    let roster = settings::roster(lead);
    let q = typed.to_lowercase();
    let mut out = Vec::new();
    let found: Vec<usize> = if q.is_empty() {
        (0..roster.len()).collect()
    } else {
        let (mut begins, mut holds) = (Vec::new(), Vec::new());
        for (i, c) in roster.iter().enumerate() {
            let name = c.name.to_lowercase();
            if name.split(' ').any(|word| word.starts_with(&q)) {
                begins.push(i);
            } else if name.contains(&q) || c.id.contains(&q) {
                holds.push(i);
            }
        }
        begins.extend(holds);
        begins
    };
    if q.is_empty() {
        out.push(Line::Entry(0));
        let recent: Vec<usize> = settings::recent(lead);
        if !recent.is_empty() {
            out.push(Line::Head("Recent"));
            out.extend(recent.into_iter().map(Line::Entry));
        }
    } else if found.contains(&0) {
        out.push(Line::Entry(0));
    }
    for group in [Group::Main, Group::Same, Group::Unknown, Group::Other] {
        let of: Vec<usize> = found.iter().copied().filter(|&i| settings::group(lead, i) == group).collect();
        if !of.is_empty() {
            out.push(Line::Head(group_name(lead, group)));
            out.extend(of.into_iter().map(Line::Entry));
        }
    }
    out
}

/// The lines that are characters: (the line's number, the character's place in the list).
fn entries(lines: &[Line]) -> Vec<(usize, usize)> {
    lines.iter().enumerate().filter_map(|(n, l)| if let Line::Entry(i) = l { Some((n, *i)) } else { None }).collect()
}

fn query() -> String {
    QUERY.lock().map(|q| q.clone()).unwrap_or_default()
}

/// Opens the picker for a lead, at the character the lead has now.
fn open_picker(lead: usize) {
    if let Ok(mut q) = QUERY.lock() {
        q.clear();
    }
    let now = settings::character_index(lead);
    let all = lines(lead, "");
    let at = entries(&all).iter().position(|e| e.1 == now).unwrap_or(0);
    PICK_AT.store(at, Relaxed);
    WHEEL.store(0, Relaxed);
    PICK.store(lead + 1, Relaxed);
}

/// Where text sits in the width given to it.
#[derive(Clone, Copy, PartialEq)]
enum At {
    Left,
    Right,
    Middle,
}

/// What the menu is drawn with: the place to draw, and its fonts. Segoe UI throughout; the two
/// names in Bahnschrift, which ships with Windows 10 and later (without it Windows picks its own).
struct Draw {
    dc: HDC,
    name: *mut core::ffi::c_void,
    normal: *mut core::ffi::c_void,
    note: *mut core::ffi::c_void,
    small: *mut core::ffi::c_void,
    key: *mut core::ffi::c_void,
}

impl Draw {
    fn fill(&self, r: RECT, color: u32) {
        // SAFETY: plain drawing on the window's own DC, between BeginPaint and EndPaint.
        unsafe {
            let b = CreateSolidBrush(color);
            FillRect(self.dc, &r, b);
            DeleteObject(b);
        }
    }

    /// A rectangle with round corners, filled, with an edge of one pixel if one is given.
    fn round(&self, r: RECT, radius: i32, color: u32, edge: Option<u32>) {
        // SAFETY: as above; the brush and pen are ours and put back before they are deleted.
        unsafe {
            let (brush, pen) = (CreateSolidBrush(color), CreatePen(PS_SOLID, 1, edge.unwrap_or(color)));
            let (b0, p0) = (SelectObject(self.dc, brush), SelectObject(self.dc, pen));
            RoundRect(self.dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
            SelectObject(self.dc, b0);
            SelectObject(self.dc, p0);
            DeleteObject(brush);
            DeleteObject(pen);
        }
    }

    fn size(&self, s: &str, font: *mut core::ffi::c_void) -> (i32, i32) {
        let w = wide(s);
        let mut size = SIZE { cx: 0, cy: 0 };
        // SAFETY: as above.
        unsafe {
            SelectObject(self.dc, font);
            GetTextExtentPoint32W(self.dc, w.as_ptr(), w.len() as i32, &mut size);
        }
        (size.cx, size.cy)
    }

    /// Text in the middle of a box's height, at its left, its right or its middle. Returns the
    /// text's width.
    fn text(&self, r: RECT, at: At, s: &str, color: u32, font: *mut core::ffi::c_void) -> i32 {
        let (cx, cy) = self.size(s, font);
        let x = match at {
            At::Left => r.left,
            At::Right => r.right - cx,
            At::Middle => r.left + (r.right - r.left - cx) / 2,
        };
        let w = wide(s);
        // SAFETY: as above.
        unsafe {
            SetTextColor(self.dc, color);
            TextOutW(self.dc, x, r.top + (r.bottom - r.top - cy) / 2, w.as_ptr(), w.len() as i32);
        }
        cx
    }

    /// The place chosen: a raised surface with a lighter top edge, and the accent's tick.
    fn chosen(&self, r: RECT) {
        self.round(r, 4, RAISED, None);
        self.fill(RECT { left: r.left + 3, top: r.top, right: r.right - 3, bottom: r.top + 1 }, SHINE);
        let mid = (r.top + r.bottom) / 2;
        self.fill(RECT { left: r.left, top: mid - 8, right: r.left + 2, bottom: mid + 8 }, ACCENT);
    }

    fn key_width(&self, label: &str) -> i32 {
        (self.size(label, self.key).0 + 12).max(20)
    }

    /// A keycap with its top left at `x`, `y`. Returns the place after it.
    fn keycap(&self, x: i32, y: i32, label: &str) -> i32 {
        let w = self.key_width(label);
        let r = RECT { left: x, top: y, right: x + w, bottom: y + 20 };
        self.round(r, 4, RAISED, Some(HAIR));
        self.text(r, At::Middle, label, SECOND, self.key);
        x + w
    }

    /// Keycaps and what they do, from `x` on. Returns the place after it, 16 px further.
    fn hint(&self, x: i32, y: i32, keys: &[&str], what: &str) -> i32 {
        let mut x = x;
        for (n, key) in keys.iter().enumerate() {
            x = self.keycap(x + if n == 0 { 0 } else { 2 }, y, key);
        }
        x += 6;
        x + self.text(RECT { left: x, top: y, right: WIDTH, bottom: y + 20 }, At::Left, what, MUTED, self.small) + 16
    }

    /// The same, ending at `right`.
    fn hint_right(&self, right: i32, y: i32, keys: &[&str], what: &str) {
        let width: i32 = keys.iter().map(|k| self.key_width(k)).sum::<i32>() + 2 * (keys.len() as i32 - 1) + 6 + self.size(what, self.small).0;
        self.hint(right - width, y, keys, what);
    }

    /// A row: its name at the left, what it is set to at the right, dots between; chosen, with
    /// the steps at either side of what it is set to.
    fn row(&self, r: RECT, name: &str, value: &str, here: bool) {
        if here {
            self.chosen(r);
        }
        let inner = RECT { left: r.left + 12, top: r.top, right: r.right - 12, bottom: r.bottom };
        let left = inner.left + self.text(inner, At::Left, name, if here { TEXT } else { SECOND }, self.normal);
        let mut right = inner.right;
        if here {
            right -= self.text(RECT { right, ..inner }, At::Right, "\u{203A}", MUTED, self.normal) + 8;
        }
        right -= self.text(RECT { right, ..inner }, At::Right, value, if here { TEXT } else { SECOND }, self.normal);
        if here {
            right -= self.text(RECT { right: right - 8, ..inner }, At::Right, "\u{2039}", MUTED, self.normal) + 8;
        }
        let y = (r.top + r.bottom) / 2 + 4;
        let mut x = left + 12;
        while x < right - 12 {
            // SAFETY: as above.
            unsafe { SetPixelV(self.dc, x, y, DOTS) };
            x += 3;
        }
    }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let screen = unsafe { BeginPaint(hwnd, &mut ps) };
    // Drawn into a picture of our own and put on the window in one piece. Drawn straight onto the
    // window, each repaint (twice a second, and at every key) showed for a moment with only its
    // ground and cards on it: a slight flicker, seen with the redrawn menu on 2026-12-07.
    let dc = unsafe { CreateCompatibleDC(screen) };
    let picture = unsafe { CreateCompatibleBitmap(screen, WIDTH, MOST_HEIGHT) };
    let before = unsafe { SelectObject(dc, picture) };
    let font = |face: &str, size: i32, weight: i32| {
        let face = wide(&format!("{face}\0"));
        // SAFETY: a font of our own, deleted at the end of this routine. A height below zero is
        // the size of the letters in pixels.
        unsafe { CreateFontW(-size, 0, 0, 0, weight, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr()) }
    };
    let d = Draw {
        dc,
        name: font("Bahnschrift SemiCondensed", 28, 600),
        normal: font("Segoe UI", 14, 400),
        note: font("Segoe UI", 13, 400),
        small: font("Segoe UI", 12, 400),
        key: font("Segoe UI", 11, 400),
    };
    let title = font("Segoe UI", 14, 600);
    unsafe { SetBkMode(dc, TRANSPARENT as i32) };
    let pad = PAD.load(Relaxed);
    let h = height();
    d.fill(RECT { left: 0, top: 0, right: WIDTH, bottom: MOST_HEIGHT }, PAGE);
    d.round(RECT { left: 0, top: 0, right: WIDTH, bottom: h }, 16, PAGE, Some(HAIR));
    d.fill(RECT { left: 1, top: HEAD_H - 1, right: WIDTH - 1, bottom: HEAD_H }, HAIR);
    let head = RECT { left: EDGE, top: 0, right: WIDTH - EDGE, bottom: HEAD_H };

    let pick = PICK.load(Relaxed);
    if pick != 0 {
        let lead = pick - 1;
        let (roster, typed) = (settings::roster(lead), query());
        let all = lines(lead, &typed);
        let list = entries(&all);
        let at = PICK_AT.load(Relaxed).min(list.len().saturating_sub(1));
        d.text(head, At::Left, ["Lucia plays as", "Jason plays as"][lead], TEXT, title);
        d.hint_right(WIDTH - EDGE, 14, &[if pad { "B" } else { "Esc" }], "Back");
        // The search: what is typed and the accent's caret, or the one word that says what it is.
        let search = RECT { left: 12, top: HEAD_H + 12, right: WIDTH - 12, bottom: HEAD_H + 48 };
        d.round(search, 8, RAISED, Some(HAIR));
        let inner = RECT { left: search.left + 12, top: search.top, right: search.right - 12, bottom: search.bottom };
        let caret = inner.left + if typed.is_empty() { 0 } else { d.text(inner, At::Left, &typed, TEXT, d.normal) + 1 };
        d.fill(RECT { left: caret, top: search.top + 10, right: caret + 1, bottom: search.bottom - 10 }, ACCENT);
        if typed.is_empty() {
            d.text(RECT { left: caret + 4, ..inner }, At::Left, "Search", MUTED, d.normal);
        }
        let total = roster.len() - 1;
        let count = if typed.is_empty() { total.to_string() } else { format!("{} of {total}", list.len()) };
        d.text(inner, At::Right, &count, MUTED, d.small);
        let here = list.get(at).map_or(0, |e| e.0);
        let first = here.saturating_sub(PICK_ROWS / 2).min(all.len().saturating_sub(PICK_ROWS));
        for (n, line) in all.iter().enumerate().skip(first).take(PICK_ROWS) {
            let y = PICK_TOP + (n - first) as i32 * ROW_H;
            let r = RECT { left: 12, top: y, right: WIDTH - 20, bottom: y + ROW_H };
            let inner = RECT { left: r.left + 12, top: r.top, right: r.right - 12, bottom: r.bottom };
            match line {
                // A group's name sits nearer to its own characters than to those above it.
                Line::Head(name) => {
                    d.text(RECT { top: r.top + 8, ..inner }, At::Left, name, MUTED, d.small);
                }
                Line::Entry(i) => {
                    let is_here = n == here && !list.is_empty();
                    if is_here {
                        d.chosen(r);
                    }
                    let name = if *i == 0 { ["Herself", "Himself"][lead] } else { roster[*i].name };
                    d.text(inner, At::Left, name, if is_here { TEXT } else { SECOND }, d.normal);
                    let meta = if *i == settings::character_index(lead) {
                        "Playing now"
                    } else if settings::other_kind(lead, *i) && settings::group(lead, *i) != Group::Other {
                        "Experimental"
                    } else {
                        ""
                    };
                    d.text(inner, At::Right, meta, MUTED, d.small);
                }
            }
        }
        if list.is_empty() {
            d.text(RECT { left: 24, top: PICK_TOP, right: WIDTH, bottom: PICK_TOP + ROW_H }, At::Left, "Nobody by that name", SECOND, d.normal);
        }
        // Where in the list this is: a thin track with the part shown marked on it.
        if all.len() > PICK_ROWS {
            let (top, bottom) = (PICK_TOP + 4, PICK_TOP + PICK_ROWS as i32 * ROW_H - 4);
            d.round(RECT { left: WIDTH - 12, top, right: WIDTH - 8, bottom }, 2, CARD, None);
            let span = bottom - top;
            let size = (span * PICK_ROWS as i32 / all.len() as i32).max(16);
            let offset = (span - size) * first as i32 / (all.len() - PICK_ROWS) as i32;
            d.round(RECT { left: WIDTH - 12, top: top + offset, right: WIDTH - 8, bottom: top + offset + size }, 2, RAISED, None);
        }
        let y = PICK_HEIGHT - 36;
        let mut x = EDGE;
        if pad {
            x = d.hint(x, y, &["D-pad"], "Move");
            x = d.hint(x, y, &["X", "Y"], "Group");
            d.hint(x, y, &["A"], "Choose");
        } else {
            x = d.hint(x, y, &["A\u{2013}Z"], "Search");
            x = d.hint(x, y, &["\u{2191}", "\u{2193}"], "Move");
            d.hint(x, y, &["Enter"], "Choose");
        }
    } else {
        let (places, cards, _) = layout();
        d.text(head, At::Left, "Protagonist Swap", TEXT, title);
        if pad {
            d.hint_right(WIDTH - EDGE, 14, &["RB", "\u{2192}"], "Close");
        } else {
            d.hint_right(WIDTH - EDGE, 14, &[settings::menu_key_name().as_str()], "Close");
        }
        for card in &cards {
            d.round(*card, 8, CARD, None);
        }
        let at = ROW.load(Relaxed).min(places.len() - 1);
        for (n, (item, r)) in places.iter().enumerate() {
            let here = n == at;
            let (name, value) = item_text(*item);
            match item {
                Item::Plays(lead) => {
                    if here {
                        d.chosen(*r);
                    }
                    let inner = RECT { left: r.left + 12, top: r.top, right: r.right - 12, bottom: r.bottom };
                    d.text(RECT { top: r.top + 12, bottom: r.top + 28, ..inner }, At::Left, name, MUTED, d.small);
                    d.text(RECT { top: r.top + 32, bottom: r.top + 64, ..inner }, At::Left, &value, TEXT, d.name);
                    // At the right, on the name's line: what there is to say of the character,
                    // or, when this is the place chosen, how to change it.
                    let side = RECT { top: r.top + 40, bottom: r.top + 60, ..inner };
                    let note = plays_note(*lead);
                    if !note.is_empty() {
                        d.text(side, At::Right, note, CAUTION, d.small);
                    } else if here {
                        d.hint_right(side.right, side.top, &[if pad { "A" } else { "Enter" }], "All characters");
                    }
                }
                _ => d.row(*r, name, &value, here),
            }
        }
        let top = places.last().map_or(HEAD_H, |p| p.1.bottom) + 4 + 8;
        d.text(RECT { left: EDGE, top, right: WIDTH - EDGE, bottom: top + 20 }, At::Left, &item_help(places[at].0), SECOND, d.note);
        let y = top + 32;
        let mut x = EDGE;
        x = d.hint(x, y, &if pad { vec!["D-pad"] } else { vec!["\u{2191}", "\u{2193}"] }, "Move");
        match places[at].0 {
            Item::Plays(_) if pad => {
                d.hint(x, y, &["\u{2190}", "\u{2192}"], "Main cast");
            }
            Item::Plays(_) => {
                x = d.hint(x, y, &["\u{2190}", "\u{2192}"], "Main cast");
                d.hint(x, y, &["Enter"], "All characters");
            }
            _ => {
                d.hint(x, y, &["\u{2190}", "\u{2192}"], "Change");
            }
        }
    }
    unsafe {
        for f in [d.name, d.normal, d.note, d.small, d.key, title] {
            DeleteObject(f);
        }
        BitBlt(screen, 0, 0, WIDTH, MOST_HEIGHT, dc, 0, 0, SRCCOPY);
        SelectObject(dc, before);
        DeleteObject(picture);
        DeleteDC(dc);
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        unsafe { paint(hwnd) };
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// While the picker is open the mouse wheel moves in its list, and the game does not get it
/// (it would change the weapon). Placed only for as long as the picker is open.
unsafe extern "system" fn mouse_seen(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam as u32 == WM_MOUSEWHEEL && picking() && foreground_is_ours() {
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        WHEEL.fetch_add(i32::from((info.mouseData >> 16) as i16), Relaxed);
        return 1;
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// The game's window: the largest visible top-level window of this process that is not ours.
fn game_window() -> HWND {
    struct Find {
        pid: u32,
        ours: usize,
        best: HWND,
        area: i64,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
        let f = unsafe { &mut *(lparam as *mut Find) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == f.pid && hwnd as usize != f.ours && unsafe { IsWindowVisible(hwnd) } != 0 {
            let mut r: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut r) };
            let area = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
            if area > f.area {
                f.area = area;
                f.best = hwnd;
            }
        }
        1
    }
    let mut f = Find { pid: unsafe { GetCurrentProcessId() }, ours: OVERLAY.load(Relaxed), best: std::ptr::null_mut(), area: 0 };
    unsafe { EnumWindows(Some(each), &mut f as *mut Find as LPARAM) };
    f.best
}

fn foreground_is_ours() -> bool {
    let w = unsafe { GetForegroundWindow() };
    if w.is_null() {
        return false;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(w, &mut pid) };
    pid == unsafe { GetCurrentProcessId() }
}

/// The menu's thread: makes the window, then every 16 ms reads the keys and the pad.
pub fn run() {
    let class = wide("ProtagonistSwapMenu\0");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
        lpszClassName: class.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    unsafe { RegisterClassW(&wc) };
    let title = wide("Protagonist Swap\0");
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            WIDTH,
            MOST_HEIGHT,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            wc.hInstance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        crate::log("menu: its window could not be made");
        return;
    }
    OVERLAY.store(hwnd as usize, Relaxed);
    unsafe { SetLayeredWindowAttributes(hwnd, 0, 242, LWA_ALPHA) };
    crate::log(&format!("menu ready: {} (or RB + D-pad Right on an Xbox pad) opens it", settings::menu_key_name()));

    let mut keys_before = [false; 6];
    // The "Menu key" row's wait (alpha 2.2): which keys were down last frame, and whether the
    // first frame of the wait has passed.
    let mut cap_before = [false; 256];
    let mut cap_armed = false;
    // Research (test 7): F6 starts a search of the game's memory (`wears::research_scan`).
    let mut f6_before = false;
    // The picker's other keys: Escape, Backspace, Page Up, Page Down, Space, then A to Z and 0 to 9.
    let mut more: Vec<u16> = vec![VK_ESCAPE, VK_BACK, VK_PRIOR, VK_NEXT, VK_SPACE];
    more.extend(0x41u16..=0x5A);
    more.extend(0x30u16..=0x39);
    let mut more_before = vec![false; more.len()];
    // How long Up or Down (key or D-pad) has been held, in frames: a held one moves on.
    let mut held: [u32; 2] = [0, 0];
    let mut pad_before: u16 = 0;
    let mut shown = false;
    let mut frame = 0u64;
    let mut wheel_hook: *mut core::ffi::c_void = std::ptr::null_mut();
    // The height the window's round corners were last cut for.
    let mut cut_for = 0;
    let mut poll = larp_core::menupoll::MenuPoll::from_env();
    loop {
        frame += 1;
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let front = foreground_is_ours();
        // The keyboard: edges of F5, the arrows and Enter (our own reads, not the hidden ones).
        let vks = [settings::menu_key(), VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN];
        let mut pressed = [false; 6];
        for (i, vk) in vks.iter().enumerate() {
            let down = crate::iat::real_async(i32::from(*vk)) as u16 & 0x8000 != 0;
            pressed[i] = front && down && !keys_before[i];
            keys_before[i] = down;
        }
        let mut more_pressed = vec![false; more.len()];
        for (i, vk) in more.iter().enumerate() {
            let down = crate::iat::real_async(i32::from(*vk)) as u16 & 0x8000 != 0;
            more_pressed[i] = front && down && !more_before[i];
            more_before[i] = down;
        }
        // The first Xbox pad that answers.
        let pad = poll.buttons(std::time::Instant::now(), |user| {
            let mut st: XINPUT_STATE = unsafe { std::mem::zeroed() };
            (crate::iat::real_pad(user, &mut st) == 0).then_some(st.Gamepad.wButtons)
        });
        let pad_new = pad & !pad_before;
        pad_before = pad;
        let pad_on = |b: u16| front && pad_new & b != 0;
        // Up and Down held: after a third of a second, one step every third frame.
        let up_down = [
            crate::iat::real_async(i32::from(VK_UP)) as u16 & 0x8000 != 0 || pad & XINPUT_GAMEPAD_DPAD_UP != 0,
            crate::iat::real_async(i32::from(VK_DOWN)) as u16 & 0x8000 != 0 || pad & XINPUT_GAMEPAD_DPAD_DOWN != 0,
        ];
        let mut again = [false; 2];
        for i in 0..2 {
            held[i] = if front && up_down[i] { held[i] + 1 } else { 0 };
            again[i] = held[i] > 20 && held[i] % 3 == 0;
        }
        let f6 = crate::iat::real_async(0x75) as u16 & 0x8000 != 0;
        if front && f6 && !f6_before {
        }
        f6_before = f6;
        let pad_toggle = front && pad & XINPUT_GAMEPAD_RIGHT_SHOULDER != 0 && pad_new & XINPUT_GAMEPAD_DPAD_RIGHT != 0;
        // A menu key the picker also uses (a letter, a digit, Space, Backspace, Page Up/Down) is
        // the picker's while it is open: it types into the search, it does not close the menu.
        let key_is_pickers = picking() && more.contains(&settings::menu_key());
        let toggle = (pressed[0] && !key_is_pickers) || pad_toggle;
        let mut dirty = false;
        // The hints name the keys of what was used last.
        let by_pad = front && pad_new != 0;
        let by_keys = pressed.iter().any(|p| *p) || more_pressed.iter().any(|p| *p);
        if (by_pad || by_keys) && PAD.swap(by_pad, Relaxed) != by_pad {
            dirty = true;
        }
        if !capturing() {
            cap_armed = false;
        }
        if capturing() {
            // The "Menu key" row waits: the first key newly pressed becomes the menu key;
            // Escape (or B, or RB + D-pad Right) keeps the old one. The first frame only notes what
            // is held already. A key pressed with Alt, Ctrl or a Windows key held (Alt+Tab, Alt+F4)
            // is a shortcut, not a choice.
            let mut got = None;
            let mut cancel = more_pressed[0] || pad_on(XINPUT_GAMEPAD_B) || pad_toggle;
            let mods = [0x11, 0x12, 0x5B, 0x5C].iter().any(|vk| crate::iat::real_async(*vk) as u16 & 0x8000 != 0);
            for vk in 0x08u16..=0xFE {
                let down = crate::iat::real_async(i32::from(vk)) as u16 & 0x8000 != 0;
                let edge = cap_armed && front && !mods && down && !cap_before[usize::from(vk)];
                cap_before[usize::from(vk)] = down;
                if edge {
                    if vk == 0x1B {
                        cancel = true;
                    } else if got.is_none() && settings::key_allowed(vk) {
                        got = Some(vk);
                    }
                }
            }
            cap_armed = true;
            if let Some(k) = got {
                settings::set_menu_key(k);
                // The new key is held right now: not a press of the menu key.
                keys_before[0] = true;
                CAPTURE.store(false, Relaxed);
                crate::log(&format!("menu: the menu key is now {}", settings::menu_key_name()));
                dirty = true;
            } else if cancel {
                CAPTURE.store(false, Relaxed);
                dirty = true;
            }
        } else if toggle {
            let open = !OPEN.load(Relaxed);
            OPEN.store(open, Relaxed);
            PICK.store(0, Relaxed);
            dirty = true;
        } else if picking() {
            // The picker: letters and digits go into the search, the arrows and the wheel move
            // among the characters it leaves, Enter or A takes one, Escape or B goes back.
            let lead = PICK.load(Relaxed) - 1;
            let mut typed = query();
            let before = typed.clone();
            if more_pressed[1] {
                typed.pop();
            }
            if more_pressed[4] && !typed.is_empty() && typed.len() < 24 {
                typed.push(' ');
            }
            for (i, vk) in more.iter().enumerate().skip(5) {
                if more_pressed[i] && typed.len() < 24 {
                    typed.push((*vk as u8 as char).to_ascii_lowercase());
                }
            }
            if typed != before {
                if let Ok(mut q) = QUERY.lock() {
                    q.clone_from(&typed);
                }
                PICK_AT.store(0, Relaxed);
                dirty = true;
            }
            let all = lines(lead, &typed);
            let list = entries(&all);
            let last = list.len().saturating_sub(1);
            let at = PICK_AT.load(Relaxed).min(last);
            let mut to = at as i64;
            if pressed[1] || pad_on(XINPUT_GAMEPAD_DPAD_UP) || again[0] {
                to -= 1;
            }
            if pressed[2] || pad_on(XINPUT_GAMEPAD_DPAD_DOWN) || again[1] {
                to += 1;
            }
            let page = PICK_ROWS as i64 - 2;
            if pressed[3] || more_pressed[2] || pad_on(XINPUT_GAMEPAD_DPAD_LEFT) {
                to -= page;
            }
            if pressed[4] || more_pressed[3] || pad_on(XINPUT_GAMEPAD_DPAD_RIGHT) {
                to += page;
            }
            // The wheel: three characters a notch.
            let turned = WHEEL.swap(0, Relaxed);
            to -= i64::from(turned / 40);
            WHEEL.fetch_add(turned % 40, Relaxed);
            // X and Y on the pad: to the first character of the group before, or of the next.
            let group_start = |line: usize| (0..=line).rev().find(|&n| matches!(all[n], Line::Head(_))).unwrap_or(0);
            if let Some(&(line, _)) = list.get(at) {
                if pad_on(XINPUT_GAMEPAD_Y) {
                    if let Some(next) = (line + 1..all.len()).find(|&n| matches!(all[n], Line::Head(_))) {
                        to = list.iter().position(|e| e.0 > next).unwrap_or(last) as i64;
                    }
                }
                if pad_on(XINPUT_GAMEPAD_X) {
                    let start = group_start(line);
                    let before_it = if start == 0 { 0 } else { group_start(start - 1) };
                    to = list.iter().position(|e| e.0 >= before_it).unwrap_or(0) as i64;
                }
            }
            let to = to.clamp(0, last as i64) as usize;
            if to != at {
                PICK_AT.store(to, Relaxed);
                dirty = true;
            }
            if pressed[5] || pad_on(XINPUT_GAMEPAD_A) {
                if let Some(&(_, i)) = list.get(to) {
                    settings::set_character(lead, i);
                    crate::log(&format!("menu: {} plays as {} (picked from the list)", lead_name(lead), settings::character(lead).name));
                }
                PICK.store(0, Relaxed);
                dirty = true;
            } else if more_pressed[0] || pad_on(XINPUT_GAMEPAD_B) {
                PICK.store(0, Relaxed);
                dirty = true;
            }
        } else if OPEN.load(Relaxed) {
            let list = items();
            let row = ROW.load(Relaxed).min(list.len() - 1);
            let item = list[row];
            if pressed[1] || pad_on(XINPUT_GAMEPAD_DPAD_UP) || again[0] {
                ROW.store((row + list.len() - 1) % list.len(), Relaxed);
                dirty = true;
            }
            if pressed[2] || pad_on(XINPUT_GAMEPAD_DPAD_DOWN) || again[1] {
                ROW.store((row + 1) % list.len(), Relaxed);
                dirty = true;
            }
            if pressed[3] || pad_on(XINPUT_GAMEPAD_DPAD_LEFT) {
                change(item, -1);
                dirty = true;
            }
            if pressed[4] || pad_on(XINPUT_GAMEPAD_DPAD_RIGHT) {
                change(item, 1);
                dirty = true;
            }
            if pressed[5] || pad_on(XINPUT_GAMEPAD_A) {
                // On "plays as": the picker. On anything else: the same as Right.
                match item {
                    Item::Plays(lead) => open_picker(lead),
                    _ => change(item, 1),
                }
                dirty = true;
            }
        }
        // The wheel is ours only while the picker is open.
        if picking() && wheel_hook.is_null() {
            wheel_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_seen), GetModuleHandleW(std::ptr::null()), 0) };
        } else if !picking() && !wheel_hook.is_null() {
            unsafe { UnhookWindowsHookEx(wheel_hook) };
            wheel_hook = std::ptr::null_mut();
        }
        // Shown while open and the game is in front; placed over the game window's top left.
        let want = OPEN.load(Relaxed) && front;
        if want {
            let game = game_window();
            let mut p = POINT { x: 40, y: 40 };
            if !game.is_null() {
                unsafe { ClientToScreen(game, &mut p) };
            }
            let h = height();
            if h != cut_for {
                // The window's own shape: round corners, for the height it has now. The region
                // is the window's from here on.
                unsafe { SetWindowRgn(hwnd, CreateRoundRectRgn(0, 0, WIDTH + 1, h + 1, 32, 32), 1) };
                cut_for = h;
                dirty = true;
            }
            unsafe { SetWindowPos(hwnd, HWND_TOPMOST, p.x, p.y, WIDTH, h, SWP_NOACTIVATE | SWP_SHOWWINDOW) };
            // Also twice a second: what is known of a character (its looks, whether it can be
            // worn) comes in from the game's thread after the choice.
            if dirty || !shown || frame % 30 == 0 {
                unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            }
        } else if shown {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        shown = want;
        // Sixteen milliseconds, or less when a message is waiting (the wheel's come as messages
        // to this thread, and the mouse is held up until each is answered).
        let wait = poll.wait_ms(OPEN.load(Relaxed) || capturing());
        unsafe { MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait, QS_ALLINPUT) };
    }
}
