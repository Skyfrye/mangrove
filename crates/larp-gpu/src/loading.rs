//! The title's loading screen, kept on the screen while the title waits
//! there for the pipelines (`crate::pipeline::make::wait_until_all_made`).
//!
//! The thread that waits, `title-main`, is the one that drives the loading
//! screen's slideshow: while it waits the title's other threads go on
//! presenting at 60 fps, but the card on the screen fades out after some
//! 4 s and the screen stays black until the wait ends (run ld1). So from
//! [`hold`] on the present ([`record`], in `Host::present`) keeps the
//! picture of its first present, the card as it was, and shows it in place
//! of the title's, still, with a small progress ring and the share made at
//! the bottom right ([`crate::overlay::indicator`]), faded in from
//! [`INDICATOR_FROM`] on and pulsing slowly. From [`release`] on the kept
//! picture fades out over the title's in [`HAND_OFF`] (the slideshow goes
//! on under it) and is let go.
//!
//! Only the window's back buffer is changed: what the title draws, and
//! what it reads of its own pictures, are not. The picture kept is the
//! window's (the title's planes laid over each other), of the window's
//! size and format; one present copies it in, the others copy it out.
//! Frame generation's presents (`crate::dlssfg`) are not held.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

/// How long into the wait the progress is first shown (a short wait shows
/// none), and how long it takes to come in.
const INDICATOR_FROM: Duration = Duration::from_secs(2);
const INDICATOR_IN: Duration = Duration::from_millis(600);
/// One slow pulse of the progress, and how deep it goes.
const PULSE: f32 = 2.4;
const PULSE_DEPTH: f32 = 0.2;
/// How long the kept picture takes to fade out over the title's once the
/// wait is over.
const HAND_OFF: Duration = Duration::from_millis(700);

/// Whether the title waits: set at [`hold`], cleared at [`release`].
static HOLDING: AtomicBool = AtomicBool::new(false);
/// Whether a picture is kept: what the present reads while none is.
static KEEPING: AtomicBool = AtomicBool::new(false);
/// When the wait began and when it ended.
static TIMES: Mutex<(Option<Instant>, Option<Instant>)> = Mutex::new((None, None));

/// The kept picture, for one output (width, height, format), in
/// [`READ`]; and the progress drawn last: its share in percent, a
/// texture of it in `PIXEL_SHADER_RESOURCE`, its size and the format it is
/// viewed in.
struct Kept {
    output: (u32, u32, i32),
    picture: ID3D12Resource,
    frame: u64,
    shown: u32,
    progress: Option<(u32, ID3D12Resource, u32, u32, DXGI_FORMAT)>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Kept {}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

/// The kept picture's state between presents: copied out of, and drawn from
/// in the hand-off.
const READ: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The title waits on its loading screen from now on: the next present's
/// picture is kept and shown until [`release`].
pub(crate) fn hold() {
    *TIMES.lock().unwrap_or_else(|e| e.into_inner()) = (Some(Instant::now()), None);
    HOLDING.store(true, Ordering::Release);
}

/// The wait is over: the kept picture fades out over the title's. With
/// captures on (`LARP_CAPTURE`), the hand-off's frames are saved.
pub(crate) fn release() {
    TIMES.lock().unwrap_or_else(|e| e.into_inner()).1 = Some(Instant::now());
    HOLDING.store(false, Ordering::Release);
    crate::capture::from_now();
}

fn go(list: &ID3D12GraphicsCommandList, back: &ID3D12Resource, state: &mut D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) {
    if *state != to {
        // SAFETY: an open list; `back` is in `state`.
        unsafe { list.ResourceBarrier(&[transition(back, *state, to)]) };
        *state = to;
    }
}

/// A texture of ours on the card, in `state`.
fn texture(
    host: &crate::host::Host,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::Textures, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    error = %e,
                    width,
                    height,
                    format = format.0,
                    "loading screen: a texture could not be made, the title's picture is shown (said once)"
                );
            }
            None
        }
    }
}

/// Records into `list`, after the title's picture is in `back` (in
/// `state`, which follows the barriers recorded), what the loading
/// screen's wait shows in its place: the kept picture and the progress,
/// or, in the hand-off, the kept picture fading out over the title's.
/// Returns whether `back` was changed, and what the caller lets go once
/// the list has run.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    state: &mut D3D12_RESOURCE_STATES,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    frame: u64,
) -> (bool, Vec<ID3D12Resource>) {
    let holding = HOLDING.load(Ordering::Acquire);
    if !holding && !KEEPING.load(Ordering::Acquire) {
        return (false, Vec::new());
    }
    let (began, ended) = *TIMES.lock().unwrap_or_else(|e| e.into_inner());
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let mut after = Vec::new();
    let output = (width, height, format.0);
    let let_go = |kept: &mut Option<Kept>, after: &mut Vec<ID3D12Resource>| {
        if let Some(k) = kept.take() {
            after.push(k.picture);
            after.extend(k.progress.map(|p| p.1));
        }
        KEEPING.store(false, Ordering::Release);
    };
    if kept.as_ref().is_some_and(|k| k.output != output) {
        tracing::info!(frame, "loading screen: the window's picture changed size or format, the kept one is let go");
        let_go(&mut *kept, &mut after);
    }
    if holding {
        if let Some(k) = kept.as_mut() {
            go(list, back, state, D3D12_RESOURCE_STATE_COPY_DEST);
            // SAFETY: an open list; both of the same size and format, the
            // kept one readable.
            unsafe { list.CopyResource(back, &k.picture) };
            k.shown += 1;
        } else {
            // The first present of the wait: its picture is the one kept.
            let Some(picture) = texture(host, width, height, format, D3D12_RESOURCE_STATE_COPY_DEST) else {
                return (false, after);
            };
            go(list, back, state, D3D12_RESOURCE_STATE_COPY_SOURCE);
            // SAFETY: an open list; both of the same size and format.
            unsafe {
                list.CopyResource(&picture, back);
                list.ResourceBarrier(&[transition(&picture, D3D12_RESOURCE_STATE_COPY_DEST, READ)]);
            }
            tracing::info!(
                frame,
                width,
                height,
                format = format.0,
                "loading screen: the picture of the wait's first present is kept and shown until the wait ends"
            );
            *kept = Some(Kept { output, picture, frame, shown: 0, progress: None });
            KEEPING.store(true, Ordering::Release);
        }
        let into = began.map_or(Duration::ZERO, |b| b.elapsed());
        let shown = (into.saturating_sub(INDICATOR_FROM).as_secs_f32() / INDICATOR_IN.as_secs_f32()).min(1.0);
        if shown > 0.0 {
            let pulse = 1.0 - PULSE_DEPTH * 0.5 * (1.0 - (into.as_secs_f32() / PULSE * std::f32::consts::TAU).cos());
            if let Some(k) = kept.as_mut() {
                progress(host, list, back, state, format, width, height, k, shown * pulse, &mut after);
            }
        }
        return (true, after);
    }
    // The hand-off.
    let Some(k) = kept.as_mut() else {
        KEEPING.store(false, Ordering::Release);
        return (false, after);
    };
    let since = ended.map_or(HAND_OFF, |e| e.elapsed());
    if since >= HAND_OFF {
        tracing::info!(
            frame,
            kept_at_frame = k.frame,
            shown = k.shown,
            "loading screen: the kept picture has faded out, the title's slideshow shows again"
        );
        let_go(&mut *kept, &mut after);
        return (false, after);
    }
    let left = 1.0 - since.as_secs_f32() / HAND_OFF.as_secs_f32();
    // Eased: slow at either end.
    let opacity = left * left * (3.0 - 2.0 * left);
    go(list, back, state, D3D12_RESOURCE_STATE_RENDER_TARGET);
    let fade = crate::planes::Fade { blend: true, opacity, opaque: true };
    let drawn = crate::planes::record_in(host, list, back, [0, 0, width, height], format, &k.picture, format, fade);
    // The progress fades with it, if the wait was long enough to show it.
    if k.progress.is_some() {
        progress(host, list, back, state, format, width, height, k, opacity, &mut after);
    }
    (drawn, after)
}

/// Draws the progress at the bottom right of `back` at `opacity`, made
/// again if the share changed; what it no longer needs goes into `after`.
#[allow(clippy::too_many_arguments)]
fn progress(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    state: &mut D3D12_RESOURCE_STATES,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    k: &mut Kept,
    opacity: f32,
    after: &mut Vec<ID3D12Resource>,
) {
    let share = crate::pipeline::made_share();
    let percent = (share * 100.0).floor() as u32;
    if k.progress.as_ref().is_none_or(|p| p.0 != percent) {
        // One of the font's pixels to each 1080 rows of the picture.
        let s = (height / 1080).max(1);
        let picture = crate::overlay::indicator(&format!("Preparing shaders {percent}%"), share, s);
        // The colours are display values: as they are into an eight- or
        // ten-bit back buffer, made linear by the view for a float one.
        let viewed =
            if format == DXGI_FORMAT_R16G16B16A16_FLOAT { DXGI_FORMAT_R8G8B8A8_UNORM_SRGB } else { DXGI_FORMAT_R8G8B8A8_UNORM };
        let Some(made) = upload(host, list, &picture, viewed, after) else { return };
        if let Some(old) = k.progress.replace((percent, made, picture.width, picture.height, viewed)) {
            after.push(old.1);
        }
    }
    let Some((_, texture, w, h, viewed)) = k.progress.as_ref() else { return };
    // In from the bottom right corner by as much as the ring is wide.
    let inset = 20 * (height / 1080).max(1);
    if w + inset > width || h + inset > height {
        return;
    }
    go(list, back, state, D3D12_RESOURCE_STATE_RENDER_TARGET);
    let at = [width - inset - w, height - inset - h, *w, *h];
    let fade = crate::planes::Fade { blend: true, opacity, opaque: false };
    crate::planes::record_in(host, list, back, at, format, texture, *viewed, fade);
}

/// A texture of `picture` in `PIXEL_SHADER_RESOURCE`, its copy from an
/// upload buffer recorded into `list` (the buffer goes into `after`).
fn upload(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    picture: &crate::overlay::Clear,
    format: DXGI_FORMAT,
    after: &mut Vec<ID3D12Resource>,
) -> Option<ID3D12Resource> {
    let pitch = (u64::from(picture.width) * 4).next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT));
    let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, pitch * u64::from(picture.height))?;
    let texture = texture(host, picture.width, picture.height, format, D3D12_RESOURCE_STATE_COPY_DEST)?;
    for (y, row) in picture.pixels.chunks_exact(picture.width as usize).enumerate() {
        // SAFETY: the mapped buffer holds `pitch` bytes for each of the
        // picture's rows, and a row is no longer than the pitch.
        unsafe { std::ptr::copy_nonoverlapping(row.as_ptr().cast::<u8>(), data.add(y * pitch as usize), row.len() * 4) };
    }
    let from = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(&buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: picture.width,
                    Height: picture.height,
                    Depth: 1,
                    RowPitch: pitch as u32,
                },
            },
        },
    };
    let to = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(&texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    // SAFETY: an open list; the buffer holds the footprint and lives until
    // the list has run (`after`); the texture is a copy destination.
    unsafe {
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        list.ResourceBarrier(&[transition(
            &texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        )]);
    }
    after.push(buffer);
    Some(texture)
}
