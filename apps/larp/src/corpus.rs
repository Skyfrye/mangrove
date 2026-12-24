//! The translator's corpus: every container found, translated as the layer
//! translates it (`larp_shader::emit::translate` and, for pixel programs,
//! `translate_quad_masked`), its result recorded byte for byte as the shader
//! cache encodes it, with the time each took. A run is checked against an
//! earlier one (the golden corpus): a translator change that is meant to keep
//! the output must leave every byte as it was.
//!
//! - `extract`: every distinct container under the given paths, one file each
//!   (named by the hash a run's log names the shader by).
//! - `run`: translates every container of a folder, resumably, on a capped
//!   number of threads; per container one line under `meta/`, the encoded
//!   results under `bin/` when asked to (or when they differ from the golden).
//! - `compare`: a run against the golden one: identical, different, new
//!   failures, fixed failures; total, p50, p99 and max time; the slowest.
//! - `check`: the translations a run kept, checked without translating
//!   again: the validator's word, the time to make each one's host pipeline
//!   (with the shader caches off for the process: compiled from scratch);
//!   `check-report` sums one up or compares two.
//! - `check-ab`: the pipelines of two runs' translations of the same programs,
//!   made in turn on one thread and device (A B B A ...), for the change in the
//!   driver's time an output change makes.
//! - `check-version`: this build's translator in `output-digests.txt`, from its
//!   runs of the whole corpus on both hosts: the output version the shader
//!   cache keeps its translations by (`larp_shader::output_version`).
//!
//! Containers and results are the title's: they stay outside the repository.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Subcommand;
use larp_shader::emit::{self, HostShader};
use larp_shader::{Container, FourCC, HwStage, RootType};

use crate::shader::{MAX_FILE, sources};

#[derive(Subcommand)]
pub enum Op {
    /// Write every distinct container found under the paths (as `translate`
    /// finds them) to `out`, one `<hash>.cdxil` each.
    Extract {
        out: PathBuf,
        paths: Vec<PathBuf>,
        /// Worker threads.
        #[arg(long, default_value_t = 8)]
        jobs: usize,
    },
    /// Translate every container in `containers`, recording each result in
    /// `out` (resumable: containers already recorded there are skipped).
    Run(RunArgs),
    /// Compare the run in `run` with the golden one in `golden`.
    Compare {
        golden: PathBuf,
        run: PathBuf,
        /// How many of the slowest containers to list.
        #[arg(long, default_value_t = 50)]
        slowest: usize,
    },
    /// The digest of a run's output: one BLAKE3 over every container's results
    /// (hash, then each variant's status and result digest), in hash order. Two
    /// runs with the same digest translated every container to the same bytes
    /// (an output version could change exactly when this does).
    Digest { run: PathBuf },
    /// This build's output version, from its runs of the whole corpus with each
    /// host's settings (`run --host nv` and `run --host amd`, every switch
    /// unset; each run records the translator that made it): the line of
    /// `crates/larp-shader/output-digests.txt` that names this translator
    /// (`larp_shader::output_version`), by which the shader cache keeps its
    /// translations. Prints the line: the version of a line with the same
    /// digests, else the next one; `--write` adds it to that file.
    CheckVersion {
        run_nv: PathBuf,
        run_amd: PathBuf,
        /// The corpus's containers: each must be in both runs.
        #[arg(long)]
        containers: PathBuf,
        /// The `output-digests.txt` to add the line to (else the build's own
        /// copy is read and nothing written).
        #[arg(long)]
        write: Option<PathBuf>,
    },
    /// Check the translations a run kept (`bin/<hash>.n` and `.q`, as `run
    /// --bytes` keeps them; the golden runs did) without translating again:
    /// the validator's word on each and the time to make its host pipeline.
    Check(CheckArgs),
    /// Sum up a `check` folder; with `--against`, compare it with another
    /// (pipelines of the same programs made from other output).
    CheckReport {
        check: PathBuf,
        /// A second check folder, compared with the first.
        #[arg(long)]
        against: Option<PathBuf>,
        /// How many of the slowest pipelines (or of the largest changes) to list.
        #[arg(long, default_value_t = 30)]
        slowest: usize,
    },
    /// Time the host pipelines of two runs' translations of the same programs
    /// (`bin/<hash>.n` and `.q` of both): for each translation present in both
    /// (and ok in both runs' records) whose bytes differ, one worker makes A's
    /// pipeline and B's in turn on its thread and device, A B B A A B B A ...,
    /// `--repeat` times each, and keeps each side's minimum and median
    /// (`out/meta/<hash>.<n|q>.tsv`, resumable). Then a report: the sums of
    /// the minima, the median of the per-translation ratios B/A with a
    /// bootstrap interval, and the largest changes, per stage and overall.
    CheckAb(CheckAbArgs),
}

#[derive(clap::Args)]
pub struct CheckAbArgs {
    /// Run A: a run folder whose `bin/` holds the encoded translations.
    a: PathBuf,
    /// Run B, likewise.
    b: PathBuf,
    /// Where each translation's times are recorded, one file per translation
    /// (resumable).
    out: PathBuf,
    /// Only these translations: hashes (or their prefixes), comma separated.
    #[arg(long)]
    only: Option<String>,
    /// Only the programs whose hash's first four hex digits are a multiple of
    /// this (a fixed sample: 10 gives the quick gate's tenth).
    #[arg(long, default_value_t = 1)]
    every: u16,
    /// Also the translations whose bytes are the same in both runs (A against
    /// itself: the noise of the instrument).
    #[arg(long)]
    all: bool,
    /// Pipelines made of each side per translation.
    #[arg(long, default_value_t = 5)]
    repeat: usize,
    /// Worker threads, each with its own device.
    #[arg(long, default_value_t = 3)]
    jobs: usize,
    /// Make the pipelines with Direct3D's and the driver's shader caches off
    /// for this process (developer mode), so that each is compiled from
    /// scratch. Without it, every pipeline after a side's first comes from the
    /// driver's cache.
    #[arg(long)]
    cold: bool,
}

#[derive(clap::Args)]
pub struct CheckArgs {
    /// A run folder whose `bin/` holds the encoded translations.
    run: PathBuf,
    /// Where each check is recorded, one file per translation (resumable).
    out: PathBuf,
    /// Worker threads, each with its own device.
    #[arg(long, default_value_t = 4)]
    jobs: usize,
    /// Check each translation with dxil.dll's validator.
    #[arg(long)]
    validate: bool,
    /// Make a host D3D12 pipeline of each translation, timing it.
    #[arg(long)]
    pipelines: bool,
    /// Make the pipelines with Direct3D's and the driver's shader caches off
    /// for this process (developer mode), so that each is compiled from
    /// scratch as on a first start. No cache is cleared.
    #[arg(long)]
    cold: bool,
    /// Make each pipeline this many times, recording every time.
    #[arg(long, default_value_t = 1)]
    repeat: usize,
    /// Only these translations: hashes (or their prefixes), comma separated.
    #[arg(long)]
    only: Option<String>,
    /// Only the programs whose hash's first four hex digits are a multiple of
    /// this (a fixed sample: 10 gives the quick gate's tenth).
    #[arg(long, default_value_t = 1)]
    every: u16,
}

/// The digest of a run's records ([`Op::Digest`]): one BLAKE3 over each
/// container's line (hash, then each variant's status and result digest), in
/// hash order; 32 hex digits.
fn output_digest(recs: &BTreeMap<String, Record>) -> String {
    let mut h = blake3::Hasher::new();
    for r in recs.values() {
        let line = format!(
            "{}\t{}\t{}\t{}\t{}\n",
            r.hash, r.normal.status, r.normal.digest, r.quad.status, r.quad.digest
        );
        h.update(line.as_bytes());
    }
    h.finalize().to_hex()[..32].to_owned()
}

/// [`Op::Digest`].
fn digest(run: &Path) -> Result<()> {
    let recs = records(run)?;
    let config = std::fs::read_to_string(run.join("config.txt")).unwrap_or_default();
    let translator = std::fs::read_to_string(run.join(TRANSLATOR_FILE)).unwrap_or_default();
    println!("{} containers, digest {}", recs.len(), output_digest(&recs));
    println!("config: {}", config.trim());
    println!("translator: {}", translator.trim());
    Ok(())
}

/// The file of a run that names the translator that made it
/// (`sources=<larp_shader::sources_digest>`): a run resumes only with the
/// same, and [`check_version`] takes only this build's runs.
const TRANSLATOR_FILE: &str = "translator.txt";

/// [`Op::CheckVersion`].
fn check_version(run_nv: &Path, run_amd: &Path, containers: &Path, write: Option<&Path>) -> Result<()> {
    let mine = larp_shader::sources_digest();
    let mut all: Vec<String> = Vec::new();
    for e in std::fs::read_dir(containers).with_context(|| format!("{}", containers.display()))? {
        let p = e?.path();
        if p.extension().is_some_and(|x| x == "cdxil")
            && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
        {
            all.push(stem.to_lowercase());
        }
    }
    all.sort();
    anyhow::ensure!(!all.is_empty(), "no containers (.cdxil) in {}", containers.display());
    let mut digests = Vec::new();
    for (run, host) in [(run_nv, "Nv"), (run_amd, "Amd")] {
        let config = std::fs::read_to_string(run.join("config.txt"))
            .with_context(|| format!("{}: not a run", run.display()))?;
        let words: Vec<&str> = config.split_whitespace().collect();
        anyhow::ensure!(
            words.contains(&format!("host={host}").as_str()),
            "{}: not a run with --host {}: {}",
            run.display(),
            host.to_lowercase(),
            config.trim()
        );
        anyhow::ensure!(
            words.contains(&"switches=[]"),
            "{}: made with a translation switch set: {}",
            run.display(),
            config.trim()
        );
        let translator = std::fs::read_to_string(run.join(TRANSLATOR_FILE)).unwrap_or_default();
        anyhow::ensure!(
            translator.trim() == format!("sources={mine}"),
            "{}: not made by this build's translator (its {TRANSLATOR_FILE}: {:?}; this build: sources={mine})",
            run.display(),
            translator.trim()
        );
        let recs = records(run)?;
        let missing = all.iter().filter(|h| !recs.contains_key(*h)).count();
        anyhow::ensure!(
            missing == 0 && recs.len() == all.len(),
            "{}: {} of the {} containers not recorded ({} records): run it to the end first",
            run.display(),
            missing,
            all.len(),
            recs.len()
        );
        digests.push(output_digest(&recs));
    }
    let (nv, amd) = (digests[0].clone(), digests[1].clone());
    let text = match write {
        Some(p) => std::fs::read_to_string(p).with_context(|| format!("{}", p.display()))?,
        None => larp_shader::OUTPUT_DIGESTS.to_owned(),
    };
    let lines = larp_shader::output_versions(&text);
    if let Some(l) = lines.iter().find(|l| l.sources == mine) {
        anyhow::ensure!(
            (l.nv.as_str(), l.amd.as_str()) == (nv.as_str(), amd.as_str()),
            "the file names this translator with other digests (version {}: nv={} amd={}); these runs give nv={nv} \
             amd={amd}: a translation is not deterministic",
            l.version,
            l.nv,
            l.amd
        );
        println!(
            "{} containers on each host: this translator is output version {} (nv={nv} amd={amd}), named in the file",
            all.len(),
            l.version
        );
        return Ok(());
    }
    let same = lines.iter().find(|l| (l.nv.as_str(), l.amd.as_str()) == (nv.as_str(), amd.as_str()));
    let version = same.map_or_else(|| lines.iter().map(|l| l.version).max().unwrap_or(0) + 1, |l| l.version);
    let line = format!("{version} nv={nv} amd={amd} sources={mine}");
    println!(
        "{} containers on each host; {}:\n{line}",
        all.len(),
        if same.is_some() {
            "the output of a version in the file: the same version"
        } else {
            "an output not in the file: the next version"
        }
    );
    match write {
        Some(p) => {
            let mut text = text;
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&line);
            text.push('\n');
            std::fs::write(p, text).with_context(|| format!("{}", p.display()))?;
            println!("added to {}", p.display());
        }
        None => println!("not written: give --write <crates/larp-shader/output-digests.txt> to add it"),
    }
    Ok(())
}

/// The host a run translates for: the settings the layer takes from the host
/// GPU before it translates (`larp-gpu` `host.rs`, `descriptor/host.rs`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum HostKind {
    /// As on this PC (NVIDIA): waves of at most 32 lanes, a view heap of
    /// 1,000,000 views (its null slot 999,999), graphics stages reading user
    /// data at `row + USER_ZERO`.
    Nv,
    /// As on AMD: waves of 64, a view heap of 2^21 views.
    Amd,
    /// Neither setting made (as `translate` without its variables).
    None,
}

#[derive(clap::Args)]
pub struct RunArgs {
    containers: PathBuf,
    out: PathBuf,
    /// Worker threads.
    #[arg(long, default_value_t = 8)]
    jobs: usize,
    /// The host translated for.
    #[arg(long, value_enum, default_value_t = HostKind::Nv)]
    host: HostKind,
    /// Keep every encoded result under `out/bin` (else only those that
    /// differ from `--golden`'s).
    #[arg(long)]
    bytes: bool,
    /// A golden run to check each result against as it is made.
    #[arg(long)]
    golden: Option<PathBuf>,
    /// The quick gate: only a fixed sample of about 10% of the golden run's
    /// containers, its 50 slowest, and every one that failed, panicked or
    /// crashed in it (needs `--golden`).
    #[arg(long)]
    quick: bool,
    /// Only these containers: hashes (or their prefixes), comma separated.
    #[arg(long)]
    only: Option<String>,
    /// Take no new container after this many seconds (the run resumes
    /// where it stopped); so does a file named STOP in `out`.
    #[arg(long)]
    budget_s: Option<u64>,
    /// A translation longer than this is reported as it runs, in ms.
    #[arg(long, default_value_t = 20_000)]
    long_ms: u64,
    /// Also check each result with dxil.dll's validator.
    #[arg(long)]
    validate: bool,
    /// Also create a host D3D12 pipeline of each result, timing it.
    #[arg(long)]
    pipelines: bool,
    /// Worker stack, in MiB (the default thread stack's size).
    #[arg(long, default_value_t = 2)]
    stack_mb: usize,
    /// Translate each container this many times, keeping the fastest
    /// time (for profiling: steadier numbers).
    #[arg(long, default_value_t = 1)]
    repeat: usize,
    /// Also write what each finished module holds (instructions by kind, calls
    /// by `dx.op` name) to `out/stats/<hash>.<n|q>.txt`.
    #[arg(long)]
    stats: bool,
}

pub fn command(op: Op) -> Result<()> {
    match op {
        Op::Extract { out, paths, jobs } => extract(&out, paths, jobs),
        Op::Run(a) => run(&Run {
            long: Duration::from_millis(a.long_ms),
            stack: a.stack_mb << 20,
            repeat: a.repeat.max(1),
            budget: a.budget_s.map(Duration::from_secs),
            containers: a.containers,
            out: a.out,
            jobs: a.jobs.max(1),
            host: a.host,
            bytes: a.bytes,
            golden: a.golden,
            quick: a.quick,
            only: a.only,
            validate: a.validate,
            pipelines: a.pipelines,
            stats: a.stats,
        }),
        Op::Compare { golden, run, slowest } => compare(&golden, &run, slowest),
        Op::Digest { run } => digest(&run),
        Op::CheckVersion { run_nv, run_amd, containers, write } => {
            check_version(&run_nv, &run_amd, &containers, write.as_deref())
        }
        Op::Check(a) => check(&a),
        Op::CheckReport { check, against, slowest } => check_report(&check, against.as_deref(), slowest),
        Op::CheckAb(a) => check_ab(&a),
    }
}

/// One translation's check: a line of `meta/<hash>.<n|q>.tsv` in a check
/// folder.
#[derive(Clone, Debug)]
struct Checked {
    hash: String,
    /// `n` (the translation) or `q` (its quad mask variant).
    variant: String,
    stage: String,
    /// The DXIL container's length in bytes.
    dxil_len: usize,
    /// `-` (not checked), `valid`, or `invalid:<the validator's first error>`.
    valid: String,
    /// Each time the pipeline took, in ms (empty when none was made).
    ms: Vec<f64>,
    /// `-` (not made), `ok`, `failed:<error>` or `panic:<message>`.
    pipeline: String,
}

impl Checked {
    fn line(&self) -> String {
        let ms: Vec<String> = self.ms.iter().map(|m| format!("{m:.3}")).collect();
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            self.hash,
            self.variant,
            self.stage,
            self.dxil_len,
            clean(&self.valid),
            clean(&self.pipeline),
            ms.join(",")
        )
    }

    fn parse(line: &str) -> Option<Checked> {
        let f: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
        Some(Checked {
            hash: f.first()?.to_string(),
            variant: f.get(1)?.to_string(),
            stage: f.get(2)?.to_string(),
            dxil_len: f.get(3)?.parse().ok()?,
            valid: f.get(4)?.to_string(),
            pipeline: f.get(5)?.to_string(),
            ms: f.get(6).map_or(Vec::new(), |s| s.split(',').filter_map(|m| m.parse().ok()).collect()),
        })
    }

    /// The fastest time the pipeline took, if one was made (with `--cold`
    /// every time is a compilation; without it, only the first one is).
    fn best(&self) -> Option<f64> {
        (self.pipeline == "ok").then(|| self.ms.iter().copied().fold(f64::INFINITY, f64::min)).filter(|m| m.is_finite())
    }
}

/// The decoding of [`encode`] (as the shader cache decodes its entries).
pub(crate) fn decode(bytes: &[u8]) -> Option<HostShader> {
    use larp_shader::resource::RootIndexedView;
    use larp_shader::emit::{StaticSampler, UserData};
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let root_type = |code: u32| match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    };
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = if r.0.is_empty() { 0 } else { r.word()? as usize };
    let mut table_cbvs = Vec::with_capacity(n.min(16));
    for _ in 0..n {
        table_cbvs.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?));
    }
    let mut promoted = larp_shader::emit::Promoted::default();
    if !r.0.is_empty() {
        let byte = |v: u32| u8::try_from(v).ok();
        for list in [&mut promoted.views, &mut promoted.uavs] {
            let n = r.word()? as usize;
            if n > 64 {
                return None;
            }
            for _ in 0..n {
                list.push((byte(r.word()?)?, byte(r.word()?)?, r.word()?));
            }
        }
        let n = r.word()? as usize;
        if n > 64 {
            return None;
        }
        for _ in 0..n {
            promoted.samplers.push((byte(r.word()?)?, byte(r.word()?)?, r.word()?, byte(r.word()?)?));
        }
        if promoted.is_empty() {
            return None;
        }
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        table_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
        promoted,
    })
}

/// [`Op::Check`].
fn check(a: &CheckArgs) -> Result<()> {
    anyhow::ensure!(a.validate || a.pipelines, "nothing to check: give --validate, --pipelines or both");
    let bin = a.run.join("bin");
    let meta = a.out.join("meta");
    std::fs::create_dir_all(&meta)?;
    let config = format!(
        "from={} validate={} pipelines={} cold={} repeat={} every={} jobs={}",
        a.run.display(),
        a.validate,
        a.pipelines,
        a.cold,
        a.repeat,
        a.every,
        a.jobs
    );
    let config_file = a.out.join("config.txt");
    match std::fs::read_to_string(&config_file) {
        Ok(old) if old.trim() != config => {
            anyhow::bail!("{} was recorded with other settings: {}", a.out.display(), old.trim())
        }
        Ok(_) => {}
        Err(_) => std::fs::write(&config_file, format!("{config}\n"))?,
    }
    let mut todo: Vec<(String, String, PathBuf)> = stored(&bin, a.every, a.only.as_deref())?
        .into_iter()
        .filter(|(hash, variant, _)| !meta.join(format!("{hash}.{variant}.tsv")).exists())
        .collect();
    // The biggest first, so that no long one starts last (one stat per file:
    // `sort_by_key` would stat both files on every comparison).
    todo.sort_by_cached_key(|t| std::cmp::Reverse(std::fs::metadata(&t.2).map_or(0, |m| m.len())));
    println!("config: {config}");
    println!("{} translations to check on {} threads", todo.len(), a.jobs);
    let validate_dll = a.validate.then(emit::validator::Validator::default_path).flatten();
    if a.validate {
        emit::validator::Validator::load(validate_dll.as_deref()).map_err(anyhow::Error::msg)?;
    }
    let _probe = if a.pipelines { Some(probe(a.cold)?) } else { None };
    catch_panics();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let begun = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..a.jobs.max(1) {
            s.spawn(|| {
                let mut validator = a
                    .validate
                    .then(|| emit::validator::Validator::load(validate_dll.as_deref()).ok())
                    .flatten();
                let host = a.pipelines.then(|| emit::host::Host::new().ok()).flatten();
                while let Some((hash, variant, path)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let mut c = Checked {
                        hash: hash.clone(),
                        variant: variant.clone(),
                        stage: "?".into(),
                        dxil_len: 0,
                        valid: "-".into(),
                        ms: Vec::new(),
                        pipeline: "-".into(),
                    };
                    match std::fs::read(path).ok().as_deref().and_then(decode) {
                        None => c.pipeline = "failed:not a shader cache entry".into(),
                        Some(shader) => {
                            c.stage = format!("{:?}", shader.stage);
                            c.dxil_len = shader.dxil.len();
                            if let Some(v) = validator.as_mut() {
                                let mut dxil = shader.dxil.clone();
                                c.valid = match v.validate(&mut dxil) {
                                    Ok(()) => "valid".into(),
                                    Err(text) => {
                                        let first = text
                                            .lines()
                                            .find(|l| l.contains("error"))
                                            .unwrap_or(text.lines().next().unwrap_or(""));
                                        format!("invalid:{}", first.chars().take(200).collect::<String>())
                                    }
                                };
                            }
                            if let Some(h) = &host {
                                c.pipeline = "ok".into();
                                for _ in 0..a.repeat.max(1) {
                                    let t = Instant::now();
                                    let made = catch(|| pipeline(h, &shader));
                                    let ms = t.elapsed().as_secs_f64() * 1e3;
                                    c.ms.push(ms);
                                    match made {
                                        Ok(Ok(())) => {}
                                        Ok(Err(e)) => {
                                            c.pipeline = format!("failed:{}", e.chars().take(160).collect::<String>());
                                            break;
                                        }
                                        Err(p) => {
                                            c.pipeline = format!("panic:{p}");
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let _ = write_atomic(&meta.join(format!("{hash}.{variant}.tsv")), c.line().as_bytes());
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if n % 2000 == 0 {
                        println!("... {n} of {} in {:.0} s", todo.len(), begun.elapsed().as_secs_f64());
                    }
                }
            });
        }
    });
    let summary = format!(
        "{} checked in {:.1} s wall on {} threads",
        done.load(Ordering::Relaxed),
        begun.elapsed().as_secs_f64(),
        a.jobs
    );
    println!("{summary}");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(a.out.join("runs.log")) {
        use std::io::Write;
        let _ = writeln!(f, "{summary}");
    }
    check_report(&a.out, None, 30)
}

/// Every record of a check folder, by (hash, variant).
fn checked(dir: &Path) -> Result<BTreeMap<(String, String), Checked>> {
    let mut out = BTreeMap::new();
    let meta = dir.join("meta");
    for e in std::fs::read_dir(&meta).with_context(|| format!("{}", meta.display()))? {
        let e = e?;
        if e.path().extension().is_some_and(|x| x == "tsv")
            && let Ok(text) = std::fs::read_to_string(e.path())
            && let Some(c) = Checked::parse(&text)
        {
            out.insert((c.hash.clone(), c.variant.clone()), c);
        }
    }
    Ok(out)
}

/// The kind a check is counted under: the stage, and `+q` for a quad mask variant.
fn kind(c: &Checked) -> String {
    if c.variant == "q" { format!("{}+q", c.stage) } else { c.stage.clone() }
}

/// [`Op::CheckReport`].
fn check_report(dir: &Path, against: Option<&Path>, slowest: usize) -> Result<()> {
    let a = checked(dir)?;
    let line = |label: &str, set: &[&Checked]| {
        let mut t: Vec<f64> = set.iter().filter_map(|c| c.best()).collect();
        t.sort_by(f64::total_cmp);
        let bytes: usize = set.iter().map(|c| c.dxil_len).sum();
        println!(
            "{label:<8} {:>6} translations  {:>6} pipelines  total {:>9.1} s  p50 {:>8.1} ms  p99 {:>9.1} ms  max {:>9.1} ms  dxil {:>7.1} MB",
            set.len(),
            t.len(),
            t.iter().sum::<f64>() / 1e3,
            percentile(&t, 0.5),
            percentile(&t, 0.99),
            t.last().copied().unwrap_or(0.0),
            bytes as f64 / 1e6
        );
    };
    let summarize = |label: &str, recs: &BTreeMap<(String, String), Checked>| {
        println!("== {label}");
        let all: Vec<&Checked> = recs.values().collect();
        line("all", &all);
        let mut kinds: BTreeMap<String, Vec<&Checked>> = BTreeMap::new();
        for c in &all {
            kinds.entry(kind(c)).or_default().push(c);
        }
        for (k, v) in &kinds {
            line(k, v);
        }
        let mut problems: BTreeMap<String, usize> = BTreeMap::new();
        for c in &all {
            if c.valid.starts_with("invalid") {
                *problems.entry(c.valid.chars().take(140).collect()).or_default() += 1;
            }
            if c.pipeline != "ok" && c.pipeline != "-" {
                *problems.entry(c.pipeline.chars().take(140).collect()).or_default() += 1;
            }
        }
        let valid = all.iter().filter(|c| c.valid == "valid").count();
        let invalid = all.iter().filter(|c| c.valid.starts_with("invalid")).count();
        println!("validator: {valid} valid, {invalid} invalid; pipelines failed: {}", all.iter().filter(|c| c.pipeline.starts_with("failed") || c.pipeline.starts_with("panic")).count());
        let mut problems: Vec<(String, usize)> = problems.into_iter().collect();
        problems.sort_by(|x, y| y.1.cmp(&x.1));
        for (p, n) in problems.iter().take(20) {
            println!("  {n:>6}  {p}");
        }
    };
    summarize(&format!("{}", dir.display()), &a);
    let Some(against) = against else {
        let mut slow: Vec<&Checked> = a.values().filter(|c| c.best().is_some()).collect();
        slow.sort_by(|x, y| y.best().unwrap_or(0.0).total_cmp(&x.best().unwrap_or(0.0)));
        println!("slowest {slowest} pipelines (ms, dxil bytes):");
        for c in slow.iter().take(slowest) {
            println!("  {} {:<6} {:>10.1} {:>9}", c.hash, kind(c), c.best().unwrap_or(0.0), c.dxil_len);
        }
        return Ok(());
    };
    let b = checked(against)?;
    summarize(&format!("{}", against.display()), &b);
    // The same translations in both, each made in both.
    let both: Vec<(&Checked, &Checked)> = a
        .iter()
        .filter_map(|(k, x)| b.get(k).map(|y| (x, y)))
        .filter(|(x, y)| x.best().is_some() && y.best().is_some())
        .collect();
    println!("== {} translations with a pipeline in both", both.len());
    let mut kinds: BTreeMap<String, (f64, f64, usize, usize, usize)> = BTreeMap::new();
    for (x, y) in &both {
        let e = kinds.entry(kind(x)).or_default();
        e.0 += x.best().unwrap_or(0.0);
        e.1 += y.best().unwrap_or(0.0);
        e.2 += x.dxil_len;
        e.3 += y.dxil_len;
        e.4 += 1;
    }
    let (mut sa, mut sb, mut la, mut lb) = (0.0, 0.0, 0usize, 0usize);
    for (k, (ta, tb, xa, xb, n)) in &kinds {
        println!(
            "  {k:<8} {n:>6}  pipelines {:>8.1} -> {:>8.1} s ({:+.1}%)  dxil {:>6.1} -> {:>6.1} MB ({:+.1}%)",
            ta / 1e3,
            tb / 1e3,
            (tb / ta - 1.0) * 100.0,
            *xa as f64 / 1e6,
            *xb as f64 / 1e6,
            (*xb as f64 / *xa as f64 - 1.0) * 100.0
        );
        sa += ta;
        sb += tb;
        la += xa;
        lb += xb;
    }
    println!(
        "  all      {:>6}  pipelines {:>8.1} -> {:>8.1} s ({:+.1}%)  dxil {:>6.1} -> {:>6.1} MB ({:+.1}%)",
        both.len(),
        sa / 1e3,
        sb / 1e3,
        (sb / sa - 1.0) * 100.0,
        la as f64 / 1e6,
        lb as f64 / 1e6,
        (lb as f64 / la as f64 - 1.0) * 100.0
    );
    let newly_invalid: Vec<&(String, String)> =
        a.iter().filter(|(k, x)| x.valid == "valid" && b.get(*k).is_some_and(|y| y.valid.starts_with("invalid"))).map(|(k, _)| k).collect();
    println!("valid before, invalid after: {}", newly_invalid.len());
    for (h, v) in newly_invalid.iter().take(slowest) {
        println!("  {h}.{v}: {}", b[&(h.clone(), v.clone())].valid);
    }
    let mut change: Vec<(f64, &Checked, &Checked)> =
        both.iter().map(|(x, y)| (y.best().unwrap_or(0.0) - x.best().unwrap_or(0.0), *x, *y)).collect();
    change.sort_by(|p, q| q.0.total_cmp(&p.0));
    println!("largest increases (ms: before -> after):");
    for (d, x, y) in change.iter().take(slowest.min(15)) {
        println!("  {} {:<6} {:>9.1} -> {:>9.1} ({d:+.1})", x.hash, kind(x), x.best().unwrap_or(0.0), y.best().unwrap_or(0.0));
    }
    println!("largest decreases:");
    for (d, x, y) in change.iter().rev().take(slowest.min(15)) {
        println!("  {} {:<6} {:>9.1} -> {:>9.1} ({d:+.1})", x.hash, kind(x), x.best().unwrap_or(0.0), y.best().unwrap_or(0.0));
    }
    Ok(())
}

/// The translations a run kept in `bin` (`<hash>.n`, `<hash>.q`): hash, variant
/// and path, of the programs `--every` and `--only` pick.
fn stored(bin: &Path, every: u16, only: Option<&str>) -> Result<Vec<(String, String, PathBuf)>> {
    let only: Option<Vec<String>> = only.map(|s| s.split(',').map(|x| x.trim().to_lowercase()).collect());
    let mut out = Vec::new();
    for e in std::fs::read_dir(bin).with_context(|| format!("{}", bin.display()))? {
        let p = e?.path();
        let (Some(hash), Some(variant)) = (
            p.file_stem().and_then(|s| s.to_str()).map(str::to_owned),
            p.extension().and_then(|s| s.to_str()).map(str::to_owned),
        ) else {
            continue;
        };
        if !(variant == "n" || variant == "q") {
            continue;
        }
        if every > 1 && u16::from_str_radix(hash.get(..4).unwrap_or("0001"), 16).map_or(true, |x| x % every != 0) {
            continue;
        }
        if let Some(only) = &only
            && !only.iter().any(|o| hash.starts_with(o.as_str()))
        {
            continue;
        }
        out.push((hash, variant, p));
    }
    Ok(out)
}

/// The device kept for a run that makes pipelines. With `cold`, the caches are
/// turned off once, on it; the setting is the process's (each worker's device
/// makes cold pipelines from then on; turning it off again from a second
/// device at the same time fails with E_INVALIDARG).
fn probe(cold: bool) -> Result<emit::host::Host> {
    let h = emit::host::Host::new().map_err(anyhow::Error::msg)?;
    if cold {
        h.without_shader_caches().map_err(|e| anyhow::anyhow!("shader caches not turned off (developer mode?): {e}"))?;
    } else {
        println!(
            "WARNING: without --cold, pipelines the driver compiled before come from its cache (and so does every repeat): these times are not compile times"
        );
    }
    Ok(h)
}

/// A panic's message and place kept for [`catch`] instead of printed.
fn catch_panics() {
    std::panic::set_hook(Box::new(|info| {
        let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        PANIC.with(|p| *p.borrow_mut() = Some(format!("{msg}{at}")));
    }));
}

/// One translation's A/B timing: a line of `meta/<hash>.<n|q>.tsv` in a
/// `check-ab` folder.
#[derive(Clone, Debug, PartialEq)]
struct AbRecord {
    hash: String,
    /// `n` (the translation) or `q` (its quad mask variant).
    variant: String,
    stage: String,
    /// The DXIL containers' lengths in bytes, A and B.
    dxil: [usize; 2],
    /// `ok`, `failed:<why>`, or `failed-a:` / `failed-b:` / `panic-a:` /
    /// `panic-b:` with the side whose pipeline went wrong.
    status: String,
    /// Each time A's and B's pipeline took, in ms, in the order made.
    ms: [Vec<f64>; 2],
}

impl AbRecord {
    fn min(&self, side: usize) -> Option<f64> {
        self.ms[side].iter().copied().reduce(f64::min)
    }

    fn median(&self, side: usize) -> Option<f64> {
        let mut t = self.ms[side].clone();
        t.sort_by(f64::total_cmp);
        (!t.is_empty()).then(|| quantile(&t, 0.5))
    }

    /// Both sides' minima, where every pipeline was made.
    fn mins(&self) -> Option<(f64, f64)> {
        (self.status == "ok").then_some(())?;
        Some((self.min(0)?, self.min(1)?))
    }

    fn line(&self) -> String {
        let ms = |x: Option<f64>| x.map_or("-".to_owned(), |m| format!("{m:.3}"));
        let list = |t: &[f64]| t.iter().map(|m| format!("{m:.3}")).collect::<Vec<_>>().join(",");
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            self.hash,
            self.variant,
            self.stage,
            self.dxil[0],
            self.dxil[1],
            ms(self.min(0)),
            ms(self.min(1)),
            ms(self.median(0)),
            ms(self.median(1)),
            clean(&self.status),
            list(&self.ms[0]),
            list(&self.ms[1])
        )
    }

    fn parse(line: &str) -> Option<AbRecord> {
        let f: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
        let list = |i: usize| f.get(i).map_or(Vec::new(), |s| s.split(',').filter_map(|m| m.parse().ok()).collect());
        Some(AbRecord {
            hash: f.first()?.to_string(),
            variant: f.get(1)?.to_string(),
            stage: f.get(2)?.to_string(),
            dxil: [f.get(3)?.parse().ok()?, f.get(4)?.parse().ok()?],
            status: f.get(9)?.to_string(),
            ms: [list(10), list(11)],
        })
    }

    /// The kind it is counted under: the stage, and `+q` for a quad mask variant.
    fn kind(&self) -> String {
        if self.variant == "q" { format!("{}+q", self.stage) } else { self.stage.clone() }
    }
}

/// Whether make `k` (from 0) of a translation's A/B series is A's: A B B A,
/// A B B A, ... Each pair of makes holds one of each side, so `2 × repeat`
/// makes give each side `repeat`, and a side's place in the order (first or
/// second of a pair, after the other side or itself) is balanced over the
/// series: the device's warm-up and the order cancel out of the difference.
fn abba_is_a(k: usize) -> bool {
    matches!(k % 4, 0 | 3)
}

/// B's time over A's (`None` where A's is not a positive time).
fn ratio(a: f64, b: f64) -> Option<f64> {
    (a > 0.0 && a.is_finite() && b.is_finite()).then(|| b / a)
}

/// The `p` quantile of sorted values, interpolated between the two nearest
/// (`p` 0.5: the median); NaN for none.
fn quantile(sorted: &[f64], p: f64) -> f64 {
    let Some(last) = sorted.len().checked_sub(1) else { return f64::NAN };
    let x = p.clamp(0.0, 1.0) * last as f64;
    let i = x.floor() as usize;
    match sorted.get(i + 1) {
        Some(&next) => sorted[i] + (next - sorted[i]) * (x - i as f64),
        None => sorted[last],
    }
}

/// SplitMix64: the bootstrap's resampling, the same for a seed on every
/// machine.
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number below `n` (`n` > 0).
    fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next()) * n as u128) >> 64) as usize
    }
}

/// The bootstrap's seed and resamples in the `check-ab` report.
const BOOT_SEED: u64 = 0x4142_4241;
const BOOT_RESAMPLES: usize = 2000;

/// A percentile bootstrap interval of the median of `values` at `level` (0.95:
/// 95 %): `resamples` resamplings of the values with replacement, each one's
/// median, and the quantiles of those that leave `(1 - level) / 2` on each side.
/// NaN for no values.
fn bootstrap_median(values: &[f64], resamples: usize, seed: u64, level: f64) -> (f64, f64) {
    if values.is_empty() || resamples == 0 {
        return (f64::NAN, f64::NAN);
    }
    let mut rng = SplitMix(seed);
    let mut sample = vec![0.0; values.len()];
    let mut medians = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        for s in &mut sample {
            *s = values[rng.below(values.len())];
        }
        sample.sort_by(f64::total_cmp);
        medians.push(quantile(&sample, 0.5));
    }
    medians.sort_by(f64::total_cmp);
    let tail = (1.0 - level) / 2.0;
    (quantile(&medians, tail), quantile(&medians, 1.0 - tail))
}

/// A set of A/B timings summed up: those whose pipelines were all made.
#[derive(Debug, PartialEq)]
struct AbSummary {
    n: usize,
    /// The sums of the minima and of the medians, A and B, in ms.
    min: [f64; 2],
    median: [f64; 2],
    /// The median of the per-translation ratios of the minima, B/A, and its
    /// 95 % bootstrap interval.
    ratio: f64,
    interval: (f64, f64),
    /// How many have B's minimum below A's.
    b_faster: usize,
}

fn ab_summary(set: &[&AbRecord]) -> AbSummary {
    let mut s = AbSummary { n: 0, min: [0.0; 2], median: [0.0; 2], ratio: f64::NAN, interval: (f64::NAN, f64::NAN), b_faster: 0 };
    let mut ratios = Vec::new();
    for r in set {
        let Some((a, b)) = r.mins() else { continue };
        s.n += 1;
        s.min[0] += a;
        s.min[1] += b;
        for side in 0..2 {
            s.median[side] += r.median(side).unwrap_or(0.0);
        }
        s.b_faster += usize::from(b < a);
        ratios.extend(ratio(a, b));
    }
    ratios.sort_by(f64::total_cmp);
    s.ratio = quantile(&ratios, 0.5);
    s.interval = bootstrap_median(&ratios, BOOT_RESAMPLES, BOOT_SEED, 0.95);
    s
}

/// Makes `a`'s and `b`'s pipelines in turn on `h`, `repeat` times each
/// ([`abba_is_a`]); stops at the first that fails.
fn ab_one(h: &emit::host::Host, hash: &str, variant: &str, a: &Path, b: &Path, repeat: usize) -> AbRecord {
    let mut r = AbRecord {
        hash: hash.to_owned(),
        variant: variant.to_owned(),
        stage: "?".into(),
        dxil: [0, 0],
        status: "ok".into(),
        ms: [Vec::new(), Vec::new()],
    };
    let read = |p: &Path| std::fs::read(p).ok().as_deref().and_then(decode);
    let (Some(sa), Some(sb)) = (read(a), read(b)) else {
        r.status = "failed:not a shader cache entry".into();
        return r;
    };
    r.stage = format!("{:?}", sa.stage);
    r.dxil = [sa.dxil.len(), sb.dxil.len()];
    if sa.stage != sb.stage {
        r.status = format!("failed:stages {:?} and {:?}", sa.stage, sb.stage);
        return r;
    }
    let sides = [&sa, &sb];
    for k in 0..2 * repeat {
        let side = usize::from(!abba_is_a(k));
        let t = Instant::now();
        let made = catch(|| pipeline(h, sides[side]));
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let which = ["a", "b"][side];
        match made {
            Ok(Ok(())) => r.ms[side].push(ms),
            Ok(Err(e)) => {
                r.status = format!("failed-{which}:{}", e.chars().take(160).collect::<String>());
                break;
            }
            Err(p) => {
                r.status = format!("panic-{which}:{p}");
                break;
            }
        }
    }
    r
}

/// [`Op::CheckAb`].
fn check_ab(a: &CheckAbArgs) -> Result<()> {
    anyhow::ensure!(a.repeat >= 1, "--repeat must be at least 1");
    let meta = a.out.join("meta");
    std::fs::create_dir_all(&meta)?;
    let config = format!(
        "a={} b={} cold={} repeat={} every={} all={} jobs={}",
        a.a.display(),
        a.b.display(),
        a.cold,
        a.repeat,
        a.every,
        a.all,
        a.jobs
    );
    let config_file = a.out.join("config.txt");
    match std::fs::read_to_string(&config_file) {
        Ok(old) if old.trim() != config => {
            anyhow::bail!("{} was recorded with other settings: {}", a.out.display(), old.trim())
        }
        Ok(_) => {}
        Err(_) => std::fs::write(&config_file, format!("{config}\n"))?,
    }
    // Each run's records, where it has them: a translation must be ok in both,
    // and their digests say whether the bytes differ without reading them.
    let (ra, rb) = (records(&a.a).unwrap_or_default(), records(&a.b).unwrap_or_default());
    let outcome = |recs: &BTreeMap<String, Record>, hash: &str, variant: &str| {
        recs.get(hash).map(|r| if variant == "q" { r.quad.clone() } else { r.normal.clone() })
    };
    let (mut same, mut not_ok, mut missing) = (0usize, 0usize, 0usize);
    let mut todo: Vec<(String, String, PathBuf, PathBuf, u64)> = Vec::new();
    for (hash, variant, pa) in stored(&a.a.join("bin"), a.every, a.only.as_deref())? {
        let pb = a.b.join("bin").join(format!("{hash}.{variant}"));
        if !pb.exists() {
            missing += 1;
            continue;
        }
        let (oa, ob) = (outcome(&ra, &hash, &variant), outcome(&rb, &hash, &variant));
        if oa.as_ref().is_some_and(|o| !o.ok()) || ob.as_ref().is_some_and(|o| !o.ok()) {
            not_ok += 1;
            continue;
        }
        if !a.all {
            let identical = match (&oa, &ob) {
                (Some(x), Some(y)) => x.same(y),
                _ => std::fs::read(&pa).ok() == std::fs::read(&pb).ok(),
            };
            if identical {
                same += 1;
                continue;
            }
        }
        if meta.join(format!("{hash}.{variant}.tsv")).exists() {
            continue;
        }
        let size = std::fs::metadata(&pa).map_or(0, |m| m.len()).max(std::fs::metadata(&pb).map_or(0, |m| m.len()));
        todo.push((hash, variant, pa, pb, size));
    }
    // The biggest first, so that no long one starts last.
    todo.sort_by_key(|t| std::cmp::Reverse(t.4));
    println!("config: {config}");
    println!(
        "{} translations to time on {} threads ({} the same in both, {} not ok in a run, {} not kept by B)",
        todo.len(),
        a.jobs,
        same,
        not_ok,
        missing
    );
    // No device at all when there is nothing to time (a finished folder's report).
    let _probe = if todo.is_empty() { None } else { Some(probe(a.cold)?) };
    catch_panics();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let begun = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..a.jobs.max(1).min(todo.len()) {
            s.spawn(|| {
                let host = match emit::host::Host::new() {
                    Ok(h) => h,
                    Err(e) => {
                        println!("a worker has no device: {e}");
                        return;
                    }
                };
                while let Some((hash, variant, pa, pb, _)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let r = ab_one(&host, hash, variant, pa, pb, a.repeat);
                    let _ = write_atomic(&meta.join(format!("{hash}.{variant}.tsv")), r.line().as_bytes());
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_multiple_of(100) {
                        println!("... {n} of {} in {:.0} s", todo.len(), begun.elapsed().as_secs_f64());
                    }
                }
            });
        }
    });
    let summary = format!(
        "{} timed ({} pipelines each) in {:.1} s wall on {} threads",
        done.load(Ordering::Relaxed),
        2 * a.repeat,
        begun.elapsed().as_secs_f64(),
        a.jobs
    );
    println!("{summary}");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(a.out.join("runs.log")) {
        use std::io::Write;
        let _ = writeln!(f, "{summary}");
    }
    check_ab_report(&a.out, 15)
}

/// The `check-ab` report of a folder: per stage and overall, then the largest
/// changes each way.
fn check_ab_report(dir: &Path, largest: usize) -> Result<()> {
    let meta = dir.join("meta");
    let mut recs: Vec<AbRecord> = Vec::new();
    for e in std::fs::read_dir(&meta).with_context(|| format!("{}", meta.display()))? {
        let e = e?;
        if e.path().extension().is_some_and(|x| x == "tsv")
            && let Ok(text) = std::fs::read_to_string(e.path())
            && let Some(r) = AbRecord::parse(&text)
        {
            recs.push(r);
        }
    }
    recs.sort_by(|x, y| (&x.hash, &x.variant).cmp(&(&y.hash, &y.variant)));
    println!("== {}: {} translations recorded", dir.display(), recs.len());
    println!(
        "{:<8} {:>6}  {:>10} {:>10} {:>8}  {:>10} {:>10}  {:>27}  {:>8}",
        "kind", "n", "min A s", "min B s", "change", "med A s", "med B s", "median B/A [95% interval]", "B faster"
    );
    let line = |label: &str, set: &[&AbRecord]| {
        let s = ab_summary(set);
        if s.n == 0 {
            println!("{label:<8} {:>6}  (none timed on both sides)", 0);
            return;
        }
        println!(
            "{label:<8} {:>6}  {:>10.2} {:>10.2} {:>+7.2}%  {:>10.2} {:>10.2}  {:>7.4} [{:.4}, {:.4}]  {:>7.1}%",
            s.n,
            s.min[0] / 1e3,
            s.min[1] / 1e3,
            (s.min[1] / s.min[0] - 1.0) * 100.0,
            s.median[0] / 1e3,
            s.median[1] / 1e3,
            s.ratio,
            s.interval.0,
            s.interval.1,
            s.b_faster as f64 * 100.0 / s.n.max(1) as f64
        );
    };
    let mut kinds: BTreeMap<String, Vec<&AbRecord>> = BTreeMap::new();
    for r in &recs {
        kinds.entry(r.kind()).or_default().push(r);
    }
    for (k, v) in &kinds {
        line(k, v);
    }
    line("all", &recs.iter().collect::<Vec<_>>());
    let mut problems: BTreeMap<String, usize> = BTreeMap::new();
    for r in recs.iter().filter(|r| r.status != "ok") {
        *problems.entry(r.status.chars().take(140).collect()).or_default() += 1;
    }
    if !problems.is_empty() {
        println!("not timed on both sides:");
        for (p, n) in &problems {
            println!("  {n:>6}  {p}");
        }
    }
    let mut change: Vec<(f64, f64, f64, &AbRecord)> =
        recs.iter().filter_map(|r| r.mins().map(|(x, y)| (y - x, x, y, r))).collect();
    change.sort_by(|p, q| q.0.total_cmp(&p.0));
    let show = |(d, x, y, r): &(f64, f64, f64, &AbRecord)| {
        println!(
            "  {} {:<6} {:>9.1} -> {:>9.1} ms ({d:+.1}, x{:.3})  dxil {} -> {}",
            r.hash,
            r.kind(),
            x,
            y,
            ratio(*x, *y).unwrap_or(f64::NAN),
            r.dxil[0],
            r.dxil[1]
        );
    };
    println!("largest increases (min ms: A -> B):");
    for c in change.iter().take_while(|c| c.0 > 0.0).take(largest) {
        show(c);
    }
    println!("largest decreases:");
    for c in change.iter().rev().take_while(|c| c.0 < 0.0).take(largest) {
        show(c);
    }
    Ok(())
}

/// The settings of a run, as `config.txt` records them: a run resumes only
/// with the same, and a comparison says when two runs' differ.
fn config_line(host: HostKind) -> String {
    // (and the switch in the mesh programs' own keys, `emit::mesh_own_counts`)
    let switches: Vec<String> = larp_shader::SWITCHES
        .iter()
        .chain(&["LARP_MESH_OWN_COUNTS"])
        .filter_map(|s| std::env::var(s).ok().map(|v| format!("{s}={v}")))
        .collect();
    format!(
        "host={host:?} wave32={} nvidia={} view_limit={} title_limit={} opt={} loop_limit={} switches=[{}]",
        emit::host_uses_wave32(),
        emit::host_nvidia(),
        emit::view_heap_limit(),
        emit::view_title_limit(),
        emit::shader_opt(),
        emit::loop_limit(),
        switches.join(" ")
    )
}

/// The quick gate's containers of a golden run ([`RunArgs::quick`]).
fn quick_set(golden: &BTreeMap<String, Record>) -> HashSet<String> {
    let failed = |o: &Outcome| !o.ok() && o.status != "-";
    let mut set: HashSet<String> = golden
        .values()
        .filter(|r| {
            u16::from_str_radix(r.hash.get(..4).unwrap_or("0001"), 16).is_ok_and(|x| x % 10 == 0)
                || failed(&r.normal)
                || failed(&r.quad)
        })
        .map(|r| r.hash.clone())
        .collect();
    let mut slow: Vec<&Record> = golden.values().collect();
    slow.sort_by(|a, b| b.total_ms().total_cmp(&a.total_ms()));
    set.extend(slow.iter().take(50).map(|r| r.hash.clone()));
    set
}

/// The name a run's log gives a container: its BLAKE3's first 16 hex digits.
fn name(container: &[u8]) -> String {
    blake3::hash(container).to_hex()[..16].to_owned()
}

fn extract(out: &Path, paths: Vec<PathBuf>, jobs: usize) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    std::fs::create_dir_all(out)?;
    let seen = Mutex::new(HashSet::new());
    let [found, written] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    for root in &paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else { continue };
            let list = sources(&data);
            if list.is_empty() {
                continue;
            }
            let before = written.load(Ordering::Relaxed);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..jobs.clamp(1, list.len()) {
                    s.spawn(|| {
                        while let Some(source) = list.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let Some(bytes) = source.bytes() else { continue };
                            if Container::parse(&bytes).is_err() {
                                continue;
                            }
                            found.fetch_add(1, Ordering::Relaxed);
                            let n = name(&bytes);
                            if !lock(&seen).insert(n.clone()) {
                                continue;
                            }
                            let file = out.join(format!("{n}.cdxil"));
                            if !file.exists() && write_atomic(&file, &bytes).is_ok() {
                                written.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                }
            });
            println!(
                "{}: {} containers, {} new",
                entry.path().display(),
                list.len(),
                written.load(Ordering::Relaxed) - before
            );
        }
    }
    println!(
        "{} containers found, {} distinct, {} written to {}",
        found.load(Ordering::Relaxed),
        lock(&seen).len(),
        written.load(Ordering::Relaxed),
        out.display()
    );
    Ok(())
}

struct Run {
    containers: PathBuf,
    out: PathBuf,
    jobs: usize,
    host: HostKind,
    bytes: bool,
    golden: Option<PathBuf>,
    quick: bool,
    only: Option<String>,
    budget: Option<Duration>,
    long: Duration,
    validate: bool,
    pipelines: bool,
    stats: bool,
    stack: usize,
    repeat: usize,
}

/// One translation's outcome as recorded.
#[derive(Clone, Debug)]
pub(crate) struct Outcome {
    /// `ok`, `err:<message>`, `panic:<message>`, `crash` (the run ended
    /// during it), or `-` (not made: a quad mask variant of a program that is
    /// no pixel program).
    status: String,
    ms: f64,
    len: usize,
    /// The encoded result's BLAKE3 (32 hex digits), empty if none.
    digest: String,
}

impl Outcome {
    fn none() -> Self {
        Outcome { status: "-".into(), ms: 0.0, len: 0, digest: String::new() }
    }
    fn ok(&self) -> bool {
        self.status == "ok"
    }
    /// Whether two outcomes are the same output (times aside).
    fn same(&self, other: &Outcome) -> bool {
        self.status == other.status && self.digest == other.digest && self.len == other.len
    }
}

/// A container's record: one line of `meta/<hash>.tsv`.
#[derive(Clone, Debug)]
pub(crate) struct Record {
    hash: String,
    stage: String,
    normal: Outcome,
    quad: Outcome,
    /// `--validate`: the validator's word on each, `--pipelines`: the
    /// pipeline creation's time (ms) and outcome; free text.
    checks: String,
}

impl Record {
    fn line(&self) -> String {
        let o = |o: &Outcome| format!("{}\t{:.3}\t{}\t{}", clean(&o.status), o.ms, o.len, o.digest);
        format!("{}\t{}\t{}\t{}\t{}\n", self.hash, self.stage, o(&self.normal), o(&self.quad), clean(&self.checks))
    }

    fn parse(line: &str) -> Option<Record> {
        let f: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
        let o = |i: usize| -> Option<Outcome> {
            Some(Outcome {
                status: f.get(i)?.to_string(),
                ms: f.get(i + 1)?.parse().ok()?,
                len: f.get(i + 2)?.parse().ok()?,
                digest: f.get(i + 3)?.to_string(),
            })
        };
        Some(Record {
            hash: f.first()?.to_string(),
            stage: f.get(1)?.to_string(),
            normal: o(2)?,
            quad: o(6)?,
            checks: f.get(10).map_or(String::new(), |s| s.to_string()),
        })
    }

    fn total_ms(&self) -> f64 {
        self.normal.ms + self.quad.ms
    }
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

/// Every record of a run's `meta/` folder, by hash.
pub(crate) fn records(dir: &Path) -> Result<BTreeMap<String, Record>> {
    let mut out = BTreeMap::new();
    let meta = dir.join("meta");
    for e in std::fs::read_dir(&meta).with_context(|| format!("{}", meta.display()))? {
        let e = e?;
        if e.path().extension().is_some_and(|x| x == "tsv")
            && let Ok(text) = std::fs::read_to_string(e.path())
            && let Some(r) = Record::parse(&text)
        {
            out.insert(r.hash.clone(), r);
        }
    }
    Ok(out)
}

thread_local! {
    /// The message of the last panic on this thread ([`catch`]).
    static PANIC: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// `f`, with a panic in it caught as its message.
fn catch<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .map_err(|_| PANIC.with(|p| p.borrow_mut().take()).unwrap_or_else(|| "?".into()))
}

/// The stage `translate` translates of a container: its vertex, pixel,
/// compute or mesh program's.
fn stage(container: &[u8]) -> Option<HwStage> {
    let c = Container::parse(container).ok()?;
    let dxil = c.part(FourCC::DXIL)?;
    larp_shader::native_programs(dxil.data)
        .ok()?
        .into_iter()
        .map(|p| p.stage)
        .find(|s| matches!(s, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))
}

fn run(r: &Run) -> Result<()> {
    // The settings the layer takes from the host (`larp-gpu` `host.rs` and
    // `descriptor/host.rs`), before anything is translated.
    match r.host {
        HostKind::Nv => {
            emit::set_host_max_wave(32);
            // NVIDIA's graphics stages add `USER_ZERO` to their user-data rows
            // (`host.rs` sets it from the adapter's vendor, larpcity/larp #2811).
            emit::set_host_nvidia(true);
            larp_hle::translate_as_host(1_000_000 - 1);
        }
        HostKind::Amd => {
            emit::set_host_max_wave(64);
            larp_hle::translate_as_host((1 << 21) - 1);
        }
        HostKind::None => {}
    }
    let config = config_line(r.host);
    println!("config: {config}");
    std::fs::create_dir_all(&r.out)?;
    let config_file = r.out.join("config.txt");
    match std::fs::read_to_string(&config_file) {
        Ok(old) if old.trim() != config => {
            anyhow::bail!("{} was recorded with other settings: {}", r.out.display(), old.trim())
        }
        Ok(_) => {}
        Err(_) => std::fs::write(&config_file, format!("{config}\n"))?,
    }
    // The translator that makes the run: a run resumes only with the same (a
    // run begun before runs recorded it is resumed as before, unnamed).
    let translator = format!("sources={}", larp_shader::sources_digest());
    let translator_file = r.out.join(TRANSLATOR_FILE);
    match std::fs::read_to_string(&translator_file) {
        Ok(old) if old.trim() != translator => {
            anyhow::bail!("{} was recorded by another translator: {}", r.out.display(), old.trim())
        }
        Ok(_) => {}
        Err(_) if r.out.join("meta").read_dir().is_ok_and(|mut d| d.next().is_some()) => {
            println!("WARNING: {} has records but names no translator: resumed unnamed", r.out.display());
        }
        Err(_) => std::fs::write(&translator_file, format!("{translator}\n"))?,
    }
    if let Some(g) = &r.golden
        && let Ok(old) = std::fs::read_to_string(g.join("config.txt"))
        && old.trim() != config
    {
        println!("WARNING: the golden run was recorded with other settings: {}", old.trim());
    }
    emit::set_stats(r.stats);
    if r.stats {
        std::fs::create_dir_all(r.out.join("stats"))?;
    }
    let meta = r.out.join("meta");
    let started = r.out.join("started");
    let bin = r.out.join("bin");
    for d in [&meta, &started, &bin] {
        std::fs::create_dir_all(d)?;
    }
    let golden = match &r.golden {
        Some(g) => records(g)?,
        None => BTreeMap::new(),
    };
    anyhow::ensure!(!r.quick || !golden.is_empty(), "--quick takes its containers from --golden's run");
    let quick = r.quick.then(|| quick_set(&golden));
    let only: Option<Vec<String>> = r.only.as_ref().map(|s| s.split(',').map(|x| x.trim().to_lowercase()).collect());
    let mut todo: Vec<(String, PathBuf)> = Vec::new();
    let mut crashed = 0;
    for e in std::fs::read_dir(&r.containers)? {
        let p = e?.path();
        if p.extension().is_none_or(|x| x != "cdxil") {
            continue;
        }
        let Some(hash) = p.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
        if let Some(only) = &only
            && !only.iter().any(|o| hash.starts_with(o.as_str()))
        {
            continue;
        }
        if quick.as_ref().is_some_and(|q| !q.contains(&hash)) {
            continue;
        }
        if meta.join(format!("{hash}.tsv")).exists() {
            continue;
        }
        // Begun by an earlier run that ended during it: a crash (stack
        // overflow, abort) is recorded as such and not tried again.
        if started.join(&hash).exists() {
            crashed += 1;
            let rec = Record {
                hash: hash.clone(),
                stage: std::fs::read(&p).ok().and_then(|b| stage(&b)).map_or("?".into(), |s| format!("{s:?}")),
                normal: Outcome { status: "crash".into(), ..Outcome::none() },
                quad: Outcome::none(),
                checks: std::fs::read_to_string(started.join(&hash)).unwrap_or_default(),
            };
            println!("CRASH {hash} (begun by an earlier run that ended during it)");
            write_atomic(&meta.join(format!("{hash}.tsv")), rec.line().as_bytes())?;
            continue;
        }
        todo.push((hash, p));
    }
    // The longest first (by the golden run's times, else by size), so that
    // no long one starts last and holds up the end.
    let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let mut keyed: Vec<(f64, u64, (String, PathBuf))> = todo
        .into_iter()
        .map(|(h, p)| (golden.get(&h).map_or(0.0, Record::total_ms), size(&p), (h, p)))
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.0.cmp(&b.2.0)));
    let todo: Vec<(String, PathBuf)> = keyed.into_iter().map(|k| k.2).collect();
    let stop_file = r.out.join("STOP");
    let stopped = AtomicBool::new(false);
    println!(
        "{} containers to translate on {} threads ({crashed} crashes recorded)",
        todo.len(),
        r.jobs
    );
    std::panic::set_hook(Box::new(|info| {
        let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        PANIC.with(|p| *p.borrow_mut() = Some(format!("{msg}{at}")));
    }));
    let validate_dll = r.validate.then(emit::validator::Validator::default_path).flatten();
    if r.validate {
        emit::validator::Validator::load(validate_dll.as_deref()).map_err(anyhow::Error::msg)?;
    }
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let differ = AtomicUsize::new(0);
    let flying: Vec<Mutex<Option<(String, Instant)>>> = (0..r.jobs).map(|_| Mutex::new(None)).collect();
    let finished = AtomicBool::new(false);
    let begun = Instant::now();
    std::thread::scope(|s| -> Result<()> {
        // Reports translations running long, and progress.
        s.spawn(|| {
            let mut reported = HashSet::new();
            let mut last = Instant::now();
            while !finished.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                for f in &flying {
                    if let Some((h, t)) = &*lock(f)
                        && t.elapsed() > r.long
                        && reported.insert(h.clone())
                    {
                        println!("LONG  {h} still translating after {:.0} s", t.elapsed().as_secs_f64());
                    }
                }
                if last.elapsed() > Duration::from_secs(30) {
                    last = Instant::now();
                    println!(
                        "... {} of {} in {:.0} s ({} differ)",
                        done.load(Ordering::Relaxed),
                        todo.len(),
                        begun.elapsed().as_secs_f64(),
                        differ.load(Ordering::Relaxed)
                    );
                }
            }
        });
        let mut workers = Vec::new();
        for slot in &flying {
            let w = std::thread::Builder::new().stack_size(r.stack).spawn_scoped(s, || {
                let mut validator = r
                    .validate
                    .then(|| emit::validator::Validator::load(validate_dll.as_deref()).ok())
                    .flatten();
                let host = r.pipelines.then(|| emit::host::Host::new().ok()).flatten();
                loop {
                    if r.budget.is_some_and(|b| begun.elapsed() > b) || stop_file.exists() {
                        stopped.store(true, Ordering::Relaxed);
                        break;
                    }
                    let Some((hash, path)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                    let Ok(bytes) = std::fs::read(path) else { continue };
                    let _ = std::fs::write(started.join(hash), b"");
                    *lock(slot) = Some((hash.clone(), Instant::now()));
                    let rec = translate_one(hash, &bytes, r, validator.as_mut(), host.as_ref(), &bin, golden.get(hash));
                    *lock(slot) = None;
                    if let Some(g) = golden.get(hash)
                        && !(g.normal.same(&rec.normal) && g.quad.same(&rec.quad))
                    {
                        differ.fetch_add(1, Ordering::Relaxed);
                        println!(
                            "DIFF  {hash} {}: normal {} -> {}, quad {} -> {}",
                            rec.stage,
                            short(&g.normal),
                            short(&rec.normal),
                            short(&g.quad),
                            short(&rec.quad)
                        );
                    }
                    for (what, o) in [("", &rec.normal), (" quad", &rec.quad)] {
                        if o.status.starts_with("panic") {
                            println!("PANIC {hash}{what}: {}", o.status);
                        }
                    }
                    let _ = write_atomic(&meta.join(format!("{hash}.tsv")), rec.line().as_bytes());
                    let _ = std::fs::remove_file(started.join(hash));
                    done.fetch_add(1, Ordering::Relaxed);
                }
            });
            match w {
                Ok(w) => workers.push(w),
                Err(e) => {
                    stopped.store(true, Ordering::Relaxed);
                    std::fs::write(&stop_file, b"").ok();
                    println!("worker not started: {e}");
                    break;
                }
            }
        }
        for w in workers {
            let _ = w.join();
        }
        finished.store(true, Ordering::Relaxed);
        Ok(())
    })?;
    let left = todo.len() - done.load(Ordering::Relaxed);
    let summary = format!(
        "{} translated in {:.1} s wall on {} threads; {} differ from the golden; {left} left{}",
        done.load(Ordering::Relaxed),
        begun.elapsed().as_secs_f64(),
        r.jobs,
        differ.load(Ordering::Relaxed),
        if stopped.load(Ordering::Relaxed) { " (stopped: budget or STOP; run again to go on)" } else { "" }
    );
    println!("{summary}");
    if emit::mesh_own_counts() {
        let (stated, kept) = emit::mesh_own_counts_report();
        println!("LARP_MESH_OWN_COUNTS: {stated} mesh programs state their own output counts, {kept} keep the declared maxima");
    }
    let reuse = emit::reuse_counts();
    println!(
        "quad variant memo: {} hits, {} misses, {} dropped; {} held now ({:.1} MB), at most {:.1} MB",
        reuse.hits,
        reuse.misses,
        reuse.dropped,
        reuse.held,
        reuse.bytes_held as f64 / 1e6,
        reuse.peak_bytes as f64 / 1e6
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(r.out.join("runs.log")) {
        use std::io::Write;
        let _ = writeln!(f, "{summary}");
    }
    if let Some(g) = &r.golden {
        compare(g, &r.out, 50)?;
    }
    Ok(())
}

fn short(o: &Outcome) -> String {
    if o.ok() { format!("ok {}", &o.digest[..8.min(o.digest.len())]) } else { o.status.chars().take(80).collect() }
}

fn translate_one(
    hash: &str,
    bytes: &[u8],
    r: &Run,
    mut validator: Option<&mut emit::validator::Validator>,
    host: Option<&emit::host::Host>,
    bin: &Path,
    golden: Option<&Record>,
) -> Record {
    let stage = stage(bytes);
    let mut checks = Vec::new();
    let mut one = |quad: bool| -> Outcome {
        let mut best: Option<(f64, Result<Result<HostShader, String>, String>)> = None;
        for _ in 0..r.repeat {
            // A later repeat would take the stages before the lowering from the
            // memo the first filled (`emit::clear_reuse`); the quad mask variant
            // takes them from the normal translation, as at run time.
            if r.repeat > 1 && !quad {
                emit::clear_reuse();
            }
            let t = Instant::now();
            let result = catch(|| {
                if quad { emit::translate_quad_masked(bytes) } else { emit::translate(bytes) }.map_err(|e| e.to_string())
            });
            let ms = t.elapsed().as_secs_f64() * 1e3;
            if best.as_ref().is_none_or(|(b, _)| ms < *b) {
                best = Some((ms, result));
            }
        }
        let (ms, result) = best.expect("at least once");
        if r.stats && let Some(s) = emit::take_stats() {
            let dir = bin.parent().unwrap_or(bin).join("stats");
            let _ = write_atomic(&dir.join(format!("{hash}.{}.txt", if quad { "q" } else { "n" })), s.as_bytes());
        }
        let (status, encoded, shader) = match result {
            Ok(Ok(shader)) => ("ok".to_owned(), Some(encode(&shader)), Some(shader)),
            Ok(Err(e)) => (format!("err:{e}"), None, None),
            Err(p) => (format!("panic:{p}"), None, None),
        };
        let digest = encoded.as_ref().map_or(String::new(), |b| blake3::hash(b).to_hex()[..32].to_owned());
        let len = encoded.as_ref().map_or(0, Vec::len);
        let o = Outcome { status, ms, len, digest };
        let gold = golden.map(|g| if quad { &g.quad } else { &g.normal });
        if let Some(b) = &encoded
            && (r.bytes || gold.is_some_and(|g| !g.same(&o)))
        {
            let _ = write_atomic(&bin.join(format!("{hash}.{}", if quad { "q" } else { "n" })), b);
        }
        if let Some(mut s) = shader {
            let what = if quad { "q" } else { "n" };
            if let Some(v) = validator.as_deref_mut() {
                match v.validate(&mut s.dxil) {
                    Ok(()) => checks.push(format!("{what}:valid")),
                    Err(text) => {
                        let first = text.lines().find(|l| l.contains("error")).unwrap_or(text.lines().next().unwrap_or(""));
                        checks.push(format!("{what}:invalid:{}", first.chars().take(160).collect::<String>()));
                    }
                }
            }
            if let Some(h) = host {
                let t = Instant::now();
                let made = catch(|| pipeline(h, &s));
                let ms = t.elapsed().as_secs_f64() * 1e3;
                match made {
                    Ok(Ok(())) => checks.push(format!("{what}:pipeline:{ms:.3}")),
                    Ok(Err(e)) => checks.push(format!("{what}:pipeline-failed:{ms:.3}:{}", e.chars().take(120).collect::<String>())),
                    Err(p) => checks.push(format!("{what}:pipeline-panic:{p}")),
                }
            }
        }
        o
    };
    let normal = one(false);
    let quad = if stage == Some(HwStage::Ps) { one(true) } else { Outcome::none() };
    Record {
        hash: hash.to_owned(),
        stage: stage.map_or("?".into(), |s| format!("{s:?}")),
        normal,
        quad,
        checks: checks.join(" "),
    }
}

/// A host pipeline of the shader, as `translate --pipelines` makes it.
fn pipeline(h: &emit::host::Host, s: &HostShader) -> Result<(), String> {
    use emit::host;
    match s.stage {
        HwStage::Vs => h.pipeline(s, &host::stub_ps()).map(drop),
        HwStage::Cs => h.compute_pipeline(s).map(drop),
        HwStage::Ms => h.mesh_pipeline(s, &host::stub_ps()).map(drop),
        _ => host::stub_vs(s).and_then(|vs| h.pipeline(&vs, s).map(drop)),
    }
    .map_err(|e| e.to_string())
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn stats(label: &str, recs: &BTreeMap<String, Record>) {
    let mut t: Vec<f64> = recs.values().map(Record::total_ms).collect();
    t.sort_by(f64::total_cmp);
    let n: Vec<f64> = recs.values().map(|r| r.normal.ms).collect();
    let q: Vec<f64> = recs.values().map(|r| r.quad.ms).collect();
    println!(
        "{label:<8} {:>6} containers  total {:>9.1} s (normal {:.1} s, quad {:.1} s)  p50 {:>8.1} ms  p99 {:>9.1} ms  max {:>9.1} ms",
        t.len(),
        t.iter().sum::<f64>() / 1e3,
        n.iter().sum::<f64>() / 1e3,
        q.iter().sum::<f64>() / 1e3,
        percentile(&t, 0.5),
        percentile(&t, 0.99),
        t.last().copied().unwrap_or(0.0)
    );
}

fn compare(golden: &Path, run: &Path, slowest: usize) -> Result<()> {
    let g = records(golden)?;
    let r = records(run)?;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut listed: Vec<String> = Vec::new();
    let mut fails: HashMap<String, usize> = HashMap::new();
    for (h, rec) in &r {
        for o in [&rec.normal, &rec.quad] {
            if !o.ok() && o.status != "-" {
                let kind: String = o.status.chars().take(100).collect();
                *fails.entry(kind).or_default() += 1;
            }
        }
        let Some(gr) = g.get(h) else {
            *counts.entry("not in golden").or_default() += 1;
            continue;
        };
        let pairs = [(&gr.normal, &rec.normal), (&gr.quad, &rec.quad)];
        if pairs.iter().all(|(a, b)| a.same(b)) {
            *counts.entry("identical").or_default() += 1;
            continue;
        }
        let new_fail = pairs.iter().any(|(a, b)| (a.ok() || a.status == "-") && !b.ok() && b.status != "-");
        let fixed = pairs.iter().any(|(a, b)| !a.ok() && a.status != "-" && b.ok());
        let kind = match (new_fail, fixed) {
            (true, _) => "new-fail",
            (false, true) => "fixed-fail",
            _ => "different",
        };
        *counts.entry(kind).or_default() += 1;
        if listed.len() < 40 {
            listed.push(format!(
                "  {kind:<10} {h} {}: normal {} -> {}, quad {} -> {}",
                rec.stage,
                short(&gr.normal),
                short(&rec.normal),
                short(&gr.quad),
                short(&rec.quad)
            ));
        }
    }
    let missing = g.keys().filter(|h| !r.contains_key(*h)).count();
    println!("compare {} against golden {}", run.display(), golden.display());
    for (k, n) in &counts {
        println!("  {k:<14} {n}");
    }
    println!("  {:<14} {missing}", "not in run");
    for l in &listed {
        println!("{l}");
    }
    // Times over the containers both have.
    let both: BTreeMap<String, Record> = g.iter().filter(|(h, _)| r.contains_key(*h)).map(|(h, x)| (h.clone(), x.clone())).collect();
    let mine: BTreeMap<String, Record> = r.iter().filter(|(h, _)| g.contains_key(*h)).map(|(h, x)| (h.clone(), x.clone())).collect();
    stats("golden", &both);
    stats("run", &mine);
    if mine.len() < r.len() {
        stats("run all", &r);
    }
    // The slowest translations' times vary several-fold between runs of one build (their work
    // follows hash orders), so the same totals without the golden's 50 slowest containers too.
    let mut slowest_golden: Vec<&Record> = both.values().collect();
    slowest_golden.sort_by(|a, b| b.total_ms().total_cmp(&a.total_ms()));
    let top: HashSet<&str> = slowest_golden.iter().take(50).map(|x| x.hash.as_str()).collect();
    let trim = |m: &BTreeMap<String, Record>| -> BTreeMap<String, Record> {
        m.iter().filter(|(h, _)| !top.contains(h.as_str())).map(|(h, x)| (h.clone(), x.clone())).collect()
    };
    stats("golden-", &trim(&both));
    stats("run-", &trim(&mine));
    let mut fails: Vec<_> = fails.into_iter().collect();
    fails.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    if !fails.is_empty() {
        println!("failures in the run (translations):");
        for (k, n) in fails.iter().take(30) {
            println!("  {n:>6}  {k}");
        }
    }
    let mut slow: Vec<&Record> = r.values().collect();
    slow.sort_by(|a, b| b.total_ms().total_cmp(&a.total_ms()));
    println!("slowest {slowest} (ms: run normal + quad | golden normal + quad):");
    for rec in slow.iter().take(slowest) {
        let gt = g.get(&rec.hash).map_or(String::from("-"), |x| format!("{:.0} + {:.0}", x.normal.ms, x.quad.ms));
        println!(
            "  {} {:<3} {:>9.0} + {:>9.0} | {}",
            rec.hash, rec.stage, rec.normal.ms, rec.quad.ms, gt
        );
    }
    Ok(())
}

/// The shader cache entry's magic and its stage codes (`larp-gpu`'s
/// `shader_cache`).
const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] =
    [HwStage::Ls, HwStage::Hs, HwStage::Es, HwStage::Gs, HwStage::Vs, HwStage::Ps, HwStage::Ms, HwStage::Cs];

/// The shader cache's entry of `s`, byte for byte: a copy of
/// `larp-gpu`'s `shader_cache::encode` (private there), which the corpus
/// records so that it holds every field the layer keeps.
pub(crate) fn encode(s: &HostShader) -> Vec<u8> {
    fn root_code(r: RootType) -> u32 {
        match r {
            RootType::Constants => 0,
            RootType::Descriptor => 1,
            RootType::Table => 2,
            RootType::ImmediateSampler => 3,
            RootType::ResourceHeap => 4,
            RootType::SamplerHeap => 5,
            RootType::Other(x) => 6 + x,
        }
    }
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    // (left out when there are none, and there are no promoted bindings: the
    // layout of every program without them is the one before them)
    if !s.table_cbvs.is_empty() || s.has_promotions() {
        word(&mut out, s.table_cbvs.len() as u32);
    }
    for &(slot, dword, end) in &s.table_cbvs {
        for value in [u32::from(slot), dword, end] {
            word(&mut out, value);
        }
    }
    // The bindings promoted out of tables (`LARP_PROMOTE_BINDINGS`), as the
    // shader cache writes them; left out likewise when there are none.
    if s.has_promotions() {
        let p = &s.promoted;
        for list in [&p.views, &p.uavs] {
            word(&mut out, list.len() as u32);
            for &(reg, slot, entry) in list {
                for value in [u32::from(reg), u32::from(slot), entry] {
                    word(&mut out, value);
                }
            }
        }
        word(&mut out, p.samplers.len() as u32);
        for &(reg, slot, first, count) in &p.samplers {
            for value in [u32::from(reg), u32::from(slot), first, u32::from(count)] {
                word(&mut out, value);
            }
        }
    }
    out
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(hash: &str, variant: &str, a: &[f64], b: &[f64]) -> AbRecord {
        AbRecord {
            hash: hash.into(),
            variant: variant.into(),
            stage: "Ps".into(),
            dxil: [1000, 900],
            status: "ok".into(),
            ms: [a.to_vec(), b.to_vec()],
        }
    }

    /// A B B A A B B A ...: every pair of makes holds one of each side, so any
    /// even count gives both sides the same number, and A leads as often as B.
    #[test]
    fn abba_order() {
        let order: String = (0..10).map(|k| if abba_is_a(k) { 'A' } else { 'B' }).collect();
        assert_eq!(order, "ABBAABBAAB");
        for repeat in 1..=9 {
            let a = (0..2 * repeat).filter(|&k| abba_is_a(k)).count();
            assert_eq!(a, repeat, "repeat {repeat}");
            for pair in 0..repeat {
                assert_ne!(abba_is_a(2 * pair), abba_is_a(2 * pair + 1));
            }
        }
        // Over four makes each side comes first once and second once in its pair.
        let firsts: Vec<bool> = (0..4).step_by(2).map(abba_is_a).collect();
        assert_eq!(firsts, [true, false]);
    }

    #[test]
    fn quantiles_and_ratios() {
        assert_eq!(quantile(&[1.0, 2.0, 3.0, 4.0], 0.5), 2.5);
        assert_eq!(quantile(&[1.0, 2.0, 3.0], 0.5), 2.0);
        assert_eq!(quantile(&[5.0], 0.5), 5.0);
        assert_eq!(quantile(&[1.0, 3.0], 0.0), 1.0);
        assert_eq!(quantile(&[1.0, 3.0], 1.0), 3.0);
        assert_eq!(quantile(&[0.0, 10.0], 0.25), 2.5);
        assert!(quantile(&[], 0.5).is_nan());
        assert_eq!(ratio(200.0, 150.0), Some(0.75));
        assert_eq!(ratio(0.0, 150.0), None);
        assert_eq!(ratio(f64::NAN, 1.0), None);
        let r = record("00", "n", &[30.0, 10.0, 20.0], &[9.0, 12.0, 8.0]);
        assert_eq!(r.min(0), Some(10.0));
        assert_eq!(r.median(0), Some(20.0));
        assert_eq!(r.mins(), Some((10.0, 8.0)));
        let failed = AbRecord { status: "failed-b:x".into(), ..r.clone() };
        assert_eq!(failed.mins(), None);
    }

    /// The interval is the same for a seed every time, holds the sample's
    /// median, closes on constant data, and narrows with more data.
    #[test]
    fn bootstrap_with_a_fixed_seed() {
        let mut rng = SplitMix(7);
        let values: Vec<f64> = (0..201).map(|_| 0.9 + (rng.next() % 1000) as f64 / 5000.0).collect();
        let once = bootstrap_median(&values, 2000, BOOT_SEED, 0.95);
        assert_eq!(once, bootstrap_median(&values, 2000, BOOT_SEED, 0.95));
        let mut sorted = values.clone();
        sorted.sort_by(f64::total_cmp);
        let median = quantile(&sorted, 0.5);
        assert!(once.0 <= median && median <= once.1, "{once:?} {median}");
        assert!(once.0 >= sorted[0] && once.1 <= sorted[200]);
        assert!(once.1 - once.0 > 0.0);
        assert_eq!(bootstrap_median(&[1.25; 40], 500, 1, 0.95), (1.25, 1.25));
        let more: Vec<f64> = (0..8).flat_map(|_| values.iter().copied()).collect();
        let wide = bootstrap_median(&more, 2000, BOOT_SEED, 0.95);
        assert!(wide.1 - wide.0 < once.1 - once.0, "{wide:?} {once:?}");
        let (lo, hi) = bootstrap_median(&[], 10, 1, 0.95);
        assert!(lo.is_nan() && hi.is_nan());
        // Uniform draws below a bound.
        let mut rng = SplitMix(BOOT_SEED);
        let mut seen = [0usize; 5];
        for _ in 0..5000 {
            seen[rng.below(5)] += 1;
        }
        assert!(seen.iter().all(|&n| (800..1200).contains(&n)), "{seen:?}");
    }

    #[test]
    fn summary_and_records() {
        let recs = [
            record("01", "n", &[100.0, 110.0], &[90.0, 95.0]),
            record("02", "n", &[50.0, 52.0], &[60.0, 61.0]),
            record("03", "q", &[10.0, 10.0], &[5.0, 6.0]),
            AbRecord { status: "panic-a:boom".into(), ..record("04", "n", &[1.0], &[]) },
        ];
        let set: Vec<&AbRecord> = recs.iter().collect();
        let s = ab_summary(&set);
        assert_eq!(s.n, 3);
        assert_eq!(s.min, [160.0, 155.0]);
        assert_eq!(s.median, [105.0 + 51.0 + 10.0, 92.5 + 60.5 + 5.5]);
        assert_eq!(s.b_faster, 2);
        assert_eq!(s.ratio, 0.9);
        assert!(s.interval.0 <= 0.9 && 0.9 <= s.interval.1);
        assert_eq!(recs[2].kind(), "Ps+q");
        for r in &recs {
            assert_eq!(AbRecord::parse(&r.line()).as_ref(), Some(r));
        }
        let fields: Vec<String> = recs[0].line().trim_end().split('\t').map(str::to_owned).collect();
        assert_eq!(&fields[..10], ["01", "n", "Ps", "1000", "900", "100.000", "90.000", "105.000", "92.500", "ok"]);
    }
}
