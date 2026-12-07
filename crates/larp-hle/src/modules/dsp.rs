//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono convolutions of 1024-frame blocks are computed on the CPU ([`conv`]):
//! the only streams the title activates (one wet-only convolution on each
//! channel of its two reverb submixes; four 256-frame mixer blocks make one
//! command, gains 1 and 1, input and output apart). The impulse response is
//! the title's wave asset as stored, in the coprocessor's own layout:
//! 2048-float partitions of interleaved complex bins (a last partition
//! starting with the word 0xFFFFACE1 is a marker, not response), convolved
//! with a ring of the input blocks' spectra. The title's code computes no
//! transform, so the layout is read off the assets, not off the code: each
//! partition is the unnormalised transform of 2048 samples of the response,
//! half of them shared with the next partition, and the inverse transform is
//! scaled by 1/2048 to give the convolution at the response's own level
//! ([`conv::UNIT_SCALE`]; `LARP_DSP_UNIT_SCALE=0`: twice that, as before).
// shortcut: the reduction table a marker partition may hold (later
// partitions' bins past a cut-off left out, to save the coprocessor's time)
// is not read: every bin is computed.
// shortcut: stereo and 512-frame convolutions, and the other block
// transforms, are not computed (the title activates none); their outputs
// are zeros. A command is computed where it is submitted, on the title's
// mixer thread.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

/// Whether mono convolutions are computed: on unless `LARP_DSP_CONVOLVE=0`,
/// which leaves their outputs silent, as before the layer computed them (the
/// title's reverb goes quiet, and with it the speakers in the world: TVs,
/// phone calls). Against crackling sound; from larp-amd e49298a3, an idea of
/// the Gimzzy build.
fn convolve_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_DSP_CONVOLVE").is_ok_and(|v| v.trim() == "0");
        tracing::info!(on, gain = dsp_gain(), "audio DSP: convolutions computed (LARP_DSP_CONVOLVE=0: silent; LARP_DSP_GAIN scales them)");
        on
    })
}

/// What computed convolutions are scaled by on top of the title's own gains
/// ([`gain_of`] of `LARP_DSP_GAIN`): below 1 for a reverb, TV or phone call
/// that is too loud. From larp-amd e49298a3, an idea of the Gimzzy build.
fn dsp_gain() -> f32 {
    static GAIN: OnceLock<f32> = OnceLock::new();
    *GAIN.get_or_init(|| gain_of(std::env::var("LARP_DSP_GAIN").ok().as_deref()))
}

/// What a convolution's inverse transform is scaled by
/// ([`conv::UNIT_SCALE`]): `1/N`, the inverse of the forward transform the
/// response's partitions were made with, unless `LARP_DSP_UNIT_SCALE=0`,
/// which keeps `2/N` as before ([`conv::DOUBLE_SCALE`]: every convolution,
/// the reverb, TVs and phone calls among them, came out 6 dB over the
/// title's level and could clip in its mix).
fn inverse_scale() -> f32 {
    static SCALE: OnceLock<f32> = OnceLock::new();
    *SCALE.get_or_init(|| {
        let unit = !std::env::var("LARP_DSP_UNIT_SCALE").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            unit,
            "audio DSP: convolutions at the response's own level (LARP_DSP_UNIT_SCALE=0: twice it, as before)"
        );
        if unit { conv::UNIT_SCALE } else { conv::DOUBLE_SCALE }
    })
}

/// `LARP_DSP_GAIN`'s value: a number from 0 to 4 (clamped); 1 when unset or
/// not a finite number.
fn gain_of(value: Option<&str>) -> f32 {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|g| g.is_finite())
        .map_or(1.0, |g| g.clamp(0.0, 4.0))
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<Status>,
    /// A mono convolution of 1024-frame blocks, computed here ([`conv`]);
    /// `None` for every other stream, whose output is silence.
    conv: Option<conv::Convolver>,
}

/// CPU convolution of mono 1024-frame blocks with a partitioned
/// frequency-domain impulse response.
pub mod conv {
    use std::sync::OnceLock;

    /// Frames in one block.
    pub const BLOCK: usize = 1024;
    /// The transform's size, and the floats in one impulse response
    /// partition (bins 0..1024, interleaved re/im).
    const N: usize = 2 * BLOCK;
    /// The first word of a trailing partition that is not response.
    const MARKER: u32 = 0xFFFF_ACE1;

    type C = (f32, f32);

    struct Fft {
        /// `(cos, sin)` of 2πk/N for k in 0..N/2.
        twiddles: Vec<C>,
        reversed: Vec<u32>,
    }

    fn fft() -> &'static Fft {
        static FFT: OnceLock<Fft> = OnceLock::new();
        FFT.get_or_init(|| {
            let bits = N.trailing_zeros();
            Fft {
                twiddles: (0..N / 2)
                    .map(|k| {
                        let a = 2.0 * std::f64::consts::PI * k as f64 / N as f64;
                        (a.cos() as f32, a.sin() as f32)
                    })
                    .collect(),
                reversed: (0..N as u32).map(|i| i.reverse_bits() >> (32 - bits)).collect(),
            }
        })
    }

    impl Fft {
        /// In place, unnormalized: forward with e^(-2πi kn/N), inverse
        /// with e^(+2πi kn/N).
        fn run(&self, buf: &mut [C], inverse: bool) {
            for i in 0..N {
                let j = self.reversed[i] as usize;
                if i < j {
                    buf.swap(i, j);
                }
            }
            let mut len = 2;
            while len <= N {
                let half = len / 2;
                let step = N / len;
                for start in (0..N).step_by(len) {
                    for j in 0..half {
                        let (c, s) = self.twiddles[j * step];
                        let (wr, wi) = if inverse { (c, s) } else { (c, -s) };
                        let (br, bi) = buf[start + j + half];
                        let t = (br * wr - bi * wi, br * wi + bi * wr);
                        let a = buf[start + j];
                        buf[start + j] = (a.0 + t.0, a.1 + t.1);
                        buf[start + j + half] = (a.0 - t.0, a.1 - t.1);
                    }
                }
                len *= 2;
            }
        }
    }

    /// What the inverse transform of a block's summed products is scaled
    /// by. The products are filled out to all `N` bins (the upper half the
    /// conjugates of the lower) before the unnormalised inverse transform,
    /// which then gives `N` times the circular convolution of the input
    /// block, `BLOCK` samples and as many zeros, with the partition's
    /// `N`-sample window of the response. (Partition `k` is the unnormalised
    /// forward transform of samples `BLOCK * (k - 1)` to `BLOCK * (k + 1)` of
    /// the response, those before 0 zero, so the transform's last `BLOCK`
    /// samples summed over the partitions are the convolution's newest
    /// `BLOCK`: see the tests.) `1/N` undoes that factor exactly.
    pub const UNIT_SCALE: f32 = 1.0 / N as f32;
    /// The scale used before, `2/N`: every convolution came out at twice its
    /// level, 6 dB over (`LARP_DSP_UNIT_SCALE=0`).
    pub const DOUBLE_SCALE: f32 = 2.0 / N as f32;

    pub struct Convolver {
        /// The response's partitions, `N` floats each.
        ir: Vec<f32>,
        /// The last `partitions` input spectra (bins 0..1024, interleaved),
        /// the newest at `pos`.
        ring: Vec<f32>,
        pos: usize,
        partitions: usize,
        work: Vec<C>,
        acc: Vec<C>,
        /// [`UNIT_SCALE`], or [`DOUBLE_SCALE`] as before.
        scale: f32,
    }

    impl Convolver {
        /// From the title's impulse response, its outputs scaled by
        /// `scale` ([`UNIT_SCALE`]); `None` if it holds no whole partition
        /// of response.
        pub fn new(ir: &[f32], scale: f32) -> Option<Self> {
            let mut partitions = ir.len() / N;
            if partitions > 0 && ir[(partitions - 1) * N].to_bits() == MARKER {
                partitions -= 1;
            }
            (partitions > 0).then(|| Self {
                ir: ir[..partitions * N].to_vec(),
                ring: vec![0.0; partitions * N],
                pos: 0,
                partitions,
                work: vec![(0.0, 0.0); N],
                acc: vec![(0.0, 0.0); BLOCK],
                scale,
            })
        }

        /// One block: `output` is the convolution's newest 1024 samples,
        /// scaled by the gain ramping from `gains[0]` to `gains[1]`.
        pub fn process(&mut self, input: &[f32; BLOCK], gains: [f32; 2], output: &mut [f32]) {
            let fft = fft();
            let work = &mut self.work;
            for (w, &x) in work[..BLOCK].iter_mut().zip(input) {
                *w = (x, 0.0);
            }
            work[BLOCK..].fill((0.0, 0.0));
            fft.run(work, false);
            let slot = &mut self.ring[self.pos * N..][..N];
            for (b, &(re, im)) in work[..BLOCK].iter().enumerate() {
                slot[2 * b] = re;
                slot[2 * b + 1] = im;
            }

            self.acc.fill((0.0, 0.0));
            for k in 0..self.partitions {
                let t = (self.pos + self.partitions - k) % self.partitions;
                let x = &self.ring[t * N..][..N];
                let h = &self.ir[k * N..][..N];
                for (b, acc) in self.acc.iter_mut().enumerate() {
                    let (xr, xi) = (x[2 * b], x[2 * b + 1]);
                    let (hr, hi) = (h[2 * b], h[2 * b + 1]);
                    acc.0 += xr * hr - xi * hi;
                    acc.1 += xr * hi + xi * hr;
                }
            }

            work[..BLOCK].copy_from_slice(&self.acc);
            work[BLOCK] = (0.0, 0.0);
            for b in 1..BLOCK {
                let (re, im) = self.acc[b];
                work[N - b] = (re, -im);
            }
            fft.run(work, true);

            let scale = self.scale;
            let [g0, g1] = gains;
            for (i, out) in output[..BLOCK].iter_mut().enumerate() {
                let g = g0 + (g1 - g0) * i as f32 / BLOCK as f32;
                *out = work[BLOCK + i].0 * scale * g;
            }
            self.pos = (self.pos + 1) % self.partitions;
        }
    }
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let conv = if kind == CONVOLUTION && channels == 1 && frames == conv::BLOCK as u32 {
        let (ir, ir_floats) = (desc.ir, desc.ir_floats);
        // SAFETY: the title's impulse response, `ir_floats` floats, read
        // (copied) here at activation as the hardware takes it.
        let ir = (!ir.is_null() && ir_floats != 0)
            .then(|| unsafe { std::slice::from_raw_parts(ir, ir_floats as usize) });
        ir.and_then(|ir| conv::Convolver::new(ir, inverse_scale()))
    } else {
        None
    };
    let new = Box::new(Stream {
        dsp,
        conv,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        }),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&*new.status);
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Completes the command at once: a mono 1024-frame convolution's output is
/// computed ([`conv`], scaled by [`dsp_gain`]; silence with
/// `LARP_DSP_CONVOLVE=0`); any other stream's is silence.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (stream, command) = unsafe { (&mut *stream, &*command) };
    if !command.output.is_null() {
        if let (Some(c), false, true) =
            (stream.conv.as_mut(), command.input.is_null(), convolve_on())
        {
            // SAFETY: the title's input and output buffers each hold one
            // block of the stream (1024 mono frames) and are apart.
            let (input, output) = unsafe {
                (
                    &*command.input.cast::<[f32; conv::BLOCK]>(),
                    std::slice::from_raw_parts_mut(command.output, conv::BLOCK),
                )
            };
            let gain = dsp_gain();
            c.process(input, command.gains.map(|g| g * gain), output);
        } else {
            let samples = (stream.frames * stream.channels) as usize;
            // SAFETY: the title's output buffer holds one block of the stream.
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    // The output is written before the status says the command completed.
    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
    let status = &mut *stream.status;
    let next = status.submitted.wrapping_add(1);
    // SAFETY: the status block is read by title code on other threads.
    unsafe {
        std::ptr::write_volatile(&mut status.submitted, next);
        std::ptr::write_volatile(&mut status.result, S_OK);
        std::ptr::write_volatile(&mut status.completed, next);
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gain_is_read_and_bounded() {
        assert_eq!(gain_of(None), 1.0);
        assert_eq!(gain_of(Some("0.5")), 0.5);
        assert_eq!(gain_of(Some(" 0.25 ")), 0.25);
        assert_eq!(gain_of(Some("0")), 0.0);
        assert_eq!(gain_of(Some("9")), 4.0);
        assert_eq!(gain_of(Some("-1")), 0.0);
        assert_eq!(gain_of(Some("loud")), 1.0);
        assert_eq!(gain_of(Some("NaN")), 1.0);
        assert_eq!(gain_of(Some("inf")), 1.0);
    }

    const B: usize = conv::BLOCK;

    /// A response in the coprocessor's layout, made here with a plain DFT:
    /// partition `k` is the forward transform (unnormalised, bins 0 to
    /// `B - 1` as interleaved pairs) of samples `B * (k - 1)` to
    /// `B * (k + 1)` of `h`, those outside it zero; `marker`: a last
    /// partition that is no response, as assets may have.
    fn partitioned(h: &[f64], marker: bool) -> Vec<f32> {
        let n = 2 * B;
        let partitions = h.len().div_ceil(B) + 1;
        let turns: Vec<(f64, f64)> = (0..n)
            .map(|t| (-2.0 * std::f64::consts::PI * t as f64 / n as f64).sin_cos())
            .collect();
        let mut out = Vec::new();
        for k in 0..partitions {
            let window: Vec<f64> = (0..n)
                .map(|j| {
                    (B * k + j)
                        .checked_sub(B)
                        .and_then(|i| h.get(i))
                        .copied()
                        .unwrap_or(0.0)
                })
                .collect();
            for bin in 0..B {
                let (mut re, mut im) = (0.0, 0.0);
                for (j, &x) in window.iter().enumerate() {
                    let (sin, cos) = turns[bin * j % n];
                    re += x * cos;
                    im += x * sin;
                }
                out.extend([re as f32, im as f32]);
            }
        }
        if marker {
            let mut last = vec![0.0f32; n];
            last[0] = f32::from_bits(0xFFFF_ACE1);
            out.extend(last);
        }
        out
    }

    /// Some response: a decaying, sign-changing tail.
    fn response(len: usize) -> Vec<f64> {
        (0..len)
            .map(|i| (i as f64 * 0.37).sin() * (-(i as f64) / 700.0).exp() * 0.5)
            .collect()
    }

    /// The convolver's output for `input`, block by block, with gains 1.
    fn run(c: &mut conv::Convolver, input: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0; input.len()];
        for (i, o) in input.chunks_exact(B).zip(out.chunks_exact_mut(B)) {
            c.process(i.try_into().unwrap(), [1.0, 1.0], o);
        }
        out
    }

    /// An impulse in gives the response back, at its own level.
    #[test]
    fn an_impulse_gives_the_response() {
        let h = response(3 * B - 200);
        let ir = partitioned(&h, true);
        let mut c = conv::Convolver::new(&ir, conv::UNIT_SCALE).unwrap();
        let mut input = vec![0.0f32; 4 * B];
        input[0] = 1.0;
        let out = run(&mut c, &input);
        for (i, &y) in out.iter().enumerate() {
            let want = h.get(i).copied().unwrap_or(0.0);
            assert!(
                (f64::from(y) - want).abs() < 1e-4,
                "sample {i}: {y} for {want}"
            );
        }
        // As before: twice the response.
        let mut c = conv::Convolver::new(&ir, conv::DOUBLE_SCALE).unwrap();
        let out = run(&mut c, &input);
        assert!(
            (f64::from(out[1]) - 2.0 * h[1]).abs() < 1e-3,
            "{} for {}",
            out[1],
            2.0 * h[1]
        );
    }

    /// Any input gives its convolution with the response, across blocks.
    #[test]
    fn blocks_give_the_convolution() {
        let h = response(2 * B + 300);
        let ir = partitioned(&h, false);
        let mut c = conv::Convolver::new(&ir, conv::UNIT_SCALE).unwrap();
        let mut seed = 0x2545_f491_u32;
        let input: Vec<f32> = (0..5 * B)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed as f32 / u32::MAX as f32) - 0.5
            })
            .collect();
        let out = run(&mut c, &input);
        for n in (0..out.len())
            .step_by(97)
            .chain([B - 1, B, 2 * B - 1, 2 * B, 5 * B - 1])
        {
            let want: f64 = (0..=n)
                .filter_map(|m| h.get(n - m).map(|&hv| f64::from(input[m]) * hv))
                .sum();
            assert!(
                (f64::from(out[n]) - want).abs() < 1e-3,
                "sample {n}: {} for {want}",
                out[n]
            );
        }
    }
}
