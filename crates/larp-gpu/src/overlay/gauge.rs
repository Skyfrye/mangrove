//! The speedometer's picture: a gauge for what the player drives, in the minimap's look: a dark
//! see-through plate with round corners and a thin light frame, blended over the frame by its
//! alpha (`overlay::blend`). Cars get a dial scaled to the car's own top speed and coloured by its
//! class, with the gear and the revs; motorcycles a speed number and a segment bar; bicycles a
//! small plate; boats and jet skis knots, km/h and a compass tape like the game's own; helicopters
//! and planes knots, height above the ground, climb and the compass. Drawn on the processor at the
//! output's size (1440p is the design size), once per change.
//!
//! Ported from the Evail pack for vodka (evaildev/vodka-evail, GPL-3.0-or-later; without its menu
//! and its key panel).

use std::f32::consts::PI;

use super::canvas::{Canvas, Face};

/// What `larp_hle::speedo` read, rounded
/// to what the gauge shows, so equal readings draw nothing new.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gauge {
    /// What it is (`style`'s numbers; 0 a car).
    pub kind: u32,
    pub kmh: u32,
    /// The vehicle's top speed, km/h (0 if unknown).
    pub top_kmh: u32,
    /// Metres above the ground, if known.
    pub height_m: Option<i32>,
    /// Metres above the sea.
    pub altitude_m: i32,
    /// Vertical speed in tenths of m/s.
    pub climb_dm: i32,
    /// Compass bearing, whole degrees.
    pub heading: u16,
    /// -1 reverse, 0 neutral, 1.. the gear, if the game tells it.
    pub gear: Option<i32>,
    /// The engine's speed in rpm, if the game tells it (cars: the rev strip under the dial).
    pub rpm: Option<u32>,
    /// The engine's redline in rpm (0 if unknown).
    pub redline: u32,
    /// [`ENGINE_ON`], [`REVERSING`], [`MPH`].
    pub flags: u32,
    pub name: String,
}

pub const ENGINE_ON: u32 = 1;
pub const REVERSING: u32 = 8;
/// The speed in mph, not km/h.
pub const MPH: u32 = 32;

/// A gauge drawn: RGBA with straight alpha, rows top to bottom.
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
}

type Col = [f32; 3];

const fn rgb(r: u8, g: u8, b: u8) -> Col {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

// The minimap's look at night (2026-12-15, darker and more see-through,
// like the map): dark smoked glass, light ink on it; keycaps and badges stay light with dark ink.
const PAPER: Col = rgb(255, 255, 255);
const INK: Col = rgb(240, 243, 248);
const INK_SOFT: Col = rgb(172, 180, 196);
/// Ink on the light things (keycaps, badges, the needle's pin).
const DARK: Col = rgb(26, 30, 40);
const RED: Col = rgb(232, 64, 76);
const AMBER: Col = rgb(255, 186, 84);

fn mix(a: Col, b: Col, t: f32) -> Col {
    let t = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// The gauge's family and its two accent colours (start and end of its fill).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Car,
    Motorcycle,
    Bicycle,
    Boat,
    Aircraft,
}

fn style(kind: u32) -> (Family, &'static str, Col, Col) {
    match kind {
        2 => (Family::Car, "SUPERCAR", rgb(255, 60, 150), rgb(255, 172, 72)),
        3 => (Family::Car, "SPORTS CAR", rgb(255, 72, 72), rgb(255, 204, 92)),
        4 => (Family::Car, "MUSCLE CAR", rgb(255, 128, 40), rgb(255, 222, 104)),
        5 => (Family::Car, "SUV", rgb(70, 186, 255), rgb(140, 255, 220)),
        6 => (Family::Car, "OFF-ROAD", rgb(128, 214, 70), rgb(236, 236, 112)),
        7 => (Family::Car, "COMPACT", rgb(90, 226, 255), rgb(196, 146, 255)),
        8 => (Family::Car, "COMMERCIAL", rgb(255, 184, 48), rgb(255, 236, 150)),
        9 => (Family::Car, "EMERGENCY", rgb(64, 126, 255), rgb(255, 64, 96)),
        10 => (Family::Car, "MILITARY", rgb(150, 172, 92), rgb(222, 212, 152)),
        11 => (Family::Motorcycle, "MOTORCYCLE", rgb(255, 92, 60), rgb(255, 212, 82)),
        12 => (Family::Bicycle, "BICYCLE", rgb(116, 228, 140), rgb(222, 255, 172)),
        13 => (Family::Boat, "BOAT", rgb(40, 198, 230), rgb(140, 255, 222)),
        14 => (Family::Boat, "JET SKI", rgb(40, 198, 230), rgb(196, 140, 255)),
        15 => (Family::Aircraft, "HELICOPTER", rgb(100, 170, 255), rgb(212, 236, 255)),
        16 => (Family::Aircraft, "PLANE", rgb(100, 170, 255), rgb(255, 214, 140)),
        _ => (Family::Car, "CAR", rgb(110, 190, 255), rgb(226, 236, 255)),
    }
}

/// A picture with premultiplied alpha that shapes are laid over.
#[derive(Clone)]
struct Layer {
    w: i32,
    h: i32,
    px: Vec<[f32; 4]>,
}

fn cover(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

impl Layer {
    fn new(w: u32, h: u32) -> Layer {
        Layer { w: w as i32, h: h as i32, px: vec![[0.0; 4]; (w * h) as usize] }
    }

    fn put(&mut self, x: i32, y: i32, c: Col, a: f32) {
        if a <= 0.0 || x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let a = a.min(1.0);
        let p = &mut self.px[(y * self.w + x) as usize];
        for i in 0..3 {
            p[i] = c[i] * a + p[i] * (1.0 - a);
        }
        p[3] = a + p[3] * (1.0 - a);
    }

    /// The pixels from (x0, y0) to (x1, y1), one margin wider, with their centres.
    fn each(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), mut f: impl FnMut(f32, f32) -> Option<(Col, f32)>) {
        for y in ((y0.floor() as i32) - 1).max(0)..((y1.ceil() as i32) + 1).min(self.h) {
            for x in ((x0.floor() as i32) - 1).max(0)..((x1.ceil() as i32) + 1).min(self.w) {
                if let Some((c, a)) = f(x as f32 + 0.5, y as f32 + 0.5) {
                    self.put(x, y, c, a);
                }
            }
        }
    }

    /// A rectangle with round corners, filled by `fill(t)` (t from top to bottom), or only its
    /// outline `line` wide.
    fn round_rect(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), r: f32, line: Option<f32>, fill: impl Fn(f32) -> (Col, f32)) {
        let r = r.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
        self.each((x0, y0, x1, y1), |fx, fy| {
            let qx = (fx - cx).abs() - hx;
            let qy = (fy - cy).abs() - hy;
            let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            let c = match line {
                None => cover(out),
                Some(l) => cover(out) * cover(-out - l),
            };
            (c > 0.0).then(|| {
                let (col, a) = fill(((fy - y0) / (y1 - y0)).clamp(0.0, 1.0));
                (col, a * c)
            })
        });
    }

    /// A ring `thick` wide at radius `r` from angle `from` running `span` degrees clockwise (0 =
    /// right, 90 = down), coloured by `col(t)` along it.
    #[allow(clippy::too_many_arguments)]
    fn arc(&mut self, (cx, cy): (f32, f32), r: f32, thick: f32, from: f32, span: f32, a: f32, col: impl Fn(f32) -> Col) {
        if span <= 0.0 {
            return;
        }
        let o = r + thick;
        self.each((cx - o, cy - o, cx + o, cy + o), |fx, fy| {
            let (dx, dy) = (fx - cx, fy - cy);
            let len = (dx * dx + dy * dy).sqrt();
            let cr = cover((len - r).abs() - thick / 2.0);
            if cr <= 0.0 {
                return None;
            }
            let ang = dy.atan2(dx).to_degrees();
            let rel = (ang - from).rem_euclid(360.0);
            let per_deg = len * PI / 180.0;
            let ca = if rel <= span {
                cover(-(span - rel) * per_deg).min(cover(-rel * per_deg))
            } else {
                cover((rel - span) * per_deg).max(cover((360.0 - rel) * per_deg))
            };
            let t = (rel / span).clamp(0.0, 1.0);
            (ca > 0.0).then(|| (col(t), a * cr * ca))
        });
    }

    fn line(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), w: f32, c: Col, a: f32) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let ll = (dx * dx + dy * dy).max(1e-6);
        self.each((x0.min(x1) - w, y0.min(y1) - w, x0.max(x1) + w, y0.max(y1) + w), |fx, fy| {
            let t = (((fx - x0) * dx + (fy - y0) * dy) / ll).clamp(0.0, 1.0);
            let (px, py) = (x0 + dx * t - fx, y0 + dy * t - fy);
            let cv = cover((px * px + py * py).sqrt() - w / 2.0);
            (cv > 0.0).then_some((c, a * cv))
        });
    }

    fn circle(&mut self, (cx, cy): (f32, f32), r: f32, c: Col, a: f32) {
        self.each((cx - r, cy - r, cx + r, cy + r), |fx, fy| {
            let cv = cover(((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt() - r);
            (cv > 0.0).then_some((c, a * cv))
        });
    }

    /// A convex polygon (points in order), 4 x 4 samples a pixel.
    fn poly(&mut self, pts: &[(f32, f32)], c: Col, a: f32) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &(x, y) in pts {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        let n = pts.len();
        let inside = |x: f32, y: f32| {
            let mut sign = 0.0f32;
            for i in 0..n {
                let (ax, ay) = pts[i];
                let (bx, by) = pts[(i + 1) % n];
                let cr = (bx - ax) * (y - ay) - (by - ay) * (x - ax);
                if cr != 0.0 {
                    if sign == 0.0 {
                        sign = cr.signum();
                    } else if cr.signum() != sign {
                        return false;
                    }
                }
            }
            true
        };
        self.each((x0, y0, x1, y1), |fx, fy| {
            let mut hit = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    if inside(fx - 0.5 + (sx as f32 + 0.5) / 4.0, fy - 0.5 + (sy as f32 + 0.5) / 4.0) {
                        hit += 1;
                    }
                }
            }
            (hit > 0).then(|| (c, a * hit as f32 / 16.0))
        });
    }

    fn rgba8(&self) -> Vec<[u8; 4]> {
        self.px
            .iter()
            .map(|p| {
                if p[3] <= 0.0 {
                    return [0, 0, 0, 0];
                }
                let u = |v: f32| ((v / p[3]).clamp(0.0, 1.0) * 255.0).round() as u8;
                [u(p[0]), u(p[1]), u(p[2]), (p[3].clamp(0.0, 1.0) * 255.0).round() as u8]
            })
            .collect()
    }
}

/// Text: GDI draws it white on black into `cv` (the gauge's size), whose coverage then lays the
/// colour over the layer.
struct Pen {
    cv: Canvas,
}

impl Pen {
    /// `s` with its middle at height `mid`, at `x` by `align` (0 left edge, 0.5 middle, 1 right
    /// edge). How wide it is.
    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, l: &mut Layer, s: &str, face: Face, x: f32, mid: f32, align: f32, c: Col, a: f32) -> f32 {
        if s.is_empty() || a <= 0.0 {
            return 0.0;
        }
        let (tw, th) = self.cv.text_size(s, face);
        let left = (x - tw as f32 * align).round() as i32;
        let top = (mid - th as f32 / 2.0).round() as i32;
        let (w, h) = (self.cv.width as i32, self.cv.height as i32);
        let (bx0, by0) = (left.max(0), top.max(0));
        let (bx1, by1) = ((left + tw + 2).min(w), (top + th + 2).min(h));
        if bx0 >= bx1 || by0 >= by1 {
            return tw as f32;
        }
        self.cv.fill_rect(bx0 as u32, by0 as u32, bx1 as u32, by1 as u32, (0, 0, 0));
        self.cv.text_plain(left, top, s, face);
        let px = self.cv.bgra();
        for y in by0..by1 {
            for x in bx0..bx1 {
                let cv = f32::from(px[((y * w + x) * 4 + 1) as usize]) / 255.0;
                if cv > 0.0 {
                    l.put(x, y, c, cv * a);
                }
            }
        }
        tw as f32
    }

    fn fitted(&mut self, s: &str, face: Face, room: f32) -> String {
        self.cv.fitted(s, face, room as i32)
    }
}

/// Draws the gauge for `g` at an output `out_h` pixels high.
pub fn render(g: &Gauge, out_h: u32) -> Option<Rgba> {
    let k = (out_h as f32 / 1440.0).clamp(0.5, 3.0);
    let gauge = draw_gauge(g, k)?;
    Some(Rgba { width: gauge.w as u32, height: gauge.h as u32, pixels: gauge.rgba8() })
}

/// The gauge alone, `k` times its 1440p size.
fn draw_gauge(g: &Gauge, k: f32) -> Option<Layer> {
    let (family, tag, a, b) = style(g.kind);
    let (dw, dh) = match family {
        // With the revs (2026-12-14 evening) a strip and its thousands under the dial.
        Family::Car if revs_known(g) => (300.0, 244.0),
        Family::Car => (300.0, 202.0),
        Family::Motorcycle => (290.0, 136.0),
        Family::Bicycle => (214.0, 104.0),
        Family::Boat => (300.0, 172.0),
        Family::Aircraft => (340.0, 176.0),
    };
    let (w, h) = ((dw * k).round() as u32, (dh * k).round() as u32);
    let mut l = Layer::new(w, h);
    let mut cv = Canvas::new(w, h)?;
    cv.clear((0, 0, 0));
    let mut pen = Pen { cv };
    let (wf, hf) = (w as f32, h as f32);

    // The plate: the minimap's smoked glass and its faint light frame.
    let plate = (0.5, 0.5, wf - 0.5, hf - 0.5);
    glass(&mut l, plate, 18.0 * k, k);

    // The header: the vehicle's name on the left, its kind on the right.
    let tag_face = Face::ui(12.0 * k, true);
    let tag_text = pen.fitted(tag, tag_face, wf * 0.42);
    let tag_w = pen.text(&mut l, &tag_text, tag_face, wf - 15.0 * k, 18.0 * k, 1.0, deep(a), 1.0);
    let name_face = Face::ui(15.0 * k, true);
    let name = pen.fitted(&g.name.to_uppercase(), name_face, (wf - 42.0 * k - tag_w).max(20.0 * k));
    pen.text(&mut l, &name, name_face, 15.0 * k, 18.0 * k, 0.0, INK, 1.0);

    match family {
        Family::Car => car(&mut l, &mut pen, g, k, a, b),
        Family::Motorcycle => motorcycle(&mut l, &mut pen, g, k, a, b),
        Family::Bicycle => bicycle(&mut l, &mut pen, g, k, a, b),
        Family::Boat => boat(&mut l, &mut pen, g, k, a, b),
        Family::Aircraft => aircraft(&mut l, &mut pen, g, k, b),
    }
    Some(l)
}

/// An accent light enough to read on the dark plate.
fn deep(c: Col) -> Col {
    mix(c, INK, 0.3)
}

/// `kmh` in the unit the gauge shows: mph when the trainer asks for it, else km/h.
fn in_unit(g: &Gauge, kmh: u32) -> u32 {
    if g.flags & MPH != 0 { (kmh as f32 / 1.609_344).round() as u32 } else { kmh }
}

/// The name of the unit the gauge shows.
fn unit(g: &Gauge) -> &'static str {
    if g.flags & MPH != 0 { "mph" } else { "km/h" }
}

/// A dial's fallback top or least top speed in km/h, in the unit the gauge shows.
fn unit_f(g: &Gauge, kmh: f32) -> f32 {
    if g.flags & MPH != 0 { kmh / 1.609_344 } else { kmh }
}

/// The dial's top and its step between marked speeds, from the vehicle's top speed.
fn scale_of(top_kmh: u32, fallback: f32, least: f32) -> (f32, f32) {
    let top = if top_kmh > 0 { top_kmh as f32 * 1.12 } else { fallback }.max(least);
    let step = [10.0, 20.0, 25.0, 40.0, 50.0, 60.0, 80.0, 100.0, 200.0]
        .into_iter()
        .find(|s| (top / s).ceil() <= 9.0)
        .unwrap_or(200.0);
    ((top / step).ceil() * step, step)
}

/// The gear shown: OFF with the engine off and standing, R backing up, the game's gear when it
/// gives one, else D.
fn gear_text(g: &Gauge) -> (String, bool) {
    if g.kmh == 0 && g.flags & ENGINE_ON == 0 {
        return ("OFF".into(), false);
    }
    if g.flags & REVERSING != 0 || g.gear == Some(-1) {
        return ("R".into(), true);
    }
    match g.gear {
        Some(0) => ("N".into(), false),
        Some(n) if n > 0 => (n.to_string(), false),
        _ => ("D".into(), false),
    }
}

/// Whether the gauge has the engine's speed and redline to draw the rev strip from.
fn revs_known(g: &Gauge) -> bool {
    g.rpm.is_some() && g.redline >= 1000
}

/// The rev strip under a car's dial (2026-12-14 evening): slanted
/// segments lit to the engine's speed, like the motorcycle's speed bar; the last
/// stretch before the redline amber and from the redline on red (tinted red standing still too),
/// the thousands under it.
fn revs(l: &mut Layer, pen: &mut Pen, g: &Gauge, k: f32, a: Col, b: Col, y0: f32) {
    let Some(rpm) = g.rpm.filter(|_| revs_known(g)) else { return };
    let w = l.w as f32;
    let redline = g.redline as f32;
    let top = (redline * 1.12 / 1000.0).ceil() * 1000.0;
    let (x0, x1, y1) = (18.0 * k, w - 18.0 * k, y0 + 11.0 * k);
    let (n, gap, skew) = (32, 2.5 * k, 4.0 * k);
    let sw = (x1 - x0 - skew - gap * (n - 1) as f32) / n as f32;
    let lit = (rpm as f32 / top).clamp(0.0, 1.0) * n as f32;
    let red_from = redline / top;
    let amber_from = red_from - 0.14;
    for i in 0..n {
        let x = x0 + i as f32 * (sw + gap);
        let pts = [(x + skew, y0), (x + sw + skew, y0), (x + sw, y1), (x, y1)];
        let f = (i as f32 + 0.5) / n as f32;
        let on = (lit - i as f32).clamp(0.0, 1.0);
        if f >= red_from {
            l.poly(&pts, RED, 0.28 * (1.0 - on));
        } else {
            l.poly(&pts, INK, 0.13 * (1.0 - on));
        }
        if on > 0.0 {
            let c = if f >= red_from {
                RED
            } else if f >= amber_from {
                AMBER
            } else {
                mix(a, b, f / amber_from)
            };
            l.poly(&pts, c, on);
        }
    }
    let face = Face::ui(10.5 * k, true);
    for t in 0..=(top / 1000.0) as u32 {
        let v = t as f32 * 1000.0;
        let x = x0 + skew / 2.0 + (x1 - x0 - skew) * v / top;
        let col = if v >= redline { deep(RED) } else { INK_SOFT };
        pen.text(l, &t.to_string(), face, x, y1 + 10.0 * k, 0.5, col, 0.9);
    }
}

/// An icon like the minimap's: a pastel rounded square outlined in ink.
fn badge(l: &mut Layer, (cx, cy): (f32, f32), (bw, bh): (f32, f32), k: f32, fill: Col) {
    let r = (cx - bw / 2.0, cy - bh / 2.0, cx + bw / 2.0, cy + bh / 2.0);
    l.round_rect(r, 8.0 * k, None, |_| (mix(fill, PAPER, 0.35), 0.96));
    l.round_rect(r, 8.0 * k, Some(1.8 * k), |_| (DARK, 0.9));
}

/// The minimap's smoked glass over `r`: dark, half see-through, a faint light frame.
fn glass(l: &mut Layer, r: (f32, f32, f32, f32), radius: f32, k: f32) {
    l.round_rect(r, radius, None, |t| (mix(rgb(26, 30, 40), rgb(14, 17, 24), t), 0.5 + 0.08 * t));
    l.round_rect(r, radius, Some(1.5 * k), |_| (PAPER, 0.2));
}

fn gear_box(l: &mut Layer, pen: &mut Pen, g: &Gauge, k: f32, at: (f32, f32), size: (f32, f32), b: Col) {
    let (text, reverse) = gear_text(g);
    badge(l, at, size, k, if reverse { RED } else { b });
    let face = Face::ui(if text.len() > 1 { 15.0 } else { 21.0 } * k, true);
    pen.text(l, &text, face, at.0, at.1, 0.5, DARK, if text == "OFF" { 0.6 } else { 1.0 });
}

fn car(l: &mut Layer, pen: &mut Pen, g: &Gauge, k: f32, a: Col, b: Col) {
    let w = l.w as f32;
    let (cx, cy) = (w / 2.0, 118.0 * k);
    let (r, thick) = (78.0 * k, 9.0 * k);
    let (speed, top) = (in_unit(g, g.kmh), in_unit(g, g.top_kmh));
    let (max, step) = scale_of(top, unit_f(g, 240.0), unit_f(g, 60.0));
    let frac = (speed as f32 / max).clamp(0.0, 1.0);
    const FROM: f32 = 135.0;
    const SPAN: f32 = 270.0;
    // The track and the fill along it.
    l.arc((cx, cy), r, thick, FROM, SPAN, 0.14, |_| INK);
    l.arc((cx, cy), r, thick, FROM, SPAN * frac, 1.0, |t| mix(a, b, t * frac));
    // Marks: every step, a short one halfway; passed ones in the fill's colour.
    let marks = (max / step).round() as i32;
    let label_face = Face::ui(11.5 * k, true);
    for i in 0..=marks * 2 {
        let v = i as f32 * step / 2.0;
        let at = (FROM + SPAN * v / max).to_radians();
        let major = i % 2 == 0;
        let (outer, len) = (r - thick / 2.0 - 3.0 * k, if major { 7.0 } else { 4.0 } * k);
        let (c, s) = (at.cos(), at.sin());
        let lit = v <= speed as f32 && speed > 0;
        let col = if lit { deep(mix(a, b, v / max)) } else { INK };
        let alpha = if major { 0.7 } else { 0.38 };
        l.line((cx + c * outer, cy + s * outer), (cx + c * (outer - len), cy + s * (outer - len)), if major { 2.0 } else { 1.3 } * k, col, alpha);
        if major {
            let lr = r - 22.0 * k;
            pen.text(l, &format!("{}", v as u32), label_face, cx + c * lr, cy + s * lr, 0.5, INK_SOFT, 0.9);
        }
    }
    // The tip of the fill: a map pin, white in an ink ring.
    let tip = (FROM + SPAN * frac).to_radians();
    let tp = (cx + tip.cos() * r, cy + tip.sin() * r);
    l.circle(tp, 7.5 * k, DARK, 0.92);
    l.circle(tp, 5.2 * k, PAPER, 1.0);
    // The speed in the middle, the gear in the gap below.
    pen.text(l, &speed.to_string(), Face::ui(44.0 * k, true), cx, 110.0 * k, 0.5, INK, 1.0);
    pen.text(l, unit(g), Face::ui(14.0 * k, true), cx, 140.0 * k, 0.5, INK_SOFT, 1.0);
    gear_box(l, pen, g, k, (cx, 178.0 * k), (36.0 * k, 28.0 * k), b);
    revs(l, pen, g, k, a, b, 206.0 * k);
}

fn motorcycle(l: &mut Layer, pen: &mut Pen, g: &Gauge, k: f32, a: Col, b: Col) {
    let w = l.w as f32;
    let (speed, top) = (in_unit(g, g.kmh), in_unit(g, g.top_kmh));
    let (max, _) = scale_of(top, unit_f(g, 200.0), unit_f(g, 40.0));
    let nw = pen.text(l, &speed.to_string(), Face::ui(54.0 * k, true), 16.0 * k, 66.0 * k, 0.0, INK, 1.0);
    pen.text(l, unit(g), Face::ui(14.0 * k, true), 16.0 * k + nw + 7.0 * k, 80.0 * k, 0.0, INK_SOFT, 1.0);
    gear_box(l, pen, g, k, (w - 16.0 * k - 19.0 * k, 66.0 * k), (38.0 * k, 40.0 * k), b);
    // The segment bar.
    let (x0, x1, y0, y1) = (16.0 * k, w - 16.0 * k, 102.0 * k, 118.0 * k);
    let (n, gap, skew) = (24, 3.0 * k, 5.0 * k);
    let sw = (x1 - x0 - skew - gap * (n - 1) as f32) / n as f32;
    let lit = (speed as f32 / max).clamp(0.0, 1.0) * n as f32;
    for i in 0..n {
        let x = x0 + i as f32 * (sw + gap);
        let pts = [(x + skew, y0), (x + sw + skew, y0), (x + sw, y1), (x, y1)];
        let on = (lit - i as f32).clamp(0.0, 1.0);
        l.poly(&pts, INK, 0.13 * (1.0 - on));
        if on > 0.0 {
            l.poly(&pts, mix(a, b, i as f32 / (n - 1) as f32), on);
        }
    }
}

fn bicycle(l: &mut Layer, pen: &mut Pen, g: &Gauge, k: f32, a: Col, b: Col) {
    let w = l.w as f32;
    let (speed, top) = (in_unit(g, g.kmh), in_unit(g, g.top_kmh));
    let (max, _) = scale_of(top, unit_f(g, 45.0), unit_f(g, 30.0));
    let nw = pen.text(l, &speed.to_string(), Face::ui(44.0 * k, true), 16.0 * k, 58.0 * k, 0.0, INK, 1.0);
    pen.text(l, unit(g), Face::ui(13.0 * k, true), 16.0 * k + nw + 6.0 * k, 70.0 * k, 0.0, INK_SOFT, 1.0);
    bar(l, (16.0 * k, w - 16.0 * k), 84.0 * k, 6.0 * k, speed as f32 / max, a, b);
}

/// A thin rounded bar filled to `frac`.
fn bar(l: &mut Layer, (x0, x1): (f32, f32), y: f32, th: f32, frac: f32, a: Col, b: Col) {
    let frac = frac.clamp(0.0, 1.0);
    l.round_rect((x0, y, x1, y + th), th / 2.0, None, |_| (INK, 0.13));
    if frac > 0.0 {
        let xe = x0 + (x1 - x0) * frac;
        let span = x1 - x0;
        l.each((x0, y, xe.max(x0 + th), y + th), |fx, fy| {
            let (cy, r) = (y + th / 2.0, th / 2.0);
            let qx = if fx < x0 + r { x0 + r - fx } else if fx > xe - r { fx - (xe - r) } else { 0.0 };
            let d = (qx * qx + (fy - cy).powi(2)).sqrt() - r;
            let cv = cover(d);
            (cv > 0.0).then(|| (mix(a, b, (fx - x0) / span), cv))
        });
    }
}

/// The compass tape across `x0..x1` like the game's own at the top of the screen: 120 degrees
/// round the heading, marks every 5, the points' letters, a caret at the heading.
fn compass(l: &mut Layer, pen: &mut Pen, k: f32, (x0, x1): (f32, f32), mid: f32, heading: f32, accent: Col) {
    let cx = (x0 + x1) / 2.0;
    let half = 60.0;
    let per_deg = (x1 - x0) / (2.0 * half);
    let fade = |x: f32| ((x - x0).min(x1 - x) / (26.0 * k)).clamp(0.0, 1.0);
    let base = mid + 8.0 * k;
    for xi in x0.floor() as i32..x1.ceil() as i32 {
        let f = fade(xi as f32 + 0.5);
        for dy in 0..(1.4 * k).round().max(1.0) as i32 {
            l.put(xi, base.floor() as i32 + dy, INK, 0.45 * f);
        }
    }
    let first = ((heading - half) / 5.0).floor() as i32;
    let last = ((heading + half) / 5.0).ceil() as i32;
    let letters = [(0, "N"), (45, "NE"), (90, "E"), (135, "SE"), (180, "S"), (225, "SW"), (270, "W"), (315, "NW")];
    for i in first..=last {
        let d = i * 5;
        let x = cx + (d as f32 - heading) * per_deg;
        let f = fade(x);
        if f <= 0.0 {
            continue;
        }
        let deg = d.rem_euclid(360);
        let tall = deg % 15 == 0;
        l.line((x, base), (x, base - if tall { 6.0 } else { 3.0 } * k), 1.3 * k, INK, if tall { 0.7 } else { 0.4 } * f);
        if let Some((_, s)) = letters.iter().find(|(at, _)| *at == deg) {
            let cardinal = s.chars().count() == 1;
            let face = Face::ui(if cardinal { 14.0 } else { 11.0 } * k, true);
            pen.text(l, s, face, x, mid - 5.0 * k, 0.5, if cardinal { INK } else { INK_SOFT }, f);
        }
    }
    l.poly(&[(cx - 6.0 * k, base + 9.0 * k), (cx + 6.0 * k, base + 9.0 * k), (cx, base + 2.0 * k)], accent, 1.0);
}

fn divider(l: &mut Layer, x: f32, (y0, y1): (f32, f32), k: f32) {
    l.line((x, y0), (x, y1), 1.3 * k, INK, 0.2);
}

fn boat(l: &mut Layer, pen: &mut Pen, g: &Gauge, k: f32, a: Col, b: Col) {
    let w = l.w as f32;
    compass(l, pen, k, (16.0 * k, w - 16.0 * k), 47.0 * k, g.heading as f32, b);
    let knots = (g.kmh as f32 / 1.852).round() as u32;
    pen.text(l, &knots.to_string(), Face::ui(48.0 * k, true), w * 0.32, 103.0 * k, 0.5, INK, 1.0);
    pen.text(l, "KNOTS", Face::ui(12.0 * k, true), w * 0.32, 134.0 * k, 0.5, INK_SOFT, 1.0);
    divider(l, w * 0.6, (80.0 * k, 140.0 * k), k);
    pen.text(l, &in_unit(g, g.kmh).to_string(), Face::ui(26.0 * k, true), w * 0.8, 101.0 * k, 0.5, INK, 1.0);
    pen.text(l, unit(g), Face::ui(12.0 * k, true), w * 0.8, 125.0 * k, 0.5, INK_SOFT, 1.0);
    let (max, _) = scale_of(g.top_kmh, 100.0, 40.0);
    bar(l, (16.0 * k, w - 16.0 * k), 152.0 * k, 5.0 * k, g.kmh as f32 / max, a, b);
}

fn aircraft(l: &mut Layer, pen: &mut Pen, g: &Gauge, k: f32, b: Col) {
    let w = l.w as f32;
    compass(l, pen, k, (16.0 * k, w - 16.0 * k), 47.0 * k, g.heading as f32, b);
    let (c1, c2, c3) = (w * 0.19, w * 0.52, w * 0.83);
    let big = Face::ui(38.0 * k, true);
    let label = Face::ui(11.0 * k, true);
    let small = Face::ui(12.0 * k, true);
    // Speed.
    let knots = (g.kmh as f32 / 1.852).round() as u32;
    pen.text(l, &knots.to_string(), big, c1, 101.0 * k, 0.5, INK, 1.0);
    pen.text(l, "KNOTS", label, c1, 128.0 * k, 0.5, INK_SOFT, 1.0);
    pen.text(l, &format!("{} {}", in_unit(g, g.kmh), unit(g)), small, c1, 148.0 * k, 0.5, INK_SOFT, 0.85);
    divider(l, w * 0.36, (80.0 * k, 156.0 * k), k);
    // Height above the ground (above the sea when the ground is unknown).
    let height = g.height_m.unwrap_or(g.altitude_m).max(0);
    pen.text(l, &height.to_string(), big, c2, 101.0 * k, 0.5, INK, 1.0);
    pen.text(l, "HEIGHT (M)", label, c2, 128.0 * k, 0.5, INK_SOFT, 1.0);
    pen.text(l, &format!("{} m ASL", g.altitude_m.max(0)), small, c2, 148.0 * k, 0.5, INK_SOFT, 0.85);
    divider(l, w * 0.68, (80.0 * k, 156.0 * k), k);
    // Climb, with an arrow in a badge.
    let climb = g.climb_dm as f32 / 10.0;
    let still = climb.abs() < 0.3;
    let (bx, by) = (c3 - 26.0 * k, 99.0 * k);
    if !still {
        let up = climb > 0.0;
        badge(l, (bx, by), (20.0 * k, 20.0 * k), k, if up { rgb(96, 214, 140) } else { rgb(255, 186, 84) });
        let s = 5.0 * k;
        if up {
            l.poly(&[(bx - s, by + s * 0.55), (bx + s, by + s * 0.55), (bx, by - s * 0.75)], DARK, 1.0);
        } else {
            l.poly(&[(bx - s, by - s * 0.55), (bx, by + s * 0.75), (bx + s, by - s * 0.55)], DARK, 1.0);
        }
    }
    let ct = if still { "0".to_string() } else { format!("{:.1}", climb.abs()) };
    pen.text(l, &ct, Face::ui(26.0 * k, true), if still { c3 } else { c3 + 8.0 * k }, 99.0 * k, 0.5, INK, 1.0);
    pen.text(l, "CLIMB", label, c3, 128.0 * k, 0.5, INK_SOFT, 1.0);
    pen.text(l, "m/s", small, c3, 148.0 * k, 0.5, INK_SOFT, 0.85);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn car() -> Gauge {
        Gauge { kind: 2, kmh: 123, top_kmh: 280, height_m: None, altitude_m: 4, climb_dm: 0, heading: 245, gear: None, rpm: None, redline: 0, flags: 1, name: "Banshee".into() }
    }

    #[test]
    fn every_kind_draws_at_1440p() {
        for kind in 0..=16 {
            let g = Gauge { kind, ..car() };
            let p = render(&g, 1440).expect("drawn");
            assert_eq!(p.pixels.len(), (p.width * p.height) as usize);
            assert!(p.pixels.iter().any(|px| px[3] > 200), "kind {kind} has a plate");
            assert!(p.pixels.iter().any(|px| px[3] == 0), "kind {kind} has see-through corners");
        }
    }

    #[test]
    fn the_dial_follows_the_top_speed() {
        assert_eq!(scale_of(280, 240.0, 60.0), (320.0, 40.0));
        assert_eq!(scale_of(0, 240.0, 60.0), (240.0, 40.0));
        assert_eq!(scale_of(30, 45.0, 30.0), (40.0, 10.0));
    }

    #[test]
    fn the_gear_box_says_r_backing_up() {
        let g = Gauge { flags: REVERSING | ENGINE_ON, ..car() };
        assert_eq!(gear_text(&g).0, "R");
        assert_eq!(gear_text(&car()).0, "D");
        assert_eq!(gear_text(&Gauge { gear: Some(3), ..car() }).0, "3");
        assert_eq!(gear_text(&Gauge { kmh: 0, flags: 0, ..car() }).0, "OFF");
        assert_eq!(gear_text(&Gauge { kmh: 0, flags: 0, gear: Some(-1), ..car() }).0, "OFF");
        assert_eq!(gear_text(&Gauge { gear: Some(-1), ..car() }).0, "R");
    }

    #[test]
    fn the_revs_add_a_strip() {
        let bare = render(&car(), 1440).expect("drawn");
        let revs = render(&Gauge { gear: Some(2), rpm: Some(3000), redline: 5952, ..car() }, 1440).expect("drawn");
        assert_eq!(revs.width, bare.width);
        assert!(revs.height > bare.height + 30, "a strip and its numbers");
        // No redline: no strip.
        let none = render(&Gauge { rpm: Some(3000), redline: 0, ..car() }, 1440).expect("drawn");
        assert_eq!(none.height, bare.height);
    }
}
