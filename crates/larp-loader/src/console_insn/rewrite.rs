//! The title's AMD-only instructions rewritten once, at load, on processors
//! that lack them (RT1).
//!
//! [`emulate`](super::emulate) does each such instruction in an exception
//! handler. On an Intel host the title's `clzero` loop alone raised some
//! 42,000 exceptions a second. Here the code is changed before it runs, from
//! what the instructions are (decoded, never from fixed offsets):
//!
//! - the zeroing loop (`clzero; add rax, 40h; cmp rax, limit; jb back`, 12
//!   bytes) becomes a `jmp` to a trampoline of ours within reach, which zeroes
//!   the same lines with `rep stosb` and jumps to the instruction after the
//!   `jb`. [`Trampoline`] gives its exact semantics;
//! - `extrq` and `insertq` with immediates (6 or 7 bytes) become a `jmp` to a
//!   trampoline that does what the handler does with general registers;
//! - `monitorx` and `mwaitx` become what the handler makes of them: nothing,
//!   and `pause` (same length, `nop`s after).
//!
//! What is too short for a `jmp` (`extrq` and `insertq` with a register, a
//! lone `clzero`) is left to the handler, which stays as the fallback.
//!
//! Only sites that are certain are patched: the instruction is found by
//! decoding its function (from the image's function table) from the start,
//! or for a leaf function, which has no entry there, the stretch between two
//! entries; a loop is the one [`classify`] recognises, and no branch of what
//! was decoded lands inside the bytes a `jmp` covers. Nothing is changed on
//! a processor that has the instruction, and `LARP_REWRITE_AMD=0` turns it
//! off.

use std::ops::Range;

use iced_x86::{Code, Decoder, DecoderOptions, FlowControl, OpKind};

use super::{Op, WINDOW, classify, field_mask, xmm_number};

/// Which instruction families the host lacks, so which are rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Want {
    /// `clzero` loops.
    pub zero_loops: bool,
    /// SSE4a's `extrq` and `insertq`.
    pub sse4a: bool,
    /// `monitorx` and `mwaitx`.
    pub monitorx: bool,
}

impl Want {
    fn any(self) -> bool {
        self.zero_loops || self.sse4a || self.monitorx
    }
}

/// What the processor's CPUID says it has, as the three feature bits:
/// `CLZERO` (leaf 0x8000_0008 EBX bit 0), `SSE4a` and `MonitorX` (leaf
/// 0x8000_0001 ECX bits 6 and 29).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Features {
    pub clzero: bool,
    pub sse4a: bool,
    pub monitorx: bool,
}

impl Features {
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn host() -> Features {
        use std::arch::x86_64::__cpuid;
        // CPUID exists on every x86-64 processor.
        {
            let highest = __cpuid(0x8000_0000).eax;
            let l1 = if highest >= 0x8000_0001 { __cpuid(0x8000_0001).ecx } else { 0 };
            let l8 = if highest >= 0x8000_0008 { __cpuid(0x8000_0008).ebx } else { 0 };
            Features { clzero: l8 & 1 != 0, sse4a: l1 >> 6 & 1 != 0, monitorx: l1 >> 29 & 1 != 0 }
        }
    }
}

/// What to rewrite on a host with `features`; nothing when `off` (the
/// `LARP_REWRITE_AMD=0` switch) or where the host has it all.
pub(crate) fn wanted(features: Features, off: bool) -> Want {
    if off {
        return Want::default();
    }
    Want { zero_loops: !features.clzero, sse4a: !features.sse4a, monitorx: !features.monitorx }
}

/// What a site is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The zeroing loop, its limit register's number in the encoding.
    ZeroLoop { limit: usize },
    Insertq { dst: usize, src: usize, len: u8, index: u8 },
    Extrq { dst: usize, len: u8, index: u8 },
    Monitorx,
    Mwaitx,
}

/// An instruction or loop to rewrite: `len` bytes at `at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Site {
    pub at: u64,
    pub len: usize,
    pub kind: Kind,
}

/// What a function's decoding found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub sites: Vec<Site>,
    /// Instructions of the families wanted that stay with the handler: too
    /// short for a jump, or not a loop.
    pub left: usize,
}

/// The bytes of the five-byte `jmp rel32` at `from` to `to`.
fn jump(from: u64, to: u64) -> Option<[u8; 5]> {
    let rel = i32::try_from(to.wrapping_sub(from.wrapping_add(5)) as i64).ok()?;
    let mut b = [0xE9; 5];
    b[1..].copy_from_slice(&rel.to_le_bytes());
    Some(b)
}

/// What the bytes of one function (at address `ip`) hold to rewrite.
/// Decodes from its start to its end, or to bytes that are no instruction.
pub(crate) fn find(bytes: &[u8], ip: u64, want: Want) -> Found {
    let mut found = Found::default();
    let mut targets: Vec<u64> = Vec::new();
    let mut decoder = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE);
    while decoder.can_decode() {
        let ins = decoder.decode();
        if ins.is_invalid() {
            break;
        }
        if matches!(ins.flow_control(), FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch)
            && ins.op0_kind() == OpKind::NearBranch64
        {
            targets.push(ins.near_branch_target());
        }
        let at = ins.ip();
        let len = ins.len();
        let off = (at - ip) as usize;
        let mut site = |kind| found.sites.push(Site { at, len, kind });
        match ins.code() {
            Code::Clzeroq if want.zero_loops => {
                let window = bytes.get(off..(off + WINDOW).min(bytes.len())).unwrap_or(&[]);
                let d = classify(window, at);
                match d.op {
                    Some(Op::ZeroLoop { limit }) if limit != 0 && limit != 4 && !d.short => {
                        found.sites.push(Site { at, len: (d.next - at) as usize, kind: Kind::ZeroLoop { limit } });
                    }
                    _ => found.left += 1,
                }
            }
            Code::Clzerod if want.zero_loops => found.left += 1,
            Code::Monitorxq | Code::Monitorxd if want.monitorx => site(Kind::Monitorx),
            Code::Mwaitx if want.monitorx => site(Kind::Mwaitx),
            Code::Extrq_xmm_imm8_imm8 if want.sse4a => match xmm_number(ins.op0_register()) {
                Some(dst) if len >= 5 => site(Kind::Extrq { dst, len: ins.immediate8(), index: ins.immediate8_2nd() }),
                _ => found.left += 1,
            },
            Code::Insertq_xmm_xmm_imm8_imm8 if want.sse4a => {
                match (xmm_number(ins.op0_register()), xmm_number(ins.op1_register())) {
                    (Some(dst), Some(src)) if len >= 5 => {
                        site(Kind::Insertq { dst, src, len: ins.immediate8(), index: ins.immediate8_2nd() });
                    }
                    _ => found.left += 1,
                }
            }
            Code::Extrq_xmm_xmm | Code::Insertq_xmm_xmm if want.sse4a => found.left += 1,
            _ => {}
        }
    }
    // A branch that lands inside the bytes a jump covers would run the
    // middle of what is gone. (The loop's own `jb` goes to its start.)
    let before = found.sites.len();
    found.sites.retain(|s| {
        !matches!(s.kind, Kind::ZeroLoop { .. } | Kind::Insertq { .. } | Kind::Extrq { .. })
            || !targets.iter().any(|&t| t > s.at && t < s.at + s.len as u64)
    });
    found.left += before - found.sites.len();
    found
}

/// The bytes that replace a `monitorx` or `mwaitx` of `len` bytes: what the
/// handler makes of them (`monitorx` nothing, `mwaitx` a `pause`), then `nop`s.
fn inline_bytes(kind: Kind, len: usize) -> Vec<u8> {
    let mut b = vec![0x90; len];
    if kind == Kind::Mwaitx && len >= 2 {
        b[0] = 0xF3;
    }
    b
}

/// The trampoline for a site, built to run at `at`, jumping back to `back`.
///
/// For [`Kind::ZeroLoop`] (limit register L, never RAX or RSP): with
/// `s = rax & !63` and `n = max(1, ceil((limit - rax) / 64))` if `limit >
/// rax` (as unsigned numbers) else 1, it zeroes `[s, s + 64 n)` and leaves
/// `rax = rax + 64 n` and the arithmetic flags of `cmp rax, L` (it ends
/// with that very `cmp`). That is [`zero_loop_run`](super::zero_loop_run)
/// whole, the handler's own arithmetic, less its wrap of RAX past 2^64 (not
/// an address) and its 1 GiB budget per exception. Every other register
/// including RDI and RCX comes back as it was; it uses 24 bytes of the stack
/// below RSP (Windows x64 has no red zone) and expects DF clear, as the
/// Windows ABI guarantees at all times.
///
/// For `extrq` and `insertq` it does `extrq`/`insertq` of the handler on the
/// low quadwords (`movq` to RAX, RCX, back; the high quadword of the
/// destination becomes zero, as the handler does it) and keeps every
/// general register and all flags.
fn trampoline(kind: Kind, back_from: u64, back: u64) -> Option<Vec<u8>> {
    let mut c: Vec<u8> = Vec::new();
    let movq_from = |c: &mut Vec<u8>, xmm: usize, gpr: u8| {
        c.extend([0x66, 0x48 | (xmm >> 3) as u8 * 4, 0x0F, 0x7E, 0xC0 | (xmm & 7) as u8 * 8 | gpr]);
    };
    let movq_to = |c: &mut Vec<u8>, xmm: usize, gpr: u8| {
        c.extend([0x66, 0x48 | (xmm >> 3) as u8 * 4, 0x0F, 0x6E, 0xC0 | (xmm & 7) as u8 * 8 | gpr]);
    };
    let mov_rdx_imm = |c: &mut Vec<u8>, v: u64| {
        c.extend([0x48, 0xBA]);
        c.extend(v.to_le_bytes());
    };
    match kind {
        Kind::ZeroLoop { limit } => {
            let l = limit as u8;
            c.extend([0x57, 0x51, 0x50]); // push rdi; push rcx; push rax
            match limit {
                1 => c.extend([0x48, 0x8B, 0x4C, 0x24, 0x08]), // mov rcx, [rsp + 8]
                7 => c.extend([0x48, 0x8B, 0x4C, 0x24, 0x10]), // mov rcx, [rsp + 16]
                _ => c.extend([0x48 | l >> 3, 0x8B, 0xC8 | (l & 7)]), // mov rcx, L
            }
            c.extend([0x48, 0x89, 0xC7]); // mov rdi, rax
            c.extend([0x48, 0x83, 0xE7, 0xC0]); // and rdi, -64
            c.extend([0x48, 0x29, 0xC1]); // sub rcx, rax
            c.extend([0x76, 0x0C]); // jbe one
            c.extend([0x48, 0xFF, 0xC9]); // dec rcx
            c.extend([0x48, 0xC1, 0xE9, 0x06]); // shr rcx, 6
            c.extend([0x48, 0xFF, 0xC1]); // inc rcx
            c.extend([0xEB, 0x05]); // jmp go
            c.extend([0xB9, 1, 0, 0, 0]); // one: mov ecx, 1
            c.extend([0x48, 0xC1, 0xE1, 0x06]); // go: shl rcx, 6
            c.extend([0x48, 0x01, 0xC8]); // add rax, rcx
            c.extend([0x48, 0x89, 0x04, 0x24]); // mov [rsp], rax
            c.extend([0x31, 0xC0]); // xor eax, eax
            c.extend([0xF3, 0xAA]); // rep stosb
            c.extend([0x58, 0x59, 0x5F]); // pop rax; pop rcx; pop rdi
            c.extend([0x48 | (l >> 3) * 4, 0x39, 0xC0 | (l & 7) * 8]); // cmp rax, L
        }
        Kind::Insertq { dst, src, len, index } => {
            let mask = field_mask(len);
            let at = index & 63;
            c.extend([0x50, 0x51, 0x52, 0x9C]); // push rax, rcx, rdx; pushfq
            movq_from(&mut c, dst, 0);
            movq_from(&mut c, src, 1);
            if mask != u64::MAX {
                mov_rdx_imm(&mut c, mask);
                c.extend([0x48, 0x21, 0xD1]); // and rcx, rdx
            }
            if at != 0 {
                c.extend([0x48, 0xC1, 0xE1, at]); // shl rcx, at
            }
            mov_rdx_imm(&mut c, !(mask << at));
            c.extend([0x48, 0x21, 0xD0]); // and rax, rdx
            c.extend([0x48, 0x09, 0xC8]); // or rax, rcx
            movq_to(&mut c, dst, 0);
            c.extend([0x9D, 0x5A, 0x59, 0x58]); // popfq; pop rdx, rcx, rax
        }
        Kind::Extrq { dst, len, index } => {
            let mask = field_mask(len);
            let at = index & 63;
            c.extend([0x50, 0x52, 0x9C]); // push rax, rdx; pushfq
            movq_from(&mut c, dst, 0);
            if at != 0 {
                c.extend([0x48, 0xC1, 0xE8, at]); // shr rax, at
            }
            if mask != u64::MAX {
                mov_rdx_imm(&mut c, mask);
                c.extend([0x48, 0x21, 0xD0]); // and rax, rdx
            }
            movq_to(&mut c, dst, 0);
            c.extend([0x9D, 0x5A, 0x58]); // popfq; pop rdx, rax
        }
        Kind::Monitorx | Kind::Mwaitx => return None,
    }
    c.extend(jump(back_from + c.len() as u64, back)?);
    Some(c)
}

/// What a rewrite did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Report {
    pub zero_loops: usize,
    pub insertq: usize,
    pub extrq: usize,
    pub monitorx: usize,
    pub mwaitx: usize,
    /// Of the families wanted, left to the handler.
    pub left: usize,
    /// Found but not placed (no room within reach, or the page would not
    /// change).
    pub failed: usize,
}

/// The sites in the functions that hold the byte patterns of the
/// instructions wanted, in `code` ranges (offsets from `base`), found by
/// decoding each such function from the table `functions` (begin, end;
/// sorted), or the stretch between two of its functions where the pattern
/// lies outside them.
///
/// # Safety
/// `code` ranges are mapped, readable code at `base`.
#[cfg(windows)]
unsafe fn scan(base: usize, code: &[Range<u32>], functions: &[(u32, u32)], want: Want) -> Found {
    let mut hit: Vec<(u32, u32)> = Vec::new();
    for section in code {
        // SAFETY: by contract.
        let bytes = unsafe {
            std::slice::from_raw_parts((base + section.start as usize) as *const u8, (section.end - section.start) as usize)
        };
        for (i, w) in bytes.windows(3).enumerate() {
            let trigger = match w {
                [0x0F, 0x01, 0xFC] => want.zero_loops,
                [0x0F, 0x01, 0xFA | 0xFB] => want.monitorx,
                [0x0F, 0x78 | 0x79, _] => want.sse4a,
                _ => false,
            };
            if !trigger {
                continue;
            }
            let at = section.start + i as u32;
            let k = functions.partition_point(|&(b, _)| b <= at);
            let range = match k.checked_sub(1).and_then(|k| functions.get(k)) {
                Some(&(b, e)) if at < e => (b, e),
                // Between the table's functions: a leaf function, which
                // needs no unwind data and so has no entry (the title's
                // zeroing loops are in one). Decoded from the end of the
                // entry before (or the section's start) to the start of the
                // next (or the section's end): padding and leaf functions,
                // each starting where the one before ends.
                before => (
                    before.map_or(section.start, |&(_, e)| e.max(section.start)),
                    functions.get(k).map_or(section.end, |&(b, _)| b.min(section.end)),
                ),
            };
            if hit.last() != Some(&range) {
                hit.push(range);
            }
        }
    }
    hit.sort_unstable();
    hit.dedup();
    let mut all = Found::default();
    for (b, e) in hit {
        // SAFETY: a function of the image's table, in its code.
        let bytes = unsafe { std::slice::from_raw_parts((base + b as usize) as *const u8, (e - b) as usize) };
        let mut f = find(bytes, (base + b as usize) as u64, want);
        all.left += f.left;
        all.sites.append(&mut f.sites);
    }
    all
}

/// Rewrites every site of `want` in the code of the image at `base` (`size`
/// bytes: where the trampolines must be within reach of). Logs what it did.
///
/// # Safety
/// `code` ranges (offsets from `base`) are mapped code of the process, and
/// no thread runs it yet (or, as the title's own code, none is inside the
/// bytes rewritten: the jump goes in over bytes no thread is in).
#[cfg(windows)]
pub(crate) unsafe fn rewrite_code(
    base: usize,
    size: usize,
    code: &[Range<u32>],
    functions: &[(u32, u32)],
    want: Want,
) -> Report {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut report = Report::default();
    if !want.any() {
        return report;
    }
    // SAFETY: by contract.
    let found = unsafe { scan(base, code, functions, want) };
    report.left = found.left;
    let trampolined: Vec<&Site> = found.sites.iter().filter(|s| trampoline(s.kind, 0, 0).is_some()).collect();
    // One block of ours for all the trampolines, 16-byte aligned each.
    let sizes: Vec<usize> =
        trampolined.iter().map(|s| trampoline(s.kind, 0, 0).map_or(0, |t| t.len()).next_multiple_of(16)).collect();
    let total: usize = sizes.iter().sum();
    let block = if total == 0 {
        0
    } else {
        match crate::tls::near_block(base, size, total) {
            Ok(p) => p as usize,
            Err(e) => {
                tracing::warn!("rewrite of AMD-only instructions: no room near the image for {total} bytes: {e}");
                report.failed = trampolined.len();
                return report;
            }
        }
    };
    let protect = |at: usize, len: usize, new: u32| -> Option<u32> {
        let mut old = 0u32;
        // SAFETY: pages of ours or of the image's code.
        (unsafe { VirtualProtect(at as *const _, len, new, &mut old) } != 0).then_some(old)
    };
    // Build each trampoline at its place; those out of reach are dropped.
    let mut next = block;
    let mut ready: Vec<(Site, Option<(usize, Vec<u8>)>)> = Vec::new();
    let mut offsets = sizes.iter();
    for s in &found.sites {
        match s.kind {
            Kind::Monitorx | Kind::Mwaitx => ready.push((*s, None)),
            _ => {
                let size = offsets.next().copied().unwrap_or(0);
                let at = next;
                next += size;
                let back = s.at + s.len as u64;
                let ok = trampoline(s.kind, at as u64, back).filter(|_| jump(s.at, at as u64).is_some());
                match ok {
                    Some(t) => ready.push((*s, Some((at, t)))),
                    None => report.failed += 1,
                }
            }
        }
    }
    // SAFETY: the block is ours, written and then made executable; the
    // jump into it only goes in after that.
    unsafe {
        for (_, t) in &ready {
            if let Some((at, bytes)) = t {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), *at as *mut u8, bytes.len());
            }
        }
        if total != 0 {
            if protect(block, total, PAGE_EXECUTE_READ).is_none() {
                // Not executable: no jump may go into it.
                tracing::warn!("rewrite of AMD-only instructions: the trampolines cannot be made executable");
                let before = ready.len();
                ready.retain(|(_, t)| t.is_none());
                report.failed += before - ready.len();
            }
            FlushInstructionCache(GetCurrentProcess(), block as *const _, total);
        }
    }
    for (s, t) in ready {
        let bytes = match (&t, s.kind) {
            (Some((at, _)), _) => {
                let mut b = vec![0xCC; s.len];
                match jump(s.at, *at as u64) {
                    Some(j) => b[..5].copy_from_slice(&j),
                    None => {
                        report.failed += 1;
                        continue;
                    }
                }
                b
            }
            (None, kind) => inline_bytes(kind, s.len),
        };
        // SAFETY: bytes of the code, made writable for the store and given
        // their protection back; no thread is in them (by contract).
        unsafe {
            let Some(old) = protect(s.at as usize, s.len, PAGE_EXECUTE_READWRITE) else {
                report.failed += 1;
                continue;
            };
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), s.at as *mut u8, s.len);
            protect(s.at as usize, s.len, old);
            FlushInstructionCache(GetCurrentProcess(), s.at as *const _, s.len);
        }
        match s.kind {
            Kind::ZeroLoop { .. } => report.zero_loops += 1,
            Kind::Insertq { .. } => report.insertq += 1,
            Kind::Extrq { .. } => report.extrq += 1,
            Kind::Monitorx => report.monitorx += 1,
            Kind::Mwaitx => report.mwaitx += 1,
        }
    }
    report
}

/// At load, on the image at `base`: what the host lacks, rewritten. Logs
/// "rewrote N clzero loops, ...". Does nothing on a processor that has the
/// instructions, or with `LARP_REWRITE_AMD=0`.
///
/// # Safety
/// `base` is a PE32+ image just mapped, its code not yet run.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) unsafe fn rewrite_image(base: usize) {
    let off = std::env::var("LARP_REWRITE_AMD").is_ok_and(|v| v.trim() == "0");
    let want = wanted(Features::host(), off);
    if !want.any() {
        return;
    }
    // SAFETY: a mapped image, by contract.
    let Some(layout) = (unsafe { crate::relocate::layout(base) }) else { return };
    // SAFETY: the headers, as `layout` read them: SizeOfImage.
    let size = unsafe {
        let pe = ((base + 0x3C) as *const u32).read_unaligned() as usize;
        ((base + pe + 24 + 56) as *const u32).read_unaligned() as usize
    };
    let started = std::time::Instant::now();
    // SAFETY: by contract.
    let r = unsafe { rewrite_code(base, size, &layout.code, &layout.functions, want) };
    tracing::info!(
        "rewrote {} clzero loops, {} insertq, {} extrq, {} monitorx, {} mwaitx in {:?} (left to the handler: {}, not placed: {}; \
         the host lacks:{}{}{})",
        r.zero_loops,
        r.insertq,
        r.extrq,
        r.monitorx,
        r.mwaitx,
        started.elapsed(),
        r.left,
        r.failed,
        if want.zero_loops { " clzero" } else { "" },
        if want.sse4a { " sse4a" } else { "" },
        if want.monitorx { " monitorx" } else { "" },
    );
}

#[cfg(test)]
mod tests;
