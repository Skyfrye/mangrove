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

/// The sources with no plain form: only their variants are made (a program the layer replaces only when its
/// switch asks; without it the translation runs). Hand-written replacements (`LARP_REPLACE_EXTRA`,
/// `LARP_REPLACE_VODKA`).
const VARIANT_ONLY: &[&str] = &[
    "2d0cace65bc05bb2.pixel",
    "43e24028d4a1faef.pixel",
    "456f02b52910aabc.pixel",
    "0aa7934094794dbf.compute",
    "6697dff15287e544.compute",
    "6f225b641c5b0708.compute",
    "43fc2af1f70920f1.pixel",
    "64ea0f3428db6a24.pixel",
    "6539386abadf88c7.pixel",
    "5bd95fdec765c0d6.mesh",
    "f841ad74ec6e7367.mesh",
    "1d7b30217b395cd8.vertex",
    "23f70fe3863757dc.vertex",
    "25ebc92075b62822.vertex",
    "72c739b61097456d.vertex",
    "e732a8b4bea4c0dd.vertex",
    // Our bound forms (LARP_REPLACE_BOUND_MORE): no plain replacement, the translation runs without the switch.
    "8bbcbda6008eaa37.compute",
    "776d835da5ffa646.compute",
    "577248728544d74b.compute",
    "be6ce5d849d51127.compute",
    // Bound4 batch 1 (LARP_REPLACE_BOUND4): no plain replacement, the translation runs without the switch.
    "2f03a2df10503cef.compute",
    "bad01f53f53248e5.compute",
    "731a39171b568298.compute",
    "fd46520032208bed.compute",
    "117143a278e9a631.compute",
    "71883e40620a567a.compute",
    "9938c251a313fe28.compute",
    "cabb87599722e59a.compute",
    "cb6adcc6da2613ff.compute",
    "5cf00dc39042edaf.compute",
    "ddff4833d895caf0.compute",
    "0c028454b58543f0.compute",
    "68029c67dca01425.compute",
    "8dd8d739047fe557.compute",
    "f1eff11f31566a6e.compute",
    "2dc602192abf6288.compute",
    "cf7a9d328289d2a8.compute",
    "ceb5eb68cd99cb07.compute",
    "11276d0c8bbe180a.compute",
    "4a1a6cda9de2974b.compute",
    "93cbd0fbe56c13e3.compute",
    "565cc0b38920b229.compute",
    "2da4beb386509b77.compute",
    "11bbed94ee7a3243.compute",
    "0e90505eff274aa4.compute",
    "4e65e4280be47b4b.compute",
    "3cf39f4495b908d0.compute",
    "7168dd781ca7efb9.compute",
    "5c6224a6bc3a4066.compute",
    "84cab312955c0693.compute",
    "f8425d3c03df62a0.compute",
    "66d8f8f6a74feddb.compute",
    "e6d8226a6870f577.compute",
    "c7feccae4e01e454.compute",
    "f1bebc473f4923fc.compute",
    "f64bac83df2ea939.compute",
    "51e19585b4753814.compute",
    "3d002bca51069e01.compute",
    "04be1ad677ff1627.compute",
    "17e736204a05a105.compute",
    "754e38ca2378a43e.compute",
    "63381c3250b287fa.compute",
    "d3e5b737ea7cc150.compute",
    "cad2edef5ecea3ba.compute",
    "b233a46eb9e0afed.compute",
    "03e3e26783a5799b.compute",
    "f753697c1c03772b.compute",
    "5d113aa6830760b6.compute",
    "a929109552ce1e84.compute",
    "cfd83392ec9ae408.compute",
    "2666062bd7f4c95d.compute",
    "5741294cf872ffb9.compute",
    // Bound4 batch 2 (LARP_REPLACE_BOUND4_CARD): no plain replacement, the translation runs without the switch.
    "982f3cccd5c04294.compute",
    "c89f7bd38af4f529.compute",
    "488b12f581b37bfc.compute",
    "922e1d0ee1e19a85.compute",
    "9a33a94e28209a2f.compute",
    "804b342cb4b9d1e9.compute",
    "0a5ecfee6b79e13b.compute",
    "ffdb43445541c981.compute",
    "2809db6c31de483d.compute",
    "9d1d228b02e56a96.compute",
    "00167d58cc5a78d7.compute",
    "ef05293f6107fc99.compute",
];

/// The sources compiled a second time: (`<16 hex>.<stage>`, the output's tag, the defines added).
/// The lamp shadow atlas' two filters (`LARP_LAMP_MEAN`, `LARP_LAMP_TILE`: each file's head).
const VARIANTS: &[(&str, &str, &[&str])] = &[
    // The submerged volume's columns, each written by the group that owns it (LARP_SUBMERGED_COLUMNS;
    // larp-more-better #90 via recompdev/tequila 57a9b9c, GPL-3.0-or-later).
    ("926c46bab3b86bd6.compute", "submerged-columns", &["-DLARP_SUBMERGED_COLUMNS"]),
    ("b1eb5db361c10621.compute", "lamp-mean", &["-DLARP_LAMP_MEAN"]),
    ("c07823591d4c66c0.compute", "lamp-mean", &["-DLARP_LAMP_MEAN"]),
    ("c07823591d4c66c0.compute", "lamp-tile", &["-DLARP_LAMP_TILE"]),
    ("c07823591d4c66c0.compute", "lamp-mean-tile", &["-DLARP_LAMP_MEAN", "-DLARP_LAMP_TILE"]),
    // The GI probe gathers' candidate walks stopped after 4096 (LARP_RT_WALK_CAP; ka1qux/clancy-larp 8dbcd461,
    // its twin and the four other walks by the same rule).
    ("3592426e3e9142d8.compute", "rt-walk-cap", &["-DLARP_RT_WALK_CAP"]),
    ("36f04a4ed0ad1d9b.compute", "rt-walk-cap", &["-DLARP_RT_WALK_CAP"]),
    ("3d121c93c7f9a057.compute", "rt-walk-cap", &["-DLARP_RT_WALK_CAP"]),
    ("a74a0746279f960d.compute", "rt-walk-cap", &["-DLARP_RT_WALK_CAP"]),
    ("aeb93e0888250bd3.compute", "rt-walk-cap", &["-DLARP_RT_WALK_CAP"]),
    ("b58eb3ca6ee46427.compute", "rt-walk-cap", &["-DLARP_RT_WALK_CAP"]),
    // The ray binning program's per-bin counts as one WaveMatch each (LARP_RAYBIN_MATCH; cixxwastaken/larp-rtx
    // b5e183f85c, after clancy-larp 4ff0c31a).
    ("6d7fe7745ab9c6d8.compute", "raybin-match", &["-DLARP_RAYBIN_MATCH"]),
    // The four shadow-ray programs that do not translate, without their ray queries, for software ray tracing
    // (`LARP_SOFT_RT`, shader_replace.rs NO_QUERY_TAG).
    ("002e93a6cc2aa355.compute", "no-query", &["-DLARP_NO_RAY_QUERY"]),
    ("0e64f14fae060d04.compute", "no-query", &["-DLARP_NO_RAY_QUERY"]),
    ("96ccb14ef981fd85.compute", "no-query", &["-DLARP_NO_RAY_QUERY"]),
    ("dbdbf36298727135.compute", "no-query", &["-DLARP_NO_RAY_QUERY"]),
    // Three hand-written pixel replacements (LARP_REPLACE_EXTRA, or each one's own switch; kaix777/kaixabank 5319211ef3).
    ("2d0cace65bc05bb2.pixel", "hair-vbuffer", &["-DLARP_REPLACE_HAIR_VBUFFER"]),
    ("43e24028d4a1faef.pixel", "deferred-textured", &["-DLARP_REPLACE_DEFERRED_TEXTURED"]),
    ("456f02b52910aabc.pixel", "dof-composite", &["-DLARP_REPLACE_DOF_COMPOSITE"]),
    // Hand-written shader replacements ported from skuza-oss/vodka v0.8.1 (da4549a), GPL-3.0
    // (LARP_REPLACE_VODKA, or each one's own LARP_REPLACE_* switch).
    ("0aa7934094794dbf.compute", "formula-op", &["-DLARP_REPLACE_FORMULA_OP"]),
    ("6697dff15287e544.compute", "vol-froxel-16", &["-DLARP_REPLACE_VOL_FROXEL_16"]),
    ("6f225b641c5b0708.compute", "water-trans-tiled", &["-DLARP_REPLACE_WATER_TRANS_TILED"]),
    ("43fc2af1f70920f1.pixel", "deferred-stdnc", &["-DLARP_REPLACE_DEFERRED_STDNC"]),
    ("64ea0f3428db6a24.pixel", "foliage-gbuffer", &["-DLARP_REPLACE_FOLIAGE_GBUFFER"]),
    ("6539386abadf88c7.pixel", "foliage-skin-gbuffer", &["-DLARP_REPLACE_FOLIAGE_SKIN_GBUFFER"]),
    ("5bd95fdec765c0d6.mesh", "ped-mesh-decal", &["-DLARP_REPLACE_PED_MESH_DECAL"]),
    ("f841ad74ec6e7367.mesh", "ped-mesh-tangent", &["-DLARP_REPLACE_PED_MESH_TANGENT"]),
    ("1d7b30217b395cd8.vertex", "tiled-light-1d7b", &["-DLARP_REPLACE_TILED_LIGHT_1D7B"]),
    ("23f70fe3863757dc.vertex", "tiled-light-23f7", &["-DLARP_REPLACE_TILED_LIGHT_23F7"]),
    ("25ebc92075b62822.vertex", "tiled-light-25eb", &["-DLARP_REPLACE_TILED_LIGHT_25EB"]),
    ("72c739b61097456d.vertex", "tiled-light-72c7", &["-DLARP_REPLACE_TILED_LIGHT_72C7"]),
    ("e732a8b4bea4c0dd.vertex", "dof-tile-vs", &["-DLARP_REPLACE_DOF_TILE_VS"]),
    // skuza-oss/vodka v0.8.1's (da4549a, GPL-3.0) versions of four computes with their binding layouts: root
    // CBVs and SRVs, one-descriptor tables (LARP_REPLACE_BOUND; `shaders/replace/bound/`, shader_replace.rs
    // "Bound"). Each source includes vodka's under the define and is its plain self without it.
    ("f0c91b4d2578f5bf.compute", "bound", &["-DLARP_REPLACE_BOUND"]),
    ("2dc364df5d3278b8.compute", "bound", &["-DLARP_REPLACE_BOUND"]),
    ("940c2635dc1312f4.compute", "bound", &["-DLARP_REPLACE_BOUND"]),
    ("34fb51b8a0312e82.compute", "bound", &["-DLARP_REPLACE_BOUND"]),
    // Groups twice as high (LARP_HIGH_GROUPS; shader_replace.rs `HIGH_GROUPS_END`).
    ("34fb51b8a0312e82.compute", "bound.highgroups", &["-DLARP_REPLACE_BOUND", "-DLARP_HIGH_GROUPS"]),
    // Ours (LARP_REPLACE_BOUND_MORE; `shaders/replace/bound/`, shader_replace.rs `BOUND_MORE_LAYOUTS`): the
    // tester-profile translations of the next heaviest computes, decompiled and rebound by vodka's layout.
    ("8bbcbda6008eaa37.compute", "bound", &["-DLARP_REPLACE_BOUND_MORE"]),
    ("776d835da5ffa646.compute", "bound", &["-DLARP_REPLACE_BOUND_MORE"]),
    ("577248728544d74b.compute", "bound", &["-DLARP_REPLACE_BOUND_MORE"]),
    ("be6ce5d849d51127.compute", "bound", &["-DLARP_REPLACE_BOUND_MORE"]),
    // Bound4 batch 1 (LARP_REPLACE_BOUND4; `shaders/replace/bound/`, shader_replace.rs `BOUND4_LAYOUTS`).
    ("2f03a2df10503cef.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("bad01f53f53248e5.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("731a39171b568298.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("fd46520032208bed.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("117143a278e9a631.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("71883e40620a567a.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("9938c251a313fe28.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("cabb87599722e59a.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("cb6adcc6da2613ff.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("5cf00dc39042edaf.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("ddff4833d895caf0.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("0c028454b58543f0.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("68029c67dca01425.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("8dd8d739047fe557.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("f1eff11f31566a6e.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("2dc602192abf6288.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("cf7a9d328289d2a8.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("ceb5eb68cd99cb07.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("11276d0c8bbe180a.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("4a1a6cda9de2974b.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("93cbd0fbe56c13e3.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("565cc0b38920b229.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("2da4beb386509b77.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("11bbed94ee7a3243.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("0e90505eff274aa4.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("4e65e4280be47b4b.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("6697dff15287e544.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("3cf39f4495b908d0.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("7168dd781ca7efb9.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("5c6224a6bc3a4066.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("84cab312955c0693.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("f8425d3c03df62a0.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("66d8f8f6a74feddb.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("e6d8226a6870f577.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("c7feccae4e01e454.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("f1bebc473f4923fc.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("f64bac83df2ea939.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("51e19585b4753814.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("3d002bca51069e01.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("04be1ad677ff1627.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("17e736204a05a105.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("754e38ca2378a43e.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("63381c3250b287fa.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("d3e5b737ea7cc150.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("cad2edef5ecea3ba.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("b233a46eb9e0afed.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("03e3e26783a5799b.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("f753697c1c03772b.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("5d113aa6830760b6.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("a929109552ce1e84.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("cfd83392ec9ae408.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("2666062bd7f4c95d.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    ("5741294cf872ffb9.compute", "bound", &["-DLARP_REPLACE_BOUND4"]),
    // Bound4 batch 2 (LARP_REPLACE_BOUND4_CARD; `shaders/replace/bound/`, shader_replace.rs `BOUND4_CARD_LAYOUTS`).
    ("6f225b641c5b0708.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("982f3cccd5c04294.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("c89f7bd38af4f529.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("488b12f581b37bfc.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("922e1d0ee1e19a85.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("9a33a94e28209a2f.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("804b342cb4b9d1e9.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("0a5ecfee6b79e13b.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("ffdb43445541c981.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("2809db6c31de483d.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("9d1d228b02e56a96.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("00167d58cc5a78d7.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    ("ef05293f6107fc99.compute", "bound", &["-DLARP_REPLACE_BOUND4_CARD"]),
    // The sun passes that take the two surfaces of a level-of-detail fade as one (LARP_SUN_ONE_SURFACE; shader_replace.rs `one_surface`).
    ("191ecaed66eea3b1.compute", "onesurface", &["-DLARP_SUN_ONE_SURFACE"]),
    ("be6ce5d849d51127.compute", "bound.onesurface", &["-DLARP_REPLACE_BOUND_MORE", "-DLARP_SUN_ONE_SURFACE"]),
    ("922e1d0ee1e19a85.compute", "bound.onesurface", &["-DLARP_REPLACE_BOUND4_CARD", "-DLARP_SUN_ONE_SURFACE"]),
    ("804b342cb4b9d1e9.compute", "bound.onesurface", &["-DLARP_REPLACE_BOUND4_CARD", "-DLARP_SUN_ONE_SURFACE"]),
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
        if VARIANT_ONLY.contains(&name) {
            continue;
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
