use super::*;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

/// A function with the title's block in it: `(ring, before, next)`. After
/// the block it stores r9, r11, xmm3, rdx and rcx at the ring's +0x20 on.
fn function_with_the_block() -> usize {
    let mut c: Vec<u8> = vec![0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20]; // push rsi, rdi, rbx; sub rsp, 0x20
    c.extend([0x48, 0x89, 0xCE, 0x89, 0xD7, 0x44, 0x89, 0xC2]); // mov rsi, rcx; mov edi, edx; mov edx, r8d
    c.extend([0x41, 0xB9, 0x11, 0x22, 0x33, 0x44, 0x41, 0xBB, 0x55, 0x66, 0x77, 0x08]); // mov r9d, ..; mov r11d, ..
    c.extend([0x66, 0x49, 0x0F, 0x6E, 0xD9]); // movq xmm3, r9
    let at = c.len();
    c.extend(BLOCK);
    c.extend([0x4C, 0x89, 0x4E, 0x20, 0x4C, 0x89, 0x5E, 0x28, 0x66, 0x0F, 0xD6, 0x5E, 0x30]);
    c.extend([0x48, 0x89, 0x56, 0x38, 0x48, 0x89, 0x4E, 0x40]);
    c.extend([0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0x5E, 0xC3]);
    // SAFETY: a fresh page of ours, written once before it runs; the block
    // in it is the title's, entered at its first byte.
    unsafe {
        let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
        assert_ne!(page, 0);
        std::ptr::copy_nonoverlapping(c.as_ptr(), page as *mut u8, c.len());
        let site = page + at;
        assert!(callhook::replace_block(site, &[0x90; 10], &[0xCC]).is_err(), "other bytes are refused");
        assert!(callhook::replace_block(0x10, &BLOCK, &[0xCC]).is_err(), "unmapped memory is refused");
        callhook::replace_block(site, &BLOCK, &stub(wait as *const () as usize, site + BLOCK.len())).unwrap();
        page
    }
}

type Mark = extern "C" fn(*mut u64, u32, u32) -> u64;

#[test]
fn the_block_marks_in_order_and_keeps_the_registers() {
    // SAFETY: the function above, of that signature.
    let mark: Mark = unsafe { std::mem::transmute(function_with_the_block()) };
    for slow in [false, true] {
        let ring = Box::leak(Box::new([0u64; 16]));
        let at = ring.as_mut_ptr() as usize;
        // SAFETY: +0x14 of the ring, only touched as an atomic.
        let word = unsafe { &*((at + 0x14) as *const AtomicU16) };
        word.store(if slow { 6 } else { 7 }, SeqCst);
        let other = slow.then(|| {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                word.store(7, SeqCst);
            })
        });
        let from = Instant::now();
        let rax = mark(at as *mut u64, 7, 8);
        assert_eq!(from.elapsed() >= Duration::from_millis(25), slow, "it waits for the slot before, and only then");
        assert_eq!(word.load(SeqCst), 8);
        assert_eq!(rax as u16, 7);
        let kept = |n: usize| unsafe { ((at + n) as *const u64).read_volatile() };
        assert_eq!([kept(0x20), kept(0x28), kept(0x30), kept(0x38), kept(0x40)], [0x4433_2211, 0x0877_6655, 0x4433_2211, 8, at as u64]);
        if let Some(t) = other {
            t.join().unwrap();
        }
    }
}

#[test]
fn many_threads_fill_the_ring_in_order() {
    // SAFETY: as above.
    let mark: Mark = unsafe { std::mem::transmute(function_with_the_block()) };
    const SIZE: u32 = 1000;
    let ring = Box::leak(Box::new([0u64; 16])).as_mut_ptr() as usize;
    let next = Arc::new(AtomicU64::new(0));
    let done: Vec<_> = (0..24)
        .map(|_| {
            let next = next.clone();
            std::thread::spawn(move || {
                for _ in 0..5000 {
                    let slot = next.fetch_add(1, SeqCst) as u32 % SIZE;
                    mark(ring as *mut u64, slot, (slot + 1) % SIZE);
                }
            })
        })
        .collect();
    done.into_iter().for_each(|t| t.join().unwrap());
    // SAFETY: as above.
    assert_eq!(unsafe { &*((ring + 0x14) as *const AtomicU16) }.load(SeqCst), (24 * 5000 % SIZE) as u16);
}

#[test]
fn the_values() {
    assert_eq!(mode_of("X", None), None);
    assert_eq!(mode_of("X", Some("0")), None);
    assert_eq!(mode_of("X", Some("1")), Some(false));
    assert_eq!(mode_of("X", Some("count")), Some(true));
    assert_eq!(mode_of("X", Some("x")), None);
}

/// Which way of giving the processor away reaches the thread that holds the
/// slot before: 15 threads at the job threads' priority fill a ring on 6
/// processors, with and without one filler at a lower priority. Prints, per
/// way, the slots filled and the waits. Run alone:
/// `cargo test --release -p larp-hle which_yield -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, 40 s with 6 processors busy"]
fn which_yield_reaches_the_holder() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, SetProcessAffinityMask, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: our own process.
    unsafe { SetProcessAffinityMask(GetCurrentProcess(), 0x3F) };
    // SAFETY (all four): plain calls.
    let ways: [(&str, fn(&mut Instant)); 5] = [
        ("spin", |_| {}),
        ("pause", |_| std::hint::spin_loop()),
        ("SwitchToThread", |_| unsafe {
            SwitchToThread();
        }),
        ("Sleep(0)", |_| unsafe { Sleep(0) }),
        ("turn", |s| turn(s, &COUNTS.slept)),
    ];
    for low in [false, true] {
        for (name, way) in ways {
            let (next, mark) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
            let stop = Arc::new(AtomicBool::new(false));
            let threads: Vec<_> = (0..15)
                .map(|n| {
                    let (next, mark, stop) = (next.clone(), mark.clone(), stop.clone());
                    std::thread::spawn(move || {
                        // SAFETY: our own thread.
                        unsafe {
                            SetThreadPriority(GetCurrentThread(), if low && n == 0 { THREAD_PRIORITY_BELOW_NORMAL } else { THREAD_PRIORITY_ABOVE_NORMAL })
                        };
                        let work = |us: u64| {
                            let from = Instant::now();
                            while (from.elapsed().as_nanos() as u64) < us * 1000 {}
                        };
                        let mut waits = Vec::new();
                        while !stop.load(Relaxed) {
                            work(20);
                            let slot = next.fetch_add(1, SeqCst);
                            work(1);
                            let from = Instant::now();
                            let (mut tries, mut slept) = (0, from);
                            while mark.load(SeqCst) != slot {
                                if tries < SPINS {
                                    std::hint::spin_loop();
                                } else {
                                    way(&mut slept);
                                }
                                tries += 1;
                            }
                            mark.store(slot + 1, SeqCst);
                            waits.push(from.elapsed().as_micros() as u64);
                        }
                        waits
                    })
                })
                .collect();
            std::thread::sleep(Duration::from_secs(4));
            stop.store(true, SeqCst);
            let mut all: Vec<u64> = threads.into_iter().flat_map(|t| t.join().unwrap()).collect();
            all.sort_unstable();
            let over = |ms: u64| all.iter().filter(|&&w| w >= ms * 1000).count();
            println!(
                "{}{name}: {} slots; waits over 1/5/20/50/100 ms: {}/{}/{}/{}/{}; 99.9% {} us, the longest {:.1} ms",
                if low { "one filler at a lower priority, " } else { "" },
                all.len(),
                over(1), over(5), over(20), over(50), over(100),
                all[all.len() * 999 / 1000],
                *all.last().unwrap() as f64 / 1000.0
            );
        }
    }
}
