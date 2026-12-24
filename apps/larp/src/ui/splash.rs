//! The start-up splash: Mangrove's M rising out of dark water (`splash_scene.rs` is the picture; the design
//! master is `apps/larp/art/splash/mangrove-splash.svg`), shown on the launcher's window once per start
//! while the launcher gets ready behind it, then faded into the launcher.
//!
//! A thread of its own paints it (one frame per screen refresh), so the launcher's start work on the
//! window's thread cannot make it stutter. The window's thread keeps its hands off the screen meanwhile
//! (`window.rs`: `splash_message`), hands over one picture of the launcher when the splash asks for it
//! ([`WM_SPLASH`]), and paints again once [`Splash::covers`] is over. A click or a key ends it early.
//!
//! Off: `splash = off` in launcher.ini or options.ini, or `LARP_NO_SPLASH=1`.
//! Review: `larp launcher-shot rafa splash:<ms> out.png` (a frame), `splash:svg out.svg` (the master).
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tiny_skia as sk;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmFlush, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, GetDC, InvalidateRect, ReleaseDC};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsWindow, PostMessageW, SW_SHOW, ShowWindow, WM_APP};

use super::gdi::GdiBitmap;
use super::splash_scene as scene;

/// To the window: the splash wants a picture of the launcher ([`Splash::give`]).
pub const WM_SPLASH: u32 = WM_APP + 9;

/// When the launcher starts to show through, and for how long the two are mixed (3.3 s in all).
const FADE_AT_MS: f32 = 2850.0;
const FADE_MS: f32 = 450.0;
/// The same after a click or a key.
const SKIP_FADE_MS: f32 = 240.0;
/// With the window's logo to fly to: the M lifts off the water and lands on it while the launcher comes in.
const FLY_MS: f32 = 850.0;
const SKIP_FLY_MS: f32 = 520.0;
/// The M flies only once it has settled (a skip before then fades).
const SETTLED_MS: f32 = 1800.0;
/// The launcher's picture is asked for this long before it is needed.
const ASK_EARLY_MS: f32 = 200.0;
/// How long past the fade's time the splash waits for that picture.
const GIVE_UP_MS: f32 = 4000.0;

/// Whether this start shows the splash: not with `splash = off` (0, no, false) in launcher.ini or
/// options.ini, not with `LARP_NO_SPLASH` set (to anything but 0).
pub fn wanted() -> bool {
    if std::env::var_os("LARP_NO_SPLASH").is_some_and(|v| !v.is_empty() && v != "0") {
        return false;
    }
    let files = [super::package::launcher_ini(), super::mods_kit::package().options_ini()];
    !files.iter().any(|f| super::package::read_ini(f).get("splash").is_some_and(|v| is_off(v)))
}

fn is_off(v: &str) -> bool {
    ["off", "0", "no", "false"].iter().any(|o| v.trim().eq_ignore_ascii_case(o))
}

struct Shared {
    /// The window is going.
    stop: AtomicBool,
    /// A click or a key: straight to the launcher.
    skip: AtomicBool,
    /// The splash is over: the window paints itself.
    done: AtomicBool,
    /// The launcher's picture (width, height, pixels as the window's bitmap has them, where its logo is).
    launcher: Mutex<Option<(i32, i32, Vec<u8>, Option<[f32; 4]>)>>,
}

/// The splash on a window, from [`Splash::start`] until it is dropped.
pub struct Splash {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The first start's setup page waits for the splash (`window.rs` opens it after).
    pub setup_after: bool,
}

impl Splash {
    /// Starts painting the splash on the window (which need not be on the screen yet).
    pub fn start(hwnd: HWND) -> Splash {
        let shared = Arc::new(Shared { stop: AtomicBool::new(false), skip: AtomicBool::new(false), done: AtomicBool::new(false), launcher: Mutex::new(None) });
        let (sh, raw) = (shared.clone(), hwnd.0 as isize);
        let thread = std::thread::Builder::new().name("splash".into()).spawn(move || {
            // whatever happens in here, the window gets its screen back
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| paint_loop(raw, &sh)));
            sh.done.store(true, SeqCst);
            unsafe {
                let _ = InvalidateRect(Some(HWND(raw as *mut _)), None, false);
            }
        });
        if thread.is_err() {
            shared.done.store(true, SeqCst);
        }
        Splash { shared, thread: thread.ok(), setup_after: false }
    }

    /// Whether the splash still has the window (the window's thread paints nothing meanwhile).
    pub fn covers(&self) -> bool {
        !self.shared.done.load(SeqCst)
    }

    /// A click or a key: the launcher fades in now.
    pub fn skip(&self) {
        self.shared.skip.store(true, SeqCst);
    }

    /// The launcher's picture for the fade (the answer to [`WM_SPLASH`]): the window's own bitmap, and
    /// where its logo is drawn (x, y, width, height), which the M flies to.
    pub fn give(&self, w: i32, h: i32, bgra: &[u8], logo: Option<[f32; 4]>) {
        let px = opaque(bgra);
        if let Ok(mut slot) = self.shared.launcher.lock() {
            *slot = Some((w, h, px, logo));
        }
    }
}

impl Drop for Splash {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Puts the window on the screen with the splash's first colour already on it (nothing blank or white is
/// seen: the window is hidden from the desktop's compositor until it is filled).
pub fn show(hwnd: HWND) {
    const DWMWA_CLOAK: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(13);
    let cloak = |on: i32| unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &on as *const i32 as *const _, 4);
    };
    cloak(1);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let (w, h) = client(hwnd);
        let dc = GetDC(Some(hwnd));
        let c = scene::BASE;
        let brush = CreateSolidBrush(COLORREF((c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16)));
        FillRect(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, brush);
        let _ = DeleteObject(brush.into());
        ReleaseDC(Some(hwnd), dc);
    }
    cloak(0);
}

fn client(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    (r.right, r.bottom)
}

/// The splash's thread: frames onto the window until the launcher has faded in (or the window goes).
fn paint_loop(raw: isize, sh: &Shared) {
    let hwnd = HWND(raw as *mut _);
    let mut made: Option<(scene::Layers, GdiBitmap)> = None;
    let mut started: Option<Instant> = None;
    let mut launcher: Option<Vec<u8>> = None;
    let mut asked: Option<Instant> = None;
    let mut fade: Option<(Instant, f32)> = None;
    let mut fly: Option<Fly> = None;
    // the flight made ready as soon as the launcher's picture is here (its picture without the logo, the
    // logo's halved copies), not on the flight's first frame
    let mut ready: Option<(Vec<u8>, [f32; 4])> = None;
    // LARP_SPLASH_TRACE=1: what the frames cost, to stderr at the end
    let mut cost = Cost { on: std::env::var_os("LARP_SPLASH_TRACE").is_some(), ..Default::default() };
    loop {
        if sh.stop.load(SeqCst) || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return;
        }
        let (w, h) = client(hwnd);
        if w <= 0 || h <= 0 {
            // minimized
            std::thread::sleep(Duration::from_millis(40));
            continue;
        }
        if made.as_ref().is_none_or(|(l, _)| l.w != w as u32 || l.h != h as u32) {
            let at = Instant::now();
            let Some(layers) = scene::Layers::new(w as u32, h as u32, super::mark::LOGO_PNG, true) else { return };
            cost.layers_ms = at.elapsed().as_secs_f32() * 1000.0;
            made = Some((layers, GdiBitmap::new(w, h)));
            // a picture of the launcher at another size is of no use
            ready = None;
            if launcher.take().is_some() && fade.is_some() {
                return;
            }
        }
        let Some((layers, bmp)) = made.as_mut() else { return };
        // the clock starts with the first frame (the window showed the first colour until now)
        let t = started.get_or_insert_with(Instant::now).elapsed().as_secs_f32() * 1000.0;
        let skip = sh.skip.load(SeqCst);
        if fade.is_none() {
            if let Some((lw, lh, px, at)) = sh.launcher.lock().ok().and_then(|mut slot| slot.take()) {
                if (lw, lh) == (w, h) {
                    if let Some(to) = at.filter(|to| lands_inside(*to, w, h)) {
                        layers.prepare_flight();
                        ready = Some((without_logo(&px, w, h, to), to));
                    }
                    launcher = Some(px);
                }
            }
            if launcher.is_none() && (skip || t >= FADE_AT_MS - ASK_EARLY_MS) && asked.is_none_or(|a| a.elapsed() > Duration::from_millis(200)) {
                // asked again until it comes: the window's thread may be busy starting, or in a dialog
                asked = Some(Instant::now());
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_SPLASH, WPARAM(0), LPARAM(0));
                }
            }
            if launcher.is_none() && t >= FADE_AT_MS + GIVE_UP_MS {
                // no picture comes (the window's thread is held up): the window is given back as it is
                return;
            }
            if launcher.is_some() && (skip || t >= FADE_AT_MS) {
                let natural = t >= FADE_AT_MS;
                // the M flies to the window's logo once it is up (else, or without a logo, a plain fade)
                fly = ready.take().filter(|_| t >= SETTLED_MS).map(|(bare, to)| Fly { from: layers.mark_rect(t), to, bare });
                let len = match (fly.is_some(), natural) {
                    (true, true) => FLY_MS,
                    (true, false) => SKIP_FLY_MS,
                    (false, true) => FADE_MS,
                    (false, false) => SKIP_FADE_MS,
                };
                fade = Some((Instant::now(), len));
            }
        }
        let at = Instant::now();
        let mut over = false;
        match (fade, launcher.as_ref()) {
            (Some((from, len)), Some(px)) => {
                let p = (from.elapsed().as_secs_f32() * 1000.0 / len).clamp(0.0, 1.0);
                over = p >= 1.0;
                if let Some(f) = fly.as_ref() {
                    f.frame(layers, t, p, px, bmp.bits());
                } else {
                    layers.draw(t, bmp.bits());
                    mix(bmp.bits(), px, w as u32, h as u32, smooth(p));
                }
            }
            _ => layers.draw(t, bmp.bits()),
        }
        unsafe {
            let dc = GetDC(Some(hwnd));
            bmp.blit(dc, 0, 0, 0, 0, w, h);
            ReleaseDC(Some(hwnd), dc);
        }
        cost.frame(w, h, t, at.elapsed().as_secs_f32() * 1000.0);
        if over {
            return;
        }
        // one frame per refresh of the screen
        let waited = Instant::now();
        if unsafe { DwmFlush() }.is_err() || waited.elapsed() < Duration::from_millis(2) {
            std::thread::sleep(Duration::from_millis(7));
        }
    }
}

/// What the splash cost (`LARP_SPLASH_TRACE`): printed when it is dropped.
#[derive(Default)]
struct Cost {
    on: bool,
    layers_ms: f32,
    frames: u32,
    sum_ms: f32,
    worst_ms: f32,
    size: (i32, i32),
    last_t: f32,
    /// The longest time from one frame to the next.
    gap_ms: f32,
}

impl Cost {
    fn frame(&mut self, w: i32, h: i32, t: f32, ms: f32) {
        if self.frames > 0 {
            self.gap_ms = self.gap_ms.max(t - self.last_t);
        }
        self.frames += 1;
        self.sum_ms += ms;
        self.worst_ms = self.worst_ms.max(ms);
        self.size = (w, h);
        self.last_t = t;
    }
}

impl Drop for Cost {
    fn drop(&mut self) {
        if self.on && self.frames > 0 {
            eprintln!(
                "splash: {}x{}, layers {:.0} ms, {} frames in {:.0} ms, a frame (draw, fade, copy to the window) {:.2} ms mean, {:.2} ms worst, longest gap {:.1} ms",
                self.size.0,
                self.size.1,
                self.layers_ms,
                self.frames,
                self.last_t,
                self.sum_ms / self.frames as f32,
                self.worst_ms,
                self.gap_ms
            );
        }
    }
}

/// The hand-over with the M's flight: from where it rests on the water to the launcher's logo.
struct Fly {
    from: [f32; 4],
    to: [f32; 4],
    /// The launcher's picture without its logo (the M is on its way there).
    bare: Vec<u8>,
}

impl Fly {
    /// None when the logo is not inside the window (nowhere to land).
    fn new(layers: &scene::Layers, t: f32, to: [f32; 4], launcher: &[u8]) -> Option<Fly> {
        if !lands_inside(to, layers.w as i32, layers.h as i32) {
            return None;
        }
        Some(Fly { from: layers.mark_rect(t), to, bare: without_logo(launcher, layers.w as i32, layers.h as i32, to) })
    }

    /// Where the M is at `q` (0 to 1): an arc, up out of the water first, then over to the logo, shrinking
    /// at an even rate.
    fn rect(&self, q: f32) -> [f32; 4] {
        let (a, b) = (self.from, self.to);
        let (ca, cb) = ((a[0] + a[2] / 2.0, a[1] + a[3] / 2.0), (b[0] + b[2] / 2.0, b[1] + b[3] / 2.0));
        let c1 = (ca.0 * 0.72 + cb.0 * 0.28, cb.1 * 0.82 + ca.1 * 0.18);
        let u = 1.0 - q;
        let (x, y) = (u * u * ca.0 + 2.0 * u * q * c1.0 + q * q * cb.0, u * u * ca.1 + 2.0 * u * q * c1.1 + q * q * cb.1);
        let (rw, rh) = (a[2] * (b[2] / a[2]).powf(q), a[3] * (b[3] / a[3]).powf(q));
        [x - rw / 2.0, y - rh / 2.0, rw, rh]
    }

    /// The frame at `p` (0 to 1) of the hand-over: the sea gives way to the launcher while the M flies,
    /// lands on the logo with a little light and becomes it.
    fn frame(&self, layers: &mut scene::Layers, t: f32, p: f32, launcher: &[u8], out: &mut [u8]) {
        let (w, h) = (layers.w, layers.h);
        let sea_gone = smooth(seg(p, 0.05, 0.5));
        if sea_gone < 1.0 {
            layers.flight = Some(smooth(seg(p, 0.0, 0.22)));
            layers.draw(t, out);
            layers.flight = None;
        }
        // (all launcher from the middle on: no sea to draw under it)
        mix(out, &self.bare, w, h, sea_gone);
        let q = smoother(seg(p, 0.0, 0.8));
        let landed = (-((p - 0.8) / 0.07).powi(2)).exp();
        let glow = scene::frame(t).glow * (1.0 - q).powf(1.5) + 0.45 * landed;
        layers.draw_flying(out, self.rect(q), glow, 1.0 - sea_gone);
        // on the logo: the launcher's own picture of it takes over
        let end = smooth(seg(p, 0.84, 1.0));
        if end > 0.0 {
            mix(out, launcher, w, h, end);
        }
    }
}

/// Whether the window's logo is inside the window (somewhere to land).
fn lands_inside(to: [f32; 4], w: i32, h: i32) -> bool {
    let (w, h) = (w as f32, h as f32);
    to[2] >= 4.0 && to[3] >= 4.0 && to[0] >= 0.0 && to[1] >= 0.0 && to[0] + to[2] <= w && to[1] + to[3] <= h
}

/// The launcher's picture with its logo painted over by the colour just left of it, row by row.
fn without_logo(px: &[u8], w: i32, h: i32, r: [f32; 4]) -> Vec<u8> {
    let mut out = px.to_vec();
    let (x0, y0) = ((r[0].floor() as i32 - 1).max(0), (r[1].floor() as i32 - 1).max(0));
    let (x1, y1) = (((r[0] + r[2]).ceil() as i32 + 1).min(w), ((r[1] + r[3]).ceil() as i32 + 1).min(h));
    let from = if x0 >= 3 { x0 - 3 } else { (x1 + 2).min(w - 1) };
    for y in y0..y1 {
        let row = (y * w) as usize * 4;
        let c: [u8; 4] = out[row + from as usize * 4..row + from as usize * 4 + 4].try_into().unwrap_or([0, 0, 0, 255]);
        for x in x0..x1 {
            out[row + x as usize * 4..row + x as usize * 4 + 4].copy_from_slice(&c);
        }
    }
    out
}

/// What GDI drew has no alpha: the picture is opaque.
fn opaque(bgra: &[u8]) -> Vec<u8> {
    let mut px = bgra.to_vec();
    for p in px.chunks_exact_mut(4) {
        p[3] = 255;
    }
    px
}

fn seg(t: f32, a: f32, b: f32) -> f32 {
    ((t - a) / (b - a)).clamp(0.0, 1.0)
}
fn smooth(p: f32) -> f32 {
    p * p * (3.0 - 2.0 * p)
}
fn smoother(p: f32) -> f32 {
    p * p * p * (p * (p * 6.0 - 15.0) + 10.0)
}

/// `launcher-shot <design> fly:<ms> out.png`: the hand-over `ms` into the M's flight, over the launcher's
/// picture `bgra` (its logo at `logo`).
pub fn fly_shot(w: i32, h: i32, bgra: &[u8], logo: Option<[f32; 4]>, ms: f32, out: &std::path::Path) -> Result<(), String> {
    let mut layers = scene::Layers::new(w as u32, h as u32, super::mark::LOGO_PNG, true).ok_or("the logo could not be read")?;
    let launcher = opaque(bgra);
    let to = logo.ok_or("the window drew no logo to fly to")?;
    let fly = Fly::new(&layers, FADE_AT_MS, to, &launcher).ok_or("the logo is not inside the window")?;
    let mut px = vec![0u8; (w * h * 4) as usize];
    fly.frame(&mut layers, FADE_AT_MS + ms, (ms / FLY_MS).clamp(0.0, 1.0), &launcher, &mut px);
    let rgba: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    let pm = sk::Pixmap::from_vec(rgba, sk::IntSize::from_wh(w as u32, h as u32).ok_or("size")?).ok_or("pixmap")?;
    if let Some(d) = out.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    pm.save_png(out).map_err(|e| e.to_string())
}

/// `over` (opaque) onto `frame` at `a` (0 to 1).
/// Both are opaque, so this is a plain mix of the two, done in bands of rows on several threads (a whole
/// window each frame of the hand-over).
fn mix(frame: &mut [u8], over: &[u8], w: u32, h: u32, a: f32) {
    let n = (w * h * 4) as usize;
    if frame.len() != n || over.len() != n || a <= 0.0 {
        return;
    }
    if a >= 1.0 {
        frame.copy_from_slice(over);
        return;
    }
    let k = (a * 256.0).round() as u32;
    let band = (h as usize).div_ceil(8).max(1) * w as usize * 4;
    std::thread::scope(|sc| {
        for (d, s) in frame.chunks_mut(band).zip(over.chunks(band)) {
            sc.spawn(move || {
                for (d, s) in d.iter_mut().zip(s) {
                    *d = ((*s as u32 * k + *d as u32 * (256 - k)) >> 8) as u8;
                }
            });
        }
    });
}

/// LARP_SHOT_SIZE=WxH, for the splash and fly shots only (test runs).
pub fn shot_size() -> Option<(i32, i32)> {
    let v = std::env::var("LARP_SHOT_SIZE").ok()?;
    let (w, h) = v.split_once('x')?;
    let (w, h): (i32, i32) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (w >= 320 && h >= 240 && w <= 8000 && h <= 6000).then_some((w, h))
}

/// `launcher-shot <design> splash:<ms> out.png`: the splash's frame at that time, at the design's size;
/// `splash:svg out.svg` writes the design master.
pub fn shot(what: &str, out: &std::path::Path) -> Result<(), String> {
    if let Some(d) = out.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if what == "svg" {
        let svg = scene::svg(super::mark::LOGO_PNG).ok_or("the logo could not be read")?;
        return std::fs::write(out, svg).map_err(|e| e.to_string());
    }
    let ms: f32 = what.parse().map_err(|_| format!("splash:{what}: a time in milliseconds, or svg"))?;
    let (w, h) = shot_size().map_or((scene::W as u32, scene::H as u32), |(w, h)| (w as u32, h as u32));
    let mut layers = scene::Layers::new(w, h, super::mark::LOGO_PNG, false).ok_or("the logo could not be read")?;
    let mut px = vec![0u8; (w * h * 4) as usize];
    layers.draw(ms, &mut px);
    let pm = sk::Pixmap::from_vec(px, sk::IntSize::from_wh(w, h).ok_or("size")?).ok_or("pixmap")?;
    pm.save_png(out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGO: &[u8] = super::super::mark::LOGO_PNG;

    #[test]
    fn splash_off_values() {
        for v in ["off", "OFF", " 0 ", "no", "False"] {
            assert!(is_off(v), "{v}");
        }
        for v in ["on", "1", "", "yes", "offf"] {
            assert!(!is_off(v), "{v}");
        }
    }

    #[test]
    fn splash_starts_dark_and_ends_still() {
        let f0 = scene::frame(0.0);
        assert!([f0.scene, f0.mark, f0.word, f0.glow, f0.glint].iter().all(|v| v.abs() < 1e-6), "{f0:?}");
        let end = scene::frame(scene::END_MS);
        assert_eq!(end, scene::frame(scene::END_MS + 5000.0), "the last frame holds");
        assert!(end.rise.abs() < 0.01 && end.scene == 1.0 && end.mark == 1.0 && end.word == 1.0, "{end:?}");
        assert!(end.rings.iter().all(|r| r.a.abs() < 0.001), "no ring is left on the water");
        // it comes to rest: nothing moves in the last frames
        let before = scene::frame(scene::END_MS - 16.0);
        assert!((before.rise - end.rise).abs() < 0.05 && (before.phase - end.phase).abs() < 0.002, "{before:?}");
    }

    #[test]
    fn splash_has_no_jumps() {
        // from one frame (1/60 s) to the next the M moves a few pixels at most, and nothing blinks
        let mut last = scene::frame(0.0);
        for i in 1..=200 {
            let f = scene::frame(i as f32 * 16.0);
            assert!((f.rise - last.rise).abs() < 9.0, "the M jumps at {} ms", i * 16);
            for (a, b, what) in [(f.scene, last.scene, "scene"), (f.mark, last.mark, "mark"), (f.glow, last.glow, "glow"), (f.word, last.word, "name"), (f.glint, last.glint, "glint")] {
                assert!((a - b).abs() < 0.12, "{what} blinks at {} ms", i * 16);
            }
            last = f;
        }
    }

    #[test]
    fn splash_first_frame_is_the_fill_colour() {
        // the window is filled with `BASE` before the first frame: the frame at 0 ms is that colour all over
        let (w, h) = (280u32, 172u32);
        let mut layers = scene::Layers::new(w, h, LOGO, true).expect("layers");
        let mut px = vec![0u8; (w * h * 4) as usize];
        layers.draw(0.0, &mut px);
        let c = scene::BASE;
        let bgra = [(c & 255) as u8, (c >> 8 & 255) as u8, (c >> 16 & 255) as u8, 255];
        assert!(px.chunks_exact(4).all(|p| p == bgra));
        // and every later frame is opaque, at any window shape
        for (w, h) in [(280u32, 172u32), (200, 300), (333, 90)] {
            let mut layers = scene::Layers::new(w, h, LOGO, true).expect("layers");
            let mut px = vec![0u8; (w * h * 4) as usize];
            for t in [300.0, 700.0, 1500.0, 2100.0, 4000.0] {
                layers.draw(t, &mut px);
                assert!(px.chunks_exact(4).all(|p| p[3] == 255), "{w}x{h} at {t} ms");
            }
        }
    }

    /// The flight starts on the M as it rests (nothing jumps) and ends on the launcher's own picture.
    #[test]
    fn splash_flight_starts_on_the_m_and_ends_on_the_launcher() {
        let (w, h) = (700u32, 430u32);
        let mut layers = scene::Layers::new(w, h, LOGO, true).unwrap();
        let mut launcher = vec![40u8, 30, 50, 255].repeat((w * h) as usize);
        // a logo of the window's at its top left: a bright block
        let to = [12.0f32, 10.0, 30.0, 20.0];
        for y in 10..30 {
            for x in 12..42 {
                launcher[((y * w + x) * 4) as usize..((y * w + x) * 4 + 4) as usize].copy_from_slice(&[250, 120, 200, 255]);
            }
        }
        let fly = Fly::new(&layers, FADE_AT_MS, to, &launcher).unwrap();
        // the logo is not in the picture the M flies over
        assert_eq!(&fly.bare[((20 * w + 20) * 4) as usize..((20 * w + 20) * 4 + 4) as usize], &[40, 30, 50, 255]);
        let mut still = vec![0u8; (w * h * 4) as usize];
        layers.draw(FADE_AT_MS, &mut still);
        let mut first = vec![0u8; (w * h * 4) as usize];
        fly.frame(&mut layers, FADE_AT_MS, 0.0, &launcher, &mut first);
        let off: u64 = still.iter().zip(&first).map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs() as u64).sum();
        assert!((off as f64) / (still.len() as f64) < 0.5, "the first frame of the flight differs from the M at rest by {off}");
        let mut last = vec![0u8; (w * h * 4) as usize];
        fly.frame(&mut layers, FADE_AT_MS + FLY_MS, 1.0, &launcher, &mut last);
        assert_eq!(last, launcher);
        // it lands where the logo is
        let r = fly.rect(1.0);
        assert!(r.iter().zip(to).all(|(a, b)| (a - b).abs() < 0.01), "{r:?}");
    }

    #[test]
    fn splash_fade_ends_on_the_launcher() {
        let mut frame = vec![10u8, 20, 30, 255].repeat(6);
        let launcher = vec![200u8, 100, 50, 255].repeat(6);
        mix(&mut frame, &launcher, 3, 2, 0.0);
        assert_eq!(&frame[..4], &[10, 20, 30, 255]);
        mix(&mut frame, &launcher, 3, 2, 1.0);
        assert_eq!(frame, launcher);
        assert!(FADE_AT_MS + FADE_MS <= 3500.0);
    }

    /// The file's text without the logo's picture (whose bytes depend on the PNG writer's version).
    fn without_picture(svg: &str) -> String {
        let (Some(a), Some(b)) = (svg.find("base64,"), svg.find("\"/>\n<mask id=\"logoShape\"")) else { return svg.to_owned() };
        format!("{}{}", &svg[..a], &svg[b..])
    }

    #[test]
    fn splash_svg_master_is_what_the_scene_writes() {
        // after a change to the scene: larp launcher-shot rafa splash:svg apps/larp/art/splash/mangrove-splash.svg
        let file = include_str!("../../art/splash/mangrove-splash.svg").replace("\r\n", "\n");
        let made = scene::svg(LOGO).expect("svg");
        assert!(made.contains("base64,") && !made.contains("<script") && !made.contains("http://127"));
        assert!(without_picture(&file) == without_picture(&made), "art/splash/mangrove-splash.svg is not what splash_scene.rs writes: write it again");
    }
}
