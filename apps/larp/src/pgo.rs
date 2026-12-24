//! Profile writes for a profile-guided build (`--cfg larp_pgo_dump` in RUSTFLAGS, only in
//! the instrumented build made with `-Cprofile-generate`). Not a cargo feature: a feature is
//! part of the names cargo gives a crate's functions, so the build that uses the profile
//! found none for this crate's own (until build 65).
//!
//! The title may end the process in a way that skips the profiler runtime's
//! write at exit, so `LARP_PGO_DUMP_SECS=<s>` writes the counters every `s`
//! seconds and then zeroes them: each write adds only what ran since the last
//! (the file pattern must merge, `%m`), nothing counted twice.

unsafe extern "C" {
    fn __llvm_profile_write_file() -> i32;
    fn __llvm_profile_reset_counters();
}

/// Starts the timed writes when `LARP_PGO_DUMP_SECS` is set.
pub fn dump_on_schedule() {
    let Some(secs) = std::env::var("LARP_PGO_DUMP_SECS").ok().and_then(|v| v.trim().parse::<u64>().ok()) else {
        tracing::info!("pgo: instrumented build, counters written at exit only (LARP_PGO_DUMP_SECS unset)");
        return;
    };
    std::thread::Builder::new()
        .name("larp-pgo".into())
        .spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(secs));
                // SAFETY: the profiler runtime's own entry points, linked by
                // `-Cprofile-generate`; both may be called from any thread.
                let r = unsafe { __llvm_profile_write_file() };
                unsafe { __llvm_profile_reset_counters() };
                tracing::info!(secs, result = r, "pgo: counters written and zeroed");
            }
        })
        .expect("pgo thread");
}
