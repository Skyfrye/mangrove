//! Ultrawide (21:9, 32:9): the picture, the HUD and the menus in the screen's shape, for the Xbox
//! Series 1.0.2.1 title. Off unless asked for (`ultrawide` in settings.ini, `LARP_ULTRAWIDE`).
//!
//! The patch lists ([`patches`]) are a port of VI-Ultrawide by outcome
//! (<https://github.com/outcome/VI-Ultrawide>, MIT: `licenses/VI-ULTRAWIDE-MIT.txt`). We saw the
//! feature built into a layer in the ByBogdy/victory-bogdy fork's v2.4.0, which added the Auto
//! choice; the rule for Auto here (a screen wider than 1.85:1 and no size picked) follows that
//! release's description, written anew.
//!
//! Nothing here touches memory: this crate decides ([`plan`]) and makes lists of edits with the
//! bytes each expects ([`patches::patch_list`]); `apps/larp` `ultrawide` checks and writes them.

pub mod patches;

#[cfg(test)]
mod image_check;

/// What the option asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wish {
    Off,
    On,
    /// On a screen wider than 16:9 only, and only while no output size is picked.
    Auto,
}

/// The option's text as a [`Wish`]: `on` (or `1`), `auto`, anything else off. `fixed` is the
/// environment's (`LARP_ULTRAWIDE`), which wins while it is not empty; `saved` the settings file's.
pub fn wish(fixed: Option<&str>, saved: Option<&str>) -> Wish {
    let text = fixed.map(str::trim).filter(|v| !v.is_empty()).or(saved.map(str::trim)).unwrap_or("");
    match text.to_ascii_lowercase().as_str() {
        "1" | "on" => Wish::On,
        "auto" => Wish::Auto,
        _ => Wish::Off,
    }
}

/// Whether a `w` x `h` screen is wider than 16:9, past 1366x768's rounding: wider than 1.85:1.
/// 17:9, 21:9 and 32:9 are; 16:9 and 16:10 are not.
pub fn wider_than_16_9((w, h): (u32, u32)) -> bool {
    u64::from(w) * 100 > u64::from(h) * 185
}

/// A size of `lines` lines in the shape of a `mw` x `mh` screen: the screen's own size at its own
/// lines, else the nearest even width, and no wider than 7680.
pub fn fitted((mw, mh): (u32, u32), lines: u32) -> (u32, u32) {
    if mh == 0 || lines == mh {
        return (mw, mh);
    }
    // Rounded to the nearest even number.
    let even = |n: u64, d: u64| ((n + d) / (2 * d) * 2) as u32;
    let w = even(u64::from(mw) * u64::from(lines), u64::from(mh));
    if w > 7680 {
        return (7680, even(7680 * u64::from(mh), u64::from(mw)));
    }
    (w, lines)
}

/// `WIDTHxHEIGHT` as a size, inside what the patches were made for (640x360 to 7680x4320, even).
pub fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.trim().split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    ((640..=7680).contains(&w) && (360..=4320).contains(&h) && w % 2 == 0 && h % 2 == 0).then_some((w, h))
}

/// The inputs of one start's decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub wish: Wish,
    /// `LARP_ULTRAWIDE_SIZE`: an exact picture size, for a test window on a 16:9 screen. Used
    /// only while the option is on or auto.
    pub exact: Option<(u32, u32)>,
    /// The output size the player picked (the Resolution option set to a size); `None` while it
    /// is left to the screen or the title.
    pub picked: Option<(u32, u32)>,
    /// The primary screen's mode.
    pub monitor: Option<(u32, u32)>,
}

/// The picture this start patches the title for; `None`: no patch at all.
///
/// Off: never. An exact size: that size (on or auto). On: the screen's shape, at the picked
/// size's lines or else the screen's own size. Auto: the screen's own size, only on a screen
/// wider than 16:9 and only while no size is picked (a picked size is used as it is).
pub fn plan(s: Start) -> Option<(u32, u32)> {
    let size = match s.wish {
        Wish::Off => return None,
        _ if s.exact.is_some() => s.exact?,
        Wish::Auto if s.picked.is_some() || !s.monitor.is_some_and(wider_than_16_9) => return None,
        Wish::Auto => s.monitor?,
        Wish::On => {
            let m = s.monitor?;
            fitted(m, s.picked.map_or(m.1, |p| p.1))
        }
    };
    // A 16:9 picture of one of the title's own sizes needs no patch: the Resolution option has it.
    let listed = [(3840, 2160), (2560, 1440), (1920, 1080), (1664, 936), (1280, 720)].contains(&size);
    let in_range = (640..=7680).contains(&size.0) && (360..=4320).contains(&size.1);
    (!listed && in_range && covered(size)).then_some(size)
}

/// Whether this layer's own capacities (`apps/larp` hooks: the write-combined heap committed on
/// demand, the enlarged page pool, the back-buffer block sized from the output) cover a picture
/// of this size: the lists here leave those to it. VI-Ultrawide grows them itself past 4K's
/// pixels at the title's two-thirds render, or past a 6450x2700 UI; a layer with these
/// capacities was said to cover up to 14.4 million of them. Past that: no patch.
pub fn covered(res: (u32, u32)) -> bool {
    let render = u64::from(res.0) * u64::from(res.1);
    let (uw, uh) = patches::ui_size(res);
    let ui = u64::from(uw) * u64::from(uh);
    let needs_more = render > 3840 * 2160 || ui > 6450 * 2700;
    !needs_more || render.max(ui) <= 14_400_000
}

/// The bytes of the title's two back-buffer sets for an `output` picture with its UI plane at
/// `ui`: two RGBA8 buffers each, in 128x128 tiles of 64 KiB, rounded up to 2 MiB (the block's
/// budget, which the title checks to within 2 MiB; the lists turn that check off).
pub fn backbuffer_bytes(output: (u32, u32), ui: (u32, u32)) -> Option<u32> {
    let surface = |(w, h): (u32, u32)| u64::from(w.div_ceil(128)) * u64::from(h.div_ceil(128)) * 0x1_0000;
    u32::try_from((2 * surface(ui) + 2 * surface(output)).next_multiple_of(0x20_0000)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: [(u32, u32); 7] = [(2560, 1080), (3440, 1440), (3840, 1600), (3840, 1080), (5120, 1440), (5120, 2160), (4096, 2160)];
    const NOT_WIDE: [(u32, u32); 8] = [(1920, 1080), (2560, 1440), (3840, 2160), (1366, 768), (1360, 768), (1920, 1200), (2560, 1600), (1280, 1024)];

    fn start(wish: Wish, monitor: (u32, u32)) -> Start {
        Start { wish, exact: None, picked: None, monitor: Some(monitor) }
    }

    #[test]
    fn the_environment_wins_over_the_file_and_unknown_text_is_off() {
        assert_eq!(wish(None, None), Wish::Off);
        assert_eq!(wish(None, Some("auto")), Wish::Auto);
        assert_eq!(wish(Some("off"), Some("auto")), Wish::Off);
        assert_eq!(wish(Some("ON"), Some("off")), Wish::On);
        assert_eq!(wish(Some("1"), None), Wish::On);
        assert_eq!(wish(Some("0"), Some("on")), Wish::Off);
        assert_eq!(wish(Some("  "), Some("on")), Wish::On, "an empty variable fixes nothing");
        assert_eq!(wish(Some("wide"), Some("on")), Wish::Off);
    }

    #[test]
    fn only_screens_wider_than_1_85_count_as_wide() {
        for s in WIDE {
            assert!(wider_than_16_9(s), "{s:?}");
        }
        for s in NOT_WIDE {
            assert!(!wider_than_16_9(s), "{s:?}");
        }
        assert!(!wider_than_16_9((1850, 1000)) && wider_than_16_9((1851, 1000)));
    }

    #[test]
    fn off_patches_nothing_whatever_else_is_set() {
        for monitor in WIDE.iter().chain(&NOT_WIDE) {
            for exact in [None, Some((2560, 1080)), Some((3440, 1440))] {
                for picked in [None, Some((2560, 1440))] {
                    let s = Start { wish: Wish::Off, exact, picked, monitor: Some(*monitor) };
                    assert_eq!(plan(s), None, "{s:?}");
                }
            }
        }
        assert_eq!(plan(Start { wish: Wish::Off, exact: Some((3440, 1440)), picked: None, monitor: None }), None);
    }

    #[test]
    fn auto_is_the_wide_screens_own_size_while_no_size_is_picked() {
        for m in [(2560, 1080), (3440, 1440), (3840, 1600), (5120, 1440)] {
            assert_eq!(plan(start(Wish::Auto, m)), Some(m));
            let picked = Start { picked: Some((2560, 1440)), ..start(Wish::Auto, m) };
            assert_eq!(plan(picked), None, "a picked size is used as it is");
        }
        for m in NOT_WIDE {
            assert_eq!(plan(start(Wish::Auto, m)), None, "{m:?}");
        }
        assert_eq!(plan(Start { wish: Wish::Auto, exact: None, picked: None, monitor: None }), None, "no screen known");
    }

    #[test]
    fn on_takes_the_screens_shape_at_the_picked_lines() {
        assert_eq!(plan(start(Wish::On, (3440, 1440))), Some((3440, 1440)));
        let at = |m, lines| plan(Start { picked: Some((0, lines)), ..start(Wish::On, m) });
        assert_eq!(at((3440, 1440), 1080), Some((2580, 1080)));
        assert_eq!(at((5120, 1440), 1080), Some((3840, 1080)));
        assert_eq!(at((2560, 1080), 1440), Some((3414, 1440)));
        assert_eq!(at((2560, 1600), 1440), Some((2304, 1440)), "16:10");
        assert_eq!(plan(start(Wish::On, (2560, 1440))), None, "a 16:9 screen: the title's own size, no patch");
        assert_eq!(at((1920, 1080), 1440), None);
    }

    #[test]
    fn an_exact_size_is_for_on_and_auto_and_must_be_one_the_layer_covers() {
        for wish in [Wish::On, Wish::Auto] {
            let s = Start { wish, exact: Some((2560, 1080)), picked: Some((1920, 1080)), monitor: Some((2560, 1440)) };
            assert_eq!(plan(s), Some((2560, 1080)), "a 21:9 window on a 16:9 screen");
        }
        let s = Start { wish: Wish::On, exact: Some((1920, 1080)), picked: None, monitor: Some((3440, 1440)) };
        assert_eq!(plan(s), None, "one of the title's own sizes needs no patch");
        let s = Start { wish: Wish::On, exact: Some((7680, 2160)), picked: None, monitor: Some((7680, 2160)) };
        assert_eq!(plan(s), None, "past the layer's capacities");
    }

    #[test]
    fn sizes_fit_the_screens_shape_with_an_even_width() {
        assert_eq!(fitted((3440, 1440), 1440), (3440, 1440));
        assert_eq!(fitted((3440, 1440), 1080), (2580, 1080));
        assert_eq!(fitted((2560, 1080), 1440), (3414, 1440));
        assert_eq!(fitted((3840, 1600), 1440), (3456, 1440));
        assert_eq!(fitted((1920, 1080), 1440), (2560, 1440));
        assert_eq!(fitted((5120, 1440), 2400), (7680, 2160), "no wider than 7680");
        assert_eq!(parse_size(" 3440x1440 "), Some((3440, 1440)));
        assert_eq!(parse_size("2560X1080"), Some((2560, 1080)));
        for bad in ["", "3440", "3441x1440", "320x200", "9000x1440", "axb"] {
            assert_eq!(parse_size(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_layers_capacities_cover_the_common_wide_sizes() {
        for res in [(2560, 1080), (3440, 1440), (3840, 1600), (5120, 1440), (5120, 2160), (3840, 1080)] {
            assert!(covered(res), "{res:?}");
        }
        assert!(!covered((7680, 2160)));
    }

    #[test]
    fn the_back_buffer_block_holds_the_picture_and_its_ui_plane() {
        // 3440x1440 takes 27 by 12 tiles, its 5160x2160 UI 41 by 17: (324 + 697) * 2 * 64 KiB = 127.6 MiB.
        assert_eq!(backbuffer_bytes((3440, 1440), (5160, 2160)), Some(0x0800_0000));
        assert_eq!(backbuffer_bytes((1920, 1080), (3840, 2160)), Some(0x0520_0000), "the stock Series S block");
        assert_eq!(backbuffer_bytes((2560, 1080), patches::ui_size((2560, 1080))), Some(0x06C0_0000));
    }
}
