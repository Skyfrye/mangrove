// Ported from Ignition's Native.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! GDI+ (the flat API) as small safe types: what System.Drawing is in the C# original, which is a thin
//! layer over the same library. A `Canvas` draws in the local coordinates of whatever it was moved to;
//! colours are `Color` (ARGB). Based on Ignition by zro (MIT), see `licenses/IGNITION-MIT.txt`.
#![allow(unsafe_code, dead_code, clippy::missing_safety_doc)]

use std::ptr::null_mut;
use std::sync::Once;

use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::Graphics::GdiPlus as G;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Color {
    pub a: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { a: 255, r, g, b }
    }
    pub const fn argb(a: u8, r: u8, g: u8, b: u8) -> Color {
        Color { a, r, g, b }
    }
    pub const fn with_alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    pub const TRANSPARENT: Color = Color::argb(0, 255, 255, 255);
    pub fn u32(self) -> u32 {
        (self.a as u32) << 24 | (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }
    /// The GDI COLORREF (BGR).
    pub fn colorref(self) -> u32 {
        (self.b as u32) << 16 | (self.g as u32) << 8 | self.r as u32
    }
    /// System.Drawing's HSB brightness (0 to 1).
    pub fn brightness(self) -> f32 {
        let mx = self.r.max(self.g).max(self.b) as f32;
        let mn = self.r.min(self.g).min(self.b) as f32;
        (mx + mn) / 510.0
    }
    /// `Anim.Mix`.
    pub fn mix(a: Color, b: Color, t: f32) -> Color {
        let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
        Color { a: m(a.a, b.a), r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> RectF {
        RectF { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn inflate(&self, dx: f32, dy: f32) -> RectF {
        RectF::new(self.x - dx, self.y - dy, self.w + 2.0 * dx, self.h + 2.0 * dy)
    }
    fn g(&self) -> G::RectF {
        G::RectF { X: self.x, Y: self.y, Width: self.w, Height: self.h }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    pub fn f(&self) -> RectF {
        RectF::new(self.x as f32, self.y as f32, self.w as f32, self.h as f32)
    }
    pub fn inflate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x - dx, self.y - dy, self.w + 2 * dx, self.h + 2 * dy)
    }
}

static START: Once = Once::new();
static mut TOKEN: usize = 0;

/// Starts GDI+ once per process.
pub fn startup() {
    START.call_once(|| unsafe {
        let input = G::GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        let mut out = G::GdiplusStartupOutput::default();
        let mut token = 0usize;
        G::GdiplusStartup(&mut token, &input, &mut out);
        TOKEN = token;
    });
}

// ---------------------------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------------------------

pub struct Path(pub(crate) *mut G::GpPath);

impl Path {
    pub fn new() -> Path {
        let mut p = null_mut();
        unsafe { G::GdipCreatePath(G::FillModeAlternate, &mut p) };
        Path(p)
    }
    pub fn rect(&mut self, r: RectF) {
        unsafe { G::GdipAddPathRectangle(self.0, r.x, r.y, r.w, r.h) };
    }
    pub fn ellipse(&mut self, r: RectF) {
        unsafe { G::GdipAddPathEllipse(self.0, r.x, r.y, r.w, r.h) };
    }
    pub fn path(&mut self, other: &Path) {
        unsafe { G::GdipAddPathPath(self.0, other.0, false) };
    }
    pub fn close(&mut self) {
        unsafe { G::GdipClosePathFigure(self.0) };
    }
    /// `Theme.RoundedExact`: a rounded rectangle with exactly this radius.
    pub fn rounded_exact(r: RectF, radius: f32) -> Path {
        let mut p = Path::new();
        let d = (radius * 2.0).min(r.w.min(r.h));
        if d <= 0.0 {
            p.rect(r);
            return p;
        }
        unsafe {
            G::GdipAddPathArc(p.0, r.x, r.y, d, d, 180.0, 90.0);
            G::GdipAddPathArc(p.0, r.right() - d, r.y, d, d, 270.0, 90.0);
            G::GdipAddPathArc(p.0, r.right() - d, r.bottom() - d, d, d, 0.0, 90.0);
            G::GdipAddPathArc(p.0, r.x, r.bottom() - d, d, d, 90.0, 90.0);
        }
        p.close();
        p
    }
    /// Alternate fill mode (for `Plate`'s "all but a rectangle").
    pub fn alternate() -> Path {
        Path::new()
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        unsafe { G::GdipDeletePath(self.0) };
    }
}

// ---------------------------------------------------------------------------------------------
// Brushes and pens
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub enum Fill {
    Solid(Color),
    /// A linear gradient over `rect` at `angle` degrees (`LinearGradientBrush(rect, c1, c2, angle)`),
    /// wrapped TileFlipXY as the original does.
    Linear(RectF, Color, Color, f32),
}

impl From<Color> for Fill {
    fn from(c: Color) -> Fill {
        Fill::Solid(c)
    }
}

struct Brush(*mut G::GpBrush);

impl Brush {
    fn new(f: Fill) -> Brush {
        let mut b: *mut G::GpBrush = null_mut();
        unsafe {
            match f {
                Fill::Solid(c) => {
                    let mut s = null_mut();
                    G::GdipCreateSolidFill(c.u32(), &mut s);
                    b = s as *mut G::GpBrush;
                }
                Fill::Linear(r, c1, c2, angle) => {
                    let mut l = null_mut();
                    let rr = RectF { w: r.w.max(1.0), h: r.h.max(1.0), ..r };
                    G::GdipCreateLineBrushFromRectWithAngle(&rr.g(), c1.u32(), c2.u32(), angle, false, G::WrapModeTileFlipXY, &mut l);
                    b = l as *mut G::GpBrush;
                }
            }
        }
        Brush(b)
    }
}

impl Drop for Brush {
    fn drop(&mut self) {
        unsafe { G::GdipDeleteBrush(self.0) };
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Pen {
    pub color: Color,
    pub width: f32,
    /// `PenAlignment.Inset`.
    pub inset: bool,
    /// Round caps and joins.
    pub round: bool,
}

impl Pen {
    pub fn new(color: Color, width: f32) -> Pen {
        Pen { color, width, inset: false, round: false }
    }
    pub fn inset(mut self) -> Pen {
        self.inset = true;
        self
    }
    pub fn round(mut self) -> Pen {
        self.round = true;
        self
    }
    fn make(&self) -> *mut G::GpPen {
        let mut p = null_mut();
        unsafe {
            G::GdipCreatePen1(self.color.u32(), self.width, G::UnitWorld, &mut p);
            if self.inset {
                G::GdipSetPenMode(p, G::PenAlignmentInset);
            }
            if self.round {
                G::GdipSetPenStartCap(p, G::LineCapRound);
                G::GdipSetPenEndCap(p, G::LineCapRound);
                G::GdipSetPenLineJoin(p, G::LineJoinRound);
            }
        }
        p
    }
}

// ---------------------------------------------------------------------------------------------
// Graphics
// ---------------------------------------------------------------------------------------------

/// A GDI+ drawing surface.
pub struct Graphics {
    g: *mut G::GpGraphics,
}

impl Graphics {
    pub fn from_hdc(hdc: HDC) -> Graphics {
        startup();
        let mut g = null_mut();
        unsafe { G::GdipCreateFromHDC(hdc, &mut g) };
        Graphics { g }
    }

    /// A surface over 32-bit premultiplied pixels (top-down rows), which it draws into directly.
    pub unsafe fn from_bits(w: i32, h: i32, bits: *mut u8) -> (Graphics, Image) {
        startup();
        let mut bmp = null_mut();
        let mut g = null_mut();
        unsafe {
            G::GdipCreateBitmapFromScan0(w, h, w * 4, 0x000E_200B_i32, Some(bits as *const u8), &mut bmp);
            G::GdipGetImageGraphicsContext(bmp as *mut G::GpImage, &mut g);
        }
        (Graphics { g }, Image { img: bmp as *mut G::GpImage, w, h, _keep: Vec::new() })
    }

    pub fn raw(&self) -> *mut G::GpGraphics {
        self.g
    }

    /// `SmoothingMode.AntiAlias` (or none).
    pub fn smooth(&self, on: bool) {
        unsafe { G::GdipSetSmoothingMode(self.g, if on { G::SmoothingModeAntiAlias } else { G::SmoothingModeNone }) };
    }
    pub fn high_quality_images(&self, on: bool) {
        unsafe {
            G::GdipSetInterpolationMode(self.g, if on { G::InterpolationModeHighQualityBicubic } else { G::InterpolationModeDefault });
            G::GdipSetPixelOffsetMode(self.g, if on { G::PixelOffsetModeHighQuality } else { G::PixelOffsetModeDefault });
        }
    }
    pub fn text_antialias(&self) {
        unsafe { G::GdipSetTextRenderingHint(self.g, G::TextRenderingHintAntiAlias) };
    }
    pub fn translate(&self, dx: f32, dy: f32) {
        unsafe { G::GdipTranslateWorldTransform(self.g, dx, dy, G::MatrixOrderPrepend) };
    }
    pub fn reset_transform(&self) {
        unsafe { G::GdipResetWorldTransform(self.g) };
    }
    pub fn clip_rect(&self, r: Rect) {
        unsafe { G::GdipSetClipRectI(self.g, r.x, r.y, r.w, r.h, G::CombineModeReplace) };
    }
    /// Cuts the clip down to a rectangle (the clip a page set around it stays).
    pub fn clip_rect_within(&self, r: Rect) {
        unsafe { G::GdipSetClipRectI(self.g, r.x, r.y, r.w, r.h, G::CombineModeIntersect) };
    }
    pub fn clip_path(&self, p: &Path) {
        unsafe { G::GdipSetClipPath(self.g, p.0, G::CombineModeIntersect) };
    }
    pub fn reset_clip(&self) {
        unsafe { G::GdipResetClip(self.g) };
    }
    pub fn save(&self) -> u32 {
        let mut s = 0;
        unsafe { G::GdipSaveGraphics(self.g, &mut s) };
        s
    }
    pub fn restore(&self, s: u32) {
        unsafe { G::GdipRestoreGraphics(self.g, s) };
    }
    pub fn clear(&self, c: Color) {
        unsafe { G::GdipGraphicsClear(self.g, c.u32()) };
    }
    pub fn fill_path(&self, p: &Path, f: impl Into<Fill>) {
        let b = Brush::new(f.into());
        unsafe { G::GdipFillPath(self.g, b.0, p.0) };
    }
    pub fn draw_path(&self, p: &Path, pen: Pen) {
        let pn = pen.make();
        unsafe {
            G::GdipDrawPath(self.g, pn, p.0);
            G::GdipDeletePen(pn);
        }
    }
    pub fn fill_rect(&self, r: RectF, f: impl Into<Fill>) {
        let b = Brush::new(f.into());
        unsafe { G::GdipFillRectangle(self.g, b.0, r.x, r.y, r.w, r.h) };
    }
    pub fn fill_ellipse(&self, r: RectF, f: impl Into<Fill>) {
        let b = Brush::new(f.into());
        unsafe { G::GdipFillEllipse(self.g, b.0, r.x, r.y, r.w, r.h) };
    }
    pub fn draw_ellipse(&self, r: RectF, pen: Pen) {
        let pn = pen.make();
        unsafe {
            G::GdipDrawEllipse(self.g, pn, r.x, r.y, r.w, r.h);
            G::GdipDeletePen(pn);
        }
    }
    pub fn draw_rect(&self, r: RectF, pen: Pen) {
        let pn = pen.make();
        unsafe {
            G::GdipDrawRectangle(self.g, pn, r.x, r.y, r.w, r.h);
            G::GdipDeletePen(pn);
        }
    }
    pub fn draw_line(&self, pen: Pen, x1: f32, y1: f32, x2: f32, y2: f32) {
        let pn = pen.make();
        unsafe {
            G::GdipDrawLine(self.g, pn, x1, y1, x2, y2);
            G::GdipDeletePen(pn);
        }
    }
    pub fn draw_lines(&self, pen: Pen, pts: &[(f32, f32)]) {
        let v: Vec<G::PointF> = pts.iter().map(|&(x, y)| G::PointF { X: x, Y: y }).collect();
        let pn = pen.make();
        unsafe {
            G::GdipDrawLines(self.g, pn, v.as_ptr(), v.len() as i32);
            G::GdipDeletePen(pn);
        }
    }
    pub fn fill_polygon(&self, f: impl Into<Fill>, pts: &[(f32, f32)]) {
        let v: Vec<G::PointF> = pts.iter().map(|&(x, y)| G::PointF { X: x, Y: y }).collect();
        let b = Brush::new(f.into());
        unsafe { G::GdipFillPolygon(self.g, b.0, v.as_ptr(), v.len() as i32, G::FillModeAlternate) };
    }
    /// A radial fill from the centre colour out to transparent over an ellipse path (`PathGradientBrush`).
    pub fn fill_path_radial(&self, p: &Path, centre: Color, surround: Color) {
        unsafe {
            let mut pg = null_mut();
            G::GdipCreatePathGradientFromPath(p.0, &mut pg);
            G::GdipSetPathGradientCenterColor(pg, centre.u32());
            let c = [surround.u32()];
            let mut n = 1;
            G::GdipSetPathGradientSurroundColorsWithCount(pg, c.as_ptr(), &mut n);
            G::GdipFillPath(self.g, pg as *mut G::GpBrush, p.0);
            G::GdipDeleteBrush(pg as *mut G::GpBrush);
        }
    }
    /// Draws `src` of the image (pixels) into `dst`.
    pub fn draw_image(&self, img: &Image, dst: RectF, src: RectF, alpha: f32) {
        unsafe {
            let mut attrs = null_mut();
            if alpha < 1.0 {
                G::GdipCreateImageAttributes(&mut attrs);
                let mut m = G::ColorMatrix::default();
                m.m = [0.0; 25];
                m.m[0] = 1.0;
                m.m[6] = 1.0;
                m.m[12] = 1.0;
                m.m[18] = alpha;
                m.m[24] = 1.0;
                G::GdipSetImageAttributesColorMatrix(attrs, G::ColorAdjustTypeBitmap, true, &m, std::ptr::null(), G::ColorMatrixFlagsDefault);
            }
            G::GdipDrawImageRectRect(
                self.g,
                img.img,
                dst.x,
                dst.y,
                dst.w,
                dst.h,
                src.x,
                src.y,
                src.w,
                src.h,
                G::UnitPixel,
                if attrs.is_null() { std::ptr::null() } else { attrs },
                0,
                null_mut(),
            );
            if !attrs.is_null() {
                G::GdipDisposeImageAttributes(attrs);
            }
        }
    }
    /// `Graphics.DrawString` with the generic typographic format, at (x, y).
    pub fn draw_string(&self, text: &str, font: *const G::GpFont, x: f32, y: f32, c: Color) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let mut fmt = null_mut();
            G::GdipStringFormatGetGenericTypographic(&mut fmt);
            let b = Brush::new(Fill::Solid(c));
            let r = RectF::new(x, y, 0.0, 0.0).g();
            G::GdipDrawString(self.g, windows::core::PCWSTR(wide.as_ptr()), wide.len() as i32, font, &r, fmt, b.0);
        }
    }
    /// `Graphics.MeasureString` (generic typographic): the width of the text.
    pub fn measure_string(&self, text: &str, font: *const G::GpFont) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let mut fmt = null_mut();
            G::GdipStringFormatGetGenericTypographic(&mut fmt);
            let layout = G::RectF::default();
            let mut out = G::RectF::default();
            G::GdipMeasureString(self.g, windows::core::PCWSTR(wide.as_ptr()), wide.len() as i32, font, &layout, fmt, &mut out, null_mut(), null_mut());
            out.Width
        }
    }
    pub fn font_height(&self, font: *const G::GpFont) -> f32 {
        let mut h = 0.0;
        unsafe { G::GdipGetFontHeight(font, self.g, &mut h) };
        h
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        unsafe { G::GdipDeleteGraphics(self.g) };
    }
}

/// A GDI+ bitmap (decoded pixels, premultiplied).
pub struct Image {
    pub(crate) img: *mut G::GpImage,
    pub w: i32,
    pub h: i32,
    _keep: Vec<u8>,
}

unsafe impl Send for Image {}

impl Image {
    /// From premultiplied BGRA pixels (top-down).
    pub fn from_pbgra(w: i32, h: i32, pixels: Vec<u8>) -> Image {
        startup();
        let mut bmp = null_mut();
        unsafe { G::GdipCreateBitmapFromScan0(w, h, w * 4, 0x000E_200B_i32, Some(pixels.as_ptr()), &mut bmp) };
        Image { img: bmp as *mut G::GpImage, w, h, _keep: pixels }
    }
}

impl Image {
    /// A picture file's bytes (PNG, JPEG ...) decoded by GDI+ from a stream, kept as premultiplied pixels
    /// (so the stream is not needed after this).
    pub fn from_encoded(bytes: &[u8]) -> Option<Image> {
        startup();
        let stream = unsafe { windows::Win32::UI::Shell::SHCreateMemStream(Some(bytes)) }?;
        let mut src = null_mut();
        unsafe { G::GdipCreateBitmapFromStream(&stream, &mut src) };
        if src.is_null() {
            return None;
        }
        let (mut w, mut h) = (0u32, 0u32);
        let mut copy = null_mut();
        unsafe {
            G::GdipGetImageWidth(src as *mut G::GpImage, &mut w);
            G::GdipGetImageHeight(src as *mut G::GpImage, &mut h);
            // PixelFormat32bppPARGB
            G::GdipCloneBitmapAreaI(0, 0, w as i32, h as i32, 0x000E_200B_i32, src, &mut copy);
            G::GdipDisposeImage(src as *mut G::GpImage);
        }
        if copy.is_null() {
            return None;
        }
        Some(Image { img: copy as *mut G::GpImage, w: w as i32, h: h as i32, _keep: Vec::new() })
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        if !self.img.is_null() {
            unsafe { G::GdipDisposeImage(self.img) };
        }
    }
}
