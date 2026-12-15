//! The optional art folder beside the program: `art\backgrounds\*.jpg|png` (one is the window's
//! picture), `art\logos\symbol_logo.png` (the sidebar's mark) and `art\logos\full_size_logo.png` (the
//! Play page's heading). The folder has Ignition's structure; its pictures are the player's own to
//! put there and are never part of this program or its repository. Without the folder, or for a file
//! that does not decode, the window draws a plain dark gradient and its own mark.
//!
//! Decoding is Windows' own imaging component (WIC) through the `windows` crate: JPEG, PNG and the
//! rest it knows, scaled to the size wanted before they are drawn.

use std::path::{Path, PathBuf};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::HSTRING;

/// The art folder: beside the program, or in the package's folder.
pub fn find_dir(exe_dir: &Path, root: &Path) -> Option<PathBuf> {
    [exe_dir.join("art"), root.join("art"), root.join("bin").join("art")].into_iter().find(|d| d.is_dir())
}

/// The pictures in `art\backgrounds`, by name.
pub fn backgrounds(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir.join("backgrounds"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| ["jpg", "jpeg", "png"].iter().any(|k| x.eq_ignore_ascii_case(k))))
        .collect();
    v.sort();
    v
}

/// How a picture is fitted to the size asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// Fills it, cropping the overflow (the middle, the top kept a little more).
    Cover,
    /// Fits inside it, in full; the result may be smaller than asked.
    Contain,
}

/// `path` decoded and scaled into a pixmap (premultiplied RGBA), `None` when it cannot be read.
pub fn load(path: &Path, w: u32, h: u32, fit: Fit) -> Option<Pixmap> {
    // SAFETY: plain COM calls on this thread; every interface is released when it drops. A thread
    // that already started COM in another mode answers an error, which is fine.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut iw, mut ih) = (0u32, 0u32);
        frame.GetSize(&mut iw, &mut ih).ok()?;
        if iw == 0 || ih == 0 || w == 0 || h == 0 {
            return None;
        }
        let (sx, sy) = (w as f32 / iw as f32, h as f32 / ih as f32);
        let k = if fit == Fit::Cover { sx.max(sy) } else { sx.min(sy) };
        let (sw, sh) = (((iw as f32 * k).ceil() as u32).max(1), ((ih as f32 * k).ceil() as u32).max(1));
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, sw, sh, WICBitmapInterpolationModeHighQualityCubic).ok()?;
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (ow, oh) = if fit == Fit::Cover { (w.min(sw), h.min(sh)) } else { (sw, sh) };
        let (x0, y0) = ((sw - ow) / 2, ((sh - oh) as f32 * 0.3) as u32);
        let rect = WICRect { X: x0 as i32, Y: y0 as i32, Width: ow as i32, Height: oh as i32 };
        let mut buf = vec![0u8; (ow * oh * 4) as usize];
        conv.CopyPixels(&rect, ow * 4, &mut buf).ok()?;
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let mut pm = Pixmap::new(ow, oh)?;
        pm.data_mut().copy_from_slice(&buf);
        Some(pm)
    }
}

/// The art in use: decoded for the size the window is drawn at.
#[derive(Default)]
pub struct Art {
    pub dir: Option<PathBuf>,
    background: Option<PathBuf>,
    bg: Option<((u32, u32), Option<Pixmap>)>,
    symbol: Option<(u32, Option<Pixmap>)>,
    full: Option<(u32, Option<Pixmap>)>,
}

impl Art {
    pub fn new(dir: Option<PathBuf>) -> Art {
        let background = dir.as_deref().map(backgrounds).and_then(|v| {
            // One of them, a different one each start.
            let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as usize);
            (!v.is_empty()).then(|| v[n % v.len()].clone())
        });
        Art { dir, background, ..Art::default() }
    }

    /// The window's picture at `w` x `h` device pixels.
    pub fn background(&mut self, w: u32, h: u32) -> Option<&Pixmap> {
        if self.bg.as_ref().is_none_or(|(s, _)| *s != (w, h)) {
            let pm = self.background.as_deref().and_then(|p| load(p, w, h, Fit::Cover));
            self.bg = Some(((w, h), pm));
        }
        self.bg.as_ref().and_then(|(_, p)| p.as_ref())
    }

    /// The sidebar's mark, `px` device pixels wide.
    pub fn symbol(&mut self, px: u32) -> Option<&Pixmap> {
        if self.symbol.as_ref().is_none_or(|(s, _)| *s != px) {
            let pm = self.dir.as_ref().and_then(|d| load(&d.join("logos").join("symbol_logo.png"), px, px, Fit::Contain));
            self.symbol = Some((px, pm));
        }
        self.symbol.as_ref().and_then(|(_, p)| p.as_ref())
    }

    /// The Play page's heading picture, at most `px` wide (and as tall).
    pub fn full(&mut self, px: u32) -> Option<&Pixmap> {
        if self.full.as_ref().is_none_or(|(s, _)| *s != px) {
            let pm = self.dir.as_ref().and_then(|d| load(&d.join("logos").join("full_size_logo.png"), px, px * 2 / 3, Fit::Contain));
            self.full = Some((px, pm));
        }
        self.full.as_ref().and_then(|(_, p)| p.as_ref())
    }

    /// Decodes what the next frame draws (at `w` x `h` device pixels for the picture).
    pub fn prepare(&mut self, bg: (u32, u32), symbol: u32, full: u32) {
        self.background(bg.0, bg.1);
        self.symbol(symbol);
        self.full(full);
    }

    pub fn cached_background(&self, w: u32, h: u32) -> Option<&Pixmap> {
        self.bg.as_ref().filter(|(s, _)| *s == (w, h)).and_then(|(_, p)| p.as_ref())
    }

    pub fn cached_symbol(&self, px: u32) -> Option<&Pixmap> {
        self.symbol.as_ref().filter(|(s, _)| *s == px).and_then(|(_, p)| p.as_ref())
    }

    pub fn cached_full(&self, px: u32) -> Option<&Pixmap> {
        self.full.as_ref().filter(|(s, _)| *s == px).and_then(|(_, p)| p.as_ref())
    }

    #[allow(dead_code)]
    pub fn has_background(&self) -> bool {
        self.background.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_folder_or_file_is_no_art() {
        let mut art = Art::new(None);
        assert!(art.background(100, 50).is_none() && art.symbol(32).is_none() && art.full(100).is_none());
        assert!(!art.has_background());
        assert!(load(Path::new("C:/no/such/picture.jpg"), 10, 10, Fit::Cover).is_none());
        assert!(find_dir(Path::new("C:/no/such"), Path::new("C:/no/such2")).is_none());
    }

    #[test]
    fn wic_decodes_and_scales_a_png() {
        // A 2x1 PNG made with tiny-skia (red, blue), scaled by WIC to 8x4 and covering 8x8.
        let mut pm = Pixmap::new(2, 1).unwrap();
        pm.data_mut().copy_from_slice(&[255, 0, 0, 255, 0, 0, 255, 255]);
        let dir = std::env::temp_dir().join(format!("mangrove-art-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("p.png");
        std::fs::write(&file, pm.encode_png().unwrap()).unwrap();
        let out = load(&file, 8, 8, Fit::Cover).expect("decoded");
        assert_eq!((out.width(), out.height()), (8, 8));
        let px = out.pixels();
        assert!(px[0].red() > 200 && px[0].blue() < 60, "left half red");
        assert!(px[7].blue() > 200 && px[7].red() < 60, "right half blue");
        let small = load(&file, 8, 8, Fit::Contain).unwrap();
        assert_eq!((small.width(), small.height()), (8, 4));
        let _ = std::fs::remove_dir_all(dir);
    }
}
