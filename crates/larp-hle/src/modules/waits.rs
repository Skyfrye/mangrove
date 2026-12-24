//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
//!
//! `LARP_WAIT_SPIN_US=<us>` (port of tequila 0.5.1's, from VODKA v0.8.0 /
//! larp-more-better v0.7.0, GPL-3.0-or-later; off there too unless set):
//! the title's non-alertable `WaitForSingleObject(Ex)` polls the object for
//! up to that many microseconds (at most 200) before its blocking wait, so a
//! wait that a worker signals within microseconds does not pay a sleep and
//! a wake. Unset or `0`: the waits are not hooked at all, as before.
#![allow(non_snake_case)]

use std::hint::spin_loop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    WaitForSingleObject as host_wait_for_single_object,
    WaitForSingleObjectEx as host_wait_for_single_object_ex,
};

use crate::{HleModule, hle_export, runtime};

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image().and_then(|base| caller.checked_sub(base)).unwrap_or(0);
    // SAFETY: plain wait.
    larp_gpu::framewaits::title_sleep(place, ms, || unsafe { windows_sys::Win32::System::Threading::Sleep(ms) });
}

/// Maximum spin window accepted from the environment. Longer windows
/// have already shown diminishing returns and can steal time from workers.
const MAX_WAIT_SPIN_US: u32 = 200;

// Back off after early misses. Bound both kernel transitions and PAUSE
// instructions independently of clock progress, even on a stalled clock.
const MAX_POLLS: u32 = 16;
const MAX_PAUSES_PER_POLL: usize = 512;

/// Parse the opt-in spin window, keeping malformed values and unset values off.
fn parse_wait_spin_us(raw: Option<&str>) -> u32 {
    raw.and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(0)
        .min(MAX_WAIT_SPIN_US)
}

/// The spin window is fixed at module initialization, before title imports are resolved.
fn wait_spin_us() -> u32 {
    static SPIN_US: OnceLock<u32> = OnceLock::new();
    *SPIN_US.get_or_init(|| {
        let raw = std::env::var("LARP_WAIT_SPIN_US").ok();
        let requested = raw
            .as_deref()
            .and_then(|value| value.trim().parse::<u32>().ok());
        let spin_us = parse_wait_spin_us(raw.as_deref());

        if let Some(requested) = requested {
            if requested > MAX_WAIT_SPIN_US {
                tracing::warn!(
                    requested_us = requested,
                    max_us = MAX_WAIT_SPIN_US,
                    "LARP_WAIT_SPIN_US was clamped"
                );
            }
        } else if raw.is_some() {
            tracing::warn!("invalid LARP_WAIT_SPIN_US; wait polling remains disabled");
        }

        if spin_us != 0 {
            tracing::info!(
                spin_us,
                "opt-in title wait polling enabled (non-alertable single-object waits)"
            );
        }
        spin_us
    })
}

/// Poll a waitable object briefly before making the requested blocking wait.
///
/// A zero-timeout wait is not a peek: if the object is signaled, the call
/// performs the normal acquisition/auto-reset and that result belongs to
/// the caller. Only WAIT_TIMEOUT is safe to retry. If the object is signaled
/// after the last poll, it remains signaled for the final blocking wait.
///
/// Keep fractional milliseconds in the blocking wait (Win32 rounds to ms),
/// but charge whole milliseconds lost to preemption against finite timeouts.
#[inline]
fn wait_with_spin(timeout_ms: u32, spin_us: u32, wait: impl FnMut(u32) -> u32) -> u32 {
    poll_then_wait(timeout_ms, spin_us, wait, Instant::now)
}

#[inline]
fn poll_then_wait(
    timeout_ms: u32,
    spin_us: u32,
    mut wait: impl FnMut(u32) -> u32,
    mut clock: impl FnMut() -> Instant,
) -> u32 {
    if timeout_ms == 0 || spin_us == 0 {
        return wait(timeout_ms);
    }

    let start = clock();
    let deadline = start + Duration::from_micros(u64::from(spin_us));
    'poll: for attempt in 0..MAX_POLLS {
        let result = wait(0);
        if result != WAIT_TIMEOUT {
            return result;
        }
        let now = clock();
        let next_poll = now + Duration::from_micros(1 << attempt.min(4));
        if attempt + 1 == MAX_POLLS || next_poll >= deadline {
            break;
        }
        for _ in 0..MAX_PAUSES_PER_POLL {
            spin_loop();
            let now = clock();
            if now >= deadline {
                break 'poll;
            }
            if now >= next_poll {
                continue 'poll;
            }
        }
        break;
    }

    if timeout_ms == u32::MAX {
        return wait(timeout_ms);
    }
    let elapsed_ms = clock().duration_since(start).as_millis();
    if elapsed_ms >= u128::from(timeout_ms) {
        return WAIT_TIMEOUT;
    }
    wait(timeout_ms - elapsed_ms as u32)
}

/// Alertable waits are passed straight through so APC delivery remains exactly
/// the host API's responsibility.
#[inline]
fn wait_ex_with_spin(
    timeout_ms: u32,
    spin_us: u32,
    alertable: i32,
    mut wait: impl FnMut(u32, i32) -> u32,
) -> u32 {
    if alertable != 0 {
        return wait(timeout_ms, alertable);
    }

    wait_with_spin(timeout_ms, spin_us, |timeout| wait(timeout, alertable))
}

/// The title's WaitForSingleObject, with the optional poll-before-block path.
extern "system" fn WaitForSingleObject(handle: HANDLE, timeout_ms: u32) -> u32 {
    wait_with_spin(timeout_ms, wait_spin_us(), |timeout| unsafe {
        host_wait_for_single_object(handle, timeout)
    })
}

/// The title's WaitForSingleObjectEx; alertable waits are never polled.
extern "system" fn WaitForSingleObjectEx(handle: HANDLE, timeout_ms: u32, alertable: i32) -> u32 {
    wait_ex_with_spin(
        timeout_ms,
        wait_spin_us(),
        alertable,
        |timeout, alertable| unsafe { host_wait_for_single_object_ex(handle, timeout, alertable) },
    )
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports: {
            let mut e = vec![hle_export!(Sleep)];
            // `LARP_WAIT_SPIN_US`: not hooked at all unless set (no branch or
            // read per wait). The event trace's own hooks of the same calls
            // take their place when it is on.
            if wait_spin_us() != 0 && !super::eventtrace::on() {
                e.push(hle_export!(WaitForSingleObject));
                e.push(hle_export!(WaitForSingleObjectEx));
            }
            if super::eventtrace::on() {
                use super::eventtrace::*;
                e.extend([
                    hle_export!(SetEvent),
                    hle_export!(ResetEvent),
                    hle_export!(ReleaseSemaphore),
                    hle_export!(WaitForSingleObject),
                    hle_export!(WaitForSingleObjectEx),
                    hle_export!(WaitForMultipleObjects),
                ]);
            }
            e
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, SetEvent,
    };

    #[test]
    fn spin_setting_is_off_by_default_and_bounded() {
        assert_eq!(parse_wait_spin_us(None), 0);
        assert_eq!(parse_wait_spin_us(Some("0")), 0);
        assert_eq!(parse_wait_spin_us(Some(" 50 ")), 50);
        assert_eq!(parse_wait_spin_us(Some("200")), 200);
        assert_eq!(parse_wait_spin_us(Some("201")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("not-a-number")), 0);
    }

    #[test]
    fn signaled_poll_result_is_returned_without_a_second_wait() {
        let mut calls = Vec::new();
        let result = wait_with_spin(100, 50, |timeout| {
            calls.push(timeout);
            WAIT_OBJECT_0
        });

        assert_eq!(result, WAIT_OBJECT_0);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn zero_timeout_is_not_extended_by_the_spin_window() {
        let mut calls = Vec::new();
        let result = wait_with_spin(0, 50, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn disabled_spin_uses_the_original_timeout_once() {
        let mut calls = Vec::new();
        let result = wait_with_spin(17, 0, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [17]);
    }

    #[test]
    fn final_wait_charges_only_whole_ms_and_preserves_infinite() {
        for (timeout, elapsed_us, remaining) in [
            (17, 199, 17),
            (17, 3_900, 14),
            (17, 17_000, 0),
            (u32::MAX, 17_000, u32::MAX),
        ] {
            let start = Instant::now();
            let mut now = start;
            let mut calls = Vec::new();
            let result = poll_then_wait(
                timeout,
                50,
                |ms| {
                    calls.push(ms);
                    if ms == 0 { WAIT_TIMEOUT } else { WAIT_OBJECT_0 }
                },
                || std::mem::replace(&mut now, start + Duration::from_micros(elapsed_us)),
            );

            if remaining == 0 {
                assert_eq!(result, WAIT_TIMEOUT);
                assert_eq!(calls, [0]);
            } else {
                assert_eq!(result, WAIT_OBJECT_0);
                assert_eq!(calls, [0, remaining]);
            }
        }
    }

    #[test]
    fn polling_is_bounded_even_if_the_clock_stalls() {
        for step in [Duration::ZERO, Duration::from_nanos(500)] {
            let mut now = Instant::now();
            let mut reads = 0;
            let mut calls = Vec::new();
            let result = poll_then_wait(
                u32::MAX,
                MAX_WAIT_SPIN_US,
                |ms| {
                    calls.push(ms);
                    assert!(calls.len() <= MAX_POLLS as usize + 1);
                    if ms == 0 { WAIT_TIMEOUT } else { WAIT_OBJECT_0 }
                },
                || {
                    reads += 1;
                    assert!(reads <= MAX_PAUSES_PER_POLL + 2);
                    now += step;
                    now
                },
            );
            assert_eq!(result, WAIT_OBJECT_0);
            assert_eq!(calls.pop(), Some(u32::MAX));
            let expected = if step.is_zero() {
                1
            } else {
                MAX_POLLS as usize
            };
            assert_eq!(calls.len(), expected);
            assert!(calls.iter().all(|&ms| ms == 0));
        }
    }

    #[test]
    fn signaled_semaphore_consumes_one_permit_per_wait() {
        use windows_sys::Win32::System::Threading::CreateSemaphoreW;
        // SAFETY: unnamed semaphore with two permits, owned by this test.
        let raw = unsafe { CreateSemaphoreW(std::ptr::null(), 2, 2, std::ptr::null()) };
        assert!(!raw.is_null());
        let semaphore = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut calls = Vec::new();
        for _ in 0..2 {
            let result = wait_with_spin(100, MAX_WAIT_SPIN_US, |ms| {
                calls.push(ms);
                // SAFETY: the semaphore stays open throughout the wait.
                unsafe { host_wait_for_single_object(semaphore.as_raw_handle(), ms) }
            });
            assert_eq!(result, WAIT_OBJECT_0);
        }
        assert_eq!(calls, [0, 0]);
        assert_eq!(unsafe { host_wait_for_single_object(raw, 0) }, WAIT_TIMEOUT);
    }

    #[test]
    fn non_timeout_statuses_are_returned_without_retrying() {
        for status in [0x80, u32::MAX] {
            let mut calls = 0;
            let result = wait_with_spin(17, 50, |_| {
                calls += 1;
                status
            });

            assert_eq!(result, status);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn alertable_waits_bypass_polling() {
        let mut calls = Vec::new();
        let result = wait_ex_with_spin(17, 50, 1, |timeout, alertable| {
            calls.push((timeout, alertable));
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [(17, 1)]);
    }

    #[test]
    fn auto_reset_event_poll_consumes_the_signal_exactly_once() {
        // SAFETY: create and close an event owned by this test.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        // SAFETY: event is valid and owned by this test.
        assert_ne!(unsafe { SetEvent(event) }, 0);

        let result = wait_ex_with_spin(u32::MAX, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);

        // The successful poll was the caller's wait and consumed the auto-reset
        // signal; it must not be consumed a second time.
        // SAFETY: event remains valid until CloseHandle below.
        assert_eq!(
            unsafe { host_wait_for_single_object(event, 0) },
            WAIT_TIMEOUT
        );
        // SAFETY: close the handle created above.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn abandoned_mutex_result_is_returned_and_ownership_is_granted_once() {
        // SAFETY: create and close a mutex owned by this test.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, std::ptr::null()) };
        assert!(!mutex.is_null());

        let mutex_handle = mutex as usize;
        let owner = std::thread::spawn(move || {
            // SAFETY: the parent keeps the mutex handle open until this thread joins.
            assert_eq!(
                unsafe { host_wait_for_single_object(mutex_handle as HANDLE, u32::MAX) },
                WAIT_OBJECT_0
            );
            // Exiting while owning the mutex deliberately makes it abandoned.
        });
        owner.join().expect("mutex owner thread");

        let mut calls = Vec::new();
        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| {
            calls.push(timeout);
            // SAFETY: the mutex remains valid and is not owned by another thread.
            unsafe { host_wait_for_single_object_ex(mutex, timeout, alertable) }
        });

        assert_eq!(result, 0x80); // WAIT_ABANDONED_0
        assert_eq!(calls, [0]);
        // SAFETY: WAIT_ABANDONED granted ownership to this thread.
        assert_ne!(unsafe { ReleaseMutex(mutex) }, 0);
        // SAFETY: close the mutex created above.
        assert_ne!(unsafe { CloseHandle(mutex) }, 0);
    }

    #[test]
    fn signal_after_the_spin_window_is_seen_by_the_final_wait() {
        // SAFETY: create an event shared with the signaling test thread.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());

        let signal_handle = event as usize;
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            // SAFETY: the parent keeps the event alive until this thread joins.
            assert_ne!(unsafe { SetEvent(signal_handle as HANDLE) }, 0);
        });

        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);
        signaler.join().expect("event signaler thread");

        // SAFETY: close the handle created above after the signaler has joined.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }
}
