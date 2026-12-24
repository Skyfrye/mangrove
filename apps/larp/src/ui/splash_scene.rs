//! The start-up splash's picture: Mangrove's M rising out of dark water at night (the horizon's glow, rings
//! spreading from it, its rippling reflection, a light passing through it, the name under it).
//!
//! One description, two outputs that cannot drift apart: [`Layers::draw`] paints a frame at a time into the
//! window's pixels (tiny-skia and a few loops), and [`svg`] writes the design master
//! (`apps/larp/art/splash/mangrove-splash.svg`: the same shapes, gradients and logo, with every moving value
//! sampled from the same [`frame`] into SMIL animations). A test keeps the file equal to what `svg` writes.
//! Only `tiny_skia` and `std` are used here (no window, no files), so the picture can be tried on its own.

use tiny_skia as sk;

/// The design's size (the size `launcher-shot` renders at); a window of another size shows it scaled to
/// cover, centred.
pub const W: f32 = 1400.0;
pub const H: f32 = 860.0;
/// The length of the animation: after it the picture holds still.
pub const END_MS: f32 = 3000.0;
/// The colour of the frame at 0 ms (what the window is filled with before the first frame is ready).
pub const BASE: u32 = 0x07050C;

const PINK: u32 = 0xFF2A6D;
const ORANGE: u32 = 0xFF8F3D;

const CX: f32 = 700.0;
/// The horizon's line.
const HORIZON: f32 = 446.0;
/// The line where the M stands in the water (nearer than the horizon, so under it).
const SEA: f32 = 484.0;
const LOGO_W: f32 = 420.0;
/// The logo is 1476 x 981.
const LOGO_H: f32 = LOGO_W * 981.0 / 1476.0;
/// How much of the logo stays under water at rest (its dark rim).
const SUNK: f32 = 8.0;
const LOGO_X: f32 = CX - LOGO_W / 2.0;
const LOGO_Y: f32 = SEA - LOGO_H + SUNK;
/// How far under its resting place the M starts (all of it under the line).
const DEPTH: f32 = LOGO_H - SUNK + 10.0;
/// The glow behind the M: the logo blurred by this much.
const GLOW_SIGMA: f32 = 30.0;
const GLOW_MARGIN: f32 = 96.0;

/// The reflection: strips of this height, each moved sideways on its own, fading out over `REFL_H`.
const BAND_H: f32 = 4.0;
const BANDS: usize = 50;
const REFL_H: f32 = BAND_H * BANDS as f32;
const REFL_A: f32 = 0.58;

/// Rings on the water: flat ellipses (seen from just above the water).
const RING_FLAT: f32 = 0.052;
const RING_STARTS: [f32; 3] = [420.0, 700.0, 1010.0];
const RING_MS: f32 = 1800.0;

/// The name: thin capitals of lines and arcs (no font), `CAP` high.
const WORD: &str = "MANGROVE";
const CAP: f32 = 19.0;
const WORD_Y: f32 = 722.0;
const WORD_GAP: f32 = 21.0;
const WORD_STROKE: f32 = 2.1;

// ---------------------------------------------------------------------------------------------
// The timeline
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ring {
    pub rx: f32,
    pub a: f32,
}

/// Every moving value at one time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Frame {
    /// The night scene over the base colour (0 to 1).
    pub scene: f32,
    /// How far under its resting place the M is (design pixels; a little under 0 while it settles).
    pub rise: f32,
    /// The M's own strength (its first rows come out of the water faded in).
    pub mark: f32,
    pub glow: f32,
    /// Where the light's middle is across the M (0 its left edge, 1 its right; outside both it is off it).
    pub sweep: f32,
    pub rings: [Ring; 3],
    /// The bright line on the water where the M breaks it.
    pub glint: f32,
    /// The reflection's sideways movement: its size and where its wave is.
    pub sway: f32,
    pub phase: f32,
    pub word: f32,
    /// What is added to the gap between the name's letters (it draws together as it appears).
    pub word_gap: f32,
}

fn seg(t: f32, a: f32, b: f32) -> f32 {
    ((t - a) / (b - a)).clamp(0.0, 1.0)
}
fn out3(p: f32) -> f32 {
    1.0 - (1.0 - p).powi(3)
}
fn smooth(p: f32) -> f32 {
    p * p * (3.0 - 2.0 * p)
}
/// Past the end and back: the M comes a little too far out of the water and sinks back to rest.
fn out_back(p: f32, c1: f32) -> f32 {
    let q = p - 1.0;
    1.0 + (c1 + 1.0) * q * q * q + c1 * q * q
}

pub fn frame(t_ms: f32) -> Frame {
    let t = t_ms.clamp(0.0, END_MS);
    let mut rings = [Ring::default(); 3];
    for (r, start) in rings.iter_mut().zip(RING_STARTS) {
        let p = seg(t, start, start + RING_MS);
        // quickly there, slowly gone
        r.a = 6.75 * p * (1.0 - p) * (1.0 - p);
        r.rx = 190.0 + 400.0 * out3(p);
    }
    let pulse = (-((t - 2020.0) / 300.0).powi(2)).exp();
    let calm = if t > 800.0 { 0.2 + 0.8 * (-(t - 800.0) / 850.0).exp() } else { 1.0 };
    let word = smooth(seg(t, 1850.0, 2650.0));
    // slower through the surface than a plain ease-out, then past its place and back
    let up = seg(t, 280.0, 1750.0);
    Frame {
        scene: out3(seg(t, 0.0, 800.0)),
        rise: DEPTH * (1.0 - out_back(up * (0.4 + 0.6 * up), 0.75)),
        mark: smooth(seg(t, 280.0, 540.0)),
        glow: 0.72 * smooth(seg(t, 60.0, 950.0)) + 0.28 * pulse,
        sweep: -0.55 + 2.2 * smooth(seg(t, 1600.0, 2450.0)),
        rings,
        glint: 0.2 * smooth(seg(t, 300.0, 800.0)) + 0.5 * (-((t - 680.0) / 400.0).powi(2)).exp() * seg(t, 250.0, 450.0),
        sway: 6.5 * smooth(seg(t, 280.0, 800.0)) * calm,
        // the wave slows down evenly and stands still at the end
        phase: std::f32::consts::TAU * 1.5 * (t - t * t / (2.0 * END_MS)) / 1000.0,
        word,
        word_gap: 16.0 * (1.0 - out3(seg(t, 1850.0, 2800.0))),
    }
}

/// How far the reflection's strip `band` (0 at the M) is moved sideways.
fn sway(f: &Frame, band: usize) -> f32 {
    let far = band as f32 / BANDS as f32;
    f.sway * (0.25 + 0.75 * far) * (f.phase - 0.62 * band as f32).sin()
}

/// The reflection's strength `d` design pixels under the line.
fn refl_alpha(d: f32) -> f32 {
    if d >= REFL_H { 0.0 } else { REFL_A * (1.0 - d / REFL_H).powf(1.6) }
}

/// The light on the M: how white a point is whose place across the light is `u` (0 its middle).
fn sweep_k(u: f32) -> f32 {
    0.46 * (-(u / 0.06).powi(2)).exp() + 0.1 * (-(u / 0.24).powi(2)).exp()
}
/// The light leans: a point lower down is reached later.
const SWEEP_LEAN: f32 = 0.38;
const SWEEP_HALF: f32 = 0.6;

// ---------------------------------------------------------------------------------------------
// The night scene (the same in both outputs: straight gradients and round lights)
// ---------------------------------------------------------------------------------------------

const SKY: [(f32, u32); 3] = [(0.0, 0x07050C), (0.55, 0x0D0717), (1.0, 0x1E0C2A)];
const WATER: [(f32, u32); 3] = [(0.0, 0x150923), (0.22, 0x0B0614), (1.0, 0x060409)];
/// Black over the water, by how far down the water it is (0 to 1).
const DARK: [(f32, f32); 3] = [(0.0, 0.25), (0.55, 0.6), (1.0, 0.6)];

struct Light {
    cy: f32,
    rx: f32,
    ry: f32,
    rgb: u32,
    a: f32,
    /// Over the water's darkening (the horizon's bright line) or under it (the haze).
    line: bool,
}

const LIGHTS: [Light; 4] = [
    Light { cy: HORIZON, rx: 800.0, ry: 250.0, rgb: PINK, a: 0.25, line: false },
    Light { cy: HORIZON, rx: 460.0, ry: 78.0, rgb: ORANGE, a: 0.22, line: false },
    Light { cy: HORIZON, rx: 660.0, ry: 10.0, rgb: 0xFF5A7A, a: 0.24, line: true },
    Light { cy: HORIZON, rx: 580.0, ry: 2.2, rgb: 0xFFC7A0, a: 0.5, line: true },
];

const VIGNETTE_CY: f32 = 440.0;
const VIGNETTE_R: f32 = 930.0;

/// A light's strength at `r` of its radius (1 at its middle, 0 at its edge).
fn fall(r: f32) -> f32 {
    if r >= 1.0 {
        return 0.0;
    }
    let e0 = (-4.84f32).exp();
    ((-4.84 * r * r).exp() - e0) / (1.0 - e0)
}

fn vignette(r: f32) -> f32 {
    0.7 * smooth(seg(r, 0.4, 1.0))
}

fn rgb_f(c: u32) -> [f32; 3] {
    [(c >> 16 & 255) as f32 / 255.0, (c >> 8 & 255) as f32 / 255.0, (c & 255) as f32 / 255.0]
}

fn stops_at(stops: &[(f32, u32)], p: f32) -> [f32; 3] {
    let p = p.clamp(0.0, 1.0);
    for w in stops.windows(2) {
        if p <= w[1].0 {
            let k = (p - w[0].0) / (w[1].0 - w[0].0);
            let (a, b) = (rgb_f(w[0].1), rgb_f(w[1].1));
            return [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k];
        }
    }
    rgb_f(stops[stops.len() - 1].1)
}

fn over(c: &mut [f32; 3], l: [f32; 3], a: f32) {
    for i in 0..3 {
        c[i] += (l[i] - c[i]) * a;
    }
}

/// The scene's colour at a point of the design.
fn scene_at(x: f32, y: f32) -> [f32; 3] {
    let water = y >= HORIZON;
    let mut c = if water { stops_at(&WATER, (y - HORIZON) / (H - HORIZON)) } else { stops_at(&SKY, y / HORIZON) };
    let light = |c: &mut [f32; 3], l: &Light| {
        let (dx, dy) = ((x - CX) / l.rx, (y - l.cy) / l.ry);
        let r2 = dx * dx + dy * dy;
        if r2 < 1.0 {
            over(c, rgb_f(l.rgb), l.a * fall(r2.sqrt()));
        }
    };
    for l in LIGHTS.iter().filter(|l| !l.line) {
        light(&mut c, l);
    }
    if water {
        let p = (y - HORIZON) / (H - HORIZON);
        let mut a = DARK[DARK.len() - 1].1;
        for w in DARK.windows(2) {
            if p <= w[1].0 {
                a = w[0].1 + (w[1].1 - w[0].1) * (p - w[0].0) / (w[1].0 - w[0].0);
                break;
            }
        }
        over(&mut c, [0.0; 3], a);
    }
    for l in LIGHTS.iter().filter(|l| l.line) {
        light(&mut c, l);
    }
    let r = ((x - CX).powi(2) + (y - VIGNETTE_CY).powi(2)).sqrt() / VIGNETTE_R;
    over(&mut c, [0.0; 3], vignette(r));
    c
}

/// Noise for the last bit of a colour (so the dark gradients have no steps): -1 to 1, mostly near 0.
fn dither(x: u32, y: u32, ch: u32) -> f32 {
    let mut n = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ ch.wrapping_mul(0xC2B2_AE3D);
    n ^= n >> 15;
    n = n.wrapping_mul(0x2C1B_3C6D);
    n ^= n >> 12;
    n = n.wrapping_mul(0x297A_2D39);
    n ^= n >> 15;
    ((n & 0xFFFF) as f32 + (n >> 16) as f32) / 65535.0 - 1.0
}

// ---------------------------------------------------------------------------------------------
// The name's letters
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Seg {
    M(f32, f32),
    L(f32, f32),
    C(f32, f32, f32, f32, f32, f32),
    Z,
}

/// An arc of an ellipse as curves, from angle `a0` to `a1` (degrees, clockwise on the screen from 3 o'clock).
fn arc(out: &mut Vec<Seg>, cx: f32, cy: f32, rx: f32, ry: f32, a0: f32, a1: f32, start: bool) {
    let n = ((a1 - a0).abs() / 90.0).ceil().max(1.0) as usize;
    let step = (a1 - a0).to_radians() / n as f32;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let mut a = a0.to_radians();
    if start {
        out.push(Seg::M(cx + rx * a.cos(), cy + ry * a.sin()));
    }
    for _ in 0..n {
        let b = a + step;
        let (p0, p3) = ((a.cos(), a.sin()), (b.cos(), b.sin()));
        out.push(Seg::C(cx + rx * (p0.0 - k * p0.1), cy + ry * (p0.1 + k * p0.0), cx + rx * (p3.0 + k * p3.1), cy + ry * (p3.1 - k * p3.0), cx + rx * p3.0, cy + ry * p3.1));
        a = b;
    }
}

/// A letter in a box 14 high: its lines and its width.
fn glyph(ch: char) -> (Vec<Seg>, f32) {
    use Seg::{L, M, Z};
    let mut v = Vec::new();
    let w = match ch {
        'M' => {
            v.extend([M(0.0, 14.0), L(0.0, 0.0), L(6.5, 9.6), L(13.0, 0.0), L(13.0, 14.0)]);
            13.0
        }
        'A' => {
            v.extend([M(0.0, 14.0), L(6.0, 0.0), L(12.0, 14.0), M(1.95, 9.45), L(10.05, 9.45)]);
            12.0
        }
        'N' => {
            v.extend([M(0.0, 14.0), L(0.0, 0.0), L(11.0, 14.0), L(11.0, 0.0)]);
            11.0
        }
        'G' => {
            arc(&mut v, 6.6, 7.0, 6.6, 7.0, -42.0, -360.0, true);
            v.push(L(7.2, 7.0));
            13.2
        }
        'R' => {
            v.extend([M(0.0, 14.0), L(0.0, 0.0), L(5.4, 0.0)]);
            arc(&mut v, 5.4, 3.8, 4.1, 3.8, -90.0, 90.0, false);
            v.extend([L(0.0, 7.6), M(5.0, 7.6), L(9.8, 14.0)]);
            10.0
        }
        'O' => {
            arc(&mut v, 6.8, 7.0, 6.8, 7.0, 0.0, 360.0, true);
            v.push(Z);
            13.6
        }
        'V' => {
            v.extend([M(0.0, 0.0), L(6.0, 14.0), L(12.0, 0.0)]);
            12.0
        }
        'E' => {
            v.extend([M(9.0, 0.0), L(0.0, 0.0), L(0.0, 14.0), L(9.0, 14.0), M(0.0, 7.0), L(7.4, 7.0)]);
            9.0
        }
        _ => 6.0,
    };
    (v, w)
}

/// The left edges of the name's letters (design pixels) with `extra` added to each gap, centred.
fn word_xs(extra: f32) -> Vec<f32> {
    let k = CAP / 14.0;
    let widths: Vec<f32> = WORD.chars().map(|c| glyph(c).1 * k).collect();
    let gap = WORD_GAP + extra;
    let total: f32 = widths.iter().sum::<f32>() + gap * (widths.len() - 1) as f32;
    let mut x = CX - total / 2.0;
    widths
        .iter()
        .map(|w| {
            let at = x;
            x += w + gap;
            at
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Pixels: the logo made smaller, the blur
// ---------------------------------------------------------------------------------------------

/// One axis of a shrink: for each target pixel, the first source pixel and how much of each it covers.
fn cover(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let r = src as f32 / dst as f32;
    (0..dst)
        .map(|i| {
            let (a, b) = (i as f32 * r, (i as f32 + 1.0) * r);
            let first = a.floor() as usize;
            let last = (b.ceil() as usize).min(src).max(first + 1);
            let w: Vec<f32> = (first..last).map(|j| ((b.min(j as f32 + 1.0) - a.max(j as f32)) / r).max(0.0)).collect();
            (first, w)
        })
        .collect()
}

/// Premultiplied RGBA made `dw` x `dh` by averaging the pixels each new one covers (as floats, 0 to 255).
fn shrink(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    let wx = cover(sw, dw);
    let mut mid = vec![0f32; dw * sh * 4];
    for y in 0..sh {
        let row = &src[y * sw * 4..(y + 1) * sw * 4];
        let out = &mut mid[y * dw * 4..(y + 1) * dw * 4];
        for (x, (first, w)) in wx.iter().enumerate() {
            let mut acc = [0f32; 4];
            for (k, wt) in w.iter().enumerate() {
                let p = &row[(first + k) * 4..(first + k) * 4 + 4];
                for c in 0..4 {
                    acc[c] += wt * p[c] as f32;
                }
            }
            out[x * 4..x * 4 + 4].copy_from_slice(&acc);
        }
    }
    let wy = cover(sh, dh);
    let mut out = vec![0f32; dw * dh * 4];
    for (y, (first, w)) in wy.iter().enumerate() {
        let o = &mut out[y * dw * 4..(y + 1) * dw * 4];
        for (k, wt) in w.iter().enumerate() {
            let row = &mid[(first + k) * dw * 4..(first + k + 1) * dw * 4];
            for (d, s) in o.iter_mut().zip(row) {
                *d += wt * s;
            }
        }
    }
    out
}

fn to_pixmap(px: &[f32], w: usize, h: usize, bgr: bool) -> sk::Pixmap {
    let mut pm = sk::Pixmap::new(w as u32, h as u32).expect("a size");
    for (i, (d, s)) in pm.data_mut().chunks_exact_mut(4).zip(px.chunks_exact(4)).enumerate() {
        let n = dither((i % w) as u32, (i / w) as u32, 7) * 0.5;
        let a = (s[3] + n).round().clamp(0.0, 255.0);
        let q = |v: f32| (v + n).round().clamp(0.0, a) as u8;
        let (r, b) = if bgr { (s[2], s[0]) } else { (s[0], s[2]) };
        d.copy_from_slice(&[q(r), q(s[1]), q(b), a as u8]);
    }
    pm
}

/// A blur close to a Gaussian one of `sigma` pixels: three box blurs each way.
fn blur(px: &mut [f32], w: usize, h: usize, sigma: f32) {
    // the boxes' widths whose three passes have this spread
    let ideal = (12.0 * sigma * sigma / 3.0 + 1.0).sqrt();
    let mut lo = ideal.floor() as i32;
    if lo % 2 == 0 {
        lo -= 1;
    }
    let lo = lo.max(1);
    let m = ((12.0 * sigma * sigma - (3 * lo * lo + 12 * lo + 9) as f32) / (-4 * lo - 4) as f32).round() as i32;
    let mut tmp = vec![0f32; px.len()];
    for pass in 0..3 {
        let r = ((if pass < m { lo } else { lo + 2 }) / 2) as usize;
        box_blur(px, &mut tmp, w, h, r, 4, w * 4);
        box_blur(&tmp, px, h, w, r, w * 4, 4);
    }
}

/// One box blur along lines of `n` pixels (`step` apart, the lines `line` apart), `src` into `dst`.
fn box_blur(src: &[f32], dst: &mut [f32], n: usize, lines: usize, r: usize, step: usize, line: usize) {
    let norm = 1.0 / (2 * r + 1) as f32;
    for l in 0..lines {
        let at = |i: usize, c: usize| src[l * line + i * step + c];
        for c in 0..4 {
            let mut acc: f32 = (0..=r.min(n - 1)).map(|i| at(i, c)).sum();
            for i in 0..n {
                dst[l * line + i * step + c] = acc * norm;
                if i + r + 1 < n {
                    acc += at(i + r + 1, c);
                }
                if i >= r {
                    acc -= at(i - r, c);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The frames
// ---------------------------------------------------------------------------------------------

/// What does not change from frame to frame, made once for a window's size.
pub struct Layers {
    pub w: u32,
    pub h: u32,
    /// Design to window: `x * s + ox`.
    s: f32,
    ox: f32,
    oy: f32,
    /// The colours' order in the pixels: blue first (a Windows bitmap) or red first (a PNG).
    bgr: bool,
    scene: sk::Pixmap,
    logo: sk::Pixmap,
    glow: sk::Pixmap,
    /// How far the glow's picture reaches past the logo's on each side.
    glow_margin: i32,
    /// The part of the M over the water in this frame (and the light on it).
    above: sk::Pixmap,
    /// The window's row of the water line at the M, and the logo's left edge and resting top.
    sea: i32,
    lx: i32,
    rest_top: i32,
    /// While the M flies to the launcher's logo (`splash.rs`): it is not drawn in its place (nor its glow),
    /// and its reflection fades out by this much (0 to 1).
    pub flight: Option<f32>,
    /// The logo at half, a quarter ... of its size (made at the flight's start).
    mips: Vec<sk::Pixmap>,
}

impl Layers {
    /// `logo_png`: the logo's file. `bgr`: see [`Layers::bgr`].
    pub fn new(w: u32, h: u32, logo_png: &[u8], bgr: bool) -> Option<Layers> {
        let (w, h) = (w.max(1), h.max(1));
        let s = (w as f32 / W).max(h as f32 / H);
        let (ox, oy) = ((w as f32 - W * s) / 2.0, (h as f32 - H * s) / 2.0);
        let src = sk::Pixmap::decode_png(logo_png).ok()?;
        let (sw, sh) = (src.width() as usize, src.height() as usize);
        let (lw, lh) = (((LOGO_W * s).round() as usize).max(1), ((LOGO_H * s).round() as usize).max(1));
        let logo = to_pixmap(&shrink(src.data(), sw, sh, lw, lh), lw, lh, bgr);

        // the glow: the logo at a quarter of its size or less, with room round it, blurred
        let q = (GLOW_SIGMA * s / 6.0).max(1.0);
        let (gw, gh) = (((lw as f32 / q).round() as usize).max(1), ((lh as f32 / q).round() as usize).max(1));
        let small = shrink(src.data(), sw, sh, gw, gh);
        let m = (GLOW_MARGIN * s / q).ceil() as usize;
        let (pw, ph) = (gw + 2 * m, gh + 2 * m);
        let mut padded = vec![0f32; pw * ph * 4];
        for y in 0..gh {
            padded[((y + m) * pw + m) * 4..((y + m) * pw + m + gw) * 4].copy_from_slice(&small[y * gw * 4..(y + 1) * gw * 4]);
        }
        blur(&mut padded, pw, ph, GLOW_SIGMA * s / q);
        // made the window's size once (a frame then only copies it; it is too soft for the steps to show)
        let small = to_pixmap(&padded, pw, ph, bgr);
        let margin = (m as f32 * q).round();
        let mut glow = sk::Pixmap::new(lw as u32 + 2 * margin as u32, lh as u32 + 2 * margin as u32)?;
        let fit = sk::Transform::from_scale(glow.width() as f32 / pw as f32, glow.height() as f32 / ph as f32);
        glow.draw_pixmap(0, 0, small.as_ref(), &sk::PixmapPaint { quality: sk::FilterQuality::Bilinear, ..Default::default() }, fit, None);

        let sea = (SEA * s + oy).round() as i32;
        let lx = (LOGO_X * s + ox).round() as i32;
        let rest_top = sea - lh as i32 + (SUNK * s).round() as i32;
        // the M's top is at most this far over its resting place (while it settles)
        let over_px = (DEPTH * 0.06 * s).ceil() as i32 + 2;
        let above = sk::Pixmap::new(lw as u32, (sea - rest_top + over_px).max(1) as u32)?;

        let mut scene = sk::Pixmap::new(w, h)?;
        let rows = (h as usize).div_ceil(8);
        std::thread::scope(|sc| {
            for (part, chunk) in scene.data_mut().chunks_mut(rows * w as usize * 4).enumerate() {
                sc.spawn(move || {
                    for (i, px) in chunk.chunks_exact_mut(4).enumerate() {
                        let (x, y) = ((i % w as usize) as u32, (part * rows + i / w as usize) as u32);
                        let c = scene_at((x as f32 + 0.5 - ox) / s, (y as f32 + 0.5 - oy) / s);
                        let q = |v: f32, ch: u32| (v * 255.0 + dither(x, y, ch)).round().clamp(0.0, 255.0) as u8;
                        let (r, g, b) = (q(c[0], 0), q(c[1], 1), q(c[2], 2));
                        px.copy_from_slice(&if bgr { [b, g, r, 255] } else { [r, g, b, 255] });
                    }
                });
            }
        });
        Some(Layers { w, h, s, ox, oy, bgr, scene, logo, glow, glow_margin: margin as i32, above, sea, lx, rest_top, flight: None, mips: Vec::new() })
    }

    /// Where the whole logo is at `t_ms` (window pixels: x, y, width, height; its foot under the water).
    pub fn mark_rect(&self, t_ms: f32) -> [f32; 4] {
        let top = self.rest_top as f32 + frame(t_ms).rise * self.s;
        [self.lx as f32, top, self.logo.width() as f32, self.logo.height() as f32]
    }

    /// The M at `r` (window pixels, any size) with its glow at `glow`; its rows under the water line are
    /// hidden by `wet` (1 while the sea is all there, 0 once the launcher has replaced it).
    pub fn draw_flying(&mut self, out: &mut [u8], r: [f32; 4], glow: f32, wet: f32) {
        let (w, h) = (self.w, self.h);
        if out.len() != (w * h * 4) as usize || !(r[2] >= 1.0 && r[3] >= 1.0) {
            return;
        }
        self.prepare_flight();
        let Some(mut pm) = sk::PixmapMut::from_bytes(out, w, h) else { return };
        let lw = self.logo.width() as f32;
        self.draw_flying_on(&mut pm, r, glow, wet, lw);
    }

    /// The logo's halved copies for [`draw_flying`], made once (`splash.rs` makes them while the M still
    /// rests, so the flight's first frame is no slower than the others).
    pub fn prepare_flight(&mut self) {
        if self.mips.is_empty() {
            // each a half of the last, by 2 x 2 averages (bilinear at exactly half), down to 16 pixels wide
            self.mips.push(self.logo.clone());
            while let Some(last) = self.mips.last().filter(|m| m.width() > 32 && m.height() > 32) {
                let (nw, nh) = (last.width() / 2, last.height() / 2);
                let Some(mut half) = sk::Pixmap::new(nw, nh) else { break };
                let t = sk::Transform::from_scale(nw as f32 / last.width() as f32, nh as f32 / last.height() as f32);
                half.draw_pixmap(0, 0, last.as_ref(), &sk::PixmapPaint { quality: sk::FilterQuality::Bilinear, ..Default::default() }, t, None);
                self.mips.push(half);
            }
        }
    }

    fn draw_flying_on(&self, pm: &mut sk::PixmapMut, r: [f32; 4], glow: f32, wet: f32, lw: f32) {
        let k = r[2] / lw;
        // the glow, scaled with the M
        if glow > 0.003 {
            let m = self.glow_margin as f32;
            let t = sk::Transform::from_scale(k, r[3] / self.logo.height() as f32).post_translate(r[0] - m * k, r[1] - m * k);
            let paint = sk::PixmapPaint { opacity: glow.min(1.0), quality: sk::FilterQuality::Bilinear, ..Default::default() };
            pm.draw_pixmap(0, 0, self.glow.as_ref(), &paint, t, None);
        }
        // the M: from the smallest picture still as big as it, so it is never shrunk to less than half
        let Some(src) = self.mips.iter().rev().find(|m| m.width() as f32 >= r[2] - 0.5).or(self.mips.first()) else { return };
        let (fx, fy) = (r[0].floor(), r[1].floor());
        let (bw, bh) = ((r[0] + r[2]).ceil() - fx + 1.0, (r[1] + r[3]).ceil() - fy + 1.0);
        let Some(mut m) = sk::Pixmap::new(bw as u32, bh as u32) else { return };
        let t = sk::Transform::from_scale(r[2] / src.width() as f32, r[3] / src.height() as f32).post_translate(r[0] - fx, r[1] - fy);
        m.draw_pixmap(0, 0, src.as_ref(), &sk::PixmapPaint { quality: sk::FilterQuality::Bilinear, ..Default::default() }, t, None);
        // under the water line: hidden while the sea is there
        let keep = 1.0 - wet.clamp(0.0, 1.0);
        if keep < 1.0 {
            let first = (self.sea - fy as i32).max(0) as usize;
            let row = bw as usize * 4;
            for p in m.data_mut().iter_mut().skip(first * row) {
                *p = (*p as f32 * keep).round() as u8;
            }
        }
        pm.draw_pixmap(fx as i32, fy as i32, m.as_ref(), &sk::PixmapPaint::default(), sk::Transform::identity(), None);
    }

    fn color(&self, rgb: u32, a: f32) -> sk::Color {
        let c = rgb_f(rgb);
        let (r, b) = if self.bgr { (c[2], c[0]) } else { (c[0], c[2]) };
        sk::Color::from_rgba(r, c[1], b, a.clamp(0.0, 1.0)).unwrap_or(sk::Color::TRANSPARENT)
    }

    /// The frame at `t_ms` into `out`: the window's pixels, `w * h * 4` bytes, top row first.
    pub fn draw(&mut self, t_ms: f32, out: &mut [u8]) {
        let f = frame(t_ms);
        let (w, h, s) = (self.w, self.h, self.s);
        if out.len() != (w * h * 4) as usize {
            return;
        }
        let paint = |opacity: f32, quality: sk::FilterQuality| sk::PixmapPaint { opacity, blend_mode: sk::BlendMode::SourceOver, quality };
        let id = sk::Transform::identity();

        // the scene
        if f.scene >= 1.0 {
            out.copy_from_slice(self.scene.data());
        }
        let base = self.color(BASE, 1.0);
        let Some(mut pm) = sk::PixmapMut::from_bytes(out, w, h) else { return };
        if f.scene < 1.0 {
            pm.fill(base);
            pm.draw_pixmap(0, 0, self.scene.as_ref(), &paint(f.scene, sk::FilterQuality::Nearest), id, None);
        }

        // the glow behind the M (under the water too: a light coming up)
        let top = self.rest_top as f32 + f.rise * s;
        let away = self.flight.unwrap_or(0.0).clamp(0.0, 1.0);
        if f.glow > 0.003 && self.flight.is_none() {
            pm.draw_pixmap(self.lx - self.glow_margin, top.round() as i32 - self.glow_margin, self.glow.as_ref(), &paint(f.glow.min(1.0), sk::FilterQuality::Nearest), id, None);
        }

        // the part of the M over the water
        let (lw, ah) = (self.above.width() as usize, self.above.height() as usize);
        let above_top = self.sea - ah as i32;
        self.above.fill(sk::Color::TRANSPARENT);
        let dy = top - above_top as f32;
        let quality = if dy.fract() == 0.0 { sk::FilterQuality::Nearest } else { sk::FilterQuality::Bilinear };
        self.above.draw_pixmap(0, 0, self.logo.as_ref(), &paint(f.mark, quality), sk::Transform::from_translate(0.0, dy), None);
        // its reflection: rows mirrored at the line, in strips each moved sideways, fading with depth
        let pad = (7.0 * s).ceil() as i32 + 1;
        let (x_lo, x_hi) = ((self.lx - pad).max(0), (self.lx + lw as i32 + pad).min(w as i32));
        let src = self.above.data();
        let dst = pm.data_mut();
        for d in 0..ah.min((h as i32 - self.sea).max(0) as usize) {
            let depth = (d as f32 + 0.5) / s;
            let fade = refl_alpha(depth) * (1.0 - away);
            if fade <= 0.0 {
                break;
            }
            let shift = sway(&f, ((depth / BAND_H) as usize).min(BANDS - 1)) * s;
            let srow = &src[(ah - 1 - d) * lw * 4..(ah - d) * lw * 4];
            let y = (self.sea as usize + d) * w as usize * 4;
            for x in x_lo..x_hi {
                let u = (x - self.lx) as f32 - shift;
                let i0 = u.floor();
                let fr = u - i0;
                let i0 = i0 as i32;
                let tex = |i: i32, c: usize| if i < 0 || i >= lw as i32 { 0.0 } else { srow[i as usize * 4 + c] as f32 };
                let a = (tex(i0, 3) + (tex(i0 + 1, 3) - tex(i0, 3)) * fr) * fade;
                if a < 0.5 {
                    continue;
                }
                let p = &mut dst[y + x as usize * 4..y + x as usize * 4 + 4];
                // light on water: it only ever brightens (the logo's dark rim leaves the water as it is)
                for c in 0..3 {
                    let v = (tex(i0, c) + (tex(i0 + 1, c) - tex(i0, c)) * fr) * fade;
                    p[c] = (v + p[c] as f32 * (1.0 - v / 255.0)).round().min(255.0) as u8;
                }
            }
        }

        // the light on the M (the water does not show it)
        if f.sweep > -SWEEP_HALF && f.sweep < 1.0 + SWEEP_HALF {
            let (lwf, lhf) = (lw as f32, self.logo.height() as f32);
            for (y, row) in self.above.data_mut().chunks_exact_mut(lw * 4).enumerate() {
                let v = (y as f32 + 0.5 - dy) / lhf;
                for (x, p) in row.chunks_exact_mut(4).enumerate() {
                    if p[3] == 0 {
                        continue;
                    }
                    let u = (x as f32 + 0.5) / lwf + SWEEP_LEAN * v - f.sweep;
                    if u.abs() < SWEEP_HALF {
                        let k = sweep_k(u);
                        let a = p[3] as f32;
                        for c in &mut p[..3] {
                            *c = (*c as f32 + (a - *c as f32) * k).round() as u8;
                        }
                    }
                }
            }
        }

        // the bright line where the M breaks the water, and the rings going out from it
        let (cx, cy) = (CX * s + self.ox, self.sea as f32);
        if f.glint > 0.003 {
            let stops = GLINT_STOPS.iter().map(|&(p, k)| sk::GradientStop::new(p, self.color(GLINT, k * f.glint))).collect();
            let ts = sk::Transform::from_scale(GLINT_RX * s, GLINT_RY * s).post_translate(cx, cy);
            let shape = sk::Rect::from_ltrb(cx - GLINT_RX * s, cy - GLINT_RY * s, cx + GLINT_RX * s, cy + GLINT_RY * s).and_then(sk::PathBuilder::from_oval);
            if let (Some(shader), Some(path)) = (sk::RadialGradient::new((0.0, 0.0).into(), (0.0, 0.0).into(), 1.0, stops, sk::SpreadMode::Pad, ts), shape) {
                pm.fill_path(&path, &sk::Paint { shader, anti_alias: true, ..Default::default() }, sk::FillRule::Winding, id, None);
            }
        }
        for r in f.rings.iter().filter(|r| r.a > 0.004) {
            let (rx, ry) = (r.rx * s, r.rx * RING_FLAT * s);
            let Some(rect) = sk::Rect::from_ltrb(cx - rx, cy - ry, cx + rx, cy + ry) else { continue };
            let path = sk::PathBuilder::from_oval(rect);
            for (width, a) in RING_STROKES {
                let stops = RING_STOPS.iter().map(|&(p, c, k)| sk::GradientStop::new(p, self.color(c, k * a * r.a))).collect();
                let Some(shader) = sk::LinearGradient::new((cx - rx, cy).into(), (cx + rx, cy).into(), stops, sk::SpreadMode::Pad, id) else { continue };
                let p = sk::Paint { shader, anti_alias: true, ..Default::default() };
                if let Some(path) = &path {
                    pm.stroke_path(path, &p, &sk::Stroke { width: width * s, ..Default::default() }, id, None);
                }
            }
        }

        // the M (unless it is flying: `draw_flying`)
        if self.flight.is_none() {
            pm.draw_pixmap(self.lx, above_top, self.above.as_ref(), &paint(1.0, sk::FilterQuality::Nearest), id, None);
        }

        // the name (gone with the M when it flies)
        let f = Frame { word: f.word * (1.0 - away), ..f };
        if f.word > 0.003 {
            let k = CAP / 14.0 * s;
            let xs = word_xs(f.word_gap);
            let mut pb = sk::PathBuilder::new();
            for (ch, x) in WORD.chars().zip(&xs) {
                let (gx, gy) = (x * s + self.ox, WORD_Y * s + self.oy);
                for sg in glyph(ch).0 {
                    match sg {
                        Seg::M(x, y) => pb.move_to(gx + x * k, gy + y * k),
                        Seg::L(x, y) => pb.line_to(gx + x * k, gy + y * k),
                        Seg::C(a, b, c, d, e, g) => pb.cubic_to(gx + a * k, gy + b * k, gx + c * k, gy + d * k, gx + e * k, gy + g * k),
                        Seg::Z => pb.close(),
                    }
                }
            }
            let rest = word_xs(0.0);
            let (x0, x1) = (rest[0] * s + self.ox, (rest[rest.len() - 1] + glyph('E').1 * CAP / 14.0) * s + self.ox);
            let stops = vec![sk::GradientStop::new(0.0, self.color(WORD_FROM, f.word)), sk::GradientStop::new(1.0, self.color(WORD_TO, f.word))];
            if let (Some(path), Some(shader)) = (pb.finish(), sk::LinearGradient::new((x0, 0.0).into(), (x1, 0.0).into(), stops, sk::SpreadMode::Pad, id)) {
                let p = sk::Paint { shader, anti_alias: true, ..Default::default() };
                let stroke = sk::Stroke { width: WORD_STROKE * s, line_cap: sk::LineCap::Round, line_join: sk::LineJoin::Round, ..Default::default() };
                pm.stroke_path(&path, &p, &stroke, id, None);
            }
        }
    }
}

/// A ring is drawn twice: a wide faint line under a thin bright one (width, strength).
const RING_STROKES: [(f32, f32); 2] = [(9.0, 0.1), (1.4, 0.42)];
/// Along a ring from its left tip to its right: place, colour, strength (the tips fade out).
const RING_STOPS: [(f32, u32, f32); 5] = [(0.0, PINK, 0.0), (0.22, PINK, 1.0), (0.5, 0xFFB4A0, 1.0), (0.78, ORANGE, 1.0), (1.0, ORANGE, 0.0)];
const GLINT: u32 = 0xFFD2B4;
const GLINT_RX: f32 = 340.0;
const GLINT_RY: f32 = 5.0;
/// From the glint's middle to its edge: place, strength.
const GLINT_STOPS: [(f32, f32); 5] = [(0.0, 1.0), (0.2, 0.62), (0.45, 0.24), (0.75, 0.05), (1.0, 0.0)];
const WORD_FROM: u32 = 0xFF6F9B;
const WORD_TO: u32 = 0xFFA869;

// ---------------------------------------------------------------------------------------------
// The design master
// ---------------------------------------------------------------------------------------------

/// A number as the file writes it: two decimals at most.
fn n(v: f32) -> String {
    let s = format!("{:.2}", if v.abs() < 0.005 { 0.0 } else { v });
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.strip_prefix("0.").map(|r| format!(".{r}")).or_else(|| s.strip_prefix("-0.").map(|r| format!("-.{r}"))).unwrap_or_else(|| s.to_owned())
}

fn hex(c: u32) -> String {
    format!("#{c:06X}")
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(v >> 18) as usize] as char);
        s.push(T[(v >> 12 & 63) as usize] as char);
        s.push(if c.len() > 1 { T[(v >> 6 & 63) as usize] as char } else { '=' });
        s.push(if c.len() > 2 { T[(v & 63) as usize] as char } else { '=' });
    }
    s
}

/// An animation of one attribute over the whole length: `get` sampled `steps` times, then held.
fn animate(attr: &str, steps: usize, get: impl Fn(&Frame) -> String) -> String {
    let values: Vec<String> = (0..=steps).map(|i| get(&frame(END_MS * i as f32 / steps as f32))).collect();
    if values.iter().all(|v| *v == values[0]) {
        return String::new();
    }
    let tag = if attr == "transform" { "animateTransform type=\"translate\" attributeName=\"transform\"".to_owned() } else { format!("animate attributeName=\"{attr}\"") };
    format!("<{tag} dur=\"{}s\" fill=\"freeze\" values=\"{}\"/>", n(END_MS / 1000.0), values.join(";"))
}

/// The width of the logo's picture inside the file.
const SVG_LOGO_W: usize = 720;
/// Samples of a moving value: every 1/30 s, and every 1/15 s for the reflection's strips.
const STEPS: usize = 90;
const BAND_STEPS: usize = 45;

/// The animated SVG (see the module's text). `logo_png`: the logo's file.
pub fn svg(logo_png: &[u8]) -> Option<String> {
    use std::fmt::Write as _;
    let src = sk::Pixmap::decode_png(logo_png).ok()?;
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let lh = SVG_LOGO_W * sh / sw;
    let png = to_pixmap(&shrink(src.data(), sw, sh, SVG_LOGO_W, lh), SVG_LOGO_W, lh, false).encode_png().ok()?;
    let end = frame(END_MS);
    let mut o = String::new();
    let _ = writeln!(o, "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 {} {}\" style=\"background:{}\">", n(W), n(H), hex(BASE));
    o.push_str("<!-- Mangrove's start-up splash: the design master. Written by `larp launcher-shot rafa splash:svg` from\n     apps/larp/src/ui/splash_scene.rs, which also draws it in the launcher's window; change it there. -->\n<title>Mangrove</title>\n<defs>\n");
    let linear = |o: &mut String, id: &str, y1: f32, y2: f32, stops: &[(f32, u32, f32)]| {
        let _ = write!(o, "<linearGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" x1=\"0\" y1=\"{}\" x2=\"0\" y2=\"{}\">", n(y1), n(y2));
        for &(p, c, a) in stops {
            let _ = write!(o, "<stop offset=\"{}\" stop-color=\"{}\"{}/>", n(p), hex(c), if a < 1.0 { format!(" stop-opacity=\"{}\"", n(a)) } else { String::new() });
        }
        o.push_str("</linearGradient>\n");
    };
    linear(&mut o, "sky", 0.0, HORIZON, &SKY.map(|(p, c)| (p, c, 1.0)));
    linear(&mut o, "water", HORIZON, H, &WATER.map(|(p, c)| (p, c, 1.0)));
    linear(&mut o, "dark", HORIZON, H, &DARK.map(|(p, a)| (p, 0, a)));
    // a round light: its fall sampled into stops
    let radial = |o: &mut String, id: &str, cy: f32, rx: f32, ry: f32, rgb: u32, at: &dyn Fn(f32) -> f32| {
        let _ = write!(o, "<radialGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" cx=\"0\" cy=\"0\" r=\"1\" gradientTransform=\"translate({} {}) scale({} {})\">", n(CX), n(cy), n(rx), n(ry));
        for i in 0..=16 {
            let r = i as f32 / 16.0;
            let _ = write!(o, "<stop offset=\"{}\" stop-color=\"{}\" stop-opacity=\"{:.3}\"/>", n(r), hex(rgb), at(r));
        }
        o.push_str("</radialGradient>\n");
    };
    for (i, l) in LIGHTS.iter().enumerate() {
        radial(&mut o, &format!("light{i}"), l.cy, l.rx, l.ry, l.rgb, &|r| l.a * fall(r));
    }
    radial(&mut o, "vignette", VIGNETTE_CY, VIGNETTE_R, VIGNETTE_R, 0, &vignette);
    let _ = writeln!(o, "<image id=\"logo\" width=\"{}\" height=\"{}\" preserveAspectRatio=\"none\" xlink:href=\"data:image/png;base64,{}\"/>", n(LOGO_W), n(LOGO_H), base64(&png));
    let _ = writeln!(o, "<mask id=\"logoShape\" style=\"mask-type:alpha\" maskUnits=\"userSpaceOnUse\" x=\"0\" y=\"0\" width=\"{}\" height=\"{}\"><use xlink:href=\"#logo\"/></mask>", n(LOGO_W), n(LOGO_H));
    // the light: a leaning white band, its strength across it sampled into stops
    let (gx, gy) = (1.0 / LOGO_W, SWEEP_LEAN / LOGO_H);
    let g2 = gx * gx + gy * gy;
    let _ = write!(o, "<linearGradient id=\"light\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">", n(-SWEEP_HALF * gx / g2), n(-SWEEP_HALF * gy / g2), n(SWEEP_HALF * gx / g2), n(SWEEP_HALF * gy / g2));
    for i in 0..=40 {
        let p = i as f32 / 40.0;
        let k = if i == 0 || i == 40 { 0.0 } else { sweep_k((p * 2.0 - 1.0) * SWEEP_HALF) };
        let _ = write!(o, "<stop offset=\"{}\" stop-color=\"#FFF\" stop-opacity=\"{k:.3}\"/>", n(p));
    }
    o.push_str("</linearGradient>\n");
    let gm = GLOW_MARGIN;
    let _ = writeln!(o, "<filter id=\"blur\" filterUnits=\"userSpaceOnUse\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" color-interpolation-filters=\"sRGB\"><feGaussianBlur stdDeviation=\"{}\"/></filter>", n(-gm), n(-gm), n(LOGO_W + 2.0 * gm), n(LOGO_H + 2.0 * gm), n(GLOW_SIGMA));
    let _ = write!(o, "<linearGradient id=\"deeper\" gradientUnits=\"userSpaceOnUse\" x1=\"0\" y1=\"{}\" x2=\"0\" y2=\"{}\">", n(SEA), n(SEA + REFL_H));
    for i in 0..=20 {
        let p = i as f32 / 20.0;
        let _ = write!(o, "<stop offset=\"{}\" stop-color=\"#FFF\" stop-opacity=\"{:.3}\"/>", n(p), refl_alpha(p * REFL_H));
    }
    o.push_str("</linearGradient>\n");
    let _ = writeln!(o, "<mask id=\"depth\" style=\"mask-type:alpha\" maskUnits=\"userSpaceOnUse\" x=\"0\" y=\"{}\" width=\"{}\" height=\"{}\"><rect x=\"0\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"url(#deeper)\"/></mask>", n(SEA), n(W), n(REFL_H), n(SEA), n(W), n(REFL_H));
    let _ = writeln!(o, "<clipPath id=\"overWater\"><rect x=\"0\" y=\"0\" width=\"{}\" height=\"{}\"/></clipPath>", n(W), n(SEA));
    let _ = write!(o, "<radialGradient id=\"glint\" gradientUnits=\"userSpaceOnUse\" cx=\"0\" cy=\"0\" r=\"1\" gradientTransform=\"translate({} {}) scale({} {})\">", n(CX), n(SEA), n(GLINT_RX), n(GLINT_RY));
    for (p, k) in GLINT_STOPS {
        let _ = write!(o, "<stop offset=\"{}\" stop-color=\"{}\" stop-opacity=\"{}\"/>", n(p), hex(GLINT), n(k));
    }
    o.push_str("</radialGradient>\n");
    o.push_str("<linearGradient id=\"ring\" x1=\"0\" y1=\"0\" x2=\"1\" y2=\"0\">");
    for (p, c, k) in RING_STOPS {
        let _ = write!(o, "<stop offset=\"{}\" stop-color=\"{}\" stop-opacity=\"{}\"/>", n(p), hex(c), n(k));
    }
    o.push_str("</linearGradient>\n");
    let rest = word_xs(0.0);
    let _ = writeln!(o, "<linearGradient id=\"name\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"0\" x2=\"{}\" y2=\"0\"><stop offset=\"0\" stop-color=\"{}\"/><stop offset=\"1\" stop-color=\"{}\"/></linearGradient>", n(rest[0]), n(rest[rest.len() - 1] + glyph('E').1 * CAP / 14.0), hex(WORD_FROM), hex(WORD_TO));
    o.push_str("</defs>\n");

    // the scene
    let _ = writeln!(o, "<rect width=\"{}\" height=\"{}\" fill=\"{}\"/>", n(W), n(H), hex(BASE));
    let _ = writeln!(o, "<g>{}", animate("opacity", STEPS, |f| n(f.scene)));
    let full = |o: &mut String, y: f32, h: f32, fill: &str| {
        let _ = writeln!(o, "<rect x=\"0\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"url(#{fill})\"/>", n(y), n(W), n(h));
    };
    full(&mut o, 0.0, HORIZON, "sky");
    full(&mut o, HORIZON, H - HORIZON, "water");
    for (i, _) in LIGHTS.iter().enumerate().filter(|(_, l)| !l.line) {
        full(&mut o, 0.0, H, &format!("light{i}"));
    }
    full(&mut o, HORIZON, H - HORIZON, "dark");
    for (i, _) in LIGHTS.iter().enumerate().filter(|(_, l)| l.line) {
        full(&mut o, 0.0, H, &format!("light{i}"));
    }
    full(&mut o, 0.0, H, "vignette");
    o.push_str("</g>\n");

    // the glow
    let rise = animate("transform", STEPS, |f| format!("0 {}", n(f.rise)));
    let _ = writeln!(o, "<g opacity=\"{}\">{}<g>{rise}<g transform=\"translate({} {})\"><use xlink:href=\"#logo\" filter=\"url(#blur)\"/></g></g></g>", n(end.glow), animate("opacity", STEPS, |f| n(f.glow.min(1.0))), n(LOGO_X), n(LOGO_Y));

    // the reflection: the M over the water turned over at the line, cut into strips
    o.push_str("<g mask=\"url(#depth)\" style=\"mix-blend-mode:screen\" shape-rendering=\"crispEdges\">\n");
    for b in 0..BANDS {
        let y = SEA + b as f32 * BAND_H;
        let _ = writeln!(o, "<clipPath id=\"strip{b}\"><rect x=\"0\" y=\"{}\" width=\"{}\" height=\"{}\"/></clipPath><g clip-path=\"url(#strip{b})\"><g transform=\"translate({} 0)\">{}<use xlink:href=\"#m\" transform=\"translate(0 {}) scale(1 -1)\"/></g></g>", n(y), n(W), n(BAND_H), n(sway(&end, b)), animate("transform", BAND_STEPS, |f| format!("{} 0", n(sway(f, b)))), n(2.0 * SEA));
    }
    o.push_str("</g>\n");

    // the bright line where the M breaks the water, the rings
    let _ = writeln!(o, "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"url(#glint)\" opacity=\"{}\">{}</ellipse>", n(CX), n(SEA), n(GLINT_RX), n(GLINT_RY), n(end.glint), animate("opacity", STEPS, |f| n(f.glint)));
    for i in 0..3 {
        for (width, a) in RING_STROKES {
            let _ = writeln!(
                o,
                "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"none\" stroke=\"url(#ring)\" stroke-width=\"{}\" opacity=\"0\">{}{}{}</ellipse>",
                n(CX),
                n(SEA),
                n(end.rings[i].rx),
                n(end.rings[i].rx * RING_FLAT),
                n(width),
                animate("rx", STEPS, |f| n(f.rings[i].rx)),
                animate("ry", STEPS, |f| n(f.rings[i].rx * RING_FLAT)),
                animate("opacity", STEPS, |f| format!("{:.3}", f.rings[i].a * a)),
            );
        }
    }

    // the M over the water, the light on it
    let x_room = (1.0 + SWEEP_HALF + 0.6) * LOGO_W;
    let _ = writeln!(o, "<g id=\"m\" clip-path=\"url(#overWater)\">{}<g>{rise}<g transform=\"translate({} {})\"><use xlink:href=\"#logo\"/></g></g></g>", animate("opacity", STEPS, |f| n(f.mark)), n(LOGO_X), n(LOGO_Y));
    let _ = writeln!(
        o,
        "<g clip-path=\"url(#overWater)\"><g>{rise}<g transform=\"translate({} {})\" mask=\"url(#logoShape)\"><rect x=\"{}\" y=\"0\" width=\"{}\" height=\"{}\" fill=\"url(#light)\" transform=\"translate({} 0)\">{}</rect></g></g></g>",
        n(LOGO_X),
        n(LOGO_Y),
        n(-x_room),
        n(2.0 * x_room),
        n(LOGO_H),
        n(end.sweep * LOGO_W),
        animate("transform", STEPS, |f| format!("{} 0", n(f.sweep * LOGO_W))),
    );

    // the name
    let k = CAP / 14.0;
    let _ = writeln!(o, "<g fill=\"none\" stroke=\"url(#name)\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\">{}", n(WORD_STROKE), animate("opacity", STEPS, |f| n(f.word)));
    for (i, ch) in WORD.chars().enumerate() {
        let mut d = String::new();
        for sg in glyph(ch).0 {
            match sg {
                Seg::M(x, y) => d += &format!("M{} {}", n(x * k), n(y * k)),
                Seg::L(x, y) => d += &format!("L{} {}", n(x * k), n(y * k)),
                Seg::C(a, b, c, e, g, h) => d += &format!("C{} {} {} {} {} {}", n(a * k), n(b * k), n(c * k), n(e * k), n(g * k), n(h * k)),
                Seg::Z => d.push('Z'),
            }
        }
        let _ = writeln!(o, "<path d=\"{d}\" transform=\"translate({} {})\">{}</path>", n(rest[i]), n(WORD_Y), animate("transform", STEPS, |f| format!("{} {}", n(word_xs(f.word_gap)[i]), n(WORD_Y))));
    }
    o.push_str("</g>\n</svg>\n");
    Some(o)
}
