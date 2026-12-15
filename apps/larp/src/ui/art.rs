// Ported from Ignition's MainForm.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).
//! The artwork: the backgrounds and the game's logos are the publisher's key art and are never part of this
//! program or its repository. Like the original, nothing is embedded: at start the art folder
//! `%LOCALAPPDATA%\mangrove\art\{logos,backgrounds,thumbs}` is looked at, and files it lacks are fetched
//! in the background (never blocking the window) from the one repository and commit the original pins,
//! over HTTPS, with a size cap per file. Pictures are decoded with WIC. Until a picture is there the
//! window uses its own fallback (the dusk skyline, or a plain dark fill).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{HSTRING, PCWSTR};

use super::gdip::Image;
use super::package;

/// The only place art is fetched from: this repository at this commit, `art/...`.
const HOST: &str = "raw.githubusercontent.com";
const BASE: &str = "/zro-zro-zro-zro/Ignition/ed653a59c01d863e627ef95184df097d6614b536/art/";
/// The largest file taken (the biggest background is a few MB).
const CAP: usize = 16 * 1024 * 1024;

/// What the window shows (relative to the art folder).
pub const FETCH: [&str; 19] = [
    "logos/full_size_logo.png",
    "logos/symbol_logo.png",
    "backgrounds/background.jpg",
    "backgrounds/background1.jpg",
    "backgrounds/background2.jpg",
    "backgrounds/background3.jpg",
    "backgrounds/background4.jpg",
    "backgrounds/background5.jpg",
    "backgrounds/background6.jpg",
    "backgrounds/background7.jpg",
    "backgrounds/background8.jpg",
    "backgrounds/background9.jpg",
    "backgrounds/background10.jpg",
    "backgrounds/background11.jpg",
    "backgrounds/background12.jpg",
    // the pictures of the four built-in mods' cards (`ui_logic/mods.json`, `thumb`)
    "thumbs/chapter2-both.jpg",
    "thumbs/cash-injections.jpg",
    "thumbs/close-surveillance.jpg",
    "thumbs/watch-it.jpg",
];

pub fn dir() -> PathBuf {
    package::app_data().join("art")
}

/// The game's small logo (the sidebar's entry): `bin\art\vi-logo.png` beside the program when it is there
/// (never part of the repository), else the fetched `symbol_logo.png`.
pub fn vi_logo() -> PathBuf {
    let own = package::root().join("bin").join("art").join("vi-logo.png");
    if own.is_file() { own } else { logo("symbol_logo.png") }
}

pub fn logo(name: &str) -> PathBuf {
    dir().join("logos").join(name)
}

/// The pictures in `art\backgrounds`, by name.
pub fn backgrounds() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir().join("backgrounds"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| ["jpg", "jpeg", "png", "bmp"].iter().any(|k| x.eq_ignore_ascii_case(k))))
        .collect();
    v.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    v
}

/// Set when a fetch pass has ended (the window looks at the art folder again then, for the tiles).
pub static PASS_ENDED: AtomicBool = AtomicBool::new(false);

/// Fills in the art folder in the background: every file of `FETCH` that is missing. `done` is set
/// after each file that arrived (the window looks again at once while it still has no picture or logo)
/// and `PASS_ENDED` when the pass has ended.
pub fn fetch_missing(done: &'static AtomicBool) {
    std::thread::spawn(move || {
        for rel in FETCH {
            let dest = dir().join(rel);
            if dest.exists() {
                continue;
            }
            if let Some(bytes) = https_get(&format!("{BASE}{rel}")) {
                if let Some(d) = dest.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let tmp = dest.with_extension("part");
                if std::fs::write(&tmp, &bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, &dest);
                    done.store(true, Ordering::SeqCst);
                }
            }
        }
        PASS_ENDED.store(true, Ordering::SeqCst);
    });
}

/// One HTTPS GET to `HOST` (nothing else is ever asked), at most `CAP` bytes.
fn https_get(path: &str) -> Option<Vec<u8>> {
    unsafe {
        let session = WinHttpOpen(&HSTRING::from("Mangrove"), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() {
            return None;
        }
        let out = (|| {
            let connect = WinHttpConnect(session, &HSTRING::from(HOST), INTERNET_DEFAULT_HTTPS_PORT, 0);
            if connect.is_null() {
                return None;
            }
            let req = WinHttpOpenRequest(connect, &HSTRING::from("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE);
            if req.is_null() {
                let _ = WinHttpCloseHandle(connect);
                return None;
            }
            let mut body = Vec::new();
            let ok = (|| {
                WinHttpSendRequest(req, None, None, 0, 0, 0).ok()?;
                WinHttpReceiveResponse(req, std::ptr::null_mut()).ok()?;
                let mut status = [0u8; 4];
                let mut len = 4u32;
                WinHttpQueryHeaders(req, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(status.as_mut_ptr() as *mut _), &mut len, std::ptr::null_mut()).ok()?;
                if u32::from_le_bytes(status) != 200 {
                    return None;
                }
                loop {
                    let mut avail = 0u32;
                    WinHttpQueryDataAvailable(req, &mut avail).ok()?;
                    if avail == 0 {
                        break;
                    }
                    let mut buf = vec![0u8; avail as usize];
                    let mut got = 0u32;
                    WinHttpReadData(req, buf.as_mut_ptr() as *mut _, avail, &mut got).ok()?;
                    body.extend_from_slice(&buf[..got as usize]);
                    if body.len() > CAP {
                        return None;
                    }
                }
                Some(())
            })();
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(connect);
            ok.map(|()| body)
        })();
        let _ = WinHttpCloseHandle(session);
        out
    }
}

/// Decodes a picture with WIC into a GDI+ image (premultiplied). `max_w`: scaled down to at most this width.
pub fn decode(path: &Path, max_w: u32) -> Option<Image> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (mut ow, mut oh) = (w, h);
        let src: IWICBitmapSource = if max_w > 0 && w > max_w {
            ow = max_w;
            oh = ((h as f64 * max_w as f64 / w as f64).round() as u32).max(1);
            let sc = factory.CreateBitmapScaler().ok()?;
            sc.Initialize(&conv, ow, oh, WICBitmapInterpolationModeHighQualityCubic).ok()?;
            sc.into()
        } else {
            conv.into()
        };
        let mut pixels = vec![0u8; (ow * oh * 4) as usize];
        src.CopyPixels(std::ptr::null(), ow * 4, &mut pixels).ok()?;
        Some(Image::from_pbgra(ow as i32, oh as i32, pixels))
    }
}
