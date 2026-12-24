//! The check on made-up streams played through a voice's whole way ([`step`]): it finds nothing
//! where nothing is wrong, changes nothing that is played, and counts a fault put in on purpose.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::AtomicU32;

use super::super::{BLOCK_BYTES, Context, Taken, Trace, Voice, heap_alloc, heap_free, step};
use super::*;

/// What is done to the quick way's part of a frame, at one frame of the voice or at every one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wrong {
    /// A sample this far from the plain way's.
    Sample(usize, i16),
    /// A sample short.
    Length,
    Error,
    /// No next frame where there is one.
    Next,
    /// A bit of the frame read wrong.
    Bits,
    /// Not wrong: the input written over between the first two reads.
    WrittenOver,
}

#[derive(Clone, Copy)]
pub(super) struct Spoil {
    frame: Option<u32>,
    wrong: Wrong,
}

impl Check {
    fn wrong_at(&self, facts: &Facts) -> Option<Wrong> {
        self.spoil.filter(|s| s.frame.is_none_or(|f| f == facts.frame)).map(|s| s.wrong)
    }

    pub(super) fn spoil_read(&mut self, facts: &Facts, tries: u32, frames: &mut [Option<FrameAt>; 2]) {
        match self.wrong_at(facts) {
            Some(Wrong::Next) => frames[QUICK].as_mut().expect("a frame").next = None,
            Some(Wrong::Bits) => self.bits[QUICK][400] ^= 4,
            Some(Wrong::WrittenOver) if tries == 0 => self.bits[PLAIN][400] ^= 4,
            _ => {}
        }
    }

    pub(super) fn spoil_decoded(&mut self, facts: &Facts, results: &mut [Result<(), xma::Error>; 2]) {
        match self.wrong_at(facts) {
            Some(Wrong::Sample(at, by)) => self.pcm[QUICK][at] = self.pcm[PLAIN][at] + by,
            Some(Wrong::Length) => {
                self.pcm[QUICK].pop();
            }
            Some(Wrong::Error) => results[QUICK] = Err(xma::Error("on purpose")),
            _ => {}
        }
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

const FRAME_BYTES: usize = 1500;
const PACKET_BITS: usize = xma::PACKET_BYTES * 8;

fn put(data: &mut [u8], at: usize, value: u64, bits: usize) {
    for i in 0..bits {
        let (byte, bit) = ((at + i) / 8, 7 - (at + i) % 8);
        data[byte] = data[byte] & !(1 << bit) | (((value >> (bits - 1 - i)) & 1) as u8) << bit;
    }
}

/// A frame of random codes and values under a header of one block a channel, quiet enough that
/// nothing is clipped.
fn frame(random: &mut Random, channels: usize) -> Vec<u8> {
    let mut data: Vec<u8> = (0..FRAME_BYTES).map(|_| random.next() as u8).collect();
    let mut at = 0;
    let mut field = |value: u64, bits: usize| {
        put(&mut data, at, value, bits);
        at += bits;
    };
    field(FRAME_BYTES as u64 * 8, 15);
    // Blocks laid out alike, one a frame; for two channels no transform after decoding.
    field(0b10, 2);
    if channels == 2 {
        field(0, 1);
    }
    // Gain, no trims, no fill, the reserved bit.
    field(0, 8 + 1 + 1 + 1);
    if channels == 2 {
        // Middle and sides over all bands.
        field(0b001, 3);
    }
    // Every channel has values, all of them coded; 20 dB under the middle step.
    field(if channels == 2 { 0b11 } else { 0b1 }, channels);
    field(0, 1);
    field(-20i64 as u64 & 0x3f, 6);
    data
}

struct Stream {
    channels: usize,
    data: Vec<u8>,
    /// The bit each frame starts at.
    starts: Vec<usize>,
}

fn stream(channels: usize, frames: usize) -> Stream {
    let mut random = Random(0x1234_5678_9abc_def1 + channels as u64);
    let mut decoder = Decoder::new(channels, 48_000);
    let payload = PACKET_BITS - 32;
    let bits = FRAME_BYTES * 8;
    let packets = (frames * bits).div_ceil(payload) + 1;
    let mut data = vec![0u8; packets * xma::PACKET_BYTES];
    let to_bit = |pos: usize| pos / payload * PACKET_BITS + 32 + pos % payload;
    let mut loudest = 0;
    for n in 0..frames {
        let (next, frame) = (0..20_000)
            .find_map(|_| {
                let (frame, mut trial, mut pcm) = (frame(&mut random, channels), decoder.clone(), Vec::new());
                trial.decode(&frame, bits, &mut pcm).ok()?;
                trial.clone().flush(&mut pcm);
                let peak = pcm.iter().map(|s| s.saturating_abs()).max()?;
                (peak < 30_000).then(|| {
                    loudest = loudest.max(peak);
                    (trial, frame)
                })
            })
            .expect("a whole frame");
        decoder = next;
        for i in 0..bits {
            put(&mut data, to_bit(n * bits + i), u64::from(frame[i / 8] >> (7 - i % 8) & 1), 1);
        }
    }
    assert!(loudest > 300, "the stream is all but silent: {loudest}");
    put(&mut data, to_bit(frames * bits), 0x7fff, 15);
    for p in 0..packets {
        let begun: Vec<usize> = (0..frames).map(|n| n * bits).filter(|s| s / payload == p).collect();
        let first = begun.first().map_or(0, |s| s % payload);
        put(&mut data, p * PACKET_BITS, (begun.len() as u64) << 26 | (first as u64) << 11, 32);
    }
    Stream { channels, data, starts: (0..frames).map(|n| to_bit(n * bits)).collect() }
}

/// Plays `stream` from its third subframe on, the frames 3 to 6 twice, a title taking each block
/// as it comes; block by block by the quick way or not. The samples, and the context at the end.
fn play(stream: &Stream, quick: impl Fn(usize) -> bool, check: Option<Check>) -> (Vec<i16>, [u32; 16]) {
    const SIZE: u32 = 8;
    let (input, input_at) = heap_alloc(stream.data.len(), xma::PACKET_BYTES).expect("memory");
    let (output, output_at) = heap_alloc(SIZE as usize * BLOCK_BYTES, 256).expect("memory");
    // SAFETY: just allocated, as long.
    unsafe { std::ptr::copy_nonoverlapping(stream.data.as_ptr(), input, stream.data.len()) };
    let packets = (stream.data.len() / xma::PACKET_BYTES) as u32;
    let mut words = [0u32; 16];
    words[0] = packets | 1 << 12 | 1 << 20 | SIZE << 22;
    // A loop's end after its last frame's second subframe, its start one subframe in.
    words[1] = 1 << 12 | 1 << 17 | 2 << 24 | 3 << 27 | (stream.channels as u32 - 1) << 29 | 1 << 31;
    (words[3], words[4]) = (stream.starts[2] as u32, stream.starts[5] as u32);
    (words[5], words[7]) = (input_at, output_at);
    let context = Context(words.as_mut_ptr());
    let ring = Mutex::new(Taken::default());
    let mut voice = Voice {
        decoder: None,
        pcm: VecDeque::new(),
        bits: Vec::new(),
        frame: Vec::new(),
        frame_cursor: PacketCursor::default(),
        skip: 2 * xma::SUBFRAME_SAMPLES,
        ended: false,
        trace: Trace { since: Instant::now(), produced: 0, frames: 0, bad_frames: 0, peak: 0, ended_ms: None, stall_said: false },
        check: check.map(Box::new),
    };
    let mut samples = Vec::new();
    for block in 0.. {
        let at = context.field(0, 27, 5) as usize * BLOCK_BYTES;
        if !step(0, context, &mut voice, &ring, quick(block)) {
            break;
        }
        // SAFETY: one of the ring's blocks, written by the step.
        let taken = unsafe { std::slice::from_raw_parts(output.add(at), BLOCK_BYTES) };
        samples.extend(taken.as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s)));
        context.set_field(9, 0, 5, context.field(0, 27, 5));
        context.set_field(1, 31, 1, 1);
    }
    let mut end: [u32; 16] = std::array::from_fn(|w| context.get(w));
    heap_free(input);
    heap_free(output);
    (end[5], end[7]) = (0, 0);
    (samples, end)
}

/// A check with counts of its own, and a folder of its own if asked for.
fn check(spoil: Option<Spoil>, folder: Option<PathBuf>) -> (Check, &'static Counts) {
    let counts: &'static Counts = Box::leak(Box::new(Counts::new()));
    let mut check = Check::with(5, counts, folder);
    check.spoil = spoil;
    (check, counts)
}

fn own_folder() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!("larp-xma-check-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)))
}

const FRAMES: usize = 12;
/// Frames a voice of `play` decodes: four of them twice.
const PLAYED: u64 = FRAMES as u64 + 4;

#[test]
fn nothing_is_found_where_nothing_is_wrong_and_the_sound_is_the_same() {
    for channels in [1, 2] {
        let stream = stream(channels, FRAMES);
        let sound = [false, true].map(|quick| play(&stream, |_| quick, None));
        assert!(sound[0].0.len() > FRAMES * 512 * channels);
        assert!(sound[0].0.iter().any(|&s| s > 300));
        assert_eq!(sound[0].1, sound[1].1);
        for (way, quick) in [(0, false), (1, true)] {
            let (check, counts) = check(None, None);
            assert!(play(&stream, |_| quick, Some(check)) == sound[way], "the check changed what is played ({channels}, {quick})");
            let n = |count: &AtomicU64| count.load(Relaxed);
            assert_eq!(n(&counts.frames[channels - 1]), PLAYED);
            assert_eq!(n(&counts.frames[2 - channels]), 0);
            assert_eq!(n(&counts.samples), (PLAYED * 512 + 256) * channels as u64);
            assert_eq!((n(&counts.bad), n(&counts.tails), n(&counts.written_over)), (0, 1, 0), "{}", counts.line());
            assert!(n(&counts.largest) <= 1 && n(&counts.blocks) * 128 == sound[way].0.len() as u64, "{}", counts.line());
            assert!(counts.line().starts_with("XMA check: OK. "));
        }
        // The switch changed inside the voice.
        let (check, counts) = check(None, None);
        let (mixed, _) = play(&stream, |block| block % 5 < 2, Some(check));
        assert_eq!((mixed.len(), counts.bad.load(Relaxed)), (sound[0].0.len(), 0));
        assert!(apart(&sound[0].0, &mixed).by <= 1);
    }
}

/// The named pieces of a file written down.
fn pieces(mut file: &[u8]) -> HashMap<String, Vec<u8>> {
    let mut out = HashMap::new();
    while let Some((head, rest)) = file.split_at_checked(12) {
        let len = u32::from_le_bytes(head[8..].try_into().unwrap()) as usize;
        out.insert(String::from_utf8_lossy(&head[..8]).trim_end().to_owned(), rest[..len].to_vec());
        file = &rest[len..];
    }
    assert!(file.is_empty());
    out
}

/// The written frame decoded again both ways, each from its own state and bits.
fn again(pieces: &HashMap<String, Vec<u8>>) -> [(Result<(), xma::Error>, Vec<i16>); 2] {
    let numbers: Vec<u32> = pieces["numbers"].as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
    ["p", "q"].map(|way| {
        let mut decoder =
            Decoder::from_state(numbers[0] as usize, numbers[1], &pieces[&format!("state.{way}")]).expect("a decoder's state");
        let mut pcm = Vec::new();
        (decoder.decode(&pieces[&format!("bits.{way}")], numbers[2] as usize, &mut pcm), pcm)
    })
}

fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes.as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s)).collect()
}

#[test]
fn a_wrong_sample_is_counted_said_and_written_down() {
    for (channels, at, place) in [(1, 350, "sample 350 of channel 0"), (2, 701, "sample 350 of channel 1")] {
        let stream = stream(channels, FRAMES);
        for quick in [false, true] {
            let folder = own_folder();
            let (check, counts) = check(Some(Spoil { frame: Some(3), wrong: Wrong::Sample(at, 9) }), Some(folder.clone()));
            play(&stream, |_| quick, Some(check));
            let n = |count: &AtomicU64| count.load(Relaxed);
            assert_eq!((n(&counts.bad), n(&counts.apart[channels - 1]), n(&counts.apart[2 - channels])), (1, 1, 0));
            assert_eq!((n(&counts.largest), n(&counts.read), n(&counts.length), n(&counts.error)), (9, 0, 0, 0));
            assert!(counts.line().starts_with("XMA check: BAD, 1 faults. "));

            let files: Vec<PathBuf> = std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().path()).collect();
            assert_eq!(files.len(), 1);
            let written = pieces(&std::fs::read(&files[0]).unwrap());
            std::fs::remove_dir_all(&folder).unwrap();
            let what = String::from_utf8(written["what"].clone()).unwrap();
            for part in ["voice 5", "at 48000 Hz", "frame 3 of the voice", "loops left 1", place, "1 samples more than one step apart"] {
                assert!(what.contains(part), "{part}: {what}");
            }
            // The file holds what is needed to decode the frame again: here the fault is gone.
            let [(_, plain), (_, quickly)] = again(&written);
            assert_eq!(plain, samples(&written["pcm.p"]));
            assert!(apart(&plain, &quickly).by <= 1);
            assert_eq!(apart(&plain, &samples(&written["pcm.q"])).worst, at);
            // And its bits are in the packets.
            let numbers = written["numbers"].as_chunks::<4>().0;
            let start = (u32::from_le_bytes(numbers[3]) - u32::from_le_bytes(numbers[4])) as usize;
            let mut bits = Vec::new();
            assert!(xma::read_frame_into(&written["packets"], start, &mut PacketCursor::default(), &mut bits).is_some());
            assert_eq!(bits, written["bits.q"]);
        }
    }
}

#[test]
fn every_other_fault_is_counted_once_in_its_place() {
    let stream = stream(2, FRAMES);
    for wrong in [Wrong::Length, Wrong::Error, Wrong::Next, Wrong::Bits, Wrong::WrittenOver] {
        for quick in [false, true] {
            let (check, counts) = check(Some(Spoil { frame: Some(5), wrong }), None);
            let (sound, _) = play(&stream, |_| quick, Some(check));
            let n = |count: &AtomicU64| count.load(Relaxed);
            let want = match wrong {
                Wrong::Length => [1, 0, 0, 1, 0],
                Wrong::Error => [0, 1, 0, 1, 0],
                Wrong::Next | Wrong::Bits => [0, 0, 1, 1, 0],
                _ => [0, 0, 0, 0, 1],
            };
            let is = [&counts.length, &counts.error, &counts.read, &counts.bad, &counts.written_over].map(n);
            assert_eq!(is, want, "{wrong:?}, quick {quick}: {}", counts.line());
            if !quick {
                // The plain way is played, and nothing was done to it.
                assert!(sound == play(&stream, |_| false, None).0, "{wrong:?}");
            }
        }
    }
}

#[test]
fn only_the_first_faults_are_written_down() {
    let stream = stream(1, FRAMES);
    let folder = own_folder();
    let (check, counts) = check(Some(Spoil { frame: None, wrong: Wrong::Sample(20, -300) }), Some(folder.clone()));
    play(&stream, |_| false, Some(check));
    let files = std::fs::read_dir(&folder).unwrap().count() as u64;
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!((counts.bad.load(Relaxed), counts.largest.load(Relaxed), files), (PLAYED, 300, SAID_MOST));
}

/// `LARP_XMA_CHECK_DIR=<folder> cargo test -p larp-hle written_frames_again -- --ignored
/// --nocapture`: the bad frames a run wrote there, decoded again.
#[test]
#[ignore = "needs the files of a run"]
fn written_frames_again() {
    let folder = std::env::var_os("LARP_XMA_CHECK_DIR").expect("LARP_XMA_CHECK_DIR");
    for file in std::fs::read_dir(folder).unwrap().map(|f| f.unwrap().path()) {
        if !file.file_name().is_some_and(|n| n.to_string_lossy().starts_with("xma-bad-")) {
            continue;
        }
        let written = pieces(&std::fs::read(&file).unwrap());
        println!("{}: {}", file.display(), String::from_utf8_lossy(&written["what"]));
        if written["numbers"][8..12] == [0; 4] || written["state.p"].is_empty() {
            println!("  no frame to decode");
            continue;
        }
        let [(plain_result, plain), (quick_result, quick)] = again(&written);
        let found = apart(&plain, &quick);
        println!(
            "  again: plain {plain_result:?}, quick {quick_result:?}; {} samples more than one step apart, the furthest {} by {}; as in \
             the run: plain {}, quick {}",
            found.more,
            found.worst,
            found.by,
            plain == samples(&written["pcm.p"]),
            quick == samples(&written["pcm.q"]),
        );
    }
}
