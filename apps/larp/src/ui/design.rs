// Ported from Ignition's Design.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `Design.cs`: the launcher's look in two choices made apart (launcher.ini's `design` and `colors`):
//! the Design (arrangement, fonts, corners, letter case) and the Colors (the palette). Any design goes
//! with any colors. Read once when the window starts. Based on Ignition by zro (MIT); the Rafa design and
//! colors are Launcher do Rafa's window (RParagon, MIT; `rafa.rs`).

use std::sync::OnceLock;

use super::gdip::Color;

const fn c(r: u8, g: u8, b: u8) -> Color {
    Color::rgb(r, g, b)
}
const BLACK: Color = Color::BLACK;
const WHITE: Color = Color::WHITE;

/// A colour set ("Palette" in the original's list of `Design`s).
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub code: &'static str,
    pub name: &'static str,
    pub light: bool,
    pub play_rim: i32,
    // the window, the sidebar and the cards and popups
    pub window: Color,
    pub sidebar: Color,
    pub sidebar_idle: Color,
    pub sidebar_line: Color,
    pub surface: Color,
    pub surface_line: Color,
    pub heading: Color,
    pub text: Color,
    pub body: Color,
    pub muted: Color,
    pub label: Color,
    // inputs and plain (unchosen) buttons
    pub control: Color,
    pub control_hover: Color,
    pub control_line: Color,
    pub control_line_focus: Color,
    pub control_text: Color,
    pub disabled: Color,
    // the chosen pill, the main button of a popup and a ticked box
    pub primary: Color,
    pub primary_hover: Color,
    pub on_primary: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub on_accent: Color,
    pub log_back: Color,
    pub log_text: Color,
    pub menu: Color,
    pub menu_hover: Color,
    pub menu_line: Color,
    // the Play button
    pub play_top: Color,
    pub play_bottom: Color,
    pub play_bottom_hover: Color,
    pub play_text: Color,
    pub play_border: Color,
}

/// How the window is arranged (`Design.Styles`).
#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub code: &'static str,
    pub name: &'static str,
    /// "rafa", "classic", "showcase", "dashboard" or "library".
    pub shell: &'static str,
    /// None: Helvetica Now (or Arial); else "segoe", "bahnschrift" or "consolas".
    pub font: Option<&'static str>,
    /// None: the font's heaviest weight; "impact".
    pub display: Option<&'static str>,
    pub round: f32,
    pub caps: bool,
    pub default_colors: &'static str,
}

/// The first is the default (a launcher.ini without `design`): Rafa, the port of Launcher do Rafa's window
/// (`rafa.rs`). Classic is the Ignition port; Showcase, Dashboard and Library its other arrangements.
pub const STYLES: [Style; 5] = [
    Style { code: "rafa", name: "Rafa", shell: "rafa", font: Some("segoe"), display: Some("impact"), round: 1.0, caps: true, default_colors: "rafa" },
    Style { code: "classic", name: "Classic", shell: "classic", font: None, display: None, round: 1.0, caps: true, default_colors: "mangrove" },
    Style { code: "showcase", name: "Showcase", shell: "showcase", font: Some("segoe"), display: None, round: 1.6, caps: false, default_colors: "amber" },
    Style { code: "dashboard", name: "Dashboard", shell: "dashboard", font: Some("bahnschrift"), display: Some("impact"), round: 1.4, caps: false, default_colors: "ember" },
    Style { code: "library", name: "Library", shell: "library", font: Some("segoe"), display: Some("impact"), round: 1.8, caps: false, default_colors: "paper" },
];

/// The design and colors in use, put together (`Design.Current`).
#[derive(Clone, Copy, Debug)]
pub struct Design {
    pub p: Palette,
    pub style: Style,
}

impl Design {
    pub fn shell(&self) -> &'static str {
        self.style.shell
    }
    pub fn shelled(&self) -> bool {
        self.style.shell != "classic"
    }
}

static CURRENT: OnceLock<Design> = OnceLock::new();

/// Overrides what launcher.ini says (the screenshot command): before the first `current()`.
pub fn force(design: &str, colors: Option<&str>) {
    let _ = CURRENT.set(resolve(design, colors));
}

/// Reads launcher.ini once (`ini`: the package folder's file).
pub fn current() -> &'static Design {
    CURRENT.get_or_init(|| {
        // LARP_DESIGN=<code>: for test runs only, nothing is written to launcher.ini
        if let Ok(d) = std::env::var("LARP_DESIGN") {
            if STYLES.iter().any(|s| s.code == d.trim().to_ascii_lowercase()) {
                return resolve(&d, None);
            }
        }
        let ini = super::package::read_ini(&super::package::launcher_ini());
        resolve(ini.get("design").map_or("", String::as_str), ini.get("colors").map(String::as_str))
    })
}

fn resolve(design: &str, colors: Option<&str>) -> Design {
    let design = design.trim().to_ascii_lowercase();
    let want = colors.map(|c| c.trim().to_ascii_lowercase()).map(|c| if c == "ignition" { "mangrove".to_owned() } else { c });
    let found = STYLES.iter().find(|d| d.code == design).copied();
    let mut palette = want.as_deref().and_then(|c| PALETTES.iter().find(|p| p.code == c)).copied();
    let style = match found {
        Some(s) => s,
        None => {
            // an older launcher.ini: "design" named the colors, in the classic arrangement of its day
            if palette.is_none() {
                let d = if design == "ignition" { "mangrove" } else { design.as_str() };
                palette = PALETTES.iter().find(|p| p.code == d).copied();
            }
            if palette.is_some() { STYLES[1] } else { STYLES[0] }
        }
    };
    let p = palette.or_else(|| PALETTES.iter().find(|p| p.code == style.default_colors).copied()).unwrap_or(PALETTES[0]);
    Design { p, style }
}

/// The colors (`Design.Palettes`).
pub const PALETTES: [Palette; 8] = [
    // Launcher do Rafa's colours (MainWindow.axaml): #0B0912 under everything, the PLAY pink #FF2A6D,
    // pink text #FF7AA2, lilac-grey text; the pages' widgets take them from here
    Palette {
        code: "rafa", name: "Rafa", light: false, play_rim: 0,
        window: c(11, 9, 18),
        sidebar: c(9, 7, 13),
        sidebar_idle: c(166, 155, 179),
        sidebar_line: c(26, 24, 33),
        surface: c(16, 12, 24),
        surface_line: c(38, 32, 48),
        heading: WHITE,
        text: c(236, 232, 242),
        body: c(201, 193, 214),
        muted: c(154, 147, 171),
        label: c(255, 106, 149),
        control: c(30, 25, 40),
        control_hover: c(44, 37, 58),
        control_line: c(64, 56, 78),
        control_line_focus: c(255, 42, 109),
        control_text: c(240, 236, 246),
        disabled: c(110, 104, 122),
        primary: c(255, 42, 109),
        primary_hover: c(255, 79, 136),
        on_primary: WHITE,
        accent: c(255, 122, 162),
        accent_hover: c(255, 209, 102),
        on_accent: c(11, 9, 18),
        log_back: c(8, 6, 12),
        log_text: c(214, 206, 226),
        menu: c(22, 17, 32),
        menu_hover: c(44, 34, 60),
        menu_line: c(58, 48, 74),
        play_top: c(255, 42, 109),
        play_bottom: c(255, 143, 61),
        play_bottom_hover: c(255, 170, 92),
        play_text: WHITE,
        play_border: c(180, 30, 80),
    },
    Palette {
        code: "mangrove", name: "Mangrove", light: false, play_rim: 230,
        window: BLACK,
        sidebar: BLACK,
        sidebar_idle: c(172, 172, 172),
        sidebar_line: c(48, 48, 48),
        surface: c(22, 23, 27),
        surface_line: c(58, 59, 64),
        heading: WHITE,
        text: WHITE,
        body: c(168, 170, 176),
        muted: c(135, 135, 135),
        label: c(138, 140, 146),
        control: c(17, 18, 21),
        control_hover: c(32, 33, 38),
        control_line: c(62, 63, 68),
        control_line_focus: c(120, 120, 126),
        control_text: c(228, 228, 232),
        disabled: c(110, 110, 114),
        primary: WHITE,
        primary_hover: c(226, 226, 226),
        on_primary: BLACK,
        accent: c(245, 166, 35),
        accent_hover: c(255, 189, 80),
        on_accent: BLACK,
        log_back: c(12, 13, 16),
        log_text: c(200, 200, 204),
        menu: c(17, 17, 17),
        menu_hover: c(42, 42, 42),
        menu_line: c(40, 40, 40),
        play_top: c(252, 252, 252),
        play_bottom: c(204, 204, 204),
        play_bottom_hover: c(224, 224, 224),
        play_text: c(26, 26, 26),
        play_border: c(96, 96, 96),
    },
    Palette {
        code: "neon", name: "Neon", light: false, play_rim: 110,
        window: c(9, 5, 18),
        sidebar: c(13, 7, 26),
        sidebar_idle: c(176, 160, 205),
        sidebar_line: c(52, 32, 84),
        surface: c(21, 12, 38),
        surface_line: c(72, 40, 112),
        heading: WHITE,
        text: WHITE,
        body: c(192, 178, 218),
        muted: c(142, 122, 172),
        label: c(196, 120, 235),
        control: c(31, 18, 54),
        control_hover: c(50, 29, 84),
        control_line: c(92, 52, 142),
        control_line_focus: c(255, 64, 170),
        control_text: c(236, 228, 248),
        disabled: c(110, 96, 134),
        primary: c(255, 46, 151),
        primary_hover: c(255, 98, 182),
        on_primary: WHITE,
        accent: c(0, 229, 255),
        accent_hover: c(120, 242, 255),
        on_accent: c(9, 5, 18),
        log_back: c(12, 6, 24),
        log_text: c(214, 198, 240),
        menu: c(21, 12, 38),
        menu_hover: c(52, 30, 88),
        menu_line: c(72, 40, 112),
        play_top: c(255, 78, 176),
        play_bottom: c(196, 20, 124),
        play_bottom_hover: c(222, 40, 146),
        play_text: WHITE,
        play_border: c(120, 10, 82),
    },
    Palette {
        code: "terminal", name: "Terminal", light: false, play_rim: 0,
        window: BLACK,
        sidebar: c(3, 8, 5),
        sidebar_idle: c(80, 190, 120),
        sidebar_line: c(24, 70, 40),
        surface: c(5, 11, 7),
        surface_line: c(28, 92, 52),
        heading: c(150, 255, 185),
        text: c(150, 255, 185),
        body: c(88, 200, 128),
        muted: c(58, 140, 88),
        label: c(64, 176, 104),
        control: c(7, 18, 11),
        control_hover: c(14, 38, 22),
        control_line: c(36, 116, 66),
        control_line_focus: c(120, 255, 160),
        control_text: c(150, 255, 185),
        disabled: c(40, 92, 60),
        primary: c(57, 255, 136),
        primary_hover: c(150, 255, 190),
        on_primary: BLACK,
        accent: c(255, 182, 0),
        accent_hover: c(255, 210, 90),
        on_accent: BLACK,
        log_back: BLACK,
        log_text: c(110, 255, 160),
        menu: c(5, 11, 7),
        menu_hover: c(16, 44, 26),
        menu_line: c(28, 92, 52),
        play_top: c(57, 255, 136),
        play_bottom: c(22, 184, 84),
        play_bottom_hover: c(40, 214, 104),
        play_text: BLACK,
        play_border: c(10, 92, 42),
    },
    Palette {
        code: "daylight", name: "Daylight", light: true, play_rim: 50,
        window: c(236, 237, 240),
        sidebar: c(246, 246, 248),
        sidebar_idle: c(96, 100, 112),
        sidebar_line: c(218, 220, 226),
        surface: c(252, 252, 253),
        surface_line: c(218, 220, 226),
        heading: c(18, 20, 26),
        text: c(18, 20, 26),
        body: c(84, 88, 100),
        muted: c(128, 132, 144),
        label: c(104, 108, 122),
        control: c(241, 242, 245),
        control_hover: c(229, 231, 236),
        control_line: c(204, 207, 214),
        control_line_focus: c(110, 114, 126),
        control_text: c(30, 32, 40),
        disabled: c(160, 163, 172),
        primary: c(20, 22, 28),
        primary_hover: c(60, 64, 76),
        on_primary: WHITE,
        accent: c(232, 96, 20),
        accent_hover: c(246, 130, 60),
        on_accent: WHITE,
        log_back: c(246, 247, 249),
        log_text: c(40, 44, 54),
        menu: c(252, 252, 253),
        menu_hover: c(234, 236, 241),
        menu_line: c(220, 222, 228),
        play_top: c(34, 36, 44),
        play_bottom: c(10, 11, 14),
        play_bottom_hover: c(46, 49, 60),
        play_text: WHITE,
        play_border: BLACK,
    },
    Palette {
        code: "amber", name: "Amber", light: false, play_rim: 0,
        window: c(12, 12, 14),
        sidebar: c(12, 12, 14),
        sidebar_idle: c(140, 140, 145),
        sidebar_line: c(40, 40, 44),
        surface: c(22, 22, 25),
        surface_line: c(46, 46, 51),
        heading: WHITE,
        text: c(236, 236, 238),
        body: c(196, 196, 202),
        muted: c(140, 140, 146),
        label: c(166, 166, 172),
        control: c(32, 32, 36),
        control_hover: c(43, 43, 48),
        control_line: c(62, 62, 68),
        control_line_focus: c(255, 186, 32),
        control_text: WHITE,
        disabled: c(92, 92, 98),
        primary: c(255, 186, 32),
        primary_hover: c(255, 202, 84),
        on_primary: c(24, 16, 0),
        accent: c(255, 186, 32),
        accent_hover: c(255, 205, 96),
        on_accent: c(24, 16, 0),
        log_back: c(10, 10, 12),
        log_text: c(206, 206, 210),
        menu: c(24, 24, 27),
        menu_hover: c(42, 42, 47),
        menu_line: c(52, 52, 57),
        play_top: c(255, 198, 52),
        play_bottom: c(246, 166, 10),
        play_bottom_hover: c(255, 182, 32),
        play_text: c(26, 17, 0),
        play_border: c(196, 124, 0),
    },
    Palette {
        code: "ember", name: "Ember", light: false, play_rim: 0,
        window: c(13, 13, 13),
        sidebar: c(13, 13, 13),
        sidebar_idle: c(130, 130, 130),
        sidebar_line: c(38, 38, 38),
        surface: c(24, 24, 24),
        surface_line: c(40, 40, 40),
        heading: WHITE,
        text: c(236, 236, 236),
        body: c(196, 196, 196),
        muted: c(130, 130, 130),
        label: c(150, 150, 150),
        control: c(34, 34, 34),
        control_hover: c(45, 45, 45),
        control_line: c(62, 62, 62),
        control_line_focus: c(255, 136, 0),
        control_text: WHITE,
        disabled: c(86, 86, 86),
        primary: c(255, 136, 0),
        primary_hover: c(255, 162, 52),
        on_primary: c(17, 17, 17),
        accent: c(255, 136, 0),
        accent_hover: c(255, 166, 64),
        on_accent: c(17, 17, 17),
        log_back: c(10, 10, 10),
        log_text: c(206, 206, 206),
        menu: c(26, 26, 26),
        menu_hover: c(44, 44, 44),
        menu_line: c(52, 52, 52),
        play_top: c(255, 152, 24),
        play_bottom: c(240, 118, 0),
        play_bottom_hover: c(255, 138, 10),
        play_text: c(17, 17, 17),
        play_border: c(176, 88, 0),
    },
    Palette {
        code: "paper", name: "Paper", light: true, play_rim: 0,
        window: c(244, 240, 232),
        sidebar: c(17, 17, 17),
        sidebar_idle: c(150, 150, 150),
        sidebar_line: c(40, 40, 40),
        surface: WHITE,
        surface_line: c(226, 220, 210),
        heading: c(17, 17, 17),
        text: c(28, 28, 28),
        body: c(70, 68, 64),
        muted: c(124, 118, 110),
        label: c(104, 98, 90),
        control: c(244, 240, 233),
        control_hover: c(235, 230, 221),
        control_line: c(214, 207, 196),
        control_line_focus: c(17, 17, 17),
        control_text: c(17, 17, 17),
        disabled: c(172, 166, 158),
        primary: c(17, 17, 17),
        primary_hover: c(56, 56, 56),
        on_primary: WHITE,
        accent: c(255, 150, 0),
        accent_hover: c(255, 174, 54),
        on_accent: c(17, 17, 17),
        log_back: c(250, 248, 244),
        log_text: c(40, 40, 40),
        menu: WHITE,
        menu_hover: c(243, 239, 231),
        menu_line: c(226, 220, 210),
        play_top: c(255, 168, 28),
        play_bottom: c(250, 140, 0),
        play_bottom_hover: c(255, 158, 16),
        play_text: c(17, 17, 17),
        play_border: c(206, 112, 0),
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rafa_is_the_default_and_the_old_designs_stay() {
        let d = resolve("", None);
        assert_eq!((d.style.code, d.p.code), ("rafa", "rafa"));
        let d = resolve("classic", None);
        assert_eq!((d.style.code, d.p.code), ("classic", "mangrove"));
        let d = resolve("library", Some("neon"));
        assert_eq!((d.style.code, d.p.code), ("library", "neon"));
        // an older launcher.ini whose "design" named the colors keeps the classic arrangement
        let d = resolve("neon", None);
        assert_eq!((d.style.code, d.p.code), ("classic", "neon"));
        let d = resolve("ignition", None);
        assert_eq!((d.style.code, d.p.code), ("classic", "mangrove"));
        // any design takes any colors, the Rafa colors included
        let d = resolve("dashboard", Some("rafa"));
        assert_eq!((d.style.code, d.p.code), ("dashboard", "rafa"));
    }
}
