//! `larp shader-diff`: proves that two translations of the same programs compute the same
//! results, without the game and without the real graphics card.
//!
//! Both translations run on the WARP software device with the same seeded random inputs
//! (buffers, constants and descriptors at every slot the program reads) and every output is
//! compared bit for bit (or within a ULP tolerance for floats). See `Op` for the commands.
//!
//! `mesh` compares the two forms of a mesh program instead (its mesh form and its vertex
//! form, `LARP_MESHVS`): see `mesh.rs`.

mod compare;
mod dxtext;
mod known;
mod mesh;
mod plan;
mod run;
mod warp;
mod world;

use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;

#[derive(Subcommand)]
pub enum Op {
    /// What the WARP device supports (shader model, wave sizes, 64-bit atomics...).
    Caps,
    /// Translates containers (by hash in the corpus folder, or by path) with the harness's
    /// settings and prints the DXIL listing (through `dxc -dumpbin`) and the interface.
    Dump {
        /// Hashes (16 hex digits) or container files.
        inputs: Vec<String>,
        #[arg(long)]
        no_listing: bool,
    },
    /// Makes the WARP pipeline of each compute program (and nothing else): what WARP refuses.
    Pipelines {
        hashes: Vec<String>,
        #[arg(long, default_value_t = 100)]
        n: usize,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// Translates the programs of a list with this process's switches into a folder of encoded
    /// translations (what `run` does by itself for `env:` and `exe:` specs).
    Pack {
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        list: PathBuf,
    },
    /// Compares two translations of the same programs on random inputs on WARP.
    Run(run::RunArgs),
    /// Known-answer kernels (`shaders/diff-kernels`): console compiler + translator vs the PC
    /// compiler, both on WARP. Needs `LARP_CONSOLE_DXC`.
    Known(known::KnownArgs),
    /// A mesh program's mesh form against its vertex form (`LARP_MESHVS`), both as compute
    /// probes on WARP: every primitive of several groups, bit for bit.
    Mesh(mesh::MeshArgs),
    /// (internal) the worker `run` starts.
    #[command(hide = true)]
    Work(run::WorkArgs),
    /// What the compute programs of the corpus need from a harness: kinds of resources behind
    /// their descriptor-heap reads, unsupported operations, wave sizes.
    Survey {
        /// Container hashes (else a sample of the corpus's compute programs).
        hashes: Vec<String>,
        #[arg(long, default_value_t = 200)]
        n: usize,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
}

/// Where the corpus's containers are: `LARP_CORPUS_DIR`.
pub fn corpus_dir() -> PathBuf {
    std::env::var_os("LARP_CORPUS_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// The heap the harness builds: slots 0..HEAP_SLOTS, the last one null, the end of the
/// title's slots and the layer's own regions just before it (as the layer's heap lays them out).
pub const HEAP_SLOTS: u32 = 1024;
/// The view-heap slot the programs' title-memory copies start at (a null view: no copy is mapped).
pub const MEMORY_BASE_SLOT: u32 = 960;

/// The translator's host settings for the harness: waves of at most 32 (as the card the
/// translations are made for), a small view heap. Both translations are made under the same.
pub fn apply_settings() {
    larp_shader::emit::set_host_max_wave(32);
    larp_shader::emit::set_host_nvidia(true);
    larp_shader::emit::set_view_heap_limit(HEAP_SLOTS - 1);
    larp_shader::emit::set_view_title_limit(HEAP_SLOTS - 4);
}

pub fn container_path(input: &str) -> PathBuf {
    let p = PathBuf::from(input);
    if p.is_file() { p } else { corpus_dir().join(format!("{input}.cdxil")) }
}

pub fn command(op: Op) -> Result<()> {
    match op {
        Op::Caps => {
            let w = warp::Warp::new().map_err(anyhow::Error::msg)?;
            print!("{}", w.caps);
            Ok(())
        }
        Op::Dump { inputs, no_listing } => {
            apply_settings();
            for input in inputs {
                let bytes = std::fs::read(container_path(&input))?;
                let h = larp_shader::emit::translate(&bytes).map_err(|e| anyhow::anyhow!("{input}: {e}"))?;
                println!("== {input}: {:?}, {} bytes of DXIL", h.stage, h.dxil.len());
                println!("user data: {:?}", h.user_data);
                println!("root cbv {:?} srv {:?} uav {:?} table_cbvs {:?} slot_views {:?}", h.root_cbvs, h.root_srvs, h.root_uavs, h.table_cbvs, h.slot_views);
                // (the bindings promoted out of its tables, `LARP_PROMOTE_BINDINGS`: register, root
                // parameter, entry; what a bound form's `.tsrvs`/`.tuavs` name for the same reads)
                println!("promoted views {:?} uavs {:?} samplers {:?} raw {}", h.promoted.views, h.promoted.uavs, h.promoted.samplers, h.promoted.raw_views);
                if !no_listing {
                    println!("{}", dxtext::disassemble(&h.dxil).map_err(anyhow::Error::msg)?);
                }
            }
            Ok(())
        }
        Op::Survey { hashes, n, seed } => survey(hashes, n, seed),
        Op::Pack { out, list } => run::pack(&out, &list),
        Op::Run(a) => run::sweep(a),
        Op::Known(a) => known::command(a),
        Op::Work(a) => run::work(a),
        Op::Mesh(a) => mesh::command(a),
        Op::Pipelines { hashes, n, seed } => {
            apply_settings();
            let w = warp::Warp::new().map_err(anyhow::Error::msg)?;
            let mut all = if hashes.is_empty() { corpus_hashes() } else { hashes };
            let mut rng = plan::Rng::new(seed);
            for i in (1..all.len()).rev() {
                all.swap(i, rng.below(i as u32 + 1) as usize);
            }
            let mut count = 0;
            let mut tally: std::collections::BTreeMap<String, usize> = Default::default();
            for hash in all {
                if count >= n {
                    break;
                }
                let Ok(bytes) = std::fs::read(container_path(&hash)) else { continue };
                if !is_compute(&bytes) {
                    continue;
                }
                count += 1;
                let Ok(h) = larp_shader::emit::translate(&bytes) else { continue };
                if h.dxil.len() > 60_000 {
                    *tally.entry("skipped: DXIL over 60 KB".to_owned()).or_default() += 1;
                    continue;
                }
                let t0 = std::time::Instant::now();
                if std::env::var_os("SHADER_DIFF_DEBUG").is_some() {
                    eprintln!("{hash}: start");
                }
                let mut r = w.host.compute_pipeline(&h);
                let mut tag = "";
                if r.is_err() && std::env::var_os("SHADER_DIFF_NOWAVE").is_some() {
                    let mut h2 = h.clone();
                    if let Some(d) = dxtext::without_wave_size(&h.dxil) {
                        if std::env::var_os("SHADER_DIFF_DEBUG").is_some() {
                            eprintln!("{hash}: retry without wave size");
                        }
                        h2.dxil = d;
                        r = w.host.compute_pipeline(&h2);
                        tag = " (without WaveSize)";
                    }
                }
                if std::env::var_os("SHADER_DIFF_DEBUG").is_some() {
                    eprintln!("{hash}: {} ms{tag} {}", t0.elapsed().as_millis(), if r.is_ok() { "ok" } else { "refused" });
                }
                let k = match r {
                    Ok(_) if !tag.is_empty() => format!("pipeline ok{tag}"),
                    Ok(_) => "pipeline ok".to_owned(),
                    Err(e) => format!("pipeline refused: {e}"),
                };
                *tally.entry(k).or_default() += 1;
            }
            for (k, v) in tally {
                println!("{v:5} {k}");
            }
            Ok(())
        }
    }
}

/// Every container of the corpus that translates to a compute program, in hash order.
pub fn corpus_hashes() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(corpus_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.path().file_stem().and_then(|s| s.to_str()).map(str::to_owned).filter(|_| e.path().extension().is_some_and(|x| x == "cdxil")))
        .collect();
    v.sort();
    v
}

/// The compute stage of a container (cheap: no translation).
pub fn is_compute(bytes: &[u8]) -> bool {
    use larp_shader::{Container, FourCC, HwStage};
    let Ok(c) = Container::parse(bytes) else { return false };
    let Some(d) = c.part(FourCC::DXIL) else { return false };
    larp_shader::native_programs(d.data).ok().and_then(|p| p.into_iter().map(|p| p.stage).find(|s| matches!(s, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))) == Some(HwStage::Cs)
}

fn survey(hashes: Vec<String>, n: usize, seed: u64) -> Result<()> {
    use std::collections::BTreeMap;
    apply_settings();
    let mut all = if hashes.is_empty() { corpus_hashes() } else { hashes };
    // a seeded shuffle, then the first n compute programs
    let mut rng = plan::Rng::new(seed);
    for i in (1..all.len()).rev() {
        all.swap(i, rng.below(i as u32 + 1) as usize);
    }
    let mut count = 0;
    let mut tally: BTreeMap<String, usize> = BTreeMap::new();
    let mut bump = |k: String| *tally.entry(k).or_default() += 1;
    for hash in all {
        if count >= n {
            break;
        }
        let Ok(bytes) = std::fs::read(container_path(&hash)) else { continue };
        if !is_compute(&bytes) {
            continue;
        }
        count += 1;
        let h = match larp_shader::emit::translate(&bytes) {
            Ok(h) => h,
            Err(_) => {
                bump("translation fails".into());
                continue;
            }
        };
        let samplers = plan::sampler_slots(&bytes, &h);
        let mut prng = plan::Rng::new(plan::hash_str(&hash) ^ seed);
        let up = plan::plan(&h, &samplers, &mut prng);
        let listing = dxtext::disassemble(&h.dxil).map_err(anyhow::Error::msg)?;
        let a = dxtext::analyze(&listing, &up.map(&h));
        bump("translated".into());
        if a.wave_size != 0 {
            bump(format!("WaveSize {}", a.wave_size));
        }
        for u in &a.unsupported {
            bump(format!("unsupported op {u}"));
        }
        for g in &up.guesses {
            bump(format!("user data guess {g}"));
        }
        let mut dynamic = false;
        for s in &a.sites {
            let kind = if s.sampler { "sampler".to_owned() } else { format!("kind {} uav {} comp {}x{}", s.props.kind(), s.props.uav(), s.props.comp_type(), s.props.comps()) };
            let how = if s.other || s.dyn_list { "dynamic" } else if s.fixed.is_some() { "fixed" } else if !s.dwords.is_empty() { "list entry" } else { "?" };
            if s.other || s.dyn_list {
                dynamic = true;
                if std::env::var_os("SHADER_DIFF_DEBUG").is_some() {
                    eprintln!("{hash}: dynamic site {} {kind} other={} dyn_list={} dwords={:?}", s.at, s.other, s.dyn_list, s.dwords);
                }
            }
            bump(format!("site {how}: {kind}"));
        }
        if dynamic {
            bump("programs with a dynamic site".into());
        }
        if !h.root_cbvs.is_empty() {
            bump("root cbvs".into());
        }
        for op in &a.ops {
            if matches!(op.split('.').next().unwrap_or(""), "atomicBinOp" | "atomicCompareExchange" | "sample" | "sampleLevel" | "textureGather" | "waveActiveBallot" | "waveReadLaneAt") {
                bump(format!("op {op}"));
            }
        }
    }
    println!("{count} compute programs");
    for (k, v) in tally {
        println!("{v:6}  {k}");
    }
    Ok(())
}

#[allow(dead_code)]
fn unused(_: PathBuf) {}
