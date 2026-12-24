//! How busy the NVIDIA card was: the share of the driver's last sample period (a sixth of a second to a second)
//! in which it ran any work, from NVIDIA's management library (`nvml.dll`), logged every five seconds as
//! `gpu busy: N%` (`LARP_GPU_BUSY=1`, off by default; nothing is loaded without it).
//!
//! Near 100 the GPU is what limits the frame rate; well below it the frame waits for the processor's side. The
//! reading costs nothing on the card, unlike the per-program timing, which stamps the card's clock between
//! programs and slows the frame it measures. The first NVIDIA device the library lists is read (NVML lists no
//! other vendor's cards). A figure over 100 is left out; with no library, no NVIDIA device or an error the thread
//! ends without a line. Port of iamsandakelum/ravana 48646e45c6 (`gpu_busy_pct`, `nvml.rs`), GPL-3.0; the fork
//! puts the figure on its frame line and panel, here it has a line of its own.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt as _;
use std::time::Duration;

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

/// `NVML_SUCCESS`.
const OK: u32 = 0;
/// The time between two lines.
const EVERY: Duration = Duration::from_secs(5);

/// `nvmlUtilization_t`: the percent of the period one or more kernels ran, and the memory was read or written.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

type Init = unsafe extern "C" fn() -> u32;
type HandleByIndex = unsafe extern "C" fn(u32, *mut *mut c_void) -> u32;
type Rates = unsafe extern "C" fn(*mut c_void, *mut Utilization) -> u32;

/// The percent of the last sample period the card ran work, from what NVML gave; none for an error or more than
/// a whole period.
fn percent(status: u32, value: Utilization) -> Option<u32> {
    (status == OK).then_some(value.gpu).filter(|&p| p <= 100)
}

/// `LARP_GPU_BUSY=1`.
fn asked() -> bool {
    std::env::var("LARP_GPU_BUSY").is_ok_and(|v| v.trim() == "1")
}

/// Once, at the first swap chain: with `LARP_GPU_BUSY=1`, the thread that logs the card's busy share.
pub(crate) fn start() {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !asked() || STARTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("larp gpu busy".into()).spawn(|| {
        if let Err(why) = run() {
            tracing::info!("gpu busy: not read ({why})");
        }
    });
}

fn run() -> Result<(), String> {
    let name: Vec<u16> = std::ffi::OsStr::new("nvml.dll").encode_wide().chain(Some(0)).collect();
    // SAFETY: a null-terminated name; the library stays loaded for the process.
    let module = unsafe { LoadLibraryW(name.as_ptr()) };
    if module.is_null() {
        return Err("no nvml.dll".to_owned());
    }
    macro_rules! export {
        ($name:literal) => {
            // SAFETY: a null-terminated name in a loaded module.
            match unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) } {
                // SAFETY: the export has the signature NVML's header gives it, which the type here declares.
                Some(f) => unsafe { std::mem::transmute(f) },
                None => return Err(format!("nvml.dll has no {}", $name)),
            }
        };
    }
    let init: Init = export!("nvmlInit_v2");
    let by_index: HandleByIndex = export!("nvmlDeviceGetHandleByIndex_v2");
    let rates: Rates = export!("nvmlDeviceGetUtilizationRates");
    // SAFETY: NVML's own calls; the handle is its own and the structure ours.
    unsafe {
        let status = init();
        if status != OK {
            return Err(format!("nvmlInit {status}"));
        }
        let mut device = std::ptr::null_mut();
        let status = by_index(0, &mut device);
        if status != OK {
            return Err(format!("no NVIDIA device: {status}"));
        }
        loop {
            std::thread::sleep(EVERY);
            let mut value = Utilization::default();
            let status = rates(device, &mut value);
            if let Some(p) = percent(status, value) {
                tracing::info!(
                    "gpu busy: {p}% of the driver's last sample period (a sixth of a second to a second) with work on the card; \
                     memory {}%; near 100 the GPU limits the frame rate (LARP_GPU_BUSY=1)",
                    value.memory
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_over_a_whole_period_or_an_error_is_left_out() {
        let at = |gpu| Utilization { gpu, memory: 0 };
        assert_eq!(percent(OK, at(97)), Some(97));
        assert_eq!(percent(OK, at(100)), Some(100));
        assert_eq!(percent(OK, at(101)), None);
        assert_eq!(percent(15, at(50)), None);
    }

    #[test]
    fn nothing_starts_without_the_switch() {
        if std::env::var_os("LARP_GPU_BUSY").is_none() {
            assert!(!asked());
        }
    }
}
