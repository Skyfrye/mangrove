// Ported from Ignition's Design.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `Theme` from `Controls.cs`: colours from the chosen design and colors, the fonts (Helvetica Now if
//! installed, else Arial; or the design's own face), rounded rectangles and the logo.
//! Based on Ignition by zro (MIT).

use std::sync::OnceLock;

use super::design::{self, Design};
use super::gdi::{self, FontSpec};
use super::gdip::{Color, Path, RectF};

pub struct Theme {
    pub d: Design,
    pub on_picture: Color,
    pub on_picture_muted: Color,
    pub good: Color,
    pub bad: Color,
    pub link: Color,
    pub link_hover: Color,
    pub picture_good: Color,
    pub picture_bad: Color,
    pub picture_warn: Color,
    pub stop: Color,
    helvetica: [bool; 2],
    arial_black: bool,
}

static THEME: OnceLock<Theme> = OnceLock::new();

/// The theme (read once, when first asked).
pub fn th() -> &'static Theme {
    THEME.get_or_init(|| {
        let d = *design::current();
        let light = d.p.light;
        let c = Color::rgb;
        Theme {
            d,
            on_picture: Color::WHITE,
            on_picture_muted: c(135, 135, 135),
            good: if light { c(22, 150, 70) } else { c(110, 231, 140) },
            bad: if light { c(210, 50, 40) } else { c(255, 120, 110) },
            link: if light { c(25, 105, 215) } else { c(105, 170, 255) },
            link_hover: if light { c(10, 80, 180) } else { c(150, 198, 255) },
            picture_good: c(110, 231, 140),
            picture_bad: c(255, 120, 110),
            picture_warn: if light { c(255, 190, 90) } else { d.p.accent },
            stop: c(200, 45, 45),
            helvetica: [gdi::family_installed("HelveticaNowText Regular"), gdi::family_installed("HelveticaNowDisplay Regular")],
            arial_black: gdi::family_installed("Arial Black"),
        }
    })
}

impl Theme {
    pub fn p(&self) -> &design::Palette {
        &self.d.p
    }

    /// A Helvetica Now face ("Text Regular", "Display Bold" ...), or Arial in the same weight; or the
    /// design's own font in that weight (`Theme.Pick`).
    pub fn pick(&self, face: &str, pt: f32) -> FontSpec {
        if self.d.style.font.is_some() {
            return self.design_font(face, pt);
        }
        let family = format!("HelveticaNow{}", face.replace(' ', " ").replacen("Text ", "Text ", 1));
        let which = if face.starts_with("Display") { 1 } else { 0 };
        let bold = face.ends_with("Bold") || face.ends_with("Black") || face.ends_with("Medium");
        if self.helvetica[which] && gdi::family_installed(&family) {
            return FontSpec::new(&family, pt, false);
        }
        if face.ends_with("Black") && self.arial_black {
            return FontSpec::new("Arial Black", pt, false);
        }
        FontSpec::new("Arial", pt, bold)
    }

    fn design_font(&self, face: &str, pt: f32) -> FontSpec {
        let black = face.ends_with("Black");
        let bold = face.ends_with("Bold");
        let medium = face.ends_with("Medium");
        let thin = face.ends_with("Thin") || face.ends_with("Light");
        match self.d.style.font {
            Some("segoe") => {
                if black {
                    FontSpec::new("Segoe UI Black", pt, false)
                } else if bold {
                    FontSpec::new("Segoe UI", pt, true)
                } else if medium {
                    FontSpec::new("Segoe UI Semibold", pt, false)
                } else if thin {
                    FontSpec::new("Segoe UI Light", pt, false)
                } else {
                    FontSpec::new("Segoe UI", pt, false)
                }
            }
            Some("consolas") => FontSpec::new("Consolas", pt * 0.95, black || bold || medium),
            _ => FontSpec::new("Bahnschrift", pt, black || bold || medium),
        }
    }

    pub fn system(&self, family: &str, pt: f32) -> FontSpec {
        FontSpec::new(family, pt, false)
    }

    /// The design's big-heading face (Impact for tall condensed headings).
    pub fn display(&self, pt: f32) -> FontSpec {
        if self.d.style.display == Some("impact") { FontSpec::new("Impact", pt, false) } else { self.pick("Display Black", pt) }
    }

    pub fn body(&self) -> FontSpec {
        self.pick("Text Regular", 9.75)
    }
    pub fn body_bold(&self) -> FontSpec {
        self.pick("Text Bold", 9.75)
    }
    pub fn small(&self) -> FontSpec {
        self.pick("Text Regular", 8.25)
    }
    pub fn section(&self) -> FontSpec {
        self.pick("Text Bold", 8.25)
    }
    pub fn hero(&self) -> FontSpec {
        self.pick("Display Black", 70.0)
    }
    pub fn card_title(&self) -> FontSpec {
        self.pick("Text Bold", 9.75)
    }
    pub fn card_glyph(&self) -> FontSpec {
        self.pick("Display Thin", 64.0)
    }
    pub fn mdl2(&self, pt: f32) -> FontSpec {
        FontSpec::new("Segoe MDL2 Assets", pt, false)
    }

    /// A label as the design writes it: in capitals (the classic design), else in sentence case.
    pub fn case(&self, s: &str) -> String {
        if self.d.style.caps { s.to_uppercase() } else { super::lang::sentence(s) }
    }

    /// A rounded rectangle; the design makes its corners rounder or squarer (`Theme.Rounded`).
    pub fn rounded(&self, r: RectF, radius: f32) -> Path {
        let (w, h) = (r.w, r.h);
        let _ = (w, h);
        Path::rounded_exact(r, radius * self.d.style.round)
    }
}

pub fn rounded_exact(r: RectF, radius: f32) -> Path {
    Path::rounded_exact(r, radius)
}
