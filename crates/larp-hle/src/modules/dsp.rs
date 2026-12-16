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
//! command, gains 1 and 1; the input may be the output buffer itself, which
//! `run` allows for). The impulse response is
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
// mixer thread, unless `LARP_AUDIO_ASYNC=1` (`super::apu::asynchronous`):
// then a convolution runs on the layer's own DSP threads and completes
// there, as on the coprocessor.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

mod fft;

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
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
    /// Written where a block completes, read by the title's threads.
    status: Box<UnsafeCell<Status>>,
    /// Which DSP thread runs the stream's blocks ([`workers`]).
    id: u32,
    /// Blocks run on the DSP threads (`LARP_AUDIO_ASYNC=1`, a convolution).
    asynchronous: bool,
    /// Blocks submitted and not yet run: a deactivation waits for them.
    in_flight: AtomicU32,
    /// A mono convolution of 1024-frame blocks, computed here ([`conv`]);
    /// `None` for every other stream, whose output is silence.
    conv: Mutex<Option<conv::Convolver>>,
    /// An input block's copy kept for the next block.
    spare: Mutex<Vec<Vec<f32>>>,
}

/// Blocks of one stream that may be in flight on the DSP threads; a block
/// submitted past that waits for room.
const MAX_IN_FLIGHT: u32 = 2;
/// Waits for room, said once.
static FULL: AtomicU64 = AtomicU64::new(0);

fn wait_for_room(s: &Stream) {
    let mut spins = 0u32;
    while s.in_flight.load(Ordering::Acquire) >= MAX_IN_FLIGHT {
        spins += 1;
        if spins < 64 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
    if spins > 0 && FULL.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!("audio DSP: a block waited for room, {MAX_IN_FLIGHT} of its stream's blocks still in flight (said once)");
    }
}

/// Waits until `count` is 0 (work of the decoder or DSP threads still
/// reads what is about to be freed); a wait past 5 s is said once.
pub(crate) fn wait_until_none(count: &AtomicU32, what: &str) {
    let since = std::time::Instant::now();
    let mut said = false;
    while count.load(Ordering::Acquire) != 0 {
        if !said && since.elapsed() > std::time::Duration::from_secs(5) {
            said = true;
            tracing::error!(what, left = count.load(Ordering::Relaxed), "audio: still waiting after 5 s for its threads' work");
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// One block, to run where it is submitted or on a DSP thread ([`run`]).
struct Job {
    stream: *const Stream,
    /// The input block's copy, on a DSP thread (the title's may be reused).
    input: Option<Vec<f32>>,
    title_input: *const f32,
    gains: [f32; 2],
    output: *mut f32,
    ticket: u32,
    /// When it was submitted (`LARP_AUDIO_TIMING=1`, `super::audiotime`).
    sent: Option<std::time::Instant>,
}

// SAFETY: the stream outlives its blocks (a deactivation waits for
// `in_flight`), and `output` is the title's buffer for this block.
unsafe impl Send for Job {}

/// The DSP threads, each with its own queue; a stream's blocks all go to
/// one, so they complete in their order.
fn workers() -> &'static [Mutex<Sender<Job>>] {
    static WORKERS: OnceLock<Vec<Mutex<Sender<Job>>>> = OnceLock::new();
    WORKERS.get_or_init(|| {
        let count = super::apu::threads_for(super::audiotime::logical(), 8, 2);
        (0..count)
            .filter_map(|i| {
                let (tx, rx) = channel::<Job>();
                let spawned = std::thread::Builder::new().name(format!("larp-dsp-{i}")).spawn(move || {
                    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
                    // SAFETY: this thread's own pseudo handle.
                    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                    while let Ok(job) = rx.recv() {
                        run(job);
                    }
                });
                match spawned {
                    Ok(_) => Some(Mutex::new(tx)),
                    Err(e) => {
                        tracing::warn!(error = %e, "audio DSP: a thread not started");
                        None
                    }
                }
            })
            .collect()
    })
}

/// CPU convolution of mono 1024-frame blocks with a partitioned
/// frequency-domain impulse response, accelerated with a 1024-point safe
/// scalar real-FFT over SoA spectra (larpcity/larp #1824).
pub mod conv {
    use super::fft::{
        CFFT_HALF, HALF_BINS, Spectrum, bit_reverse_swap, c2r_pack, fft_plan, fft1024,
        pack_zero_padded_input, r2c_unpack,
    };

    /// Frames in one block.
    pub const BLOCK: usize = 1024;
    /// The transform's size, and the floats in one impulse response
    /// partition (bins 0..1024, interleaved re/im).
    const N: usize = 2 * BLOCK;
    /// The first word of a trailing partition that is not response.
    const MARKER: u32 = 0xFFFF_ACE1;

    /// What the inverse transform of a block's summed products is scaled
    /// by (`1/N` undoes the unnormalized 2048-pt inverse transform factor).
    pub const UNIT_SCALE: f32 = 1.0 / N as f32;
    /// The scale used before, `2/N`: every convolution came out at twice its
    /// level, 6 dB over (`LARP_DSP_UNIT_SCALE=0`).
    pub const DOUBLE_SCALE: f32 = 2.0 / N as f32;

    #[inline(always)]
    fn ring_slot(head: usize, len: usize, delay: usize) -> usize {
        if head >= delay {
            head - delay
        } else {
            head + len - delay
        }
    }

    pub struct Convolver {
        /// The response's partitions in SoA layout (`HALF_BINS` bins each).
        ir: Vec<Spectrum>,
        /// The last `partitions` input spectra in SoA layout, newest at `pos`.
        ring: Vec<Spectrum>,
        pos: usize,
        partitions: usize,
        work: Box<Spectrum>,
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
            if partitions == 0 {
                return None;
            }
            let mut ir_parts = Vec::with_capacity(partitions);
            for p in 0..partitions {
                let part = &ir[p * N..(p + 1) * N];
                let mut spec = Spectrum::ZERO;
                for b in 0..HALF_BINS {
                    spec.re[b] = part[2 * b];
                    spec.im[b] = part[2 * b + 1];
                }
                ir_parts.push(spec);
            }
            Some(Self {
                ir: ir_parts,
                ring: vec![Spectrum::ZERO; partitions],
                pos: 0,
                partitions,
                work: Box::new(Spectrum::ZERO),
                scale,
            })
        }

        /// One block: `output` is the convolution's newest 1024 samples,
        /// scaled by the gain ramping from `gains[0]` to `gains[1]`.
        pub fn process(&mut self, input: &[f32; BLOCK], gains: [f32; 2], output: &mut [f32]) {
            // A sample that is not finite (NaN, an infinity) is silence:
            // once in the ring of spectra it would turn every output sample
            // to NaN for as many blocks as the response has partitions, and
            // the title's mix carries the NaN on.
            let mut clean = [0.0f32; BLOCK];
            for (c, &s) in clean.iter_mut().zip(input) {
                *c = if s.is_finite() { s } else { 0.0 };
            }
            let plan = fft_plan();
            pack_zero_padded_input(&clean, &mut self.work, plan);
            fft1024::<false, true>(&mut self.work, plan);
            r2c_unpack(&self.work, &mut self.ring[self.pos], plan);

            let n = self.partitions;
            let head = self.pos;
            {
                let x0 = &self.ring[head];
                let h0 = &self.ir[0];
                for b in 0..HALF_BINS {
                    self.work.re[b] = x0.re[b] * h0.re[b] - x0.im[b] * h0.im[b];
                    self.work.im[b] = x0.re[b] * h0.im[b] + x0.im[b] * h0.re[b];
                }
            }
            for k in 1..n {
                let x = &self.ring[ring_slot(head, n, k)];
                let h = &self.ir[k];
                for b in 0..HALF_BINS {
                    self.work.re[b] += x.re[b] * h.re[b] - x.im[b] * h.im[b];
                    self.work.im[b] += x.re[b] * h.im[b] + x.im[b] * h.re[b];
                }
            }
            self.pos = if head + 1 == n { 0 } else { head + 1 };

            c2r_pack(&mut self.work, plan);
            bit_reverse_swap(&mut self.work, plan);
            fft1024::<true, false>(&mut self.work, plan);

            let scale = self.scale;
            let [g0, g1] = gains;
            let step = (g1 - g0) / BLOCK as f32;
            let out = &mut output[..BLOCK];
            for j in 0..CFFT_HALF {
                let i0 = 2 * j;
                let i1 = i0 + 1;
                let gain0 = g0 + step * i0 as f32;
                let gain1 = g0 + step * i1 as f32;
                out[i0] = self.work.re[CFFT_HALF + j] * scale * gain0;
                out[i1] = self.work.im[CFFT_HALF + j] * scale * gain1;
            }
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
    // A stream deactivated after this reads the connection's count: the
    // connection is kept (a few bytes) rather than freed under it.
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected once.
    let active = *unsafe { &*dsp }.active.lock().unwrap_or_else(|e| e.into_inner());
    if active != 0 {
        tracing::warn!(active, "audio DSP: disconnected with streams still active; the connection is kept for them");
        return S_OK;
    }
    // SAFETY: as above, and no stream is left.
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
    static IDS: AtomicU32 = AtomicU32::new(0);
    let asynchronous = conv.is_some() && super::apu::asynchronous() && !workers().is_empty();
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(UnsafeCell::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        })),
        id: IDS.fetch_add(1, Ordering::Relaxed),
        asynchronous,
        in_flight: AtomicU32::new(0),
        conv: Mutex::new(conv),
        spare: Mutex::new(Vec::new()),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(new.status.get().cast_const());
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // Blocks still on the DSP threads read the stream.
    // SAFETY: made by `XDspActivate`, not yet deactivated.
    wait_until_none(unsafe { &(*stream).in_flight }, "audio DSP: deactivate");
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Completes the command at once: a mono 1024-frame convolution's output is
/// computed ([`conv`], scaled by [`dsp_gain`]; silence with
/// `LARP_DSP_CONVOLVE=0`); any other stream's is silence. With
/// `LARP_AUDIO_ASYNC=1` a convolution's block is copied and computed on a
/// DSP thread, which completes it there ([`run`]).
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (s, command) = unsafe { (&*stream, &*command) };
    let status = s.status.get();
    // SAFETY: only the submitting thread writes `submitted`.
    let next = unsafe { std::ptr::read_volatile(&raw const (*status).submitted) }.wrapping_add(1);
    if s.asynchronous {
        wait_for_room(s);
    }
    let input = (s.asynchronous && !command.output.is_null() && !command.input.is_null()).then(|| {
        // SAFETY: the title's input buffer holds one block of the stream
        // (1024 mono frames).
        let raw = unsafe { std::slice::from_raw_parts(command.input, conv::BLOCK) };
        let mut block = s.spare.lock().unwrap_or_else(|e| e.into_inner()).pop().unwrap_or_default();
        block.clear();
        block.extend_from_slice(raw);
        block
    });
    let job = Job {
        stream: s,
        input,
        title_input: command.input,
        gains: command.gains,
        output: command.output,
        ticket: next,
        sent: super::audiotime::stamp(),
    };
    // SAFETY: the status block is read by title code on other threads.
    unsafe { std::ptr::write_volatile(&raw mut (*status).submitted, next) };
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    if s.asynchronous {
        s.in_flight.fetch_add(1, Ordering::AcqRel);
        let workers = workers();
        let sent = workers[s.id as usize % workers.len()].lock().unwrap_or_else(|e| e.into_inner()).send(job);
        if let Err(back) = sent {
            // The thread is gone: run it here.
            run(back.0);
        }
    } else {
        run(job);
    }
    S_OK
}

/// Computes one block ([`XDspSubmitCommand`]) and completes it: the output
/// is written before the status says so.
fn run(job: Job) {
    let Job { stream, input, title_input, gains, output, ticket, sent } = job;
    let start = std::time::Instant::now();
    let path = if input.is_some() { super::audiotime::Path::DspThread } else { super::audiotime::Path::Dsp };
    // SAFETY: the stream outlives its blocks (a deactivation waits for `in_flight`).
    let s = unsafe { &*stream };
    let mut result = S_OK;
    if !output.is_null() {
        let mut conv = s.conv.lock().unwrap_or_else(|e| e.into_inner());
        // The title may convolve in place (its input buffer is its output
        // buffer): the input is read whole into a copy of ours before the
        // output is borrowed, so no sample is borrowed twice.
        let inline: [f32; conv::BLOCK];
        let given: Option<&[f32; conv::BLOCK]> = match input.as_deref() {
            Some(copied) => copied.try_into().ok(),
            None if !title_input.is_null() && conv.is_some() => {
                // SAFETY: where it is submitted: the title's input block is
                // live and holds one block of the stream.
                inline = unsafe { title_input.cast::<[f32; conv::BLOCK]>().read_unaligned() };
                Some(&inline)
            }
            None => None,
        };
        match (conv.as_mut(), given, convolve_on()) {
            (Some(c), Some(block), true) => {
                // SAFETY: the title's output buffer holds one block; `block`
                // is a copy of ours, apart from it.
                let out = unsafe { std::slice::from_raw_parts_mut(output, conv::BLOCK) };
                let gain = dsp_gain();
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.process(block, gains.map(|g| g * gain), out)));
                if ran.is_err() {
                    tracing::error!("audio DSP: a convolution panicked; its stream is silent from now on");
                    out.fill(0.0);
                    *conv = None;
                    result = E_FAIL;
                }
            }
            _ => {
                let samples = (s.frames * s.channels) as usize;
                // SAFETY: the title's output buffer holds one block of the stream.
                unsafe { std::ptr::write_bytes(output, 0, samples) };
            }
        }
    }
    if let Some(block) = input {
        let mut spare = s.spare.lock().unwrap_or_else(|e| e.into_inner());
        if spare.is_empty() {
            spare.push(block);
        }
    }
    let status = s.status.get();
    // SAFETY: the status block is read by title code on other threads; the
    // output is written before the status says the command completed.
    unsafe {
        std::ptr::write_volatile(&raw mut (*status).result, result);
        fence(Ordering::Release);
        std::ptr::write_volatile(&raw mut (*status).completed, ticket);
    }
    super::audiotime::record(path, sent, start);
    if s.asynchronous {
        s.in_flight.fetch_sub(1, Ordering::Release);
    }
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

    /// A sample that is not finite is silence: the block it is in and the
    /// blocks after it (while its spectrum is in the ring) come out as for
    /// the same input with those samples zero, and finite. Upstream's
    /// larpcity #5132 test.
    #[test]
    fn non_finite_input_is_silence() {
        let h = response(2 * B + 300);
        let ir = partitioned(&h, false);
        let mut dirty = conv::Convolver::new(&ir, conv::UNIT_SCALE).unwrap();
        let mut clean = conv::Convolver::new(&ir, conv::UNIT_SCALE).unwrap();
        let mut input = vec![0.0f32; B];
        input[0] = 1.0;
        input[100] = 0.25;
        let mut bad = input.clone();
        bad[7] = f32::NAN;
        bad[8] = f32::INFINITY;
        bad[9] = f32::NEG_INFINITY;
        let mut want = input.clone();
        want[7..10].fill(0.0);
        let zeros = vec![0.0f32; B];
        let (mut a, mut b) = (vec![0.0f32; B], vec![0.0f32; B]);
        // The block itself, then the blocks it stays in (the ring holds
        // four partitions here).
        let blocks = [(&bad, &want), (&zeros, &zeros), (&zeros, &zeros), (&zeros, &zeros)];
        for (block, (d, c)) in blocks.into_iter().enumerate() {
            dirty.process(d[..].try_into().unwrap(), [1.0, 1.0], &mut a);
            clean.process(c[..].try_into().unwrap(), [1.0, 1.0], &mut b);
            assert!(a.iter().all(|s| s.is_finite()), "block {block}: not finite");
            assert_eq!(a, b, "block {block}");
        }
    }

    /// A command whose input buffer is its output buffer (the title may
    /// convolve in place) gives what a convolver fed apart gives, with the
    /// non-finite samples of the damaged block as silence, across blocks.
    /// From vodka 0585b40's test of the same.
    #[test]
    fn in_place_convolution_silences_only_invalid_samples_across_blocks() {
        let mut dsp = Dsp {
            max_streams: 1,
            active: Mutex::new(0),
        };
        let h = response(B + 300);
        let ir = partitioned(&h, false);
        let mut reference = conv::Convolver::new(&ir, inverse_scale()).unwrap();
        let desc = StreamDesc {
            kind: CONVOLUTION,
            options: 0,
            frames: B as u32,
            channels: 1,
            ir_floats: ir.len() as u32,
            ir: ir.as_ptr(),
        };
        let mut status = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(&mut dsp, &desc, &mut status, &mut stream), S_OK);
        // Tests submit where the command is (`crate::modules::apu::asynchronous`
        // is off under test).
        for block in 0..4u32 {
            let mut samples = [0.0f32; B];
            if block == 0 {
                samples[23] = 1.0;
            }
            let gains = [0.5, 1.0];
            let mut expected = [0.0f32; B];
            reference.process(&samples, gains.map(|g| g * dsp_gain()), &mut expected);
            if block == 0 {
                samples[0] = f32::NAN;
                samples[99] = f32::INFINITY;
                samples[B - 1] = f32::NEG_INFINITY;
            }
            let buffer = samples.as_mut_ptr();
            let command = Command {
                gains,
                input: buffer.cast_const(),
                output: buffer,
                reserved: 0,
            };
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
            assert_eq!(ticket, block + 1);
            if convolve_on() {
                assert!(samples.iter().all(|s| s.is_finite()), "block {block}: not finite");
                assert_eq!(samples, expected, "block {block}");
            }
        }
        assert_eq!(XDspDeactivate(stream), S_OK);
    }
}
