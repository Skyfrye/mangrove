//! A host view heap's two sets of title slots (those holding buffer views,
//! and those written since the heap pass last took them) as atomic bitmaps
//! (`LARP_BUFFER_INDEX_ATOMIC=1`), and the counts of what the locked sets
//! cost (`LARP_BUFFER_INDEX_ATOMIC=count`).
//!
//! Unset, [`super::host::HostHeap`] keeps the two sets as before: a
//! `BTreeSet` and a `HashSet`, each behind its own lock. Every write of a
//! title slot goes through both, inside the heap's lock over its records.
//!
//! [`SlotBits`]: one bit a slot, and above them one bit a word of slots that
//! says the word may hold a set bit. A writer sets the slot's bit first and
//! the word's bit second; a reader that clears a word's bit looks at the word
//! after. So a set bit is always under a set word bit once its writer is
//! done, and nothing set is ever missed for good. (A writer that finds the
//! word's bit set does not write it, so the two sides each write one place
//! and then read the other: every such step is `SeqCst`, which is what
//! rules out both reading the old value.)

use std::sync::atomic::{AtomicU64, Ordering};

/// What `LARP_BUFFER_INDEX_ATOMIC` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// Unset (or anything not named below): the locked sets, nothing counted.
    Locked,
    /// `count`: the locked sets, each lock tried first, and the counts of
    /// [`line`].
    Count,
    /// `1`: the bitmaps.
    Atomic,
    /// `count1`: the bitmaps, with the writes and their time counted as
    /// `count` does, for a like-for-like reading of the two.
    AtomicCount,
}

impl Mode {
    pub(crate) fn atomic(self) -> bool {
        matches!(self, Mode::Atomic | Mode::AtomicCount)
    }

    pub(crate) fn counts(self) -> bool {
        matches!(self, Mode::Count | Mode::AtomicCount)
    }
}

fn parse(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("1") => Mode::Atomic,
        Some(v) if v.eq_ignore_ascii_case("count") => Mode::Count,
        Some(v) if v.eq_ignore_ascii_case("count1") => Mode::AtomicCount,
        _ => Mode::Locked,
    }
}

/// `LARP_BUFFER_INDEX_ATOMIC`, read once.
pub(crate) fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse(std::env::var("LARP_BUFFER_INDEX_ATOMIC").ok().as_deref());
        if mode != Mode::Locked {
            tracing::info!(?mode, "perf: a view heap's buffer slot index (LARP_BUFFER_INDEX_ATOMIC)");
        }
        mode
    })
}

/// A set of slot numbers below a fixed count, changed and read by any
/// thread without a lock.
pub(crate) struct SlotBits {
    /// One bit a slot.
    words: Box<[AtomicU64]>,
    /// One bit a word of `words`: set while the word may hold a set bit
    /// (never clear over a set bit whose writer is done).
    summary: Box<[AtomicU64]>,
    /// The slots: `[0, count)`.
    count: u32,
}

impl SlotBits {
    pub(crate) fn new(count: u32) -> Self {
        let words = (count as usize).div_ceil(64);
        let zeroed = |n: usize| (0..n).map(|_| AtomicU64::new(0)).collect::<Box<[_]>>();
        Self { words: zeroed(words), summary: zeroed(words.div_ceil(64)), count }
    }

    /// Puts `index` in the set (a slot past the count is left out).
    pub(crate) fn insert(&self, index: u32) {
        if index >= self.count {
            return;
        }
        let word = (index >> 6) as usize;
        // The slot's bit, then its word's: see the module's note.
        self.words[word].fetch_or(1 << (index & 63), Ordering::SeqCst);
        let above = 1u64 << (word & 63);
        let summary = &self.summary[word >> 6];
        // (Mostly set already: no write to a line the readers share.)
        if summary.load(Ordering::SeqCst) & above == 0 {
            summary.fetch_or(above, Ordering::SeqCst);
        }
    }

    /// Takes `index` out of the set; whether it was in.
    pub(crate) fn remove(&self, index: u32) -> bool {
        if index >= self.count {
            return false;
        }
        let bit = 1u64 << (index & 63);
        let word = &self.words[(index >> 6) as usize];
        // (Mostly out already: a slot written with a texture view.)
        word.load(Ordering::SeqCst) & bit != 0 && word.fetch_and(!bit, Ordering::SeqCst) & bit != 0
    }

    pub(crate) fn contains(&self, index: u32) -> bool {
        index < self.count && self.words[(index >> 6) as usize].load(Ordering::SeqCst) & (1 << (index & 63)) != 0
    }

    /// The bits of word `word` as a reader passing over the set finds them.
    /// An empty word under a set word bit has that bit cleared, and is read
    /// again after: a writer between the two reads set its slot's bit before
    /// the second, or sets the word's bit after the clearing.
    fn word(&self, word: usize) -> u64 {
        let bits = self.words[word].load(Ordering::SeqCst);
        if bits != 0 {
            return bits;
        }
        let above = 1u64 << (word & 63);
        let summary = &self.summary[word >> 6];
        summary.fetch_and(!above, Ordering::SeqCst);
        let bits = self.words[word].load(Ordering::SeqCst);
        if bits != 0 {
            summary.fetch_or(above, Ordering::SeqCst);
        }
        bits
    }

    /// Calls `each` with every word that holds a set bit, from word
    /// `from_word` up, in rising order, until it returns false.
    fn words_from(&self, from_word: usize, mut each: impl FnMut(usize, u64) -> bool) {
        for at in from_word >> 6..self.summary.len() {
            let mut above = self.summary[at].load(Ordering::SeqCst);
            if at == from_word >> 6 {
                above &= !0u64 << (from_word & 63);
            }
            while above != 0 {
                let word = at << 6 | above.trailing_zeros() as usize;
                above &= above - 1;
                let bits = self.word(word);
                if bits != 0 && !each(word, bits) {
                    return;
                }
            }
        }
    }

    /// The slots of the set, in rising order.
    pub(crate) fn slots(&self) -> Vec<u32> {
        self.slots_from(0, usize::MAX)
    }

    /// Up to `most` slots of the set from slot `from` up, in rising order.
    pub(crate) fn slots_from(&self, from: u32, most: usize) -> Vec<u32> {
        let mut slots = Vec::new();
        if most == 0 || from >= self.count {
            return slots;
        }
        let first = (from >> 6) as usize;
        self.words_from(first, |word, mut bits| {
            if word == first {
                bits &= !0u64 << (from & 63);
            }
            push_bits(&mut slots, word, bits, most)
        });
        slots
    }

    /// How many slots the set holds.
    pub(crate) fn len(&self) -> usize {
        let mut n = 0;
        self.words_from(0, |_, bits| {
            n += bits.count_ones() as usize;
            true
        });
        n
    }

    /// Empties the set and gives what it held, in rising order. Each word is
    /// taken in one step, so a slot put in meanwhile is given by this call or
    /// is in the set after it, never neither.
    pub(crate) fn take(&self) -> Vec<u32> {
        let mut slots = Vec::new();
        for (at, summary) in self.summary.iter().enumerate() {
            // (Mostly empty: no write.)
            if summary.load(Ordering::SeqCst) == 0 {
                continue;
            }
            let mut above = summary.swap(0, Ordering::SeqCst);
            while above != 0 {
                let word = at << 6 | above.trailing_zeros() as usize;
                above &= above - 1;
                let bits = self.words[word].swap(0, Ordering::SeqCst);
                push_bits(&mut slots, word, bits, usize::MAX);
            }
        }
        slots
    }
}

/// Adds the slots of `bits` (word `word`) to `slots`, rising; false once
/// `slots` holds `most`.
fn push_bits(slots: &mut Vec<u32>, word: usize, mut bits: u64, most: usize) -> bool {
    while bits != 0 {
        if slots.len() >= most {
            return false;
        }
        slots.push((word as u32) << 6 | bits.trailing_zeros());
        bits &= bits - 1;
    }
    slots.len() < most
}

/// The two sets of a view heap as bitmaps.
pub(crate) struct Bits {
    /// Title slots holding buffer views.
    pub(crate) buffers: SlotBits,
    /// Slots written, or gone, since the heap pass last took them.
    pub(crate) changed: SlotBits,
}

impl Bits {
    pub(crate) fn new(count: u32) -> Self {
        Self { buffers: SlotBits::new(count), changed: SlotBits::new(count) }
    }
}

/// Counted with `count` and `count1`, since [`line`] last read them: writes
/// of a title slot that reached the sets, those that found the lock of the
/// buffer slots held, those that found the lock of the changed slots held,
/// and the nanoseconds the writes spent on the sets.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const WRITES: usize = 0;
const HELD_BUFFERS: usize = 1;
const HELD_CHANGED: usize = 2;
const NANOS: usize = 3;

/// Which of a heap's two locks [`lock`] takes.
#[derive(Clone, Copy)]
pub(crate) enum Which {
    Buffers = HELD_BUFFERS as isize,
    Changed = HELD_CHANGED as isize,
}

/// Locks one of a heap's two sets for a writer. With `count` the lock is
/// tried first, and one found held by another thread is counted.
pub(crate) fn lock<T>(set: &std::sync::Mutex<T>, which: Which) -> std::sync::MutexGuard<'_, T> {
    if mode() == Mode::Count {
        match set.try_lock() {
            Ok(guard) => return guard,
            Err(std::sync::TryLockError::Poisoned(e)) => return e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                COUNTS[which as usize].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    set.lock().unwrap_or_else(|e| e.into_inner())
}

/// Times one write's work on the sets while a counting mode is on.
pub(crate) struct Write(Option<std::time::Instant>);

impl Write {
    pub(crate) fn begin(mode: Mode) -> Self {
        Self(mode.counts().then(std::time::Instant::now))
    }
}

impl Drop for Write {
    fn drop(&mut self) {
        if let Some(began) = self.0 {
            COUNTS[WRITES].fetch_add(1, Ordering::Relaxed);
            COUNTS[NANOS].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }
}

/// The meter's line of the counts, per frame over `frames` (`count` and
/// `count1` only; nothing is read or said otherwise).
pub(crate) fn line(frames: f64) {
    let mode = mode();
    if !mode.counts() {
        return;
    }
    let [writes, held_buffers, held_changed, nanos] = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64);
    tracing::info!(
        "buffer slot index ({}): {:.0} writes of a title view slot a frame, {:.3} ms a frame on the two sets ({:.0} ns a write); \
         locks found held by another thread a frame: {:.2} of the buffer slots, {:.2} of the changed slots",
        if mode.atomic() { "bitmaps" } else { "locked sets" },
        writes / frames,
        nanos / 1e6 / frames,
        if writes > 0.0 { nanos / writes } else { 0.0 },
        held_buffers / frames,
        held_changed / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashSet};

    /// xorshift64.
    fn rng(mut seed: u64) -> impl FnMut() -> u64 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        }
    }

    #[test]
    fn the_switch_is_off_unless_it_names_a_mode() {
        assert_eq!(parse(None), Mode::Locked);
        for other in ["", "0", "off", "2", "true", "atomic"] {
            assert_eq!(parse(Some(other)), Mode::Locked, "{other:?}");
        }
        assert_eq!(parse(Some("1")), Mode::Atomic);
        assert_eq!(parse(Some(" 1 ")), Mode::Atomic);
        assert_eq!(parse(Some("count")), Mode::Count);
        assert_eq!(parse(Some("COUNT")), Mode::Count);
        assert_eq!(parse(Some("count1")), Mode::AtomicCount);
        assert!(!Mode::Locked.atomic() && !Mode::Locked.counts());
        assert!(!Mode::Count.atomic() && Mode::Count.counts());
        assert!(Mode::Atomic.atomic() && !Mode::Atomic.counts());
        assert!(Mode::AtomicCount.atomic() && Mode::AtomicCount.counts());
    }

    /// The heap's use of the two sets, step for step, on the locked sets and
    /// on the bitmaps: every answer is the same, the buffer slots come in the
    /// same (rising) order, and the changed slots are the same set.
    #[test]
    fn a_random_history_answers_as_the_two_locked_sets_do() {
        // Counts that are and are not multiples of 64 and of 4096.
        for (count, seed) in [(1u32, 1u64), (63, 2), (64, 3), (65, 4), (1000, 5), (4096, 6), (4097, 7), (70_001, 8)] {
            let mut next = rng(0x9E37_79B9_7F4A_7C15 ^ seed);
            let (mut buffers, mut changed) = (BTreeSet::<u32>::new(), HashSet::<u32>::new());
            let bits = Bits::new(count);
            for step in 0..40_000 {
                let r = next();
                // Slots crowd at the low end and at the heap's end, and a few lie past it.
                let index = match r >> 60 {
                    0..=5 => (r >> 8) as u32 % count,
                    6..=9 => (r >> 8) as u32 % count.min(200),
                    10..=13 => count - 1 - (r >> 8) as u32 % count.min(130),
                    _ => count + (r >> 8) as u32 % 100,
                };
                match r % 16 {
                    // A write of a buffer view (`note_buffer`, a view with a stride).
                    0..=5 => {
                        if index < count {
                            buffers.insert(index);
                            changed.insert(index);
                            bits.buffers.insert(index);
                            bits.changed.insert(index);
                        }
                    }
                    // A write of another view, or of none.
                    6..=9 => {
                        let was = buffers.remove(&index);
                        assert_eq!(bits.buffers.remove(index), was, "count {count} step {step} slot {index}");
                        if was {
                            changed.insert(index);
                            bits.changed.insert(index);
                        }
                    }
                    // The title's free of a slot (`buffer_slot_freed`).
                    10 | 11 => {
                        let was = buffers.contains(&index);
                        assert_eq!(bits.buffers.contains(index), was, "count {count} step {step} slot {index}");
                        if was {
                            changed.insert(index);
                            bits.changed.insert(index);
                        }
                    }
                    12 => assert_eq!(bits.changed.contains(index), changed.contains(&index)),
                    // The heap pass's take of the changed slots.
                    13 => {
                        let mut want: Vec<u32> = std::mem::take(&mut changed).into_iter().collect();
                        want.sort_unstable();
                        assert_eq!(bits.changed.take(), want, "count {count} step {step}");
                        assert_eq!(bits.changed.take(), [0u32; 0]);
                    }
                    // Its list of the buffer slots, whole and in shares.
                    14 => {
                        let want: Vec<u32> = buffers.iter().copied().collect();
                        assert_eq!(bits.buffers.slots(), want, "count {count} step {step}");
                        assert_eq!(bits.buffers.len(), buffers.len());
                    }
                    _ => {
                        let most = (r >> 40) as usize % 70;
                        let want: Vec<u32> = buffers.range(index..).take(most).copied().collect();
                        assert_eq!(bits.buffers.slots_from(index, most), want, "count {count} step {step} from {index} most {most}");
                    }
                }
            }
            let want: Vec<u32> = buffers.iter().copied().collect();
            assert_eq!(bits.buffers.slots(), want);
        }
    }

    #[test]
    fn the_slots_come_in_rising_order() {
        let bits = SlotBits::new(300_000);
        let mut next = rng(77);
        let mut put: Vec<u32> = (0..5000).map(|_| next() as u32 % 300_000).collect();
        for &index in &put {
            bits.insert(index);
        }
        put.sort_unstable();
        put.dedup();
        let slots = bits.slots();
        assert!(slots.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(slots, put);
        let taken = bits.take();
        assert_eq!(taken, put);
        assert!(bits.slots().is_empty() && bits.len() == 0);
    }

    /// A heap whose count is no multiple of 64: its last slot is kept, the
    /// slots past it are not, and no list names one.
    #[test]
    fn a_heap_whose_size_is_no_multiple_of_64() {
        for count in [1u32, 2, 63, 65, 127, 129, 4095, 4097, 1_000_003] {
            let bits = SlotBits::new(count);
            assert_eq!(bits.words.len(), (count as usize).div_ceil(64));
            let last = count - 1;
            bits.insert(last);
            bits.insert(0);
            for past in [count, count + 1, count + 63, count + 64, u32::MAX] {
                bits.insert(past);
                assert!(!bits.contains(past));
                assert!(!bits.remove(past));
                assert!(bits.slots_from(past, 9).is_empty());
            }
            let want: Vec<u32> = if last == 0 { vec![0] } else { vec![0, last] };
            assert_eq!(bits.slots(), want, "count {count}");
            assert_eq!(bits.len(), want.len());
            assert_eq!(bits.slots_from(last, 9), [last]);
            assert!(bits.contains(last));
            assert_eq!(bits.take(), want);
            assert!(!bits.contains(last));
        }
        let none = SlotBits::new(0);
        none.insert(0);
        assert!(none.slots().is_empty() && none.take().is_empty() && !none.remove(0) && none.len() == 0);
    }

    /// A word emptied by removals is passed over, and a slot put in it after
    /// is found again (the word's bit is cleared by a reader and set by the
    /// next writer).
    #[test]
    fn an_emptied_word_is_found_again_when_written() {
        let bits = SlotBits::new(10_000);
        bits.insert(5000);
        assert!(bits.remove(5000));
        assert!(!bits.remove(5000));
        assert!(bits.slots().is_empty());
        assert_eq!(bits.summary[1].load(Ordering::Relaxed), 0, "the reader cleared the empty word's bit");
        bits.insert(5001);
        assert_eq!(bits.slots(), [5001]);
        assert_eq!(bits.take(), [5001]);
        bits.insert(5002);
        assert_eq!(bits.take(), [5002]);
    }

    /// Eight threads name slots while one takes: every slot named is given by
    /// some take, or by the one after the writers are done.
    #[test]
    fn eight_writers_and_one_taker_lose_no_slot() {
        const COUNT: u32 = 20_011;
        const ROUNDS: u32 = 40;
        let bits = SlotBits::new(COUNT);
        let done = std::sync::atomic::AtomicBool::new(false);
        // How often each slot was named, and how often taken.
        let named: Vec<AtomicU64> = (0..COUNT).map(|_| AtomicU64::new(0)).collect();
        let mut taken = vec![0u64; COUNT as usize];
        std::thread::scope(|s| {
            let writers: Vec<_> = (0..8u32)
                .map(|t| {
                    let (bits, named) = (&bits, &named);
                    s.spawn(move || {
                        // Each thread names its own slots (every eighth), so a
                        // take between two namings of a slot gives it twice.
                        for _ in 0..ROUNDS {
                            for index in (t..COUNT).step_by(8) {
                                bits.insert(index);
                                named[index as usize].fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    })
                })
                .collect();
            let taker = s.spawn(|| {
                let mut taken = vec![0u64; COUNT as usize];
                loop {
                    let over = done.load(Ordering::SeqCst);
                    let slots = bits.take();
                    assert!(slots.windows(2).all(|w| w[0] < w[1]));
                    for index in slots {
                        taken[index as usize] += 1;
                    }
                    if over {
                        return taken;
                    }
                }
            });
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::SeqCst);
            taken = taker.join().unwrap();
        });
        assert!(bits.take().is_empty(), "nothing is left after the last take");
        for (index, (named, &taken)) in named.iter().zip(&taken).enumerate() {
            let named = named.load(Ordering::Relaxed);
            assert_eq!(named, u64::from(ROUNDS));
            assert!((1..=named).contains(&taken), "slot {index}: named {named} times, taken {taken}");
        }
    }

    /// Eight threads put slots in and take their own out while one lists:
    /// a slot that stays in is in every list, a list never names a slot
    /// nobody put in, and after the writers the set is exactly what stayed.
    #[test]
    fn eight_writers_and_one_reader_agree_on_what_stays() {
        const COUNT: u32 = 9_973;
        let bits = SlotBits::new(COUNT);
        // Slots that stay: every third, put in before the readers start.
        let stays = |index: u32| index % 3 == 0;
        for index in (0..COUNT).filter(|&i| stays(i)) {
            bits.insert(index);
        }
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let writers: Vec<_> = (0..8u32)
                .map(|t| {
                    let bits = &bits;
                    s.spawn(move || {
                        for _ in 0..60 {
                            for index in (t..COUNT).step_by(8).filter(|&i| !stays(i)) {
                                bits.insert(index);
                            }
                            for index in (t..COUNT).step_by(8).filter(|&i| !stays(i)) {
                                assert!(bits.remove(index));
                            }
                        }
                    })
                })
                .collect();
            let reader = s.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    let slots = bits.slots();
                    assert!(slots.windows(2).all(|w| w[0] < w[1]));
                    assert!(slots.iter().all(|&i| i < COUNT));
                    let kept = slots.iter().filter(|&&i| stays(i)).count();
                    assert_eq!(kept, (COUNT as usize).div_ceil(3), "a slot that stays is in every list");
                }
            });
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::SeqCst);
            reader.join().unwrap();
        });
        let want: Vec<u32> = (0..COUNT).filter(|&i| stays(i)).collect();
        assert_eq!(bits.slots(), want);
        assert_eq!(bits.len(), want.len());
    }

    /// Not a test of right and wrong: what one write costs on each form, one
    /// thread (the heap's writers run one at a time, under its lock over its
    /// records). Run with `--ignored --nocapture`.
    #[test]
    #[ignore = "a timing, for the report"]
    fn timing_of_one_thread_writes() {
        const COUNT: u32 = 1_000_000;
        const WRITES: usize = 2_000_000;
        let mut next = rng(99);
        // Half the heap's slots hold buffers; writes alternate a buffer view and a texture view.
        let slots: Vec<u32> = (0..WRITES).map(|_| next() as u32 % COUNT).collect();
        let buffers = std::sync::Mutex::new(BTreeSet::<u32>::new());
        let changed = std::sync::Mutex::new(HashSet::<u32>::new());
        let bits = Bits::new(COUNT);
        for &index in slots.iter().step_by(4) {
            buffers.lock().unwrap().insert(index);
            bits.buffers.insert(index);
        }
        let began = std::time::Instant::now();
        for (n, &index) in slots.iter().enumerate() {
            let was = {
                let mut buffers = buffers.lock().unwrap_or_else(|e| e.into_inner());
                if n % 2 == 0 {
                    buffers.insert(index);
                    true
                } else {
                    buffers.remove(&index)
                }
            };
            if was {
                changed.lock().unwrap_or_else(|e| e.into_inner()).insert(index);
            }
            if n % 20_000 == 19_999 {
                std::hint::black_box(std::mem::take(&mut *changed.lock().unwrap()));
            }
        }
        let locked = began.elapsed().as_nanos() as f64 / WRITES as f64;
        let began = std::time::Instant::now();
        for (n, &index) in slots.iter().enumerate() {
            let was = if n % 2 == 0 {
                bits.buffers.insert(index);
                true
            } else {
                bits.buffers.remove(index)
            };
            if was {
                bits.changed.insert(index);
            }
            if n % 20_000 == 19_999 {
                std::hint::black_box(bits.changed.take());
            }
        }
        let atomic = began.elapsed().as_nanos() as f64 / WRITES as f64;
        eprintln!("one thread, {WRITES} writes over {COUNT} slots: locked sets {locked:.1} ns a write, bitmaps {atomic:.1} ns a write");
    }
}
