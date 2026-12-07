//! Text for the title's own settings rows that its Settings screen hides
//! (`super::firstperson` makes them visible): the first-person group of
//! the Camera tab and the first-person look and aim group of the Controls
//! tab. The rows are the title's; their member records (their parser
//! records in the image, by offset) tell them apart, as rows of the two
//! look and aim groups share their text keys.
//!
//! A row whose name key has no text in the title's table gets ours under
//! the title's key; a row of the first-person look and aim group gets a
//! key of ours, so that its name says first person (the title's key is the
//! third-person row's). Descriptions likewise.

use super::gfxtab::joaat;

/// How a row's name or description goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    /// Under the title's own key (which has no text).
    Title,
    /// Under a key of ours written into the row.
    Ours,
}

/// A hidden row: its member record's offset in the image, its name and how
/// it goes in, its description and how it goes in.
struct Row {
    record: usize,
    label: &'static str,
    label_key: Key,
    about: &'static str,
    about_key: Key,
}

const AT_ONCE: &str = "Takes effect at once.";

/// The rows, Camera tab first.
const ROWS: &[Row] = &[
    Row {
        record: 0x6C3_2F65,
        label: "Field of View (First Person)",
        label_key: Key::Title,
        about: "How wide the view is in first person on foot.",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_2F91,
        label: "Field of View in Vehicles (First Person)",
        label_key: Key::Title,
        about: "How wide the view is in first person in a vehicle.",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_2FBD,
        label: "Auto Level (First Person)",
        label_key: Key::Title,
        about: "Levels the first-person camera back to the horizon as you move.",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_2FE9,
        label: "Head Bob (First Person)",
        label_key: Key::Title,
        about: "How much the first-person camera moves with your character's head when walking and running.",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_3015,
        label: "Ragdoll (First Person)",
        label_key: Key::Title,
        about: "Keeps the first-person camera when your character falls or is knocked down. Off: the camera goes to third person until you get up.",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_3041,
        label: "Cover (First Person)",
        label_key: Key::Title,
        about: "Keeps the first-person camera while in cover. Off: taking cover switches to third person.",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_306D,
        label: "Vehicles (First Person)",
        label_key: Key::Title,
        about: "Allows the first-person camera in vehicles.",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_30C5,
        label: "Underwater",
        label_key: Key::Title,
        about: "Keeps the first-person camera when swimming underwater.",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_35D3,
        label: "Control Scheme (First Person)",
        label_key: Key::Title,
        about: "The control scheme used in first person.",
        about_key: Key::Ours,
    },
    Row {
        record: 0x6C3_36B9,
        label: "Horizontal Look Sensitivity (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_36E5,
        label: "Vertical Look Sensitivity (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_3711,
        label: "Horizontal Aim Sensitivity (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_373D,
        label: "Vertical Aim Sensitivity (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_3769,
        label: "Look Acceleration (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_3795,
        label: "Aim Acceleration (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_37C1,
        label: "Horizontal Look Sensitivity (Mouse, First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_37ED,
        label: "Vertical Look Sensitivity (Mouse, First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_3819,
        label: "Horizontal Mouse Aim Sensitivity (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_3845,
        label: "Vertical Mouse Aim Sensitivity (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
    Row {
        record: 0x6C3_3871,
        label: "Aim Response Curve (First Person)",
        label_key: Key::Ours,
        about: "",
        about_key: Key::Title,
    },
];

/// The visibility conditions of the Controls tab's third-person mouse
/// look and aim sensitivity rows (records 0x6C33A61, 0x6C33A8D, 0x6C33AB9,
/// 0x6C33AE5; the condition component's bytes in the image's data: flag,
/// value, flag, value). Each asks for dependency flag 5 (the console's
/// "mouse in use", compiled to "false") to answer 1; [`install`] makes it
/// ask flag 1 (always 1) instead.
const MOUSE_ROW_CONDITIONS: [usize; 4] = [0x6C5_81DC, 0x6C5_8208, 0x6C5_8234, 0x6C5_8260];
const MOUSE_ROW_WAS: [u8; 4] = [0, 0, 5, 1];
const MOUSE_ROW_NOW: [u8; 4] = [0, 0, 1, 1];

/// Whether the Controls tab shows the title's third-person mouse
/// sensitivity rows (`LARP_HIDDEN_ROWS=1`; off by default: whether the
/// title reads them on PC is not known).
pub fn rows_wanted() -> bool {
    std::env::var("LARP_HIDDEN_ROWS").is_ok_and(|v| v == "1")
}

/// Shows the third-person mouse sensitivity rows if asked for
/// ([`rows_wanted`]).
///
/// # Safety
/// `base` is the mapped title image of [`super::firstperson::BUILD`], and
/// no title thread runs.
pub unsafe fn install(base: usize) {
    if !rows_wanted() {
        return;
    }
    let mut shown = 0;
    for at in MOUSE_ROW_CONDITIONS {
        // SAFETY: the caller's promise; `patch_bytes` compares the bytes first.
        match unsafe { larp_loader::callhook::patch_bytes(base + at, &MOUSE_ROW_WAS, &MOUSE_ROW_NOW) } {
            Ok(()) => shown += 1,
            Err(e) => println!("hidden rows    the condition at t+{at:#x} not changed: {e}"),
        }
    }
    println!("hidden rows    the Controls tab shows {shown} of the title's 4 third-person mouse sensitivity rows (LARP_HIDDEN_ROWS)");
}

/// Records of hidden members whose rows stay hidden: the first-person
/// group's bool at block +0x103 (its name key, 0xEFD8009A, has no text
/// anywhere and its use is unknown).
const LEFT_OUT: &[usize] = &[0x6C3_3099];

/// Whether the row of the member whose record is at image offset `record`
/// is left out of the screen.
pub fn left_out(record: usize) -> bool {
    LEFT_OUT.contains(&record)
}

/// Our key for a row's name or description.
fn our_key(record: usize, about: bool) -> u32 {
    joaat(&format!("LARP_HID_{record:X}{}", if about { "_DESC" } else { "" }))
}

/// The keys and text the row of the member at image offset `record` gets:
/// for its name, then its description, the key to write into the row (if
/// any) and the text to put in under the row's key.
pub fn text_of(record: usize) -> Option<[(Option<u32>, String); 2]> {
    let r = ROWS.iter().find(|r| r.record == record)?;
    let label = (matches!(r.label_key, Key::Ours).then(|| our_key(record, false)), r.label.to_owned());
    let about = if r.about.is_empty() {
        (None, String::new())
    } else {
        (matches!(r.about_key, Key::Ours).then(|| our_key(record, true)), format!("{} {AT_ONCE}", r.about))
    };
    Some([label, about])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_has_a_name_and_the_unknown_one_is_left_out() {
        for r in ROWS {
            let [label, _] = text_of(r.record).expect("text");
            assert!(!label.1.is_empty());
            assert!(!left_out(r.record));
        }
        assert!(left_out(0x6C3_3099) && text_of(0x6C3_3099).is_none());
    }
}
