// Ported from Ignition's MainForm.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! Mangrove's mark: the owner's own logo (`apps/larp/art/mangrove-logo.png`), drawn wherever the launcher
//! shows its mark (the sidebar, the brand, the Mods header) and made into the program's icon.

use super::gdip::{Graphics, Image, RectF};

/// The owner's Mangrove logo (`apps/larp/art/mangrove-logo.png`), in the program.
pub(super) const LOGO_PNG: &[u8] = include_bytes!("../../art/mangrove-logo.png");

thread_local! {
    static LOGO: std::rc::Rc<Option<Image>> = std::rc::Rc::new(Image::from_encoded(LOGO_PNG));
}

/// Draws the logo fitted and centred in `r`, keeping its proportions.
pub fn draw(g: &Graphics, r: RectF, opacity: f32) {
    draw_logo(g, r, opacity, Some((0.0, 0.0)));
}

/// The window's logo drawn on a canvas moved to `origin` (window pixels; a control's own canvas, as the
/// Showcase, Dashboard and Library designs' brand button): where the splash's M lands all the same.
pub fn draw_at(g: &Graphics, r: RectF, opacity: f32, origin: (f32, f32)) {
    draw_logo(g, r, opacity, Some(origin));
}

thread_local! {
    /// While watched ([`watch`]): where the window's logo was first drawn (the picture's own rectangle).
    static SEEN: std::cell::Cell<Option<Option<RectF>>> = const { std::cell::Cell::new(None) };
}

/// From now on, note where the window's logo is drawn (the splash flies its M there: `splash.rs`).
pub fn watch() {
    SEEN.with(|s| s.set(Some(None)));
}

/// Where the window's logo was first drawn since [`watch`] (window pixels), and stops watching.
pub fn seen() -> Option<RectF> {
    SEEN.with(|s| s.take().flatten())
}

/// `home`: where the canvas's origin is in the window, for [`seen`].
fn draw_logo(g: &Graphics, r: RectF, opacity: f32, home: Option<(f32, f32)>) {
    if opacity <= 0.0 {
        return;
    }
    LOGO.with(|l| {
        let Some(img) = l.as_ref() else { return };
        let sc = (r.w / img.w as f32).min(r.h / img.h as f32);
        let (w, h) = (img.w as f32 * sc, img.h as f32 * sc);
        let at = RectF::new(r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w, h);
        if let Some((ox, oy)) = home {
            SEEN.with(|s| {
                if s.get() == Some(None) {
                    s.set(Some(Some(RectF::new(at.x + ox, at.y + oy, at.w, at.h))));
                }
            });
        }
        g.smooth(true);
        g.high_quality_images(true);
        g.draw_image(img, at, RectF::new(0.0, 0.0, img.w as f32, img.h as f32), opacity);
    });
}

// ---------------------------------------------------------------------------------------------
// The program's icon: the logo centred on a transparent square with a little margin, scaled down with
// Lanczos at each size (`larp mark-icon art/mangrove-logo.png mangrove.ico` writes `apps/larp/mangrove.ico`,
// which `build.rs` puts into the exe as its icon resource).
// ---------------------------------------------------------------------------------------------

/// The sizes of the icon: lists, taskbar, Alt+Tab, the big icon views.
pub const ICON_SIZES: [i32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// The margin round the logo, as a part of the square.
const ICON_MARGIN: f32 = 0.03;

fn lanczos(x: f32) -> f32 {
    if x == 0.0 {
        1.0
    } else if x.abs() >= 3.0 {
        0.0
    } else {
        let px = std::f32::consts::PI * x;
        3.0 * px.sin() * (px / 3.0).sin() / (px * px)
    }
}

/// One axis of a resample: for each target pixel, the first source pixel and its weights.
fn weights(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = src as f32 / dst as f32;
    let (support, stretch) = if scale > 1.0 { (3.0 * scale, scale) } else { (3.0, 1.0) };
    (0..dst)
        .map(|i| {
            let centre = (i as f32 + 0.5) * scale;
            let first = ((centre - support).floor().max(0.0)) as usize;
            let last = (((centre + support).ceil()) as usize).min(src);
            let mut w: Vec<f32> = (first..last).map(|j| lanczos((j as f32 + 0.5 - centre) / stretch)).collect();
            let sum: f32 = w.iter().sum();
            for v in &mut w {
                *v /= sum;
            }
            (first, w)
        })
        .collect()
}

/// `src` (premultiplied RGBA floats, `sw` x `sh`) as `dw` x `dh` by Lanczos-3.
fn resample(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    let wx = weights(sw, dw);
    let mut mid = vec![0f32; dw * sh * 4];
    for y in 0..sh {
        for (x, (first, w)) in wx.iter().enumerate() {
            for c in 0..4 {
                mid[(y * dw + x) * 4 + c] = w.iter().enumerate().map(|(k, wt)| wt * src[(y * sw + first + k) * 4 + c]).sum();
            }
        }
    }
    let wy = weights(sh, dh);
    let mut out = vec![0f32; dw * dh * 4];
    for (y, (first, w)) in wy.iter().enumerate() {
        for x in 0..dw {
            for c in 0..4 {
                out[(y * dw + x) * 4 + c] = w.iter().enumerate().map(|(k, wt)| wt * mid[((first + k) * dw + x) * 4 + c]).sum();
            }
        }
    }
    out
}

/// The logo on a `px` square as straight RGBA8 rows.
fn icon_rgba(logo: &tiny_skia::Pixmap, px: usize) -> Vec<u8> {
    let (sw, sh) = (logo.width() as usize, logo.height() as usize);
    let src: Vec<f32> = logo.data().iter().map(|&b| b as f32 / 255.0).collect();
    let fit = px as f32 * (1.0 - 2.0 * ICON_MARGIN) / sw.max(sh) as f32;
    let (rw, rh) = (((sw as f32 * fit).round() as usize).max(1), ((sh as f32 * fit).round() as usize).max(1));
    let small = resample(&src, sw, sh, rw, rh);
    let (ox, oy) = ((px - rw) / 2, (px - rh) / 2);
    let mut out = vec![0u8; px * px * 4];
    for y in 0..rh {
        for x in 0..rw {
            let p = &small[(y * rw + x) * 4..][..4];
            let a = p[3].clamp(0.0, 1.0);
            let o = ((y + oy) * px + x + ox) * 4;
            if a > 0.0 {
                for c in 0..3 {
                    out[o + c] = ((p[c] / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
            out[o + 3] = (a * 255.0).round() as u8;
        }
    }
    out
}

/// One image of the icon file: a 32-bit DIB with its mask, a PNG at 256 px.
fn icon_image(logo: &tiny_skia::Pixmap, px: i32) -> Result<Vec<u8>, String> {
    let rgba = icon_rgba(logo, px as usize);
    if px >= 256 {
        let pre: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|p| {
                let a = p[3] as u32;
                [(p[0] as u32 * a / 255) as u8, (p[1] as u32 * a / 255) as u8, (p[2] as u32 * a / 255) as u8, p[3]]
            })
            .collect();
        let size = tiny_skia::IntSize::from_wh(px as u32, px as u32).ok_or("size")?;
        return tiny_skia::Pixmap::from_vec(pre, size).ok_or("pixmap")?.encode_png().map_err(|e| e.to_string());
    }
    let mut v = Vec::new();
    for x in [40u32, px as u32, 2 * px as u32] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&[0u8; 24]);
    for row in rgba.chunks_exact(px as usize * 4).rev() {
        for p in row.chunks_exact(4) {
            v.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    let mask_row = (px as usize).div_ceil(32) * 4;
    v.resize(v.len() + mask_row * px as usize, 0);
    Ok(v)
}

/// Writes the icon file (`ICON_SIZES`) from the logo's PNG.
pub fn write_ico(png: &std::path::Path, out: &std::path::Path) -> Result<(), String> {
    let logo = tiny_skia::Pixmap::load_png(png).map_err(|e| format!("{}: {e}", png.display()))?;
    let images: Vec<(i32, Vec<u8>)> = ICON_SIZES.iter().map(|&px| icon_image(&logo, px).map(|b| (px, b))).collect::<Result<_, _>>()?;
    let mut file = Vec::new();
    file.extend_from_slice(&[0, 0, 1, 0]);
    file.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (px, bytes) in &images {
        let side = if *px >= 256 { 0 } else { *px as u8 };
        file.extend_from_slice(&[side, side, 0, 0]);
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&32u16.to_le_bytes());
        file.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        file.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += bytes.len();
    }
    for (_, bytes) in &images {
        file.extend_from_slice(bytes);
    }
    std::fs::write(out, file).map_err(|e| e.to_string())
}
