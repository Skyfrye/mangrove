//! `LARP_XMA_CHECK=1` (off by default; costs the decoding thread more than twice its time):
//! every frame the title's voices have decoded is decoded by both ways of the decoder, the plain
//! one and the quick one (`LARP_XMA_FAST`), and the samples are compared.
//!
//! Each voice has two decoders, made alike when it starts, one always decoding the plain way and
//! one always the quick way, so each goes on from what it made itself. What is played is the one
//! the switch or the study word names, also where it changes inside a voice.
//!
//! The two ways round the transform differently, so a sample may be one step of 16 bits apart;
//! more than one is a fault. So is any difference in what a frame's read finds (where it starts,
//! how long it is, where the next one starts, its bits), in the number of samples, in whether the
//! frame is broken, or in a block as it goes to the title's ring: the title reads back nothing
//! that does not follow from these. After a fault in the read both decoders are given the bits
//! that are played, so that one fault is not counted again at every later frame.
//!
//! A line every 10 s and one at the exit, counted since the start; the first [`SAID_MOST`] faults
//! are said each, and written with the frame's packets, its bits and both decoders' states to a
//! file of its own: in `LARP_XMA_CHECK_DIR`, else beside the log ([`folder`]). Those files hold
//! the title's sound: they belong in no repository. The test `written_frames_again` decodes them
//! anew.

use std::fmt::{Display, Formatter};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use larp_formats::xma::{self, Decoder, FrameAt, PacketCursor};

/// The places of the two ways in every pair here.
const PLAIN: usize = 0;
const QUICK: usize = 1;
/// Faults said and written down each.
const SAID_MOST: u64 = 8;
const EVERY: Duration = Duration::from_secs(10);
/// Packets kept of a bad frame's input, from the one it starts in.
const PACKETS_KEPT: usize = 32;

/// Set once the check is on: the exit's line is said only then.
static STARTED: AtomicBool = AtomicBool::new(false);
static COUNTS: Counts = Counts::new();

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_XMA_CHECK").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "XMA check: every frame is decoded both ways and compared (LARP_XMA_CHECK=1; off by default); a line every {} s and \
                 at the exit, bad frames written to {}",
                EVERY.as_secs(),
                folder().map_or_else(|| "nowhere (LARP_XMA_CHECK_DIR is not set, nor a log's folder known)".to_owned(), |d| d.display().to_string())
            );
            STARTED.store(true, Relaxed);
            // SAFETY: registers a function with the host CRT's exit table; it runs before the
            // loader's own (registered earlier), while logging works.
            unsafe { atexit(at_exit) };
        }
        on
    })
}

unsafe extern "C" {
    fn atexit(f: extern "C" fn()) -> i32;
}

extern "C" fn at_exit() {
    end();
}

/// The last line, once: where the process is about to end, whichever way comes first.
pub(crate) fn end() {
    static SAID: std::sync::Once = std::sync::Once::new();
    if STARTED.load(Relaxed) {
        SAID.call_once(|| tracing::info!("{} (at the exit)", COUNTS.line()));
    }
}

/// From the decoding thread, after each pass.
pub(super) fn tick(last: &mut Instant) {
    if STARTED.load(Relaxed) && last.elapsed() >= EVERY {
        *last = Instant::now();
        tracing::info!("{}", COUNTS.line());
    }
}

/// Where bad frames are written: `LARP_XMA_CHECK_DIR`; else the folder of a bench run or of the
/// crash log, where the game's log is; else the title's data.
fn folder() -> Option<PathBuf> {
    let given = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    given("LARP_XMA_CHECK_DIR")
        .or_else(|| given("LARP_BENCH_DIR"))
        .or_else(|| given("LARP_CRASH_LOG").and_then(|f| f.parent().map(PathBuf::from)).filter(|d| !d.as_os_str().is_empty()))
        .or_else(|| given("LARP_DATA_DIR"))
}

/// Since the start; pairs are of mono and of stereo frames.
struct Counts {
    frames: [AtomicU64; 2],
    /// Frames with a sample more than one step apart.
    apart: [AtomicU64; 2],
    samples: AtomicU64,
    /// Samples one step apart.
    one_step: AtomicU64,
    /// The largest difference of two samples.
    largest: AtomicU64,
    /// Frames the two ways read differently, gave another number of samples for, or did not both
    /// find whole or both broken; and those both found broken.
    read: AtomicU64,
    length: AtomicU64,
    error: AtomicU64,
    broken: AtomicU64,
    /// Overlaps given out after a voice's last frame, and those with a sample more than one step
    /// apart.
    tails: AtomicU64,
    tails_apart: AtomicU64,
    /// Blocks put into rings, and those that differ.
    blocks: AtomicU64,
    blocks_apart: AtomicU64,
    /// Reads made again because the title wrote the input between the two.
    written_over: AtomicU64,
    /// Faults of any kind.
    bad: AtomicU64,
}

impl Counts {
    const fn new() -> Counts {
        Counts {
            frames: [const { AtomicU64::new(0) }; 2],
            apart: [const { AtomicU64::new(0) }; 2],
            samples: AtomicU64::new(0),
            one_step: AtomicU64::new(0),
            largest: AtomicU64::new(0),
            read: AtomicU64::new(0),
            length: AtomicU64::new(0),
            error: AtomicU64::new(0),
            broken: AtomicU64::new(0),
            tails: AtomicU64::new(0),
            tails_apart: AtomicU64::new(0),
            blocks: AtomicU64::new(0),
            blocks_apart: AtomicU64::new(0),
            written_over: AtomicU64::new(0),
            bad: AtomicU64::new(0),
        }
    }

    fn line(&self) -> String {
        let n = |count: &AtomicU64| count.load(Relaxed);
        let ([mono, stereo], [mono_bad, stereo_bad]) = (self.frames.each_ref().map(n), self.apart.each_ref().map(n));
        let verdict = match (n(&self.bad), mono + stereo) {
            (0, 0) => "nothing decoded yet".to_owned(),
            (0, _) => "OK".to_owned(),
            (bad, _) => format!("BAD, {bad} faults"),
        };
        format!(
            "XMA check: {verdict}. Since the start {mono} mono and {stereo} stereo frames decoded both ways; more than one step apart: \
             {mono_bad} mono, {stereo_bad} stereo; the largest difference {} ({} of {} samples one step apart); the two ways disagree about \
             the read (start, length, next frame, bits) in {} frames, the number of samples in {}, an error in {} (both found {} frames \
             broken); tails after a last frame {}, {} apart; blocks to the title's rings {}, {} different; {} reads made again, the title \
             having written the input between them",
            n(&self.largest),
            n(&self.one_step),
            n(&self.samples),
            n(&self.read),
            n(&self.length),
            n(&self.error),
            n(&self.broken),
            n(&self.tails),
            n(&self.tails_apart),
            n(&self.blocks),
            n(&self.blocks_apart),
            n(&self.written_over),
        )
    }
}

/// What a voice is at when it reads a frame.
pub(super) struct Facts {
    pub channels: usize,
    pub rate: u32,
    /// The frame's and the output block's number in the voice, from 1.
    pub frame: u32,
    pub block: usize,
    /// The bit of the input the frame is read at.
    pub at: usize,
    /// Samples a channel still to be dropped.
    pub skip: usize,
    /// The voice's context.
    pub words: [u32; 16],
}

impl Display for Facts {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let w = &self.words;
        let input = (w[4] >> 31) as usize;
        write!(
            f,
            "{} channels at {} Hz, frame {} of the voice, for its block {}; skip {} samples a channel, loops left {} (bits {} to {}, start \
             skip {}, end subframe {}); input {input} of {} packets, bit {}",
            self.channels,
            self.rate,
            self.frame,
            self.block,
            self.skip,
            (w[0] >> 12) & 0xff,
            w[3] & 0x3ff_ffff,
            w[4] & 0x3ff_ffff,
            (w[1] >> 17) & 7,
            (w[1] >> 12) & 3,
            w[input] & 0xfff,
            self.at,
        )
    }
}

/// How two runs of samples differ.
#[derive(Default)]
struct Apart {
    one_step: u64,
    more: u64,
    /// The first sample more than one step apart, and the one furthest apart, and by how much.
    first: Option<usize>,
    worst: usize,
    by: u32,
}

fn apart(plain: &[i16], quick: &[i16]) -> Apart {
    let mut found = Apart::default();
    for (i, (&a, &b)) in plain.iter().zip(quick).enumerate() {
        let by = (i32::from(a) - i32::from(b)).unsigned_abs();
        found.one_step += u64::from(by == 1);
        if by > 1 {
            found.more += 1;
            found.first.get_or_insert(i);
        }
        if by > found.by {
            (found.worst, found.by) = (i, by);
        }
    }
    found
}

/// A voice's frames decoded both ways.
pub(super) struct Check {
    /// The voice's context.
    index: u32,
    counts: &'static Counts,
    folder: Option<PathBuf>,
    /// Made at the first frame.
    decoders: Option<[Decoder; 2]>,
    /// The bits of the frame at hand, as each way read them.
    bits: [Vec<u8>; 2],
    pcm: [Vec<i16>; 2],
    /// A fault put in on purpose.
    #[cfg(test)]
    spoil: Option<tests::Spoil>,
}

impl Check {
    /// For a voice that starts; `None` with the switch off.
    pub(super) fn new(index: u32) -> Option<Box<Check>> {
        on().then(|| Box::new(Check::with(index, &COUNTS, folder())))
    }

    fn with(index: u32, counts: &'static Counts, folder: Option<PathBuf>) -> Check {
        Check {
            index,
            counts,
            folder,
            decoders: None,
            bits: Default::default(),
            pcm: Default::default(),
            #[cfg(test)]
            spoil: None,
        }
    }

    /// Reads the frame at bit `facts.at` of `data` both ways, from the same `cursor`; the read
    /// that is played, its bits in `bits`.
    pub(super) fn read(&mut self, facts: &Facts, data: &[u8], cursor: &mut PacketCursor, bits: &mut Vec<u8>, quick: bool) -> Option<FrameAt> {
        let before = *cursor;
        let plainly = |cursor: &mut PacketCursor, bits: &mut Vec<u8>| {
            let frame = xma::read_frame_with_cursor(data, facts.at, cursor)?;
            *bits = frame.data;
            Some(FrameAt { bits: frame.bits, start: frame.start, next: frame.next })
        };
        let played = usize::from(quick);
        let mut tries = 0;
        self.pcm.iter_mut().for_each(Vec::clear);
        let (frames, cursors, fault) = loop {
            let mut cursors = [before; 2];
            self.bits.iter_mut().for_each(Vec::clear);
            #[cfg_attr(not(test), expect(unused_mut))]
            let mut frames = [
                plainly(&mut cursors[PLAIN], &mut self.bits[PLAIN]),
                xma::read_frame_into(data, facts.at, &mut cursors[QUICK], &mut self.bits[QUICK]),
            ];
            #[cfg(test)]
            self.spoil_read(facts, tries, &mut frames);
            // (The quick way leaves zeros after the bits.)
            let len = frames[PLAIN].map_or(0, |f| f.bits.div_ceil(8));
            let same_bits = frames[PLAIN].is_none()
                || self.bits[QUICK].get(..len) == Some(&self.bits[PLAIN][..]) && self.bits[QUICK][len..].iter().all(|&b| b == 0);
            if frames[PLAIN] == frames[QUICK] && cursors[PLAIN] == cursors[QUICK] && same_bits {
                break (frames, cursors, None);
            }
            // The input is the title's memory: did it change between the two reads? (Eight times
            // over is no accident.)
            let (mut again, mut cursor) = (Vec::new(), before);
            let still = plainly(&mut cursor, &mut again);
            if still == frames[PLAIN] && cursor == cursors[PLAIN] && (still.is_none() || again == self.bits[PLAIN]) || tries == 8 {
                let fault = format!(
                    "the reads disagree: plain {:?}, quick {:?}; the packet's place {}, the bits {}",
                    frames[PLAIN],
                    frames[QUICK],
                    if cursors[PLAIN] == cursors[QUICK] { "the same" } else { "different" },
                    if same_bits { "the same" } else { "different" }
                );
                break (frames, cursors, Some(fault));
            }
            tries += 1;
            self.counts.written_over.fetch_add(1, Relaxed);
        };
        if let Some(fault) = fault {
            self.counts.read.fetch_add(1, Relaxed);
            let states = self.decoders.as_ref().map(|d| d.each_ref().map(Decoder::state));
            self.fault(facts, data, &fault, frames[played].map_or(0, |f| f.bits), states);
            // Both go on from what is played.
            let mut played_bits = self.bits[played].clone();
            if !quick {
                played_bits.extend([0; 8]);
            }
            self.bits[1 - played] = played_bits;
        }
        *cursor = cursors[played];
        bits.clone_from(&self.bits[played]);
        frames[played]
    }

    /// Decodes the frame last read (`bits` long) by both decoders; the samples that are played go
    /// to `out`.
    pub(super) fn decode(&mut self, facts: &Facts, data: &[u8], bits: usize, out: &mut Vec<i16>, quick: bool) -> Result<(), xma::Error> {
        let decoders = self.decoders.get_or_insert_with(|| {
            let mut both = [Decoder::new(facts.channels, facts.rate), Decoder::new(facts.channels, facts.rate)];
            both[QUICK].set_fast(true);
            both
        });
        let before = decoders.clone();
        #[cfg_attr(not(test), expect(unused_mut))]
        let mut results = std::array::from_fn::<_, 2, _>(|way| {
            self.pcm[way].clear();
            decoders[way].decode(&self.bits[way], bits, &mut self.pcm[way])
        });
        let stereo = usize::from(decoders[PLAIN].channels() == 2);
        #[cfg(test)]
        self.spoil_decoded(facts, &mut results);
        self.counts.frames[stereo].fetch_add(1, Relaxed);
        let mut faults = Vec::new();
        if results[PLAIN] != results[QUICK] {
            self.counts.error.fetch_add(1, Relaxed);
            faults.push(format!("an error: plain {:?}, quick {:?}", results[PLAIN], results[QUICK]));
        } else if results[PLAIN].is_err() {
            self.counts.broken.fetch_add(1, Relaxed);
        }
        if self.compare(1 + stereo, &mut faults) {
            self.counts.apart[stereo].fetch_add(1, Relaxed);
        }
        if !faults.is_empty() {
            self.fault(facts, data, &faults.join("; "), bits, Some(before.each_ref().map(Decoder::state)));
        }
        let played = usize::from(quick);
        std::mem::swap(out, &mut self.pcm[played]);
        results[played]
    }

    /// The overlap after the last frame, from both decoders; the one that is played goes to
    /// `out`. Nothing where no frame was decoded.
    pub(super) fn flush(&mut self, facts: &Facts, out: &mut Vec<i16>, quick: bool) {
        let Some(decoders) = &mut self.decoders else { return };
        let states = decoders.each_ref().map(Decoder::state);
        for (decoder, pcm) in decoders.iter_mut().zip(&mut self.pcm) {
            pcm.clear();
            decoder.flush(pcm);
        }
        let channels = decoders[PLAIN].channels();
        self.counts.tails.fetch_add(1, Relaxed);
        let mut faults = Vec::new();
        if self.compare(channels, &mut faults) {
            self.counts.tails_apart.fetch_add(1, Relaxed);
        }
        if !faults.is_empty() {
            self.fault(facts, &[], &format!("the tail after the last frame: {}", faults.join("; ")), 0, Some(states));
        }
        std::mem::swap(out, &mut self.pcm[usize::from(quick)]);
    }

    /// One block was put into the voice's ring, `same` by both ways or not.
    pub(super) fn block(&self, same: bool) {
        self.counts.blocks.fetch_add(1, Relaxed);
        if !same {
            self.counts.blocks_apart.fetch_add(1, Relaxed);
            let n = self.counts.bad.fetch_add(1, Relaxed) + 1;
            if n <= SAID_MOST {
                tracing::warn!("XMA check: fault {n}: voice {}: a block's samples were put into the ring differently by the two ways", self.index);
            }
        }
    }

    /// Compares the samples of both ways, said in `faults` where they differ too much; whether
    /// any is more than one step apart.
    fn compare(&self, channels: usize, faults: &mut Vec<String>) -> bool {
        let [plain, quick] = &self.pcm;
        let c = self.counts;
        if plain.len() != quick.len() {
            c.length.fetch_add(1, Relaxed);
            faults.push(format!("the number of samples: plain {}, quick {}", plain.len(), quick.len()));
        }
        let found = apart(plain, quick);
        c.samples.fetch_add(plain.len().min(quick.len()) as u64, Relaxed);
        c.one_step.fetch_add(found.one_step, Relaxed);
        c.largest.fetch_max(found.by.into(), Relaxed);
        let Some(first) = found.first else { return false };
        let at = |i: usize| format!("sample {} of channel {} (plain {}, quick {})", i / channels, i % channels, plain[i], quick[i]);
        faults.push(format!("{} samples more than one step apart, the first {}, the furthest {}", found.more, at(first), at(found.worst)));
        true
    }

    /// Counts a fault; the first few are said and written down.
    fn fault(&self, facts: &Facts, data: &[u8], what: &str, bits: usize, states: Option<[Vec<u8>; 2]>) {
        let n = self.counts.bad.fetch_add(1, Relaxed) + 1;
        if n > SAID_MOST {
            return;
        }
        let what = format!("voice {}, {facts}: {what}", self.index);
        let file = self.write_down(n, facts, data, &what, bits, states);
        tracing::warn!("XMA check: fault {n}: {what}; {file}");
    }

    /// A bad frame as a file of named pieces, each its name in 8 bytes, its length in 4 and its
    /// bytes; what the log says of it.
    fn write_down(&self, n: u64, facts: &Facts, data: &[u8], what: &str, bits: usize, states: Option<[Vec<u8>; 2]>) -> String {
        let Some(folder) = &self.folder else { return "not written down (LARP_XMA_CHECK_DIR is not set)".to_owned() };
        let first = facts.at / (xma::PACKET_BYTES * 8) * xma::PACKET_BYTES;
        let packets = data.get(first..data.len().min(first + PACKETS_KEPT * xma::PACKET_BYTES)).unwrap_or(&[]);
        let words = |words: &[u32]| words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let samples = |way: usize| self.pcm[way].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>();
        let [plain_state, quick_state] = states.unwrap_or_default();
        let mut file = Vec::new();
        for (name, bytes) in [
            ("what", what.as_bytes().to_vec()),
            // Channels, Hz, the frame's bits, the bit it was read at, the bit `packets` starts at.
            ("numbers", words(&[facts.channels as u32, facts.rate, bits as u32, facts.at as u32, first as u32 * 8])),
            ("context", words(&facts.words)),
            ("packets", packets.to_vec()),
            ("bits.p", self.bits[PLAIN].clone()),
            ("bits.q", self.bits[QUICK].clone()),
            ("state.p", plain_state),
            ("state.q", quick_state),
            ("pcm.p", samples(PLAIN)),
            ("pcm.q", samples(QUICK)),
        ] {
            let mut tag = [b' '; 8];
            tag[..name.len()].copy_from_slice(name.as_bytes());
            file.extend(tag);
            file.extend((bytes.len() as u32).to_le_bytes());
            file.extend(bytes);
        }
        let path = folder.join(format!("xma-bad-{}-{n}.bin", std::process::id()));
        match std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&path, file)) {
            Ok(()) => format!("written to {}", path.display()),
            Err(e) => format!("not written to {}: {e}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests;
