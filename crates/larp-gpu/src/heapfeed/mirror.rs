//! `LARP_FEED_MIRROR=1` (off by default): on a host with no heaps in the
//! card's memory that the CPU maps (no Resizable BAR, or `LARP_NO_GPU_UPLOAD=1`),
//! the fed heap is fed as it is with them, by the same paths (one at a time
//! under the feed's lock, or side by side), into one mapped buffer: here a
//! mirror of the heap in upload memory, at the heap's own offsets
//! ([`make`]). Each writer notes the range it wrote ([`note`]) once its bytes
//! are in the mirror. Ahead of every host submission the noted ranges are
//! taken ([`take`]), sorted and joined where they meet or touch ([`join`]),
//! and go to the copy queue from the mirror to the card buffer at the same
//! offsets (`super::send`): no upload memory cut per announcement and no copy
//! per announcement.
//!
//! Measured before it (12-18, run nr-prof1, RTX 5080 night street, upload
//! heaps taken away): the submitting thread spent 9.8 ms a frame sending the
//! fed heap's copies, 8.2 of them recording about 20,700 `CopyBufferRegion`
//! calls (34.6 MB); the announcing threads took the feed's lock one at a
//! time, since the side-by-side paths need a mapped buffer.
//!
//! No gap is bridged: a byte nothing announced is not copied, so the card's
//! own writes (`super::cards_own`, or any it makes elsewhere) are never
//! overwritten with the mirror's bytes. Two copies of the same bytes read
//! the mirror as it is when the copy queue runs them, which is the bytes of
//! the latest announcement or later: what the heap fed directly holds at
//! that moment (`super::direct_wanted`), the console's way. The title keeps
//! its writes off bytes its work still reads by its own fences, which the
//! layer signals only once that work has finished on the host, after the
//! copies it went behind.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// `LARP_FEED_MIRROR=1`.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FEED_MIRROR").is_ok_and(|v| v.trim() == "1"))
}

/// The mirror buffer once made ([`make`]); kept for the run.
static MIRROR: OnceLock<ID3D12Resource> = OnceLock::new();

/// Whether the heap is fed through the mirror: set once the fed heap's
/// card buffer is known (`super::fill`).
static ON: AtomicBool = AtomicBool::new(false);

pub(crate) fn on() -> bool {
    ON.load(Ordering::Acquire)
}

pub(crate) fn set_on() {
    ON.store(true, Ordering::Release);
}

/// The mirror buffer.
pub(crate) fn buffer() -> Option<&'static ID3D12Resource> {
    MIRROR.get()
}

/// Whether the mirror is made: the heap's mapped buffer is the mirror, and
/// what is written into it is noted ([`note`]), not counted as written
/// straight into the card's memory.
pub(crate) fn made() -> bool {
    MIRROR.get().is_some()
}

/// The mirror of `bytes` bytes, made in upload memory and mapped: its first
/// byte. Made once; `None` if the host made no upload buffer (the heap is
/// then fed by upload memory cut per announcement, as without the switch).
/// Called with no lock of the feed's held.
pub(crate) fn make(bytes: u64) -> Option<(*mut u8, u64)> {
    let host = crate::host::host()?;
    let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?;
    crate::host::name(&buffer, || "the fed graphics heap's mirror (LARP_FEED_MIRROR)".into());
    MIRROR.set(buffer).ok()?;
    Some((data, bytes))
}

/// One writing thread's noted ranges `(offset, len)` in the heap, not yet
/// taken.
type Sink = Arc<Mutex<Vec<(u64, u64)>>>;

/// Every writing thread's sink.
static SINKS: Mutex<Vec<Sink>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: Sink = {
        let sink = Sink::default();
        SINKS.lock().unwrap_or_else(PoisonError::into_inner).push(sink.clone());
        sink
    };
}

/// Ranges noted since the last [`take`]: asked at every submission
/// (`super::queued`). Set by the first note after a take only.
static NOTED: AtomicBool = AtomicBool::new(false);

/// The bytes `[offset, offset + len)` of the heap are in the mirror: they go
/// to the card buffer with the next [`take`]. Called after they are written.
pub(crate) fn note(offset: u64, len: u64) {
    if len == 0 {
        return;
    }
    MINE.with(|sink| sink.lock().unwrap_or_else(PoisonError::into_inner).push((offset, len)));
    if !NOTED.load(Ordering::Acquire) {
        NOTED.store(true, Ordering::Release);
    }
}

/// Whether ranges were noted since the last [`take`].
pub(crate) fn noted() -> bool {
    NOTED.load(Ordering::Acquire)
}

/// Every range noted so far, into `out` (appended). A note made while this
/// runs is in it or in the next take.
pub(crate) fn take(out: &mut Vec<(u64, u64)>) {
    // Before the sinks: a note after this store sets the flag again.
    NOTED.store(false, Ordering::Release);
    for sink in SINKS.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        out.append(&mut sink.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// `ranges` `(offset, len)` sorted, those that meet or touch made one, empty
/// ones left out, in place: ascending and apart, a byte between each two.
/// Returns, of the gaps left between neighbours, how many are at most 16,
/// 64 and 256 bytes (for the line: what bridging them would join).
pub(crate) fn join(ranges: &mut Vec<(u64, u64)>) -> [u64; 3] {
    ranges.retain(|&(_, len)| len != 0);
    ranges.sort_unstable();
    let mut n = 0;
    for i in 0..ranges.len() {
        let (at, len) = ranges[i];
        let end = at.saturating_add(len);
        if n > 0 {
            let (last_at, last_len) = ranges[n - 1];
            let last_end = last_at + last_len;
            if at <= last_end {
                ranges[n - 1].1 = last_end.max(end) - last_at;
                continue;
            }
        }
        ranges[n] = (at, end - at);
        n += 1;
    }
    ranges.truncate(n);
    let mut gaps = [0u64; 3];
    for pair in ranges.windows(2) {
        let gap = pair[1].0 - (pair[0].0 + pair[0].1);
        for (count, most) in gaps.iter_mut().zip([16, 64, 256]) {
            *count += u64::from(gap <= most);
        }
    }
    gaps
}

/// Since the last line: takes that found ranges, the ranges taken, the
/// copies they made, their bytes, and of the gaps between copies those of
/// at most 16, 64 and 256 bytes.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// A take's counts ([`COUNTS`]).
pub(crate) fn counted(taken: u64, copies: &[(u64, u64)], gaps: [u64; 3]) {
    let bytes = copies.iter().map(|c| c.1).sum();
    for (count, n) in COUNTS.iter().zip([1, taken, copies.len() as u64, bytes, gaps[0], gaps[1], gaps[2]]) {
        count.fetch_add(n, Ordering::Relaxed);
    }
}

/// The mirror's line, per frame, at the frame line.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let c = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::info!(
        "the fed graphics heap through its mirror (LARP_FEED_MIRROR=1), per frame: {:.1} sends, {:.0} ranges written, \
         joined into {:.0} copies ({:.2} MB); gaps between copies of at most 16 bytes {:.0}, 64 {:.0}, 256 {:.0}",
        c[0],
        c[1],
        c[2],
        c[3] / 1e6,
        c[4],
        c[5],
        c[6],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_that_meet_or_touch_are_one_and_no_gap_is_bridged() {
        let mut r = vec![(100, 20), (120, 20), (141, 9), (10, 10), (15, 15), (150, 10), (0, 0), (300, 0)];
        let gaps = join(&mut r);
        assert_eq!(r, [(10, 20), (100, 40), (141, 19)]);
        // 30..100 is 70 bytes, 140..141 one.
        assert_eq!(gaps, [1, 1, 2]);
    }

    #[test]
    fn a_range_inside_another_and_repeats_leave_the_outer_one() {
        let mut r = vec![(64, 8), (0, 256), (64, 8), (255, 1), (256, 16)];
        assert_eq!(join(&mut r), [0, 0, 0]);
        assert_eq!(r, [(0, 272)]);
    }

    #[test]
    fn nothing_and_one_stay_so() {
        let mut r: Vec<(u64, u64)> = Vec::new();
        assert_eq!(join(&mut r), [0, 0, 0]);
        assert!(r.is_empty());
        let mut r = vec![(7, 3)];
        join(&mut r);
        assert_eq!(r, [(7, 3)]);
    }

    /// Joined ranges cover exactly the bytes of the ranges given, for many
    /// random sets (checked against a byte map).
    #[test]
    fn joined_ranges_cover_exactly_the_bytes_written() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let n = (next() % 40) as usize;
            let mut r: Vec<(u64, u64)> = (0..n).map(|_| (next() % 1000, next() % 40)).collect();
            let mut map = vec![false; 1100];
            for &(at, len) in &r {
                map[at as usize..(at + len) as usize].fill(true);
            }
            join(&mut r);
            let mut got = vec![false; 1100];
            for w in r.windows(2) {
                assert!(w[0].0 + w[0].1 < w[1].0, "apart with a byte between: {r:?}");
            }
            for &(at, len) in &r {
                assert!(len > 0);
                got[at as usize..(at + len) as usize].fill(true);
            }
            assert_eq!(got, map);
        }
    }

    /// A note made on another thread is taken, once.
    #[test]
    fn notes_of_every_thread_are_taken_once() {
        let threads: Vec<_> = (0..4u64).map(|t| std::thread::spawn(move || note(t * 100, 10))).collect();
        for t in threads {
            t.join().unwrap();
        }
        note(1000, 0);
        assert!(noted());
        let mut out = Vec::new();
        take(&mut out);
        out.sort_unstable();
        assert_eq!(out, [(0, 10), (100, 10), (200, 10), (300, 10)]);
        assert!(!noted());
        let mut again = Vec::new();
        take(&mut again);
        assert!(again.is_empty());
    }
}
