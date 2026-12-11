use super::*;
use crate::console_insn::{ARITHMETIC, extrq, insertq, zero_loop_run};

const ALL: Want = Want { zero_loops: true, sse4a: true, monitorx: true };

fn mov_imm(reg: u8, v: u64) -> Vec<u8> {
    let mut c = vec![0x48 | reg >> 3, 0xB8 + (reg & 7)];
    c.extend(v.to_le_bytes());
    c
}

/// The title's loop with limit register `l`: 12 bytes.
fn loop_bytes(l: u8) -> Vec<u8> {
    vec![0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48 | (l >> 3) * 4, 0x39, 0xC0 | (l & 7) * 8, 0x72, 0xF4]
}

#[test]
fn the_gate_follows_the_features_and_the_switch() {
    let amd = Features { clzero: true, sse4a: true, monitorx: true };
    let intel = Features { clzero: false, sse4a: false, monitorx: false };
    assert_eq!(wanted(amd, false), Want::default());
    assert_eq!(wanted(intel, false), ALL);
    assert_eq!(wanted(intel, true), Want::default());
    let some = Features { clzero: true, sse4a: false, monitorx: true };
    assert_eq!(wanted(some, false), Want { zero_loops: false, sse4a: true, monitorx: false });
}

#[test]
fn finds_the_loop_and_checks_it() {
    let mut code = vec![0x90, 0x90];
    code.extend(loop_bytes(2));
    code.push(0xC3);
    let f = find(&code, 0x1000, ALL);
    assert_eq!(f.sites, vec![Site { at: 0x1002, len: 12, kind: Kind::ZeroLoop { limit: 2 } }]);
    // Not wanted: untouched.
    assert!(find(&code, 0x1000, Want::default()).sites.is_empty());
    // The `jb` goes elsewhere: no loop, left to the handler.
    let mut bad = loop_bytes(2);
    bad[11] = 0xF0;
    bad.push(0xC3);
    let f = find(&bad, 0x1000, ALL);
    assert!(f.sites.is_empty());
    assert_eq!(f.left, 1);
    // A lone clzero and the address-size variant stay with the handler.
    let f = find(&[0x0F, 0x01, 0xFC, 0xC3], 0x1000, ALL);
    assert!(f.sites.is_empty() && f.left == 1);
    let f = find(&[0x67, 0x0F, 0x01, 0xFC, 0xC3], 0x1000, ALL);
    assert!(f.sites.is_empty() && f.left == 1);
    // Limit RAX or RSP is no loop we write.
    for l in [0u8, 4] {
        let mut c = loop_bytes(l);
        c.push(0xC3);
        assert!(find(&c, 0x1000, ALL).sites.is_empty());
    }
}

#[test]
fn bytes_inside_another_instruction_are_not_sites() {
    // mov eax, 0x90FC010F: B8 0F 01 FC 90 holds the clzero's bytes.
    let code = [0xB8, 0x0F, 0x01, 0xFC, 0x90, 0xC3];
    assert!(find(&code, 0x1000, ALL).sites.is_empty());
}

#[test]
fn a_branch_into_the_loop_keeps_it() {
    // jmp +2 into the `add` of the loop that follows.
    let mut code = vec![0xEB, 0x03 + 0x00];
    code.extend(loop_bytes(2));
    code.push(0xC3);
    // 0xEB 0x03 from 0x1002 lands at 0x1005: inside the loop that starts 0x1002.
    let f = find(&code, 0x1000, ALL);
    assert!(f.sites.is_empty());
    assert_eq!(f.left, 1);
}

#[test]
fn monitorx_and_mwaitx_become_nop_and_pause() {
    let code = [0x0F, 0x01, 0xFA, 0x0F, 0x01, 0xFB, 0x67, 0x0F, 0x01, 0xFA, 0xC3];
    let f = find(&code, 0x1000, ALL);
    assert_eq!(f.sites.len(), 3);
    assert_eq!(inline_bytes(f.sites[0].kind, f.sites[0].len), vec![0x90, 0x90, 0x90]);
    assert_eq!(inline_bytes(f.sites[1].kind, f.sites[1].len), vec![0xF3, 0x90, 0x90]);
    assert_eq!(inline_bytes(f.sites[2].kind, f.sites[2].len), vec![0x90; 4]);
}

#[test]
fn short_extrq_and_insertq_stay_with_the_handler() {
    // extrq xmm1, xmm2 (66 0F 79 /r) and insertq xmm1, xmm2 (F2 0F 79 /r).
    let code = [0x66, 0x0F, 0x79, 0xCA, 0xF2, 0x0F, 0x79, 0xCA, 0xC3];
    let f = find(&code, 0x1000, ALL);
    assert!(f.sites.is_empty());
    assert_eq!(f.left, 2);
}

#[test]
fn immediate_forms_are_found() {
    // extrq xmm3, 8, 4; insertq xmm9, xmm2, 5, 60 (REX.R).
    let code = [0x66, 0x0F, 0x78, 0xC3, 8, 4, 0xF2, 0x44, 0x0F, 0x78, 0xCA, 5, 60, 0xC3];
    let f = find(&code, 0x1000, ALL);
    assert_eq!(
        f.sites.iter().map(|s| (s.len, s.kind)).collect::<Vec<_>>(),
        vec![
            (6, Kind::Extrq { dst: 3, len: 8, index: 4 }),
            (7, Kind::Insertq { dst: 9, src: 2, len: 5, index: 60 }),
        ]
    );
}

#[cfg(windows)]
mod run {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };

    /// Executable memory holding `code`, rewritten like the image's.
    struct Code {
        at: *mut u8,
    }
    impl Code {
        fn new(code: &[u8]) -> Code {
            // SAFETY: a fresh allocation.
            let at = unsafe { VirtualAlloc(std::ptr::null(), 0x2000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }
                as *mut u8;
            assert!(!at.is_null());
            // SAFETY: inside the allocation.
            unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len()) };
            Code { at }
        }
        fn rewrite(&self, len: usize) -> Report {
            self.rewrite_with(len, &[(0, len as u32)])
        }
        /// With this function table (empty: the code is a leaf function).
        fn rewrite_with(&self, len: usize, functions: &[(u32, u32)]) -> Report {
            // SAFETY: our allocation, no thread in it.
            unsafe { rewrite_code(self.at as usize, 0x2000, &[0..len as u32], functions, ALL) }
        }
    }
    impl Drop for Code {
        fn drop(&mut self) {
            // SAFETY: ours.
            unsafe { VirtualFree(self.at as *mut _, 0, MEM_RELEASE) };
        }
    }

    const SENTINEL: u64 = 0x1111_2222_3333_4444;
    /// The general registers a harness stores, in encoding order, but RSP.
    const STORED: [u8; 14] = [0, 1, 2, 3, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15];

    /// `mov [r10 + disp], r`.
    fn store(reg: u8, disp: u32) -> Vec<u8> {
        let mut c = vec![0x49 | (reg >> 3) * 4, 0x89, 0x82 | (reg & 7) * 8];
        c.extend(disp.to_le_bytes());
        c
    }

    #[repr(C)]
    struct LoopArgs {
        rax: u64,
        limit: u64,
        /// The registers after, by `STORED`'s order; then the flags.
        out: [u64; 15],
    }

    /// A function `fn(*mut LoopArgs)` that runs `site` with RAX and limit
    /// register `l` from the arguments, every other register a sentinel.
    fn loop_harness(l: u8) -> Vec<u8> {
        let mut c = vec![0x53, 0x55, 0x57, 0x56, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57];
        c.extend([0x49, 0x89, 0xCA]); // mov r10, rcx
        for r in STORED {
            if r != 0 {
                c.extend(mov_imm(r, SENTINEL + u64::from(r)));
            }
        }
        c.extend([0x49, 0x8B, 0x02]); // mov rax, [r10]
        c.extend([0x49 | (l >> 3) * 4, 0x8B, 0x42 | (l & 7) * 8, 0x08]); // mov L, [r10 + 8]
        c.extend(loop_bytes(l));
        for (i, r) in STORED.iter().enumerate() {
            c.extend(store(*r, 16 + 8 * i as u32));
        }
        c.extend([0x9C, 0x59]); // pushfq; pop rcx
        c.extend(store(1, 16 + 8 * 14));
        c.extend([0x41, 0x5F, 0x41, 0x5E, 0x41, 0x5D, 0x41, 0x5C, 0x5E, 0x5F, 0x5D, 0x5B, 0xC3]);
        c
    }

    #[test]
    fn the_loop_trampoline_does_what_the_handler_does() {
        // SAFETY: a fresh allocation of three pages.
        let scratch = unsafe { VirtualAlloc(std::ptr::null(), 0x3000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as u64;
        let mid = scratch + 0x1000;
        // (rax, limit), as offsets from `mid`: aligned, unaligned, limit
        // equal to rax, below it, one past, a line, a line and a byte, long.
        let cases: [(i64, i64); 9] = [
            (0, 256),
            (13, 200),
            (64, 64),
            (70, 70),
            (128, 3),
            (0, 1),
            (0, 64),
            (0, 65),
            (7, 64 * 30 + 7),
        ];
        // The limit register: every one the title could use but RAX, RSP
        // and the harness's R10.
        // Each in a function of the table and as a leaf function outside it
        // (the title's loops are in one).
        let registers = [1u8, 2, 3, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15];
        for (l, leaf) in registers.iter().flat_map(|&l| [(l, false), (l, true)]) {
            let code = loop_harness(l);
            let exec = Code::new(&code);
            let report = if leaf { exec.rewrite_with(code.len(), &[]) } else { exec.rewrite(code.len()) };
            assert_eq!(report.zero_loops, 1, "limit register {l}");
            assert_eq!(report.failed, 0);
            // The loop is gone: no clzero left in the function.
            // SAFETY: the allocation holds the code.
            let now = unsafe { std::slice::from_raw_parts(exec.at, code.len()) };
            assert!(!now.windows(3).any(|w| w == [0x0F, 0x01, 0xFC]));
            // SAFETY: the code, as the harness's signature.
            let run: extern "win64" fn(*mut LoopArgs) = unsafe { std::mem::transmute(exec.at) };
            for (rax, limit) in cases {
                let (rax, limit) = ((mid as i64 + rax) as u64, (mid as i64 + limit) as u64);
                // SAFETY: our scratch.
                unsafe { std::ptr::write_bytes(scratch as *mut u8, 0xAA, 0x3000) };
                let mut args = LoopArgs { rax, limit, out: [0; 15] };
                run(&mut args);
                // What the handler's arithmetic says.
                let want = zero_loop_run(rax, limit, u64::MAX);
                let first = rax & !63;
                let mut expected = vec![0xAAu8; 0x3000];
                let from = (first - scratch) as usize;
                expected[from..from + (want.iterations * 64) as usize].fill(0);
                // SAFETY: our scratch.
                let got = unsafe { std::slice::from_raw_parts(scratch as *const u8, 0x3000) };
                assert!(got == expected.as_slice(), "memory, limit register {l}, rax {rax:#x} limit {limit:#x}");
                assert_eq!(args.out[0], want.rax, "rax");
                assert_eq!(args.out[14] as u32 & ARITHMETIC, want.flags, "flags, limit register {l}");
                for (i, r) in STORED.iter().enumerate().skip(1) {
                    let value = if *r == l { limit } else { SENTINEL + u64::from(*r) };
                    assert_eq!(args.out[i], value, "register {r} kept, limit register {l}");
                }
            }
        }
        // SAFETY: ours.
        unsafe { VirtualFree(scratch as *mut _, 0, MEM_RELEASE) };
    }

    #[repr(C)]
    struct XmmArgs {
        dst: [u64; 2],
        src: [u64; 2],
        out: [u64; 2],
        flags_before: u64,
        flags_after: u64,
        regs: [u64; 4],
    }

    /// `fn(*mut XmmArgs)`: loads XMM `dst` and `src`, runs `site`, stores
    /// the destination, with the flags and some registers before and after.
    fn xmm_harness(dst: usize, src: usize, site: &[u8]) -> Vec<u8> {
        let load = |x: usize, disp: u8| vec![0x40 | 0x04 * (x >> 3) as u8 | 0x01, 0x0F, 0x10, 0x42 | (x & 7) as u8 * 8, disp];
        // XMM6-15 are the caller's (Win64): kept on the stack around the run.
        let spill = |x: usize, op: u8, disp: u8| {
            let mut v = if x >= 8 { vec![0x44] } else { vec![] };
            v.extend([0x0F, op, 0x44 | (x & 7) as u8 * 8, 0x24, disp]);
            v
        };
        let mut c = vec![0x48, 0x83, 0xEC, 0x28]; // sub rsp, 40
        c.extend(spill(dst, 0x11, 0));
        c.extend(spill(src, 0x11, 16));
        c.extend([0x49, 0x89, 0xCA]); // mov r10, rcx
        c.extend(load(dst, 0));
        if src != dst {
            c.extend(load(src, 16));
        }
        for (i, r) in [0u8, 1, 2, 11].iter().enumerate() {
            c.extend(mov_imm(*r, SENTINEL + u64::from(*r)));
            let _ = i;
        }
        c.extend([0xF9, 0x9C, 0x58]); // stc; pushfq; pop rax
        c.extend(store(0, 48));
        c.extend(mov_imm(0, SENTINEL));
        c.extend(site);
        c.extend(store(0, 88)); // RAX, kept
        c.extend([0x9C, 0x58]); // pushfq; pop rax
        c.extend(store(0, 56));
        for (i, r) in [1u8, 2, 11].iter().enumerate() {
            c.extend(store(*r, 64 + 8 * i as u32));
        }
        c.extend([0x41 | 0x04 * (dst >> 3) as u8, 0x0F, 0x11, 0x42 | (dst & 7) as u8 * 8, 32]); // movups [r10+32], dst
        c.extend(spill(src, 0x10, 16));
        c.extend(spill(dst, 0x10, 0));
        c.extend([0x48, 0x83, 0xC4, 0x28]); // add rsp, 40
        c.push(0xC3);
        c
    }

    fn insertq_bytes(dst: usize, src: usize, len: u8, index: u8) -> Vec<u8> {
        let rex = 0x40 | (dst >> 3) as u8 * 4 | (src >> 3) as u8;
        let mut c = vec![0xF2];
        if rex != 0x40 {
            c.push(rex);
        }
        c.extend([0x0F, 0x78, 0xC0 | (dst & 7) as u8 * 8 | (src & 7) as u8, len, index]);
        c
    }

    fn extrq_bytes(dst: usize, len: u8, index: u8) -> Vec<u8> {
        let mut c = vec![0x66];
        if dst >= 8 {
            c.push(0x41);
        }
        c.extend([0x0F, 0x78, 0xC0 | (dst & 7) as u8, len, index]);
        c
    }

    fn run_xmm(dst: usize, src: usize, site: Vec<u8>, kind: Kind) -> XmmArgs {
        let code = xmm_harness(dst, src, &site);
        let exec = Code::new(&code);
        let report = exec.rewrite(code.len());
        assert_eq!(report.insertq + report.extrq, 1, "{kind:?}");
        // SAFETY: the code, as the harness's signature.
        let run: extern "win64" fn(*mut XmmArgs) = unsafe { std::mem::transmute(exec.at) };
        let mut args = XmmArgs {
            dst: [0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210],
            src: [0xF0E1_D2C3_B4A5_9687, 0x0000_0000_0000_3A05],
            out: [0; 2],
            flags_before: 0,
            flags_after: 0,
            regs: [0; 4],
        };
        if src == dst {
            args.src = args.dst;
        }
        run(&mut args);
        args
    }

    #[test]
    fn the_insertq_and_extrq_trampolines_do_what_the_handler_does() {
        let fields: [(u8, u8); 10] = [(8, 4), (0, 0), (64, 0), (5, 60), (1, 63), (63, 1), (32, 32), (12, 52), (16, 0), (0, 17)];
        for (dst, src) in [(1usize, 2usize), (3, 3), (9, 2), (2, 12), (15, 8)] {
            for (len, index) in fields {
                let args = run_xmm(dst, src, insertq_bytes(dst, src, len, index), Kind::Insertq { dst, src, len, index });
                let s = if src == dst { [0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210] } else { [0xF0E1_D2C3_B4A5_9687, 0x3A05] };
                let d = [0x0123_4567_89AB_CDEFu64, 0xFEDC_BA98_7654_3210];
                assert_eq!(args.out, [insertq(d[0], s[0], len, index), 0], "insertq {dst},{src} {len},{index}");
                assert_eq!(args.flags_before, args.flags_after, "flags");
                assert_eq!(args.regs, [SENTINEL + 1, SENTINEL + 2, SENTINEL + 11, SENTINEL], "registers");

                let args = run_xmm(dst, dst, extrq_bytes(dst, len, index), Kind::Extrq { dst, len, index });
                assert_eq!(args.out, [extrq(d[0], len, index), 0], "extrq {dst} {len},{index}");
                assert_eq!(args.flags_before, args.flags_after, "flags");
                assert_eq!(args.regs, [SENTINEL + 1, SENTINEL + 2, SENTINEL + 11, SENTINEL], "registers");
            }
        }
    }

    #[test]
    fn monitorx_and_mwaitx_are_patched_in_place() {
        let code = [0x0F, 0x01, 0xFA, 0x0F, 0x01, 0xFB, 0xC3];
        let exec = Code::new(&code);
        let report = exec.rewrite(code.len());
        assert_eq!((report.monitorx, report.mwaitx), (1, 1));
        // SAFETY: the allocation holds the code.
        let now = unsafe { std::slice::from_raw_parts(exec.at, code.len()) };
        assert_eq!(now, [0x90, 0x90, 0x90, 0xF3, 0x90, 0x90, 0xC3]);
    }
}

/// A dry run on a title executable on disk (`LARP_REWRITE_DRYRUN=<exe>`):
/// lays its sections out as mapped, in memory of ours, and reports what
/// [`scan`] finds there, with checks of each site: reached from its
/// function's start by direct control flow, no `std` in its function, and
/// nothing in the image (a branch, a 32-bit RVA as in a jump table, a
/// relocated pointer) that lands inside a loop's bytes. Reads the file only;
/// nothing runs and nothing is written. `cargo test -p larp-loader --
/// --ignored dry_run --nocapture`.
#[cfg(windows)]
#[test]
#[ignore]
fn dry_run_on_an_image() {
    use iced_x86::Mnemonic;
    let Ok(path) = std::env::var("LARP_REWRITE_DRYRUN") else {
        eprintln!("LARP_REWRITE_DRYRUN not set");
        return;
    };
    let file = std::fs::read(&path).expect("read the image");
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let pe = u32_at(&file, 0x3C) as usize;
    let optional = pe + 24;
    let size = u32_at(&file, optional + 56) as usize;
    let headers = u32_at(&file, optional + 60) as usize;
    let first = optional + u16_at(&file, pe + 20) as usize;
    // As mapped, 64 KiB aligned like an image base.
    let mut memory = vec![0u8; size + 0x1_0000];
    let shift = memory.as_ptr().align_offset(0x1_0000);
    let image = &mut memory[shift..shift + size];
    image[..headers].copy_from_slice(&file[..headers]);
    let mut sections = Vec::new();
    for s in 0..u16_at(&file, pe + 6) as usize {
        let at = first + 40 * s;
        let (vsize, va, raw_size, raw) =
            (u32_at(&file, at + 8), u32_at(&file, at + 12), u32_at(&file, at + 16), u32_at(&file, at + 20));
        let n = raw_size.min(vsize) as usize;
        image[va as usize..va as usize + n].copy_from_slice(&file[raw as usize..raw as usize + n]);
        sections.push((va, vsize));
    }
    let base = image.as_ptr() as usize;
    // SAFETY: laid out as mapped above.
    let layout = unsafe { crate::relocate::layout(base) }.expect("headers");
    let started = std::time::Instant::now();
    // SAFETY: code of the laid-out image, read only.
    let found = unsafe { scan(base, &layout.code, &layout.functions, ALL) };
    eprintln!("scan: {:?}, {} functions, code {:x?}", started.elapsed(), layout.functions.len(), layout.code);
    let rva = |a: u64| (a - base as u64) as u32;
    // The function of the table that holds `at`, or the stretch between two
    // (a leaf function), as `scan` decodes it.
    let function_of = |at: u32| {
        let k = layout.functions.partition_point(|&(b, _)| b <= at);
        match k.checked_sub(1).map(|k| layout.functions[k]) {
            Some((b, e)) if at < e => (b, e),
            before => (before.map_or(0, |(_, e)| e), layout.functions.get(k).map_or(u32::MAX, |&(b, _)| b)),
        }
    };
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    for s in &found.sites {
        let name = match s.kind {
            Kind::ZeroLoop { .. } => "clzero loop",
            Kind::Insertq { .. } => "insertq",
            Kind::Extrq { .. } => "extrq",
            Kind::Monitorx => "monitorx",
            Kind::Mwaitx => "mwaitx",
        };
        *counts.entry(name).or_default() += 1;
        let (b, e) = function_of(rva(s.at));
        let table = layout.functions.binary_search_by_key(&b, |&(b, _)| b).is_ok();
        eprintln!(
            "site +{:#x} len {} {:?} in {} +{b:#x}..+{e:#x}",
            rva(s.at),
            s.len,
            s.kind,
            if table { "function" } else { "the stretch outside the table" }
        );
    }
    eprintln!("counts {counts:?}, left to the handler {}", found.left);

    // What the handler keeps: every wanted instruction in the hit functions
    // the decode met but did not make a site.
    let mut functions: Vec<(u32, u32)> = found.sites.iter().map(|s| function_of(rva(s.at))).collect();
    functions.sort_unstable();
    functions.dedup();
    for &(b, e) in &functions {
        let bytes = &image[b as usize..e as usize];
        let table = layout.functions.binary_search_by_key(&b, |&(b, _)| b).is_ok();
        // Reached from the start by direct flow.
        let mut reached = std::collections::BTreeSet::new();
        // From the start, and (in a stretch outside the table) from each
        // leaf function's start: the first byte after `int3` padding.
        let mut work: Vec<u64> = (0..bytes.len())
            .filter(|&i| i == 0 || (!table && bytes[i - 1] == 0xCC && bytes[i] != 0xCC))
            .map(|i| base as u64 + b as u64 + i as u64)
            .collect();
        let end = base as u64 + e as u64;
        let mut has_std = false;
        while let Some(at) = work.pop() {
            let mut ip = at;
            while ip >= base as u64 + b as u64 && ip < end && reached.insert(ip) {
                let off = (ip - base as u64 - b as u64) as usize;
                let mut d = Decoder::with_ip(64, &bytes[off..], ip, DecoderOptions::NONE);
                let ins = d.decode();
                if ins.is_invalid() {
                    eprintln!("  function +{b:#x}: invalid bytes reached at +{:#x}", rva(ip));
                    break;
                }
                if ins.mnemonic() == Mnemonic::Std {
                    has_std = true;
                }
                match ins.flow_control() {
                    FlowControl::ConditionalBranch => {
                        if ins.op0_kind() == OpKind::NearBranch64 {
                            work.push(ins.near_branch_target());
                        }
                    }
                    FlowControl::UnconditionalBranch => {
                        if ins.op0_kind() == OpKind::NearBranch64 {
                            work.push(ins.near_branch_target());
                        }
                        break;
                    }
                    FlowControl::IndirectBranch | FlowControl::Return | FlowControl::Interrupt => break,
                    FlowControl::Exception if ins.mnemonic() == Mnemonic::Int3 || ins.mnemonic() == Mnemonic::Ud2 => break,
                    _ => {}
                }
                ip = ins.next_ip();
            }
        }
        let indirect = {
            let mut d = Decoder::with_ip(64, bytes, base as u64 + b as u64, DecoderOptions::NONE);
            let mut n = 0;
            while d.can_decode() {
                let ins = d.decode();
                if ins.is_invalid() {
                    break;
                }
                if ins.flow_control() == FlowControl::IndirectBranch {
                    n += 1;
                }
            }
            n
        };
        eprintln!(
            "function +{b:#x}..+{e:#x}: {} instructions reached by direct flow, std {has_std}, indirect jumps {indirect}",
            reached.len()
        );
        for s in found.sites.iter().filter(|s| rva(s.at) >= b && rva(s.at) < e) {
            if !reached.contains(&s.at) {
                eprintln!("  site +{:#x} NOT reached by direct flow", rva(s.at));
            }
        }
    }

    // Anything in the image that lands inside a loop site's bytes (after its
    // first): rel8/rel32 branch encodings at any byte, 32-bit RVAs, and
    // relocated pointers. Over-approximate: every hit is printed to inspect.
    let inside: Vec<(u32, u32)> = found
        .sites
        .iter()
        .filter(|s| matches!(s.kind, Kind::ZeroLoop { .. }))
        .map(|s| (rva(s.at) + 1, rva(s.at) + s.len as u32))
        .collect();
    let hits = |t: u32| inside.iter().any(|&(lo, hi)| t >= lo && t < hi);
    let mut branch_hits = 0;
    for code in &layout.code {
        let c = &image[code.start as usize..code.end as usize];
        for i in 0..c.len().saturating_sub(6) {
            let at = code.start + i as u32;
            let mut check = |len: u32, rel: i64, what: &str| {
                let t = (i64::from(at) + i64::from(len) + rel) as u32;
                if hits(t) {
                    branch_hits += 1;
                    eprintln!("  {what} bytes at +{at:#x} would land at +{t:#x}");
                }
            };
            match c[i] {
                0xE8 | 0xE9 => check(5, i64::from(i32::from_le_bytes(c[i + 1..i + 5].try_into().unwrap())), "rel32 call/jmp"),
                0xEB | 0x70..=0x7F | 0xE0..=0xE3 => check(2, i64::from(c[i + 1] as i8), "rel8 branch"),
                0x0F if (0x80..=0x8F).contains(&c[i + 1]) => {
                    check(6, i64::from(i32::from_le_bytes(c[i + 2..i + 6].try_into().unwrap())), "rel32 jcc")
                }
                _ => {}
            }
        }
    }
    let mut rva_hits = 0;
    for &(va, vsize) in &sections {
        let s = &image[va as usize..(va + vsize) as usize];
        for (i, w) in s.windows(4).enumerate() {
            let v = u32::from_le_bytes(w.try_into().unwrap());
            if hits(v) {
                rva_hits += 1;
                eprintln!("  32-bit value at +{:#x} equals +{v:#x}", va as usize + i);
            }
        }
    }
    let mut pointer_hits = 0;
    let preferred = u64::from_le_bytes(file[optional + 24..optional + 32].try_into().unwrap());
    for &p in &layout.pointers {
        let v = u64::from_le_bytes(image[p as usize..p as usize + 8].try_into().unwrap());
        if hits(v.wrapping_sub(preferred) as u32) && v.wrapping_sub(preferred) < 1 << 32 {
            pointer_hits += 1;
            eprintln!("  relocated pointer at +{p:#x} -> +{:#x}", v - preferred);
        }
    }
    eprintln!(
        "inside loop sites: {branch_hits} branch encodings, {rva_hits} 32-bit RVAs, {pointer_hits} pointers (each printed above)"
    );
}
