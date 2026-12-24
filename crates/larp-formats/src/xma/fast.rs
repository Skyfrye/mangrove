//! The decoder's quick ways (`Decoder::set_fast`): the same frames, the same order of work, with
//! what used to be worked out again for every block made once:
//!
//! - a frame's bits gathered from its packets in whole words, not one at a time ([`gather`]);
//! - the prefix codes looked up by their first bits ([`Lookup`]), not searched for;
//! - the inverse transform with its angles in tables and a radix-4 transform in single precision
//!   ([`imdct_half`]) where every block called the C library's `sin` and `cos` twice for each
//!   pair of samples and ran a radix-2 transform in double precision;
//! - the bands' factors (`10^(x/20)`) from a table filled by the same `powf`;
//! - window and rounding to 16 bits eight samples at a time.
//!
//! Everything up to the transform gives the same bits as the plain way. The transform differs by
//! single against double precision: a few parts in ten million of the block's loudest sample,
//! far under half a step of the 16-bit output. The eight-lane forms (AVX2, asked of the processor
//! once) do the same operations in the same order as the plain loops, so both give the same bits.

use std::sync::OnceLock;

use super::{FRAME_SAMPLES, HEADER_BITS, PACKET_BITS, packet};

// The frame's bits.

/// Bytes of zeros kept after a gathered frame, so that a read of eight bytes at any of its bits
/// stays inside.
pub(super) const PAD: usize = 8;

/// The 64 bits from bit `pos` on; zeros past the end.
#[inline(always)]
fn word_at(data: &[u8], pos: usize) -> u64 {
    let byte = pos / 8;
    let v = match data.get(byte..byte + 8) {
        Some(b) => u64::from_be_bytes(b.try_into().expect("eight bytes")),
        None => {
            let mut b = [0u8; 8];
            let left = data.get(byte..).unwrap_or(&[]);
            b[..left.len()].copy_from_slice(left);
            u64::from_be_bytes(b)
        }
    };
    v << (pos % 8)
}

/// The 32 bits from bit `pos` on; zeros past the end.
#[inline(always)]
pub(super) fn peek32(data: &[u8], pos: usize) -> u32 {
    // At most seven bits are shifted out of the eight bytes, so 57 are left.
    (word_at(data, pos) >> 32) as u32
}

/// `bits` bits of the stream from bit `start` on into `out` (cleared, [`PAD`] zero bytes after
/// them), jumping packet headers and other streams' packets as `Cursor::bit` does; the bit after
/// the last one, or `None` where `Cursor::bit` runs out of data.
pub(super) fn gather(data: &[u8], start: usize, bits: usize, out: &mut Vec<u8>) -> Option<usize> {
    out.clear();
    out.resize(bits.div_ceil(8) + PAD, 0);
    let mut pos = start;
    let mut at = 0;
    while at < bits {
        if pos.is_multiple_of(PACKET_BITS) {
            let previous = pos / PACKET_BITS;
            if previous > 0 {
                let skip = packet(data, previous - 1)?.skip as usize;
                pos = (previous + skip) * PACKET_BITS;
            }
            pos += HEADER_BITS;
        }
        // What is left of this packet in one go.
        let run = (bits - at).min(PACKET_BITS - pos % PACKET_BITS);
        if pos + run > data.len() * 8 {
            return None;
        }
        let mut done = 0;
        while done < run {
            let n = (run - done).min(56);
            let v = word_at(data, pos + done) >> (64 - n) << (64 - n);
            // Up to seven bits of the first byte are there already: 7 + 56 fit the word.
            let to = at + done;
            let slot: &mut [u8; 8] = (&mut out[to / 8..to / 8 + 8]).try_into().expect("eight bytes");
            *slot = (u64::from_be_bytes(*slot) | v >> (to % 8)).to_be_bytes();
            done += n;
        }
        at += run;
        pos += run;
    }
    Some(pos)
}

// Prefix codes.

/// How many of a code's first bits the table is asked by.
const FIRST: u32 = 9;

/// What the first bits of a code say: its symbol and length where they name one code alone, else
/// which codes begin with them.
pub(super) struct Lookup {
    /// `symbol << 8 | length`, or `first << 8 | last << 20` with a length of 0.
    by_first: Box<[u32; 1 << FIRST]>,
}

impl Lookup {
    /// `find` gives the index of a code from 32 bits of the stream, `code` its length and symbol.
    pub(super) fn new(find: impl Fn(u32) -> usize, code: impl Fn(usize) -> (u8, i32)) -> Lookup {
        let mut by_first = Box::new([0u32; 1 << FIRST]);
        for (first, entry) in by_first.iter_mut().enumerate() {
            let low = (first as u32) << (32 - FIRST);
            let (a, b) = (find(low), find(low | (u32::MAX >> FIRST)));
            *entry = if a == b {
                let (length, symbol) = code(a);
                (symbol as u32) << 8 | u32::from(length)
            } else {
                (a as u32) << 8 | (b as u32) << 20
            };
        }
        Lookup { by_first }
    }

    /// The code the stream's next 32 bits begin with: `Ok` its symbol and length, `Err` the range
    /// of codes it is among.
    #[inline(always)]
    pub(super) fn find(&self, next: u32) -> Result<(i32, usize), (usize, usize)> {
        let entry = self.by_first[(next >> (32 - FIRST)) as usize];
        if entry & 0xff != 0 {
            Ok((entry as i32 >> 8, (entry & 0xff) as usize))
        } else {
            Err(((entry >> 8 & 0xfff) as usize, (entry >> 20) as usize))
        }
    }
}

// The bands' factors.

/// The exponents the table holds, from `-LOWEST` on.
const LOWEST: i32 = 256;
const FACTORS: usize = 768;

/// `10^(exp / 20)`, as `powf` gives it.
#[inline]
pub(super) fn factor(exp: i32) -> f32 {
    static TABLE: OnceLock<Box<[f32]>> = OnceLock::new();
    let table = TABLE.get_or_init(|| (0..FACTORS).map(|i| powf(i as i32 - LOWEST)).collect());
    match table.get(exp.wrapping_add(LOWEST) as usize) {
        Some(&f) => f,
        None => powf(exp),
    }
}

fn powf(exp: i32) -> f32 {
    10f32.powf(exp as f32 / 20.0)
}

// The inverse transform.

/// Points of the longest block's transform.
const MOST: usize = FRAME_SAMPLES / 2;

#[repr(C, align(32))]
#[derive(Clone)]
struct Wave {
    re: [f32; MOST],
    im: [f32; MOST],
}

impl Wave {
    const ZERO: Wave = Wave { re: [0.0; MOST], im: [0.0; MOST] };
}

/// The angles of one radix-4 stage by place in the quarter: `w`, `w^2`, `w^3`, real then
/// imaginary parts.
type Turns = [[f32; MOST / 4]; 6];

/// Everything a block length's transform needs besides its samples.
pub(super) struct Plan {
    /// Complex points: half the block's length.
    points: usize,
    /// Angles before and after the complex transform; the latter carry the output's scale.
    before: Wave,
    after: Wave,
    /// The stages of stride 1, 4 and 16. (The one of stride 64 turns nothing.)
    stages: [Turns; 3],
}

impl Plan {
    fn new(points: usize) -> Plan {
        use std::f64::consts::PI;
        let n = 2 * points;
        // Output in [-1, 1] for 16-bit streams (`Decoder::subframe`).
        let scale = f64::from(2.0 / n as f32 / 32768.0);
        let (mut before, mut after) = (Wave::ZERO, Wave::ZERO);
        for k in 0..points {
            let (s, c) = (-PI * k as f64 / n as f64).sin_cos();
            (before.re[k], before.im[k]) = (c as f32, s as f32);
            let (s, c) = (-PI * (4 * k + 1) as f64 / (4 * n) as f64).sin_cos();
            (after.re[k], after.im[k]) = ((c * scale) as f32, (s * scale) as f32);
        }
        let mut stages = [[[0f32; MOST / 4]; 6]; 3];
        for (stage, stride) in stages.iter_mut().zip([1, 4, 16]) {
            // The transform's length at this stage.
            let length = points / stride;
            for i in 0..points / 4 {
                for turn in 0..3 {
                    let angle = -2.0 * PI * ((turn + 1) * (i / stride)) as f64 / length as f64;
                    let (s, c) = angle.sin_cos();
                    (stage[2 * turn][i], stage[2 * turn + 1][i]) = (c as f32, s as f32);
                }
            }
        }
        Plan { points, before, after, stages }
    }
}

/// The plan for blocks of `len` samples (128, 256 or 512).
pub(super) fn plan(len: usize) -> &'static Plan {
    static PLANS: OnceLock<Box<[Plan; 3]>> = OnceLock::new();
    let plans = PLANS.get_or_init(|| Box::new([Plan::new(64), Plan::new(128), Plan::new(256)]));
    &plans[super::log2(len) as usize - 7]
}

/// Whether the processor has AVX2 (and Windows keeps its registers).
fn wide() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    return false;
}

/// `super::imdct_half` with the scale of 16-bit streams (`2 / len / 32768`).
///
/// The complex transform is the self-sorting (Stockham) one: each stage reads the quarters of
/// one buffer side by side and writes the other, so no bits are reversed and every load is eight
/// neighbours. 256 points are four radix-4 stages, 64 are three, 128 three and one of radix 2.
pub(super) fn imdct_half(plan: &Plan, input: &[f32], out: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    if wide() {
        // SAFETY: the processor has AVX2.
        return unsafe { eight::imdct_half(plan, input, out) };
    }
    plain::imdct_half(plan, input, out);
}

/// `super::window_overlap`.
pub(super) fn window_overlap(block: &mut [f32], window: &[f32]) {
    #[cfg(target_arch = "x86_64")]
    if wide() {
        // SAFETY: the processor has AVX2.
        return unsafe { eight::window_overlap(block, window) };
    }
    super::window_overlap(block, window);
}

/// `super::to_i16` of a frame's samples, one channel or two in turns, after what `out` holds.
pub(super) fn to_pcm(first: &[f32; FRAME_SAMPLES], second: Option<&[f32; FRAME_SAMPLES]>, out: &mut Vec<i16>) {
    let at = out.len();
    out.resize(at + FRAME_SAMPLES * if second.is_some() { 2 } else { 1 }, 0);
    let out = &mut out[at..];
    #[cfg(target_arch = "x86_64")]
    if wide() {
        // SAFETY: the processor has AVX2.
        return unsafe { eight::to_pcm(first, second, out) };
    }
    plain::to_pcm(first, second, out);
}

/// The transform and the rounding, a lane at a time.
mod plain {
    use super::{FRAME_SAMPLES, MOST, Plan, Turns, Wave};

    /// One radix-4 stage of stride `S`, `x` to `y`; `turns`: `None` where every angle is 0.
    fn stage<const S: usize>(points: usize, x: &Wave, y: &mut Wave, turns: Option<&Turns>) {
        let quarter = points / 4;
        for i in 0..quarter {
            let at = |k: usize| (x.re[i + k * quarter], x.im[i + k * quarter]);
            let (a, b, c, d) = (at(0), at(1), at(2), at(3));
            let (ac, a_c) = ((a.0 + c.0, a.1 + c.1), (a.0 - c.0, a.1 - c.1));
            let (bd, b_d) = ((b.0 + d.0, b.1 + d.1), (b.0 - d.0, b.1 - d.1));
            let mut put = |k: usize, v: (f32, f32)| {
                let to = 4 * (i - i % S) + k * S + i % S;
                (y.re[to], y.im[to]) = v;
            };
            let turned = |k: usize, v: (f32, f32)| match turns {
                Some(t) => {
                    let (c, s) = (t[2 * k - 2][i], t[2 * k - 1][i]);
                    (v.0 * c - v.1 * s, v.0 * s + v.1 * c)
                }
                None => v,
            };
            put(0, (ac.0 + bd.0, ac.1 + bd.1));
            put(1, turned(1, (a_c.0 + b_d.1, a_c.1 - b_d.0)));
            put(2, turned(2, (ac.0 - bd.0, ac.1 - bd.1)));
            put(3, turned(3, (a_c.0 - b_d.1, a_c.1 + b_d.0)));
        }
    }

    pub(super) fn imdct_half(plan: &Plan, input: &[f32], out: &mut [f32]) {
        let m = plan.points;
        assert!(m <= MOST && input.len() == 2 * m && out.len() == 2 * m);
        let (mut x, mut y) = (Wave::ZERO, Wave::ZERO);
        for k in 0..m {
            let (a, b) = (input[2 * k], input[2 * m - 1 - 2 * k]);
            let (c, s) = (plan.before.re[k], plan.before.im[k]);
            (x.re[k], x.im[k]) = (a * c - b * s, a * s + b * c);
        }
        stage::<1>(m, &x, &mut y, Some(&plan.stages[0]));
        stage::<4>(m, &y, &mut x, Some(&plan.stages[1]));
        let done = match m {
            64 => {
                stage::<16>(m, &x, &mut y, None);
                &y
            }
            128 => {
                stage::<16>(m, &x, &mut y, Some(&plan.stages[2]));
                for q in 0..64 {
                    (x.re[q], x.re[q + 64]) = (y.re[q] + y.re[q + 64], y.re[q] - y.re[q + 64]);
                    (x.im[q], x.im[q + 64]) = (y.im[q] + y.im[q + 64], y.im[q] - y.im[q + 64]);
                }
                &x
            }
            _ => {
                stage::<16>(m, &x, &mut y, Some(&plan.stages[2]));
                stage::<64>(m, &y, &mut x, None);
                &x
            }
        };
        for k in 0..m {
            let (c, s) = (plan.after.re[k], plan.after.im[k]);
            out[2 * m - 1 - 2 * k] = done.re[k] * c - done.im[k] * s;
            out[2 * k] = -(done.re[k] * s + done.im[k] * c);
        }
    }

    pub(super) fn to_pcm(first: &[f32; FRAME_SAMPLES], second: Option<&[f32; FRAME_SAMPLES]>, out: &mut [i16]) {
        match second {
            Some(second) => {
                for (o, (&l, &r)) in out.as_chunks_mut::<2>().0.iter_mut().zip(first.iter().zip(second)) {
                    *o = [super::super::to_i16(l), super::super::to_i16(r)];
                }
            }
            None => {
                for (o, &v) in out.iter_mut().zip(first) {
                    *o = super::super::to_i16(v);
                }
            }
        }
    }
}

/// The same, eight lanes at a time.
#[cfg(target_arch = "x86_64")]
mod eight {
    use core::arch::x86_64::*;

    use super::{FRAME_SAMPLES, MOST, Plan, Turns, Wave};

    #[target_feature(enable = "avx2")]
    #[inline]
    fn reversed(v: __m256) -> __m256 {
        _mm256_permutevar8x32_ps(v, _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0))
    }

    /// One part (real or imaginary) of a stage's four outputs for eight places of the quarter
    /// from `i` on, where a stage of stride `S` puts them.
    ///
    /// # Safety
    /// `to` is a buffer of [`MOST`] floats, `i + 8` at most the quarter, `S` 1, 4, 16 or 64.
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn put<const S: usize>(to: *mut f32, i: usize, [a, b, c, d]: [__m256; 4]) {
        // SAFETY: as asked of the caller: 4 * (i + 8) floats at most.
        unsafe {
            match S {
                1 => {
                    // Four neighbours are the four outputs of one place.
                    let (ab, ab2) = (_mm256_unpacklo_ps(a, b), _mm256_unpackhi_ps(a, b));
                    let (cd, cd2) = (_mm256_unpacklo_ps(c, d), _mm256_unpackhi_ps(c, d));
                    let (ab, ab2) = (_mm256_castps_pd(ab), _mm256_castps_pd(ab2));
                    let (cd, cd2) = (_mm256_castps_pd(cd), _mm256_castps_pd(cd2));
                    let p0 = _mm256_castpd_ps(_mm256_unpacklo_pd(ab, cd));
                    let p1 = _mm256_castpd_ps(_mm256_unpackhi_pd(ab, cd));
                    let p2 = _mm256_castpd_ps(_mm256_unpacklo_pd(ab2, cd2));
                    let p3 = _mm256_castpd_ps(_mm256_unpackhi_pd(ab2, cd2));
                    let to = to.add(4 * i);
                    _mm256_storeu_ps(to, _mm256_permute2f128_ps::<0x20>(p0, p1));
                    _mm256_storeu_ps(to.add(8), _mm256_permute2f128_ps::<0x20>(p2, p3));
                    _mm256_storeu_ps(to.add(16), _mm256_permute2f128_ps::<0x31>(p0, p1));
                    _mm256_storeu_ps(to.add(24), _mm256_permute2f128_ps::<0x31>(p2, p3));
                }
                4 => {
                    let to = to.add(4 * i);
                    _mm256_storeu_ps(to, _mm256_permute2f128_ps::<0x20>(a, b));
                    _mm256_storeu_ps(to.add(8), _mm256_permute2f128_ps::<0x20>(c, d));
                    _mm256_storeu_ps(to.add(16), _mm256_permute2f128_ps::<0x31>(a, b));
                    _mm256_storeu_ps(to.add(24), _mm256_permute2f128_ps::<0x31>(c, d));
                }
                _ => {
                    let to = to.add(4 * (i - i % S) + i % S);
                    _mm256_storeu_ps(to, a);
                    _mm256_storeu_ps(to.add(S), b);
                    _mm256_storeu_ps(to.add(2 * S), c);
                    _mm256_storeu_ps(to.add(3 * S), d);
                }
            }
        }
    }

    /// `super::plain::stage`.
    ///
    /// # Safety
    /// `points` is 64, 128 or 256, and `S` a stride with four times `S` at most `points`.
    #[target_feature(enable = "avx2")]
    unsafe fn stage<const S: usize>(points: usize, x: &Wave, y: &mut Wave, turns: Option<&Turns>) {
        let quarter = points / 4;
        // SAFETY: `i + 8 <= quarter <= MOST / 4`, so every load and store is inside the buffers.
        unsafe {
            for i in (0..quarter).step_by(8) {
                let re = |k: usize| _mm256_loadu_ps(x.re.as_ptr().add(i + k * quarter));
                let im = |k: usize| _mm256_loadu_ps(x.im.as_ptr().add(i + k * quarter));
                let (ar, ai, br, bi) = (re(0), im(0), re(1), im(1));
                let (cr, ci, dr, di) = (re(2), im(2), re(3), im(3));
                let (sr, si) = (_mm256_add_ps(ar, cr), _mm256_add_ps(ai, ci));
                let (er, ei) = (_mm256_sub_ps(ar, cr), _mm256_sub_ps(ai, ci));
                let (tr, ti) = (_mm256_add_ps(br, dr), _mm256_add_ps(bi, di));
                let (fr, fi) = (_mm256_sub_ps(br, dr), _mm256_sub_ps(bi, di));
                let mut r = [_mm256_add_ps(sr, tr), _mm256_add_ps(er, fi), _mm256_sub_ps(sr, tr), _mm256_sub_ps(er, fi)];
                let mut m = [_mm256_add_ps(si, ti), _mm256_sub_ps(ei, fr), _mm256_sub_ps(si, ti), _mm256_add_ps(ei, fr)];
                if let Some(t) = turns {
                    for k in 1..4 {
                        let c = _mm256_loadu_ps(t[2 * k - 2].as_ptr().add(i));
                        let s = _mm256_loadu_ps(t[2 * k - 1].as_ptr().add(i));
                        (r[k], m[k]) = (
                            _mm256_sub_ps(_mm256_mul_ps(r[k], c), _mm256_mul_ps(m[k], s)),
                            _mm256_add_ps(_mm256_mul_ps(r[k], s), _mm256_mul_ps(m[k], c)),
                        );
                    }
                }
                put::<S>(y.re.as_mut_ptr(), i, r);
                put::<S>(y.im.as_mut_ptr(), i, m);
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn imdct_half(plan: &Plan, input: &[f32], out: &mut [f32]) {
        let m = plan.points;
        assert!(matches!(m, 64 | 128 | MOST) && input.len() == 2 * m && out.len() == 2 * m);
        let (mut x, mut y) = (Wave::ZERO, Wave::ZERO);
        // SAFETY: `m` is a multiple of 16 and at most `MOST`; `input` and `out` hold `2 * m`
        // floats (asserted): the loads and stores below stay inside them and the buffers.
        unsafe {
            let from = input.as_ptr();
            for k in (0..m).step_by(8) {
                // The even samples from the front and the odd ones from the back.
                let (v0, v1) = (_mm256_loadu_ps(from.add(2 * k)), _mm256_loadu_ps(from.add(2 * k + 8)));
                let a = _mm256_castps_pd(_mm256_shuffle_ps::<0x88>(v0, v1));
                let a = _mm256_castpd_ps(_mm256_permute4x64_pd::<0xd8>(a));
                let back = from.add(2 * m - 16 - 2 * k);
                let (w0, w1) = (_mm256_loadu_ps(back), _mm256_loadu_ps(back.add(8)));
                let b = _mm256_castps_pd(_mm256_shuffle_ps::<0x77>(w1, w0));
                let b = _mm256_castpd_ps(_mm256_permute4x64_pd::<0x72>(b));
                let c = _mm256_loadu_ps(plan.before.re.as_ptr().add(k));
                let s = _mm256_loadu_ps(plan.before.im.as_ptr().add(k));
                _mm256_storeu_ps(x.re.as_mut_ptr().add(k), _mm256_sub_ps(_mm256_mul_ps(a, c), _mm256_mul_ps(b, s)));
                _mm256_storeu_ps(x.im.as_mut_ptr().add(k), _mm256_add_ps(_mm256_mul_ps(a, s), _mm256_mul_ps(b, c)));
            }
            stage::<1>(m, &x, &mut y, Some(&plan.stages[0]));
            stage::<4>(m, &y, &mut x, Some(&plan.stages[1]));
            let done = match m {
                64 => {
                    stage::<16>(m, &x, &mut y, None);
                    &y
                }
                128 => {
                    stage::<16>(m, &x, &mut y, Some(&plan.stages[2]));
                    for (from, to) in [(&y.re, &mut x.re), (&y.im, &mut x.im)] {
                        for q in (0..64).step_by(8) {
                            let (a, b) = (_mm256_loadu_ps(from.as_ptr().add(q)), _mm256_loadu_ps(from.as_ptr().add(q + 64)));
                            _mm256_storeu_ps(to.as_mut_ptr().add(q), _mm256_add_ps(a, b));
                            _mm256_storeu_ps(to.as_mut_ptr().add(q + 64), _mm256_sub_ps(a, b));
                        }
                    }
                    &x
                }
                _ => {
                    stage::<16>(m, &x, &mut y, Some(&plan.stages[2]));
                    stage::<64>(m, &y, &mut x, None);
                    &x
                }
            };
            let last = |k: usize| {
                let (r, i) = (_mm256_loadu_ps(done.re.as_ptr().add(k)), _mm256_loadu_ps(done.im.as_ptr().add(k)));
                let (c, s) = (_mm256_loadu_ps(plan.after.re.as_ptr().add(k)), _mm256_loadu_ps(plan.after.im.as_ptr().add(k)));
                let re = _mm256_sub_ps(_mm256_mul_ps(r, c), _mm256_mul_ps(i, s));
                let im = _mm256_add_ps(_mm256_mul_ps(r, s), _mm256_mul_ps(i, c));
                (re, _mm256_xor_ps(im, _mm256_set1_ps(-0.0)))
            };
            // Even places take the imaginary parts, odd ones the real parts from the back.
            let to = out.as_mut_ptr();
            let pairs = |to: *mut f32, even: __m256, odd: __m256| {
                let (l, h) = (_mm256_unpacklo_ps(even, odd), _mm256_unpackhi_ps(even, odd));
                _mm256_storeu_ps(to, _mm256_permute2f128_ps::<0x20>(l, h));
                _mm256_storeu_ps(to.add(8), _mm256_permute2f128_ps::<0x31>(l, h));
            };
            for k in (0..m / 2).step_by(8) {
                let mirror = m - 8 - k;
                let ((r0, i0), (r1, i1)) = (last(k), last(mirror));
                pairs(to.add(2 * k), i0, reversed(r1));
                pairs(to.add(2 * mirror), i1, reversed(r0));
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn window_overlap(block: &mut [f32], window: &[f32]) {
        let n = block.len();
        assert!(n.is_multiple_of(16) && window.len() >= n);
        // SAFETY: `k + 8 <= n / 2`, so both ends' loads and stores stay inside.
        unsafe {
            let (b, w) = (block.as_mut_ptr(), window.as_ptr());
            for k in (0..n / 2).step_by(8) {
                let (i, j) = (b.add(k), b.add(n - 8 - k));
                let (s0, s1) = (_mm256_loadu_ps(i), reversed(_mm256_loadu_ps(j)));
                let (wi, wj) = (_mm256_loadu_ps(w.add(k)), reversed(_mm256_loadu_ps(w.add(n - 8 - k))));
                _mm256_storeu_ps(i, _mm256_sub_ps(_mm256_mul_ps(s0, wj), _mm256_mul_ps(s1, wi)));
                _mm256_storeu_ps(j, reversed(_mm256_add_ps(_mm256_mul_ps(s0, wi), _mm256_mul_ps(s1, wj))));
            }
        }
    }

    /// Eight samples as `super::super::to_i16` rounds them (halves away from zero), a NaN as 0.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn rounded(v: __m256) -> __m256i {
        let v = _mm256_mul_ps(v, _mm256_set1_ps(32768.0));
        // The largest float under a half, with the sample's sign: cutting the sum off rounds.
        let sign = _mm256_and_ps(v, _mm256_set1_ps(-0.0));
        let half = _mm256_or_ps(sign, _mm256_set1_ps(0.499_999_97));
        let moved = _mm256_add_ps(v, half);
        let kept = _mm256_max_ps(_mm256_min_ps(moved, _mm256_set1_ps(32767.0)), _mm256_set1_ps(-32768.0));
        let number = _mm256_cmp_ps::<_CMP_ORD_Q>(v, v);
        _mm256_cvttps_epi32(_mm256_and_ps(kept, number))
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn to_pcm(first: &[f32; FRAME_SAMPLES], second: Option<&[f32; FRAME_SAMPLES]>, out: &mut [i16]) {
        assert_eq!(out.len(), FRAME_SAMPLES * if second.is_some() { 2 } else { 1 });
        // SAFETY: `k` stays 8 (two channels) or 16 (one) under a frame's samples, and `out` has
        // room for every channel's (asserted).
        unsafe {
            let to = out.as_mut_ptr();
            match second {
                Some(second) => {
                    for k in (0..FRAME_SAMPLES).step_by(8) {
                        let l = rounded(_mm256_loadu_ps(first.as_ptr().add(k)));
                        let r = rounded(_mm256_loadu_ps(second.as_ptr().add(k)));
                        let both = _mm256_blend_epi16::<0xaa>(l, _mm256_slli_epi32::<16>(r));
                        _mm256_storeu_si256(to.add(2 * k).cast(), both);
                    }
                }
                None => {
                    for k in (0..FRAME_SAMPLES).step_by(16) {
                        let a = rounded(_mm256_loadu_ps(first.as_ptr().add(k)));
                        let b = rounded(_mm256_loadu_ps(first.as_ptr().add(k + 8)));
                        let packed = _mm256_permute4x64_epi64::<0xd8>(_mm256_packs_epi32(a, b));
                        _mm256_storeu_si256(to.add(k).cast(), packed);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::{gather, plain, plan, to_pcm};

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// From -1 to 1.
        fn sample(&mut self) -> f32 {
            (self.next() >> 40) as f32 / (1u32 << 23) as f32 - 1.0
        }
    }

    /// A frame of random bits after its length: read as header, codes and values it is as often
    /// broken as whole.
    fn random_frame(random: &mut Random, bytes: usize) -> Vec<u8> {
        let mut data: Vec<u8> = (0..bytes).map(|_| random.next() as u8).collect();
        let bits = bytes * 8;
        data[0] = (bits >> 7) as u8;
        data[1] = (bits << 1) as u8 | (data[1] & 1);
        data
    }

    /// Both ways give the same frames, whole or broken, and leave the decoder the same.
    #[test]
    fn the_quick_way_decodes_the_same_frames() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let (mut whole, mut broken, mut steps, mut samples) = (0, 0, 0usize, 0usize);
        for stream in 0..48 {
            let channels = 1 + stream % 2;
            let rate = [24_000, 32_000, 44_100, 48_000][stream / 2 % 4];
            let mut slow = Decoder::new(channels, rate);
            let mut fast = Decoder::new(channels, rate);
            fast.set_fast(true);
            let mut before = 0f32;
            for _ in 0..30 {
                // Mostly a frame that is whole (tried on a copy), now and then whatever comes.
                let mut frame = random_frame(&mut random, 2400);
                if !random.next().is_multiple_of(8) {
                    for _ in 0..400 {
                        if slow.clone().decode(&frame, frame.len() * 8, &mut Vec::new()).is_ok() {
                            break;
                        }
                        frame = random_frame(&mut random, 2400);
                    }
                }
                let (mut a, mut b) = (Vec::new(), Vec::new());
                let bits = frame.len() * 8;
                let result = slow.decode(&frame, bits, &mut a);
                // (The quick way is also given room after the frame, as `gather` leaves it.)
                frame.extend([0; super::PAD]);
                assert_eq!(result, fast.decode(&frame, bits, &mut b));
                if result.is_ok() { whole += 1 } else { broken += 1 }
                let mut peak = 0f32;
                for c in 0..channels {
                    peak = slow.ch[c].out.iter().fold(peak, |m, v| m.max(v.abs()));
                    assert_eq!(slow.ch[c].coeffs, fast.ch[c].coeffs);
                    assert_eq!(slow.ch[c].saved_scale_factors, fast.ch[c].saved_scale_factors);
                    assert_eq!(slow.ch[c].prev_block_len, fast.ch[c].prev_block_len);
                }
                peak = peak.max(a.iter().fold(0f32, |m, &v| m.max(f32::from(v).abs() / 32768.0)));
                let most = 2e-6 * peak.max(before);
                before = peak;
                for c in 0..channels {
                    for (x, y) in slow.ch[c].out.iter().zip(&fast.ch[c].out) {
                        assert!((x - y).abs() <= most, "{x} {y}, most {most}");
                    }
                }
                assert_eq!(a.len(), b.len());
                for (&x, &y) in a.iter().zip(&b) {
                    let apart = (i32::from(x) - i32::from(y)).unsigned_abs();
                    assert!(apart as f32 <= 1.0 + most * 32768.0, "{x} {y}");
                    steps += apart as usize;
                }
                samples += a.len();
            }
        }
        println!("{whole} whole frames, {broken} broken; {steps} steps apart in {samples} samples");
        assert!(whole > 600 && broken > 20, "{whole} whole, {broken} broken");
        assert!(steps * 50 < samples, "{steps} steps apart in {samples} samples");
    }

    /// A decoder made anew from its state in the middle of a stream goes on as the first does.
    #[test]
    fn a_decoder_goes_on_from_its_state() {
        let mut random = Random(29);
        for (channels, fast) in [(1, false), (2, false), (1, true), (2, true)] {
            let mut one = Decoder::new(channels, 44_100);
            one.set_fast(fast);
            for _ in 0..12 {
                let frame = random_frame(&mut random, 2400);
                let state = one.state();
                let mut two = Decoder::from_state(channels, 44_100, &state).expect("a state");
                assert!(Decoder::from_state(channels, 44_100, &state[4..]).is_none());
                assert_eq!((two.fast, two.state()), (fast, state));
                let (mut a, mut b) = (Vec::new(), Vec::new());
                assert_eq!(one.decode(&frame, 2400 * 8, &mut a), two.decode(&frame, 2400 * 8, &mut b));
                assert_eq!(a, b);
                assert_eq!(one.state(), two.state());
            }
        }
    }

    /// The transform alone, every length, both forms against the double-precision one.
    #[test]
    fn the_transform_is_the_same_to_within_single_precision() {
        let mut random = Random(7);
        for len in [128usize, 256, 512] {
            for _ in 0..20 {
                let input: Vec<f32> = (0..len).map(|_| random.sample()).collect();
                let (mut a, mut b, mut c) = (vec![0f32; len], vec![0f32; len], vec![0f32; len]);
                super::super::imdct_half(&input, &mut a, 2.0 / len as f32 / 32768.0);
                super::imdct_half(plan(len), &input, &mut b);
                plain::imdct_half(plan(len), &input, &mut c);
                assert_eq!(b, c, "eight lanes against one");
                let peak = a.iter().fold(0f32, |m, v| m.max(v.abs()));
                for (x, y) in a.iter().zip(&b) {
                    assert!((x - y).abs() < 6e-7 * peak, "{len}: {x} {y}, peak {peak}");
                }
            }
        }
    }

    #[test]
    fn the_window_is_the_same() {
        let mut random = Random(11);
        for (len, window) in [128usize, 256, 512].into_iter().zip(windows()) {
            let mut a: Vec<f32> = (0..len).map(|_| random.sample()).collect();
            let mut b = a.clone();
            super::super::window_overlap(&mut a, window);
            super::window_overlap(&mut b, window);
            assert_eq!(a, b);
        }
    }

    #[test]
    fn samples_round_the_same() {
        let mut random = Random(13);
        let mut first = [0f32; FRAME_SAMPLES];
        let mut second = [0f32; FRAME_SAMPLES];
        for v in first.iter_mut().chain(&mut second) {
            *v = random.sample() * 1.1;
        }
        // Halves, the ends, past the ends, and what is no number.
        let edges = [
            0.5, -0.5, 1.5, -1.5, 2.5, -2.5, 0.499_999_97, -0.499_999_97, 0.0, -0.0, 32766.5, 32767.0, 32767.5, 32768.0,
            -32767.5, -32768.0, -32768.5, -32769.0, 1e9, -1e9,
        ];
        for (v, edge) in first.iter_mut().zip(edges) {
            *v = edge / 32768.0;
        }
        (second[0], second[1], second[2]) = (f32::NAN, f32::INFINITY, f32::NEG_INFINITY);
        let (mut one, mut two) = (vec![5i16], Vec::new());
        to_pcm(&first, None, &mut one);
        to_pcm(&first, Some(&second), &mut two);
        assert_eq!((one.len(), one[0], two.len()), (1 + FRAME_SAMPLES, 5, 2 * FRAME_SAMPLES));
        for i in 0..FRAME_SAMPLES {
            assert_eq!(one[1 + i], to_i16(first[i]), "{}", first[i] * 32768.0);
            assert_eq!([two[2 * i], two[2 * i + 1]], [to_i16(first[i]), to_i16(second[i])]);
        }
    }

    /// Frames gathered in whole words are the frames gathered bit by bit, with the same next
    /// start, and a stream cut anywhere ends both at the same frame.
    #[test]
    fn a_frame_is_gathered_the_same() {
        let mut random = Random(17);
        for lens in [&[700usize][..], &[333, 1200, 4000], &[20000, 150], &[16351, 17, 16353]] {
            let mut data = cursor_tests::stream(6, lens);
            for cut in 0..12 {
                if cut > 0 {
                    data.truncate(data.len() - 1 - random.next() as usize % 1500);
                }
                let mut at = HEADER_BITS + packet(&data, 0).unwrap().first_frame_bit as usize;
                let (mut one, mut two) = (PacketCursor::default(), PacketCursor::default());
                let mut out = vec![0xff; 40];
                loop {
                    let plain = read_frame_with_cursor(&data, at, &mut one);
                    let quick = read_frame_into(&data, at, &mut two, &mut out);
                    assert_eq!(plain.as_ref().map(|f| FrameAt { bits: f.bits, start: f.start, next: f.next }), quick);
                    assert_eq!(one, two);
                    let Some(frame) = plain else { break };
                    assert_eq!(out[..frame.data.len()], frame.data[..]);
                    assert_eq!(out[frame.data.len()..], [0; super::PAD]);
                    let Some(next) = frame.next else { break };
                    at = next;
                }
            }
        }
    }

    /// Random starts and lengths, over the packets' ends and other streams' packets.
    #[test]
    fn any_run_of_bits_is_gathered_the_same() {
        let mut random = Random(19);
        let mut data: Vec<u8> = (0..5 * PACKET_BYTES).map(|_| random.next() as u8).collect();
        for p in 0..5 {
            data[p * PACKET_BYTES + 3] = (p % 2) as u8;
        }
        for _ in 0..3000 {
            let start = random.next() as usize % (data.len() * 8);
            let bits = 1 + random.next() as usize % 0x7fff;
            let mut out = Vec::new();
            let end = gather(&data, start, bits, &mut out);
            let mut cursor = Cursor { data: &data, pos: start };
            let mut want = vec![0u8; bits.div_ceil(8) + super::PAD];
            let whole = (0..bits).try_for_each(|i| {
                want[i / 8] |= (cursor.bit()? as u8) << (7 - i % 8);
                Some(())
            });
            assert_eq!(end, whole.map(|()| cursor.pos), "{start} {bits}");
            if end.is_some() {
                assert_eq!(out, want);
            }
        }
    }

    /// `cargo test --release -p larp-formats xma -- --ignored --nocapture`: what a frame costs.
    #[test]
    #[ignore = "a timing"]
    fn what_a_frame_costs() {
        for channels in [1usize, 2] {
            let mut random = Random(23);
            let mut frames = Vec::new();
            while frames.len() < 64 {
                let mut frame = random_frame(&mut random, 2400);
                if Decoder::new(channels, 48_000).decode(&frame, 2400 * 8, &mut Vec::new()).is_ok() {
                    frame.extend([0; super::PAD]);
                    frames.push(frame);
                }
            }
            for round in 0..3 {
                for fast in [false, true] {
                    let mut decoder = Decoder::new(channels, 48_000);
                    decoder.set_fast(fast);
                    let mut out = Vec::new();
                    let start = std::time::Instant::now();
                    for frame in frames.iter().cycle().take(6400) {
                        out.clear();
                        let _ = std::hint::black_box(decoder.decode(frame, 2400 * 8, &mut out));
                    }
                    let us = start.elapsed().as_secs_f64() * 1e6 / 6400.0;
                    println!("round {round}, {channels} channels, quick {fast}: {us:.2} us a frame");
                }
            }
        }
        let data = cursor_tests::stream(8, &[3000, 2500]);
        for fast in [false, true] {
            let start = std::time::Instant::now();
            let (mut frames, mut out) = (0, Vec::new());
            for _ in 0..400 {
                let mut cursor = PacketCursor::default();
                let mut at = Some(HEADER_BITS + packet(&data, 0).unwrap().first_frame_bit as usize);
                while let Some(start) = at {
                    at = if fast {
                        read_frame_into(&data, start, &mut cursor, &mut out).and_then(|f| f.next)
                    } else {
                        read_frame_with_cursor(&data, start, &mut cursor).and_then(|f| f.next)
                    };
                    frames += 1;
                }
            }
            println!("a frame gathered, quick {fast}: {:.2} us", start.elapsed().as_secs_f64() * 1e6 / f64::from(frames));
        }
    }
}
