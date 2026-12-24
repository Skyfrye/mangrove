//! `LARP_TABLE_LOCKS=1` (off by default): per-block locks for the title's global blocks' shared tables
//! (`crate::hooks::global_tables`), where otherwise one lock serves every block.
//!
//! A block's table is rewritten by its first bind of a frame, and no other thread may record
//! from it meanwhile. Each block has a lock of its own, so the recording threads, which all
//! begin with their phases' first binds, wait only for the block they need themselves (with the one lock,
//! lighting waited for the blocks the geometry phases were rewriting). A bind made inside another block's
//! rewrite waits for its own block as long as it takes, unless two such waits could each hold what the other
//! waits for: only then it gives up after 2 ms and goes on without the lock, as the title itself does. Such a
//! bind may meet a table being rewritten (a draw reads a null view for a frame), so give-ups are counted and
//! logged ([`text`]): a run is clean only with none.
//! Port of kaix777/kaixabank 64f70c33bb (GPL-3.0); there every nested wait gave up after 2 ms.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

/// More than the title's blocks; one that is past the end shares the last lock.
const LOCKS: usize = 64;

/// How long a bind made inside another block's rewrite waits for its own block where the waits seen
/// so far could close a circle ([`circle`]). Past this it goes on without the lock.
const NESTED_WAIT: Duration = Duration::from_millis(2);

static TABLES: [Mutex<()>; LOCKS] = [const { Mutex::new(()) }; LOCKS];

/// Bit `b` of entry `h`: some thread that held `h` has waited for `b`. Never cleared, so a circle of
/// waits at any time is a circle here.
static EDGES: [AtomicU64; LOCKS] = [const { AtomicU64::new(0) }; LOCKS];

/// First binds of a block, those made inside another block's rewrite, those of them that had to
/// wait, and those that gave up.
static FIRST: AtomicU64 = AtomicU64::new(0);
static NESTED: AtomicU64 = AtomicU64::new(0);
static NESTED_WAITS: AtomicU64 = AtomicU64::new(0);
static GIVE_UPS: AtomicU64 = AtomicU64::new(0);

fn bits(mut set: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        (set != 0).then(|| {
            let at = set.trailing_zeros() as usize;
            set &= set - 1;
            at
        })
    })
}

/// Whether a wait for `block` by a thread that holds `holds` could be part of a circle. The wait's own
/// edges are set before the look (both sequentially consistent), so of the threads that close a circle
/// the last to set its edge sees all of it.
fn circle(edges: &[AtomicU64; LOCKS], block: usize, holds: u64) -> bool {
    for held in bits(holds) {
        edges[held].fetch_or(1 << block, Ordering::SeqCst);
    }
    let (mut reached, mut todo) = (0u64, 1u64 << block);
    while todo != 0 {
        reached |= todo;
        todo = bits(todo).fold(0, |set, at| set | edges[at].load(Ordering::SeqCst)) & !reached;
    }
    reached & holds != 0
}

fn counted(count: &AtomicU64) {
    let n = count.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let text = text();
        if std::ptr::eq(count, &GIVE_UPS) {
            tracing::warn!("a nested bind went on without its block's lock{text}");
        } else {
            tracing::info!("table locks (LARP_TABLE_LOCKS=1){text}");
        }
    }
}

/// The counts and the waits seen (`held>waited for`), for the log and the bench's end lines; empty
/// with the switch off.
pub(crate) fn text() -> String {
    if !each_its_own() {
        return String::new();
    }
    let n = |c: &AtomicU64| c.load(Ordering::Relaxed);
    let edges = EDGES.iter().enumerate().flat_map(|(h, to)| bits(to.load(Ordering::Relaxed)).map(move |b| format!("{h}>{b}")));
    format!(
        "; table locks since the start: {} first binds, {} nested, {} nested waits, {} give-ups, edges [{}]",
        n(&FIRST), n(&NESTED), n(&NESTED_WAITS), n(&GIVE_UPS), edges.collect::<Vec<_>>().join(" ")
    )
}

thread_local! {
    /// The blocks whose locks this thread holds, a bit each.
    static HOLDS: Cell<u64> = const { Cell::new(0) };
}

/// A block's lock, held by this thread for one rewrite.
pub(crate) struct Held {
    bit: u64,
    _lock: MutexGuard<'static, ()>,
}

impl Drop for Held {
    fn drop(&mut self) {
        HOLDS.set(HOLDS.get() & !self.bit);
    }
}

/// Whether each block has its own lock (`LARP_TABLE_LOCKS=1`; study words `tl` and `notl`, base and
/// lever in turn: across a change two threads may rewrite one block at once, as they do
/// without the layer).
pub(crate) fn each_its_own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var("LARP_TABLE_LOCKS").is_ok_and(|v| v.trim() == "1"));
    (on || larp_gpu::perfprobe::word("tl")) && !larp_gpu::perfprobe::word("notl")
}

/// The lock to hold while `block`'s table may be rewritten. None: this thread is inside a
/// rewrite that covers it, or its wait could have been part of a circle and it gave up.
pub(crate) fn enter(block: usize) -> Option<Held> {
    enter_as(block, each_its_own())
}

fn enter_as(block: usize, each_its_own: bool) -> Option<Held> {
    let at = if each_its_own { block.min(LOCKS - 1) } else { 0 };
    let (bit, holds) = (1u64 << at, HOLDS.get());
    if holds & bit != 0 {
        return None;
    }
    counted(&FIRST);
    if holds != 0 {
        counted(&NESTED);
    }
    let lock = match TABLES[at].try_lock() {
        Ok(lock) => lock,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            if holds != 0 {
                counted(&NESTED_WAITS);
            }
            if holds != 0 && circle(&EDGES, at, holds) {
                let Some(lock) = within(&TABLES[at], NESTED_WAIT) else {
                    counted(&GIVE_UPS);
                    return None;
                };
                lock
            } else {
                TABLES[at].lock().unwrap_or_else(|e| e.into_inner())
            }
        }
    };
    HOLDS.set(holds | bit);
    Some(Held { bit, _lock: lock })
}

fn within(lock: &'static Mutex<()>, most: Duration) -> Option<MutexGuard<'static, ()>> {
    let began = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(held) => return Some(held),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if began.elapsed() < most => std::thread::yield_now(),
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GIVE_UPS, LOCKS, NESTED_WAIT, circle, enter_as};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::channel;
    use std::time::Duration;

    const SOON: Duration = Duration::from_millis(50);
    const SURELY: Duration = Duration::from_secs(20);

    /// Takes `block` on another thread; the receiver hears when it has it.
    fn elsewhere(block: usize, each: bool) -> (std::sync::mpsc::Receiver<bool>, std::thread::JoinHandle<()>) {
        let (said, heard) = channel();
        let thread = std::thread::spawn(move || {
            let held = enter_as(block, each);
            let _ = said.send(held.is_some());
        });
        (heard, thread)
    }

    #[test]
    fn a_block_waits_for_itself_and_for_no_other() {
        let held = enter_as(40, true).unwrap();
        let (other, a) = elsewhere(41, true);
        assert_eq!(other.recv_timeout(SURELY), Ok(true));
        let (same, b) = elsewhere(40, true);
        assert!(same.recv_timeout(SOON).is_err());
        drop(held);
        assert_eq!(same.recv_timeout(SURELY), Ok(true));
        a.join().unwrap();
        b.join().unwrap();
    }

    #[test]
    fn with_one_lock_blocks_wait_for_each_other_and_a_bind_inside_passes() {
        let held = enter_as(42, false).unwrap();
        assert!(enter_as(43, false).is_none());
        let (other, a) = elsewhere(43, false);
        assert!(other.recv_timeout(SOON).is_err());
        drop(held);
        assert_eq!(other.recv_timeout(SURELY), Ok(true));
        a.join().unwrap();
    }

    #[test]
    fn a_nested_wait_with_no_circle_gets_the_lock_however_long_it_takes() {
        let _outer = enter_as(50, true).unwrap();
        assert!(enter_as(50, true).is_none());
        drop(enter_as(51, true).unwrap());
        let (said, heard) = channel();
        let thread = std::thread::spawn(move || {
            let held = enter_as(52, true);
            said.send(()).unwrap();
            std::thread::sleep(NESTED_WAIT * 25);
            drop(held);
        });
        heard.recv().unwrap();
        let began = std::time::Instant::now();
        assert!(enter_as(52, true).is_some());
        assert!(began.elapsed() > NESTED_WAIT * 5);
        thread.join().unwrap();
    }

    /// Two threads, each holding what the other then waits for: both end, one of them at least without
    /// the lock, and both locks are free after.
    #[test]
    fn a_circle_made_from_both_sides_ends() {
        let both = std::sync::Arc::new(std::sync::Barrier::new(2));
        let (said, heard) = channel();
        for (mine, other) in [(54, 55), (55, 54)] {
            let (both, said) = (both.clone(), said.clone());
            std::thread::spawn(move || {
                let _mine = enter_as(mine, true).unwrap();
                both.wait();
                let got = enter_as(other, true).is_some();
                said.send(got).unwrap();
            });
        }
        let got = [heard.recv_timeout(SURELY).unwrap(), heard.recv_timeout(SURELY).unwrap()];
        assert!(got.contains(&false));
        assert!(GIVE_UPS.load(Ordering::Relaxed) >= 1);
        for block in [54, 55] {
            let (free, thread) = elsewhere(block, true);
            assert_eq!(free.recv_timeout(SURELY), Ok(true));
            thread.join().unwrap();
        }
    }

    #[test]
    fn a_circle_is_seen_over_several_blocks_and_by_the_last_to_close_it() {
        let edges = [const { AtomicU64::new(0) }; LOCKS];
        assert!(!circle(&edges, 2, 1 << 1));
        assert!(!circle(&edges, 3, 1 << 2));
        assert!(!circle(&edges, 3, 1 << 1 | 1 << 2));
        assert!(!circle(&edges, 63, 1 << 3));
        assert!(circle(&edges, 1, 1 << 63));
        // The one before it, asked again, sees it too.
        assert!(circle(&edges, 2, 1 << 1));
    }
}
