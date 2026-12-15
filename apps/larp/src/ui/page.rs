// Ported from Ignition's MainForm.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! What a page that draws its own body (Mods, Saves, Settings, Log, Crash) answers to: a paint into the
//! card's body, the mouse, wheel, key and character messages of the window (in window pixels), a step for
//! its animations and background work, and the cursor it wants. The window has ONE input path
//! (`window.rs`, `Win::route`): the popups drawn over the window (`mods_kit` overlays, the Controls window)
//! take everything while one is open, else the view of the page shown (`App::page_views`) gets it. See
//! `mods_kit.rs` for the pieces the views are made of; `pages.rs` hosts the pages built from `kit.rs`.

use super::controls::Canvas;
use super::gdip::Rect;

/// One input message, with its position in the window's client pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageEvent {
    Move(i32, i32),
    Leave,
    Down(i32, i32),
    Up(i32, i32),
    /// The right button went up (the Controls window: the default key back).
    RightUp(i32, i32),
    /// x, y, wheel delta (120 per notch, positive up).
    Wheel(i32, i32, i32),
    /// Virtual key, Ctrl held, Shift held.
    Key(u32, bool, bool),
    /// A typed UTF-16 unit.
    Char(u16),
    /// A key went up (the Controls window: a modifier let go alone is a key).
    KeyUp(u32),
    /// A mouse button other than the left and right went down: the virtual key (4 middle, 5 and 6 the
    /// side buttons; the Controls window takes them as keys).
    Button(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    Arrow,
    Hand,
    IBeam,
}

/// What the page agents hang on.
pub trait PageView {
    /// The card's body area (below the header), in the card's own pixels; `c` is at the card's origin
    /// (`c.ox`, `c.oy` are the card's place in the window).
    fn paint(&mut self, c: &Canvas, body: Rect);
    /// A click inside the body (coordinates relative to `body`); true if handled.
    fn click(&mut self, _x: i32, _y: i32) -> bool {
        false
    }
    /// An input message of the window; true when the page used it (the window then leaves it alone).
    fn event(&mut self, _e: &PageEvent) -> bool {
        false
    }
    /// One frame of animation and a look at background work; true while something still moves.
    fn step(&mut self) -> bool {
        false
    }
    /// A test or screenshot command (`launcher-shot`); pages that have none ignore it.
    fn script(&mut self, _cmd: &str) {}
    /// The page was switched to.
    fn opened(&mut self) {}
    /// The cursor over a point of the window.
    fn cursor(&self, _x: i32, _y: i32) -> Cursor {
        Cursor::Arrow
    }
    /// A text caret is showing: the window repaints on its slow timer so it blinks.
    fn blinking(&self) -> bool {
        false
    }
}
