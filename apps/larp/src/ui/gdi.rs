// Ported from Ignition's GdiBitmap.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! `GdiBitmap.cs`: a picture held as a Windows (GDI) bitmap, copied with BitBlt / AlphaBlend; plus the
//! text side of `TextRenderer` (GDI `DrawTextW`) and the font objects. Based on Ignition by zro (MIT).
#![allow(unsafe_code, dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus as G;
use windows::core::PCWSTR;

use super::gdip::{self, Color, Graphics, Image};

pub struct GdiBitmap {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub width: i32,
    pub height: i32,
}

unsafe impl Send for GdiBitmap {}

impl GdiBitmap {
    pub fn new(width: i32, height: i32) -> GdiBitmap {
        let (width, height) = (width.max(1), height.max(1));
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
            let old = SelectObject(dc, bitmap.into());
            GdiBitmap { dc, bitmap, old, bits: bits as *mut u8, width, height }
        }
    }

    pub fn hdc(&self) -> HDC {
        self.dc
    }

    /// The pixels: top-down rows of premultiplied BGRA.
    pub fn bits(&self) -> &mut [u8] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.width * self.height * 4) as usize)
        }
    }

    /// A GDI+ surface drawing straight into this bitmap's pixels (alpha kept, premultiplied).
    pub fn graphics(&self) -> (Graphics, Image) {
        unsafe { Graphics::from_bits(self.width, self.height, self.bits) }
    }

    fn clamp(&self, dx: &mut i32, dy: &mut i32, sx: &mut i32, sy: &mut i32, w: &mut i32, h: &mut i32) -> bool {
        if *sx < 0 {
            *dx -= *sx;
            *w += *sx;
            *sx = 0;
        }
        if *sy < 0 {
            *dy -= *sy;
            *h += *sy;
            *sy = 0;
        }
        *w = (*w).min(self.width - *sx);
        *h = (*h).min(self.height - *sy);
        *w > 0 && *h > 0
    }

    /// Copies the part (sx, sy, w, h) to (dx, dy) of `hdc`.
    pub fn blit(&self, hdc: HDC, mut dx: i32, mut dy: i32, mut sx: i32, mut sy: i32, mut w: i32, mut h: i32) {
        if !self.clamp(&mut dx, &mut dy, &mut sx, &mut sy, &mut w, &mut h) {
            return;
        }
        unsafe {
            let _ = BitBlt(hdc, dx, dy, w, h, Some(self.dc), sx, sy, SRCCOPY);
        }
    }

    /// Like `blit`, blended by the picture's own alpha (and faded to `alpha`).
    pub fn blend(&self, hdc: HDC, mut dx: i32, mut dy: i32, mut sx: i32, mut sy: i32, mut w: i32, mut h: i32, alpha: u8) {
        if alpha == 0 || !self.clamp(&mut dx, &mut dy, &mut sx, &mut sy, &mut w, &mut h) {
            return;
        }
        let bf = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: 1 };
        unsafe {
            let _ = AlphaBlend(hdc, dx, dy, w, h, self.dc, sx, sy, w, h, bf);
        }
    }

    /// Like `blit`, faded to `alpha` over what is there (an opaque picture).
    pub fn fade(&self, hdc: HDC, mut dx: i32, mut dy: i32, mut sx: i32, mut sy: i32, mut w: i32, mut h: i32, alpha: u8) {
        if alpha == 0 || !self.clamp(&mut dx, &mut dy, &mut sx, &mut sy, &mut w, &mut h) {
            return;
        }
        if alpha == 255 {
            unsafe {
                let _ = BitBlt(hdc, dx, dy, w, h, Some(self.dc), sx, sy, SRCCOPY);
            }
            return;
        }
        let bf = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: 0 };
        unsafe {
            let _ = AlphaBlend(hdc, dx, dy, w, h, self.dc, sx, sy, w, h, bf);
        }
    }

    /// Fills (x, y, w, h) with one colour (alpha 255).
    pub fn fill(&self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        if w <= 0 || h <= 0 {
            return;
        }
        unsafe {
            let brush = CreateSolidBrush(COLORREF(c.colorref()));
            let r = RECT { left: x, top: y, right: x + w, bottom: y + h };
            FillRect(self.dc, &r, brush);
            let _ = DeleteObject(brush.into());
        }
    }
}

impl Drop for GdiBitmap {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------------------------

/// A font as the original picks it: a family, a size in points (at 96 dpi, scaled by the window's
/// dpi and zoom when used) and a style.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub family: String,
    pub pt: f32,
    pub bold: bool,
    pub underline: bool,
}

impl FontSpec {
    pub fn new(family: &str, pt: f32, bold: bool) -> FontSpec {
        FontSpec { family: family.to_owned(), pt, bold, underline: false }
    }
    pub fn scaled(&self, k: f32) -> FontSpec {
        FontSpec { pt: self.pt * k, ..self.clone() }
    }
    pub fn underlined(&self) -> FontSpec {
        FontSpec { underline: true, ..self.clone() }
    }
}

/// An HFONT (and its GDI+ twin), cached by spec.
pub struct Font {
    pub hfont: HFONT,
    pub gp: *mut G::GpFont,
    pub height: i32,
    pub spec: FontSpec,
}

thread_local! {
    static FONTS: RefCell<HashMap<(String, i32, bool, bool), std::rc::Rc<Font>>> = RefCell::new(HashMap::new());
}

/// The font for `spec` at `dpi` (96 = the design size): pt * dpi / 72 pixels high.
pub fn font(spec: &FontSpec, dpi: f32) -> std::rc::Rc<Font> {
    let px = (spec.pt * dpi / 72.0 * 100.0).round() as i32; // keyed in hundredths of a pixel
    let key = (spec.family.clone(), px, spec.bold, spec.underline);
    if let Some(f) = FONTS.with(|m| m.borrow().get(&key).cloned()) {
        return f;
    }
    gdip::startup();
    let mut lf = LOGFONTW::default();
    lf.lfHeight = -((px as f32 / 100.0).round() as i32);
    lf.lfWeight = if spec.bold { 700 } else { 400 };
    lf.lfUnderline = spec.underline as u8;
    lf.lfCharSet = DEFAULT_CHARSET;
    lf.lfQuality = CLEARTYPE_QUALITY;
    for (i, c) in spec.family.encode_utf16().take(31).enumerate() {
        lf.lfFaceName[i] = c;
    }
    unsafe {
        let hfont = CreateFontIndirectW(&lf);
        let screen = GetDC(None);
        let old = SelectObject(screen, hfont.into());
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(screen, &mut tm);
        let mut gp = std::ptr::null_mut();
        let glf = lf;
        G::GdipCreateFontFromLogfontW(screen, &glf, &mut gp);
        SelectObject(screen, old);
        ReleaseDC(None, screen);
        let f = std::rc::Rc::new(Font { hfont, gp, height: tm.tmHeight, spec: spec.clone() });
        FONTS.with(|m| m.borrow_mut().insert(key, f.clone()));
        f
    }
}

/// Whether Windows has a font of this family (not a substitute): the font mapper is asked and the
/// face it gave is compared.
pub fn family_installed(family: &str) -> bool {
    unsafe {
        let mut lf = LOGFONTW::default();
        lf.lfHeight = -16;
        lf.lfCharSet = DEFAULT_CHARSET;
        for (i, c) in family.encode_utf16().take(31).enumerate() {
            lf.lfFaceName[i] = c;
        }
        let hf = CreateFontIndirectW(&lf);
        let screen = GetDC(None);
        let old = SelectObject(screen, hf.into());
        let mut name = [0u16; 64];
        let n = GetTextFaceW(screen, Some(&mut name)) as usize;
        SelectObject(screen, old);
        ReleaseDC(None, screen);
        let _ = DeleteObject(hf.into());
        let got = String::from_utf16_lossy(&name[..n.saturating_sub(1).min(63)]);
        got.eq_ignore_ascii_case(family)
    }
}

// ---------------------------------------------------------------------------------------------
// TextRenderer
// ---------------------------------------------------------------------------------------------

/// `TextFormatFlags` (the ones the launcher uses).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Tf(pub u32);

impl Tf {
    pub const NONE: Tf = Tf(0);
    pub const H_CENTER: Tf = Tf(1 << 0);
    pub const V_CENTER: Tf = Tf(1 << 1);
    pub const WORD_BREAK: Tf = Tf(1 << 2);
    pub const SINGLE_LINE: Tf = Tf(1 << 3);
    pub const END_ELLIPSIS: Tf = Tf(1 << 4);
    pub const NO_PADDING: Tf = Tf(1 << 5);
    pub const RIGHT: Tf = Tf(1 << 6);
    pub fn has(self, o: Tf) -> bool {
        self.0 & o.0 != 0
    }
}

impl std::ops::BitOr for Tf {
    type Output = Tf;
    fn bitor(self, o: Tf) -> Tf {
        Tf(self.0 | o.0)
    }
}

fn dt_flags(f: Tf) -> DRAW_TEXT_FORMAT {
    let mut d = DT_NOPREFIX | DT_LEFT | DT_TOP;
    if f.has(Tf::H_CENTER) {
        d = (d & !DT_LEFT) | DT_CENTER;
    }
    if f.has(Tf::RIGHT) {
        d = (d & !DT_LEFT) | DT_RIGHT;
    }
    if f.has(Tf::V_CENTER) {
        d = (d & !DT_TOP) | DT_VCENTER;
    }
    if f.has(Tf::WORD_BREAK) {
        d |= DT_WORDBREAK;
    }
    if f.has(Tf::SINGLE_LINE) {
        d |= DT_SINGLELINE;
    }
    if f.has(Tf::END_ELLIPSIS) {
        d |= DT_END_ELLIPSIS;
    }
    d
}

fn pad(font: &Font, f: Tf) -> i32 {
    if f.has(Tf::NO_PADDING) { 0 } else { (font.height as f32 / 6.0).ceil() as i32 }
}

/// `TextRenderer.DrawText` into `rect` (device pixels on `hdc`).
pub fn draw_text(hdc: HDC, text: &str, font: &Font, rect: super::gdip::Rect, color: Color, flags: Tf) {
    if text.is_empty() {
        return;
    }
    let p = pad(font, flags);
    let mut r = RECT { left: rect.x + p, top: rect.y, right: rect.right() - p, bottom: rect.bottom() };
    let mut w: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old = SelectObject(hdc, font.hfont.into());
        SetTextColor(hdc, COLORREF(color.colorref()));
        SetBkMode(hdc, TRANSPARENT);
        DrawTextW(hdc, &mut w, &mut r, dt_flags(flags));
        SelectObject(hdc, old);
    }
}

/// `TextRenderer.MeasureText(text, font, proposed, flags)`: (width, height) in pixels. `max_w` 0: unbounded.
pub fn measure_text(text: &str, font: &Font, max_w: i32, flags: Tf) -> (i32, i32) {
    let p = pad(font, flags);
    let mut r = RECT { left: 0, top: 0, right: if max_w > 0 { max_w - 2 * p } else { 0x7fffff }, bottom: 0 };
    let mut w: Vec<u16> = if text.is_empty() { vec![b' ' as u16] } else { text.encode_utf16().collect() };
    let mut d = DT_CALCRECT | DT_NOPREFIX;
    if flags.has(Tf::WORD_BREAK) && max_w > 0 {
        d |= DT_WORDBREAK;
    }
    if flags.has(Tf::SINGLE_LINE) {
        d |= DT_SINGLELINE;
    }
    unsafe {
        let screen = GetDC(None);
        let old = SelectObject(screen, font.hfont.into());
        DrawTextW(screen, &mut w, &mut r, d);
        SelectObject(screen, old);
        ReleaseDC(None, screen);
    }
    ((r.right - r.left) + 2 * p, r.bottom - r.top)
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn pcwstr(v: &[u16]) -> PCWSTR {
    PCWSTR(v.as_ptr())
}
