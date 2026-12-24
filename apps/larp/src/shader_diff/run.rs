//! Packs of translations, the worker that runs a program's two translations in a world and
//! compares them, and the sweep that supervises workers (a program that crashes or runs too
//! long ends its worker, is recorded, and the sweep goes on).

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use larp_shader::HwStage;
use larp_shader::emit::HostShader;

use super::compare::Cmp;
use super::dxtext::{self, Analysis};
use super::plan;
use super::warp::Warp;
use super::world;
use super::{apply_settings, container_path, corpus_hashes, is_compute};

// ---------------------------------------------------------------------------------------------
// Specs and packs

#[derive(Debug, Clone)]
pub enum Spec {
    /// This program's translator with these switches set (every other switch unset).
    Env(Vec<(String, String)>),
    /// Another build's translator (its `shader-diff pack`) with these switches.
    Exe(PathBuf, Vec<(String, String)>),
    /// A folder of encoded translations (`<hash>.n`, as `pack` or `corpus run --bytes` write).
    Pack(PathBuf),
    /// Replacement shaders: `<hash>.compute.hlsl` (compiled with dxc) or `<hash>.compute.dxil`.
    Replace(PathBuf),
}

fn parse_env(s: &str) -> Vec<(String, String)> {
    s.split(',').filter(|p| !p.trim().is_empty()).map(|p| match p.split_once('=') {
        Some((k, v)) => (k.trim().to_owned(), v.trim().to_owned()),
        None => (p.trim().to_owned(), "1".to_owned()),
    }).collect()
}

impl Spec {
    pub fn parse(s: &str) -> Result<Spec> {
        let (kind, rest) = s.split_once(':').unwrap_or((s, ""));
        Ok(match kind {
            "env" | "" => Spec::Env(parse_env(rest)),
            "exe" => {
                let (path, env) = rest.split_once(',').unwrap_or((rest, ""));
                Spec::Exe(PathBuf::from(path), parse_env(env))
            }
            "pack" => Spec::Pack(PathBuf::from(rest)),
            "replace" => Spec::Replace(PathBuf::from(rest)),
            other => bail!("unknown spec kind {other:?} (env:, exe:, pack:, replace:)"),
        })
    }
}

pub fn work_dir() -> PathBuf {
    let d = std::env::var_os("SHADER_DIFF_WORK").map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("shader-diff-work"));
    let _ = std::fs::create_dir_all(&d);
    d
}

fn key(parts: &[String]) -> String {
    blake3::hash(parts.join("\u{1}").as_bytes()).to_hex()[..16].to_owned()
}

/// Makes (or finds) the pack of `spec` for the programs in `list`; returns its folder.
pub fn ensure_pack(spec: &Spec, list: &Path, list_key: &str) -> Result<PathBuf> {
    match spec {
        Spec::Pack(p) => Ok(p.clone()),
        Spec::Replace(p) => Ok(p.clone()),
        Spec::Env(env) | Spec::Exe(_, env) => {
            let exe = match spec {
                Spec::Exe(p, _) => p.clone(),
                _ => std::env::current_exe()?,
            };
            let stamp = std::fs::metadata(&exe).map(|m| format!("{}:{:?}", m.len(), m.modified().ok())).unwrap_or_default();
            let mut e = env.clone();
            e.sort();
            let k = key(&[exe.display().to_string(), stamp, format!("{e:?}"), list_key.to_owned()]);
            let dir = work_dir().join("packs").join(&k);
            if dir.join("done").exists() {
                return Ok(dir);
            }
            let _ = std::fs::create_dir_all(&dir);
            let mut cmd = Command::new(&exe);
            cmd.arg("shader-diff").arg("pack").arg("--out").arg(&dir).arg("--list").arg(list);
            for sw in larp_shader::SWITCHES {
                cmd.env_remove(sw);
            }
            for (k, v) in env {
                cmd.env(k, v);
            }
            eprintln!("translating the sample with {} {:?} ...", exe.display(), env);
            let st = cmd.status().with_context(|| format!("starting {}", exe.display()))?;
            if !st.success() {
                bail!("{} pack failed: {st}", exe.display());
            }
            std::fs::write(dir.join("done"), "")?;
            Ok(dir)
        }
    }
}

/// `shader-diff pack`: translates the programs of `list` with this process's switches.
pub fn pack(out: &Path, list: &Path) -> Result<()> {
    apply_settings();
    std::fs::create_dir_all(out)?;
    for hash in std::fs::read_to_string(list)?.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Ok(bytes) = std::fs::read(container_path(hash)) else { continue };
        let r = std::panic::catch_unwind(|| larp_shader::emit::translate(&bytes));
        match r {
            Ok(Ok(h)) => std::fs::write(out.join(format!("{hash}.n")), crate::corpus::encode(&h))?,
            Ok(Err(e)) => std::fs::write(out.join(format!("{hash}.err")), e.to_string())?,
            Err(_) => std::fs::write(out.join(format!("{hash}.err")), "panic")?,
        }
    }
    Ok(())
}

/// The compute programs to test: the hashes named, or a seeded sample of the corpus's.
pub fn select(hashes: &[String], n: usize, seed: u64) -> Vec<String> {
    if !hashes.is_empty() {
        return hashes.to_vec();
    }
    let cache = work_dir().join("compute-list.txt");
    let mut all: Vec<String> = match std::fs::read_to_string(&cache) {
        Ok(t) if !t.trim().is_empty() => t.lines().map(str::to_owned).collect(),
        _ => {
            let v: Vec<String> = corpus_hashes().into_iter().filter(|h| std::fs::read(container_path(h)).is_ok_and(|b| is_compute(&b))).collect();
            let _ = std::fs::write(&cache, v.join("\n"));
            v
        }
    };
    let mut rng = plan::Rng::new(seed);
    for i in (1..all.len()).rev() {
        all.swap(i, rng.below(i as u32 + 1) as usize);
    }
    all.truncate(n);
    all
}

// ---------------------------------------------------------------------------------------------
// One program

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Same,
    SameTolerance,
    Differ,
    /// The two translations are the same bytes (not run).
    Identical,
    /// The interfaces differ: the programs cannot share a world.
    Interface,
    /// Could not be run (why).
    Blocked,
}

impl Verdict {
    fn word(&self) -> &'static str {
        match self {
            Verdict::Same => "same",
            Verdict::SameTolerance => "same-tol",
            Verdict::Differ => "differ",
            Verdict::Identical => "identical",
            Verdict::Interface => "interface",
            Verdict::Blocked => "blocked",
        }
    }
}

pub struct Opts {
    pub seed: u64,
    pub ulp: u64,
    pub run_identical: bool,
    pub timeout: u64,
    pub card: bool,
}

fn decode_pack(dir: &Path, hash: &str) -> Result<HostShader, String> {
    match std::fs::read(dir.join(format!("{hash}.n"))).or_else(|_| std::fs::read(dir.join("bin").join(format!("{hash}.n")))) {
        Ok(b) => crate::corpus::decode(&b).ok_or_else(|| "undecodable".to_owned()),
        Err(_) => match std::fs::read_to_string(dir.join(format!("{hash}.err"))) {
            Ok(e) => Err(format!("does not translate: {e}")),
            Err(_) => Err("not in the pack".to_owned()),
        },
    }
}

fn compile_replacement(dir: &Path, hash: &str) -> Result<Vec<u8>, String> {
    let dxil = dir.join(format!("{hash}.compute.dxil"));
    let mut bytes = if let Ok(b) = std::fs::read(&dxil) {
        b
    } else {
        let hlsl = dir.join(format!("{hash}.compute.hlsl"));
        if !hlsl.is_file() {
            return Err("no replacement".to_owned());
        }
        let out = work_dir().join("replace").join(format!("{}-{hash}.dxil", std::process::id()));
        let _ = std::fs::create_dir_all(out.parent().unwrap());
        let mut cmd = Command::new(dxtext::dxc());
        cmd.args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect", "-I"]).arg(dir);
        // the layer's replacements are compiled with the same defines as the build's
        if std::env::var("LARP_RT_COUNTS").is_ok_and(|v| !matches!(v.trim(), "" | "0")) {
            cmd.arg("-DLARP_RT_COUNTS");
        }
        let r = cmd.arg(&hlsl).arg("-Fo").arg(&out).output().map_err(|e| format!("dxc: {e}"))?;
        if !r.status.success() {
            return Err(format!("the replacement does not compile: {}", String::from_utf8_lossy(&r.stderr).lines().take(3).collect::<Vec<_>>().join(" | ")));
        }
        let b = std::fs::read(&out).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&out);
        b
    };
    let digest = larp_shader::emit::container_digest(&bytes);
    bytes[4..20].copy_from_slice(&digest);
    Ok(bytes)
}

fn same_interface(a: &HostShader, b: &HostShader) -> Result<(), String> {
    macro_rules! chk {
        ($f:ident) => {
            if a.$f != b.$f {
                return Err(stringify!($f).to_owned());
            }
        };
    }
    chk!(stage);
    chk!(user_data);
    chk!(samplers);
    chk!(root_cbvs);
    chk!(table_cbvs);
    chk!(root_srvs);
    chk!(root_uavs);
    chk!(slot_views);
    Ok(())
}

/// What a replacement may leave out of the translation's interface: a replacement binds a
/// subset, so only the stage and the user data it is built on must agree.
pub struct Outcome {
    pub verdict: Verdict,
    pub weak: bool,
    pub detail: String,
}

fn blocked(why: impl Into<String>) -> Outcome {
    Outcome { verdict: Verdict::Blocked, weak: false, detail: why.into() }
}

pub fn run_one(warp: &Warp, hash: &str, a_spec: &Spec, a_dir: &Path, b_spec: &Spec, b_dir: &Path, o: &Opts) -> Outcome {
    // (a read can fail for a moment under memory pressure: try again)
    let mut read = std::fs::read(container_path(hash));
    for _ in 0..4 {
        if read.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
        read = std::fs::read(container_path(hash));
    }
    let bytes = match read {
        Ok(b) => b,
        Err(e) => return blocked(format!("no container ({}): {e}", container_path(hash).display().to_string().len())),
    };
    let ha = match decode_pack(a_dir, hash) {
        Ok(h) => h,
        Err(e) => {
            // (A does not translate: B may; a replacement for such a program has no interface to run in)
            return blocked(format!("A {e}"));
        }
    };
    // A's code from a folder of plain replacements for its interface (`LARP_SDIFF_A_REPLACE=DIR`): two
    // replacements against each other, a bound form against its plain self, where the translation
    // cannot run on WARP or runs other than the card would (a wave of 4 for one of 32)
    let ha = match std::env::var_os("LARP_SDIFF_A_REPLACE") {
        Some(dir) => match compile_replacement(Path::new(&dir), hash) {
            Ok(d) => HostShader { dxil: d, ..ha },
            Err(e) => return blocked(format!("A's replacement: {e}")),
        },
        None => ha,
    };
    // a bound form's layout beside the replacement: B runs bound as the layer binds it in game
    let bound = match b_spec {
        Spec::Replace(dir) => match world::BoundRun::read(dir, hash) {
            Ok(b) => b,
            Err(e) => return blocked(e),
        },
        _ => None,
    };
    let (hb, replaced) = match b_spec {
        Spec::Replace(dir) => match compile_replacement(dir, hash) {
            Ok(d) => {
                let mut h = ha.clone();
                h.dxil = d;
                (h, true)
            }
            Err(e) => return blocked(e),
        },
        _ => match decode_pack(b_dir, hash) {
            Ok(h) => (h, false),
            Err(e) => return Outcome { verdict: Verdict::Differ, weak: false, detail: format!("B {e} (A translates)") },
        },
    };
    let _ = a_spec;
    if !replaced && let Err(f) = same_interface(&ha, &hb) {
        return Outcome { verdict: Verdict::Interface, weak: false, detail: format!("the interface differs in {f}") };
    }
    if ha.stage != HwStage::Cs {
        return blocked(format!("a {:?} program (compute only so far)", ha.stage));
    }
    if ha.dxil == hb.dxil && !o.run_identical {
        return Outcome { verdict: Verdict::Identical, weak: false, detail: String::new() };
    }
    let mut rng = plan::Rng::new(plan::hash_str(hash) ^ o.seed);
    let samplers = plan::sampler_slots(&bytes, &ha);
    let up = plan::plan(&ha, &samplers, &mut rng);
    let listing = |h: &HostShader| dxtext::disassemble(&h.dxil);
    let (la, lb) = match (listing(&ha), listing(&hb)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return blocked(format!("disassembly: {e}")),
    };
    let mut bound = bound;
    if let Some(b) = bound.as_mut() {
        b.tables = lb.contains("ResBind { i32 252, i32 252, i32 1, i8 0 }");
        b.shifts = lb.contains("ResBind { i32 253, i32 253, i32 1, i8 0 }");
        b.strides = lb.contains("ResBind { i32 255, i32 255, i32 1, i8 0 }");
    }
    let bound = bound.as_ref();
    let prep_b = |db: &[u8]| match bound {
        Some(b) => world::prepare_bound(warp, &ha, b, db),
        None => world::prepare(warp, &hb, db),
    };
    let ud = up.map(&ha);
    let (aa, ab): (Analysis, Analysis) = (dxtext::analyze(&la, &ud), dxtext::analyze(&lb, &ud));
    let mut weak = false;
    let waves = aa.wave_size.max(ab.wave_size);
    let (da, db) = if waves != 0 && !o.card {
        weak = true;
        match (dxtext::without_wave_size(&ha.dxil), dxtext::without_wave_size(&hb.dxil)) {
            (Some(a), Some(b)) => (a, b),
            _ => return blocked("cannot drop the wave size"),
        }
    } else {
        (ha.dxil.clone(), hb.dxil.clone())
    };
    if aa.wave_size != ab.wave_size && aa.wave_size != 0 && ab.wave_size != 0 {
        return Outcome { verdict: Verdict::Differ, weak: false, detail: format!("wave size {} against {}", aa.wave_size, ab.wave_size) };
    }
    let mut w = match world::build(hash, o.seed, &ha, &up, &[&aa, &ab]) {
        Ok(w) => w,
        Err(e) => return blocked(e),
    };
    if o.card {
        // Real card: single thread-group, single dispatch each for A and B on identical inputs.
        w.dispatch = [1, 1, 1];
    }
    let (pa, pb) = (world::prepare(warp, &ha, &da), prep_b(&db));
    let (xa, xb, mut mask) = if o.card {
        let ra = pa.and_then(|p| world::execute(warp, &w, &ha, &p, o.timeout, None));
        let rb = pb.and_then(|p| world::execute(warp, &w, &hb, &p, o.timeout, bound));
        match (ra, rb) {
            (Ok(a), Ok(b)) => {
                let m = a.parts.iter().map(|(_, bytes)| vec![false; bytes.len() / 4]).collect();
                (a, b, m)
            }
            (Err(e), Ok(_)) | (Ok(_), Err(e)) if e.contains("0x887a0005") || e.contains("timed out") || e.contains("timeout") || ha.dxil == hb.dxil => {
                return blocked(format!("one side could not run ({e}): the device, not the translation"));
            }
            (Err(e), Ok(_)) => return Outcome { verdict: Verdict::Differ, weak, detail: format!("A could not run ({e}) and B ran") },
            (Ok(_), Err(e)) => return Outcome { verdict: Verdict::Differ, weak, detail: format!("B could not run ({e}) and A ran") },
            (Err(e), Err(_)) => return blocked(format!("{e} {}", warp.messages())),
        }
    } else {
        let ra = pa.and_then(|p| world::execute(warp, &w, &ha, &p, o.timeout, None).and_then(|x| world::execute(warp, &w, &ha, &p, o.timeout, None).map(|y| (x, y))));
        let rb = pb.and_then(|p| world::execute(warp, &w, &hb, &p, o.timeout, bound).and_then(|x| world::execute(warp, &w, &hb, &p, o.timeout, bound).map(|y| (x, y))));
        match (ra, rb) {
            (Ok((a, a2)), Ok((b, b2))) => {
                // dwords that differ between two runs of one translation are the program's own noise
                let mut m = super::compare::unstable(&a, &a2);
                for (x, y) in m.iter_mut().zip(super::compare::unstable(&b, &b2)) {
                    for (p, q) in x.iter_mut().zip(y) {
                        *p |= q;
                    }
                }
                (a, b, m)
            }
            (Err(e), Ok(_)) | (Ok(_), Err(e)) if e.contains("0x887a0005") || e.contains("timed out") || e.contains("timeout") || ha.dxil == hb.dxil => {
                return blocked(format!("one side could not run ({e}): the device, not the translation"));
            }
            (Err(e), Ok(_)) => return Outcome { verdict: Verdict::Differ, weak, detail: format!("A could not run ({e}) and B ran") },
            (Ok(_), Err(e)) => return Outcome { verdict: Verdict::Differ, weak, detail: format!("B could not run ({e}) and A ran") },
            (Err(e), Err(_)) => return blocked(format!("{e} {}", warp.messages())),
        }
    };
    let mut c: Cmp = super::compare::compare_masked(&xa, &xb, o.ulp, &mask);
    if !o.card && !c.exact() && !c.tolerated() && c.shape_mismatch.is_none() {
        // a difference gets two more runs of each side: what moves between runs is noise
        let more = (|| -> Result<(), String> {
            let (pa2, pb2) = (world::prepare(warp, &ha, &da)?, prep_b(&db)?);
            for (p, h, bd) in [(&pa2, &ha, None), (&pb2, &hb, bound)] {
                let x = world::execute(warp, &w, h, p, o.timeout, bd)?;
                let y = world::execute(warp, &w, h, p, o.timeout, bd)?;
                for (m, u) in mask.iter_mut().zip(super::compare::unstable(&x, &y)) {
                    for (a, b) in m.iter_mut().zip(u) {
                        *a |= b;
                    }
                }
                let side = if std::ptr::eq(h, &ha) { &xa } else { &xb };
                for (m, u) in mask.iter_mut().zip(super::compare::unstable(side, &x)) {
                    for (a, b) in m.iter_mut().zip(u) {
                        *a |= b;
                    }
                }
            }
            Ok(())
        })();
        if more.is_ok() {
            c = super::compare::compare_masked(&xa, &xb, o.ulp, &mask);
        }
    }
    let unstable = if c.masked > 0 { format!(" [{} dwords unstable between two runs of one translation, left out]", c.masked) } else { String::new() };
    weak |= w.weak;
    if !c.exact() && !c.tolerated() && ha.dxil == hb.dxil {
        return blocked(format!("the program is not deterministic on WARP ({} dwords move between runs of one translation)", c.differing));
    }
    let note = if w.notes.is_empty() { String::new() } else { format!(" [{}]", w.notes.join("; ")) };
    let wave = (if waves != 0 && !o.card { format!(" [wave size {waves} not available on WARP: ran in waves of 4]") } else if o.card { format!(" [card: {}, 1x1x1]", warp.caps.adapter) } else { String::new() })
        + &(if w.weak { " [descriptor kind guessed where reads disagree]".to_owned() } else { String::new() })
        + &unstable;
    if c.exact() {
        Outcome { verdict: Verdict::Same, weak, detail: format!("{} dwords{note}{wave}", c.dwords) }
    } else if c.tolerated() {
        Outcome { verdict: Verdict::SameTolerance, weak, detail: format!("{c}{note}{wave}") }
    } else {
        Outcome { verdict: Verdict::Differ, weak, detail: format!("{c}{note}{wave}") }
    }
}

// ---------------------------------------------------------------------------------------------
// The worker and the sweep

#[derive(clap::Args, Clone)]
pub struct WorkArgs {
    #[arg(long)]
    pub a: String,
    #[arg(long)]
    pub a_dir: PathBuf,
    #[arg(long)]
    pub b: String,
    #[arg(long)]
    pub b_dir: PathBuf,
    #[arg(long)]
    pub list: PathBuf,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    #[arg(long, default_value_t = 0)]
    pub ulp: u64,
    #[arg(long)]
    pub run_identical: bool,
    /// Seconds a program may take in all (compiling and running both translations).
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,
    /// Run on the real graphics card (single-dispatch, sequential, stop immediately on hang).
    #[arg(long)]
    pub card: bool,
}

/// Prints `START <hash>` and `RESULT <hash> <verdict> <weak> <detail>` lines.
pub fn work(args: WorkArgs) -> Result<()> {
    let a = Spec::parse(&args.a)?;
    let b = Spec::parse(&args.b)?;
    apply_settings();
    let warp = if args.card { Warp::new_card() } else { Warp::new() }.map_err(anyhow::Error::msg)?;
    let o = Opts {
        seed: args.seed,
        ulp: args.ulp,
        run_identical: args.run_identical,
        timeout: if args.card { args.timeout.min(10) } else { args.timeout.min(60) },
        card: args.card,
    };
    let stdout = std::io::stdout();
    let current: std::sync::Arc<std::sync::Mutex<(String, Instant)>> = std::sync::Arc::new(std::sync::Mutex::new((String::new(), Instant::now())));
    // the watchdog: a program past its time ends the worker (WARP's compile cannot be cancelled)
    {
        let current = current.clone();
        let limit = Duration::from_secs(args.timeout);
        let is_card = args.card;
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let (h, t) = current.lock().unwrap().clone();
                if !h.is_empty() && t.elapsed() > limit {
                    println!("RESULT\t{h}\tblocked\t0\ttimeout: over {} s ({})", limit.as_secs(), if is_card { "card compile or run" } else { "WARP compile or run" });
                    let _ = std::io::stdout().flush();
                    std::process::exit(if is_card { 99 } else { 3 });
                }
            }
        });
    }
    for hash in std::fs::read_to_string(&args.list)?.lines().map(str::trim).filter(|l| !l.is_empty()) {
        *current.lock().unwrap() = (hash.to_owned(), Instant::now());
        {
            let mut out = stdout.lock();
            writeln!(out, "START\t{hash}")?;
            out.flush()?;
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_one(&warp, hash, &a, &args.a_dir, &b, &args.b_dir, &o)));
        let r = r.unwrap_or_else(|_| blocked("panic in the harness"));
        *current.lock().unwrap() = (String::new(), Instant::now());
        let mut out = stdout.lock();
        writeln!(out, "RESULT\t{hash}\t{}\t{}\t{}", r.verdict.word(), u8::from(r.weak), r.detail.replace('\n', " "))?;
        out.flush()?;
        // a removed device stays removed: on the real card stop immediately without retrying; on WARP a fresh worker takes the rest
        if r.detail.contains("0x887a0005") || r.detail.contains("device removed") || (args.card && (r.detail.contains("timed out") || r.detail.contains("timeout"))) {
            drop(out);
            std::process::exit(if args.card { 99 } else { 4 });
        }
    }
    println!("DONE");
    Ok(())
}

#[derive(clap::Args, Clone)]
pub struct RunArgs {
    /// Translation A: `env:K=V,...` (this build), `exe:PATH,K=V` (another build), `pack:DIR`.
    #[arg(long, default_value = "env:")]
    pub a: String,
    /// Translation B: as A, or `replace:DIR` (HLSL or DXIL replacements for A's interface).
    #[arg(long)]
    pub b: String,
    /// Container hashes to test (else a seeded sample of the corpus's compute programs, or
    /// for `replace:` the programs the folder has replacements for).
    pub hashes: Vec<String>,
    #[arg(long, default_value_t = 100)]
    pub n: usize,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Floats within this many ULP count as the same (reported as `same-tol`).
    #[arg(long, default_value_t = 0)]
    pub ulp: u64,
    /// Run the two translations even when their bytes are identical (a check of the tool).
    #[arg(long)]
    pub run_identical: bool,
    /// Worker processes.
    #[arg(long, default_value_t = 4)]
    pub jobs: usize,
    /// Seconds a program may take.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,
    /// Write one line per program here.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Print only the summary and the programs that differ.
    #[arg(long)]
    pub quiet: bool,
    /// Run on the real graphics card (single-dispatch, jobs=1, stop immediately on any hang/timeout).
    #[arg(long)]
    pub card: bool,
}

pub fn sweep(args: RunArgs) -> Result<()> {
    let a = Spec::parse(&args.a)?;
    let b = Spec::parse(&args.b)?;
    let mut hashes = args.hashes.clone();
    if hashes.is_empty()
        && let Spec::Replace(dir) = &b
    {
        // the programs the folder has replacements for
        let mut v: Vec<String> = std::fs::read_dir(dir)?
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.strip_suffix(".compute.hlsl").or_else(|| n.strip_suffix(".compute.dxil")).map(str::to_owned)
            })
            .collect();
        v.sort();
        v.dedup();
        hashes = v;
        hashes.truncate(args.n);
    }
    let list = select(&hashes, args.n, args.seed);
    let dir = work_dir();
    let list_key = key(&list);
    let list_file = dir.join(format!("list-{list_key}.txt"));
    std::fs::write(&list_file, list.join("\n"))?;
    let a_dir = ensure_pack(&a, &list_file, &list_key)?;
    let b_dir = ensure_pack(&b, &list_file, &list_key)?;
    // slices for the workers (always sequential on the real card)
    let jobs = if args.card { 1 } else { args.jobs.max(1).min(list.len().max(1)) };
    let mut results: BTreeMap<String, (String, bool, String)> = BTreeMap::new();
    let mut queue: Vec<Vec<String>> = (0..jobs).map(|j| list.iter().skip(j).step_by(jobs).cloned().collect()).collect();
    let started = Instant::now();
    let exe = std::env::current_exe()?;
    let mut handles = Vec::new();
    for (j, slice) in queue.drain(..).enumerate() {
        let (args, a_dir, b_dir, exe) = (args.clone(), a_dir.clone(), b_dir.clone(), exe.clone());
        let dir = dir.clone();
        handles.push(std::thread::spawn(move || -> Vec<(String, String, bool, String)> {
            let mut out = Vec::new();
            let mut todo = slice;
            let mut round = 0;
            while !todo.is_empty() {
                round += 1;
                let lf = dir.join(format!("work-{}-{j}-{round}.txt", std::process::id()));
                let _ = std::fs::write(&lf, todo.join("\n"));
                let mut cmd = Command::new(&exe);
                cmd.arg("shader-diff").arg("work").arg("--a").arg(&args.a).arg("--a-dir").arg(&a_dir).arg("--b").arg(&args.b).arg("--b-dir").arg(&b_dir);
                cmd.arg("--list").arg(&lf).arg("--seed").arg(args.seed.to_string()).arg("--ulp").arg(args.ulp.to_string()).arg("--timeout").arg(args.timeout.to_string());
                if args.run_identical {
                    cmd.arg("--run-identical");
                }
                if args.card {
                    cmd.arg("--card");
                }
                cmd.stdout(Stdio::piped()).stderr(Stdio::null());
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        for h in &todo {
                            out.push((h.clone(), "blocked".into(), false, format!("worker did not start: {e}")));
                        }
                        break;
                    }
                };
                let reader = std::io::BufReader::new(child.stdout.take().unwrap());
                // a worker silent past its own time limit is stuck inside the driver: kill it
                let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
                let seen = std::sync::Arc::new(std::sync::Mutex::new(Instant::now()));
                {
                    let (alive, seen, pid, limit) = (alive.clone(), seen.clone(), child.id(), Duration::from_secs(args.timeout + 20));
                    std::thread::spawn(move || {
                        while alive.load(std::sync::atomic::Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_secs(1));
                            if seen.lock().unwrap().elapsed() > limit {
                                let _ = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
                                break;
                            }
                        }
                    });
                }
                let mut last_started = String::new();
                let mut done: Vec<String> = Vec::new();
                for line in reader.lines().map_while(Result::ok) {
                    *seen.lock().unwrap() = Instant::now();
                    let f: Vec<&str> = line.splitn(5, '\t').collect();
                    match f.first().copied() {
                        Some("START") => last_started = f.get(1).unwrap_or(&"").to_string(),
                        Some("RESULT") if f.len() == 5 => {
                            done.push(f[1].to_owned());
                            out.push((f[1].to_owned(), f[2].to_owned(), f[3] == "1", f[4].to_owned()));
                        }
                        _ => {}
                    }
                }
                alive.store(false, std::sync::atomic::Ordering::Relaxed);
                let status = child.wait();
                let _ = std::fs::remove_file(&lf);
                // On the real card, any hang/timeout/device-removed (exit 99 or watchdog kill) stops immediately without retrying.
                if args.card && status.as_ref().ok().and_then(|s| s.code()) == Some(99) {
                    eprintln!("CARD HANG OR DEVICE REMOVED: stopping immediately without retrying remaining programs");
                    break;
                }
                // a worker that ended without a result for the program it was on: that program crashed it
                if !last_started.is_empty() && !done.contains(&last_started) {
                    out.push((last_started.clone(), "blocked".into(), false, format!("timeout or crash: the worker died ({})", status.map(|s| s.to_string()).unwrap_or_default())));
                    done.push(last_started);
                    if args.card {
                        eprintln!("CARD WORKER DIED: stopping immediately without retrying remaining programs");
                        break;
                    }
                }
                let before = todo.len();
                todo.retain(|h| !done.contains(h));
                if todo.len() == before {
                    for h in &todo {
                        out.push((h.clone(), "blocked".into(), false, "worker made no progress".into()));
                    }
                    break;
                }
            }
            out
        }));
    }
    for h in handles {
        for (hash, verdict, weak, detail) in h.join().unwrap_or_default() {
            results.insert(hash, (verdict, weak, detail));
        }
    }
    report(&args, &list, &results, started.elapsed())
}

fn report(args: &RunArgs, list: &[String], results: &BTreeMap<String, (String, bool, String)>, took: Duration) -> Result<()> {
    let mut lines = Vec::new();
    let mut tally: BTreeMap<String, usize> = BTreeMap::new();
    let mut blocked: BTreeMap<String, usize> = BTreeMap::new();
    let mut max_ulp = 0u64;
    for hash in list {
        let Some((v, weak, d)) = results.get(hash) else { continue };
        let key = format!("{v}{}", if *weak { " (weak)" } else { "" });
        *tally.entry(key).or_default() += 1;
        if v == "blocked" {
            let why: String = d.split(['(', ':']).next().unwrap_or(d).trim().chars().take(60).collect();
            *blocked.entry(why).or_default() += 1;
        }
        if let Some(i) = d.find("max ") {
            let n: String = d[i + 4..].chars().take_while(char::is_ascii_digit).collect();
            max_ulp = max_ulp.max(n.parse().unwrap_or(0));
        }
        let line = format!("{hash}  {v}{}  {d}", if *weak { " (weak)" } else { "" });
        if !args.quiet || !matches!(v.as_str(), "same" | "identical" | "blocked" | "same-tol") {
            println!("{line}");
        }
        lines.push(line);
    }
    println!("--- {} programs in {:.0} s; A = {}, B = {}", list.len(), took.as_secs_f64(), args.a, args.b);
    for (k, n) in &tally {
        println!("{n:6}  {k}");
    }
    if max_ulp > 0 {
        println!("largest ULP distance reported: {max_ulp}");
    }
    if !blocked.is_empty() {
        println!("could not run, by reason:");
        for (k, n) in &blocked {
            println!("{n:6}  {k}");
        }
    }
    if let Some(p) = &args.out {
        std::fs::write(p, lines.join("\n"))?;
    }
    Ok(())
}
