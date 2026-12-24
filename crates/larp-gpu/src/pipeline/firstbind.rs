//! From skuza-oss/vodka 0.9.0 (e71f45a `pipeline/host.rs`), GPL-3.0-or-later.

use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};

/// Serializes the first `SetPipelineState` of each host PSO across threads
/// (their #2624, #911).
///
/// With deferred lists several translation threads can bind the same new PSO
/// at the same moment. On NVIDIA drivers (seen on 621.24 and 621.47, RTX 3080
/// to RTX 5050) two such first binds have faulted together on one driver
/// object: `nvwgf2umx.dll` reads `0x444` from a null pointer, or the driver
/// fast-fails (0xC0000409) a moment later. D3D12 allows the overlap; the
/// driver presumably finishes per-PSO work on its first bind and does not
/// guard that against a second thread. One thread now binds first while the
/// others for that PSO wait; every later bind skips the lock after a single
/// acquire load. The locks are striped by PSO address so first
/// binds of different PSOs mostly still run in parallel.
/// `LARP_PSO_FIRST_BIND_LOCK=0` turns this off.
#[derive(Default)]
pub(crate) struct FirstBind(AtomicBool);

/// Lock stripes for [`FirstBind`]: a power of two.
const FIRST_BIND_STRIPES: usize = 64;

static FIRST_BIND_LOCKS: [Mutex<()>; FIRST_BIND_STRIPES] =
    [const { Mutex::new(()) }; FIRST_BIND_STRIPES];

fn first_bind_lock_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_first_bind_lock(std::env::var("LARP_PSO_FIRST_BIND_LOCK").ok().as_deref()))
}

/// On unless the variable is `0`, `off`, `false` or `no`.
fn parse_first_bind_lock(raw: Option<&str>) -> bool {
    !raw.map(str::trim).is_some_and(|v| {
        ["0", "off", "false", "no"].iter().any(|off| v.eq_ignore_ascii_case(off))
    })
}

/// The stripe for the object at `key`: its low bits are alignment, so mix
/// the address before taking the stripe.
fn first_bind_stripe(key: usize) -> usize {
    let mixed = (key as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (mixed >> 58) as usize & (FIRST_BIND_STRIPES - 1)
}

impl FirstBind {
    /// Runs `bind` for the object at `key`: under its stripe's lock until a
    /// first bind of it has returned, then without any lock.
    pub(crate) fn run<R>(&self, key: usize, bind: impl FnOnce() -> R) -> R {
        self.run_if(first_bind_lock_enabled, key, bind)
    }

    /// [`FirstBind::run`], with the lock only if `enabled`, which is asked
    /// only while no first bind has returned.
    #[inline]
    fn run_if<R>(&self, enabled: impl FnOnce() -> bool, key: usize, bind: impl FnOnce() -> R) -> R {
        // Acquire: whatever the finished first bind did happens before ours.
        if self.0.load(std::sync::atomic::Ordering::Acquire) || !enabled() {
            return bind();
        }
        self.run_locked(key, bind)
    }

    #[cold]
    #[inline(never)]
    fn run_locked<R>(&self, key: usize, bind: impl FnOnce() -> R) -> R {
        // `SetPipelineState` returns nothing and does not call back into the
        // layer, so a poisoned stripe guards nothing broken.
        let _held = FIRST_BIND_LOCKS[first_bind_stripe(key)].lock().unwrap_or_else(|e| e.into_inner());
        let result = bind();
        self.0.store(true, std::sync::atomic::Ordering::Release);
        result
    }

    #[cfg(test)]
    fn done(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_bind_lock_is_on_unless_turned_off() {
        for raw in [None, Some(""), Some("1"), Some("on"), Some(" yes ")] {
            assert!(parse_first_bind_lock(raw), "{raw:?}");
        }
        for raw in [Some("0"), Some(" off\r"), Some("FALSE"), Some("No")] {
            assert!(!parse_first_bind_lock(raw), "{raw:?}");
        }
    }

    #[test]
    fn first_bind_stripes_spread_aligned_addresses() {
        let used: std::collections::HashSet<usize> =
            (0..256usize).map(|i| first_bind_stripe(0x1_2340_0000 + i * 0x100)).collect();
        assert!(used.iter().all(|&s| s < FIRST_BIND_STRIPES));
        assert!(used.len() > FIRST_BIND_STRIPES / 2, "{} stripes used", used.len());
    }

    #[test]
    fn first_binds_of_one_pso_never_overlap_and_later_binds_skip_the_lock() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        use std::sync::mpsc::channel;
        let key = 0x7ff0_1234_5670;
        let stripe = &FIRST_BIND_LOCKS[first_bind_stripe(key)];
        let (first, finished) = (&FirstBind::default(), &AtomicBool::new(false));
        std::thread::scope(|scope| {
            let (entered, is_in) = channel();
            let (let_go, go) = channel::<()>();
            scope.spawn(move || {
                first.run_if(|| true, key, || {
                    entered.send(()).unwrap();
                    go.recv().unwrap();
                    finished.store(true, SeqCst);
                });
            });
            is_in.recv().unwrap();
            // The first bind is held open: it runs under its stripe, and
            // none has returned, so the others below have to take that too.
            assert!(stripe.try_lock().is_err(), "the first bind runs without its lock");
            assert!(!first.done(), "done before it returned");
            let (asked, asking) = channel();
            let others: Vec<_> = (0..7)
                .map(|_| {
                    let asked = asked.clone();
                    scope.spawn(move || {
                        // `enabled` is asked on the way to the lock alone.
                        let enabled = || {
                            asked.send(()).unwrap();
                            true
                        };
                        first.run_if(enabled, key, || finished.load(SeqCst))
                    })
                })
                .collect();
            for _ in &others {
                asking.recv().unwrap();
            }
            // All seven saw no bind done and are on the locked path.
            let_go.send(()).unwrap();
            for other in others {
                assert!(other.join().unwrap(), "a bind ran beside the first");
            }
        });
        assert!(first.done());
        // Once a bind has finished, others run side by side, even while the
        // stripe is held (here by this thread), and do not ask for the policy.
        let _held = stripe.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(first.run_if(|| unreachable!(), key, || 7), 7);
    }

    #[test]
    fn a_first_bind_with_the_lock_turned_off_takes_none() {
        let key = 0x7ff0_1234_5670;
        let first = FirstBind::default();
        let _held = FIRST_BIND_LOCKS[first_bind_stripe(key)].lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(first.run_if(|| false, key, || 7), 7);
        assert!(!first.done(), "nothing is noted of it");
    }
}
