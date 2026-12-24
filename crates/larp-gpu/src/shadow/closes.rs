//! What a write lock's close costs the thread that closes it ([`super::owned_upload`]).
//!
//! `LARP_CLOSE_HERE=1` (off by default): a close still sends its bytes up before it returns, on the
//! title's own thread, but no longer reads title memory while it holds [`super::OWNED_SENDS`], the
//! one lock every close and every submission takes: that lock is held for the cut of upload memory
//! and to queue the copies ([`super::apart::send_up`]). A buffer's closes stay in their order by a
//! lock of the buffer's own ([`turn`]). A buffer object's pages are read 64 KiB at a time (one asking
//! about the mapping for sixteen pages, not one each) and fingerprinted with the CPU's AES rounds
//! ([`fingerprint`]), some four times as fast as the multiplies.
//!
//! (`LARP_UPLOAD_APART=1` gave the reads to a thread of its own. On eight processors that thread's
//! work was in the way of the submissions, which wait for it: 1.9 ms a frame lost, 2026-12-23.)
//!
//! The order holds without the wide lock: a later close of the same buffer reads and queues after
//! the earlier one has queued. A copy's first upload is queued before a thread can find the copy
//! (`first_sends`). A submission that needs a close's bytes comes after the close returned, and the
//! close returns after it queued them.
//!
//! `LARP_CLOSE_COUNT=1` (off): every ten seconds the buffers whose closes cost most, each with its
//! length, the closes and microseconds a frame, what waited for [`super::OWNED_SENDS`], and the
//! title functions that closed it. Measures only.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use super::{Shadow, Upload};

/// The title's return addresses kept of a close.
const DEPTH: usize = 6;

fn set(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

/// Whether closes read with the wide lock let go. Not in diagnostics builds, whose check hashes the
/// whole object. (`flag=nocl`: a bench probe turns it off inside a start with the switch on.)
pub(super) fn here() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = !cfg!(feature = "diagnostics") && set("LARP_CLOSE_HERE");
        if on {
            tracing::info!(
                aes = aes(),
                "LARP_CLOSE_HERE=1: a write lock's close reads title memory with the upload lock let go, 64 KiB at a time"
            );
        }
        on
    });
    on && !crate::perfprobe::word("nocl")
}

/// The closes of one buffer, one after the other (buffers that share a lock wait for each other).
pub(super) fn turn(copy: &Shadow) -> MutexGuard<'static, ()> {
    static TURNS: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
    TURNS[copy.id as usize % TURNS.len()].lock().unwrap_or_else(|e| e.into_inner())
}

/// The most read at a time.
pub(super) const BLOCK: usize = 64 << 10;

/// `f` with this thread's block of [`BLOCK`] bytes.
pub(super) fn with_block<R>(f: impl FnOnce(&mut [u8]) -> R) -> R {
    thread_local! {
        static BYTES: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    BYTES.with(|b| {
        let mut b = b.borrow_mut();
        b.resize(BLOCK, 0);
        f(&mut b)
    })
}

fn aes() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("aes")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// A 256-bit fingerprint of a page: [`super::fingerprint`]'s promise (any one word changed changes
/// it) by AES rounds where the CPU has them, else that function's.
pub(super) fn fingerprint(bytes: &[u8]) -> [u64; 4] {
    #[cfg(target_arch = "x86_64")]
    if aes() {
        // SAFETY: the CPU has the instructions.
        return unsafe { by_aes(bytes) };
    }
    super::fingerprint(bytes)
}

/// Eight lanes of 16 bytes, each `lane = round(lane ^ word)`: a round is one-to-one, so a changed
/// word changes its lane whatever follows it, and the lanes are folded into two the same way.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "aes,sse2")]
unsafe fn by_aes(bytes: &[u8]) -> [u64; 4] {
    use std::arch::x86_64::{
        __m128i, _mm_aesenc_si128, _mm_loadu_si128, _mm_set_epi64x, _mm_storeu_si128, _mm_xor_si128,
    };
    let key = _mm_set_epi64x(0x9e37_79b9_7f4a_7c15_u64 as i64, 0xc2b2_ae3d_27d4_eb4f_u64 as i64);
    let first = |i: i64| _mm_xor_si128(key, _mm_set_epi64x(i, bytes.len() as i64));
    let mut lanes = [first(1), first(2), first(3), first(4), first(5), first(6), first(7), first(8)];
    let round = |[a, b, c, d, e, f, g, h]: [__m128i; 8], from: &[u8; 128]| {
        // SAFETY: 16 bytes at `i * 16`, below 128.
        let word = |i: usize| unsafe { _mm_loadu_si128(from.as_ptr().add(i * 16).cast()) };
        [
            _mm_aesenc_si128(_mm_xor_si128(a, word(0)), key),
            _mm_aesenc_si128(_mm_xor_si128(b, word(1)), key),
            _mm_aesenc_si128(_mm_xor_si128(c, word(2)), key),
            _mm_aesenc_si128(_mm_xor_si128(d, word(3)), key),
            _mm_aesenc_si128(_mm_xor_si128(e, word(4)), key),
            _mm_aesenc_si128(_mm_xor_si128(f, word(5)), key),
            _mm_aesenc_si128(_mm_xor_si128(g, word(6)), key),
            _mm_aesenc_si128(_mm_xor_si128(h, word(7)), key),
        ]
    };
    let (blocks, rest) = bytes.as_chunks::<128>();
    for block in blocks {
        lanes = round(lanes, block);
    }
    if !rest.is_empty() {
        let mut tail = [0u8; 128];
        tail[..rest.len()].copy_from_slice(rest);
        lanes = round(lanes, &tail);
    }
    let fold = |from: &[__m128i]| {
        let mut h = key;
        for lane in from {
            h = _mm_aesenc_si128(_mm_xor_si128(h, *lane), key);
        }
        _mm_aesenc_si128(h, key)
    };
    let two = [fold(&lanes[..4]), fold(&lanes[4..])];
    let mut out = [0u64; 4];
    // SAFETY: 32 bytes into 32 bytes.
    unsafe {
        _mm_storeu_si128(out.as_mut_ptr().cast(), two[0]);
        _mm_storeu_si128(out.as_mut_ptr().add(2).cast(), two[1]);
    }
    out
}

/// What [`count`] keeps of a buffer.
#[derive(Default)]
struct Seen {
    len: u64,
    object: bool,
    closes: u64,
    /// Bytes its closes read.
    read: u64,
    us: f64,
    waited_us: f64,
    chains: Vec<[u64; DEPTH]>,
}

static SEEN: Mutex<Option<HashMap<u64, Seen>>> = Mutex::new(None);

thread_local! {
    /// The bytes the close under way on this thread reads.
    static READ: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The close under way on this thread reads `bytes` (for the count).
pub(super) fn read_only(bytes: u64) {
    READ.with(|r| r.set(Some(bytes)));
}

/// A close being timed; counted when dropped.
pub(super) struct Counted {
    start: u64,
    len: u64,
    object: bool,
    began: Instant,
    waited: AtomicU64,
}

/// Times a close with `LARP_CLOSE_COUNT=1`.
pub(super) fn count(copy: &Arc<Shadow>, why: Upload) -> Option<Counted> {
    static ON: OnceLock<bool> = OnceLock::new();
    if !matches!(why, Upload::Written) || !*ON.get_or_init(|| set("LARP_CLOSE_COUNT")) {
        return None;
    }
    let (start, len, object) = (copy.start, copy.len, copy.uploaded.is_some());
    READ.with(|r| r.set(None));
    Some(Counted { start, len, object, began: Instant::now(), waited: AtomicU64::new(0) })
}

/// Adds what the calling close waited for the upload lock, asked for at `asked`.
pub(super) fn waited(close: &Option<Counted>, asked: Option<Instant>) {
    if let (Some(c), Some(asked)) = (close, asked) {
        c.waited.fetch_add(asked.elapsed().as_nanos() as u64, Relaxed);
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let us = self.began.elapsed().as_nanos() as f64 / 1000.0;
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let s = seen.get_or_insert_with(HashMap::new).entry(self.start).or_default();
        (s.len, s.object) = (self.len, self.object);
        s.closes += 1;
        s.read += READ.with(|r| r.take()).unwrap_or(self.len);
        s.us += us;
        s.waited_us += self.waited.load(Relaxed) as f64 / 1000.0;
        // (The callers of a buffer's first closes, and now and then later: a walk of the stack.)
        if s.chains.len() < 3 && (s.closes < 4 || s.closes % 64 == 0) {
            let chain = title_chain();
            if !s.chains.contains(&chain) {
                s.chains.push(chain);
            }
        }
    }
}

/// The calling thread's return addresses outside our own module, nearest first.
fn title_chain() -> [u64; DEPTH] {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
        GetModuleHandleW,
    };
    let mut frames = [std::ptr::null_mut(); 24];
    // SAFETY: room for the frames asked for.
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    // SAFETY: our own executable's handle.
    let ours = unsafe { GetModuleHandleW(std::ptr::null()) };
    let outside = |f: &&*mut std::ffi::c_void| {
        let mut module = std::ptr::null_mut();
        // SAFETY: a lookup by address that takes no reference.
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                **f as *const u16,
                &mut module,
            )
        };
        module != ours
    };
    let mut chain = [0u64; DEPTH];
    for (slot, f) in chain.iter_mut().zip(frames[..n as usize].iter().filter(outside)) {
        *slot = *f as u64;
    }
    chain
}

fn chain_text(chain: &[u64; DEPTH]) -> String {
    chain.iter().take_while(|&&f| f != 0).map(|f| format!("{f:#x}")).collect::<Vec<_>>().join(" < ")
}

/// Told every so often with the `frames` since the last telling: every ten seconds the buffers whose
/// closes cost most.
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<(Instant, f64)>> = Mutex::new(None);
    if SEEN.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        return;
    }
    let frames = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let (at, sum) = last.get_or_insert_with(|| (Instant::now(), 0.0));
        *sum += frames;
        if at.elapsed().as_secs() < 10 {
            return;
        }
        let sum = (*sum).max(1.0);
        *last = None;
        sum
    };
    let Some(seen) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let mut seen: Vec<_> = seen.into_iter().collect();
    seen.sort_by(|a, b| b.1.us.total_cmp(&a.1.us));
    let sum = |f: &dyn Fn(&Seen) -> f64| seen.iter().map(|(_, s)| f(s)).sum::<f64>() / frames;
    let [again, left_out] = crate::bufobj::at_submissions();
    let mut text = format!(
        "closes of write locks a frame (LARP_CLOSE_COUNT) over {frames:.0} frames: {:.1} of {} buffers, {:.2} MB of whole \
         buffers, {:.2} MB of them read, {:.3} ms, {:.3} of it waiting for the upload lock; used under an open lock and \
         sent again at the submission {:.2}, left out as sent since {:.2}",
        sum(&|s: &Seen| s.closes as f64),
        seen.len(),
        sum(&|s: &Seen| (s.closes * s.len) as f64) / 1e6,
        sum(&|s: &Seen| s.read as f64) / 1e6,
        sum(&|s: &Seen| s.us) / 1000.0,
        sum(&|s: &Seen| s.waited_us) / 1000.0,
        again as f64 / frames,
        left_out as f64 / frames,
    );
    for (start, s) in seen.iter().take(24) {
        let chains: Vec<_> = s.chains.iter().map(chain_text).collect();
        text += &format!(
            "\n  {} {start:#x} {} KB, {} read: {:.2} closes, {:.1} us (waiting {:.1}) a frame; {:.1} us a close; {}",
            if s.object { "object" } else { "taken" },
            s.len >> 10,
            (s.read / s.closes) >> 10,
            s.closes as f64 / frames,
            s.us / frames,
            s.waited_us / frames,
            s.us / s.closes as f64,
            chains.join(" | "),
        );
    }
    tracing::info!("{text}");
}

#[cfg(test)]
mod tests {
    use super::super::{SENT_PAGE, changed_pages_of};
    use super::fingerprint;

    #[test]
    fn blocks_find_the_pages_that_single_pages_find() {
        // Three blocks and a page and a bit.
        let len = 3 * super::BLOCK + SENT_PAGE + 100;
        let mut bytes: Vec<u8> = (0..len).map(|i| (i / 3) as u8).collect();
        let prints = |f: fn(&[u8]) -> [u64; 4]| bytes.chunks(SENT_PAGE).map(f).collect::<Vec<_>>();
        let (old, new) = (prints(super::super::fingerprint), prints(fingerprint));
        let start = bytes.as_ptr() as usize;
        assert!(changed_pages_of(start, len, &new, true).0.is_empty());
        // Two pages side by side across a block's end, one alone, and the last, short one.
        let pages = [15usize, 16, 40, 49];
        for p in pages {
            let at = (p * SENT_PAGE + 77).min(len - 1);
            bytes[at] ^= 0x10;
        }
        assert_eq!(bytes.as_ptr() as usize, start);
        let (runs, sent, now) = changed_pages_of(start, len, &new, true);
        let page = SENT_PAGE as u64;
        assert_eq!(runs, [(15 * page, 2 * page), (40 * page, page), (49 * page, 100)]);
        assert_eq!(now.iter().map(|n| n.0).collect::<Vec<_>>(), pages);
        let want: Vec<u8> =
            runs.iter().flat_map(|&(at, n)| bytes[at as usize..(at + n) as usize].iter().copied()).collect();
        assert!(sent == want);
        let (alone, alone_sent, _) = changed_pages_of(start, len, &old, false);
        assert!(alone == runs && alone_sent == sent);
    }

    #[test]
    fn a_part_finds_what_the_whole_finds_when_nothing_past_it_changed() {
        let len = 5 * super::BLOCK + 1000;
        let mut bytes: Vec<u8> = (0..len).map(|i| (i / 5) as u8).collect();
        let prints: Vec<_> = bytes.chunks(SENT_PAGE).map(fingerprint).collect();
        for at in [0, 3 * SENT_PAGE + 5, 2 * super::BLOCK + 9] {
            bytes[at] ^= 1;
        }
        let start = bytes.as_ptr() as usize;
        let whole = changed_pages_of(start, len, &prints, true);
        assert_eq!(whole.0.len(), 3);
        for part in [2 * super::BLOCK + 10, 4 * super::BLOCK, len] {
            let pages = part.div_ceil(SENT_PAGE);
            assert!(changed_pages_of(start, (pages * SENT_PAGE).min(len), &prints[..pages], true) == whole);
        }
    }

    #[test]
    fn any_bit_changed_changes_the_fingerprint() {
        for len in [4096usize, 4095, 1000, 129, 128, 127, 16, 1] {
            let page: Vec<u8> = (0..len).map(|i| (i * 7 + i / 256) as u8).collect();
            let was = fingerprint(&page);
            assert_eq!(was, fingerprint(&page.clone()));
            for bit in (0..len * 8).step_by(if len > 1000 { 37 } else { 1 }) {
                let mut other = page.clone();
                other[bit / 8] ^= 1 << (bit % 8);
                assert_ne!(was, fingerprint(&other), "bit {bit} of {len}");
            }
        }
    }

    #[test]
    fn swapped_and_shifted_pages_differ() {
        let mut page = vec![0u8; 4096];
        let none = fingerprint(&page);
        assert_ne!(none, fingerprint(&page[..2048]));
        page[64] = 1;
        let a = fingerprint(&page);
        page[64] = 0;
        page[192] = 1;
        let b = fingerprint(&page);
        assert!(a != b && a != none && b != none);
    }

    /// Not a check: `cargo test --release fingerprint_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn fingerprint_speed() {
        let page: Vec<u8> = (0..4096).map(|i| (i * 31) as u8).collect();
        for (name, f) in [("multiplies", super::super::fingerprint as fn(&[u8]) -> [u64; 4]), ("aes", fingerprint)] {
            let began = std::time::Instant::now();
            let mut x = 0;
            for _ in 0..200_000 {
                x ^= f(std::hint::black_box(&page))[0];
            }
            println!("{name}: {:.1} ns a page ({x:x})", began.elapsed().as_nanos() as f64 / 200_000.0);
        }
    }
}
