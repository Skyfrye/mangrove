//! The text of the graphics tab of the title's Settings screen: the tab's
//! name, its sections' names, and each row's name and description, by the
//! field of the settings block the row sets. The title's rows carry text
//! keys of their own, which this build's text table lacks (the console
//! build never shows the tab); our text goes in under them
//! (`super::gfxtext`), and under keys of ours for a row with none.

use larp_game::settings::{Page, SETTINGS, Setting, TAB_LEFT_OUT, Target, waits_for_start};

/// joaat, the title's text-key hash (lower case).
pub const fn joaat(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        h = h.wrapping_add(b[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// The tab's text key (`PM_SCR_GRAPHICS`, the title's own key for it).
pub const TAB: u32 = 0x9A46_CDB1;

/// The parts of the settings block the tab's rows set: their offsets in
/// the block, and the name of a section of their rows.
pub const PARTS: [(usize, &str); 3] =
    [(0x460, "Graphics"), (0x4E0, "Advanced graphics"), (0x628, "Display output")];

/// What a row without an option of ours sets: its field's offset in the
/// block, its name and what it does. Neither is on the title's restart
/// list: a change of either takes effect at once and lasts until the game
/// is closed.
const EXTRA: &[(usize, &str, &str)] = &[
    (
        0x510,
        "FSR sharpening (title's)",
        "The title's own FSR sharpening. On PC the upscaled picture's sharpening is the layer's: F10, Upscaler sharpening.",
    ),
    (
        0x5B0,
        "Sharpening (title's)",
        "The title's own sharpening. It never runs while DLSS or FSR upscales: the layer's sharpening does (F10, Upscaler sharpening).",
    ),
];

/// When a change made in the tab takes effect: a field of the title's
/// restart list or a ray-tracing one waits for the next start
/// (`super::screen_set`), the rest goes in at once.
fn when_text(at: usize) -> &'static str {
    if waits_for_start(at) {
        "Restart required: a change made here is kept and takes effect at the next start."
    } else {
        "Takes effect at once."
    }
}

/// The option of ours that sets the field at `at` alone.
fn option_at(at: usize) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| matches!(s.target, Target::Field { at: a, .. } if a == at))
}

/// The name and the description of the row that sets the field at `at` of
/// the settings block, if we have them.
pub fn row_text(at: usize) -> Option<(String, String)> {
    let (label, about) = if let Some(s) = option_at(at) {
        let mut about = format!("{} {}", s.about, when_text(at));
        if s.page == Page::Untested {
            about.push_str(" Its effect on PC was not checked.");
        }
        (s.label.to_owned(), about)
    } else {
        let &(_, label, about) = EXTRA.iter().find(|e| e.0 == at)?;
        (label.to_owned(), format!("{about} {} Its effect on PC was not checked.", when_text(at)))
    };
    Some((label, about))
}

/// Whether the tab shows the row of the field at `at`
/// ([`larp_game::settings::TAB_LEFT_OUT`]).
pub fn shown(at: usize) -> bool {
    !TAB_LEFT_OUT.contains(&at)
}

/// Our key for the name of the row of the field at `at`, for a row the
/// title gave none.
pub fn label_key(at: usize) -> u32 {
    joaat(&format!("LARP_GFX_{at:X}"))
}

/// Our key for the description of the row of the field at `at`.
pub fn about_key(at: usize) -> u32 {
    joaat(&format!("LARP_GFX_{at:X}_DESC"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_matches_the_title() {
        assert_eq!(joaat("PM_SCR_DISPLAY"), 0xC399_A717);
        assert_eq!(joaat("GFX_MASTER_QUALITY_PRESET"), 0x727F_C65C);
    }

    #[test]
    fn every_field_of_ours_in_the_parts_has_text() {
        for s in SETTINGS {
            if let Target::Field { at, .. } = s.target
                && at >= 0x460
            {
                let (label, about) = row_text(at).expect("text");
                assert!(!label.is_empty() && !about.is_empty());
            }
        }
        for e in EXTRA {
            assert!(row_text(e.0).is_some());
        }
    }

    #[test]
    fn a_restart_list_row_says_it_waits_for_the_next_start() {
        // soft shadows: on the restart list; decals: not.
        for (at, waits) in [(0x5AC, true), (0x494, true), (0x588, true), (0x500, false), (0x5B0, false)] {
            let (_, about) = row_text(at).expect("text");
            assert_eq!(about.contains("Restart required"), waits, "{at:#x}: {about}");
            assert_eq!(about.contains("Takes effect at once"), !waits, "{at:#x}: {about}");
        }
        assert!(!shown(0x498) && !shown(0x664) && shown(0x5AC));
        // Kept at the console's since build 17: no row, no option.
        assert!(!shown(0x4CC) && !shown(0x591) && row_text(0x4CC).is_none() && row_text(0x591).is_none());
    }
}
