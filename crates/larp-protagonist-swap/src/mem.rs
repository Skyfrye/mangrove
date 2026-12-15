//! Reads of the game's memory that fail instead of faulting (as in the Vicky mod's playermodel.rs).

use std::ffi::c_void;

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub fn bytes(address: usize, out: &mut [u8]) -> bool {
    if address < 0x1_0000 {
        return false;
    }
    let mut read = 0;
    // SAFETY: our own process and a buffer of ours of that size; an unreadable address makes
    // the call fail.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), address as *const c_void, out.as_mut_ptr().cast(), out.len(), &mut read)
    };
    ok != 0 && read == out.len()
}

pub fn u8(address: usize) -> Option<u8> {
    let mut b = [0; 1];
    bytes(address, &mut b).then(|| b[0])
}

pub fn u32(address: usize) -> Option<u32> {
    let mut b = [0; 4];
    bytes(address, &mut b).then(|| u32::from_le_bytes(b))
}

/// Writes `value` at `address` in our own process; false when the place cannot be written (a
/// write that fails instead of faulting).
pub fn write_u32(address: usize, value: u32) -> bool {
    let mut done = 0usize;
    // SAFETY: a write within our own process, of four bytes of ours.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory(GetCurrentProcess(), address as *const c_void, std::ptr::addr_of!(value).cast(), 4, &mut done) != 0
            && done == 4
    }
}

pub fn u64(address: usize) -> Option<u64> {
    let mut b = [0; 8];
    bytes(address, &mut b).then(|| u64::from_le_bytes(b))
}
