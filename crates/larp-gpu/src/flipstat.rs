//! A check of what reaches the screen (`LARP_FLIP_STATS=1`, off by default):
//! the swap chain's frame statistics, read every half millisecond on a
//! thread of its own, give the last present the screen showed and the
//! refresh it was shown at. Every 5 s a line: how many presents each shown
//! image moved on by (more than 1: presents never shown) and how many
//! refreshes lay between two shown images (more than 1: an image held), with
//! the refresh steps in order. Made for frame generation (user 12-13: "jumps
//! like the frame generation isn't continuous"), where a screen recorder
//! changes how the pictures are presented.
use std::sync::OnceLock;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Dxgi::{DXGI_FRAME_STATISTICS, IDXGISwapChain3};

struct Chain(IDXGISwapChain3);
// SAFETY: DXGI's swap chain is free threaded for GetFrameStatistics.
unsafe impl Send for Chain {}

/// The title's presents, the time from one to the next in milliseconds, in
/// buckets [<5, 5-10, 10-20, 20-30, 30-40, 40+] and in order (whole ms).
static GAPS: Mutex<(Option<Instant>, [u64; 6], String)> = Mutex::new((None, [0; 6], String::new()));

fn note_present() {
    let now = Instant::now();
    let mut g = GAPS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(before) = g.0 {
        let ms = now.duration_since(before).as_secs_f64() * 1e3;
        let b = match ms { m if m < 5.0 => 0, m if m < 10.0 => 1, m if m < 20.0 => 2, m if m < 30.0 => 3, m if m < 40.0 => 4, _ => 5 };
        g.1[b] += 1;
        if g.2.len() < 200 {
            let s = format!("{} ", ms.round() as u64);
            g.2.push_str(&s);
        }
    }
    g.0 = Some(now);
}

/// The title presents through `swap_chain`: the thread starts at the first
/// call, if asked for.
pub(crate) fn watch(swap_chain: &IDXGISwapChain3) {
    static STARTED: OnceLock<()> = OnceLock::new();
    static ASKED: OnceLock<bool> = OnceLock::new();
    if !*ASKED.get_or_init(|| std::env::var("LARP_FLIP_STATS").is_ok_and(|v| v.trim() == "1")) {
        return;
    }
    if STARTED.get().is_some() {
        note_present();
        return;
    }
    if STARTED.set(()).is_err() {
        return;
    }
    let chain = Chain(swap_chain.clone());
    let _ = std::thread::Builder::new().name("larp flip stats".into()).spawn(move || run(chain));
}

fn run(chain: Chain) {
    let mut last: Option<(u32, u32)> = None;
    let mut moved = [0u64; 6];
    let mut apart = [0u64; 6];
    let mut steps = String::new();
    let (mut errors, mut shown) = (0u64, 0u64);
    let mut since = Instant::now();
    loop {
        let mut stats = DXGI_FRAME_STATISTICS::default();
        // SAFETY: a swap chain we hold; a statistics struct of ours.
        match unsafe { chain.0.GetFrameStatistics(&mut stats) } {
            Ok(()) => {
                let now = (stats.PresentCount, stats.SyncRefreshCount);
                if let Some(before) = last
                    && now != before
                {
                    let presents = now.0.wrapping_sub(before.0) as usize;
                    let refreshes = now.1.wrapping_sub(before.1) as usize;
                    moved[presents.min(5)] += 1;
                    apart[refreshes.min(5)] += 1;
                    shown += 1;
                    if steps.len() < 160 {
                        steps.push(char::from_digit(refreshes.min(9) as u32, 10).unwrap_or('9'));
                        if presents > 1 {
                            steps.push('+');
                        }
                    }
                }
                last = Some(now);
            }
            Err(_) => errors += 1,
        }
        if since.elapsed() >= Duration::from_secs(5) {
            tracing::info!(
                "flip stats (LARP_FLIP_STATS=1): {shown} images shown in 5 s; presents moved on per shown image \
                 [0,1,2,3,4,5+] {moved:?}; refreshes between shown images [0,1,2,3,4,5+] {apart:?}; reads that \
                 failed {errors}; Reflex markers since the start (presents of a tick, of their own, built not begun, posted not run, refused) {:?}; the steps in order (refreshes apart, + where presents were never shown): {steps}",
                crate::reflex::marker_counts()
            );
            let (b, s) = {
                let mut g = GAPS.lock().unwrap_or_else(|e| e.into_inner());
                (std::mem::take(&mut g.1), std::mem::take(&mut g.2))
            };
            tracing::info!("flip stats: the title's presents apart, ms [<5,5-10,10-20,20-30,30-40,40+] {b:?}; in order: {s}");
            (moved, apart, steps, errors, shown) = ([0; 6], [0; 6], String::new(), 0, 0);
            since = Instant::now();
        }
        std::thread::sleep(Duration::from_micros(500));
    }
}
