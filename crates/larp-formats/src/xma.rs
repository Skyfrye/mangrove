//! XMA2, the console's hardware audio codec: mono or stereo WMA Pro frames of
//! 512 samples per channel, packed into 2048-byte packets.
//!
//! A packet starts with a 32-bit header (MSB first): the number of frames
//! that begin in it (6 bits), the number of bits that finish the previous
//! frame before the first new one (15), metadata (3) and how many packets of
//! other streams follow before this stream's next packet (8). Every frame
//! starts with its length in bits (15) and ends with a "more frames" bit.
//!
//! The frame decoder follows FFmpeg's `wmaprodec.c` (LGPL-2.1-or-later, used
//! under GPL-3.0-or-later) restricted to what XMA needs: at most two
//! channels, four subframe sizes (512 down to 128), no LFE channel.

mod fast;
mod tables;

use std::sync::OnceLock;

use tables::*;

pub const PACKET_BYTES: usize = 2048;
const PACKET_BITS: usize = PACKET_BYTES * 8;
const HEADER_BITS: usize = 32;
/// Samples per channel in one frame.
pub const FRAME_SAMPLES: usize = 512;
/// Samples per channel in one subframe, the unit of skips and loop ends.
pub const SUBFRAME_SAMPLES: usize = 128;
const LENGTH_BITS: u32 = 15;
/// 512 >> 2: the smallest subframe.
const MIN_SUBFRAME: usize = SUBFRAME_SAMPLES;
const BLOCK_SIZES: usize = 3;
const MAX_BANDS: usize = 29;
const MAX_SUBFRAMES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XMA: {}", self.0)
    }
}

impl std::error::Error for Error {}

// Packets.

/// A packet's header fields.
#[derive(Debug, Clone, Copy)]
pub struct Packet {
    pub frames: u32,
    pub first_frame_bit: u32,
    pub skip: u32,
}

pub fn packet(data: &[u8], index: usize) -> Option<Packet> {
    let start = index.checked_mul(PACKET_BYTES)?;
    let b = data.get(start..)?.get(..4)?;
    let h = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    Some(Packet {
        frames: h >> 26,
        first_frame_bit: (h >> 11) & 0x7fff,
        skip: h & 0xff,
    })
}

/// One frame's bits gathered out of its packets.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The frame from its length field on, MSB first.
    pub data: Vec<u8>,
    pub bits: usize,
    /// Bit offset in the buffer where it starts, and where the next frame
    /// starts (`None` when the buffer has no further frame).
    pub start: usize,
    pub next: Option<usize>,
}

/// Bit positions in a buffer of packets, skipping each packet's header and
/// the packets of other streams.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn bit(&mut self) -> Option<u32> {
        if self.pos.is_multiple_of(PACKET_BITS) {
            // Leaving a packet: jump over the other streams' packets.
            let previous = self.pos / PACKET_BITS;
            if previous > 0 {
                let skip = packet(self.data, previous - 1)?.skip as usize;
                self.pos = (previous + skip) * PACKET_BITS;
            }
            self.pos += HEADER_BITS;
        }
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(bit as u32)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |v, _| Some(v << 1 | self.bit()?))
    }
}

/// Reads the frame starting at bit `start` (a frame start inside a packet's
/// payload) of `data`, a buffer of whole packets of one stream.
pub fn read_frame(data: &[u8], start: usize) -> Option<Frame> {
    read_frame_known(data, start, None).map(|(frame, _)| frame)
}

/// Where sequential reads of one buffer are ([`read_frame_with_cursor`]):
/// the number, in its packet, of the frame the next read starts, so that
/// finding the frame after it does not count the packet's frames from its
/// first again (every frame of a packet counted them all from the first,
/// a cost that grows with the square of the frames a packet holds;
/// larpcity/larp #3828). Any other read (a seek, another buffer) counts
/// them as [`read_frame`] does.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketCursor {
    data_ptr: usize,
    data_len: usize,
    expected_bit: Option<usize>,
    packet_index: usize,
    frame_index: Option<u32>,
}

/// [`read_frame`], carrying the frame's number in its packet in `cursor`
/// from one read to the next of the same buffer; the same frame and next
/// start as [`read_frame`] whatever `cursor` holds.
pub fn read_frame_with_cursor(data: &[u8], start: usize, cursor: &mut PacketCursor) -> Option<Frame> {
    carried(data, start, cursor, |known| {
        read_frame_known(data, start, known).map(|(frame, number)| {
            let next = frame.next;
            (frame, next, number)
        })
    })
}

/// Where a frame gathered by [`read_frame_into`] is: [`Frame`] without its bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameAt {
    pub bits: usize,
    pub start: usize,
    pub next: Option<usize>,
}

/// [`read_frame_with_cursor`] with the frame's bits put in `out` (its earlier content dropped),
/// in whole words instead of one bit at a time: the same bits, then a few bytes of zeros.
pub fn read_frame_into(data: &[u8], start: usize, cursor: &mut PacketCursor, out: &mut Vec<u8>) -> Option<FrameAt> {
    carried(data, start, cursor, |known| {
        let bits = Cursor { data, pos: start }.bits(LENGTH_BITS)? as usize;
        if bits <= LENGTH_BITS as usize || bits == 0x7fff {
            return None;
        }
        let end = fast::gather(data, start, bits, out)?;
        let (next, number) = next_frame(data, start, end, known);
        Some((FrameAt { bits, start, next }, next, number))
    })
}

/// One read by `read` (given the frame's number in its packet where `cursor` knows it; returns
/// what it read, the next frame's start and its number), with `cursor` carried over it.
fn carried<T>(
    data: &[u8],
    start: usize,
    cursor: &mut PacketCursor,
    read: impl FnOnce(Option<u32>) -> Option<(T, Option<usize>, Option<u32>)>,
) -> Option<T> {
    let packet_index = start / PACKET_BITS;
    let known = (cursor.data_ptr == data.as_ptr() as usize
        && cursor.data_len == data.len()
        && cursor.expected_bit == Some(start)
        && cursor.packet_index == packet_index)
        .then_some(cursor.frame_index)
        .flatten();
    let Some((frame, next, next_number)) = read(known) else {
        *cursor = PacketCursor::default();
        return None;
    };
    *cursor = match next {
        Some(next_bit) => PacketCursor {
            data_ptr: data.as_ptr() as usize,
            data_len: data.len(),
            expected_bit: Some(next_bit),
            packet_index: next_bit / PACKET_BITS,
            frame_index: next_number.filter(|_| next_bit / PACKET_BITS == packet_index),
        },
        None => PacketCursor::default(),
    };
    Some(frame)
}

/// [`read_frame`] with the frame's number in its packet `known` (counted
/// when `None`), and the next frame's number when it begins in the same
/// packet.
fn read_frame_known(data: &[u8], start: usize, known: Option<u32>) -> Option<(Frame, Option<u32>)> {
    let mut cursor = Cursor { data, pos: start };
    let bits = cursor.bits(LENGTH_BITS)? as usize;
    if bits <= LENGTH_BITS as usize || bits == 0x7fff {
        return None;
    }
    let mut out = vec![0u8; bits.div_ceil(8)];
    let mut cursor = Cursor { data, pos: start };
    for i in 0..bits {
        out[i / 8] |= (cursor.bit()? as u8) << (7 - i % 8);
    }
    let end = cursor.pos;
    let (next, next_number) = next_frame(data, start, end, known);
    Some((Frame { data: out, bits, start, next }, next_number))
}

/// Where the frame after the one at `start`..`end` begins: right after it,
/// unless it was the last frame to begin in its packet and the rest of that
/// packet is padding, or it ends in a packet where no frame begins. With
/// it, that frame's number in its packet when it is in the same one as
/// this, for [`PacketCursor`]. `known`: this frame's number in its packet,
/// counted from the packet's first frame when `None`.
fn next_frame(data: &[u8], start: usize, end: usize, known: Option<u32>) -> (Option<usize>, Option<u32>) {
    let index = start / PACKET_BITS;
    let Some(header) = packet(data, index) else {
        return (None, None);
    };
    let first_at = index * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
    let number = match known {
        Some(known) => known,
        None => {
            let mut at = first_at;
            let mut number = 0u32;
            while at < start {
                let mut cursor = Cursor { data, pos: at };
                let Some(bits) = cursor.bits(LENGTH_BITS) else {
                    return (None, None);
                };
                let bits = bits as usize;
                // The same rule as `read_frame`: a length that does not cover
                // its own field is not a frame, nor one of all ones (padding).
                // A zero length would never move `at`, so a damaged packet
                // would loop here for good.
                if bits <= LENGTH_BITS as usize || bits == 0x7fff {
                    return (None, None);
                }
                at += bits;
                number += 1;
            }
            number
        }
    };
    let last = number + 1 >= header.frames;
    let mut end = end;
    let end_packet = end / PACKET_BITS;
    // A frame that ends in a packet where no frame begins (the tail of a
    // frame that crossed packets, then padding) is the last one before the
    // next packet that has frames.
    let ends_in_packet_without_frames = if end_packet != index && !end.is_multiple_of(PACKET_BITS) {
        match packet(data, end_packet) {
            Some(p) => p.frames == 0,
            None => return (None, None),
        }
    } else {
        false
    };
    let jumped = end.is_multiple_of(PACKET_BITS) || (last && end_packet == index) || ends_in_packet_without_frames;
    if jumped {
        // The next frame begins in the next packet of this stream that has
        // one, past the packets of other streams the packet the frame ended
        // in names; a packet with none (a frame spans all of it) holds no
        // start.
        let last_packet = (end - 1) / PACKET_BITS;
        let skip = if last_packet == index {
            header.skip
        } else {
            match packet(data, last_packet) {
                Some(p) => p.skip,
                None => return (None, None),
            }
        } as usize;
        let mut next = last_packet + 1 + skip;
        let Some(mut header) = packet(data, next) else {
            return (None, None);
        };
        while header.frames == 0 {
            next += 1 + header.skip as usize;
            let Some(h) = packet(data, next) else {
                return (None, None);
            };
            header = h;
        }
        end = next * PACKET_BITS + HEADER_BITS + header.first_frame_bit as usize;
    }
    let next = (end / 8 < data.len()).then_some(end);
    let next_number = (!jumped && end_packet == index && start >= first_at).then(|| number.checked_add(1)).flatten();
    (next, next_number)
}

// Bitstream reading inside a frame.

/// `F`: read by the quick ways of [`fast`] (`Decoder::set_fast`), to the same bits.
struct Bits<'a, const F: bool> {
    data: &'a [u8],
    pos: usize,
    end: usize,
}

impl<const F: bool> Bits<'_, F> {
    fn peek32(&self) -> u32 {
        if F {
            return fast::peek32(self.data, self.pos);
        }
        let mut v = 0u64;
        let byte = self.pos / 8;
        for i in 0..5 {
            v = v << 8 | *self.data.get(byte + i).unwrap_or(&0) as u64;
        }
        (v << (24 + self.pos % 8) >> 32) as u32
    }

    fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek32() >> (32 - n);
        self.pos += n as usize;
        v
    }

    fn bit(&mut self) -> bool {
        self.read(1) != 0
    }

    fn signed(&mut self, n: u32) -> i32 {
        ((self.read(n) << (32 - n)) as i32) >> (32 - n)
    }

    fn consumed(&self) -> usize {
        self.pos
    }

    fn overread(&self) -> bool {
        self.pos > self.end
    }
}

/// A prefix code built like FFmpeg's `ff_vlc_init_from_lengths`: codes are
/// handed out in table order, each the next free one of its length.
struct Vlc {
    /// Left-aligned code, length, symbol; sorted by code.
    codes: Vec<(u32, u8, i32)>,
    /// The same asked by a code's first bits, for the quick way.
    lookup: fast::Lookup,
}

impl Vlc {
    fn new(entries: impl Iterator<Item = (i32, u8)>) -> Vlc {
        let mut code = 0u64;
        let mut codes = Vec::new();
        for (symbol, len) in entries {
            codes.push((code as u32, len, symbol));
            code += 1 << (32 - len);
        }
        let lookup = fast::Lookup::new(|v| codes.partition_point(|c| c.0 <= v) - 1, |i| (codes[i].1, codes[i].2));
        Vlc { codes, lookup }
    }

    fn read<const F: bool>(&self, bits: &mut Bits<F>) -> i32 {
        let v = bits.peek32();
        let i = if F {
            match self.lookup.find(v) {
                Ok((symbol, len)) => {
                    bits.pos += len;
                    return symbol;
                }
                Err((first, last)) => first + self.codes[first..=last].partition_point(|c| c.0 <= v) - 1,
            }
        } else {
            self.codes.partition_point(|c| c.0 <= v) - 1
        };
        let (_, len, symbol) = self.codes[i];
        bits.pos += len as usize;
        symbol
    }
}

struct Codes {
    scale: Vlc,
    scale_rl: Vlc,
    coef: [Vlc; 2],
    vec4: Vlc,
    vec2: Vlc,
    vec1: Vlc,
}

fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| {
        let pairs = |t: &'static [(u16, u8)], offset: i32| {
            Vlc::new(t.iter().map(move |&(s, l)| (s as i32 + offset, l)))
        };
        Codes {
            scale: pairs(&SCALE, -60),
            scale_rl: pairs(&SCALE_RL, 0),
            coef: [
                Vlc::new(COEF0_SYMS.iter().zip(COEF0_LENS).map(|(&s, l)| (s as i32, l))),
                pairs(&COEF1, 0),
            ],
            vec4: Vlc::new(VEC4_SYMS.iter().zip(VEC4_LENS).map(|(&s, l)| (s as i32 - 1, l))),
            vec2: pairs(&VEC2, -1),
            vec1: pairs(&VEC1, 0),
        }
    })
}

/// `ff_wma_get_large_val`.
fn large_value<const F: bool>(bits: &mut Bits<F>) -> u32 {
    let mut n = 8;
    if bits.bit() {
        n += 8;
        if bits.bit() {
            n += 8;
            if bits.bit() {
                n += 7;
            }
        }
    }
    bits.read(n)
}

fn log2(v: usize) -> u32 {
    usize::BITS - 1 - v.max(1).leading_zeros()
}

/// Decodes a subframe's base quantisation step (16-bit baseline 90 dB):
/// a signed 6-bit delta, extended by 5-bit unsigned chunks while saturated at
/// `-32` or `31` until a chunk `< 31` terminates the run. A run the frame's
/// end cuts short, or one that would overflow, is an error (it was taken for
/// a step before, and a long run of ones wrapped).
///
/// Ported from larpcity/larp d48a918f (#6906).
fn decode_quant_step<const F: bool>(b: &mut Bits<'_, F>) -> Result<i32, Error> {
    // Quantisation step (16-bit samples: 90 * 16 >> 4).
    let step = b.signed(6);
    if b.overread() {
        return Err(Error("quant step"));
    }
    let mut quant_step = 90 + step;
    if step == -32 || step == 31 {
        let negative = step == -32;
        let mut quant = 0i32;
        let mut terminated = false;
        // `b.pos <= b.end` holds from the overread check above, so `b.end - b.pos` cannot underflow.
        while b.end - b.pos >= 5 {
            let ext = b.read(5) as i32;
            quant = quant.checked_add(ext).ok_or(Error("quant step"))?;
            if ext < 31 {
                terminated = true;
                break;
            }
        }
        if !terminated {
            return Err(Error("quant step"));
        }
        quant_step = if negative {
            quant_step.checked_sub(quant)
        } else {
            quant_step.checked_add(quant)
        }
        .ok_or(Error("quant step"))?;
    }
    Ok(quant_step)
}

// The inverse transform.

/// Half-length inverse MDCT as FFmpeg defines it (`av_tx` MDCT, inverse):
/// `n` coefficients to the middle `n` samples of the 2n-sample window,
/// negated and scaled by `scale`. Computed as a DCT-IV through an
/// n/2-point complex FFT.
fn imdct_half(input: &[f32], out: &mut [f32], scale: f32) {
    let n = input.len();
    let m = n / 2;
    let mut re = vec![0f64; m];
    let mut im = vec![0f64; m];
    for k in 0..m {
        let (a, b) = (input[2 * k] as f64, input[n - 1 - 2 * k] as f64);
        let (s, c) = (-std::f64::consts::PI * k as f64 / n as f64).sin_cos();
        (re[k], im[k]) = (a * c - b * s, a * s + b * c);
    }
    fft(&mut re, &mut im);
    for k in 0..m {
        let (s, c) = (-std::f64::consts::PI * (4 * k + 1) as f64 / (4 * n) as f64).sin_cos();
        let (wr, wi) = (re[k] * c - im[k] * s, re[k] * s + im[k] * c);
        // DCT-IV: c[2k] = Re, c[n-1-2k] = -Im; output j is c[n-1-j].
        out[n - 1 - 2 * k] = (wr as f32) * scale;
        out[2 * k] = -(wi as f32) * scale;
    }
}

/// In-place radix-2 forward DFT (`exp(-2πi nk/N)`).
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (ws, wc) = (-2.0 * std::f64::consts::PI / len as f64).sin_cos();
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                (re[a], im[a]) = (re[a] + tr, im[a] + ti);
                (cr, ci) = (cr * wc - ci * ws, cr * ws + ci * wc);
            }
        }
        len <<= 1;
    }
}

/// `ff_sine_windows`: the rising half of a sine window of length `n`.
fn sine_window(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| ((i as f64 + 0.5) * std::f64::consts::PI / (2.0 * n as f64)).sin() as f32)
        .collect()
}

// The frame decoder.

#[derive(Clone)]
struct Channel {
    prev_block_len: usize,
    transmit_coefs: bool,
    num_subframes: usize,
    subframe_len: [usize; MAX_SUBFRAMES],
    cur_subframe: usize,
    decoded_samples: usize,
    quant_step: i32,
    reuse_sf: bool,
    scale_factor_step: i32,
    max_scale_factor: i32,
    saved_scale_factors: [[i32; MAX_BANDS]; 2],
    scale_factor_idx: usize,
    /// Which of the two saved sets is in use for this subframe.
    scale_factors: usize,
    table_idx: usize,
    num_vec_coeffs: usize,
    coeffs: [f32; FRAME_SAMPLES],
    /// The frame's output, then half a frame of overlap for the next one.
    out: [f32; FRAME_SAMPLES + FRAME_SAMPLES / 2],
}

impl Channel {
    fn new() -> Self {
        Channel {
            prev_block_len: FRAME_SAMPLES,
            transmit_coefs: false,
            num_subframes: 0,
            subframe_len: [0; MAX_SUBFRAMES],
            cur_subframe: 0,
            decoded_samples: 0,
            quant_step: 0,
            reuse_sf: false,
            scale_factor_step: 1,
            max_scale_factor: 0,
            saved_scale_factors: [[0; MAX_BANDS]; 2],
            scale_factor_idx: 0,
            scale_factors: 0,
            table_idx: 0,
            num_vec_coeffs: 0,
            coeffs: [0.0; FRAME_SAMPLES],
            out: [0.0; FRAME_SAMPLES + FRAME_SAMPLES / 2],
        }
    }
}

/// A value of the decoder's state as a word, there and back ([`Decoder::state`]).
trait Kept {
    fn pass(&mut self, each: &mut dyn FnMut(&mut u32));
}

macro_rules! kept {
    ($($t:ty: $to:expr, $from:expr;)*) => {$(
        impl Kept for $t {
            fn pass(&mut self, each: &mut dyn FnMut(&mut u32)) {
                let mut word: u32 = $to(*self);
                each(&mut word);
                *self = $from(word);
            }
        }
    )*};
}

kept! {
    usize: |v: usize| v as u32, |w: u32| w as usize;
    i32: |v: i32| v as u32, |w: u32| w as i32;
    u32: |v: u32| v, |w: u32| w;
    bool: u32::from, |w: u32| w != 0;
    f32: f32::to_bits, f32::from_bits;
}

impl<T: Kept, const N: usize> Kept for [T; N] {
    fn pass(&mut self, each: &mut dyn FnMut(&mut u32)) {
        self.iter_mut().for_each(|v| v.pass(each));
    }
}

/// Decodes the frames of one mono or stereo stream.
#[derive(Clone)]
pub struct Decoder {
    channels: usize,
    num_sfb: [usize; BLOCK_SIZES],
    sfb_offsets: [[usize; MAX_BANDS + 1]; BLOCK_SIZES],
    sf_offsets: [[[usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES],
    ch: [Channel; 2],
    // Per subframe.
    subframe_len: usize,
    channels_for_cur_subframe: usize,
    channel_indexes: [usize; 2],
    num_bands: usize,
    table_idx: usize,
    esc_len: u32,
    transmit_num_vec_coeffs: bool,
    transform: bool,
    transform_band: [bool; MAX_BANDS],
    parsed_all_subframes: bool,
    /// Frames are decoded by the quick ways ([`fast`]).
    fast: bool,
}

/// What the decoder needs from the stream format: the channel count and
/// the sample rate, which sets the scale factor band layout.
impl Decoder {
    pub fn new(channels: usize, sample_rate: u32) -> Decoder {
        let channels = channels.clamp(1, 2);
        let rate = match sample_rate {
            r if r > 44_100 => 48_000,
            r if r > 32_000 => 44_100,
            r if r > 24_000 => 32_000,
            _ => 24_000,
        };
        let mut sfb_offsets = [[0usize; MAX_BANDS + 1]; BLOCK_SIZES];
        let mut num_sfb = [0usize; BLOCK_SIZES];
        for i in 0..BLOCK_SIZES {
            let subframe_len = FRAME_SAMPLES >> i;
            let offsets = &mut sfb_offsets[i];
            let mut band = 1;
            for &freq in CRITICAL_FREQ.iter().take(MAX_BANDS - 1) {
                if offsets[band - 1] >= subframe_len {
                    break;
                }
                let offset = ((subframe_len * 2 * freq as usize) / rate + 2) & !3;
                if offset > offsets[band - 1] {
                    offsets[band] = offset;
                    band += 1;
                }
                if offset >= subframe_len {
                    break;
                }
            }
            offsets[band - 1] = subframe_len;
            num_sfb[i] = band - 1;
        }
        let mut sf_offsets = [[[0usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES];
        for i in 0..BLOCK_SIZES {
            for b in 0..num_sfb[i] {
                let offset = ((sfb_offsets[i][b] + sfb_offsets[i][b + 1] - 1) << i) >> 1;
                for x in 0..BLOCK_SIZES {
                    let mut v = 0;
                    while v + 1 < MAX_BANDS && (sfb_offsets[x][v + 1] << x) < offset {
                        v += 1;
                    }
                    sf_offsets[i][x][b] = v;
                }
            }
        }
        Decoder {
            channels,
            num_sfb,
            sfb_offsets,
            sf_offsets,
            ch: [Channel::new(), Channel::new()],
            subframe_len: FRAME_SAMPLES,
            channels_for_cur_subframe: 0,
            channel_indexes: [0, 1],
            num_bands: 0,
            table_idx: 0,
            esc_len: 0,
            transmit_num_vec_coeffs: false,
            transform: false,
            transform_band: [false; MAX_BANDS],
            parsed_all_subframes: false,
            fast: false,
        }
    }

    /// Whether the frames from here on are decoded by the quick ways: tables where the plain way
    /// works out an angle, a power or a code again, and an inverse transform in single precision.
    /// What a decoder keeps between frames is the same either way, so it may change at any frame.
    pub fn set_fast(&mut self, on: bool) {
        self.fast = on;
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Everything decoding has changed in this decoder, as bytes: with the channel count and the
    /// sample rate, all [`Decoder::from_state`] needs to go on where this one is.
    pub fn state(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.clone().each_word(&mut |word| out.extend(word.to_le_bytes()));
        out
    }

    /// The decoder whose [`Decoder::state`] is `state`; `None` if its length is not a state's.
    pub fn from_state(channels: usize, sample_rate: u32, state: &[u8]) -> Option<Decoder> {
        let mut decoder = Decoder::new(channels, sample_rate);
        let (words, rest) = state.as_chunks::<4>();
        let mut words = words.iter();
        let mut short = !rest.is_empty();
        decoder.each_word(&mut |word| match words.next() {
            Some(w) => *word = u32::from_le_bytes(*w),
            None => short = true,
        });
        (!short && words.next().is_none()).then_some(decoder)
    }

    /// Calls `each` with every value decoding changes, as a word, and takes the word back.
    fn each_word(&mut self, each: &mut dyn FnMut(&mut u32)) {
        for ch in &mut self.ch {
            ch.prev_block_len.pass(each);
            ch.transmit_coefs.pass(each);
            ch.num_subframes.pass(each);
            ch.subframe_len.pass(each);
            ch.cur_subframe.pass(each);
            ch.decoded_samples.pass(each);
            ch.quant_step.pass(each);
            ch.reuse_sf.pass(each);
            ch.scale_factor_step.pass(each);
            ch.max_scale_factor.pass(each);
            ch.saved_scale_factors.pass(each);
            ch.scale_factor_idx.pass(each);
            ch.scale_factors.pass(each);
            ch.table_idx.pass(each);
            ch.num_vec_coeffs.pass(each);
            ch.coeffs.pass(each);
            ch.out.pass(each);
        }
        self.subframe_len.pass(each);
        self.channels_for_cur_subframe.pass(each);
        self.channel_indexes.pass(each);
        self.num_bands.pass(each);
        self.table_idx.pass(each);
        self.esc_len.pass(each);
        self.transmit_num_vec_coeffs.pass(each);
        self.transform.pass(each);
        self.transform_band.pass(each);
        self.parsed_all_subframes.pass(each);
        self.fast.pass(each);
    }

    /// Forgets the overlap with earlier frames (a new stream or a seek).
    pub fn reset(&mut self) {
        self.ch = [Channel::new(), Channel::new()];
    }

    /// Decodes one frame (`frame.data`, `frame.bits`) and appends
    /// `FRAME_SAMPLES` interleaved samples per channel to `out`.
    pub fn decode(&mut self, data: &[u8], bits: usize, out: &mut Vec<i16>) -> Result<(), Error> {
        if self.fast { self.decode_as::<true>(data, bits, out) } else { self.decode_as::<false>(data, bits, out) }
    }

    fn decode_as<const F: bool>(&mut self, data: &[u8], bits: usize, out: &mut Vec<i16>) -> Result<(), Error> {
        let mut b = Bits::<F> {
            data,
            pos: 0,
            end: bits,
        };
        let len = b.read(LENGTH_BITS) as usize;
        let result = self.frame(&mut b, len);
        if result.is_err() {
            // Whatever the frame held is lost; keep the stream's timing.
            for c in 0..self.channels {
                self.ch[c].out = [0.0; FRAME_SAMPLES + FRAME_SAMPLES / 2];
            }
        }
        if F {
            let frame = |c: usize| self.ch[c].out.first_chunk::<FRAME_SAMPLES>().expect("a frame and a half");
            fast::to_pcm(frame(0), (self.channels == 2).then(|| frame(1)), out);
        } else {
            for i in 0..FRAME_SAMPLES {
                for c in 0..self.channels {
                    out.push(to_i16(self.ch[c].out[i]));
                }
            }
        }
        for c in 0..self.channels {
            self.ch[c].out.copy_within(FRAME_SAMPLES.., 0);
        }
        result
    }

    /// The overlap left after the last frame, then silence: half a frame of
    /// samples per channel.
    pub fn flush(&mut self, out: &mut Vec<i16>) {
        for i in 0..FRAME_SAMPLES / 2 {
            for c in 0..self.channels {
                out.push(to_i16(self.ch[c].out[i]));
            }
        }
        self.reset();
    }

    fn frame<const F: bool>(&mut self, b: &mut Bits<F>, len: usize) -> Result<(), Error> {
        self.tile_header(b)?;
        // Post-processing transform.
        if self.channels > 1 && b.bit() && b.bit() {
            b.read((self.channels * self.channels * 4) as u32);
        }
        // Dynamic range compression gain, unused.
        b.read(8);
        if b.bit() {
            // Trim at start and end, which only WMA Pro files apply.
            if b.bit() {
                b.read(log2(FRAME_SAMPLES * 2));
            }
            if b.bit() {
                b.read(log2(FRAME_SAMPLES * 2));
            }
        }
        self.parsed_all_subframes = false;
        for c in 0..self.channels {
            let ch = &mut self.ch[c];
            ch.decoded_samples = 0;
            ch.cur_subframe = 0;
            ch.reuse_sf = false;
        }
        while !self.parsed_all_subframes {
            self.subframe(b)?;
        }
        // FFmpeg flags `len != consumed + 2` but keeps the samples; so do we.
        if b.overread() || b.consumed() > len {
            return Err(Error("frame overread"));
        }
        Ok(())
    }

    fn subframe_length<const F: bool>(&self, b: &mut Bits<F>, offset: usize) -> Result<usize, Error> {
        if offset == FRAME_SAMPLES - MIN_SUBFRAME {
            return Ok(MIN_SUBFRAME);
        }
        // Four subframe sizes: a 1-bit "not maximal", then 1 bit of shift.
        let shift = if b.bit() { 1 + b.read(1) } else { 0 };
        let len = FRAME_SAMPLES >> shift;
        if len < MIN_SUBFRAME {
            return Err(Error("subframe length"));
        }
        Ok(len)
    }

    fn tile_header<const F: bool>(&mut self, b: &mut Bits<F>) -> Result<(), Error> {
        let mut num_samples = [0usize; 2];
        let mut contains = [false; 2];
        let mut channels_for_cur_subframe = self.channels;
        let mut min_channel_len = 0;
        for c in 0..self.channels {
            self.ch[c].num_subframes = 0;
        }
        let fixed = b.bit();
        loop {
            for c in 0..self.channels {
                contains[c] = num_samples[c] == min_channel_len
                    && (fixed
                        || channels_for_cur_subframe == 1
                        || min_channel_len == FRAME_SAMPLES - MIN_SUBFRAME
                        || b.bit());
            }
            let subframe_len = self.subframe_length(b, min_channel_len)?;
            min_channel_len += subframe_len;
            for c in 0..self.channels {
                let ch = &mut self.ch[c];
                if contains[c] {
                    if ch.num_subframes >= MAX_SUBFRAMES {
                        return Err(Error("too many subframes"));
                    }
                    ch.subframe_len[ch.num_subframes] = subframe_len;
                    num_samples[c] += subframe_len;
                    ch.num_subframes += 1;
                    if num_samples[c] > FRAME_SAMPLES {
                        return Err(Error("channel longer than a frame"));
                    }
                } else if num_samples[c] <= min_channel_len {
                    if num_samples[c] < min_channel_len {
                        channels_for_cur_subframe = 0;
                        min_channel_len = num_samples[c];
                    }
                    channels_for_cur_subframe += 1;
                }
            }
            if min_channel_len >= FRAME_SAMPLES || b.overread() {
                break;
            }
        }
        if b.overread() {
            return Err(Error("tile header"));
        }
        Ok(())
    }

    fn channel_transform<const F: bool>(&mut self, b: &mut Bits<F>) -> Result<(), Error> {
        self.transform = false;
        if self.channels == 1 {
            return Ok(());
        }
        if b.bit() {
            return Err(Error("channel transform bit"));
        }
        // One group holding every channel of the subframe.
        if self.channels_for_cur_subframe == 2 {
            if b.bit() {
                if b.bit() {
                    return Err(Error("channel transform type"));
                }
            } else {
                self.transform = true;
            }
        }
        if self.transform {
            if !b.bit() {
                for i in 0..self.num_bands {
                    self.transform_band[i] = b.bit();
                }
            } else {
                self.transform_band = [true; MAX_BANDS];
            }
        }
        Ok(())
    }

    fn coefficients<const F: bool>(&mut self, b: &mut Bits<F>, c: usize) -> Result<(), Error> {
        let codes = codes();
        let table = b.bit() as usize;
        let (run, level): (&[u16], &[f32]) = if table == 1 {
            (&COEF1_RUN, &COEF1_LEVEL)
        } else {
            (&COEF0_RUN, &COEF0_LEVEL)
        };
        let subframe_len = self.subframe_len;
        let ch = &mut self.ch[c];
        let mut rl_mode = false;
        let mut cur = 0;
        let mut num_zeros = 0;
        while (self.transmit_num_vec_coeffs || !rl_mode) && cur + 3 < ch.num_vec_coeffs {
            let mut vals = [0u32; 4];
            let idx = codes.vec4.read(b);
            if idx < 0 {
                for i in (0..4).step_by(2) {
                    let idx = codes.vec2.read(b);
                    if idx < 0 {
                        for v in &mut vals[i..i + 2] {
                            let mut x = codes.vec1.read(b) as u32;
                            if x as usize == VEC1.len() - 1 {
                                x += large_value(b);
                            }
                            *v = x;
                        }
                    } else {
                        vals[i] = (idx >> 4) as u32;
                        vals[i + 1] = (idx & 0xf) as u32;
                    }
                }
            } else {
                vals = [
                    (idx >> 12) as u32,
                    ((idx >> 8) & 0xf) as u32,
                    ((idx >> 4) & 0xf) as u32,
                    (idx & 0xf) as u32,
                ];
            }
            for v in vals {
                if v != 0 {
                    let negative = !b.bit();
                    ch.coeffs[cur] = if negative { -(v as f32) } else { v as f32 };
                    num_zeros = 0;
                } else {
                    ch.coeffs[cur] = 0.0;
                    num_zeros += 1;
                    rl_mode |= num_zeros > subframe_len >> 8;
                }
                cur += 1;
            }
            if b.overread() {
                return Err(Error("vector coefficients"));
            }
        }
        if cur < subframe_len {
            ch.coeffs[cur..subframe_len].fill(0.0);
            // `ff_wma_run_level_decode`, version 1.
            let mask = subframe_len - 1;
            let mut offset = cur;
            while offset < subframe_len {
                let code = codes.coef[table].read(b);
                if code > 1 {
                    offset += run[code as usize] as usize;
                    let negative = !b.bit();
                    let v = level[code as usize];
                    ch.coeffs[offset & mask] = if negative { -v } else { v };
                } else if code == 1 {
                    break;
                } else {
                    let value = large_value(b) as i32;
                    if b.bit() {
                        if b.bit() {
                            if b.bit() {
                                // A broken escape ends the channel's
                                // coefficients, as in FFmpeg.
                                break;
                            }
                            offset += b.read(self.esc_len) as usize + 4;
                        } else {
                            offset += b.read(2) as usize + 1;
                        }
                    }
                    let negative = !b.bit();
                    ch.coeffs[offset & mask] = if negative { -value } else { value } as f32;
                }
                if b.overread() {
                    return Err(Error("run level coefficients"));
                }
                offset += 1;
            }
        }
        Ok(())
    }

    fn scale_factors<const F: bool>(&mut self, b: &mut Bits<F>) -> Result<(), Error> {
        let codes = codes();
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            let sf_offsets = self.sf_offsets[self.table_idx][self.ch[c].table_idx];
            let ch = &mut self.ch[c];
            let target = 1 - ch.scale_factor_idx;
            ch.scale_factors = target;
            if ch.reuse_sf {
                let from = ch.saved_scale_factors[ch.scale_factor_idx];
                for (sf, &offset) in ch.saved_scale_factors[target].iter_mut().zip(&sf_offsets).take(self.num_bands) {
                    *sf = from[offset];
                }
            }
            if ch.cur_subframe == 0 || b.bit() {
                if !ch.reuse_sf {
                    ch.scale_factor_step = b.read(2) as i32 + 1;
                    let mut val = 45 / ch.scale_factor_step;
                    for band in 0..self.num_bands {
                        val += codes.scale.read(b);
                        ch.saved_scale_factors[target][band] = val;
                    }
                } else {
                    let mut band = 0;
                    while band < self.num_bands {
                        let idx = codes.scale_rl.read(b);
                        let (skip, val, negative) = match idx {
                            0 => {
                                let code = b.read(14);
                                ((code & 0x3f) >> 1, (code >> 6) as i32, code & 1 == 0)
                            }
                            1 => break,
                            _ => (
                                SCALE_RL_RUN[idx as usize] as u32,
                                SCALE_RL_LEVEL[idx as usize] as i32,
                                !b.bit(),
                            ),
                        };
                        band += skip as usize;
                        if band >= self.num_bands {
                            return Err(Error("scale factor run"));
                        }
                        ch.saved_scale_factors[target][band] += if negative { -val } else { val };
                        band += 1;
                    }
                }
                ch.scale_factor_idx = target;
                ch.table_idx = self.table_idx;
                ch.reuse_sf = true;
            }
            let sf = &ch.saved_scale_factors[ch.scale_factors][..self.num_bands];
            ch.max_scale_factor = sf.iter().copied().max().unwrap_or(0);
        }
        Ok(())
    }

    fn subframe<const F: bool>(&mut self, b: &mut Bits<F>) -> Result<(), Error> {
        let mut offset = FRAME_SAMPLES;
        let mut subframe_len = FRAME_SAMPLES;
        let mut total_samples = FRAME_SAMPLES * self.channels;
        for c in 0..self.channels {
            let ch = &self.ch[c];
            if offset > ch.decoded_samples {
                offset = ch.decoded_samples;
                subframe_len = ch.subframe_len[ch.cur_subframe.min(MAX_SUBFRAMES - 1)];
            }
        }
        self.channels_for_cur_subframe = 0;
        for c in 0..self.channels {
            let ch = &mut self.ch[c];
            total_samples -= ch.decoded_samples;
            if offset == ch.decoded_samples
                && ch.cur_subframe < ch.num_subframes
                && subframe_len == ch.subframe_len[ch.cur_subframe]
            {
                total_samples -= subframe_len;
                ch.decoded_samples += subframe_len;
                self.channel_indexes[self.channels_for_cur_subframe] = c;
                self.channels_for_cur_subframe += 1;
            }
        }
        if self.channels_for_cur_subframe == 0 {
            return Err(Error("no channel in subframe"));
        }
        if total_samples == 0 {
            self.parsed_all_subframes = true;
        }
        self.table_idx = log2(FRAME_SAMPLES / subframe_len) as usize;
        self.num_bands = self.num_sfb[self.table_idx];
        self.subframe_len = subframe_len;
        self.esc_len = log2(subframe_len - 1) + 1;

        // Extended header: fill bits.
        if b.bit() {
            let mut fill = b.read(2) as usize;
            if fill == 0 {
                let len = b.read(4);
                fill = b.read(len) as usize + 1;
            }
            b.pos += fill;
        }
        if b.bit() {
            return Err(Error("reserved bit"));
        }
        self.channel_transform(b)?;

        let mut transmit_coeffs = false;
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            self.ch[c].transmit_coefs = b.bit();
            transmit_coeffs |= self.ch[c].transmit_coefs;
        }
        if transmit_coeffs {
            self.transmit_num_vec_coeffs = b.bit();
            if self.transmit_num_vec_coeffs {
                let num_bits = log2(subframe_len.div_ceil(4)) + 1;
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    let n = (b.read(num_bits) << 2) as usize;
                    if n > subframe_len {
                        return Err(Error("vector coefficient count"));
                    }
                    self.ch[c].num_vec_coeffs = n;
                }
            } else {
                for i in 0..self.channels_for_cur_subframe {
                    self.ch[self.channel_indexes[i]].num_vec_coeffs = subframe_len;
                }
            }
            let quant_step = decode_quant_step(b)?;
            if self.channels_for_cur_subframe == 1 {
                self.ch[self.channel_indexes[0]].quant_step = quant_step;
            } else {
                let modifier_len = b.read(3);
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    self.ch[c].quant_step = quant_step;
                    if b.bit() {
                        let delta = if modifier_len > 0 {
                            b.read(modifier_len) as i32 + 1
                        } else {
                            1
                        };
                        self.ch[c].quant_step = self.ch[c]
                            .quant_step
                            .checked_add(delta)
                            .ok_or(Error("quant step"))?;
                    }
                }
            }
            self.scale_factors(b)?;
        }

        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            if self.ch[c].transmit_coefs && b.pos < b.end {
                self.coefficients(b, c)?;
            } else {
                self.ch[c].coeffs[..subframe_len].fill(0.0);
            }
        }

        // Where this subframe's samples go in the channel output.
        let at = offset + FRAME_SAMPLES / 2;
        if transmit_coeffs {
            self.inverse_channel_transform::<F>();
            // Output in [-1, 1] for 16-bit streams.
            let scale = 2.0 / subframe_len as f32 / 32768.0;
            let sfb = self.sfb_offsets[self.table_idx];
            let mut tmp = [0f32; FRAME_SAMPLES];
            for i in 0..self.channels_for_cur_subframe {
                let ch = &mut self.ch[self.channel_indexes[i]];
                let sf = ch.saved_scale_factors[ch.scale_factors];
                for band in 0..self.num_bands {
                    let end = sfb[band + 1].min(subframe_len);
                    let exp = ch.quant_step.saturating_sub(
                        ch.max_scale_factor
                            .saturating_sub(sf[band])
                            .saturating_mul(ch.scale_factor_step),
                    );
                    let quant = if F { fast::factor(exp) } else { 10f32.powf(exp as f32 / 20.0) };
                    for (t, &c) in tmp[sfb[band]..end].iter_mut().zip(&ch.coeffs[sfb[band]..end]) {
                        *t = c * quant;
                    }
                }
                let (from, to) = (&tmp[..subframe_len], &mut ch.out[at..at + subframe_len]);
                if F {
                    fast::imdct_half(fast::plan(subframe_len), from, to);
                } else {
                    imdct_half(from, to, scale);
                }
            }
        } else {
            for i in 0..self.channels_for_cur_subframe {
                self.ch[self.channel_indexes[i]].out[at..at + subframe_len].fill(0.0);
            }
        }

        // Window and overlap-add with the previous block.
        for i in 0..self.channels_for_cur_subframe {
            let ch = &mut self.ch[self.channel_indexes[i]];
            let mut winlen = ch.prev_block_len;
            let mut start = at - winlen / 2;
            if subframe_len < winlen {
                start += (winlen - subframe_len) / 2;
                winlen = subframe_len;
            }
            let (block, window) = (&mut ch.out[start..start + winlen], &windows()[log2(winlen) as usize - 7]);
            if F { fast::window_overlap(block, window) } else { window_overlap(block, window) }
            ch.prev_block_len = subframe_len;
        }

        for i in 0..self.channels_for_cur_subframe {
            let ch = &mut self.ch[self.channel_indexes[i]];
            if ch.cur_subframe >= ch.num_subframes {
                return Err(Error("subframe overrun"));
            }
            ch.cur_subframe += 1;
        }
        if b.overread() {
            return Err(Error("subframe overread"));
        }
        Ok(())
    }

    fn inverse_channel_transform<const F: bool>(&mut self) {
        if !self.transform || self.channels_for_cur_subframe != 2 {
            return;
        }
        let sfb = self.sfb_offsets[self.table_idx];
        let [a, b] = &mut self.ch;
        for band in 0..self.num_bands {
            let range = sfb[band]..sfb[band + 1].min(self.subframe_len);
            if F {
                // The same sums over two slices, which the compiler does four at a time.
                let pairs = a.coeffs[range.clone()].iter_mut().zip(&mut b.coeffs[range]);
                if self.transform_band[band] {
                    pairs.for_each(|(l, r)| (*l, *r) = (*l - *r, *l + *r));
                } else {
                    pairs.for_each(|(l, r)| (*l, *r) = (*l * (181.0 / 128.0), *r * (181.0 / 128.0)));
                }
            } else if self.transform_band[band] {
                for y in range {
                    let (l, r) = (a.coeffs[y], b.coeffs[y]);
                    (a.coeffs[y], b.coeffs[y]) = (l - r, l + r);
                }
            } else {
                for y in range {
                    a.coeffs[y] *= 181.0 / 128.0;
                    b.coeffs[y] *= 181.0 / 128.0;
                }
            }
        }
    }
}

/// Sine windows for blocks of 128, 256 and 512 samples.
fn windows() -> &'static [Vec<f32>; 3] {
    static WINDOWS: OnceLock<[Vec<f32>; 3]> = OnceLock::new();
    WINDOWS.get_or_init(|| [sine_window(128), sine_window(256), sine_window(512)])
}

/// FFmpeg's `vector_fmul_window` in place: the first half of `block` holds
/// the previous block's tail, the second half the current block's head.
fn window_overlap(block: &mut [f32], window: &[f32]) {
    let len = block.len() / 2;
    for k in 0..len {
        let (i, j) = (k, 2 * len - 1 - k);
        let (s0, s1) = (block[i], block[2 * len - 1 - k]);
        let (wi, wj) = (window[i], window[j]);
        block[i] = s0 * wj - s1 * wi;
        block[j] = s0 * wi + s1 * wj;
    }
}

fn to_i16(v: f32) -> i16 {
    (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    /// A stream of `packets` packets, each holding frames of `lens` bits
    /// (a frame crossing into the next packet where they do not fit), the
    /// packet headers written for them.
    pub(super) fn stream(packets: usize, lens: &[usize]) -> Vec<u8> {
        let mut data = vec![0u8; packets * PACKET_BYTES];
        let put = |data: &mut Vec<u8>, at: usize, v: u32, n: usize| {
            for i in 0..n {
                let bit = (v >> (n - 1 - i)) & 1;
                let p = at + i;
                data[p / 8] |= (bit as u8) << (7 - p % 8);
            }
        };
        // Lay the frames out over the payload bits of every packet.
        let payload = PACKET_BITS - HEADER_BITS;
        let mut starts: Vec<usize> = Vec::new();
        let mut at = 0usize;
        let mut k = 0;
        while at + lens[k % lens.len()] <= packets * payload - 64 {
            starts.push(at);
            at += lens[k % lens.len()];
            k += 1;
        }
        let to_bit = |pos: usize| (pos / payload) * PACKET_BITS + HEADER_BITS + pos % payload;
        for (n, &s) in starts.iter().enumerate() {
            let len = lens[n % lens.len()];
            // Its length field, then filler bits, written bit by bit across packets.
            for i in 0..len {
                let bit = if i < LENGTH_BITS as usize { (len >> (LENGTH_BITS as usize - 1 - i)) & 1 } else { (i * 7 + n) & 1 };
                let p = to_bit(s + i);
                data[p / 8] |= (bit as u8) << (7 - p % 8);
            }
        }
        for pk in 0..packets {
            let lo = pk * payload;
            let hi = lo + payload;
            let begin: Vec<&usize> = starts.iter().filter(|&&s| s >= lo && s < hi).collect();
            let frames = begin.len() as u32;
            let first = begin.first().map_or(0, |&&s| (s - lo) as u32);
            let h = (frames << 26) | (first << 11);
            put(&mut data, pk * PACKET_BITS, h, 32);
        }
        // Padding after the last frame: all ones in its length field.
        let p = to_bit(at);
        put(&mut data, p, 0x7fff, 15);
        data
    }

    #[test]
    fn the_cursor_reads_the_same_frames_as_counting() {
        for lens in [&[700usize][..], &[333, 1200, 4000], &[20000, 150]] {
            let data = stream(6, lens);
            let mut at = HEADER_BITS + packet(&data, 0).unwrap().first_frame_bit as usize;
            let mut cursor = PacketCursor::default();
            let mut read = 0;
            loop {
                let plain = read_frame(&data, at);
                let carried = read_frame_with_cursor(&data, at, &mut cursor);
                assert_eq!(plain.as_ref().map(|f| (f.bits, f.start, f.next)), carried.as_ref().map(|f| (f.bits, f.start, f.next)));
                assert_eq!(plain.as_ref().map(|f| &f.data), carried.as_ref().map(|f| &f.data));
                let Some(next) = plain.and_then(|f| f.next) else { break };
                at = next;
                read += 1;
                assert!(read < 10_000);
            }
            assert!(read > 3, "{lens:?}: {read} frames");
        }
    }

    #[test]
    fn a_seek_resets_what_the_cursor_knows() {
        let data = stream(4, &[500]);
        let first = HEADER_BITS + packet(&data, 0).unwrap().first_frame_bit as usize;
        let mut cursor = PacketCursor::default();
        let a = read_frame_with_cursor(&data, first, &mut cursor).unwrap();
        let b = read_frame_with_cursor(&data, a.next.unwrap(), &mut cursor).unwrap();
        // Back to the first frame: counted again, the same answer.
        let again = read_frame_with_cursor(&data, first, &mut cursor).unwrap();
        assert_eq!((again.start, again.next), (a.start, a.next));
        assert_ne!(b.start, a.start);
    }

    #[test]
    fn a_length_of_all_ones_is_padding_not_a_frame() {
        let mut data = vec![0u8; PACKET_BYTES];
        data[..4].copy_from_slice(&((1u32 << 26).to_be_bytes()));
        // 15 ones from bit 32.
        data[4] = 0xFF;
        data[5] = 0xFE;
        assert!(read_frame(&data, HEADER_BITS).is_none());
    }
}

/// The quantisation step alone: upstream's tests (larpcity/larp d48a918f, #6906).
#[cfg(test)]
mod quant_step_tests {
    use super::*;

    fn set_bits(data: &mut [u8], pos: usize, n: u32, value: u32) {
        for i in 0..n as usize {
            let (p, bit) = (pos + i, (value >> (n as usize - 1 - i)) & 1);
            data[p / 8] = (data[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
        }
    }

    fn quant_step_bits(offset: usize, step: i32, chunks: &[u32], trailing_bits: usize, decoy_ones: bool) -> (Vec<u8>, usize) {
        let total = offset + 6 + chunks.len() * 5 + trailing_bits;
        let byte_len = (total + 16).div_ceil(8);
        let mut data = vec![if decoy_ones { 0xffu8 } else { 0u8 }; byte_len];
        if decoy_ones {
            for p in 0..total {
                data[p / 8] &= !(0x80 >> (p % 8));
            }
        }
        let mut pos = offset;
        set_bits(&mut data, pos, 6, step as u32 & 0x3f);
        pos += 6;
        for &chunk in chunks {
            set_bits(&mut data, pos, 5, chunk & 0x1f);
            pos += 5;
        }
        (data, total)
    }

    #[test]
    fn quant_step_decodes_exact_five_bit_boundary() {
        for offset in [0usize, 3] {
            for (step, ext, want) in [
                (-32, 1u32, 57i32),
                (-32, 0, 58),
                (-32, 30, 28),
                (31, 5, 126),
                (31, 0, 121),
                (31, 30, 151),
            ] {
                let (data, end) = quant_step_bits(offset, step, &[ext], 0, true);
                let mut b = Bits::<false> { data: &data, pos: offset, end };
                let got = decode_quant_step(&mut b);
                assert_eq!(got, Ok(want), "offset={offset} step={step} ext={ext}");
                assert_eq!(b.pos, end, "offset={offset} step={step} ext={ext}");
                assert!(!b.overread());
            }

            // Non-extended 6-bit steps right at the 6-bit boundary (`b.pos + 6 == b.end`).
            for (step, want) in [(-31, 59), (0, 90), (30, 120)] {
                let (data, end) = quant_step_bits(offset, step, &[], 0, true);
                let mut b = Bits::<false> { data: &data, pos: offset, end };
                assert_eq!(decode_quant_step(&mut b), Ok(want));
                assert_eq!(b.pos, end);
                assert!(!b.overread());
            }
        }
    }

    #[test]
    fn quant_step_decodes_multi_chunk_extensions() {
        for trailing in [0usize, 11] {
            for (step, want) in [(-32, -11i32), (31, 190i32)] {
                let (data, end) = quant_step_bits(2, step, &[31, 31, 7], trailing, true);
                let mut b = Bits::<false> { data: &data, pos: 2, end };
                assert_eq!(decode_quant_step(&mut b), Ok(want), "step={step} trailing={trailing}");
                assert_eq!(b.pos, 2 + 6 + 15);
                assert!(!b.overread());
            }
        }
    }

    #[test]
    fn quant_step_rejects_premature_eof_without_double_count() {
        // Fewer than 6 bits for the initial delta.
        let data = [0u8; 4];
        for end in 0..6 {
            let mut b = Bits::<false> { data: &data, pos: 0, end };
            assert_eq!(decode_quant_step(&mut b), Err(Error("quant step")), "end={end}");
        }

        // Truncated right after `-32`/`31` or after a `31` extension chunk with 0..=4 bits left.
        for step in [-32, 31] {
            for chunks in [&[][..], &[31][..], &[31, 31][..]] {
                for rem in 0..=4 {
                    let (data, end) = quant_step_bits(1, step, chunks, rem, true);
                    let mut b = Bits::<false> { data: &data, pos: 1, end };
                    assert_eq!(
                        decode_quant_step(&mut b),
                        Err(Error("quant step")),
                        "step={step} chunks={chunks:?} rem={rem}"
                    );
                }
            }
        }
    }

    #[test]
    fn quant_step_long_all_ones_stream_does_not_overflow_or_wrap() {
        // 64 KiB stream starting with `+31` / `-32` followed entirely by 1-bits (`31` chunks).
        for step in [31i32, -32i32] {
            let mut data = vec![0xffu8; 64 * 1024];
            set_bits(&mut data, 0, 6, step as u32 & 0x3f);
            let mut b = Bits::<false> {
                data: &data,
                pos: 0,
                end: data.len() * 8,
            };
            assert_eq!(decode_quant_step(&mut b), Err(Error("quant step")), "step={step}");
        }

        // Long terminated run of 1000 chunks of `31` followed by `7`.
        let mut chunks = vec![31u32; 1000];
        chunks.push(7);
        for (step, want) in [(31i32, 121 + 1000 * 31 + 7), (-32i32, 58 - (1000 * 31 + 7))] {
            let (data, end) = quant_step_bits(0, step, &chunks, 0, false);
            let mut b = Bits::<false> { data: &data, pos: 0, end };
            assert_eq!(decode_quant_step(&mut b), Ok(want));
        }
    }
}
