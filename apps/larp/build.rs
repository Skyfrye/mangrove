//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/`, compiled. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source or than any include (`*.hlsli`,
//! `*.h` under `shaders/`); and a `.views` or `.interface` file beside a
//! source is copied beside the output. A file that fails, or is misnamed,
//! fails the build.
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path. Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads.
//!
//! The ray-tracing replacements count lanes at their position and facing
//! tests (`rt_count`, read only by the diagnostics report of
//! `larp-gpu`'s `rt.rs`): those atomics are compiled in only with
//! `-DLARP_RT_COUNTS`, which a build with the `diagnostics` feature, or
//! with `LARP_RT_COUNTS=1` in its environment, passes. A change of the
//! defines compiles every replacement again (`shader-replace.defines`
//! beside the output folder, which the layer does not read). From
//! gamingwithhomie/larp PR #995 (Logan1h).
//!
//! The script runs again when anything under `shaders/` changes, and when
//! the output folder does: a compiled file taken out of it (to see a fault
//! go with a replacement) is put back by the next build. A build that
//! wrote into that folder is therefore followed by one more run of the
//! script, which writes nothing.
//!
//! The program carries the files it compiled: `shader_replace_embedded.rs`
//! in `OUT_DIR` lists each output of a source in `shaders/replace/` (the
//! `.dxil` of each `.hlsl`, each `.views` and `.interface`) by name with
//! `include_bytes!` of it, and `src/main.rs` gives that set to the layer
//! (`larp_gpu::shader_replace::set_embedded`). So the program needs no
//! folder beside it, and runs no other build's. A file left in the output
//! folder whose source is gone is not in the set. Without sources (a tree
//! without `shaders/replace`) the set is empty.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        // Common controls 6 (the launcher's task dialogs, `src/play.rs`), in the embedded manifest.
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
    let made = replacements();
    write_embedded(&made);
}

/// `shader_replace_embedded.rs` in `OUT_DIR`: `&[("<file name>", include_bytes!(<its path>) as &[u8]), ..]`
/// for each file `made`, by name (the order the layer digests them in); empty without sources.
/// Written only when it changes.
fn write_embedded(made: &[(String, PathBuf)]) {
    let dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let out = dir.join("shader_replace_embedded.rs");
    let mut text = String::from("&[\n");
    for (name, path) in made {
        let path = path.to_str().unwrap_or_else(|| panic!("{}: not a UTF-8 path", path.display()));
        text.push_str(&format!("    ({name:?}, include_bytes!({path:?}) as &[u8]),\n"));
    }
    text.push_str("]\n");
    if std::fs::read_to_string(&out).ok().as_deref() != Some(text.as_str()) {
        std::fs::write(&out, text).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    }
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

/// The target profile of a file named `<16 hex>.<stage>` (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The newest include under `dir`, by modification time.
fn newest_include(dir: &Path, newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            newest_include(&path, newest);
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("hlsli" | "h")) {
            *newest = (*newest).max(modified(&path));
        }
    }
}

fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    "dxc".into()
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays.
fn compile(dxc: &Path, from: &Path, to: &Path, profile: &str, defines: &[&str]) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let run = Command::new(dxc)
        .args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"])
        .args(defines)
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

/// The defines every replacement is compiled with: `LARP_RT_COUNTS` with
/// the `diagnostics` feature or `LARP_RT_COUNTS=1` (the module's comment).
fn defines() -> Vec<&'static str> {
    let asked = std::env::var("LARP_RT_COUNTS").is_ok_and(|v| !matches!(v.trim(), "" | "0"));
    if asked || std::env::var_os("CARGO_FEATURE_DIAGNOSTICS").is_some() { vec!["-DLARP_RT_COUNTS"] } else { Vec::new() }
}

/// Compiles the replacements (the module's comment). The files made from
/// the sources, by name, and where each is: what the program carries.
fn replacements() -> Vec<(String, PathBuf)> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    let out = repo.join("target").join("shader-replace");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=LARP_RT_COUNTS");
    let Ok(entries) = std::fs::read_dir(&sources) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let mut include = None;
    newest_include(&shaders, &mut include);
    // Compiled with other defines than the outputs there: every one again
    // (the stamp beside the folder: the layer reads every file in it).
    let defines = defines();
    let stamp = out.with_extension("defines");
    let stamped = defines.join(" ");
    let same_defines = std::fs::read_to_string(&stamp).is_ok_and(|s| s == stamped);
    let mut compiler: Option<PathBuf> = None;
    let mut failed: Vec<String> = Vec::new();
    let mut made: Vec<(String, PathBuf)> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from
                && let Err(e) = std::fs::copy(path, &to)
            {
                failed.push(format!("{}: {e}", to.display()));
            }
            made.push((format!("{name}.{kind}"), to));
            continue;
        }
        let to = out.join(format!("{name}.dxil"));
        made.push((format!("{name}.dxil"), to.clone()));
        if same_defines && modified(&to).is_some_and(|built| Some(built) >= from && Some(built) >= include) {
            continue;
        }
        if let Err(e) = compile(compiler.get_or_insert_with(dxc), path, &to, profile, &defines) {
            failed.push(e);
        }
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
    if !same_defines {
        std::fs::write(&stamp, &stamped).unwrap_or_else(|e| panic!("{}: {e}", stamp.display()));
    }
    made.sort();
    made
}
