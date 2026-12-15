//! Calls into the title that turn a fault into a failed call instead of a crash (what the C++
//! original does with SEH `__try`). A call goes through a small assembly trampoline that saves
//! the callee-saved registers and its stack pointer; a vectored exception handler, active only
//! for the one thread making a guarded call, answers an access violation, in-page error,
//! illegal instruction or divide fault by setting the thread to the trampoline's return path
//! with the call marked failed. Nothing with a destructor may live in a guarded function.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

#[repr(C)]
struct Req {
    f: usize,         // 0
    arg: usize,       // 8
    ret: u64,         // 16
    saved_rsp: u64,   // 24
    ok: u32,          // 32
}

std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl larp_money_guard",
    ".def larp_money_guard; .scl 2; .type 32; .endef",
    "larp_money_guard:",
    "push rbx",
    "push rbp",
    "push rdi",
    "push rsi",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "sub rsp, 0xC8",
    "movaps xmmword ptr [rsp+0x20], xmm6",
    "movaps xmmword ptr [rsp+0x30], xmm7",
    "movaps xmmword ptr [rsp+0x40], xmm8",
    "movaps xmmword ptr [rsp+0x50], xmm9",
    "movaps xmmword ptr [rsp+0x60], xmm10",
    "movaps xmmword ptr [rsp+0x70], xmm11",
    "movaps xmmword ptr [rsp+0x80], xmm12",
    "movaps xmmword ptr [rsp+0x90], xmm13",
    "movaps xmmword ptr [rsp+0xA0], xmm14",
    "movaps xmmword ptr [rsp+0xB0], xmm15",
    "mov rbx, rcx",
    "mov qword ptr [rbx+24], rsp",
    "mov rcx, qword ptr [rbx+8]",
    "call qword ptr [rbx]",
    "mov qword ptr [rbx+16], rax",
    "mov dword ptr [rbx+32], 1",
    "jmp 9f",
    ".globl larp_money_recover",
    "larp_money_recover:",
    "mov dword ptr [rbx+32], 0",
    "9:",
    "movaps xmm6, xmmword ptr [rsp+0x20]",
    "movaps xmm7, xmmword ptr [rsp+0x30]",
    "movaps xmm8, xmmword ptr [rsp+0x40]",
    "movaps xmm9, xmmword ptr [rsp+0x50]",
    "movaps xmm10, xmmword ptr [rsp+0x60]",
    "movaps xmm11, xmmword ptr [rsp+0x70]",
    "movaps xmm12, xmmword ptr [rsp+0x80]",
    "movaps xmm13, xmmword ptr [rsp+0x90]",
    "movaps xmm14, xmmword ptr [rsp+0xA0]",
    "movaps xmm15, xmmword ptr [rsp+0xB0]",
    "add rsp, 0xC8",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rsi",
    "pop rdi",
    "pop rbp",
    "pop rbx",
    "ret",
);

unsafe extern "C" {
    fn larp_money_guard(req: *mut Req);
    fn larp_money_recover();
}

/// The request of the guarded call in progress, and the thread making it.
static ACTIVE_REQ: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_TID: AtomicUsize = AtomicUsize::new(0);
/// One guarded call at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
static INSTALLED: OnceLock<bool> = OnceLock::new();

/// Fault codes that end a guarded call: access violation, in-page error, illegal instruction,
/// privileged instruction, integer divide by zero.
fn is_call_fault(code: u32) -> bool {
    matches!(code, 0xC000_0005 | 0xC000_0006 | 0xC000_001D | 0xC000_0096 | 0xC000_0094)
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    let req = ACTIVE_REQ.load(SeqCst);
    if req == 0 || ACTIVE_TID.load(SeqCst) != unsafe { GetCurrentThreadId() } as usize {
        return 0; // EXCEPTION_CONTINUE_SEARCH
    }
    // SAFETY: the system's pointers for this exception.
    let (code, ctx) = unsafe { ((*(*info).ExceptionRecord).ExceptionCode as u32, &mut *(*info).ContextRecord) };
    if !is_call_fault(code) {
        return 0;
    }
    // SAFETY: `req` is the live request of this thread's call (cleared when it returns).
    ctx.Rsp = unsafe { (*(req as *const Req)).saved_rsp };
    ctx.Rbx = req as u64;
    ctx.Rip = larp_money_recover as *const () as usize as u64;
    -1 // EXCEPTION_CONTINUE_EXECUTION
}

/// Calls `f(arg)` (a function of the game's or ours, Windows x64 convention); `None` if it
/// faulted.
///
/// # Safety
/// `f` and `arg` are as the function expects; the function has nothing to drop.
pub unsafe fn call(f: usize, arg: *mut c_void) -> Option<u64> {
    let installed = *INSTALLED.get_or_init(|| unsafe { !AddVectoredExceptionHandler(1, Some(handler)).is_null() });
    if !installed {
        return None;
    }
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut req = Req { f, arg: arg as usize, ret: 0, saved_rsp: 0, ok: 0 };
    ACTIVE_TID.store(unsafe { GetCurrentThreadId() } as usize, SeqCst);
    ACTIVE_REQ.store(&raw mut req as usize, SeqCst);
    unsafe { larp_money_guard(&raw mut req) };
    ACTIVE_REQ.store(0, SeqCst);
    let (ok, ret) = (unsafe { std::ptr::read_volatile(&raw const req.ok) }, req.ret);
    (ok == 1).then_some(ret)
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "win64" fn add_one(arg: *mut c_void) -> u64 {
        arg as u64 + 1
    }
    extern "win64" fn crash(arg: *mut c_void) -> u64 {
        // SAFETY (deliberately violated): reads an address that is never mapped.
        unsafe { std::ptr::read_volatile(arg as *const u64) }
    }

    #[test]
    fn a_call_returns_its_value() {
        assert_eq!(unsafe { call(add_one as *const () as usize, 41 as *mut c_void) }, Some(42));
    }

    #[test]
    fn a_fault_is_a_failed_call_not_a_crash() {
        assert_eq!(unsafe { call(crash as *const () as usize, 0x10 as *mut c_void) }, None);
        // and the guard is usable again
        assert_eq!(unsafe { call(add_one as *const () as usize, 1 as *mut c_void) }, Some(2));
    }
}
