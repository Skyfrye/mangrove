//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12.
//!
//! Also digests this crate's sources (`LARP_GPU_SOURCES_DIGEST`): what the names of the
//! pipelines' blobs follow from besides the translator (`src/pipeline/names.rs`), so a build that
//! changed no file here keeps the names file of the one before. The allocator is compiled again
//! only when `d3d12ma/` changed (a change under `src/` reruns this script, and the compile took
//! as long as the rest of the crate's).

use std::path::{Path, PathBuf};

/// Two FNV-1a 64-bit hashes with different seeds over each file's relative path, length and
/// bytes, in path order: a digest to tell one tree from another, not a secure one.
fn digest(root: &Path) -> String {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, &mut files);
    files.sort();
    let mut h = [0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64];
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            for (k, x) in h.iter_mut().enumerate() {
                *x ^= u64::from(b) ^ (k as u64);
                *x = x.wrapping_mul(0x0000_0100_0000_01B3);
            }
        }
    };
    for f in &files {
        let rel = f.strip_prefix(root).unwrap_or(f).to_string_lossy().replace('\\', "/");
        let bytes = std::fs::read(f).unwrap_or_default();
        eat(rel.as_bytes());
        eat(&(bytes.len() as u64).to_le_bytes());
        eat(&bytes);
    }
    format!("{:016x}{:016x}", h[0], h[1])
}

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=d3d12ma");
    println!("cargo:rustc-env=LARP_GPU_SOURCES_DIGEST={}", digest(&dir.join("src")));
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // The AMD compiler guard's SEH frame (`src/pipeline/compiler_guard.rs`), in plain C apart
    // from the allocator's C++ (port of vodka ad61e45, GPL-3.0).
    println!("cargo:rerun-if-changed=seh");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
    {
        cc::Build::new().file("seh/seh_guard.c").compile("larp_seh_guard");
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let stamp = out.join("d3d12ma.digest");
    let ndebug = std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_none();
    let want = format!("{}-ndebug={}", digest(&dir.join("d3d12ma")), u8::from(ndebug));
    let lib = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        out.join("larp_d3d12ma.lib")
    } else {
        out.join("liblarp_d3d12ma.a")
    };
    if lib.is_file() && std::fs::read_to_string(&stamp).is_ok_and(|s| s == want) {
        println!("cargo:rustc-link-search=native={}", out.display());
        println!("cargo:rustc-link-lib=static=larp_d3d12ma");
        return;
    }
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .include("d3d12ma")
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .warnings(false);
    if ndebug {
        build.define("NDEBUG", None);
    }
    build.compile("larp_d3d12ma");
    let _ = std::fs::write(&stamp, want);
}
