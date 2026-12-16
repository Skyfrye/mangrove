//! `LARP_FG_VECTORS_CHECK=1`: the title's motion vectors against the camera
//! frame generation is given, in numbers, for one play's log.
//!
//! Frame generation is told that the title's motion vectors hold the
//! camera's motion (`crate::dlssfg`: Streamline's `cameraMotionIncluded`,
//! their scale, and the transform from this frame's clip space to the last
//! one's, made of the camera read at the upscaler's dispatch). Three things
//! in that cannot be seen by reading code: whether every still surface has
//! the camera's motion in its vector, with which sign and scale, and whether
//! the camera read at the dispatch is the camera of the frame the dispatch
//! draws (one frame early or late, every generated picture of a turning
//! camera is off). A still surface's vector is fully known from its depth
//! and the two cameras, so the check compares.
//!
//! With the switch on, at most every ten seconds and only while the camera
//! moves, the frame's depth and motion vector copies are read back whole
//! (one copy each into a buffer of ours, on the list that hands the frame
//! to the generator), and once that list has run and the next frame's
//! camera is known, a grid of pixels is gone through: where the pixel has a
//! depth, the motion the camera gives a still point there ([`camera_motion`])
//! is set against the title's vector times the scale given with it. Most of
//! a picture stands still, so the median distance tells: it is said for the
//! cameras as given, for the cameras of one frame earlier and of one frame
//! later, and for the title's vector with either sign turned.
//!
//! Off by default: a read of two whole textures and a walk of some
//! thousand pixels on the presenting thread, every ten seconds.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_RANGE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATES, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Device, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::dlssfg::{M4, View};
use crate::host::transition;

/// Between two reads at least.
const EVERY: Duration = Duration::from_secs(10);
/// A pixel in this many, each way.
const STEP: usize = 16;
/// A camera that turned less than this (degrees) and moved less than this
/// (metres) in the frame decides nothing: such frames are not read.
const TURNED_DEGREES: f64 = 0.2;
const MOVED_METRES: f64 = 0.05;

/// Whether the check is on (`LARP_FG_VECTORS_CHECK=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_FG_VECTORS_CHECK").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "frame generation check (LARP_FG_VECTORS_CHECK=1): while the camera moves, every {} s at most, a \
                 frame's depth and motion vectors are read back and set against the camera given to the generator",
                EVERY.as_secs()
            );
        }
        on
    })
}

/// Where a still point stood in the frame before: seen now at `ndc` (x to
/// the right, y up, each from -1 to 1) with depth `depth`, taken to the
/// earlier frame's clip space by `to_before` (`View::clip_to_clip_of`; a row
/// vector times the matrix). The motion from here to there in parts of the
/// screen, x to the right and y down: what the motion vector of a surface
/// that does not move holds, times the scale given with the vectors. None
/// where the point is not in front of the earlier camera.
pub(crate) fn camera_motion(to_before: &M4, ndc: [f64; 2], depth: f64) -> Option<[f64; 2]> {
    let point = [ndc[0], ndc[1], depth, 1.0];
    let at = |j: usize| (0..4).map(|i| point[i] * to_before[i][j]).sum::<f64>();
    let w = at(3);
    if !(w.abs() > 1e-9) {
        return None;
    }
    let (x, y) = (at(0) / w, at(1) / w);
    (x.is_finite() && y.is_finite()).then(|| [(x - ndc[0]) / 2.0, (ndc[1] - y) / 2.0])
}

/// A pixel of the grid: where it is, its depth, and the title's vector
/// there times its scale, in parts of the screen.
#[derive(Clone, Copy)]
struct Sample {
    ndc: [f64; 2],
    depth: f64,
    title: [f64; 2],
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    Some(values[values.len() / 2])
}

/// The median distance, in pixels of a picture of `size`, between the
/// title's vectors (each part times `sign`) and the motion `to_before`
/// gives still points.
fn distance(samples: &[Sample], to_before: &M4, sign: [f64; 2], size: [f64; 2]) -> Option<f64> {
    median(
        samples
            .iter()
            .filter_map(|s| {
                let still = camera_motion(to_before, s.ndc, s.depth)?;
                Some(((s.title[0] * sign[0] - still[0]) * size[0]).hypot((s.title[1] * sign[1] - still[1]) * size[1]))
            })
            .collect(),
    )
}

/// A half float.
fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let fraction = f32::from(bits & 0x3ff);
    sign * match (bits >> 10) & 0x1f {
        0 => fraction * 2f32.powi(-24),
        31 if fraction == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        exponent => (1.0 + fraction / 1024.0) * 2f32.powi(i32::from(exponent) - 15),
    }
}

/// How a motion vector texture's format holds its first two parts: the
/// bytes of a texel and whether the parts are half floats (else floats).
/// R32G32B32A32, R16G16B16A16, R32G32 and R16G16 float.
fn vectors_layout(format: i32) -> Option<(usize, bool)> {
    match format {
        2 => Some((16, false)),
        10 => Some((8, true)),
        16 => Some((8, false)),
        34 => Some((4, true)),
        _ => None,
    }
}

/// Whether a depth texture's format has a 32-bit float as its first plane
/// (D32 and D32S8 and their typeless and read forms).
fn depth_is_float(format: i32) -> bool {
    matches!(format, 19 | 20 | 21 | 39 | 40 | 41)
}

/// What the generator is given of a frame, as far as the check reads it.
pub(crate) struct Frame<'a> {
    /// Our copies of the frame's depth and motion vectors, in `rest`.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub rest: D3D12_RESOURCE_STATES,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// The camera read at the frame's dispatch, if it is one.
    pub view: Option<View>,
    pub reset: bool,
}

/// A frame read back, until it is said.
struct Taken {
    buffer: ID3D12Resource,
    size: u64,
    depth: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    vectors: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    vectors_layout: (usize, bool),
    serial: u64,
    /// Our fence and its value behind the list the copies are on.
    behind: Option<(ID3D12Fence, u64)>,
    render: [u32; 2],
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    at: Instant,
}

struct State {
    serial: u64,
    /// The cameras of the last frames given, by their number.
    views: VecDeque<(u64, Option<View>)>,
    taken: Option<Taken>,
    /// A buffer of ours from an earlier read, and its size.
    buffer: Option<(ID3D12Resource, u64)>,
    last: Option<Instant>,
}

// SAFETY: host objects that are free-threaded, used by whoever holds the lock.
unsafe impl Send for State {}

static STATE: Mutex<State> = Mutex::new(State { serial: 0, views: VecDeque::new(), taken: None, buffer: None, last: None });

/// Formats the check cannot read: said once, and no read is tried again.
static CANNOT: AtomicBool = AtomicBool::new(false);

fn view_of(views: &VecDeque<(u64, Option<View>)>, serial: u64) -> Option<View> {
    views.iter().find(|(s, _)| *s == serial).and_then(|(_, v)| *v)
}

/// The angle between two cameras' directions (degrees) and the way between
/// their places (metres).
fn turned(now: &View, before: &View) -> (f64, f64) {
    let dot: f64 = (0..3).map(|i| now.to_world[2][i] * before.to_world[2][i]).sum();
    let moved = (0..3).map(|i| (now.to_world[3][i] - before.to_world[3][i]).powi(2)).sum::<f64>().sqrt();
    (dot.clamp(-1.0, 1.0).acos().to_degrees(), moved)
}

/// A frame is handed to the generator on `list` (open, ours): its camera is
/// kept, a frame read earlier is said if its copies have run, and if it is
/// time and the camera moved this frame's depth and vectors are copied to a
/// buffer of ours for a later call to say. Nothing with the switch off.
pub(crate) fn frame(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, frame: &Frame) {
    if !on() || CANNOT.load(Relaxed) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.serial += 1;
    let serial = state.serial;
    state.views.push_back((serial, frame.view));
    while state.views.len() > 8 {
        state.views.pop_front();
    }
    // A frame read earlier: said once its copies have run and the frame
    // after it is here (this one at the earliest); dropped if its list did
    // not run.
    let waiting = state.taken.as_ref().map(|taken| {
        // SAFETY: our fence.
        let ran = taken.behind.as_ref().is_some_and(|(fence, value)| unsafe { fence.GetCompletedValue() } >= *value);
        (ran && serial > taken.serial, taken.at.elapsed() > Duration::from_secs(5))
    });
    if let Some((ready, stale)) = waiting {
        if ready {
            if let Some(taken) = state.taken.take() {
                say(&taken, &state.views);
                state.buffer = Some((taken.buffer, taken.size));
            }
        } else if stale {
            state.taken = None;
        }
        return;
    }
    if frame.reset || state.last.is_some_and(|t| t.elapsed() < EVERY) {
        return;
    }
    let (Some(now), Some(before)) = (frame.view, view_of(&state.views, serial - 1)) else { return };
    let (degrees, metres) = turned(&now, &before);
    if degrees < TURNED_DEGREES && metres < MOVED_METRES {
        return;
    }
    // SAFETY: live textures of ours.
    let (depth_desc, vectors_desc) = unsafe { (frame.depth.GetDesc(), frame.vectors.GetDesc()) };
    let Some(vectors_layout) = vectors_layout(vectors_desc.Format.0).filter(|_| depth_is_float(depth_desc.Format.0)) else {
        CANNOT.store(true, Relaxed);
        tracing::warn!(
            depth_format = depth_desc.Format.0,
            vectors_format = vectors_desc.Format.0,
            "frame generation check: the depth or the motion vectors have a format the check does not read; nothing \
             is checked in this run"
        );
        return;
    };
    let (mut depth, mut vectors) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default());
    let (mut depth_row, mut depth_bytes, mut vectors_bytes) = (0u64, 0u64, 0u64);
    // SAFETY: descriptions of live textures; outputs for one subresource each.
    unsafe {
        device.GetCopyableFootprints(&depth_desc, 0, 1, 0, Some(&mut depth), None, Some(&mut depth_row), Some(&mut depth_bytes));
        let after = (depth_bytes + 511) & !511;
        device.GetCopyableFootprints(&vectors_desc, 0, 1, after, Some(&mut vectors), None, None, Some(&mut vectors_bytes));
    }
    let size = vectors.Offset + vectors_bytes;
    if depth_bytes == 0 || vectors_bytes == 0 || depth_row != depth_desc.Width * 4 {
        CANNOT.store(true, Relaxed);
        tracing::warn!(depth_row, width = depth_desc.Width, "frame generation check: the depth's first plane is not four bytes a pixel; nothing is checked in this run");
        return;
    }
    let buffer = match state.buffer.take().filter(|(_, has)| *has >= size) {
        Some((buffer, _)) => buffer,
        None => {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a buffer.
            let result = unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut made) };
            let Some(buffer) = made.filter(|_| result.is_ok()) else {
                CANNOT.store(true, Relaxed);
                tracing::warn!(size, "frame generation check: no buffer to read into; nothing is checked in this run");
                return;
            };
            crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
            buffer
        }
    };
    // SAFETY: an open list of ours; our two textures in `rest`, left in it;
    // a buffer of ours that holds both footprints.
    unsafe {
        list.ResourceBarrier(&[
            transition(frame.depth, frame.rest, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(frame.vectors, frame.rest, D3D12_RESOURCE_STATE_COPY_SOURCE),
        ]);
        for (texture, footprint) in [(frame.depth, depth), (frame.vectors, vectors)] {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        }
        list.ResourceBarrier(&[
            transition(frame.depth, D3D12_RESOURCE_STATE_COPY_SOURCE, frame.rest),
            transition(frame.vectors, D3D12_RESOURCE_STATE_COPY_SOURCE, frame.rest),
        ]);
    }
    state.last = Some(Instant::now());
    state.taken = Some(Taken {
        buffer,
        size,
        depth,
        vectors,
        vectors_layout,
        serial,
        behind: None,
        render: frame.render,
        vectors_size: frame.vectors_size,
        vectors_scale: frame.vectors_scale,
        at: Instant::now(),
    });
}

/// The list [`frame`] was called with has been sent to the card: `fence`
/// reaches `value` when it has run.
pub(crate) fn ran(fence: &ID3D12Fence, value: u64) {
    if !on() {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(taken) = state.taken.as_mut().filter(|t| t.behind.is_none()) {
        taken.behind = Some((fence.clone(), value));
    }
}

/// Reads the grid out of a frame read back and says the distances.
fn say(taken: &Taken, views: &VecDeque<(u64, Option<View>)>) {
    let (Some(now), Some(before)) = (view_of(views, taken.serial), view_of(views, taken.serial - 1)) else { return };
    let [width, height] = taken.render.map(|v| v as usize);
    let [vectors_width, vectors_height] = taken.vectors_size.map(|v| v as usize);
    let (d, v) = (taken.depth.Footprint, taken.vectors.Footprint);
    let (texel, halves) = taken.vectors_layout;
    if width == 0 || height == 0 || width > d.Width as usize || height > d.Height as usize || vectors_width > v.Width as usize || vectors_height > v.Height as usize {
        return;
    }
    let scale = taken.vectors_scale.map(|s| if s == 0.0 { 1.0 } else { f64::from(s) });
    let mut samples = Vec::new();
    let mut without_depth = 0u32;
    let mut data = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: taken.size as usize };
    // SAFETY: a read-back buffer of ours whose copies have run (our fence
    // passed their list); every read is inside a footprint's rows.
    unsafe {
        if taken.buffer.Map(0, Some(&range), Some(&mut data)).is_err() || data.is_null() {
            return;
        }
        let bytes = data.cast::<u8>().cast_const();
        for y in (STEP / 2..height).step_by(STEP) {
            for x in (STEP / 2..width).step_by(STEP) {
                let depth = bytes.add(taken.depth.Offset as usize + y * d.RowPitch as usize + x * 4).cast::<f32>().read_unaligned();
                if !(depth > 0.0 && depth < 1.0) {
                    without_depth += 1;
                    continue;
                }
                let (vx, vy) = (x * vectors_width / width, y * vectors_height / height);
                let at = bytes.add(taken.vectors.Offset as usize + vy * v.RowPitch as usize + vx * texel);
                let vector = if halves {
                    [half(at.cast::<u16>().read_unaligned()), half(at.add(2).cast::<u16>().read_unaligned())]
                } else {
                    [at.cast::<f32>().read_unaligned(), at.add(4).cast::<f32>().read_unaligned()]
                };
                if !vector.iter().all(|p| p.is_finite()) {
                    continue;
                }
                samples.push(Sample {
                    ndc: [2.0 * (x as f64 + 0.5) / width as f64 - 1.0, 1.0 - 2.0 * (y as f64 + 0.5) / height as f64],
                    depth: f64::from(depth),
                    title: [
                        f64::from(vector[0]) * scale[0] / vectors_width.max(1) as f64,
                        f64::from(vector[1]) * scale[1] / vectors_height.max(1) as f64,
                    ],
                });
            }
        }
        taken.buffer.Unmap(0, None);
    }
    let size = [width as f64, height as f64];
    let as_given = now.clip_to_clip_of(&before);
    let px = |v: Option<f64>| v.map_or_else(|| "none".to_owned(), |v| format!("{v:.2}"));
    let earlier = view_of(views, taken.serial.wrapping_sub(2)).map(|older| before.clip_to_clip_of(&older));
    let later = view_of(views, taken.serial + 1).map(|newer| newer.clip_to_clip_of(&now));
    let (degrees, metres) = turned(&now, &before);
    tracing::info!(
        pixels = samples.len(),
        without_depth,
        camera_turned_degrees = format_args!("{degrees:.3}"),
        camera_moved_m = format_args!("{metres:.3}"),
        title_px = %px(median(samples.iter().map(|s| (s.title[0] * size[0]).hypot(s.title[1] * size[1])).collect())),
        camera_px = %px(median(
            samples
                .iter()
                .filter_map(|s| camera_motion(&as_given, s.ndc, s.depth))
                .map(|m| (m[0] * size[0]).hypot(m[1] * size[1]))
                .collect()
        )),
        as_given_px = %px(distance(&samples, &as_given, [1.0, 1.0], size)),
        cameras_one_frame_earlier_px = %px(earlier.and_then(|m| distance(&samples, &m, [1.0, 1.0], size))),
        cameras_one_frame_later_px = %px(later.and_then(|m| distance(&samples, &m, [1.0, 1.0], size))),
        x_turned_px = %px(distance(&samples, &as_given, [-1.0, 1.0], size)),
        y_turned_px = %px(distance(&samples, &as_given, [1.0, -1.0], size)),
        both_turned_px = %px(distance(&samples, &as_given, [-1.0, -1.0], size)),
        "frame generation check (LARP_FG_VECTORS_CHECK=1): the title's motion vectors against the motion the camera \
         given to the generator makes of still surfaces, as median lengths and median distances in render pixels \
         over a grid. as_given far below camera_px and below the others: the vectors hold the camera's motion with \
         the sign and scale given, and the camera is the frame's. title_px near 0 with camera_px not: still surfaces \
         have no camera motion in their vectors. cameras_one_frame_earlier or _later the smallest: the camera read \
         at the dispatch is a frame late or early. One of the turned the smallest: a sign"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_are_read() {
        assert_eq!(half(0x3c00), 1.0);
        assert_eq!(half(0xc000), -2.0);
        assert_eq!(half(0x3800), 0.5);
        assert_eq!(half(0), 0.0);
        assert_eq!(half(0x0001), 2f32.powi(-24));
        assert!(half(0x7c00).is_infinite());
        assert!(half(0x7e00).is_nan());
    }

    #[test]
    fn the_median_is_the_middle_one() {
        assert_eq!(median(vec![]), None);
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
    }

    #[test]
    fn formats_the_check_reads() {
        assert_eq!(vectors_layout(34), Some((4, true)));
        assert_eq!(vectors_layout(16), Some((8, false)));
        assert_eq!(vectors_layout(28), None);
        assert!(depth_is_float(40) && depth_is_float(20) && !depth_is_float(45));
    }
}
