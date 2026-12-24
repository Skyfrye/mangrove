use super::*;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
};

/// A function with the title's loop in it: `(pool, index, keep) -> rax`.
/// After the loop it stores rcx, rdx, r8, r9, r11 and xmm3 at `keep`.
/// `ours`: the stub placed over the loop.
fn function_with_the_loop(ours: bool) -> usize {
    let mut c: Vec<u8> = vec![0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20]; // push rsi, rdi, rbx; sub rsp, 0x20
    c.extend([0x48, 0x89, 0xCE, 0x48, 0x89, 0xD7, 0x4C, 0x89, 0xC3]); // mov rsi, rcx; mov rdi, rdx; mov rbx, r8
    c.extend([0x41, 0xB9, 0x11, 0x22, 0x33, 0x44, 0x41, 0xBB, 0x55, 0x66, 0x77, 0x08]); // mov r9d, ..; mov r11d, ..
    c.extend([0x66, 0x49, 0x0F, 0x6E, 0xD9]); // movq xmm3, r9
    let at = c.len();
    c.extend(BLOCK);
    c.extend([0x48, 0x89, 0x0B, 0x48, 0x89, 0x53, 0x08, 0x4C, 0x89, 0x43, 0x10]); // mov [rbx], rcx; [rbx+8], rdx; [rbx+16], r8
    c.extend([0x4C, 0x89, 0x4B, 0x18, 0x4C, 0x89, 0x5B, 0x20, 0x66, 0x0F, 0xD6, 0x5B, 0x28]); // r9, r11, xmm3
    c.extend([0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0x5E, 0xC3]);
    // SAFETY: a fresh page of ours, written once before it runs; the block
    // in it is the title's, entered at its first byte.
    unsafe {
        let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
        assert_ne!(page, 0);
        std::ptr::copy_nonoverlapping(c.as_ptr(), page as *mut u8, c.len());
        let site = page + at;
        assert!(callhook::replace_block(site, &[0x90; 16], &[0xCC]).is_err(), "other bytes are refused");
        assert!(callhook::replace_block(0x10, &BLOCK, &[0xCC]).is_err(), "unmapped memory is refused");
        if ours {
            callhook::replace_block(site, &BLOCK, &stub(wait as *const () as usize, site + BLOCK.len())).unwrap();
        }
        page
    }
}

type Loop = extern "C" fn(*const usize, usize, *mut u64) -> u64;

/// A pool as the loop sees it: its +0x18 points at the words. Leaked.
fn pool(words: usize) -> (usize, &'static [AtomicU16]) {
    let words: &'static [AtomicU16] = Box::leak((0..words).map(|_| AtomicU16::new(0)).collect());
    let pool = Box::leak(Box::new([0usize, 0, 0, words.as_ptr() as usize]));
    (pool.as_ptr() as usize, words)
}

#[test]
fn commit_the_loop_ends_with_the_commit_and_keeps_the_registers() {
    // SAFETY: the function above, of that signature.
    let run: Loop = unsafe { std::mem::transmute(function_with_the_loop(true)) };
    for slow in [false, true] {
        let (pool, words) = pool(8);
        // Three users wait already; the word before and after are free.
        words[5].store(if slow { 3 } else { 0x103 }, SeqCst);
        let other = slow.then(|| {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                words[5].fetch_add(1, SeqCst); // one more user: no commit
                std::thread::sleep(Duration::from_millis(30));
                words[5].fetch_add(0x100, SeqCst);
            })
        });
        let mut keep = [0u64; 6];
        let from = Instant::now();
        let rax = run(pool as *const usize, 5, keep.as_mut_ptr());
        assert_eq!(from.elapsed() >= Duration::from_millis(50), slow, "it waits for the commit, and only then");
        assert_eq!(rax, if slow { 0x104 } else { 0x103 });
        assert_eq!(keep, [pool as u64, 5, keep.as_ptr() as u64, 0x4433_2211, 0x0877_6655, 0x4433_2211]);
        assert_eq!(words[5].load(SeqCst), rax as u16, "the word is only read");
        assert!(words[4].load(SeqCst) == 0 && words[6].load(SeqCst) == 0);
        if let Some(t) = other {
            t.join().unwrap();
        }
    }
}

/// `blocks` commits, one after the other, on two processors: eight threads
/// above the committer's priority wait for each while it works 2 ms. The
/// time each took, ms.
fn commits(ours: bool, blocks: usize) -> Vec<f64> {
    // SAFETY: the function above, of that signature.
    let run: Loop = unsafe { std::mem::transmute(function_with_the_loop(ours)) };
    let (pool, words) = pool(blocks + 1);
    let here = |priority: i32| {
        // SAFETY: the calling thread's own handle.
        unsafe {
            SetThreadAffinityMask(GetCurrentThread(), 0b1100);
            SetThreadPriority(GetCurrentThread(), priority);
        }
    };
    let start = std::sync::Arc::new(std::sync::Barrier::new(9));
    let waiters: Vec<_> = (0..8)
        .map(|_| {
            let start = start.clone();
            std::thread::spawn(move || {
                here(THREAD_PRIORITY_ABOVE_NORMAL);
                start.wait();
                for i in 1..=blocks {
                    assert!(run(pool as *const usize, i, [0u64; 6].as_mut_ptr()) >= 0x100);
                }
            })
        })
        .collect();
    here(THREAD_PRIORITY_NORMAL);
    start.wait();
    let took = (1..=blocks)
        .map(|i| {
            let from = Instant::now();
            // Work, not time that passes while this thread has no processor.
            let mut x = 1u64;
            for _ in 0..2_000_000 {
                x = std::hint::black_box(x.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 1);
            }
            words[i].fetch_add(0x100, SeqCst);
            from.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    waiters.into_iter().for_each(|t| t.join().unwrap());
    took
}

#[test]
fn commit_waiters_let_a_slow_commit_finish_on_two_processors() {
    let took = std::thread::spawn(|| commits(true, 40)).join().unwrap();
    let worst = took.iter().copied().fold(0.0, f64::max);
    println!("40 commits with 8 waiters above on 2 processors: the longest {worst:.1} ms, in all {:.1} ms", took.iter().sum::<f64>());
    // (The title's own loop: seconds each, `commit_against_the_titles_loop`.)
    assert!(worst < 500.0, "{took:?}");
}

/// The same with the title's loop as it is, for the comparison. Run alone:
/// `cargo test --release -p larp-hle commit_against -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement: two processors spin for as long as the system lets them"]
fn commit_against_the_titles_loop() {
    for ours in [false, true, false, true] {
        let took = std::thread::spawn(move || commits(ours, 5)).join().unwrap();
        println!("{}: 5 commits took, ms: {:.1?}", if ours { "ours" } else { "the title's loop" }, took);
    }
}
