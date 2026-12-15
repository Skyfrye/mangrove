//! The heap pass's refreshes of its host copies as one step
//! (`LARP_HEAP_BULK_REFRESH=1`, off).
//!
//! The pass asks every copy its picked views read, some 6,100 a frame, one
//! `Step::Refresh` each, each with a hash insert (the list's `refreshed`, so
//! that a later ask of the same range pushes nothing) and a clone of the
//! copy. With the switch on, the pass pushes one `Step::RefreshMany` for the
//! whole published list instead, and a walker of the list's steps
//! (`HostList::deferred_expanded`) turns it into the same `Step::Refresh`es,
//! in the same place and order, before it reads them. Until then the list
//! answers "was this range asked" from the bundle's index.
//!
//! `LARP_HEAP_PASS_CHECK=1` (off, with the switch on): the pass works out
//! the keys the old per-copy loop would have pushed, from the spans
//! themselves, and the expansion compares them with the keys it makes: same
//! (copy, address, bytes), same order. A mismatch is counted
//! ([`HEAP_BULK`]) and the first 20 said; nothing panics.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::host::{FastMap, FastSet};
use crate::shadow::Shadow;

/// A copy and the range the pass refreshes of it (`draw::HeapSpan`).
pub(crate) type Span = (Arc<Shadow>, u64, u64);

/// A key of the list's `refreshed`: copy pointer, address, bytes.
pub(crate) type Key = (usize, usize, usize);

/// Counters: bulk steps pushed, passes that went the old way though the
/// switch is on, mismatches of the check, keys the check compared.
pub(crate) static HEAP_BULK: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_HEAP_BULK_REFRESH").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("LARP_HEAP_BULK_REFRESH=1: the heap pass's refreshes are one step, expanded at the list's walkers");
        }
        on
    })
}

pub(crate) fn check_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_HEAP_PASS_CHECK").is_ok_and(|v| v.trim() == "1"))
}

/// What a span's copy is, as the old per-copy loop decided by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Meta {
    pub ptr: usize,
    /// `Shadow::unwatched`: copied whole by every refresh (owned copies are).
    pub unwatched: bool,
    /// `Shadow::only_held`: its card buffer is the layer's; it is held, no step.
    pub owned: bool,
    /// `start + len` of the copy, for the clamp.
    pub end: u64,
    pub from: u64,
    pub to: u64,
}

impl Meta {
    pub(crate) fn of(span: &Span) -> Meta {
        let (shadow, from, to) = span;
        Meta {
            ptr: Arc::as_ptr(shadow) as usize,
            unwatched: shadow.unwatched(),
            owned: shadow.only_held(),
            end: shadow.end(),
            from: *from,
            to: *to,
        }
    }

    /// The bytes the ask names: `refresh_in`'s `len.min(start + len - address)`.
    fn clamped(&self) -> usize {
        (self.to - self.from).min(self.end - self.from) as usize
    }

    fn key(&self) -> Key {
        (self.ptr, self.from as usize, self.clamped())
    }
}

/// The published spans sorted into what the pass can push in bulk and what
/// it asks one by one.
pub(crate) struct Bundle {
    pub spans: Arc<[Span]>,
    /// The spans that push a plain refresh: index, bytes (clamped).
    pub plain: Vec<(u32, usize)>,
    /// Their (address, bytes) by copy.
    pub index: FastMap<usize, (usize, usize)>,
    /// The spans of memory not write-watched, all of copies the layer holds
    /// (they push no step; the old loop does them, once per frame).
    pub special: Vec<u32>,
    /// False when a span pushes a step in a way the bundle does not model
    /// (a copy not write-watched that is not held, a copy twice); the pass
    /// then goes the old way.
    pub usable: bool,
    /// `Shadow::unwatched_gen` when built: a later change makes it unusable.
    pub generation: u64,
}

impl Bundle {
    pub(crate) fn build(spans: Arc<[Span]>) -> Bundle {
        let metas: Vec<Meta> = spans.iter().map(Meta::of).collect();
        let c = classify(&metas);
        Bundle { spans, plain: c.plain, index: c.index, special: c.special, usable: c.usable, generation: crate::shadow::unwatched_gen() }
    }

    /// Whether the bundle may stand in for the old loop now.
    pub(crate) fn current(&self) -> bool {
        self.usable && self.generation == crate::shadow::unwatched_gen()
    }
}

pub(crate) struct Classified {
    pub plain: Vec<(u32, usize)>,
    pub index: FastMap<usize, (usize, usize)>,
    pub special: Vec<u32>,
    pub usable: bool,
}

pub(crate) fn classify(metas: &[Meta]) -> Classified {
    let mut c = Classified { plain: Vec::new(), index: Default::default(), special: Vec::new(), usable: true };
    for (i, m) in metas.iter().enumerate() {
        if m.unwatched {
            // Owned copies push no step; an unwatched copy that pushes one
            // would interleave with the plain ones by the frame's `whole`.
            if m.owned {
                c.special.push(i as u32);
            } else {
                c.usable = false;
            }
            continue;
        }
        if m.owned || m.to < m.from || m.end < m.from {
            c.usable = false;
            continue;
        }
        let key = m.key();
        if c.index.insert(m.ptr, (key.1, key.2)).is_some() {
            c.usable = false;
        }
        c.plain.push((i as u32, key.2));
    }
    c
}

/// The keys the old loop pushes for `metas` over a list whose `refreshed`
/// holds `before`, in order: a key already there pushes nothing.
pub(crate) fn old_plan(metas: &[Meta], before: &FastSet<Key>) -> Vec<Key> {
    let mut seen = before.clone();
    let mut out = Vec::new();
    for m in metas {
        if m.unwatched || m.owned {
            continue;
        }
        let key = m.key();
        if seen.insert(key) {
            out.push(key);
        }
    }
    out
}

/// The copies of `index` that `before` already holds the key of: what a
/// bulk step leaves out.
pub(crate) fn skipped(index: &FastMap<usize, (usize, usize)>, before: &FastSet<Key>) -> FastSet<usize> {
    before.iter().filter(|k| index.get(&k.0) == Some(&(k.1, k.2))).map(|k| k.0).collect()
}

/// The keys of the expansion of `plain` less `skip`, in order.
pub(crate) fn new_plan(metas: &[Meta], plain: &[(u32, usize)], skip: &FastSet<usize>) -> Vec<Key> {
    plain
        .iter()
        .filter(|(i, _)| !skip.contains(&metas[*i as usize].ptr))
        .map(|&(i, len)| (metas[i as usize].ptr, metas[i as usize].from as usize, len))
        .collect()
}

/// One bulk step: the bundle, the copies a list's earlier ask already
/// covered, and (with the check) the keys the old loop would have pushed.
pub(crate) struct Run {
    pub bundle: Arc<Bundle>,
    pub skip: FastSet<usize>,
    pub expected: Option<Vec<Key>>,
}

impl Run {
    /// Whether this run covers `key` (as `refreshed` would have it).
    pub(crate) fn has(&self, key: &Key) -> bool {
        self.bundle.index.get(&key.0) == Some(&(key.1, key.2)) && !self.skip.contains(&key.0)
    }

    pub(crate) fn pushes(&self) -> usize {
        self.bundle.plain.len() - self.skip.len().min(self.bundle.plain.len())
    }

    /// The check: the keys of the steps the expansion made against the old
    /// loop's. Counted and said, never fatal.
    pub(crate) fn compare(&self, made: &[Key]) {
        let Some(expected) = &self.expected else { return };
        HEAP_BULK[3].fetch_add(made.len() as u64, Ordering::Relaxed);
        if made == expected.as_slice() {
            return;
        }
        let n = made.len().max(expected.len());
        let mut said = 0;
        for i in 0..n {
            if made.get(i) != expected.get(i) {
                HEAP_BULK[2].fetch_add(1, Ordering::Relaxed);
                static SAID: AtomicU64 = AtomicU64::new(0);
                if said < 3 && SAID.fetch_add(1, Ordering::Relaxed) < 20 {
                    tracing::warn!(
                        at = i,
                        bulk = ?made.get(i),
                        old = ?expected.get(i),
                        bulk_len = made.len(),
                        old_len = expected.len(),
                        "heap pass check: a bulk refresh differs from the per-copy plan (copy, address, bytes)"
                    );
                    said += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(seed: u64) -> impl FnMut() -> u64 {
        let mut s = seed;
        move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            s >> 33
        }
    }

    fn metas(next: &mut dyn FnMut() -> u64, n: usize) -> Vec<Meta> {
        (0..n)
            .map(|i| {
                let from = (next() % 8) * 4096;
                let to = from + (next() % 8 + 1) * 4096;
                let owned = next() % 7 == 0;
                Meta {
                    ptr: 0x1000 + i * 0x100,
                    unwatched: owned,
                    owned,
                    // Some copies end inside the range (the clamp).
                    end: to - if next() % 5 == 0 { 100 } else { 0 },
                    from,
                    to,
                }
            })
            .collect()
    }

    #[test]
    fn the_bulk_plan_is_the_old_plan_for_any_earlier_asks() {
        let mut next = rng(7);
        for round in 0..2_000 {
            let n = (next() % 40) as usize;
            let m = metas(&mut next, n);
            let c = classify(&m);
            assert!(c.usable);
            // Earlier asks of the list: some of these copies' keys, some
            // with another range, some of other copies.
            let mut before: FastSet<Key> = Default::default();
            for _ in 0..(next() % 6) {
                if let Some(x) = m.get((next() % 50) as usize) {
                    let mut k = x.key();
                    if next() % 3 == 0 {
                        k.2 += 4096;
                    }
                    before.insert(k);
                }
                before.insert((0xdead + (next() % 9) as usize, 0, 4096));
            }
            let skip = skipped(&c.index, &before);
            assert_eq!(old_plan(&m, &before), new_plan(&m, &c.plain, &skip), "round {round}");
        }
    }

    #[test]
    fn membership_answers_as_the_refreshed_set_would() {
        let mut next = rng(11);
        let m = metas(&mut next, 30);
        let c = classify(&m);
        let spans_before: FastSet<Key> = m.iter().take(5).map(Meta::key).collect();
        let skip = skipped(&c.index, &spans_before);
        // A key the old loop pushed is in `refreshed` afterwards; the run has
        // every pushed key and none it skipped.
        let pushed = old_plan(&m, &spans_before);
        for k in &pushed {
            assert_eq!(c.index.get(&k.0), Some(&(k.1, k.2)));
            assert!(!skip.contains(&k.0));
        }
        for k in &spans_before {
            if c.index.get(&k.0) == Some(&(k.1, k.2)) {
                assert!(skip.contains(&k.0));
            }
        }
    }

    #[test]
    fn an_unwatched_copy_that_is_not_held_or_a_copy_twice_makes_the_bundle_unusable() {
        let base = Meta { ptr: 1, unwatched: false, owned: false, end: 9000, from: 0, to: 4096 };
        assert!(classify(&[base]).usable);
        assert!(!classify(&[Meta { unwatched: true, ..base }]).usable);
        assert!(!classify(&[base, base]).usable);
        assert!(classify(&[Meta { unwatched: true, owned: true, ..base }]).usable);
    }
}
