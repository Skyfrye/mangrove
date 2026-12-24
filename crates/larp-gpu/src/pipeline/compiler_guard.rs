//! The AMD compiler guard (`LARP_COMPILER_GUARD`, on with an AMD host, `=0` off): pipeline
//! creation runs inside a C SEH frame (`seh/seh_guard.c`), so a near-null read inside
//! `amdxc64.dll` while the driver compiles becomes a refused pipeline instead of a process
//! crash, in shader preparation and in play. Only the D3D12 call is inside the frame; other
//! hosts call D3D12 directly as before. Port of vodka ad61e45 `compiler_guard.rs` (adapted
//! there from larp-amd fdfe2bd via vodka-rdna bbd26617), GPL-3.0.

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_PIPELINE_STATE_STREAM_DESC,
    ID3D12Device, ID3D12Device2, ID3D12PipelineState,
};
use windows::core::{Interface, Result};

/// The description of one creation call.
pub(crate) enum Desc<'a> {
    Compute(&'a ID3D12Device, &'a D3D12_COMPUTE_PIPELINE_STATE_DESC),
    Graphics(&'a ID3D12Device, &'a D3D12_GRAPHICS_PIPELINE_STATE_DESC),
    Stream(&'a ID3D12Device2, &'a D3D12_PIPELINE_STATE_STREAM_DESC),
}

/// Creates the pipeline `desc` describes: guarded on an AMD host ([`enabled`]), directly
/// otherwise. With `LARP_PIPELINE_WARM=1` it is then set once on the calling thread's own
/// list (`super::warm`).
///
/// # Safety
/// The description and everything it points at are valid for the D3D12 call.
pub(crate) unsafe fn create(desc: Desc<'_>) -> Result<ID3D12PipelineState> {
    let device: Option<ID3D12Device> = match &desc {
        Desc::Compute(device, _) | Desc::Graphics(device, _) => Some((*device).clone()),
        Desc::Stream(device, _) => device.cast().ok(),
    };
    let graphics = !matches!(desc, Desc::Compute(..));
    // SAFETY: the caller's.
    let made = unsafe { create_cold(desc) };
    if made.is_ok() {
        crate::drvtime::made(graphics);
    }
    if let (Some(device), Ok(pso)) = (device, &made) {
        super::warm::warm(&device, pso);
    }
    made
}

/// # Safety
/// As [`create`].
unsafe fn create_cold(desc: Desc<'_>) -> Result<ID3D12PipelineState> {
    #[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
    if enabled() {
        // SAFETY: the same preconditions as the direct call below.
        return unsafe { native::guarded(desc) };
    }
    // SAFETY: the caller keeps the described data alive.
    unsafe {
        match desc {
            Desc::Compute(device, d) => device.CreateComputePipelineState(d),
            Desc::Graphics(device, d) => device.CreateGraphicsPipelineState(d),
            Desc::Stream(device, d) => device.CreatePipelineState(d),
        }
    }
}

/// Whether the guard is on: an AMD host (never another, whatever the switch says), unless
/// `LARP_COMPILER_GUARD` is `0`, `off` or `false`.
pub(crate) fn enabled() -> bool {
    let amd = larp_shader::emit::host_is_amd();
    if !amd {
        return false;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| policy(amd, std::env::var("LARP_COMPILER_GUARD").ok().as_deref()))
}

fn policy(amd: bool, value: Option<&str>) -> bool {
    amd && !value.is_some_and(|v| ["0", "off", "false"].iter().any(|s| v.trim().eq_ignore_ascii_case(s)))
}

#[cfg(all(windows, target_env = "msvc", target_arch = "x86_64"))]
mod native {
    use std::ffi::c_void;

    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_PIPELINE_STATE_STREAM_DESC,
        ID3D12PipelineState,
    };
    use windows::core::{GUID, HRESULT, Interface};

    use super::{Desc, Result};

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct Fault {
        pub(super) instruction: usize,
        pub(super) module_base: usize,
        pub(super) read_address: usize,
    }

    unsafe extern "C" {
        fn larp_guard_compute(
            device: *mut c_void,
            desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
            iid: *const GUID,
            out: *mut *mut c_void,
            fault: *mut Fault,
        ) -> HRESULT;
        fn larp_guard_graphics(
            device: *mut c_void,
            desc: *const D3D12_GRAPHICS_PIPELINE_STATE_DESC,
            iid: *const GUID,
            out: *mut *mut c_void,
            fault: *mut Fault,
        ) -> HRESULT;
        fn larp_guard_stream(
            device: *mut c_void,
            desc: *const D3D12_PIPELINE_STATE_STREAM_DESC,
            iid: *const GUID,
            out: *mut *mut c_void,
            fault: *mut Fault,
        ) -> HRESULT;
    }

    /// Faults caught since the start (for the log).
    static CAUGHT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    pub(super) unsafe fn guarded(desc: Desc<'_>) -> Result<ID3D12PipelineState> {
        let mut fault = Fault::default();
        let mut out = std::ptr::null_mut();
        let iid = &ID3D12PipelineState::IID;
        // SAFETY: each arm pairs the description with its COM interface; the C shim makes one
        // synchronous call and never calls back into Rust.
        let hr = unsafe {
            match desc {
                Desc::Compute(device, d) => larp_guard_compute(device.as_raw(), d, iid, &mut out, &mut fault),
                Desc::Graphics(device, d) => larp_guard_graphics(device.as_raw(), d, iid, &mut out, &mut fault),
                Desc::Stream(device, d) => larp_guard_stream(device.as_raw(), d, iid, &mut out, &mut fault),
            }
        };
        if fault.module_base != 0 {
            let n = CAUGHT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            tracing::error!(
                at = %format_args!("amdxc64.dll+{:#x}", fault.instruction - fault.module_base),
                read = %format_args!("{:#x}", fault.read_address),
                caught = n,
                "host pipeline: the driver's shader compiler faulted (0xc0000005), caught by LARP_COMPILER_GUARD: \
                 the pipeline stands as refused"
            );
        }
        // SAFETY: this call asked for ID3D12PipelineState.
        unsafe { finish(hr, out) }
    }

    /// The exact HRESULT of a failure; ownership of the interface only on success.
    pub(super) unsafe fn finish(hr: HRESULT, out: *mut c_void) -> Result<ID3D12PipelineState> {
        hr.ok()?;
        // SAFETY: a successful call returned the interface asked for.
        Ok(unsafe { ID3D12PipelineState::from_raw(out) })
    }
}

#[cfg(all(test, windows, target_env = "msvc", target_arch = "x86_64"))]
mod tests {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, HMODULE};
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    use super::native::{Fault, finish};
    use super::policy;

    #[test]
    fn compiler_guard_keeps_a_failed_hresult_without_a_pipeline() {
        use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY};
        for hr in [E_FAIL, E_INVALIDARG, E_OUTOFMEMORY] {
            // SAFETY: a failure takes no interface.
            let result = unsafe { finish(hr, std::ptr::null_mut()) };
            assert_eq!(result.unwrap_err().code(), hr);
        }
    }

    #[test]
    fn compiler_guard_only_on_amd_unless_turned_off() {
        for value in [None, Some("1"), Some(" ON "), Some("true"), Some("unknown")] {
            assert!(policy(true, value));
            assert!(!policy(false, value));
        }
        for value in ["0", " Off ", "FALSE"] {
            assert!(!policy(true, Some(value)));
        }
    }

    /// vodka ad61e45's test: only a near-null read inside the compiler's image is taken. No real
    /// fault, driver or device is needed: the test's own image stands for the compiler.
    #[test]
    fn compiler_guard_only_takes_near_null_reads_in_the_compiler_image() {
        unsafe extern "C" {
            fn larp_compiler_filter(record: *const EXCEPTION_RECORD, compiler: HMODULE, fault: *mut Fault) -> i32;
        }
        // SAFETY: the running executable's own handle.
        let image = unsafe { GetModuleHandleW(std::ptr::null()) };
        assert!(!image.is_null());
        let accepts = |r: &EXCEPTION_RECORD, module| {
            let mut fault = Fault::default();
            // SAFETY: the filter reads a live synthetic record only.
            unsafe { larp_compiler_filter(r, module, &mut fault) == 1 }
        };
        // SAFETY: integral fields and pointers only.
        let mut r: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        r.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        r.ExceptionAddress = image.cast();
        r.NumberParameters = 2;
        r.ExceptionInformation[1] = 8;
        assert!(accepts(&r, image));
        assert!(!accepts(&r, std::ptr::null_mut()));
        // SAFETY: a module every process has loaded.
        let other = unsafe { GetModuleHandleW(windows::core::w!("ntdll.dll").as_ptr()) };
        assert!(!other.is_null() && other != image);
        assert!(!accepts(&r, other));
        for op in [1, 8] {
            r.ExceptionInformation[0] = op;
            assert!(!accepts(&r, image));
        }
        r.ExceptionInformation[0] = 0;
        r.ExceptionInformation[1] = 0x10000;
        assert!(!accepts(&r, image));
        r.ExceptionInformation[1] = 8;
        r.ExceptionFlags = 1;
        assert!(!accepts(&r, image));
        r.ExceptionFlags = 0;
        r.NumberParameters = 1;
        assert!(!accepts(&r, image));
        r.NumberParameters = 2;
        r.ExceptionCode = 0xe06d7363u32 as i32; // an MSVC C++ exception
        assert!(!accepts(&r, image));
    }
}
