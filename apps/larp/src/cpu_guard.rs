//! A start-up check that the processor runs the instruction sets this exe
//! was built for.
//!
//! Port of larp-more-better v0.5.0 `apps/larp/src/cpu_guard.rs` (cbcdac2,
//! GPL-3.0-or-later), shortened. Our released exe is built for plain x86-64
//! and needs no check; an exe built with `-C target-cpu=x86-64-v3` or
//! `-C target-cpu=znver5` (Zen 5) does. In such an exe
//! `is_x86_feature_detected!` answers from the build's own features, not
//! the processor's, so the check asks `CPUID` and `XGETBV` itself. A Zen 4
//! (Ryzen 7000) has AVX-512 and passes the first instructions, but not VEX
//! AVX-VNNI or VP2INTERSECT: without the check, a znver5 exe ends on it with
//! an illegal instruction (0xC000001D) at the first Opus packet. With the
//! check it says which build to take and exits with 0x4E4F4350 ("NOCP").
//! `LARP_NO_MESSAGEBOX=1` says it on stderr only; `LARP_CPU_GUARD=0` skips
//! the check.

/// What the processor and the system allow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub avx2: bool,
    pub fma: bool,
    pub bmi1: bool,
    pub bmi2: bool,
    pub f16c: bool,
    pub lzcnt: bool,
    pub movbe: bool,
    pub popcnt: bool,
    pub avx512f: bool,
    pub avx512bw: bool,
    pub avx512dq: bool,
    pub avx512vl: bool,
    pub avx512vnni: bool,
    pub avxvnni: bool,
    pub avx512vp2intersect: bool,
    pub vpclmulqdq: bool,
}

/// The instruction sets this exe was built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Built {
    Generic,
    V3,
    Znver5,
}

impl Built {
    pub const fn this() -> Self {
        if cfg!(all(target_feature = "avx512f", target_feature = "avx512vl", target_feature = "avx512bw")) {
            Self::Znver5
        } else if cfg!(target_feature = "avx2") {
            Self::V3
        } else {
            Self::Generic
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Generic => "x86-64",
            Self::V3 => "x86-64-v3",
            Self::Znver5 => "znver5 (AMD Ryzen 9000 / Zen 5)",
        }
    }
}

/// The features from the raw registers: leaf 1 ECX, leaf 7.0 EBX/ECX/EDX,
/// leaf 7.1 EAX, leaf 0x80000001 ECX and XCR0. AVX needs the system to save
/// XMM and YMM (XCR0 bits 1-2); AVX-512 also the mask and ZMM state (5-7).
#[allow(clippy::too_many_arguments)]
pub fn decode(max_leaf: u32, max_ext: u32, l1_ecx: u32, l7_ebx: u32, l7_ecx: u32, l7_edx: u32, l71_eax: u32, e1_ecx: u32, xcr0: u64) -> Features {
    let bit = |r: u32, b: u32| r & (1 << b) != 0;
    let os_avx = bit(l1_ecx, 27) && bit(l1_ecx, 28) && xcr0 & 0x6 == 0x6;
    let os_512 = os_avx && xcr0 & 0xE6 == 0xE6;
    let l7 = max_leaf >= 7;
    Features {
        avx2: os_avx && l7 && bit(l7_ebx, 5),
        fma: os_avx && bit(l1_ecx, 12),
        bmi1: l7 && bit(l7_ebx, 3),
        bmi2: l7 && bit(l7_ebx, 8),
        f16c: os_avx && bit(l1_ecx, 29),
        lzcnt: max_ext >= 0x8000_0001 && bit(e1_ecx, 5),
        movbe: bit(l1_ecx, 22),
        popcnt: bit(l1_ecx, 23),
        avx512f: os_512 && l7 && bit(l7_ebx, 16),
        avx512bw: os_512 && l7 && bit(l7_ebx, 30),
        avx512dq: os_512 && l7 && bit(l7_ebx, 17),
        avx512vl: os_512 && l7 && bit(l7_ebx, 31),
        avx512vnni: os_512 && l7 && bit(l7_ecx, 11),
        avxvnni: os_avx && l7 && bit(l71_eax, 4),
        avx512vp2intersect: os_512 && l7 && bit(l7_edx, 8),
        vpclmulqdq: os_avx && l7 && bit(l7_ecx, 10),
    }
}

/// This processor's features, asked of the processor.
#[cfg(target_arch = "x86_64")]
#[inline(never)]
pub fn host() -> Features {
    use core::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};
    // SAFETY: CPUID exists on every x86-64 processor; XGETBV runs only when
    // CPUID says the system enabled it (OSXSAVE).
    unsafe {
        let max_leaf = __cpuid(0).eax;
        let max_ext = __cpuid(0x8000_0000).eax;
        let l1 = if max_leaf >= 1 { __cpuid(1) } else { core::mem::zeroed() };
        let xcr0 = if l1.ecx & (1 << 27) != 0 { _xgetbv(0) } else { 0 };
        let l7 = if max_leaf >= 7 { __cpuid_count(7, 0) } else { core::mem::zeroed() };
        let l71 = if max_leaf >= 7 && l7.eax >= 1 { __cpuid_count(7, 1) } else { core::mem::zeroed() };
        let e1 = if max_ext >= 0x8000_0001 { __cpuid(0x8000_0001) } else { core::mem::zeroed() };
        decode(max_leaf, max_ext, l1.ecx, l7.ebx, l7.ecx, l7.edx, l71.eax, e1.ecx, xcr0)
    }
}

/// What `built` needs that `host` lacks.
pub fn missing(built: Built, host: Features) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    let mut need = |has: bool, name: &'static str| {
        if !has {
            out.push(name);
        }
    };
    if matches!(built, Built::V3 | Built::Znver5) {
        need(host.avx2, "avx2");
        need(host.fma, "fma");
        need(host.bmi1, "bmi1");
        need(host.bmi2, "bmi2");
        need(host.f16c, "f16c");
        need(host.lzcnt, "lzcnt");
        need(host.movbe, "movbe");
        need(host.popcnt, "popcnt");
    }
    if built == Built::Znver5 {
        need(host.avx512f, "avx512f");
        need(host.avx512bw, "avx512bw");
        need(host.avx512dq, "avx512dq");
        need(host.avx512vl, "avx512vl");
        need(host.avx512vnni, "avx512vnni");
        need(host.avxvnni, "avxvnni");
        need(host.avx512vp2intersect, "avx512vp2intersect");
        need(host.vpclmulqdq, "vpclmulqdq");
    }
    out
}

pub fn message(built: Built, missing: &[&str]) -> String {
    let list = missing.join(", ");
    match built {
        Built::Znver5 => format!(
            "This is the {} build, and this processor lacks: {list}. Ryzen 7000 and 5000 and Intel processors \
             cannot run it (it would stop with an illegal instruction in play). Take the standard build instead.",
            built.name()
        ),
        _ => format!(
            "This is the {} build, and this processor lacks: {list}. Take the standard build instead.",
            built.name()
        ),
    }
}

/// The check, first thing in `main`: nothing for the standard build.
pub fn check_or_exit() {
    let built = Built::this();
    if built == Built::Generic || std::env::var("LARP_CPU_GUARD").is_ok_and(|v| v.trim() == "0") {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let lacks = missing(built, host());
        if lacks.is_empty() {
            return;
        }
        let text = message(built, &lacks);
        eprintln!("larp: {text}");
        #[cfg(windows)]
        if std::env::var_os("LARP_NO_MESSAGEBOX").is_none() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
            let title: Vec<u16> = "Mangrove: another build is needed\0".encode_utf16().collect();
            let body: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            // SAFETY: NUL-terminated UTF-16 strings, no owner window.
            unsafe { MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
        }
        std::process::exit(0x4E4F_4350);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L1: u32 = (1 << 12) | (1 << 22) | (1 << 23) | (1 << 27) | (1 << 28) | (1 << 29);
    const L7B: u32 = (1 << 3) | (1 << 5) | (1 << 8) | (1 << 16) | (1 << 17) | (1 << 30) | (1 << 31);
    const L7C: u32 = (1 << 10) | (1 << 11);
    const E1: u32 = 1 << 5;

    #[test]
    fn zen4_runs_v3_but_not_znver5() {
        let z4 = decode(0x10, 0x8000_0008, L1, L7B, L7C, 0, 0, E1, 0xE7);
        assert!(missing(Built::V3, z4).is_empty());
        assert_eq!(missing(Built::Znver5, z4), ["avxvnni", "avx512vp2intersect"]);
        assert!(message(Built::Znver5, &["avxvnni"]).contains("standard build"));
    }

    #[test]
    fn zen5_runs_both_and_without_os_state_has_no_avx512() {
        let z5 = decode(0x10, 0x8000_0008, L1, L7B, L7C, 1 << 8, 1 << 4, E1, 0xE7);
        assert!(missing(Built::Znver5, z5).is_empty());
        let no_os = decode(0x10, 0x8000_0008, L1, L7B, L7C, 1 << 8, 1 << 4, E1, 0x07);
        assert!(no_os.avx2 && no_os.avxvnni && !no_os.avx512f);
        assert!(missing(Built::Znver5, no_os).contains(&"avx512f"));
    }

    #[test]
    fn an_old_processor_fails_v3_and_the_standard_build_needs_nothing() {
        let old = Features::default();
        assert!(missing(Built::V3, old).contains(&"avx2"));
        assert!(missing(Built::Generic, old).is_empty());
    }
}
