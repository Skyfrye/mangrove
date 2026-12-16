//! A picture drawn with Windows' own text drawing (GDI, anti-aliased): the speedometer's text
//! ([`super::gauge`]). Ported from the Evail pack for vodka (evaildev/vodka-evail,
//! GPL-3.0-or-later), which has it from Darner's `darner-gpu/src/host/font.rs` (GPL-3.0-or-later).

use std::ffi::c_void;

/// A colour (sRGB, 0 to 255 each).
pub(super) type Rgb = (u8, u8, u8);

/// The menu's face (Windows' own; Tahoma where it is missing) and the face of key caps.
const UI: &str = "Bahnschrift";
const UI_STAND_IN: &str = "Tahoma";
const MONO: &str = "Consolas";

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(hdc: *mut c_void, info: *const BitmapInfo, usage: u32, bits: *mut *mut c_void, section: *mut c_void, offset: u32) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GetTextExtentExPointW(hdc: *mut c_void, text: *const u16, count: i32, room: i32, fit: *mut i32, widths: *mut i32, size: *mut GdiSize) -> i32;
    fn GetTextFaceW(hdc: *mut c_void, count: i32, face: *mut u16) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const FW_NORMAL: i32 = 400;
const FW_BOLD: i32 = 700;
/// The smallest text drawn, in pixels.
const SMALLEST: u32 = 8;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The first of `families` this PC has (asked once each).
fn face_name(mono: bool) -> &'static [u16] {
    use std::sync::OnceLock;
    static UI_FACE: OnceLock<Vec<u16>> = OnceLock::new();
    static MONO_FACE: OnceLock<Vec<u16>> = OnceLock::new();
    let (cell, families): (&OnceLock<Vec<u16>>, &[&str]) =
        if mono { (&MONO_FACE, &[MONO, "Courier New"]) } else { (&UI_FACE, &[UI, UI_STAND_IN]) };
    cell.get_or_init(|| {
        for name in families {
            let want = wide(name);
            // SAFETY: a device context and a font of our own, deleted before returning.
            let got = unsafe {
                let dc = CreateCompatibleDC(std::ptr::null_mut());
                let font = CreateFontW(-16, 0, 0, 0, FW_NORMAL, 0, 0, 0, 0, 0, 0, ANTIALIASED_QUALITY, 0, want.as_ptr());
                let mut buf = [0u16; 64];
                let mut n = 0;
                if !dc.is_null() && !font.is_null() {
                    let old = SelectObject(dc, font);
                    n = GetTextFaceW(dc, buf.len() as i32, buf.as_mut_ptr());
                    SelectObject(dc, old);
                }
                if !font.is_null() {
                    DeleteObject(font);
                }
                if !dc.is_null() {
                    DeleteDC(dc);
                }
                String::from_utf16_lossy(&buf[..(n.max(1) as usize - 1).min(buf.len())])
            };
            if got.eq_ignore_ascii_case(name) {
                return want;
            }
        }
        wide(families[families.len() - 1])
    })
}

fn colorref((r, g, b): Rgb) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

/// A text as it is drawn: its height in pixels, bold or not, the menu's face or key caps'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Face {
    pub(super) px: u32,
    pub(super) bold: bool,
    pub(super) mono: bool,
}

impl Face {
    pub(super) fn ui(px: f32, bold: bool) -> Face {
        Face { px: (px.round() as u32).max(SMALLEST), bold, mono: false }
    }

}

/// A picture in memory that GDI draws into: 32 bits a pixel (blue, green, red, unused), the top
/// row first.
pub(super) struct Canvas {
    hdc: *mut c_void,
    bitmap: *mut c_void,
    old_bitmap: *mut c_void,
    bits: *mut u8,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl Canvas {
    pub(super) fn new(width: u32, height: u32) -> Option<Canvas> {
        if width == 0 || height == 0 {
            return None;
        }
        // SAFETY: a device context and a bitmap of our own, freed in `drop`; the bitmap's memory
        // is `width * height * 4` bytes for as long as the bitmap lives.
        unsafe {
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            if hdc.is_null() {
                return None;
            }
            let info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width: width as i32,
                    height: -(height as i32),
                    planes: 1,
                    bit_count: 32,
                    compression: 0,
                    size_image: 0,
                    x_pels_per_meter: 0,
                    y_pels_per_meter: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(hdc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(hdc);
                return None;
            }
            let old_bitmap = SelectObject(hdc, bitmap);
            SetBkMode(hdc, TRANSPARENT);
            Some(Canvas { hdc, bitmap, old_bitmap, bits: bits.cast::<u8>(), width, height })
        }
    }

    fn pixels(&self) -> &[u8] {
        // SAFETY: the bitmap's memory (`new`); GDI has finished what it was asked to draw.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `pixels`, and ours alone.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    pub(super) fn clear(&mut self, (r, g, b): Rgb) {
        let px = [b, g, r, 0xFF];
        for chunk in self.pixels_mut().chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
    }

    /// Fills the pixels from `(x0, y0)` to before `(x1, y1)`.
    pub(super) fn fill_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, (r, g, b): Rgb) {
        let (x0, x1) = (x0.min(self.width), x1.min(self.width));
        let (y0, y1) = (y0.min(self.height), y1.min(self.height));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let w = self.width as usize;
        let px = [b, g, r, 0xFF];
        let buf = self.pixels_mut();
        for y in y0..y1 {
            let row = y as usize * w * 4;
            for chunk in buf[row + x0 as usize * 4..row + x1 as usize * 4].chunks_exact_mut(4) {
                chunk.copy_from_slice(&px);
            }
        }
    }

    /// Runs `drawn` with `face` picked into the picture's device context.
    fn with_face<R>(&mut self, face: Face, drawn: impl FnOnce(*mut c_void) -> R) -> R {
        let name = face_name(face.mono);
        // SAFETY: a font of our own, picked for the call and deleted after it; `name` is a
        // terminated string that outlives the call.
        unsafe {
            let font = CreateFontW(
                -(face.px as i32),
                0,
                0,
                0,
                if face.bold { FW_BOLD } else { FW_NORMAL },
                0,
                0,
                0,
                0,
                0,
                0,
                ANTIALIASED_QUALITY,
                0,
                name.as_ptr(),
            );
            let old = if font.is_null() { std::ptr::null_mut() } else { SelectObject(self.hdc, font) };
            let out = drawn(self.hdc);
            if !font.is_null() {
                SelectObject(self.hdc, old);
                DeleteObject(font);
            }
            out
        }
    }

    /// How wide and how high `text` is in `face`, in pixels.
    pub(super) fn text_size(&mut self, text: &str, face: Face) -> (i32, i32) {
        let utf16: Vec<u16> = if text.is_empty() { "Hg".encode_utf16().collect() } else { text.encode_utf16().collect() };
        let size = self.with_face(face, |hdc| {
            let mut size = GdiSize { cx: 0, cy: 0 };
            // SAFETY: `utf16` holds the characters counted; room for the answer.
            unsafe { GetTextExtentPoint32W(hdc, utf16.as_ptr(), utf16.len() as i32, &mut size) };
            (size.cx, size.cy)
        });
        if text.is_empty() { (0, size.1) } else { size }
    }

    /// As much of `text` from its start as is at most `room` pixels wide in `face` ("…" ending
    /// it when cut).
    pub(super) fn fitted(&mut self, text: &str, face: Face, room: i32) -> String {
        if text.is_empty() || room <= 0 {
            return String::new();
        }
        if self.text_size(text, face).0 <= room {
            return text.to_owned();
        }
        let ell = self.text_size("…", face).0;
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let fit = self.with_face(face, |hdc| {
            let mut fit = 0;
            let mut size = GdiSize { cx: 0, cy: 0 };
            // SAFETY: `utf16` holds the characters counted; both outputs have room.
            unsafe {
                GetTextExtentExPointW(hdc, utf16.as_ptr(), utf16.len() as i32, (room - ell).max(0), &mut fit, std::ptr::null_mut(), &mut size);
            }
            fit.max(0) as usize
        });
        let mut left = fit;
        let end = text
            .char_indices()
            .find_map(|(at, c)| {
                let units = c.len_utf16();
                if units > left {
                    return Some(at);
                }
                left -= units;
                None
            })
            .unwrap_or(text.len());
        format!("{}…", text[..end].trim_end())
    }

    /// The picture's bytes (blue, green, red, unused), the top row first.
    pub(super) fn bgra(&self) -> &[u8] {
        self.pixels()
    }

    /// Draws `text` in white with its top left corner at (`left`, `top`), no shadow: on a black
    /// picture, a pixel's green is how much of it the text covers (the speedometer's mask).
    pub(super) fn text_plain(&mut self, left: i32, top: i32, text: &str, face: Face) {
        if text.is_empty() {
            return;
        }
        let utf16: Vec<u16> = text.encode_utf16().collect();
        self.with_face(face, |hdc| {
            // SAFETY: `utf16` holds the characters counted; GDI clips to the picture.
            unsafe {
                SetTextColor(hdc, colorref((255, 255, 255)));
                TextOutW(hdc, left, top, utf16.as_ptr(), utf16.len() as i32);
            }
        });
    }

}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: the objects `new` made, given back in the order they were taken.
        unsafe {
            SelectObject(self.hdc, self.old_bitmap);
            DeleteObject(self.bitmap);
            DeleteDC(self.hdc);
        }
    }
}
