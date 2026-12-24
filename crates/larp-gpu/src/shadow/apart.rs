//! `LARP_UPLOAD_APART=1` (off by default): what a write lock's close sends up of a large buffer (a
//! buffer object's, a taken buffer's: [`super::owned_upload`]) is read from title memory, compared
//! and copied into upload memory on a thread of its own, not by the title's thread that closes the
//! lock.
//!
//! The title's job threads close some 70 such locks a frame, 8 MB together, in the stretch between
//! two frames in which every recording thread waits for them; one read a whole object under
//! [`super::OWNED_SENDS`] while others waited for that lock, and the render thread copied two whole
//! ray-tracing buffers ahead of its first pass (`perf-1221/big-1223/headstart`: 0.13-0.19 ms and
//! 0.19 ms of the chain that sets the frame).
//!
//! What holds it together:
//! - One thread, first in first out: a later close's bytes go up behind an earlier one's. Which
//!   closes come here depends only on what stands for good in the copy (its length, no readback),
//!   so all of one buffer's do, those the submission makes for a use under an open lock included.
//!   (A copy's first upload is queued before any thread can find the copy: `first_sends`.)
//! - A submission waits until every close from before it is up ([`drain`]), as it waited for the
//!   lock.
//! - The bytes are read after the close has returned: a write lock that opens on the buffer, and its
//!   release, wait for its closes here ([`settle`]). (Bytes read late are never older than at the
//!   close.)
//! - The thread takes [`super::OWNED_SENDS`] only to cut upload memory and to queue the copies: a
//!   piece counts as waiting from its cut, so its arena is not cut from again meanwhile. It holds
//!   none of its locks while it makes upload memory.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::{OWNED_SENDS, OWNED_UPLOADS, OWNED_WAITING, OwnedSend, PAGES_SENT, SENT_PAGE, Shadow, Upload};

/// Copies shorter than this are sent by the thread that closes the lock.
const LEAST: u64 = 32 << 10;
/// How long the thread looks for a next close before it sleeps: closes come in bursts, and waking it
/// costs the closing thread a system call.
const AWAKE: Duration = Duration::from_micros(60);
/// How long a waiter looks before it sleeps.
const LOOK: Duration = Duration::from_micros(30);

struct Queue {
    jobs: VecDeque<Arc<Shadow>>,
    /// The title addresses of the copy being sent up now.
    running: Option<(u64, u64)>,
    /// Closes finished since the start ([`FINISHED`], under the lock).
    finished: u64,
    /// The thread sleeps on [`WORK`].
    asleep: bool,
    /// Threads that sleep on [`DONE`].
    waiting: u32,
}

static QUEUE: Mutex<Queue> =
    Mutex::new(Queue { jobs: VecDeque::new(), running: None, finished: 0, asleep: false, waiting: 0 });
static WORK: Condvar = Condvar::new();
static DONE: Condvar = Condvar::new();
/// Closes handed to the thread, and those it finished, since the start.
static POSTED: AtomicU64 = AtomicU64::new(0);
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// Since the last report: closes handed over, their bytes, the thread's microseconds, submissions
/// that waited and for how many microseconds, and locks and releases that did.
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether closes go to the thread: the switch, and the thread was made. Not in diagnostics builds,
/// whose check hashes what a close sends as it closes.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if cfg!(feature = "diagnostics") || !std::env::var("LARP_UPLOAD_APART").is_ok_and(|v| v.trim() == "1") {
            return false;
        }
        let made = std::thread::Builder::new().name("larp uploads apart".into()).spawn(work);
        match &made {
            Ok(_) => tracing::info!(
                least = LEAST,
                "LARP_UPLOAD_APART=1: what a write lock's close sends up of a large buffer is read and copied on a \
                 thread of its own"
            ),
            Err(e) => tracing::warn!("uploads apart: no thread ({e}); closes send their bytes themselves"),
        }
        made.is_ok()
    })
}

/// Whether the closes of `copy` go to the thread: what stands for good in it.
fn takes(copy: &Shadow) -> bool {
    copy.len >= LEAST && copy.readback.is_none()
}

/// A close of a write lock on `copy`'s buffer: true if its bytes go up on the thread, false if the
/// caller sends them.
pub(super) fn close(copy: &Arc<Shadow>) -> bool {
    // (`flag=noap`: a bench probe turns it off inside a start with the switch on.)
    if !takes(copy) || !on() || crate::perfprobe::word("noap") {
        return false;
    }
    let wake = {
        let mut q = queue();
        q.jobs.push_back(copy.clone());
        POSTED.fetch_add(1, Ordering::SeqCst);
        q.asleep
    };
    if wake {
        WORK.notify_one();
    }
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    COUNTS[1].fetch_add(copy.len, Ordering::Relaxed);
    true
}

/// Whether closes wait here or are being sent up (asked at every submission, lock and release).
pub(super) fn any() -> bool {
    POSTED.load(Ordering::SeqCst) != FINISHED.load(Ordering::SeqCst)
}

/// Waits until the first `upto` closes since the start are up.
fn wait(upto: u64) {
    let began = Instant::now();
    while began.elapsed() < LOOK {
        if FINISHED.load(Ordering::SeqCst) >= upto {
            return;
        }
        std::hint::spin_loop();
    }
    let mut q = queue();
    while q.finished < upto {
        q.waiting += 1;
        q = DONE.wait(q).unwrap_or_else(|e| e.into_inner());
        q.waiting -= 1;
    }
}

/// Before a submission takes the uploads waiting: every close so far is up.
pub(super) fn drain() {
    let upto = POSTED.load(Ordering::SeqCst);
    if FINISHED.load(Ordering::SeqCst) >= upto {
        return;
    }
    let began = Instant::now();
    wait(upto);
    COUNTS[3].fetch_add(1, Ordering::Relaxed);
    COUNTS[4].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// Before the title may write `[from, to)`, or gives it back: the closes of buffers that meet it are
/// up.
pub(super) fn settle(from: u64, to: u64) {
    if !any() {
        return;
    }
    let upto = {
        let q = queue();
        last_meeting(q.finished, q.running, q.jobs.iter().map(|s| (s.start, s.start + s.len)), from, to)
    };
    if let Some(upto) = upto {
        let began = Instant::now();
        wait(upto);
        COUNTS[5].fetch_add(1, Ordering::Relaxed);
        COUNTS[6].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// With `finished` closes up since the start, one `running` and `jobs` behind it (their buffers'
/// addresses): how many are up once the last one that meets `[from, to)` is. `None`: none does.
fn last_meeting(
    finished: u64,
    running: Option<(u64, u64)>,
    jobs: impl DoubleEndedIterator<Item = (u64, u64)> + ExactSizeIterator,
    from: u64,
    to: u64,
) -> Option<u64> {
    let ahead = finished + u64::from(running.is_some());
    let meets = |(a, b): (u64, u64)| a < to && from < b;
    let mut jobs = jobs;
    jobs.rposition(meets)
        .map(|i| ahead + i as u64 + 1)
        .or_else(|| running.filter(|&r| meets(r)).map(|_| ahead))
}

/// The thread.
fn work() {
    crate::host::frame_thread();
    loop {
        let copy = next();
        let began = Instant::now();
        // (A close counts as up whatever became of it: submissions wait for the count.)
        let up = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| send_up(&copy, false, None)));
        COUNTS[2].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        let wake = {
            let mut q = queue();
            q.running = None;
            q.finished += 1;
            FINISHED.store(q.finished, Ordering::SeqCst);
            q.waiting > 0
        };
        if wake {
            DONE.notify_all();
        }
        drop(copy);
        if up.is_err() {
            tracing::error!("uploads apart: a close's bytes did not go up (a panic)");
        }
    }
}

/// The next close, waited for.
fn next() -> Arc<Shadow> {
    let mut looked = Instant::now();
    loop {
        {
            let mut q = queue();
            if let Some(copy) = q.jobs.pop_front() {
                q.running = Some((copy.start, copy.start + copy.len));
                return copy;
            }
            if looked.elapsed() >= AWAKE {
                q.asleep = true;
                while q.jobs.is_empty() {
                    q = WORK.wait(q).unwrap_or_else(|e| e.into_inner());
                }
                q.asleep = false;
                looked = Instant::now();
                continue;
            }
        }
        while !any() && looked.elapsed() < AWAKE {
            std::hint::spin_loop();
        }
    }
}

/// A piece of upload memory of `len` bytes, [`OWNED_SENDS`] held for the cut alone.
fn cut(len: u64) -> Option<crate::staging::Piece> {
    let mut made: Option<crate::staging::Made> = None;
    loop {
        let piece = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner()).staging.cut_from(len, &mut made);
        match piece {
            Ok(piece) => return Some(piece),
            Err(want) => {
                drop(made.take());
                made = Some(want.make()?);
            }
        }
    }
}

/// The copies of `runs` (offset in the copy, length; one behind the other in `piece`) wait for the
/// next submission, all of them or none.
fn queue_up(copy: &Arc<Shadow>, piece: crate::staging::Piece, runs: &[(u64, u64)]) {
    let crate::staging::Piece { buffer: upload, offset, arena, .. } = piece;
    let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
    let mut from = 0;
    for (i, &(at, len)) in runs.iter().enumerate() {
        if i > 0 {
            sends.staging.shared(arena);
        }
        sends.sends.push(OwnedSend { copy: copy.clone(), upload: upload.clone(), offset: offset + from, at, len, arena });
        from += len;
    }
    OWNED_WAITING.store(true, Ordering::Release);
}

/// What [`super::owned_upload`] does for a close, with no lock held while it reads and copies: on
/// this thread, or on the thread that closes the lock (`blocks`, [`super::closes`]), one close of a
/// buffer at a time. With `part`, nothing past that many bytes was written since the last.
pub(super) fn send_up(copy: &Arc<Shadow>, blocks: bool, part: Option<u64>) {
    let len = copy.len;
    let by_pages = copy.uploaded.is_some() && super::bufobj_pages();
    super::closes::read_only(part.unwrap_or(len));
    // (No one else has the prints: every close of this copy comes here.)
    let prints = by_pages.then(|| copy.sent.lock().unwrap_or_else(|e| e.into_inner()).take()).flatten();
    if let Some(mut prints) = prints {
        let (runs, bytes, now) = super::changed_pages(copy, &prints, blocks, part.unwrap_or(len));
        PAGES_SENT[0].fetch_add(1, Ordering::Relaxed);
        PAGES_SENT[2].fetch_add(len, Ordering::Relaxed);
        if !bytes.is_empty() {
            match cut(bytes.len() as u64) {
                Some(piece) => {
                    // SAFETY: the upload memory's mapping, `bytes.len()` at least, ours until it is queued.
                    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), piece.data, bytes.len()) };
                    for (page, print) in now {
                        prints[page] = print;
                    }
                    queue_up(copy, piece, &runs);
                    PAGES_SENT[1].fetch_add(bytes.len() as u64, Ordering::Relaxed);
                }
                None => super::no_upload(copy),
            }
        }
        *copy.sent.lock().unwrap_or_else(|e| e.into_inner()) = Some(prints);
        if let Some(object) = &copy.uploaded {
            crate::bufobj::sent(object, crate::bufobj::Sent::Close, &bytes);
        }
        return;
    }
    let Some(piece) = cut(len) else {
        super::no_upload(copy);
        return;
    };
    // SAFETY: the upload memory's mapping, `len` bytes at least, ours until it is queued.
    let into = unsafe { std::slice::from_raw_parts_mut(piece.data, len as usize) };
    let mut last = by_pages.then(|| vec![0u8; len as usize]);
    let read = last.as_deref_mut().unwrap_or(&mut *into);
    if !crate::host::read_title(copy.start as *const u8, read) {
        // A page not readable reads as zeros.
        read.fill(0);
    }
    match &copy.uploaded {
        Some(object) => {
            // (Counted by its length; only diagnostics builds, which never come here, look at the bytes.)
            crate::bufobj::sent(object, crate::bufobj::Sent::Close, last.as_deref().unwrap_or(&*into));
        }
        None => {
            let i = Upload::Written as usize * 2;
            OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
            OWNED_UPLOADS[i + 1].fetch_add(len, Ordering::Relaxed);
        }
    }
    if let Some(last) = &last {
        into.copy_from_slice(last);
        *copy.sent.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(last.chunks(SENT_PAGE).map(if blocks { super::closes::fingerprint } else { super::fingerprint }).collect());
    }
    queue_up(copy, piece, &[(0, len)]);
}

/// The first `part` bytes of a taken buffer go up, read with no lock held but the buffer's own
/// ([`super::closes::turn`]).
pub(super) fn send_first(copy: &Arc<Shadow>, part: u64) {
    let Some(piece) = cut(part) else {
        super::no_upload(copy);
        return;
    };
    // SAFETY: the upload memory's mapping, `part` bytes at least, ours until it is queued.
    let into = unsafe { std::slice::from_raw_parts_mut(piece.data, part as usize) };
    if !crate::host::read_title(copy.start as *const u8, into) {
        // A page not readable reads as zeros.
        into.fill(0);
    }
    let i = Upload::Written as usize * 2;
    OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
    OWNED_UPLOADS[i + 1].fetch_add(part, Ordering::Relaxed);
    super::closes::read_only(part);
    queue_up(copy, piece, &[(0, part)]);
}

/// Since the last call: what the thread was handed and did, and who waited for it; `None` while it
/// was handed nothing.
pub(crate) fn counts() -> Option<[u64; 7]> {
    let v = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    (v[0] > 0).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::last_meeting;

    #[test]
    fn a_lock_waits_for_the_last_close_of_its_buffer_and_no_other() {
        let jobs = [(0x1000, 0x2000), (0x8000, 0x9000), (0x1000, 0x2000), (0x4000, 0x5000)];
        let ask = |running, from, to| last_meeting(10, running, jobs.into_iter(), from, to);
        // Nothing runs: the third of the four waiting is the thirteenth.
        assert_eq!(ask(None, 0x1800, 0x1900), Some(13));
        // One runs ahead of them.
        assert_eq!(ask(Some((0x6000, 0x7000)), 0x1800, 0x1900), Some(14));
        assert_eq!(ask(Some((0x6000, 0x7000)), 0x6000, 0x6001), Some(11));
        // The running one's buffer closed again behind it.
        assert_eq!(ask(Some((0x1000, 0x2000)), 0x1000, 0x1001), Some(14));
        // Its end is not in it, and a lock over two buffers waits for the later.
        assert_eq!(ask(None, 0x2000, 0x4000), None);
        assert_eq!(ask(None, 0x1fff, 0x4001), Some(14));
        assert_eq!(last_meeting(10, None, std::iter::empty(), 0, u64::MAX), None);
    }
}
