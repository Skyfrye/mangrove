//! Ultrawide (21:9, 32:9): `ultrawide = auto | on | off` in settings.ini (F10's Picture page),
//! `LARP_ULTRAWIDE` over it. **Off by default: nothing here reads or writes the title then.**
//!
//! On, the title is patched before it runs for a picture in the screen's shape: its output
//! presets and size, the camera and field-of-view aspect, the screen rectangle, the HUD and
//! menus (laid out at 4K proportions and drawn back at the picture's size), the full-screen
//! canvases, the loading art and the pause map. The lists are crate `larp-ultrawide`'s, a port
//! of VI-Ultrawide by outcome (<https://github.com/outcome/VI-Ultrawide>, MIT:
//! `licenses/VI-ULTRAWIDE-MIT.txt`); we saw the feature in the ByBogdy/victory-bogdy fork's
//! v2.4.0. Every edit names the bytes it expects: all of them are compared first and either
//! every edit is written or none is.
//!
//! `LARP_ULTRAWIDE_SIZE=WIDTHxHEIGHT` (with the option on or auto) asks for an exact picture,
//! for a 21:9 window on a 16:9 screen.

use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;

use larp_ultrawide::{Start, patches};

/// The picture the title is patched for this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub output: (u32, u32),
    /// The size its UI is laid out at, and its UI plane's.
    pub ui: (u32, u32),
}

static TARGET: OnceLock<Target> = OnceLock::new();

/// The picture the title is patched for; `None` while ultrawide is off or declined.
pub fn target() -> Option<Target> {
    TARGET.get().copied()
}

/// The pause submenus' hook keeps four words here (`patches` `menu_cave`).
static MENU_STATE: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

/// This start's decision from the option, the environment and the screen.
fn start() -> Start {
    let var = |name: &str| std::env::var(name).ok();
    let wish = larp_ultrawide::wish(var("LARP_ULTRAWIDE").as_deref(), larp_hle::settings::ultrawide_saved());
    if wish == larp_ultrawide::Wish::Off {
        // Nothing else is asked for: not the screen, not the sizes.
        return Start { wish, exact: None, picked: None, monitor: None };
    }
    Start {
        wish,
        exact: var("LARP_ULTRAWIDE_SIZE").as_deref().and_then(larp_ultrawide::parse_size),
        picked: larp_hle::settings::output_pick(),
        monitor: larp_hle::settings::screen_mode(),
    }
}

/// Patches the title image at `base` for this start's picture, if the option asks for one and
/// the image is the build the lists are for. Call after the settings file is loaded and after
/// every other hook, before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let s = start();
    if s.wish == larp_ultrawide::Wish::Off {
        return;
    }
    let Some(output) = larp_ultrawide::plan(s) else {
        println!(
            "ultrawide      {:?}: no patch (screen {:?}, picked size {:?}, LARP_ULTRAWIDE_SIZE {:?}): the picture stays the Resolution option's",
            s.wish, s.monitor, s.picked, s.exact
        );
        return;
    };
    match apply(blake3_hex, base, output) {
        Ok((ui, edits)) => {
            let _ = TARGET.set(Target { output, ui });
            larp_hle::settings::force_output(output.0, output.1);
            println!(
                "ultrawide      {:?}: picture {}x{}, UI laid out at {}x{}, {edits} edits (VI-Ultrawide by outcome)",
                s.wish, output.0, output.1, ui.0, ui.1
            );
        }
        Err(why) => println!("ultrawide      {:?}: not patched, the title runs as without it: {why}", s.wish),
    }
}

/// Compares every edit's expected bytes, then writes them all: the UI size and the edits' count.
fn apply(blake3_hex: &str, base: usize, output: (u32, u32)) -> Result<((u32, u32), usize), String> {
    if larp_game::hooks::hooks(blake3_hex).is_none() {
        return Err("no hook table for this build".to_owned());
    }
    let size = patches::BUILD.1 as usize;
    // SAFETY: the header page of the mapped image at `base`.
    let header = |rva: usize, n: usize| (rva + n <= 0x1000).then(|| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec());
    if patches::image_id(&header) != Some(patches::BUILD) {
        return Err("the image is not Xbox Series 1.0.2.1 (PE time stamp 0x6AF783D4)".to_owned());
    }
    // SAFETY: the image is this build (its header, above), mapped whole at `base`: `size` is its own.
    let read = |rva: usize, n: usize| (rva.checked_add(n)? <= size).then(|| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec());
    let page = larp_loader::near_code(base + size, patches::HUD_MEM).map_err(|e| format!("no memory near the image for the HUD page: {e}"))?;
    if page < base + size {
        return Err("the HUD page is not above the image".to_owned());
    }
    let list = patches::patch_list(output, page - base, MENU_STATE.as_ptr() as usize, &read).map_err(|bad| {
        let named: Vec<String> = bad.iter().take(8).map(|a| format!("{a:#x}")).collect();
        format!("the title's code differs at {} of the places ({})", bad.len(), named.join(", "))
    })?;
    // SAFETY: `page` is HUD_MEM zeroed bytes of ours, writable and executable, and the list's page fits it.
    unsafe { std::ptr::copy_nonoverlapping(list.hud_page.as_ptr(), page as *mut u8, list.hud_page.len().min(patches::HUD_MEM)) };
    for (i, (at, old, new)) in list.image.iter().enumerate() {
        // SAFETY: the image is mapped at `base`; `old` was just compared for every edit and is compared again by
        // the write; the edits are the port's whole instructions and its caves; no title code runs yet.
        if let Err(e) = unsafe { larp_loader::patch(base + at, old, new) } {
            // Compared a moment ago, so this is a page that would not take the write.
            return Err(format!("edit {i} of {} at title+{at:#x} was not written ({e}): THE TITLE IS HALF PATCHED, do not use this run", list.image.len()));
        }
    }
    Ok((patches::ui_size(output), list.image.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_ultrawide::Wish;

    /// With the switch off (the default) `install` returns at its first test: this is that test.
    #[test]
    fn off_and_unset_ask_for_nothing() {
        for (fixed, saved) in [(None, None), (Some("off"), Some("on")), (Some("0"), Some("auto")), (None, Some("off")), (Some(""), None)] {
            assert_eq!(larp_ultrawide::wish(fixed, saved), Wish::Off);
        }
        let off = Start { wish: Wish::Off, exact: Some((3440, 1440)), picked: None, monitor: Some((3440, 1440)) };
        assert_eq!(larp_ultrawide::plan(off), None);
        assert_eq!(target(), None, "no picture without an install that patched");
    }

    #[test]
    fn the_option_is_off_by_default_and_lists_auto_on_off() {
        let row = larp_game::settings::SETTINGS.iter().find(|s| s.key == "ultrawide").expect("the ultrawide row");
        assert_eq!(row.env, Some("LARP_ULTRAWIDE"));
        assert_eq!(row.target.layer_default(), Some("off"));
        let texts: Vec<&str> = row.choices.iter().map(|c| c.text).collect();
        assert_eq!(texts, ["off", "on", "auto"]);
        assert!(!row.target.in_block(), "it sets no field of the title's settings block");
    }
}
