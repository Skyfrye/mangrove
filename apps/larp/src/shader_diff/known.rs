//! Known-answer mode: small HLSL kernels of our own, each built two ways and run on WARP.
//!
//! (a) the console compiler (`LARP_CONSOLE_DXC`, a local tool; never in the repo), then the
//! translator, then WARP; (b) the Windows SDK compiler (`DXC`), then WARP. The same source must
//! give the same bytes. Kernels named `wave_*` need the console's 64-lane waves: they are
//! checked against values computed here with 64-lane semantics instead of against (b).
//!
//! The kernels bind `t0` (input, root parameter 0) and `u0` (output, root parameter 1); see
//! `shaders/diff-kernels/README.md`.

use std::path::{Path, PathBuf};
use std::process::Command;

use larp_shader::emit::{HostShader, MEMORY_PAGES, SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::compare::compare;
use super::warp::{self, Warp};
use super::world::{self, Outputs};
use super::{apply_settings, dxtext};

const GROUPS: u32 = 8;
const BYTES: usize = 1 << 20;

#[derive(clap::Args)]
pub struct KnownArgs {
    /// The kernel folder (default: shaders/diff-kernels of the working directory).
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Only kernels whose name contains this.
    pub filter: Option<String>,
    /// Allowed ULP distance for floats (0 = bit for bit).
    #[arg(long, default_value_t = 0)]
    pub ulp: u64,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Run on the real graphics card instead of WARP. Only kernels that check themselves
    /// (`// expect-zero`) and are straight-line code are accepted; each build (console
    /// translation at this process's `LARP_SHADER_F16_NARROW`, and the PC build) is checked
    /// against the kernel's known answer, not against the other.
    #[arg(long)]
    pub card: bool,
    /// Seconds a kernel may take on WARP.
    #[arg(long, default_value_t = 60)]
    pub timeout: u64,
}

fn flags_of(src: &str) -> Vec<String> {
    src.lines().next().and_then(|l| l.strip_prefix("// flags:")).map(|f| f.split_whitespace().map(str::to_owned).collect()).unwrap_or_default()
}

fn compile(exe: &Path, hlsl: &Path, flags: &[String], extra: &[&str], out: &Path) -> Result<Vec<u8>, String> {
    let r = Command::new(exe)
        .args(["-nologo", "-T", "cs_6_6", "-E", "main"])
        .args(flags)
        .args(extra)
        .arg(hlsl)
        .arg("-Fo")
        .arg(out)
        .output()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    if !r.status.success() {
        let text = String::from_utf8_lossy(&r.stdout).to_string() + &String::from_utf8_lossy(&r.stderr);
        return Err(format!("compile failed: {}", text.lines().filter(|l| !l.trim().is_empty()).take(3).collect::<Vec<_>>().join(" | ")));
    }
    std::fs::read(out).map_err(|e| e.to_string())
}

/// Dispatches one pipeline over the kernel's two buffers. `host` is the translation's interface
/// (extra root views and the user-data block), `None` for a PC-compiled kernel.
fn dispatch(
    warp: &Warp,
    root: &ID3D12RootSignature,
    pso: &ID3D12PipelineState,
    host: Option<&HostShader>,
    input: &[u8],
    seconds: u64,
) -> Result<Vec<u8>, String> {
    let d = warp.device();
    let e = |x: windows::core::Error| warp::dev_err(x);
    // SAFETY: plain D3D12 calls on resources this function keeps alive until the wait ends.
    unsafe {
        let inb = warp::buffer(d, BYTES as u64, D3D12_HEAP_TYPE_UPLOAD)?;
        warp::fill(&inb, input)?;
        let out = warp::buffer(d, BYTES as u64, D3D12_HEAP_TYPE_DEFAULT)?;
        let zero_up = warp::buffer(d, BYTES as u64, D3D12_HEAP_TYPE_UPLOAD)?;
        warp::fill(&zero_up, &vec![0u8; BYTES])?;
        let faults = warp::buffer(d, 1 << 16, D3D12_HEAP_TYPE_DEFAULT)?;
        let readback = warp::buffer(d, BYTES as u64, D3D12_HEAP_TYPE_READBACK)?;
        let lists = warp::buffer(d, 1 << 16, D3D12_HEAP_TYPE_UPLOAD)?;
        warp::fill(&lists, &vec![0u8; 1 << 16])?;
        let memdir = warp::buffer(d, u64::from(MEMORY_PAGES) * 8, D3D12_HEAP_TYPE_UPLOAD)?;
        warp::fill(&memdir, &[0u8; 16])?;
        let alloc: ID3D12CommandAllocator = d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(e)?;
        let list: ID3D12GraphicsCommandList = d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, pso).map_err(e)?;
        list.CopyBufferRegion(&out, 0, &zero_up, 0, BYTES as u64);
        list.CopyBufferRegion(&faults, 0, &zero_up, 0, 1 << 16);
        warp::transition(&list, &out, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        warp::transition(&list, &faults, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        list.SetComputeRootSignature(root);
        match host {
            None => {
                list.SetComputeRootShaderResourceView(0, warp::gpu_va(&inb));
                list.SetComputeRootUnorderedAccessView(1, warp::gpu_va(&out));
            }
            Some(h) => {
                let n = h.user_data_dwords().max(1);
                list.SetComputeRoot32BitConstants(0, n, vec![0u32; n as usize].as_ptr().cast(), 0);
                let mut views: Vec<(u8, u8)> = h.root_cbvs.iter().map(|&r| (r, 0)).chain(h.root_srvs.iter().map(|&r| (r, 1))).chain(h.root_uavs.iter().map(|&r| (r, 2))).collect();
                views.sort_unstable();
                views.dedup();
                for (k, &(slot, kind)) in views.iter().enumerate() {
                    let idx = 1 + k as u32;
                    let va = |r: &ID3D12Resource| warp::gpu_va(r);
                    match kind {
                        0 => return Err("a kernel with a root constant buffer".into()),
                        1 => {
                            let r = match slot {
                                s if s == SLOT_TABLES || s == SLOT_STRIDES || s == SLOT_SHIFTS => &lists,
                                s if s == SLOT_MEMORY => &memdir,
                                0 => &inb,
                                s => return Err(format!("unexpected root srv {s}")),
                            };
                            list.SetComputeRootShaderResourceView(idx, va(r));
                        }
                        _ => {
                            let r = match slot {
                                s if s == SLOT_FAULTS => &faults,
                                1 => &out,
                                s => return Err(format!("unexpected root uav {s}")),
                            };
                            list.SetComputeRootUnorderedAccessView(idx, va(r));
                        }
                    }
                }
            }
        }
        list.Dispatch(GROUPS, 1, 1);
        warp::transition(&list, &out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
        list.CopyBufferRegion(&readback, 0, &out, 0, BYTES as u64);
        list.Close().map_err(e)?;
        warp::execute(warp, &list, seconds)?;
        warp::read(&readback, BYTES)
    }
}

/// The card runs only straight-line code (no branches: no phi, no labels past the entry).
fn require_straight(card: bool, dxil: &[u8]) -> Result<(), String> {
    if !card {
        return Ok(());
    }
    let text = dxtext::disassemble(dxil)?;
    if text.contains(" phi ") || text.lines().any(|l| l.trim_start().starts_with("br ")) {
        return Err("not straight-line code: not run on the card".into());
    }
    Ok(())
}

fn run_console(warp: &Warp, container: &[u8], input: &[u8], seconds: u64, card: bool) -> Result<Vec<u8>, String> {
    let h = std::panic::catch_unwind(|| larp_shader::emit::translate(container)).map_err(|_| "the translator panicked".to_owned())?.map_err(|e| format!("translate: {e}"))?;
    require_straight(card, &h.dxil)?;
    let mut h2 = h.clone();
    // WARP refuses a pinned wave size; its waves are 4 lanes
    if let Some(patched) = dxtext::without_wave_size(&h.dxil) {
        h2.dxil = patched;
    }
    let (root, pso) = warp.host.compute_pipeline(&h2).map_err(|e| format!("WARP refused the pipeline: {e}"))?;
    dispatch(warp, &root, &pso, Some(&h), input, seconds)
}

fn run_pc(warp: &Warp, dxil: &[u8], rs: &[u8], input: &[u8], seconds: u64, card: bool) -> Result<Vec<u8>, String> {
    require_straight(card, dxil)?;
    let d = warp.device();
    // SAFETY: the blobs are live for the calls; the root signature is borrowed by the description.
    unsafe {
        let root: ID3D12RootSignature = d.CreateRootSignature(0, rs).map_err(warp::dev_err)?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = d.CreateComputePipelineState(&desc).map_err(|e| format!("WARP refused the PC pipeline: {}", warp::dev_err(e)))?;
        dispatch(warp, &root, &pso, None, input, seconds)
    }
}

/// What `wave_ops.hlsl` computes with 64-lane waves (one wave per group of 64 threads).
fn wave_expected() -> Vec<u8> {
    let mut out = vec![0u8; BYTES];
    let mut put = |at: usize, v: u32| out[at..at + 4].copy_from_slice(&v.to_le_bytes());
    for g in 0..GROUPS as usize {
        let v: Vec<u32> = (0..64).map(|l| ((g * 64 + l) as u32).wrapping_mul(5).wrapping_add(1)).collect();
        let sum = v.iter().fold(0u32, |a, &b| a.wrapping_add(b));
        let max = v.iter().map(|x| x ^ 0x15).max().unwrap();
        let mut prefix = 0u32;
        for l in 0..64usize {
            let id = g * 64 + l;
            put(id * 20, sum);
            put(id * 20 + 4, v[(id * 3) & 63]);
            put(id * 20 + 8, prefix);
            put(id * 20 + 12, 16);
            put(id * 20 + 16, max);
            prefix = prefix.wrapping_add(v[l]);
        }
    }
    out
}

pub fn command(a: KnownArgs) -> anyhow::Result<()> {
    apply_settings();
    let console = std::env::var_os("LARP_CONSOLE_DXC").map(PathBuf::from).filter(|p| p.is_file());
    let Some(console) = console else {
        anyhow::bail!("set LARP_CONSOLE_DXC to the console shader compiler (a local tool, not in the repo)");
    };
    let dir = a.dir.clone().unwrap_or_else(|| PathBuf::from("shaders/diff-kernels"));
    let mut kernels: Vec<PathBuf> = std::fs::read_dir(&dir)?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "hlsl")).collect();
    kernels.sort();
    let tmp = std::env::temp_dir().join(format!("shader-diff-known-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let open = |card: bool| if card { Warp::new_card() } else { Warp::new() };
    let probe = open(a.card).map_err(anyhow::Error::msg)?;
    let wide = probe.caps.wave_max >= 64;
    drop(probe);
    let input = world::data_bytes(a.seed, BYTES, false);
    let pc = dxtext::dxc();
    let (mut same, mut differ, mut blocked, mut total) = (0, 0, 0, 0);
    for k in kernels {
        let name = k.file_stem().unwrap().to_string_lossy().into_owned();
        if a.filter.as_ref().is_some_and(|f| !name.contains(f)) {
            continue;
        }
        total += 1;
        let src = std::fs::read_to_string(&k)?;
        let flags = flags_of(&src);
        let wave = name.starts_with("wave_");
        if a.card && (wave || !src.lines().any(|l| l.trim() == "// expect-zero")) {
            println!("{name:<18} skipped  (the card runs only kernels that check themselves; no wave kernels)");
            continue;
        }
        let result = (|| -> Result<String, (bool, String)> {
            let con = compile(&console, &k, &flags, &[], &tmp.join(format!("{name}.cso"))).map_err(|e| (true, format!("console compile: {e}")))?;
            let w1 = open(a.card).map_err(|e| (true, e))?;
            if wave {
                if !wide {
                    // translate anyway, so a translator failure still shows
                    larp_shader::emit::translate(&con).map_err(|e| (true, format!("translate: {e}")))?;
                    return Err((true, "needs 64-lane waves; WARP runs waves of 4 (expected values are in known.rs)".into()));
                }
                let got = run_console(&w1, &con, &input, a.timeout, a.card).map_err(|e| (true, e))?;
                let want = wave_expected();
                let c = compare(&Outputs { parts: vec![("out".into(), got)] }, &Outputs { parts: vec![("out".into(), want)] }, 0);
                return if c.exact() { Ok("matches 64-lane expected values".into()) } else { Err((false, format!("{c}"))) };
            }
            let dxil = compile(&pc, &k, &flags, &["-HV", "2021", "-Qstrip_reflect"], &tmp.join(format!("{name}.dxil"))).map_err(|e| (true, format!("PC compile: {e}")))?;
            let rs = compile(&pc, &k, &flags, &["-HV", "2021", "-extractrootsignature"], &tmp.join(format!("{name}.rs"))).map_err(|e| (true, format!("PC root signature: {e}")))?;
            let a_out = run_console(&w1, &con, &input, a.timeout, a.card).map_err(|e| (true, format!("console build: {e}")))?;
            let w2 = open(a.card).map_err(|e| (true, e))?;
            let b_out = run_pc(&w2, &dxil, &rs, &input, a.timeout, a.card).map_err(|e| (true, format!("PC build: {e}")))?;
            // a kernel that checks itself (`// expect-zero`): every output dword must be 0 in both builds
            if src.lines().any(|l| l.trim() == "// expect-zero") {
                let bad = |v: &[u8]| v.chunks_exact(4).filter(|c| c != &[0u8; 4]).count();
                let first = |v: &[u8]| v.chunks_exact(4).position(|c| c != [0u8; 4]);
                let (ba, bb) = (bad(&a_out), bad(&b_out));
                if ba > 0 || bb > 0 {
                    // which (output slot mod the kernel's per-thread stride of 6, value) pairs fail
                    let hist = |v: &[u8]| {
                        let mut h: std::collections::BTreeMap<(usize, u32), usize> = std::collections::BTreeMap::new();
                        for (i, c) in v.chunks_exact(4).enumerate() {
                            let x = u32::from_le_bytes(c.try_into().unwrap());
                            if x != 0 {
                                *h.entry((i % 6, x)).or_default() += 1;
                            }
                        }
                        // (decoded as `f16_check` writes it)
                        h.iter()
                            .map(|((k, x), n)| format!("slot{k}/flag{}/class{}/diff{}:{n}", x & 15, (x >> 4) & 15, (*x >> 8) as i32 - 128))
                            .collect::<Vec<_>>()
                            .join(" ")
                    };
                    return Err((false, format!("kernel's own check fails: {ba} nonzero dwords in the console build (first {:?}; {}), {bb} in the PC build (first {:?}; {}); flag bit 0 = f32tof16, bit 1 = cast", first(&a_out), hist(&a_out), first(&b_out), hist(&b_out))));
                }
            }
            let c = compare(&Outputs { parts: vec![("out".into(), a_out)] }, &Outputs { parts: vec![("out".into(), b_out)] }, a.ulp);
            if c.exact() || c.tolerated() { Ok(format!("{} dwords{}", c.dwords, if c.exact() { "" } else { " (within tolerance)" })) } else { Err((false, format!("{c}"))) }
        })();
        match result {
            Ok(t) => {
                same += 1;
                println!("{name:<18} same     {t}");
            }
            Err((true, why)) => {
                blocked += 1;
                println!("{name:<18} blocked  {why}");
            }
            Err((false, why)) => {
                differ += 1;
                println!("{name:<18} DIFFER   {why}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    println!("--- {total} kernels: {same} same, {differ} differ, {blocked} blocked");
    Ok(())
}
