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
//! The sun shadow programs (the sources that include `sun_leaf_alpha.hlsli`,
//! ported from zeldapkmn/larp) are compiled a second time with
//! `-DLARP_SUN_LEAF_ALPHA` into `leaf/` of the output folder, under the same
//! names: the leaf variants, which the layer puts in their places only with
//! `LARP_SUN_LEAF_ALPHA=1` in a run's environment. The first compile has no
//! such define, so its output is the one a tree without the port makes. The
//! program carries the variants too (`shader_replace_leaf_embedded.rs`).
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
//!
//! Variants ([`VARIANTS`]): a source named there is compiled once more per
//! row, with the row's defines, into `<16 hex>.<stage>.dxil.<tag>`, and
//! carried beside the plain output. The layer takes one in place of the
//! plain file only when its switch asks (`larp_gpu::shader_replace`,
//! "Variants"); otherwise it leaves them out as if they were not there.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // The build's stamp as text in the program (`builds.rs`, `STAMP_MARK`), which the launcher reads
    // from a program's bytes without starting it.
    println!("cargo:rerun-if-env-changed=MANGROVE_BUILD");
    println!("cargo:rerun-if-env-changed=MANGROVE_COMMIT");
    let stamp = |k: &str| std::env::var(k).unwrap_or_default().trim().to_owned();
    println!("cargo:rustc-env=MANGROVE_STAMP_MARK=<<MANGROVE-STAMP build={} commit={}>>", stamp("MANGROVE_BUILD"), stamp("MANGROVE_COMMIT"));
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        // Common controls 6 (the launcher's task dialogs, `src/play.rs`), in the embedded manifest.
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        resources();
    }
    let (made, leaf) = replacements();
    write_embedded(&made, "shader_replace_embedded.rs");
    write_embedded(&leaf, "shader_replace_leaf_embedded.rs");
}

// ---------------------------------------------------------------------------------------------
// The exe's resources: its icon (`mangrove.ico`, made from the launcher's own mark by
// `larp mark-icon`) and its version information. No resource crate is in the lock file, so the
// compiled resource file (`.res`) is written here and handed to the linker, which takes it as an
// input like an object file.
// ---------------------------------------------------------------------------------------------

/// The resource id of the icon group the window classes load (`ui/window.rs`).
const ICON_GROUP_ID: u16 = 1;

/// One entry of a `.res` file: type and name as numbers, language neutral.
fn res_entry(out: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes()); // header size
    for id in [kind, name] {
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes()); // data version
    out.extend_from_slice(&0x0030u16.to_le_bytes()); // MOVEABLE | PURE
    out.extend_from_slice(&0u16.to_le_bytes()); // language neutral
    out.extend_from_slice(&0u32.to_le_bytes()); // version
    out.extend_from_slice(&0u32.to_le_bytes()); // characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect()
}

/// A block of a version resource: length, value length, type, key, then the value and children.
fn ver_block(key: &str, value_len: u16, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend_from_slice(&utf16z(key));
    while b.len() % 4 != 0 {
        b.push(0);
    }
    b.extend_from_slice(value);
    for c in children {
        while b.len() % 4 != 0 {
            b.push(0);
        }
        b.extend_from_slice(c);
    }
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b[2..4].copy_from_slice(&value_len.to_le_bytes());
    b[4..6].copy_from_slice(&(text as u16).to_le_bytes());
    b
}

fn version_info() -> Vec<u8> {
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let nums: Vec<u32> = version.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect();
    let n = |i: usize| nums.get(i).copied().unwrap_or(0);
    let (ms, ls) = ((n(0) << 16) | n(1), (n(2) << 16) | n(3));
    let mut fixed = Vec::new();
    for v in [0xFEEF04BDu32, 0x0001_0000, ms, ls, ms, ls, 0x3F, 0, 0x0004_0004, 1, 0, 0, 0] {
        fixed.extend_from_slice(&v.to_le_bytes());
    }
    let build = std::env::var("MANGROVE_BUILD").unwrap_or_default();
    let product = if build.trim().is_empty() { version.clone() } else { format!("build {}", build.trim()) };
    let strings = [
        ("FileDescription", "Mangrove".to_owned()),
        ("FileVersion", version.clone()),
        ("InternalName", "mangrove".to_owned()),
        ("ProductName", "Mangrove".to_owned()),
        ("ProductVersion", product),
    ];
    let items: Vec<Vec<u8>> = strings
        .iter()
        .map(|(k, v)| {
            let value = utf16z(v);
            ver_block(k, (value.len() / 2) as u16, true, &value, &[])
        })
        .collect();
    let table = ver_block("040904B0", 0, true, &[], &items);
    let string_info = ver_block("StringFileInfo", 0, true, &[], &[table]);
    let translation = ver_block("Translation", 4, false, &0x04B0_0409u32.to_le_bytes(), &[]);
    let var_info = ver_block("VarFileInfo", 0, true, &[], &[translation]);
    ver_block("VS_VERSION_INFO", fixed.len() as u16, false, &fixed, &[string_info, var_info])
}

/// Writes `mangrove.res` (the icon, from `mangrove.ico` when it is there, and the version information)
/// into `OUT_DIR` and gives it to the linker.
fn resources() {
    let ico_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("mangrove.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    let mut res = Vec::new();
    // the empty first entry every resource file starts with
    res.extend_from_slice(&[0, 0, 0, 0, 0x20, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0]);
    res.extend_from_slice(&[0u8; 16]);
    if let Ok(ico) = std::fs::read(&ico_path) {
        let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
        let mut group = vec![0, 0, 1, 0];
        group.extend_from_slice(&(count as u16).to_le_bytes());
        for i in 0..count {
            let e = &ico[6 + 16 * i..6 + 16 * (i + 1)];
            let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
            let offset = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
            let id = i as u16 + 1;
            res_entry(&mut res, 3, id, &ico[offset..offset + size]); // RT_ICON
            group.extend_from_slice(&e[..8]); // width, height, colours, reserved, planes, bit count
            group.extend_from_slice(&(size as u32).to_le_bytes());
            group.extend_from_slice(&id.to_le_bytes());
        }
        res_entry(&mut res, 14, ICON_GROUP_ID, &group); // RT_GROUP_ICON
    }
    res_entry(&mut res, 16, 1, &version_info()); // RT_VERSION
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).join("mangrove.res");
    if std::fs::read(&out).ok().as_deref() != Some(res.as_slice()) {
        std::fs::write(&out, &res).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    }
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// `file` (`shader_replace_embedded.rs`, and the leaf variants' `shader_replace_leaf_embedded.rs`) in
/// `OUT_DIR`: `&[("<file name>", include_bytes!(<its path>) as &[u8]), ..]`
/// for each file `made`, by name (the order the layer digests them in); empty without sources.
/// Written only when it changes.
fn write_embedded(made: &[(String, PathBuf)], file: &str) {
    let dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let out = dir.join(file);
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

/// The sources compiled a second time: (`<16 hex>.<stage>`, the output's tag, the defines added).
/// The lamp shadow atlas' two filters (`LARP_LAMP_MEAN`, `LARP_LAMP_TILE`: each file's head).
const VARIANTS: [(&str, &str, &[&str]); 4] = [
    ("b1eb5db361c10621.compute", "lamp-mean", &["-DLARP_LAMP_MEAN"]),
    ("c07823591d4c66c0.compute", "lamp-mean", &["-DLARP_LAMP_MEAN"]),
    ("c07823591d4c66c0.compute", "lamp-tile", &["-DLARP_LAMP_TILE"]),
    ("c07823591d4c66c0.compute", "lamp-mean-tile", &["-DLARP_LAMP_MEAN", "-DLARP_LAMP_TILE"]),
];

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

/// The define of the leaf variants, and the include whose users have one (the module's comment).
const LEAF_DEFINE: &str = "-DLARP_SUN_LEAF_ALPHA";
const LEAF_INCLUDE: &str = "#include \"sun_leaf_alpha.hlsli\"";

/// Compiles the replacements (the module's comment). The files made from
/// the sources, by name, and where each is: what the program carries; and
/// the same of the leaf variants.
fn replacements() -> (Vec<(String, PathBuf)>, Vec<(String, PathBuf)>) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    let out = repo.join("target").join("shader-replace");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=LARP_RT_COUNTS");
    let Ok(entries) = std::fs::read_dir(&sources) else {
        return (Vec::new(), Vec::new());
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
    let mut leaf: Vec<(String, PathBuf)> = Vec::new();
    let leaf_out = out.join("leaf");
    let mut leaf_defines = defines.clone();
    leaf_defines.push(LEAF_DEFINE);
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
        for (_, tag, more) in VARIANTS.iter().filter(|v| v.0 == name) {
            let to = out.join(format!("{name}.dxil.{tag}"));
            made.push((format!("{name}.dxil.{tag}"), to.clone()));
            if same_defines && modified(&to).is_some_and(|built| Some(built) >= from && Some(built) >= include) {
                continue;
            }
            let with: Vec<&str> = defines.iter().chain(more.iter()).copied().collect();
            if let Err(e) = compile(compiler.get_or_insert_with(dxc), path, &to, profile, &with) {
                failed.push(e);
            }
        }
        let to = out.join(format!("{name}.dxil"));
        made.push((format!("{name}.dxil"), to.clone()));
        let fresh = |to: &Path| {
            same_defines && modified(to).is_some_and(|built| Some(built) >= from && Some(built) >= include)
        };
        if !fresh(&to)
            && let Err(e) = compile(compiler.get_or_insert_with(dxc), path, &to, profile, &defines)
        {
            failed.push(e);
        }
        // Its leaf variant, when it has one: the same source with the define.
        if std::fs::read_to_string(path).is_ok_and(|text| text.contains(LEAF_INCLUDE)) {
            let to = leaf_out.join(format!("{name}.dxil"));
            leaf.push((format!("{name}.dxil"), to.clone()));
            if !fresh(&to) {
                std::fs::create_dir_all(&leaf_out).unwrap_or_else(|e| panic!("{}: {e}", leaf_out.display()));
                if let Err(e) = compile(compiler.get_or_insert_with(dxc), path, &to, profile, &leaf_defines) {
                    failed.push(e);
                }
            }
        }
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
    if !same_defines {
        std::fs::write(&stamp, &stamped).unwrap_or_else(|e| panic!("{}: {e}", stamp.display()));
    }
    made.sort();
    leaf.sort();
    (made, leaf)
}
